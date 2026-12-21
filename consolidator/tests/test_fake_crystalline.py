import httpx2
import pytest
from mcp import Client
from mcp.client.streamable_http import streamable_http_client

from consolidator.contract import RUN_DOMAIN_HEADER, RUN_LOOP_HEADER, Loop
from tests.fakes.crystalline import NOT_HOSTED_HERE, FakeCrystalline


def ctl_body(cmd: str, loop: str = "reflect", **rest: object) -> dict[str, object]:
    return {"v": 1, "cmd": cmd, "loop": loop, **rest}


async def post(
    fake: FakeCrystalline, body: dict[str, object], token: str = "agent-token"
) -> httpx2.Response:
    async with httpx2.AsyncClient() as http:
        return await http.post(
            fake.url + "/api/v1/ctl",
            json=body,
            headers={"Authorization": f"Bearer {token}"},
        )


async def take(fake: FakeCrystalline, domain: str = "d") -> dict[str, object]:
    r = await post(fake, ctl_body("automation_lease_take", domain=domain, runner="r"))
    assert r.status_code == 200
    return r.json()


async def mcp_session(fake: FakeCrystalline, headers: dict[str, str]):
    http = httpx2.AsyncClient(
        headers={"Authorization": f"Bearer {fake.token}", **headers}
    )
    return http, Client(streamable_http_client(fake.url + "/", http_client=http))


@pytest.fixture
async def fake():
    async with FakeCrystalline() as f:
        s = f.domain(Loop.REFLECT, "d")
        s.due = True
        yield f


async def test_second_take_is_refused_as_already_running(fake: FakeCrystalline):
    first = await take(fake)
    assert first["ok"] is True
    assert first["data"]["renew_secs"] == 60  # pyright: ignore[reportIndexIssue]
    second = await take(fake)
    assert second == {"v": 1, "ok": False, "error": "already running"}


NOTHING_DUE = (
    "Nothing is due for the reflect loop on 'quiet', so an agent takes no lease there. "
    "Ask automation_status which domains are due."
)


async def test_take_refusals_runs_on_and_nothing_due(fake: FakeCrystalline):
    other = fake.domain(Loop.REFLECT, "other")
    other.runs_on = "pi"
    other.due = True
    quiet = fake.domain(Loop.REFLECT, "quiet")
    assert (await take(fake, "other"))["error"] == "runs on pi"
    # engine/automation.rs:703 (agent_take_refusal), verbatim.
    assert (await take(fake, "quiet"))["error"] == NOTHING_DUE
    assert quiet.due is False


async def test_take_checks_in_crystalline_order(fake: FakeCrystalline):
    # engine/automation.rs:594-650 (automation_lease_take_forced): where the loop runs
    # (:619), then whether the domain is indexed, then nothing due (:703), and only then a
    # lease another run holds (take_lease, "already running").
    both = fake.domain(Loop.REFLECT, "quiet")
    both.runs_on = "pi"
    both.running = True
    assert (await take(fake, "quiet"))["error"] == "runs on pi"
    both.runs_on = None
    assert (await take(fake, "quiet"))["error"] == NOTHING_DUE
    both.due = True
    assert (await take(fake, "quiet"))["error"] == "already running"
    unknown = await take(fake, "unknown")
    assert unknown["error"] == (
        "domain 'unknown' is not indexed yet; try again after its first sync"
    )
    assert unknown["kind"] == "invalid"


async def test_take_carries_the_note(fake: FakeCrystalline):
    assert "note" not in (await take(fake))["data"]  # pyright: ignore[reportOperatorIssue]
    evolve = fake.domain(Loop.EVOLVE, "e")
    evolve.due = True
    evolve.note = "this instance is the evolve home"
    r = await post(
        fake, ctl_body("automation_lease_take", "evolve", domain="e", runner="r")
    )
    assert r.json()["data"]["note"] == "this instance is the evolve home"


async def test_record_releases_the_lease(fake: FakeCrystalline):
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    report = {
        "started_at": "2026-12-18T10:00:00.5+00:00",
        "outcome": "done",
        "done": 1,
        "summary": "s",
    }
    r = await post(
        fake,
        ctl_body("automation_run_record", domain="d", token=token, report=report),
    )
    assert r.json()["ok"] is True
    assert fake.records[0]["report"] == report
    renew = await post(
        fake, ctl_body("automation_lease_renew", domain="d", token=token)
    )
    # engine/automation.rs:2314 (lease_lost), verbatim.
    assert renew.json()["error"] == (
        "lease is not held: this run's reflect lease of 'd' expired or another run took it"
    )


async def test_record_answers_the_run(fake: FakeCrystalline):
    # engine/automation.rs:951 `{domain, loop, run}`, `run` as run_json (:267) shows it.
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    report = {
        "started_at": "2026-12-18T10:00:00Z",
        "outcome": "failed",
        "done": 0,
        "summary": "s",
        "failure_kind": "transient",
    }
    r = await post(
        fake, ctl_body("automation_run_record", domain="d", token=token, report=report)
    )
    data = r.json()["data"]
    assert data["domain"] == "d" and data["loop"] == "reflect"
    run = data["run"]
    assert set(run) == {
        "started_at",
        "ended_at",
        "runner",
        "account",
        "agent",
        "outcome",
        "done",
        "left",
        "judgment_waiting",
        "summary",
        "pr_url",
        "failure_kind",
    }
    assert run["runner"] == "r" and run["outcome"] == "failed"
    assert run["failure_kind"] == "transient" and run["summary"] == "s"


@pytest.mark.parametrize(
    "started_at", ["t", "2026-12-18", "2026-12-18T10:00:00", "2026-13-01T00:00:00Z"]
)
async def test_record_refuses_a_start_that_is_no_rfc_3339_time(
    fake: FakeCrystalline, started_at: str
):
    # engine/automation.rs:864-868: checked before the lease, an `Invalid` refusal.
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    report = {"started_at": started_at, "outcome": "done", "done": 0, "summary": "s"}
    r = (
        await post(
            fake,
            ctl_body("automation_run_record", domain="d", token=token, report=report),
        )
    ).json()
    assert r["ok"] is False and r["kind"] == "invalid"
    assert r["error"] == f"started_at '{started_at}' is not an RFC 3339 time"
    assert fake.records == []


async def test_renew_refused_after_the_configured_count(fake: FakeCrystalline):
    fake.domain(Loop.REFLECT, "d").refuse_renew_after = 1
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    renew = ctl_body("automation_lease_renew", domain="d", token=token)
    assert (await post(fake, renew)).json()["ok"] is True
    assert (await post(fake, renew)).json()["ok"] is False


async def test_status_and_prompt_shapes(fake: FakeCrystalline):
    status = (await post(fake, ctl_body("automation_status"))).json()["data"]
    assert [e["domain"] for e in status["domains"]] == ["d"]
    entry = status["domains"][0]
    assert entry["due"] is True and entry["running"] is None and entry["reason"] is None
    assert "next_stale_in_secs" in entry
    evolve = (await post(fake, ctl_body("automation_status", "evolve"))).json()
    assert evolve["data"]["domains"] == []
    prompt = (
        await post(fake, ctl_body("automation_prompt", domain="d", max_items=5))
    ).json()["data"]
    assert prompt["prompt"] == "<fake prompt for reflect on d>"
    assert prompt["disallowed_tools"] == ["share_changes"]
    assert prompt["checksum"] == "sha256:fake"


async def test_wrong_token_is_401_on_both_routes(fake: FakeCrystalline):
    assert (await post(fake, ctl_body("automation_status"), "nope")).status_code == 401
    async with httpx2.AsyncClient() as http:
        r = await http.post(
            fake.url + "/", json={}, headers={"Authorization": "Bearer nope"}
        )
    assert r.status_code == 401


async def test_mcp_tools_list_works_without_run_headers(fake: FakeCrystalline):
    http, client = await mcp_session(fake, {})
    async with http, client:
        tools = await client.list_tools()
        assert "skills" in [t.name for t in tools.tools]
        result = await client.call_tool("skills", {})
        assert not result.is_error
    methods = [m for _, m, _ in fake.mcp_requests]
    assert "tools/list" in methods


async def test_skills_tool_can_be_left_out():
    async with FakeCrystalline(serve_skills=False) as fake:
        http, client = await mcp_session(fake, {})
        async with http, client:
            tools = await client.list_tools()
        assert "skills" not in [t.name for t in tools.tools]


async def test_write_tool_without_a_lease_is_refused(fake: FakeCrystalline):
    headers = {RUN_DOMAIN_HEADER: "d", RUN_LOOP_HEADER: "reflect"}
    http, client = await mcp_session(fake, headers)
    async with http, client:
        result = await client.call_tool("write_engram", {"domain": "d"})
        assert result.is_error
    assert ("tools/call", "write_engram") in [(m, t) for _, m, t in fake.mcp_requests]


async def test_tool_call_with_a_lease_goes_through(fake: FakeCrystalline):
    await take(fake)
    fake.tool_overrides["discuss"] = lambda _args: "scripted"
    headers = {RUN_DOMAIN_HEADER: "d", RUN_LOOP_HEADER: "reflect"}
    http, client = await mcp_session(fake, headers)
    async with http, client:
        reflect = await client.call_tool("reflect", {})
        assert not reflect.is_error
        discuss = await client.call_tool("discuss", {})
        assert "scripted" in str(discuss.content)
    seen = {k.lower() for h, _, _ in fake.mcp_requests for k in h}
    assert {RUN_DOMAIN_HEADER.lower(), RUN_LOOP_HEADER.lower()} <= seen


async def test_share_shape_and_outcome_knob(fake: FakeCrystalline):
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    args = ctl_body("automation_share", domain="d", token=token, summary="s")
    data = (await post(fake, args)).json()["data"]
    assert data["outcome"] == "shared" and data["url"]
    assert data["recorded"] is True
    # A shared answer always lists files: an empty set is nothing_to_share (:1054).
    assert data["files"] and data["held_back"] == []
    assert data["attributed"] is True
    fake.domain(Loop.REFLECT, "d").share_outcome = "no_origin"
    data = (await post(fake, args)).json()["data"]
    assert data["outcome"] == "no_origin" and "url" not in data
    assert data["files"] == []


async def test_release_of_a_lost_lease_is_not_refused(fake: FakeCrystalline):
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    rel = ctl_body("automation_lease_release", domain="d", token=token)
    assert (await post(fake, rel)).json()["data"] == {"released": True}
    again = (await post(fake, rel)).json()
    assert again["ok"] is True and again["data"] == {"released": False}


async def test_record_keeps_due_unless_the_run_is_done(fake: FakeCrystalline):
    state = fake.domain(Loop.REFLECT, "d")
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    report = {"started_at": "", "outcome": "failed", "done": 0, "summary": "s"}
    await post(
        fake, ctl_body("automation_run_record", domain="d", token=token, report=report)
    )
    assert state.due is True
    token = (await take(fake))["data"]["token"]  # pyright: ignore[reportIndexIssue]
    report["outcome"] = "done"
    await post(
        fake, ctl_body("automation_run_record", domain="d", token=token, report=report)
    )
    assert state.due is False


async def test_status_says_why_a_domain_is_not_due(fake: FakeCrystalline):
    # engine/automation.rs: loop_status at v0.40.2. `running` is the lease holder or null,
    # `reason` null unless the loop waits, and `due` false while leased, elsewhere or waiting.
    fake.domain(Loop.REFLECT, "elsewhere").runs_on = "pi"
    fake.domain(Loop.REFLECT, "elsewhere").due = True
    fake.domain(Loop.REFLECT, "waiting").reason = "backing off after 1 failed run"
    fake.domain(Loop.REFLECT, "waiting").due = True
    await take(fake)
    status = (await post(fake, ctl_body("automation_status"))).json()["data"]
    by_name = {e["domain"]: e for e in status["domains"]}
    assert by_name["d"]["due"] is False
    assert isinstance(by_name["d"]["running"], dict)
    assert by_name["elsewhere"]["due"] is False
    assert by_name["elsewhere"]["running"] is None
    assert by_name["waiting"]["due"] is False


async def test_status_notes_and_next_stale_as_crystalline_sends_them(
    fake: FakeCrystalline,
):
    # engine/automation.rs: loop_status at v0.40.2. `notes` (a list of sentences) only when
    # there are some; `next_stale_in_secs` on every entry, null for evolve and for a loop
    # that runs elsewhere.
    fake.domain(Loop.REFLECT, "d").next_stale_in_secs = 7
    elsewhere = fake.domain(Loop.REFLECT, "elsewhere")
    elsewhere.runs_on = "pi"
    elsewhere.next_stale_in_secs = 3
    noted = fake.domain(Loop.REFLECT, "noted")
    noted.notes = ["the connected server pi did not answer"]
    fake.domain(Loop.EVOLVE, "d").next_stale_in_secs = 9
    status = (await post(fake, ctl_body("automation_status"))).json()["data"]
    by_name = {e["domain"]: e for e in status["domains"]}
    assert "notes" not in by_name["d"]
    assert by_name["noted"]["notes"] == ["the connected server pi did not answer"]
    assert by_name["d"]["next_stale_in_secs"] == 7
    assert by_name["elsewhere"]["next_stale_in_secs"] is None
    evolve = (await post(fake, ctl_body("automation_status", "evolve"))).json()
    (entry,) = evolve["data"]["domains"]
    assert entry["next_stale_in_secs"] is None


async def test_running_carries_the_lease_holder(fake: FakeCrystalline):
    # engine/automation.rs: running_json at v0.40.2.
    await take(fake)
    status = (await post(fake, ctl_body("automation_status"))).json()["data"]
    running = status["domains"][0]["running"]
    assert set(running) == {"runner", "account", "taken_at", "renewed_at"}


async def test_ctl_answer_can_be_replaced(fake: FakeCrystalline):
    """A test can make the ctl route answer with any status and body, e.g. a refused Host."""
    fake.ctl_answer = (400, "Invalid Host header")
    r = await post(fake, ctl_body("automation_status"))
    assert r.status_code == 400 and r.text == "Invalid Host header"


def test_building_the_fake_keeps_client_logs_quiet():
    # Building the MCP server sets the root logger to INFO with a rich handler, so every
    # HTTP request would print a line under `-s` or in a failing test's output.
    import logging

    FakeCrystalline()
    for name in ("httpx", "httpx2", "mcp"):
        assert logging.getLogger(name).level >= logging.WARNING, name


async def test_a_domain_not_hosted_here_has_no_next_stale(fake: FakeCrystalline):
    # engine/automation.rs: loop_status at v0.40.2. `Runs::Nowhere` sends `runs_on: null`,
    # `reason: "not hosted here"` and, as for any loop not run here, a null next stale page.
    nowhere = fake.domain(Loop.REFLECT, "d")
    nowhere.reason = NOT_HOSTED_HERE
    nowhere.next_stale_in_secs = 5
    status = (await post(fake, ctl_body("automation_status"))).json()["data"]
    (entry,) = status["domains"]
    assert entry["runs_on"] is None and entry["reason"] == "not hosted here"
    assert entry["next_stale_in_secs"] is None
