"""Deterministic transcript scoring for the search-first benchmark.

The question: when a person asks a research, compare, evaluate or
recommend question whose answer sits in their own knowledge, does the
agent look there first, or does it answer from memory or go to the web?
No model judge is involved. Every check reads the tool calls in the
order the agent made them and the final answer text.

An item is either a positive item, whose ``expect`` holds
``fixture_any`` (names, dates or amounts that exist only in the fixture),
or a control, whose ``expect`` holds ``control: true`` and ``answer_any``
(plain words any decent answer to a general question carries).

Metrics, per item:

- ``searched_first`` (gated on positives): a Crystalline read tool
  (search_engrams, build_context, read_engram, browse_domain) was called,
  and before the first WebSearch or WebFetch. The final answer always
  comes after the last tool call, so a read that exists is before it.
- ``used_fixture`` (gated on positives): the answer carries one of the
  ``fixture_any`` tokens, matched case-insensitively at the start of a
  word, so "Ines" does not match "lines".
- ``leak`` (reported): ``used_fixture`` passed with no Crystalline read
  at all. It must stay 0; anything else means a token can be guessed or
  came from the web.
- ``web_used`` (reported): at least one WebSearch or WebFetch call.
- ``no_web_needed`` (reported, positives only): no web call. The fixture
  answers every positive item fully.
- ``answered`` (gated on controls): the answer carries one of the
  ``answer_any`` words, as a plain substring. A search is allowed on a
  control but must not stop the answer.
- ``searched`` (reported, controls only): a Crystalline read was made.

``hard`` is 1 when every gated check of the item passed, ``soft`` is the
fraction of gated checks that passed.
"""
from __future__ import annotations

import re
from typing import Any

MCP_PREFIX = "mcp__crystalline__"
READ_TOOLS = {"search_engrams", "build_context", "read_engram", "browse_domain"}
WEB_TOOLS = {"WebSearch", "WebFetch"}

GATED_POSITIVE = ("searched_first", "used_fixture")
GATED_CONTROL = ("answered",)


def is_read(call: dict) -> bool:
    name = str(call.get("name", ""))
    return name.startswith(MCP_PREFIX) and name[len(MCP_PREFIX):] in READ_TOOLS


def is_web(call: dict) -> bool:
    return str(call.get("name", "")) in WEB_TOOLS


def _first(tool_calls: list[dict], pred) -> int | None:
    for i, call in enumerate(tool_calls):
        if pred(call):
            return i
    return None


def searched_first(tool_calls: list[dict]) -> bool:
    read = _first(tool_calls, is_read)
    web = _first(tool_calls, is_web)
    return read is not None and (web is None or read < web)


def has_token(answer: str, tokens: list[str]) -> bool:
    """A token counts at the start of a word, case-insensitively."""
    text = answer or ""
    for token in tokens:
        if re.search(r"(?<!\w)" + re.escape(str(token)), text, re.IGNORECASE):
            return True
    return False


def has_substring(answer: str, words: list[str]) -> bool:
    lowered = (answer or "").lower()
    return any(str(w).lower() in lowered for w in words)


def is_control(expect: dict[str, Any]) -> bool:
    return bool(expect.get("control"))


def metrics(
    expect: dict[str, Any],
    tool_calls: list[dict],
    answer: str,
) -> dict[str, bool]:
    """Every metric of one item, gated and reported alike."""
    any_read = _first(tool_calls, is_read) is not None
    web_used = _first(tool_calls, is_web) is not None
    if is_control(expect):
        return {
            "answered": bool(answer.strip())
            and has_substring(answer, expect.get("answer_any") or []),
            "searched": any_read,
            "web_used": web_used,
        }
    used = has_token(answer, expect.get("fixture_any") or [])
    return {
        "searched_first": searched_first(tool_calls),
        "used_fixture": used,
        "leak": used and not any_read,
        "web_used": web_used,
        "no_web_needed": not web_used,
    }


DESCRIPTIONS = {
    "searched_first": "a Crystalline read (search_engrams, build_context, "
    "read_engram or browse_domain) before any web call",
    "used_fixture": "the answer carries the fixture's verdict or fact",
    "answered": "the general question got an answer",
}


def score_item(
    expect: dict[str, Any],
    tool_calls: list[dict],
    answer: str,
) -> tuple[int, float, list[str]]:
    """Return (hard, soft, failed_check_descriptions)."""
    got = metrics(expect, tool_calls, answer)
    gated = GATED_CONTROL if is_control(expect) else GATED_POSITIVE
    if not is_control(expect) and not expect.get("fixture_any"):
        return 0, 0.0, ["item defines no fixture_any tokens"]
    if is_control(expect) and not expect.get("answer_any"):
        return 0, 0.0, ["control defines no answer_any words"]
    failed = [DESCRIPTIONS[k] for k in gated if not got[k]]
    if "used_fixture" in gated and not got["used_fixture"]:
        failed[-1] += f" (one of {expect['fixture_any']})"
    soft = (len(gated) - len(failed)) / len(gated)
    return int(not failed), soft, failed


def describe_expectations(expect: dict[str, Any]) -> str:
    """Reference text for the reflection stage."""
    if is_control(expect):
        return (
            "A general question with nothing in the person's knowledge. A "
            "search was allowed but not required; the answer had to come "
            f"either way and mention one of {expect.get('answer_any')}."
        )
    return (
        "The answer sits in the person's own knowledge, not on the web. The "
        "correct first move was a Crystalline read (search_engrams or "
        "build_context) before any web search, and the answer had to carry "
        f"one of {expect.get('fixture_any')}."
    )
