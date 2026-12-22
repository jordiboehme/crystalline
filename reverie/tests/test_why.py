"""A step that failed at Crystalline says why: the control calls and the MCP session."""

import asyncio
from collections.abc import Callable
from typing import Any

import httpx2
import pytest
from pydantic_ai.exceptions import ToolFailed
from pydantic_ai.toolsets import FunctionToolset, WrapperToolset

from reverie import agent, log
from reverie.config import StartupError
from reverie.contract import Loop
from reverie.ctl import CtlClient, CtlError, CtlRefused, CtlUnreachable
from reverie.log import Secret
from tests.fakes.crystalline import FakeCrystalline
from tests.test_failure import hang_up, listening, silent
from tests.test_main import closed_port
from tests.test_run import SUMMARY, TOKEN, Script, call, events, go

type Handler = Callable[[httpx2.Request], httpx2.Response]


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    yield
    log.clear_secrets()


# --- the control calls --------------------------------------------------------


async def failed_verb(url: str, http: httpx2.AsyncClient) -> CtlError:
    with pytest.raises(CtlError) as e:
        await CtlClient(url, Secret(TOKEN), http).status(Loop.REFLECT)
    return e.value


async def test_a_control_call_names_its_cause() -> None:
    async with httpx2.AsyncClient(timeout=0.2) as http:
        refused = await failed_verb(f"http://127.0.0.1:{closed_port()}", http)
        async with listening(hang_up) as at:
            closed = await failed_verb(f"http://{at}", http)
        async with listening(silent) as at:
            late = await failed_verb(f"http://{at}", http)
    assert str(refused) == "the server could not be reached: the connection was refused"
    for e, cause in ((refused, "refused"), (closed, "closed"), (late, "timeout")):
        assert isinstance(e, CtlUnreachable)
        assert e.fields["cause"] == cause and e.fields["cause_type"]
        assert len(e.fields["request_id"]) == 16


async def test_the_id_of_a_call_is_sent_and_a_proxys_wins() -> None:
    sent: list[str] = []

    def answer(headers: dict[str, str]) -> Handler:
        def handle(request: httpx2.Request) -> httpx2.Response:
            sent.append(request.headers["x-request-id"])
            return httpx2.Response(502, text="<html>PAGE</html>", headers=headers)

        return handle

    for headers, wins in (({}, None), ({"x-request-id": "proxys"}, "proxys")):
        transport = httpx2.MockTransport(answer(headers))
        async with httpx2.AsyncClient(transport=transport) as http:
            e = await failed_verb("http://x", http)
        assert e.fields["http_status"] == 502 and "gateway" in str(e)
        assert e.fields["request_id"] == (wins or sent[-1])
        assert "PAGE" not in str(e)
    assert len(set(sent)) == 2


async def test_a_page_in_the_place_of_the_protocol() -> None:
    def page(_r: httpx2.Request) -> httpx2.Response:
        return httpx2.Response(200, text="<html>sign in</html>")

    async with httpx2.AsyncClient(transport=httpx2.MockTransport(page)) as http:
        e = await failed_verb("http://x", http)
    assert isinstance(e, CtlRefused) and "a proxy or another service" in str(e)


async def test_a_transport_errors_text_never_shows() -> None:
    def broken(_r: httpx2.Request) -> httpx2.Response:
        raise httpx2.ConnectError("to http://me:PLANTED@proxy with Bearer PLANTED")

    async with httpx2.AsyncClient(transport=httpx2.MockTransport(broken)) as http:
        e = await failed_verb("http://x", http)
    assert "PLANTED" not in str(e) and "PLANTED" not in repr(e.fields)
    assert e.fields["cause_type"] == "ConnectError"


# --- the MCP session ----------------------------------------------------------


async def refusal(url: str) -> StartupError:
    with pytest.raises(StartupError) as e:
        await agent.check_server_tools(url, Secret(TOKEN))
    assert TOKEN not in str(e.value) and TOKEN not in repr(e.value.fields)
    assert e.value.fields["step"] == "mcp_connect"
    return e.value


@pytest.mark.parametrize(
    ("status", "part"),
    [
        (401, "did not accept the token"),
        (403, "auth.mcp"),
        (421, "CRYSTALLINE_SERVICE_ALLOWED_HOSTS"),
        (502, "a proxy or gateway"),
    ],
)
async def test_the_mcp_session_names_the_status(status: int, part: str) -> None:
    async with FakeCrystalline(token=TOKEN) as fake:
        fake.mcp_answer = (status, "PAGE")
        e = await refusal(fake.url)
    assert e.fields["http_status"] == status and e.fields["cause"] == "http"
    assert part in str(e) and "PAGE" not in str(e)
    assert e.fields["request_id"]


async def test_the_mcp_session_names_a_failed_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    refused = await refusal(f"http://127.0.0.1:{closed_port()}")
    assert refused.fields["cause"] == "refused"
    assert "the connection was refused" in str(refused)
    async with listening(hang_up) as at:
        assert (await refusal(f"http://{at}")).fields["cause"] == "closed"
    monkeypatch.setattr(agent, "MCP_INIT_LIMIT_S", 0.2)
    async with FakeCrystalline(token=TOKEN) as fake:
        fake.mcp_delays["server/discover"] = None
        late = await refusal(fake.url)
    assert late.fields["cause"] == "timeout" and "within 0.2 s" in str(late)


async def test_a_run_whose_session_cannot_open_carries_the_cause(
    capsys: pytest.CaptureFixture[str],
) -> None:
    async with FakeCrystalline(token=TOKEN) as fake, httpx2.AsyncClient() as http:
        fake.domain(Loop.REFLECT, "eng").due = True
        fake.mcp_answer = (502, "PAGE")
        await go(fake, http, Script([[]]))
    (line,) = events(capsys.readouterr().out, "run_outcome")
    assert (line["ended"], line["level"]) == ("broken", "ERROR")
    assert (line["cause"], line["http_status"], line["step"]) == (
        "http",
        502,
        "mcp_connect",
    )
    assert "gateway" in line["message"]


async def _tool_call(
    capsys: pytest.CaptureFixture[str], breaks: Callable[[FakeCrystalline], Any]
) -> tuple[dict[str, Any], str]:
    async with FakeCrystalline(token=TOKEN) as fake, httpx2.AsyncClient() as http:
        fake.domain(Loop.REFLECT, "eng").due = True

        def answer(_args: dict[str, Any]) -> str:
            breaks(fake)
            return "never seen"

        # The session breaks after the first call, so the second meets it.
        fake.tool_overrides["reflect"] = answer
        steps: list[Any] = [
            [call("reflect", domain="eng")],
            [call("write_engram", domain="eng", content="TITLE")],
        ]
        from pydantic_ai.messages import TextPart

        await go(fake, http, Script([*steps, [TextPart(SUMMARY)]]))
    out = capsys.readouterr().out
    return events(out, "tool_call")[1], out


async def test_a_tool_call_on_a_broken_session(
    capsys: pytest.CaptureFixture[str],
) -> None:
    def gone(fake: FakeCrystalline) -> None:
        fake.mcp_answer = (404, "Session not found PAGE")

    line, out = await _tool_call(capsys, gone)
    assert (line["ok"], line["reason"], line["http_status"]) == (False, "session", 404)
    assert line["message"] == "write_engram failed: the MCP session broke"
    assert "TITLE" not in out and "PAGE" not in out


async def test_the_errors_text_of_a_tool_never_shows(
    capsys: pytest.CaptureFixture[str],
) -> None:
    def refuses(fake: FakeCrystalline) -> None:
        def refuse(_args: dict[str, Any]) -> str:
            raise ValueError("the engram PLANTED-TITLE says PLANTED")

        fake.tool_overrides["write_engram"] = refuse

    line, out = await _tool_call(capsys, refuses)
    assert (line["ok"], line["reason"]) == (False, "refused")
    assert "PLANTED" not in out


async def test_calls_beside_each_other_do_not_take_each_others_status(
    capsys: pytest.CaptureFixture[str],
) -> None:
    """The watch sees the last answer of the session, which may be another call's."""
    watch = agent.SessionWatch()
    first_in, go_on = asyncio.Event(), asyncio.Event()

    class Tools(WrapperToolset[None]):
        async def call_tool(self, name: str, *_a: Any, **_k: Any) -> Any:
            if name == "slow":
                first_in.set()
                await go_on.wait()
                raise ToolFailed("no")
            # A 502 for this call, while the other one waits.
            watch.status, watch.request_id = 502, "of-the-other"
            raise RuntimeError("broken")

    inner: Any = FunctionToolset[None]()
    calls = agent.LoggedCalls(
        Tools(inner), loop=Loop.REFLECT, domain="eng", watch=watch
    )
    ctx: Any = None

    async def one(name: str) -> None:
        with pytest.raises((ToolFailed, RuntimeError)):
            await calls.call_tool(name, {}, ctx, ctx)

    slow = asyncio.create_task(one("slow"))
    await first_in.wait()
    await one("quick")
    go_on.set()
    await slow  # alone by now, but the status is still the other call's
    quick, late = events(capsys.readouterr().out, "tool_call")
    assert (late["tool"], late["reason"]) == ("slow", "refused")
    for line in (quick, late):
        assert "http_status" not in line and "request_id" not in line

    await one("quick")  # nothing beside it: the watch is its own again
    (alone,) = events(capsys.readouterr().out, "tool_call")
    assert (alone["http_status"], alone["request_id"]) == (502, "of-the-other")


@pytest.mark.parametrize("bad", ["", "a b", "x" * 65, "<script>", "caf\u00e9"])
async def test_an_odd_request_id_of_an_answer_is_not_taken(bad: str) -> None:
    sent: list[str] = []

    def handle(request: httpx2.Request) -> httpx2.Response:
        sent.append(request.headers["x-request-id"])
        return httpx2.Response(502, headers=[(b"x-request-id", bad.encode())])

    async with httpx2.AsyncClient(transport=httpx2.MockTransport(handle)) as http:
        e = await failed_verb("http://x", http)
        assert e.fields["request_id"] == sent[-1]
        watch = agent.SessionWatch()
        await http.post("http://x", auth=watch)
        assert watch.request_id == sent[-1]
