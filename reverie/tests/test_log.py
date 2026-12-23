import ast
import json
import logging
import re
import ssl
import warnings
from pathlib import Path
from typing import Any

import pytest

from reverie import log
from reverie.log import Secret

STAMP = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{6}Z")
# `level` is a keyword of `event` itself, so no field can have that name.
OWN = ("timestamp", "message", "target", "event")
SRC = Path(log.__file__).parent


@pytest.fixture(autouse=True)
def _clean_secrets() -> None:
    log.clear_secrets()


def test_secret_redacted(capsys: pytest.CaptureFixture[str]) -> None:
    log.register_secret("cag_abc123")
    log.event(
        "x",
        "a message",
        token="cag_abc123",
        nested={"a": ["cag_abc123"]},
        wrapped=Secret("other"),
    )
    line = capsys.readouterr().out
    assert "cag_abc123" not in line
    assert "other" not in line
    data = json.loads(line)
    assert data["token"] == "[secret]"
    assert data["nested"] == {"a": ["[secret]"]}
    assert data["wrapped"] == "[secret]"


def test_secret_inside_a_longer_string_is_redacted(
    capsys: pytest.CaptureFixture[str],
) -> None:
    log.register_secret("cag_abc123")
    log.event("x", "header Bearer cag_abc123 failed", msg="cag_abc123")
    assert "cag_abc123" not in capsys.readouterr().out


def test_one_json_line_per_event(capsys: pytest.CaptureFixture[str]) -> None:
    log.event("one", "the first", loop="reflect", n=1)
    log.event("two", "the second", level="ERROR")
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 2
    first = json.loads(lines[0])
    assert first["event"] == "one"
    assert first["loop"] == "reflect"
    assert first["n"] == 1
    # The shape of Crystalline's own JSON log.
    assert list(first)[:5] == ["timestamp", "level", "message", "target", "event"]
    assert STAMP.fullmatch(first["timestamp"])
    assert (first["level"], first["message"]) == ("INFO", "the first")
    assert first["target"] == "reverie"
    second = json.loads(lines[1])
    assert (second["event"], second["level"]) == ("two", "ERROR")


def test_redact_replaces_registered_secrets() -> None:
    log.register_secret("cag_redact_me")
    try:
        assert log.redact("a cag_redact_me b") == "a [secret] b"
    finally:
        log.clear_secrets()


def test_a_field_never_replaces_the_time_or_the_name(
    capsys: pytest.CaptureFixture[str],
) -> None:
    log.event("one", "said", **{k: "mine" for k in OWN}, name="a name")
    data = json.loads(capsys.readouterr().out)
    assert data["event"] == "one"
    assert data["message"] == "said" and data["level"] == "INFO"
    assert all(data[k] != "mine" and data[f"{k}_"] == "mine" for k in OWN)
    assert data["name"] == "a name"


RESERVED = ("status", "severity", "host", "service", "source")


def test_a_field_with_a_name_log_viewers_read_is_renamed(
    capsys: pytest.CaptureFixture[str],
) -> None:
    log.event("one", "said", level="ERROR", **{k: "mine" for k in RESERVED})
    data = json.loads(capsys.readouterr().out)
    assert data["level"] == "ERROR"
    assert all(k not in data and data[f"{k}_"] == "mine" for k in RESERVED)


def test_the_event_name_is_redacted_too(capsys: pytest.CaptureFixture[str]) -> None:
    log.register_secret("cag_abc123")
    log.event("seen cag_abc123", "x")
    assert "cag_abc123" not in capsys.readouterr().out


def test_a_long_error_text_is_cut_and_marked() -> None:
    text = log.error_text(RuntimeError("x" * 5000))
    assert len(text.encode()) <= log.ERROR_TEXT_MAX_BYTES
    assert text.startswith("RuntimeError: xxx") and text.endswith("…")
    assert log.error_text(RuntimeError("short")) == "RuntimeError: short"


def test_the_cut_counts_bytes_and_never_splits_a_character() -> None:
    for pad in range(4):
        text = log.error_text(RuntimeError("a" * pad + "\U0001f600" * 2000))
        data = text.encode()
        assert len(data) <= log.ERROR_TEXT_MAX_BYTES
        assert data.decode() == text  # whole characters only
        assert text.endswith("\U0001f600…")


def test_the_worst_summary_of_an_error_stays_within_crystallines_limit() -> None:
    # crates/core/src/automation.rs:22 (SUMMARY_MAX_BYTES = 2048) at v0.40.2: the error, its
    # sentence and the not-shared prefix must fit, whatever the error's characters.
    from reverie.contract import RUN_NOT_SHARED
    from reverie.judge import Ended, EndKind, Session, judge

    error = log.error_text(RuntimeError("\U0001f600" * 5000))
    session = Session(succeeded=False, wrote=True, read_queue=True, max_turns=False)
    for kind in (EndKind.EXITED_ERROR, EndKind.BROKEN, EndKind.RENEW_FAILED):
        _, text, _ = judge(Ended(kind, error), None, 20, session)
        assert len(f"{RUN_NOT_SHARED}\n\n{text}".encode()) <= 2048, kind


def test_a_secret_across_the_cut_never_shows() -> None:
    secret = "cag_" + "s" * 60
    log.register_secret(secret)
    limit = log.ERROR_TEXT_MAX_BYTES
    for at in range(limit - 80, limit + 5):
        message = "y" * (at - len("RuntimeError: ")) + secret + "z" * 300
        text = log.error_text(RuntimeError(message))
        assert len(text.encode()) <= limit
        assert "cag_" not in text, at
        assert "ssssssssss" not in text, at


PLANTED = "PLANTEDplantedPLANTED1234"


@pytest.mark.parametrize(
    "text",
    [
        f"Authorization: Bearer {PLANTED}",
        f"{{'authorization': 'Bearer {PLANTED}'}}",
        f"(b'Authorization', b'Bearer {PLANTED}')",
        f"Authorization: Basic {PLANTED}",
        f"AWS4-HMAC-SHA256 Credential=x, Signature={'0123456789abcdef' * 4}",
        f"sent bearer {PLANTED} away",
        f"https://b.example/x?X-Amz-Security-Token={PLANTED}&X-Amz-Date=1",
        f"https://b.example/x?X-Amz-Date=1&X-Amz-Signature={PLANTED}",
        f"https://b.example/x?token={PLANTED}",
        f"x-amz-security-token:{PLANTED}",
        f"{{'SecretAccessKey': '{PLANTED}', 'SessionToken': '{PLANTED}'}}",
        f"aws_secret_access_key={PLANTED}",
        f"http://user:{PLANTED}@proxy.example:3128",
        f"http://{PLANTED}@proxy.example:3128",
        "a cag_0123456789abcdef0123456789abcdef b",
        "key AKIAPLANTEDPLANTED12 and ASIAPLANTEDPLANTED12",
        f"ABSK{PLANTED}",
        f"bedrock-api-key-{PLANTED}",
        f"eyJhbGciOiJ9.{PLANTED}.{PLANTED}",
    ],
)
def test_what_looks_like_a_secret_never_shows(
    text: str, capsys: pytest.CaptureFixture[str]
) -> None:
    log.event("x", text, error=log.error_text(RuntimeError(text)), deep=[{"a": text}])
    out = capsys.readouterr().out
    for part in (PLANTED, "0123456789abcdef", "PLANTEDPLANTED12"):
        assert part not in out
    assert log.REDACTED in out


@pytest.mark.parametrize(
    "text",
    [
        "the token does not belong to an agent",
        "the bearer of this message",
        "https://crystalline.example/api/v1/ctl answered",
        "check the authorization: it is off",
        "key: value, tokens=12",
    ],
)
def test_ordinary_words_stay(text: str) -> None:
    assert log.redact(text) == text


def lines(capsys: pytest.CaptureFixture[str]) -> list[dict[str, Any]]:
    got = capsys.readouterr()
    assert got.err == ""
    return [json.loads(line) for line in got.out.splitlines()]


def test_a_librarys_lines_have_the_same_shape(
    capsys: pytest.CaptureFixture[str],
) -> None:
    log.register_secret("cag_abc123")
    lib = logging.getLogger("some.library")
    with log.library_lines():
        lib.debug("sent cag_abc123")
        lib.info("fine")
        lib.warning("odd: %s", "cag_abc123")
        try:
            raise RuntimeError(f"Authorization: Bearer {PLANTED}") from ssl.SSLError()
        except RuntimeError:
            lib.exception("broke")
        with warnings.catch_warnings():
            warnings.simplefilter("always")
            warnings.showwarning = log._show_warning  # pyright: ignore[reportPrivateUsage]
            warnings.warn("old thing", DeprecationWarning, stacklevel=1)
    odd, broke, old = lines(capsys)
    assert {e["event"] for e in (odd, broke, old)} == {"library_log"}
    assert (odd["level"], odd["target"]) == ("WARN", "some.library")
    assert odd["message"] == "odd: [secret]"
    assert (broke["level"], broke["message"]) == ("ERROR", "broke")
    assert broke["error"] == "RuntimeError: Authorization: [secret]"
    assert broke["cause"] == "tls" and broke["at"].startswith("test_log.py:")
    assert (old["target"], old["category"]) == ("py.warnings", "DeprecationWarning")
    assert old["message"] == "old thing"


def test_a_librarys_own_handler_is_silent_meanwhile(
    capsys: pytest.CaptureFixture[str],
) -> None:
    lib = logging.getLogger("a.library.with.a.handler")
    own = logging.StreamHandler()
    lib.addHandler(own)
    lib.propagate = False
    try:
        with log.library_lines():
            lib.error("once")
        assert [e["message"] for e in lines(capsys)] == ["once"]
        assert lib.handlers == [own] and lib.propagate is False
    finally:
        lib.removeHandler(own)


def test_a_library_line_that_cannot_be_read_breaks_nobody(
    capsys: pytest.CaptureFixture[str],
) -> None:
    with log.library_lines():
        logging.getLogger("lib").warning("%d", "no number")
    (line,) = lines(capsys)
    assert line["message"] == "a log line could not be read (TypeError)"


def calls_of_event() -> list[tuple[str, ast.Call]]:
    found: list[tuple[str, ast.Call]] = []
    for path in sorted(SRC.glob("*.py")):
        for node in ast.walk(ast.parse(path.read_text())):
            if isinstance(node, ast.Call) and ast.unparse(node.func) == "log.event":
                found.append((f"{path.name}:{node.lineno}", node))
    return found


def test_every_event_has_a_message() -> None:
    calls = calls_of_event()
    assert len(calls) > 30
    for at, node in calls:
        assert len(node.args) == 2, at
        said = node.args[1]
        assert not (isinstance(said, ast.Constant) and not said.value), at


def test_the_readme_names_every_event() -> None:
    readme = (SRC.parents[1] / "README.md").read_text()
    for at, node in calls_of_event():
        for name in ast.walk(node.args[0]):
            if isinstance(name, ast.Constant):
                assert f"| `{name.value}` |" in readme, f"{at}: {name.value}"
    assert "| `library_log` |" in readme


@pytest.mark.parametrize(
    ("seconds", "text"),
    [
        (0.4, "0s"),
        (12.9, "12s"),
        (59.99, "59s"),
        (60, "1m 0s"),
        (252.3, "4m 12s"),
        (3599.9, "59m 59s"),
        (3600, "1h 0m"),
        (3899, "1h 4m"),
        (90000, "25h 0m"),
    ],
)
def test_a_time_reads_in_a_sentence(seconds: float, text: str) -> None:
    assert log.lasted(seconds) == text
