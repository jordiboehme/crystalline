//! `crystalline skill adopt`: a domain's folder skill becomes a skill
//! engram, its files uploads under `assets/skills/<name>/`, and the folder
//! goes away.

use std::path::{Path, PathBuf};

use assert_cmd::Command;

fn bin() -> Command {
    crate::common::crystalline()
}

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// A domain `eng` whose MANIFEST serves skills from `tools/`, holding the
/// folder skill `n` (`SKILL.md` plus `scripts/check.sh`). Returns the domain
/// root, the config and the db.
fn seed(work: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let root = work.join("kb");
    let config = work.join("config.yaml");
    let db = work.join("state/index.db");
    seed_files(&root);
    bin()
        .args(["domain", "add", "eng"])
        .arg(&root)
        .arg("--config")
        .arg(&config)
        .arg("--db")
        .arg(&db)
        .assert()
        .success();
    (root, config, db)
}

/// The files of the `eng` domain [`seed`] registers.
fn seed_files(root: &Path) {
    write(
        root,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n\
         # eng\n\n## Scope\n\n- Engineering\n\n## When to Use\n\n- When building\n\n\
         ## Provisioning\n\n- skills: tools\n",
    );
    write(
        root,
        "tools/n/SKILL.md",
        "---\nname: n\ndescription: Runs the checks\nlicense: MIT\nmetadata:\n  owner: ops\n---\n\n# Release checks\n\nRun [check](scripts/check.sh). Read [the guide](./references/guide.md).\n",
    );
    write(root, "tools/n/scripts/check.sh", "echo ok\n");
    write(
        root,
        "tools/n/references/guide.md",
        "# Guide\n\nStep one.\n",
    );
}

fn adopt(config: &Path, db: &Path, extra: &[&str]) -> std::process::Output {
    bin()
        .args(["skill", "adopt", "eng", "n"])
        .args(extra)
        .arg("--config")
        .arg(config)
        .arg("--db")
        .arg(db)
        .write_stdin("")
        .output()
        .unwrap()
}

fn read(config: &Path, db: &Path, identifier: &str) -> serde_json::Value {
    let out = bin()
        .args(["read", identifier, "--domain", "eng", "--json"])
        .arg("--config")
        .arg(config)
        .arg("--db")
        .arg(db)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "read {identifier}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn adopt_with_yes_turns_a_folder_skill_into_a_skill_engram() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());

    let out = adopt(&config, &db, &["--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");

    assert!(!root.join("tools/n").exists(), "the folder skill is gone");
    assert!(
        !root.join("tools/.adopting-n").exists(),
        "the renamed folder is removed too"
    );
    assert!(root.join("assets/skills/n/scripts/check.sh").is_file());
    assert_eq!(
        std::fs::read_to_string(root.join("assets/skills/n/scripts/check.sh")).unwrap(),
        "echo ok\n"
    );

    let engram = read(&config, &db, "agent-skills/release-checks");
    let content = engram["content"].as_str().unwrap();
    assert!(content.contains("type: skill"), "{content}");
    assert!(content.contains("version: 1.0.0"), "{content}");
    assert!(content.contains("name: n"), "{content}");
    assert!(
        content.contains("description: Runs the checks"),
        "{content}"
    );
    assert!(
        content.contains("[the guide](assets/skills/n/references/guide.md)"),
        "{content}"
    );
    assert!(root.join("assets/skills/n/references/guide.md").is_file());
    assert!(content.contains("owner: ops"), "{content}");
    assert!(
        content.contains("[check](assets/skills/n/scripts/check.sh)"),
        "{content}"
    );
    // The engram is a whole skill: verify finds no skill problem and no
    // stray or dangling file.
    let verify = bin()
        .arg("verify")
        .arg(&root)
        .args(["--format", "json"])
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&verify.stdout);
    assert!(report.trim_start().starts_with('{'), "verify ran: {report}");
    for code in ["K00", "K01", "V108", "V007"] {
        assert!(!report.contains(code), "{code} in {report}");
    }
    // The plan was printed before anything moved.
    assert!(stdout.contains("agent-skills/"), "{stdout}");
    assert!(
        stdout.contains("assets/skills/n/scripts/check.sh"),
        "{stdout}"
    );
    assert!(stdout.contains("tools/n"), "{stdout}");
}

#[test]
fn adopt_refuses_a_target_folder_the_manifest_provisions() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());

    let out = adopt(&config, &db, &["--yes", "--folder", "tools"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("tools/"), "{stderr}");
    assert!(stderr.contains("--folder"), "{stderr}");
    assert!(root.join("tools/n/SKILL.md").is_file(), "nothing moved");
    assert!(!root.join("assets").exists(), "nothing uploaded");
}

#[test]
fn adopt_without_a_terminal_or_yes_changes_nothing() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());

    let out = adopt(&config, &db, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(root.join("tools/n/SKILL.md").is_file(), "nothing moved");
    assert!(!root.join("assets").exists(), "nothing uploaded");
}

#[test]
fn adopt_refuses_a_skill_it_cannot_find() {
    let work = tempfile::tempdir().unwrap();
    let (_root, config, db) = seed(work.path());

    let out = bin()
        .args(["skill", "adopt", "eng", "missing", "--yes"])
        .arg("--config")
        .arg(&config)
        .arg("--db")
        .arg(&db)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("missing"), "{stderr}");

    let out = bin()
        .args(["skill", "adopt", "nope", "n", "--yes"])
        .arg("--config")
        .arg(&config)
        .arg("--db")
        .arg(&db)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope"));
}

#[test]
fn a_failed_adopt_puts_the_folder_skill_back_and_removes_what_landed() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    // A skill engram already named `n` makes the engram write refuse, after
    // the uploads landed.
    write(
        &root,
        "agent-skills/other.md",
        "---\ntype: skill\ntitle: Other\npermalink: agent-skills/other\nstatus: stable\nrecorded_at: 2026-01-01\nname: n\ndescription: Another n\nversion: 1.0.0\n---\n\nOther.\n",
    );
    bin()
        .args(["sync", "--domain", "eng"])
        .arg("--config")
        .arg(&config)
        .arg("--db")
        .arg(&db)
        .assert()
        .success();

    let out = adopt(&config, &db, &["--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains("already used"), "{stderr}");
    assert!(
        stderr.contains("2 uploaded files were removed again"),
        "{stderr}"
    );
    assert!(stderr.contains("back at tools/n"), "{stderr}");
    assert!(
        root.join("tools/n/SKILL.md").is_file(),
        "the folder is back"
    );
    assert!(root.join("tools/n/scripts/check.sh").is_file());
    assert!(!root.join("tools/.adopting-n").exists());
    assert!(
        !root.join("assets/skills/n/scripts/check.sh").exists(),
        "the upload that landed is removed"
    );
}

#[test]
fn adopt_refuses_a_domain_that_reviews_changes() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("  eng:\n"), "{text}");
    std::fs::write(
        &config,
        text.replace("  eng:\n", "  eng:\n    review: overlay\n"),
    )
    .unwrap();

    let out = adopt(&config, &db, &["--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("reviews changes"), "{stderr}");
    assert!(root.join("tools/n/SKILL.md").is_file(), "nothing moved");
    assert!(!root.join("assets").exists(), "nothing uploaded");
}

#[test]
fn adopt_refuses_when_files_of_that_skill_are_already_there() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    write(&root, "assets/skills/n/old.txt", "left over\n");

    let out = adopt(&config, &db, &["--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("assets/skills/n/ already holds files"),
        "{stderr}"
    );
    assert!(root.join("tools/n/SKILL.md").is_file(), "nothing moved");
}

/// Files under another spelling of the folder (`Assets/Skills/N/`) are
/// the skill's files too, as the index reads them: adopt names that
/// spelling and moves nothing.
#[test]
fn adopt_refuses_when_another_spelling_of_the_folder_holds_files() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    write(&root, "Assets/Skills/N/old.txt", "left over\n");

    let out = adopt(&config, &db, &["--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("Assets/Skills/N/ already holds files"),
        "{stderr}"
    );
    assert!(root.join("tools/n/SKILL.md").is_file(), "nothing moved");
}

#[test]
fn a_skill_without_a_heading_is_adopted_under_its_name() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    write(
        &root,
        "tools/n/SKILL.md",
        "---\nname: n\ndescription: Runs the checks\n---\n\nRun [check](scripts/check.sh).\n",
    );

    let out = adopt(&config, &db, &["--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("as agent-skills/n.md"), "{stdout}");
    let engram = read(&config, &db, "agent-skills/n");
    assert!(engram["content"].as_str().unwrap().contains("type: skill"));
}

#[test]
fn adopt_names_a_folder_an_earlier_adopt_left_behind() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    std::fs::rename(root.join("tools/n"), root.join("tools/.adopting-n")).unwrap();

    let out = adopt(&config, &db, &["--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains(".adopting-n"), "{stderr}");
    assert!(stderr.contains("rename it back to"), "{stderr}");
    assert!(stderr.contains("assets/skills/n/"), "{stderr}");
    assert!(
        root.join("tools/.adopting-n/SKILL.md").is_file(),
        "untouched"
    );
}

#[cfg(unix)]
#[test]
fn adopt_refuses_a_skill_folder_that_is_a_symbolic_link() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    let elsewhere = work.path().join("elsewhere-n");
    std::fs::rename(root.join("tools/n"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("tools/n")).unwrap();

    let out = adopt(&config, &db, &["--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("symbolic link"), "{stderr}");
    assert!(
        elsewhere.join("SKILL.md").is_file(),
        "the target is untouched"
    );
    assert!(!root.join("assets").exists(), "nothing uploaded");
}

#[test]
fn adopt_refuses_an_engram_folder_it_cannot_write_to() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    for folder in [
        "../out",
        "a/../b",
        "assets/skills",
        "Assets",
        ".hidden",
        "a/.b",
    ] {
        let out = adopt(&config, &db, &["--yes", "--folder", folder]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{folder}");
        assert!(stderr.contains("--folder"), "{folder}: {stderr}");
        assert!(
            root.join("tools/n/SKILL.md").is_file(),
            "{folder}: nothing moved"
        );
    }
}

#[test]
fn adopt_normalises_the_engram_folder() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());

    let out = adopt(&config, &db, &["--yes", "--folder", "/skills-here//sub/"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        root.join("skills-here/sub/release-checks.md").is_file(),
        "{stdout}"
    );
}

#[test]
fn adopt_skips_system_files_and_lists_them() {
    let work = tempfile::tempdir().unwrap();
    let (root, config, db) = seed(work.path());
    write(&root, "tools/n/.DS_Store", "x");

    let out = adopt(&config, &db, &["--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("`.DS_Store`"), "{stdout}");
    assert!(!root.join("assets/skills/n/.DS_Store").exists());
    assert!(!root.join("tools/n").exists());
}

/// Without `--config` and `--db` the command goes through a running daemon,
/// the way a person runs it.
#[cfg(unix)]
#[test]
fn adopt_works_through_a_running_daemon() {
    let mut env = crate::daemon_env::DaemonEnv::new("adopt");
    let root = env.dir.join("kb");
    // The fixture's files, registered by hand in the config the daemon
    // reads at the default path.
    seed_files(&root);
    let config = env.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "domains:\n  eng:\n    path: {}\nembeddings:\n  provider: openai-compatible\n  model: stub-model\n",
            root.display()
        ),
    )
    .unwrap();
    env.serve();

    let mut cmd = crate::common::crystalline_std();
    env.apply(&mut cmd);
    let out = cmd
        .args(["skill", "adopt", "eng", "n", "--yes"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(!stderr.contains("bypassed"), "{stderr}");
    assert!(!root.join("tools/n").exists());
    assert!(root.join("assets/skills/n/scripts/check.sh").is_file());
    assert!(root.join("agent-skills/release-checks.md").is_file());

    let (ok, read) = env.run(&[
        "read",
        "agent-skills/release-checks",
        "--domain",
        "eng",
        "--json",
    ]);
    assert!(ok, "{read}");
    assert!(read.contains("type: skill"), "{read}");
}
