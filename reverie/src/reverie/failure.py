"""Why something failed, in words an operator can act on.

The libraries wrap the real cause: an MCP session that cannot connect arrives as a RuntimeError
over httpx2's ConnectError over httpcore2's over the socket's own error, and task groups put
ExceptionGroups in between. `connection` walks to the first exception that says what happened.

A transport exception's own text never goes into a result: it can hold a URL, a proxy login or
a header. Only the type names do, and sentences of ours.
"""

import errno
import re
import socket
import ssl
from collections.abc import Iterator
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, cast

import botocore.exceptions as aws  # pyright: ignore[reportMissingTypeStubs]
import httpx2
import urllib3.exceptions as u3

__all__ = [
    "BAD_HEADER",
    "Failure",
    "bad_header",
    "chain",
    "connection",
    "leaf",
    "status_reason",
    "where",
]

# The most exceptions looked at: a chain can be a circle, and the MCP client builds deep ones.
_MOST = 64

# What each cause means. `cause` in a log line is one of these keys, `http`, `aws`,
# `credentials` or `setting`.
_SENTENCES = {
    "dns": "the host name could not be resolved",
    "refused": "the connection was refused",
    "unreachable": "there is no route to the host",
    "tls": "the TLS handshake failed",
    "timeout": "there was no answer in time",
    "proxy": "the proxy did not let the connection through",
    "closed": "the connection was closed before an answer came",
}

# In the order asked for one exception; the first that matches wins.
_KINDS: tuple[tuple[str, tuple[type[BaseException], ...]], ...] = (
    ("dns", (socket.gaierror, u3.NameResolutionError)),
    ("refused", (ConnectionRefusedError,)),
    ("tls", (ssl.SSLError,)),
    ("proxy", (httpx2.ProxyError, aws.ProxyConnectionError, u3.ProxyError)),
    (
        "timeout",
        (
            TimeoutError,
            httpx2.TimeoutException,
            aws.ConnectTimeoutError,
            aws.ReadTimeoutError,
        ),
    ),
    (
        "closed",
        (
            ConnectionResetError,
            ConnectionAbortedError,
            BrokenPipeError,
            httpx2.RemoteProtocolError,
            aws.ConnectionClosedError,
        ),
    ),
)
_NO_ROUTE = frozenset({errno.ENETUNREACH, errno.EHOSTUNREACH})


@dataclass(frozen=True)
class Failure:
    """A reason in words, and the fields that go beside it in a log line."""

    reason: str
    fields: dict[str, Any] = field(default_factory=dict[str, Any])


def chain(e: BaseException) -> Iterator[tuple[BaseException, str]]:
    """`e` and everything it wraps, nearest first, each with the type names that lead to it.

    The context is followed even when `raise ... from None` hides it: only types are read.
    """
    queue: list[tuple[BaseException, tuple[str, ...]]] = [(e, ())]
    seen: set[int] = set()
    while queue and len(seen) < _MOST:
        at, path = queue.pop(0)
        if id(at) in seen:
            continue
        seen.add(id(at))
        name = type(at).__name__
        if not path or path[-1] != name:
            path = (*path, name)
        yield at, " > ".join(path)
        inner: list[BaseException | None] = [at.__cause__]
        if isinstance(at, BaseExceptionGroup):
            inner.extend(at.exceptions)  # pyright: ignore[reportUnknownArgumentType, reportUnknownMemberType]
        inner.append(at.__context__)
        queue.extend((i, path) for i in inner if i is not None)


def leaf(e: BaseException) -> BaseException:
    """The innermost exception `e` stands for: its cause, or a group's first."""
    at, seen = e, {id(e)}
    while True:
        inner = at.__cause__
        if isinstance(at, BaseExceptionGroup):
            inner = cast("BaseExceptionGroup[BaseException]", at).exceptions[0]
        if inner is None or id(inner) in seen:
            return cast("BaseException", at)
        at = inner
        seen.add(id(at))


def _kind(e: BaseException) -> str | None:
    for kind, types in _KINDS:
        if isinstance(e, types):
            return kind
    if isinstance(e, OSError) and e.errno in _NO_ROUTE:
        return "unreachable"
    return None


def connection(e: BaseException) -> Failure | None:
    """Why a connection failed, or None when nothing in `e` says so."""
    for at, path in chain(e):
        kind = _kind(at)
        if kind is None:
            continue
        reason = _SENTENCES[kind]
        if isinstance(at, ssl.SSLCertVerificationError) and at.verify_message:
            # OpenSSL's own words, such as `certificate has expired`.
            reason = f"{reason}: {at.verify_message}"
        return Failure(reason, {"cause": kind, "cause_type": path})
    return None


BAD_HEADER = "a credential holds a character that is not allowed in a header, such as a line break"
_HEADER_TEXT = re.compile(r"(?:invalid|illegal) header|header value", re.IGNORECASE)


def bad_header(e: BaseException) -> bool:
    """Whether `e` stands for a header that could not be sent; its text quotes the header."""
    return any(
        isinstance(at, (ValueError, aws.HTTPClientError, httpx2.LocalProtocolError))
        and _HEADER_TEXT.search(str(at)) is not None
        for at, _ in chain(e)
    )


def status_reason(status: int) -> str:
    """What an HTTP status that is no answer of the protocol says about the server."""
    if status in (502, 503, 504):
        return (
            f"the server answered with HTTP status {status}: a proxy or gateway in front "
            "of it could not reach it, or it is not ready"
        )
    if status == 401:
        return "the server did not accept the token"
    if status == 403:
        # mcp_gate.rs: an agent token on a server without `auth.mcp`; or a Host the server
        # does not know.
        return (
            "the server answered 403: is auth.mcp on, does the token belong to an agent of "
            "the loops, and is the host name in CRYSTALLINE_SERVICE_ALLOWED_HOSTS?"
        )
    if status == 421:
        return (
            "the server answered 421: it does not know the host name, which belongs in "
            "CRYSTALLINE_SERVICE_ALLOWED_HOSTS"
        )
    if status == 407:
        return "a proxy answered 407: it wants a login"
    return f"the server answered with HTTP status {status}"


def where(e: BaseException) -> str | None:
    """`file.py:line function` of the innermost frame of `e`'s traceback, for a bug."""
    tb = e.__traceback__
    if tb is None:
        return None
    while tb.tb_next is not None:
        tb = tb.tb_next
    code = tb.tb_frame.f_code
    return f"{Path(code.co_filename).name}:{tb.tb_lineno} {code.co_name}"
