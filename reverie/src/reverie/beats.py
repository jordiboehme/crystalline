"""The beats of each loop, the checks at start and the heartbeat (design D2, D8, D10, D11).

A beat follows `run.rs: watch_loop` at Crystalline v0.40.2: it reads the loop's status, runs each
due domain, and an error is logged so the next beat tries again. Unlike `watch_loop`, the runs of
a beat go on beside each other, up to `max_parallel` in the whole process, both loops together,
and never two for one loop and domain. A beat that finds every slot taken waits for one, so a
cron loop that ticks once a day still starts what was due at its tick.
"""

import asyncio
import time
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any, Protocol, cast

from pydantic_ai.models import Model

from reverie import agent, log
from reverie.config import LoopSettings, Settings, StartupError
from reverie.contract import CRYSTALLINE_VERSION, VERB_LIMIT_S, Loop, version_parts
from reverie.ctl import CtlClient, CtlError, CtlRefused, CtlUnreachable
from reverie.log import Secret, error_text, redact
from reverie.run import STOPPED_RELEASE_S, RunResult, run_one
from reverie.schedule import Cron, Due, next_tick

__all__ = [
    "HEARTBEAT_INTERVAL_S",
    "Clock",
    "Runner",
    "SystemClock",
    "check_tools",
    "check_version",
    "due_domains",
    "heartbeat",
    "start_checks",
    "start_refused",
]

# How often the heartbeat file is touched, on a timer of its own (D10). The liveness probe
# must allow several of these.
HEARTBEAT_INTERVAL_S = 10.0
# D11: every run recorded and released within 25 s of a stop, inside the chart's 30 s grace.
# A run's own stop path (run.rs: STOP_GRACE_S 5 + STOPPED_RECORD_BUDGET_S 15) records it within
# 20 s while the server answers. A run still going then is cancelled, and its release gets
# STOPPED_RELEASE_S more: 20 + 5 = 25 s at worst.
STOP_BUDGET_S = 25.0 - STOPPED_RELEASE_S
# The shortest wait of a `@due` loop, so a page due now on a domain that is held or running
# does not make the loop ask the server again at once.
MIN_DUE_WAIT_S = 1
# The MCP check at start is bounded; a ctl verb is bounded by VERB_LIMIT_S already.
# Above agent.MCP_INIT_LIMIT_S, so the handshake ends by its own limit, which says more.
START_TOOLS_LIMIT_S = 90
# The status call of a beat, below VERB_LIMIT_S (300 s), which alone bounds the one at start. The
# status of a large server can take minutes, and the server works on after the client left: a
# beat that gives up early never learns what is due and leaves one more sweep running each
# time. The next beat asks again.
BEAT_STATUS_LIMIT_S = 240
# A status without an answer for this long is logged once, so the wait shows in the log.
STATUS_SLOW_S = 30
# A beat that finds the same as the last one writes its result only this often, so the log shows
# that the loop lives and does not repeat itself.
SAME_RESULT_EVERY = timedelta(hours=1)

type Data = dict[str, Any]
type ModelFactory = Callable[[LoopSettings], Model]


class Clock(Protocol):
    def now(self) -> datetime: ...

    async def sleep(self, seconds: float) -> None: ...


class SystemClock:
    def now(self) -> datetime:
        return datetime.now(UTC)

    async def sleep(self, seconds: float) -> None:
        await asyncio.sleep(seconds)


def _text(entry: Data, key: str) -> str | None:
    value = entry.get(key)
    return value if isinstance(value, str) and value else None


def due_domains(status: list[Data], allow: frozenset[str]) -> list[str]:
    """The domains a beat may start (D2): due, not running, not held or backing off (no
    `reason`), not run on another instance, and in `allow` when it is set.

    Crystalline's `due` already leaves out the others (engine/automation.rs: loop_status); the
    other fields are checked too, so an entry that says two things is never started.
    """
    names: list[str] = []
    for entry in status:
        name = _text(entry, "domain")
        if name is None or entry.get("due") is not True:
            continue
        if entry.get("running") or entry.get("runs_on") or entry.get("reason"):
            continue
        if allow and name not in allow:
            continue
        names.append(name)
    return names


def check_version(version: str) -> None:
    """Refuse a server older than the contract version; only `major.minor.patch` counts."""
    found, needed = version_parts(version), version_parts(CRYSTALLINE_VERSION)
    if found is None or needed is None:
        raise StartupError(
            f"the server's version {version!r} cannot be read; this runner needs "
            f"Crystalline {CRYSTALLINE_VERSION} or newer"
        )
    if found < needed:
        raise StartupError(
            f"the server runs Crystalline {version}, older than {CRYSTALLINE_VERSION}, "
            "which this runner needs"
        )


async def _read_status(
    ctl: CtlClient, loop: Loop, limit: float | None = None
) -> list[Data]:
    """The loop's status, waited for up to `limit` (else `TimeoutError`).

    Without one the verb's own VERB_LIMIT_S ends it (`CtlUnreachable`).
    """
    began, slow = time.monotonic(), False

    def tell() -> None:
        nonlocal slow
        slow = True
        log.event(
            "status_slow",
            f"no status of the {loop.value} loop for {STATUS_SLOW_S} s, waiting up to "
            f"{VERB_LIMIT_S if limit is None else limit} s",
            level="WARN",
            loop=loop.value,
            seconds=STATUS_SLOW_S,
        )

    timer = asyncio.get_running_loop().call_later(STATUS_SLOW_S, tell)
    try:
        async with asyncio.timeout(limit):
            status = await ctl.status(loop)
    finally:
        timer.cancel()
    if slow:
        took = log.elapsed(began)
        log.event(
            "status_answered",
            f"the slow status of the {loop.value} loop came after {took}",
            loop=loop.value,
            elapsed=took,
        )
    return status


async def start_checks(settings: Settings, ctls: dict[Loop, CtlClient]) -> str | None:
    """The checks at start, before any lease (D8); the version checked, or None when no
    domain could be asked. Raises `StartupError`.

    The status of every enabled loop (a token that does not carry a loop is refused there), the
    server's version from one prompt, and the `skills` tool once per token.
    """
    url = settings.server_url
    first: tuple[Loop, str] | None = None
    for loop, s in settings.loops.items():
        try:
            status = await _read_status(ctls[loop], loop)
        except CtlRefused as e:
            raise StartupError(
                f"the server at {url} refused the status of the {loop.value} loop: {e}",
                **e.fields,
            ) from None
        except CtlUnreachable as e:
            raise StartupError(
                f"the server at {url} gave no usable answer: {e}", **e.fields
            ) from None
        if first is None:
            # Only a domain the operator lets this runner work: a prompt for an excluded
            # one could be refused and stop the process for a domain it never runs.
            names = [n for e in status if (n := _text(e, "domain")) is not None]
            allowed = [n for n in names if not s.domains or n in s.domains]
            if allowed:
                first = (loop, allowed[0])

    version: str | None = None
    if first is None:
        reason = "no enabled loop lists a domain this runner may work"
        log.event(
            "version_not_checked",
            f"the server's version was not checked: {reason}",
            level="WARN",
            reason=reason,
        )
    else:
        loop, domain = first
        try:
            setup = await ctls[loop].prompt(
                loop, domain, settings.loops[loop].max_items
            )
        except CtlRefused as e:
            raise StartupError(
                f"the server at {url} refused the {loop.value} prompt for {domain!r}: {e}",
                **e.fields,
            ) from None
        except CtlUnreachable as e:
            raise StartupError(
                f"the server at {url} gave no usable answer: {e}", **e.fields
            ) from None
        check_version(setup.version)
        version = setup.version
        log.event(
            "server_version", f"the server runs Crystalline {version}", version=version
        )

    await check_tools(settings)
    # The model has a check of its own (`bedrock_check_passed`).
    log.event("start_checks_passed", "the server checks passed")
    return version


async def check_tools(settings: Settings) -> None:
    """The `skills` tool, in one MCP session per token with no run headers (D8)."""
    url = settings.server_url
    tokens: dict[str, Secret] = {}
    for s in settings.loops.values():
        tokens.setdefault(s.token.reveal(), s.token)
    for token in tokens.values():
        try:
            async with asyncio.timeout(START_TOOLS_LIMIT_S):
                await agent.check_server_tools(url, token)
        except TimeoutError:
            raise StartupError(
                f"the MCP endpoint of {url} did not list its tools within "
                f"{START_TOOLS_LIMIT_S} s",
                cause="timeout",
            ) from None


async def heartbeat(path: Path) -> None:
    """Touch `path` every HEARTBEAT_INTERVAL_S until cancelled (D10); a failure is logged once."""
    failing = False
    while True:
        try:
            path.touch()
        except OSError as e:
            if not failing:
                error = e.strerror or type(e).__name__
                log.event(
                    "heartbeat_failed",
                    f"could not touch the heartbeat file {path}, so the liveness probe "
                    f"will fail: {error}",
                    level="ERROR",
                    path=str(path),
                    error=error,
                )
            failing = True
        else:
            if failing:
                log.event(
                    "heartbeat_restored",
                    "the heartbeat file can be touched again",
                    path=str(path),
                )
            failing = False
        await asyncio.sleep(HEARTBEAT_INTERVAL_S)


def start_refused(error: str, **fields: Any) -> None:
    """The line of a check that refused: the process exits 2 (D8)."""
    log.event(
        "start_refused",
        f"Reverie does not start: {error}",
        level="ERROR",
        error=error,
        **fields,
    )


class Runner:
    """The beats of every enabled loop and the runs they start (D2).

    After `run_forever` returns, `refused` holds why a check refused the server the runs saw
    (D8), and `died` why a loop ended by itself; both None after a plain stop.
    """

    def __init__(
        self,
        settings: Settings,
        ctl_by_loop: dict[Loop, CtlClient],
        model_factory: ModelFactory,
        clock: Clock | None = None,
        *,
        version: str | None = None,
    ) -> None:
        self._settings = settings
        self._ctl = ctl_by_loop
        self._model_factory = model_factory
        self._clock: Clock = clock if clock is not None else SystemClock()
        self._stopping = asyncio.Event()
        self._slots = asyncio.Semaphore(settings.max_parallel)
        self._active: dict[tuple[Loop, str], asyncio.Task[None]] = {}
        # Pairs whose domain this server's version cannot read in the run header: not started
        # again until the version changes.
        self._unbindable: set[tuple[Loop, str]] = set()
        # What was last logged of a domain's `runs_on` and `reason`, so each is logged once.
        self._told: dict[tuple[Loop, str, str], str | None] = {}
        # The due domains each loop last wrote, and when; none after a failed beat.
        self._found: dict[Loop, tuple[list[str], datetime]] = {}
        self._next_stale: dict[Loop, int | None] = {}
        # D8: the server version the checks passed, and the re-check of a new one.
        self._version = version
        self._recheck: asyncio.Task[None] | None = None
        self._closing = asyncio.Event()
        self.refused: str | None = None
        self.died: str | None = None

    @property
    def rechecking(self) -> bool:
        """A new server version is being checked: no run starts meanwhile."""
        return self._recheck is not None

    def _may_start(self) -> bool:
        return not (
            self._stopping.is_set() or self._closing.is_set() or self.rechecking
        )

    # --- one beat ------------------------------------------------------------

    async def beat(self, loop: Loop) -> list[str]:
        """Read the loop's status and start a run for each due domain; the domains started.

        Waits for a free slot when `max_parallel` runs are going; never for a run to end.
        """
        s = self._settings.loops[loop]
        if not self._may_start():
            return []
        try:
            # run.rs: watch_loop. A failed status is logged; the next beat asks again.
            status = await _read_status(self._ctl[loop], loop, BEAT_STATUS_LIMIT_S)
        except (CtlError, TimeoutError) as e:
            error, fields = (
                (str(e), e.fields)
                if isinstance(e, CtlError)
                else (
                    f"the status did not answer within {BEAT_STATUS_LIMIT_S} s",
                    {"cause": "timeout"},
                )
            )
            # The next beat tries again, but a refusal or a token that ran out stays.
            stays = isinstance(e, CtlRefused) or (
                fields.get("http_status") in (401, 403)
            )
            self._beat_failed(loop, error, "ERROR" if stays else "WARN", **fields)
            # What the last status said is no reason to ask again soon.
            self._next_stale[loop] = None
            return []
        due = due_domains(status, s.domains)
        self._tell_found(loop, due)
        self._note(loop, status, s.domains)

        started: list[str] = []
        for domain in due:
            key = (loop, domain)
            if key in self._unbindable or key in self._active:
                continue
            if not await self._take_slot():
                break
            if key in self._active or not self._may_start():
                self._slots.release()
                if not self._may_start():
                    break
                continue
            task = asyncio.create_task(self._run(loop, domain))
            self._active[key] = task
            task.add_done_callback(lambda _t, key=key: self._done(key))
            started.append(domain)
        return started

    def _tell_found(self, loop: Loop, due: list[str]) -> None:
        """Log what a beat found when it changed, else once per SAME_RESULT_EVERY.

        A cron loop beats rarely, so its result is always logged.
        """
        now = self._clock.now()
        last = self._found.get(loop)
        if (
            isinstance(self._settings.loops[loop].parsed_schedule, Due)
            and last is not None
            and last[0] == due
            and now - last[1] < SAME_RESULT_EVERY
        ):
            return
        self._found[loop] = (due, now)
        log.event(
            "beat",
            f"due for the {loop.value} loop: {', '.join(due)}"
            if due
            else f"nothing is due for the {loop.value} loop",
            loop=loop.value,
            due=due,
        )

    def _beat_failed(
        self, loop: Loop, error: str, level: log.Level, **fields: Any
    ) -> None:
        # The next good beat tells its result again, also when it is the same.
        self._found.pop(loop, None)
        log.event(
            "beat_failed",
            f"could not read what is due for the {loop.value} loop: {error}",
            level=level,
            loop=loop.value,
            error=error,
            **fields,
        )

    def _note(self, loop: Loop, status: list[Data], allow: frozenset[str]) -> None:
        """Log a domain's `runs_on`, `reason` and `notes` when they change; keep the next
        stale page."""
        stale: list[int] = []
        skip = self._unbindable | self._active.keys()
        for entry in status:
            name = _text(entry, "domain")
            if name is None or (allow and name not in allow):
                continue
            for field, name_of_event in (
                ("runs_on", "domain_runs_elsewhere"),
                ("reason", "domain_waiting"),
            ):
                value = _text(entry, field)
                if self._told.get((loop, name, field)) != value:
                    self._told[(loop, name, field)] = value
                    if value is not None:
                        told_as: Data = {field: value}
                        says = "runs on" if field == "runs_on" else "waits:"
                        log.event(
                            name_of_event,
                            f"the {loop.value} loop of {name} {says} {value}",
                            loop=loop.value,
                            domain=name,
                            **told_as,
                        )
            # run.rs: run_due prints each note: a connected server that did not answer.
            raw = entry.get("notes")
            notes = (
                [n for n in cast("list[Any]", raw) if isinstance(n, str) and n]
                if isinstance(raw, list)
                else []
            )
            told = "\n".join(notes) or None
            if self._told.get((loop, name, "notes")) != told:
                self._told[(loop, name, "notes")] = told
                if notes:
                    log.event(
                        "domain_notes",
                        f"the server says about {name}: {' '.join(notes)}",
                        level="WARN",
                        loop=loop.value,
                        domain=name,
                        notes=notes,
                    )
            # Only a domain a beat could start brings the next check forward: a held,
            # running, elsewhere-run or unbindable one waits for the regular poll.
            # (freshness.rs: next_stale, always more than 0 at v0.40.2.)
            secs = entry.get("next_stale_in_secs")
            startable = (
                not (
                    entry.get("running") or entry.get("runs_on") or entry.get("reason")
                )
                and (loop, name) not in skip
            )
            if isinstance(secs, int) and not isinstance(secs, bool) and startable:
                stale.append(secs)
        self._next_stale[loop] = min(stale) if stale else None

    async def _take_slot(self) -> bool:
        """Wait for a free slot; False when a stop comes first."""
        if self._stopping.is_set():
            return False
        acquire = asyncio.ensure_future(self._slots.acquire())
        stop = asyncio.ensure_future(self._stopping.wait())
        try:
            await asyncio.wait({acquire, stop}, return_when=asyncio.FIRST_COMPLETED)
        except BaseException:
            stop.cancel()
            acquire.cancel()
            if acquire.done() and not acquire.cancelled():
                self._slots.release()
            raise
        stop.cancel()
        if not acquire.done():
            acquire.cancel()
            return False
        if self._stopping.is_set():
            self._slots.release()
            return False
        return True

    async def _run(self, loop: Loop, domain: str) -> None:
        """One run; whatever it raises is logged and ends only this run."""
        try:
            result = await run_one(
                loop,
                domain,
                self._ctl[loop],
                self._settings,
                self._model_factory,
                self._stopping,
                on_version=self._saw_version,
            )
        except (CtlRefused, CtlUnreachable) as e:
            # run.rs: watch_loop. A refused prompt or take is printed and the loop goes on.
            log.event(
                "run_not_started",
                f"the {loop.value} run on {domain} could not start: {e}",
                level="WARN",
                loop=loop.value,
                domain=domain,
                error=str(e),
                **e.fields,
            )
            return
        except Exception as e:  # noqa: BLE001 (one failing domain never stops the beat)
            log.event(
                "run_error",
                f"the {loop.value} run on {domain} ended with an unexpected error: "
                f"{error_text(e)}",
                level="ERROR",
                loop=loop.value,
                domain=domain,
                **log.bug_fields(e),
            )
            return
        if result is RunResult.UNBINDABLE:
            self._unbindable.add((loop, domain))
        elif result is RunResult.HELD:
            log.event(
                "run_held",
                f"no run on {domain} yet: the server's version is being checked",
                loop=loop.value,
                domain=domain,
            )

    def _done(self, key: tuple[Loop, str]) -> None:
        self._active.pop(key, None)
        self._slots.release()

    async def wait_idle(self) -> None:
        """Wait until no run is going."""
        while self._active:
            await asyncio.wait(list(self._active.values()))

    # --- the server's version (D8) --------------------------------------------

    async def _saw_version(self, version: str) -> bool:
        """A run's prompt named the server's version; whether that run may take its lease.

        A version the checks passed goes on. A new one (or the first, when no version could be
        checked at start) starts a re-check, and the run that saw it waits for it and goes on
        only when it passed (D8). Every other run is held while the re-check runs, and after a
        refusal none goes on. A version seen while stopping is not checked: the run ends as
        stopped, and a stop stays a plain stop (D11, exit 0).
        """
        if self._closing.is_set() or self._stopping.is_set():
            return False
        if version == self._version:
            return True
        if self.rechecking:
            return False
        if self._version is not None:
            log.event(
                "server_version_changed",
                f"the server's version changed from {self._version} to {version}",
                was=self._version,
                now=version,
            )
        recheck = asyncio.create_task(self._check_again(version))
        self._recheck = recheck
        # `wait`, not `await`: a run cancelled meanwhile must not cancel the shared re-check.
        await asyncio.wait({recheck})
        return (
            not recheck.cancelled()
            and not self._closing.is_set()
            and self._version == version
        )

    async def _check_again(self, version: str) -> None:
        try:
            check_version(version)
            await check_tools(self._settings)
        except StartupError as e:
            self._refuse(redact(str(e)), **e.fields)
        except Exception as e:  # noqa: BLE001 (a check that cannot run refuses, as at start)
            self._refuse(**log.bug_fields(e))
        else:
            self._version = version
            self._unbindable.clear()
            log.event(
                "server_version",
                f"the server runs Crystalline {version}",
                version=version,
            )
        finally:
            self._recheck = None

    def _refuse(self, error: str, **fields: Any) -> None:
        """D8: a refused check stops the process with a non-zero exit, once the runs in
        flight have ended by themselves."""
        self.refused = error
        start_refused(error, **fields)
        self._closing.set()

    # --- the schedules ---------------------------------------------------------

    async def run_forever(self, stopping: asyncio.Event) -> None:
        """Beat every enabled loop until `stopping` is set; then let each run end (D11).

        A loop that ends by itself (a bug) or a refused re-check (D8) sets `stopping` too, so
        the process exits non-zero rather than living on with a loop that never beats.
        """
        self._stopping = stopping
        beating: dict[asyncio.Task[None], Loop] = {}
        for loop, s in self._settings.loops.items():
            schedule = s.parsed_schedule
            if isinstance(schedule, Due):
                beating[asyncio.create_task(self._due_loop(loop))] = loop
            else:
                # D12: each cron loop's next tick, at start.
                tick = next_tick(
                    schedule, self._clock.now(), self._settings.schedule_tz
                )
                log.event(
                    "next_tick",
                    f"the {loop.value} loop runs next at {tick.isoformat()}",
                    loop=loop.value,
                    at=tick.isoformat(),
                )
                beating[asyncio.create_task(self._cron_loop(loop, schedule, tick))] = (
                    loop
                )
        stop = asyncio.create_task(stopping.wait())
        closing = asyncio.create_task(self._closing.wait())
        try:
            done, _ = await asyncio.wait(
                {stop, closing, *beating}, return_when=asyncio.FIRST_COMPLETED
            )
            for task in (t for t in beating if t in done):
                error = task.exception() if not task.cancelled() else None
                why = error_text(error) if error is not None else "ended"
                self.died = why
                name = beating[task].value
                log.event(
                    "loop_died",
                    f"the {name} loop ended by itself, so the process exits: {why}",
                    level="ERROR",
                    loop=name,
                    **(log.bug_fields(error) if error is not None else {"error": why}),
                )
            if closing in done and not stopping.is_set():
                # D8 refused: no run starts; the ones in flight end as they would.
                await self._idle_or(stopping)
            stopping.set()
        finally:
            stop.cancel()
            closing.cancel()
            for task in beating:
                task.cancel()
            await asyncio.gather(stop, closing, *beating, return_exceptions=True)
            # Before the drain: a re-check that refused during it would turn a plain stop
            # (exit 0, D11) into a refusal.
            if self._recheck is not None:
                self._recheck.cancel()
                await asyncio.gather(self._recheck, return_exceptions=True)
            await self._drain()

    async def _idle_or(self, stopping: asyncio.Event) -> None:
        idle = asyncio.create_task(self.wait_idle())
        stop = asyncio.create_task(stopping.wait())
        try:
            await asyncio.wait({idle, stop}, return_when=asyncio.FIRST_COMPLETED)
        finally:
            idle.cancel()
            stop.cancel()
            await asyncio.gather(idle, stop, return_exceptions=True)

    async def _due_loop(self, loop: Loop) -> None:
        while True:
            await self._safe_beat(loop)
            await self._clock.sleep(self._due_wait(loop))

    async def _cron_loop(self, loop: Loop, schedule: Cron, tick: datetime) -> None:
        tz = self._settings.schedule_tz
        while True:
            await self._sleep_until(tick)
            await self._safe_beat(loop)
            # A tick missed while a beat waited is not made up (D1).
            tick = next_tick(schedule, max(tick, self._clock.now()), tz)
            log.event(
                "next_tick",
                f"the {loop.value} loop runs next at {tick.isoformat()}",
                loop=loop.value,
                at=tick.isoformat(),
            )

    async def _safe_beat(self, loop: Loop) -> None:
        try:
            await self.beat(loop)
        except Exception as e:  # noqa: BLE001 (a beat's own bug must not end the loop)
            fields = log.bug_fields(e)
            self._beat_failed(loop, fields.pop("error"), "ERROR", **fields)

    def _due_wait(self, loop: Loop) -> float:
        """The poll interval, or sooner when a page falls due before it (D1)."""
        wait = float(self._settings.poll_interval_s)
        stale = self._next_stale.get(loop)
        if stale is not None:
            wait = min(wait, float(max(stale, MIN_DUE_WAIT_S)))
        return wait

    async def _sleep_until(self, when: datetime) -> None:
        while (left := (when - self._clock.now()).total_seconds()) > 0:
            await self._clock.sleep(left)

    async def _drain(self) -> None:
        """Each run sees the stop and records itself; cancel what is still going at the end."""
        running = list(self._active.values())
        if not running:
            return
        log.event(
            "stopping", f"stopping, runs still going: {len(running)}", runs=len(running)
        )
        _, pending = await asyncio.wait(running, timeout=STOP_BUDGET_S)
        if pending:
            log.event(
                "stop_slow",
                f"runs that did not end within {STOP_BUDGET_S:g} s: {len(pending)}",
                level="WARN",
                runs=len(pending),
                budget_s=STOP_BUDGET_S,
            )
            for task in pending:
                task.cancel()
            await asyncio.wait(pending, timeout=STOPPED_RELEASE_S)
