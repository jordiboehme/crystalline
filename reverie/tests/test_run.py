"""One run from prompt to record, against the fake Crystalline and a scripted model.

The cases follow `run.rs: run_one` at Crystalline v0.40.2, for both loops where the loop matters.
"""

import asyncio
import json
import re
from collections.abc import AsyncIterator, Callable, Sequence
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from zoneinfo import ZoneInfo

import httpx2
import pytest
import pytest_asyncio
from pydantic_ai.messages import ModelMessage, ModelResponse, TextPart, ToolCallPart
from pydantic_ai.models import Model
from pydantic_ai.models.function import AgentInfo, FunctionModel
from pydantic_ai.usage import RequestUsage

from reverie import ctl as ctl_module
from reverie import log
from reverie.config import LoopSettings, Settings
from reverie.contract import (
    NO_SUMMARY_AFTER_WRITES,
    RUN_NOT_SHARED,
    Loop,
    bindable,
)
from reverie.ctl import CtlClient, CtlRefused, Lease
from reverie.log import Secret
from reverie.run import (
    RunResult,
    _Tally,  # pyright: ignore[reportPrivateUsage]
    _tell_cut_short,  # pyright: ignore[reportPrivateUsage]
    run_one,
)
from reverie.schedule import parse
from tests.fakes.crystalline import FakeCrystalline

TOKEN = "agent-token"
SUMMARY = "Done: 1\nLeft for a person: 0\nErrors: 0\nSettled one item."

Json = dict[str, Any]
Step = Sequence[TextPart | ToolCallPart]


def loop_settings(loop: Loop, **overrides: Any) -> LoopSettings:
    schedule = parse("@due")
    assert schedule is not None
    values: Json = {
        "loop": loop,
        "schedule": "@due",
        "parsed_schedule": schedule,
        "token": Secret(TOKEN),
        "domains": frozenset[str](),
        "max_items": 20,
        "max_turns": 60,
        "max_cost_usd": None,
        "model_id": "eu.example.unknown-model-1",
        "price_in_per_mtok": None,
        "price_out_per_mtok": None,
        "share": True,
    }
    values.update(overrides)
    return LoopSettings(**values)


def settings_for(
    url: str, loop: Loop, *, transcript: bool = False, **overrides: Any
) -> Settings:
    return Settings(
        server_url=url,
        loops={loop: loop_settings(loop, **overrides)},
        schedule_tz=ZoneInfo("UTC"),
        poll_interval_s=30,
        max_parallel=2,
        label="reverie",
        aws_region="eu-central-1",
        bedrock_api_key=None,
        heartbeat_path=Path("/tmp/reverie-test-heartbeat"),
        transcript=transcript,
    )


class Script:
    """A model that answers each request with the next step; `None` blocks until cancelled."""

    def __init__(
        self,
        steps: Sequence[Step | None],
        on_block: Callable[[], None] | None = None,
        *,
        usage: RequestUsage | None = None,
    ) -> None:
        self.steps = list(steps)
        self.usage = usage
        self.calls = 0
        self.blocked = asyncio.Event()
        self.cancelled = asyncio.Event()
        self.on_block = on_block
        self.model = FunctionModel(self._answer)

    async def _answer(
        self, _messages: list[ModelMessage], _info: AgentInfo
    ) -> ModelResponse:
        self.calls += 1
        step = self.steps[min(self.calls, len(self.steps)) - 1]
        if step is None:
            self.blocked.set()
            if self.on_block is not None:
                self.on_block()
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                self.cancelled.set()
                raise
            raise AssertionError("unreachable")
        if self.usage is None:
            return ModelResponse(parts=list(step))
        return ModelResponse(parts=list(step), usage=self.usage)

    def factory(self) -> Callable[[LoopSettings], Model]:
        return lambda _s: self.model


def call(name: str, **args: str) -> ToolCallPart:
    return ToolCallPart(name, dict(args))


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    log.register_secret(TOKEN)
    yield
    log.clear_secrets()


@pytest.fixture(autouse=True)
def _fast_renew(monkeypatch: pytest.MonkeyPatch):  # pyright: ignore[reportUnusedFunction]
    """Renews and record waits come fast: the renew period is a test's own business."""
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


def due(fake: FakeCrystalline, loop: Loop = Loop.REFLECT, domain: str = "eng") -> None:
    fake.domain(loop, domain).due = True


async def go(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    script: Script,
    *,
    loop: Loop = Loop.REFLECT,
    domain: str = "eng",
    stopping: asyncio.Event | None = None,
    transcript: bool = False,
    **overrides: Any,
) -> RunResult:
    client = CtlClient(fake.url, Secret(TOKEN), http)
    return await run_one(
        loop,
        domain,
        client,
        settings_for(fake.url, loop, transcript=transcript, **overrides),
        script.factory(),
        stopping or asyncio.Event(),
    )


def cmds(fake: FakeCrystalline) -> list[str]:
    return [str(c["cmd"]) for c in fake.ctl_calls]


def record_bodies(fake: FakeCrystalline) -> list[Json]:
    return [c for c in fake.ctl_calls if c["cmd"] == "automation_run_record"]


def only_report(fake: FakeCrystalline) -> Json:
    assert len(fake.records) == 1, fake.records
    return fake.records[0]["report"]


def inject(fake: FakeCrystalline, cmd: str, refusal: str) -> None:
    """Make the fake refuse one verb with `refusal`, leaving every other answer as it is."""
    real = fake._verb  # pyright: ignore[reportPrivateUsage]

    def verb(body: Json) -> Json:
        if body.get("cmd") == cmd:
            from tests.fakes.crystalline import _Refused  # pyright: ignore[reportPrivateUsage]

            raise _Refused(refusal)
        return real(body)

    fake._verb = verb  # pyright: ignore[reportPrivateUsage]


# --- a run that ends by itself ---------------------------------------------


async def test_done_shares_and_records(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    assert cmds(fake)[:2] == ["automation_prompt", "automation_lease_take"]
    assert len(fake.shares) == 1
    report = only_report(fake)
    assert report["outcome"] == "done"
    assert report["done"] == 1
    assert "failure_kind" not in report
    assert report["summary"].startswith("Done: 1. Left for a person: 0. Errors: 0.")
    assert fake.shares[0]["summary"] == report["summary"]
    assert fake.leases == {}
    assert "automation_lease_release" not in cmds(fake)
    started = datetime.fromisoformat(report["started_at"])
    assert started.utcoffset() is not None
    assert started.utcoffset().total_seconds() == 0  # pyright: ignore[reportOptionalMemberAccess]


async def test_run_hands_back_the_prompts_version(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    """Design D8: only the prompt answer carries the server's version; the caller sees it
    before the lease, and the run goes on as before."""
    due(fake)
    fake.version = "0.41.0-custom"
    seen: list[tuple[str, list[str]]] = []
    script = Script([[TextPart(SUMMARY)]])
    client = CtlClient(fake.url, Secret(TOKEN), http)

    async def saw(version: str) -> bool:
        seen.append((version, cmds(fake)))
        return True

    result = await run_one(
        Loop.REFLECT,
        "eng",
        client,
        settings_for(fake.url, Loop.REFLECT),
        script.factory(),
        asyncio.Event(),
        on_version=saw,
    )
    assert result is RunResult.RECORDED_OK
    assert seen == [("0.41.0-custom", ["automation_prompt"])]


async def test_a_held_version_ends_the_run_before_the_lease(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    """`on_version` saying no: nothing is taken and nothing recorded."""
    due(fake)
    client = CtlClient(fake.url, Secret(TOKEN), http)

    async def held(_version: str) -> bool:
        return False

    result = await run_one(
        Loop.REFLECT,
        "eng",
        client,
        settings_for(fake.url, Loop.REFLECT),
        Script([[TextPart(SUMMARY)]]).factory(),
        asyncio.Event(),
        on_version=held,
    )
    assert result is RunResult.HELD
    assert cmds(fake) == ["automation_prompt"]
    assert fake.records == [] and fake.leases == {}


async def test_a_stop_while_the_version_is_checked_takes_no_lease(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    """A stop never waits for a re-check: the run ends with nothing taken."""
    due(fake)
    stopping = asyncio.Event()

    async def checking(_version: str) -> bool:
        stopping.set()
        await asyncio.Event().wait()
        raise AssertionError("unreachable")

    result = await run_one(
        Loop.REFLECT,
        "eng",
        CtlClient(fake.url, Secret(TOKEN), http),
        settings_for(fake.url, Loop.REFLECT),
        Script([[TextPart(SUMMARY)]]).factory(),
        stopping,
        on_version=checking,
    )
    assert result is RunResult.BUSY
    assert cmds(fake) == ["automation_prompt"]
    assert fake.records == [] and fake.leases == {}


async def test_evolve_done_shares_and_records(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake, Loop.EVOLVE)
    script = Script([[call("evolve_engrams", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script, loop=Loop.EVOLVE) is RunResult.RECORDED_OK
    assert all(c["loop"] == "evolve" for c in fake.ctl_calls)
    assert len(fake.shares) == 1
    assert only_report(fake)["outcome"] == "done"
    assert fake.leases == {}


async def test_stopped_at_cap(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    capped = "Done: 20\nLeft for a person: 3\nErrors: 0"
    script = Script([[call("reflect", domain="eng")], [TextPart(capped)]])
    assert await go(fake, http, script, max_items=20) is RunResult.RECORDED_OK
    report = only_report(fake)
    assert report["outcome"] == "stopped_at_cap"
    assert report["done"] == 20
    assert len(fake.shares) == 1


async def test_no_summary_after_write_is_deterministic(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    script = Script(
        [[call("write_engram", domain="eng", title="t")], [TextPart("All set.")]]
    )
    assert await go(fake, http, script) is RunResult.RECORDED_FAILED
    report = only_report(fake)
    assert report["outcome"] == "failed"
    assert report["failure_kind"] == "deterministic"
    assert report["summary"] == NO_SUMMARY_AFTER_WRITES
    assert report["done"] == 0
    # The agent ended by itself, so its writes are shared whatever the outcome (run.rs:263).
    assert len(fake.shares) == 1


async def test_read_only_no_summary_is_done(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart("Nothing to do.")]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    report = only_report(fake)
    assert report["outcome"] == "done"
    assert "found nothing to do" in report["summary"]


async def test_evolve_read_only_no_summary_is_done(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake, Loop.EVOLVE)
    script = Script(
        [[call("evolve_engrams", domain="eng")], [TextPart("Nothing to do.")]]
    )
    assert await go(fake, http, script, loop=Loop.EVOLVE) is RunResult.RECORDED_OK
    assert only_report(fake)["outcome"] == "done"


async def test_model_error_is_shared_and_failed_transient(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)

    def boom(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        raise RuntimeError("throttled")

    client = CtlClient(fake.url, Secret(TOKEN), http)
    result = await run_one(
        Loop.REFLECT,
        "eng",
        client,
        settings_for(fake.url, Loop.REFLECT),
        lambda _s: FunctionModel(boom),
        asyncio.Event(),
    )
    assert result is RunResult.RECORDED_FAILED
    report = only_report(fake)
    assert report["failure_kind"] == "transient"
    assert "throttled" in report["summary"]
    # An error is still an end by itself: share (run.rs:263, `Ended::Exited(_)`).
    assert len(fake.shares) == 1


# --- before the lease ------------------------------------------------------


async def test_busy_records_nothing(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    fake.domain(Loop.REFLECT, "eng").running = True
    script = Script([[TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.BUSY
    assert record_bodies(fake) == []
    assert script.calls == 0


async def test_runs_on_is_busy(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    fake.domain(Loop.REFLECT, "eng").runs_on = "other-instance"
    assert await go(fake, http, Script([[TextPart(SUMMARY)]])) is RunResult.BUSY
    assert record_bodies(fake) == []


async def test_other_take_refusal_raises(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    # run.rs: run_one returns a take refusal that is not busy as an error, with no record.
    due(fake)
    inject(fake, "automation_lease_take", "this token may not run the reflect loop")
    with pytest.raises(CtlRefused, match="may not run"):
        await go(fake, http, Script([[TextPart(SUMMARY)]]))
    assert record_bodies(fake) == []
    assert fake.leases == {}


async def test_prompt_refused_takes_no_lease(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    inject(fake, "automation_prompt", "the domain is not yours")
    script = Script([[TextPart(SUMMARY)]])
    with pytest.raises(CtlRefused, match="the domain is not yours"):
        await go(fake, http, script)
    assert cmds(fake) == ["automation_prompt"]
    assert fake.leases == {}
    assert script.calls == 0


async def test_stop_before_the_prompt_asks_nothing(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    stopping = asyncio.Event()
    stopping.set()
    result = await go(fake, http, Script([[TextPart(SUMMARY)]]), stopping=stopping)
    assert result is RunResult.BUSY
    assert "automation_lease_take" not in cmds(fake)


def test_bindable():
    assert bindable("eng", "0.40.2")
    assert not bindable("café", "0.40.2")
    assert bindable("café", "0.40.3")
    assert bindable("café", "0.41.0-with-model")
    assert not bindable("café", "unknown")


async def test_non_ascii_domain_refused_before_lease_by_an_old_server(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake, domain="café")
    script = Script([[TextPart(SUMMARY)]])
    assert await go(fake, http, script, domain="café") is RunResult.UNBINDABLE
    assert cmds(fake) == ["automation_prompt"]
    assert script.calls == 0
    events = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    unbindable = [e for e in events if e["event"] == "domain_unbindable"]
    assert len(unbindable) == 1
    assert unbindable[0]["domain"] == "café"


async def test_non_ascii_domain_runs_on_a_server_that_decodes_it(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    fake.version = "0.40.3"
    due(fake, domain="café")
    script = Script([[TextPart(SUMMARY)]])
    assert await go(fake, http, script, domain="café") is not RunResult.UNBINDABLE
    assert [r["domain"] for r in fake.records] == ["café"]
    assert script.calls == 1


# --- share ------------------------------------------------------------------


async def test_share_refused_records_failed(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    fake.domain(Loop.REFLECT, "eng").share_refused = "The domain has no team origin."
    script = Script([[TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_FAILED
    assert script.calls == 0
    report = only_report(fake)
    assert report["outcome"] == "failed"
    assert report["failure_kind"] == "transient"
    assert report["done"] == 0
    assert (
        report["summary"] == "The run could not start: The domain has no team origin."
    )
    assert fake.shares == []
    assert fake.leases == {}


async def test_share_refused_with_share_off_runs(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    fake.domain(Loop.REFLECT, "eng").share_refused = "The domain has no team origin."
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script, share=False) is RunResult.RECORDED_OK
    assert fake.shares == []


async def test_share_off_skips_share(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script, share=False) is RunResult.RECORDED_OK
    assert fake.shares == []
    assert "automation_share" not in cmds(fake)
    assert only_report(fake)["outcome"] == "done"


async def test_failed_share_prefixes_summary(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    inject(fake, "automation_share", "GitHub is switched off on this instance")
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    report = only_report(fake)
    assert report["outcome"] == "done"
    assert report["summary"].startswith(RUN_NOT_SHARED + "\n\nDone: 1.")


async def test_share_not_shared_answer_is_no_failure(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    fake.domain(Loop.REFLECT, "eng").share_outcome = "no_origin"
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    assert not only_report(fake)["summary"].startswith(RUN_NOT_SHARED)


# --- the lease while the agent works -----------------------------------------


async def test_renews_while_the_agent_works(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    renewed = asyncio.Event()
    real = fake._verb  # pyright: ignore[reportPrivateUsage]

    def verb(body: Json) -> Json:
        if body.get("cmd") == "automation_lease_renew":
            renewed.set()
        return real(body)

    fake._verb = verb  # pyright: ignore[reportPrivateUsage]

    async def slow(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        await renewed.wait()
        return ModelResponse(parts=[TextPart(SUMMARY.replace("Done: 1", "Done: 0"))])

    client = CtlClient(fake.url, Secret(TOKEN), http)
    result = await run_one(
        Loop.REFLECT,
        "eng",
        client,
        settings_for(fake.url, Loop.REFLECT),
        lambda _s: FunctionModel(slow),
        asyncio.Event(),
    )
    assert result is RunResult.RECORDED_OK
    assert "automation_lease_renew" in cmds(fake)


async def test_lost_lease_stops_agent(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    state = fake.domain(Loop.REFLECT, "eng")

    def lose() -> None:
        # Once the agent works, the next renew is refused; a count of renews would race
        # the agent's first steps.
        state.refuse_renew_after = 0

    script = Script([[call("reflect", domain="eng")], None], on_block=lose)
    result = await asyncio.wait_for(go(fake, http, script), timeout=20)
    # The fake drops the lease when it refuses the renew, so the record is refused too.
    assert result is RunResult.NOT_RECORDED
    assert script.blocked.is_set()
    bodies = record_bodies(fake)
    assert len(bodies) == 1
    report = bodies[0]["report"]
    assert report["outcome"] == "failed"
    assert report["failure_kind"] == "transient"
    assert report["summary"] == "Another run took the lease."
    # A lost lease is no end by itself: nothing is shared.
    assert fake.shares == []
    # Released only when the record failed and the lease was not lost (run.rs: the
    # lease is another run's now).
    assert "automation_lease_release" not in cmds(fake)


async def test_failed_record_releases(fake: FakeCrystalline, http: httpx2.AsyncClient):
    due(fake)
    inject(fake, "automation_run_record", "the report is malformed")
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.NOT_RECORDED
    assert cmds(fake)[-1] == "automation_lease_release"
    assert fake.leases == {}


async def test_stop_records_within_budget(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    stopping = asyncio.Event()
    stopped_at: list[float] = []

    def stop() -> None:
        stopped_at.append(asyncio.get_running_loop().time())
        stopping.set()

    script = Script([[call("reflect", domain="eng")], None], on_block=stop)
    result = await asyncio.wait_for(go(fake, http, script, stopping=stopping), 30)
    ended_at = asyncio.get_running_loop().time()
    assert result is RunResult.RECORDED_FAILED
    # A smoke check only: the fake answers at once, so this cannot come near 25 s. The
    # budget itself is proven against a hung server below.
    assert ended_at - stopped_at[0] < 25
    report = only_report(fake)
    assert report["outcome"] == "failed"
    assert report["failure_kind"] == "transient"
    assert report["summary"] == "The run was stopped by a signal."
    assert fake.shares == []
    assert fake.leases == {}


async def test_stop_with_a_hung_server_ends_within_budget(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
):
    """A record that never answers after a stop still ends the run inside 25 s."""
    due(fake)
    stopping = asyncio.Event()
    stopped_at: list[float] = []
    loop = asyncio.get_running_loop()

    def stop() -> None:
        stopped_at.append(loop.time())
        stopping.set()

    real_verb = CtlClient.verb

    async def verb(self: CtlClient, name: str, lp: Loop, **rest: Any) -> Json:
        if name in ("automation_run_record", "automation_lease_release"):
            await asyncio.Event().wait()
        return await real_verb(self, name, lp, **rest)

    monkeypatch.setattr(CtlClient, "verb", verb)
    # The record's own bounds (10 s, then the rest of 15 s) and the release's are shrunk
    # by the same factor, so the test is quick and the sum is still checked.
    monkeypatch.setattr(ctl_module, "STOPPED_RECORD_BUDGET_S", 1.5)
    monkeypatch.setattr(ctl_module, "STOPPED_RECORD_TRY_S", 1.0)
    import reverie.run as run_module

    monkeypatch.setattr(run_module, "STOP_GRACE_S", 0.5)
    monkeypatch.setattr(run_module, "STOPPED_RELEASE_S", 0.5)

    script = Script([[call("reflect", domain="eng")], None], on_block=stop)
    result = await asyncio.wait_for(go(fake, http, script, stopping=stopping), 30)
    assert result is RunResult.NOT_RECORDED
    # 0.5 (agent) + 1.5 (record) + 0.5 (release), scaled down from 5 + 15 + 5 = 25.
    assert loop.time() - stopped_at[0] < 2.5 + 1.0


@pytest.mark.parametrize("how", ["stop", "lost"])
async def test_stop_or_lost_lease_stands_when_cleanup_raises(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    monkeypatch: pytest.MonkeyPatch,
    how: str,
):
    import reverie.run as run_module

    class FailingExit(run_module.agent.LoggedCalls):
        async def __aexit__(self, *args: object) -> bool | None:
            await super().__aexit__(*args)
            raise RuntimeError("cleanup failed")

    real = run_module.agent.crystalline_toolset

    def failing(*args: Any, **kwargs: Any) -> Any:
        return FailingExit(real(*args, **kwargs), loop=Loop.REFLECT, domain="eng")

    monkeypatch.setattr(run_module.agent, "crystalline_toolset", failing)
    due(fake)
    stopping = asyncio.Event()
    if how == "lost":
        fake.domain(Loop.REFLECT, "eng").refuse_renew_after = 1
        script = Script([[call("reflect", domain="eng")], None])
        expected = "Another run took the lease."
    else:
        script = Script([[call("reflect", domain="eng")], None], on_block=stopping.set)
        expected = "The run was stopped by a signal."
    await asyncio.wait_for(go(fake, http, script, stopping=stopping), 20)
    bodies = record_bodies(fake)
    assert len(bodies) == 1
    assert bodies[0]["report"]["summary"] == expected
    assert bodies[0]["report"]["failure_kind"] == "transient"


async def test_a_renewer_that_raises_stops_the_agent(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
):
    """No path out of run_one leaves the agent working without a lease."""
    due(fake)
    script = Script([[call("reflect", domain="eng")], None])

    async def broken(_self: Lease) -> str:
        await script.blocked.wait()
        raise RuntimeError("the renewer broke")

    monkeypatch.setattr(Lease, "keep_renewed", broken)
    result = await asyncio.wait_for(go(fake, http, script), 20)
    assert script.cancelled.is_set()
    # The lease is still this run's, so the run is recorded (and nothing is shared).
    assert result is RunResult.RECORDED_FAILED
    report = only_report(fake)
    assert report["outcome"] == "failed"
    assert report["failure_kind"] == "transient"
    # Not "Another run took the lease.": nobody did, renewing it failed.
    assert report["summary"] == (
        "Renewing the lease failed, so the agent was stopped: "
        "RuntimeError: the renewer broke."
    )
    assert fake.shares == []
    assert fake.leases == {}


async def test_a_renewer_that_raises_during_the_share_still_records(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
):
    due(fake)
    sharing = asyncio.Event()

    async def broken(_self: Lease) -> str:
        await sharing.wait()
        raise RuntimeError("the renewer broke")

    real_verb = CtlClient.verb

    async def verb(self: CtlClient, name: str, lp: Loop, **rest: Any) -> Json:
        if name == "automation_share":
            sharing.set()
            await asyncio.sleep(0.3)
        return await real_verb(self, name, lp, **rest)

    monkeypatch.setattr(Lease, "keep_renewed", broken)
    monkeypatch.setattr(CtlClient, "verb", verb)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    assert len(fake.shares) == 1
    assert only_report(fake)["outcome"] == "done"


async def test_a_renewer_that_breaks_during_the_share_is_started_again(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
):
    # A share may take minutes (it opens a pull request): the lease must stay fresh.
    due(fake)
    sharing = asyncio.Event()
    starts = 0
    real_keep = Lease.keep_renewed

    async def breaks_once(self: Lease) -> str:
        nonlocal starts
        starts += 1
        if starts == 1:
            await sharing.wait()
            raise RuntimeError("the renewer broke")
        return await real_keep(self)

    real_verb = CtlClient.verb

    async def verb(self: CtlClient, name: str, lp: Loop, **rest: Any) -> Json:
        if name == "automation_share":
            sharing.set()
            await asyncio.sleep(0.4)  # several renew periods of the fast test clock
        return await real_verb(self, name, lp, **rest)

    monkeypatch.setattr(Lease, "keep_renewed", breaks_once)
    monkeypatch.setattr(CtlClient, "verb", verb)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    assert starts == 2
    assert "automation_lease_renew" in cmds(fake)
    assert len(events(capsys.readouterr().out, "lease_renew_broken")) == 1


async def test_a_broken_run_shares_nothing(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    # run.rs: run_one (:263): only an agent that ended by itself shares; a cost cap with
    # no price known for the model ends the agent BROKEN before it starts.
    due(fake)
    script = Script([[TextPart(SUMMARY)]])
    result = await go(fake, http, script, max_cost_usd=1.0)
    assert result is RunResult.RECORDED_FAILED
    assert script.calls == 0
    assert fake.shares == []
    report = only_report(fake)
    assert report["summary"].startswith("The agent could not run: ")


async def test_a_failed_start_record_releases_whatever_it_raised(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
):
    # Every path after the take reaches the record, or the release (design D3 step 7).
    due(fake)
    fake.domain(Loop.REFLECT, "eng").share_refused = "no sharing identity"

    async def record(_self: Lease, _report: Json, _stopping: asyncio.Event) -> Json:
        raise RuntimeError("a bug in the record")

    monkeypatch.setattr(Lease, "record", record)
    with pytest.raises(RuntimeError, match="a bug in the record"):
        await go(fake, http, Script([[TextPart(SUMMARY)]]))
    assert cmds(fake)[-1] == "automation_lease_release"
    assert fake.leases == {}


async def test_an_agent_slow_to_stop_is_cancelled_again_and_kept(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
):
    import reverie.run as run_module

    monkeypatch.setattr(run_module, "STOP_GRACE_S", 0.2)
    due(fake)
    stopping = asyncio.Event()
    cancels = 0
    released = asyncio.Event()

    async def stubborn(
        _messages: list[ModelMessage], _info: AgentInfo
    ) -> ModelResponse:
        nonlocal cancels
        stopping.set()
        while True:
            try:
                await released.wait()
                raise AssertionError("unreachable")
            except asyncio.CancelledError:
                cancels += 1
                if cancels >= 2:
                    raise

    model = FunctionModel(stubborn)
    client = CtlClient(fake.url, Secret(TOKEN), http)
    result = await run_one(
        Loop.REFLECT,
        "eng",
        client,
        settings_for(fake.url, Loop.REFLECT),
        lambda _s: model,
        stopping,
    )
    assert result is RunResult.RECORDED_FAILED
    await asyncio.sleep(0.05)
    # Cancelled once at the stop and again after the grace, so it ends at last.
    assert cancels == 2
    assert run_module._LINGERING == set()  # pyright: ignore[reportPrivateUsage]


@pytest.mark.parametrize("path", ["run", "share_refused"])
async def test_a_lease_token_is_forgotten_once_the_run_is_over(
    fake: FakeCrystalline, http: httpx2.AsyncClient, path: str
):
    due(fake)
    if path == "share_refused":
        fake.domain(Loop.REFLECT, "eng").share_refused = "no sharing identity"
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    before = log.secret_count()
    assert await go(fake, http, script) in (
        RunResult.RECORDED_OK,
        RunResult.RECORDED_FAILED,
    )
    assert log.secret_count() == before


# --- what the run logs (design D12) --------------------------------------------


def events(out: str, name: str) -> list[Json]:
    return [e for e in map(json.loads, out.splitlines()) if e["event"] == name]


async def test_tool_call_events(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)

    def refuse(_args: Json) -> str:
        raise ValueError("write refused: REFUSAL-DETAIL")

    fake.tool_overrides["write_engram"] = refuse
    script = Script(
        [
            [call("reflect", domain="eng")],
            [call("write_engram", domain="eng", content="ARGUMENT-VALUE")],
            [TextPart(SUMMARY)],
        ]
    )
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    out = capsys.readouterr().out
    calls = events(out, "tool_call")
    assert [(e["tool"], e["ok"]) for e in calls] == [
        ("reflect", True),
        ("write_engram", False),
    ]
    assert all(e["loop"] == "reflect" and e["domain"] == "eng" for e in calls)
    # Why it failed is a code: the server's text can quote what the domain holds.
    assert [e.get("reason") for e in calls] == [None, "refused"]
    assert [e["level"] for e in calls] == ["INFO", "WARN"]
    assert all(re.fullmatch(r"\d+\.\d{3}s", e["elapsed"]) for e in calls)
    # Never the arguments, never the result or the error's text.
    assert "ARGUMENT-VALUE" not in out
    assert "REFUSAL-DETAIL" not in out
    assert "queue: 1 item due" not in out


async def test_transcript_off_by_default(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    out = capsys.readouterr().out
    assert events(out, "transcript") == []
    assert "Settled one item." not in out


async def test_transcript_on_shows_text_and_tools_without_secrets(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script(
        [
            [TextPart(f"Looking with {TOKEN}."), call("reflect", domain="eng")],
            [TextPart(SUMMARY)],
        ]
    )
    assert await go(fake, http, script, transcript=True) is RunResult.RECORDED_OK
    out = capsys.readouterr().out
    lines = events(out, "transcript")
    assert len(lines) == 2
    assert lines[0]["tool_calls"] == ["reflect"]
    assert lines[0]["text"] == f"Looking with {log.REDACTED}."
    assert lines[1]["tool_calls"] == []
    assert "Settled one item." in lines[1]["text"]
    assert all(e["loop"] == "reflect" and e["domain"] == "eng" for e in lines)
    lease_tokens = [str(c["token"]) for c in fake.ctl_calls if "token" in c]
    for secret in [TOKEN, *lease_tokens]:
        assert secret not in out


# --- tokens -------------------------------------------------------------------


async def test_tokens_absent_from_logs_and_records(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    lease_tokens = [
        str(c["token"]) for c in fake.ctl_calls if c["cmd"] == "automation_run_record"
    ]
    assert lease_tokens
    out = capsys.readouterr().out
    assert out, "the run logged nothing"
    for secret in [TOKEN, *lease_tokens]:
        assert secret not in out
        for body in fake.ctl_calls:
            if "report" in body:
                assert secret not in json.dumps(body["report"])
        for body in fake.shares:
            assert secret not in str(body["summary"])


# The fake numbers its lease tokens; a run's first take gets this one.
FIRST_LEASE_TOKEN = "lease-token-1"


def assert_no_token_anywhere(fake: FakeCrystalline, out: str) -> None:
    lease_tokens = [str(c["token"]) for c in fake.ctl_calls if "token" in c]
    assert FIRST_LEASE_TOKEN in lease_tokens
    reports = [json.dumps(c["report"]) for c in fake.ctl_calls if "report" in c]
    assert reports, "nothing was recorded"
    for secret in [TOKEN, *lease_tokens]:
        assert secret not in out
        for report in reports:
            assert secret not in report
        for body in fake.shares:
            assert secret not in str(body["summary"])


async def test_tokens_in_the_agents_own_text_reach_no_record_or_share(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    """A tool hands both tokens back and the agent's summary repeats them (D3)."""
    due(fake)
    leak = f"agent {TOKEN}, lease {FIRST_LEASE_TOKEN}"
    fake.tool_overrides["reflect"] = lambda _args: f"queue: 1 item due ({leak})"
    script = Script([[call("reflect", domain="eng")], [TextPart(f"{SUMMARY} {leak}")]])
    assert await go(fake, http, script, transcript=True) is RunResult.RECORDED_OK
    assert len(fake.shares) == 1
    assert log.REDACTED in str(fake.shares[0]["summary"])
    assert_no_token_anywhere(fake, capsys.readouterr().out)


async def test_tokens_in_a_model_error_reach_no_record_or_log(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)

    async def broken(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        raise RuntimeError(f"bad request with {TOKEN} and {FIRST_LEASE_TOKEN}")

    client = CtlClient(fake.url, Secret(TOKEN), http)
    result = await run_one(
        Loop.REFLECT,
        "eng",
        client,
        settings_for(fake.url, Loop.REFLECT),
        lambda _s: FunctionModel(broken),
        asyncio.Event(),
    )
    assert result is RunResult.RECORDED_FAILED
    assert "bad request with" in only_report(fake)["summary"]
    assert_no_token_anywhere(fake, capsys.readouterr().out)


async def test_a_setup_failure_is_recorded_with_its_type(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    """run.rs: run_one records every setup failure; the reason names the error's type."""
    due(fake)

    def no_model(_s: LoopSettings) -> Model:
        raise ValueError(f"no such model for {TOKEN}")

    result = await run_one(
        Loop.REFLECT,
        "eng",
        CtlClient(fake.url, Secret(TOKEN), http),
        settings_for(fake.url, Loop.REFLECT),
        no_model,
        asyncio.Event(),
    )
    assert result is RunResult.RECORDED_FAILED
    report = only_report(fake)
    assert report["summary"] == (
        # Never a ValueError's text: it can quote a header, and so a credential.
        "The run could not start: an unexpected error (ValueError)"
    )
    assert report["failure_kind"] == "transient"
    assert fake.leases == {}


async def test_a_lease_refused_as_the_agent_ends_is_logged(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
):
    # The agent and the refused renew end in the same moment: the agent's end wins, and
    # the loss must still be logged.
    import reverie.run as run_module
    from reverie.judge import Ended, EndKind, Session

    async def refused(_self: Lease) -> str:
        return "lease is not held"

    async def agent_ends_as_renewer_is_refused(*args: Any) -> Any:
        renewer = args[6]
        await renewer.task
        session = Session(succeeded=True, wrote=False, read_queue=True, max_turns=False)
        return Ended(EndKind.EXITED_OK), SUMMARY, session

    due(fake)
    monkeypatch.setattr(Lease, "keep_renewed", refused)
    monkeypatch.setattr(run_module, "_run_agent", agent_ends_as_renewer_is_refused)
    await go(fake, http, Script([[TextPart(SUMMARY)]]))
    lost = events(capsys.readouterr().out, "lease_lost")
    assert [(e["reason"], e["at_end"]) for e in lost] == [("lease is not held", True)]


async def test_the_agents_words_stay_as_written(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    """The summary goes into the pull request: only real tokens are cut out of it."""
    due(fake)
    words = "Authorization: authentication-required, session_token: rotates daily"
    cag, key_id = "cag_" + "0123456789abcdef" * 4, "AKIAPLANTEDPLANTED12"
    script = Script([[TextPart(f"{SUMMARY}\n{words}\n{TOKEN} {cag} {key_id}")]])
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    summary = only_report(fake)["summary"]
    assert words in summary
    for secret in (TOKEN, cag, key_id):
        assert secret not in summary


# --- the duration and the cost of a run -------------------------------------

# $2.20 in and $11 out per million tokens in the bundled price data.
KNOWN = "eu.anthropic.claude-sonnet-5-5"
USAGE = RequestUsage(input_tokens=100_000, output_tokens=1_000)
COST = 0.231
AFTER = r"after \d+s"


def the_line(out: str) -> Json:
    """The one line of the run that carries the numbers."""
    lines = events(out, "run_outcome") + events(out, "run_not_started")
    assert len(lines) == 1, lines
    line = lines[0]
    assert isinstance(line["duration_s"], int | float)
    assert line["elapsed"] == f"{line['duration_s']:.3f}s"
    return line


def numbers(line: Json) -> tuple[Any, ...]:
    return tuple(
        line[key]
        for key in (
            "requests",
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
        )
    )


def says(line: Json, pattern: str) -> None:
    assert re.fullmatch(pattern, line["message"]), line["message"]


async def test_a_done_run_tells_its_duration_and_cost(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake, Loop.EVOLVE)
    text = SUMMARY.replace("Done: 1", "Done: 3")
    script = Script(
        [[call("evolve_engrams", domain="eng")], [TextPart(text)]], usage=USAGE
    )
    await go(fake, http, script, loop=Loop.EVOLVE, model_id=KNOWN)
    line = the_line(capsys.readouterr().out)
    assert line["event"] == "run_outcome"
    says(line, rf"the evolve run on eng ended: done, 3 items, {AFTER}, about \$0\.46")
    assert numbers(line) == (2, 200_000, 2_000, 0, 0)
    assert line["cost_usd"] == pytest.approx(2 * COST)
    assert line["cost_error"] is None


async def test_one_item_is_no_plural(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script([[TextPart(SUMMARY)]], usage=RequestUsage(input_tokens=100))
    await go(fake, http, script, model_id=KNOWN)
    line = the_line(capsys.readouterr().out)
    says(line, rf"the reflect run on eng ended: done, 1 item, {AFTER}, under \$0\.01")
    assert line["cost_usd"] == pytest.approx(0.00022)


async def test_a_failed_run_tells_what_it_used_and_why(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    calls = 0

    def fails_later(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        nonlocal calls
        calls += 1
        if calls == 2:
            raise RuntimeError("throttled")
        return ModelResponse(parts=[call("reflect", domain="eng")], usage=USAGE)

    await run_one(
        Loop.REFLECT,
        "eng",
        CtlClient(fake.url, Secret(TOKEN), http),
        settings_for(fake.url, Loop.REFLECT, model_id=KNOWN),
        lambda _s: FunctionModel(fails_later),
        asyncio.Event(),
    )
    line = the_line(capsys.readouterr().out)
    says(
        line,
        rf"the reflect run on eng ended: failed, {AFTER}, about \$0\.23 - .*throttled.*",
    )
    assert numbers(line) == (1, 100_000, 1_000, 0, 0)
    assert line["cost_usd"] == pytest.approx(COST)


async def test_a_run_at_its_cost_cap_tells_the_answer_that_reached_it(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script([[call("reflect", domain="eng")]], usage=USAGE)
    await go(fake, http, script, model_id=KNOWN, max_cost_usd=0.4)
    line = the_line(capsys.readouterr().out)
    assert line["outcome"] == "failed" and line["requests"] == 2
    assert line["cost_usd"] == pytest.approx(2 * COST)
    assert line["detail"] == (
        "CostCapReached: the run's cost $0.462000 reached its cap of $0.4"
    )


async def test_a_run_stopped_in_the_middle_tells_what_it_used(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    stopping = asyncio.Event()
    script = Script(
        [[call("reflect", domain="eng")], None], on_block=stopping.set, usage=USAGE
    )
    await asyncio.wait_for(
        go(fake, http, script, stopping=stopping, model_id=KNOWN), 20
    )
    line = the_line(capsys.readouterr().out)
    assert line["ended"] == "stopped"
    # The second request was cut off, so its tokens are not known.
    assert numbers(line) == (1, 100_000, 1_000, 0, 0)
    # The session opened, and the server sent no routing block.
    assert line["routing_chars"] == 0
    assert line["cost_usd"] == pytest.approx(COST)
    says(line, rf".* ended: failed, {AFTER}, about \$0\.23 - The run was stopped.*")


async def test_a_run_stopped_while_the_session_opens_knows_no_routing_block(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    fake.mcp_delays["server/discover"] = None
    stopping = asyncio.Event()
    script = Script([[TextPart(SUMMARY)]])
    going = asyncio.create_task(go(fake, http, script, stopping=stopping))
    async with asyncio.timeout(20):
        while not any(m == "server/discover" for _, m, _ in fake.mcp_requests):
            await asyncio.sleep(0.01)
        stopping.set()
        await going
    line = the_line(capsys.readouterr().out)
    assert (line["event"], line["ended"]) == ("run_outcome", "stopped")
    assert "routing_chars" in line and line["routing_chars"] is None
    assert script.calls == 0


async def test_a_run_that_lost_its_lease_tells_what_it_used(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)

    def lose() -> None:
        fake.domain(Loop.REFLECT, "eng").refuse_renew_after = 0

    script = Script([[call("reflect", domain="eng")], None], on_block=lose, usage=USAGE)
    await asyncio.wait_for(go(fake, http, script, model_id=KNOWN), 20)
    line = the_line(capsys.readouterr().out)
    assert line["ended"] == "lease_lost" and line["requests"] == 1
    assert line["cost_usd"] == pytest.approx(COST)


async def test_a_run_stopped_before_the_first_answer_cost_nothing(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    stopping = asyncio.Event()
    script = Script([None], on_block=stopping.set)
    # No price is known for this model: without an answer there is nothing to price.
    await asyncio.wait_for(go(fake, http, script, stopping=stopping), 20)
    line = the_line(capsys.readouterr().out)
    assert numbers(line) == (0, 0, 0, 0, 0) and line["cost_usd"] == 0
    says(line, rf".* ended: failed, {AFTER}, no cost - .*")


async def test_a_run_without_a_known_price_goes_on(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]], usage=USAGE)
    assert await go(fake, http, script) is RunResult.RECORDED_OK
    line = the_line(capsys.readouterr().out)
    says(line, rf"the reflect run on eng ended: done, 1 item, {AFTER}, cost unknown")
    assert "cost_usd" in line and line["cost_usd"] is None
    assert line["cost_error"] == "no price known for the model"
    assert numbers(line) == (2, 200_000, 2_000, 0, 0)


async def test_a_cap_without_a_known_price_still_starts_no_agent(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    script = Script([[TextPart(SUMMARY)]], usage=USAGE)
    result = await go(fake, http, script, max_cost_usd=1.0)
    assert result is RunResult.RECORDED_FAILED and script.calls == 0
    line = the_line(capsys.readouterr().out)
    assert line["detail"] == (
        "no price is known for the model 'eu.example.unknown-model-1'"
    )
    assert line["requests"] == 0 and line["cost_usd"] == 0


async def test_two_runs_beside_each_other_keep_their_own_numbers(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    both = asyncio.Barrier(2)

    async def one(domain: str, tokens: int) -> None:
        due(fake, domain=domain)
        asked = 0

        async def answer(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
            nonlocal asked
            asked += 1
            # Each answer waits for the other run's, so both runs are in the middle.
            await both.wait()
            part = TextPart(SUMMARY) if asked == 2 else call("reflect", domain=domain)
            return ModelResponse(parts=[part], usage=RequestUsage(input_tokens=tokens))

        await run_one(
            Loop.REFLECT,
            domain,
            CtlClient(fake.url, Secret(TOKEN), http),
            settings_for(fake.url, Loop.REFLECT, model_id=KNOWN),
            lambda _s: FunctionModel(answer),
            asyncio.Event(),
        )

    async with asyncio.timeout(20):
        await asyncio.gather(one("a", 1_000), one("b", 50_000))
    lines = events(capsys.readouterr().out, "run_outcome")
    used = {e["domain"]: (e["requests"], e["input_tokens"]) for e in lines}
    assert len(lines) == 2 and used == {"a": (2, 2_000), "b": (2, 100_000)}


@pytest.mark.parametrize("why", ["share_refused", "no_model"])
async def test_a_run_that_could_not_start_has_the_same_fields(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    capsys: pytest.CaptureFixture[str],
    why: str,
):
    due(fake)
    reason = "no sharing identity"
    if why == "share_refused":
        fake.domain(Loop.REFLECT, "eng").share_refused = reason

    def no_model(_s: LoopSettings) -> Model:
        raise RuntimeError(reason)

    await run_one(
        Loop.REFLECT,
        "eng",
        CtlClient(fake.url, Secret(TOKEN), http),
        settings_for(fake.url, Loop.REFLECT),
        no_model,
        asyncio.Event(),
    )
    line = the_line(capsys.readouterr().out)
    assert line["event"] == "run_not_started"
    says(
        line,
        rf"the reflect run on eng could not start \({AFTER}, no cost\): .*{reason}",
    )
    assert numbers(line) == (0, 0, 0, 0, 0) and line["cost_usd"] == 0
    assert line["routing_chars"] is None


async def test_a_price_that_fails_is_named_in_the_line(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
):
    from reverie.pricing import Price

    def broken(_self: Price, _usage: object) -> None:
        raise RuntimeError("PLANTED")

    monkeypatch.setattr(Price, "cost", broken)
    due(fake)
    script = Script([[TextPart(SUMMARY)]], usage=USAGE)
    assert await go(fake, http, script, model_id=KNOWN) is RunResult.RECORDED_OK
    out = capsys.readouterr().out
    line = the_line(out)
    assert line["cost_usd"] is None and "PLANTED" not in out
    assert line["cost_error"] == "pricing failed (RuntimeError)"


# --- what a run reports to the server ------------------------------------------


def used(answers: int, **more: Any) -> list[Json]:
    """The `usage` a run sends after `answers` answers of `USAGE` from `KNOWN`."""
    entry: Json = {
        "model": KNOWN,
        "input": 100_000 * answers,
        "output": 1_000 * answers,
        "cache_read": 0,
        "cache_write": 0,
        "billing": "api",
        "cost_microusd": 231_000 * answers,
    }
    return [{**entry, **more}]


def answers_then_fails(count: int) -> FunctionModel:
    calls = 0

    def answer(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        nonlocal calls
        calls += 1
        if calls > count:
            raise RuntimeError("throttled")
        return ModelResponse(parts=[call("reflect", domain="eng")], usage=USAGE)

    return FunctionModel(answer)


async def test_a_done_run_reports_what_it_used(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]], usage=USAGE)
    assert await go(fake, http, script, model_id=KNOWN) is RunResult.RECORDED_OK
    assert only_report(fake)["usage"] == used(2)


async def test_a_failed_run_reports_what_it_used(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    result = await run_one(
        Loop.REFLECT,
        "eng",
        CtlClient(fake.url, Secret(TOKEN), http),
        settings_for(fake.url, Loop.REFLECT, model_id=KNOWN),
        lambda _s: answers_then_fails(2),
        asyncio.Event(),
    )
    assert result is RunResult.RECORDED_FAILED
    assert only_report(fake)["usage"] == used(2)


async def test_a_stopped_run_reports_what_it_used_so_far(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    stopping = asyncio.Event()
    script = Script(
        [[call("reflect", domain="eng")], None], on_block=stopping.set, usage=USAGE
    )
    await asyncio.wait_for(
        go(fake, http, script, stopping=stopping, model_id=KNOWN), 20
    )
    assert only_report(fake)["usage"] == used(1)


async def test_a_run_without_a_known_price_reports_tokens_and_no_cost(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    script = Script([[TextPart(SUMMARY)]], usage=USAGE)
    await go(fake, http, script)
    expected = used(1, model="eu.example.unknown-model-1")
    del expected[0]["cost_microusd"]
    assert only_report(fake)["usage"] == expected


async def test_a_refused_record_was_sent_with_the_usage(
    fake: FakeCrystalline, http: httpx2.AsyncClient
):
    due(fake)
    inject(fake, "automation_run_record", "the report is malformed")
    script = Script([[TextPart(SUMMARY)]], usage=USAGE)
    result = await go(fake, http, script, model_id=KNOWN)
    assert result is RunResult.NOT_RECORDED
    (body,) = record_bodies(fake)
    assert body["report"]["usage"] == used(1)


@pytest.mark.parametrize("why", ["no_answer", "share_refused", "no_model"])
async def test_a_run_without_an_answer_reports_no_usage(
    fake: FakeCrystalline, http: httpx2.AsyncClient, why: str
):
    due(fake)
    if why == "share_refused":
        fake.domain(Loop.REFLECT, "eng").share_refused = "no sharing identity"

    def model(_s: LoopSettings) -> Model:
        if why == "no_model":
            raise RuntimeError("no model")
        return answers_then_fails(0)

    result = await run_one(
        Loop.REFLECT,
        "eng",
        CtlClient(fake.url, Secret(TOKEN), http),
        settings_for(fake.url, Loop.REFLECT, model_id=KNOWN),
        model,
        asyncio.Event(),
    )
    assert result is RunResult.RECORDED_FAILED
    assert "usage" not in only_report(fake)


# --- a run that crashed or was cancelled ---------------------------------------


def crash_after_the_agent(monkeypatch: pytest.MonkeyPatch) -> None:
    import reverie.run as run_module

    real = run_module.agent.run_agent

    async def crashes(*args: Any, **kwargs: Any) -> Any:
        await real(*args, **kwargs)
        raise RuntimeError("PLANTED")

    monkeypatch.setattr(run_module.agent, "run_agent", crashes)


async def test_a_run_that_crashes_tells_what_it_used(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
):
    crash_after_the_agent(monkeypatch)
    due(fake)
    with pytest.raises(RuntimeError, match="PLANTED"):
        await go(
            fake,
            http,
            Script([[TextPart(SUMMARY)]], usage=USAGE),
            model_id=KNOWN,
        )
    out = capsys.readouterr().out
    line = the_line(out)
    assert (line["event"], line["level"]) == ("run_outcome", "ERROR")
    assert (line["ended"], line["outcome"]) == ("crashed", "failed")
    says(
        line,
        rf"the reflect run on eng ended: failed, {AFTER}, about \$0\.23 - "
        r"the run crashed, which is a bug: RuntimeError",
    )
    assert numbers(line) == (1, 100_000, 1_000, 0, 0)
    assert line["cost_usd"] == pytest.approx(COST)
    # The error's text is for `run_error`, which the caller writes.
    assert "PLANTED" not in out
    assert record_bodies(fake) == []
    assert cmds(fake)[-1] == "automation_lease_release" and fake.leases == {}


async def test_a_run_cancelled_after_the_stop_budget_tells_what_it_used(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    due(fake)
    stopping, ignored, end = asyncio.Event(), asyncio.Event(), asyncio.Event()
    calls = 0

    async def stubborn(_m: list[ModelMessage], _i: AgentInfo) -> ModelResponse:
        nonlocal calls
        calls += 1
        if calls == 1:
            return ModelResponse(parts=[call("reflect", domain="eng")], usage=USAGE)
        stopping.set()
        try:
            await end.wait()
        except asyncio.CancelledError:
            ignored.set()
            await end.wait()
        raise AssertionError("unreachable")

    going = asyncio.create_task(
        run_one(
            Loop.REFLECT,
            "eng",
            CtlClient(fake.url, Secret(TOKEN), http),
            settings_for(fake.url, Loop.REFLECT, model_id=KNOWN),
            lambda _s: FunctionModel(stubborn),
            stopping,
        )
    )
    async with asyncio.timeout(20):
        # The stop came and the agent does not end: the beats cancel the run then.
        await ignored.wait()
        going.cancel()
        with pytest.raises(asyncio.CancelledError):
            await going
    end.set()
    line = the_line(capsys.readouterr().out)
    assert (line["event"], line["level"]) == ("run_outcome", "WARN")
    assert (line["ended"], line["outcome"]) == ("stopped", "failed")
    says(
        line,
        rf".* ended: failed, {AFTER}, about \$0\.23 - "
        r"the run was cancelled before it was over",
    )
    assert numbers(line) == (1, 100_000, 1_000, 0, 0)
    assert cmds(fake)[-1] == "automation_lease_release" and fake.leases == {}


async def test_a_run_cancelled_before_its_agent_started_used_nothing(
    fake: FakeCrystalline, http: httpx2.AsyncClient, capsys: pytest.CaptureFixture[str]
):
    import threading

    due(fake)
    building, end = threading.Event(), threading.Event()

    def slow(_s: LoopSettings) -> Model:
        building.set()
        end.wait(20)
        raise RuntimeError("not needed any more")

    going = asyncio.create_task(
        run_one(
            Loop.REFLECT,
            "eng",
            CtlClient(fake.url, Secret(TOKEN), http),
            settings_for(fake.url, Loop.REFLECT),
            slow,
            asyncio.Event(),
        )
    )
    async with asyncio.timeout(10):
        while not building.is_set():
            await asyncio.sleep(0)
        going.cancel()
        with pytest.raises(asyncio.CancelledError):
            await going
    end.set()
    line = the_line(capsys.readouterr().out)
    assert (line["event"], line["ended"]) == ("run_outcome", "stopped")
    assert numbers(line) == (0, 0, 0, 0, 0) and line["cost_usd"] == 0
    assert fake.leases == {}


@pytest.mark.parametrize("event", ["run_outcome", "run_not_started"])
async def test_a_crash_after_the_line_writes_no_second_one(
    fake: FakeCrystalline,
    http: httpx2.AsyncClient,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    event: str,
):
    async def record(_self: Lease, _report: Json, _stopping: asyncio.Event) -> Json:
        raise RuntimeError("a bug in the record")

    monkeypatch.setattr(Lease, "record", record)
    due(fake)

    def factory(_s: LoopSettings) -> Model:
        if event == "run_not_started":
            raise RuntimeError("no model")
        return Script([[TextPart(SUMMARY)]], usage=USAGE).model

    with pytest.raises(RuntimeError, match="a bug in the record"):
        await run_one(
            Loop.REFLECT,
            "eng",
            CtlClient(fake.url, Secret(TOKEN), http),
            settings_for(fake.url, Loop.REFLECT, model_id=KNOWN),
            factory,
            asyncio.Event(),
        )
    line = the_line(capsys.readouterr().out)
    assert line["event"] == event and line.get("ended") != "crashed"
    assert fake.leases == {}


@pytest.mark.parametrize("error", [KeyboardInterrupt(), SystemExit(1)])
def test_a_process_told_to_end_is_no_bug(
    capsys: pytest.CaptureFixture[str], error: BaseException
):
    # Called directly: raised inside a task, asyncio would end the test's own loop.
    _tell_cut_short(
        Loop.REFLECT,
        "eng",
        loop_settings(Loop.REFLECT),
        "eu-central-1",
        _Tally(started=datetime.now(UTC)),
        error,
    )
    line = the_line(capsys.readouterr().out)
    assert (line["level"], line["ended"], line["outcome"]) == (
        "WARN",
        "stopped",
        "failed",
    )
    assert line["detail"] == "the process was told to end before the run was over"
    assert "bug" not in line["message"]


@pytest.mark.parametrize(
    "error", [GeneratorExit(), BaseExceptionGroup("two", [GeneratorExit()])]
)
def test_any_other_end_counts_as_a_crash(
    capsys: pytest.CaptureFixture[str], error: BaseException
):
    # Neither is an Exception, and neither says that the process was told to end.
    _tell_cut_short(
        Loop.REFLECT,
        "eng",
        loop_settings(Loop.REFLECT),
        "eu-central-1",
        _Tally(started=datetime.now(UTC)),
        error,
    )
    line = the_line(capsys.readouterr().out)
    assert (line["level"], line["ended"], line["outcome"]) == (
        "ERROR",
        "crashed",
        "failed",
    )
    assert line["detail"] == f"the run crashed, which is a bug: {type(error).__name__}"


async def test_a_line_that_cannot_be_written_hides_no_crash(
    fake: FakeCrystalline, http: httpx2.AsyncClient, monkeypatch: pytest.MonkeyPatch
):
    crash_after_the_agent(monkeypatch)
    write = log.event

    def event(name: str, message: str, /, **fields: Any) -> None:
        if name == "run_outcome":
            raise OSError("no room left")
        write(name, message, **fields)

    monkeypatch.setattr(log, "event", event)
    due(fake)
    with pytest.raises(RuntimeError, match="PLANTED"):
        await go(fake, http, Script([[TextPart(SUMMARY)]]))
    assert cmds(fake)[-1] == "automation_lease_release" and fake.leases == {}
