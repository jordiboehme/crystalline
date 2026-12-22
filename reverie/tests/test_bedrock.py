"""Bedrock at start and in a run, with real botocore against a local server (fakes/aws.py)."""

import asyncio
import http.client
import json
import re
import threading
import time
from pathlib import Path
from typing import Any

import httpx2
import pytest

from reverie import agent, bedrock, log
from reverie.contract import Loop
from reverie.log import Secret
from tests.fakes.aws import REQUEST_ID, FakeAWS
from tests.fakes.crystalline import FakeCrystalline
from tests.test_run import SUMMARY, TOKEN, events, go, settings_for

CLAUDE = "eu.anthropic.claude-sonnet-5-5"
UNKNOWN = "eu.example.unknown-model-1"
REGION = "eu-central-1"
KEY_ID, SECRET_KEY = "test-key-id", "test-secret-key"

type Line = dict[str, Any]


@pytest.fixture(autouse=True)
def _clean_secrets():  # pyright: ignore[reportUnusedFunction]
    log.clear_secrets()
    yield
    log.clear_secrets()


@pytest.fixture(autouse=True)
def _no_thread_left(monkeypatch: pytest.MonkeyPatch):  # pyright: ignore[reportUnusedFunction]
    """A check that was given up goes on in its thread, and would ask the next test's server."""
    del monkeypatch  # its endpoint stays set until the threads ended
    yield
    for thread in threading.enumerate():
        if thread.name == "reverie-aws":
            thread.join(10)
            assert not thread.is_alive()


def make(model: str) -> agent.BedrockConverseModel:
    return agent.bedrock_model(model, REGION, None, connect_s=1, read_s=5)


async def check(
    capsys: pytest.CaptureFixture[str], model: str = CLAUDE
) -> tuple[Line, str]:
    await bedrock.check_model(model, REGION, make)
    out = capsys.readouterr().out
    (line,) = [json.loads(x) for x in out.splitlines()]
    assert SECRET_KEY not in out and KEY_ID not in out
    return line, out


# --- which credentials --------------------------------------------------------


def test_the_kind_of_credentials(tmp_path: Path) -> None:
    file = tmp_path / "token"
    file.write_text("PLANTED")
    nowhere = {
        "AWS_SHARED_CREDENTIALS_FILE": str(tmp_path / "no"),
        "AWS_CONFIG_FILE": str(tmp_path / "no"),
    }
    irsa = {"AWS_ROLE_ARN": "PLANTED", "AWS_WEB_IDENTITY_TOKEN_FILE": str(file)}
    pod = {
        "AWS_CONTAINER_CREDENTIALS_FULL_URI": "http://169.254.170.23/v1/credentials",
        "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE": str(file),
    }
    keys = {"AWS_ACCESS_KEY_ID": "PLANTED", "AWS_SECRET_ACCESS_KEY": "PLANTED"}
    for env, kind in (
        ({"AWS_BEARER_TOKEN_BEDROCK": "PLANTED"} | irsa, "api_key"),
        (irsa, "irsa"),
        (pod, "pod_identity"),
        (keys, "other"),
        ({"AWS_CONFIG_FILE": str(file)}, "other"),
        ({"AWS_CONTAINER_CREDENTIALS_RELATIVE_URI": "/x"}, "other"),
        ({"AWS_ROLE_ARN": "PLANTED"}, "none"),
        ({}, "none"),
    ):
        found = bedrock.credentials(nowhere | env)
        assert (found.kind, found.problem) == (kind, None), env
        assert "PLANTED" not in repr(found)
    file.unlink()
    gone = bedrock.credentials(nowhere | irsa)
    assert gone.problem == "the file AWS_WEB_IDENTITY_TOKEN_FILE names does not exist"


def test_the_line_at_start(capsys: pytest.CaptureFixture[str], tmp_path: Path) -> None:
    settings = settings_for("http://x", Loop.REFLECT)
    bedrock.log_ready(settings, {"AWS_BEARER_TOKEN_BEDROCK": "PLANTED"})
    none = {
        "AWS_SHARED_CREDENTIALS_FILE": str(tmp_path / "no"),
        "AWS_CONFIG_FILE": str(tmp_path / "no"),
    }
    bedrock.log_ready(settings, none)
    out = capsys.readouterr().out
    assert "PLANTED" not in out
    key, nothing = events(out, "bedrock_ready")
    assert (key["level"], key["credentials"]) == ("INFO", "api_key")
    assert key["credentials_source"] == "AWS_BEARER_TOKEN_BEDROCK"
    assert (key["region"], key["models"]) == (REGION, [UNKNOWN])
    assert REGION in key["message"] and UNKNOWN in key["message"]
    # An instance role, which only the network shows, may still work.
    assert (nothing["level"], nothing["credentials"]) == ("INFO", "none")
    assert "none were found in the environment" in nothing["message"]
    assert "instance role" in nothing["message"]
    gone = none | {"AWS_ROLE_ARN": "r", "AWS_WEB_IDENTITY_TOKEN_FILE": "/no/file"}
    bedrock.log_ready(settings, gone)
    (missing,) = events(capsys.readouterr().out, "bedrock_ready")
    assert missing["level"] == "WARN" and missing["credentials_problem"]


# --- the check ----------------------------------------------------------------


@pytest.mark.parametrize(
    ("model", "verb"), [(CLAUDE, "/converse-stream"), (UNKNOWN, "/converse")]
)
async def test_a_model_that_answers(
    model: str,
    verb: str,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    with FakeAWS() as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        line, _ = await check(capsys, model)
        # The operation a run uses, and a request as small as it gets.
        (path,), (body,) = aws.paths, aws.bodies
    assert path.endswith(verb)
    assert set(body) == {"messages", "inferenceConfig"}
    assert body["inferenceConfig"] == {"maxTokens": bedrock.CHECK_MAX_TOKENS}
    assert (line["event"], line["level"]) == ("bedrock_check_passed", "INFO")
    assert line["model"] == model and line["elapsed"].endswith("s")


@pytest.mark.parametrize(
    ("status", "code", "message", "hint"),
    [
        (
            403,
            "AccessDeniedException",
            "r is not authorized to perform: bedrock:InvokeModelWithResponseStream",
            "may not do bedrock:InvokeModelWithResponseStream",
        ),
        (403, "AccessDeniedException", "You don't have access to it.", "is enabled"),
        (
            400,
            "ValidationException",
            "The provided model identifier is invalid.",
            "does not know the model",
        ),
        (400, "ValidationException", "on-demand throughput isn't supported", "profile"),
        (
            404,
            "ResourceNotFoundException",
            "Model not found",
            "does not know the model",
        ),
        (403, "ExpiredTokenException", "The token is expired", "have expired"),
        (403, "UnrecognizedClientException", "invalid token", "does not know these"),
        (429, "ThrottlingException", "Too many requests", "quota"),
        (503, "ServiceUnavailableException", "try later", "a problem of its own"),
    ],
)
async def test_a_model_that_refuses(
    status: int,
    code: str,
    message: str,
    hint: str,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr("time.sleep", lambda _s: None)  # pyright: ignore[reportUnknownLambdaType, reportUnknownArgumentType]
    with FakeAWS((status, code, message)) as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        line, _ = await check(capsys)
    assert (line["event"], line["level"]) == ("bedrock_check_failed", "ERROR")
    assert (line["aws_code"], line["http_status"]) == (code, status)
    assert line["aws_request_id"] == REQUEST_ID
    # A log viewer can take `status` for the severity and show the error as something else.
    assert "status" not in line
    assert line["aws_operation"] == "ConverseStream"
    assert line["error"] == f"{code}: {message}"
    assert hint in line["hint"]
    # A viewer that shows the message alone shows the reason and what to do.
    assert code in line["message"] and line["hint"] in line["message"]


INVALID = (400, "ValidationException", "The provided model identifier is invalid.")
NO_ENDING = "newer models have no such ending"


@pytest.mark.parametrize(
    ("model", "answer", "told"),
    [
        ("eu.anthropic.claude-sonnet-5-5-v1:0", INVALID, True),
        ("eu.anthropic.claude-sonnet-5-5-v12:3", INVALID, True),
        (CLAUDE, INVALID, False),
        ("eu.example.model-v1:0-more", INVALID, False),
        # The id is right: Bedrock refuses for another reason.
        (
            "eu.anthropic.claude-sonnet-5-5-v1:0",
            (403, "AccessDeniedException", "no access to it"),
            False,
        ),
    ],
)
async def test_an_invalid_id_with_a_version_ending_gets_a_hint(
    model: str,
    answer: tuple[int, str, str],
    told: bool,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    with FakeAWS(answer) as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        line, _ = await check(capsys, model)
    assert (NO_ENDING in line["hint"]) is told
    if answer is INVALID:
        assert "REVERIE_MODEL_ID" in line["hint"]


async def test_a_wrong_signature_shows_the_code_only(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    canonical = (
        "The request signature we calculated does not match. The Canonical String was "
        "'POST /model x-amz-security-token:PLANTEDsession host:PLANTEDhost'"
    )
    with FakeAWS((403, "SignatureDoesNotMatch", canonical)) as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        line, out = await check(capsys)
    assert line["error"] == "SignatureDoesNotMatch"
    assert "PLANTED" not in out and "Canonical" not in out


async def test_sts_that_refuses_the_role_is_told_from_bedrock(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    tmp_path: Path,
) -> None:
    token = tmp_path / "token"
    token.write_text("PLANTEDwebidentity")
    monkeypatch.delenv("AWS_ACCESS_KEY_ID")
    monkeypatch.delenv("AWS_SECRET_ACCESS_KEY")
    monkeypatch.setenv("AWS_ROLE_ARN", "arn:aws:iam::000000000000:role/r")
    monkeypatch.setenv("AWS_WEB_IDENTITY_TOKEN_FILE", str(token))
    text = "Not authorized to perform sts:AssumeRoleWithWebIdentity"
    with FakeAWS(sts=(403, "AccessDenied", text)) as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_STS", aws.url)
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        line, out = await check(capsys)
    assert line["aws_operation"] == "AssumeRoleWithWebIdentity"
    assert (line["aws_code"], line["http_status"]) == ("AccessDenied", 403)
    assert "trust policy" in line["hint"] and text in line["error"]
    assert "PLANTED" not in out


async def test_no_credentials(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv("AWS_ACCESS_KEY_ID")
    monkeypatch.delenv("AWS_SECRET_ACCESS_KEY")
    line, _ = await check(capsys)
    assert line["cause"] == "credentials"
    assert "NoCredentialsError" in line["cause_type"]
    assert "IRSA" in line["hint"]


async def test_bedrock_that_cannot_be_reached(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr("time.sleep", lambda _s: None)  # pyright: ignore[reportUnknownLambdaType, reportUnknownArgumentType]
    line, out = await check(capsys)
    assert line["cause"] == "refused"
    assert "could not be reached: the connection was refused" in line["message"]
    assert "VPC endpoint" in line["hint"]
    assert "127.0.0.1" not in out


async def test_a_proxys_login_never_shows(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr("time.sleep", lambda _s: None)  # pyright: ignore[reportUnknownLambdaType, reportUnknownArgumentType]
    monkeypatch.setenv("HTTP_PROXY", "http://me:PLANTEDlogin@127.0.0.1:9")
    monkeypatch.setenv("NO_PROXY", "")
    line, out = await check(capsys)
    assert line["event"] == "bedrock_check_failed" and line["cause"] == "proxy"
    assert "PLANTED" not in out


async def test_a_model_that_hangs_ends_at_the_limit_and_at_a_stop(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS("hang") as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        monkeypatch.setattr(bedrock, "CHECK_LIMIT_S", 0.2)
        line, _ = await check(capsys)
        assert line["cause"] == "timeout"
        assert "did not answer within 0.2 s" in line["error"]

        monkeypatch.setattr(bedrock, "CHECK_LIMIT_S", 30)
        aws.asked.clear()
        task = asyncio.create_task(bedrock.check_model(CLAUDE, REGION, make))
        async with asyncio.timeout(5):
            while not aws.asked.is_set():
                await asyncio.sleep(0.01)
        began = time.monotonic()
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        assert time.monotonic() - began < 1
    assert capsys.readouterr().out == ""


async def test_each_distinct_model_is_asked_once() -> None:
    from dataclasses import replace

    asked: list[str] = []

    def none(model: str) -> Any:
        asked.append(model)
        raise RuntimeError("no model here")

    one = settings_for("http://x", Loop.REFLECT, model_id=CLAUDE)
    other = settings_for("http://x", Loop.EVOLVE, model_id=CLAUDE)
    settings = replace(one, loops={**one.loops, **other.loops})
    await bedrock.check_models(settings, none)
    assert asked == [CLAUDE]


def test_the_checks_limits() -> None:
    # Three connects that never open, and botocore's waits between them, end before the check
    # does, so the line names the cause.
    assert bedrock.CHECK_LIMIT_S == 30
    assert 3 * bedrock.CONNECT_LIMIT_S < bedrock.CHECK_LIMIT_S
    assert bedrock.READ_LIMIT_S < bedrock.CHECK_LIMIT_S


# --- a run --------------------------------------------------------------------


async def run_outcome(
    aws: FakeAWS,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    model: str = CLAUDE,
    *,
    loop: Loop = Loop.REFLECT,
    instructions: str | None = None,
) -> tuple[Line, str, str]:
    """The `run_outcome` line of a run on `aws`, everything printed, and the recorded summary."""
    from pydantic_ai.models import override_allow_model_requests

    monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)

    class Bedrock:
        def factory(self) -> Any:
            return lambda _s: make(model)  # pyright: ignore[reportUnknownLambdaType]

    server = FakeCrystalline(token=TOKEN, instructions=instructions)
    async with server as fake, httpx2.AsyncClient() as http:
        fake.domain(loop, "eng").due = True
        with override_allow_model_requests(True):
            await go(fake, http, Bedrock(), loop=loop, model_id=model)  # pyright: ignore[reportArgumentType]
        summary = fake.records[0]["report"]["summary"]
    out = capsys.readouterr().out
    (line,) = events(out, "run_outcome")
    return line, out, summary


# What the server gives as the instructions of an MCP session (mcp.rs: http_arrival_info).
ROUTING = (
    "CRYSTALLINE KNOWLEDGE ROUTING\n\nDomains:\neng: how we build\nops: how we run it\n"
)
POINTER = "CRYSTALLINE KNOWLEDGE ROUTING\n\nCall list_domains.\n"
CACHE = {"cachePoint": {"type": "default"}}


@pytest.mark.parametrize("block", [ROUTING, POINTER])
async def test_a_reflect_run_gets_the_routing_block_after_the_prompt(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], block: str
) -> None:
    with FakeAWS("skills", "text", text=SUMMARY) as aws:
        line, out, _ = await run_outcome(aws, monkeypatch, capsys, instructions=block)
    assert line["outcome"] == "done"
    first, second = aws.bodies
    # The server's prompt as it is, then the block; the one cache point covers both. Pydantic AI
    # frames the block and says that a later one with the same id would replace it.
    prompt, routing, point = first["system"]
    assert prompt == {"text": "<fake prompt for reflect on eng>"}
    assert routing["text"].startswith(
        f'<pyai:context id="toolset:crystalline">\n{block.strip()}\n</pyai:context>\n'
    )
    assert point == CACHE
    assert first["messages"] == [{"role": "user", "content": [{"text": "."}]}]
    assert first["toolConfig"]["tools"][-1] == CACHE
    # The same prefix in the next request, or nothing of it is read from the cache.
    assert second["system"] == first["system"]
    assert second["toolConfig"] == first["toolConfig"]
    assert "ROUTING" not in json.dumps(second["messages"])
    assert json.dumps(second).count("cachePoint") <= 4
    # The log has its size only.
    assert line["routing_chars"] == len(block.strip())
    assert "KNOWLEDGE ROUTING" not in out


@pytest.mark.parametrize(
    ("loop", "block", "chars"),
    [
        (Loop.EVOLVE, ROUTING, None),
        (Loop.REFLECT, None, 0),
        (Loop.REFLECT, "", 0),
        (Loop.REFLECT, " \n", 0),
    ],
)
async def test_a_run_without_a_routing_block_sends_the_prompt_alone(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    loop: Loop,
    block: str | None,
    chars: int | None,
) -> None:
    with FakeAWS("skills", "text", text=SUMMARY) as aws:
        line, _, _ = await run_outcome(
            aws, monkeypatch, capsys, loop=loop, instructions=block
        )
    assert line["outcome"] == "done"
    assert line["routing_chars"] == chars
    for body in aws.bodies:
        assert body["system"] == [
            {"text": f"<fake prompt for {loop.value} on eng>"},
            CACHE,
        ]


async def test_a_run_that_bedrock_refuses_says_why(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS((403, "AccessDeniedException", "no access to it")) as aws:
        line, out, summary = await run_outcome(aws, monkeypatch, capsys)
    assert (line["level"], line["outcome"]) == ("ERROR", "failed")
    assert (line["aws_code"], line["http_status"]) == ("AccessDeniedException", 403)
    assert line["aws_request_id"] == REQUEST_ID and line["hint"]
    assert (line["region"], line["model"]) == (REGION, CLAUDE)
    assert line["detail"] == "AccessDeniedException: no access to it"
    assert "AccessDeniedException" in line["message"]
    # Not the whole response with its headers, as Pydantic AI's text has it.
    assert "HTTPHeaders" not in out and "HTTPHeaders" not in summary
    assert "AccessDeniedException" in summary


async def test_a_run_with_an_invalid_id_gets_the_same_hint(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS(INVALID) as aws:
        line, _, _ = await run_outcome(aws, monkeypatch, capsys, f"{CLAUDE}-v1:0")
    assert NO_ENDING in line["hint"]


async def test_an_answer_cut_at_the_maximum_is_named(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS(text=SUMMARY, stop="max_tokens") as aws:
        line, _, _ = await run_outcome(aws, monkeypatch, capsys)
    # Recorded as the summary block says (a known limit), and the line is odd.
    assert (line["outcome"], line["finish_reason"]) == ("done", "length")
    assert line["level"] == "WARN"
    assert re.fullmatch(
        r"the reflect run on eng ended: done, 1 item, after \d+s, under \$0\.01, "
        r"but the last answer was cut off \(length\)",
        line["message"],
    ), line["message"]


async def test_bedrocks_cache_tokens_are_part_of_the_input(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
):
    """Bedrock tells 8 input tokens beside the cache; Pydantic AI adds the cache to them."""
    cache = {"cacheReadInputTokens": 10_000, "cacheWriteInputTokens": 2_000}
    with FakeAWS(text=SUMMARY, cache=cache) as aws:
        line, _, _ = await run_outcome(aws, monkeypatch, capsys)
    assert line["requests"] == 1 and line["output_tokens"] == 1
    assert line["input_tokens"] == 12_008
    assert (line["cache_read_tokens"], line["cache_write_tokens"]) == (10_000, 2_000)
    # $2.20 in, $0.11 cache read, $2.75 cache write, $11 out.
    assert line["cost_usd"] == pytest.approx(
        (8 * 2.2 + 10_000 * 0.11 + 2_000 * 2.75 + 11) / 1_000_000
    )


async def test_an_answer_without_token_counts_has_no_known_cost(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    with FakeAWS(text=SUMMARY, counts=False) as aws:
        line, _, _ = await run_outcome(aws, monkeypatch, capsys)
    assert line["outcome"] == "done" and "cost unknown" in line["message"]
    assert (line["requests"], line["cost_usd"]) == (1, None)
    assert line["cost_error"] == "no token counts in the answer"


async def test_the_key_never_shows_when_bedrock_refuses_it(
    capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    key = "bedrock-key-sekrit"
    monkeypatch.setattr("time.sleep", lambda _s: None)  # pyright: ignore[reportUnknownLambdaType, reportUnknownArgumentType]
    monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", "https://127.0.0.1:9")

    def keyed(model: str) -> agent.BedrockConverseModel:
        return agent.bedrock_model(model, REGION, Secret(key), connect_s=1)

    await bedrock.check_model(CLAUDE, REGION, keyed)
    assert key not in capsys.readouterr().out


# --- a credential with a line break -------------------------------------------

BAD_HEADER = "a credential holds a character that is not allowed in a header"


async def test_a_credential_with_a_line_break_never_shows(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """botocore's own error quotes the header. Nothing is registered here on purpose."""
    monkeypatch.setenv("AWS_SESSION_TOKEN", "PLANTEDsession\n")
    monkeypatch.setattr("time.sleep", lambda _s: None)  # pyright: ignore[reportUnknownLambdaType, reportUnknownArgumentType]
    with FakeAWS() as aws:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", aws.url)
        line, out = await check(capsys)
        assert BAD_HEADER in line["error"] and "PLANTED" not in out
        assert "HTTPClientError" in line["cause_type"]

        outcome, out, summary = await run_outcome(aws, monkeypatch, capsys)
    assert BAD_HEADER in outcome["detail"] and BAD_HEADER in summary
    assert "PLANTED" not in out and "PLANTED" not in summary


def test_a_key_over_two_lines_never_shows() -> None:
    """A Bedrock key goes over TLS only, so the real error is made without a server."""
    import botocore.exceptions as aws  # pyright: ignore[reportMissingTypeStubs]

    with pytest.raises(ValueError) as e:
        connection = http.client.HTTPSConnection("x.invalid")
        connection.putrequest("POST", "/")
        connection.putheader("Authorization", "Bearer PLANTEDone\nPLANTEDtwo")
    assert "PLANTEDtwo" in str(e.value)
    wrapped = aws.HTTPClientError(error=e.value)
    wrapped.__context__ = e.value
    for each in (e.value, wrapped):
        why = bedrock.model_failure(each)
        assert why is not None and BAD_HEADER in why.reason
        assert "PLANTED" not in repr(why)
        assert "PLANTED" not in log.error_text(each)
        assert "PLANTED" not in repr(log.bug_fields(each))


def test_no_text_of_an_unknown_client_error() -> None:
    import botocore.exceptions as aws  # pyright: ignore[reportMissingTypeStubs]

    for e in (
        aws.HTTPClientError(error=RuntimeError("PLANTED")),
        ValueError("PLANTED"),
    ):
        why = bedrock.model_failure(e)
        assert why is not None and type(e).__name__ in why.reason
        assert "PLANTED" not in repr(why)


# --- a wrong setting ----------------------------------------------------------


@pytest.mark.parametrize(
    ("region", "endpoint", "reason", "hint"),
    [
        (
            "PLANTED region",
            None,
            "AWS_REGION is not a valid region name",
            "eu-central-1",
        ),
        (
            REGION,
            "http://me:PLANTED@bad host",
            "the endpoint set for AWS is not a valid URL",
            "AWS_ENDPOINT_URL_BEDROCK_RUNTIME",
        ),
    ],
)
async def test_a_wrong_region_or_endpoint_says_so(
    region: str,
    endpoint: str | None,
    reason: str,
    hint: str,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    if endpoint is not None:
        monkeypatch.setenv("AWS_ENDPOINT_URL_BEDROCK_RUNTIME", endpoint)

    def wrong(model: str) -> agent.BedrockConverseModel:
        return agent.bedrock_model(model, region, None)

    await bedrock.check_model(CLAUDE, REGION, wrong)
    out = capsys.readouterr().out
    (line,) = events(out, "bedrock_check_failed")
    assert (line["error"], line["cause"]) == (reason, "setting")
    assert hint in line["hint"] and reason in line["message"]
    assert "PLANTED" not in out
