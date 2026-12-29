"""The client of Crystalline's control route and the lease a run holds.

Mirrors `crates/cli/src/automation/{client,run}.rs` and `crates/remote/src/server_client.rs`
(`post_ctl`, :1660) at v0.40.2. A refusal is the server's own answer (`ok: false`, or a status that
is not the protocol); anything else is unreachable. No message here holds a token.
"""

import asyncio
import re
import secrets
from dataclasses import dataclass
from typing import Any, cast

import httpx2

from reverie import failure, log
from reverie.contract import (
    LEASE_RENEW_SECS,
    RECORD_LIMIT_S,
    RECORD_WAITS_S,
    RENEW_LIMIT_S,
    STOPPED_RECORD_BUDGET_S,
    STOPPED_RECORD_TRY_S,
    VERB_LIMIT_S,
    Loop,
)
from reverie.log import Secret

__all__ = [
    "CtlClient",
    "CtlError",
    "CtlRefused",
    "CtlUnreachable",
    "Lease",
    "LeaseGrant",
    "PromptSetup",
    "answered_id",
    "is_busy",
    "new_request_id",
    "renew_secs",
]

# Tests replace this to run without waiting.
_sleep = asyncio.sleep

# crates/remote/src/lib.rs (CTL_PATH).
CTL_PATH = "/api/v1/ctl"
# crates/engine/src/request_id.rs (HEADER): 1 to 64 letters, digits, `.`, `_` or `-`.
REQUEST_ID_HEADER = "x-request-id"


class CtlError(Exception):
    """A verb that failed: a sentence, and the fields a log line shows beside it."""

    def __init__(self, text: str, **fields: Any) -> None:
        super().__init__(text)
        self.fields = fields


class CtlRefused(CtlError):
    """The server answered and said no; the message is its sentence."""


class CtlUnreachable(CtlError):
    """No answer to act on, so the call is tried again: the server did not answer (network
    error, timeout, 5xx gateway), or it asked a question nobody here can answer."""


type Data = dict[str, Any]


def _classify(response: httpx2.Response) -> Data | CtlRefused | CtlUnreachable:
    """What one HTTP answer of the ctl route means.

    server_client.rs `post_ctl`: remote_ctl.rs answers every envelope, a refusal included,
    with HTTP 200 (`axum::Json`). Around it:

    - a redirect is refused (never followed);
    - 502, 503 and 504 mean the server behind a gateway is down: unreachable;
    - a 401 is unreachable too: it leads to a refresh, which for an agent token ends in
      `SignInAgain`, and `is_refusal` (client.rs:133) counts only Refused and Invalid, so Rust
      tries it again;
    - a 403 (an agent token on a server without `auth.mcp`) is unreachable, with a text that
      says what to check;
    - 404 and 405 are refused;
    - any other status that is not a success is no protocol answer: unreachable
      (`RemoteFailure::Status` is not a refusal);
    - a 200 whose body is no JSON envelope is refused ("did not answer in the control
      protocol");
    - an `ok: false` envelope is refused, unless its `confirm` parses as a `Question`: that is
      `RemoteFailure::Confirm`, which `is_refusal` does not count either, so it is tried again.
    """
    status = response.status_code
    fields: Data = {"cause": "http", "http_status": status}
    if 300 <= status < 400:
        return CtlRefused(
            "the server answered with a redirect, which is not followed", **fields
        )
    if status in (404, 405):
        return CtlRefused(
            f"the server answered with HTTP status {status}: no control route", **fields
        )
    if not 200 <= status < 300:
        # 401 and 403 too (mcp_gate.rs:353-355): not a refusal for Rust either
        # (`RemoteFailure::Status`); the text says what an admin checks.
        return CtlUnreachable(failure.status_reason(status), **fields)
    try:
        envelope = response.json()
    except ValueError:
        envelope = None
    if not isinstance(envelope, dict):
        return CtlRefused(
            "the server did not answer in the control protocol; a proxy or another "
            "service may have answered",
            **fields,
        )
    envelope = {str(k): v for k, v in envelope.items()}  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType, reportUnknownMemberType]
    if envelope.get("ok") is not True:
        error = envelope.get("error")
        text = error if isinstance(error, str) else "ctl error"
        if _is_question(envelope.get("confirm")):
            return CtlUnreachable(f"the server asked a question first: {text}")
        return CtlRefused(text)
    data = envelope.get("data")
    return {str(k): v for k, v in data.items()} if isinstance(data, dict) else {}  # pyright: ignore[reportUnknownVariableType, reportUnknownArgumentType, reportUnknownMemberType]


def _is_question(value: Any) -> bool:
    """Whether `value` parses as server_client.rs `Question` (`kind`, `question`, `basis`)."""
    if not isinstance(value, dict):
        return False
    fields = cast("dict[str, Any]", value)
    return all(isinstance(fields.get(k), str) for k in ("kind", "question", "basis"))


def is_busy(e: CtlRefused) -> bool:
    """A take refusal that means "not now" (run.rs: is_busy)."""
    text = str(e)
    return text == "already running" or text.startswith("runs on ")


def renew_secs(server: int | None) -> int:
    """The renew period (run.rs: renew_secs): the take's, else 60, at least 1.

    Rust also lets `CRYSTALLINE_LEASE_RENEW_SECS` override it; that variable is no part of this
    service's configuration, so it is not read here.
    """
    return max(LEASE_RENEW_SECS if server is None else server, 1)


@dataclass
class PromptSetup:
    prompt: str
    disallowed_tools: list[str]
    version: str
    checksum: str


@dataclass
class LeaseGrant:
    token: Secret
    renew_secs: int
    share_refused: str | None
    note: str | None


def new_request_id() -> str:
    """An id for one request. The server keeps it and writes it as `request_id` on its own
    lines (crates/engine/src/request_id.rs), so one filter shows both sides."""
    return secrets.token_hex(8)


# request_id.rs (accepted): what the server itself takes for an id.
_REQUEST_ID = re.compile(r"[A-Za-z0-9._-]{1,64}")


def answered_id(response: httpx2.Response, sent: str) -> str:
    """The id of an answered request: a proxy may have put its own in the place of `sent`."""
    answered = response.headers.get(REQUEST_ID_HEADER, "")
    return answered if _REQUEST_ID.fullmatch(answered) else sent


class CtlClient:
    def __init__(self, base_url: str, token: Secret, http: httpx2.AsyncClient) -> None:
        self._url = base_url.rstrip("/") + CTL_PATH
        self._token = token
        self._http = http

    async def verb(self, name: str, loop: Loop, **rest: Any) -> Data:
        """Send one ctl verb; its `data`. run.rs/client.rs: `verb`."""
        request_id = new_request_id()
        try:
            return await self._send(name, loop, rest, request_id)
        except CtlError as e:
            e.fields.setdefault("request_id", request_id)
            raise

    async def _send(self, name: str, loop: Loop, rest: Data, request_id: str) -> Data:
        body: Data = {**rest, "v": 1, "cmd": name, "loop": loop.value}
        try:
            # run.rs: REMOTE_VERB_LIMIT bounds every remote verb, whatever the caller built.
            async with asyncio.timeout(VERB_LIMIT_S):
                response = await self._http.post(
                    self._url,
                    json=body,
                    headers={
                        "Authorization": f"Bearer {self._token.reveal()}",
                        REQUEST_ID_HEADER: request_id,
                    },
                )
        except TimeoutError:
            raise CtlUnreachable(
                f"the server did not answer within {VERB_LIMIT_S} s", cause="timeout"
            ) from None
        except (httpx2.RequestError, httpx2.InvalidURL) as e:
            # Any request that failed, a transport error, a body that cannot be decoded
            # (DecodingError) or too many redirects, is no answer of the server: unreachable,
            # as Rust's client counts every failure that is not a refusal. So is an address no
            # request can be made for (InvalidURL, which is no RequestError).
            # Never its text: a transport message may carry the URL or a header.
            why = failure.connection(e)
            if why is None:
                name = type(e).__name__
                raise CtlUnreachable(
                    f"the server could not be reached ({name})",
                    cause="other",
                    cause_type=name,
                ) from None
            raise CtlUnreachable(
                f"the server could not be reached: {why.reason}", **why.fields
            ) from None
        result = _classify(response)
        if isinstance(result, CtlError):
            result.fields["request_id"] = answered_id(response, request_id)
            raise result
        return result

    async def status(self, loop: Loop, domains: list[str] | None = None) -> list[Data]:
        """The domain entries of `automation_status` (`domains_of` in automation.rs)."""
        rest: Data = {"domains": domains} if domains else {}
        answer = await self.verb("automation_status", loop, **rest)
        entries = cast("list[Any]", answer.get("domains") or [])
        return [cast("Data", e) for e in entries if isinstance(e, dict)]

    async def prompt(self, loop: Loop, domain: str, max_items: int) -> PromptSetup:
        answer = await self.verb(
            "automation_prompt",
            loop,
            domain=domain,
            max_items=max_items,
            skills_loaded=False,
        )
        prompt = answer.get("prompt")
        if not isinstance(prompt, str):
            raise CtlRefused("the prompt answer carried no prompt")
        raw: Any = answer.get("disallowed_tools")
        tools: list[Any] = raw if isinstance(raw, list) else []  # pyright: ignore[reportUnknownVariableType]
        if not isinstance(raw, list) or not all(isinstance(t, str) for t in tools):
            raise CtlRefused("the prompt answer carried no list of tools")
        return PromptSetup(
            prompt=prompt,
            disallowed_tools=[str(t) for t in tools],
            version=str(answer.get("version", "")),
            checksum=str(answer.get("checksum", "")),
        )

    async def lease_take(self, loop: Loop, domain: str, runner: str) -> LeaseGrant:
        answer = await self.verb(
            "automation_lease_take", loop, domain=domain, runner=runner
        )
        token = answer.get("token")
        if not isinstance(token, str):
            raise CtlRefused("the lease answer carried no token")
        log.register_secret(token)
        server = answer.get("renew_secs")
        refused = answer.get("share_refused")
        note = answer.get("note")
        return LeaseGrant(
            token=Secret(token),
            renew_secs=renew_secs(server if isinstance(server, int) else None),
            share_refused=refused if isinstance(refused, str) else None,
            note=note if isinstance(note, str) else None,
        )


class Lease:
    """The lease a run holds (run.rs: `Lease`)."""

    def __init__(
        self, client: CtlClient, loop: Loop, domain: str, grant: LeaseGrant
    ) -> None:
        self._client = client
        self._loop = loop
        self._domain = domain
        self._grant = grant

    def _warn(self, name: str, message: str, **fields: Any) -> None:
        log.event(
            name,
            message,
            level="WARN",
            loop=self._loop.value,
            domain=self._domain,
            **fields,
        )

    def _renew_failed(self, error: str, **fields: Any) -> None:
        self._warn(
            "ctl_renew_failed",
            f"could not renew the lease on {self._domain}, trying again: {error}",
            error=error,
            **fields,
        )

    def _record_retry(self, e: CtlUnreachable, wait_s: float) -> None:
        self._warn(
            "ctl_record_retry",
            f"could not record the run on {self._domain}, trying again: {e}",
            wait_s=wait_s,
            error=str(e),
            **e.fields,
        )

    def _args(self) -> Data:
        return {"domain": self._domain, "token": self._grant.token.reveal()}

    async def renew(self) -> None:
        """Raises `CtlRefused` when the lease is lost."""
        await self._client.verb("automation_lease_renew", self._loop, **self._args())

    async def keep_renewed(self) -> str:
        """Renew every period until a renew is refused; then the refusal text.

        run.rs: keep_renewed. A renew that does not reach the server, or takes longer than
        RENEW_LIMIT_S, is tried again on the next tick.
        """
        while True:
            await _sleep(self._grant.renew_secs)
            try:
                async with asyncio.timeout(RENEW_LIMIT_S):
                    await self.renew()
            except CtlRefused as e:
                return str(e)
            except CtlUnreachable as e:
                self._renew_failed(str(e), **e.fields)
            except TimeoutError:
                self._renew_failed(
                    f"no answer within {RENEW_LIMIT_S} s", cause="timeout"
                )

    async def share(self, summary: str) -> Data:
        return await self._client.verb(
            "automation_share", self._loop, **self._args(), summary=summary
        )

    async def release(self) -> None:
        await self._client.verb("automation_lease_release", self._loop, **self._args())

    async def _record_once(self, report: Data, limit: float) -> Data:
        """One record call, bounded by `limit` (run.rs: record_once)."""
        try:
            async with asyncio.timeout(limit):
                return await self._client.verb(
                    "automation_run_record", self._loop, **self._args(), report=report
                )
        except TimeoutError:
            raise CtlUnreachable(
                f"the record did not answer within {limit:.0f} s", cause="timeout"
            ) from None

    async def _with_retries(self, report: Data) -> Data:
        """run.rs: with_retries. Again after each wait while unreachable; a refusal at once."""
        waits = iter(RECORD_WAITS_S)
        while True:
            try:
                return await self._record_once(report, RECORD_LIMIT_S)
            except CtlUnreachable as e:
                wait = next(waits, None)
                if wait is None:
                    raise
                self._record_retry(e, wait)
                await _sleep(wait)

    async def record(self, report: Data, stopping: asyncio.Event) -> Data:
        """Record the run (which releases the lease). run.rs: record.

        Once a stop is seen, before or during the tries, the record gets
        STOPPED_RECORD_BUDGET_S in all instead.
        """
        if not stopping.is_set():
            tries = asyncio.ensure_future(self._with_retries(report))
            stop = asyncio.ensure_future(stopping.wait())
            try:
                await asyncio.wait({tries, stop}, return_when=asyncio.FIRST_COMPLETED)
            except BaseException:
                # The caller cancelled the record: end both before going, so neither runs on.
                tries.cancel()
                stop.cancel()
                await asyncio.gather(tries, stop, return_exceptions=True)
                raise
            if tries.done():
                stop.cancel()
                await asyncio.gather(stop, return_exceptions=True)
                return tries.result()
            tries.cancel()
            await asyncio.gather(tries, return_exceptions=True)
        return await self._record_stopped(report)

    async def _record_stopped(self, report: Data) -> Data:
        """One try of STOPPED_RECORD_TRY_S, one more with what is left of the budget.

        run.rs: record_stopped.
        """
        deadline = asyncio.get_running_loop().time() + STOPPED_RECORD_BUDGET_S
        try:
            return await self._record_once(report, STOPPED_RECORD_TRY_S)
        except CtlUnreachable as e:
            left = deadline - asyncio.get_running_loop().time()
            if left <= 0:
                raise
            self._record_retry(e, 0)
            return await self._record_once(report, left)
