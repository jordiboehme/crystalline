"""Search-first benchmark rollout: the shared sandboxed Claude Code runner
with the web tools on and every user-level source of context off.

The reported failure is an agent that answers from memory or reaches for
the web when the answer sits in Crystalline. So this env is the one
exception to the rule that no session may be offered WebSearch or
WebFetch: both are offered and allowed, beside the sandbox MCP server.

The pure MCP arm (an empty skill) must see only what the server sends:
its ``instructions``, tool names and tool descriptions. Nothing from the
real ``~/.claude`` may reach the session, so the command carries

- ``--strict-mcp-config``: the sandbox server is the only MCP server;
- ``--setting-sources ""``: no user, project or local settings, so no
  hooks, permissions, plugins enabled there or CLAUDE.md and rules files;
- ``--system-prompt``: a short neutral prompt in place of Claude Code's
  coding-assistant prompt, close to what Claude Desktop gives;
- ``--disable-slash-commands``: no skills, not even the bundled ones
  (one of them is a web research playbook);
- ``CLAUDE_CODE_DISABLE_AUTO_MEMORY=1``: no auto-memory section in the
  system prompt;
- ``--include-hook-events``: so ``check_session`` can prove no hook ran.

``check_session`` reads every transcript's ``system/init`` event and
aborts the batch when the session was offered anything else. The
``claude`` process keeps the real HOME for its login and writes its own
session files under ``~/.claude/projects``; the MCP server gets a HOME
inside the sandbox. Every batch checksums the real files a leak could
touch and writes ``home_guard.json`` to its out_root.
"""
from __future__ import annotations

import json
import os
import sys
from pathlib import Path

from envs import common
from envs.common import TransientRolloutError  # noqa: F401  (re-export)
from envs.crystalline_search_first.scoring import MCP_PREFIX, score_item

WEB_TOOLS = ["WebSearch", "WebFetch"]
BUILTIN_TOOLS = WEB_TOOLS
ALLOWED_TOOLS = ["mcp__crystalline", *WEB_TOOLS]
DISALLOWED_TOOLS = [t for t in common.DISALLOWED_TOOLS if t not in WEB_TOOLS]
# Claude Code's own system prompt frames the agent as a coding assistant,
# and with it a personal question ("what running shoes should I get?")
# drew refusals. Claude Desktop has no such framing, so the session gets a
# short neutral prompt in its place; the skill arm appends to it.
NEUTRAL_SYSTEM_PROMPT = (
    "You are Claude, a helpful AI assistant. "
    "Use the tools you have when they help."
)
EXTRA_ARGS = [
    "--system-prompt", NEUTRAL_SYSTEM_PROMPT,
    "--disable-slash-commands", "--include-hook-events",
]
SESSION_ENV = {"CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1"}

# The real files a leak would read from or write to. Left out: the state
# folder's hooks/ and daemon.log, which the person's own live sessions
# write while a batch runs, and ~/.claude/skills/synced, which every claude
# process refreshes from the account's cloud skills at start (seen in the
# first baseline batch, at 12:47:22 on 2026-12-09, mid-batch).
GUARDED = [
    ".claude/skills", ".claude/commands", ".claude/agents", ".claude/rules",
    ".claude/CLAUDE.md", ".claude/settings.json",
    ".config/crystalline", ".local/state/crystalline",
]
GUARD_EXCLUDE = {
    ".local/state/crystalline": {"hooks", "daemon.log"},
    ".claude/skills": {"synced"},
}


def check_session(events: list[dict]) -> list[str]:
    """Problems with what the session was given; empty when it is clean."""
    inits = [
        e for e in events
        if e.get("type") == "system" and e.get("subtype") == "init"
    ]
    if not inits:
        return ["no init event in the transcript"]
    init = inits[0]
    problems = []
    if init.get("skills"):
        problems.append(f"skills offered: {init.get('skills')}")
    if init.get("memory_paths"):
        problems.append(f"auto-memory on: {init.get('memory_paths')}")
    servers = init.get("mcp_servers") or []
    if [(s.get("name"), s.get("status")) for s in servers] != [
        ("crystalline", "connected")
    ]:
        problems.append(f"MCP servers: {servers}")
    tools = init.get("tools") or []
    foreign = [
        t for t in tools
        if t not in WEB_TOOLS and not t.startswith(MCP_PREFIX)
    ]
    if foreign:
        problems.append(f"tools beyond the server and the web: {foreign}")
    missing = [t for t in WEB_TOOLS if t not in tools]
    if missing:
        problems.append(f"web tools missing: {missing}")
    if not any(t.startswith(MCP_PREFIX) for t in tools):
        problems.append("no Crystalline tool is directly callable")
    hooks = [
        e.get("hook_name") or e.get("hook_event")
        for e in events
        if e.get("type") == "system" and str(e.get("subtype", "")).startswith("hook")
    ]
    if hooks:
        problems.append(f"hooks ran: {hooks}")
    return problems


def models_dir() -> Path:
    """The embedding model cache of a normal install on this machine."""
    explicit = os.environ.get("CRYSTALLINE_MODELS_DIR")
    if explicit:
        return Path(explicit).expanduser()
    cache = os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
    return Path(cache) / "crystalline" / "models"


def setup_search_first_sandbox(
    item: dict,
    sandbox: Path,
    fixture_root: Path,
    crystalline_bin: str,
) -> tuple[Path, None]:
    (sandbox / "cache").mkdir(exist_ok=True)
    extra_env = {
        "XDG_CACHE_HOME": str(sandbox / "cache"),
        "CRYSTALLINE_TEST_NO_KEYCHAIN": "1",
        # The embedding model is read from the person's own cache. A cache
        # folder inside the sandbox holds no model.
        "CRYSTALLINE_MODELS_DIR": str(models_dir()),
    }
    mcp_config = common.setup_sandbox(
        sandbox, fixture_root / str(item["workspace"]), crystalline_bin,
        extra_env=extra_env, isolate_home=True,
    )
    # Embed before the session starts. Without it every search runs in
    # text mode, where all query words must match, so a natural question
    # finds nothing; a real install has its engrams embedded.
    env = {**common.sandbox_env(sandbox), **common.home_env(sandbox), **extra_env}
    proc = common.run_cmd(
        [
            crystalline_bin, "--db", str(sandbox / "index.db"), "sync", "--embed",
            "--config", str(sandbox / "config.yaml"),
        ],
        env=env, timeout=300,
    )
    if proc.returncode != 0 or "embedded" not in proc.stdout + proc.stderr:
        raise RuntimeError(f"sync --embed failed: {(proc.stdout + proc.stderr)[-500:]}")
    return mcp_config, None


def guard_digest(home: Path | None = None) -> dict[str, str]:
    return common.guard_digest(home or Path.home(), GUARDED, GUARD_EXCLUDE)


def run_batch(
    *,
    items: list[dict],
    skill_content: str,
    out_root: str,
    claude_bin: str,
    claude_model: str,
    crystalline_bin: str,
    fixture_root: str,
    workers: int = 4,
    max_turns: int = 16,
    exec_timeout: int = 300,
) -> list[dict]:
    fixture_root_path = Path(fixture_root)
    # The session starts the server from its own working folder, so a
    # relative binary path would not resolve there.
    crystalline_bin = str(Path(crystalline_bin).resolve())

    def _setup(item: dict, sandbox: Path):
        return setup_search_first_sandbox(
            item, sandbox, fixture_root_path, crystalline_bin
        )

    def _score(item, sandbox, tool_calls, answer, prepared):
        del sandbox, prepared
        return score_item(item.get("expect", {}) or {}, tool_calls, answer)

    before = guard_digest()
    try:
        return common.run_batch(
            items=items,
            skill_content=skill_content,
            out_root=out_root,
            claude_bin=claude_bin,
            claude_model=claude_model,
            crystalline_bin=crystalline_bin,
            fixture_root=fixture_root,
            workers=workers,
            max_turns=max_turns,
            exec_timeout=exec_timeout,
            score=_score,
            setup=_setup,
            session_env=lambda sandbox: dict(SESSION_ENV),
            allowed_tools=ALLOWED_TOOLS,
            disallowed_tools=DISALLOWED_TOOLS,
            builtin_tools=BUILTIN_TOOLS,
            extra_args=EXTRA_ARGS,
            check_session=check_session,
            default_task_type="search_first",
            sandbox_prefix="cst-sf-",
        )
    finally:
        after = guard_digest()
        changed = sorted(k for k in before if before[k] != after[k])
        Path(out_root).mkdir(parents=True, exist_ok=True)
        (Path(out_root) / "home_guard.json").write_text(
            json.dumps(
                {"before": before, "after": after, "changed": changed}, indent=2
            ),
            encoding="utf-8",
        )
        if changed:
            print(
                f"WARNING: real files changed during the batch: {changed}",
                file=sys.stderr,
            )
