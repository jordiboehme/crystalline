//! Integration tests for `crystalline prompt system` against a fixture
//! config and workspace, snapshotted with `insta`.

use std::time::Instant;

use predicates::prelude::*;

use crate::common::{crystalline, fixtures_dir, isolate, isolated_state_dir};

#[test]
fn prompt_text_matches_snapshot() {
    let output = crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).unwrap();
    insta::assert_snapshot!(text);
}

#[test]
fn prompt_json_matches_snapshot() {
    let output = crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json = String::from_utf8(output).unwrap();
    insta::assert_snapshot!(json);
}

#[test]
fn prompt_text_read_only_matches_snapshot() {
    let output = crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
            "--read-only",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).unwrap();
    // The read-only variant drops the write-tools line and names none of the
    // four content-mutating tools the block names.
    for tool in [
        "write_engram",
        "edit_engram",
        "move_engram",
        "delete_engram",
    ] {
        assert!(!text.contains(tool), "{tool} must not appear:\n{text}");
    }
    insta::assert_snapshot!(text);
}

#[test]
fn prompt_json_read_only_matches_snapshot() {
    let output = crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
            "--read-only",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json = String::from_utf8(output).unwrap();
    insta::assert_snapshot!(json);
}

#[test]
fn missing_manifest_warns_on_stderr_but_still_exits_0() {
    crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("gardening"));
}

/// Determinism contract, part (b): two entirely separate invocations of the
/// binary against the same on-disk fixture must produce byte-identical
/// stdout. This is the process-boundary counterpart to the in-process
/// double-render test in `crystalline_core::prompt`, catching anything
/// (stray env var, hash-based ordering) the in-process test would miss.
#[test]
fn prompt_system_output_is_byte_identical_across_separate_invocations() {
    let run = || {
        crate::common::crystalline()
            .current_dir(fixtures_dir().join("prompt-fixture"))
            .args([
                "prompt",
                "system",
                "--workspace",
                "workspace",
                "--config",
                "config.yaml",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone()
    };

    let first = run();
    let second = run();
    assert_eq!(
        first, second,
        "crystalline prompt system must produce byte-identical stdout across separate process invocations"
    );
}

/// The copilot format answers a GitHub Copilot CLI SessionStart hook: one
/// JSON line whose `additionalContext` string carries the same routing
/// prompt the text format prints.
#[test]
fn prompt_copilot_format_matches_snapshot() {
    let output = crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
            "--format",
            "copilot",
        ])
        .write_stdin(r#"{"source":"startup"}"#)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let line = String::from_utf8(output).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    let context = parsed["additionalContext"].as_str().unwrap();
    assert!(
        !context.is_empty(),
        "additionalContext must carry the routing prompt"
    );
    insta::assert_snapshot!(line);
}

/// A resumed session already carries the earlier routing block in its
/// transcript, so the copilot format prints nothing at all for it.
#[test]
fn prompt_copilot_format_suppresses_resume() {
    crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
            "--format",
            "copilot",
        ])
        .write_stdin(r#"{"source":"resume"}"#)
        .assert()
        .success()
        .stdout(predicate::str::is_empty());
}

/// The stdin read is tolerant: an empty payload and a garbage payload both
/// proceed as a fresh start and emit the full JSON line.
#[test]
fn prompt_copilot_format_tolerates_missing_and_garbage_stdin() {
    for stdin in ["", "not json"] {
        let output = crate::common::crystalline()
            .current_dir(fixtures_dir().join("prompt-fixture"))
            .args([
                "prompt",
                "system",
                "--workspace",
                "workspace",
                "--config",
                "config.yaml",
                "--format",
                "copilot",
            ])
            .write_stdin(stdin)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();

        let line = String::from_utf8(output).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("stdin {stdin:?} must still emit one JSON line: {e}"));
        let context = parsed["additionalContext"].as_str().unwrap();
        assert!(
            context.contains("astronomy"),
            "stdin {stdin:?} must emit the routing prompt naming the fixture domain:\n{context}"
        );
    }
}

/// Run `prompt system` in the prompt fixture with extra args and a stdin
/// payload, under `home` when given (for a receipt), and return stdout.
fn prompt_in_fixture(extra: &[&str], stdin: &str, home: Option<&std::path::Path>) -> String {
    prompt_in_fixture_with_stderr(extra, stdin, home).0
}

/// [`prompt_in_fixture`], returning stdout and stderr.
fn prompt_in_fixture_with_stderr(
    extra: &[&str],
    stdin: &str,
    home: Option<&std::path::Path>,
) -> (String, String) {
    let mut cmd = crate::common::crystalline();
    if let Some(home) = home {
        crate::common::isolate(&mut cmd, home);
    }
    let mut args = vec![
        "prompt",
        "system",
        "--workspace",
        "workspace",
        "--config",
        "config.yaml",
    ];
    args.extend_from_slice(extra);
    let assert = cmd
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args(&args)
        .write_stdin(stdin.to_string())
        .assert()
        .success();
    let out = assert.get_output();
    (
        String::from_utf8(out.stdout.clone()).unwrap(),
        String::from_utf8(out.stderr.clone()).unwrap(),
    )
}

/// The two new SessionStart shapes: Cursor's `additional_context` and the
/// `hookSpecificOutput` envelope Gemini CLI and Qwen Code read. Both are one
/// JSON document on stdout and nothing else.
#[test]
fn prompt_cursor_and_hook_specific_formats_match_snapshot() {
    let cursor = prompt_in_fixture(&["--format", "cursor"], r#"{"source":"startup"}"#, None);
    let v: serde_json::Value = serde_json::from_str(cursor.trim()).expect("one JSON document");
    assert!(
        v["additional_context"]
            .as_str()
            .unwrap()
            .contains("astronomy")
    );
    assert_eq!(v.as_object().unwrap().len(), 1, "only additional_context");
    insta::assert_snapshot!("prompt_cursor_format", cursor);

    let hook = prompt_in_fixture(
        &["--format", "hook-specific"],
        r#"{"source":"startup"}"#,
        None,
    );
    let v: serde_json::Value = serde_json::from_str(hook.trim()).expect("one JSON document");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("astronomy")
    );
    insta::assert_snapshot!("prompt_hook_specific_format", hook);
}

#[test]
fn the_new_formats_print_nothing_on_resume() {
    for format in ["cursor", "hook-specific"] {
        let out = prompt_in_fixture(&["--format", format], r#"{"source":"resume"}"#, None);
        assert!(out.is_empty(), "{format}: {out}");
    }
}

const IN_CURSOR: &str = r#"{"source":"startup","session_id":"s1","cursor_version":"1.9.0","hook_event_name":"sessionStart"}"#;

/// One receipt row with the hook part, at `version`.
fn receipt_row(harness: &str, version: &str) -> String {
    format!(
        r#"{{"harness":"{harness}","scope":"user","version":"{version}","parts":{{"mcp":true,"hooks":true,"skills":true}},"skills":[]}}"#
    )
}

/// Write the install receipt under `home` with these rows, at this
/// binary's version so `auto_reconcile` has nothing to do.
fn write_receipt(home: &std::path::Path, harnesses: &[&str]) -> std::path::PathBuf {
    let receipt = crate::common::isolated_state_dir(home).join("installs.json");
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    let rows: Vec<String> = harnesses
        .iter()
        .map(|h| receipt_row(h, env!("CARGO_PKG_VERSION")))
        .collect();
    std::fs::write(
        &receipt,
        format!(r#"{{"format":1,"installs":[{}]}}"#, rows.join(",")),
    )
    .unwrap();
    receipt
}

/// Write `~/.cursor/hooks.json` under `home` with one sessionStart command.
fn write_cursor_hook(home: &std::path::Path, command: &str) {
    let dir = home.join(".cursor");
    std::fs::create_dir_all(&dir).unwrap();
    let doc = serde_json::json!({"version": 1, "hooks": {"sessionStart": [{"command": command}]}});
    std::fs::write(dir.join("hooks.json"), doc.to_string()).unwrap();
}

/// The command install writes into Cursor's hooks file, pointing at this
/// test build's binary, which exists and runs.
fn live_cursor_command() -> String {
    // Quoted when it holds a space, as install writes it: a checkout under
    // such a folder (common on a Windows machine) would otherwise split the
    // program at the space.
    let program = assert_cmd::cargo::cargo_bin("crystalline")
        .display()
        .to_string();
    let program = if program.contains(' ') {
        format!("\"{program}\"")
    } else {
        program
    };
    format!("{program} prompt system --format cursor --harness cursor")
}

/// Decision 13: an imported Claude Code hook inside Cursor stays silent
/// when Cursor's own hook is installed, and speaks otherwise.
#[test]
fn an_imported_claude_hook_inside_cursor_is_silent_when_cursor_has_its_own() {
    let home = tempfile::tempdir().unwrap();
    let in_cursor = IN_CURSOR;
    let plain = r#"{"source":"startup","session_id":"s1"}"#;
    let h = Some(home.path());

    let receipt = write_receipt(home.path(), &["claude-code", "cursor"]);
    write_cursor_hook(home.path(), &live_cursor_command());
    assert_eq!(
        prompt_in_fixture(&["--harness", "claude-code"], in_cursor, h),
        "",
        "silenced inside Cursor"
    );
    assert_eq!(
        prompt_in_fixture(&[], in_cursor, h),
        "",
        "a hook written before --harness counts as claude-code"
    );
    assert!(
        prompt_in_fixture(&["--format", "cursor", "--harness", "cursor"], in_cursor, h)
            .contains("additional_context"),
        "Cursor's own hook always prints"
    );
    assert!(
        prompt_in_fixture(&["--harness", "claude-code"], plain, h).contains("astronomy"),
        "plain Claude Code prints"
    );
    assert!(
        prompt_in_fixture(&["--harness", "nextgen"], in_cursor, h).contains("astronomy"),
        "an unknown id is never silenced"
    );

    // Decision 13's ordering: the silenced hook returns before the
    // session-start auto-update, so a receipt from an older version is left
    // as it is and nothing reaches stderr.
    let old = format!(
        r#"{{"format":1,"installs":[{},{}]}}"#,
        receipt_row("claude-code", "0.0.1"),
        receipt_row("cursor", "0.0.1")
    );
    std::fs::write(&receipt, &old).unwrap();
    let (out, err) = prompt_in_fixture_with_stderr(&["--harness", "claude-code"], in_cursor, h);
    assert_eq!(
        (out.as_str(), err.as_str()),
        ("", ""),
        "silent on both streams"
    );
    assert_eq!(
        std::fs::read_to_string(&receipt).unwrap(),
        old,
        "no reconcile ran"
    );

    write_receipt(home.path(), &["claude-code"]);
    assert!(
        prompt_in_fixture(&["--harness", "claude-code"], in_cursor, h).contains("astronomy"),
        "no Cursor hook installed: the imported hook is the only route and speaks"
    );
}

/// A hand-written Cursor hook without `--harness` is Cursor's own hook, not
/// an imported Claude Code one: a missing flag counts as claude-code only
/// for the text format, the only one written before the flag existed.
#[test]
fn a_hand_written_cursor_hook_without_harness_always_prints() {
    let home = tempfile::tempdir().unwrap();
    write_receipt(home.path(), &["cursor"]);
    write_cursor_hook(
        home.path(),
        "crystalline prompt system --format cursor --workspace /repo",
    );
    assert!(
        prompt_in_fixture(&["--format", "cursor"], IN_CURSOR, Some(home.path()))
            .contains("additional_context")
    );
}

/// The receipt alone does not silence the imported hook: Cursor's hooks
/// file must still hold our entry, and its program must still exist.
#[test]
fn the_imported_hook_speaks_when_cursors_entry_is_gone_or_dead() {
    let home = tempfile::tempdir().unwrap();
    let h = Some(home.path());
    write_receipt(home.path(), &["claude-code", "cursor"]);

    write_cursor_hook(
        home.path(),
        "/Users/someone/.othertool/hooks/cursor-hook.sh",
    );
    assert!(
        prompt_in_fixture(&["--harness", "claude-code"], IN_CURSOR, h).contains("astronomy"),
        "our entry was deleted from Cursor's hooks file"
    );

    let gone = home.path().join("gone/bin/crystalline");
    write_cursor_hook(
        home.path(),
        &format!(
            "{} prompt system --format cursor --harness cursor",
            gone.display()
        ),
    );
    assert!(
        prompt_in_fixture(&["--harness", "claude-code"], IN_CURSOR, h).contains("astronomy"),
        "our entry points at a program that no longer exists"
    );

    std::fs::remove_file(home.path().join(".cursor/hooks.json")).unwrap();
    assert!(
        prompt_in_fixture(&["--harness", "claude-code"], IN_CURSOR, h).contains("astronomy"),
        "no hooks file at all"
    );
}

/// Bare `crystalline prompt` (no kind) is a missing-subcommand error: clap
/// prints its standard subcommand help and exits non-zero, never silently
/// doing nothing.
#[test]
fn bare_prompt_without_a_kind_fails_with_subcommand_help() {
    crate::common::crystalline()
        .args(["prompt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("system"));
}

/// The connector snippet is the standing instruction a remote client pastes
/// into its custom instructions: static copy, printed as one paragraph.
#[test]
fn prompt_connector_matches_snapshot() {
    let output = crate::common::crystalline()
        .args(["prompt", "connector"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).unwrap();
    assert!(
        text.contains("include_routing"),
        "the snippet must point at the onboarding call:\n{text}"
    );
    insta::assert_snapshot!(text);
}

#[test]
fn prompt_connector_json_matches_snapshot() {
    let output = crate::common::crystalline()
        .args(["prompt", "connector", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let line = String::from_utf8(output).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(parsed["kind"], "connector");
    insta::assert_snapshot!(line);
}

/// Determinism contract: the snippet is a constant, so two separate
/// invocations must agree byte for byte.
#[test]
fn prompt_connector_is_byte_identical_across_invocations() {
    let run = || {
        crate::common::crystalline()
            .args(["prompt", "connector"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone()
    };

    assert_eq!(
        run(),
        run(),
        "crystalline prompt connector must produce byte-identical stdout across separate process invocations"
    );
}

/// The snippet is what a user reaches for before anything is configured, so
/// the command must answer from a directory with no config at all.
#[test]
fn prompt_connector_works_with_no_config() {
    let tmp = tempfile::tempdir().unwrap();
    crate::common::crystalline()
        .current_dir(tmp.path())
        .env("CRYSTALLINE_CONFIG", tmp.path().join("config.yaml"))
        .args(["prompt", "connector"])
        .assert()
        .success()
        .stdout(predicate::str::contains("list_domains"));
}

/// Latency contract, part (c): a CI-safe guard, generous against runner
/// noise, that `prompt system` stays well under budget even at 30 scaffolded
/// domains. The real target (under 50ms wall-clock in a release build) is
/// measured and reported separately, since a debug test binary under a
/// possibly loaded CI runner is not a fair proxy for that number.
#[test]
fn prompt_system_scaffolded_30_domains_stays_under_500ms() {
    let tmp = tempfile::tempdir().unwrap();

    let mut config_yaml = String::from("domains:\n");
    for i in 0..30 {
        let name = format!("domain{i:02}");
        let dir = tmp.path().join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MANIFEST.md"),
            format!(
                "---\ntype: manifest\ntitle: MANIFEST\npermalink: {name}/manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# {name}\n\n## Scope\n\n- scope for {name}\n\n## When to Use\n\n- When a task touches {name}\n"
            ),
        )
        .unwrap();
        config_yaml.push_str(&format!("  {name}:\n    path: {name}\n"));
    }
    std::fs::write(tmp.path().join("config.yaml"), config_yaml).unwrap();

    let start = Instant::now();
    crate::common::crystalline()
        .current_dir(tmp.path())
        .args(["prompt", "system", "--config", "config.yaml"])
        .assert()
        .success();
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_millis() < 500,
        "prompt system took {elapsed:?} for 30 domains, expected well under the 500ms CI-safe bound"
    );
}

/// `--harness` is accepted on the routing command because both managed hook
/// commands now carry it, and it changes nothing about the routing block: a
/// known id, an id this binary does not know (a hook a newer release wired up,
/// run by an older binary) and no flag at all all print the same bytes. A
/// lifecycle hook that started refusing arguments would take the session's
/// routing block down with it.
#[test]
fn the_harness_flag_never_changes_the_routing_block() {
    // Isolated: a run with `--harness` is a session start, which may move
    // the skill files under this home.
    let home = tempfile::tempdir().unwrap();
    let run = |extra: &[&str]| {
        let mut args = vec![
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
        ];
        args.extend_from_slice(extra);
        let mut cmd = crate::common::crystalline();
        isolate(&mut cmd, home.path());
        cmd.current_dir(fixtures_dir().join("prompt-fixture"))
            .args(&args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone()
    };

    let plain = run(&[]);
    assert_eq!(
        run(&["--harness", "claude-code"]),
        plain,
        "a known harness prints the same routing block"
    );
    assert_eq!(
        run(&["--harness", "a-harness-from-a-future-release"]),
        plain,
        "an unknown harness is inert, never an error"
    );
}

/// Scaffold a config with one registered domain per name, each holding a
/// minimal readable `MANIFEST.md`, in a fresh temp directory. Returns the
/// directory so a test can point `--config` and `--workspace` at it.
fn scaffold_domains(names: &[&str]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let mut config_yaml = String::from("domains:\n");
    for name in names {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MANIFEST.md"),
            format!(
                "---\ntype: manifest\ntitle: MANIFEST\npermalink: {name}/manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# {name}\n\n## Scope\n\n- scope for {name}\n\n## When to Use\n\n- When a task touches {name}\n"
            ),
        )
        .unwrap();
        config_yaml.push_str(&format!("  {name}:\n    path: {name}\n"));
    }
    std::fs::write(tmp.path().join("config.yaml"), config_yaml).unwrap();
    tmp
}

/// `--domain` renders only the named domains, in the order the prompt would
/// have put them in (registry order, not the order the flags arrived in),
/// and it composes with the workspace scoping rather than replacing it. It
/// works the same way in every output format.
#[test]
fn prompt_system_renders_only_the_named_domains() {
    let tmp = scaffold_domains(&["alpha", "beta", "gamma"]);

    let out = crate::common::crystalline()
        .current_dir(tmp.path())
        .args([
            "prompt",
            "system",
            "--config",
            "config.yaml",
            "--domain",
            "gamma",
            "--domain",
            "alpha",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("alpha"), "{out}");
    assert!(out.contains("gamma"), "{out}");
    assert!(
        !out.contains("beta"),
        "a domain nobody named is not rendered: {out}"
    );
    // Registry order, not the order the flags arrived in: the flag picks, the
    // configured preference orders.
    assert!(
        out.find("alpha").unwrap() < out.find("gamma").unwrap(),
        "{out}"
    );

    // Every format, not just the default one.
    let json = crate::common::crystalline()
        .current_dir(tmp.path())
        .args([
            "prompt",
            "system",
            "--config",
            "config.yaml",
            "--domain",
            "alpha",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json = String::from_utf8(json).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let names: Vec<&str> = value["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha"]);

    let copilot = crate::common::crystalline()
        .current_dir(tmp.path())
        .args([
            "prompt",
            "system",
            "--config",
            "config.yaml",
            "--domain",
            "alpha",
            "--format",
            "copilot",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let copilot = String::from_utf8(copilot).unwrap();
    let value: serde_json::Value = serde_json::from_str(&copilot).unwrap();
    let context = value["additionalContext"].as_str().unwrap();
    assert!(
        context.contains("alpha") && !context.contains("beta"),
        "{context}"
    );
}

/// A name nobody registered is an error naming what IS registered, so the
/// person who typoed can read the answer off the failure.
#[test]
fn prompt_system_refuses_a_domain_that_is_not_registered() {
    let tmp = scaffold_domains(&["alpha", "beta"]);

    let output = crate::common::crystalline()
        .current_dir(tmp.path())
        .args([
            "prompt",
            "system",
            "--config",
            "config.yaml",
            "--domain",
            "alfa",
        ])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let err = String::from_utf8(output).unwrap();
    assert!(err.contains("alfa"), "{err}");
    assert!(
        err.contains("alpha") && err.contains("beta"),
        "the registered names are listed: {err}"
    );
    assert!(
        err.contains("crystalline domain list"),
        "and a command that shows them: {err}"
    );
}

/// The `--workspace` help says what actually scopes and what only reorders.
#[test]
fn the_workspace_help_names_prompt_rules_and_says_what_repo_config_does() {
    let output = crate::common::crystalline()
        .args(["prompt", "system", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8(output).unwrap();
    assert!(help.contains("prompt.rules"), "{help}");
    assert!(help.contains(".crystalline.yaml"), "{help}");
    assert!(
        help.contains("every registered domain"),
        "the no-match answer is stated: {help}"
    );
}

/// A domain the workspace's `prompt.rules` exclude stays excluded even when
/// it is named with `--domain`: the flag composes with the workspace scoping
/// rather than replacing it, exactly as `--domain`'s own help promises
/// ("stays excluded"). `beta` is registered (so naming it is not a typo, and
/// the command does not refuse it), but this workspace's `prompt.rules`
/// exclude it, so it never reaches the routing block regardless of what is
/// named.
#[test]
fn prompt_system_domain_flag_cannot_undo_a_workspace_exclusion() {
    let tmp = scaffold_domains(&["alpha", "beta"]);
    std::fs::write(
        tmp.path().join("config.yaml"),
        "domains:\n  alpha:\n    path: alpha\n  beta:\n    path: beta\nprompt:\n  rules:\n    \"**\":\n      exclude:\n      - beta\n",
    )
    .unwrap();

    let out = crate::common::crystalline()
        .current_dir(tmp.path())
        .args([
            "prompt",
            "system",
            "--config",
            "config.yaml",
            "--workspace",
            ".",
            "--domain",
            "beta",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(
        !out.contains("beta"),
        "a domain the workspace excludes stays out even when named: {out}"
    );

    // Naming an excluded domain alongside an included one still renders the
    // included one: the flag narrows what survived the workspace scoping, it
    // does not replace it.
    let out = crate::common::crystalline()
        .current_dir(tmp.path())
        .args([
            "prompt",
            "system",
            "--config",
            "config.yaml",
            "--workspace",
            ".",
            "--domain",
            "alpha",
            "--domain",
            "beta",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("alpha"), "{out}");
    assert!(
        !out.contains("beta"),
        "a domain the workspace excludes stays out even when named alongside one that is not: {out}"
    );

    // The `--domain` flag's own help states the guarantee this test proves,
    // in the same words: the workspace's `prompt.rules` exclusion wins.
    let help = crate::common::crystalline()
        .args(["prompt", "system", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8(help).unwrap();
    assert!(
        help.contains("stays excluded"),
        "the --domain help states the guarantee this test proves: {help}"
    );
}

/// The text format reads the SessionStart payload too now (it is what resets
/// the per-prompt recall list on a clear or a compaction), so its stdin read
/// has to be exactly as tolerant as the copilot one: garbage on stdin still
/// prints the routing block, byte for byte what the snapshot holds.
#[test]
fn prompt_system_text_format_tolerates_garbage_stdin() {
    let output = crate::common::crystalline()
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
        ])
        .write_stdin("{ not json")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let text = String::from_utf8(output).unwrap();
    // The same stored snapshot `prompt_text_matches_snapshot` asserts, named
    // explicitly so this is byte-identity with that expectation rather than a
    // second snapshot that could drift away from it.
    insta::assert_snapshot!("prompt_text_matches_snapshot", text);
}

/// Session start names a Reflection the daemon counted open items in, from
/// this machine's maintenance file; an explicit --config leaves the counts
/// out, because they were counted for this machine's registry.
#[test]
fn session_start_names_a_reflection_with_recorded_open_items() {
    let home = tempfile::tempdir().unwrap();
    let hooks = isolated_state_dir(home.path()).join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(
        hooks.join("maintenance.json"),
        r#"{"v":1,"reflect_open":{"astronomy":2}}"#,
    )
    .unwrap();
    let fixture = fixtures_dir().join("prompt-fixture");
    let run = |explicit: bool| {
        let mut cmd = crystalline();
        isolate(&mut cmd, home.path());
        cmd.current_dir(&fixture)
            .env("CRYSTALLINE_CONFIG", fixture.join("config.yaml"))
            .args(["prompt", "system", "--workspace", "workspace"]);
        if explicit {
            cmd.args(["--config", "config.yaml"]);
        }
        String::from_utf8(cmd.output().unwrap().stdout).unwrap()
    };
    let text = run(false);
    assert!(
        text.lines().any(|l| l.starts_with("- astronomy:")
            && l.ends_with("(Reflection: 2 open items - call reflect)")),
        "{text}"
    );
    assert!(
        !run(true).contains("(Reflection:"),
        "an explicit --config is not this machine's registry"
    );
}

/// The recorded SessionStart payload, with an `agent_id` spliced in when
/// given and the `source` set.
fn session_start(source: &str, agent_id: Option<serde_json::Value>) -> String {
    let mut payload = crate::common::hook_fixture("main-SessionStart.json");
    payload["source"] = serde_json::json!(source);
    if let Some(id) = agent_id {
        payload["agent_id"] = id;
    }
    payload.to_string()
}

/// Run `prompt system` in the prompt fixture under `home`, returning the
/// whole output.
fn prompt_system_output(
    home: &std::path::Path,
    extra: &[&str],
    stdin: &str,
) -> std::process::Output {
    let mut cmd = crystalline();
    isolate(&mut cmd, home);
    let mut args = vec![
        "prompt",
        "system",
        "--workspace",
        "workspace",
        "--config",
        "config.yaml",
        "--harness",
        "claude-code",
    ];
    args.extend_from_slice(extra);
    cmd.current_dir(fixtures_dir().join("prompt-fixture"))
        .args(&args)
        .write_stdin(stdin.to_string())
        .output()
        .unwrap()
}

/// A session start from inside a subagent prints nothing in any format, and
/// exits 0; the same start without the id prints the routing block.
#[test]
fn prompt_system_is_silent_inside_a_subagent_in_every_format() {
    let home = tempfile::tempdir().unwrap();
    for format in ["text", "json", "copilot", "cursor", "hook-specific"] {
        for (case, id) in [
            ("agent_id", Some(serde_json::json!("a0000000000000003"))),
            ("a number", Some(serde_json::json!(7))),
        ] {
            let out = prompt_system_output(
                home.path(),
                &["--format", format],
                &session_start("startup", id),
            );
            assert!(out.status.success(), "{format} {case}: {out:?}");
            assert!(
                out.stdout.is_empty(),
                "{format} {case}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
        let mut camel = crate::common::hook_fixture("main-SessionStart.json");
        camel["agentId"] = serde_json::json!("a0000000000000003");
        let out = prompt_system_output(home.path(), &["--format", format], &camel.to_string());
        assert!(out.status.success(), "{format} agentId: {out:?}");
        assert!(out.stdout.is_empty(), "{format} agentId");

        let out = prompt_system_output(
            home.path(),
            &["--format", format],
            &session_start("startup", None),
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("astronomy"),
            "{format}: the main session gets the routing block"
        );

        // `claude --agent <name>`: `agent_type` and no id is the main session.
        let agent_flag = crate::common::hook_fixture("agent-flag-SessionStart.json");
        let out = prompt_system_output(home.path(), &["--format", format], &agent_flag.to_string());
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("astronomy"),
            "{format}: a main session started with --agent gets the routing block"
        );
    }
}

/// A compaction inside a subagent leaves the parent's recall list alone: a
/// harness that shares the parent's session id would otherwise empty it.
/// The same compaction from the main session empties it.
#[test]
fn a_compaction_inside_a_subagent_keeps_the_parents_recall_list() {
    let home = tempfile::tempdir().unwrap();
    let session = crate::common::hook_fixture("main-SessionStart.json")["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let state = isolated_state_dir(home.path())
        .join("hooks")
        .join(format!("{session}.json"));
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(
        &state,
        serde_json::json!({
            "v": 1,
            "stops": 1,
            "nudged": false,
            "updated_at": "2026-11-17T00:00:00Z",
            "recalled": ["crystalline://astronomy/stars"],
        })
        .to_string(),
    )
    .unwrap();
    let recalled = || {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        v["recalled"].clone()
    };

    let out = prompt_system_output(
        home.path(),
        &[],
        &session_start("compact", Some(serde_json::json!("a0000000000000003"))),
    );
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert_eq!(
        recalled(),
        serde_json::json!(["crystalline://astronomy/stars"])
    );

    let out = prompt_system_output(home.path(), &[], &session_start("compact", None));
    assert!(out.status.success());
    assert_eq!(recalled(), serde_json::json!([]));
}

// --- the session-start update block (S19) -----------------------------------

/// A cache in the isolated state folder whose release is far newer than
/// this binary and old enough to offer.
fn seed_update_cache(home: &std::path::Path) {
    let state = isolated_state_dir(home);
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        state.join("update-check.json"),
        r#"{"v":1,"checked_at":"2026-11-18T08:00:00Z","outcome":{"kind":"release","version":"v99.0.0","published_at":"2026-01-01T00:00:00Z","first_seen":"2026-11-18T08:00:00Z"}}"#,
    )
    .unwrap();
}

/// The session-start block's stamp in the isolated state folder.
fn notice_stamp(home: &std::path::Path) -> std::path::PathBuf {
    isolated_state_dir(home).join("update-notice.json")
}

/// `prompt system` in the prompt fixture under `home`, acting as a tar.gz
/// install (the debug-only method seam: a test binary is no official
/// build) with the check `on` or off and nothing suppressing it (CI runs
/// set `CI`). Returns stdout.
fn prompt_for_update(home: &std::path::Path, extra: &[&str], stdin: &str, on: bool) -> String {
    let mut cmd = crystalline();
    isolate(&mut cmd, home);
    cmd.env("CRYSTALLINE_TEST_UPDATE_METHOD", "tarball")
        .env(
            "CRYSTALLINE_UPDATE_CHECK",
            if on { "true" } else { "false" },
        )
        .env_remove("CI")
        .env_remove("NO_UPDATE_NOTIFIER");
    let mut args = vec![
        "prompt",
        "system",
        "--workspace",
        "workspace",
        "--config",
        "config.yaml",
    ];
    args.extend_from_slice(extra);
    let out = cmd
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args(&args)
        .write_stdin(stdin.to_string())
        .assert()
        .success()
        .get_output()
        .clone();
    String::from_utf8(out.stdout).unwrap()
}

/// The block as the routing payload carries it, for a tar.gz install of
/// this binary and 99.0.0 in the cache.
fn expected_block() -> String {
    // The test binary's folder is writable, so on Unix the block offers the
    // in-place update. Outside Unix no tar.gz folder counts as writable
    // (`update now` swaps a binary only on macOS and Linux), so the block
    // sends the person to the by-hand replacement there.
    let action = if cfg!(unix) {
        "run crystalline update now --yes."
    } else {
        "tell them update now cannot write to this install's folder, so they replace the binary by hand with the one from the release's tar.gz."
    };
    format!(
        "Crystalline 99.0.0 is available (this is {}, tar.gz). Notes: https://github.com/jordiboehme/crystalline/releases/tag/v99.0.0\nTell the user once. If they want it: {action} No user here: do nothing.",
        env!("CARGO_PKG_VERSION")
    )
}

/// The agent context of one `prompt system` answer in `format`.
fn context_of(format: &str, stdout: &str) -> String {
    let field = |v: &serde_json::Value, path: &[&str]| {
        let mut v = v;
        for key in path {
            v = &v[key];
        }
        v.as_str().unwrap_or_default().to_string()
    };
    match format {
        "text" => stdout.to_string(),
        "json" => {
            let v: serde_json::Value = serde_json::from_str(stdout).expect("one JSON document");
            field(&v, &["update"])
        }
        other => {
            let v: serde_json::Value =
                serde_json::from_str(stdout.trim()).expect("one JSON document");
            match other {
                "copilot" => field(&v, &["additionalContext"]),
                "cursor" => field(&v, &["additional_context"]),
                _ => field(&v, &["hookSpecificOutput", "additionalContext"]),
            }
        }
    }
}

/// S19 and S21: with a newer release in the cache and the check on, every
/// format carries the block once after the routing block and writes the
/// stamp; the next session start does not repeat it.
#[test]
fn the_update_block_shows_once_in_every_format_and_writes_the_stamp() {
    let block = expected_block();
    for format in ["text", "json", "copilot", "cursor", "hook-specific"] {
        let home = tempfile::tempdir().unwrap();
        seed_update_cache(home.path());
        let first = prompt_for_update(
            home.path(),
            &["--format", format],
            r#"{"source":"startup"}"#,
            true,
        );
        let context = context_of(format, &first);
        if format == "json" {
            assert_eq!(context, block, "{format}: {first}");
        } else {
            assert!(context.contains("astronomy"), "{format}: {context}");
            assert!(
                context.ends_with(&format!("\n{block}\n")),
                "{format}: {context}"
            );
            assert_eq!(context.matches(&block).count(), 1, "{format}: {context}");
        }
        let stamp: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(notice_stamp(home.path())).unwrap())
                .unwrap();
        assert_eq!(stamp["version"], "99.0.0", "{format}");
        assert!(stamp.get("held").is_none(), "{format}: {stamp}");

        let again = prompt_for_update(
            home.path(),
            &["--format", format],
            r#"{"source":"startup"}"#,
            true,
        );
        assert!(
            again.contains("astronomy"),
            "{format}: the routing block stays: {again}"
        );
        assert!(!again.contains("99.0.0"), "{format}: shown once: {again}");
    }
}

/// Inside a subagent nothing is printed and no stamp is written.
#[test]
fn no_update_block_and_no_stamp_inside_a_subagent() {
    let home = tempfile::tempdir().unwrap();
    seed_update_cache(home.path());
    let out = prompt_for_update(
        home.path(),
        &[],
        r#"{"source":"startup","agent_id":"a1"}"#,
        true,
    );
    assert!(!out.contains("99.0.0"), "{out}");
    assert!(!notice_stamp(home.path()).exists());
}

/// The text format still prints the routing block on a resumed, cleared or
/// compacted session (Claude Code's matcher filters `resume`); the update
/// block is never in it, and nothing is stamped.
#[test]
fn no_update_block_after_resume_clear_compact_or_fork() {
    for source in ["resume", "clear", "compact", "fork"] {
        let home = tempfile::tempdir().unwrap();
        seed_update_cache(home.path());
        let out = prompt_for_update(
            home.path(),
            &[],
            &format!(r#"{{"source":"{source}"}}"#),
            true,
        );
        assert!(out.contains("astronomy"), "{source}: {out}");
        assert!(!out.contains("99.0.0"), "{source}: {out}");
        assert!(!notice_stamp(home.path()).exists(), "{source}");
    }
}

/// Without a block the JSON document has no `update` field: no cache, or a
/// cache while the check is off (which holds the decision back for an hour
/// with a held stamp).
#[test]
fn json_without_a_block_has_no_update_field() {
    let home = tempfile::tempdir().unwrap();
    let out = prompt_for_update(home.path(), &["--json"], "", true);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("update").is_none(), "{out}");
    assert!(!notice_stamp(home.path()).exists());

    seed_update_cache(home.path());
    let out = prompt_for_update(home.path(), &["--json"], "", false);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("update").is_none(), "{out}");
    let stamp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(notice_stamp(home.path())).unwrap()).unwrap();
    assert_eq!(stamp["held"], true, "{stamp}");
    // Turned on within the hour: the held stamp still decides.
    let out = prompt_for_update(home.path(), &["--json"], "", true);
    assert!(!out.contains("99.0.0"), "{out}");
}

// --- the session step: skill delivery ---------------------------------------

/// A home with Claude Code installed as a user install with all three parts:
/// the six built-in skills under `<home>/.claude/skills` and a receipt row
/// at this binary's version that records them.
fn claude_code_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let bin = assert_cmd::cargo::cargo_bin("crystalline");
    let mut cmd = crystalline();
    isolate(&mut cmd, home.path());
    cmd.env("PATH", bin.parent().unwrap())
        .args(["install", "claude-code", "--skip-mcp"])
        .assert()
        .success();
    // The install skipped the MCP part only because no `claude` runs here;
    // the receipt says it is registered, as after a real install.
    let path = receipt_path(home.path());
    let mut book: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for row in book["installs"].as_array_mut().unwrap() {
        row["parts"]["mcp"] = serde_json::Value::Bool(true);
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&book).unwrap()).unwrap();
    assert_eq!(
        skill_files(home.path()),
        6,
        "the install wrote the six skills"
    );
    home
}

fn receipt_path(home: &std::path::Path) -> std::path::PathBuf {
    isolated_state_dir(home).join("installs.json")
}

/// The user-scope Claude Code row of the receipt under `home`.
fn claude_row(home: &std::path::Path) -> serde_json::Value {
    let book: serde_json::Value =
        serde_json::from_slice(&std::fs::read(receipt_path(home)).unwrap()).unwrap();
    book["installs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["harness"] == "claude-code" && r["scope"] == "user")
        .cloned()
        .unwrap()
}

/// How many `SKILL.md` files `<home>/.claude/skills` holds.
fn skill_files(home: &std::path::Path) -> usize {
    std::fs::read_dir(home.join(".claude/skills"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.path().join("SKILL.md").exists())
                .count()
        })
        .unwrap_or(0)
}

/// What the harness's bridge does when it answers a `skills/list`.
///
/// The list is stamped five minutes ago, as the previous session's bridge
/// would have recorded it: a list from the last two minutes may have come
/// after this session's bridge read the receipt, and its move to MCP leaves
/// the files for one more start.
fn record_skills_list(home: &std::path::Path) {
    let five_minutes_ago = crystalline_core::time::now()
        .saturating_sub(crystalline_core::time::saturating_seconds(300));
    assert!(
        crystalline_core::provision::record_skills_list_seen(
            &receipt_path(home),
            crystalline_core::HarnessKind::ClaudeCode,
            five_minutes_ago,
        )
        .unwrap()
    );
}

/// One Claude Code session start under `home`, in the prompt fixture, with
/// `config` (the fixture's own when `None`) and `ANTHROPIC_BASE_URL` set
/// when `base_url` is given. Returns stdout and stderr.
fn counted_start(
    home: &std::path::Path,
    config: Option<&std::path::Path>,
    source: &str,
    base_url: Option<&str>,
) -> (String, String) {
    let mut cmd = crystalline();
    isolate(&mut cmd, home);
    if let Some(url) = base_url {
        cmd.env("ANTHROPIC_BASE_URL", url);
    }
    let config = config.map_or_else(
        || fixtures_dir().join("prompt-fixture/config.yaml"),
        std::path::Path::to_path_buf,
    );
    let out = cmd
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .arg("prompt")
        .arg("system")
        .args(["--workspace", "workspace", "--harness", "claude-code"])
        .arg("--config")
        .arg(&config)
        .write_stdin(format!(r#"{{"source":"{source}","session_id":"s1"}}"#))
        .assert()
        .success()
        .get_output()
        .clone();
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

/// The routing block of a session start with no receipt at all.
fn plain_routing_block() -> String {
    let home = tempfile::tempdir().unwrap();
    counted_start(home.path(), None, "startup", None).0
}

fn over_mcp_notices(stderr: &str) -> usize {
    stderr
        .lines()
        .filter(|l| l.contains("gets its skills over MCP"))
        .count()
}

#[test]
fn the_full_sequence_moves_claude_code_to_mcp_in_session_two() {
    let home = claude_code_home();
    let plain = plain_routing_block();

    let (out, err) = counted_start(home.path(), None, "startup", None);
    assert_eq!(out, plain, "the routing block does not change");
    assert_eq!(over_mcp_notices(&err), 0, "{err}");
    let row = claude_row(home.path());
    assert_eq!(row["skills_delivery"], "files", "{row}");
    assert_eq!(row["sessions_since_seen"], 1, "{row}");
    assert_eq!(skill_files(home.path()), 6);

    record_skills_list(home.path());
    let (out, err) = counted_start(home.path(), None, "startup", None);
    assert_eq!(out, plain, "the routing block does not change");
    assert_eq!(over_mcp_notices(&err), 1, "{err}");
    let row = claude_row(home.path());
    assert_eq!(row["skills_delivery"], "mcp", "{row}");
    assert_eq!(
        row["skills_delivery_why"],
        "the harness asked for the skill list over MCP"
    );
    assert_eq!(skill_files(home.path()), 0, "the files are gone");

    // A third start with the same evidence says nothing.
    let (_, err) = counted_start(home.path(), None, "startup", None);
    assert_eq!(over_mcp_notices(&err), 0, "{err}");
    assert!(!err.contains("[crystalline]"), "{err}");
}

#[test]
fn a_custom_endpoint_keeps_the_files() {
    let home = claude_code_home();
    counted_start(home.path(), None, "startup", None);
    record_skills_list(home.path());
    let (_, err) = counted_start(
        home.path(),
        None,
        "startup",
        Some("https://example.invalid"),
    );
    assert_eq!(over_mcp_notices(&err), 0, "{err}");
    let row = claude_row(home.path());
    assert_eq!(row["skills_delivery"], "files", "{row}");
    assert_eq!(
        row["skills_delivery_why"],
        "ANTHROPIC_BASE_URL is set, so this session reads no MCP skills"
    );
    assert_eq!(skill_files(home.path()), 6);
}

#[test]
fn a_clear_counts_nothing() {
    let home = claude_code_home();
    counted_start(home.path(), None, "startup", None);
    let before = claude_row(home.path());
    for source in ["clear", "compact"] {
        counted_start(home.path(), None, source, None);
        assert_eq!(claude_row(home.path()), before, "{source}");
    }
    assert_eq!(skill_files(home.path()), 6);
    counted_start(home.path(), None, "startup", None);
    assert_eq!(claude_row(home.path())["sessions_since_seen"], 2);
}

#[test]
fn override_off_keeps_files_and_on_moves_without_evidence() {
    let home = claude_code_home();
    let config = home.path().join("override.yaml");

    std::fs::write(&config, "skills:\n  mcp:\n    claude-code: off\n").unwrap();
    record_skills_list(home.path());
    counted_start(home.path(), Some(&config), "startup", None);
    let row = claude_row(home.path());
    assert_eq!(row["skills_delivery"], "files", "{row}");
    assert_eq!(
        row["skills_delivery_why"],
        "skills.mcp is set to off for this harness"
    );
    assert_eq!(skill_files(home.path()), 6);

    let home = claude_code_home();
    std::fs::write(&config, "skills:\n  mcp:\n    claude-code: on\n").unwrap();
    let (_, err) = counted_start(home.path(), Some(&config), "startup", None);
    assert_eq!(over_mcp_notices(&err), 1, "{err}");
    let row = claude_row(home.path());
    assert_eq!(row["skills_delivery"], "mcp", "{row}");
    assert_eq!(
        row["skills_delivery_why"],
        "skills.mcp is set to on for this harness"
    );
    assert_eq!(skill_files(home.path()), 0);
}

#[test]
fn serving_off_keeps_the_files_whatever_the_bridge_recorded() {
    let home = claude_code_home();
    let config = home.path().join("serve-off.yaml");
    std::fs::write(&config, "skills:\n  serve: false\n").unwrap();
    record_skills_list(home.path());
    counted_start(home.path(), Some(&config), "startup", None);
    let row = claude_row(home.path());
    assert_eq!(row["skills_delivery"], "files", "{row}");
    assert_eq!(row["skills_delivery_why"], "skills.serve is off");
    assert_eq!(skill_files(home.path()), 6);
}

/// The session step stays inside the session-start budget too.
#[test]
fn a_counted_session_start_stays_under_500ms() {
    let home = claude_code_home();
    record_skills_list(home.path());
    let start = Instant::now();
    counted_start(home.path(), None, "startup", None);
    let elapsed = start.elapsed();
    assert_eq!(claude_row(home.path())["skills_delivery"], "mcp");
    assert!(
        elapsed.as_millis() < 500,
        "a session start that moves the skills took {elapsed:?}"
    );
}

/// Inside an app package the write fence refuses the receipt lock. The
/// session step then skips without a word, as the auto-update does.
#[test]
fn a_fenced_session_start_says_nothing_and_moves_nothing() {
    let home = claude_code_home();
    record_skills_list(home.path());
    let before = claude_row(home.path());
    let mut cmd = crystalline();
    isolate(&mut cmd, home.path());
    let out = cmd
        .env(
            "CRYSTALLINE_TEST_PACKAGE",
            "Claude_1.0.0.0_x64__pzs8sxrjxfjjc",
        )
        .current_dir(fixtures_dir().join("prompt-fixture"))
        .args([
            "prompt",
            "system",
            "--workspace",
            "workspace",
            "--config",
            "config.yaml",
            "--harness",
            "claude-code",
        ])
        .write_stdin(r#"{"source":"startup","session_id":"s1"}"#)
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8(out.stderr).unwrap();
    // The fixture's own MANIFEST warning is the only stderr line.
    assert!(
        !stderr.lines().any(|l| l.starts_with("[crystalline]")),
        "no notice: {stderr}"
    );
    assert_eq!(claude_row(home.path()), before, "the receipt is untouched");
    assert_eq!(skill_files(home.path()), 6);
}

/// A receipt write that fails after the files moved still names the move,
/// then the error.
#[cfg(unix)]
#[test]
fn a_failed_receipt_write_still_names_the_move() {
    use std::os::unix::fs::PermissionsExt;
    let home = claude_code_home();
    record_skills_list(home.path());
    // The lock file must exist before the folder turns read-only, so only
    // the receipt's own write fails.
    counted_start(home.path(), None, "clear", None);
    let state = isolated_state_dir(home.path());
    std::fs::write(state.join("installs.json.lock"), b"").unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (_, err) = counted_start(home.path(), None, "startup", None);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
    let lines: Vec<&str> = err
        .lines()
        .filter(|l| l.starts_with("[crystalline]"))
        .collect();
    let moved = lines
        .iter()
        .position(|l| l.contains("gets its skills over MCP"));
    let failed = lines
        .iter()
        .position(|l| l.contains("Could not record how Claude Code gets its skills"));
    assert!(
        matches!((moved, failed), (Some(m), Some(f)) if m < f),
        "{err}"
    );
    assert_eq!(skill_files(home.path()), 0, "the files did move");
}
