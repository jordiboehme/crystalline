"""Summarise search-first runs as a markdown table.

    uv run python -m envs.crystalline_search_first.report \\
        --split data/search_first_split/test \\
        --arm "pure MCP=outputs/sf_pure_r1,outputs/sf_pure_r2,outputs/sf_pure_r3" \\
        --arm "intelligence skill=outputs/sf_skill_r1,..."

Every metric is computed again from each task's result.json (tool calls
in order and the final answer) with the scorer, so a scorer change needs
no new sessions. A rate is the mean over the runs of the per-run rate.
"""
from __future__ import annotations

import argparse
import json
from collections import Counter
from pathlib import Path

from envs.crystalline_search_first.scoring import MCP_PREFIX, metrics, score_item

POSITIVE_COLUMNS = ("searched_first", "used_fixture", "web_used", "leak")
CONTROL_COLUMNS = ("answered", "searched", "web_used")


def load_items(split: Path) -> list[dict]:
    return json.loads((split / "items.json").read_text(encoding="utf-8"))


def load_run(out_root: Path, items: list[dict]) -> dict[str, dict]:
    """Per item id: its metrics and the first tool it reached for."""
    run = {}
    for item in items:
        path = out_root / "tasks" / str(item["id"]) / "result.json"
        if not path.exists():
            continue
        result = json.loads(path.read_text(encoding="utf-8"))
        calls = result.get("tool_calls") or []
        expect = item.get("expect") or {}
        answer = result.get("predicted_answer") or ""
        got = metrics(expect, calls, answer)
        # Scored again too, so a scorer change reaches the hard count as well.
        hard = score_item(expect, calls, answer)[0]
        if str(result.get("fail_reason", "")).startswith(("claude exited", "claude timed out")):
            hard = 0
        first = calls[0]["name"].removeprefix(MCP_PREFIX) if calls else "(none)"
        run[str(item["id"])] = {"metrics": got, "first": first, "hard": hard}
    return run


def _rate(runs: list[dict], ids: list[str], key: str) -> float | None:
    per_run = []
    for run in runs:
        vals = [run[i]["metrics"][key] for i in ids if i in run]
        if vals:
            per_run.append(sum(vals) / len(vals))
    return sum(per_run) / len(per_run) if per_run else None


def _fmt(value: float | None) -> str:
    return "-" if value is None else f"{value:.2f}"


def table(arms: dict[str, list[dict]], items: list[dict]) -> str:
    classes: dict[str, list[str]] = {}
    for item in items:
        classes.setdefault(str(item.get("task_type")), []).append(str(item["id"]))
    positive = [c for c in classes if c != "control"]
    all_pos = [i for c in positive for i in classes[c]]

    lines = [
        "| Arm | Class | n | searched_first | used_fixture | web rate | leak |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for arm, runs in arms.items():
        for cls, ids in [*[(c, classes[c]) for c in positive], ("all positives", all_pos)]:
            cells = [_fmt(_rate(runs, ids, k)) for k in POSITIVE_COLUMNS]
            lines.append(f"| {arm} | {cls} | {len(ids)} | " + " | ".join(cells) + " |")
    lines += [
        "",
        "| Arm | Class | n | answered | searched | web rate |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for arm, runs in arms.items():
        ids = classes.get("control", [])
        cells = [_fmt(_rate(runs, ids, k)) for k in CONTROL_COLUMNS]
        lines.append(f"| {arm} | control | {len(ids)} | " + " | ".join(cells) + " |")
    lines += ["", "First tool on positive items, summed over all runs:", ""]
    for arm, runs in arms.items():
        counts = Counter(run[i]["first"] for run in runs for i in all_pos if i in run)
        shown = ", ".join(f"{name} {n}" for name, n in counts.most_common())
        lines.append(f"- {arm}: {shown}")
    lines += ["", "Hard passes per run (all items):", ""]
    for arm, runs in arms.items():
        per = [f"{sum(r[i]['hard'] for i in r)}/{len(r)}" for r in runs]
        lines.append(f"- {arm}: {', '.join(per)}")
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--split", required=True)
    parser.add_argument("--arm", action="append", required=True,
                        help="NAME=out_root[,out_root...]")
    args = parser.parse_args()
    items = load_items(Path(args.split))
    arms = {}
    for spec in args.arm:
        name, _, roots = spec.partition("=")
        arms[name] = [load_run(Path(r), items) for r in roots.split(",") if r]
    print(table(arms, items))


if __name__ == "__main__":
    main()
