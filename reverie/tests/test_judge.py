"""Tests ported from Crystalline v0.40.2.

`parse_run_summary` cases: `crates/core/src/automation.rs` (`#[cfg(test)]`).
`judge` cases: `crates/cli/src/automation/run.rs` (`#[cfg(test)]`). `Ended::Exited(Some(0))` is
`EXITED_OK`; `Ended::Exited(Some(c != 0))` and `Ended::Exited(None)` are `EXITED_ERROR`. One
exception: at the turn limit after writes, Rust keeps a kill (`Exited(None)`) transient, while
`EXITED_ERROR` here is deterministic, because only the request limit sets `max_turns` (see
`test_the_turn_limit_after_writes_is_deterministic`).

The cases in `fixtures/run-outcomes.json` are shared with Crystalline's own test
(`crates/cli/src/automation/run/reverie_drift.rs`), so a rule that changes on one side
only fails there or here.
"""

import json
from pathlib import Path
from typing import Any

import pytest

from reverie.contract import (
    MAX_TURNS_AFTER_WRITES,
    NO_SUMMARY_AFTER_WRITES,
    run_domain_header,
)
from reverie.judge import (
    Ended,
    EndKind,
    RunSummary,
    Session,
    judge,
    parse_run_summary,
)

# --- parse_run_summary (automation.rs) ---


def test_a_summary_block_is_read_from_the_end_of_the_message() -> None:
    message = (
        "I answered two threads.\n\nDone: 3\nLeft for a person: 1\nErrors: 0\n"
        "The thread on Setup needs a person.\nNo rename."
    )
    assert parse_run_summary(message) == RunSummary(
        done=3,
        left=1,
        errors=0,
        text="The thread on Setup needs a person.\nNo rename.",
    )


def test_a_summary_block_takes_extra_whitespace_and_a_fence() -> None:
    message = (
        "Work done.\r\n```\r\n  Done:3  \r\n\r\nLeft for a person:   2\r\n\r\n   Errors: 1\r\n\r\n"
        "  One write failed.  \r\n```\r\n"
    )
    assert parse_run_summary(message) == RunSummary(
        done=3, left=2, errors=1, text="One write failed."
    )


def test_the_last_summary_block_wins() -> None:
    message = (
        "Done: 1\nLeft for a person: 1\nErrors: 1\nan example\n\n"
        "Done: 4\nLeft for a person: 0\nErrors: 0\n"
    )
    summary = parse_run_summary(message)
    assert summary is not None
    assert (summary.done, summary.left, summary.errors) == (4, 0, 0)
    assert summary.text == ""


def test_a_summary_block_takes_bold_and_list_markers() -> None:
    message = "**Done:** 2\n- **Left for a person:** 1\n* Errors: **0**\nThe Setup thread waits."
    assert parse_run_summary(message) == RunSummary(
        done=2, left=1, errors=0, text="The Setup thread waits."
    )


def test_a_summary_count_reads_the_leading_digits() -> None:
    message = (
        "Done: 3 (two threads, one page)\nLeft for a person: 1 thread\nErrors: 0.\n"
    )
    summary = parse_run_summary(message)
    assert summary is not None
    assert (summary.done, summary.left, summary.errors) == (3, 1, 0)


def test_a_message_without_the_block_has_no_summary() -> None:
    for message in [
        "",
        "All done, nothing left.",
        "Done: 3\nErrors: 0\n",
        "Done: three\nLeft for a person: 0\nErrors: 0\n",
        "Done: 3\nLeft for a person: 0\n",
        "Left for a person: 0\nDone: 3\nErrors: 0\n",
    ]:
        assert parse_run_summary(message) is None, repr(message)


# Edges of Rust's `count` that the Rust tests do not pin.


def test_a_count_too_big_for_u64_is_not_a_count() -> None:
    max_u64 = 2**64 - 1
    ok = parse_run_summary(f"Done: {max_u64}\nLeft for a person: 0\nErrors: 0\n")
    assert ok is not None and ok.done == max_u64
    assert (
        parse_run_summary(f"Done: {max_u64 + 1}\nLeft for a person: 0\nErrors: 0\n")
        is None
    )


def test_a_count_reads_ascii_digits_and_keys_ignore_ascii_case_only() -> None:
    # A non-ASCII digit is no digit in Rust's `is_ascii_digit`.
    assert parse_run_summary("Done: ٣\nLeft for a person: 0\nErrors: 0\n") is None
    summary = parse_run_summary("DONE: 1\nleft for a PERSON: 0\nerrors: 0\n")
    assert summary is not None and summary.done == 1
    # A negative number is not a count.
    assert parse_run_summary("Done: -1\nLeft for a person: 0\nErrors: 0\n") is None


# --- judge (run.rs) ---

OK = Ended(EndKind.EXITED_OK)
NO_SESSION = Session(succeeded=False, wrote=False, read_queue=False, max_turns=False)


def summary(done: int) -> RunSummary:
    return RunSummary(done=done, left=1, errors=0, text="One thread waits.")


def session(wrote: bool, read_queue: bool) -> Session:
    """A session that ended in success."""
    return Session(succeeded=True, wrote=wrote, read_queue=read_queue, max_turns=False)


def test_the_outcome_follows_the_exit_the_summary_and_the_cap() -> None:
    wrote = session(True, True)
    o, text, _ = judge(OK, summary(3), 20, wrote)
    assert o == "done"
    assert text == "Done: 3. Left for a person: 1. Errors: 0.\n\nOne thread waits."
    assert judge(OK, summary(20), 20, wrote)[0] == "stopped_at_cap"
    o, text, _ = judge(Ended(EndKind.EXITED_ERROR, "exit 3"), summary(1), 20, wrote)
    assert o == "failed"
    assert text.startswith("The agent ended with an error: exit 3"), text
    assert judge(Ended(EndKind.STOPPED), summary(1), 20, NO_SESSION)[0] == "failed"
    assert (
        judge(Ended(EndKind.EXITED_ERROR, "killed"), None, 20, NO_SESSION)[0]
        == "failed"
    )


def test_no_summary_is_done_only_when_the_agent_read_its_queue_and_wrote_nothing() -> (
    None
):
    o, text, _ = judge(OK, None, 20, session(False, True))
    assert o == "done"
    assert "without a summary block" in text, text
    assert "wrote nothing" in text, text

    o, text, _ = judge(OK, None, 20, session(False, False))
    assert o == "failed", "never read its queue"
    assert "never read its queue" in text, text
    assert not text.startswith(NO_SUMMARY_AFTER_WRITES), f"transient: {text}"

    for read_queue in [False, True]:
        o, text, _ = judge(OK, None, 20, session(True, read_queue))
        assert o == "failed"
        assert text.startswith(NO_SUMMARY_AFTER_WRITES), f"deterministic: {text}"
    # Not for an agent that did not exit 0, or whose session broke.
    o, _, _ = judge(
        Ended(EndKind.EXITED_ERROR, "exit 1"), None, 20, session(False, True)
    )
    assert o == "failed"
    broke = Session(succeeded=False, wrote=False, read_queue=True, max_turns=False)
    o, text, _ = judge(OK, None, 20, broke)
    assert o == "failed"
    assert not text.startswith(NO_SUMMARY_AFTER_WRITES), f"transient: {text}"


def test_only_a_write_without_a_summary_in_a_sound_session_is_deterministic() -> None:
    wrote = session(True, True)
    broke = Session(succeeded=False, wrote=True, read_queue=True, max_turns=False)

    def deterministic(ended: Ended, s: Session) -> bool:
        o, text, kind = judge(ended, None, 20, s)
        assert o == "failed"
        assert text.startswith(NO_SUMMARY_AFTER_WRITES) == (kind == "deterministic"), (
            text
        )
        assert kind is not None, "a failed run names its kind"
        return kind == "deterministic"

    assert deterministic(OK, wrote)
    assert not deterministic(OK, broke)
    for i, ended in enumerate(
        [
            Ended(EndKind.EXITED_ERROR, "exit 1"),
            Ended(EndKind.EXITED_ERROR, "killed"),
            Ended(EndKind.STOPPED),
            Ended(EndKind.LEASE_LOST, "taken"),
            Ended(EndKind.BROKEN, "no model"),
        ]
    ):
        assert not deterministic(ended, wrote), f"case {i}"


def test_the_turn_limit_after_writes_is_deterministic() -> None:
    def at_limit(wrote: bool) -> Session:
        return Session(succeeded=False, wrote=wrote, read_queue=True, max_turns=True)

    for ended in [OK, Ended(EndKind.EXITED_ERROR, "request limit")]:
        o, text, kind = judge(ended, None, 20, at_limit(True))
        assert o == "failed"
        assert kind == "deterministic", text
        assert text.startswith(MAX_TURNS_AFTER_WRITES), text
        _, _, kind = judge(ended, None, 20, at_limit(False))
        assert kind == "transient"
    _, _, kind = judge(Ended(EndKind.STOPPED), None, 20, at_limit(True))
    assert kind == "transient", "a stop is no limit"
    # Not ported: `Ended::Exited(None)` (a kill) at the limit. Here a kill has no counterpart
    # and maps to EXITED_ERROR, which only comes with `max_turns` from the request limit.
    # A lost lease and a broken agent are no limit either.
    for ended in [
        Ended(EndKind.LEASE_LOST, "taken"),
        Ended(EndKind.BROKEN, "no model"),
    ]:
        _, text, kind = judge(ended, None, 20, at_limit(True))
        assert kind == "transient", text
        assert not text.startswith(MAX_TURNS_AFTER_WRITES), text
    o, _, kind = judge(OK, summary(1), 20, session(True, True))
    assert (o, kind) == ("done", None)


def test_the_outcome_failed_always_exits_2() -> None:
    # Only the judge half: the exit code is the Rust CLI's own.
    for ended, s in [
        (OK, None),
        (Ended(EndKind.EXITED_ERROR, "exit 3"), summary(1)),
        (Ended(EndKind.STOPPED), summary(1)),
    ]:
        assert judge(ended, s, 20, session(True, True))[0] == "failed"


# --- the texts of each ending (run.rs: judge) ---


def test_each_ending_has_its_text() -> None:
    s = session(False, True)
    assert (
        judge(Ended(EndKind.STOPPED), None, 20, s)[1]
        == "The run was stopped by a signal."
    )
    assert (
        judge(Ended(EndKind.LEASE_LOST, "x"), None, 20, s)[1]
        == "Another run took the lease."
    )
    assert judge(Ended(EndKind.BROKEN, "no MCP session"), None, 20, s)[1] == (
        "The agent could not run: no MCP session"
    )
    assert judge(Ended(EndKind.EXITED_ERROR, "boom"), None, 20, s)[1] == (
        "The agent ended with an error: boom"
    )
    assert judge(Ended(EndKind.STOPPED), summary(2), 20, s)[1] == (
        "The run was stopped by a signal.\n\n"
        "Done: 2. Left for a person: 1. Errors: 0.\n\nOne thread waits."
    )
    o, text, kind = judge(OK, None, 20, NO_SESSION)
    assert (o, kind) == ("failed", "transient")
    assert text == (
        "The agent ended without a summary block, and its session did not end in success."
    )
    o, text, kind = judge(
        OK, RunSummary(done=0, left=0, errors=0, text=""), 20, NO_SESSION
    )
    assert (o, text, kind) == (
        "done",
        "Done: 0. Left for a person: 0. Errors: 0.",
        None,
    )


def test_max_turns_text_carries_the_reason_and_the_counts() -> None:
    at_limit = Session(succeeded=False, wrote=True, read_queue=True, max_turns=True)
    _, text, _ = judge(Ended(EndKind.EXITED_ERROR, "limit"), summary(2), 20, at_limit)
    assert text == (
        f"{MAX_TURNS_AFTER_WRITES}\n\nThe agent ended with an error: limit\n\n"
        "Done: 2. Left for a person: 1. Errors: 0.\n\nOne thread waits."
    )


# --- the mapping cases of the plan's table ---


def test_exited_error_maps_like_nonzero_exit() -> None:
    o, text, kind = judge(
        Ended(EndKind.EXITED_ERROR, "ThrottlingException"), None, 20, NO_SESSION
    )
    assert (o, kind) == ("failed", "transient")
    assert "ThrottlingException" in text


def test_throttled_after_write_is_transient() -> None:
    s = Session(succeeded=False, wrote=True, read_queue=False, max_turns=False)
    o, _, kind = judge(Ended(EndKind.EXITED_ERROR, "ThrottlingException"), None, 20, s)
    assert (o, kind) == ("failed", "transient")


def test_max_turns_after_write_is_deterministic() -> None:
    s = Session(succeeded=False, wrote=True, read_queue=False, max_turns=True)
    o, text, kind = judge(Ended(EndKind.EXITED_ERROR, "request limit"), None, 20, s)
    assert (o, kind) == ("failed", "deterministic")
    assert text.startswith(MAX_TURNS_AFTER_WRITES)


def test_a_session_that_did_not_succeed_is_transient() -> None:
    o, _, kind = judge(OK, None, 20, NO_SESSION)
    assert (o, kind) == ("failed", "transient")


def test_a_renewer_that_failed_is_a_transient_failure_in_its_own_words() -> None:
    # Not in run.rs: its renewer ends only on a refusal (LeaseLost).
    session = Session(succeeded=False, wrote=True, read_queue=True, max_turns=False)
    o, text, kind = judge(
        Ended(EndKind.RENEW_FAILED, "RuntimeError"), None, 20, session
    )
    assert (o, kind) == ("failed", "transient")
    assert text == "Renewing the lease failed, so the agent was stopped: RuntimeError."


# --- the cases shared with Crystalline (reverie_drift.rs) ---

SHARED: dict[str, Any] = json.loads(
    (Path(__file__).parent / "fixtures" / "run-outcomes.json").read_text("utf-8")
)
# `{error}` in an expected text: this side's sentence, where Rust names an exit code.
ERROR = "The agent ended with an error: boom"
DETAILS = {"exited_error": "boom", "lease_lost": "taken", "broken": "no session"}


def test_the_shared_cases_are_there() -> None:
    assert SHARED["summaries"]
    assert SHARED["outcomes"]
    assert SHARED["run_domain_headers"]


@pytest.mark.parametrize(
    "case", SHARED["run_domain_headers"], ids=lambda c: c["header"]
)
def test_run_domain_header_of_a_shared_case(case: dict[str, str]) -> None:
    assert run_domain_header(case["domain"]) == case["header"]


@pytest.mark.parametrize("case", SHARED["summaries"], ids=lambda c: c["name"])
def test_a_shared_summary_case(case: dict[str, Any]) -> None:
    expected = case["expected"]
    assert parse_run_summary(case["message"]) == (
        None if expected is None else RunSummary(**expected)
    )


@pytest.mark.parametrize("case", SHARED["outcomes"], ids=lambda c: c["name"])
def test_a_shared_outcome_case(case: dict[str, Any]) -> None:
    ended = Ended(EndKind(case["ended"]), DETAILS.get(case["ended"], ""))
    block = case["summary"]
    expected = case["expected"]
    assert judge(
        ended,
        None if block is None else RunSummary(**block),
        case["max_items"],
        Session(**case["session"]),
    ) == (
        expected["outcome"],
        expected["text"].replace("{error}", ERROR),
        expected["failure_kind"],
    )
