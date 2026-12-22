"""Blocking AWS work beside the event loop, and an end of the process that waits for none of it."""

import asyncio
import os
import sys
import threading
from collections.abc import Callable
from typing import NoReturn

__all__ = ["end_process", "in_thread"]


async def in_thread[T](work: Callable[[], T]) -> T:
    """`work()` in a daemon thread of its own.

    A cancelled wait leaves the thread behind at once, and a daemon thread never holds up the
    end of the process. `asyncio.to_thread` does: `asyncio.run` joins its pool at the end.
    """
    loop = asyncio.get_running_loop()
    done: asyncio.Future[T] = loop.create_future()

    def settle(result: T | None, error: Exception | None) -> None:
        if done.done():
            return
        if error is not None:
            done.set_exception(error)
        else:
            done.set_result(result)  # pyright: ignore[reportArgumentType]

    def run() -> None:
        result: T | None = None
        error: Exception | None = None
        try:
            result = work()
        except Exception as e:  # noqa: BLE001 (handed to the waiting task)
            error = e
        try:
            loop.call_soon_threadsafe(settle, result, error)
        except RuntimeError:
            pass  # the loop is closed: nobody waits any more

    threading.Thread(target=run, name="reverie-aws", daemon=True).start()
    return await done


def end_process(code: int) -> NoReturn:
    """Exit with `code` now, also while a library's thread still waits for an answer.

    Pydantic AI sends each Bedrock request from an AnyIO worker thread, which is no daemon: after
    a stop Python would wait for it until the request's own limit, minutes after `stopped`.
    """
    sys.stdout.flush()
    sys.stderr.flush()
    here = threading.current_thread()
    if any(t is not here and not t.daemon for t in threading.enumerate()):
        os._exit(code)
    sys.exit(code)
