from consolidator import contract
from consolidator.contract import Loop, queue_tool


def test_read_tools_match_crystalline() -> None:
    assert contract.HEADLESS_READ_TOOLS == {
        "skills", "search_engrams", "read_engram", "build_context",
        "recent_activity", "list_domains", "browse_domain", "validate_engrams",
        "infer_schema", "vocabulary", "evolve_engrams", "reflect",
        "read_reflection", "origin_status",
    }  # fmt: skip


def test_queue_tools() -> None:
    assert queue_tool(Loop.REFLECT) == "reflect"
    assert queue_tool(Loop.EVOLVE) == "evolve_engrams"


def test_oldest_server_is_no_newer_than_the_version_read() -> None:
    def parts(version: str) -> tuple[int, ...]:
        return tuple(int(n) for n in version.split("."))

    assert len(parts(contract.CHECKED_AGAINST)) == 3
    assert parts(contract.CRYSTALLINE_VERSION) <= parts(contract.CHECKED_AGAINST)


def test_timings_match_crystalline() -> None:
    # run.rs:13-31 and automation.rs (core :15, cli :57, :60) at v0.40.2.
    assert contract.LEASE_RENEW_SECS == 60
    assert contract.RENEW_LIMIT_S == 15
    assert contract.RECORD_LIMIT_S == 60
    assert contract.RECORD_WAITS_S == (1, 2, 4)
    assert contract.STOPPED_RECORD_BUDGET_S == 15
    assert contract.STOPPED_RECORD_TRY_S == 10
    assert contract.VERB_LIMIT_S == 300
    assert contract.STOP_GRACE_S == 5


def test_texts_match_crystalline() -> None:
    # Verbatim from run.rs:381 and core automation.rs:60 and :64 at v0.40.2.
    assert contract.RUN_NOT_SHARED == (
        "The changes of this run could not be shared and stay on this instance. "
        "An admin can see why."
    )
    assert contract.NO_SUMMARY_AFTER_WRITES == (
        "The agent wrote and ended without a summary block."
    )
    assert contract.MAX_TURNS_AFTER_WRITES == (
        "The agent wrote and reached its turn limit."
    )
    assert contract.RUN_DOMAIN_HEADER == "X-Crystalline-Run-Domain"
    assert contract.RUN_LOOP_HEADER == "X-Crystalline-Run-Loop"
    assert [loop.value for loop in Loop] == ["reflect", "evolve"]
