"""One run on one domain and loop: prompt, lease, agent, share, record (design D3).

Ported from `crates/cli/src/automation/run.rs` (`run_one`) at Crystalline v0.40.2: the lease is
renewed by a task of its own beside the agent, the stop signal and later the share and the
record, so a renew that hangs never holds up a stop and the lease stays fresh until the record
answers. No lease token, agent token or Bedrock key reaches a log line, a record or the model.
"""

import asyncio
import time
from collections.abc import Callable, Coroutine
from contextlib import suppress
from dataclasses import dataclass, field
from datetime import UTC, datetime
from enum import Enum
from typing import Any

from pydantic_ai.models import Model
from pydantic_ai.toolsets import AbstractToolset

from reverie import agent, failure, log
from reverie.bedrock import model_failure
from reverie.config import LoopSettings, Settings
from reverie.contract import (
    ENCODED_DOMAINS_SINCE,
    RENEW_LIMIT_S,
    RUN_NOT_SHARED,
    STOP_GRACE_S,
    Loop,
    bindable,
)
from reverie.ctl import CtlClient, CtlError, CtlRefused, CtlUnreachable, Lease, is_busy
from reverie.failure import Failure
from reverie.judge import Ended, EndKind, Session, judge, parse_run_summary
from reverie.log import redact_prose
from reverie.pricing import Meter
from reverie.threads import in_thread

__all__ = ["RunResult", "run_one"]

# A release after a failed record, once a stop was seen: what is left of D11's 25 s after
# STOP_GRACE_S for the agent and STOPPED_RECORD_BUDGET_S for the record.
STOPPED_RELEASE_S = 5

type Data = dict[str, Any]

_NO_SESSION = Session(succeeded=False, wrote=False, read_queue=False, max_turns=False)

# Agent tasks that did not end within STOP_GRACE_S of their cancellation: held here so they
# are neither lost nor collected half-way, and dropped as each one ends. Nothing reads it:
# at exit `asyncio.run` cancels and awaits whatever is left.
_LINGERING: set[asyncio.Task[Any]] = set()


class RunResult(Enum):
    BUSY = "busy"
    """No lease: a run is going, the loop runs on another instance, or a stop came first."""
    RECORDED_OK = "recorded_ok"
    """Recorded `done` or `stopped_at_cap`."""
    RECORDED_FAILED = "recorded_failed"
    """Recorded `failed`."""
    NOT_RECORDED = "not_recorded"
    """The record failed; the lease was released, or was another run's already."""
    HELD = "held"
    """The caller held the run after reading the server's version; nothing was taken."""
    UNBINDABLE = "unbindable"
    """The server is too old to read the domain's name in the run header; nothing was taken."""


@dataclass
class _Tally:
    """What the log says of one run that took a lease: once, however the run ends."""

    started: datetime
    meter: Meter = field(default_factory=Meter)
    toolset: agent.LoggedCalls | None = None
    """Knows the size of the routing block, also after a stop cancelled the agent."""
    told: bool = False
    """Whether the line with the run's duration and cost is written."""

    def used(self) -> tuple[str, Data]:
        """What the run took: the words for its sentence, and the fields as numbers."""
        seconds = (datetime.now(UTC) - self.started).total_seconds()
        meter = self.meter
        fields: Data = {
            "elapsed": f"{seconds:.3f}s",
            "duration_s": round(seconds, 3),
            "cost_usd": float(meter.cost) if meter.cost_error is None else None,
            "cost_error": meter.cost_error,
            "requests": meter.requests,
            "input_tokens": meter.input_tokens,
            "output_tokens": meter.output_tokens,
            "cache_read_tokens": meter.cache_read_tokens,
            "cache_write_tokens": meter.cache_write_tokens,
            "routing_chars": self.toolset.routing_chars if self.toolset else None,
        }
        return f"after {log.lasted(seconds)}, {meter.cost_text()}", fields


def _add_usage(report: Data, meter: Meter, model_id: str) -> None:
    """Put what the run used into its record, when the model gave an answer. A server before
    0.42.0 ignores the field.
    """
    if usage := meter.report(model_id):
        report["usage"] = usage


async def _unless_stopped[T](
    call: Coroutine[Any, Any, T], stopping: asyncio.Event
) -> tuple[bool, T | None]:
    """`call`'s answer, or `(False, None)` when a stop comes first (run.rs: unless_stopped)."""
    task = asyncio.ensure_future(call)
    stop = asyncio.ensure_future(stopping.wait())
    try:
        await asyncio.wait({task, stop}, return_when=asyncio.FIRST_COMPLETED)
    finally:
        stop.cancel()
        if not task.done():
            task.cancel()
    if not task.done() or task.cancelled():
        return False, None
    return True, task.result()


async def run_one(
    loop: Loop,
    domain: str,
    ctl: CtlClient,
    settings: Settings,
    model_factory: Callable[[LoopSettings], Model],
    stopping: asyncio.Event,
    *,
    on_version: Callable[[str], Coroutine[Any, Any, bool]] | None = None,
) -> RunResult:
    """Take the lease on `domain`, run the agent, share, record (run.rs: run_one).

    `on_version` is awaited with the server's version from the prompt answer, before the lease
    (design D8: only that answer carries it); it may wait for a re-check of that version. When
    it answers False the run ends there, with no lease and no record (`HELD`); a stop that comes
    first ends it the same way, as `BUSY`.

    Raises `CtlRefused` or `CtlUnreachable` when the prompt fails, or when the take fails other
    than busy: no lease is held then. Every path after the take reaches the record, or the
    release when the record failed.
    """
    s = settings.loops[loop]
    # run.rs: run_one. A stop never waits on the server: no lease is taken yet. The prompt
    # is asked before the lease, so its failure leaves no lease behind.
    asked, setup = await _unless_stopped(
        ctl.prompt(loop, domain, s.max_items), stopping
    )
    if not asked or setup is None:
        return RunResult.BUSY
    if on_version is not None:
        checked, may_go_on = await _unless_stopped(on_version(setup.version), stopping)
        if not checked:
            return RunResult.BUSY
        if not may_go_on:
            return RunResult.HELD
    if not bindable(domain, setup.version):
        # An older server cannot bind the session to this domain, so its lease is not taken.
        log.event(
            "domain_unbindable",
            f"{domain} is skipped: its name needs Crystalline {ENCODED_DOMAINS_SINCE} or "
            f"newer, and the server runs {setup.version}",
            level="WARN",
            loop=loop.value,
            domain=domain,
        )
        return RunResult.UNBINDABLE

    asked_at = time.monotonic()
    try:
        took, grant = await _unless_stopped(
            ctl.lease_take(loop, domain, settings.label), stopping
        )
    except CtlRefused as e:
        # run.rs: run_one, is_busy. Any other refusal is the caller's error.
        if is_busy(e):
            log.event(
                "lease_busy",
                f"no {loop.value} run on {domain} now: {e}",
                loop=loop.value,
                domain=domain,
                reason=str(e),
            )
            return RunResult.BUSY
        raise
    if not took or grant is None:
        return RunResult.BUSY
    # run.rs: run_one. What the take says about the domain's evolve home.
    if grant.note is not None:
        log.event(
            "lease_note",
            f"the server says about {domain}: {grant.note}",
            loop=loop.value,
            domain=domain,
            note=grant.note,
        )
    tally = _Tally(started=datetime.now(UTC))
    lease = Lease(ctl, loop, domain, grant)
    log.event(
        "lease_taken",
        f"took the {loop.value} lease on {domain}",
        loop=loop.value,
        domain=domain,
        renew_secs=grant.renew_secs,
        elapsed=log.elapsed(asked_at),
    )
    result = await _with_lease(
        loop,
        domain,
        settings,
        model_factory,
        stopping,
        prompt=setup.prompt,
        disallowed_tools=setup.disallowed_tools,
        lease=lease,
        share_refused=grant.share_refused,
        tally=tally,
    )
    # Nothing holds the token any more; one per run would otherwise pile up for good. When
    # the run raised, it stays redacted: the caller may log what was raised.
    log.forget_secret(grant.token.reveal())
    return result


async def _with_lease(
    loop: Loop,
    domain: str,
    settings: Settings,
    model_factory: Callable[[LoopSettings], Model],
    stopping: asyncio.Event,
    *,
    prompt: str,
    disallowed_tools: list[str],
    lease: Lease,
    share_refused: str | None,
    tally: _Tally,
) -> RunResult:
    """Everything after the take: each path reaches the record, or the release."""
    s = settings.loops[loop]
    # run.rs: run_one. A run that could not share its work does not start, unless it was
    # not going to share anyway.
    if s.share and share_refused is not None:
        return await _fail_and_record(
            lease, loop, domain, s.model_id, tally, share_refused, stopping
        )

    renewer = _Renewer(lease, loop, domain)
    try:
        try:
            # The AWS client asks for its credentials while it is built, which can take many
            # seconds: beside the event loop, so renews, the heartbeat and a stop go on. When
            # a stop comes first there is no model, and the run is recorded as stopped.
            _, model = await _unless_stopped(
                in_thread(lambda: model_factory(s)), stopping
            )
            toolset = tally.toolset = agent.crystalline_toolset(
                settings.server_url, s.token, domain, loop, disallowed_tools
            )
        except Exception as e:  # noqa: BLE001 (run.rs: run_one, every setup failure is recorded)
            await renewer.stop()
            why = model_failure(e) or Failure(log.error_text(e))
            return await _fail_and_record(
                lease,
                loop,
                domain,
                s.model_id,
                tally,
                why.reason,
                stopping,
                **why.fields,
            )
        result = await _run_and_finish(
            loop,
            domain,
            s,
            prompt,
            model,
            toolset,
            lease,
            renewer,
            tally,
            stopping,
            settings.transcript,
            settings.aws_region,
        )
    except BaseException as e:
        # Before anything is awaited: this task may be cancelled again.
        _tell_cut_short(loop, domain, s, settings.aws_region, tally, e)
        # Not a path run.rs has: a bug here, or the caller cancelled this run. The lease
        # must not wait 5 minutes to go stale. Its token stays redacted: the caller may log
        # what was raised.
        await renewer.stop()
        await _release(lease, loop, domain, stopping)
        raise
    await renewer.stop()
    return result


async def _run_and_finish(
    loop: Loop,
    domain: str,
    s: LoopSettings,
    prompt: str,
    model: Model | None,
    toolset: AbstractToolset[None],
    lease: Lease,
    renewer: _Renewer,
    tally: _Tally,
    stopping: asyncio.Event,
    transcript: bool,
    region: str,
) -> RunResult:
    log.event(
        "run_start",
        f"the {loop.value} run on {domain} starts",
        loop=loop.value,
        domain=domain,
    )
    ended, last, session = await _run_agent(
        loop,
        domain,
        s,
        prompt,
        model,
        toolset,
        renewer,
        stopping,
        transcript,
        tally.meter,
    )
    took, used = tally.used()

    # run.rs: run_one
    summary = parse_run_summary(last) if last is not None else None
    outcome, text, failure_kind = judge(ended, summary, s.max_items, session)
    # The agent's own text goes into the share and the record: D3 keeps every token out of
    # both, whatever the agent wrote.
    text = redact_prose(text)
    done = summary.done if summary is not None else 0
    # run.rs: run_one (:263). Shared when the agent ended by itself, whatever the outcome.
    share_it = s.share and ended.kind in (EndKind.EXITED_OK, EndKind.EXITED_ERROR)
    bad = outcome == "failed"
    message = f"the {loop.value} run on {domain} ended: {outcome}"
    if not bad:
        message += f", {done} {'item' if done == 1 else 'items'}"
    message += f", {took}"
    if bad:
        # The judge's first paragraph is its own sentence on why, never the agent's text.
        message += f" - {text.partition('\n\n')[0]}"
    level: log.Level = "INFO"
    if bad:
        odd = ended.kind in (EndKind.STOPPED, EndKind.LEASE_LOST)
        level = "WARN" if odd else "ERROR"
    cut = ended.fields.get("finish_reason") in ("length", "content_filter")
    if cut and not bad:
        # Recorded as the summary block says, but the last answer is not a whole one.
        level = "WARN"
        message += (
            f", but the last answer was cut off ({ended.fields['finish_reason']})"
        )
    _outcome_line(
        loop,
        domain,
        s,
        region,
        message,
        level=level,
        ended=ended.kind.value,
        detail=ended.detail,
        outcome=outcome,
        done=done,
        failure_kind=failure_kind,
        # The run's own `elapsed`, not the one of the step that failed.
        fields={**ended.fields, **used},
    )
    tally.told = True

    async def finish() -> tuple[bool, Data | Exception]:
        share_failed = False
        if share_it:
            share_failed = await _share(lease, loop, domain, text, stopping)
        # run.rs: run_one. A refused share is in the recorded run, first, so the summary's
        # cap never cuts it.
        recorded_summary = f"{RUN_NOT_SHARED}\n\n{text}" if share_failed else text
        report: Data = {
            "started_at": tally.started.isoformat(),
            "outcome": outcome,
            "done": done,
            "summary": recorded_summary,
        }
        if failure_kind is not None:
            report["failure_kind"] = failure_kind
        _add_usage(report, tally.meter, s.model_id)
        try:
            return share_failed, await lease.record(report, stopping)
        except (CtlRefused, CtlUnreachable) as e:
            return share_failed, e

    # run.rs: run_one. The share and the record, with the lease kept fresh beside them
    # until the record answers. Only a refused renew means another run holds the lease; a
    # renewer that broke is started again, so a long share still keeps the lease.
    finishing = asyncio.create_task(finish())
    lost = renewer.refusal()
    if lost is not None and ended.kind is not EndKind.LEASE_LOST:
        # The renew was refused as the agent ended, and the agent's end won the race.
        _lease_lost(loop, domain, lost, at_end=True)
    try:
        while lost is None and not finishing.done():
            await asyncio.wait(
                {finishing, renewer.task}, return_when=asyncio.FIRST_COMPLETED
            )
            if finishing.done():
                break
            lost = renewer.refusal()
            if lost is None:
                renewer.restart()
            else:
                _lease_lost(loop, domain, lost, at_end=True)
        _, record = await finishing
    except BaseException:
        finishing.cancel()
        raise

    if isinstance(record, Exception):
        _not_recorded(loop, domain, record, lost)
        if lost is None:
            # Design D3 step 7: release when the record failed (run.rs leaves the lease to
            # go stale within 5 minutes). When another run holds the lease now there is
            # nothing to release (run.rs: run_one).
            await _release(lease, loop, domain, stopping)
        return RunResult.NOT_RECORDED
    log.event(
        "run_recorded",
        f"recorded the {loop.value} run on {domain}: {outcome}",
        loop=loop.value,
        domain=domain,
        outcome=outcome,
        done=done,
    )
    return RunResult.RECORDED_FAILED if outcome == "failed" else RunResult.RECORDED_OK


def _outcome_line(
    loop: Loop,
    domain: str,
    s: LoopSettings,
    region: str,
    message: str,
    *,
    level: log.Level,
    ended: str,
    detail: str | None,
    outcome: str,
    done: int,
    failure_kind: str | None,
    fields: Data,
) -> None:
    """Write the `run_outcome` line of a run."""
    log.event(
        "run_outcome",
        message,
        level=level,
        loop=loop.value,
        domain=domain,
        ended=ended,
        detail=detail,
        outcome=outcome,
        done=done,
        failure_kind=failure_kind,
        region=region,
        model=s.model_id,
        **fields,
    )


def _tell_cut_short(
    loop: Loop,
    domain: str,
    s: LoopSettings,
    region: str,
    tally: _Tally,
    e: BaseException,
) -> None:
    """The `run_outcome` of a run that `e` ends before it had its line; never raises.

    The caller raises `e` on, and whoever catches it logs its text.
    """
    if tally.told:
        return
    level: log.Level = "WARN"
    ended = EndKind.STOPPED.value
    if isinstance(e, asyncio.CancelledError):
        why = "the run was cancelled before it was over"
    elif isinstance(e, (KeyboardInterrupt, SystemExit)):
        why = "the process was told to end before the run was over"
    else:
        # Not an EndKind: `judge` never sees such a run, and nothing is recorded.
        level, ended = "ERROR", "crashed"
        why = f"the run crashed, which is a bug: {type(e).__name__}"
    with suppress(Exception):
        took, used = tally.used()
        _outcome_line(
            loop,
            domain,
            s,
            region,
            f"the {loop.value} run on {domain} ended: failed, {took} - {why}",
            level=level,
            ended=ended,
            detail=why,
            outcome="failed",
            done=0,
            failure_kind=None,
            fields=used,
        )


def _lease_lost(loop: Loop, domain: str, why: str, **fields: Any) -> None:
    log.event(
        "lease_lost",
        f"lost the {loop.value} lease on {domain}: {why}",
        level="WARN",
        loop=loop.value,
        domain=domain,
        reason=why,
        **fields,
    )


def _not_recorded(
    loop: Loop, domain: str, e: Exception, lost: str | None = None
) -> None:
    fields: Data = dict(e.fields) if isinstance(e, CtlError) else {}
    if lost is not None:
        fields["reason"] = f"another run holds the lease now: {lost}"
    log.event(
        "run_not_recorded",
        f"could not record the {loop.value} run on {domain}: {e}",
        level="ERROR",
        loop=loop.value,
        domain=domain,
        error=str(e),
        **fields,
    )


async def _run_agent(
    loop: Loop,
    domain: str,
    s: LoopSettings,
    prompt: str,
    model: Model | None,
    toolset: AbstractToolset[None],
    renewer: _Renewer,
    stopping: asyncio.Event,
    transcript: bool,
    meter: Meter,
) -> tuple[Ended, str | None, Session]:
    """The agent run beside the renewer and the stop signal (run.rs: run_agent).

    A stop or a lost lease cancels the agent and gives it STOP_GRACE_S to end. Its messages
    are lost then, unlike run.rs, which still scans what its stream showed; `judge` reads no
    session for a stopped run or a lost lease, so only a summary written before the stop is
    missed.
    """
    if stopping.is_set() or model is None:
        return Ended(EndKind.STOPPED), None, _NO_SESSION
    working = asyncio.create_task(
        agent.run_agent(
            model,
            toolset,
            prompt,
            s,
            loop,
            meter=meter,
            domain=domain,
            transcript=transcript,
        )
    )
    stop = asyncio.create_task(stopping.wait())
    try:
        await asyncio.wait(
            {working, stop, renewer.task}, return_when=asyncio.FIRST_COMPLETED
        )
        if working.done():
            result = working.result()
            return result.ended, result.last_text, result.session
        if renewer.task.done():
            why = renewer.refusal()
            if why is None:
                # The renewer broke (a bug, not a refusal): the agent stops, as nothing
                # kept its lease fresh, and a new renewer keeps it for the record.
                ended = Ended(EndKind.RENEW_FAILED, renewer.restart())
            else:
                _lease_lost(loop, domain, why)
                ended = Ended(EndKind.LEASE_LOST, why)
        else:
            ended = Ended(EndKind.STOPPED)
    finally:
        stop.cancel()
        # No way out of here leaves the agent working: a stop, a lost lease, a broken
        # renewer or the caller's cancellation all cancel it. Whatever the cancelled run
        # returns or raises now, its exception is read so it is never reported as
        # unretrieved.
        if not working.done():
            working.add_done_callback(_discard)
            working.cancel()
            finished, _ = await asyncio.wait({working}, timeout=STOP_GRACE_S)
            if not finished:
                log.event(
                    "agent_stop_slow",
                    f"the agent on {domain} did not stop within {STOP_GRACE_S} s",
                    level="WARN",
                    loop=loop.value,
                    domain=domain,
                    grace_s=STOP_GRACE_S,
                )
                # run.rs kills its child here; a task can only be asked again. It is held
                # until it ends, and nothing waits for it, so D11's budget still holds.
                working.cancel()
                _LINGERING.add(working)
                working.add_done_callback(_LINGERING.discard)
    return ended, None, _NO_SESSION


async def _share(
    lease: Lease, loop: Loop, domain: str, summary: str, stopping: asyncio.Event
) -> bool:
    """Share the run's changes; True when the share failed (run.rs: share_changes).

    A stop that comes first ends the share and counts as no failure.
    """
    try:
        answered, answer = await _unless_stopped(lease.share(summary), stopping)
    except (CtlRefused, CtlUnreachable) as e:
        log.event(
            "share_failed",
            f"could not share the changes of {domain}: {e}",
            level="ERROR",
            loop=loop.value,
            domain=domain,
            error=str(e),
            **e.fields,
        )
        return True
    if not answered or answer is None:
        log.event(
            "share_stopped",
            f"the stop came before the changes of {domain} were shared",
            level="WARN",
            loop=loop.value,
            domain=domain,
        )
        return False
    outcome = answer.get("outcome")
    said = {
        "shared": f"shared the changes of {domain}",
        "nothing_to_share": f"nothing to share in {domain}",
        "no_origin": f"{domain} has no origin to share to",
    }
    log.event(
        "share",
        said.get(str(outcome), f"the share of {domain} answered {outcome}"),
        loop=loop.value,
        domain=domain,
        outcome=outcome,
        url=answer.get("url"),
    )
    return False


async def _fail_and_record(
    lease: Lease,
    loop: Loop,
    domain: str,
    model_id: str,
    tally: _Tally,
    reason: str,
    stopping: asyncio.Event,
    **fields: Any,
) -> RunResult:
    """Record a run that could not start as failed (run.rs: Lease::fail_and_err)."""
    # The lease was taken for nothing, and the server backs the domain off.
    took, used = tally.used()
    log.event(
        "run_not_started",
        f"the {loop.value} run on {domain} could not start ({took}): {reason}",
        level="ERROR",
        loop=loop.value,
        domain=domain,
        reason=reason,
        **{**fields, **used},
    )
    tally.told = True
    report: Data = {
        "started_at": tally.started.isoformat(),
        "outcome": "failed",
        "done": 0,
        "summary": f"The run could not start: {reason}",
        "failure_kind": "transient",
    }
    _add_usage(report, tally.meter, model_id)
    try:
        await lease.record(report, stopping)
    except (CtlRefused, CtlUnreachable) as e:
        _not_recorded(loop, domain, e)
        await _release(lease, loop, domain, stopping)
        return RunResult.NOT_RECORDED
    except BaseException:
        # A bug or the caller's cancellation: the lease must not wait to go stale.
        await _release(lease, loop, domain, stopping)
        raise
    log.event(
        "run_recorded",
        f"recorded the {loop.value} run on {domain}: failed",
        loop=loop.value,
        domain=domain,
        outcome="failed",
        done=0,
    )
    return RunResult.RECORDED_FAILED


async def _release(
    lease: Lease, loop: Loop, domain: str, stopping: asyncio.Event
) -> None:
    """Release the lease, bounded so a stop still ends inside its budget; never raises."""
    limit = STOPPED_RELEASE_S if stopping.is_set() else RENEW_LIMIT_S
    try:
        async with asyncio.timeout(limit):
            await lease.release()
    except (CtlError, TimeoutError) as e:
        error = str(e) if isinstance(e, CtlError) else f"no answer within {limit} s"
        log.event(
            "lease_release_failed",
            f"could not release the {loop.value} lease on {domain}, it ends by itself "
            f"within 5 minutes: {error}",
            level="WARN",
            loop=loop.value,
            domain=domain,
            error=error,
            **(e.fields if isinstance(e, CtlError) else {"cause": "timeout"}),
        )
        return
    log.event(
        "lease_released",
        f"released the {loop.value} lease on {domain}",
        loop=loop.value,
        domain=domain,
    )


class _Renewer:
    """The task that keeps the lease fresh (run.rs: keep_renewed), started again if it broke.

    run.rs's renewer ends only on a refusal. Here one can also end with an exception (a bug);
    then nothing renews the lease, so it is logged and a new renewer is started.
    """

    def __init__(self, lease: Lease, loop: Loop, domain: str) -> None:
        self._lease = lease
        self._loop = loop
        self._domain = domain
        self.task: asyncio.Task[str] = asyncio.create_task(lease.keep_renewed())

    def refusal(self) -> str | None:
        """The refusal the renewer ended with, or None while it runs, or when it broke."""
        task = self.task
        if not task.done() or task.cancelled() or task.exception() is not None:
            return None
        return task.result()

    def restart(self) -> str:
        """Log the renewer that broke and start a new one; the error, redacted.

        The log line names only the error's type; the text goes into the run's record, as an
        agent's error does (`log.error_text`).
        """
        task = self.task
        error = task.exception() if task.done() and not task.cancelled() else None
        name = type(error).__name__ if error is not None else "cancelled"
        log.event(
            "lease_renew_broken",
            f"renewing the lease on {self._domain} broke, which is a bug: {name}",
            level="ERROR",
            loop=self._loop.value,
            domain=self._domain,
            error=name,
            **({"at": failure.where(error)} if error is not None else {}),
        )
        self.task = asyncio.create_task(self._lease.keep_renewed())
        return log.error_text(error) if error is not None else name

    async def stop(self) -> None:
        self.task.cancel()
        await asyncio.gather(self.task, return_exceptions=True)


def _discard(task: asyncio.Task[Any]) -> None:
    if not task.cancelled():
        task.exception()
