"""The client of Crystalline's control route and the lease a run holds.

Mirrors `crates/cli/src/automation/{client,run}.rs` and `crates/remote/src/server_client.rs`
(`post_ctl`, :1660) at v0.40.2. A refusal is the server's own answer (`ok: false`, or a status that
is not the protocol); anything else is unreachable. No message here holds a token.
"""

import asyncio
from dataclasses import dataclass
from typing import Any, cast

import httpx2

from consolidator import log
from consolidator.contract import (
    LEASE_RENEW_SECS,
    RECORD_LIMIT_S,
    RECORD_WAITS_S,
    RENEW_LIMIT_S,
    STOPPED_RECORD_BUDGET_S,
    STOPPED_RECORD_TRY_S,
    VERB_LIMIT_S,
    Loop,
)
from consolidator.log import Secret

__all__ = [
    "CtlClient",
    "CtlRefused",
    "CtlUnreachable",
    "Lease",
    "LeaseGrant",
    "PromptSetup",
    "is_busy",
    "renew_secs",
]

# Tests replace this to run without waiting.
_sleep = asyncio.sleep

# crates/remote/src/lib.rs (CTL_PATH).
CTL_PATH = "/api/v1/ctl"


class CtlRefused(Exception):
    """The server answered and said no; the message is its sentence."""


class CtlUnreachable(Exception):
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
    if 300 <= status < 400:
        return CtlRefused("the server answered with a redirect, which is not followed")
    if status in (502, 503, 504):
        return CtlUnreachable(f"the server answered with HTTP status {status}")
    if status == 401:
        return CtlUnreachable("the server did not accept the token")
    if status == 403:
        # mcp_gate.rs:353-355: an agent token on a server without `auth.mcp`. Not a refusal
        # for Rust either (`RemoteFailure::Status`), so it stays unreachable; the text says
        # what an admin checks.
        return CtlUnreachable(
            "the server answered 403: is auth.mcp on, and does the token belong to an "
            "agent of the loops?"
        )
    if status in (404, 405):
        return CtlRefused(
            f"the server answered with HTTP status {status}: no control route"
        )
    if not 200 <= status < 300:
        return CtlUnreachable(f"the server answered with HTTP status {status}")
    try:
        envelope = response.json()
    except ValueError:
        envelope = None
    if not isinstance(envelope, dict):
        return CtlRefused("the server did not answer in the control protocol")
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


class CtlClient:
    def __init__(self, base_url: str, token: Secret, http: httpx2.AsyncClient) -> None:
        self._url = base_url.rstrip("/") + CTL_PATH
        self._token = token
        self._http = http

    async def verb(self, name: str, loop: Loop, **rest: Any) -> Data:
        """Send one ctl verb; its `data`. run.rs/client.rs: `verb`."""
        body: Data = {**rest, "v": 1, "cmd": name, "loop": loop.value}
        try:
            # run.rs: REMOTE_VERB_LIMIT bounds every remote verb, whatever the caller built.
            async with asyncio.timeout(VERB_LIMIT_S):
                response = await self._http.post(
                    self._url,
                    json=body,
                    headers={"Authorization": f"Bearer {self._token.reveal()}"},
                )
        except TimeoutError:
            raise CtlUnreachable(
                f"the server did not answer within {VERB_LIMIT_S} s"
            ) from None
        except httpx2.RequestError as e:
            # Any request that failed, a transport error, a body that cannot be decoded
            # (DecodingError) or too many redirects, is no answer of the server: unreachable,
            # as Rust's client counts every failure that is not a refusal.
            # Only the type: a transport message may carry the URL or a header.
            raise CtlUnreachable(
                f"the server could not be reached ({type(e).__name__})"
            ) from None
        result = _classify(response)
        if isinstance(result, Exception):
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

    def _event(self, name: str, **fields: Any) -> None:
        log.event(name, loop=self._loop.value, domain=self._domain, **fields)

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
                self._event("ctl_renew_failed", error=str(e))
            except TimeoutError:
                self._event("ctl_renew_failed", error="took too long")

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
            raise CtlUnreachable("the record took too long") from None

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
                self._event("ctl_record_retry", wait_s=wait, error=str(e))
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
            self._event("ctl_record_retry", wait_s=0, error=str(e))
            return await self._record_once(report, left)
