"""Why a connection failed, from the exceptions the real clients raise."""

import asyncio
import socket
import ssl
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager

import httpx2
import pytest

from reverie import failure

type Serve = Callable[[asyncio.StreamReader, asyncio.StreamWriter], Awaitable[None]]


@asynccontextmanager
async def listening(serve: Serve) -> AsyncIterator[str]:
    server = await asyncio.start_server(serve, "127.0.0.1", 0)
    try:
        yield f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    finally:
        server.close()


async def cause_of(url: str, proxy: str | None = None) -> failure.Failure:
    async with httpx2.AsyncClient(timeout=0.2, proxy=proxy) as http:
        with pytest.raises(httpx2.RequestError) as e:
            await http.get(url)
    why = failure.connection(e.value)
    assert why is not None
    assert why.fields["cause_type"].startswith(type(e.value).__name__)
    return why


async def hang_up(_r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
    await _r.read(1)
    w.close()


async def no_tls(_r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
    w.write(b"HTTP/1.1 400 Bad Request\r\n\r\n")
    w.close()


async def silent(_r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
    try:
        await asyncio.sleep(1)
    finally:
        w.close()


async def refuse_proxy(r: asyncio.StreamReader, w: asyncio.StreamWriter) -> None:
    await r.readuntil(b"\r\n\r\n")
    w.write(b"HTTP/1.1 407 Proxy Authentication Required\r\ncontent-length: 0\r\n\r\n")
    await w.drain()
    w.close()


async def test_a_refused_connection() -> None:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    why = await cause_of(f"http://127.0.0.1:{port}")
    assert why.fields["cause"] == "refused"
    assert why.reason == "the connection was refused"
    assert why.fields["cause_type"].endswith("ConnectionRefusedError")


async def test_an_unknown_host(monkeypatch: pytest.MonkeyPatch) -> None:
    async def unknown(*_a: object, **_k: object) -> object:
        raise socket.gaierror(8, "nodename nor servname provided")

    # Not over the network: the resolver itself is in place of the machine's.
    monkeypatch.setattr(asyncio.get_running_loop(), "getaddrinfo", unknown)
    why = await cause_of("http://no-such-host.invalid")
    assert why.fields["cause"] == "dns"


async def test_no_tls_a_closed_connection_and_silence() -> None:
    async with listening(no_tls) as at:
        assert (await cause_of(f"https://{at}")).fields["cause"] == "tls"
    async with listening(hang_up) as at:
        assert (await cause_of(f"http://{at}")).fields["cause"] == "closed"
    async with listening(silent) as at:
        assert (await cause_of(f"http://{at}")).fields["cause"] == "timeout"


async def test_a_proxy_that_refuses() -> None:
    async with listening(refuse_proxy) as at:
        why = await cause_of("https://server.invalid", proxy=f"http://me:pw12@{at}")
    assert why.fields["cause"] == "proxy"
    assert "pw12" not in repr(why)


def test_a_bad_certificate_is_told_in_openssls_words() -> None:
    e = ssl.SSLCertVerificationError()
    e.verify_message = "certificate has expired"
    why = failure.connection(e)
    assert why is not None
    assert why.reason == "the TLS handshake failed: certificate has expired"


def test_groups_causes_and_hidden_contexts_are_unwrapped() -> None:
    def hidden() -> None:
        try:
            raise ConnectionRefusedError
        except ConnectionRefusedError:
            raise RuntimeError("told") from None

    try:
        hidden()
    except RuntimeError as e:
        group = ExceptionGroup("g", [ExceptionGroup("h", [e])])
    why = failure.connection(group)
    assert why is not None and why.fields == {
        "cause": "refused",
        "cause_type": "ExceptionGroup > RuntimeError > ConnectionRefusedError",
    }
    assert str(failure.leaf(group)) == "told"


def test_a_circle_of_exceptions_ends() -> None:
    a, b = RuntimeError("a"), ValueError("b")
    a.__context__, b.__context__ = b, a
    a.__cause__, b.__cause__ = b, a
    assert [type(x) for x, _ in failure.chain(a)] == [RuntimeError, ValueError]
    assert failure.leaf(a) is b
    assert failure.connection(a) is None


@pytest.mark.parametrize(
    ("status", "part"),
    [
        (401, "did not accept the token"),
        (403, "auth.mcp"),
        (407, "wants a login"),
        (421, "CRYSTALLINE_SERVICE_ALLOWED_HOSTS"),
        (502, "a proxy or gateway"),
        (500, "HTTP status 500"),
    ],
)
def test_what_a_status_says(status: int, part: str) -> None:
    assert part in failure.status_reason(status)
