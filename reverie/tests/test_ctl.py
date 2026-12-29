"""The ctl client: envelope, refusal vs unreachable, lease renew and record timing."""

import asyncio
import json
from collections.abc import Callable

import httpx2
import pytest

from reverie import ctl, log
from reverie.contract import Loop
from reverie.ctl import CtlClient, CtlRefused, CtlUnreachable, Lease, LeaseGrant
from reverie.log import Secret

AGENT_TOKEN = "agent-token-abc123"
LEASE_TOKEN = "lease-token-xyz789"
URL = "https://crystalline.test"

Handler = Callable[[httpx2.Request], httpx2.Response]


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    log.register_secret(AGENT_TOKEN)
    yield
    log.clear_secrets()


def ok(data: object = None) -> httpx2.Response:
    return httpx2.Response(
        200, json={"v": 1, "ok": True, "data": data if data is not None else {}}
    )


def refusal(text: str) -> httpx2.Response:
    return httpx2.Response(200, json={"v": 1, "ok": False, "error": text})


def make_client(handler: Handler) -> CtlClient:
    http = httpx2.AsyncClient(transport=httpx2.MockTransport(handler))
    return CtlClient(URL, Secret(AGENT_TOKEN), http)


def make_lease(client: CtlClient, renew_secs: int = 5) -> Lease:
    grant = LeaseGrant(
        token=Secret(LEASE_TOKEN), renew_secs=renew_secs, share_refused=None, note=None
    )
    return Lease(client, Loop.REFLECT, "eng", grant)


class FakeClock:
    """Replaces ctl._sleep: records the waits and never waits."""

    def __init__(self) -> None:
        self.waits: list[float] = []

    async def __call__(self, seconds: float) -> None:
        self.waits.append(seconds)
        await asyncio.sleep(0)


@pytest.fixture
def clock(monkeypatch: pytest.MonkeyPatch) -> FakeClock:
    fake = FakeClock()
    monkeypatch.setattr(ctl, "_sleep", fake)
    return fake


async def test_envelope() -> None:
    seen: list[httpx2.Request] = []

    def handler(request: httpx2.Request) -> httpx2.Response:
        seen.append(request)
        return ok({"domains": []})

    client = make_client(handler)
    await client.verb("automation_status", Loop.EVOLVE, domains=["eng"])
    (request,) = seen
    assert request.method == "POST"
    assert str(request.url) == f"{URL}/api/v1/ctl"
    assert request.headers["authorization"] == f"Bearer {AGENT_TOKEN}"
    assert json.loads(request.content) == {
        "v": 1,
        "cmd": "automation_status",
        "loop": "evolve",
        "domains": ["eng"],
    }


async def test_base_url_trailing_slash_is_trimmed() -> None:
    seen: list[str] = []

    def handler(request: httpx2.Request) -> httpx2.Response:
        seen.append(str(request.url))
        return ok()

    http = httpx2.AsyncClient(transport=httpx2.MockTransport(handler))
    await CtlClient(URL + "/", Secret(AGENT_TOKEN), http).verb(
        "automation_status", Loop.REFLECT
    )
    assert seen == [f"{URL}/api/v1/ctl"]


async def test_status_returns_domain_entries() -> None:
    entries = [{"domain": "eng", "due": True}]

    def handler(request: httpx2.Request) -> httpx2.Response:
        assert json.loads(request.content)["cmd"] == "automation_status"
        return ok({"domains": entries})

    assert await make_client(handler).status(Loop.REFLECT) == entries


async def test_prompt_and_lease_take() -> None:
    bodies: list[dict[str, object]] = []

    def handler(request: httpx2.Request) -> httpx2.Response:
        body = json.loads(request.content)
        bodies.append(body)
        if body["cmd"] == "automation_prompt":
            return ok(
                {
                    "prompt": "P",
                    "disallowed_tools": ["a", "b"],
                    "version": "1",
                    "checksum": "c",
                }
            )
        return ok(
            {"token": LEASE_TOKEN, "renew_secs": 0, "share_refused": "no", "note": "n"}
        )

    client = make_client(handler)
    setup = await client.prompt(Loop.REFLECT, "eng", 20)
    assert (setup.prompt, setup.disallowed_tools, setup.version, setup.checksum) == (
        "P",
        ["a", "b"],
        "1",
        "c",
    )
    assert bodies[0]["domain"] == "eng"
    assert bodies[0]["max_items"] == 20
    assert bodies[0]["skills_loaded"] is False
    grant = await client.lease_take(Loop.REFLECT, "eng", "runner-1")
    assert grant.token.reveal() == LEASE_TOKEN
    assert grant.renew_secs == 1  # 0 is floored
    assert (grant.share_refused, grant.note) == ("no", "n")
    assert bodies[1]["runner"] == "runner-1"
    # The grant's token is registered, so it never reaches a log line.
    assert log._clean(LEASE_TOKEN) == log.REDACTED  # pyright: ignore[reportPrivateUsage]


async def test_refusal_vs_unreachable() -> None:
    with pytest.raises(CtlRefused, match="already running"):
        await make_client(lambda r: refusal("already running")).verb("x", Loop.REFLECT)

    def boom(request: httpx2.Request) -> httpx2.Response:
        raise httpx2.ConnectError("no route", request=request)

    with pytest.raises(CtlUnreachable):
        await make_client(boom).verb("x", Loop.REFLECT)
    for status in (502, 503, 504, 500):
        with pytest.raises(CtlUnreachable):
            await make_client(
                lambda r, s=status: httpx2.Response(s, text="gateway")
            ).verb("x", Loop.REFLECT)


def test_classify_status_codes() -> None:
    # remote_ctl.rs answers every envelope, refusals included, with HTTP 200; these are the
    # transport-level answers server_client.rs::post_ctl tells apart.
    classify = ctl._classify  # pyright: ignore[reportPrivateUsage]

    def response(status: int, **kw: object) -> httpx2.Response:
        return httpx2.Response(status, **kw)  # pyright: ignore[reportArgumentType]

    assert classify(ok({"a": 1})) == {"a": 1}
    assert isinstance(classify(refusal("nope")), CtlRefused)
    assert isinstance(classify(response(401, text="")), CtlUnreachable)
    assert isinstance(classify(response(404, text="")), CtlRefused)
    assert isinstance(classify(response(405, text="")), CtlRefused)
    assert isinstance(classify(response(302, headers={"location": "/x"})), CtlRefused)
    assert isinstance(classify(response(200, text="<html>")), CtlRefused)
    for status in (500, 502, 503, 504):
        assert isinstance(classify(response(status, text="")), CtlUnreachable)


def test_a_403_names_what_to_check() -> None:
    # mcp_gate.rs:353-355 at v0.40.2: an agent token on a server without auth.mcp.
    classify = ctl._classify  # pyright: ignore[reportPrivateUsage]
    error = classify(httpx2.Response(403, text=""))
    assert isinstance(error, CtlUnreachable)
    assert str(error) == (
        "the server answered 403: is auth.mcp on, does the token belong to an agent of "
        "the loops, and is the host name in CRYSTALLINE_SERVICE_ALLOWED_HOSTS?"
    )
    assert error.fields == {"cause": "http", "http_status": 403}


def test_is_busy() -> None:
    assert ctl.is_busy(CtlRefused("already running"))
    assert ctl.is_busy(CtlRefused("runs on https://x"))
    assert not ctl.is_busy(CtlRefused("nothing due"))


def test_renew_secs_default_and_floor() -> None:
    assert ctl.renew_secs(None) == 60
    assert ctl.renew_secs(0) == 1
    assert ctl.renew_secs(30) == 30


async def test_keep_renewed_survives_unreachable_and_stops_on_refusal(
    clock: FakeClock,
) -> None:
    answers = iter(["unreachable", "ok", "refused"])

    def handler(request: httpx2.Request) -> httpx2.Response:
        assert json.loads(request.content)["cmd"] == "automation_lease_renew"
        assert json.loads(request.content)["token"] == LEASE_TOKEN
        match next(answers):
            case "unreachable":
                raise httpx2.ConnectError("down", request=request)
            case "ok":
                return ok()
            case _:
                return refusal("the lease is not held")

    lease = make_lease(make_client(handler), renew_secs=7)
    assert await lease.keep_renewed() == "the lease is not held"
    assert clock.waits == [7, 7, 7]


async def test_renew_raises_when_lost() -> None:
    lease = make_lease(make_client(lambda r: refusal("lost")))
    with pytest.raises(CtlRefused, match="lost"):
        await lease.renew()


async def test_keep_renewed_bounds_each_renew(
    clock: FakeClock, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(ctl, "RENEW_LIMIT_S", 0.02)
    calls = 0

    async def handler(request: httpx2.Request) -> httpx2.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            await asyncio.sleep(5)
        return refusal("gone")

    lease = make_lease(make_client(handler))  # pyright: ignore[reportArgumentType]
    assert await lease.keep_renewed() == "gone"
    assert calls == 2


async def test_share_and_release() -> None:
    cmds: list[dict[str, object]] = []

    def handler(request: httpx2.Request) -> httpx2.Response:
        cmds.append(json.loads(request.content))
        return ok({"url": "https://pr"})

    lease = make_lease(make_client(handler))
    assert await lease.share("s") == {"url": "https://pr"}
    await lease.release()
    assert [c["cmd"] for c in cmds] == ["automation_share", "automation_lease_release"]
    assert cmds[0]["summary"] == "s"
    assert cmds[0]["domain"] == "eng"


REPORT = {"started_at": "t", "outcome": "done", "done": 1, "summary": "s"}


async def test_record_retries_then_gives_up(clock: FakeClock) -> None:
    calls = 0

    def handler(request: httpx2.Request) -> httpx2.Response:
        nonlocal calls
        calls += 1
        raise httpx2.ConnectError("down", request=request)

    lease = make_lease(make_client(handler))
    with pytest.raises(CtlUnreachable):
        await lease.record(REPORT, asyncio.Event())
    assert calls == 4
    assert clock.waits == [1, 2, 4]


async def test_record_succeeds_after_retry(clock: FakeClock) -> None:
    answers = iter(["down", "ok"])

    def handler(request: httpx2.Request) -> httpx2.Response:
        if next(answers) == "down":
            return httpx2.Response(502)
        body = json.loads(request.content)
        assert body["report"] == REPORT and body["cmd"] == "automation_run_record"
        return ok({"recorded": True})

    assert await make_lease(make_client(handler)).record(REPORT, asyncio.Event()) == {
        "recorded": True
    }
    assert clock.waits == [1]


async def test_record_refusal_is_not_retried(clock: FakeClock) -> None:
    calls = 0

    def handler(request: httpx2.Request) -> httpx2.Response:
        nonlocal calls
        calls += 1
        return refusal("lease not held")

    with pytest.raises(CtlRefused):
        await make_lease(make_client(handler)).record(REPORT, asyncio.Event())
    assert calls == 1
    assert clock.waits == []


async def test_record_after_stop_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(ctl, "STOPPED_RECORD_TRY_S", 0.05)
    # A budget well above the first try, so a sleep that overshoots still leaves some.
    monkeypatch.setattr(ctl, "STOPPED_RECORD_BUDGET_S", 1.0)
    limits: list[float] = []
    lease = make_lease(make_client(lambda r: ok({"recorded": True})))
    original = lease._record_once  # pyright: ignore[reportPrivateUsage]
    calls = 0

    async def spy(report: dict[str, object], limit: float) -> dict[str, object]:
        nonlocal calls
        calls += 1
        limits.append(limit)
        if calls == 1:
            await asyncio.sleep(limit)  # the first try runs out its limit
            raise CtlUnreachable("the record took too long")
        return await original(report, limit)

    monkeypatch.setattr(lease, "_record_once", spy)
    stopping = asyncio.Event()
    stopping.set()
    assert await lease.record(REPORT, stopping) == {"recorded": True}
    assert limits[0] == 0.05
    assert 0 < limits[1] <= 0.95


async def test_record_stop_during_retries_switches_to_stopped_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ctl, "STOPPED_RECORD_TRY_S", 0.05)
    lease = make_lease(make_client(lambda r: ok({"recorded": True})))
    stopping = asyncio.Event()
    limits: list[float] = []

    async def spy(report: dict[str, object], limit: float) -> dict[str, object]:
        limits.append(limit)
        if len(limits) == 1:
            stopping.set()
            await asyncio.sleep(5)  # cancelled by the stop
        return {"recorded": True}

    monkeypatch.setattr(lease, "_record_once", spy)
    assert await lease.record(REPORT, stopping) == {"recorded": True}
    assert limits == [ctl.RECORD_LIMIT_S, 0.05]


async def test_no_token_in_errors(
    capsys: pytest.CaptureFixture[str], clock: FakeClock
) -> None:
    def handler(request: httpx2.Request) -> httpx2.Response:
        if json.loads(request.content)["cmd"] == "automation_lease_take":
            return ok({"token": LEASE_TOKEN})
        raise httpx2.ConnectError(
            f"cannot reach with {AGENT_TOKEN} {LEASE_TOKEN}", request=request
        )

    client = make_client(handler)
    grant = await client.lease_take(Loop.REFLECT, "eng", "r")
    lease = Lease(client, Loop.REFLECT, "eng", grant)
    errors: list[str] = []
    with pytest.raises(CtlUnreachable) as info:
        await lease.record(REPORT, asyncio.Event())
    errors.append(str(info.value))
    with pytest.raises(CtlUnreachable) as info2:
        await lease.renew()
    errors.append(str(info2.value))
    out = capsys.readouterr().out
    assert "ctl_record_retry" in out
    for text in [*errors, out, repr(grant), str(grant)]:
        assert AGENT_TOKEN not in text
        assert LEASE_TOKEN not in text


async def test_verb_is_bounded_by_its_own_limit(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ctl, "VERB_LIMIT_S", 0.02)

    async def hang(request: httpx2.Request) -> httpx2.Response:
        await asyncio.sleep(5)
        return ok()

    with pytest.raises(CtlUnreachable):
        await make_client(hang).verb("x", Loop.REFLECT)  # pyright: ignore[reportArgumentType]


@pytest.mark.parametrize("error", [httpx2.DecodingError, httpx2.TooManyRedirects])
async def test_every_request_error_is_unreachable(
    error: type[httpx2.RequestError],
) -> None:
    """A request that fails in any way is a transport failure, as Rust's client reads it."""

    def boom(request: httpx2.Request) -> httpx2.Response:
        raise error("bad", request=request)

    with pytest.raises(CtlUnreachable, match=error.__name__):
        await make_client(boom).verb("x", Loop.REFLECT)


@pytest.mark.parametrize("url", ["http://:8080", "http://host:port"])
async def test_an_address_no_request_can_use_is_unreachable(url: str) -> None:
    """`InvalidURL` is no `RequestError`; the settings refuse such an address before."""
    async with httpx2.AsyncClient() as http:
        client = CtlClient(url, Secret("t"), http)
        with pytest.raises(CtlUnreachable, match="InvalidURL"):
            await client.verb("x", Loop.REFLECT)


async def test_a_garbled_compressed_answer_is_unreachable() -> None:
    def garbled(_request: httpx2.Request) -> httpx2.Response:
        return httpx2.Response(
            200, headers={"content-encoding": "gzip"}, content=b"not gzip at all"
        )

    with pytest.raises(CtlUnreachable):
        await make_client(garbled).verb("x", Loop.REFLECT)


QUESTION = {"kind": "disclose", "question": "Share it?", "basis": "sha256:abc"}


def test_a_refusal_with_a_question_is_tried_again() -> None:
    # server_client.rs `post_ctl`: an error envelope whose `confirm` parses as a `Question`
    # is `RemoteFailure::Confirm`, which `is_refusal` (client.rs:133) does not count.
    classify = ctl._classify  # pyright: ignore[reportPrivateUsage]
    answer = httpx2.Response(
        200, json={"v": 1, "ok": False, "error": "needs a yes", "confirm": QUESTION}
    )
    result = classify(answer)
    assert isinstance(result, CtlUnreachable)
    assert "needs a yes" in str(result)


@pytest.mark.parametrize(
    "confirm",
    [
        "a sentence",
        {"kind": "disclose", "question": "Share it?"},
        {**QUESTION, "basis": 7},
        None,
    ],
)
def test_a_question_that_does_not_parse_leaves_the_refusal(confirm: object) -> None:
    classify = ctl._classify  # pyright: ignore[reportPrivateUsage]
    answer = httpx2.Response(
        200, json={"v": 1, "ok": False, "error": "no", "confirm": confirm}
    )
    result = classify(answer)
    assert isinstance(result, CtlRefused)
    assert str(result) == "no"


async def test_a_record_cancelled_by_its_caller_ends_its_inner_tries() -> None:
    started = asyncio.Event()
    inner: list[asyncio.Task[object]] = []

    async def handler(request: httpx2.Request) -> httpx2.Response:
        task = asyncio.current_task()
        assert task is not None
        inner.append(task)
        started.set()
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            await asyncio.sleep(0.05)  # a cleanup that takes a moment
            raise
        return ok()

    lease = make_lease(make_client(handler))  # pyright: ignore[reportArgumentType]
    record = asyncio.create_task(lease.record(REPORT, asyncio.Event()))
    await started.wait()
    record.cancel()
    with pytest.raises(asyncio.CancelledError):
        await record
    # Ended by the time the cancelled record returns, not merely asked to end.
    assert inner and all(t.done() for t in inner)


async def test_lease_events_name_the_loop(
    capsys: pytest.CaptureFixture[str], clock: FakeClock
) -> None:
    answers = iter(["down", "refused"])

    def handler(request: httpx2.Request) -> httpx2.Response:
        if next(answers) == "down":
            raise httpx2.ConnectError("down", request=request)
        return refusal("gone")

    await make_lease(make_client(handler)).keep_renewed()

    def unreachable(request: httpx2.Request) -> httpx2.Response:
        raise httpx2.ConnectError("down", request=request)

    with pytest.raises(CtlUnreachable):
        await make_lease(make_client(unreachable)).record(REPORT, asyncio.Event())
    lines = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    named = [e for e in lines if e["event"] in ("ctl_renew_failed", "ctl_record_retry")]
    assert {e["event"] for e in named} == {"ctl_renew_failed", "ctl_record_retry"}
    assert all(e["loop"] == "reflect" and e["domain"] == "eng" for e in named)
