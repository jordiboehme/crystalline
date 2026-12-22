"""One JSON line per event on stdout; secrets never reach a line.

A line has the shape of Crystalline's own JSON log (crates/service/src/logging.rs, the
flattened tracing format): `timestamp`, `level`, `message` and `target`, then the event's fields
beside them.
"""

import json
import logging
import re
import sys
import time
import warnings
from collections.abc import Generator
from contextlib import contextmanager
from datetime import UTC, datetime
from typing import Any, Literal, TextIO

from reverie import failure

type Level = Literal["DEBUG", "INFO", "WARN", "ERROR"]

REDACTED = "[secret]"


class Secret:
    """A string that never prints itself: str() and repr() give `[secret]`."""

    __slots__ = ("_value",)

    def __init__(self, value: str) -> None:
        self._value = value

    def reveal(self) -> str:
        return self._value

    def __repr__(self) -> str:
        return REDACTED

    def __str__(self) -> str:
        return REDACTED


_secrets: set[str] = set()


def register_secret(value: str) -> None:
    """Make every later log line replace this value with `[secret]`."""
    if value:
        _secrets.add(value)


def forget_secret(value: str) -> None:
    """Stop redacting a value that can no longer appear, such as a finished run's lease token."""
    _secrets.discard(value)


def secret_count() -> int:
    """For tests."""
    return len(_secrets)


def clear_secrets() -> None:
    """For tests."""
    _secrets.clear()


# Secrets nobody registered, known by their shape: a library's error can carry what it sent. AWS
# quotes the whole canonical request, session token included, when a signature is wrong.
type Shapes = tuple[tuple[re.Pattern[str], str], ...]

# What can be nothing but a token: Crystalline's agent tokens, AWS key ids, Bedrock API keys and
# JSON web tokens.
_TOKENS: Shapes = (
    (re.compile(r"\bcag_[0-9a-fA-F]{16,}"), REDACTED),
    (re.compile(r"\b(?:AKIA|ASIA)[A-Z0-9]{12,}\b"), REDACTED),
    (re.compile(r"\b(?:ABSK|bedrock-api-key-)[A-Za-z0-9+/=_-]{16,}"), REDACTED),
    (re.compile(r"\beyJ[\w-]{8,}\.[\w-]{8,}\.[\w-]*"), REDACTED),
)
# Known by the word before them. Only for log lines: they cut plain sentences too.
_SHAPES: Shapes = (
    # An Authorization header's value, however it is quoted.
    (
        re.compile(
            r"(authorization['\"]*\s*[:=,]\s*b?['\"]*)"
            r"(?:(?:bearer|basic|digest)\s+[^\s'\",;)]+|aws4-hmac-sha256[^'\"\n)]*"
            r"|[^\s'\",;)]{16,})",
            re.IGNORECASE,
        ),
        rf"\1{REDACTED}",
    ),
    (
        re.compile(r"\b(bearer\s+)[A-Za-z0-9._~+/=-]{16,}", re.IGNORECASE),
        rf"\1{REDACTED}",
    ),
    # The parts of a signed URL, and the header and JSON names of the same values.
    (
        re.compile(
            r"((?:x-amz-(?:signature|security-token|credential)|awsaccesskeyid"
            r"|(?:aws_?)?(?:secret_?access_?key|session_?token|access_?key_?id)"
            r"|[?&](?:signature|sig|token|access_token|api_?key|key|password))"
            r"['\"]*\s*[:=]\s*b?['\"]*)[^\s'\"&,;)]+",
            re.IGNORECASE,
        ),
        rf"\1{REDACTED}",
    ),
    (re.compile(r"\bSignature=[0-9a-fA-F]{16,}"), f"Signature={REDACTED}"),
    # A login in a URL, such as a proxy's.
    (re.compile(r"(://)[^\s/'\"]+@"), rf"\1{REDACTED}@"),
    *_TOKENS,
)


def _cut_out(text: str, shapes: Shapes) -> str:
    # Longest first, so a secret that contains another is replaced whole.
    for secret in sorted(_secrets, key=len, reverse=True):
        text = text.replace(secret, REDACTED)
    for shape, put in shapes:
        text = shape.sub(put, text)
    return text


def _clean(value: Any) -> Any:
    if isinstance(value, Secret):
        return REDACTED
    if isinstance(value, str):
        return _cut_out(value, _SHAPES)
    if isinstance(value, dict):
        return {_clean(str(k)): _clean(v) for k, v in value.items()}  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType]
    if isinstance(value, list | tuple | set | frozenset):
        return [_clean(v) for v in value]  # pyright: ignore[reportUnknownVariableType]
    return value


def redact(text: str) -> str:
    """`text` with every registered secret, and all that looks like one, replaced by `[secret]`."""
    return str(_clean(text))


def redact_prose(text: str) -> str:
    """The agent's own text without tokens, and every other word as it was written.

    It goes into a pull request, where `Authorization: required` is a sentence.
    """
    return _cut_out(text, _TOKENS)


# The most UTF-8 bytes of error text kept. It goes into recorded summaries, which Crystalline
# cuts at 2048 bytes (crates/core/src/automation.rs:22, SUMMARY_MAX_BYTES at v0.40.2): counted
# in bytes, not characters, so an error of 4-byte characters still leaves room for the
# not-shared prefix, the sentence and the counts.
ERROR_TEXT_MAX_BYTES = 1000
_MARK = "…"


def cut(text: str, limit: int = ERROR_TEXT_MAX_BYTES) -> str:
    """`text`, or its first whole characters and `…` when it is over `limit` UTF-8 bytes."""
    data = text.encode()
    if len(data) <= limit:
        return text
    return data[: limit - len(_MARK.encode())].decode(errors="ignore") + _MARK


def error_text(e: BaseException) -> str:
    """`Type: text`, or `Type` when the exception has no text; redacted, then cut.

    Redacted first, so a cut never splits a secret and leaves part of it behind. The text of
    an error about a header is left out: it quotes the header, which is a credential.
    """
    text = failure.BAD_HEADER if failure.bad_header(e) else str(e)
    return cut(redact(f"{type(e).__name__}: {text}" if text else type(e).__name__))


def brief(text: str, limit: int = ERROR_TEXT_MAX_BYTES) -> str:
    """`text` on one line, redacted, then cut."""
    return cut(" ".join(redact(text).split()), limit)


# The target of our own lines; a library's line has the name of its logger.
TARGET = "reverie"
# The keys every line starts with.
_OWN_KEYS = frozenset({"timestamp", "level", "message", "target", "event"})
# Names a log viewer can read as its own: Datadog takes `status` for the severity by default.
_VIEWER_KEYS = frozenset({"status", "severity", "host", "service", "source"})
# A field with one of these names is kept as `<key>_`.
_RESERVED = _OWN_KEYS | _VIEWER_KEYS


def event(name: str, message: str, /, *, level: Level = "INFO", **fields: Any) -> None:
    """One line: the event's name, a short sentence with the reason in it, and the fields.

    A log viewer shows the message alone, so it says what happened and why. Every value is
    redacted.
    """
    _write(level, message, TARGET, name, fields)


def elapsed(began: float) -> str:
    """The time since `began` (`time.monotonic()`), spelled as the server does: `1.234s`."""
    return f"{time.monotonic() - began:.3f}s"


def lasted(seconds: float) -> str:
    """A time in the words of a log sentence: `12s`, `4m 12s`, `1h 4m`."""
    minutes, secs = divmod(int(seconds), 60)
    hours, minutes = divmod(minutes, 60)
    if hours:
        return f"{hours}h {minutes}m"
    return f"{minutes}m {secs}s" if minutes else f"{secs}s"


def _write(
    level: Level, message: str, target: str, name: str, fields: dict[str, Any]
) -> None:
    record: dict[str, Any] = {
        # Six digits and `Z`, as the server writes it.
        "timestamp": datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%S.%fZ"),
        "level": level,
        "message": brief(message),
        # Our own is a fixed word, also when somebody's login is the same word.
        "target": target if target == TARGET else _clean(target),
        "event": _clean(name),
    }
    for key, value in fields.items():
        record[f"{key}_" if key in _RESERVED else key] = _clean(value)
    sys.stdout.write(json.dumps(record, default=lambda o: _clean(str(o))) + "\n")
    sys.stdout.flush()


def bug_fields(e: BaseException) -> dict[str, Any]:
    """The fields of an error nobody expected: its text and where it was raised."""
    at = failure.where(e)
    return {"error": error_text(e)} | ({"at": at} if at is not None else {})


# --- the libraries' own lines ----------------------------------------------------------------


class _Lines(logging.Handler):
    """Writes a library's log record as a `library_log` line; WARN and above only.

    Below that a library may print what it sends: botocore's DEBUG lines hold credentials.
    """

    def __init__(self) -> None:
        super().__init__(logging.WARNING)

    def emit(self, record: logging.LogRecord) -> None:
        level: Level = "ERROR" if record.levelno >= logging.ERROR else "WARN"
        fields: dict[str, Any] = {}
        try:
            message = record.getMessage()
            error = record.exc_info[1] if record.exc_info else None
            if error is not None:
                fields = bug_fields(error)
                why = failure.connection(error)
                if why is not None:
                    fields |= why.fields
        except Exception as e:  # noqa: BLE001 (a bad record must not break its caller)
            message = f"a log line could not be read ({type(e).__name__})"
        _write(level, message or record.name, record.name, "library_log", fields)


def _show_warning(
    message: Warning | str,
    category: type[Warning],
    filename: str,
    lineno: int,
    file: TextIO | None = None,
    line: str | None = None,
) -> None:
    del filename, lineno, file, line
    _write(
        "WARN",
        str(message),
        "py.warnings",
        "library_log",
        {"category": category.__name__},
    )


@contextmanager
def library_lines() -> Generator[None]:
    """While open, what Python's libraries log or warn about comes out as lines like ours.

    FastMCP gives its logger a handler of its own that prints to stderr; every such handler is
    taken off meanwhile, so nothing is written twice or in another shape.
    """
    root = logging.getLogger()
    loggers = [
        each
        for each in logging.root.manager.loggerDict.values()
        if isinstance(each, logging.Logger) and (each.handlers or not each.propagate)
    ]
    before = [(each, each.handlers[:], each.propagate) for each in (root, *loggers)]
    level, show = root.level, warnings.showwarning
    for each in (root, *loggers):
        each.handlers = []
        each.propagate = True
    root.addHandler(_Lines())
    root.setLevel(logging.WARNING)
    warnings.showwarning = _show_warning
    try:
        yield
    finally:
        warnings.showwarning = show
        root.setLevel(level)
        for each, handlers, propagate in before:
            each.handlers = handlers
            each.propagate = propagate
