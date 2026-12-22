"""The entry point: exit codes, the stop on SIGTERM and the heartbeat (design D8, D10, D11).

`cli()` runs its own event loop, so these tests are plain functions and the fake Crystalline
serves from a thread of its own. SIGTERM is sent to this very process, which `cli()` handles.
"""

import asyncio
import json
import os
import signal
import socket
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import pytest
from pydantic_ai.messages import TextPart

from reverie import beats, log
from reverie.contract import Loop
from reverie.main import cli, main
from tests.fakes.crystalline import FakeCrystalline
from tests.test_run import SUMMARY, Script

TOKEN = "agent-token"
UNKNOWN_MODEL = "eu.example.unknown-model-1"


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    yield
    log.clear_secrets()


@contextmanager
def fake_in_thread(**kwargs: Any) -> Iterator[FakeCrystalline]:
    fake = FakeCrystalline(token=TOKEN, **kwargs)
    loop = asyncio.new_event_loop()
    ready = threading.Event()

    def serve() -> None:
        asyncio.set_event_loop(loop)
        loop.run_until_complete(fake.__aenter__())
        ready.set()
        loop.run_forever()

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    assert ready.wait(10)
    try:
        yield fake
    finally:
        asyncio.run_coroutine_threadsafe(fake.__aexit__(None, None, None), loop).result(
            10
        )
        loop.call_soon_threadsafe(loop.stop)
        thread.join(10)
        loop.close()


def env_for(url: str, tmp_path: Path, **extra: str) -> dict[str, str]:
    return {
        "CRYSTALLINE_REMOTE_URL": url,
        "CRYSTALLINE_REMOTE_TOKEN": TOKEN,
        "AWS_REGION": "eu-central-1",
        "REVERIE_MODEL_ID": UNKNOWN_MODEL,
        "REVERIE_HEARTBEAT_PATH": str(tmp_path / "heartbeat"),
        **extra,
    }


def lines(out: str) -> list[dict[str, Any]]:
    return [json.loads(line) for line in out.splitlines() if line.strip()]


def but_bedrock(out: str) -> list[dict[str, Any]]:
    """The lines without those about Bedrock, whose check runs beside everything."""
    return [e for e in lines(out) if not e["event"].startswith("bedrock_")]


def closed_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def test_cap_without_price_exits_2(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    env = env_for(
        f"http://127.0.0.1:{closed_port()}",
        tmp_path,
        REVERIE_MAX_COST_USD="1",
    )
    assert cli(env=env) == 2
    (line,) = lines(capsys.readouterr().out)
    assert line["event"] == "config_error"
    assert "REVERIE_MAX_COST_USD" in line["error"]
    # Refused before any network call or file: the heartbeat never started.
    assert not (tmp_path / "heartbeat").exists()


def test_bad_setting_exits_2(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    env = env_for("http://127.0.0.1:1", tmp_path, REVERIE_MAX_PARALLEL="zero")
    assert cli(env=env) == 2
    (line,) = lines(capsys.readouterr().out)
    assert "REVERIE_MAX_PARALLEL" in line["error"]


def test_start_unreachable_server_exits_nonzero(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    url = f"http://127.0.0.1:{closed_port()}"
    assert cli(env=env_for(url, tmp_path)) == 2
    out = capsys.readouterr().out
    (line,) = but_bedrock(out)
    assert line["event"] == "start_refused"
    assert url in line["error"] and "could not be reached" in line["error"]
    assert TOKEN not in out and "Traceback" not in out


def test_start_refused_skills_exits_2(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    with fake_in_thread(serve_skills=False) as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        assert cli(env=env_for(fake.url, tmp_path)) == 2
        assert fake.leases == {} and fake.records == []
    line = lines(capsys.readouterr().out)[-1]
    assert line["event"] == "start_refused" and "skills" in line["error"]


def test_sigterm_records_and_exits_zero(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    script = Script([None], on_block=lambda: os.kill(os.getpid(), signal.SIGTERM))
    with fake_in_thread() as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        started = time.monotonic()
        code = cli(env=env_for(fake.url, tmp_path), model_factory=script.factory())
        took = time.monotonic() - started
        records = list(fake.records)
        leases = dict(fake.leases)
    assert code == 0
    assert took < 25, took
    assert script.blocked.is_set()
    (record,) = records
    assert record["report"]["outcome"] == "failed"
    assert record["report"]["failure_kind"] == "transient"
    assert leases == {}
    out = capsys.readouterr().out
    assert TOKEN not in out
    names = [e["event"] for e in lines(out)]
    assert "signal" in names and names[-1] == "stopped"
    # SIGTERM's default action is back: the handler was removed.
    assert signal.getsignal(signal.SIGTERM) == signal.SIG_DFL


def test_heartbeat_file_touched_on_its_own_timer(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(beats, "HEARTBEAT_INTERVAL_S", 0.05)
    beat = tmp_path / "heartbeat"
    moved = threading.Event()

    def watch() -> None:
        deadline = time.monotonic() + 10
        while not beat.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        os.utime(beat, (0, 0))
        while beat.stat().st_mtime == 0 and time.monotonic() < deadline:
            time.sleep(0.01)
        if beat.stat().st_mtime > 0:
            moved.set()
        os.kill(os.getpid(), signal.SIGTERM)

    with fake_in_thread() as fake:
        env = env_for(
            fake.url,
            tmp_path,
            REVERIE_REFLECT_SCHEDULE="",
            REVERIE_EVOLVE_SCHEDULE="0 3 * * *",
        )
        watcher = threading.Thread(target=watch, daemon=True)
        watcher.start()
        assert cli(env=env) == 0
        watcher.join(10)
    assert moved.is_set()
    assert beat.stat().st_mtime > 0


def test_sigterm_during_start_checks_exits_zero_at_once(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    with fake_in_thread() as fake:
        real = fake._verb  # pyright: ignore[reportPrivateUsage]

        def slow_status(body: dict[str, Any]) -> dict[str, Any]:
            if body.get("cmd") == "automation_status":
                os.kill(os.getpid(), signal.SIGTERM)
                time.sleep(3)
            return real(body)

        fake._verb = slow_status  # pyright: ignore[reportPrivateUsage]
        fake.domain(Loop.REFLECT, "eng").due = True
        started = time.monotonic()
        assert cli(env=env_for(fake.url, tmp_path)) == 0
        took = time.monotonic() - started
    assert took < 2.5, took
    names = [e["event"] for e in but_bedrock(capsys.readouterr().out)]
    assert names == ["signal", "stopped"]


def test_an_unexpected_start_error_is_one_line_and_exit_2(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from reverie import main

    async def broken(*_a: Any) -> str | None:
        raise RuntimeError("a bug in the checks")

    monkeypatch.setattr(main, "start_checks", broken)
    url = f"http://127.0.0.1:{closed_port()}"
    assert cli(env=env_for(url, tmp_path)) == 2
    out = capsys.readouterr().out
    (line,) = but_bedrock(out)
    assert line["event"] == "start_refused"
    assert line["error"] == "RuntimeError: a bug in the checks"
    assert "Traceback" not in out


def test_a_refused_host_header_exits_2_naming_the_url(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # Crystalline behind a host check answers 400 with a text body: no protocol answer.
    with fake_in_thread() as fake:
        fake.ctl_answer = (400, "Invalid Host header")
        assert cli(env=env_for(fake.url, tmp_path)) == 2
        url = fake.url
    out = capsys.readouterr().out
    (line,) = but_bedrock(out)
    assert line["event"] == "start_refused"
    assert url in line["error"] and "400" in line["error"]
    assert TOKEN not in out


def test_a_dead_loop_exits_nonzero(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def broken(_self: beats.Runner, _loop: Loop) -> float:
        raise RuntimeError("no wait")

    monkeypatch.setattr(beats.Runner, "_due_wait", broken)
    with fake_in_thread() as fake:
        assert cli(env=env_for(fake.url, tmp_path)) == 1
    names = [e["event"] for e in lines(capsys.readouterr().out)]
    assert "loop_died" in names and names[-1] == "stopped"


def test_an_older_server_seen_later_exits_2(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    with fake_in_thread() as fake:
        real = fake._verb  # pyright: ignore[reportPrivateUsage]

        def verb(body: dict[str, Any]) -> dict[str, Any]:
            answer = real(body)
            if body.get("cmd") == "automation_prompt":
                fake.version = "0.40.1"  # after the start check's prompt
            return answer

        fake._verb = verb  # pyright: ignore[reportPrivateUsage]
        fake.domain(Loop.REFLECT, "eng").due = True
        script = Script([[TextPart(SUMMARY)]])
        assert cli(env=env_for(fake.url, tmp_path), model_factory=script.factory()) == 2
        records = list(fake.records)
    # The run that saw the older server waited for the re-check: no lease, no record.
    assert records == []
    out = capsys.readouterr().out
    refused = [e for e in lines(out) if e["event"] == "start_refused"]
    assert len(refused) == 1 and "0.40.1" in refused[0]["error"]


def test_an_older_server_unchecked_at_start_takes_no_lease_and_exits_2(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """No domain at start (`version_not_checked`); the first run's prompt names 0.40.1."""
    with fake_in_thread(version="0.40.1") as fake:
        real = fake._verb  # pyright: ignore[reportPrivateUsage]

        def verb(body: dict[str, Any]) -> dict[str, Any]:
            answer = real(body)
            if body.get("cmd") == "automation_status":
                fake.domain(Loop.REFLECT, "eng").due = True  # after the start check
            return answer

        fake._verb = verb  # pyright: ignore[reportPrivateUsage]
        script = Script([[TextPart(SUMMARY)]])
        assert cli(env=env_for(fake.url, tmp_path), model_factory=script.factory()) == 2
        cmds = [c["cmd"] for c in fake.ctl_calls]
        records = list(fake.records)
    assert "automation_prompt" in cmds and "automation_lease_take" not in cmds
    assert records == []
    out = lines(capsys.readouterr().out)
    names = [e["event"] for e in out]
    assert "version_not_checked" in names and "server_version_changed" not in names
    (refused,) = [e for e in out if e["event"] == "start_refused"]
    assert "0.40.1" in refused["error"]


@pytest.mark.parametrize("flag", ["--help", "-h"])
def test_help_prints_usage_and_exits_0(
    flag: str, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # No setting is read: `docker run <image> --help` works with an empty environment.
    def no_settings(_: object) -> None:
        raise AssertionError("--help read the settings")

    monkeypatch.setattr("reverie.main.load_settings", no_settings)
    assert main([flag]) == 0
    out = capsys.readouterr().out
    assert out.startswith("usage: reverie")
    for name in (
        "CRYSTALLINE_REMOTE_URL",
        "REVERIE_REFLECT_SCHEDULE",
        "AWS_REGION",
    ):
        assert name in out
    # Self-contained: every D9 setting is named, with no pointer to a file outside the image.
    for name in (
        "REVERIE_POLL_INTERVAL_SECONDS",
        "REVERIE_DOMAINS",
        "REVERIE_MAX_PARALLEL",
        "REVERIE_MAX_ITEMS",
        "REVERIE_MAX_TURNS",
        "REVERIE_MAX_COST_USD",
        "REVERIE_PRICE_INPUT_PER_MTOK",
        "REVERIE_PRICE_OUTPUT_PER_MTOK",
        "REVERIE_SHARE",
        "REVERIE_LABEL",
        "REVERIE_TRANSCRIPT",
        "REVERIE_HEARTBEAT_PATH",
    ):
        assert name in out
    assert "README" not in out


def test_an_unknown_argument_prints_usage_and_exits_2(
    capsys: pytest.CaptureFixture[str],
) -> None:
    assert main(["--frobnicate"]) == 2
    captured = capsys.readouterr()
    assert captured.out == ""
    assert "--frobnicate" in captured.err and "usage: reverie" in captured.err


def test_main_without_arguments_runs_cli(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    for name, value in env_for("http://127.0.0.1:1", tmp_path).items():
        monkeypatch.setenv(name, value)
    monkeypatch.setenv("REVERIE_MAX_PARALLEL", "zero")
    assert main([]) == 2
    (line,) = lines(capsys.readouterr().out)
    assert line["event"] == "config_error"


def test_the_bedrock_check_ends_nothing(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    """A model that refuses is one ERROR line; the loops beat on until the stop."""
    from tests.fakes.aws import FakeAWS

    with FakeAWS((404, "ResourceNotFoundException", "no")) as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        with fake_in_thread() as fake:

            def stop() -> None:
                aws.asked.wait(10)
                time.sleep(0.3)
                os.kill(os.getpid(), signal.SIGTERM)

            threading.Thread(target=stop, daemon=True).start()
            env = env_for(fake.url, tmp_path, AWS_BEARER_TOKEN_BEDROCK="")
            assert cli(env=env) == 0
    found = lines(capsys.readouterr().out)
    names = [e["event"] for e in found]
    assert names[0] == "bedrock_ready"
    assert names.count("bedrock_check_failed") == 1
    assert "beat" in names and names[-1] == "stopped"


def test_a_bug_is_one_line_and_exit_1(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    from reverie import main

    def broken(*_a: Any) -> None:
        raise KeyError("a bug")

    monkeypatch.setattr(main, "load_settings", broken)
    assert cli(env=env_for("http://127.0.0.1:1", tmp_path)) == 1
    got = capsys.readouterr()
    (line,) = lines(got.out)
    assert (line["event"], line["level"]) == ("crashed", "ERROR")
    assert line["error"] == "KeyError: 'a bug'" and line["at"].startswith("test_main")
    assert got.err == ""


@pytest.mark.parametrize("login", ["reader:pl%40nted-pass", "pl@nted-pass", "me:x"])
def test_a_login_in_the_servers_url_never_shows(
    login: str, tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    host = f"127.0.0.1:{closed_port()}"
    assert cli(env=env_for(f"http://{login}@{host}", tmp_path)) == 2
    assert cli(env=env_for(f"htp://{login}@{host}", tmp_path)) == 2
    log.event("later", "the password pl@nted-pass alone")
    got = capsys.readouterr()
    refused = [e for e in lines(got.out) if e["event"] == "start_refused"]
    assert len(refused) == 1 and host in refused[0]["error"]
    shown = got.out + got.err
    assert f"{login}@" not in shown and "pl%40nted" not in shown
    if login != "me:x":
        assert "nted-pass" not in shown
