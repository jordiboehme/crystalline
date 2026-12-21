from datetime import UTC, datetime, timedelta
from itertools import pairwise
from zoneinfo import ZoneInfo

import pytest

from consolidator.config import ConfigError, load_settings
from consolidator.contract import Loop
from consolidator.schedule import Cron, Due, next_tick, parse

BERLIN = ZoneInfo("Europe/Berlin")


def test_parse() -> None:
    assert isinstance(parse("@due"), Due)
    assert parse("") is None
    assert parse("   ") is None
    cron = parse(" 0 3 * * * ")
    assert isinstance(cron, Cron)
    assert cron.expr == "0 3 * * *"
    for bad in ("0 3 * *", "61 * * * *", "@daily", "nope"):
        with pytest.raises(ValueError):
            parse(bad)


@pytest.mark.parametrize("expr", ["* * * * * *", "0 0 3 * * *", "0 3 * * * 2027"])
def test_parse_refuses_other_than_five_fields(expr: str) -> None:
    # cronsim reads six fields as seconds first; D1 allows five fields only.
    with pytest.raises(ValueError, match="five cron fields"):
        parse(expr)


def test_config_names_the_variable_of_a_six_field_schedule() -> None:
    with pytest.raises(ConfigError, match="CONSOLIDATOR_EVOLVE_SCHEDULE"):
        load_settings(_env(CONSOLIDATOR_EVOLVE_SCHEDULE="0 0 3 * * *"))


def test_next_tick_daily() -> None:
    after = datetime(2026, 12, 18, 3, 0, tzinfo=UTC)
    assert next_tick(Cron("0 3 * * *"), after, UTC) == datetime(
        2026, 12, 19, 3, 0, tzinfo=UTC
    )


def test_next_tick_in_zone() -> None:
    after = datetime(2026, 12, 18, 17, 0, tzinfo=BERLIN)
    got = next_tick(Cron("0 7,12,17 * * 1-5"), after, BERLIN)
    assert got == datetime(2026, 12, 21, 7, 0, tzinfo=BERLIN)
    assert got.utcoffset() == timedelta(hours=1)


def _walk(
    expr: str, start: datetime, end: datetime, tz: ZoneInfo = BERLIN
) -> list[datetime]:
    cron = Cron(expr)
    ticks: list[datetime] = []
    at = start
    while (at := next_tick(cron, at, tz)) < end:
        ticks.append(at)
    return ticks


def test_spring_forward_runs_once() -> None:
    ticks = _walk(
        "30 2 * * *",
        datetime(2027, 3, 27, 12, 0, tzinfo=BERLIN),
        datetime(2027, 3, 29, 12, 0, tzinfo=BERLIN),
    )
    days = [t.astimezone(BERLIN).date().isoformat() for t in ticks]
    assert days == ["2027-03-28", "2027-03-29"]
    # 02:30 does not exist on the 28th: it maps to the first valid instant after it.
    assert ticks[0].astimezone(UTC) == datetime(2027, 3, 28, 1, 0, tzinfo=UTC)


def test_fall_back_runs_once() -> None:
    ticks = _walk(
        "30 2 * * *",
        datetime(2026, 10, 24, 12, 0, tzinfo=BERLIN),
        datetime(2026, 10, 26, 12, 0, tzinfo=BERLIN),
    )
    days = [t.astimezone(BERLIN).date().isoformat() for t in ticks]
    assert days == ["2026-10-25", "2026-10-26"]
    # The ambiguous 02:30 takes its first occurrence (still +02:00).
    assert ticks[0].astimezone(UTC) == datetime(2026, 10, 25, 0, 30, tzinfo=UTC)


def _env(**extra: str) -> dict[str, str]:
    return {
        "CRYSTALLINE_REMOTE_URL": "http://x",
        "CRYSTALLINE_REMOTE_TOKEN": "cag_token",
        "AWS_REGION": "eu-central-1",
        "CONSOLIDATOR_MODEL_ID": "m",
        **extra,
    }


def test_config_rejects_bad_schedule() -> None:
    with pytest.raises(ConfigError, match="CONSOLIDATOR_EVOLVE_SCHEDULE"):
        load_settings(_env(CONSOLIDATOR_EVOLVE_SCHEDULE="nope"))


def test_config_parses_schedules() -> None:
    s = load_settings(_env(CONSOLIDATOR_EVOLVE_SCHEDULE="0 3 * * *"))
    assert isinstance(s.loops[Loop.REFLECT].parsed_schedule, Due)
    assert s.loops[Loop.EVOLVE].parsed_schedule == Cron("0 3 * * *")


NEW_YORK = ZoneInfo("America/New_York")


@pytest.mark.parametrize(
    ("start", "end", "hours"),
    [
        # Six hours on the wall clock: five real ones in spring, seven in autumn.
        (
            datetime(2027, 3, 28, tzinfo=BERLIN),
            datetime(2027, 3, 28, 6, tzinfo=BERLIN),
            5,
        ),
        (
            datetime(2026, 10, 25, tzinfo=BERLIN),
            datetime(2026, 10, 25, 6, tzinfo=BERLIN),
            7,
        ),
        (
            datetime(2027, 3, 14, tzinfo=NEW_YORK),
            datetime(2027, 3, 14, 6, tzinfo=NEW_YORK),
            5,
        ),
        (
            datetime(2026, 11, 1, tzinfo=NEW_YORK),
            datetime(2026, 11, 1, 6, tzinfo=NEW_YORK),
            7,
        ),
    ],
)
def test_every_half_hour_across_a_change_of_time(
    start: datetime, end: datetime, hours: int
) -> None:
    # A tick every 30 real minutes, each instant once, none in the gap, both in the
    # repeated hour.
    tz = start.tzinfo
    assert isinstance(tz, ZoneInfo)
    ticks = _walk("*/30 * * * *", start, end, tz)
    utc = [t.astimezone(UTC) for t in ticks]
    assert len(utc) == hours * 2 - 1  # strictly between start and end
    assert len(set(utc)) == len(utc)
    assert all(b - a == timedelta(minutes=30) for a, b in pairwise(utc))
