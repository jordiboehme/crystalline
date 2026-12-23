"""What Bedrock said, which credentials there are, and one small request per model at start.

Names read in the installed source: `botocore/exceptions.py` `ClientError` (`response`,
`operation_name`); `botocore/credentials.py` `create_credential_resolver` (the order of the
chain); `pydantic_ai/models/bedrock.py:224` `_map_api_errors`, which keeps botocore's exception
as the cause of its own.
"""

import asyncio
import re
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any, cast

import botocore.exceptions as aws  # pyright: ignore[reportMissingTypeStubs]
from pydantic_ai.exceptions import ModelAPIError
from pydantic_ai.models.bedrock import BedrockConverseModel
from urllib3.exceptions import HTTPError

from reverie import log
from reverie.config import Settings
from reverie.failure import (
    BAD_HEADER,
    Failure,
    bad_header,
    chain,
    connection,
    leaf,
    where,
)
from reverie.threads import in_thread

__all__ = [
    "Credentials",
    "check_model",
    "check_models",
    "credentials",
    "log_ready",
    "model_failure",
]

# One check in all, the credentials' own calls (STS, the Pod Identity agent) included.
CHECK_LIMIT_S = 30.0
# One try's connect and read. botocore tries a connection that does not open three times, so
# together they stay below CHECK_LIMIT_S and the line names the cause.
CONNECT_LIMIT_S = 5.0
READ_LIMIT_S = 20.0
# The answer is thrown away. Not 1: some models want room for more.
CHECK_MAX_TOKENS = 16
# The most bytes of AWS's own sentence that are kept.
AWS_TEXT_MAX_BYTES = 300

type Data = dict[str, Any]
type MakeModel = Callable[[str], BedrockConverseModel]


# --- the credentials --------------------------------------------------------------------------


@dataclass(frozen=True)
class Credentials:
    """The kind of AWS credentials the environment names, and never a value."""

    kind: str
    """`api_key`, `irsa`, `pod_identity`, `other` or `none`."""
    source: str | None = None
    """The variable or file that names them."""
    problem: str | None = None


# botocore/utils.py ContainerMetadataFetcher: the Pod Identity agent's two addresses.
_POD_IDENTITY_HOSTS = ("169.254.170.23", "[fd00:ec2::23]")


def credentials(env: Mapping[str, str]) -> Credentials:
    """What botocore's chain would find first, read from names only: no network, no value.

    An instance role (IMDS) shows only over the network, so it counts as `none` here.
    """

    def has(*names: str) -> bool:
        return all(env.get(n, "").strip() for n in names)

    def missing(name: str) -> str | None:
        if has(name) and not Path(env[name]).is_file():
            return f"the file {name} names does not exist"
        return None

    if has("AWS_BEARER_TOKEN_BEDROCK"):
        return Credentials("api_key", "AWS_BEARER_TOKEN_BEDROCK")
    if has("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"):
        return Credentials("other", "AWS_ACCESS_KEY_ID")
    token = "AWS_WEB_IDENTITY_TOKEN_FILE"
    if has(token, "AWS_ROLE_ARN"):
        return Credentials("irsa", token, missing(token))
    for name, default in (
        ("AWS_SHARED_CREDENTIALS_FILE", "~/.aws/credentials"),
        ("AWS_CONFIG_FILE", "~/.aws/config"),
    ):
        try:
            if Path(env.get(name) or default).expanduser().is_file():
                return Credentials("other", name if env.get(name) else default)
        except RuntimeError, OSError:
            continue  # no home directory
    full = "AWS_CONTAINER_CREDENTIALS_FULL_URI"
    if has(full):
        if any(f"//{host}" in env[full] for host in _POD_IDENTITY_HOSTS):
            problem = missing("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE")
            return Credentials("pod_identity", full, problem)
        return Credentials("other", full)
    if has("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"):
        return Credentials("other", "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
    return Credentials("none")


_KIND_TEXT = {
    "api_key": "a Bedrock API key",
    "irsa": "the pod's role through IRSA",
    "pod_identity": "the pod's role through EKS Pod Identity",
    "other": "AWS credentials from {source}",
}


def _models(settings: Settings) -> list[str]:
    return list(dict.fromkeys(s.model_id for s in settings.loops.values()))


def log_ready(settings: Settings, env: Mapping[str, str]) -> None:
    """One line at start: the region, the models and the kind of credentials."""
    found = credentials(env)
    models = _models(settings)
    if found.kind == "none":
        how = (
            "the AWS default chain, for example an instance role (none were found in the "
            "environment)"
        )
    else:
        how = _KIND_TEXT[found.kind].format(source=found.source)
    if found.problem is not None:
        how += f", but {found.problem}"
    fields: Data = {"credentials_problem": found.problem} if found.problem else {}
    if found.source is not None:
        fields["credentials_source"] = found.source
    log.event(
        "bedrock_ready",
        f"Bedrock in {settings.aws_region} with {how}, for {', '.join(models)}",
        level="WARN" if found.problem is not None else "INFO",
        region=settings.aws_region,
        models=models,
        credentials=found.kind,
        **fields,
    )


# --- what went wrong --------------------------------------------------------------------------

_VERSION_ENDING = re.compile(r"-v\d+:\d+$")
_ACTION = re.compile(r"\bbedrock:[A-Za-z]{1,64}")
_NO_ROUTE_HINT = (
    "Bedrock cannot be reached from here: check the network policy, the VPC endpoint, DNS "
    "and the proxy"
)
_CREDENTIAL_ERRORS = (
    aws.NoCredentialsError,
    aws.PartialCredentialsError,
    aws.CredentialRetrievalError,
    aws.NoAuthTokenError,
    aws.TokenRetrievalError,
    aws.MetadataRetrievalError,
)
_NO_CREDENTIALS_HINT = "check the service account's role (IRSA or Pod Identity) or AWS_BEARER_TOKEN_BEDROCK"


def _hint(code: str, status: int | None, text: str, operation: str, model: str) -> str:
    """What to check, chosen by what AWS answered."""
    low = text.lower()
    kind = code.lower()
    if operation.startswith("AssumeRole"):
        return (
            "STS refused the pod's role: check the role's trust policy, the OIDC provider "
            "and the service account's annotation"
        )
    if "expiredtoken" in kind or "token has expired" in low:
        return "the credentials have expired: renew them"
    if "api key" in low or "bearer token" in low:
        return (
            "check that AWS_BEARER_TOKEN_BEDROCK holds a valid key that belongs to this "
            "region"
        )
    if "signature" in kind or kind in (
        "unrecognizedclientexception",
        "invalidclienttokenid",
    ):
        return "AWS does not know these credentials: check them and the region"
    if kind == "accessdeniedexception":
        action = _ACTION.search(text)
        if action is not None:
            return (
                f"the AWS identity may not do {action.group()} on this model or inference "
                "profile: check its IAM policy"
            )
        return (
            "check that the model is enabled for the account in this region and that the "
            "IAM policy allows it"
        )
    if "inference profile" in low or "on-demand throughput" in low:
        return (
            "this model needs the id of an inference profile, such as eu.<model id>: check "
            "REVERIE_MODEL_ID"
        )
    invalid = "model identifier is invalid" in low
    if status == 404 or invalid:
        hint = (
            "this region does not know the model, or the account has not enabled it: check "
            "REVERIE_MODEL_ID and AWS_REGION"
        )
        ending = _VERSION_ENDING.search(model) if invalid else None
        if ending is not None:
            hint += (
                f"; the id ends in {ending.group()} and newer models have no such ending: "
                "try the id without it"
            )
        return hint
    if status == 429 or "throttl" in kind:
        return "the account's quota is used up: raise it or run less at once"
    if (status or 0) >= 500 or "unavailable" in kind or "internalserver" in kind:
        return "Bedrock has a problem of its own: it passes, the next run tries again"
    return "check REVERIE_MODEL_ID and AWS_REGION, and what AWS says"


def _dict(value: Any) -> Data:
    return cast("Data", value) if isinstance(value, dict) else {}


def _aws_failure(e: aws.ClientError, model: str) -> Failure:
    response = _dict(cast("Any", e).response)
    error, meta = _dict(response.get("Error")), _dict(response.get("ResponseMetadata"))
    code = str(error.get("Code") or type(e).__name__)
    text = log.brief(str(error.get("Message") or ""), AWS_TEXT_MAX_BYTES)
    if "signature" in code.lower():
        # AWS quotes the whole canonical request there, session token included.
        text = ""
    raw = meta.get("HTTPStatusCode")
    status = raw if isinstance(raw, int) else None
    operation = str(cast("Any", e).operation_name)
    fields: Data = {
        "aws_code": code,
        "http_status": status,
        "aws_request_id": meta.get("RequestId"),
        "aws_operation": operation,
        "retries": meta.get("RetryAttempts"),
        "cause": "aws",
        "hint": _hint(code, status, text, operation, model),
    }
    return Failure(
        f"{code}: {text}" if text else code,
        {k: v for k, v in fields.items() if v is not None},
    )


def _types(e: BaseException) -> str:
    """The type names from `e` to the innermost exception it stands for."""
    inner = leaf(e)
    return next(path for at, path in chain(e) if at is inner)


def _wrong_setting(e: BaseException) -> Failure | None:
    """A region or an endpoint that the AWS client refuses while it is built."""
    for at, path in chain(e):
        if isinstance(at, aws.InvalidRegionError):
            reason = "AWS_REGION is not a valid region name"
            hint = "set AWS_REGION to a name such as eu-central-1"
        # botocore/endpoint.py:424, a plain ValueError; the URL in its text can hold a login.
        elif isinstance(at, ValueError) and str(at).startswith("Invalid endpoint: "):
            reason = "the endpoint set for AWS is not a valid URL"
            hint = "check AWS_ENDPOINT_URL and AWS_ENDPOINT_URL_BEDROCK_RUNTIME"
        else:
            continue
        return Failure(reason, {"cause": "setting", "cause_type": path, "hint": hint})
    return None


def model_failure(e: BaseException, model: str = "") -> Failure | None:
    """Why a call to the model failed; None when `e` is not a failed call to the model.

    `model` is the id that was asked, for an error that does not name it: Pydantic AI's does.
    """
    of_model = False
    for at, path in chain(e):
        if isinstance(at, ModelAPIError):
            model = at.model_name
        if isinstance(at, aws.ClientError):
            return _aws_failure(at, model)
        if isinstance(at, _CREDENTIAL_ERRORS):
            return Failure(
                "no usable AWS credentials",
                {
                    "cause": "credentials",
                    "cause_type": path,
                    "hint": _NO_CREDENTIALS_HINT,
                },
            )
        of_model = of_model or isinstance(
            at, (ModelAPIError, aws.BotoCoreError, HTTPError)
        )
    if bad_header(e):
        return Failure(BAD_HEADER, {"cause": "credentials", "cause_type": _types(e)})
    setting = _wrong_setting(e)
    if setting is not None:
        return setting
    of_client = any(isinstance(at, aws.HTTPClientError) for at, _ in chain(e))
    why = connection(e) if of_model else None
    if why is None:
        if of_client or isinstance(e, ValueError):
            # Its text can quote what was sent, so only the names of the types.
            types = _types(e)
            fields: Data = {"cause": "other", "cause_type": types}
            at_line = where(leaf(e))
            return Failure(
                f"an unexpected error ({types})",
                fields | ({"at": at_line} if at_line is not None else {}),
            )
        if not of_model:
            return None
        return Failure(log.error_text(e), {"cause": "other"})
    hint = (
        "the certificate was not accepted: if a proxy opens TLS, set AWS_CA_BUNDLE"
        if why.fields["cause"] == "tls"
        else _NO_ROUTE_HINT
    )
    return Failure(
        f"Bedrock could not be reached: {why.reason}", {**why.fields, "hint": hint}
    )


# --- the check at start -----------------------------------------------------------------------


def _ask(model: BedrockConverseModel) -> None:
    """The smallest request, by the operation a run uses, so it needs the same IAM action.

    Pydantic AI streams when it knows the model's maximum output (models/bedrock.py:1450).
    """
    client = cast("Any", model).client
    request: Data = {
        "modelId": model.model_name,
        "messages": [{"role": "user", "content": [{"text": "ping"}]}],
        "inferenceConfig": {"maxTokens": CHECK_MAX_TOKENS},
    }
    if cast("Data", model.profile).get("anthropic_max_output_tokens") is None:
        client.converse(**request)
        return
    # An error can also come as an event in the stream, which raises here.
    for _ in client.converse_stream(**request)["stream"]:
        pass


async def check_model(model: str, region: str, make: MakeModel) -> None:
    """Ask `model` once and log how it went; never raises but for a cancellation.

    The client is built and asked in a daemon thread, so a stop or the limit ends the wait at
    once, whatever AWS does.
    """
    began = time.monotonic()
    try:
        async with asyncio.timeout(CHECK_LIMIT_S):
            await in_thread(lambda: _ask(make(model)))
    except TimeoutError:
        why = Failure(
            f"Bedrock did not answer within {CHECK_LIMIT_S:g} s",
            {"cause": "timeout", "hint": _NO_ROUTE_HINT},
        )
    except Exception as e:  # noqa: BLE001 (an outage passes: the process goes on)
        why = model_failure(e, model) or Failure(log.error_text(e), {"cause": "other"})
    else:
        took = log.elapsed(began)
        log.event(
            "bedrock_check_passed",
            f"the model {model} answered in {took}",
            region=region,
            model=model,
            elapsed=took,
        )
        return
    hint = why.fields.get("hint")
    log.event(
        "bedrock_check_failed",
        f"the model {model} did not answer: {why.reason}"
        + (f" - {hint}" if hint else ""),
        level="ERROR",
        region=region,
        model=model,
        elapsed=log.elapsed(began),
        error=why.reason,
        **why.fields,
    )


async def check_models(settings: Settings, make: MakeModel) -> None:
    """One check per distinct model, beside each other."""
    async with asyncio.TaskGroup() as group:
        for model in _models(settings):
            group.create_task(check_model(model, settings.aws_region, make))
