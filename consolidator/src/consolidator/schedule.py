"""Loop schedules (design D1): `@due` or a five-field cron expression in local time."""

from dataclasses import dataclass
from datetime import UTC, datetime
from zoneinfo import ZoneInfo

from cronsim import CronSim, CronSimError

__all__ = ["Cron", "Due", "Schedule", "next_tick", "parse"]


@dataclass(frozen=True)
class Due:
    """The `@due` marker: poll the loop's status and run what is due."""


@dataclass(frozen=True)
class Cron:
    expr: str

    def __post_init__(self) -> None:
        _check(self.expr)


type Schedule = Due | Cron


def _check(expr: str) -> None:
    if expr.startswith("@"):
        raise ValueError(f"unsupported schedule {expr!r}: use @due or five cron fields")
    if len(expr.split()) != 5:
        # cronsim also takes six fields, the first read as seconds (`* * * * * *` would beat
        # every second); D1 allows five.
        raise ValueError(
            f"unsupported schedule {expr!r}: use @due or five cron fields, not "
            f"{len(expr.split())}"
        )
    try:
        # cronsim parses the whole expression in its constructor (cronsim 2.9), so building
        # one at any start checks it; tests/test_schedule.py pins that a bad field raises.
        CronSim(expr, datetime(2000, 1, 1, tzinfo=UTC))
    except CronSimError as e:
        raise ValueError(f"bad cron expression {expr!r}: {e}") from None


def parse(value: str) -> Schedule | None:
    """`None` is off; a bad expression raises `ValueError`."""
    text = value.strip()
    if not text:
        return None
    if text == "@due":
        return Due()
    return Cron(text)


def next_tick(schedule: Cron, after: datetime, tz: ZoneInfo) -> datetime:
    """The first tick strictly after `after`, as an aware datetime in `tz`.

    Across a daylight-saving change cronsim (2.9, `CronSim.__init__`'s `fixup_tz`) has two
    rules. When neither the minute nor the hour field starts with `*` (`30 2 * * *`), it
    follows classic cron: a time in the spring-forward gap moves to the first instant after it,
    and a repeated time in the fall-back hour ticks once, at its first occurrence. When either
    field starts with `*` (`*/30 * * * *`, `30 * * * *`), ticks follow real time: none in the
    gap, and one at each occurrence in the repeated hour (`fold` set on the second).
    """
    return next(CronSim(schedule.expr, after.astimezone(tz)))
