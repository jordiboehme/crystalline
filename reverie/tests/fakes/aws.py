"""A local server in the place of Bedrock and STS: real botocore talks to it over HTTP.

Point `AWS_ENDPOINT_URL_BEDROCK_RUNTIME` and `AWS_ENDPOINT_URL_STS` at `url`. Each request to a
model takes the next step of `script`, the last one again and again:

- `"text"`: a whole answer (`text`), as an event stream or as JSON, as asked;
- `"skills"`: a call of the tool `skills`, without arguments, as an event stream;
- `"hang"`: no answer while the server runs;
- `"cut"`: the connection is closed without an answer;
- `(status, code, message)`: an AWS error.

`cache` holds the cache fields of an answer's usage, such as `cacheReadInputTokens`. Without `counts`
a streamed answer ends before its usage.
"""

import json
import struct
import threading
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Self

REQUEST_ID = "7f3c1c5e-0000-4000-8000-00000000abcd"

type Step = str | tuple[int, str, str]


def _frame(kind: str, payload: dict[str, Any]) -> bytes:
    """One message of AWS's event stream encoding."""
    headers = b""
    for key, value in (
        (":message-type", "event"),
        (":event-type", kind),
        (":content-type", "application/json"),
    ):
        headers += bytes([len(key)]) + key.encode() + b"\x07"
        headers += struct.pack(">H", len(value)) + value.encode()
    body = json.dumps(payload).encode()
    start = struct.pack(">II", 16 + len(headers) + len(body), len(headers))
    start += struct.pack(">I", zlib.crc32(start))
    message = start + headers + body
    return message + struct.pack(">I", zlib.crc32(message))


class FakeAWS:
    def __init__(
        self,
        *script: Step,
        text: str = "pong",
        stop: str = "end_turn",
        sts: tuple[int, str, str] | None = None,
        cache: dict[str, int] | None = None,
        counts: bool = True,
    ) -> None:
        self.script = list(script) or ["text"]
        self.text = text
        self.stop = stop
        self.sts = sts
        self.cache = cache or {}
        self.counts = counts
        self.paths: list[str] = []
        self.bodies: list[dict[str, Any]] = []
        self.asked = threading.Event()
        self._over = threading.Event()
        self._models = 0
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:
                del format, args

            def do_POST(self) -> None:
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                fake.paths.append(self.path)
                if not self.path.startswith("/model/"):
                    self._sts()
                    return
                fake.bodies.append(json.loads(raw))
                step = fake.script[min(fake._models, len(fake.script) - 1)]
                fake._models += 1
                fake.asked.set()
                if step == "hang":
                    fake._over.wait(60)
                elif isinstance(step, tuple):
                    status, code, message = step
                    self._answer(
                        status,
                        json.dumps({"message": message}).encode(),
                        "application/json",
                        {"x-amzn-ErrorType": code},
                    )
                elif step == "text":
                    self._text()
                elif step == "skills":
                    self._skills()

            def _text(self) -> None:
                usage = {"inputTokens": 8, "outputTokens": 1, "totalTokens": 9}
                usage |= fake.cache
                if not self.path.endswith("/converse-stream"):
                    content = [{"text": fake.text}]
                    answer = {
                        "output": {
                            "message": {"role": "assistant", "content": content}
                        },
                        "stopReason": fake.stop,
                        "usage": usage,
                        "metrics": {"latencyMs": 1},
                    }
                    self._answer(200, json.dumps(answer).encode(), "application/json")
                    return
                frames = [
                    _frame("messageStart", {"role": "assistant"}),
                    _frame(
                        "contentBlockDelta",
                        {"contentBlockIndex": 0, "delta": {"text": fake.text}},
                    ),
                    _frame("contentBlockStop", {"contentBlockIndex": 0}),
                    _frame("messageStop", {"stopReason": fake.stop}),
                    _frame("metadata", {"usage": usage, "metrics": {"latencyMs": 1}}),
                ]
                if not fake.counts:
                    frames.pop()
                kind = "application/vnd.amazon.eventstream"
                self._answer(200, b"".join(frames), kind)

            def _skills(self) -> None:
                use = {"toolUseId": f"tool-{fake._models}", "name": "skills"}
                usage = {"inputTokens": 8, "outputTokens": 1, "totalTokens": 9}
                frames = [
                    _frame("messageStart", {"role": "assistant"}),
                    _frame(
                        "contentBlockStart",
                        {"contentBlockIndex": 0, "start": {"toolUse": use}},
                    ),
                    _frame(
                        "contentBlockDelta",
                        {"contentBlockIndex": 0, "delta": {"toolUse": {"input": "{}"}}},
                    ),
                    _frame("contentBlockStop", {"contentBlockIndex": 0}),
                    _frame("messageStop", {"stopReason": "tool_use"}),
                    _frame("metadata", {"usage": usage, "metrics": {"latencyMs": 1}}),
                ]
                kind = "application/vnd.amazon.eventstream"
                self._answer(200, b"".join(frames), kind)

            def _sts(self) -> None:
                status, code, message = fake.sts or (500, "InternalFailure", "none")
                body = (
                    '<ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">'
                    f"<Error><Type>Sender</Type><Code>{code}</Code>"
                    f"<Message>{message}</Message></Error>"
                    f"<RequestId>{REQUEST_ID}</RequestId></ErrorResponse>"
                )
                self._answer(status, body.encode(), "text/xml")

            def _answer(
                self,
                status: int,
                body: bytes,
                kind: str,
                headers: dict[str, str] | None = None,
            ) -> None:
                self.send_response(status)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("x-amzn-RequestId", REQUEST_ID)
                for key, value in (headers or {}).items():
                    self.send_header(key, value)
                self.end_headers()
                self.wfile.write(body)

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._server.daemon_threads = True
        self._server.block_on_close = False
        self.url = f"http://127.0.0.1:{self._server.server_port}"

    def __enter__(self) -> Self:
        serve = lambda: self._server.serve_forever(poll_interval=0.02)
        threading.Thread(target=serve, daemon=True).start()
        return self

    def __exit__(self, *_exc: object) -> None:
        self._over.set()
        self._server.shutdown()
        self._server.server_close()
