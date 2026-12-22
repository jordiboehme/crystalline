"""The entry point (design D8, D9, D11): settings, start checks, beats until SIGTERM.

Exit codes: 0 after a clean stop; 2 when a setting is bad or a check refused (an old server, no
`skills` tool, an unreachable server, a refused status), at start or again when a run saw the
server's version change (D8); 1 when a loop ended by itself or a bug ended the process, so its pod
restarts rather than living on with a heartbeat and no beat. Every refusal is one log line, never a stack trace, and
never a token.
"""

import asyncio
import os
import signal
import sys
from collections.abc import Callable, Coroutine, Mapping, Sequence
from typing import Any, NoReturn

import httpx2

from reverie import agent, bedrock, log, pricing
from reverie.beats import (
    ModelFactory,
    Runner,
    SystemClock,
    heartbeat,
    start_checks,
    start_refused,
)
from reverie.config import (
    ConfigError,
    LoopSettings,
    Settings,
    StartupError,
    load_settings,
)
from reverie.ctl import CtlClient
from reverie.log import error_text, redact
from reverie.threads import end_process, run_loop

__all__ = ["USAGE", "cli", "entry", "main"]

_SIGNALS = (signal.SIGTERM, signal.SIGINT)
# Every ctl verb is bounded by VERB_LIMIT_S and each renew and record by its own limit
# (contract.py); the client only bounds how long a connection may take to open.
_CONNECT_S = 15.0


USAGE = """\
usage: reverie [-h | --help]

Runs Crystalline's reflect and evolve loops against a Crystalline server, with Claude on
Amazon Bedrock. Takes no arguments: every setting is an environment variable, read once at
start. Runs until SIGTERM or SIGINT.

Required:
  CRYSTALLINE_REMOTE_URL           the Crystalline server's base URL
  CRYSTALLINE_REMOTE_TOKEN[_FILE]  an agent token of the loops (unless each loop has its own)
  REVERIE_MODEL_ID            the Bedrock model or inference profile id (or per loop)
  AWS_REGION                       Bedrock's region

Common:
  REVERIE_REFLECT_SCHEDULE    @due (default), a cron expression, or empty for off
  REVERIE_EVOLVE_SCHEDULE     empty (default, off), @due or a cron expression
  REVERIE_SCHEDULE_TZ         the cron time zone (default UTC)
  REVERIE_<LOOP>_TOKEN[_FILE] a token for one loop only (<LOOP> is REFLECT or EVOLVE)
  AWS_BEARER_TOKEN_BEDROCK         a Bedrock API key instead of the AWS credential chain

More (defaults in brackets; those marked * also take a REVERIE_<LOOP>_ form):
  REVERIE_POLL_INTERVAL_SECONDS [30]   REVERIE_MAX_PARALLEL [2]
  REVERIE_DOMAINS* [every domain]      REVERIE_MAX_ITEMS* [20]
  REVERIE_MAX_TURNS* [60]              REVERIE_MAX_COST_USD* [none]
  REVERIE_PRICE_INPUT_PER_MTOK*        REVERIE_PRICE_OUTPUT_PER_MTOK*
  REVERIE_SHARE* [true]                REVERIE_LABEL [reverie]
  REVERIE_TRANSCRIPT [false]           REVERIE_HEARTBEAT_PATH [/tmp/reverie-heartbeat]

Exit codes: 0 after a clean stop, 1 when a loop died, 2 when an argument or a setting is
bad, or a check refused the server, at start or again after the server's version changed.
"""


def main(argv: Sequence[str] | None = None) -> int:
    """The command: `-h`/`--help` prints the usage; any other argument is refused."""
    args = list(sys.argv[1:] if argv is None else argv)
    if args in (["-h"], ["--help"]):
        print(USAGE, end="")
        return 0
    if args:
        print(f"reverie: unknown arguments: {' '.join(args)}", file=sys.stderr)
        print(USAGE, end="", file=sys.stderr)
        return 2
    return cli()


def _bedrock(settings: Settings) -> ModelFactory:
    def make(s: LoopSettings) -> agent.BedrockConverseModel:
        return agent.bedrock_model(
            s.model_id, settings.aws_region, settings.bedrock_api_key
        )

    return make


def cli(
    *,
    env: Mapping[str, str] | None = None,
    model_factory: ModelFactory | None = None,
) -> int:
    """Run until SIGTERM or SIGINT; the process's exit code.

    With a `model_factory` of the caller's there is no Bedrock, so nothing about it is logged
    or asked.
    """
    with log.library_lines():
        try:
            return _run(os.environ if env is None else env, model_factory)
        except Exception as e:  # noqa: BLE001 (a bug: one line, never a plain traceback)
            log.event(
                "crashed",
                f"Reverie ended by a bug: {error_text(e)}",
                level="ERROR",
                **log.bug_fields(e),
            )
            return 1


def _run(env: Mapping[str, str], model_factory: ModelFactory | None) -> int:
    try:
        settings = load_settings(env)
        # A cap with no price refuses the start before any network call (D5).
        for s in settings.loops.values():
            pricing.require_price_if_capped(s)
    except ConfigError as e:
        log.event(
            "config_error",
            f"a setting is missing or bad: {e}",
            level="ERROR",
            error=redact(str(e)),
        )
        return 2
    if model_factory is not None:
        return run_loop(_serve(settings, model_factory))
    bedrock.log_ready(settings, env)

    def for_check(model_id: str) -> agent.BedrockConverseModel:
        return agent.bedrock_model(
            model_id,
            settings.aws_region,
            settings.bedrock_api_key,
            connect_s=bedrock.CONNECT_LIMIT_S,
            read_s=bedrock.READ_LIMIT_S,
        )

    return run_loop(
        _serve(
            settings,
            _bedrock(settings),
            lambda: bedrock.check_models(settings, for_check),
        )
    )


async def _serve(
    settings: Settings,
    factory: ModelFactory,
    check_models: Callable[[], Coroutine[Any, Any, None]] | None = None,
) -> int:
    stopping = asyncio.Event()
    loop = asyncio.get_running_loop()

    def on_signal(sig: signal.Signals) -> None:
        first = not stopping.is_set()
        stopping.set()
        if first:
            log.event("signal", f"got {sig.name}, stopping", signal=sig.name)

    for sig in _SIGNALS:
        loop.add_signal_handler(sig, on_signal, sig)
    beside = [asyncio.create_task(heartbeat(settings.heartbeat_path))]
    if check_models is not None:
        # Beside everything else: it neither holds the loops up nor ends the process.
        beside.append(asyncio.create_task(check_models()))
    try:
        timeout = httpx2.Timeout(None, connect=_CONNECT_S)
        async with httpx2.AsyncClient(timeout=timeout) as http:
            ctls = {
                lp: CtlClient(settings.server_url, s.token, http)
                for lp, s in settings.loops.items()
            }
            # A stop during the checks ends them: no lease is held yet.
            checks = asyncio.create_task(start_checks(settings, ctls))
            stop = asyncio.create_task(stopping.wait())
            await asyncio.wait({checks, stop}, return_when=asyncio.FIRST_COMPLETED)
            stop.cancel()
            if not checks.done():
                checks.cancel()
                await asyncio.gather(checks, return_exceptions=True)
                log.event("stopped", "stopped")
                return 0
            try:
                version = checks.result()
            except StartupError as e:
                start_refused(redact(str(e)), **e.fields)
                return 2
            except Exception as e:  # noqa: BLE001 (D8: one line and exit 2, never a traceback)
                start_refused(**log.bug_fields(e))
                return 2
            runner = Runner(settings, ctls, factory, SystemClock(), version=version)
            await runner.run_forever(stopping)
        log.event("stopped", "stopped")
        if runner.refused is not None:
            return 2
        if runner.died is not None:
            return 1
        return 0
    finally:
        for task in beside:
            task.cancel()
        await asyncio.gather(*beside, return_exceptions=True)
        for sig in _SIGNALS:
            loop.remove_signal_handler(sig)


def entry() -> NoReturn:
    """The console script: `main`, then the end of the process, whatever AWS or DNS still owes."""
    end_process(main())


if __name__ == "__main__":
    entry()
