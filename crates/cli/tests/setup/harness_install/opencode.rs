//! `crystalline install opencode` and `crystalline uninstall opencode`.

use super::support::*;
use serde_json::json;

const CRLF: &str =
    include_str!("../../../../core/tests/fixtures/harness/opencode-settings-crlf.json");

const OPENCODE_MD: &str = "# My own OpenCode rules\n\nBe brief.\n";

fn settings_value(b: &Sandbox) -> serde_json::Value {
    crystalline_core::jsonc_edit::parse_value(
        &std::fs::read_to_string(b.home.join(".config/opencode/opencode.jsonc")).unwrap(),
    )
    .unwrap()
}

fn row(b: &Sandbox) -> serde_json::Value {
    receipt(b)["installs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["harness"] == "opencode")
        .unwrap()
        .clone()
}

#[test]
fn a_fresh_install_writes_mcp_and_skills() {
    let b = sandbox();
    cmd(&b).args(["install", "opencode"]).assert().success();
    let v = settings_value(&b);

    // OpenCode V2 uses nested structure: mcp.servers.crystalline
    assert!(v["mcp"]["servers"]["crystalline"].is_object());
    let entry = &v["mcp"]["servers"]["crystalline"];
    assert_eq!(entry["type"], "local");

    // Command should be an array: [program, "mcp", "--harness", "opencode"]
    let command = entry["command"].as_array().unwrap();
    assert_eq!(command.len(), 4);
    assert!(command[1].as_str().unwrap() == "mcp");
    assert!(command[2].as_str().unwrap() == "--harness");
    assert!(command[3].as_str().unwrap() == "opencode");

    // No hooks should be written (OpenCode V2 has no hooks system)
    assert!(v.get("hooks").is_none());

    assert!(
        b.home
            .join(".config/opencode/skills/crystalline-routing/SKILL.md")
            .is_file()
    );
    assert!(!b.home.join(".config/opencode/OPENCODE.md").exists());
    assert_eq!(
        row(&b)["parts"],
        json!({"mcp": true, "hooks": false, "skills": true})
    );
    cmd(&b).args(["uninstall", "opencode"]).assert().success();
    let text = std::fs::read_to_string(b.home.join(".config/opencode/opencode.jsonc")).unwrap();
    assert!(!text.contains("crystalline"), "{text}");
}

#[test]
fn install_never_creates_or_changes_opencode_md() {
    let b = sandbox();
    write(
        &b.home.join(".config/opencode/OPENCODE.md"),
        OPENCODE_MD.as_bytes(),
    );
    cmd(&b).args(["install", "opencode"]).assert().success();
    assert_eq!(
        std::fs::read_to_string(b.home.join(".config/opencode/OPENCODE.md")).unwrap(),
        OPENCODE_MD
    );
}

#[test]
fn a_second_install_is_byte_identical() {
    let b = sandbox();
    cmd(&b).args(["install", "opencode"]).assert().success();
    let first = std::fs::read_to_string(b.home.join(".config/opencode/opencode.jsonc")).unwrap();
    cmd(&b).args(["install", "opencode"]).assert().success();
    let second = std::fs::read_to_string(b.home.join(".config/opencode/opencode.jsonc")).unwrap();
    assert_eq!(first, second);
}

#[test]
fn the_skip_flags_leave_their_part_alone() {
    let b = sandbox();
    cmd(&b)
        .args(["install", "opencode", "--skip-hooks", "--skip-skills"])
        .assert()
        .success();
    let v = settings_value(&b);
    assert!(v["mcp"]["servers"]["crystalline"].is_object());
    assert!(v.get("hooks").is_none(), "{v}");
    assert!(!b.home.join(".config/opencode/skills").exists());

    let b = sandbox();
    cmd(&b)
        .args(["install", "opencode", "--skip-mcp"])
        .assert()
        .success();
    // When MCP is skipped, the config file may not be created at all
    if b.home.join(".config/opencode/opencode.jsonc").exists() {
        let v = settings_value(&b);
        assert!(v.get("mcp").is_none(), "{v}");
    }
    // No hooks are written for OpenCode V2 anyway

    let b = sandbox();
    cmd(&b)
        .args(["install", "opencode", "--skip-skills"])
        .assert()
        .success();
    let v = settings_value(&b);
    assert!(v["mcp"]["servers"]["crystalline"].is_object());
    assert!(!b.home.join(".config/opencode/skills").exists());
}

#[test]
fn project_scope_is_refused_for_install_and_uninstall() {
    let b = sandbox();
    cmd(&b)
        .args(["install", "opencode", "--project"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("project scope is not supported"));
    cmd(&b)
        .args(["uninstall", "opencode", "--project"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("project scope is not supported"));
}

#[test]
fn a_crlf_settings_file_round_trips_byte_for_byte() {
    let b = sandbox();
    let p = b.home.join(".config/opencode/opencode.jsonc");
    write(&p, CRLF.as_bytes());
    cmd(&b).args(["install", "opencode"]).assert().success();
    let installed = std::fs::read_to_string(&p).unwrap();
    assert!(installed.contains("\"crystalline\""), "{installed}");
    assert!(installed.contains("\r\n"), "CRLF kept");
    assert!(
        !installed.replace("\r\n", "").contains('\n'),
        "no bare LF was introduced: {installed:?}"
    );
    cmd(&b).args(["uninstall", "opencode"]).assert().success();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), CRLF);
}

#[test]
fn a_malformed_settings_file_fails_mcp_and_leaves_the_file() {
    let b = sandbox();
    write(
        &b.home.join(".config/opencode/opencode.jsonc"),
        b"{ \"mcp\": ",
    );
    let out = cmd(&b)
        .args(["--json", "install", "opencode"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["mcp"]["status"], "failed", "{report}");
    // Hooks are not written for OpenCode V2, so no hooks status to check
    assert_eq!(
        std::fs::read(b.home.join(".config/opencode/opencode.jsonc")).unwrap(),
        b"{ \"mcp\": "
    );
    assert!(
        b.home
            .join(".config/opencode/skills/crystalline-routing/SKILL.md")
            .is_file()
    );
    assert_eq!(
        row(&b)["parts"],
        json!({"mcp": false, "hooks": false, "skills": true})
    );
}

#[test]
fn doctor_reports_opencode_mcp_entry_after_install() {
    let b = sandbox();
    cmd(&b).args(["install", "opencode"]).assert().success();

    // Run doctor and check that it reports the OpenCode MCP entry correctly
    let out = cmd(&b)
        .args(["--json", "doctor"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let report: serde_json::Value = serde_json::from_slice(&out).unwrap();

    // Find the opencode entry in the harnesses array
    let harnesses = report["harnesses"].as_array().unwrap();
    let opencode_entry = harnesses
        .iter()
        .find(|h| h["name"] == "opencode")
        .expect("opencode should be in harnesses after install");

    // Check that the MCP entry is reported as up-to-date
    assert_eq!(
        opencode_entry["mcp_entry"], "up-to-date",
        "{opencode_entry}"
    );

    // OpenCode has no hooks, so session_start_hook should be false
    assert_eq!(
        opencode_entry["session_start_hook"], false,
        "{opencode_entry}"
    );

    // Check that the MCP path is correct
    let mcp_path = opencode_entry["mcp_path"].as_str().unwrap();
    assert!(
        mcp_path.contains(".config/opencode/opencode.jsonc"),
        "{mcp_path}"
    );

    // Check that skills are installed
    assert!(
        opencode_entry["skills_installed"].as_u64().unwrap() >= 1,
        "{opencode_entry}"
    );
}

#[test]
fn install_output_shows_not_needed_for_hooks() {
    let b = sandbox();

    // Run install with --json to get the report
    let out = cmd(&b)
        .args(["--json", "install", "opencode"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let report: serde_json::Value = serde_json::from_slice(&out).unwrap();

    // Check that hooks status is "not-needed" (not "failed")
    assert_eq!(report["hooks"]["session_start"], "not-needed", "{report}");

    // Check that the receipt records hooks as false
    assert_eq!(row(&b)["parts"]["hooks"], false, "{report}");
}
