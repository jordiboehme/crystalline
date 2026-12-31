//! `crystalline evolve` and `crystalline reflect` status, run, watch and
//! prompt against a real daemon, with a fake `claude` on PATH that prints
//! the stream a headless session prints and notes how it was called.
//!
//! Evolve is the loop under test: a summary pair without its reciprocal
//! (V103) is a mechanical finding, so the domain is due without any
//! Reflection set up.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::daemon_env::DaemonEnv;

/// The summary block a fake agent ends with.
const SUMMARY: &str =
    "Fixed one reciprocal.\\n\\nDone: 1\\nLeft for a person: 0\\nErrors: 0\\nNothing waits.";

/// A stream line of a fake agent that calls a tool that writes.
const WROTE: &str = r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"mcp__crystalline__write_engram","input":{}}]}}'"#;

/// A stream line of a fake agent that reads the evolve loop's queue.
const READ_QUEUE: &str = r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"mcp__crystalline__evolve_engrams","input":{}}]}}'"#;

/// A stream line of a fake agent that reads a file and nothing else.
const READ_A_FILE: &str = r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{}}]}}'"#;

fn manifest(name: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n- Everything about {name}\n\n## When to Use\n\n- Route here for {name} questions\n"
    )
}

fn engram(title: &str, permalink: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-09-01\n---\n\n# {title}\n\n{body}\n"
    )
}

/// A daemon serving `busy` (one mechanical finding) and `quiet` (none).
fn env_with_domains(tag: &str) -> DaemonEnv {
    env_with_domains_and(tag, "")
}

/// [`env_with_domains`] with `extra` appended to the daemon's config.
fn env_with_domains_and(tag: &str, extra: &str) -> DaemonEnv {
    let mut env = DaemonEnv::new(tag);
    let busy = env.dir.join("kb-busy");
    let quiet = env.dir.join("kb-quiet");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::create_dir_all(&quiet).unwrap();
    std::fs::write(busy.join("MANIFEST.md"), manifest("busy")).unwrap();
    std::fs::write(
        busy.join("summary-doc.md"),
        engram(
            "Summary doc",
            "summary-doc",
            "The distilled version of the migration write-up.\n\n- summarizes [[Full text doc]]\n- [context] written after the migration closed",
        ),
    )
    .unwrap();
    std::fs::write(
        busy.join("full-text-doc.md"),
        engram(
            "Full text doc",
            "full-text-doc",
            "The full migration write-up with the shard tables.\n\n- [context] the source the summary was cut from\n- [lesson] keep the tables out of the summary",
        ),
    )
    .unwrap();
    std::fs::write(quiet.join("MANIFEST.md"), manifest("quiet")).unwrap();
    let config = env.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "service:\n  response_format: json\ndomains:\n  busy:\n    path: {}\n  quiet:\n    path: {}\n{extra}",
            busy.display(),
            quiet.display()
        ),
    )
    .unwrap();
    env.serve();
    let start = Instant::now();
    loop {
        let s = status_json(&env, "busy");
        if s["domains"][0]["counts"]["mechanical"].as_u64() >= Some(1) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "busy never became due: {s}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    env
}

impl DaemonEnv {
    fn bin_dir(&self) -> PathBuf {
        self.dir.join("bin")
    }

    fn calls_file(&self) -> PathBuf {
        self.dir.join("claude-calls")
    }

    /// A `claude` that notes its argv, its MCP config's path and mode, runs
    /// `extra` (shell), prints an init line, an assistant message with
    /// `text` and a result line, and exits `code`.
    fn fake_claude(&self, extra: &str, text: &str, code: i32) {
        let dir = self.bin_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let calls = self.calls_file();
        let script = format!(
            r#"#!/bin/sh
cfg=""
skills=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--mcp-config" ]; then cfg="$a"; fi
  if [ "$prev" = "--append-system-prompt-file" ]; then skills="$a"; fi
  prev="$a"
done
mode=$(stat -c %a "$cfg" 2>/dev/null || stat -f %Lp "$cfg")
{{
  echo "call"
  echo "cfg=$cfg"
  echo "mode=$mode"
  for a in "$@"; do echo "arg=$a"; done
  if [ -n "$skills" ]; then
    echo "skills_mode=$(stat -c %a "$skills" 2>/dev/null || stat -f %Lp "$skills")"
    echo "skills<<"
    cat "$skills"
    echo ">>skills"
  fi
}} >> "{calls}"
echo '{{"type":"system","subtype":"init","tools":[]}}'
{extra}
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{text}"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"{text}"}}'
exit {code}
"#,
            calls = calls.display(),
        );
        let path = dir.join("claude");
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.calls_file()).unwrap_or_default()
    }

    /// The CLI with this environment and the fake's folder first on PATH.
    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = crate::common::crystalline_std();
        self.apply(&mut cmd);
        let path = format!("{}:/usr/bin:/bin", self.bin_dir().display());
        cmd.env("PATH", path)
            .env(
                "CRYSTALLINE_BIN",
                assert_cmd::cargo::cargo_bin("crystalline"),
            )
            .args(args);
        cmd
    }

    fn output(&self, args: &[&str]) -> Output {
        self.cli(args).output().unwrap()
    }
}

fn status_json(env: &DaemonEnv, domain: &str) -> Value {
    let out = env.output(&["--json", "evolve", "status", "--domain", domain]);
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!(
            "status json: {e}: {text} {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn code(out: &Output) -> Option<i32> {
    out.status.code()
}

fn explain(out: &Output) -> String {
    format!(
        "code {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn status_exit_codes_follow_due() {
    let env = env_with_domains("st");
    let busy = env.output(&["evolve", "status", "--domain", "busy"]);
    assert_eq!(code(&busy), Some(0), "{}", explain(&busy));
    let line = String::from_utf8_lossy(&busy.stdout).into_owned();
    assert!(
        line.starts_with("busy: due (") && line.contains("mechanical 1"),
        "{}",
        explain(&busy)
    );
    let quiet = env.output(&["evolve", "status", "--domain", "quiet"]);
    assert_eq!(code(&quiet), Some(1), "{}", explain(&quiet));
    assert!(
        String::from_utf8_lossy(&quiet.stdout).contains("quiet: nothing due"),
        "{}",
        explain(&quiet)
    );
    // Without counts nothing due is worked out: the line says so, and the
    // exit code does not claim that nothing is due.
    let cheap = env.output(&["evolve", "status", "--domain", "quiet", "--no-counts"]);
    assert_eq!(code(&cheap), Some(0), "{}", explain(&cheap));
    assert_eq!(
        String::from_utf8_lossy(&cheap.stdout).trim(),
        "quiet: not counted",
        "{}",
        explain(&cheap)
    );
    let all = env.output(&["evolve", "status"]);
    assert_eq!(code(&all), Some(0), "{}", explain(&all));
    let unknown = env.output(&["evolve", "status", "--domain", "nope"]);
    assert_eq!(code(&unknown), Some(2), "{}", explain(&unknown));
    // Reflect is another loop: nothing is due there, and that is exit 1.
    let reflect = env.output(&["reflect", "status", "--domain", "busy"]);
    assert_ne!(code(&reflect), Some(0), "{}", explain(&reflect));
}

#[test]
fn status_without_a_daemon_is_an_error_that_says_how_to_start_one() {
    let env = DaemonEnv::new("nod");
    let out = env.output(&["evolve", "status"]);
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Start the daemon (crystalline serve)"),
        "{}",
        explain(&out)
    );
}

#[test]
fn run_records_the_run_and_releases_the_lease() {
    let env = env_with_domains("rr");
    env.fake_claude("", SUMMARY, 0);
    let logs = env.dir.join("logs");
    let out = env.output(&[
        "evolve",
        "run",
        "--domain",
        "busy",
        "--runner",
        "k8s",
        "--log-dir",
        logs.to_str().unwrap(),
    ]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));

    let calls = env.calls();
    assert_eq!(calls.matches("call\n").count(), 1, "{calls}");
    assert!(calls.contains("mode=600"), "{calls}");
    assert!(calls.contains("arg=--strict-mcp-config"), "{calls}");
    assert!(
        calls.contains("arg=You run the evolve loop of the Crystalline domain `busy`"),
        "{calls}"
    );
    // The daemon serves the skills tool, so the prompt starts with it.
    assert!(
        calls.contains("Start: call the `skills` tool with name `crystalline-intelligence`"),
        "{calls}"
    );
    let cfg = calls
        .lines()
        .find_map(|l| l.strip_prefix("cfg="))
        .expect("the fake saw a config");
    assert!(!Path::new(cfg).exists(), "the MCP config was left behind");

    let log: Vec<PathBuf> = std::fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(log.len(), 1, "{log:?}");
    let name = log[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("evolve-busy-") && name.ends_with(".jsonl"),
        "{name}"
    );
    assert!(
        std::fs::read_to_string(&log[0])
            .unwrap()
            .contains("\"type\":\"result\"")
    );

    let s = status_json(&env, "busy");
    let d = &s["domains"][0];
    assert_eq!(d["running"], Value::Null, "the lease was released: {s}");
    assert_eq!(d["last_run"]["outcome"], "done", "{s}");
    assert_eq!(d["last_run"]["runner"], "k8s", "{s}");
    assert_eq!(d["last_run"]["done"], 1, "{s}");
    assert_eq!(d["last_run"]["usage"], Value::Null, "{s}");
    // The fake fixed nothing, so the finding is left for a person and not
    // due again.
    assert_eq!(d["due"], false, "{s}");
    assert_eq!(d["left_for_person"], 1, "{s}");
}

/// The variables that say which login Claude Code uses, without the
/// subscription token.
const OTHER_LOGINS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_MANTLE",
];

/// The usage one run records, with `token` as the subscription token. The
/// fake's own last `result` names no usage, so this also shows that it does
/// not take away what the one before it said.
fn recorded_usage(tag: &str, token: Option<&str>) -> Value {
    let env = env_with_domains(tag);
    env.fake_claude(
        r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"","modelUsage":{"claude-haiku-4-5-20251001":{"inputTokens":570,"outputTokens":707,"cacheReadInputTokens":74642,"cacheCreationInputTokens":11703,"costUSD":0.0349752}}}'"#,
        SUMMARY,
        0,
    );
    let mut run = env.cli(&["evolve", "run", "--domain", "busy"]);
    for name in OTHER_LOGINS {
        run.env_remove(name);
    }
    match token {
        Some(token) => run.env("CLAUDE_CODE_OAUTH_TOKEN", token),
        None => run.env_remove("CLAUDE_CODE_OAUTH_TOKEN"),
    };
    let out = run.output().unwrap();
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    status_json(&env, "busy")["domains"][0]["last_run"]["usage"].clone()
}

#[test]
fn a_run_records_what_the_agent_used() {
    assert_eq!(
        recorded_usage("us", Some("t")),
        json!([{
            "model": "claude-haiku-4-5-20251001", "input": 570, "output": 707,
            "cache_read": 74642, "cache_write": 11703, "cost_microusd": 34975,
            "billing": "plan",
        }])
    );
}

/// With no login variable at all, nobody said how the run is paid.
#[test]
fn a_run_without_a_login_variable_records_no_billing() {
    assert_eq!(
        recorded_usage("nl", None),
        json!([{
            "model": "claude-haiku-4-5-20251001", "input": 570, "output": 707,
            "cache_read": 74642, "cache_write": 11703, "cost_microusd": 34975,
        }])
    );
}

#[test]
fn a_run_without_a_summary_is_recorded_as_failed() {
    let env = env_with_domains("ns");
    // It wrote something and did not say what.
    env.fake_claude(WROTE, "I could not finish.", 0);
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    // claude exits 0 on an API error too: a failed record is exit 2.
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    let s = status_json(&env, "busy");
    assert_eq!(s["domains"][0]["last_run"]["outcome"], "failed", "{s}");
    // The run tells the server why it failed, and the hold reads only that.
    assert_eq!(
        s["domains"][0]["last_run"]["failure_kind"], "deterministic",
        "{s}"
    );
    // A failed run leaves nothing for a person, but the loop backs off
    // before it tries again.
    assert_eq!(s["domains"][0]["due"], false, "{s}");
    assert_eq!(
        s["domains"][0]["reason"], "backing off after 1 failed run",
        "{s}"
    );
    let out = env.output(&["evolve", "status", "--domain", "busy"]);
    assert_eq!(code(&out), Some(1), "{}", explain(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("busy: backing off after 1 failed run"),
        "{}",
        explain(&out)
    );
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(1), "{}", explain(&out));
    assert_eq!(env.calls().matches("call\n").count(), 1, "{}", env.calls());

    // A person starts it anyway.
    let out = env.output(&["evolve", "run", "--domain", "busy", "--force"]);
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    assert_eq!(env.calls().matches("call\n").count(), 2, "{}", env.calls());
    let s = status_json(&env, "busy");
    assert_eq!(
        s["domains"][0]["reason"], "backing off after 2 failed runs",
        "{s}"
    );
}

/// An agent that read its queue, ends without a summary and called no
/// tool that writes looked and found nothing to do: the run is done, and
/// what was due is left for a person instead of being due again.
#[test]
fn a_run_without_a_summary_that_wrote_nothing_is_done() {
    let env = env_with_domains("nw");
    env.fake_claude(READ_QUEUE, "Nothing here for me.", 0);
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let s = status_json(&env, "busy");
    let d = &s["domains"][0];
    assert_eq!(d["last_run"]["outcome"], "done", "{s}");
    assert_eq!(d["last_run"]["failure_kind"], Value::Null, "{s}");
    assert_eq!(d["due"], false, "{s}");
    assert_eq!(d["left_for_person"], 1, "{s}");
    assert_eq!(d["reason"], Value::Null, "{s}");
}

/// An agent that never read its queue did not look, so a run without a
/// summary stays failed even though it wrote nothing: a start where the
/// MCP server never connected calls no tool at all, and an agent that
/// only answers in prose calls none of the loop's.
#[test]
fn a_run_that_never_read_its_queue_is_failed() {
    for (tag, extra) in [("nq", ""), ("pr", READ_A_FILE)] {
        let env = env_with_domains(tag);
        env.fake_claude(extra, "Here is what I think about your domain.", 0);
        let out = env.output(&["evolve", "run", "--domain", "busy"]);
        assert_eq!(code(&out), Some(2), "{tag}: {}", explain(&out));
        let s = status_json(&env, "busy");
        let d = &s["domains"][0];
        assert_eq!(d["last_run"]["outcome"], "failed", "{tag}: {s}");
        assert_eq!(d["last_run"]["failure_kind"], "transient", "{tag}: {s}");
        assert_eq!(d["left_for_person"], 0, "{tag}: {s}");
    }
}

#[test]
fn a_run_at_the_cap_is_recorded_as_stopped_at_cap() {
    let env = env_with_domains("cap");
    env.fake_claude("", SUMMARY, 0);
    let out = env.output(&["evolve", "run", "--domain", "busy", "--max-items", "1"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let s = status_json(&env, "busy");
    assert_eq!(
        s["domains"][0]["last_run"]["outcome"], "stopped_at_cap",
        "{s}"
    );
}

#[test]
fn an_agent_that_fails_makes_the_run_exit_2() {
    let env = env_with_domains("ec");
    env.fake_claude("", SUMMARY, 3);
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    let s = status_json(&env, "busy");
    assert_eq!(s["domains"][0]["last_run"]["outcome"], "failed", "{s}");
    assert_eq!(
        s["domains"][0]["last_run"]["failure_kind"], "transient",
        "{s}"
    );
    assert_eq!(s["domains"][0]["running"], Value::Null, "{s}");
}

/// At a plan limit Claude Code ends with an error result and exits 1: the
/// recorded run says what Claude Code said.
#[test]
fn a_run_at_the_plan_limit_says_so() {
    let env = env_with_domains("pl");
    env.fake_claude(
        r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":true,"result":"You'\''ve hit your session limit · resets 3:45pm"}'
exit 1"#,
        SUMMARY,
        0,
    );
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    let s = status_json(&env, "busy");
    let last = &s["domains"][0]["last_run"];
    assert_eq!(last["outcome"], "failed", "{s}");
    assert_eq!(last["failure_kind"], "transient", "{s}");
    let summary = last["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("Claude Code said: You've hit your session limit · resets 3:45pm"),
        "{s}"
    );
}

#[test]
fn run_renews_the_lease_while_the_agent_runs() {
    let env = env_with_domains("rn");
    let seen = env.dir.join("seen");
    env.fake_claude(
        &format!(
            r#""$CRYSTALLINE_BIN" --json evolve status --domain busy > "{seen}.1"
sleep 3
"$CRYSTALLINE_BIN" --json evolve status --domain busy > "{seen}.2""#,
            seen = seen.display()
        ),
        SUMMARY,
        0,
    );
    let out = env
        .cli(&["evolve", "run", "--domain", "busy"])
        .env("CRYSTALLINE_LEASE_RENEW_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let read = |n: u8| -> Value {
        let text = std::fs::read_to_string(format!("{}.{n}", seen.display())).unwrap();
        serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{e}: {text}"))
    };
    let first = read(1);
    let second = read(2);
    let running = &first["domains"][0]["running"];
    assert!(running.is_object(), "the lease is held: {first}");
    assert_eq!(first["domains"][0]["due"], false, "{first}");
    let later = &second["domains"][0]["running"];
    assert!(
        later["renewed_at"].as_str() > running["renewed_at"].as_str(),
        "the lease was renewed: {first} then {second}"
    );
    assert_eq!(later["taken_at"], running["taken_at"]);
}

#[test]
fn run_exits_1_when_nothing_is_due_without_starting_claude() {
    let env = env_with_domains("nd");
    env.fake_claude("", SUMMARY, 0);
    let out = env.output(&["evolve", "run", "--domain", "quiet"]);
    assert_eq!(code(&out), Some(1), "{}", explain(&out));
    assert!(
        env.calls().is_empty(),
        "claude was started: {}",
        env.calls()
    );
    let s = status_json(&env, "quiet");
    assert_eq!(s["domains"][0]["last_run"], Value::Null, "{s}");
}

#[test]
fn a_missing_claude_names_the_install_docs() {
    let env = env_with_domains("mc");
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("https://code.claude.com/docs/en/setup"),
        "{}",
        explain(&out)
    );
    // Nothing was taken: the domain is still due and no run was recorded.
    let s = status_json(&env, "busy");
    assert_eq!(s["domains"][0]["due"], true, "{s}");
    assert_eq!(s["domains"][0]["last_run"], Value::Null, "{s}");
}

#[test]
fn a_dry_run_takes_no_lease_and_starts_no_agent() {
    let env = env_with_domains("dr");
    env.fake_claude("", SUMMARY, 0);
    let out = env.output(&["evolve", "run", "--domain", "busy", "--dry-run"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--strict-mcp-config"), "{stdout}");
    assert!(env.calls().is_empty(), "{}", env.calls());
    let s = status_json(&env, "busy");
    assert_eq!(s["domains"][0]["running"], Value::Null, "{s}");
    assert_eq!(s["domains"][0]["last_run"], Value::Null, "{s}");
}

/// The answer of `run --json` and of a dry run is what a script reads. When
/// it cannot be written the command fails, it does not end with exit 0.
#[test]
fn an_answer_that_cannot_be_written_is_an_error() {
    let env = env_with_domains("lostout");
    env.fake_claude("", SUMMARY, 0);
    for args in [
        &["evolve", "run", "--domain", "busy", "--dry-run"][..],
        &["--json", "evolve", "run", "--domain", "busy", "--force"][..],
    ] {
        let out = env
            .cli(args)
            .stdout(crate::common::refusing_stream())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert_eq!(code(&out), Some(2), "{args:?}: {}", explain(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("could not be written"),
            "{args:?}: {stderr}"
        );
    }
    // The run itself was made and recorded before its answer was lost.
    let s = status_json(&env, "busy");
    assert_ne!(s["domains"][0]["last_run"], Value::Null, "{s}");
}

fn sigterm(child: &std::process::Child) {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(status.success());
}

fn wait_exit(child: &mut std::process::Child, limit: Duration) -> std::process::ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("the process did not stop within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_sigterm_during_a_run_records_failed_and_releases() {
    let env = env_with_domains("tm");
    env.fake_claude("sleep 30", SUMMARY, 0);
    let mut child = env
        .cli(&["evolve", "run", "--domain", "busy"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while env.calls().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "claude never ran"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    sigterm(&child);
    let status = wait_exit(&mut child, Duration::from_secs(20));
    assert_eq!(status.code(), Some(2), "{status:?}");
    let cfg = env
        .calls()
        .lines()
        .find_map(|l| l.strip_prefix("cfg=").map(str::to_string))
        .unwrap();
    assert!(!Path::new(&cfg).exists(), "the MCP config was left behind");
    let s = status_json(&env, "busy");
    assert_eq!(s["domains"][0]["running"], Value::Null, "{s}");
    assert_eq!(s["domains"][0]["last_run"]["outcome"], "failed", "{s}");
}

#[test]
fn watch_runs_once_when_due_and_stops_on_sigterm() {
    let env = env_with_domains("wa");
    env.fake_claude("", SUMMARY, 0);
    let mut child = env
        .cli(&["evolve", "watch", "--domain", "busy", "--interval", "1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        let s = status_json(&env, "busy");
        if s["domains"][0]["last_run"].is_object() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "watch never ran: {s}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    // A few more polls: the finding was left for a person, so nothing is
    // due and no second run starts.
    std::thread::sleep(Duration::from_secs(3));
    sigterm(&child);
    let status = wait_exit(&mut child, Duration::from_secs(20));
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_eq!(env.calls().matches("call\n").count(), 1, "{}", env.calls());
}

#[test]
fn evolve_without_a_subcommand_still_lists_findings() {
    let env = env_with_domains("fl");
    let out = env.output(&["--json", "evolve", "--domain", "busy"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rules: Vec<&str> = v["queue"]
        .as_array()
        .unwrap_or_else(|| panic!("no queue: {v}"))
        .iter()
        .filter_map(|f| f["rule"].as_str())
        .collect();
    assert!(rules.contains(&"V103"), "{v}");
}

#[test]
fn prompt_prints_the_shipped_prompt() {
    let env = DaemonEnv::new("pr");
    for (lp, word) in [
        (crystalline_core::automation::Loop::Reflect, "reflect"),
        (crystalline_core::automation::Loop::Evolve, "evolve"),
    ] {
        let out = env.output(&[word, "prompt", "--domain", "work", "--max-items", "7"]);
        assert_eq!(code(&out), Some(0), "{}", explain(&out));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            crystalline_core::automation::headless_prompt(lp, "work", 7, false)
        );
    }
}

/// `prompt --json` answers what the `automation_prompt` verb answers for
/// the same request: the prompt, the forbidden tools, the version and the
/// checksum. `--skills-loaded` puts the line that says the skills are
/// loaded in place of the call to the `skills` tool.
#[test]
fn prompt_json_prints_the_runner_setup() {
    use crystalline_core::automation::{Loop, runner_setup};
    let env = DaemonEnv::new("pj");
    for (lp, word) in [(Loop::Reflect, "reflect"), (Loop::Evolve, "evolve")] {
        for loaded in [false, true] {
            let mut args = vec![
                word,
                "prompt",
                "--json",
                "--domain",
                "work",
                "--max-items",
                "7",
            ];
            if loaded {
                args.push("--skills-loaded");
            }
            let out = env.output(&args);
            assert_eq!(code(&out), Some(0), "{}", explain(&out));
            let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(
                printed,
                serde_json::to_value(runner_setup(lp, "work", 7, loaded)).unwrap(),
                "{word} loaded {loaded}"
            );
        }
    }
    let out = env.output(&["reflect", "prompt", "--domain", "work", "--skills-loaded"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        crystalline_core::automation::headless_prompt(Loop::Reflect, "work", 20, true)
    );
}

/// A run takes its prompt from the daemon, which knows whether it serves
/// the `skills` tool: with `skills.serve: false` the agent is told its
/// skills are already loaded instead of calling a tool it cannot list, and
/// the run makes that true by appending the shipped skill text to the
/// agent's system prompt, from a private file that goes away with the run.
#[test]
fn a_run_on_a_daemon_that_hides_the_skills_tool_hands_the_skills_over() {
    let env = env_with_domains_and("sk", "skills:\n  serve: false\n");
    env.fake_claude("", SUMMARY, 0);
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let calls = env.calls();
    assert!(
        calls.contains("Your skills are already loaded: `crystalline-intelligence`."),
        "{calls}"
    );
    assert!(!calls.contains("call the `skills` tool"), "{calls}");
    let handed = calls
        .split("skills<<\n")
        .nth(1)
        .and_then(|rest| rest.split(">>skills").next())
        .unwrap_or_else(|| panic!("no skills file was handed over: {calls}"));
    assert_eq!(
        handed.trim_end(),
        crystalline_core::automation::loaded_skills_text(
            crystalline_core::automation::Loop::Evolve
        )
        .trim_end()
    );
    let skill = crystalline_core::skills::skill("crystalline-intelligence").unwrap();
    assert!(handed.contains(skill.content.trim()), "{handed}");
    assert!(calls.contains("skills_mode=600"), "{calls}");
    let file = calls
        .lines()
        .skip_while(|l| *l != "arg=--append-system-prompt-file")
        .nth(1)
        .and_then(|l| l.strip_prefix("arg="))
        .unwrap();
    assert!(!Path::new(file).exists(), "the skills file was left behind");
}

/// On a daemon that serves the `skills` tool the prompt calls it, and the
/// run hands no skill text over.
#[test]
fn a_run_on_a_daemon_that_serves_the_skills_tool_hands_nothing_over() {
    let env = env_with_domains("sn");
    env.fake_claude("", SUMMARY, 0);
    let out = env.output(&["evolve", "run", "--domain", "busy"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let calls = env.calls();
    assert!(calls.contains("call the `skills` tool"), "{calls}");
    assert!(!calls.contains("--append-system-prompt-file"), "{calls}");
}

/// One ctl command sent straight to the running daemon's socket: the `ctl`
/// mode line, the command, one answer line.
fn ctl_over_the_socket(env: &DaemonEnv, cmd: &Value) -> Value {
    use std::io::{BufRead, BufReader, Write};
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(env.info_path()).unwrap()).unwrap();
    let socket = record["socket_path"].as_str().unwrap();
    let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    stream.write_all(b"ctl\n").unwrap();
    writeln!(stream, "{cmd}").unwrap();
    stream.flush().unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(line.trim()).unwrap()
}

/// `prompt --json` without `--skills-loaded` answers what the daemon's
/// `automation_prompt` verb answers for the same server config, prompt and
/// checksum alike: with `skills.serve` false, true and unset in the config,
/// and with `CRYSTALLINE_SKILLS_SERVE=false` in the environment. A domain
/// asked for by an alias is named by its local name on both sides.
#[test]
fn prompt_json_answers_what_the_verb_answers_for_the_same_config() {
    for (tag, extra, vars) in [
        ("pv-off", "skills:\n  serve: false\n", &[][..]),
        ("pv-on", "skills:\n  serve: true\n", &[][..]),
        ("pv-unset", "", &[][..]),
        ("pv-env", "", &[("CRYSTALLINE_SKILLS_SERVE", "false")][..]),
    ] {
        let mut env = DaemonEnv::new(tag);
        let kb = env.dir.join("kb-work");
        std::fs::create_dir_all(&kb).unwrap();
        std::fs::write(kb.join("MANIFEST.md"), manifest("work")).unwrap();
        let config = env.config_path();
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            format!(
                "domains:\n  work:\n    path: {}\n    aliases:\n      - job\n{extra}",
                kb.display()
            ),
        )
        .unwrap();
        env.serve_with_env(vars);
        for (lp, word) in [("reflect", "reflect"), ("evolve", "evolve")] {
            let answer = ctl_over_the_socket(
                &env,
                &json!({"v": 1, "cmd": "automation_prompt", "loop": lp, "domain": "job", "max_items": 7}),
            );
            assert_eq!(answer["ok"], true, "{tag} {answer}");
            let mut cmd = env.cli(&[
                word,
                "prompt",
                "--json",
                "--domain",
                "job",
                "--max-items",
                "7",
            ]);
            for (name, value) in vars {
                cmd.env(name, value);
            }
            let out = cmd.output().unwrap();
            assert_eq!(code(&out), Some(0), "{}", explain(&out));
            let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(printed, answer["data"], "{tag} {word}");
            let loaded = printed["prompt"]
                .as_str()
                .unwrap()
                .contains("Your skills are already loaded");
            assert_eq!(loaded, tag == "pv-off" || tag == "pv-env", "{tag} {word}");
            assert!(
                printed["prompt"]
                    .as_str()
                    .unwrap()
                    .contains("domain `work`"),
                "{tag} {printed}"
            );
        }
        // The flag still wins over the config, both ways.
        let out = env.output(&[
            "evolve",
            "prompt",
            "--json",
            "--domain",
            "work",
            "--skills-loaded",
            "false",
        ]);
        let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            printed["prompt"]
                .as_str()
                .unwrap()
                .contains("call the `skills` tool"),
            "{tag}"
        );
    }
}

/// The daemon's own process id, from the record it published.
fn daemon_pid(env: &DaemonEnv) -> String {
    let text = std::fs::read_to_string(env.info_path()).unwrap();
    let record: Value = serde_json::from_str(&text).unwrap();
    record["pid"].as_u64().unwrap().to_string()
}

/// Sends SIGCONT to the daemon when dropped, so a failed assertion never
/// leaves it stopped.
struct Resume(String);

impl Drop for Resume {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg("-CONT").arg(&self.0).status();
    }
}

#[test]
fn a_hanging_renew_does_not_hold_up_a_sigterm() {
    let env = env_with_domains("hr");
    let term = env.dir.join("term");
    env.fake_claude(
        &format!(
            r#"trap 'echo term > "{term}"; exit 143' TERM
sleep 30 &
wait $!"#,
            term = term.display()
        ),
        SUMMARY,
        0,
    );
    let mut child = env
        .cli(&["evolve", "run", "--domain", "busy"])
        .env("CRYSTALLINE_LEASE_RENEW_SECS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while env.calls().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "claude never ran"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // Stop the daemon so the next renew hangs, then wait until one is due.
    let pid = daemon_pid(&env);
    assert!(
        Command::new("kill")
            .arg("-STOP")
            .arg(&pid)
            .status()
            .unwrap()
            .success()
    );
    let resume = Resume(pid);
    std::thread::sleep(Duration::from_secs(2));
    sigterm(&child);
    // The agent is stopped while the renew still hangs.
    let start = Instant::now();
    while !term.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "the agent was not stopped while a renew hung"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(resume);
    let status = wait_exit(&mut child, Duration::from_secs(30));
    assert_eq!(status.code(), Some(2), "{status:?}");
    let cfg = env
        .calls()
        .lines()
        .find_map(|l| l.strip_prefix("cfg=").map(str::to_string))
        .unwrap();
    assert!(!Path::new(&cfg).exists(), "the MCP config was left behind");
    let s = status_json(&env, "busy");
    assert_eq!(s["domains"][0]["running"], Value::Null, "{s}");
    assert_eq!(s["domains"][0]["last_run"]["outcome"], "failed", "{s}");
}

#[test]
fn watch_passes_the_run_flags_to_every_run() {
    let env = env_with_domains("wf");
    env.fake_claude("", SUMMARY, 0);
    let logs = env.dir.join("watch-logs");
    let mut child = env
        .cli(&[
            "evolve",
            "watch",
            "--domain",
            "busy",
            "--interval",
            "1",
            "--runner",
            "watchpod",
            "--max-items",
            "5",
            "--max-turns",
            "9",
            "--model",
            "sonnet",
            "--no-share",
            "--log-dir",
            logs.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let s = loop {
        let s = status_json(&env, "busy");
        if s["domains"][0]["last_run"].is_object() {
            break s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "watch never ran: {s}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    sigterm(&child);
    wait_exit(&mut child, Duration::from_secs(20));
    let run = &s["domains"][0]["last_run"];
    assert_eq!(run["runner"], "watchpod", "{s}");
    assert_eq!(run["outcome"], "done", "{s}");
    let calls = env.calls();
    assert!(calls.contains("Stop after 5 items"), "{calls}");
    assert!(calls.contains("arg=--max-turns\narg=9\n"), "{calls}");
    assert!(calls.contains("arg=--model\narg=sonnet\n"), "{calls}");
    assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 1);
}

#[test]
fn a_run_while_another_holds_the_lease_exits_1() {
    let env = env_with_domains("ar");
    env.fake_claude("sleep 30", SUMMARY, 0);
    let mut first = env
        .cli(&["evolve", "run", "--domain", "busy"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while env.calls().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "claude never ran"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let second = env.output(&["evolve", "run", "--domain", "busy"]);
    sigterm(&first);
    wait_exit(&mut first, Duration::from_secs(20));
    assert_eq!(code(&second), Some(1), "{}", explain(&second));
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("busy: already running"),
        "{}",
        explain(&second)
    );
    assert_eq!(env.calls().matches("call\n").count(), 1, "{}", env.calls());
}

#[test]
fn the_agent_gets_no_crystalline_credentials() {
    let env = env_with_domains("cr");
    let seen = env.dir.join("env");
    env.fake_claude(&format!(r#"env > "{}""#, seen.display()), SUMMARY, 0);
    let out = env
        .cli(&["evolve", "run", "--domain", "busy"])
        .env("CRYSTALLINE_REMOTE_TOKEN", "cmt_should_not_leak")
        .env("CRYSTALLINE_GITHUB_TOKEN", "ghp_should_not_leak")
        .env("CRYSTALLINE_SETUP_TOKEN_FILE", "/nowhere/setup")
        .env(
            "CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET",
            "hook_should_not_leak",
        )
        .output()
        .unwrap();
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let seen = std::fs::read_to_string(&seen).unwrap();
    for name in [
        "CRYSTALLINE_REMOTE_TOKEN",
        "CRYSTALLINE_GITHUB_TOKEN",
        "CRYSTALLINE_SETUP_TOKEN_FILE",
        "CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET",
    ] {
        assert!(
            !seen.contains(&format!("{name}=")),
            "{name} reached the agent"
        );
    }
    // What the agent's own `crystalline mcp` needs still arrives.
    assert!(seen.contains("XDG_STATE_HOME="), "{seen}");
}

#[test]
fn run_logs_are_private_and_only_the_newest_fifty_are_kept() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = env_with_domains("lg");
    env.fake_claude("", SUMMARY, 0);
    let logs = env.dir.join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    for i in 0..55 {
        std::fs::write(
            logs.join(format!("evolve-busy-20200101T0000{i:02}.000Z.jsonl")),
            "{}\n",
        )
        .unwrap();
    }
    // Another domain's and another loop's logs are not counted.
    std::fs::write(logs.join("evolve-busy-2-20200101T000000.000Z.jsonl"), "").unwrap();
    std::fs::write(logs.join("reflect-busy-20200101T000000.000Z.jsonl"), "").unwrap();
    let out = env.output(&[
        "evolve",
        "run",
        "--domain",
        "busy",
        "--log-dir",
        logs.to_str().unwrap(),
    ]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let mut ours: Vec<String> = std::fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("evolve-busy-") && !n.starts_with("evolve-busy-2-"))
        .collect();
    ours.sort();
    assert_eq!(ours.len(), 50, "{ours:?}");
    assert_eq!(
        ours[0], "evolve-busy-20200101T000006.000Z.jsonl",
        "{ours:?}"
    );
    // The newest is this run's own log, none of the seeded ones. Asked of
    // the file name and by the seeded date: the folder's path carries the
    // clock and a process id, and a run at 20:20 UTC has `2020` in its own
    // name, so a bare search for `2020` in the path failed now and then.
    let newest_name = ours.last().unwrap();
    assert!(
        !newest_name.starts_with("evolve-busy-20200101T"),
        "{ours:?}"
    );
    let newest = logs.join(newest_name);
    let mode = std::fs::metadata(&newest).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert!(
        logs.join("evolve-busy-2-20200101T000000.000Z.jsonl")
            .exists()
    );
    assert!(
        logs.join("reflect-busy-20200101T000000.000Z.jsonl")
            .exists()
    );
}

#[test]
fn a_stop_during_an_unreachable_record_ends_within_the_grace_period() {
    let env = env_with_domains("gp");
    env.fake_claude("trap 'exit 143' TERM\nsleep 30 &\nwait $!", SUMMARY, 0);
    let mut child = env
        .cli(&["evolve", "run", "--domain", "busy"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while env.calls().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "claude never ran"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // The daemon stops answering, so the record after the stop hangs.
    let pid = daemon_pid(&env);
    assert!(
        Command::new("kill")
            .arg("-STOP")
            .arg(&pid)
            .status()
            .unwrap()
            .success()
    );
    let resume = Resume(pid);
    let stopped = Instant::now();
    sigterm(&child);
    let status = wait_exit(&mut child, Duration::from_secs(40));
    let took = stopped.elapsed();
    drop(resume);
    assert!(took < Duration::from_secs(20), "the stop took {took:?}");
    assert_eq!(status.code(), Some(2), "{status:?}");
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(stderr.contains("goes stale"), "{stderr}");
    let cfg = env
        .calls()
        .lines()
        .find_map(|l| l.strip_prefix("cfg=").map(str::to_string))
        .unwrap();
    assert!(!Path::new(&cfg).exists(), "the MCP config was left behind");
}

/// `crystalline reflect mark-stale` through the daemon: one page and its
/// owned pages, `--only-page`, every page with no page named, `--json`,
/// and a refusal that exits 2 with its sentence. `evolve mark-stale` does
/// not exist.
#[test]
fn reflect_mark_stale_marks_pages_through_the_daemon() {
    let mut env = DaemonEnv::new("mark");
    let kb = env.dir.join("kb-docs");
    std::fs::create_dir_all(kb.join("reflections/arch")).unwrap();
    std::fs::write(
        kb.join("MANIFEST.md"),
        manifest("docs").replacen("---\n\n", "reflection: on\n---\n\n", 1),
    )
    .unwrap();
    std::fs::write(
        kb.join("reflections/arch.md"),
        "# Arch\n\n## One\n<!-- r:aaaa1111 -->\n\nText.\n",
    )
    .unwrap();
    std::fs::write(
        kb.join("reflections/arch/db.md"),
        "---\nreflection:\n  _page:\n    owner: arch.md\n---\n# Db\n\n## One\n<!-- r:bbbb2222 -->\n\nText.\n",
    )
    .unwrap();
    let config = env.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "service:\n  response_format: json\ndomains:\n  docs:\n    path: {}\n",
            kb.display()
        ),
    )
    .unwrap();
    env.serve();

    // The daemon's first sync reads the Reflection in; until then its
    // pages are files nobody has sorted.
    let start = Instant::now();
    let out = loop {
        let out = env.output(&["reflect", "mark-stale", "docs", "arch.md"]);
        if !String::from_utf8_lossy(&out.stderr).contains("waits until")
            || start.elapsed() > Duration::from_secs(30)
        {
            break out;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Marked 2 pages of docs as not fresh. The next reflect run reconciles them.\n  arch.md\n  arch/db.md\n",
        "{}",
        explain(&out)
    );
    assert!(
        std::fs::read_to_string(kb.join("reflections/arch/db.md"))
            .unwrap()
            .contains("refresh_requested:")
    );

    let out = env.output(&["reflect", "mark-stale", "docs", "arch.md", "--only-page"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Marked arch.md of docs as not fresh. The next reflect run reconciles it.\n"
    );

    let out = env.output(&["--json", "reflect", "mark-stale", "docs"]);
    assert_eq!(code(&out), Some(0), "{}", explain(&out));
    let answer: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(
        answer["pages"],
        json!(["arch.md", "arch/db.md"]),
        "{answer}"
    );
    assert_eq!(answer["only_page"], false);

    let out = env.output(&["reflect", "mark-stale", "docs", "gone.md"]);
    assert_eq!(code(&out), Some(2), "{}", explain(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).starts_with("Error: "),
        "{}",
        explain(&out)
    );

    let out = env.output(&["evolve", "mark-stale", "docs"]);
    assert_ne!(code(&out), Some(0), "{}", explain(&out));
}
