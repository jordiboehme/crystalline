"""The beats of both loops and the start checks, against the fake Crystalline and a fake clock.

The beat follows `run.rs: watch_loop` at Crystalline v0.40.2 (an error is logged and the next
beat tries again) and design D2 (max_parallel across loops, one run per loop and domain).
"""

import asyncio
import json
from collections.abc import AsyncIterator, Awaitable, Callable
from datetime import UTC, datetime, timedelta
from typing import Any

import httpx2
import pytest
import pytest_asyncio
from pydantic_ai.messages import ModelMessage, ModelResponse, TextPart
from pydantic_ai.models import Model
from pydantic_ai.models.function import AgentInfo, FunctionModel

from reverie import agent, beats, contract, log
from reverie import ctl as ctl_module
from reverie import run as run_module
from reverie.beats import Runner, check_version, due_domains, start_checks
from reverie.config import LoopSettings, Settings, StartupError
from reverie.contract import Loop
from reverie.ctl import CtlClient, CtlUnreachable, PromptSetup
from reverie.log import Secret
from reverie.run import RunResult
from reverie.schedule import parse
from tests.fakes.crystalline import FakeCrystalline
from tests.test_failure import listening, silent
from tests.test_run import SUMMARY, loop_settings, settings_for

TOKEN = "agent-token"
# The version the start checks passed, as `cli` hands it to the Runner.
CHECKED = "0.40.2"
Json = dict[str, Any]


class FakeClock:
    """A clock the test moves: `sleep` waits until `advance` passes its deadline."""

    def __init__(self, start: datetime) -> None:
        self._now = start
        self._waiters: list[tuple[datetime, asyncio.Future[None]]] = []
        self.sleeps: list[float] = []

    def now(self) -> datetime:
        return self._now

    async def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        future = asyncio.get_running_loop().create_future()
        self._waiters.append((self._now + timedelta(seconds=seconds), future))
        await future

    def advance(self, seconds: float) -> None:
        self._now += timedelta(seconds=seconds)
        keep: list[tuple[datetime, asyncio.Future[None]]] = []
        for deadline, future in self._waiters:
            if deadline <= self._now:
                if not future.done():
                    future.set_result(None)
            else:
                keep.append((deadline, future))
        self._waiters = keep


async def settle() -> None:
    """Let the tasks and the fake's HTTP round trips run a little.

    Only for a check that nothing more happened, after `until` saw what did: on a slow
    machine such a check can pass too early, never fail.
    """
    for _ in range(20):
        await asyncio.sleep(0.01)


async def until(condition: Callable[[], bool], timeout: float = 5) -> None:
    """Wait until `condition` holds; fail after `timeout` seconds of wall time."""
    async with asyncio.timeout(timeout):
        while not condition():
            await asyncio.sleep(0.005)


def beats_done(fake: FakeCrystalline, clock: FakeClock, loop: Loop, n: int) -> bool:
    """`n` beats of `loop` asked the status and the loop sleeps again on the fake clock."""
    return statuses(fake, loop) == n and len(clock.sleeps) == n


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    log.register_secret(TOKEN)
    yield
    log.clear_secrets()


@pytest.fixture(autouse=True)
def _fast_renew(monkeypatch: pytest.MonkeyPatch):  # pyright: ignore[reportUnusedFunction]
    real = asyncio.sleep

    async def quick(_seconds: float) -> None:
        await real(0.05)

    monkeypatch.setattr(ctl_module, "_sleep", quick)


@pytest_asyncio.fixture(loop_scope="function")
async def fake() -> AsyncIterator[FakeCrystalline]:
    async with FakeCrystalline(token=TOKEN) as f:
        yield f


@pytest_asyncio.fixture(loop_scope="function")
async def http() -> AsyncIterator[httpx2.AsyncClient]:
    async with httpx2.AsyncClient() as client:
        yield client


def both_loops(
    url: str,
    *,
    reflect: str = "@due",
    evolve: str = "@due",
    max_parallel: int = 2,
    poll: int = 30,
    **overrides: Any,
) -> Settings:
    loops: dict[Loop, LoopSettings] = {}
    for loop, schedule in ((Loop.REFLECT, reflect), (Loop.EVOLVE, evolve)):
        parsed = parse(schedule)
        if parsed is None:
            continue
        loops[loop] = loop_settings(
            loop, schedule=schedule, parsed_schedule=parsed, **overrides
        )
    base = settings_for(url, Loop.REFLECT)
    return Settings(
        server_url=url,
        loops=loops,
        schedule_tz=base.schedule_tz,
        poll_interval_s=poll,
        max_parallel=max_parallel,
        label=base.label,
        aws_region=base.aws_region,
        bedrock_api_key=None,
        heartbeat_path=base.heartbeat_path,
        transcript=False,
    )


def summary_model() -> FunctionModel:
    async def answer(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        return ModelResponse(parts=[TextPart(SUMMARY)])

    return FunctionModel(answer)


def factory(model: Model) -> Callable[[LoopSettings], Model]:
    return lambda _s: model


def ctls(fake: FakeCrystalline, http: httpx2.AsyncClient) -> dict[Loop, CtlClient]:
    return {loop: CtlClient(fake.url, Secret(TOKEN), http) for loop in Loop}


def statuses(fake: FakeCrystalline, loop: Loop) -> int:
    return sum(
        1
        for c in fake.ctl_calls
        if c["cmd"] == "automation_status" and c["loop"] == loop.value
    )


def takes(fake: FakeCrystalline) -> list[str]:
    """The domains of the lease takes the fake was asked for, in order."""
    return [c["domain"] for c in fake.ctl_calls if c["cmd"] == "automation_lease_take"]


def events(out: str, name: str) -> list[Json]:
    lines = [json.loads(line) for line in out.splitlines() if line.startswith("{")]
    return [e for e in lines if e["event"] == name]


# --- due_domains -------------------------------------------------------------


def test_due_domains_filter() -> None:
    status: list[Json] = [
        {"domain": "a", "due": True, "running": None, "runs_on": None, "reason": None},
        {"domain": "b", "due": True, "running": {"runner": "x"}, "runs_on": None},
        {"domain": "c", "due": True, "running": None, "runs_on": "pi"},
        {"domain": "d", "due": True, "reason": "backing off after 1 failed run"},
        {"domain": "e", "due": False},
        {"domain": "f", "due": True},
        {"due": True},
    ]
    assert due_domains(status, frozenset()) == ["a", "f"]
    assert due_domains(status, frozenset({"f", "b"})) == ["f"]


# --- beats -------------------------------------------------------------------


async def test_runs_on_logged_once(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    fake.domain(Loop.REFLECT, "eng").runs_on = "pi"
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    assert await runner.beat(Loop.REFLECT) == []
    assert await runner.beat(Loop.REFLECT) == []
    assert len(events(capsys.readouterr().out, "domain_runs_elsewhere")) == 1


async def test_notes_logged_when_they_change(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """run.rs: run_due prints a domain's `notes` (a connected server that did not answer)."""
    state = fake.domain(Loop.REFLECT, "eng")
    state.notes = ["pi did not answer, so nothing is due from it"]
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    await runner.beat(Loop.REFLECT)
    await runner.beat(Loop.REFLECT)
    state.notes = []
    await runner.beat(Loop.REFLECT)
    state.notes = ["pi did not answer, so nothing is due from it"]
    await runner.beat(Loop.REFLECT)
    lines = events(capsys.readouterr().out, "domain_notes")
    assert len(lines) == 2
    assert lines[0]["loop"] == "reflect" and lines[0]["domain"] == "eng"
    assert lines[0]["notes"] == ["pi did not answer, so nothing is due from it"]


class ScriptedCtl:
    """Answers the due domains a test sets, or fails while they are None."""

    def __init__(self) -> None:
        self.due: list[str] | None = []

    async def status(self, _loop: Loop) -> list[Json]:
        if self.due is None:
            raise CtlUnreachable("the server could not be reached")
        return [{"domain": d, "due": True} for d in self.due]


class Beats:
    """Beats on a fake clock, and the `beat` lines each one wrote. No run ever starts."""

    def __init__(
        self,
        monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str],
        **settings: Any,
    ) -> None:
        async def no_run(*_a: Any, **_k: Any) -> RunResult:
            return RunResult.HELD

        monkeypatch.setattr(beats, "run_one", no_run)
        self._capsys = capsys
        self.ctl = {loop: ScriptedCtl() for loop in Loop}
        self.clock = FakeClock(datetime(2026, 12, 18, tzinfo=UTC))
        self.runner = Runner(
            both_loops("http://127.0.0.1:1", **settings),
            self.ctl,  # pyright: ignore[reportArgumentType]
            factory(summary_model()),
            self.clock,
        )

    async def lines(self, loop: Loop, after: float = 30) -> list[Json]:
        self.clock.advance(after)
        await self.runner._safe_beat(loop)  # pyright: ignore[reportPrivateUsage]
        await self.runner.wait_idle()
        return events(self._capsys.readouterr().out, "beat")


async def test_a_beat_says_what_it_found(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    going = Beats(monkeypatch, capsys, domains=frozenset({"a", "b"}))
    (line,) = await going.lines(Loop.REFLECT)
    assert line["message"] == "nothing is due for the reflect loop"
    assert (line["level"], line["loop"], line["due"]) == ("INFO", "reflect", [])
    # Only what this runner may work.
    going.ctl[Loop.REFLECT].due = ["a", "b", "other"]
    (line,) = await going.lines(Loop.REFLECT)
    assert line["message"] == "due for the reflect loop: a, b"
    assert line["due"] == ["a", "b"]


async def test_an_equal_result_is_told_once_an_hour(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    going = Beats(monkeypatch, capsys)
    told = [len(await going.lines(Loop.REFLECT)) for _ in range(10)]
    assert told == [1] + [0] * 9
    # An hour after the line, not after the last beat; then the hour begins again.
    assert await going.lines(Loop.REFLECT, 3600 - 9 * 30 - 1) == []
    assert len(await going.lines(Loop.REFLECT, 1)) == 1
    assert await going.lines(Loop.REFLECT, 3599) == []
    assert len(await going.lines(Loop.REFLECT, 1)) == 1


async def test_every_change_of_the_result_is_told(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    going = Beats(monkeypatch, capsys)
    told: list[list[str]] = []
    for due in (["a"], [], ["a"], ["a"], ["a", "b"], ["b"], []):
        going.ctl[Loop.REFLECT].due = due
        told += [line["due"] for line in await going.lines(Loop.REFLECT)]
    assert told == [["a"], [], ["a"], ["a", "b"], ["b"], []]


async def test_each_loop_tells_its_own_result(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    going = Beats(monkeypatch, capsys)
    for loop in Loop:
        (line,) = await going.lines(loop)
        assert line["loop"] == loop.value
    going.ctl[Loop.EVOLVE].due = ["a"]
    assert await going.lines(Loop.REFLECT) == []
    assert len(await going.lines(Loop.EVOLVE)) == 1


async def test_the_first_good_beat_after_a_failed_one_is_told(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    going = Beats(monkeypatch, capsys)
    assert len(await going.lines(Loop.REFLECT)) == 1
    assert len(await going.lines(Loop.EVOLVE)) == 1
    going.ctl[Loop.REFLECT].due = None
    assert await going.lines(Loop.REFLECT) == []
    going.ctl[Loop.REFLECT].due = []
    assert len(await going.lines(Loop.REFLECT)) == 1
    assert await going.lines(Loop.REFLECT) == []
    # The other loop did not fail.
    assert await going.lines(Loop.EVOLVE) == []


async def test_a_cron_loop_always_tells_its_result(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    going = Beats(monkeypatch, capsys, evolve="*/5 * * * *")
    assert [len(await going.lines(Loop.EVOLVE, 300)) for _ in range(3)] == [1, 1, 1]


async def test_the_result_is_told_before_its_runs_start(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    fake.domain(Loop.REFLECT, "eng").due = True
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version=CHECKED,
    )
    assert await runner.beat(Loop.REFLECT) == ["eng"]
    await runner.wait_idle()
    names = [json.loads(x)["event"] for x in capsys.readouterr().out.splitlines()]
    assert names[0] == "beat" and "run_start" in names


async def test_max_parallel_across_loops(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    for name in ("a", "b", "c"):
        fake.domain(Loop.REFLECT, name).due = True
    fake.domain(Loop.EVOLVE, "d").due = True
    alive = 0
    most = 0

    async def answer(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        nonlocal alive, most
        alive += 1
        most = max(most, alive)
        await asyncio.sleep(0.1)
        alive -= 1
        return ModelResponse(parts=[TextPart(SUMMARY)])

    runner = Runner(
        both_loops(fake.url, max_parallel=2),
        ctls(fake, http),
        factory(FunctionModel(answer)),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version=CHECKED,
    )
    reflect, evolve = await asyncio.gather(
        runner.beat(Loop.REFLECT), runner.beat(Loop.EVOLVE)
    )
    assert sorted(reflect) == ["a", "b", "c"] and evolve == ["d"]
    await runner.wait_idle()
    # Two at once, never more: the slots were used, and shared by both loops.
    assert most == 2
    assert sorted(r["domain"] for r in fake.records) == ["a", "b", "c", "d"]


class GatedCtl(CtlClient):
    """Holds every prompt until the gate opens: the run is in flight, no lease taken yet."""

    gate: asyncio.Event

    async def prompt(self, loop: Loop, domain: str, max_items: int) -> PromptSetup:
        await self.gate.wait()
        return await super().prompt(loop, domain, max_items)


async def test_one_run_per_loop_and_domain(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "eng").due = True
    fake.domain(Loop.EVOLVE, "eng").due = True
    gated = GatedCtl(fake.url, Secret(TOKEN), http)
    gated.gate = asyncio.Event()
    runner = Runner(
        both_loops(fake.url),
        {Loop.REFLECT: gated, Loop.EVOLVE: CtlClient(fake.url, Secret(TOKEN), http)},
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version=CHECKED,
    )
    assert await runner.beat(Loop.REFLECT) == ["eng"]
    # The status still says due (no lease yet); the runner's own map holds it back.
    assert await runner.beat(Loop.REFLECT) == []
    assert await runner.beat(Loop.EVOLVE) == ["eng"]
    gated.gate.set()
    await runner.wait_idle()
    assert sorted(r["loop"] for r in fake.records) == ["evolve", "reflect"]


async def test_a_failing_run_does_not_stop_the_beat(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    fake.domain(Loop.REFLECT, "a").due = True
    fake.domain(Loop.REFLECT, "b").due = True
    real = fake._verb  # pyright: ignore[reportPrivateUsage]

    def verb(body: Json) -> Json:
        if body.get("cmd") == "automation_lease_take" and body.get("domain") == "a":
            from tests.fakes.crystalline import _Refused  # pyright: ignore[reportPrivateUsage]

            raise _Refused("the domain is not set up for this loop")
        return real(body)

    fake._verb = verb  # pyright: ignore[reportPrivateUsage]
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version=CHECKED,
    )
    assert sorted(await runner.beat(Loop.REFLECT)) == ["a", "b"]
    await runner.wait_idle()
    assert [r["domain"] for r in fake.records] == ["b"]
    failed = events(capsys.readouterr().out, "run_not_started")
    assert [e["domain"] for e in failed] == ["a"]
    assert "not set up" in failed[0]["error"]
    # The next beat still works and starts `a` again.
    assert await runner.beat(Loop.REFLECT) == ["a"]
    await runner.wait_idle()


async def test_unbindable_domain_is_not_started_again(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    fake.domain(Loop.REFLECT, "ëng").due = True
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    assert await runner.beat(Loop.REFLECT) == ["ëng"]
    await runner.wait_idle()
    assert await runner.beat(Loop.REFLECT) == []
    await runner.wait_idle()
    assert len(events(capsys.readouterr().out, "domain_unbindable")) == 1
    assert fake.records == []


async def test_a_newer_server_makes_an_unbindable_domain_startable(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "ëng").due = True
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    assert await runner.beat(Loop.REFLECT) == ["ëng"]
    await runner.wait_idle()
    fake.version = "0.40.3"
    # Another domain's run sees the new version.
    fake.domain(Loop.REFLECT, "eng").due = True
    assert await runner.beat(Loop.REFLECT) == ["eng"]
    await runner.wait_idle()
    assert "ëng" in await runner.beat(Loop.REFLECT)
    await runner.wait_idle()
    assert "ëng" in [r["domain"] for r in fake.records]


async def test_due_poll_and_next_stale(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "eng").next_stale_in_secs = 5
    clock = FakeClock(datetime(2026, 12, 18, 10, 0, tzinfo=UTC))
    runner = Runner(
        both_loops(fake.url, evolve="", poll=30),
        ctls(fake, http),
        factory(summary_model()),
        clock,
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await until(lambda: beats_done(fake, clock, Loop.REFLECT, 1))
    clock.advance(4)
    await settle()
    assert statuses(fake, Loop.REFLECT) == 1
    clock.advance(1)
    await until(lambda: beats_done(fake, clock, Loop.REFLECT, 2))
    # Without a page falling due, the poll interval.
    fake.domain(Loop.REFLECT, "eng").next_stale_in_secs = None
    clock.advance(5)
    await until(lambda: beats_done(fake, clock, Loop.REFLECT, 3))
    clock.advance(29)
    await settle()
    assert statuses(fake, Loop.REFLECT) == 3
    clock.advance(1)
    await until(lambda: beats_done(fake, clock, Loop.REFLECT, 4))
    stopping.set()
    await asyncio.wait_for(task, 5)


async def test_next_stale_of_zero_waits_at_least_a_second(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "eng").next_stale_in_secs = 0
    clock = FakeClock(datetime(2026, 12, 18, 10, 0, tzinfo=UTC))
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        clock,
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await until(lambda: beats_done(fake, clock, Loop.REFLECT, 1))
    assert clock.sleeps == [1]
    stopping.set()
    await asyncio.wait_for(task, 5)


async def test_cron_beat_only_on_tick(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    clock = FakeClock(datetime(2026, 12, 18, 2, 0, tzinfo=UTC))
    runner = Runner(
        both_loops(fake.url, reflect="", evolve="0 3 * * *"),
        ctls(fake, http),
        factory(summary_model()),
        clock,
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await until(lambda: len(clock.sleeps) == 1)
    ticks = events(capsys.readouterr().out, "next_tick")
    assert [t["at"] for t in ticks] == ["2026-12-18T03:00:00+00:00"]
    assert statuses(fake, Loop.EVOLVE) == 0
    clock.advance(3599)
    await settle()
    assert statuses(fake, Loop.EVOLVE) == 0
    clock.advance(1)
    # The tick's beat, then the sleep until the next tick.
    await until(lambda: statuses(fake, Loop.EVOLVE) == 1 and len(clock.sleeps) == 2)
    clock.advance(3600)
    await settle()
    assert statuses(fake, Loop.EVOLVE) == 1
    assert statuses(fake, Loop.REFLECT) == 0
    stopping.set()
    await asyncio.wait_for(task, 5)


async def test_stop_waits_for_runs_and_starts_none(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "eng").due = True
    started = asyncio.Event()

    async def answer(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        started.set()
        await asyncio.Event().wait()
        raise AssertionError("unreachable")

    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(FunctionModel(answer)),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await asyncio.wait_for(started.wait(), 5)
    stopping.set()
    await asyncio.wait_for(task, 10)
    (record,) = fake.records
    assert record["report"]["outcome"] == "failed"
    assert record["report"]["failure_kind"] == "transient"
    assert fake.leases == {}
    assert await runner.beat(Loop.REFLECT) == []


# --- start checks ------------------------------------------------------------


@pytest.mark.parametrize("version", ["0.40.2", "0.40.2-with-model", "0.41.0", "1.0.0"])
async def test_start_accepts_build_suffix(
    version: str, http: httpx2.AsyncClient
) -> None:
    async with FakeCrystalline(token=TOKEN, version=version) as fake:
        fake.domain(Loop.REFLECT, "eng")
        await start_checks(both_loops(fake.url, evolve=""), ctls(fake, http))
        assert [c["cmd"] for c in fake.ctl_calls] == [
            "automation_status",
            "automation_prompt",
        ]


async def test_start_refuses_old_server(http: httpx2.AsyncClient) -> None:
    async with FakeCrystalline(token=TOKEN, version="0.40.1") as fake:
        fake.domain(Loop.REFLECT, "eng")
        with pytest.raises(StartupError) as e:
            await start_checks(both_loops(fake.url, evolve=""), ctls(fake, http))
        assert "0.40.1" in str(e.value) and "0.40.2" in str(e.value)


def test_check_version_compares_numbers() -> None:
    check_version("0.40.10")
    for bad in ("0.39.99", "0.4.20", "garbage", ""):
        with pytest.raises(StartupError):
            check_version(bad)


async def test_start_refuses_without_skills_tool(http: httpx2.AsyncClient) -> None:
    async with FakeCrystalline(token=TOKEN, serve_skills=False) as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        with pytest.raises(StartupError, match="skills"):
            await start_checks(both_loops(fake.url, evolve=""), ctls(fake, http))
        assert [c["cmd"] for c in fake.ctl_calls] == [
            "automation_status",
            "automation_prompt",
        ]


async def test_start_without_domains_skips_the_version_check(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    await start_checks(both_loops(fake.url), ctls(fake, http))
    assert [c["cmd"] for c in fake.ctl_calls] == [
        "automation_status",
        "automation_status",
    ]
    assert len(events(capsys.readouterr().out, "version_not_checked")) == 1


async def test_start_refused_status_names_the_loop(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    real = fake._verb  # pyright: ignore[reportPrivateUsage]

    def verb(body: Json) -> Json:
        if body.get("cmd") == "automation_status" and body.get("loop") == "evolve":
            from tests.fakes.crystalline import _Refused  # pyright: ignore[reportPrivateUsage]

            raise _Refused("this agent does not run the evolve loop")
        return real(body)

    fake._verb = verb  # pyright: ignore[reportPrivateUsage]
    with pytest.raises(StartupError) as e:
        await start_checks(both_loops(fake.url), ctls(fake, http))
    assert "evolve" in str(e.value) and "does not run" in str(e.value)
    assert TOKEN not in str(e.value)


async def test_start_refusal_of_an_answer_that_arrived_does_not_say_unreachable(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    """A 401 did arrive: the refusal says the answer was of no use, and why."""
    fake.domain(Loop.REFLECT, "eng")
    wrong = {loop: CtlClient(fake.url, Secret("not-the-token"), http) for loop in Loop}
    with pytest.raises(StartupError) as e:
        await start_checks(both_loops(fake.url, evolve=""), wrong)
    assert str(e.value) == (
        f"the server at {fake.url} gave no usable answer: the server did not accept "
        "the token"
    )


async def wait_after_one_beat(
    fake: FakeCrystalline, http: httpx2.AsyncClient, poll: int = 30
) -> float:
    """The `@due` loop's first wait after one beat, read from the fake clock."""
    clock = FakeClock(datetime(2026, 12, 18, 10, 0, tzinfo=UTC))
    runner = Runner(
        both_loops(fake.url, evolve="", poll=poll),
        ctls(fake, http),
        factory(summary_model()),
        clock,
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await until(lambda: beats_done(fake, clock, Loop.REFLECT, 1))
    stopping.set()
    await asyncio.wait_for(task, 5)
    assert statuses(fake, Loop.REFLECT) == 1
    return clock.sleeps[0]


async def test_next_stale_of_a_held_domain_waits_for_the_poll(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    held = fake.domain(Loop.REFLECT, "eng")
    held.next_stale_in_secs = 2
    held.reason = "held after two failed runs on the same items"
    assert await wait_after_one_beat(fake, http) == 30


async def test_next_stale_of_an_unbindable_domain_waits_for_the_poll(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "ëng").next_stale_in_secs = 2
    clock = FakeClock(datetime(2026, 12, 18, 10, 0, tzinfo=UTC))
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        clock,
    )
    fake.domain(Loop.REFLECT, "ëng").due = True
    assert await runner.beat(Loop.REFLECT) == ["ëng"]
    await runner.wait_idle()
    # Known unbindable now: its page no longer brings the next check forward.
    assert await runner.beat(Loop.REFLECT) == []
    assert runner._due_wait(Loop.REFLECT) == 30  # pyright: ignore[reportPrivateUsage]


async def test_a_failed_status_forgets_the_next_stale_page(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "eng").next_stale_in_secs = 2
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    await runner.beat(Loop.REFLECT)
    assert runner._due_wait(Loop.REFLECT) == 2  # pyright: ignore[reportPrivateUsage]
    real = fake._verb  # pyright: ignore[reportPrivateUsage]

    def verb(body: Json) -> Json:
        if body.get("cmd") == "automation_status":
            from tests.fakes.crystalline import _Refused  # pyright: ignore[reportPrivateUsage]

            raise _Refused("not now")
        return real(body)

    fake._verb = verb  # pyright: ignore[reportPrivateUsage]
    assert await runner.beat(Loop.REFLECT) == []
    assert runner._due_wait(Loop.REFLECT) == 30  # pyright: ignore[reportPrivateUsage]


def test_note_ignores_next_stale_of_a_domain_that_cannot_start() -> None:
    """Hand-built: Crystalline sends null for a loop run elsewhere, but a status that says
    both is still not a reason to check sooner (beats.py `_note`)."""
    settings = both_loops("http://127.0.0.1:1", evolve="")
    runner = Runner(settings, {}, factory(summary_model()))
    runner._note(  # pyright: ignore[reportPrivateUsage]
        Loop.REFLECT,
        [
            {"domain": "ops", "runs_on": "pi", "next_stale_in_secs": 3},
            {"domain": "eng", "running": {"runner": "x"}, "next_stale_in_secs": 4},
            {"domain": "doc", "next_stale_in_secs": 12},
        ],
        frozenset(),
    )
    assert runner._due_wait(Loop.REFLECT) == 12  # pyright: ignore[reportPrivateUsage]


async def test_start_check_keeps_to_the_allowlist(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    fake.domain(Loop.REFLECT, "y")
    settings = both_loops(fake.url, evolve="", domains=frozenset({"x"}))
    assert await start_checks(settings, ctls(fake, http)) is None
    assert [c["cmd"] for c in fake.ctl_calls] == ["automation_status"]
    assert len(events(capsys.readouterr().out, "version_not_checked")) == 1


async def test_start_check_returns_the_version(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    fake.domain(Loop.REFLECT, "eng")
    fake.version = "0.40.3-x"
    settings = both_loops(fake.url, evolve="")
    assert await start_checks(settings, ctls(fake, http)) == "0.40.3-x"
    # The model has a check of its own, so the line claims the server only.
    (line,) = events(capsys.readouterr().out, "start_checks_passed")
    assert line["message"] == "the server checks passed"


async def test_a_beat_error_without_text_names_its_type(
    capsys: pytest.CaptureFixture[str],
) -> None:
    runner = Runner(
        both_loops("http://127.0.0.1:1", evolve=""), {}, factory(summary_model())
    )

    async def broken(_loop: Loop) -> list[str]:
        raise RuntimeError

    runner.beat = broken  # pyright: ignore[reportAttributeAccessIssue]
    await runner._safe_beat(Loop.REFLECT)  # pyright: ignore[reportPrivateUsage]
    (line,) = events(capsys.readouterr().out, "beat_failed")
    assert line["error"] == "RuntimeError"


@pytest.mark.parametrize(
    ("status", "level"), [(401, "ERROR"), (403, "ERROR"), (404, "ERROR"), (502, "WARN")]
)
async def test_a_refused_token_is_an_error_and_an_outage_a_warning(
    status: int, level: str, capsys: pytest.CaptureFixture[str]
) -> None:
    transport = httpx2.MockTransport(lambda _r: httpx2.Response(status))
    async with httpx2.AsyncClient(transport=transport) as http:
        settings = both_loops("http://crystalline.example", evolve="")
        client = CtlClient(settings.server_url, Secret(TOKEN), http)
        runner = Runner(settings, {Loop.REFLECT: client}, factory(summary_model()))
        assert await runner.beat(Loop.REFLECT) == []
    (line,) = events(capsys.readouterr().out, "beat_failed")
    assert (line["level"], line["http_status"]) == (level, status)
    assert "status" not in line


async def test_a_status_that_never_answers_ends_the_beat_in_its_limit(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A server that takes the connection and never answers holds a beat only so long."""
    monkeypatch.setattr(beats, "BEAT_STATUS_LIMIT_S", 0.1)

    class Ctl:
        async def status(self, _loop: Loop) -> list[Json]:
            await asyncio.Event().wait()
            raise AssertionError("unreachable")

    runner = Runner(
        both_loops("http://127.0.0.1:1", evolve=""),
        {Loop.REFLECT: Ctl()},  # pyright: ignore[reportArgumentType]
        factory(summary_model()),
    )
    assert await asyncio.wait_for(runner.beat(Loop.REFLECT), 5) == []
    (line,) = events(capsys.readouterr().out, "beat_failed")
    assert line["loop"] == "reflect"
    assert line["error"] == "the status did not answer within 0.1 s"


def test_the_limits_fit_into_each_other() -> None:
    assert beats.STATUS_SLOW_S < beats.BEAT_STATUS_LIMIT_S < contract.VERB_LIMIT_S
    assert (beats.STATUS_SLOW_S, beats.BEAT_STATUS_LIMIT_S) == (30, 240)
    # The check of the tools never cuts the handshake off before its own limit.
    assert agent.MCP_INIT_LIMIT_S < beats.START_TOOLS_LIMIT_S == 90


class SlowCtl:
    """A status that answers after `wait` seconds, or never."""

    def __init__(self, wait: float | None, status: list[Json] | None = None) -> None:
        self.wait = wait
        self.answer = status or []
        self.asked = asyncio.Event()

    async def status(self, _loop: Loop) -> list[Json]:
        self.asked.set()
        if self.wait is None:
            await asyncio.Event().wait()
        else:
            await asyncio.sleep(self.wait)
        return self.answer


def slow_runner(ctl: SlowCtl) -> Runner:
    return Runner(
        both_loops("http://127.0.0.1:1", evolve=""),
        {Loop.REFLECT: ctl},  # pyright: ignore[reportArgumentType]
        factory(summary_model()),
    )


async def test_a_slow_status_is_told_once_and_waited_for(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(beats, "STATUS_SLOW_S", 0.02)
    # `runs_on` is logged from the answer: the late answer was read.
    ctl = SlowCtl(0.15, [{"domain": "eng", "due": False, "runs_on": "pi"}])
    runner = slow_runner(ctl)
    await runner.beat(Loop.REFLECT)
    out = capsys.readouterr().out
    (line,) = events(out, "status_slow")
    assert line["loop"] == "reflect" and line["seconds"] == 0.02
    assert len(events(out, "domain_runs_elsewhere")) == 1
    assert events(out, "beat_failed") == []
    await runner.beat(Loop.REFLECT)
    assert len(events(capsys.readouterr().out, "status_slow")) == 1


async def test_a_quick_status_is_not_called_slow(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(beats, "STATUS_SLOW_S", 0.05)
    await slow_runner(SlowCtl(0)).beat(Loop.REFLECT)
    await asyncio.sleep(0.1)
    assert events(capsys.readouterr().out, "status_slow") == []


async def test_a_stop_ends_a_slow_status_at_once(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(beats, "STATUS_SLOW_S", 0.02)
    ctl = SlowCtl(None)
    stopping = asyncio.Event()
    going = asyncio.create_task(slow_runner(ctl).run_forever(stopping))
    await ctl.asked.wait()
    await asyncio.sleep(0.05)
    stopping.set()
    await asyncio.wait_for(going, 1)
    out = capsys.readouterr().out
    assert len(events(out, "status_slow")) == 1
    assert events(out, "loop_died") == [] and events(out, "beat_failed") == []


async def test_a_slow_status_of_one_loop_does_not_hold_the_other(
    fake: FakeCrystalline, http: httpx2.AsyncClient
) -> None:
    fake.domain(Loop.REFLECT, "eng").due = True
    slow = SlowCtl(None)
    runner = Runner(
        both_loops(fake.url),
        {
            Loop.EVOLVE: slow,  # pyright: ignore[reportArgumentType]
            Loop.REFLECT: CtlClient(fake.url, Secret(TOKEN), http),
        },
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version=CHECKED,
    )
    stopping = asyncio.Event()
    going = asyncio.create_task(runner.run_forever(stopping))
    await asyncio.wait_for(slow.asked.wait(), 5)
    await until(lambda: len(fake.records) == 1)
    stopping.set()
    await asyncio.wait_for(going, 5)


async def test_a_start_status_is_told_when_slow_and_refused_at_its_limit(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(beats, "STATUS_SLOW_S", 0.02)
    # Only the verb's own limit (300 s) ends the status at the start, not the beat's.
    monkeypatch.setattr(beats, "BEAT_STATUS_LIMIT_S", 0.01)
    monkeypatch.setattr(ctl_module, "VERB_LIMIT_S", 0.2)
    async with listening(silent) as at, httpx2.AsyncClient(timeout=5) as http:
        settings = both_loops(f"http://{at}", evolve="")
        ctls = {Loop.REFLECT: CtlClient(f"http://{at}", Secret(TOKEN), http)}
        with pytest.raises(StartupError, match=r"did not answer within 0\.2 s") as e:
            await start_checks(settings, ctls)
    assert e.value.fields["cause"] == "timeout"
    assert len(events(capsys.readouterr().out, "status_slow")) == 1


async def test_a_start_status_over_the_beats_limit_is_waited_for(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(beats, "BEAT_STATUS_LIMIT_S", 0.01)
    settings = both_loops("http://127.0.0.1:1", evolve="")
    slow = SlowCtl(0.1, [])
    with pytest.raises(
        StartupError, match="MCP endpoint"
    ):  # the check after the status
        await start_checks(settings, {Loop.REFLECT: slow})  # pyright: ignore[reportArgumentType]


def test_the_whole_stop_fits_in_d11() -> None:
    # D11: every run recorded and released within 25 s of SIGTERM, under the 30 s grace.
    # From the parts: a run's own stop path (the agent's grace, then the stopped record)
    # fits in the drain's budget, and the release of a run cancelled after it fits too.
    assert (
        contract.STOP_GRACE_S + contract.STOPPED_RECORD_BUDGET_S <= beats.STOP_BUDGET_S
    )
    assert beats.STOP_BUDGET_S + run_module.STOPPED_RELEASE_S <= 25


async def test_a_run_that_ignores_the_stop_is_cut_off_in_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(beats, "STOP_BUDGET_S", 0.2)
    monkeypatch.setattr(beats, "STOPPED_RELEASE_S", 0.2)
    started = asyncio.Event()

    async def stubborn(*_a: Any, **_k: Any) -> RunResult:
        started.set()
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            pass  # a run that does not end when cancelled either
        await asyncio.sleep(0.5)
        return RunResult.RECORDED_FAILED

    monkeypatch.setattr(beats, "run_one", stubborn)

    class Ctl:
        async def status(self, _loop: Loop) -> list[Json]:
            return [{"domain": "eng", "due": True}]

    settings = both_loops("http://127.0.0.1:1", evolve="")
    runner = Runner(
        settings,
        {Loop.REFLECT: Ctl()},  # pyright: ignore[reportArgumentType]
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await asyncio.wait_for(started.wait(), 5)
    t0 = asyncio.get_running_loop().time()
    stopping.set()
    await asyncio.wait_for(task, 5)
    assert asyncio.get_running_loop().time() - t0 < 1.0
    await asyncio.sleep(0.6)  # let the stubborn run end before the loop closes


async def test_a_dead_loop_stops_the_runner(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def broken(_self: Runner, _loop: Loop) -> float:
        raise RuntimeError("no wait")

    monkeypatch.setattr(Runner, "_due_wait", broken)
    runner = Runner(
        both_loops(fake.url, evolve=""),
        ctls(fake, http),
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
    )
    stopping = asyncio.Event()
    await asyncio.wait_for(runner.run_forever(stopping), 5)
    assert stopping.is_set()
    assert runner.died is not None and "no wait" in runner.died
    (line,) = events(capsys.readouterr().out, "loop_died")
    assert line["loop"] == "reflect" and "RuntimeError: no wait" in line["error"]


async def run_with_version_change(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    new: str,
    after_start: Callable[[], None] | None = None,
    model: Model | None = None,
) -> tuple[Runner, asyncio.Event, asyncio.Task[None], FakeClock]:
    """Start checked at 0.40.2; the server then answers prompts with `new`."""
    fake.domain(Loop.REFLECT, "a").due = True
    settings = both_loops(fake.url, evolve="")
    version = await start_checks(settings, ctls(fake, http))
    assert version == "0.40.2"
    if after_start is not None:
        after_start()
    fake.version = new
    clock = FakeClock(datetime(2026, 12, 18, tzinfo=UTC))
    runner = Runner(
        settings,
        ctls(fake, http),
        factory(model if model is not None else summary_model()),
        clock,
        version=version,
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    return runner, stopping, task, clock


async def test_an_older_server_seen_mid_run_stops_the_runner(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    runner, stopping, task, clock = await run_with_version_change(fake, http, "0.40.1")
    await asyncio.wait_for(task, 10)
    assert stopping.is_set()
    assert runner.refused is not None and "0.40.1" in runner.refused
    # The run that saw the change waited for the re-check and took no lease (D8).
    takes = [c for c in fake.ctl_calls if c["cmd"] == "automation_lease_take"]
    assert takes == [] and fake.records == []
    out = capsys.readouterr().out
    assert len(events(out, "start_refused")) == 1
    assert [e["domain"] for e in events(out, "run_held")] == ["a"]
    # No run was started after the change was seen.
    fake.domain(Loop.REFLECT, "b").due = True
    clock.advance(60)
    assert await runner.beat(Loop.REFLECT) == []


async def test_a_newer_server_seen_mid_run_passes_the_recheck(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    runner, stopping, task, _clock = await run_with_version_change(fake, http, "0.41.0")
    await until(lambda: bool(fake.records) and not runner.rechecking)
    assert not stopping.is_set() and runner.refused is None
    out = capsys.readouterr().out
    (changed,) = events(out, "server_version_changed")
    assert changed["was"] == "0.40.2" and changed["now"] == "0.41.0"
    assert events(out, "server_version")[-1]["version"] == "0.41.0"
    # The skills check ran again: a second MCP session with no run headers.
    lists = [r for r in fake.mcp_requests if r[1] == "tools/list"]
    assert len(lists) >= 3  # start, the run's own session, the re-check
    stopping.set()
    await asyncio.wait_for(task, 10)


async def test_no_run_starts_while_the_version_is_rechecked(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
) -> None:
    gate = asyncio.Event()
    real = beats.check_tools

    async def slow(settings: Settings) -> None:
        await gate.wait()
        await real(settings)

    runner, stopping, task, _clock = await run_with_version_change(
        fake,
        http,
        "0.41.0",
        after_start=lambda: monkeypatch.setattr(beats, "check_tools", slow),
    )
    await until(lambda: runner.rechecking)
    fake.domain(Loop.REFLECT, "b").due = True
    assert await runner.beat(Loop.REFLECT) == []
    # The run that saw the change waits for the re-check too (D8).
    await settle()
    assert takes(fake) == []
    gate.set()
    await until(lambda: not runner.rechecking and bool(takes(fake)))
    assert takes(fake) == ["a"]
    assert await runner.beat(Loop.REFLECT) == ["b"]
    stopping.set()
    await asyncio.wait_for(task, 10)


async def test_runs_whose_prompt_answers_after_the_change_take_no_lease(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """A refused re-check holds every run of the beat, the one that saw the change too."""
    fake.domain(Loop.REFLECT, "b").due = True
    _runner, _stopping, task, _clock = await run_with_version_change(
        fake, http, "0.40.1"
    )
    await asyncio.wait_for(task, 10)
    takes = [c for c in fake.ctl_calls if c["cmd"] == "automation_lease_take"]
    assert takes == [] and fake.records == []
    out = capsys.readouterr().out
    assert sorted(e["domain"] for e in events(out, "run_held")) == ["a", "b"]
    assert events(out, "run_error") == [] and events(out, "run_not_started") == []


async def test_a_version_seen_while_stopping_is_not_checked(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """D11: a prompt that answers with an older version as SIGTERM comes keeps exit 0."""
    started = asyncio.Event()
    let_go: list[bool] = []

    async def run_answered_at_the_stop(
        *_a: Any, on_version: Callable[[str], Awaitable[bool]], **_k: Any
    ) -> RunResult:
        stopping = _a[5]
        started.set()
        await stopping.wait()
        let_go.append(await on_version("0.40.1"))
        return RunResult.BUSY

    class Ctl:
        async def status(self, _loop: Loop) -> list[Json]:
            return [{"domain": "eng", "due": True}]

    monkeypatch.setattr(beats, "run_one", run_answered_at_the_stop)
    runner = Runner(
        both_loops("http://127.0.0.1:1", evolve=""),
        {Loop.REFLECT: Ctl()},  # pyright: ignore[reportArgumentType]
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version="0.40.2",
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await asyncio.wait_for(started.wait(), 5)
    stopping.set()
    await asyncio.wait_for(task, 10)
    assert let_go == [False]
    assert runner.refused is None
    out = capsys.readouterr().out
    assert (
        events(out, "start_refused") == []
        and events(out, "server_version_changed") == []
    )


async def test_a_stop_during_a_recheck_is_a_plain_stop(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """D11: SIGTERM exits 0 even when a pending re-check would refuse during the drain."""
    started = asyncio.Event()
    let_go: list[bool] = []

    async def run_seeing_a_new_version(
        *_a: Any, on_version: Callable[[str], Awaitable[bool]], **_k: Any
    ) -> RunResult:
        stopping = _a[5]
        checking = asyncio.create_task(on_version("0.41.0"))
        started.set()
        await stopping.wait()
        # The re-check is cancelled at the stop: the run is not let go on.
        let_go.append(await checking)
        await asyncio.sleep(0.6)  # recording after the stop outlasts the re-check
        return RunResult.RECORDED_FAILED

    async def refuses_later(_settings: Settings) -> None:
        await asyncio.sleep(0.3)
        raise StartupError("no skills tool")

    class Ctl:
        async def status(self, _loop: Loop) -> list[Json]:
            return [{"domain": "eng", "due": True}]

    monkeypatch.setattr(beats, "run_one", run_seeing_a_new_version)
    monkeypatch.setattr(beats, "check_tools", refuses_later)
    runner = Runner(
        both_loops("http://127.0.0.1:1", evolve=""),
        {Loop.REFLECT: Ctl()},  # pyright: ignore[reportArgumentType]
        factory(summary_model()),
        FakeClock(datetime(2026, 12, 18, tzinfo=UTC)),
        version="0.40.2",
    )
    stopping = asyncio.Event()
    task = asyncio.create_task(runner.run_forever(stopping))
    await asyncio.wait_for(started.wait(), 5)
    assert runner.rechecking
    stopping.set()
    await asyncio.wait_for(task, 10)
    assert runner.refused is None
    assert let_go == [False]
