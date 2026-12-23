//! `crystalline install opencode`, `crystalline uninstall opencode` and what
//! doctor says about OpenCode. The sandbox sets `XDG_CONFIG_HOME` to
//! `<home>/config`, so OpenCode's folder is `<home>/config/opencode`.
//!
//! No test starts a real `opencode`: the PATH holds the sandbox's own bin
//! folder only, and [`stand_in`] puts a small script of that name there. The
//! whole folder of tests is unix only, so the script is a shell script.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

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

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn parsed(path: &Path) -> Value {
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

/// What one MCP session said.
struct Session {
    answer: Value,
    /// Everything on stdout after the answer.
    rest: String,
    stderr: String,
}

/// Kills the server when an assertion leaves it running.
struct Server(std::process::Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run `crystalline mcp --embedded` with `args`, send `opener`, read its
/// answer, close stdin and wait for the exit.
fn mcp_session(b: &Sandbox, args: &[&str], opener: &Value) -> Session {
    let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin("crystalline"));
    for (name, value) in crate::common::isolation_env(&b.home) {
        cmd.env(name, value);
    }
    cmd.env_remove("COPILOT_HOME")
        .env_remove("RUST_LOG")
        .env("PATH", &b.bin)
        .args(["mcp", "--embedded"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut server = Server(cmd.spawn().unwrap());
    let mut errors = server.0.stderr.take().unwrap();
    let stderr = std::thread::spawn(move || {
        let mut text = String::new();
        errors.read_to_string(&mut text).unwrap();
        text
    });
    let mut out = BufReader::new(server.0.stdout.take().unwrap());
    let mut stdin = server.0.stdin.take().unwrap();
    writeln!(stdin, "{opener}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let answer = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
    drop(stdin);
    let mut rest = String::new();
    out.read_to_string(&mut rest).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while server.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the server did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
    Session {
        answer,
        rest,
        stderr: stderr.join().unwrap(),
    }
}

fn initialize() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "opencode", "version": "2.5.1"}}})
}

/// The question OpenCode asks first.
fn discover() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}}}})
}

fn receipt_path(b: &Sandbox) -> PathBuf {
    crate::common::isolated_state_dir(&b.home).join("installs.json")
}

/// Make the recorded install one of version 0.0.1 that wrote an older text
/// of `crystalline-capture` and did not know `crystalline-routing` yet.
fn make_older(b: &Sandbox) {
    let skills = b.home.join("config/opencode/skills");
    std::fs::write(skills.join("crystalline-capture/SKILL.md"), "older text").unwrap();
    std::fs::remove_dir_all(skills.join("crystalline-routing")).unwrap();
    let mut book = receipt(b);
    let row = book["installs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|e| e["harness"] == "opencode")
        .unwrap();
    row["version"] = json!("0.0.1");
    let records = row["skills"].as_array_mut().unwrap();
    records.retain(|s| s["name"] != "crystalline-routing");
    let capture = records
        .iter_mut()
        .find(|s| s["name"] == "crystalline-capture")
        .unwrap();
    capture["sha256"] = json!(sha256("older text"));
    write(&receipt_path(b), book.to_string().as_bytes());
}

fn sha256(text: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every file under `dir` with its bytes and its time of change.
fn files_under(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            let changed = path.metadata().unwrap().modified().unwrap();
            found.insert(path.clone(), (std::fs::read(&path).unwrap(), changed));
        }
    }
    found
}

/// OpenCode has no session hook, so the start of its MCP server brings the
/// skills of an older install up to date. The lines about it go to stderr.
#[test]
fn the_start_of_the_mcp_server_refreshes_an_older_install() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    let skills = b.home.join("config/opencode/skills");
    let shipped: Vec<_> = files_under(&skills)
        .into_iter()
        .map(|(path, (bytes, _))| (path, bytes))
        .collect();
    let entry_before = read(&json_file(&b));
    make_older(&b);

    let session = mcp_session(&b, &["--harness", "opencode"], &initialize());
    assert!(
        session.answer["result"]["instructions"].is_string(),
        "{}",
        session.answer
    );
    assert_eq!(session.rest, "", "stdout belongs to MCP");
    let line = format!(
        "[crystalline] Refreshed the opencode install (0.0.1 -> {})",
        env!("CARGO_PKG_VERSION")
    );
    assert!(session.stderr.contains(&line), "{}", session.stderr);

    let now: Vec<_> = files_under(&skills)
        .into_iter()
        .map(|(path, (bytes, _))| (path, bytes))
        .collect();
    assert!(now == shipped, "the shipped skills are back");
    assert_eq!(row(&b)["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(row(&b)["skills"].as_array().unwrap().len(), 6);
    assert_eq!(read(&json_file(&b)), entry_before);
}

#[test]
fn the_start_of_the_mcp_server_writes_nothing_at_the_same_version() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    let config = b.home.join("config/opencode");
    let before = files_under(&config);
    let book = receipt_path(&b);
    let book_before = (read(&book), book.metadata().unwrap().modified().unwrap());

    let session = mcp_session(&b, &["--harness", "opencode"], &initialize());
    assert!(session.answer["result"].is_object(), "{}", session.answer);
    assert!(
        !session.stderr.contains("[crystalline]"),
        "{}",
        session.stderr
    );
    assert!(files_under(&config) == before);
    assert_eq!(
        (read(&book), book.metadata().unwrap().modified().unwrap()),
        book_before
    );
}

/// The other harnesses refresh at their session hook, so their MCP server
/// leaves an older install as it is.
#[test]
fn the_mcp_server_of_another_harness_refreshes_nothing() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    make_older(&b);
    let before = read(&receipt_path(&b));
    for args in [
        &[][..],
        &["--harness", "claude-code"],
        &["--harness", "gemini"],
        &["--harness", "nextgen"],
    ] {
        let session = mcp_session(&b, args, &initialize());
        assert!(session.answer["result"].is_object(), "{}", session.answer);
        assert_eq!(read(&receipt_path(&b)), before, "{args:?}");
        assert!(
            !session.stderr.contains("Refreshed"),
            "{args:?}: {}",
            session.stderr
        );
    }
}

/// A refresh that cannot do its work never stops the server.
#[test]
fn the_mcp_server_starts_when_the_refresh_fails() {
    // The receipt does not parse: it stays as it is.
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    write(&receipt_path(&b), b"{ \"installs\": ");
    let session = mcp_session(&b, &["--harness", "opencode"], &initialize());
    assert!(session.answer["result"].is_object(), "{}", session.answer);
    assert_eq!(read(&receipt_path(&b)), "{ \"installs\": ");

    // A file stands where the skills folder belongs.
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    make_older(&b);
    let skills = b.home.join("config/opencode/skills");
    std::fs::remove_dir_all(&skills).unwrap();
    std::fs::write(&skills, "in the way").unwrap();
    let session = mcp_session(&b, &["--harness", "opencode"], &initialize());
    assert!(session.answer["result"].is_object(), "{}", session.answer);
    assert_eq!(session.rest, "");
    assert!(
        session
            .stderr
            .contains("Refreshing the opencode install to"),
        "{}",
        session.stderr
    );
    assert_eq!(row(&b)["version"], "0.0.1");
}

/// No hook brings the routing block to OpenCode, so the install must not
/// shorten the instructions its MCP server gives.
#[test]
fn the_full_routing_block_reaches_opencode_over_mcp() {
    let b = sandbox();
    let kb = b.home.join("kb");
    human(&b, &["domain", "init", kb.to_str().unwrap()]);
    human(
        &b,
        &["domain", "add", "kb", kb.to_str().unwrap(), "--no-sync"],
    );
    human(&b, &["install", "opencode"]);
    let block = |args: &[&str], opener: &Value| {
        let session = mcp_session(&b, args, opener);
        session.answer["result"]["instructions"]
            .as_str()
            .unwrap_or_else(|| panic!("{}", session.answer))
            .to_string()
    };
    for opener in [initialize(), discover()] {
        let full = block(&[], &opener);
        assert!(full.contains("CRYSTALLINE KNOWLEDGE ROUTING"), "{full}");
        assert!(full.contains("\n- kb:"), "{full}");
        assert_eq!(block(&["--harness", "opencode"], &opener), full);
    }

    // A receipt that claims a hook is what shortens the block, so the
    // comparison above can fail.
    let mut book = receipt(&b);
    book["installs"][0]["parts"]["hooks"] = json!(true);
    write(&receipt_path(&b), book.to_string().as_bytes());
    let short = block(&["--harness", "opencode"], &initialize());
    assert!(!short.contains("\n- kb:"), "{short}");
}

/// Doctor and the install name the start of the MCP server, not a session
/// start OpenCode does not tell Crystalline about.
#[test]
fn the_texts_about_the_refresh_name_the_mcp_server() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    make_older(&b);
    let block = doctor_block(&b);
    assert!(
        block.contains(&format!(
            "installed by 0.0.1, this binary is {} (refreshes when OpenCode next starts the MCP server, or now with `crystalline install opencode`)",
            env!("CARGO_PKG_VERSION")
        )),
        "{block}"
    );
    assert!(
        block.contains(
            "not installed yet: crystalline-routing (new in this version, installed when OpenCode next starts the MCP server, or now with `crystalline install opencode`)"
        ),
        "{block}"
    );
    assert!(!block.contains("session start"), "{block}");

    // The receipt cannot be written.
    let b = sandbox();
    std::fs::create_dir_all(receipt_path(&b)).unwrap();
    let text = human(&b, &["install", "opencode"]);
    assert!(
        text.contains("Could not write the install receipt")
            && text.contains(
                "The refresh at the start of the MCP server will not cover this install until a later `crystalline install` succeeds."
            ),
        "{text}"
    );
    assert!(!text.contains("Session-start"), "{text}");
}

/// Beside Claude Code the skills are Claude Code's, and only its own install
/// brings them up to date: doctor names that command, not OpenCode's.
#[test]
fn doctor_names_the_install_that_writes_the_covered_skills() {
    let b = sandbox();
    human(&b, &["install", "claude-code", "--skip-mcp"]);
    human(&b, &["install", "opencode"]);
    let mut book = receipt(&b);
    let mut capture = Value::Null;
    for row in book["installs"].as_array_mut().unwrap() {
        row["version"] = json!("0.0.1");
        for skill in row["skills"].as_array_mut().unwrap() {
            if skill["name"] == "crystalline-capture" {
                skill["sha256"] = json!(sha256("older text"));
                capture = skill.clone();
            }
        }
    }
    assert!(capture.is_object(), "{book}");
    write(&receipt_path(&b), book.to_string().as_bytes());
    let skill = b.home.join(".claude/skills/crystalline-capture/SKILL.md");
    write(&skill, b"older text");

    let block = doctor_block(&b);
    assert!(
        block.contains(
            "(refreshes when OpenCode next starts the MCP server, its skills come with `crystalline install claude-code`)"
        ),
        "{block}"
    );
    human(&b, &["install", "opencode"]);
    assert_eq!(read(&skill), "older text");
    human(&b, &["install", "claude-code", "--skip-mcp"]);
    assert_ne!(read(&skill), "older text");
}

/// Only a session hook changes how a harness gets its skills, so doctor
/// promises no change for an override.
#[test]
fn doctor_promises_no_change_of_the_skill_delivery() {
    let b = sandbox();
    human(&b, &["install", "opencode"]);
    write(
        &b.home.join("config/crystalline/config.yaml"),
        b"domains: {}\nskills:\n  mcp:\n    opencode: on\n",
    );
    let block = doctor_block(&b);
    assert!(block.contains("Override: on"), "{block}");
    assert!(block.contains("Skills: as files"), "{block}");
    assert!(!block.contains("session start"), "{block}");
}
