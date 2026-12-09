"""Print what the sandbox server tells an agent: the ``instructions`` of
its ``initialize`` answer and every tool's name and description.

This is everything the pure MCP arm sees about Crystalline, so a change to
the routing text or a tool description can be diffed against a baseline.

    uv run python -m envs.crystalline_search_first.served > served.txt
"""
from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
from pathlib import Path

from envs.crystalline_search_first import rollout

HARNESS_ROOT = Path(__file__).resolve().parents[2]
BIN = str(HARNESS_ROOT.parent.parent / "target" / "release" / "crystalline")


def served(crystalline_bin: str = BIN, workspace: str = "kestrel") -> dict:
    sandbox = Path(tempfile.mkdtemp(prefix="cst-sf-served-"))
    try:
        mcp_config, _ = rollout.setup_search_first_sandbox(
            {"workspace": workspace}, sandbox,
            HARNESS_ROOT / "fixtures" / "workspaces", crystalline_bin,
        )
        server = json.loads(mcp_config.read_text())["mcpServers"]["crystalline"]
        messages = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "search-first-probe", "version": "0"}}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
        ]
        proc = subprocess.run(
            [server["command"], *server["args"]],
            input="".join(json.dumps(m) + "\n" for m in messages),
            capture_output=True, text=True, timeout=120,
            env={**rollout.common.sandbox_env(sandbox), **server["env"]},
        )
        answers = {}
        for line in proc.stdout.splitlines():
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if "id" in msg:
                answers[msg["id"]] = msg.get("result") or {}
        return {
            "instructions": answers.get(1, {}).get("instructions", ""),
            "tools": [
                {"name": t["name"], "description": t.get("description", "")}
                for t in answers.get(2, {}).get("tools", [])
            ],
        }
    finally:
        shutil.rmtree(sandbox, ignore_errors=True)


def main() -> None:
    got = served()
    print("# instructions\n")
    print(got["instructions"])
    print(f"\n# tools ({len(got['tools'])})\n")
    for tool in got["tools"]:
        print(f"## {tool['name']}\n\n{tool['description']}\n")


if __name__ == "__main__":
    main()
