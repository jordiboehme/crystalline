"""Dataloader for the search-first benchmark: one items.json per split,
each item given a reference_text from its expect object for the
reflection stage."""
from __future__ import annotations

from skillopt.datasets.base import SplitDataLoader

from envs.crystalline_search_first.scoring import describe_expectations


class CrystallineSearchFirstDataLoader(SplitDataLoader):
    def load_split_items(self, split_path: str) -> list[dict]:
        items = super().load_split_items(split_path)
        for item in items:
            if "reference_text" not in item:
                item["reference_text"] = describe_expectations(
                    item.get("expect", {}) or {}
                )
        return items
