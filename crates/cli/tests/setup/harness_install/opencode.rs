//! `crystalline install opencode`, `crystalline uninstall opencode` and what
//! doctor says about OpenCode. The sandbox sets `XDG_CONFIG_HOME` to
//! `<home>/config`, so OpenCode's folder is `<home>/config/opencode`.
//!
//! No test starts a real `opencode`: the PATH holds the sandbox's own bin
//! folder only, and [`stand_in`] puts a small script of that name there. The
//! whole folder of tests is unix only, so the script is a shell script.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::support::*;
use serde_json::{Value, json};

const CRLF: &str =
    include_str!("../../../../core/tests/fixtures/harness/opencode-settings-crlf.json");

/// A file of the person without an MCP entry.
const PLAIN: &str = "{\n  // mine\n  \"model\": \"example/large\"\n}\n";

/// A file that holds the entry install writes.
const OURS: &str = "{\n  \"mcp\": {\n    \"servers\": {\n      \"crystalline\": {\n        \"type\": \"local\",\n        \"command\": [\"crystalline\", \"mcp\", \"--harness\", \"opencode\"]\n      }\n    }\n  }\n}\n";

fn json_file(b: &Sandbox) -> PathBuf {
    b.home.join("config/opencode/opencode.json")
}

fn jsonc_file(b: &Sandbox) -> PathBuf {
    b.home.join("config/opencode/opencode.jsonc")
}

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn parsed(path: &std::path::Path) -> Value {
    crystalline_core::jsonc_edit::parse_value(&read(path)).unwrap()
}

fn entry() -> Value {
    json!({"type": "local", "command": ["crystalline", "mcp", "--harness", "opencode"]})
}

fn row(b: &Sandbox) -> Value {
    receipt(b)["installs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["harness"] == "opencode")
        .unwrap()
        .clone()
}

/// Run with `--json` and read the report.
fn report(b: &Sandbox, args: &[&str]) -> Value {
    let out = cmd(b)
        .arg("--json")
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&out).unwrap()
}

/// Run and read what a person sees.
fn human(b: &Sandbox, args: &[&str]) -> String {
    let out = cmd(b).args(args).assert().success().get_output().clone();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The doctor entry for OpenCode, `None` when doctor does not list it.
fn doctor_row(report: &Value) -> Option<Value> {
    report["harnesses"]
        .as_array()?
        .iter()
        .find(|h| h["name"] == "opencode")
        .cloned()
}

/// The lines a person reads under OpenCode in doctor's output.
fn doctor_block(b: &Sandbox) -> String {
    let text = human(b, &["doctor"]);
    let from = text.find("  opencode (").expect("listed");
    text[from..]
        .lines()
        .enumerate()
        .take_while(|(i, l)| *i == 0 || l.starts_with("    "))
        .map(|(_, l)| format!("{l}\n"))
        .collect()
}

/// An `opencode` on the sandbox's PATH that runs `body`.
fn stand_in(b: &Sandbox, body: &str) {
    let path = b.bin.join("opencode");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn skills_in(b: &Sandbox, rel: &str) -> usize {
    std::fs::read_dir(b.home.join(rel))
        .map(|d| d.count())
        .unwrap_or(0)
}

#[test]
fn a_fresh_install_creates_opencode_json_and_the_skills() {
    let b = sandbox();
    let r = report(&b, &["install", "opencode"]);
    assert_eq!(r["mcp"]["status"], "registered", "{r}");
    assert_eq!(
        parsed(&json_file(&b)),
        json!({"mcp": {"servers": {"crystalline": entry()}}})
    );
    assert!(!jsonc_file(&b).exists());
    assert_eq!(skills_in(&b, "config/opencode/skills"), 6);
    assert_eq!(
        row(&b)["parts"],
        json!({"mcp": true, "hooks": false, "skills": true})
    );
    assert_eq!(row(&b)["version"], env!("CARGO_PKG_VERSION"));

    let r = report(&b, &["uninstall", "opencode"]);
    assert_eq!(r["mcp"]["status"], "removed", "{r}");
    assert_eq!(r["hooks"]["session_start"], "not-needed", "{r}");
    assert_eq!(parsed(&json_file(&b)), json!({}));
    assert_eq!(skills_in(&b, "config/opencode/skills"), 0);
}

/// OpenCode has no session hook: that is no failure, nothing asks for one
/// and `--skip-hooks` makes no difference.
#[test]
fn the_hook_part_is_not_needed() {
    let mut seen = Vec::new();
    for flags in [
        &["install", "opencode"][..],
        &["install", "opencode", "--skip-hooks"],
    ] {
        let b = sandbox();
        let text = human(&b, flags);
        assert!(text.contains("SessionStart hook: not needed"), "{text}");
        for wrong in ["failed", "was not installed", "The hooks run", "skipped"] {
            assert!(!text.contains(wrong), "{wrong}: {text}");
        }
        assert!(!text.contains("Settings file:"), "{text}");
        let r = report(&b, flags);
        assert_eq!(
            r["hooks"],
            json!({"session_start": "not-needed", "written": false}),
            "{r}"
        );
        assert_eq!(row(&b)["parts"]["hooks"], false);
        seen.push(text.replace(&b.home.display().to_string(), "~"));
    }
    assert_eq!(seen[0], seen[1]);
}

/// Without a crystalline on the PATH the notice speaks of OpenCode, not of
/// hooks it does not have.
#[test]
fn the_path_notice_names_opencode_and_no_hooks() {
    let b = sandbox();
    let real = assert_cmd::cargo::cargo_bin("crystalline");
    std::fs::remove_file(b.bin.join("crystalline")).unwrap();
    assert!(real.is_file());
    let text = human(&b, &["install", "opencode"]);
    assert!(
        text.contains("OpenCode runs `crystalline` from your PATH"),
        "{text}"
    );
    assert!(!text.contains("hooks"), "{text}");
}

#[test]
fn the_entry_goes_into_the_file_opencode_itself_would_use() {
    // Only opencode.jsonc is there.
    let b = sandbox();
    write(&jsonc_file(&b), PLAIN.as_bytes());
    human(&b, &["install", "opencode"]);
    assert_eq!(
        parsed(&jsonc_file(&b))["mcp"]["servers"]["crystalline"],
        entry()
    );
    assert!(read(&jsonc_file(&b)).contains("// mine"));
    assert!(!json_file(&b).exists());
    human(&b, &["uninstall", "opencode"]);
    assert_eq!(read(&jsonc_file(&b)), PLAIN);
    assert!(!json_file(&b).exists());

    // Both are there: opencode.json.
    let b = sandbox();
    write(&json_file(&b), PLAIN.as_bytes());
    write(&jsonc_file(&b), PLAIN.as_bytes());
    human(&b, &["install", "opencode"]);
    assert_eq!(
        parsed(&json_file(&b))["mcp"]["servers"]["crystalline"],
        entry()
    );
    assert_eq!(read(&jsonc_file(&b)), PLAIN);
}

/// Our entry in opencode.jsonc counts for OpenCode, also when opencode.json
/// appears later: a repeat and doctor find it there.
#[test]
fn an_entry_in_opencode_jsonc_is_found_beside_opencode_json() {
    let b = sandbox();
    write(&jsonc_file(&b), OURS.as_bytes());
    write(&json_file(&b), PLAIN.as_bytes());
    let r = report(&b, &["install", "opencode"]);
    assert_eq!(r["mcp"]["status"], "already-present", "{r}");
    assert_eq!(read(&json_file(&b)), PLAIN);
    assert_eq!(read(&jsonc_file(&b)), OURS);
    let d = doctor_row(&report(&b, &["doctor"])).expect("listed");
    assert_eq!(d["mcp_entry"], "up-to-date", "{d}");
    assert!(
        d["mcp_path"].as_str().unwrap().ends_with("opencode.jsonc"),
        "{d}"
    );
}

#[test]
fn uninstall_clears_both_files() {
    let b = sandbox();
    write(&json_file(&b), OURS.as_bytes());
    write(&jsonc_file(&b), OURS.as_bytes());
    let text = human(&b, &["uninstall", "opencode"]);
    assert_eq!(parsed(&json_file(&b)), json!({}));
    assert_eq!(parsed(&jsonc_file(&b)), json!({}));
    assert!(
        text.contains(&format!(
            "The MCP entry in {} was removed too.",
            jsonc_file(&b).display()
        )),
        "{text}"
    );
}

#[test]
fn a_second_install_changes_no_byte() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    let before = read(&json_file(&b));
    let r = report(&b, &["install", "opencode"]);
    assert_eq!(r["mcp"]["status"], "already-present", "{r}");
    assert!(r.get("backups").is_none(), "{r}");
    assert_eq!(read(&json_file(&b)), before);
    assert!(!jsonc_file(&b).exists());
}

/// The fixture has CRLF line endings, comments and an entry in the older
/// format directly under `mcp`.
#[test]
fn comments_crlf_and_an_old_style_entry_come_back_byte_for_byte() {
    let b = sandbox();
    write(&json_file(&b), CRLF.as_bytes());
    human(&b, &["install", "opencode"]);
    let with = read(&json_file(&b));
    let v = parsed(&json_file(&b));
    assert_eq!(v["mcp"]["servers"], json!({"crystalline": entry()}));
    assert_eq!(v["mcp"]["weather"]["command"][0], "weather-mcp");
    assert!(with.contains("// An entry in the older format."), "{with}");
    assert!(with.contains("/* the big one */"), "{with}");
    assert!(
        !with.replace("\r\n", "").contains('\n'),
        "no bare LF was introduced: {with:?}"
    );
    human(&b, &["uninstall", "opencode"]);
    assert_eq!(read(&json_file(&b)), CRLF);
}

/// Settings a person added to the entry make it theirs.
#[test]
fn a_customised_entry_is_left_alone() {
    for (key, value) in [
        ("disabled", "true"),
        ("disabled", "false"),
        ("environment", "{\"RUST_LOG\": \"debug\"}"),
        ("codemode", "false"),
    ] {
        let b = sandbox();
        let text = OURS.replace(
            "\"type\": \"local\",",
            &format!("\"type\": \"local\",\n        \"{key}\": {value},"),
        );
        write(&json_file(&b), text.as_bytes());
        let r = report(&b, &["install", "opencode"]);
        assert_eq!(r["mcp"]["status"], "already-present-customised", "{r}");
        assert_eq!(read(&json_file(&b)), text, "{key}");
        let r = report(&b, &["uninstall", "opencode"]);
        assert_eq!(r["mcp"]["status"], "kept-customised", "{r}");
        assert_eq!(read(&json_file(&b)), text, "{key}");
        let r = report(&b, &["uninstall", "opencode", "--force"]);
        assert_eq!(r["mcp"]["status"], "removed-forced", "{r}");
        assert_eq!(parsed(&json_file(&b)), json!({}), "{key}");
    }
}

#[test]
fn a_malformed_file_fails_the_mcp_part_only_and_stays_as_it_is() {
    let b = sandbox();
    write(&jsonc_file(&b), b"{ \"mcp\": ");
    let r = report(&b, &["install", "opencode"]);
    assert_eq!(r["mcp"]["status"], "failed", "{r}");
    assert!(
        r["mcp"]["error"]
            .as_str()
            .unwrap()
            .contains("opencode.jsonc"),
        "{r}"
    );
    assert_eq!(r["hooks"]["session_start"], "not-needed", "{r}");
    assert_eq!(read(&jsonc_file(&b)), "{ \"mcp\": ");
    assert!(!json_file(&b).exists());
    assert_eq!(skills_in(&b, "config/opencode/skills"), 6);
    assert_eq!(
        row(&b)["parts"],
        json!({"mcp": false, "hooks": false, "skills": true})
    );
}

#[test]
fn the_config_folder_follows_xdg_config_home() {
    // Set to a folder of its own.
    let b = sandbox();
    let xdg = b.home.join("elsewhere");
    cmd(&b)
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["install", "opencode"])
        .assert()
        .success();
    assert!(xdg.join("opencode/opencode.json").is_file());
    assert_eq!(skills_in(&b, "elsewhere/opencode/skills"), 6);
    assert!(!b.home.join(".config/opencode").exists());

    // Set to an empty string, and not set: ~/.config.
    for empty in [true, false] {
        let b = sandbox();
        let mut c = cmd(&b);
        if empty {
            c.env("XDG_CONFIG_HOME", "");
        } else {
            c.env_remove("XDG_CONFIG_HOME");
        }
        c.args(["install", "opencode"]).assert().success();
        assert!(
            b.home.join(".config/opencode/opencode.json").is_file(),
            "empty: {empty}"
        );
        assert_eq!(skills_in(&b, ".config/opencode/skills"), 6);
        assert!(!b.home.join("config/opencode").exists());
    }
}

/// OpenCode reads `~/.claude/skills` too, so beside Claude Code it gets no
/// copy of its own until Claude Code leaves.
#[test]
fn claude_code_covers_the_skills_until_it_is_uninstalled() {
    let b = sandbox();
    human(&b, &["install", "claude-code", "--skip-mcp"]);
    let r = report(&b, &["install", "opencode"]);
    assert_eq!(r["skills"]["covered_by"], "claude-code", "{r}");
    assert_eq!(skills_in(&b, "config/opencode/skills"), 0);
    human(&b, &["uninstall", "claude-code"]);
    assert_eq!(skills_in(&b, ".claude/skills"), 0);
    assert_eq!(skills_in(&b, "config/opencode/skills"), 6);
}

#[test]
fn opencode_1_is_refused_and_nothing_is_written() {
    for (answer, version) in [
        ("1.1.4", "1.1.4"),
        ("opencode v1.1.4", "1.1.4"),
        ("0.15.3", "0.15.3"),
    ] {
        let b = sandbox();
        stand_in(&b, &format!("echo '{answer}'"));
        let out = cmd(&b)
            .args(["install", "opencode"])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let err = String::from_utf8_lossy(&out);
        assert!(
            err.contains(&format!(
                "OpenCode {version} is installed, but Crystalline needs OpenCode 2 or later. Update OpenCode and run the install again."
            )),
            "{err}"
        );
        assert!(!b.home.join("config/opencode").exists());
        assert!(
            !crate::common::isolated_state_dir(&b.home)
                .join("installs.json")
                .exists()
        );
    }
}

#[test]
fn opencode_2_and_an_answer_without_a_version_go_on() {
    for body in [
        "echo 'opencode v2.5.1'",
        "echo '2.0.0'",
        "echo '10.0.0'",
        "echo 'hello 1.2.3 there'",
        "echo 'local'",
        // Preview builds of OpenCode 2 do not say which version they are.
        "echo '0.0.0'",
        "echo '0.0.0-next-202612150830'",
        "echo 'opencode v0.0.0-dev-202612150830'",
        "exit 3",
        "echo '1.1.4'; exit 1",
    ] {
        let b = sandbox();
        stand_in(&b, body);
        human(&b, &["install", "opencode"]);
        assert!(json_file(&b).is_file(), "{body}");
    }
}

/// Stops a process a stand-in started, also when an assertion fails.
struct Stop(libc::pid_t);

impl Drop for Stop {
    fn drop(&mut self) {
        // SAFETY: a plain signal to the child this test's script started.
        unsafe {
            libc::kill(self.0, libc::SIGKILL);
        }
    }
}

/// An `opencode` that never answers costs the five seconds and no more,
/// also when a program it started keeps its output open. The install goes
/// on and no `sleep` stays behind.
#[test]
fn an_opencode_that_does_not_answer_does_not_hold_the_install() {
    // Each script notes the pid of its sleep: its own, which the install
    // stops at the limit, and that of a child, which this test stops.
    for (body, stopped_by_install) in [
        ("echo $$ > PID\nexec /bin/sleep 60", true),
        (
            "/bin/sleep 60 &\necho $! > PID\necho 'opencode v2.5.1'",
            false,
        ),
    ] {
        let b = sandbox();
        let pid_file = b.home.join("pid");
        stand_in(
            &b,
            &body.replace("PID", &format!("'{}'", pid_file.display())),
        );
        let started = std::time::Instant::now();
        let out = cmd(&b).args(["install", "opencode"]).output().unwrap();
        let took = started.elapsed();
        let pid: libc::pid_t = read(&pid_file).trim().parse().unwrap();
        if stopped_by_install {
            // SAFETY: signal 0 only asks whether the process is there.
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "still running");
        }
        let _stop = (!stopped_by_install).then(|| Stop(pid));
        assert!(took < std::time::Duration::from_secs(30), "{body}");
        assert!(out.status.success(), "{body}: {out:?}");
        assert!(json_file(&b).is_file(), "{body}");
    }
}

#[test]
fn uninstall_never_asks_for_the_version() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    let asked = b.home.join("asked");
    stand_in(&b, &format!("echo x > '{}'; echo '1.1.4'", asked.display()));
    let r = report(&b, &["uninstall", "opencode"]);
    assert_eq!(r["mcp"]["status"], "removed", "{r}");
    assert!(!asked.exists());
}

#[test]
fn doctor_after_an_install_is_up_to_date_and_misses_no_hook() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    let d = doctor_row(&report(&b, &["doctor"])).expect("listed");
    let file = json_file(&b).display().to_string();
    assert_eq!(d["mcp_entry"], "up-to-date", "{d}");
    assert_eq!(d["mcp_path"], file, "{d}");
    assert_eq!(d["settings_path"], file, "{d}");
    assert_eq!(d["skills_installed"], 6, "{d}");
    assert!(d["settings_parse_error"].is_null(), "{d}");
    let block = doctor_block(&b);
    assert!(
        block.contains(&format!("MCP entry: up-to-date ({file})")),
        "{block}"
    );
    for wrong in ["hook", "partial setup", "[problem]"] {
        assert!(!block.contains(wrong), "{wrong}: {block}");
    }

    // The file is gone, the install is still recorded: said without a word
    // about hooks.
    std::fs::remove_file(json_file(&b)).unwrap();
    let block = doctor_block(&b);
    assert!(
        block.contains(&format!("MCP entry: missing ({file})")),
        "{block}"
    );
    assert!(!block.contains("hook"), "{block}");
}

/// A person's own OpenCode files, also a broken one, are no trace of ours.
#[test]
fn doctor_is_silent_about_opencode_without_anything_of_ours() {
    for text in [PLAIN, "{ \"mcp\": "] {
        let b = sandbox();
        human(&b, &["install", "claude-code", "--skip-mcp"]);
        write(&json_file(&b), text.as_bytes());
        let r = report(&b, &["doctor"]);
        assert!(r["harnesses"].is_array(), "{r}");
        assert_eq!(doctor_row(&r), None, "{text}");
    }
}

#[test]
fn doctor_names_a_broken_file_once_opencode_is_installed() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    write(&jsonc_file(&b), b"{ \"mcp\": ");
    let out = cmd(&b)
        .args(["--json", "doctor"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let d = doctor_row(&serde_json::from_slice(&out).unwrap()).expect("listed");
    assert!(
        d["mcp_parse_error"]
            .as_str()
            .unwrap()
            .contains(&jsonc_file(&b).display().to_string()),
        "{d}"
    );
}

#[test]
fn project_scope_is_refused() {
    let b = sandbox();
    for verb in ["install", "uninstall"] {
        let out = cmd(&b)
            .args([verb, "opencode", "--project"])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        assert!(
            String::from_utf8_lossy(&out)
                .contains("project scope is not supported for OpenCode yet; run without --project")
        );
    }
    assert!(!b.home.join("config/opencode").exists());
}

#[test]
fn the_help_names_the_command() {
    let b = sandbox();
    for verb in ["install", "uninstall"] {
        let text = human(&b, &[verb, "--help"]);
        assert!(text.contains("- opencode:"), "{text}");
    }
}
