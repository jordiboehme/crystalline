"""The agent: the Crystalline MCP toolset, the Bedrock model, the limits and the session it reports."""

import os
import subprocess
import sys
from collections.abc import AsyncIterator, Sequence
from dataclasses import replace
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest
import pytest_asyncio
from pydantic_ai.exceptions import ModelHTTPError
from pydantic_ai.messages import (
    ModelMessage,
    ModelRequest,
    ModelResponse,
    ModelResponsePart,
    SystemPromptPart,
    TextPart,
    ToolCallPart,
)
from pydantic_ai.models.bedrock import BedrockConverseModel
from pydantic_ai.models.function import AgentInfo, FunctionModel
from pydantic_ai.usage import RequestUsage

from reverie import agent, log
from reverie.config import LoopSettings
from reverie.contract import (
    NO_SUMMARY_AFTER_WRITES,
    RUN_DOMAIN_HEADER,
    RUN_LOOP_HEADER,
    Loop,
)
from reverie.judge import EndKind, judge
from reverie.log import Secret
from reverie.pricing import Meter, Price
from reverie.schedule import parse
from tests.fakes.crystalline import TOOLS, FakeCrystalline

TOKEN = "agent-token"
SUMMARY = "Done: 1\nLeft for a person: 0\nErrors: 0\nSettled one item."
UNKNOWN_MODEL = "eu.example.unknown-model-1"
KNOWN_MODEL = "eu.anthropic.claude-sonnet-5-5"

Step = Sequence[ModelResponsePart] | Exception


def loop_settings(loop: Loop = Loop.REFLECT, **overrides: object) -> LoopSettings:
    schedule = parse("@due")
    assert schedule is not None
    base = LoopSettings(
        loop=loop,
        schedule="@due",
        parsed_schedule=schedule,
        token=Secret(TOKEN),
        domains=frozenset(),
        max_items=20,
        max_turns=60,
        max_cost_usd=None,
        model_id=UNKNOWN_MODEL,
        price_in_per_mtok=None,
        price_out_per_mtok=None,
        share=True,
    )
    return replace(base, **overrides)  # pyright: ignore[reportArgumentType]


class Script:
    """A FunctionModel that answers each request with the next step, and keeps what it saw."""

    def __init__(
        self, steps: Sequence[Step], *, usage: RequestUsage | None = None
    ) -> None:
        self.steps = list(steps)
        self.usage = usage
        self.infos: list[AgentInfo] = []
        self.seen: list[list[ModelMessage]] = []
        self.model = FunctionModel(self._answer)

    def _answer(self, _messages: list[ModelMessage], info: AgentInfo) -> ModelResponse:
        self.infos.append(info)
        self.seen.append(list(_messages))
        at = min(len(self.infos), len(self.steps)) - 1
        step = self.steps[at]
        if isinstance(step, Exception):
            raise step
        if self.usage is None:
            return ModelResponse(parts=list(step))
        return ModelResponse(parts=list(step), usage=self.usage)


def call(name: str, **args: str) -> ToolCallPart:
    return ToolCallPart(name, dict(args))


def take(fake: FakeCrystalline, domain: str = "eng", loop: Loop = Loop.REFLECT) -> None:
    fake.domain(loop, domain).due = True
    answer = fake.ctl(
        {
            "v": 1,
            "cmd": "automation_lease_take",
            "loop": loop.value,
            "domain": domain,
            "runner": "test",
        }
    )
    assert answer["ok"] is True, answer


@pytest_asyncio.fixture(loop_scope="function")
async def fake() -> AsyncIterator[FakeCrystalline]:
    async with FakeCrystalline(token=TOKEN) as f:
        yield f


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    log.register_secret(TOKEN)
    yield
    log.clear_secrets()


async def run(
    fake: FakeCrystalline,
    script: Script,
    *,
    domain: str = "eng",
    loop: Loop = Loop.REFLECT,
    disallowed: list[str] | None = None,
    prompt: str = "the server's prompt",
    settings: LoopSettings | None = None,
    meter: Meter | None = None,
) -> agent.AgentResult:
    toolset = agent.crystalline_toolset(
        fake.url, Secret(TOKEN), domain, loop, disallowed or []
    )
    s = settings or loop_settings(loop)
    return await agent.run_agent(
        script.model, toolset, prompt, s, loop, meter=meter or Meter()
    )


# --- the MCP session -----------------------------------------------------


def test_mcp_headers():
    headers = agent.mcp_headers(Secret("t0k"), "eng", Loop.EVOLVE)
    assert headers == {
        "Authorization": "Bearer t0k",
        RUN_DOMAIN_HEADER: "eng",
        RUN_LOOP_HEADER: "evolve",
    }


async def test_headers_on_every_request(fake: FakeCrystalline):
    take(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_OK
    assert fake.mcp_requests, "the run made no MCP request"
    assert any(tool == "reflect" for _, _, tool in fake.mcp_requests)
    for headers, _, _ in fake.mcp_requests:
        assert headers["authorization"] == f"Bearer {TOKEN}"
        assert headers[RUN_DOMAIN_HEADER.lower()] == "eng"
        assert headers[RUN_LOOP_HEADER.lower()] == "reflect"


async def test_non_ascii_domain(fake: FakeCrystalline):
    take(fake, "café")
    script = Script([[call("reflect", domain="café")], [TextPart(SUMMARY)]])
    result = await run(fake, script, domain="café")
    assert result.ended.kind is EndKind.EXITED_OK
    assert any(tool == "reflect" for _, _, tool in fake.mcp_requests)
    for headers, _, _ in fake.mcp_requests:
        assert headers[RUN_DOMAIN_HEADER.lower()] == "caf%C3%A9"


async def test_forbidden_tool_never_offered(fake: FakeCrystalline):
    take(fake)
    script = Script([[TextPart(SUMMARY)]])
    await run(fake, script, disallowed=["share_changes"])
    offered = {t.name for t in script.infos[0].function_tools}
    assert "share_changes" not in offered


async def test_only_crystalline_tools(fake: FakeCrystalline):
    take(fake)
    script = Script([[TextPart(SUMMARY)]])
    await run(fake, script, disallowed=["share_changes", "discuss"])
    info = script.infos[0]
    assert sorted(t.name for t in info.function_tools) == sorted(
        set(TOOLS) - {"share_changes", "discuss"}
    )
    assert info.output_tools == []


async def test_forbidden_tool_call_is_refused_not_sent(fake: FakeCrystalline):
    take(fake)
    script = Script([[call("share_changes", domain="eng")], [TextPart(SUMMARY)]])
    await run(fake, script, disallowed=["share_changes"])
    assert all(tool != "share_changes" for _, _, tool in fake.mcp_requests)


@pytest.mark.parametrize("routing", [None, "ROUTING\n\nDomains:\neng: how we build"])
async def test_prompt_is_the_system_prompt_verbatim(routing: str | None):
    prompt = "  Line one.\n\nLine two with trailing space. \n"
    script = Script([[TextPart(SUMMARY)]])
    async with FakeCrystalline(token=TOKEN, instructions=routing) as fake:
        take(fake)
        await run(fake, script, prompt=prompt)
    # The routing block goes beside it, as instructions.
    instructions = script.infos[0].instructions
    if routing is None:
        assert not instructions
    else:
        assert instructions is not None and routing in instructions
    first = script.seen[0][0]
    assert isinstance(first, ModelRequest)
    assert first.parts[0] == SystemPromptPart(
        prompt, timestamp=first.parts[0].timestamp
    )
    assert len(first.parts) == 1


async def test_fresh_toolset_per_run(fake: FakeCrystalline):
    take(fake)
    first = agent.crystalline_toolset(fake.url, Secret(TOKEN), "eng", Loop.REFLECT, [])
    second = agent.crystalline_toolset(fake.url, Secret(TOKEN), "eng", Loop.REFLECT, [])
    assert first is not second
    assert first.wrapped is not second.wrapped
    s = loop_settings()
    for toolset in (first, second):
        script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
        result = await agent.run_agent(
            script.model, toolset, "p", s, Loop.REFLECT, meter=Meter()
        )
        assert result.ended.kind is EndKind.EXITED_OK
    # The fake's MCP 2.3 server is stateless (no mcp-session-id): one `server/discover` per session.
    opened = [m for _, m, _ in fake.mcp_requests if m == "server/discover"]
    assert len(opened) == 2, fake.mcp_requests


def test_toolset_does_not_show_the_token():
    toolset = agent.crystalline_toolset(
        "https://crystalline.test", Secret(TOKEN), "eng", Loop.REFLECT, []
    )
    assert TOKEN not in repr(toolset)
    assert TOKEN not in repr(toolset.wrapped)


# --- the session flags and the end ----------------------------------------


async def test_session_flags_reflect_wrote_and_read(fake: FakeCrystalline):
    take(fake)
    script = Script(
        [
            [call("reflect", domain="eng")],
            [call("write_reflection", domain="eng", content="x")],
            [TextPart(SUMMARY)],
        ]
    )
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_OK
    assert result.session.wrote is True
    assert result.session.read_queue is True
    assert result.session.succeeded is True
    assert result.session.max_turns is False
    assert result.last_text == SUMMARY


async def test_session_flags_read_only(fake: FakeCrystalline):
    take(fake)
    script = Script([[call("read_reflection", domain="eng")], [TextPart(SUMMARY)]])
    result = await run(fake, script)
    assert result.session.wrote is False
    assert result.session.read_queue is False


async def test_session_flags_evolve_queue(fake: FakeCrystalline):
    take(fake, loop=Loop.EVOLVE)
    script = Script([[call("evolve_engrams", domain="eng")], [TextPart(SUMMARY)]])
    result = await run(fake, script, loop=Loop.EVOLVE)
    assert result.session.read_queue is True
    assert result.session.wrote is False


async def test_reflect_is_no_queue_read_for_evolve(fake: FakeCrystalline):
    take(fake, loop=Loop.EVOLVE)
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    result = await run(fake, script, loop=Loop.EVOLVE)
    assert result.session.read_queue is False


async def test_failed_write_still_counts_as_written(fake: FakeCrystalline):
    take(fake)

    def refuse(_args: dict[str, object]) -> str:
        raise ValueError("refused")

    fake.tool_overrides["write_engram"] = refuse
    script = Script([[call("write_engram", domain="eng")], [TextPart(SUMMARY)]])
    result = await run(fake, script)
    assert result.session.wrote is True


async def test_repeated_tool_errors_do_not_end_the_run(fake: FakeCrystalline):
    take(fake)

    def refuse(_args: dict[str, object]) -> str:
        raise ValueError("checksum conflict")

    fake.tool_overrides["write_engram"] = refuse
    script = Script([[call("write_engram", domain="eng")]] * 4 + [[TextPart(SUMMARY)]])
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_OK
    assert result.session.wrote is True
    assert result.session.succeeded is True
    assert len(script.infos) == 5


async def test_repeated_forbidden_tool_calls_do_not_end_the_run(fake: FakeCrystalline):
    take(fake)
    script = Script(
        [[call("share_changes", domain="eng")]] * 3
        + [[call("no_such_tool")]] * 3
        + [[TextPart(SUMMARY)]]
    )
    result = await run(fake, script, disallowed=["share_changes"])
    assert result.ended.kind is EndKind.EXITED_OK
    assert all(tool != "share_changes" for _, _, tool in fake.mcp_requests)


async def test_failing_tool_until_the_limit_is_max_turns(fake: FakeCrystalline):
    take(fake)

    def refuse(_args: dict[str, object]) -> str:
        raise ValueError("refused")

    fake.tool_overrides["write_engram"] = refuse
    script = Script([[call("write_engram", domain="eng")]])
    result = await run(fake, script, settings=loop_settings(max_turns=3))
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert result.session.max_turns is True
    assert result.session.wrote is True


async def test_request_limit_maps_to_max_turns(fake: FakeCrystalline):
    take(fake)
    script = Script([[call("read_reflection", domain="eng")]])
    result = await run(fake, script, settings=loop_settings(max_turns=2))
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert result.session.max_turns is True
    assert result.session.succeeded is False
    assert len(script.infos) == 2


async def test_model_error_is_exited_error(fake: FakeCrystalline):
    take(fake)
    throttled = ModelHTTPError(
        status_code=429,
        model_name="m",
        body={"message": "ThrottlingException: Too many requests"},
    )
    script = Script([[call("write_engram", domain="eng")], throttled])
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert result.session.max_turns is False
    assert result.session.wrote is True
    assert result.session.succeeded is False
    assert "429" in result.ended.detail


async def test_a_run_that_returned_succeeded_whatever_its_text(fake: FakeCrystalline):
    # run.rs:898: `succeeded` is Claude Code's `success` result, whatever its text (D4).
    # Read the queue, wrote nothing, ended with empty text: it found nothing to do.
    take(fake)
    script = Script([[call("reflect", domain="eng")], [TextPart("  \n ")]])
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_OK
    assert result.session.succeeded is True
    outcome, _, kind = judge(result.ended, None, 20, result.session)
    assert (outcome, kind) == ("done", None)


async def test_written_then_empty_text_is_deterministic(fake: FakeCrystalline):
    take(fake)
    script = Script([[call("write_engram", domain="eng")], [TextPart(" ")]])
    result = await run(fake, script)
    assert result.session.succeeded is True and result.session.wrote is True
    outcome, text, kind = judge(result.ended, None, 20, result.session)
    assert (outcome, kind) == ("failed", "deterministic")
    assert text == NO_SUMMARY_AFTER_WRITES


async def test_a_response_with_no_parts_is_a_transient_failure(fake: FakeCrystalline):
    # Not a run that returned: Pydantic AI asks once more for an output (output retries,
    # default 1), then raises OutputRetriesExceeded, so the run ends EXITED_ERROR.
    take(fake)
    script = Script([[call("reflect", domain="eng")], [], []])
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert "OutputRetriesExceeded" in result.ended.detail
    assert len(script.infos) == 3
    assert result.session.succeeded is False and result.session.max_turns is False
    outcome, _, kind = judge(result.ended, None, 20, result.session)
    assert (outcome, kind) == ("failed", "transient")


async def test_last_text_after_an_error_is_the_last_model_text(fake: FakeCrystalline):
    take(fake)
    script = Script(
        [
            [TextPart("Looking at the queue."), call("reflect", domain="eng")],
            RuntimeError("boom"),
        ]
    )
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert result.last_text == "Looking at the queue."
    assert result.session.read_queue is True


async def test_run_agent_reraises_cancellation(fake: FakeCrystalline):
    import asyncio

    take(fake)
    started = asyncio.Event()

    async def slow(_messages: list[ModelMessage], _info: AgentInfo) -> ModelResponse:
        started.set()
        await asyncio.sleep(60)
        raise AssertionError("not reached")

    toolset = agent.crystalline_toolset(
        fake.url, Secret(TOKEN), "eng", Loop.REFLECT, []
    )
    task = asyncio.create_task(
        agent.run_agent(
            FunctionModel(slow),
            toolset,
            "p",
            loop_settings(),
            Loop.REFLECT,
            meter=Meter(),
        )
    )
    await started.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


async def test_cancelling_during_a_tool_call_leaves_nothing_behind(
    fake: FakeCrystalline,
):
    """The MCP client lives in tasks of its own: a cancelled run ends them and its request."""
    import asyncio

    take(fake)
    fake.mcp_delays["tools/call"] = None
    script = Script([[call("reflect", domain="eng")]])
    before = asyncio.all_tasks()
    task = asyncio.create_task(run(fake, script))
    async with asyncio.timeout(10):
        while not any(method == "tools/call" for _, method, _ in fake.mcp_requests):
            await asyncio.sleep(0.01)
    task.cancel()
    # Well inside STOP_GRACE_S (5 s), so a stop never waits for a tool that does not answer.
    async with asyncio.timeout(3):
        with pytest.raises(asyncio.CancelledError):
            await task
        # The server's side of the hung request ends too, once the client left.
        while asyncio.all_tasks() - before:
            await asyncio.sleep(0.01)
    assert len(script.infos) == 1


async def test_cancellation_survives_a_failing_cleanup(fake: FakeCrystalline):
    import asyncio

    from pydantic_ai.toolsets import WrapperToolset

    class FailingExit(WrapperToolset[None]):
        async def __aexit__(self, *args: object) -> bool | None:
            await super().__aexit__(*args)
            raise RuntimeError("cleanup failed")

    take(fake)
    started = asyncio.Event()

    async def slow(_messages: list[ModelMessage], _info: AgentInfo) -> ModelResponse:
        started.set()
        await asyncio.sleep(60)
        raise AssertionError("not reached")

    inner = agent.crystalline_toolset(fake.url, Secret(TOKEN), "eng", Loop.REFLECT, [])
    task = asyncio.create_task(
        agent.run_agent(
            FunctionModel(slow),
            FailingExit(inner),
            "p",
            loop_settings(),
            Loop.REFLECT,
            meter=Meter(),
        )
    )
    await started.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


# --- the cost cap ---------------------------------------------------------


async def test_cost_cap_stops_run(fake: FakeCrystalline):
    # genai-prices' price for the known model: $2.20 per Mtok in, so 1000 tokens cost more
    # than the cap.
    take(fake)
    s = loop_settings(model_id=KNOWN_MODEL, max_cost_usd=0.000002)
    script = Script(
        [[call("read_reflection", domain="eng")]],
        usage=RequestUsage(input_tokens=1000),
    )
    result = await run(fake, script, settings=s)
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert result.session.max_turns is False
    assert len(script.infos) == 1
    assert "cost" in result.ended.detail.lower()


async def test_cost_cap_with_unknown_model_uses_own_prices(fake: FakeCrystalline):
    take(fake)
    s = loop_settings(
        model_id=UNKNOWN_MODEL,
        max_cost_usd=0.0025,
        price_in_per_mtok=1.0,
        price_out_per_mtok=1.0,
    )
    script = Script(
        [[call("read_reflection", domain="eng")]],
        usage=RequestUsage(input_tokens=1000),
    )
    result = await run(fake, script, settings=s)
    # $0.001 per response: the third response reaches $0.0025.
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert result.session.max_turns is False
    assert len(script.infos) == 3


async def test_cost_cap_prices_each_response_alone(fake: FakeCrystalline):
    # Bedrock's Haiku 5.5 costs 5x above 100k input tokens per request. Two 60k responses are
    # priced at the base rate ($0.0066 each), not as one 120k usage ($0.066).
    take(fake)
    s = loop_settings(model_id="eu.anthropic.claude-haiku-5-5", max_cost_usd=0.02)
    script = Script(
        [[call("read_reflection", domain="eng")]] * 2 + [[TextPart(SUMMARY)]],
        usage=RequestUsage(input_tokens=60_000),
    )
    result = await run(fake, script, settings=s)
    assert result.ended.kind is EndKind.EXITED_OK, result.ended
    assert len(script.infos) == 3


async def test_no_cap_no_cost_check(fake: FakeCrystalline):
    take(fake)
    script = Script(
        [[call("read_reflection", domain="eng")], [TextPart(SUMMARY)]],
        usage=RequestUsage(input_tokens=10_000_000),
    )
    result = await run(fake, script)
    assert result.ended.kind is EndKind.EXITED_OK


def pricing_fails(monkeypatch: pytest.MonkeyPatch) -> None:
    def broken(_self: Price, _usage: object) -> Decimal:
        raise RuntimeError("the price data is broken")

    monkeypatch.setattr(Price, "cost", broken)


async def test_an_error_while_pricing_ends_no_run_without_a_cap(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    pricing_fails(monkeypatch)
    take(fake)
    meter = Meter()
    script = Script(
        [[call("read_reflection", domain="eng")], [TextPart(SUMMARY)]],
        usage=RequestUsage(input_tokens=1000, output_tokens=10),
    )
    s = loop_settings(model_id=KNOWN_MODEL)
    result = await run(fake, script, settings=s, meter=meter)
    assert result.ended.kind is EndKind.EXITED_OK
    assert meter.cost_error == "pricing failed (RuntimeError)"
    assert (meter.requests, meter.input_tokens, meter.output_tokens) == (2, 2000, 20)


async def test_an_error_while_pricing_ends_a_run_with_a_cap(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    pricing_fails(monkeypatch)
    take(fake)
    meter = Meter()
    script = Script([[call("read_reflection", domain="eng")], [TextPart(SUMMARY)]])
    s = loop_settings(model_id=KNOWN_MODEL, max_cost_usd=5.0)
    result = await run(fake, script, settings=s, meter=meter)
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert "the price data is broken" in result.ended.detail
    assert meter.requests == 1
    assert meter.cost_error == "pricing failed (RuntimeError)"


async def test_a_price_lookup_that_fails_ends_no_run_without_a_cap(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    def broken(*_args: object) -> Price:
        raise RuntimeError("the price data is broken")

    monkeypatch.setattr(agent.pricing, "price_for", broken)
    take(fake)
    meter = Meter()
    result = await run(fake, Script([[TextPart(SUMMARY)]]), meter=meter)
    assert result.ended.kind is EndKind.EXITED_OK
    assert meter.requests == 1
    assert meter.cost_error == "pricing failed (RuntimeError)"


# --- the model ------------------------------------------------------------


def test_usage_limits():
    limits = agent.usage_limits(loop_settings(max_turns=7))
    assert limits.request_limit == 7
    assert limits.cost_limit is None


def test_bedrock_auth_modes(monkeypatch: pytest.MonkeyPatch):
    monkeypatch.delenv("AWS_BEARER_TOKEN_BEDROCK", raising=False)
    # A key is only sent over TLS, so not the closed port of conftest.py; `hold` below stops
    # the request before it leaves.
    monkeypatch.delenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME")
    monkeypatch.delenv("AWS_ENDPOINT_URL")
    chain = agent.bedrock_model(KNOWN_MODEL, "eu-central-1", None)
    assert isinstance(chain, BedrockConverseModel)
    assert chain.model_name == KNOWN_MODEL
    assert chain.client.meta.config.signature_version != "bearer"  # pyright: ignore[reportUnknownMemberType]
    assert chain.client.meta.region_name == "eu-central-1"  # pyright: ignore[reportUnknownMemberType]

    key = "bedrock-key-sekrit"
    keyed = agent.bedrock_model(KNOWN_MODEL, "eu-central-1", Secret(key))
    assert keyed.client.meta.config.signature_version == "bearer"  # pyright: ignore[reportUnknownMemberType]
    # The header the request would carry, read just before it is sent.
    sent: dict[str, str] = {}

    class Held(Exception):
        pass

    def hold(request: Any, **_kw: Any) -> None:
        for name, value in request.headers.items():
            sent[name] = value.decode() if isinstance(value, bytes) else value
        raise Held

    keyed.client.meta.events.register("before-send.bedrock-runtime.Converse", hold)  # pyright: ignore[reportUnknownMemberType]
    with pytest.raises(Held):
        keyed.client.converse(  # pyright: ignore[reportUnknownMemberType]
            modelId=KNOWN_MODEL,
            messages=[{"role": "user", "content": [{"text": "."}]}],
        )
    assert sent["Authorization"] == f"Bearer {key}"
    for model in (chain, keyed):
        assert key not in repr(model)
        assert key not in repr(model._provider)  # pyright: ignore[reportPrivateUsage]
        assert model.settings is not None
        assert model.settings.get("cache") is True


# --- outbound calls -------------------------------------------------------


def test_no_outbound_besides_bedrock_and_crystalline():
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("PYDANTIC_AI_NO_VERSION_CHECK", "PYDANTIC_AI_NO_BANNER")
    }
    code = (
        "import os, sys\n"
        "import reverie.agent\n"
        "assert 'pydantic_ai' in sys.modules\n"
        "print(os.environ.get('PYDANTIC_AI_NO_VERSION_CHECK'),"
        " os.environ.get('PYDANTIC_AI_NO_BANNER'))\n"
    )
    out = subprocess.run(
        [sys.executable, "-c", code],
        env=env,
        cwd=Path(__file__).parent.parent,
        capture_output=True,
        text=True,
        check=True,
    )
    assert out.stdout.strip() == "1 1"


async def test_no_price_update_fetch(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    import genai_prices
    import pydantic_ai.prices

    def forbidden(*_a: object, **_k: object) -> None:
        raise AssertionError("prices must not be fetched")

    monkeypatch.setattr(pydantic_ai.prices, "update_in_background", forbidden)
    monkeypatch.setattr(genai_prices.UpdatePrices, "start", forbidden)
    take(fake)
    s = loop_settings(model_id=KNOWN_MODEL, max_cost_usd=100.0)
    script = Script(
        [[call("reflect", domain="eng")], [TextPart(SUMMARY)]],
        usage=RequestUsage(input_tokens=1000),
    )
    result = await run(fake, script, settings=s)
    assert result.ended.kind is EndKind.EXITED_OK


# --- the start check ------------------------------------------------------


async def test_check_server_tools_passes_with_skills(fake: FakeCrystalline):
    await agent.check_server_tools(fake.url, Secret(TOKEN))
    for headers, _, _ in fake.mcp_requests:
        assert RUN_DOMAIN_HEADER.lower() not in headers
        assert RUN_LOOP_HEADER.lower() not in headers


async def test_check_server_tools_refuses_without_skills():
    from reverie.config import StartupError

    async with FakeCrystalline(token=TOKEN, serve_skills=False) as f:
        with pytest.raises(StartupError) as e:
            await agent.check_server_tools(f.url, Secret(TOKEN))
    assert "skills" in str(e.value)


async def test_a_slow_handshake_is_waited_for(fake: FakeCrystalline):
    # `server/discover` is what the client sends first; its answer comes late, not never.
    fake.mcp_delays["server/discover"] = 0.3
    await agent.check_server_tools(fake.url, Secret(TOKEN))
    assert next(m for _, m, _ in fake.mcp_requests) == "server/discover"


def test_both_sessions_wait_longer_than_the_librarys_five_seconds(
    monkeypatch: pytest.MonkeyPatch,
):
    assert agent.MCP_INIT_LIMIT_S == 60
    seen: list[object] = []
    real = agent.MCPToolset

    def keep(*args: Any, **kwargs: Any) -> Any:
        seen.append(kwargs.get("init_timeout"))
        return real(*args, **kwargs)

    class Toolset:
        def __class_getitem__(cls, _t: object) -> Any:
            return keep

    monkeypatch.setattr(agent, "MCPToolset", Toolset)
    agent.crystalline_toolset("http://x", Secret(TOKEN), "eng", Loop.REFLECT, [])
    agent.server_toolset("http://x", Secret(TOKEN), agent.SessionWatch())
    assert seen == [60, 60]


async def test_a_handshake_that_never_ends_is_refused_with_its_limit(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    from reverie.config import StartupError

    monkeypatch.setattr(agent, "MCP_INIT_LIMIT_S", 0.2)
    fake.mcp_delays["server/discover"] = None
    with pytest.raises(StartupError) as e:
        await agent.check_server_tools(fake.url, Secret(TOKEN))
    text = str(e.value)
    assert "did not answer the MCP handshake within 0.2 s" in text
    assert "Failed to initialize" not in text


async def test_a_run_whose_handshake_never_ends_says_so(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    monkeypatch.setattr(agent, "MCP_INIT_LIMIT_S", 0.2)
    take(fake)
    fake.mcp_delays["server/discover"] = None
    result = await run(fake, Script([[TextPart(SUMMARY)]]))
    assert result.ended.kind is EndKind.BROKEN
    assert "did not answer the MCP handshake within 0.2 s" in result.ended.detail


async def test_a_tool_call_without_an_answer_ends_at_the_read_limit(
    fake: FakeCrystalline,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
):
    """The session's read limit is the only one: FastMCP's HTTP client has none since 4.2.10."""
    limits: list[float] = []
    real = agent.MCPToolset

    def shorter(*args: Any, **kwargs: Any) -> Any:
        ours: Any = real(*args, **kwargs)
        limits.append(ours.client._session_kwargs["read_timeout_seconds"])
        return real(*args, **kwargs, read_timeout=0.3)

    class Toolset:
        def __class_getitem__(cls, _t: object) -> Any:
            return shorter

    monkeypatch.setattr(agent, "MCPToolset", Toolset)
    take(fake)
    fake.mcp_delays["tools/call"] = None
    script = Script([[call("reflect", domain="eng")], [TextPart(SUMMARY)]])
    result = await run(fake, script)
    assert limits == [300]
    # The model is told, and the run goes on.
    assert result.ended.kind is EndKind.EXITED_OK
    assert "reflect failed: there was no answer in time" in capsys.readouterr().out


async def test_check_server_tools_unreachable_is_startup_error():
    from reverie.config import StartupError

    with pytest.raises(StartupError) as e:
        await agent.check_server_tools("http://127.0.0.1:9", Secret(TOKEN))
    assert TOKEN not in str(e.value)


async def test_bedrock_request_caches_verbatim_prompt_and_tools(
    fake: FakeCrystalline, monkeypatch: pytest.MonkeyPatch
):
    """What Bedrock would receive, read from a real boto3 client before it sends.

    Without `max_tokens` Pydantic AI streams behind the scenes (`ConverseStream`,
    pydantic_ai/models/bedrock.py:1450); the stub refuses the call after its parameters are kept.
    """
    import boto3
    from botocore.stub import Stubber
    from pydantic_ai.models import override_allow_model_requests
    from pydantic_ai.providers.bedrock import BedrockProvider

    client = boto3.client(  # pyright: ignore[reportUnknownMemberType]
        "bedrock-runtime",
        region_name="eu-central-1",
        aws_access_key_id="x",
        aws_secret_access_key="x",
    )
    sent: list[dict[str, Any]] = []

    def keep(params: dict[str, Any], **_kw: object) -> None:
        sent.append(params)

    client.meta.events.register(
        "provide-client-params.bedrock-runtime.ConverseStream", keep
    )
    stub = Stubber(client)
    stub.add_client_error("converse_stream", "ThrottlingException", "stubbed")
    monkeypatch.setattr(
        agent, "BedrockProvider", lambda **_kw: BedrockProvider(bedrock_client=client)
    )
    model = agent.bedrock_model(KNOWN_MODEL, "eu-central-1", None)
    take(fake)
    prompt = "  The server's prompt.\n\nKept as it is. \n"
    toolset = agent.crystalline_toolset(
        fake.url, Secret(TOKEN), "eng", Loop.REFLECT, []
    )
    with stub, override_allow_model_requests(True):
        result = await agent.run_agent(
            model, toolset, prompt, loop_settings(), Loop.REFLECT, meter=Meter()
        )
    assert result.ended.kind is EndKind.EXITED_ERROR
    assert sent, result.ended
    params = sent[0]
    assert params["modelId"] == KNOWN_MODEL
    system = params["system"]
    assert system[0] == {"text": prompt}
    assert "cachePoint" in system[1]
    tools = params["toolConfig"]["tools"]
    assert "cachePoint" in tools[-1]
    assert {t["toolSpec"]["name"] for t in tools if "toolSpec" in t} == set(TOOLS)
    assert params["messages"] == [{"role": "user", "content": [{"text": "."}]}]
