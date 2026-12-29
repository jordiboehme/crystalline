"""A fake Crystalline server: the ctl route and an MCP Streamable HTTP endpoint.

Answers the way Crystalline v0.40.2 does on the points Reverie relies on
(remote_ctl.rs, automation.md "An agent of the loops"). Tests read what it recorded.
"""

import asyncio
import json
import logging
import re
import socket
from collections.abc import AsyncIterator, Callable, Mapping
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from datetime import UTC, date, datetime
from typing import Any, Self, cast
from urllib.parse import unquote

import uvicorn
from mcp.server.mcpserver import Context, MCPServer
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.types import ASGIApp, Message, Receive, Scope, Send

from reverie.contract import RUN_DOMAIN_HEADER, RUN_LOOP_HEADER, Loop

Json = dict[str, Any]

# engine/automation.rs:29 (NOT_HOSTED_HERE): the reason of a loop that runs nowhere right now.
NOT_HOSTED_HERE = "not hosted here"
# The account of the agent the fake's token belongs to; run_json (:267) shows it as `agent`.
AGENT = "fake-agent"

# core/time.rs:791 (parse_rfc3339): `T`, `t` or a space; an optional fraction; `Z`, `z` or an
# offset whose minus may also be U+2212.
_RFC_3339 = re.compile(
    r"(\d{4})-(\d{2})-(\d{2})[Tt ](\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:[Zz]|[+\-\u2212]\d{2}:\d{2})"
)


def _is_rfc_3339(text: str) -> bool:
    match = _RFC_3339.fullmatch(text)
    if match is None:
        return False
    year, month, day, hour, minute, second = (int(g) for g in match.groups())
    try:
        date(year, month, day)
    except ValueError:
        return False
    return hour <= 23 and minute <= 59 and second <= 60  # :60 is read as :59


ToolHandler = Callable[[Json], str]

TOOLS = (
    "skills",
    "reflect",
    "evolve_engrams",
    "read_reflection",
    "write_reflection",
    "discuss",
    "write_engram",
    "share_changes",
)


@dataclass
class LoopState:
    """What the fake knows of one (loop, domain)."""

    due: bool = False
    running: bool = False
    runs_on: str | None = None
    renew_secs: int = 60
    share_refused: str | None = None
    # Renews answered ok before the lease is refused; None: never refused.
    refuse_renew_after: int | None = None
    # A backoff, a hold or "not hosted here": the server says why the loop waits (null otherwise).
    reason: str | None = None
    # Sentences about a connected server the due check could not ask (`Vec<String>`).
    notes: list[str] = field(default_factory=lambda: list[str]())
    next_stale_in_secs: int | None = None
    # What a share answers: "shared", "no_origin" or "nothing_to_share".
    share_outcome: str = "shared"
    # The files a "shared" answer lists (never empty there: no files is nothing_to_share).
    share_files: list[str] = field(default_factory=lambda: ["fake/engram.md"])
    # What the take says about the evolve home (engine/automation.rs:668-682), if anything.
    note: str | None = None


@dataclass
class _Lease:
    loop: str
    domain: str
    runner: str = ""
    taken_at: str = ""
    pr_url: str | None = None
    renews: int = 0


class FakeCrystalline:
    def __init__(
        self,
        *,
        token: str = "agent-token",
        serve_skills: bool = True,
        version: str = "0.40.2",
        disallowed_tools: list[str] | None = None,
        instructions: str | None = None,
    ) -> None:
        self.token = token
        # What the MCP session gives as its instructions: the routing block (mcp.rs:
        # http_arrival_info), its short pointer, or nothing.
        self.instructions = instructions
        self.serve_skills = serve_skills
        self.version = version
        self.disallowed_tools = (
            ["share_changes"] if disallowed_tools is None else disallowed_tools
        )
        self.url = ""
        self.states: dict[tuple[str, str], LoopState] = {}
        self.leases: dict[str, _Lease] = {}
        self.tool_overrides: dict[str, ToolHandler] = {}
        self.ctl_calls: list[Json] = []
        self.mcp_requests: list[tuple[dict[str, str], str, str | None]] = []
        self.records: list[Json] = []
        self.shares: list[Json] = []
        # (status, body) the ctl route answers instead of the protocol, e.g. a refused Host.
        self.ctl_answer: tuple[int, str] | None = None
        self.mcp_answer: tuple[int, str] | None = None
        # Seconds an MCP method waits before its answer, by method; None: it never answers.
        self.mcp_delays: dict[str, float | None] = {}
        self._counter = 0
        self._mcp = self._build_mcp()
        # Building the MCP server sets the root logger to INFO with a rich handler; the
        # clients' request lines are noise in a test's output.
        for name in ("httpx", "httpx2", "mcp"):
            logging.getLogger(name).setLevel(logging.WARNING)
        self._app = _Gate(self._mcp.streamable_http_app(streamable_http_path="/"), self)
        self._server: uvicorn.Server | None = None

    def domain(self, loop: Loop, name: str) -> LoopState:
        """The state of one (loop, domain), made on first use."""
        return self.states.setdefault((loop.value, name), LoopState())

    # --- ctl ---------------------------------------------------------------

    def ctl(self, body: Json) -> Json:
        self.ctl_calls.append(body)
        try:
            return {"v": 1, "ok": True, "data": self._verb(body)}
        except _Invalid as e:
            # remote_ctl.rs verb_envelope: an argument error carries `kind: invalid`.
            return {"v": 1, "ok": False, "error": str(e), "kind": "invalid"}
        except _Refused as e:
            return {"v": 1, "ok": False, "error": str(e)}

    def _verb(self, body: Json) -> Json:
        cmd = str(body.get("cmd", ""))
        loop = str(body.get("loop", ""))
        domain = str(body.get("domain", ""))
        if cmd == "automation_status":
            return self._status(loop, body.get("domains"))
        if cmd == "automation_prompt":
            return {
                "prompt": f"<fake prompt for {loop} on {domain}>",
                "disallowed_tools": list(self.disallowed_tools),
                "version": self.version,
                "checksum": "sha256:fake",
            }
        if cmd == "automation_lease_take":
            return self._take(loop, domain, str(body.get("runner", "")))
        if cmd in {
            "automation_lease_renew",
            "automation_share",
            "automation_run_record",
            "automation_lease_release",
        }:
            return self._held(cmd, loop, domain, body)
        raise _Refused(f"unknown command {cmd}")

    def _status(self, loop: str, wanted: Any) -> Json:
        names = (
            [str(d) for d in cast("list[Any]", wanted)]
            if isinstance(wanted, list) and wanted
            else None
        )
        entries: list[Json] = []
        for (state_loop, name), s in self.states.items():
            if state_loop != loop or (names is not None and name not in names):
                continue
            # engine/automation.rs: loop_status. `running` is the lease's holder or null; a
            # domain is due only with no live lease, no backoff or hold and when it runs here.
            leased = s.running or self._lease_for(loop, name) is not None
            entry: Json = {
                "domain": name,
                "due": s.due and not leased and s.runs_on is None and s.reason is None,
                # engine/automation.rs: running_json.
                "running": {
                    "runner": "fake",
                    "account": "fake",
                    "taken_at": "2026-12-18T00:00:00Z",
                    "renewed_at": "2026-12-18T00:00:00Z",
                }
                if leased
                else None,
                "runs_on": s.runs_on,
                "reason": s.reason,
            }
            # Every entry has the key: a value only for reflect where the loop runs here,
            # neither on another instance nor nowhere (`Runs::Here`).
            runs_here = s.runs_on is None and s.reason != NOT_HOSTED_HERE
            entry["next_stale_in_secs"] = (
                s.next_stale_in_secs if loop == "reflect" and runs_here else None
            )
            # Only when the due check has something to say.
            if s.notes:
                entry["notes"] = list(s.notes)
            entries.append(entry)
        return {"domains": entries}

    def _take(self, loop: str, domain: str, runner: str) -> Json:
        # engine/automation.rs:594 (automation_lease_take_forced), in its order: where the
        # loop runs (:619), whether the domain is indexed (loop_domain_id), nothing due for an
        # agent (agent_take_refusal, :703), and only then a lease another run holds
        # (take_lease: "already running").
        s = self.states.get((loop, domain))
        if s is not None and s.runs_on is not None:
            raise _Refused(f"runs on {s.runs_on}")
        if s is None:
            raise _Invalid(
                f"domain '{domain}' is not indexed yet; try again after its first sync"
            )
        if not s.due:
            raise _Refused(
                f"Nothing is due for the {loop} loop on '{domain}', so an agent takes no "
                "lease there. Ask automation_status which domains are due."
            )
        if s.running or self._lease_for(loop, domain) is not None:
            raise _Refused("already running")
        self._counter += 1
        token = f"lease-token-{self._counter}"
        self.leases[token] = _Lease(loop, domain, runner, _now())
        # The real take always says LEASE_RENEW_SECS; the knob lets a test renew sooner.
        data: Json = {"token": token, "renew_secs": s.renew_secs}
        if s.share_refused is not None:
            data["share_refused"] = s.share_refused
        if s.note is not None:
            data["note"] = s.note
        return data

    def _held(self, cmd: str, loop: str, domain: str, body: Json) -> Json:
        token = str(body.get("token", ""))
        lease = self.leases.get(token)
        if cmd == "automation_lease_release":
            # automation.rs: a lost lease is not refused, `released` says so.
            held = lease is not None and (lease.loop, lease.domain) == (loop, domain)
            if held:
                del self.leases[token]
            return {"released": held}
        if cmd == "automation_run_record":
            # engine/automation.rs:864-868: checked before the lease.
            started_at = str(_report(body).get("started_at", "")).strip()
            if started_at and not _is_rfc_3339(started_at):
                raise _Invalid(f"started_at '{started_at}' is not an RFC 3339 time")
        if lease is None or (lease.loop, lease.domain) != (loop, domain):
            raise _lease_lost(loop, domain)
        if cmd == "automation_lease_renew":
            limit = self.domain(Loop(loop), domain).refuse_renew_after
            if limit is not None and lease.renews >= limit:
                del self.leases[token]
                raise _lease_lost(loop, domain)
            lease.renews += 1
            return {
                "renewed": True,
                "renew_secs": self.domain(Loop(loop), domain).renew_secs,
            }
        if cmd == "automation_share":
            self.shares.append(body)
            state = self.domain(Loop(loop), domain)
            # engine/automation.rs:1013 (automation_share): no_origin (:1026) and
            # nothing_to_share (:1054, :1097) list no files and no url.
            data: Json = {
                "outcome": state.share_outcome,
                "files": [],
                "held_back": [],
                "attributed": True,
            }
            if state.share_outcome == "shared":
                lease.pr_url = f"https://example.invalid/pr/{len(self.shares)}"
                data["url"] = lease.pr_url
                data["files"] = list(state.share_files)
                data["recorded"] = True
            return data
        if cmd == "automation_run_record":
            self.records.append(body)
            del self.leases[token]
            report = _report(body)
            outcome = str(report.get("outcome", ""))
            if outcome == "done":
                self.domain(Loop(loop), domain).due = False
            # engine/automation.rs:951 `{domain, loop, run}`; `run` as run_json (:267) shows
            # it: no left_items or due_at_start, an agent's account as `agent`.
            done = report.get("done")
            used = {"usage": report["usage"]} if "usage" in report else {}
            return {
                "domain": domain,
                "loop": loop,
                "run": {
                    "started_at": lease.taken_at,
                    "ended_at": _now(),
                    "runner": lease.runner,
                    "account": None,
                    "agent": AGENT,
                    "outcome": outcome,
                    "done": done if isinstance(done, int) else 0,
                    "left": 0,
                    "judgment_waiting": 0,
                    "summary": str(report.get("summary", "")),
                    "pr_url": lease.pr_url,
                    "failure_kind": report.get("failure_kind")
                    if outcome == "failed"
                    else None,
                    **used,
                },
            }
        raise _Refused(f"unknown command {cmd}")

    def _lease_for(self, loop: str, domain: str) -> str | None:
        for token, lease in self.leases.items():
            if (lease.loop, lease.domain) == (loop, domain):
                return token
        return None

    # --- MCP ---------------------------------------------------------------

    def _build_mcp(self) -> MCPServer[Any]:
        mcp = MCPServer("fake-crystalline", instructions=self.instructions)

        def make(name: str) -> Callable[..., str]:
            def tool(
                ctx: Context[Any, Any],
                domain: str | None = None,
                title: str | None = None,
                content: str | None = None,
                summary: str | None = None,
            ) -> str:
                self._check_lease(name, ctx.headers or {})
                args: Json = {
                    "domain": domain,
                    "title": title,
                    "content": content,
                    "summary": summary,
                }
                handler = self.tool_overrides.get(name)
                if handler is not None:
                    return handler(args)
                if name in ("reflect", "evolve_engrams"):
                    return "queue: 1 item due"
                return f"fake {name}: ok"

            tool.__name__ = name
            return tool

        for name in TOOLS:
            if name == "skills" and not self.serve_skills:
                continue
            mcp.add_tool(make(name), name=name)
        return mcp

    def _check_lease(self, tool: str, headers: Mapping[str, str]) -> None:
        """Outside a live lease only `skills` works (automation.md)."""
        if tool == "skills":
            return
        # mcp.rs: run_domain_of_header, since 0.40.3.
        domain = unquote(headers.get(RUN_DOMAIN_HEADER.lower(), ""))
        loop = headers.get(RUN_LOOP_HEADER.lower())
        if domain and loop and self._lease_for(loop, domain) is not None:
            return
        raise ValueError(
            f"{tool} is refused: this session holds no lease for that domain and loop"
        )

    # --- life cycle ----------------------------------------------------------

    @asynccontextmanager
    async def run(self) -> AsyncIterator[Self]:
        async with self:
            yield self

    async def __aenter__(self) -> Self:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = int(probe.getsockname()[1])
        config = uvicorn.Config(
            self._app,
            host="127.0.0.1",
            port=port,
            log_level="warning",
            lifespan="on",
        )
        server = uvicorn.Server(config)
        self._server = server
        self._task = asyncio.create_task(server.serve())
        while not server.started:
            if self._task.done():
                await self._task
            await asyncio.sleep(0.01)
        self.url = f"http://127.0.0.1:{port}"
        return self

    async def __aexit__(self, *_exc: object) -> None:
        assert self._server is not None
        self._server.should_exit = True
        await self._task


class _Refused(Exception):
    pass


class _Invalid(_Refused):
    """An argument error (`EngineError::Invalid`): the envelope says `kind: invalid`."""


def _lease_lost(loop: str, domain: str) -> _Refused:
    # engine/automation.rs:2314 (lease_lost), verbatim.
    return _Refused(
        f"lease is not held: this run's {loop} lease of '{domain}' expired or another "
        "run took it"
    )


def _report(body: Json) -> Json:
    report = body.get("report")
    return cast("Json", report) if isinstance(report, dict) else {}


def _now() -> str:
    return datetime.now(UTC).isoformat()


class _Gate:
    """ASGI wrapper: the bearer check, the ctl route and the record of MCP requests."""

    def __init__(self, mcp_app: ASGIApp, fake: FakeCrystalline) -> None:
        self._mcp = mcp_app
        self._fake = fake

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http":
            await self._mcp(scope, receive, send)
            return
        request = Request(scope, receive)
        if request.headers.get("authorization") != f"Bearer {self._fake.token}":
            await Response(status_code=401)(scope, receive, send)
            return
        if scope["path"] == "/api/v1/ctl" and self._fake.ctl_answer is not None:
            code, text = self._fake.ctl_answer
            await Response(text, status_code=code, media_type="text/plain")(
                scope, receive, send
            )
            return
        if scope["path"] == "/api/v1/ctl":
            body = cast("Json", await request.json())
            await JSONResponse(self._fake.ctl(body))(scope, receive, send)
            return
        raw = await request.body()
        method = self._record(request, raw)
        if self._fake.mcp_answer is not None:
            code, text = self._fake.mcp_answer
            await Response(text, status_code=code, media_type="text/plain")(
                scope, receive, send
            )
            return
        if method in self._fake.mcp_delays:
            wait = self._fake.mcp_delays[method]
            if wait is None:
                await receive()  # the body is read, so this is the client leaving
                return
            await asyncio.sleep(wait)
        replayed = False

        async def replay() -> Message:
            nonlocal replayed
            if not replayed:
                replayed = True
                return {"type": "http.request", "body": raw, "more_body": False}
            return await receive()

        await self._mcp(scope, replay, send)

    def _record(self, request: Request, raw: bytes) -> str:
        method, tool = request.method, None
        try:
            message = json.loads(raw)
        except ValueError:
            message = None
        if isinstance(message, dict):
            message = cast("Json", message)
            method = str(message.get("method", method))
            params = message.get("params")
            if method == "tools/call" and isinstance(params, dict):
                tool = str(cast("Json", params).get("name"))
        self._fake.mcp_requests.append((dict(request.headers), method, tool))
        return method
