"""One JSON line per event on stdout; secrets never reach a line."""

import json
import sys
from datetime import UTC, datetime
from typing import Any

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


def _clean(value: Any) -> Any:
    if isinstance(value, Secret):
        return REDACTED
    if isinstance(value, str):
        # Longest first, so a secret that contains another is replaced whole.
        for secret in sorted(_secrets, key=len, reverse=True):
            value = value.replace(secret, REDACTED)
        return value
    if isinstance(value, dict):
        return {_clean(str(k)): _clean(v) for k, v in value.items()}  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType]
    if isinstance(value, list | tuple | set | frozenset):
        return [_clean(v) for v in value]  # pyright: ignore[reportUnknownVariableType]
    return value


def redact(text: str) -> str:
    """`text` with every registered secret replaced by `[secret]`."""
    return str(_clean(text))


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

    Redacted first, so a cut never splits a secret and leaves part of it behind.
    """
    text = str(e)
    return cut(redact(f"{type(e).__name__}: {text}" if text else type(e).__name__))


# The keys every line starts with; a field of the same name is kept as `<key>_`.
_OWN_KEYS = frozenset({"ts", "event"})


def event(name: str, /, **fields: Any) -> None:
    """One line: the time, the event's name and its fields, every value redacted."""
    record: dict[str, Any] = {
        "ts": datetime.now(UTC).isoformat(),
        "event": _clean(name),
    }
    for key, value in fields.items():
        record[f"{key}_" if key in _OWN_KEYS else key] = _clean(value)
    sys.stdout.write(json.dumps(record, default=lambda o: _clean(str(o))) + "\n")
    sys.stdout.flush()
