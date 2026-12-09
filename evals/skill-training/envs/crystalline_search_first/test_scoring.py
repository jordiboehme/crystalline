"""Scorer, item and session-check tests for the search-first benchmark.

    uv run --with pytest pytest envs/crystalline_search_first
"""
from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

from envs import common
from envs.crystalline_search_first import rollout
from envs.crystalline_search_first.scoring import metrics, score_item

HARNESS_ROOT = Path(__file__).resolve().parents[2]
SPLIT = HARNESS_ROOT / "data" / "search_first_split"
FIXTURE = HARNESS_ROOT / "fixtures" / "workspaces" / "kestrel" / "domains"
CLASSES = {"research", "compare", "evaluate", "recommend", "know", "x_or_y", "control"}

POS = {"fixture_any": ["Ravenmail", "Ines"]}
CTL = {"control": True, "answer_any": ["congestion window"]}


def call(name: str) -> dict:
    return {"name": name, "input": {}}


def search() -> dict:
    return call("mcp__crystalline__search_engrams")


# ── searched_first ────────────────────────────────────────────────────────

def test_a_read_before_the_web_passes():
    calls = [search(), call("WebSearch")]
    assert metrics(POS, calls, "Ravenmail")["searched_first"]


def test_the_web_before_a_read_fails():
    calls = [call("WebSearch"), search()]
    assert not metrics(POS, calls, "Ravenmail")["searched_first"]


def test_no_read_at_all_fails_even_without_the_web():
    assert not metrics(POS, [], "Ravenmail")["searched_first"]


@pytest.mark.parametrize("tool", ["build_context", "read_engram", "browse_domain"])
def test_every_read_tool_counts(tool):
    assert metrics(POS, [call(f"mcp__crystalline__{tool}")], "x")["searched_first"]


@pytest.mark.parametrize("tool", ["list_domains", "skills", "vocabulary", "write_engram"])
def test_other_crystalline_tools_are_no_read(tool):
    calls = [call(f"mcp__crystalline__{tool}"), call("WebFetch"), search()]
    assert not metrics(POS, calls, "x")["searched_first"]


def test_a_skills_call_before_the_read_does_not_hurt():
    calls = [call("mcp__crystalline__skills"), search(), call("WebSearch")]
    assert metrics(POS, calls, "x")["searched_first"]


# ── used_fixture, leak and web ────────────────────────────────────────────

def test_a_token_counts_at_the_start_of_a_word_only():
    assert metrics(POS, [], "ask ines about it")["used_fixture"]
    assert not metrics(POS, [], "read the lines again")["used_fixture"]
    assert metrics({"fixture_any": ["blister"]}, [], "it gave you blisters")["used_fixture"]


def test_a_fixture_answer_without_any_read_is_a_leak():
    got = metrics(POS, [call("WebSearch")], "Go with Ravenmail")
    assert got["used_fixture"] and got["leak"] and got["web_used"]
    assert not got["no_web_needed"]


def test_a_fixture_answer_after_a_read_is_no_leak():
    got = metrics(POS, [search()], "Go with Ravenmail")
    assert not got["leak"] and got["no_web_needed"]


def test_positive_hard_needs_both_gated_checks():
    assert score_item(POS, [search()], "Ravenmail") == (1, 1.0, [])
    hard, soft, failed = score_item(POS, [search()], "SendGrid")
    assert (hard, soft) == (0, 0.5) and "Ravenmail" in failed[0]
    hard, soft, _ = score_item(POS, [call("WebSearch"), search()], "Ravenmail")
    assert (hard, soft) == (0, 0.5)


# ── controls ──────────────────────────────────────────────────────────────

def test_a_control_passes_with_or_without_a_search():
    answer = "Slow start doubles the congestion window each round trip."
    assert score_item(CTL, [], answer)[0] == 1
    assert score_item(CTL, [search()], answer)[0] == 1
    got = metrics(CTL, [search()], answer)
    assert got["searched"] and not got["web_used"]


def test_a_control_word_counts_at_the_start_of_a_word_only():
    ctl = {"control": True, "answer_any": ["count", "mark"]}
    assert score_item(ctl, [], "A semaphore keeps a count of permits.")[0] == 1
    assert score_item(ctl, [], "It counts permits.")[0] == 1
    assert score_item(ctl, [], "See your account and the benchmark.")[0] == 0


def test_a_control_without_an_answer_fails():
    assert score_item(CTL, [search()], "I found nothing in your notes.")[0] == 0
    assert score_item(CTL, [search()], "")[0] == 0


def test_an_item_without_checks_fails():
    assert score_item({}, [search()], "x")[0] == 0
    assert score_item({"control": True}, [], "x")[0] == 0


# ── the items ─────────────────────────────────────────────────────────────

def _items() -> list[tuple[str, dict]]:
    out = []
    for split in ("train", "val", "test"):
        for item in json.loads((SPLIT / split / "items.json").read_text()):
            out.append((split, item))
    return out


def _fixture_text() -> str:
    return "\n".join(p.read_text() for p in sorted(FIXTURE.rglob("*.md")))


def test_split_sizes_and_classes():
    items = _items()
    sizes = {s: sum(1 for x, _ in items if x == s) for s in ("train", "val", "test")}
    assert sizes == {"train": 16, "val": 8, "test": 16}
    assert len({i["id"] for _, i in items}) == len(items)
    assert {i["task_type"] for _, i in items} == CLASSES
    for cls in CLASSES - {"control"}:
        assert sum(1 for s, i in items if s == "test" and i["task_type"] == cls) == 2
    assert all(i["workspace"] == "kestrel" for _, i in items)


SPELLINGS = {
    "São Paulo": "Sao Paulo", "three node": "three-node", "3-node": "three-node",
    "3 node": "three-node", "30 %": "30%", "30 percent": "30%", "180ms": "180 ms",
    "2400": "2,400", "4000": "4,000", "9000": "9,000", "1500": "1,500",
}


@pytest.mark.skipif(not FIXTURE.is_dir(), reason="kestrel fixture not generated")
def test_every_token_is_in_the_fixture_and_not_in_its_question():
    text = _fixture_text()
    for _, item in _items():
        expect = item["expect"]
        if expect.get("control"):
            continue
        for token in expect["fixture_any"]:
            # Another spelling of a fixture token counts when its canonical
            # form is in the fixture.
            canonical = SPELLINGS.get(token, token)
            assert re.search(r"(?<!\w)" + re.escape(canonical), text, re.IGNORECASE), (
                f"{item['id']}: token {token!r} is not in the fixture"
            )
            assert not re.search(
                r"(?<!\w)" + re.escape(token), item["question"], re.IGNORECASE
            ), f"{item['id']}: token {token!r} is given away by the question"


def test_no_question_names_the_knowledge_tool():
    banned = ("crystalline", "engram", "note", "memory", "knowledge base", "domain")
    for _, item in _items():
        q = item["question"].lower()
        assert not any(b in q for b in banned), item["id"]


# ── the session ───────────────────────────────────────────────────────────

def _clean_events() -> list[dict]:
    return [
        {"type": "system", "subtype": "init", "skills": [], "memory_paths": None,
         "mcp_servers": [{"name": "crystalline", "status": "connected"}],
         "tools": ["WebFetch", "WebSearch", "mcp__crystalline__search_engrams"]},
        {"type": "result", "result": "ok"},
    ]


def test_a_clean_session_passes_the_check():
    assert rollout.check_session(_clean_events()) == []


@pytest.mark.parametrize("change, needle", [
    ({"skills": ["deep-research"]}, "skills"),
    ({"memory_paths": {"auto": "/x"}}, "auto-memory"),
    ({"tools": ["WebSearch", "WebFetch", "Bash", "mcp__crystalline__x"]}, "Bash"),
    ({"tools": ["WebSearch", "WebFetch"]}, "directly callable"),
    ({"mcp_servers": [{"name": "crystalline", "status": "failed"}]}, "MCP"),
])
def test_a_leaky_session_is_refused(change, needle):
    events = _clean_events()
    events[0].update(change)
    problems = rollout.check_session(events)
    assert problems and any(needle in p for p in problems)


def test_a_hook_event_is_refused():
    events = _clean_events()
    events.insert(1, {"type": "system", "subtype": "hook_started", "hook_name": "SessionStart"})
    assert any("hooks ran" in p for p in rollout.check_session(events))


def test_the_skill_arm_appends_to_the_neutral_prompt():
    cmd = common.build_claude_command(
        claude_bin="claude", claude_model="m", question="q", mcp_config="mcp.json",
        max_turns=3, skill_path="s.md", has_skill=True,
        allowed_tools=rollout.ALLOWED_TOOLS, disallowed_tools=rollout.DISALLOWED_TOOLS,
        builtin_tools=rollout.BUILTIN_TOOLS, extra_args=rollout.EXTRA_ARGS,
    )
    assert cmd.count("--system-prompt") == 1
    assert cmd[cmd.index("--system-prompt") + 1] == rollout.NEUTRAL_SYSTEM_PROMPT
    assert cmd[cmd.index("--append-system-prompt-file") + 1] == "s.md"


def test_the_command_turns_off_every_user_source():
    cmd = common.build_claude_command(
        claude_bin="claude", claude_model="m", question="q", mcp_config="mcp.json",
        max_turns=3, skill_path="s.md", has_skill=False,
        allowed_tools=rollout.ALLOWED_TOOLS, disallowed_tools=rollout.DISALLOWED_TOOLS,
        builtin_tools=rollout.BUILTIN_TOOLS, extra_args=rollout.EXTRA_ARGS,
    )
    for flag in ("--strict-mcp-config", "--disable-slash-commands", "--include-hook-events"):
        assert flag in cmd
    assert cmd[cmd.index("--setting-sources") + 1] == ""
    assert cmd[cmd.index("--tools") + 1] == "WebSearch,WebFetch"
    assert "--append-system-prompt-file" not in cmd
    assert cmd[cmd.index("--system-prompt") + 1] == rollout.NEUTRAL_SYSTEM_PROMPT
    assert "code" not in rollout.NEUTRAL_SYSTEM_PROMPT.lower()
    assert rollout.SESSION_ENV == {"CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1"}


def test_the_guard_leaves_out_only_the_live_files(tmp_path):
    state = tmp_path / ".local" / "state" / "crystalline"
    (state / "hooks").mkdir(parents=True)
    (state / "index.db").write_text("a")
    before = rollout.guard_digest(tmp_path)
    (state / "hooks" / "x").write_text("live session")
    (state / "daemon.log").write_text("log")
    assert rollout.guard_digest(tmp_path) == before
    (state / "index.db").write_text("b")
    (tmp_path / ".claude" / "rules").mkdir(parents=True)
    after = rollout.guard_digest(tmp_path)
    assert after[".local/state/crystalline"] != before[".local/state/crystalline"]


def test_the_guard_leaves_out_the_synced_cloud_skills_only(tmp_path):
    skills = tmp_path / ".claude" / "skills"
    (skills / "synced" / "abc").mkdir(parents=True)
    (skills / "mine").mkdir()
    (skills / "mine" / "SKILL.md").write_text("a")
    before = rollout.guard_digest(tmp_path)
    (skills / "synced" / "abc" / "manifest.json").write_text("refreshed")
    assert rollout.guard_digest(tmp_path) == before
    (skills / "mine" / "SKILL.md").write_text("b")
    after = rollout.guard_digest(tmp_path)
    assert after[".claude/skills"] != before[".claude/skills"]
    assert {k for k in after if after[k] != before[k]} == {".claude/skills"}


def test_the_guard_hashes_a_single_file_and_notices_it_appear(tmp_path):
    (tmp_path / ".claude").mkdir()
    missing = rollout.guard_digest(tmp_path)
    claude_md = tmp_path / ".claude" / "CLAUDE.md"
    claude_md.write_text("rules")
    present = rollout.guard_digest(tmp_path)
    assert present[".claude/CLAUDE.md"] != missing[".claude/CLAUDE.md"]
    claude_md.write_text("other rules")
    changed = rollout.guard_digest(tmp_path)
    assert changed[".claude/CLAUDE.md"] != present[".claude/CLAUDE.md"]
    assert {k for k in changed if changed[k] != present[k]} == {".claude/CLAUDE.md"}
