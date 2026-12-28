//! Smoke tests for the GitHub-origin CLI verbs, against a temp config and a
//! temp index, no daemon involved (the in-process path).
//!
//! Every scenario here is reachable without a network call: the CLI's own
//! flag validation (`--origin` combined with `--virtual` or `--no-sync`, or
//! `--branch` without `--origin`, or a malformed `--origin` value) runs
//! before anything talks to `crystalline-service`, and `github.enabled`
//! being off refuses before an engine method ever tries to build a GitHub
//! provider. The successful connect/update/status paths against a real (or
//! mocked) origin are covered at the engine level by
//! `crates/service/tests/origins/origin.rs`, which injects a mock provider.
//! One scenario here does run a real connect, against `StandInForge`, a
//! small local HTTP stand-in the config's `github.api_url` points at: the
//! nameless `--origin` connect that adopts an existing domain, which only a
//! real connect reaches.

use std::path::{Path, PathBuf};

use assert_cmd::Command;

use crate::common::isolate;

fn bin() -> Command {
    crate::common::crystalline()
}

// --- domain add --origin: flag validation (no network) -----------------------

#[test]
fn domain_add_origin_and_virtual_conflict() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    bin()
        .args(["domain", "add", "brand", "--origin", "acme/brand-knowledge"])
        .args(["--virtual", "--config"])
        .arg(&config)
        .assert()
        .failure()
        .stderr(predicates::str::contains("--virtual"));
}

#[test]
fn domain_add_origin_and_no_sync_conflict() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    bin()
        .args(["domain", "add", "brand", "--origin", "acme/brand-knowledge"])
        .args(["--no-sync", "--config"])
        .arg(&config)
        .assert()
        .failure()
        .stderr(predicates::str::contains("--no-sync"));
}

#[test]
fn domain_add_branch_without_origin_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let dir = work.path().join("kb");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("MANIFEST.md"), "# Manifest").unwrap();
    bin()
        .args(["domain", "add", "eng"])
        .arg(&dir)
        .args(["--branch", "main", "--config"])
        .arg(&config)
        .assert()
        .failure()
        .stderr(predicates::str::contains("--origin"));
}

#[test]
fn domain_add_origin_rejects_a_malformed_spec() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    bin()
        .args(["domain", "add", "brand", "--origin", "not-a-repo"])
        .args(["--config"])
        .arg(&config)
        .assert()
        .failure()
        .stderr(predicates::str::contains("owner/repo"));
}

// --- gating: github.enabled, reached through the real CLI plumbing -----------

#[test]
fn domain_add_origin_refuses_when_github_is_not_enabled() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");
    bin()
        .args(["domain", "add", "brand", "--origin", "acme/brand-knowledge"])
        .args(["--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));
}

#[test]
fn origin_update_and_status_refuse_when_github_is_not_enabled() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    bin()
        .args(["origin", "update", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));

    bin()
        .args(["origin", "status", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));
}

/// `isolate` redirects `HOME`/`XDG_*` AND, load-bearingly here,
/// `CRYSTALLINE_TEST_NO_KEYCHAIN`: `origin status`'s connection block reads
/// this machine's GitHub credential even with zero team domains registered,
/// and neither `--config` nor `--db` touches that read - it goes through
/// `Engine::github_credential`, which resolves the OS keychain (a hardcoded
/// service name, not derived from any base directory) unless this boolean
/// seam refuses that backend first and falls back to the file store under
/// the isolated state dir instead. Without `isolate` here this test asked
/// the real login keychain for a `github` credential on every run -
/// harmlessly on a machine with none stored, but a real prompt (or a
/// contended, slow answer under a loaded parallel run) on one that has ever
/// run `crystalline connect github` for real.
#[test]
fn origin_update_and_status_succeed_with_no_team_domains_once_enabled() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["config", "set", "github.enabled", "true", "--config"])
        .arg(&config)
        .assert()
        .success();

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let out = cmd
        .args(["--json", "origin", "update", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["domains"].as_array().unwrap().len(), 0);
    assert_eq!(data["errors"].as_array().unwrap().len(), 0);

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let out = cmd
        .args(["--json", "origin", "status", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["connection"]["connected"], false);
    assert_eq!(data["domains"].as_array().unwrap().len(), 0);

    // The human render mentions no domains and the disconnected state,
    // without panicking on the empty arrays.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let human = cmd
        .args(["origin", "status", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(human.status.success());
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains("not connected"), "{human}");
    assert!(human.contains("No team domains"), "{human}");
}

// --- origin status on a connected domain, end to end --------------------------

/// A machine with the team domain `kb` connected to the stand-in forge by the
/// real program, so each later command is its own process, as a person runs
/// them.
struct ConnectedKb {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
    _forge: StandInForge,
}

impl ConnectedKb {
    fn new(files: &[(&str, &str)]) -> ConnectedKb {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let forge = StandInForge::start(github_tarball(files), None);
        use crystalline_core::config::{GitHubConfig, GlobalConfig};
        let cfg = GlobalConfig {
            github: Some(GitHubConfig {
                enabled: Some(true),
                api_url: Some(forge.url.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let kb = ConnectedKb {
            home,
            work,
            _forge: forge,
        };
        crystalline_core::config::save_yaml(&kb.config(), &cfg).unwrap();
        kb.run(&["connect", "github", "--token", "gho_probe"]);
        let root = kb.root();
        kb.run(&[
            "domain",
            "add",
            "kb",
            root.to_str().unwrap(),
            "--origin",
            "acme/kb",
        ]);
        kb
    }

    fn config(&self) -> std::path::PathBuf {
        self.work.path().join("config.yaml")
    }

    fn root(&self) -> std::path::PathBuf {
        self.work.path().join("kb")
    }

    fn run(&self, args: &[&str]) -> String {
        let mut cmd = bin();
        isolate(&mut cmd, self.home.path());
        let out = cmd
            .args(args)
            .arg("--config")
            .arg(self.config())
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// The domain's entry of `origin status --files`, as JSON.
    fn status(&self) -> serde_json::Value {
        let out = self.run(&["--json", "origin", "status", "--files"]);
        let data: serde_json::Value = serde_json::from_str(&out).unwrap();
        data["domains"][0].clone()
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.root().join(path), text).unwrap();
    }
}

/// Asserts that a status counts and names exactly these changes: the two come
/// from one reading of the tree, so they can never disagree.
#[track_caller]
fn assert_changes(status: &serde_json::Value, added: &[&str], modified: &[&str], deleted: &[&str]) {
    let detail = &status["detail"];
    assert_eq!(detail["added"], serde_json::json!(added), "{status}");
    assert_eq!(detail["modified"], serde_json::json!(modified), "{status}");
    assert_eq!(detail["deleted"], serde_json::json!(deleted), "{status}");
    assert_eq!(
        status["local_changes"],
        added.len() + modified.len() + deleted.len(),
        "{status}"
    );
}

const KB_FILES: &[(&str, &str)] = &[
    ("MANIFEST.md", "# kb\n"),
    ("a.md", "alpha\n"),
    ("b.md", "bravo\n"),
];

#[test]
fn status_of_a_connected_domain_counts_and_names_the_same_changes() {
    let kb = ConnectedKb::new(KB_FILES);
    assert_changes(&kb.status(), &[], &[], &[]);

    kb.write("a.md", "alpha, edited\n");
    kb.write("c.md", "charlie\n");
    std::fs::remove_file(kb.root().join("b.md")).unwrap();
    assert_changes(&kb.status(), &["c.md"], &["a.md"], &["b.md"]);

    let shown = kb.run(&["origin", "status", "--files"]);
    for name in ["a.md", "b.md", "c.md"] {
        assert!(shown.contains(name), "{shown}");
    }
}

/// A file of this name anywhere under `dir`.
fn holds_file(dir: &std::path::Path, name: &str) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                holds_file(&path, name)
            } else {
                entry.file_name() == name
            }
        })
}

/// Each status is its own process, so what the first one saw reaches the next
/// only through the file it left. The answers must stay right across them.
#[test]
fn later_status_runs_stay_right_on_what_earlier_ones_remembered() {
    let kb = ConnectedKb::new(KB_FILES);
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    for (path, _) in KB_FILES {
        std::fs::File::options()
            .write(true)
            .open(kb.root().join(path))
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
    assert_changes(&kb.status(), &[], &[], &[]);
    assert!(
        holds_file(kb.home.path(), "walk-cache.json"),
        "the first status left what it saw"
    );
    assert_changes(&kb.status(), &[], &[], &[]);

    kb.write("a.md", "ALPHA\n");
    assert_changes(&kb.status(), &[], &["a.md"], &[]);
    kb.write("c.md", "charlie\n");
    std::fs::remove_file(kb.root().join("b.md")).unwrap();
    assert_changes(&kb.status(), &["c.md"], &["a.md"], &["b.md"]);
    kb.write("a.md", "alpha\n");
    kb.write("b.md", "bravo\n");
    std::fs::remove_file(kb.root().join("c.md")).unwrap();
    assert_changes(&kb.status(), &[], &[], &[]);
}

// --- origin share, withdraw, resolve: flag validation and gating ------------

#[test]
fn origin_resolve_requires_exactly_one_of_keep_or_content_file() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    // Neither given.
    bin()
        .args(["origin", "resolve", "brand", "notes/a.md", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("--keep"))
        .stderr(predicates::str::contains("--content-file"));
}

#[test]
fn origin_resolve_rejects_both_keep_and_content_file() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");
    let content_file = work.path().join("merged.md");
    std::fs::write(&content_file, "merged content").unwrap();

    bin()
        .args(["origin", "resolve", "brand", "notes/a.md"])
        .args(["--keep", "mine", "--content-file"])
        .arg(&content_file)
        .args(["--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("exactly one"));
}

#[test]
fn origin_share_withdraw_and_resolve_refuse_when_github_is_not_enabled() {
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    bin()
        .args(["origin", "share", "brand", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));

    bin()
        .args(["origin", "withdraw", "brand", "--proposal", "1", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));

    bin()
        .args(["origin", "resolve", "brand", "notes/a.md", "--keep", "mine"])
        .args(["--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));

    bin()
        .args(["origin", "diff", "brand", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));

    bin()
        .args([
            "origin", "discard", "brand", "--path", "a.md", "--yes", "--config",
        ])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("github.enabled"));
}

/// Isolated the same way as
/// `origin_update_and_status_succeed_with_no_team_domains_once_enabled`,
/// even though every verb below fails at the domain-lookup check before
/// `Engine::github_credential` ever runs: a future reordering of that check
/// against the connection read must not silently regain a real keychain
/// touch here.
#[test]
fn origin_share_withdraw_and_resolve_reach_the_engine_once_enabled() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["config", "set", "github.enabled", "true", "--config"])
        .arg(&config)
        .assert()
        .success();

    // No such domain is registered, so each verb reaches the engine's real
    // domain-lookup error rather than failing at CLI flag parsing.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["origin", "share", "brand", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["origin", "withdraw", "brand", "--proposal", "1", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));

    // --proposal is optional now: omitting it means "the single open one",
    // which still reaches the engine rather than tripping flag parsing.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["origin", "withdraw", "brand", "--revert", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["origin", "resolve", "brand", "notes/a.md", "--keep", "mine"])
        .args(["--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["origin", "diff", "brand", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "origin", "discard", "brand", "--path", "a.md", "--yes", "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .failure()
    .stderr(predicates::str::contains("not registered"));
}

#[test]
fn origin_share_help_names_the_amend_and_file_flags() {
    bin()
        .args(["origin", "share", "--help"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--proposal"))
        .stdout(predicates::str::contains("Amend this open proposal"))
        .stdout(predicates::str::contains("--file"))
        .stdout(predicates::str::contains("Share only this changed file"));
}

#[test]
fn origin_diff_and_discard_help_name_their_flags() {
    bin()
        .args(["origin", "diff", "--help"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--path"))
        .stdout(predicates::str::contains("Show only this changed file"))
        .stdout(predicates::str::contains("--json"));
    bin()
        .args(["origin", "discard", "--help"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--path"))
        .stdout(predicates::str::contains("--yes"))
        .stdout(predicates::str::contains("Skip the confirmation prompt"));
    bin()
        .args(["origin", "withdraw", "--help"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--proposal"))
        .stdout(predicates::str::contains("--revert"));
}

// --- origin diff / origin discard --------------------------------------------

/// A registered team domain whose origin state carries a base snapshot with
/// a real base tree, written by hand where `<state_dir>/origins/<domain>/`
/// puts it (the shape `hook.rs` seeds), so `origin diff` and `origin discard`
/// have a team copy to compare with and restore from.
fn write_diffable_team_domain(work: &Path, home: &Path, config: &Path) -> PathBuf {
    let root = work.join("eng");
    std::fs::create_dir_all(&root).unwrap();
    let manifest = "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- eng\n\n## When to Use\n\n- eng\n";
    let team_alpha = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\nthe team's line\n";
    let my_alpha = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\nmy line\n";
    std::fs::write(root.join("MANIFEST.md"), manifest).unwrap();
    std::fs::write(root.join("alpha.md"), my_alpha).unwrap();
    std::fs::write(
        root.join("new.md"),
        team_alpha.replace("permalink: alpha", "permalink: new"),
    )
    .unwrap();
    // The platform's isolated state dir, never `<home>/state/crystalline` by
    // hand: that spelling is the unix answer and the wrong folder on Windows
    // (see `crate::common::isolated_state_dir`).
    let origin_dir = crate::common::isolated_state_dir(home)
        .join("origins")
        .join("eng");
    std::fs::create_dir_all(origin_dir.join("base")).unwrap();
    std::fs::write(origin_dir.join("base").join("MANIFEST.md"), manifest).unwrap();
    std::fs::write(origin_dir.join("base").join("alpha.md"), team_alpha).unwrap();
    let stamp = |text: &str| {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(text.as_bytes());
        serde_json::json!({ "sha256": crystalline_index::hex_lower(&digest), "size": text.len() })
    };
    std::fs::write(
        origin_dir.join("state.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "repo": "acme/kb", "branch": "main", "base_commit": "abc",
            "ref_etag": null, "last_checked": null,
            "files": { "MANIFEST.md": stamp(manifest), "alpha.md": stamp(team_alpha) },
            "proposals": [], "history": [], "conflicts": [],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        config,
        format!(
            "github:\n  enabled: true\ndomains:\n  eng:\n    path: {}\n    origin:\n      repo: acme/kb\n",
            root.display()
        ),
    )
    .unwrap();
    root
}

#[test]
fn origin_diff_prints_a_unified_diff_and_json_carries_both_sides() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");
    write_diffable_team_domain(work.path(), &home, &config);

    let mut cmd = bin();
    isolate(&mut cmd, &home);
    cmd.args(["origin", "diff", "eng", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .success()
        .stdout(predicates::str::contains("--- a/alpha.md (team)"))
        .stdout(predicates::str::contains("+++ b/alpha.md (mine)"))
        .stdout(predicates::str::contains("-the team's line"))
        .stdout(predicates::str::contains("+my line"))
        .stdout(predicates::str::contains("--- a/new.md (team)"))
        .stdout(predicates::str::contains("+++ b/new.md (mine)"));

    let mut cmd = bin();
    isolate(&mut cmd, &home);
    let out = cmd
        .args([
            "--json", "origin", "diff", "eng", "--path", "alpha.md", "--config",
        ])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["mode"], "team");
    let changes = data["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{data}");
    assert_eq!(changes[0]["path"], "alpha.md");
    assert_eq!(changes[0]["kind"], "modified");
    assert!(
        changes[0]["base"]
            .as_str()
            .unwrap()
            .contains("the team's line")
    );
    assert!(changes[0]["current"].as_str().unwrap().contains("my line"));

    let mut cmd = bin();
    isolate(&mut cmd, &home);
    cmd.args(["origin", "diff", "eng", "--path", "nowhere.md", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "not among this domain's unshared changes",
        ));
}

#[test]
fn origin_discard_previews_then_needs_yes_off_a_terminal_and_restores() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");
    let root = write_diffable_team_domain(work.path(), &home, &config);

    let mut cmd = bin();
    isolate(&mut cmd, &home);
    cmd.args(["origin", "discard", "eng", "--path", "alpha.md", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .failure()
        .stdout(predicates::str::contains("M alpha.md"))
        .stdout(predicates::str::contains("restore the team's copy"))
        .stderr(predicates::str::contains("not a terminal; pass --yes"));
    assert!(
        std::fs::read_to_string(root.join("alpha.md"))
            .unwrap()
            .contains("my line"),
        "nothing moved"
    );

    let mut cmd = bin();
    isolate(&mut cmd, &home);
    // `alpha.md` is named twice: it is still one target, so the report
    // names it restored exactly once, not twice.
    cmd.args([
        "origin",
        "discard",
        "eng",
        "--path",
        "alpha.md",
        "--path",
        "alpha.md",
        "--path",
        "new.md",
        "--path",
        "nowhere.md",
        "--yes",
        "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .success()
    .stdout(predicates::str::contains("A new.md"))
    .stdout(predicates::str::contains(
        "nowhere.md  refused: not among this domain's unshared changes",
    ))
    .stdout(predicates::str::contains("restored: alpha.md").count(1))
    .stdout(predicates::str::contains("deleted: new.md"))
    .stdout(predicates::str::contains(
        "refused: nowhere.md (unknown_path)",
    ));
    assert!(
        std::fs::read_to_string(root.join("alpha.md"))
            .unwrap()
            .contains("the team's line")
    );
    assert!(!root.join("new.md").exists());

    // Every named path refused: a non-zero exit, and the report says why.
    let mut cmd = bin();
    isolate(&mut cmd, &home);
    cmd.args([
        "--json",
        "origin",
        "discard",
        "eng",
        "--path",
        "nowhere.md",
        "--yes",
        "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .failure()
    .stdout(predicates::str::contains("\"reason\":\"unknown_path\""));

    // The same case in text mode: the engine is reached exactly as it is in
    // JSON mode, and the refusal prints the same way it would for any other
    // discard refusal, not as a special-cased CLI message.
    let mut cmd = bin();
    isolate(&mut cmd, &home);
    cmd.args([
        "origin",
        "discard",
        "eng",
        "--path",
        "nowhere.md",
        "--yes",
        "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .failure()
    .stdout(predicates::str::contains(
        "nowhere.md  refused: not among this domain's unshared changes",
    ))
    .stdout(predicates::str::contains(
        "refused: nowhere.md (unknown_path)",
    ));
}

// --- domain add --origin on an already-registered name -----------------------

/// A config holding one team domain `eng`, already connected to `acme/kb` on
/// `trunk` at `root`, with `github.enabled`. Written through the core's own
/// serializer so the path is valid YAML on every platform.
fn already_connected_team_config(config: &Path, root: &Path) {
    already_connected_team_config_named(config, root, "eng");
}

/// [`already_connected_team_config`], registered under `local_name` instead
/// of the fixed `eng` - for the nameless `domain add --origin` scenario,
/// where the domain the retry must match is whatever name the engine
/// derives from the repository, not a name this test gets to pick.
fn already_connected_team_config_named(config: &Path, root: &Path, local_name: &str) {
    use crystalline_core::config::{DomainEntry, GitHubConfig, GlobalConfig, OriginConfig};
    let mut cfg = GlobalConfig::default();
    let mut entry = DomainEntry::file(std::fs::canonicalize(root).unwrap());
    entry.origin = Some(OriginConfig {
        repo: "acme/kb".to_string(),
        path: None,
        branch: Some("trunk".to_string()),
        poll_secs: None,
    });
    cfg.domains.insert(local_name.to_string(), entry);
    cfg.github = Some(GitHubConfig {
        enabled: Some(true),
        ..Default::default()
    });
    crystalline_core::config::save_yaml(config, &cfg).unwrap();
}

/// `domain add --origin` on a name already registered must not let
/// `--private` close it (the issue this test pins: it used to always report
/// "not adopted" and go on to close whatever `domain add` had just touched,
/// even an existing registration). Here the retry is exact - same repo,
/// branch and folder as the entry already on file - so the engine answers
/// `already_connected` lock-free, with no GitHub call.
///
/// The other half of the fix's `true` condition - a fresh, origin-less
/// domain adopted in place by `--origin`, which needs a real connect to
/// reach - runs against the stand-in forge below, in
/// `domain_add_origin_with_no_name_adopting_an_origin_less_domain_refuses_private_and_keeps_it_shared`;
/// both conditions feed the same `already_registered || already_connected`
/// return in `domain_add_origin_dispatch`.
#[test]
fn domain_add_origin_on_an_already_connected_domain_refuses_private_and_does_not_close_it() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("kb");
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["domain", "init"])
        .arg(&root)
        .args(["--name", "eng"])
        .assert()
        .success();
    already_connected_team_config(&config, &root);

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "users",
        "add",
        "ada",
        "--role",
        "editor",
        "--password-stdin",
    ])
    .write_stdin("s3cret-s3cret\n")
    .assert()
    .success();

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "domain",
        "add",
        "eng",
        "--origin",
        "acme/kb",
        "--branch",
        "trunk",
        "--private",
        "--owner",
        "ada",
        "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .failure()
    .stderr(predicates::str::contains("domain visibility"));

    // The refusal ran before any close: the domain is still shared.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let out = cmd
        .args(["domain", "members", "eng", "list", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listed = String::from_utf8(out.stdout).unwrap();
    assert!(listed.contains("is shared"), "{listed}");
}

/// The same refusal, with no name given: `domain add --origin` derives one
/// from the repository (`acme/kb` -> `kb`), and the domain already
/// registered under exactly that derived name must not be mistaken for a
/// fresh one `--private` may close, even though nothing was typed for
/// `domain_add_dispatch` to compare against ahead of the connect.
#[test]
fn domain_add_origin_with_no_name_on_an_already_connected_domain_refuses_private_and_does_not_close_it()
 {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("kb");
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["domain", "init"])
        .arg(&root)
        .args(["--name", "kb"])
        .assert()
        .success();
    already_connected_team_config_named(&config, &root, "kb");

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "users",
        "add",
        "ada",
        "--role",
        "editor",
        "--password-stdin",
    ])
    .write_stdin("s3cret-s3cret\n")
    .assert()
    .success();

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "domain",
        "add",
        "--origin",
        "acme/kb",
        "--branch",
        "trunk",
        "--private",
        "--owner",
        "ada",
        "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .failure()
    .stderr(predicates::str::contains("domain visibility"));

    // The refusal ran before any close: the domain is still shared.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let out = cmd
        .args(["domain", "members", "kb", "list", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listed = String::from_utf8(out.stdout).unwrap();
    assert!(listed.contains("is shared"), "{listed}");
}

// --- domain add --origin against a stand-in forge -----------------------------

/// A stand-in for GitHub answering exactly what a nameless connect of
/// `acme/kb` asks, over plain HTTP on a local port the config's
/// `github.api_url` points at: the token check (`/user`), the repository's
/// default branch (`trunk`), the MANIFEST read (`manifest` when given, else
/// 404: then the repository declares no name, and the connect falls back to
/// the repository's own, `kb`), the branch head and the tarball. Every path
/// asked is recorded.
struct StandInForge {
    url: String,
    asked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _thread: std::thread::JoinHandle<()>,
}

impl StandInForge {
    const HEAD: &'static str = "c0ffee";

    fn start(tarball: Vec<u8>, manifest: Option<&str>) -> StandInForge {
        let manifest = manifest.map(|m| m.as_bytes().to_vec());
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let seen = asked.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                // Drain the headers; every request here is a bodiless GET.
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let target = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let path = target.split('?').next().unwrap_or_default().to_string();
                seen.lock().unwrap().push(target.clone());
                let (status, kind, body): (&str, &str, Vec<u8>) = match path.as_str() {
                    "/user" => (
                        "200 OK",
                        "application/json",
                        br#"{"login":"probe"}"#.to_vec(),
                    ),
                    "/repos/acme/kb" => (
                        "200 OK",
                        "application/json",
                        br#"{"default_branch":"trunk"}"#.to_vec(),
                    ),
                    "/repos/acme/kb/git/ref/heads/trunk" => (
                        "200 OK",
                        "application/json",
                        format!(r#"{{"object":{{"sha":"{}"}}}}"#, Self::HEAD).into_bytes(),
                    ),
                    "/repos/acme/kb/contents/MANIFEST.md" if manifest.is_some() => (
                        "200 OK",
                        "application/vnd.github.raw+json",
                        manifest.clone().unwrap(),
                    ),
                    p if p == format!("/repos/acme/kb/tarball/{}", Self::HEAD) => {
                        ("200 OK", "application/x-gzip", tarball.clone())
                    }
                    _ => (
                        "404 Not Found",
                        "application/json",
                        br#"{"message":"Not Found"}"#.to_vec(),
                    ),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        StandInForge {
            url,
            asked,
            _thread: thread,
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// `files` as GitHub serves a repository tarball: gzipped, every entry under
/// one top-level `<owner>-<repo>-<sha>/` directory.
fn github_tarball(files: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut archive, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, text) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    format!("acme-kb-{}/{path}", StandInForge::HEAD),
                    text.as_bytes(),
                )
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }
    archive
}

/// The scenario the nameless `--private` fix exists for, end to end through
/// a real connect: `domain add --origin acme/kb` with no name lands on the
/// repository's own name, `kb`, which is already somebody's origin-less,
/// shared file domain. The connect adopts it in place - so `--private` must
/// refuse rather than close it, and the domain stays shared.
#[test]
fn domain_add_origin_with_no_name_adopting_an_origin_less_domain_refuses_private_and_keeps_it_shared()
 {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("kb");
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    let team_manifest = "---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# kb\n\n## Scope\n\n- kb\n\n## When to Use\n\n- kb\n";
    let team_note = "---\ntype: engram\ntitle: Team note\npermalink: team-note\ntags:\n  - t\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\nwhat the team knows\n";
    let forge = StandInForge::start(
        github_tarball(&[("MANIFEST.md", team_manifest), ("team-note.md", team_note)]),
        None,
    );

    // Somebody's own local domain `kb`, shared, with no origin.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["domain", "init"])
        .arg(&root)
        .args(["--name", "kb"])
        .assert()
        .success();
    {
        use crystalline_core::config::{DomainEntry, GitHubConfig, GlobalConfig};
        let mut cfg = GlobalConfig::default();
        cfg.domains.insert(
            "kb".to_string(),
            DomainEntry::file(std::fs::canonicalize(&root).unwrap()),
        );
        cfg.github = Some(GitHubConfig {
            enabled: Some(true),
            api_url: Some(forge.url.clone()),
            ..Default::default()
        });
        crystalline_core::config::save_yaml(&config, &cfg).unwrap();
    }

    // The machine's own credential, validated against the stand-in. The
    // isolation keeps it out of the login keychain: it lands in the file
    // store under the isolated state directory, where the connect reads it.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["connect", "github", "--token", "gho_probe", "--config"])
        .arg(&config)
        .assert()
        .success();

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "users",
        "add",
        "ada",
        "--role",
        "editor",
        "--password-stdin",
    ])
    .write_stdin("s3cret-s3cret\n")
    .assert()
    .success();

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args([
        "domain",
        "add",
        "--origin",
        "acme/kb",
        "--private",
        "--owner",
        "ada",
        "--config",
    ])
    .arg(&config)
    .args(["--db"])
    .arg(&db)
    .assert()
    .failure()
    // The connect did happen, so the report says so before the refusal: a
    // bare refusal would read as if nothing had changed.
    .stdout(predicates::str::contains(
        "Connected team domain 'kb' to acme/kb",
    ))
    .stderr(predicates::str::contains(
        "domain 'kb' was already registered, so --private changed nothing",
    ));

    // With --json the refusal is still the one object on stdout, and it
    // carries the connect report it followed.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let out = cmd
        .args([
            "domain",
            "add",
            "--origin",
            "acme/kb",
            "--private",
            "--owner",
            "ada",
            "--json",
            "--config",
        ])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("Error:"),
        "the JSON object is the whole answer: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("--private changed nothing"),
        "{reply}"
    );
    assert_eq!(reply["connected"]["domain"], "kb", "{reply}");

    // A real connect ran: the MANIFEST was asked for before the name was
    // chosen, on the branch the repository calls its default, and the
    // download followed.
    let asked = forge.asked();
    assert!(
        asked
            .iter()
            .any(|p| p == "/repos/acme/kb/contents/MANIFEST.md?ref=trunk"),
        "{asked:?}"
    );
    assert!(
        asked
            .iter()
            .any(|p| p == &format!("/repos/acme/kb/tarball/{}", StandInForge::HEAD)),
        "{asked:?}"
    );

    // Adopted in place: the same entry, the same folder, now with the origin,
    // and the team's knowledge arrived beside the local files.
    let saved: crystalline_core::config::GlobalConfig =
        crystalline_core::config::load_yaml(&config).unwrap();
    let names: Vec<&String> = saved.domains.keys().collect();
    assert_eq!(names, vec!["kb"], "no second registration");
    let entry = &saved.domains["kb"];
    assert_eq!(entry.origin.as_ref().unwrap().repo, "acme/kb");
    assert_eq!(
        entry.file_path().as_deref(),
        Some(std::fs::canonicalize(&root).unwrap().as_path())
    );
    assert!(root.join("team-note.md").exists());

    // And the refusal ran before any close: the domain is still shared.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    let out = cmd
        .args(["domain", "members", "kb", "list", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listed = String::from_utf8(out.stdout).unwrap();
    assert!(listed.contains("is shared"), "{listed}");
}

/// A nameless connect whose repository declares a name already taken here
/// lands on `<name>-2`, leaves the holder alone, and says so plainly.
#[test]
fn domain_add_origin_with_no_name_says_so_when_the_declared_name_is_taken() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("mine");
    let config = work.path().join("config.yaml");
    let db = work.path().join("state/index.db");

    let team_manifest = "---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\ndomain_name: eng\n---\n\n# kb\n\n## Scope\n\n- kb\n\n## When to Use\n\n- kb\n";
    let forge = StandInForge::start(
        github_tarball(&[("MANIFEST.md", team_manifest)]),
        Some(team_manifest),
    );

    // A local domain of this machine already holds `eng`.
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["domain", "init"])
        .arg(&root)
        .args(["--name", "eng"])
        .assert()
        .success();
    {
        use crystalline_core::config::{DomainEntry, GitHubConfig, GlobalConfig};
        let mut cfg = GlobalConfig::default();
        cfg.domains.insert(
            "eng".to_string(),
            DomainEntry::file(std::fs::canonicalize(&root).unwrap()),
        );
        cfg.github = Some(GitHubConfig {
            enabled: Some(true),
            api_url: Some(forge.url.clone()),
            ..Default::default()
        });
        cfg.domains_root = Some(work.path().join("domains"));
        crystalline_core::config::save_yaml(&config, &cfg).unwrap();
    }
    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["connect", "github", "--token", "gho_probe", "--config"])
        .arg(&config)
        .assert()
        .success();

    let mut cmd = bin();
    isolate(&mut cmd, home.path());
    cmd.args(["domain", "add", "--origin", "acme/kb", "--config"])
        .arg(&config)
        .args(["--db"])
        .arg(&db)
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "Connected team domain 'eng-2' to acme/kb",
        ))
        .stdout(predicates::str::contains(
            "'eng' is already a domain here, so this one is registered as 'eng-2'",
        ));

    let saved: crystalline_core::config::GlobalConfig =
        crystalline_core::config::load_yaml(&config).unwrap();
    assert!(
        saved.domains["eng"].origin.is_none(),
        "the holder is untouched"
    );
    assert_eq!(
        saved.domains["eng-2"].origin.as_ref().unwrap().repo,
        "acme/kb"
    );
}

// --- chain rendering, against a stand-in daemon ------------------------------

/// The stacked-chain render paths, driven end to end through the real binary
/// against a stand-in daemon: an owner record naming this alive test process
/// plus a ctl socket that answers one command with canned JSON and hands the
/// request back to the test. That is what makes both halves observable at
/// once - what the CLI sends (`origin share --proposal 6` really carries the
/// number) and what it renders from what a daemon answers.
///
/// Unix-only: a filesystem socket the test binds itself is the mechanism, and
/// a short `/tmp` base keeps the path under the `sockaddr_un` limit. Neither
/// `--config` nor `--db` may be passed here, since either override sends the
/// verb down the in-process path instead of to the socket.
#[cfg(unix)]
mod chain {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use serde_json::{Value, json};

    /// A stand-in daemon answering exactly one ctl command.
    struct Daemon {
        dir: PathBuf,
        requests: Receiver<Value>,
    }

    impl Daemon {
        /// Bind the socket, write the owner record and serve one command with
        /// `data` as its payload.
        fn answering(tag: &str, data: Value) -> Daemon {
            Daemon::serving(tag, json!({ "v": 1, "ok": true, "data": data }))
        }

        /// The same, refusing the one command it serves with `message` - the
        /// shape the engine's teaching refusals arrive in.
        fn refusing(tag: &str, message: &str) -> Daemon {
            Daemon::serving(tag, json!({ "v": 1, "ok": false, "error": message }))
        }

        /// Bind the socket, write the owner record and answer one command with
        /// `envelope` exactly as given.
        fn serving(tag: &str, envelope: Value) -> Daemon {
            Daemon::serving_sequence(tag, vec![envelope])
        }

        /// Bind the socket, write the owner record and answer each of
        /// `envelopes` in order, one per connection: for a verb that opens
        /// more than one ctl round trip, like `origin discard`'s preview
        /// (`origin_changes`) followed by the discard itself
        /// (`origin_discard`), where each call is its own `try_attach`.
        /// Requests are recorded in the same order the envelopes answer them,
        /// so `request()` called once per envelope reads them back in order.
        ///
        /// The `holder` probe a client sends before it attaches is answered
        /// with this process as the daemon, at this binary's version, on its
        /// own connection; it takes no envelope and is not recorded.
        fn serving_sequence(tag: &str, envelopes: Vec<Value>) -> Daemon {
            let unique = crate::common::unique_suffix();
            let dir = PathBuf::from("/tmp").join(format!("cq-chain-{tag}-{unique}"));
            let state = dir.join("state/crystalline");
            std::fs::create_dir_all(&state).unwrap();
            std::fs::create_dir_all(dir.join("config")).unwrap();
            std::fs::create_dir_all(dir.join("cache")).unwrap();

            let sock = state.join("service.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            let record = json!({
                "pid": std::process::id(),
                "socket_path": sock.display().to_string(),
                "version": env!("CARGO_PKG_VERSION"),
                "started_at": "2026-08-27T00:00:00Z",
            });
            std::fs::write(state.join("service.json"), record.to_string()).unwrap();

            let holder = json!({
                "v": 1,
                "ok": true,
                "data": { "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION") },
            });
            let (tx, requests) = channel();
            std::thread::spawn(move || {
                let mut envelopes = envelopes.into_iter().peekable();
                while envelopes.peek().is_some() {
                    let Ok((stream, _)) = listener.accept() else {
                        return;
                    };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut mode = String::new();
                    let mut line = String::new();
                    if reader.read_line(&mut mode).is_err() || reader.read_line(&mut line).is_err()
                    {
                        return;
                    }
                    let request = serde_json::from_str::<Value>(line.trim()).ok();
                    let mut write = stream;
                    if request.as_ref().is_some_and(|r| r["cmd"] == "holder") {
                        let _ = writeln!(write, "{holder}");
                        let _ = write.flush();
                        continue;
                    }
                    if let Some(request) = request {
                        let _ = tx.send(request);
                    }
                    let envelope = envelopes.next().unwrap();
                    let _ = writeln!(write, "{envelope}");
                    let _ = write.flush();
                }
            });
            Daemon { dir, requests }
        }

        /// Run the real binary against this daemon and return its stdout.
        fn run(&self, args: &[&str]) -> String {
            let out = self.invoke(args);
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        }

        /// The same, for a command this daemon refuses: returns its stderr.
        fn run_failing(&self, args: &[&str]) -> String {
            let out = self.invoke(args);
            assert!(!out.status.success(), "{out:?}");
            String::from_utf8(out.stderr).unwrap()
        }

        fn invoke(&self, args: &[&str]) -> std::process::Output {
            let mut cmd = crate::common::crystalline();
            cmd.env("HOME", &self.dir)
                .env("XDG_CONFIG_HOME", self.dir.join("config"))
                .env("XDG_STATE_HOME", self.dir.join("state"))
                .env("XDG_CACHE_HOME", self.dir.join("cache"))
                .env("CRYSTALLINE_SERVICE_HTTP", "false")
                // Belt and suspenders: every command this mock daemon serves
                // answers over the ctl socket before the CLI ever opens an
                // engine, so nothing here should reach a credential store at
                // all - but a future command that fell through to the
                // standalone path must not silently regain a real keychain
                // touch.
                .env("CRYSTALLINE_TEST_NO_KEYCHAIN", "1")
                .args(args);
            cmd.output().unwrap()
        }

        /// The single ctl command the CLI sent.
        fn request(&self) -> Value {
            self.requests
                .recv_timeout(Duration::from_secs(30))
                .expect("the CLI sent a ctl command")
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Comparing a draft in conflict with `origin diff --path` ends with the
    /// resolve line, which carries the team side's digest so the resolve is
    /// checked against what she compared.
    #[test]
    fn origin_diff_of_a_draft_conflict_names_the_team_side_to_resolve_against() {
        let daemon = Daemon::answering(
            "diff-draft-conflict",
            json!({
                "changes": [{
                    "path": "plan.md",
                    "kind": "modified",
                    "base": "bob's first line\n",
                    "current": "her first line\n",
                }],
                "draft_conflict": {
                    "id": "d7ffdbcd",
                    "path": "plan.md",
                    "kind": "EditEdit",
                    "draft": true,
                    "upstream_sha256": "e8871fd4",
                },
            }),
        );
        let out = daemon.run(&["origin", "diff", "team", "--path", "plan.md"]);
        assert!(
            out.contains(
                "Your draft does not fit the team's text. To settle it against the team's text \
                 as it is now: crystalline origin resolve team plan.md --keep mine|theirs, or \
                 --content-file <f>, with --expect-upstream e8871fd4"
            ),
            "{out}"
        );
    }

    #[test]
    fn share_with_a_proposal_number_amends_that_layer_and_names_the_chain() {
        let daemon = Daemon::answering(
            "amend",
            json!({
                "outcome": "updated",
                "proposal": {
                    "number": 6,
                    "url": "https://github.test/acme/brand/pull/6",
                    "summary": "3 engrams refined",
                    "added": [], "updated": ["notes/a.md"], "deleted": [],
                    "skipped_large": [],
                    "stack_number": 42,
                    "stack_position": [2, 3],
                },
            }),
        );
        let out = daemon.run(&["origin", "share", "brand", "--proposal", "6"]);
        let request = daemon.request();
        assert_eq!(request["cmd"], "origin_share");
        assert_eq!(request["proposal"], 6);
        assert!(out.contains("Updated proposal #6"), "{out}");
        assert!(
            out.contains("proposal #6, layer 2 of 3 on stack #42"),
            "{out}"
        );
    }

    /// `--file` is repeatable and every path reaches the daemon in order: a
    /// share of some of the delta is the caller's list, not a flag the CLI
    /// interprets. A share with no `--file` sends no list at all, which is a
    /// different answer from an empty one - the whole delta rather than
    /// nothing - and both halves are pinned here because the CLI is where
    /// they could be conflated.
    #[test]
    fn share_with_files_carries_each_one_and_without_them_carries_none() {
        let outcome = || {
            json!({
                "outcome": "proposed",
                "url": "https://github.test/acme/brand/pull/8",
                "number": 8,
                "branch": "crystalline/brand-8",
                "summary": "2 engrams added",
                "added": ["notes/a.md"], "updated": [], "deleted": [],
                "skipped_large": [],
            })
        };
        let daemon = Daemon::answering("files", outcome());
        daemon.run(&[
            "origin",
            "share",
            "brand",
            "--file",
            "notes/a.md",
            "--file",
            "guides/g.md",
        ]);
        let request = daemon.request();
        assert_eq!(request["cmd"], "origin_share");
        assert_eq!(request["files"], json!(["notes/a.md", "guides/g.md"]));

        let plain = Daemon::answering("nofiles", outcome());
        plain.run(&["origin", "share", "brand"]);
        assert!(
            plain.request()["files"].is_null(),
            "no --file is the whole delta, never a selection of nothing"
        );
    }

    #[test]
    fn a_plain_share_stacks_a_new_layer_and_says_the_link_is_pending() {
        let daemon = Daemon::answering(
            "stack",
            json!({
                "outcome": "proposed",
                "url": "https://github.test/acme/brand/pull/8",
                "number": 8,
                "branch": "crystalline/brand-8",
                "summary": "2 engrams added",
                "added": ["notes/b.md"], "updated": [], "deleted": [],
                "skipped_large": [],
                // The chain exists; the call that groups it on the forge did
                // not land, so there is no stack number to name.
                "stack_number": Value::Null,
                "stack_position": [2, 2],
            }),
        );
        let out = daemon.run(&["origin", "share", "brand"]);
        let request = daemon.request();
        assert!(request["proposal"].is_null(), "{request}");
        assert!(
            out.contains("proposal #8, layer 2 of 2 (stack link pending)"),
            "{out}"
        );
        assert!(!out.contains("stack #"), "{out}");
    }

    #[test]
    fn a_lone_open_proposal_is_rendered_without_any_layer_framing() {
        let daemon = Daemon::answering(
            "lone",
            json!({
                "outcome": "proposed",
                "url": "https://github.test/acme/brand/pull/8",
                "number": 8,
                "branch": "crystalline/brand-8",
                "summary": "2 engrams added",
                "added": ["notes/b.md"], "updated": [], "deleted": [],
                "skipped_large": [],
                "stack_number": 42,
                "stack_position": [1, 1],
            }),
        );
        let out = daemon.run(&["origin", "share", "brand"]);
        assert!(out.contains("Opened proposal:"), "{out}");
        assert!(!out.contains("layer"), "{out}");
        assert!(!out.contains("stack"), "{out}");
    }

    #[test]
    fn refreshed_folder_indexes_get_one_line_and_stay_out_of_the_counts() {
        let daemon = Daemon::answering(
            "indexes",
            json!({
                "outcome": "proposed",
                "url": "https://github.test/acme/brand/pull/9",
                "number": 9,
                "branch": "crystalline/brand-9",
                "summary": "Shares 1 new engram.",
                "added": ["notes/b.md", "index.md"],
                "updated": ["notes/index.md"],
                "deleted": [],
                "skipped_large": [],
                "stack_number": Value::Null,
                "stack_position": Value::Null,
            }),
        );
        let out = daemon.run(&["origin", "share", "brand"]);
        // The counts are about the engram; the listings that rode along with
        // it say so once, underneath, and never inflate the numbers a reader
        // recognizes their own work in.
        assert!(out.contains("1 added, 0 updated, 0 deleted"), "{out}");
        assert!(out.contains("also refreshes 2 folder indexes"), "{out}");
    }

    #[test]
    fn a_share_with_no_refreshed_indexes_says_nothing_about_them() {
        let daemon = Daemon::answering(
            "plain",
            json!({
                "outcome": "proposed",
                "url": "https://github.test/acme/brand/pull/9",
                "number": 9,
                "branch": "crystalline/brand-9",
                "summary": "Shares 1 new engram.",
                "added": ["notes/b.md"], "updated": [], "deleted": [],
                "skipped_large": [],
                "stack_number": Value::Null,
                "stack_position": Value::Null,
            }),
        );
        let out = daemon.run(&["origin", "share", "brand"]);
        assert!(out.contains("1 added, 0 updated, 0 deleted"), "{out}");
        assert!(!out.contains("folder index"), "{out}");
    }

    #[test]
    fn withdraw_names_the_repaired_chain_and_what_it_could_not_restore() {
        let daemon = Daemon::answering(
            "repaired",
            json!({
                "number": 7,
                "closed": true,
                "status": "withdrawn",
                "restored": ["notes/a.md"],
                "deleted": [],
                "skipped_diverged": [],
                "skipped_reverts": ["notes/d.md"],
                "skipped_reflection": ["reflections/e.md"],
                "repaired": true,
                "restacked": 43,
            }),
        );
        let out = daemon.run(&["origin", "withdraw", "brand", "--proposal", "7", "--revert"]);
        assert!(out.contains("Withdrew proposal #7"), "{out}");
        assert!(out.contains("stack repaired; now stack #43"), "{out}");
        assert!(
            out.contains("could not restore (no reachable copy): notes/d.md"),
            "{out}"
        );
        assert!(
            out.contains("left alone (in the Reflection folder): reflections/e.md"),
            "{out}"
        );
    }

    #[test]
    fn withdrawing_down_to_one_survivor_says_the_stack_dissolved() {
        let daemon = Daemon::answering(
            "dissolved",
            json!({
                "number": 7,
                "closed": true,
                "status": "withdrawn",
                "restored": [], "deleted": [], "skipped_diverged": [],
                "skipped_reverts": [],
                "repaired": true,
                "restacked": Value::Null,
            }),
        );
        let out = daemon.run(&["origin", "withdraw", "brand", "--proposal", "7"]);
        assert!(out.contains("stack dissolved"), "{out}");
        assert!(!out.contains("now stack"), "{out}");
    }

    /// `origin diff` is one ctl round trip: `origin_changes` with no `path`
    /// and `sides: true` (a diff always wants both texts), and `--json`
    /// prints exactly what the daemon answered.
    #[test]
    fn diff_over_the_daemon_sends_domain_and_sides_and_prints_the_answer() {
        let daemon = Daemon::answering(
            "diff",
            json!({
                "domain": "brand",
                "mode": "team",
                "changes": [
                    {
                        "path": "notes/a.md",
                        "kind": "modified",
                        "sha": "deadbeef",
                        "size_before": 10,
                        "size_after": 12,
                        "binary": false,
                        "engram": true,
                        "base": "old text\n",
                        "current": "new text\n",
                        "too_large": false,
                    }
                ],
                "skipped_large": [],
            }),
        );
        let out = daemon.run(&["--json", "origin", "diff", "brand"]);
        let request = daemon.request();
        assert_eq!(request["cmd"], "origin_changes");
        assert_eq!(request["domain"], "brand");
        assert!(request["path"].is_null(), "{request}");
        assert_eq!(request["sides"], true);
        assert!(out.contains("\"mode\":\"team\""), "{out}");
        assert!(out.contains("\"path\":\"notes/a.md\""), "{out}");
        assert!(out.contains("\"current\":\"new text\\n\""), "{out}");
    }

    /// `origin discard` is two ctl round trips over two separate
    /// connections: the preview (`origin_changes`, no `path`, `sides:
    /// false`) and then the discard itself (`origin_discard`, carrying the
    /// digest the preview answered for the named path). `--json` prints
    /// exactly the daemon's discard report.
    #[test]
    fn discard_over_the_daemon_previews_then_posts_the_previewed_digest() {
        let daemon = Daemon::serving_sequence(
            "discard",
            vec![
                json!({ "v": 1, "ok": true, "data": {
                    "domain": "brand",
                    "mode": "team",
                    "changes": [
                        {
                            "path": "a.md",
                            "kind": "modified",
                            "sha": "cafefeed",
                            "size_before": 5,
                            "size_after": 7,
                            "binary": false,
                            "engram": true,
                        }
                    ],
                    "skipped_large": [],
                }}),
                json!({ "v": 1, "ok": true, "data": {
                    "domain": "brand",
                    "restored": ["a.md"],
                    "deleted": [],
                    "cleared": [],
                    "refused": [],
                    "reindexed": 1,
                }}),
            ],
        );
        let out = daemon.run(&[
            "--json", "origin", "discard", "brand", "--path", "a.md", "--yes",
        ]);
        let preview_request = daemon.request();
        assert_eq!(preview_request["cmd"], "origin_changes");
        assert_eq!(preview_request["domain"], "brand");
        assert!(preview_request["path"].is_null(), "{preview_request}");
        assert_eq!(preview_request["sides"], false);

        let discard_request = daemon.request();
        assert_eq!(discard_request["cmd"], "origin_discard");
        assert_eq!(discard_request["domain"], "brand");
        assert_eq!(
            discard_request["targets"],
            json!([{ "path": "a.md", "sha": "cafefeed" }])
        );
        assert!(out.contains("\"restored\":[\"a.md\"]"), "{out}");
    }

    /// A path named twice on the command line is one target, pinned where
    /// the duplicate would otherwise be visible: the request the stand-in
    /// daemon records. A stdout assertion cannot pin this reliably (the
    /// engine's changed-since guard refuses a second, now-stale copy of the
    /// same target after the first one restores the file, so `restored:
    /// alpha.md` prints once either way); the posted `targets` array is the
    /// only place the duplicate would actually show up before the dedupe.
    #[test]
    fn discard_over_the_daemon_posts_one_target_for_a_path_named_twice() {
        let daemon = Daemon::serving_sequence(
            "discard-dup",
            vec![
                json!({ "v": 1, "ok": true, "data": {
                    "domain": "brand",
                    "mode": "team",
                    "changes": [
                        {
                            "path": "a.md",
                            "kind": "modified",
                            "sha": "cafefeed",
                            "size_before": 5,
                            "size_after": 7,
                            "binary": false,
                            "engram": true,
                        }
                    ],
                    "skipped_large": [],
                }}),
                json!({ "v": 1, "ok": true, "data": {
                    "domain": "brand",
                    "restored": ["a.md"],
                    "deleted": [],
                    "cleared": [],
                    "refused": [],
                    "reindexed": 1,
                }}),
            ],
        );
        daemon.run(&[
            "--json", "origin", "discard", "brand", "--path", "a.md", "--path", "a.md", "--yes",
        ]);
        // The preview.
        daemon.request();
        let discard_request = daemon.request();
        assert_eq!(discard_request["cmd"], "origin_discard");
        assert_eq!(
            discard_request["targets"],
            json!([{ "path": "a.md", "sha": "cafefeed" }]),
            "a.md named twice must still post as one target"
        );
    }

    /// The status payload for a domain: `open` open proposals in chain order
    /// plus whatever chain state the test is about.
    fn status_payload(open: Vec<Value>, wedged: Vec<u64>, repair: bool, link: bool) -> Value {
        json!({
            "connection": { "connected": true, "user": "octocat", "token_store": "keychain" },
            "domains": [{
                "domain": "brand",
                "repo": "acme/brand-knowledge",
                "branch": "main",
                "base_commit": "abc123",
                "behind": false,
                "local_changes": 2,
                "skipped_large": [],
                "open_proposals": open,
                "declined_proposals": [{
                    "number": 7, "title": "Declined work",
                    "url": "https://github.test/acme/brand/pull/7",
                }],
                "conflicts": [],
                "last_checked": Value::Null,
                "probe_error": Value::Null,
                "stack_number": 42,
                "stack_wedged": wedged,
                "repair_pending": repair,
                "stack_link_pending": link,
            }],
            "errors": [],
        })
    }

    fn open_proposal(number: u64, title: &str) -> Value {
        json!({
            "number": number,
            "title": title,
            "url": format!("https://github.test/acme/brand/pull/{number}"),
            "status": "open",
        })
    }

    #[test]
    fn status_renders_the_chain_bottom_up_with_its_debts() {
        let daemon = Daemon::answering(
            "status-chain",
            status_payload(
                vec![
                    open_proposal(3, "Bottom layer"),
                    open_proposal(8, "Middle layer"),
                    open_proposal(9, "Top layer"),
                ],
                vec![7],
                true,
                true,
            ),
        );
        let out = daemon.run(&["origin", "status"]);
        assert!(out.contains("stack #42: 3 layers"), "{out}");
        assert!(out.contains("layer 1: open proposal #3"), "{out}");
        assert!(out.contains("layer 3: open proposal #9"), "{out}");
        assert!(
            out.contains("stack wedged by #7 - withdraw it or share to repair"),
            "{out}"
        );
        assert!(
            out.contains("repair pending - the next share or withdraw finishes it"),
            "{out}"
        );
        assert!(
            out.contains("stack link pending - a share or status with connection retries it"),
            "{out}"
        );
    }

    #[test]
    fn status_names_no_stack_for_a_chain_the_forge_holds_none_of() {
        let mut payload = status_payload(
            vec![
                open_proposal(3, "Bottom layer"),
                open_proposal(8, "Top layer"),
            ],
            vec![],
            false,
            true,
        );
        payload["domains"][0]["stack_number"] = Value::Null;
        let daemon = Daemon::answering("status-unlinked", payload);
        let out = daemon.run(&["origin", "status"]);
        assert!(out.contains("layer 2: open proposal #8"), "{out}");
        assert!(!out.contains("stack #"), "{out}");
    }

    #[test]
    fn status_leaves_a_single_open_proposal_unframed_and_quiet() {
        let daemon = Daemon::answering(
            "status-lone",
            status_payload(vec![open_proposal(3, "Only work")], vec![], false, false),
        );
        let out = daemon.run(&["origin", "status"]);
        assert!(out.contains("open proposal #3: Only work"), "{out}");
        assert!(!out.contains("layer"), "{out}");
        assert!(!out.contains("wedged"), "{out}");
        assert!(!out.contains("pending"), "{out}");
        assert!(
            !out.contains("personal"),
            "an instance-mode status says nothing about a personal identity: {out}"
        );
    }

    /// In personal mode the connection line only names the credential that
    /// READS; the line under it names the identity this caller's own share
    /// would go out as.
    #[test]
    fn status_names_the_personal_identity_a_share_would_go_out_as() {
        let mut payload = status_payload(vec![open_proposal(3, "Only work")], vec![], false, false);
        payload["connection"]["share_identity"] = json!("personal");
        payload["connection"]["owner_identity"] =
            json!({ "account": "owner", "connected": true, "user": "alice-gh" });
        let daemon = Daemon::answering("status-personal", payload);
        let out = daemon.run(&["origin", "status"]);
        assert!(out.contains("GitHub: connected as octocat"), "{out}");
        assert!(out.contains("sharing as @alice-gh (personal)"), "{out}");
    }

    /// The same instance, with nothing connected for this caller: the refusal
    /// their next share would get, said before they hit it, with the command
    /// that fixes it.
    #[test]
    fn status_teaches_the_connect_command_when_no_personal_identity_is_connected() {
        let mut payload = status_payload(vec![], vec![], false, false);
        payload["connection"]["share_identity"] = json!("personal");
        payload["connection"]["owner_identity"] =
            json!({ "account": "owner", "connected": false, "user": Value::Null });
        let daemon = Daemon::answering("status-unconnected", payload);
        let out = daemon.run(&["origin", "status"]);
        assert!(
            out.contains(
                "no personal GitHub identity connected - run: crystalline connect github --personal"
            ),
            "{out}"
        );
    }

    /// A chain whose layers belong to different people says so, layer by
    /// layer; a proposal that recorded no author reads exactly as it always
    /// did.
    #[test]
    fn status_names_each_layers_author_where_one_was_recorded() {
        let mut alice = open_proposal(3, "Bottom layer");
        alice["author_login"] = json!("alice-gh");
        let mut payload = status_payload(
            vec![alice, open_proposal(8, "Top layer")],
            vec![],
            false,
            false,
        );
        payload["domains"][0]["declined_proposals"] = json!([{
            "number": 7, "title": "Declined work",
            "url": "https://github.test/acme/brand/pull/7",
            "author_login": "carol-gh",
        }]);
        let daemon = Daemon::answering("status-authors", payload);
        let out = daemon.run(&["origin", "status"]);
        assert!(
            out.contains("layer 1: open proposal #3 by @alice-gh: Bottom layer"),
            "{out}"
        );
        assert!(
            out.contains("layer 2: open proposal #8: Top layer"),
            "a layer with no recorded author reads as it always did: {out}"
        );
        assert!(
            out.contains("declined proposal #7 by @carol-gh: Declined work"),
            "{out}"
        );
    }

    /// The engine's teaching refusals reach the caller word for word: the CLI
    /// renders a ctl error as plain text, so the text the engine chose is the
    /// text a person reads. Pinned here in full, because these words are the
    /// whole feature for someone whose share just stopped working.
    #[test]
    fn a_refused_share_reaches_the_caller_word_for_word() {
        let refusal = "This instance shares with personal GitHub identities. Connect yours in \
                       Fluid (profile > GitHub identity) or run 'crystalline connect github \
                       --personal', then share again.";
        let daemon = Daemon::refusing("share-refused", refusal);
        let err = daemon.run_failing(&["origin", "share", "brand"]);
        assert!(err.contains(refusal), "{err}");
    }

    // --- a draft's conflict, as the engine answers it ----------------------------

    /// One draft conflict as status, update and the share list it: the engine's
    /// `draft_conflicts_json` shape.
    fn draft_conflict(path: &str, kind: &str) -> Value {
        json!({
            "id": "d1234567",
            "path": path,
            "kind": kind,
            "draft": true,
            "moved_from": Value::Null,
            "other": Value::Null,
            "file": false,
        })
    }

    /// An update of `brand` with `conflicts` and `drafts_merged` as given.
    fn update_payload(up_to_date: bool, conflicts: Vec<Value>, merged: Vec<&str>) -> Value {
        json!({
            "domains": [{
                "domain": "brand",
                "up_to_date": up_to_date,
                "applied": if up_to_date { json!([]) } else { json!(["notes/plan.md"]) },
                "merged": [],
                "conflicts": conflicts,
                "proposals": [],
                "skipped_large": [],
                "re_baselined": false,
                "open_proposals": [],
                "drafts_merged": merged,
            }],
            "errors": [],
        })
    }

    #[test]
    fn origin_status_prints_the_unresolved_draft() {
        let mut deck = draft_conflict("assets/deck.png", "EditEdit");
        deck["file"] = json!(true);
        let mut payload = status_payload(vec![], vec![], false, false);
        payload["domains"][0]["conflicts"] = json!([
            {
                "id": "0a1b2c3d", "path": "folder.md", "kind": "EditEdit",
                "base_commit": "abc123", "upstream_commit": "def456",
                "detected_at": "2026-11-09T10:00:00Z",
            },
            draft_conflict("notes/plan.md", "EditEdit"),
            deck,
        ]);
        payload["domains"][0]["drafts_merged"] = json!(["notes/other.md"]);
        payload["domains"][0]["conflicts_unreadable_reason"] =
            json!("The record of where your draft of x.md started cannot be read.");
        let daemon = Daemon::answering("status-draft", payload);
        let out = daemon.run(&["origin", "status"]);
        assert!(out.contains("  unresolved conflict: folder.md\n"), "{out}");
        assert!(
            out.contains(
                "  unresolved conflict in your draft: notes/plan.md (you and the team changed \
                 the same lines)"
            ),
            "{out}"
        );
        assert!(
            out.contains("  merged into your draft: notes/other.md"),
            "{out}"
        );
        assert!(
            out.contains(
                "  unresolved conflict in your draft: assets/deck.png (you and the team both \
                 changed this file)"
            ),
            "{out}"
        );
        assert!(
            out.contains("  The record of where your draft of x.md started cannot be read."),
            "{out}"
        );
    }

    #[test]
    fn origin_update_prints_merged_into_your_draft() {
        // Up to date: the merge was a poller's, and she is still told.
        let daemon = Daemon::answering(
            "update-merged",
            update_payload(true, vec![], vec!["notes/plan.md"]),
        );
        let out = daemon.run(&["origin", "update"]);
        assert!(out.contains("brand: up to date"), "{out}");
        assert!(
            out.contains("  merged into your draft: notes/plan.md"),
            "{out}"
        );
    }

    #[test]
    fn origin_update_prints_how_to_compare_and_the_content_file_way_out() {
        let daemon = Daemon::answering(
            "update-conflict",
            update_payload(
                false,
                vec![draft_conflict("notes/plan.md", "EditEdit"), {
                    let mut taken = draft_conflict("notes/mine.md", "AddressTaken");
                    taken["other"] = json!("notes/bobs.md");
                    taken
                }],
                vec![],
            ),
        );
        let out = daemon.run(&["origin", "update"]);
        assert!(
            out.contains(
                "  conflict: notes/plan.md (compare: crystalline origin diff brand --path \
                 notes/plan.md; resolve: crystalline origin resolve brand notes/plan.md --keep \
                 mine|theirs, or --content-file <f>)"
            ),
            "{out}"
        );
        assert!(
            out.contains("you and the team changed the same lines"),
            "{out}"
        );
        // Keep mine is refused for a taken address, so it is not offered.
        assert!(
            out.contains(
                "  conflict: notes/mine.md (compare: crystalline origin diff brand --path \
                 notes/mine.md; resolve: crystalline origin resolve brand notes/mine.md --keep \
                 theirs, or --content-file <f> with another address)"
            ),
            "{out}"
        );
    }

    #[test]
    fn origin_share_prints_conflicts_pending_for_a_draft() {
        let daemon = Daemon::answering(
            "share-draft-conflict",
            json!({
                "outcome": "conflicts_pending",
                "count": 1,
                "conflicts": [draft_conflict("notes/plan.md", "EditDelete")],
            }),
        );
        let out = daemon.run(&["origin", "share", "brand"]);
        assert!(
            out.contains("Cannot share 'brand': 1 conflict needs to be resolved first."),
            "{out}"
        );
        assert!(
            out.contains(
                "  conflict: notes/plan.md (compare: crystalline origin diff brand --path \
                 notes/plan.md; resolve: crystalline origin resolve brand notes/plan.md --keep \
                 mine|theirs, or --content-file <f>)"
            ),
            "{out}"
        );
        assert!(
            out.contains("    you changed it, the team deleted it"),
            "{out}"
        );
        assert!(out.contains("Settle each one as its line says."), "{out}");
        assert!(
            out.contains("crystalline origin share brand --file <path>"),
            "{out}"
        );
    }

    #[test]
    fn origin_resolve_old_path_prints_the_draft_path() {
        let daemon = Daemon::answering(
            "resolve-move",
            json!({
                "resolved": "notes/renamed.md",
                "remaining": 0,
                "draft": true,
                "kept": "mine",
                "kept_copy": false,
            }),
        );
        let out = daemon.run(&[
            "origin",
            "resolve",
            "brand",
            "notes/plan.md",
            "--keep",
            "mine",
        ]);
        assert_eq!(daemon.request()["path"], "notes/plan.md");
        assert!(out.contains("Resolved: notes/renamed.md"), "{out}");
        assert!(
            out.contains(
                "You named notes/plan.md. Your draft is at notes/renamed.md, and this settles \
                 the whole move."
            ),
            "{out}"
        );
        assert!(
            out.contains("Your text replaces the team's when you share."),
            "{out}"
        );
    }

    #[test]
    fn origin_resolve_theirs_prints_your_text_is_gone() {
        let daemon = Daemon::answering(
            "resolve-theirs",
            json!({
                "resolved": "notes/plan.md",
                "remaining": 1,
                "draft": true,
                "kept": "theirs",
                "kept_copy": false,
            }),
        );
        let out = daemon.run(&[
            "origin",
            "resolve",
            "brand",
            "notes/plan.md",
            "--keep",
            "theirs",
        ]);
        assert!(
            out.contains("Your draft of notes/plan.md is gone. You now read the team's text."),
            "{out}"
        );
        assert!(!out.contains("kept list"), "{out}");
        assert!(out.contains("Remaining conflicts: 1"), "{out}");

        // An old draft keeps a copy, and the line says where.
        let daemon = Daemon::answering(
            "resolve-theirs-kept",
            json!({
                "resolved": "notes/plan.md",
                "remaining": null,
                "draft": true,
                "kept": "theirs",
                "kept_copy": true,
            }),
        );
        let out = daemon.run(&[
            "origin",
            "resolve",
            "brand",
            "notes/plan.md",
            "--keep",
            "theirs",
        ]);
        assert!(
            out.contains("Your draft of notes/plan.md ended. You now read the team's text.\n"),
            "{out}"
        );
        assert!(
            out.contains("A copy is kept: see crystalline kept list."),
            "{out}"
        );
        assert!(!out.contains("is gone"), "{out}");
        assert!(
            out.contains(
                "The number of conflicts left could not be read. Run: crystalline origin status \
                 --domain brand to see them."
            ),
            "{out}"
        );

        // The team side she read travels with the resolve, so a newer one is
        // refused.
        let daemon = Daemon::answering(
            "resolve-expect-upstream",
            json!({ "resolved": "plan.md", "remaining": 0, "draft": true, "kept": "mine" }),
        );
        daemon.run(&[
            "origin",
            "resolve",
            "team",
            "plan.md",
            "--keep",
            "mine",
            "--expect-upstream",
            "abc123",
        ]);
        let sent = daemon.request();
        assert_eq!(sent["cmd"], "origin_resolve", "{sent}");
        assert_eq!(sent["expected_upstream_sha256"], "abc123", "{sent}");

        // A file: the team's file, and where her bytes are kept.
        let daemon = Daemon::answering(
            "resolve-theirs-file",
            json!({
                "resolved": "assets/deck.png",
                "remaining": 0,
                "draft": true,
                "file": true,
                "kept": "theirs",
                "kept_copy": true,
                "kept_file": "/home/me/kept/team/draft/owner/engram/assets/deck.png.20261015T080000Z.png",
            }),
        );
        let out = daemon.run(&[
            "origin",
            "resolve",
            "brand",
            "assets/deck.png",
            "--keep",
            "theirs",
        ]);
        assert!(
            out.contains("Your draft of assets/deck.png ended. You now read the team's file."),
            "{out}"
        );
        assert!(
            out.contains(
                "A copy is kept at /home/me/kept/team/draft/owner/engram/assets/deck.png.20261015T080000Z.png: see crystalline kept \
                 list."
            ),
            "{out}"
        );
    }
}
