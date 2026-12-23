"""Constants copied from Crystalline, the contract this service runs against."""

import re
from enum import StrEnum
from urllib.parse import quote

# The Crystalline version whose source this file and docs/crystalline-contract.md were last
# read against. Every Crystalline release moves it, after that read: scripts/version-pins.sh
# compares it with the workspace version, so keep it on one line in this form.
CHECKED_AGAINST = "0.41.0"

# The oldest server the runner accepts (beats.py refuses an older one). A release does not
# move it. Raise it only when a ported change needs the newer server.
CRYSTALLINE_VERSION = "0.40.2"


class Loop(StrEnum):
    # crates/core/src/automation.rs:102 (`Loop`): the values the ctl route takes.
    REFLECT = "reflect"
    EVOLVE = "evolve"


# crates/core/src/automation.rs:242 (HEADLESS_READ_TOOLS). Any other tool call is a write.
HEADLESS_READ_TOOLS: frozenset[str] = frozenset(
    {
        "skills",
        "search_engrams",
        "read_engram",
        "build_context",
        "recent_activity",
        "list_domains",
        "browse_domain",
        "validate_engrams",
        "infer_schema",
        "vocabulary",
        "evolve_engrams",
        "reflect",
        "read_reflection",
        "origin_status",
    }
)


def queue_tool(loop: Loop) -> str:
    """The tool that reads the loop's queue (reflect -> reflect, evolve -> evolve_engrams)."""
    return "reflect" if loop is Loop.REFLECT else "evolve_engrams"


# crates/core/src/automation.rs:15 (LEASE_RENEW_SECS): the default renew period when the
# take's answer has no `renew_secs`.
LEASE_RENEW_SECS = 60
# crates/cli/src/automation/run.rs:13 (RENEW_LIMIT): each renew is bounded by 15 s.
RENEW_LIMIT_S = 15
# crates/cli/src/automation/run.rs:16 (RECORD_LIMIT): each record try is bounded by 60 s.
RECORD_LIMIT_S = 60
# crates/cli/src/automation/run.rs:28 (RECORD_WAITS): waits between record tries.
RECORD_WAITS_S = (1, 2, 4)
# crates/cli/src/automation/run.rs:21 (STOPPED_RECORD_BUDGET): after a stop, 15 s in all.
STOPPED_RECORD_BUDGET_S = 15
# crates/cli/src/automation/run.rs:25 (STOPPED_RECORD_TRY): after a stop, the first try gets 10 s.
STOPPED_RECORD_TRY_S = 10
# crates/cli/src/automation.rs:57 (REMOTE_VERB_LIMIT): every remote verb is bounded by 300 s.
VERB_LIMIT_S = 300

# crates/cli/src/automation/run.rs:381 (RUN_NOT_SHARED).
RUN_NOT_SHARED = "The changes of this run could not be shared and stay on this instance. An admin can see why."
# crates/core/src/automation.rs:60 (NO_SUMMARY_AFTER_WRITES).
NO_SUMMARY_AFTER_WRITES = "The agent wrote and ended without a summary block."
# crates/core/src/automation.rs:64 (MAX_TURNS_AFTER_WRITES).
MAX_TURNS_AFTER_WRITES = "The agent wrote and reached its turn limit."

# crates/service/src/mcp.rs:7707 (RUN_DOMAIN_HEADER): the domain a run's MCP session is for.
RUN_DOMAIN_HEADER = "X-Crystalline-Run-Domain"
# crates/service/src/mcp.rs:7714 (RUN_LOOP_HEADER): the loop a run's MCP session is for.
RUN_LOOP_HEADER = "X-Crystalline-Run-Loop"

# crates/cli/src/automation.rs:60 (STOP_GRACE): how long a stopped agent gets to end.
STOP_GRACE_S = 5


# The first server that percent-decodes RUN_DOMAIN_HEADER (crates/service/src/mcp.rs:
# run_domain_of_header). An older one cannot match an encoded name to its lease, and then
# limits the session to every lease the agent holds instead of the one.
ENCODED_DOMAINS_SINCE = "0.40.3"

_VERSION = re.compile(r"(\d+)\.(\d+)\.(\d+)")


def version_parts(version: str) -> tuple[int, ...] | None:
    """`major.minor.patch` at the start of `version`; None when it does not start so."""
    match = _VERSION.match(version)
    return tuple(int(n) for n in match.groups()) if match else None


def run_domain_header(domain: str) -> str:
    """The value of `RUN_DOMAIN_HEADER` for `domain` (mcp.rs: run_domain_header_value).

    Percent-encoded UTF-8, because a domain name may hold any letter and a header value
    arrives only as visible ASCII. An ASCII name stays as it is, `%` excepted.
    """
    return quote(domain, safe=_HEADER_SAFE)


_HEADER_SAFE = "".join(chr(n) for n in range(0x20, 0x7F) if chr(n) != "%")


def bindable(domain: str, server_version: str) -> bool:
    """Whether a server of `server_version` reads `domain` out of `RUN_DOMAIN_HEADER`."""
    if run_domain_header(domain) == domain:
        return True
    found, needed = version_parts(server_version), version_parts(ENCODED_DOMAINS_SINCE)
    return found is not None and needed is not None and found >= needed
