import json

import pytest

from consolidator import log
from consolidator.log import Secret


@pytest.fixture(autouse=True)
def _clean_secrets() -> None:
    log.clear_secrets()


def test_secret_redacted(capsys: pytest.CaptureFixture[str]) -> None:
    log.register_secret("cag_abc123")
    log.event(
        "x", token="cag_abc123", nested={"a": ["cag_abc123"]}, wrapped=Secret("other")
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
    log.event("x", msg="header Bearer cag_abc123 failed")
    assert "cag_abc123" not in capsys.readouterr().out


def test_one_json_line_per_event(capsys: pytest.CaptureFixture[str]) -> None:
    log.event("one", loop="reflect", n=1)
    log.event("two")
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 2
    first = json.loads(lines[0])
    assert first["event"] == "one"
    assert first["loop"] == "reflect"
    assert first["n"] == 1
    assert "ts" in first
    assert json.loads(lines[1])["event"] == "two"


def test_redact_replaces_registered_secrets() -> None:
    log.register_secret("cag_redact_me")
    try:
        assert log.redact("a cag_redact_me b") == "a [secret] b"
    finally:
        log.clear_secrets()


def test_a_field_never_replaces_the_time_or_the_name(
    capsys: pytest.CaptureFixture[str],
) -> None:
    log.event("one", ts="mine", event="also mine", name="a name")
    data = json.loads(capsys.readouterr().out)
    assert data["event"] == "one"
    assert data["ts"] != "mine"
    assert data["ts_"] == "mine"
    assert data["event_"] == "also mine"
    assert data["name"] == "a name"


def test_the_event_name_is_redacted_too(capsys: pytest.CaptureFixture[str]) -> None:
    log.register_secret("cag_abc123")
    log.event("seen cag_abc123")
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
    from consolidator.contract import RUN_NOT_SHARED
    from consolidator.judge import Ended, EndKind, Session, judge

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
