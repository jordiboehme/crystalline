"""Blocking AWS work beside the event loop, and an end of the process that waits for none of it."""

import asyncio
import os
import sys
import threading
from collections.abc import Callable, Coroutine
from typing import Any, NoReturn

__all__ = ["end_process", "in_thread", "run_loop"]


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
        except BaseException as e:  # noqa: BLE001 (SystemExit and the like)
            # Not as it is: in the waiting task it would end the event loop.
            error = RuntimeError(f"the thread ended by {type(e).__name__}")
            error.__cause__ = e
        try:
            loop.call_soon_threadsafe(settle, result, error)
        except RuntimeError:
            pass  # the loop is closed: nobody waits any more

    threading.Thread(target=run, name="reverie-aws", daemon=True).start()
    return await done


def run_loop[T](main: Coroutine[Any, Any, T]) -> T:
    """`asyncio.run` without its wait for the loop's own threads.

    The lookup of a host name runs in one of them and can hang for longer than a pod may take to
    stop. `end_process` then ends the process over it.
    """
    loop = asyncio.new_event_loop()
    asyncio.set_event_loop(loop)
    try:
        return loop.run_until_complete(main)
    finally:
        try:
            left = asyncio.all_tasks(loop)
            for task in left:
                task.cancel()
            if left:
                loop.run_until_complete(asyncio.gather(*left, return_exceptions=True))
            loop.run_until_complete(loop.shutdown_asyncgens())
        finally:
            asyncio.set_event_loop(None)
            loop.close()  # tells the executor to stop, and waits for none of its threads


def end_process(code: int) -> NoReturn:
    """Exit with `code` now, also while a library's thread still waits for an answer.

    A lookup of a host name may hang in a thread of the event loop's, and Pydantic AI sends each Bedrock request from an AnyIO worker thread, which is no daemon: after
    a stop Python would wait for it until the request's own limit, minutes after `stopped`.
    """
    sys.stdout.flush()
    sys.stderr.flush()
    here = threading.current_thread()
    if any(t is not here and not t.daemon for t in threading.enumerate()):
        os._exit(code)
    sys.exit(code)
