"""The summary block parser and the run judge, ported from Crystalline v0.40.2.

`parse_run_summary` is `crates/core/src/automation.rs` (`parse_run_summary`, `count`,
`next_count`); `judge` is `crates/cli/src/automation/run.rs` (`judge`). `Ended` and `Session`
describe a Pydantic AI run the way `run.rs` describes a Claude Code session.
"""

from dataclasses import dataclass, field
from enum import Enum
from typing import Any, Literal

from reverie.contract import MAX_TURNS_AFTER_WRITES, NO_SUMMARY_AFTER_WRITES

# The characters Rust's `str::trim` removes (Unicode White_Space), so trimming matches it
# exactly; Python's `str.strip()` also removes U+001C..U+001F, which Rust keeps.
_RUST_WHITESPACE = (
    "\t\n\x0b\x0c\r \x85\xa0\u1680"
    + "".join(map(chr, range(0x2000, 0x200B)))
    + "\u2028\u2029\u202f\u205f\u3000"
)
_MAX_U64 = 2**64 - 1
_ASCII_LOWER = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")


@dataclass(frozen=True)
class RunSummary:
    """The fixed block a headless run's agent ends with, read into numbers."""

    done: int
    """Items the run settled."""
    left: int
    """Items it left for a person."""
    errors: int
    """Errors it met."""
    text: str
    """The free text under the three counts."""


def _trim(s: str) -> str:
    return s.strip(_RUST_WHITESPACE)


def _lines(s: str) -> list[str]:
    """Rust's `str::lines` up to a `\\r` at a line's end, which `_trim` removes anyway."""
    if not s:
        return []
    parts = s.split("\n")
    if parts[-1] == "":
        parts.pop()
    return parts


def parse_run_summary(last_message: str) -> RunSummary | None:
    """The summary block at the end of `last_message`, or `None` without one.

    The block is the last `Done: <n>`, `Left for a person: <n>` and `Errors: <n>` lines in that
    order (blank lines between them, spaces around them, a code fence around the block, markdown
    bold or italics, a leading list marker and words after the number are fine); the lines under
    it are its text. The block carries no cap signal: a run whose `done` reached its `max_items`
    is recorded as stopped at the cap, not as done.
    """
    # automation.rs: parse_run_summary
    lines = [_trim(line) for line in _lines(last_message)]
    for at in reversed(range(len(lines))):
        done = _count(lines[at], "Done")
        if done is None:
            continue
        left = _next_count(lines, at + 1, "Left for a person")
        if left is None:
            continue
        left_at, left_n = left
        errors = _next_count(lines, left_at + 1, "Errors")
        if errors is None:
            continue
        errors_at, errors_n = errors
        text = [line for line in lines[errors_at + 1 :] if not line.startswith("```")]
        return RunSummary(
            done=done, left=left_n, errors=errors_n, text=_trim("\n".join(text))
        )
    return None


def _count(line: str, key: str) -> int | None:
    """The number on a `<key>: <n>` line, or `None` for any other line.

    Bold and italic marks and a leading `-` or `+` list marker are ignored, and the number is the
    value's leading ASCII digits (a number past u64 is no number, as Rust's `parse().ok()`).
    """
    # automation.rs: count
    plain = _trim("".join(c for c in line if c not in "*_"))
    if plain.startswith(("- ", "+ ")):
        plain = plain[2:]
    name, sep, value = plain.partition(":")
    if not sep:
        return None
    if _trim(name).translate(_ASCII_LOWER) != key.translate(_ASCII_LOWER):
        return None
    value = value.lstrip(_RUST_WHITESPACE)
    digits = 0
    while digits < len(value) and "0" <= value[digits] <= "9":
        digits += 1
    if digits == 0:
        return None
    n = int(value[:digits])
    return n if n <= _MAX_U64 else None


def _next_count(lines: list[str], start: int, key: str) -> tuple[int, int] | None:
    """The first line from `start` on that is not blank, when it is a `<key>: <n>` line."""
    # automation.rs: next_count
    at = next((i for i in range(start, len(lines)) if lines[i]), None)
    if at is None:
        return None
    n = _count(lines[at], key)
    return None if n is None else (at, n)


class EndKind(Enum):
    """How the agent run ended (run.rs: `Ended`)."""

    EXITED_OK = "exited_ok"
    """The run returned (`Ended::Exited(Some(0))`)."""
    EXITED_ERROR = "exited_error"
    """The model or the toolset raised, the request limit included (`Ended::Exited(Some(c != 0))`)."""
    STOPPED = "stopped"
    """The run was cancelled by a stop signal, or never started (`Ended::Stopped`)."""
    LEASE_LOST = "lease_lost"
    """A renew was refused: another run holds the lease now (`Ended::LeaseLost`)."""
    BROKEN = "broken"
    """The agent could not be built or its MCP session not opened (`Ended::Broken`)."""
    RENEW_FAILED = "renew_failed"
    """The renewer itself failed (a bug, not a refusal), so the agent was stopped. Not in
    run.rs, whose renewer ends only on a refusal; judged like a lost lease, in its own words."""


@dataclass(frozen=True)
class Ended:
    """How the agent's run ended (run.rs: `Ended`), with a sentence on why.

    `detail` is empty for `EXITED_OK` and `STOPPED`; for `EXITED_ERROR`, `BROKEN` and
    `RENEW_FAILED` it is the error, redacted, and goes into the recorded summary; for
    `LEASE_LOST` it is the server's refusal, which is logged and, as run.rs does, left out of
    the summary.
    """

    kind: EndKind
    detail: str = ""
    fields: dict[str, Any] = field(default_factory=dict[str, Any], compare=False)
    """What the log line of the run's end says beside `detail`: Bedrock's error, for example."""


@dataclass(frozen=True)
class Session:
    """What the run shows about the agent's session, for `judge` (run.rs: `Session`)."""

    succeeded: bool
    """The run returned normally, whatever its text (run.rs:898: a `success` result)."""
    wrote: bool
    """The agent called a tool that is not in `HEADLESS_READ_TOOLS`."""
    read_queue: bool
    """The agent called its loop's queue tool."""
    max_turns: bool
    """The run ended at its request limit."""


Outcome = Literal["done", "stopped_at_cap", "failed"]
FailureKind = Literal["deterministic", "transient"]


def judge(
    ended: Ended, summary: RunSummary | None, max_items: int, session: Session
) -> tuple[Outcome, str, FailureKind | None]:
    """The outcome a run is recorded with, its summary text, and its failure kind.

    `stopped_at_cap` when the summary's `done` reached the cap, `done` when the agent ended by
    itself without an error with a summary below it, `failed` otherwise: no summary, an error, a
    stop signal, a lost lease or a renewer that failed. One exception: an agent that ended
    without an error and without a summary, whose session succeeded, that read its queue and
    wrote nothing looked and found nothing to do, so its run is `done`. A failed run whose session succeeded and whose agent
    wrote without a summary is deterministic (text starts with `NO_SUMMARY_AFTER_WRITES`); so is
    a run whose agent wrote and then reached its turn limit (`MAX_TURNS_AFTER_WRITES`). Every
    other failure is transient. The failure kind is `None` for a run that did not fail.
    """
    # run.rs: judge
    counts: str | None = None
    if summary is not None:
        counts = f"Done: {summary.done}. Left for a person: {summary.left}. Errors: {summary.errors}."
        if summary.text:
            counts += "\n\n" + summary.text

    match ended.kind:
        case EndKind.EXITED_OK:
            why = None
        case EndKind.EXITED_ERROR:
            why = f"The agent ended with an error: {ended.detail}"
        case EndKind.STOPPED:
            why = "The run was stopped by a signal."
        case EndKind.LEASE_LOST:
            why = "Another run took the lease."
        case EndKind.RENEW_FAILED:
            why = (
                f"Renewing the lease failed, so the agent was stopped: {ended.detail}."
            )
        case EndKind.BROKEN:
            why = f"The agent could not run: {ended.detail}"

    if why is None and summary is not None and counts is not None:
        outcome: Outcome = "stopped_at_cap" if summary.done >= max_items else "done"
        return outcome, counts, None
    # The turn limit cuts the same work at the same place on every try.
    if (
        session.max_turns
        and session.wrote
        and ended.kind in (EndKind.EXITED_OK, EndKind.EXITED_ERROR)
    ):
        text = MAX_TURNS_AFTER_WRITES
        for part in (why, counts):
            if part is not None:
                text += "\n\n" + part
        return "failed", text, "deterministic"
    if why is None:
        if not session.succeeded:
            return (
                "failed",
                "The agent ended without a summary block, and its session did not end in success.",
                "transient",
            )
        if session.wrote:
            return "failed", NO_SUMMARY_AFTER_WRITES, "deterministic"
        if not session.read_queue:
            return (
                "failed",
                "The agent ended without a summary block and never read its queue.",
                "transient",
            )
        return (
            "done",
            (
                "The agent read its queue, wrote nothing and ended without a summary block, "
                "so it found nothing to do."
            ),
            None,
        )
    if counts is not None:
        return "failed", f"{why}\n\n{counts}", "transient"
    return "failed", why, "transient"
