//! Reverie (`reverie/`, a runner of the loops in Python) keeps
//! copies of the rules in this file and in `crystalline_core::automation`.
//! These tests fail when a rule changes here and its copy does not.
//!
//! The constants are read from Reverie's `contract.py` as text. The
//! summary parser and [`judge`] run over `run-outcomes.json`, which the
//! Reverie's own `test_judge.py` runs over its port. An agent killed by
//! a signal (`Ended::Exited(None)`) has no counterpart there, so only the
//! tests in `run.rs` cover it.

use std::collections::BTreeSet;

use crystalline_core::automation::{HEADLESS_READ_TOOLS, read_usage};
use crystalline_service::mcp::{RUN_DOMAIN_HEADER, RUN_LOOP_HEADER, run_domain_header_value};
use serde::Deserialize;

use super::*;

const CONTRACT: &str = include_str!("../../../../../reverie/src/reverie/contract.py");
const CASES: &str = include_str!("../../../../../reverie/tests/fixtures/run-outcomes.json");

const FIX_CONTRACT: &str = "Reverie's copy differs: change \
     reverie/src/reverie/contract.py and what uses it in the same change";
const FIX_CASES: &str = "Reverie ports this rule: change \
     reverie/tests/fixtures/run-outcomes.json and \
     reverie/src/reverie/judge.py in the same change";

/// The right side of the one `<name> = <value>` line in contract.py.
fn assigned(name: &str) -> &'static str {
    let prefix = format!("{name} = ");
    let found: Vec<&str> = CONTRACT
        .lines()
        .filter_map(|line| line.strip_prefix(prefix.as_str()))
        .collect();
    match found[..] {
        [value] => value.trim(),
        _ => panic!(
            "contract.py has {} lines `{name} = ...`, not one; when it was renamed or moved, \
             change crates/cli/src/automation/run/reverie_drift.rs too",
            found.len()
        ),
    }
}

/// A one-line string constant of contract.py.
fn text_of(name: &str) -> &'static str {
    let value = assigned(name);
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{name} in contract.py is no one-line string: {value}"))
}

/// A number of whole seconds in contract.py.
fn seconds(name: &str) -> Duration {
    let value = assigned(name);
    Duration::from_secs(
        value
            .parse()
            .unwrap_or_else(|_| panic!("{name} in contract.py is no whole number: {value}")),
    )
}

#[test]
fn the_read_tools_match() {
    let body = CONTRACT
        .split_once("\nHEADLESS_READ_TOOLS: frozenset[str] = frozenset(")
        .and_then(|(_, rest)| rest.split_once("\n)"))
        .unwrap_or_else(|| {
            panic!(
                "contract.py has no HEADLESS_READ_TOOLS set where this test looks; \
                 change crates/cli/src/automation/run/reverie_drift.rs too"
            )
        })
        .0;
    let copied: Vec<&str> = body.split('"').skip(1).step_by(2).collect();
    let copy: BTreeSet<&str> = copied.iter().copied().collect();
    let ours: BTreeSet<&str> = HEADLESS_READ_TOOLS.iter().copied().collect();
    assert_eq!(copy, ours, "HEADLESS_READ_TOOLS: {FIX_CONTRACT}");
    assert_eq!(copied.len(), copy.len(), "contract.py names a tool twice");
}

#[test]
fn the_time_limits_match() {
    for (name, ours) in [
        ("LEASE_RENEW_SECS", Duration::from_secs(LEASE_RENEW_SECS)),
        ("RENEW_LIMIT_S", RENEW_LIMIT),
        ("RECORD_LIMIT_S", RECORD_LIMIT),
        ("STOPPED_RECORD_BUDGET_S", STOPPED_RECORD_BUDGET),
        ("STOPPED_RECORD_TRY_S", STOPPED_RECORD_TRY),
        ("VERB_LIMIT_S", REMOTE_VERB_LIMIT),
        ("STOP_GRACE_S", STOP_GRACE),
    ] {
        assert_eq!(seconds(name), ours, "{name}: {FIX_CONTRACT}");
    }
    let waits: Vec<Duration> = assigned("RECORD_WAITS_S")
        .trim_matches(['(', ')'])
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| Duration::from_secs(n.parse().expect("a wait in contract.py is a whole number")))
        .collect();
    assert_eq!(waits, RECORD_WAITS, "RECORD_WAITS_S: {FIX_CONTRACT}");
}

#[test]
fn the_texts_and_the_run_headers_match() {
    for (name, ours) in [
        ("RUN_NOT_SHARED", RUN_NOT_SHARED),
        ("NO_SUMMARY_AFTER_WRITES", NO_SUMMARY_AFTER_WRITES),
        ("MAX_TURNS_AFTER_WRITES", MAX_TURNS_AFTER_WRITES),
        ("RUN_DOMAIN_HEADER", RUN_DOMAIN_HEADER),
        ("RUN_LOOP_HEADER", RUN_LOOP_HEADER),
    ] {
        assert_eq!(text_of(name), ours, "{name}: {FIX_CONTRACT}");
    }
}

#[test]
fn the_loops_and_their_queue_tools_match() {
    // A new loop does not compile here until it is named, in both places.
    let member = |lp: Loop| match lp {
        Loop::Reflect => "REFLECT",
        Loop::Evolve => "EVOLVE",
    };
    let ours: Vec<String> = [Loop::Reflect, Loop::Evolve]
        .map(|lp| format!("{} = \"{}\"", member(lp), lp.as_str()))
        .to_vec();
    let class = CONTRACT
        .split_once("\nclass Loop(StrEnum):\n")
        .unwrap_or_else(|| panic!("contract.py has no class Loop(StrEnum)"))
        .1;
    let copy: Vec<&str> = class
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with(' '))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert_eq!(copy, ours, "Loop: {FIX_CONTRACT}");

    let tools = format!(
        "return \"{}\" if loop is Loop.REFLECT else \"{}\"",
        queue_tool(Loop::Reflect),
        queue_tool(Loop::Evolve)
    );
    assert!(
        CONTRACT.lines().any(|line| line.trim() == tools),
        "queue_tool, no line `{tools}`: {FIX_CONTRACT}"
    );
}

#[derive(Deserialize)]
struct Cases {
    summaries: Vec<SummaryCase>,
    outcomes: Vec<OutcomeCase>,
    run_domain_headers: Vec<HeaderCase>,
    usages: Vec<UsageCase>,
}

/// What Reverie sends as `usage` and what the server keeps of it. `meter`,
/// which only Reverie's `test_pricing.py` reads, is what it is made from.
#[derive(Deserialize)]
struct UsageCase {
    name: String,
    sent: serde_json::Value,
    kept: serde_json::Value,
}

#[derive(Deserialize)]
struct HeaderCase {
    domain: String,
    header: String,
}

#[derive(Deserialize)]
struct SummaryCase {
    name: String,
    message: String,
    expected: Option<Block>,
}

#[derive(Deserialize)]
struct Block {
    done: u64,
    left: u64,
    errors: u64,
    text: String,
}

impl From<Block> for RunSummary {
    fn from(b: Block) -> Self {
        RunSummary {
            done: b.done,
            left: b.left,
            errors: b.errors,
            text: b.text,
        }
    }
}

#[derive(Deserialize)]
struct OutcomeCase {
    name: String,
    ended: String,
    summary: Option<Block>,
    max_items: u32,
    session: Shown,
    expected: Expected,
}

#[derive(Deserialize)]
struct Shown {
    succeeded: bool,
    wrote: bool,
    read_queue: bool,
    max_turns: bool,
}

#[derive(Deserialize)]
struct Expected {
    outcome: RunOutcome,
    text: String,
    failure_kind: Option<FailureKind>,
}

fn cases() -> Cases {
    serde_json::from_str(CASES).expect("run-outcomes.json reads as cases")
}

#[test]
fn the_run_domain_header_is_written_as_the_shared_cases_say() {
    let cases = cases().run_domain_headers;
    assert!(
        !cases.is_empty(),
        "run-outcomes.json has no run_domain_headers"
    );
    for case in cases {
        assert_eq!(
            run_domain_header_value(&case.domain),
            case.header,
            "{}: change reverie/tests/fixtures/run-outcomes.json and \
             run_domain_header in reverie/src/reverie/contract.py in the same change",
            case.domain
        );
    }
}

#[test]
fn the_usage_reverie_sends_is_kept_as_the_shared_cases_say() {
    let cases = cases().usages;
    assert!(!cases.is_empty(), "run-outcomes.json has no usages");
    for case in cases {
        let kept = serde_json::to_value(read_usage(&case.sent).0).expect("usage writes");
        assert_eq!(
            kept, case.kept,
            "{}: change reverie/tests/fixtures/run-outcomes.json and \
             Meter.report in reverie/src/reverie/pricing.py in the same change",
            case.name
        );
    }
}

#[test]
fn the_summary_block_reads_as_the_shared_cases_say() {
    let cases = cases().summaries;
    assert!(!cases.is_empty(), "run-outcomes.json has no summaries");
    for case in cases {
        assert_eq!(
            parse_run_summary(&case.message),
            case.expected.map(RunSummary::from),
            "{}: {FIX_CASES}",
            case.name
        );
    }
}

#[test]
fn the_outcome_is_judged_as_the_shared_cases_say() {
    let cases = cases().outcomes;
    assert!(!cases.is_empty(), "run-outcomes.json has no outcomes");
    for case in cases {
        let ended = match case.ended.as_str() {
            "exited_ok" => Ended::Exited(Some(0)),
            "exited_error" => Ended::Exited(Some(3)),
            "stopped" => Ended::Stopped,
            "lease_lost" => Ended::LeaseLost("taken".to_string()),
            "broken" => Ended::Broken("no session".to_string()),
            other => panic!("{}: unknown end {other}", case.name),
        };
        let session = Session {
            succeeded: case.session.succeeded,
            wrote: case.session.wrote,
            read_queue: case.session.read_queue,
            max_turns: case.session.max_turns,
        };
        let summary = case.summary.map(RunSummary::from);
        let text = case
            .expected
            .text
            .replace("{error}", "The agent exited with code 3.");
        assert_eq!(
            judge(&ended, summary.as_ref(), case.max_items, session),
            (case.expected.outcome, text, case.expected.failure_kind),
            "{}: {FIX_CASES}",
            case.name
        );
    }
}
