//! Integration tests for `crystalline install` / `crystalline uninstall`,
//! spawning the real `crystalline` binary. Every scenario needs control over
//! the harness paths (`~/.claude`, `~/.codex`, `~/.agents`, `~/.copilot`),
//! reachable only through `HOME` and the XDG base directories, so the same
//! isolation technique `crates/cli/tests/setup/hook.rs` uses applies here: the
//! environment is set per child with `assert_cmd`'s `.env`, never a
//! process-global `std::env::set_var`.
//!
//! The harness CLIs (`claude`, `codex`, `copilot`) are never the real tools.
//! Each test that exercises MCP registration drops a tiny shell shim into a
//! bin folder, makes it executable, points the child's `PATH` at that folder
//! alone and reads back the log of arguments the shim was called with. A shim
//! exits 1 for `mcp get` (so the install always proceeds to `mcp add`) and 0
//! for everything else. The missing-CLI test points `PATH` at an empty folder
//! so no shim is found at all.
//!
//! Unix-only: `etcetera`'s base-directory resolution on Windows does not
//! honor these variables the way the XDG strategy the isolation relies on
//! does, and the shims are shell scripts.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::{Value, json};

fn bin() -> Command {
    crate::common::crystalline()
}

/// Redirect `HOME` and the XDG base directories into `home` and point `PATH`
/// at `bin_dir` alone, so both the harness config the command writes and the
/// harness CLI it shells out to are fully under the test's control.
fn install_cmd(home: &Path, bin_dir: &Path) -> Command {
    let mut cmd = bin();
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        // A developer machine's own Copilot home must never leak into a
        // test's path resolution.
        .env_remove("COPILOT_HOME")
        .env("PATH", bin_dir);
    cmd
}

/// Create an executable shim named `name` in `bin_dir` that appends its
/// arguments to `log` and exits 1 for `mcp get`, 0 otherwise. Mirrors what a
/// real `claude`/`codex` would answer for a not-yet-registered server.
fn write_shim(bin_dir: &Path, name: &str, log: &Path) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = mcp ] && [ \"$2\" = get ]; then\n  exit 1\nfi\nexit 0\n",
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

/// The Claude Code user-scope settings file under an isolated `home`.
fn claude_settings(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

/// A managed skill's SKILL.md under a Claude Code skills folder.
fn claude_skill(home: &Path, name: &str) -> PathBuf {
    home.join(".claude")
        .join("skills")
        .join(name)
        .join("SKILL.md")
}

/// Parse a JSON file into a value.
fn read_json(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

// --- repairing an existing registration --------------------------------------
//
// A rerun used to stop at "already registered" and never look inside, so a
// machine installed before `--harness` existed would have kept a flagless
// entry for ever and its sessions would have been served the skill surface and
// a second copy of the routing block. These four tests cover what a rerun now
// does with each shape it can find.

/// A shim that answers `mcp get` on stdout with a stored entry, in the exact
/// prose `claude mcp get` prints (measured against `claude` 2.1.228), so the
/// repair path runs end to end against something shaped like the real thing.
///
/// The body is emitted with `printf`, which is a shell builtin, because the
/// child's `PATH` is the shim folder alone: a heredoc through `cat` finds no
/// `cat` and silently produces an empty read-back.
fn write_get_shim(bin_dir: &Path, name: &str, log: &Path, get_stdout: &str) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = mcp ] && [ \"$2\" = get ]; then\n  printf '%b' '{}'\n  exit 0\nfi\nexit 0\n",
        log.display(),
        get_stdout
    );
    let path = bin_dir.join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A `claude mcp get` body for a stored entry, with the newlines left as
/// `printf '%b'` escapes so the whole thing is one shell-quoted argument.
fn get_output(scope: &str, command: &str, args: &str) -> String {
    format!(
        "crystalline:\\n  Scope: {scope}\\n  Status: connected\\n  Type: stdio\\n  Command: {command}\\n  Args: {args}\\n  Environment:\\n"
    )
}

#[test]
fn a_registration_predating_the_harness_flag_is_repaired_in_place() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_get_shim(
        &bin_dir,
        "claude",
        &log,
        &get_output(
            "User config (available in all your projects)",
            "crystalline",
            "mcp",
        ),
    );

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("re-registered"), "{stdout}");

    let logged = read_log(&log);
    assert!(
        logged.contains("mcp remove crystalline --scope user"),
        "the removal names the scope it read back, so nothing migrates: {logged}"
    );
    assert!(
        logged
            .contains("mcp add crystalline --scope user -- crystalline mcp --harness claude-code"),
        "and the new entry carries the flag: {logged}"
    );
}

#[test]
fn a_registration_that_already_carries_the_flag_is_left_untouched() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_get_shim(
        &bin_dir,
        "claude",
        &log,
        &get_output(
            "User config (available in all your projects)",
            "crystalline",
            "mcp --harness claude-code",
        ),
    );

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("already registered"),
        "rerunning leaves what is already correct untouched"
    );
    let logged = read_log(&log);
    assert!(
        !logged.contains("mcp remove"),
        "nothing was removed: {logged}"
    );
    assert!(
        !logged.contains("mcp add"),
        "nothing was re-added: {logged}"
    );
}

#[test]
fn a_hand_edited_registration_is_reported_and_never_removed() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    // Somebody's own wrapper. Overwriting it to deliver a context
    // optimisation would be its own defect.
    write_get_shim(
        &bin_dir,
        "claude",
        &log,
        &get_output(
            "User config (available in all your projects)",
            "/opt/bin/crystalline",
            "mcp --read-only",
        ),
    );

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("left as it is"), "{stdout}");
    assert!(
        stdout.contains(
            "claude mcp add crystalline --scope user -- crystalline mcp --harness claude-code"
        ),
        "with the command the user can run themselves: {stdout}"
    );
    assert!(
        !read_log(&log).contains("mcp remove"),
        "a customised entry is never removed"
    );
}

/// The arm where the user momentarily has no registration at all, which is
/// the state most worth exercising end to end. The shim accepts the remove and
/// then refuses the add, exactly as a CLI that broke between the two calls
/// would.
#[test]
fn a_repair_whose_add_fails_says_there_is_no_registration_right_now() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = mcp ] && [ \"$2\" = get ]; then\n  printf '%b' '{}'\n  exit 0\nfi\nif [ \"$1\" = mcp ] && [ \"$2\" = add ]; then\n  exit 1\nfi\nexit 0\n",
        log.display(),
        get_output(
            "User config (available in all your projects)",
            "crystalline",
            "mcp",
        )
    );
    let path = bin_dir.join("claude");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "a failed MCP registration is never fatal to the install"
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("no registration right now"),
        "the user has to learn their working entry is gone: {stdout}"
    );
    assert!(
        stdout.contains(
            "claude mcp add crystalline --scope user -- crystalline mcp --harness claude-code"
        ),
        "with the plain add, which now succeeds because the remove already \
         emptied the name: {stdout}"
    );
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp remove crystalline --scope user"),
        "{logged}"
    );
    assert!(logged.contains("mcp add crystalline"), "{logged}");
}

/// An entry carrying the user's own environment block is never repaired: the
/// repair is remove-then-add and the add carries no `-e` pairs, so it would
/// delete the environment with no message. The shape comes from live `claude
/// mcp get` output.
#[test]
fn an_entry_carrying_an_environment_block_is_left_alone() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    let body = format!(
        "{}    CRYSTALLINE_SKILLS_SERVE=true\\n    FOO=bar\\n",
        get_output(
            "User config (available in all your projects)",
            "crystalline",
            "mcp",
        )
    );
    write_get_shim(&bin_dir, "claude", &log, &body);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("left as it is"), "{stdout}");
    assert!(
        stdout.contains("mcp remove crystalline --scope user && claude mcp add"),
        "and the printed command removes first, because a same-name add is \
         refused: {stdout}"
    );
    assert!(
        !read_log(&log).contains("mcp remove"),
        "the user's environment is never destroyed to deliver a context optimisation"
    );
}

#[test]
fn an_unreadable_read_back_leaves_the_entry_alone() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    // `mcp get` succeeds but prints something this binary cannot parse: a
    // future format, a localized build, anything. A repair that cannot read
    // what it is repairing must not act.
    write_get_shim(
        &bin_dir,
        "claude",
        &log,
        "crystalline: registered, somehow\\n",
    );

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("left as it is"),
        "an unparseable read-back reports rather than acts"
    );
    assert!(
        !read_log(&log).contains("mcp remove"),
        "and above all never removes"
    );
}

#[test]
fn install_into_an_empty_home_writes_the_exact_managed_shape() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success(), "install must succeed");

    let settings = read_json(&claude_settings(&home));
    let expected = json!({
        "hooks": {
            "SessionStart": [
                {
                    "matcher": "startup|clear|compact",
                    "hooks": [ { "type": "command", "command": "crystalline prompt system --harness claude-code", "timeout": 10 } ]
                }
            ],
            "Stop": [
                {
                    "hooks": [ { "type": "command", "command": "crystalline hook stop --harness claude-code", "timeout": 10 } ]
                }
            ],
            "UserPromptSubmit": [
                {
                    "hooks": [ { "type": "command", "command": "crystalline hook prompt --harness claude-code", "timeout": 5 } ]
                }
            ],
            "SubagentStart": [
                {
                    "hooks": [ { "type": "command", "command": "crystalline hook stop --harness claude-code", "timeout": 5 } ]
                }
            ]
        }
    });
    assert_eq!(settings, expected, "settings.json managed shape");

    // The MCP shim was asked to register the server, at user scope.
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp get crystalline"),
        "get first: {logged}"
    );
    assert!(
        logged
            .contains("mcp add crystalline --scope user -- crystalline mcp --harness claude-code"),
        "add at user scope, with the command after a separator and the harness \
         named so the server can resolve its own skill surface: {logged}"
    );

    // All six managed skills land, and only those six.
    for name in [
        "crystalline-routing",
        "crystalline-capture",
        "crystalline-schema",
        "crystalline-collaboration",
        "crystalline-provisioning",
        "crystalline-presentation",
    ] {
        assert!(claude_skill(&home, name).exists(), "skill {name} installed");
    }
    assert!(
        !claude_skill(&home, "crystalline-intelligence").exists(),
        "crystalline-intelligence is Desktop-only and never installed"
    );
}

#[test]
fn a_second_install_is_a_byte_identical_no_op() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    let after_first = std::fs::read(claude_settings(&home)).unwrap();

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    let after_second = std::fs::read(claude_settings(&home)).unwrap();

    assert_eq!(
        after_first, after_second,
        "a re-run must not rewrite the settings file"
    );
}

#[test]
fn foreign_hooks_survive_install_and_uninstall() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    // Seed a settings file carrying a foreign hook and a foreign top-level key.
    let settings_path = claude_settings(&home);
    std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    let seeded = json!({
        "model": "opus",
        "hooks": {
            "PreToolUse": [
                { "matcher": "Bash", "hooks": [ { "type": "command", "command": "echo hi" } ] }
            ]
        }
    });
    std::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&seeded).unwrap(),
    )
    .unwrap();

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    let after_install = read_json(&settings_path);
    // Foreign data intact.
    assert_eq!(after_install["model"], "opus");
    assert_eq!(
        after_install["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "echo hi"
    );
    // Ours added.
    assert_eq!(
        after_install["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "crystalline prompt system --harness claude-code"
    );
    assert_eq!(
        after_install["hooks"]["Stop"][0]["hooks"][0]["command"],
        "crystalline hook stop --harness claude-code"
    );
    assert_eq!(
        after_install["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "crystalline hook prompt --harness claude-code"
    );

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();

    let after_uninstall = read_json(&settings_path);
    // Foreign data still intact.
    assert_eq!(after_uninstall["model"], "opus");
    assert_eq!(
        after_uninstall["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "echo hi"
    );
    // Ours gone, foreign event kept.
    assert!(
        after_uninstall["hooks"]
            .as_object()
            .unwrap()
            .get("SessionStart")
            .is_none()
    );
    assert!(
        after_uninstall["hooks"]
            .as_object()
            .unwrap()
            .get("Stop")
            .is_none()
    );
    assert!(
        after_uninstall["hooks"]
            .as_object()
            .unwrap()
            .get("UserPromptSubmit")
            .is_none()
    );
    assert!(
        after_uninstall["hooks"]
            .as_object()
            .unwrap()
            .contains_key("PreToolUse")
    );
}

/// A person's own `SubagentStart` hook rides through install and uninstall
/// untouched; ours is appended after it and removed on uninstall.
#[test]
fn the_subagent_start_hook_installs_reports_and_uninstalls_beside_a_users_own() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    let settings_path = claude_settings(&home);
    std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    let own = json!({ "hooks": [ { "type": "command", "command": "my-subagent-hook" } ] });
    std::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&json!({ "hooks": { "SubagentStart": [ own.clone() ] } }))
            .unwrap(),
    )
    .unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["hooks"]["subagent_start"], "added", "{report}");

    let human = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains("  SubagentStart hook: "), "{human}");

    let groups = read_json(&settings_path)["hooks"]["SubagentStart"].clone();
    assert_eq!(groups[0], own, "a person's own group stays first");
    assert_eq!(
        groups[1]["hooks"][0]["command"],
        "crystalline hook stop --harness claude-code"
    );

    let out = install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["hooks"]["subagent_start"], "removed", "{report}");
    assert_eq!(
        read_json(&settings_path)["hooks"]["SubagentStart"],
        json!([own]),
        "only our SubagentStart group is removed"
    );
}

/// A hand-written `SubagentStart` entry of ours in Codex's hooks file still
/// comes out on uninstall, and the report names it.
#[test]
fn codex_uninstall_removes_and_reports_a_hand_written_subagent_start_hook() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("codex.log");
    write_shim(&bin_dir, "codex", &log);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "codex", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let hooks_path = PathBuf::from(report["hooks"]["path"].as_str().unwrap());
    let mut hooks = read_json(&hooks_path);
    hooks["hooks"]["SubagentStart"] = json!([
        { "hooks": [ { "type": "command", "command": "crystalline hook stop --harness codex" } ] }
    ]);
    std::fs::write(&hooks_path, serde_json::to_string_pretty(&hooks).unwrap()).unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["uninstall", "codex", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["hooks"]["subagent_start"], "removed", "{report}");
    if hooks_path.exists() {
        let after = read_json(&hooks_path);
        assert!(after["hooks"].get("SubagentStart").is_none(), "{after}");
    }
}

/// Codex gets no `SubagentStart` entry, and its report leaves the field out.
#[test]
fn codex_install_writes_no_subagent_start_hook() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("codex.log");
    write_shim(&bin_dir, "codex", &log);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "codex", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(report["hooks"].get("subagent_start").is_none(), "{report}");
    let hooks = read_json(Path::new(report["hooks"]["path"].as_str().unwrap()));
    assert!(hooks["hooks"].get("SubagentStart").is_none(), "{hooks}");
}

#[test]
fn an_unparseable_settings_file_is_a_hard_error_and_is_left_untouched() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    let settings_path = claude_settings(&home);
    std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    std::fs::write(&settings_path, "{ this is not json").unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code", "--skip-mcp", "--skip-skills"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unparseable file aborts");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("settings.json"),
        "the error names the path: {stderr}"
    );
    // Never overwritten.
    assert_eq!(
        std::fs::read_to_string(&settings_path).unwrap(),
        "{ this is not json"
    );
}

#[test]
fn a_locally_modified_skill_is_kept_then_force_removes_it() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    // A person edits one skill by hand.
    let edited = claude_skill(&home, "crystalline-routing");
    std::fs::write(&edited, "locally changed").unwrap();

    // Plain uninstall keeps the edited skill, removes the untouched ones.
    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();
    assert!(edited.exists(), "a locally modified skill is kept");
    assert!(
        !claude_skill(&home, "crystalline-capture").exists(),
        "an untouched skill is removed"
    );

    // --force removes the edited one too.
    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code", "--force"])
        .assert()
        .success();
    assert!(!edited.exists(), "--force removes even a modified skill");
}

#[test]
fn skip_flags_leave_each_part_untouched() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args([
            "install",
            "claude-code",
            "--skip-mcp",
            "--skip-hooks",
            "--skip-skills",
        ])
        .assert()
        .success();

    assert!(
        !claude_settings(&home).exists(),
        "--skip-hooks writes no settings file"
    );
    assert!(
        !claude_skill(&home, "crystalline-routing").exists(),
        "--skip-skills copies no skill"
    );
    assert!(
        read_log(&log).is_empty(),
        "--skip-mcp shells out to nothing: {}",
        read_log(&log)
    );
}

#[test]
fn codex_writes_hooks_json_and_agents_skills_with_a_trust_notice() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("codex.log");
    write_shim(&bin_dir, "codex", &log);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "codex"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("/hooks"),
        "codex output carries the trust notice: {stdout}"
    );

    // Hooks land in ~/.codex/hooks.json.
    let hooks_json = home.join(".codex").join("hooks.json");
    let settings = read_json(&hooks_json);
    assert_eq!(
        settings["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "crystalline prompt system --harness codex"
    );
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0]["command"],
        "crystalline hook stop --harness codex"
    );
    assert_eq!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
        "crystalline hook prompt --harness codex"
    );

    // Skills land under ~/.agents/skills.
    assert!(
        home.join(".agents")
            .join("skills")
            .join("crystalline-routing")
            .join("SKILL.md")
            .exists(),
        "codex skills go to ~/.agents/skills"
    );

    // MCP registration uses codex's `--` argument separator.
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp add crystalline -- crystalline mcp --harness"),
        "codex add form: {logged}"
    );
}

/// The Copilot-owned hooks file under an isolated `home`.
fn copilot_hooks_file(home: &Path) -> PathBuf {
    home.join(".copilot").join("hooks").join("crystalline.json")
}

/// A managed skill's SKILL.md under the Copilot user skills folder.
fn copilot_skill(home: &Path, name: &str) -> PathBuf {
    home.join(".copilot")
        .join("skills")
        .join(name)
        .join("SKILL.md")
}

/// The exact managed content of the Copilot-owned hooks file: the version
/// marker, PascalCase event names (they select the snake_case payloads
/// `crystalline hook stop` already parses) and flat command entries in
/// Copilot's field spellings. The `UserPromptSubmit` entry is written too
/// (ruled 2026-09-21, forward compatibility) even though Copilot drops a
/// config-file prompt hook's output today - `crystalline doctor` is what
/// reports it as present but inert, not this shape.
fn copilot_managed_hooks() -> Value {
    json!({
        "version": 1,
        "hooks": {
            "SessionStart": [
                { "type": "command", "command": "crystalline prompt system --format copilot --harness copilot", "timeoutSec": 10 }
            ],
            "Stop": [
                { "type": "command", "command": "crystalline hook stop --harness copilot", "timeoutSec": 10 }
            ],
            "UserPromptSubmit": [
                { "type": "command", "command": "crystalline hook prompt --harness copilot", "timeoutSec": 5 }
            ]
        }
    })
}

#[test]
fn copilot_writes_an_owned_hooks_file_and_copilot_skills() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "install must succeed");

    // The owned file carries exactly the managed shape, nothing else.
    let hooks = read_json(&copilot_hooks_file(&home));
    assert_eq!(hooks, copilot_managed_hooks(), "crystalline.json shape");

    // All six managed skills land under ~/.copilot/skills.
    for name in [
        "crystalline-routing",
        "crystalline-capture",
        "crystalline-schema",
        "crystalline-collaboration",
        "crystalline-provisioning",
        "crystalline-presentation",
    ] {
        assert!(
            copilot_skill(&home, name).exists(),
            "skill {name} installed"
        );
    }

    // MCP registration uses the stdio `--` form, at user level.
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp get crystalline"),
        "get first: {logged}"
    );
    assert!(
        logged.contains("mcp add crystalline -- crystalline mcp --harness"),
        "copilot add form: {logged}"
    );
}

#[test]
fn a_second_copilot_install_is_a_byte_identical_no_op() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();
    let after_first = std::fs::read(copilot_hooks_file(&home)).unwrap();

    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();
    let after_second = std::fs::read(copilot_hooks_file(&home)).unwrap();

    assert_eq!(
        after_first, after_second,
        "a re-run must not rewrite the owned hooks file"
    );
}

#[test]
fn copilot_uninstall_deletes_an_untouched_owned_file_but_keeps_user_entries() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);

    // Round one: an untouched owned file disappears entirely, its emptied
    // hooks folder with it.
    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();
    install_cmd(&home, &bin_dir)
        .args(["uninstall", "copilot"])
        .assert()
        .success();
    assert!(
        !copilot_hooks_file(&home).exists(),
        "an untouched owned file is deleted"
    );
    assert!(
        !home.join(".copilot").join("hooks").exists(),
        "the emptied hooks folder is pruned"
    );

    // Round two: a user entry added into our file keeps it alive.
    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();
    let path = copilot_hooks_file(&home);
    let mut root = read_json(&path);
    root["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "type": "command", "command": "my-own-stop" }));
    std::fs::write(&path, serde_json::to_string_pretty(&root).unwrap()).unwrap();

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "copilot"])
        .assert()
        .success();
    let after = read_json(&path);
    assert_eq!(
        after,
        json!({
            "version": 1,
            "hooks": { "Stop": [ { "type": "command", "command": "my-own-stop" } ] }
        }),
        "only the user's entry survives"
    );
}

#[test]
fn copilot_project_scope_writes_under_dot_github() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);
    let project = work.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();

    let out = install_cmd(&home, &bin_dir)
        .current_dir(&project)
        .args(["install", "copilot", "--project"])
        .output()
        .unwrap();
    assert!(out.status.success());

    // Hooks and skills land under the project's .github, nothing in home.
    assert_eq!(
        read_json(
            &project
                .join(".github")
                .join("hooks")
                .join("crystalline.json")
        ),
        copilot_managed_hooks()
    );
    assert!(
        project
            .join(".github")
            .join("skills")
            .join("crystalline-routing")
            .join("SKILL.md")
            .exists(),
        "project skills under .github/skills"
    );
    assert!(
        !copilot_hooks_file(&home).exists(),
        "nothing is written into the user home under --project"
    );

    // Copilot has no project MCP scope and gates repository hooks and
    // skills behind folder trust; both notices are printed.
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("added globally even with --project"),
        "the user-level MCP notice is printed: {stdout}"
    );
    assert!(
        stdout.contains("trusted folder"),
        "the trust notice is printed: {stdout}"
    );
    assert!(
        read_log(&log).contains("mcp add crystalline -- crystalline mcp --harness copilot"),
        "the add form carries no scope: {}",
        read_log(&log)
    );
}

#[test]
fn copilot_home_env_var_relocates_the_user_install() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);
    let copilot_home = work.path().join("relocated-copilot");

    install_cmd(&home, &bin_dir)
        .env("COPILOT_HOME", &copilot_home)
        .args(["install", "copilot"])
        .assert()
        .success();

    assert_eq!(
        read_json(&copilot_home.join("hooks").join("crystalline.json")),
        copilot_managed_hooks(),
        "hooks land under COPILOT_HOME"
    );
    assert!(
        copilot_home
            .join("skills")
            .join("crystalline-routing")
            .join("SKILL.md")
            .exists(),
        "skills land under COPILOT_HOME"
    );
    assert!(
        !home.join(".copilot").exists(),
        "nothing is written under ~/.copilot when COPILOT_HOME is set"
    );
}

/// A `gh` shim standing in for the GitHub CLI's forwarding form: crystalline
/// invokes it as `gh copilot -- <verb args>`, so the MCP verbs arrive two
/// positions later than on the plain shim ($3/$4 instead of $1/$2). Exits 1
/// for `mcp get` like [`write_shim`], 0 otherwise.
fn write_gh_shim(bin_dir: &Path, log: &Path) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$3\" = mcp ] && [ \"$4\" = get ]; then\n  exit 1\nfi\nexit 0\n",
        log.display()
    );
    let path = bin_dir.join("gh");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn copilot_falls_back_to_gh_when_copilot_is_missing() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("gh.log");
    // Only `gh` is on the PATH, the machine the GitHub CLI installed
    // Copilot on.
    write_gh_shim(&bin_dir, &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();

    let logged = read_log(&log);
    assert!(
        logged.contains("copilot -- mcp get crystalline"),
        "the get went through gh's forwarding form: {logged}"
    );
    assert!(
        logged.contains("copilot -- mcp add crystalline -- crystalline mcp --harness copilot"),
        "the add went through gh's forwarding form: {logged}"
    );
    assert!(
        copilot_hooks_file(&home).exists(),
        "hooks still installed through the fallback"
    );
    assert!(
        copilot_skill(&home, "crystalline-routing").exists(),
        "skills still installed through the fallback"
    );
}

#[test]
fn a_missing_copilot_and_gh_print_the_plain_manual_command() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let empty_bin = work.path().join("empty-bin");
    std::fs::create_dir_all(&empty_bin).unwrap();

    let out = install_cmd(&home, &empty_bin)
        .args(["install", "copilot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "a missing harness CLI is never fatal");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("copilot mcp add crystalline -- crystalline mcp --harness copilot"),
        "the manual command shows the plain copilot form: {stdout}"
    );
    assert!(
        !stdout.contains("gh copilot"),
        "the manual command never shows the gh spelling: {stdout}"
    );
    assert!(copilot_hooks_file(&home).exists(), "hooks still written");
}

#[test]
fn copilot_prefers_the_copilot_binary_over_gh() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let copilot_log = work.path().join("copilot.log");
    let gh_log = work.path().join("gh.log");
    write_shim(&bin_dir, "copilot", &copilot_log);
    write_gh_shim(&bin_dir, &gh_log);

    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();

    assert!(
        read_log(&copilot_log).contains("mcp add crystalline -- crystalline mcp --harness copilot"),
        "the standalone binary handled the registration: {}",
        read_log(&copilot_log)
    );
    assert!(
        read_log(&gh_log).is_empty(),
        "gh is never consulted while copilot exists: {}",
        read_log(&gh_log)
    );
}

#[test]
fn project_scope_writes_relative_to_the_working_directory() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    let project = work.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();

    install_cmd(&home, &bin_dir)
        .current_dir(&project)
        .args(["install", "claude-code", "--project"])
        .assert()
        .success();

    // Settings and skills land under the project, not the home directory.
    assert!(
        project.join(".claude").join("settings.json").exists(),
        "project settings under the cwd"
    );
    assert!(
        project
            .join(".claude")
            .join("skills")
            .join("crystalline-routing")
            .join("SKILL.md")
            .exists(),
        "project skills under the cwd"
    );
    assert!(
        !claude_settings(&home).exists(),
        "nothing is written into the user home under --project"
    );
    // Claude Code project MCP scope is requested explicitly.
    assert!(
        read_log(&log).contains(
            "mcp add crystalline --scope project -- crystalline mcp --harness claude-code"
        ),
        "project scope requested: {}",
        read_log(&log)
    );
}

/// **An uninstall names the scope it removes from**, exactly as the install
/// names the scope it writes to.
///
/// The bare `claude mcp remove crystalline` this used to run takes whichever
/// scope happens to hold the name, so tearing down a project install beside a
/// user install could deregister the user's server and leave the project entry
/// standing - the removal doing the opposite of what was asked, in both
/// directions.
#[test]
fn uninstall_removes_from_the_scope_it_was_asked_for() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let user_log = work.path().join("user.log");
    write_shim(&bin_dir, "claude", &user_log);

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();
    assert!(
        read_log(&user_log).contains("mcp remove crystalline --scope user"),
        "the user uninstall names the user scope: {}",
        read_log(&user_log)
    );

    // A second shim writing its own log, so the project run is read on its
    // own rather than through what the user run left behind.
    let project = work.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let project_log = work.path().join("project.log");
    write_shim(&bin_dir, "claude", &project_log);

    install_cmd(&home, &bin_dir)
        .current_dir(&project)
        .args(["uninstall", "claude-code", "--project"])
        .assert()
        .success();
    assert!(
        read_log(&project_log).contains("mcp remove crystalline --scope project"),
        "the project uninstall names the project scope: {}",
        read_log(&project_log)
    );
}

/// The harness CLIs that register per user only take no scope, so their
/// uninstall must keep passing the bare form rather than a flag they would
/// refuse.
#[test]
fn a_scopeless_harness_uninstall_stays_scopeless() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "copilot"])
        .assert()
        .success();
    let logged = read_log(&log);
    assert!(
        logged.contains("mcp remove crystalline"),
        "the removal still runs: {logged}"
    );
    assert!(
        !logged.contains("--scope"),
        "and carries no scope Copilot has no place to put: {logged}"
    );
}

#[test]
fn a_missing_harness_cli_prints_a_manual_command_and_still_succeeds() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    // An empty bin folder: no `claude` shim on PATH at all.
    let empty_bin = work.path().join("empty-bin");
    std::fs::create_dir_all(&empty_bin).unwrap();

    let out = install_cmd(&home, &empty_bin)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success(), "a missing harness CLI is never fatal");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains(
            "claude mcp add crystalline --scope user -- crystalline mcp --harness claude-code"
        ),
        "the manual MCP command is printed: {stdout}"
    );
    // The hooks and skills still installed despite the missing CLI.
    assert!(claude_settings(&home).exists(), "hooks still written");
    assert!(
        claude_skill(&home, "crystalline-routing").exists(),
        "skills still copied"
    );
}

/// A `crystalline` shim answering `--version` with the given version string,
/// for the PATH version-skew notice. Answers all three lines the real binary
/// does (version, copyright/license, source) so the test exercises the
/// first-line rule `path_binary_notice` applies, not a single-line stand-in
/// that would pass even if that rule regressed to comparing the whole
/// answer.
fn write_version_shim(bin_dir: &Path, version: &str) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = format!(
        "#!/bin/sh\necho 'crystalline {version}'\necho 'Copyright (C) 2026 Jordi Böhme - {}'\necho '{}'\nexit 0\n",
        env!("CARGO_PKG_LICENSE"),
        env!("CARGO_PKG_REPOSITORY"),
    );
    let path = bin_dir.join("crystalline");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn an_older_crystalline_on_the_path_earns_a_version_notice() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    write_version_shim(&bin_dir, "0.0.1");

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("version 0.0.1, not this binary's"),
        "an older PATH binary must earn the skew notice: {stdout}"
    );
}

#[test]
fn a_matching_crystalline_on_the_path_earns_no_version_notice() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    write_version_shim(&bin_dir, env!("CARGO_PKG_VERSION"));

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        !stdout.contains("from your PATH"),
        "a matching PATH binary must stay quiet: {stdout}"
    );
}

#[test]
fn install_into_an_empty_home_prints_the_no_domains_notice() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("No domains registered yet. Create one with: crystalline domain add"),
        "a domain-less install points at domain add: {stdout}"
    );
}

#[test]
fn install_with_a_registered_domain_omits_the_no_domains_notice() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    // The global config the isolated home resolves to (XDG_CONFIG_HOME is
    // <home>/config), pre-seeded with one registered domain; install never
    // touches the domain itself, so the path does not need to exist.
    let config_path = home.join("config").join("crystalline").join("config.yaml");
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        "domains:\n  eng:\n    path: /tmp/does-not-need-to-exist\n",
    )
    .unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        !stdout.contains("No domains registered"),
        "an install with a registered domain omits the notice: {stdout}"
    );
}

/// The receipt path under an isolated home: state_dir honors
/// XDG_STATE_HOME, which install_cmd points at <home>/state.
fn receipt_file(home: &Path) -> PathBuf {
    home.join("state").join("crystalline").join("installs.json")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[test]
fn install_writes_a_receipt_and_uninstall_removes_its_entry() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    let receipt = read_json(&receipt_file(&home));
    assert_eq!(receipt["format"], 1);
    let entry = &receipt["installs"][0];
    assert_eq!(entry["harness"], "claude-code");
    assert_eq!(entry["scope"], "user");
    assert!(
        entry.get("project_path").is_none(),
        "user scope records no path"
    );
    assert_eq!(entry["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        entry["parts"],
        json!({ "mcp": true, "hooks": true, "skills": true })
    );
    let skills = entry["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 6, "all six managed skills recorded");
    for s in skills {
        let hash = s["sha256"].as_str().unwrap();
        assert_eq!(hash.len(), 64, "a full sha256 hex digest per skill");
    }

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();
    let receipt = read_json(&receipt_file(&home));
    assert!(
        receipt["installs"].as_array().unwrap().is_empty(),
        "uninstall prunes the entry"
    );
}

#[test]
fn a_skip_run_after_a_full_install_keeps_the_recorded_knowledge() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code", "--skip-skills", "--skip-mcp"])
        .assert()
        .success();

    let receipt = read_json(&receipt_file(&home));
    let entry = &receipt["installs"][0];
    // Skip means "do not touch", not "undo": parts stay true and the skill
    // records survive for the next reconcile.
    assert_eq!(
        entry["parts"],
        json!({ "mcp": true, "hooks": true, "skills": true })
    );
    assert_eq!(entry["skills"].as_array().unwrap().len(), 6);
}

#[test]
fn a_skip_run_after_a_version_bump_keeps_the_prior_version_stamped() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    // Simulate the binary having since been upgraded: the receipt still
    // says an older version last reconciled this install.
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.0.1");
    });

    // A run that skips skills must not stamp the current version: the
    // skills on disk are still whatever the 0.0.1 install left there, so
    // stamping the current version here would tell the session-start
    // auto-reconcile there is nothing left to refresh.
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code", "--skip-skills", "--skip-mcp"])
        .assert()
        .success();
    let receipt = read_json(&receipt_file(&home));
    assert_eq!(
        receipt["installs"][0]["version"],
        json!("0.0.1"),
        "a run that skips a recorded part must not advance the stamped version"
    );

    // A full install with nothing skipped reconciles skills for real, so
    // the version is free to advance again.
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    let receipt = read_json(&receipt_file(&home));
    assert_eq!(
        receipt["installs"][0]["version"],
        json!(env!("CARGO_PKG_VERSION")),
        "a run that skips nothing stamps the current version"
    );
}

#[test]
fn uninstall_removes_an_old_but_clean_skill_via_its_receipt_hash() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    // Simulate a skill written by an older binary: the file and its receipt
    // hash agree with each other but not with this binary's embedded copy.
    let old_body = "routing skill as an older version shipped it";
    std::fs::write(claude_skill(&home, "crystalline-routing"), old_body).unwrap();
    let receipt_path = receipt_file(&home);
    let mut receipt = read_json(&receipt_path);
    for s in receipt["installs"][0]["skills"].as_array_mut().unwrap() {
        if s["name"] == "crystalline-routing" {
            s["sha256"] = json!(sha256_hex(old_body.as_bytes()));
        }
    }
    std::fs::write(
        &receipt_path,
        serde_json::to_string_pretty(&receipt).unwrap(),
    )
    .unwrap();

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();
    assert!(
        !claude_skill(&home, "crystalline-routing").exists(),
        "an old but untouched skill is recognized by its receipt hash and removed"
    );
}

#[test]
fn a_corrupt_receipt_never_blocks_install() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    let receipt_path = receipt_file(&home);
    std::fs::create_dir_all(receipt_path.parent().unwrap()).unwrap();
    std::fs::write(&receipt_path, "{ not a receipt").unwrap();

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    // Regenerated fresh: valid again and carrying this install.
    let receipt = read_json(&receipt_path);
    assert_eq!(receipt["installs"][0]["harness"], "claude-code");
}

/// Rewrite the receipt with a mutation applied, for simulating an install
/// performed by a different binary version.
fn tamper_receipt(home: &Path, mutate: impl FnOnce(&mut Value)) {
    let path = receipt_file(home);
    let mut receipt = read_json(&path);
    mutate(&mut receipt);
    std::fs::write(&path, serde_json::to_string_pretty(&receipt).unwrap()).unwrap();
}

/// The embedded routing skill, byte-identical to what install writes.
const ROUTING_SKILL: &str = include_str!("../../../../skills/crystalline-routing/SKILL.md");
const CAPTURE_SKILL: &str = include_str!("../../../../skills/crystalline-capture/SKILL.md");

#[test]
fn prompt_system_reconciles_an_install_from_another_version() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    // Simulate the aftermath of an upgrade: the receipt says 0.0.1 wrote
    // this install, one skill is an old clean copy (file and receipt hash
    // agree), one was edited by a person, one was deleted and one retired
    // name from a past version is still on disk.
    let old_body = "routing as an older release shipped it";
    std::fs::write(claude_skill(&home, "crystalline-routing"), old_body).unwrap();
    std::fs::write(claude_skill(&home, "crystalline-capture"), "my edits").unwrap();
    std::fs::remove_dir_all(claude_skill(&home, "crystalline-schema").parent().unwrap()).unwrap();
    let legacy_dir = home
        .join(".claude")
        .join("skills")
        .join("crystalline-legacy");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join("SKILL.md"), "legacy body").unwrap();
    tamper_receipt(&home, |receipt| {
        let entry = &mut receipt["installs"][0];
        entry["version"] = json!("0.0.1");
        let skills = entry["skills"].as_array_mut().unwrap();
        for s in skills.iter_mut() {
            if s["name"] == "crystalline-routing" {
                s["sha256"] = json!(sha256_hex(old_body.as_bytes()));
            }
        }
        skills.push(json!({
            "name": "crystalline-legacy",
            "sha256": sha256_hex(b"legacy body")
        }));
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(out.status.success(), "the hook path must succeed");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        !stdout.contains("[crystalline]"),
        "the notice never rides on stdout, which an agent reads verbatim: {stdout}"
    );
    assert!(
        stderr.contains("[crystalline]"),
        "a reconcile leaves a notice line on stderr: {stderr}"
    );

    // Old clean copy: updated in place, no backup.
    assert_eq!(
        std::fs::read_to_string(claude_skill(&home, "crystalline-routing")).unwrap(),
        ROUTING_SKILL
    );
    assert!(
        !claude_skill(&home, "crystalline-routing")
            .with_file_name("SKILL.md.bak")
            .exists(),
        "a clean old copy earns no backup"
    );
    // Edited copy: updated, edits preserved beside it.
    assert_eq!(
        std::fs::read_to_string(claude_skill(&home, "crystalline-capture")).unwrap(),
        CAPTURE_SKILL
    );
    assert_eq!(
        std::fs::read_to_string(
            claude_skill(&home, "crystalline-capture").with_file_name("SKILL.md.bak")
        )
        .unwrap(),
        "my edits"
    );
    // Deleted skill: the deletion is respected.
    assert!(
        !claude_skill(&home, "crystalline-schema").exists(),
        "auto-reconcile never resurrects a deleted skill"
    );
    // Retired leftover with a matching hash: removed, folder and all.
    assert!(!legacy_dir.exists(), "the retired leftover is removed");

    // Receipt: version current, schema and legacy dropped from the records.
    let receipt = read_json(&receipt_file(&home));
    let entry = &receipt["installs"][0];
    assert_eq!(entry["version"], env!("CARGO_PKG_VERSION"));
    let names: Vec<&str> = entry["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"crystalline-routing"));
    assert!(names.contains(&"crystalline-capture"));
    assert!(names.contains(&"crystalline-collaboration"));
    assert!(
        !names.contains(&"crystalline-schema"),
        "deleted skill left the receipt"
    );
    assert!(
        !names.contains(&"crystalline-legacy"),
        "retired skill left the receipt"
    );

    // A second run is quiet: versions match, nothing to do.
    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        !stdout.contains("[crystalline]"),
        "a matching version reconciles nothing: {stdout}"
    );
}

/// An install written by an older release has no `SubagentStart` group; the
/// first session start on this binary adds it through the reconcile, without
/// a manual `crystalline install`, and leaves a person's own hook on the
/// event alone. The row names 0.32.2, an older release than any this tree
/// can be, since a row at the current version is never reconciled.
#[test]
fn an_older_install_gains_the_subagent_start_hook_through_the_reconcile() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    let settings_path = claude_settings(&home);
    let own = json!({ "hooks": [ { "type": "command", "command": "my-subagent-hook" } ] });
    let mut settings = read_json(&settings_path);
    settings["hooks"]["SubagentStart"] = json!([own.clone()]);
    std::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&settings).unwrap(),
    )
    .unwrap();
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.32.2");
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(out.status.success());

    let groups = read_json(&settings_path)["hooks"]["SubagentStart"].clone();
    assert_eq!(
        groups,
        json!([
            own,
            { "hooks": [ { "type": "command", "command": "crystalline hook stop --harness claude-code", "timeout": 5 } ] }
        ]),
        "the reconcile appends ours after the person's own group"
    );
    assert_eq!(
        read_json(&receipt_file(&home))["installs"][0]["version"],
        env!("CARGO_PKG_VERSION")
    );
}

/// The text format is meant to be injected into an agent's context: a
/// reconcile notice belongs on stderr, never mixed into stdout where an
/// unattended agent would read it as part of the routing prompt and try to
/// act on an instruction meant for a human.
#[test]
fn prompt_system_text_reconcile_notice_goes_to_stderr_not_stdout() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    // Same upgrade simulation as the reconcile test above: an older
    // version wrote this install, so the next `prompt system` call has a
    // notice to emit.
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.0.1");
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(out.status.success(), "the hook path must succeed");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        !stdout.contains("[crystalline]"),
        "stdout must carry only the routing payload, not the reconcile notice: {stdout}"
    );
    assert!(
        stderr.contains("[crystalline]"),
        "the reconcile notice must be visible on stderr: {stderr}"
    );
}

/// The settings file exactly as a release before the harness flag wrote it:
/// both commands bare, under the matcher and timeout that release used.
fn bare_claude_hooks() -> Value {
    json!({
        "hooks": {
            "SessionStart": [
                {
                    "matcher": "startup|clear|compact",
                    "hooks": [ { "type": "command", "command": "crystalline prompt system", "timeout": 10 } ]
                }
            ],
            "Stop": [
                {
                    "hooks": [ { "type": "command", "command": "crystalline hook stop", "timeout": 10 } ]
                }
            ]
        }
    })
}

/// The whole point of the parametrized command: an install written before the
/// hook commands named their harness heals itself on the first run of the new
/// version. The session-start auto-reconcile replays the hooks part, and the
/// bare commands it finds are rewritten in place - one SessionStart hook and
/// one Stop hook, both carrying the harness, with the receipt stamped current.
/// The failure this pins against is a second hook appended beside the first,
/// which would nudge twice and leave an orphan behind on uninstall.
#[test]
fn prompt_system_rewrites_the_bare_hook_commands_of_an_older_release() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    // Roll the settings file back to what an older release left behind, and
    // the receipt to the version that wrote it.
    std::fs::write(
        claude_settings(&home),
        serde_json::to_string_pretty(&bare_claude_hooks()).unwrap(),
    )
    .unwrap();
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.0.1");
    });

    install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .assert()
        .success();

    let settings = read_json(&claude_settings(&home));
    let session_start = settings["hooks"]["SessionStart"].as_array().unwrap();
    assert_eq!(session_start.len(), 1, "exactly one SessionStart group");
    let session_start_hooks = session_start[0]["hooks"].as_array().unwrap();
    assert_eq!(
        session_start_hooks.len(),
        1,
        "exactly one SessionStart hook"
    );
    assert_eq!(
        session_start_hooks[0]["command"],
        "crystalline prompt system --harness claude-code"
    );
    assert_eq!(
        session_start[0]["matcher"], "startup|clear|compact",
        "the group is repaired in place, matcher and all"
    );
    let stop = settings["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop.len(), 1, "exactly one Stop group, never a second");
    let stop_hooks = stop[0]["hooks"].as_array().unwrap();
    assert_eq!(stop_hooks.len(), 1, "exactly one Stop hook");
    assert_eq!(
        stop_hooks[0]["command"],
        "crystalline hook stop --harness claude-code"
    );
    // The prompt hook did not exist when this file was written, so the
    // reconcile gains a brand new group for it rather than rewriting one.
    let prompt = settings["hooks"]["UserPromptSubmit"].as_array().unwrap();
    assert_eq!(prompt.len(), 1, "exactly one UserPromptSubmit group");
    let prompt_hooks = prompt[0]["hooks"].as_array().unwrap();
    assert_eq!(prompt_hooks.len(), 1, "exactly one UserPromptSubmit hook");
    assert_eq!(
        prompt_hooks[0]["command"],
        "crystalline hook prompt --harness claude-code"
    );

    let receipt = read_json(&receipt_file(&home));
    assert_eq!(receipt["installs"][0]["version"], env!("CARGO_PKG_VERSION"));

    // A second session finds nothing left to do.
    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        !stdout.contains("[crystalline]"),
        "the healed install reconciles nothing on the next session: {stdout}"
    );
}

/// The other half of ownership: a settings file still carrying the bare
/// commands is recognized as ours by `uninstall`, which would otherwise walk
/// away leaving a hook behind that nothing reconciles any more. A bare
/// `UserPromptSubmit` group is seeded alongside the other two bare groups
/// (no real older release ever wrote one bare, since the hook postdates
/// `--harness`, but ownership by leading words alone must claim it exactly
/// the same way).
#[test]
fn uninstall_removes_the_bare_commands_of_an_older_release() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    let mut seeded = bare_claude_hooks();
    seeded["hooks"]["UserPromptSubmit"] = json!([
        { "hooks": [ { "type": "command", "command": "crystalline hook prompt", "timeout": 5 } ] }
    ]);

    let settings_path = claude_settings(&home);
    std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    std::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&seeded).unwrap(),
    )
    .unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("removed"),
        "the bare hooks are reported as removed, not as absent: {stdout}"
    );
    let settings = read_json(&settings_path);
    assert!(
        settings.get("hooks").is_none(),
        "no orphan is left behind: {settings}"
    );
}

#[test]
fn copilot_receipt_entry_records_harness_copilot() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();

    let receipt = read_json(&receipt_file(&home));
    let entry = &receipt["installs"][0];
    assert_eq!(entry["harness"], "copilot");
    assert_eq!(entry["scope"], "user");
    assert_eq!(
        entry["parts"],
        json!({ "mcp": true, "hooks": true, "skills": true })
    );
    assert_eq!(
        entry["skills"].as_array().unwrap().len(),
        6,
        "all six managed skills recorded"
    );

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "copilot"])
        .assert()
        .success();
    let receipt = read_json(&receipt_file(&home));
    assert!(
        receipt["installs"].as_array().unwrap().is_empty(),
        "uninstall prunes the entry"
    );
}

/// The copilot flavor of the reconcile test doubles as the notice-flow test
/// for the copilot prompt format: an upgrade replays the hooks part (the
/// deleted owned file comes back in the managed shape), stdout stays one JSON
/// document with nothing beside it, and the reconcile notice reaches the
/// person on stderr rather than the agent's context.
#[test]
fn prompt_system_reconciles_a_copilot_install_from_another_version() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("copilot.log");
    write_shim(&bin_dir, "copilot", &log);

    install_cmd(&home, &bin_dir)
        .args(["install", "copilot"])
        .assert()
        .success();

    // Simulate the aftermath of an upgrade: an older binary wrote this
    // install and its hooks file has since gone missing.
    std::fs::remove_file(copilot_hooks_file(&home)).unwrap();
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.0.1");
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system", "--format", "copilot"])
        .write_stdin(r#"{"source":"startup"}"#)
        .output()
        .unwrap();
    assert!(out.status.success(), "the hook path must succeed");

    // The whole stdout is one JSON document, and what it carries is the
    // routing block alone: `additionalContext` is read as the agent's own
    // context, and a notice about this machine's install belongs to the person
    // running the hook.
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let parsed: Value = serde_json::from_str(stdout.trim())
        .expect("copilot hook stdout must be a single JSON document");
    let context = parsed["additionalContext"].as_str().unwrap();
    assert!(
        !context.contains("[crystalline]"),
        "no reconcile notice rides in the agent's context: {context}"
    );
    assert!(
        stderr.contains("[crystalline]"),
        "the reconcile notice reaches stderr instead: {stderr}"
    );

    // The owned hooks file is back in the managed shape and the receipt is
    // stamped current.
    assert_eq!(
        read_json(&copilot_hooks_file(&home)),
        copilot_managed_hooks(),
        "the hooks part was replayed"
    );
    let receipt = read_json(&receipt_file(&home));
    assert_eq!(receipt["installs"][0]["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn prompt_system_survives_a_corrupt_receipt_untouched() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let receipt_path = receipt_file(&home);
    std::fs::create_dir_all(receipt_path.parent().unwrap()).unwrap();
    std::fs::write(&receipt_path, "{ not a receipt").unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "a corrupt receipt never breaks the hook"
    );
    assert_eq!(
        std::fs::read_to_string(&receipt_path).unwrap(),
        "{ not a receipt",
        "the hook never rewrites a file it does not understand"
    );
}

#[test]
fn prompt_system_reconciles_a_project_install_only_from_its_directory() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    let project = work.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();

    install_cmd(&home, &bin_dir)
        .current_dir(&project)
        .args(["install", "claude-code", "--project"])
        .assert()
        .success();
    let skill = project
        .join(".claude")
        .join("skills")
        .join("crystalline-routing")
        .join("SKILL.md");
    std::fs::write(&skill, "stale body").unwrap();
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.0.1");
    });

    // From an unrelated directory the project entry does not apply.
    install_cmd(&home, &bin_dir)
        .current_dir(work.path())
        .args(["prompt", "system"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(&skill).unwrap(),
        "stale body",
        "a project install is never touched from outside its directory"
    );

    // From the project directory it reconciles.
    install_cmd(&home, &bin_dir)
        .current_dir(&project)
        .args(["prompt", "system"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(&skill).unwrap(),
        ROUTING_SKILL,
        "the project install reconciles from its own directory"
    );
}

// --- skills placement across harnesses ---------------------------------------
//
// Cursor is not installable in this build, so these tests seed its receipt
// row by hand (a Codex row renamed to `cursor` leaves exactly the files and
// hashes a Cursor install writes to ~/.agents/skills) and drive the
// rebalance through the installable harnesses.

/// A shared home with shims for `claude` and `codex`.
fn placement_home() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("calls.log");
    write_shim(&bin_dir, "claude", &log);
    write_shim(&bin_dir, "codex", &log);
    (work, home, bin_dir)
}

fn agents_skill(home: &Path, name: &str) -> PathBuf {
    home.join(".agents")
        .join("skills")
        .join(name)
        .join("SKILL.md")
}

fn receipt_row(home: &Path, harness: &str) -> Option<Value> {
    read_json(&receipt_file(home))["installs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["harness"] == harness)
        .cloned()
}

fn skill_names(row: &Value) -> Vec<String> {
    row["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_string())
        .collect()
}

/// Install Codex, then rename its receipt row to `cursor`.
fn seed_a_cursor_row_writing_agents_skills(home: &Path, bin_dir: &Path) {
    install_cmd(home, bin_dir)
        .args(["install", "codex"])
        .assert()
        .success();
    tamper_receipt(home, |receipt| {
        for row in receipt["installs"].as_array_mut().unwrap() {
            if row["harness"] == "codex" {
                row["harness"] = json!("cursor");
            }
        }
    });
}

#[test]
fn installing_claude_code_drops_a_covered_cursor_rows_clean_copies() {
    let (_work, home, bin_dir) = placement_home();
    seed_a_cursor_row_writing_agents_skills(&home, &bin_dir);
    assert!(agents_skill(&home, "crystalline-routing").is_file());

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();

    assert!(
        !agents_skill(&home, "crystalline-routing").exists(),
        "Cursor reads ~/.claude/skills now, so its own copies go"
    );
    assert!(claude_skill(&home, "crystalline-routing").is_file());
    let cursor = receipt_row(&home, "cursor").unwrap();
    assert_eq!(skill_names(&cursor), vec!["covered:claude-code"]);
}

#[test]
fn uninstalling_claude_code_hands_a_covered_cursor_row_its_own_folder() {
    let (_work, home, bin_dir) = placement_home();
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    tamper_receipt(&home, |receipt| {
        receipt["installs"].as_array_mut().unwrap().push(json!({
            "harness": "cursor",
            "scope": "user",
            "version": env!("CARGO_PKG_VERSION"),
            "parts": {"mcp": true, "hooks": true, "skills": true},
            "skills": [{"name": "covered:claude-code", "sha256": ""}]
        }));
    });

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();

    assert!(!claude_skill(&home, "crystalline-routing").exists());
    assert_eq!(
        std::fs::read_to_string(agents_skill(&home, "crystalline-routing")).unwrap(),
        ROUTING_SKILL,
        "the hand-over writes Cursor's own folder"
    );
    assert!(receipt_row(&home, "claude-code").is_none());
    let cursor = receipt_row(&home, "cursor").unwrap();
    assert!(
        skill_names(&cursor).contains(&"crystalline-routing".to_string()),
        "{cursor}"
    );
    assert!(
        !skill_names(&cursor)
            .iter()
            .any(|n| n.starts_with("covered:")),
        "{cursor}"
    );
}

/// The uninstall hands the removed row's own list to the hand-over: a skill
/// the person removed under Claude Code does not appear in Cursor's folder.
#[test]
fn uninstalling_claude_code_hands_over_only_the_skills_it_still_listed() {
    let (_work, home, bin_dir) = placement_home();
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    std::fs::remove_dir_all(claude_skill(&home, "crystalline-schema").parent().unwrap()).unwrap();
    tamper_receipt(&home, |receipt| {
        let installs = receipt["installs"].as_array_mut().unwrap();
        installs[0]["skills"]
            .as_array_mut()
            .unwrap()
            .retain(|s| s["name"] != "crystalline-schema");
        installs.push(json!({
            "harness": "cursor",
            "scope": "user",
            "version": env!("CARGO_PKG_VERSION"),
            "parts": {"mcp": true, "hooks": true, "skills": true},
            "skills": [{"name": "covered:claude-code", "sha256": ""}]
        }));
    });

    install_cmd(&home, &bin_dir)
        .args(["uninstall", "claude-code"])
        .assert()
        .success();

    assert!(agents_skill(&home, "crystalline-routing").is_file());
    assert!(
        !agents_skill(&home, "crystalline-schema").exists(),
        "a skill removed under Claude Code stays removed in Cursor"
    );
    let cursor = receipt_row(&home, "cursor").unwrap();
    assert!(
        !skill_names(&cursor).contains(&"crystalline-schema".to_string()),
        "{cursor}"
    );
}

#[test]
fn prompt_system_rebalances_even_when_no_version_differs() {
    let (_work, home, bin_dir) = placement_home();
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    seed_a_cursor_row_writing_agents_skills(&home, &bin_dir);
    std::fs::write(agents_skill(&home, "crystalline-capture"), "my edits").unwrap();

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stderr.contains("[crystalline] kept crystalline-capture in "),
        "the kept edit is a notice on stderr: {stderr}"
    );
    assert!(!stdout.contains("[crystalline]"), "{stdout}");
    assert!(!agents_skill(&home, "crystalline-routing").exists());
    assert_eq!(
        std::fs::read_to_string(agents_skill(&home, "crystalline-capture")).unwrap(),
        "my edits"
    );
    let cursor = receipt_row(&home, "cursor").unwrap();
    assert_eq!(skill_names(&cursor), vec!["covered:claude-code"]);
}

#[test]
fn uninstalling_codex_keeps_a_folder_cursor_still_writes() {
    let (_work, home, bin_dir) = placement_home();
    install_cmd(&home, &bin_dir)
        .args(["install", "codex"])
        .assert()
        .success();
    tamper_receipt(&home, |receipt| {
        let installs = receipt["installs"].as_array_mut().unwrap();
        let mut cursor = installs[0].clone();
        cursor["harness"] = json!("cursor");
        installs.push(cursor);
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["uninstall", "codex", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let statuses: Vec<&str> = report["skills"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["status"].as_str().unwrap())
        .collect();
    assert!(!statuses.is_empty());
    assert!(statuses.iter().all(|s| *s == "kept-shared"), "{report}");
    assert_eq!(
        std::fs::read_to_string(agents_skill(&home, "crystalline-routing")).unwrap(),
        ROUTING_SKILL,
        "Cursor still writes ~/.agents/skills"
    );
}

/// The install-time update question's text, as stderr would carry it.
const UPDATE_QUESTION: &str = "Check once a day for a newer Crystalline?";

#[test]
fn an_unofficial_build_never_asks_and_records_nothing() {
    // A test binary is never an official build, so the install-time update
    // question is suppressed: no question, no hint, no stamp (S26). The
    // asking itself is covered by the unit tests in install.rs.
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    for args in [
        &["install", "claude-code"][..],
        &["--json", "install", "claude-code"][..],
    ] {
        let out = install_cmd(&home, &bin_dir)
            .args(args)
            .env_remove("CI")
            .env_remove("NO_UPDATE_NOTIFIER")
            .env_remove("CRYSTALLINE_UPDATE_CHECK")
            .output()
            .unwrap();
        assert!(out.status.success());
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            !stderr.contains(UPDATE_QUESTION) && !stderr.contains("update auto on"),
            "{stderr}"
        );
        let receipt = read_json(&receipt_file(&home));
        assert_eq!(receipt["format"], 1);
        assert!(receipt.get("update_check_asked").is_none(), "{receipt}");
    }
}

#[test]
fn auto_reconcile_never_asks() {
    // The session-start reconcile replays an install from another version
    // without asking, and keeps a stamp an earlier install wrote, as does a
    // second install.
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    let stamp = "2026-11-18T09:00:00Z";
    tamper_receipt(&home, |receipt| {
        receipt["installs"][0]["version"] = json!("0.0.1");
        receipt["update_check_asked"] = json!(stamp);
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["prompt", "system"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("Refreshed the claude-code install"),
        "{stderr}"
    );
    assert!(
        !stderr.contains(UPDATE_QUESTION) && !stderr.contains("update auto on"),
        "{stderr}"
    );
    let receipt = read_json(&receipt_file(&home));
    assert_eq!(receipt["installs"][0]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(receipt["update_check_asked"], stamp, "the stamp is kept");

    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code", "--project"])
        .current_dir(work.path())
        .assert()
        .success();
    let receipt = read_json(&receipt_file(&home));
    assert_eq!(receipt["format"], 1);
    assert_eq!(
        receipt["update_check_asked"], stamp,
        "a second install keeps it"
    );
}

/// Only the session hook decides how a harness gets its skills; an install
/// carries the recorded delivery over. On MCP it writes no skill file.
#[test]
fn install_keeps_the_recorded_delivery() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let bin_dir = work.path().join("bin");
    let log = work.path().join("claude.log");
    write_shim(&bin_dir, "claude", &log);

    // A fresh machine: the six files, and no delivery recorded.
    install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .assert()
        .success();
    assert!(claude_skill(&home, "crystalline-routing").is_file());
    let entry = &read_json(&receipt_file(&home))["installs"][0];
    assert_eq!(entry["skills"].as_array().unwrap().len(), 6);
    for key in [
        "skills_delivery",
        "skills_delivery_why",
        "skills_list_seen_at",
        "sessions_since_seen",
        "last_session_start",
    ] {
        assert!(entry.get(key).is_none(), "{key}: {entry}");
    }

    // The session hook moved Claude Code to MCP and withdrew the files.
    std::fs::remove_dir_all(home.join(".claude").join("skills")).unwrap();
    let delivery = json!({
        "skills_delivery": "mcp",
        "skills_delivery_why": "the harness asked for the skill list over MCP",
        "skills_list_seen_at": "2026-12-01T10:00:00Z",
        "sessions_since_seen": 3,
        "last_session_start": "2026-12-02T10:00:00Z",
    });
    tamper_receipt(&home, |r| {
        let row = r["installs"][0].as_object_mut().unwrap();
        row.insert("skills".to_string(), json!([]));
        for (k, v) in delivery.as_object().unwrap() {
            row.insert(k.clone(), v.clone());
        }
    });

    let out = install_cmd(&home, &bin_dir)
        .args(["install", "claude-code"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("  Skills: delivered over MCP\n"),
        "{stdout}"
    );
    assert!(
        !home.join(".claude").join("skills").exists(),
        "no skill file written"
    );
    let entry = &read_json(&receipt_file(&home))["installs"][0];
    assert_eq!(entry["skills"], json!([]));
    assert_eq!(entry["version"], env!("CARGO_PKG_VERSION"));
    for (k, v) in delivery.as_object().unwrap() {
        assert_eq!(&entry[k], v, "{k}");
    }
}
