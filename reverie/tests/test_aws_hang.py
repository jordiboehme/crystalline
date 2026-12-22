"""An AWS request that hangs: the loops go on, a stop still ends the process, and the log says it."""

import asyncio
import json
import os
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

import httpx2
import pytest

from reverie import agent, log
from reverie import run as run_module
from reverie.config import LoopSettings
from reverie.contract import Loop
from reverie.ctl import CtlClient
from reverie.log import Secret
from reverie.main import cli
from reverie.pricing import Meter
from reverie.run import RunResult, run_one
from reverie.threads import in_thread
from tests.fakes.aws import FakeAWS
from tests.fakes.crystalline import FakeCrystalline
from tests.test_main import env_for, fake_in_thread
from tests.test_run import SUMMARY, TOKEN, events, settings_for

CLAUDE = "eu.anthropic.claude-sonnet-5-5"


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    yield
    log.clear_secrets()


def test_a_stop_ends_the_process_while_bedrock_hangs(tmp_path: Path) -> None:
    """The real process: before, it waited for the request after it had logged `stopped`."""
    with FakeAWS("hang") as aws, fake_in_thread() as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        env = os.environ | env_for(fake.url, tmp_path, REVERIE_MODEL_ID=CLAUDE)
        env["AWS_ENDPOINT_URL_BEDROCK_RUNTIME"] = aws.url
        with subprocess.Popen(
            [sys.executable, "-m", "reverie.main"],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ) as process:
            try:
                deadline = time.monotonic() + 30
                while not fake.leases or not aws.paths:
                    assert time.monotonic() < deadline
                    time.sleep(0.02)
                time.sleep(0.3)  # the request of the run is on its way
                process.send_signal(signal.SIGTERM)
                began = time.monotonic()
                out, err = process.communicate(timeout=15)
                took = time.monotonic() - began
            finally:
                process.kill()
        records = list(fake.records)
    assert process.returncode == 0, err
    assert took < 10, took
    assert err == ""
    names = [json.loads(line)["event"] for line in out.splitlines()]
    assert names[-1] == "stopped" and "run_recorded" in names
    assert [r["report"]["outcome"] for r in records] == ["failed"]


async def _run(
    fake: FakeCrystalline, make: Any, stopping: asyncio.Event | None = None
) -> RunResult:
    async with httpx2.AsyncClient() as http:
        return await run_one(
            Loop.REFLECT,
            "eng",
            CtlClient(fake.url, Secret(TOKEN), http),
            settings_for(fake.url, Loop.REFLECT),
            make,
            stopping or asyncio.Event(),
        )


async def test_the_model_is_built_beside_the_event_loop() -> None:
    """Building it can ask the Pod Identity agent or STS, which may take many seconds."""
    built_in: list[threading.Thread] = []
    go_on = threading.Event()

    def make(_s: LoopSettings) -> Any:
        built_in.append(threading.current_thread())
        # Set by the event loop below: a build on that loop would wait in vain.
        assert go_on.wait(5)
        raise RuntimeError("no model here")

    async with FakeCrystalline(token=TOKEN) as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        going = asyncio.create_task(_run(fake, make))
        async with asyncio.timeout(5):
            while not built_in:
                await asyncio.sleep(0.01)
        go_on.set()
        assert await going is RunResult.RECORDED_FAILED
        assert fake.leases == {}
        assert "no model here" in fake.records[0]["report"]["summary"]
    assert built_in[0] is not threading.main_thread()


async def test_a_stop_while_the_model_is_built_records_the_run() -> None:
    never, began = threading.Event(), threading.Event()

    def make(_s: LoopSettings) -> Any:
        began.set()
        never.wait(30)

    stopping = asyncio.Event()
    async with FakeCrystalline(token=TOKEN) as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        going = asyncio.create_task(_run(fake, make, stopping))
        async with asyncio.timeout(5):
            while not began.is_set():
                await asyncio.sleep(0.01)
            stopping.set()
            assert await going is RunResult.RECORDED_FAILED
        never.set()
        report = fake.records[0]["report"]
        assert fake.leases == {}
    assert "stopped by a signal" in report["summary"]


async def _ask(aws: FakeAWS, monkeypatch: pytest.MonkeyPatch) -> agent.AgentResult:
    from pydantic_ai.models import override_allow_model_requests

    monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
    s = settings_for("http://x", Loop.REFLECT, model_id=CLAUDE).loops[Loop.REFLECT]
    async with FakeCrystalline(token=TOKEN) as fake:
        toolset = agent.crystalline_toolset(
            fake.url, Secret(TOKEN), "eng", Loop.REFLECT, []
        )
        with override_allow_model_requests(True):
            model = agent.bedrock_model(CLAUDE, "eu-central-1", None)
            return await agent.run_agent(
                model, toolset, "p", s, Loop.REFLECT, domain="eng", meter=Meter()
            )


async def test_a_request_without_an_answer_is_told_and_not_sent_again(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(agent, "MODEL_SLOW_S", 0.05)
    monkeypatch.setattr(agent, "BEDROCK_READ_LIMIT_S", 0.4)
    with FakeAWS("hang") as aws:
        result = await _ask(aws, monkeypatch)
        # Once, not three times over: a second try would wait the whole limit again.
        assert len(aws.paths) == 1
    assert result.ended.kind.value == "exited_error"
    (line,) = events(capsys.readouterr().out, "model_slow")
    assert (line["loop"], line["domain"], line["seconds"]) == ("reflect", "eng", 0.05)


async def test_a_throttled_request_is_still_sent_again(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS(
        (429, "ThrottlingException", "slow down"), "text", text=SUMMARY
    ) as aws:
        result = await _ask(aws, monkeypatch)
        assert len(aws.paths) == 2
        assert aws.paths[0].endswith("/converse-stream")
    assert result.ended.kind.value == "exited_ok" and result.last_text == SUMMARY
    assert events(capsys.readouterr().out, "model_slow") == []


def test_the_limits_of_a_bedrock_request() -> None:
    # The read limit counts between two pieces of a streamed answer, but over a whole answer
    # that is not streamed, so it stays long.
    assert agent.BEDROCK_READ_LIMIT_S == 300 and agent.BEDROCK_CONNECT_LIMIT_S == 15
    assert agent.MODEL_SLOW_S == 60


def test_the_loops_do_not_wait_for_the_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS("hang") as aws, fake_in_thread() as fake:
        fake.domain(Loop.REFLECT, "eng")
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)

        beat = threading.Event()
        write = log.event

        def event(name: str, message: str, /, **fields: Any) -> None:
            write(name, message, **fields)
            if name == "beat":
                beat.set()

        monkeypatch.setattr(log, "event", event)

        def stop() -> None:
            # The first beat's line is written while the check hangs.
            beat.wait(5)
            aws.asked.wait(5)
            os.kill(os.getpid(), signal.SIGTERM)

        threading.Thread(target=stop, daemon=True).start()
        assert cli(env=env_for(fake.url, tmp_path, REVERIE_MODEL_ID=CLAUDE)) == 0
        assert aws.asked.is_set()
    names = [json.loads(x)["event"] for x in capsys.readouterr().out.splitlines()]
    assert "start_checks_passed" in names and "beat" in names
    assert "bedrock_check_failed" not in names


HANGING_DNS = """
import socket, time
real = socket.getaddrinfo
def slow(host, *a, **k):
    if host in ("slow.invalid", b"slow.invalid"):
        open(__import__("os").environ["ASKED"], "w").close()
        time.sleep(20)
    return real(host, *a, **k)
socket.getaddrinfo = slow
from reverie.main import entry
entry()
"""


def test_a_stop_ends_the_process_while_the_name_lookup_hangs(tmp_path: Path) -> None:
    asked = tmp_path / "asked"
    env = os.environ | env_for("http://slow.invalid", tmp_path, ASKED=str(asked))
    with subprocess.Popen(
        [sys.executable, "-c", HANGING_DNS],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ) as process:
        try:
            deadline = time.monotonic() + 30
            while not asked.exists():
                assert time.monotonic() < deadline
                time.sleep(0.02)
            process.send_signal(signal.SIGTERM)
            began = time.monotonic()
            out, err = process.communicate(timeout=30)
            took = time.monotonic() - began
        finally:
            process.kill()
    assert process.returncode == 0 and err == ""
    assert took < 5, took
    assert json.loads(out.splitlines()[-1])["event"] == "stopped"


@pytest.mark.parametrize("error", [StopIteration("x"), SystemExit(3), GeneratorExit()])
async def test_a_thread_that_ends_oddly_still_settles(error: BaseException) -> None:
    def work() -> None:
        raise error

    async with asyncio.timeout(2):
        with pytest.raises(RuntimeError, match=type(error).__name__) as e:
            await in_thread(work)
    assert e.value.__cause__ is error


async def test_the_clock_of_an_answered_request_is_stopped(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(agent, "MODEL_SLOW_S", 0.05)
    note = agent._SlowNote(Loop.REFLECT, "eng")  # pyright: ignore[reportPrivateUsage]
    async with note:
        note.watch(True)
        note.watch(False)  # answered: a tool runs now
        await asyncio.sleep(0.12)
        assert events(capsys.readouterr().out, "model_slow") == []
        note.watch(True)
    await asyncio.sleep(0.12)  # the run ended
    assert events(capsys.readouterr().out, "model_slow") == []


async def test_a_failed_setup_stops_the_renewer(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stopped: list[int] = []
    real = run_module._Renewer.stop  # pyright: ignore[reportPrivateUsage]

    async def stop(self: Any) -> None:
        # Before the record, which releases the lease: no renew may follow it.
        stopped.append(len(fake.records))
        await real(self)

    monkeypatch.setattr(run_module._Renewer, "stop", stop)  # pyright: ignore[reportPrivateUsage]

    def broken(_s: LoopSettings) -> Any:
        raise RuntimeError("no model here")

    async with FakeCrystalline(token=TOKEN) as fake:
        fake.domain(Loop.REFLECT, "eng").due = True
        assert await _run(fake, broken) is RunResult.RECORDED_FAILED
    assert stopped == [0]
