"""The agent of a run (design D5): Claude on Amazon Bedrock over Crystalline's MCP tools only.

Names read in the installed source of pydantic-ai-slim 2.84.0 (site-packages paths):

- `pydantic_ai/mcp.py:952` `MCPToolset`; `:1149` its `__init__(client, *, id=..., headers=...)`
  (`headers` at `:1181`, `include_instructions=False` at `:1162`); `:1458` `instructions`, what the
  server sent, gone once the session closed; `:1773` `list_tools()`. A toolset keeps using a
  session the server dropped (pydantic-ai issue #13456), so a run builds a fresh one.
- `pydantic_ai/mcp.py:1757` `get_instructions`: with `include_instructions=True` (reflect only)
  the server's instructions become an instruction part. `toolsets/wrapper.py:49` passes a wrapped
  toolset's instructions on, so `filtered` and `LoggedCalls` need nothing of their own. The part
  is sent in a `<pyai:context id="toolset:crystalline">` element with one sentence of the
  library's behind it (`messages.py:4041`). An empty one is not sent at all.
- `pydantic_ai/toolsets/abstract.py:332` `AbstractToolset.filtered(filter_func)`, `filter_func(ctx,
  tool_def)`; no `prefixed`, so tool names stay Crystalline's.
- `pydantic_ai/models/bedrock.py:947` `BedrockConverseModel(model_name, *, provider, settings)`;
  `:814` `BedrockModelSettings`; `:1964` a `SystemPromptPart` becomes a system block as it is;
  `:1943` a conversation without messages gets a synthetic user turn `.`, with instructions or
  without, so the server's prompt is the system prompt and nothing of ours is added; `:1937` the
  instructions are system blocks after the system prompt; `:2252` one cache point goes after the
  last of them, or after the system prompt when there are none.
- `Agent(system_prompt=...)`, not `instructions=`: instructions are stripped of leading and
  trailing whitespace (`pydantic_ai/_instructions.py:296`), a system prompt is kept verbatim.
- `pydantic_ai/providers/bedrock.py:951` `BedrockProvider(region_name=..., api_key=...)`; `:991`
  without `api_key` it still reads `AWS_BEARER_TOKEN_BEDROCK`, and only without either does it use
  the credential chain.
- `pydantic_ai/settings.py:761` `ModelSettings.cache` (`True`: cache points after the tool
  definitions, the instructions and the messages).
- `pydantic_ai/usage.py:560` `UsageLimits`, `:578` `request_limit`; its `cost_limit` only warns
  when genai-prices has no price, so the cost cap is ours (`CostCapReached`).
- `pydantic_ai/_agent_graph.py:9436` `capture_run_messages()` (keeps the messages when the run
  raises); `pydantic_ai/agent/abstract.py:2586` `Agent.is_call_tools_node` (the node after each model
  response, before its tools run).
- `pydantic_ai/exceptions.py:594` `UsageLimitExceeded`; `:896` `ModelConnectionError`; `:141`
  `ToolFailed` (with `tool_error_behavior="failed"`, a tool error uses no retry); `:673`
  `ToolRetriesExceeded`, raised by `pydantic_ai/tool_manager.py:741` once a tool's retries (also
  for an unknown tool name, `:1109`) reach `Agent(retries={"tools": n})`
  (`pydantic_ai/agent/abstract.py:121` `AgentRetries`; the default is 1).
- `pydantic_ai/models/function.py:58` `FunctionModel`; `pydantic_ai/models/__init__.py:4385`
  `ALLOW_MODEL_REQUESTS` (tests only).
"""

import asyncio
import os
import time
from collections.abc import Generator
from contextlib import AsyncExitStack
from dataclasses import dataclass, field, replace
from decimal import Decimal
from typing import Any, Self, cast

import httpx2
from botocore.exceptions import (  # pyright: ignore[reportMissingTypeStubs]
    ReadTimeoutError,
)
from fastmcp.exceptions import McpError
from mcp_types import CONNECTION_CLOSED, INVALID_PARAMS, REQUEST_TIMEOUT
from pydantic_ai import Agent, capture_run_messages
from pydantic_ai.exceptions import ToolFailed, UsageLimitExceeded
from pydantic_ai.mcp import MCPToolset
from pydantic_ai.messages import ModelMessage, ModelResponse, TextPart, ToolCallPart
from pydantic_ai.models import Model
from pydantic_ai.models.bedrock import BedrockConverseModel, BedrockModelSettings
from pydantic_ai.providers.bedrock import BedrockProvider
from pydantic_ai.tools import RunContext, ToolDefinition
from pydantic_ai.toolsets import AbstractToolset, WrapperToolset
from pydantic_ai.toolsets.abstract import ToolsetTool
from pydantic_ai.usage import RequestUsage, UsageLimits

from reverie import log, pricing
from reverie.bedrock import model_failure
from reverie.config import LoopSettings, StartupError
from reverie.contract import (
    HEADLESS_READ_TOOLS,
    RUN_DOMAIN_HEADER,
    RUN_LOOP_HEADER,
    Loop,
    queue_tool,
    run_domain_header,
)
from reverie.ctl import REQUEST_ID_HEADER, answered_id, new_request_id
from reverie.failure import Failure, chain, connection, leaf, status_reason
from reverie.judge import Ended, EndKind, Session
from reverie.log import Secret, redact

TOOLSET_ID = "crystalline"

# How long a server may take for the MCP handshake; the library's own default is 5 s
# (pydantic_ai/mcp.py:1322). A server with many domains on a database over the network can need
# longer. FastMCP opens with `server/discover` and, after 10 s without an answer, sends
# `initialize` beside it.
MCP_INIT_LIMIT_S = 60


# A Bedrock request. The read limit counts between two pieces of a streamed answer (every Claude
# model whose maximum output Pydantic AI knows), but over the whole answer when it is not streamed,
# so it stays at five minutes: a shorter one could cut a long answer. It is waited for once.
BEDROCK_READ_LIMIT_S = 300.0
BEDROCK_CONNECT_LIMIT_S = 15.0
# A model request without its whole answer for this long is logged once.
MODEL_SLOW_S = 60


def _mcp_url(server_url: str) -> str:
    # client.rs: remote_mcp_config (the MCP endpoint is the root of the server URL)
    return f"{server_url.rstrip('/')}/"


def mcp_headers(token: Secret, domain: str, loop: Loop) -> dict[str, str]:
    """The three headers of a run's MCP session (client.rs: remote_mcp_config).

    Callers check `contract.bindable` first (run.py): a server before 0.40.3 does not decode
    the domain.
    """
    return {
        "Authorization": f"Bearer {token.reveal()}",
        RUN_DOMAIN_HEADER: run_domain_header(domain),
        RUN_LOOP_HEADER: loop.value,
    }


class SessionWatch(httpx2.Auth):
    """Sees every HTTP answer of one MCP session, and gives each request an id.

    The MCP client turns a 401 or a gateway's 502 into `Server returned an error response`
    without the status (mcp/client/streamable_http.py:398), so it is kept here. An `Auth` is the
    one hook that needs no HTTP client of our own; it adds no credentials.
    """

    def __init__(self) -> None:
        self.began = time.monotonic()
        self.status: int | None = None
        self.request_id: str | None = None

    def auth_flow(
        self, request: httpx2.Request
    ) -> Generator[httpx2.Request, httpx2.Response]:
        request_id = new_request_id()
        request.headers[REQUEST_ID_HEADER] = request_id
        if request.method != "POST":
            # The legacy session's GET stream, which a server may refuse with 405.
            yield request
            return
        # Until it is answered: the id of the request that may never be.
        self.status, self.request_id = None, request_id
        response = yield request
        if response.status_code >= 400:
            self.status = response.status_code
            self.request_id = answered_id(response, request_id)


# Why a tool call failed: a code and a sentence of ours. The server's own text stays out, because
# it can quote the titles and the text of engrams.
_TOOL_REASONS = {
    "refused": "the server answered with an error",
    "arguments": "the server did not accept the arguments",
    "session": "the MCP session broke",
    "timeout": "there was no answer in time",
    "other": "an unexpected error",
}


def session_failure(e: BaseException, watch: SessionWatch) -> Failure:
    """Why an MCP session could not open or be read."""
    fields: dict[str, Any] = {
        "step": "mcp_connect",
        "elapsed": log.elapsed(watch.began),
    }
    if watch.request_id is not None:
        fields["request_id"] = watch.request_id
    # FastMCP gives a handshake over its limit as a RuntimeError caused by a bare TimeoutError
    # (fastmcp/client/client.py:1022), with a text that names neither the limit nor the time.
    for at, _ in chain(e):
        if isinstance(at, RuntimeError) and type(at.__cause__) is TimeoutError:
            return Failure(
                "the server did not answer the MCP handshake within "
                f"{MCP_INIT_LIMIT_S:g} s",
                {**fields, "cause": "timeout"},
            )
    if watch.status is not None:
        return Failure(
            status_reason(watch.status),
            {**fields, "cause": "http", "http_status": watch.status},
        )
    why = connection(e)
    if why is not None:
        return Failure(
            f"the server could not be reached: {why.reason}", {**why.fields, **fields}
        )
    return Failure(log.error_text(leaf(e)), {**fields, "cause": "other"})


# What the MCP client says of an HTTP status it does not tell (mcp/client/streamable_http.py:426
# and before): the session broke, whatever the code of the error.
_NO_ANSWER = frozenset(
    {"Not Found", "Session terminated", "Server returned an error response"}
)


def _tool_failure(e: Exception, watch: SessionWatch | None) -> Failure:
    """The code of a failed tool call as the reason, and what the transport showed.

    Without a `watch` the MCP client's error alone decides.
    """
    code, fields = "other", dict[str, Any]()
    errors = [at for at, _ in chain(e)]
    said = next((at for at in errors if isinstance(at, McpError)), None)
    why = connection(e)
    if why is not None:
        code = "timeout" if why.fields["cause"] == "timeout" else "session"
        fields = why.fields
    elif watch is not None and watch.status is not None:
        code, fields = "session", {"cause": "http", "http_status": watch.status}
    elif said is not None and said.error.message in _NO_ANSWER:
        code = "session"
    elif said is not None:
        code = {
            INVALID_PARAMS: "arguments",
            REQUEST_TIMEOUT: "timeout",
            CONNECTION_CLOSED: "session",
        }.get(said.error.code, "refused")
    elif isinstance(e, ToolFailed):
        code = "refused"
    if (
        code in ("session", "timeout")
        and watch is not None
        and watch.request_id is not None
    ):
        fields = {**fields, "request_id": watch.request_id}
    return Failure(code, fields)


@dataclass
class LoggedCalls(WrapperToolset[None]):
    """Logs one `tool_call` event per call (design D12): the name, whether it succeeded, how
    long it took and, when it failed, a code for the reason.

    Never the arguments, the result or the error's text, which may hold what the domain holds.
    A call fails when the tool raised (an MCP error result included:
    `tool_error_behavior` turns it into `ToolFailed`).
    """

    loop: Loop
    domain: str
    watch: SessionWatch = field(default_factory=SessionWatch)
    going: int = 0
    """The calls in flight: the model may call several tools at once."""
    mixed: bool = False
    """Whether calls ran beside each other since the last time none did. The watch then holds
    the last answer of any of them, so it says nothing about one."""
    mcp: MCPToolset[None] | None = None
    """The MCP toolset under the wrappers, when its instructions go to the model."""
    routing_chars: int | None = None
    """The size of the routing block the server gave, 0 for none; None when it was not asked
    for or the session never opened. Kept after the session closed."""

    async def __aenter__(self) -> Self:
        await super().__aenter__()
        if self.mcp is not None:
            # The library drops it when the session closes.
            self.routing_chars = len((self.mcp.instructions or "").strip())
        return self

    async def call_tool(
        self,
        name: str,
        tool_args: dict[str, Any],
        ctx: RunContext[None],
        tool: ToolsetTool[None],
    ) -> Any:
        began = time.monotonic()
        self.going += 1
        self.mixed = self.mixed or self.going > 1
        try:
            result = await self.wrapped.call_tool(name, tool_args, ctx, tool)
        except Exception as e:
            why = _tool_failure(e, None if self.mixed else self.watch)
            log.event(
                "tool_call",
                f"{name} failed: {_TOOL_REASONS[why.reason]}",
                level="WARN",
                loop=self.loop.value,
                domain=self.domain,
                tool=name,
                ok=False,
                elapsed=log.elapsed(began),
                reason=why.reason,
                error=type(e).__name__,
                **why.fields,
            )
            raise
        finally:
            self.going -= 1
            self.mixed = self.mixed and self.going > 0
        log.event(
            "tool_call",
            f"called {name}",
            loop=self.loop.value,
            domain=self.domain,
            tool=name,
            ok=True,
            elapsed=log.elapsed(began),
        )
        return result


def server_toolset(
    server_url: str, token: Secret, watch: SessionWatch
) -> MCPToolset[None]:
    """The toolset of the start check: the bearer only, no run headers."""
    return MCPToolset[None](
        _mcp_url(server_url),
        id=TOOLSET_ID,
        headers={"Authorization": f"Bearer {token.reveal()}"},
        auth=watch,
        init_timeout=MCP_INIT_LIMIT_S,
    )


def crystalline_toolset(
    server_url: str, token: Secret, domain: str, loop: Loop, disallowed: list[str]
) -> LoggedCalls:
    """A new MCP toolset for one run, without the tools the server forbids, names unprefixed."""
    forbidden = frozenset(disallowed)
    watch = SessionWatch()
    # The server's routing block: which domains the run may read, and what each is for. An evolve
    # run works on the findings of one domain and does not need it.
    routing = loop is Loop.REFLECT
    mcp = MCPToolset[None](
        _mcp_url(server_url),
        id=TOOLSET_ID,
        headers=mcp_headers(token, domain, loop),
        auth=watch,
        init_timeout=MCP_INIT_LIMIT_S,
        # A tool's error is shown to the model and uses no retry (ToolFailed), as Claude Code
        # shows it and carries on (pydantic_ai/exceptions.py:141, mcp.py:1908).
        tool_error_behavior="failed",
        include_instructions=routing,
    )

    def allowed(_ctx: RunContext[None], tool: ToolDefinition) -> bool:
        return tool.name not in forbidden

    return LoggedCalls(
        mcp.filtered(allowed),
        loop=loop,
        domain=domain,
        watch=watch,
        mcp=mcp if routing else None,
    )


def _no_second_wait(
    caught_exception: Exception | None = None, **_kw: Any
) -> bool | None:
    """botocore's `needs-retry` event: False ends the tries, None leaves it to botocore.

    A request that was sent and never answered would wait the whole read limit again on each
    try, and Bedrock would work out the answer again. Throttling, a 5xx and a connection that
    did not open are still tried again.
    """
    return False if isinstance(caught_exception, ReadTimeoutError) else None


def bedrock_model(
    model_id: str,
    region: str,
    api_key: Secret | None,
    *,
    connect_s: float | None = None,
    read_s: float | None = None,
) -> BedrockConverseModel:
    """Claude on Bedrock: the key when one is given, else the credential chain; caching on.

    Blocks while the credentials are looked up (the Pod Identity agent, the instance's metadata
    service), so call it off the event loop.
    """

    def limit(name: str, ours: float) -> float | None:
        # The provider reads these two variables itself; one that is set stays in force.
        return None if os.environ.get(name) else ours

    provider = BedrockProvider(
        region_name=region,
        # The overloads give a key and the limits no `None`; the provider takes it.
        api_key=cast("Any", None if api_key is None else api_key.reveal()),
        aws_connect_timeout=limit(
            "AWS_CONNECT_TIMEOUT", connect_s or BEDROCK_CONNECT_LIMIT_S
        ),
        aws_read_timeout=limit("AWS_READ_TIMEOUT", read_s or BEDROCK_READ_LIMIT_S),
    )
    events = cast("Any", provider.client).meta.events
    events.register_first("needs-retry.bedrock-runtime", _no_second_wait)
    return BedrockConverseModel(
        model_id, provider=provider, settings=BedrockModelSettings(cache=True)
    )


def usage_limits(s: LoopSettings) -> UsageLimits:
    """The request limit only; the cost cap is checked by `run_agent`."""
    return UsageLimits(request_limit=s.max_turns)


class CostCapReached(Exception):
    """The run's cost reached `max_cost_usd`."""


@dataclass
class AgentResult:
    ended: Ended
    last_text: str | None
    session: Session


def _flags(messages: list[ModelMessage], loop: Loop) -> tuple[bool, bool]:
    """(wrote, read_queue) from every tool call the model made, answered or not (run.rs:884 `writes`)."""
    queue = queue_tool(loop)
    wrote = read_queue = False
    for message in messages:
        if not isinstance(message, ModelResponse):
            continue
        for part in message.parts:
            if isinstance(part, ToolCallPart):
                wrote = wrote or part.tool_name not in HEADLESS_READ_TOOLS
                read_queue = read_queue or part.tool_name == queue
    return wrote, read_queue


def _last_model_text(messages: list[ModelMessage]) -> str | None:
    for message in reversed(messages):
        if not isinstance(message, ModelResponse):
            continue
        texts = [p.content for p in message.parts if isinstance(p, TextPart)]
        if texts:
            return "".join(texts)
    return None


def _price(
    s: LoopSettings, cap: Decimal | None, meter: pricing.Meter
) -> pricing.Price | None:
    """The price of the run's model; only a run with a cap fails when the lookup does."""
    try:
        return pricing.price_for(s.model_id, s)
    except Exception as e:
        if cap is not None:
            raise
        meter.no_price = pricing.pricing_failed(e)
        return None


def _count(
    meter: pricing.Meter,
    usage: RequestUsage,
    price: pricing.Price | None,
    cap: Decimal | None,
) -> None:
    """Add one model response to the meter, and end the run when its cost reached the cap."""
    try:
        meter.add(usage, price)
    except Exception:
        # Without a cap the cost is only for the log, where it is unknown now.
        if cap is not None:
            raise
    if cap is not None and meter.cost >= cap:
        raise CostCapReached(
            f"the run's cost ${meter.cost:.6f} reached its cap of ${cap}"
        )


async def run_agent(
    model: Model,
    toolset: AbstractToolset[None],
    prompt: str,
    s: LoopSettings,
    loop: Loop,
    *,
    meter: pricing.Meter,
    domain: str = "",
    transcript: bool = False,
) -> AgentResult:
    """One agent run. Never raises, except `asyncio.CancelledError`, which the caller maps.

    Each model response is added to `meter`, which the caller reads however the run ended.

    With `transcript`, each model response is logged as one `transcript` event (design D12):
    its text, redacted, and the names of the tools it called.
    """
    cap = Decimal(str(s.max_cost_usd)) if s.max_cost_usd is not None else None
    price = _price(s, cap, meter)
    if cap is not None and price is None:
        return _broken(f"no price is known for the model {s.model_id!r}")

    # Every exception below is caught on purpose: `run_agent` never raises (`BaseException`s,
    # `asyncio.CancelledError` among them, pass through).
    try:
        agent = Agent(
            model,
            deps_type=type(None),
            system_prompt=prompt,
            toolsets=[toolset],
            # A refused, unknown or badly called tool goes back to the model, as in Claude
            # Code, and never ends the run: the request limit bounds it first.
            retries={"tools": s.max_turns},
        )
    except Exception as e:  # noqa: BLE001
        return _broken(log.error_text(e))

    messages: list[ModelMessage] = []
    output: str | None = None
    ended: Ended | None = None
    max_turns = False
    try:
        async with AsyncExitStack() as stack:
            try:
                # Open the MCP session before the run, so a session that cannot open is BROKEN.
                await stack.enter_async_context(toolset)
            except Exception as e:  # noqa: BLE001
                watch = (
                    toolset.watch
                    if isinstance(toolset, LoggedCalls)
                    else SessionWatch()
                )
                why = session_failure(e, watch)
                return _broken(why.reason, why.fields)
            with capture_run_messages() as messages:
                try:
                    async with (
                        _SlowNote(loop, domain) as slow,
                        agent.iter(usage_limits=usage_limits(s)) as run,
                    ):
                        async for node in run:
                            # A node is given before it runs: this one asks the model.
                            slow.watch(Agent.is_model_request_node(node))
                            # After each model response, before its tools run.
                            if not Agent.is_call_tools_node(node):
                                continue
                            if transcript:
                                _log_response(node.model_response, loop, domain)
                            _count(meter, node.model_response.usage, price, cap)
                    result = run.result
                    output = result.output if result is not None else None
                    ended = Ended(EndKind.EXITED_OK)
                except UsageLimitExceeded as e:
                    # Only the request limit is set (usage_limits), so this is the turn limit.
                    max_turns = True
                    ended = Ended(EndKind.EXITED_ERROR, log.error_text(e))
                except Exception as e:  # noqa: BLE001
                    # The model, the toolset, CostCapReached: never the turn limit.
                    _reraise_if_cancelled(e)
                    ended = _ended_by(e)
    except Exception as e:  # noqa: BLE001
        # Closing the MCP session failed; the run's own end stands.
        _reraise_if_cancelled(e)
        if ended is None:
            ended = _ended_by(e)
    assert ended is not None

    finish = next(
        (m.finish_reason for m in reversed(messages) if isinstance(m, ModelResponse)),
        None,
    )
    if finish is not None:
        ended = replace(ended, fields={**ended.fields, "finish_reason": finish})
    wrote, read_queue = _flags(messages, loop)
    # run.rs:898: success is Claude Code's `success` result, whatever its text (D4).
    succeeded = ended.kind is EndKind.EXITED_OK
    last_text = output if output else _last_model_text(messages)
    return AgentResult(
        ended=ended,
        last_text=last_text,
        session=Session(
            succeeded=succeeded, wrote=wrote, read_queue=read_queue, max_turns=max_turns
        ),
    )


class _SlowNote:
    """Logs `model_slow` once for each model request that takes longer than MODEL_SLOW_S."""

    def __init__(self, loop: Loop, domain: str) -> None:
        self._loop = loop
        self._domain = domain
        self._timer: asyncio.TimerHandle | None = None

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_exc: object) -> None:
        self.watch(False)

    def watch(self, asking: bool) -> None:
        """Stop the clock of the last step, and start one when a request begins."""
        if self._timer is not None:
            self._timer.cancel()
        self._timer = (
            asyncio.get_running_loop().call_later(MODEL_SLOW_S, self._tell)
            if asking
            else None
        )

    def _tell(self) -> None:
        log.event(
            "model_slow",
            f"no complete answer from the model for {MODEL_SLOW_S} s on {self._domain}, "
            "still waiting",
            level="WARN",
            loop=self._loop.value,
            domain=self._domain,
            seconds=MODEL_SLOW_S,
        )


def _log_response(response: ModelResponse, loop: Loop, domain: str) -> None:
    text = "".join(p.content for p in response.parts if isinstance(p, TextPart))
    tools = [p.tool_name for p in response.parts if isinstance(p, ToolCallPart)]
    log.event(
        "transcript",
        "the model answered",
        loop=loop.value,
        domain=domain,
        text=redact(text),
        tool_calls=tools,
    )


def _reraise_if_cancelled(e: Exception) -> None:
    """A cleanup that raised while a cancellation unwound must not swallow the cancellation."""
    task = asyncio.current_task()
    if task is not None and task.cancelling():
        raise asyncio.CancelledError from e


def _ended_by(e: Exception) -> Ended:
    """The end of a run whose model, toolset or cost cap raised.

    Bedrock's own error is told by its code and sentence: Pydantic AI's text holds the whole
    response, every header included.
    """
    why = model_failure(e)
    if why is None:
        return Ended(EndKind.EXITED_ERROR, log.error_text(e))
    return Ended(EndKind.EXITED_ERROR, why.reason, why.fields)


def _broken(detail: str, fields: dict[str, Any] | None = None) -> AgentResult:
    return AgentResult(
        ended=Ended(EndKind.BROKEN, detail, fields or {}),
        last_text=None,
        session=Session(
            succeeded=False, wrote=False, read_queue=False, max_turns=False
        ),
    )


async def check_server_tools(server_url: str, token: Secret) -> None:
    """Raise `StartupError` unless the server's MCP endpoint serves the `skills` tool.

    The session carries the bearer only, no run headers: it holds no lease.
    """
    url = _mcp_url(server_url)
    watch = SessionWatch()
    mcp = server_toolset(server_url, token, watch)
    try:
        async with mcp:
            tools = await mcp.list_tools()
    except Exception as e:  # noqa: BLE001 (any failure to read the tools refuses the start)
        why = session_failure(e, watch)
        raise StartupError(
            f"the MCP endpoint {url} could not be read: {why.reason}", **why.fields
        ) from None
    if not any(t.name == "skills" for t in tools):
        raise StartupError(
            f"the MCP endpoint {url} serves no `skills` tool; this Crystalline is too old "
            "or not set up for agents of the loops"
        )
