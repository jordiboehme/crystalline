# The Crystalline contract this runner depends on

The runner was written against Crystalline **v0.40.2** (tag `v0.40.2`: tag object `38f32949`, commit `be509e10`,
2026-12-17). Every fact below was read in the source at that tag, with `git show v0.40.2:<path>`, and each one names its
file and line there. Of the runner, only the check of the `skills` tool at start has run against a live server (0.40.2, on
2026-12-22; see the README's "What was checked live").

The lines were read again on 2026-12-21, when the folder moved into the Crystalline repository: `main` was the v0.40.2
commit itself, and every line still says what is written here. Since then the test
`crates/cli/src/automation/run/reverie_drift.rs` fails when the read-only tools, the time limits, the header names,
the fixed texts, the summary block or the outcome rules change in Rust and not here. It does not cover the control route
and the request and answer shapes: read those again by hand.

Read against v0.40.3 on 2026-12-21: of the files named below only `client.rs`, `core` (a test), `mcp.rs` and the reflect
prompt changed since v0.40.2. The run domain header is percent-encoded now (see [The MCP session](#the-mcp-session)) and
the reflect prompt has three more rules, which the server sends. The line numbers below are still those of v0.40.2.

Read against v0.40.4 on 2026-12-22: of the files named below only `mcp.rs` and the engine's `automation.rs` changed since
v0.40.3. The server works out faster which domains a session may read. Its answers, refusals and limits are the same, so
no fact below moved.

Read against v0.41.0 on 2026-12-23: of the files named below only core and its reflect prompt, the engine's
`automation.rs`, `automation_ctl.rs`, `mcp.rs`, `agent_gate.rs` and `crates/remote/src/lib.rs` changed since v0.40.4.
What moved for the runner are the two rows marked "Read at 0.41.0" under [The MCP session](#the-mcp-session). The server
also decides anew which files a run holds back from its share, and the prompt has the rule about the capture skill. Both
reach the runner as they are. Every other fact below is the same, and the line numbers are still those of v0.40.2.

Read against v0.42.0 on 2026-12-29: of the files named below only core and its two prompts, `run.rs`, the engine's
`automation.rs`, `automation_ctl.rs`, `remote_ctl.rs`, `mcp.rs`, `crates/remote/src/lib.rs` and `server_client.rs`
changed since v0.41.0. What moved for the runner is the optional `usage` of the report, marked "Read at 0.42.0" under
[The verbs](#the-verbs). A second 401 with a token from the environment is `TokenRefused` now and no longer
`SignInAgain`; `is_refusal` counts neither, so the choice about a 401 stays as it is. The prompts say more about names of
people, and the server sends them. Every other fact below is the same, and the line numbers are still those of v0.40.2.

Read against v0.42.1 on 2026-12-29: none of the files named below changed since v0.42.0. Every fact below is the same,
and the line numbers are still those of v0.40.2.

Read against v0.43.0 on 2026-12-31: of the files named below only `run.rs` and `logging.rs` changed since v0.42.1. Both
only print in another way: a line that cannot be printed no longer stops the process, and an answer for a script (`--json`,
a dry run) that cannot be written ends with code 2. Every fact below is the same, and the line numbers are still those of
v0.40.2.

Every new Crystalline version needs this read again: read each line below at that version. Where a fact changed, change
the runner file named in the last column and the tests that port it. Then set `CHECKED_AGAINST` in `contract.py` to the
version. The release's pull request fails without it (`scripts/version-pins.sh`).

Paths are relative to the Crystalline repository. "core" is `crates/core/src/automation.rs`, "run.rs" is
`crates/cli/src/automation/run.rs`, "engine" is `crates/engine/src/engine/automation.rs`.

## The control route

| Fact | Source at v0.40.2 | Used in |
|---|---|---|
| The route is `POST <url>/api/v1/ctl`. | `crates/remote/src/lib.rs:122` (`CTL_PATH`) | `ctl.py` (`CTL_PATH`) |
| The request is `{"v": 1, "cmd": <verb>, ...}`, the answer `{"v", "ok": true, "data"}` or `{"v", "ok": false, "error"}`. | `crates/service/src/remote_ctl.rs:4-5` | `ctl.py` (`_classify`) |
| Every envelope, a refusal and a bad body included, comes back with HTTP 200. | `crates/service/src/remote_ctl.rs:199-234` (`handle`) | `ctl.py` (`_classify`) |
| An agent token on a server without `auth.mcp` gets 403; a token the server does not know gets 401 with `WWW-Authenticate`; an unreachable account store gets 503. | `crates/service/src/mcp_gate.rs:353-355`, `:385`, `:427` | `ctl.py` (401, 403 and 503 are unreachable, so tried again; a 403 says to check `auth.mcp` and the agent) |
| An agent of the loops may call eight verbs: `automation_status`, `automation_prompt`, `automation_lease_take`, `automation_lease_renew`, `automation_lease_release`, `automation_run_record`, `automation_share`, `automation_runs`. | `crates/service/src/automation_ctl.rs:22` (`AUTOMATION_COMMANDS`) | `ctl.py` (all but `automation_runs`) |
| The loop values are `reflect` and `evolve`. | core `:102` (`Loop`) | `contract.py` (`Loop`) |
| A refusal counts as a refusal only when it is `Refused` or `Invalid`; anything else is tried again. | `crates/cli/src/automation/client.rs:133` (`is_refusal`) | `ctl.py` (`_classify`) |
| Every remote verb is bounded by 300 s. | `crates/cli/src/automation.rs:57` (`REMOTE_VERB_LIMIT`) | `contract.py` (`VERB_LIMIT_S`) |
| The server works a status to its end when the client has left. **Choice:** the runner waits 240 s for one, below the 300 s above. | `crates/rest/src/detach.rs:34` (read at v0.40.3) | `beats.py` (`BEAT_STATUS_LIMIT_S`) |

## The HTTP answer

`crates/remote/src/server_client.rs` (`post_ctl` at `:1660`) decides what an HTTP answer of the control route means for
Crystalline's own runner. `ctl.py` (`_classify`, `_is_question`) ports it, rule by rule, with two deliberate choices
marked below.

| Fact | Source at v0.40.2 | Used in |
|---|---|---|
| A gateway's 502, 503 or 504 means the server behind it is down: not a refusal. (For a request that changes data, 502 and 504 become `Unanswered`, also not a refusal.) | `server_client.rs:1719`, `:1013` (`gateway`), `:1027` (`sent_gateway`) | `ctl.py` (`_classify`: unreachable) |
| A redirect is refused and never followed. | `server_client.rs:1723`, `:1006` (`redirect`) | `ctl.py` (`_classify`: refused) |
| A 401 leads to one token refresh and one more try; a second 401 ends in `SignInAgain`, which `is_refusal` does not count, so the run tries again. **Choice:** an agent token cannot be refreshed, so the runner counts a 401 as unreachable at once. | `server_client.rs:1726` (`Posted::Unauthorized`), `:1471-1474`; `crates/cli/src/automation/client.rs:133` | `ctl.py` (`_classify`) |
| A 404 or 405 is refused: the server is too old to have the route. | `server_client.rs:1748-1755` | `ctl.py` (`_classify`: refused) |
| Any other status that is not a success is `RemoteFailure::Status`, not a refusal. | `server_client.rs:1756-1762` | `ctl.py` (`_classify`: unreachable) |
| A success whose body is not JSON is refused ("did not answer in the control protocol"). **Choice:** the runner follows this, so a proxy page with status 200 ends a run as refused, not as unreachable. | `server_client.rs:1763-1768` | `ctl.py` (`_classify`) |
| An `ok: false` envelope is `Confirm` when its `confirm` parses as a `Question`, else `Invalid` when its `kind` is `invalid` (`INVALID_KIND`), else `Refused`. `is_refusal` counts `Invalid` and `Refused`, not `Confirm`. | `server_client.rs:1769-1790`, `:243` (`INVALID_KIND`) | `ctl.py` (`_classify`: `Confirm` is unreachable, the other two refused; `kind` needs no check, both are refusals) |
| A `Question` has the string fields `kind`, `question` and `basis`. | `server_client.rs:256` (`Question`) | `ctl.py` (`_is_question`) |

## The verbs

| Fact | Source at v0.40.2 | Used in |
|---|---|---|
| Status entries carry `domain`, `loop`, `due`, `counts`, `left_for_person`, `running`, `runs_on`, `reason`, `last_run`, `delivery`, `next_stale_at`, `next_stale_in_secs`, and `notes` when a connected server did not answer. | engine `:1803-1826` (`loop_status` at `:1714`) | `ctl.py`, `beats.py` |
| A status answer's entries are read from its `domains` list. | `crates/cli/src/automation.rs:461` (`domains_of`) | `ctl.py` (`status`) |
| `next_stale_in_secs` comes from the domain's next stale page. | `crates/engine/src/engine/freshness.rs:271` (`next_stale`) | `beats.py` (early wake for reflect) |
| The prompt request takes `domain`, `max_items` (a whole number from 0 to 4294967295, a `u32`) and `skills_loaded` (true or false). | `crates/service/src/automation_ctl.rs:185-195`, `:197` | `ctl.py`, `config.py` (`MAX_ITEMS_LIMIT`) |
| The prompt answer is `{prompt, disallowed_tools, version, checksum}`; `version` is the server's package version. | core `:362-388` (`RunnerSetup`, `runner_setup`) | `ctl.py`, `main.py` (version floor), `beats.py` (version re-check) |
| The take request names `domain` and `runner`. | `crates/service/src/automation_ctl.rs:140` | `ctl.py` |
| The runner label is trimmed and must be 1 to 128 bytes, else every take is refused as `Invalid`. | engine `:38` (`RUNNER_MAX_BYTES`), `:602-606` | `config.py` (`LABEL_MAX_BYTES`) |
| The take answers `{token, renew_secs}`, and may add `share_refused` and `note`. | engine `:786`, `:663`, `:668-682` | `ctl.py`, `run.py` |
| An agent may try 30 takes in a sliding window of 10 minutes, refused ones included; the 31st is refused (`Refused`) with a text that says when to try again. The count is per agent, so loops that share a token share it. | engine `:44` (`AGENT_TAKE_BUDGET`), `:47` (`AGENT_TAKE_WINDOW`), `:608-614` | `README.md` (Known limits); not modelled in the fake |
| A busy take is refused with `already running` or a text that starts `runs on `. | engine `:32`, `:619`; run.rs `:530` (`is_busy`) | `ctl.py` (`is_busy`) |
| The renew answers `{renewed: true, renew_secs}`. | engine `:812` | `ctl.py` |
| Renew, release, record and share each name `domain` and the lease `token`; the record also carries `report`, the share `summary`. | `crates/service/src/automation_ctl.rs:153-175` | `ctl.py` |
| The report is `{started_at, outcome, done, summary, failure_kind?, usage?}`. (Read at 0.42.0.) | core `:179` (`RunReport`) | `run.py` |
| `usage?` is a list with one entry per model: `model` and, each optional, `input` (without the cached tokens), `output`, `cache_read`, `cache_write`, `cost_microusd` (millionths of a US dollar) and `billing` (`api` or `plan`). The server leaves out a wrong value and keeps the record. A number of which one part is unknown is left out, because a part of a sum would look like the whole one. A server before 0.42.0 ignores the field. (Read at 0.42.0.) | core `usage.rs` (`ModelUsage`, `read_usage`); `crates/cli/src/automation/usage.rs` (`add`) | `pricing.py` (`Meter.report`), `run.py` |
| Outcomes are `done`, `stopped_at_cap`, `failed`, `nothing_due`, `expired`; failure kinds `deterministic`, `transient`. | core `:150-170` (`RunOutcome`), `:74` (`FailureKind`) | `judge.py` |
| A share answers with the outcome `shared`, `no_origin` or `nothing_to_share`. | engine `:1137`, `:1027`, `:1055` (`automation_share` at `:1013`) | `run.py` |
| The record releases the lease. | engine `:856` (`automation_run_record`) | `run.py` |

## Lease timing and the record

| Fact | Source at v0.40.2 | Used in |
|---|---|---|
| The default renew period is 60 s. | core `:15` (`LEASE_RENEW_SECS`) | `contract.py` |
| The renew period is the take's `renew_secs`, else 60, at least 1. Rust reads an override from the environment first; the runner leaves that override out, because it is a test hook of the Rust runner. | run.rs `:535-541` (`renew_secs`) | `ctl.py` (`renew_secs`) |
| Each renew is bounded by 15 s; one that does not answer in time is tried on the next tick; a refused renew means the lease is lost. | run.rs `:13` (`RENEW_LIMIT`), `:752` (`keep_renewed`) | `contract.py`, `ctl.py` |
| Each record try is bounded by 60 s and tried again after 1, 2 and 4 s while unreachable. A refusal is never tried again. | run.rs `:16`, `:28-32`, `:547` (`with_retries`), `:674` (`record_once`), `:694` (`record`) | `contract.py`, `ctl.py` |
| After a stop: one record try of 10 s, then one more with what is left of 15 s. | run.rs `:21`, `:25`, `:712` (`record_stopped`) | `contract.py`, `ctl.py` |
| A stopped agent gets 5 s to end. | `crates/cli/src/automation.rs:60` (`STOP_GRACE`) | `contract.py` |

## The run

| Fact | Source at v0.40.2 | Used in |
|---|---|---|
| One run: prompt, take, agent, judge, share, record. | run.rs `:133` (`run_one`) | `run.py` |
| The lease a run holds, and a run that could not start recorded as failed. | run.rs `:655` (`Lease`), `:729` (`fail_and_err`) | `ctl.py` (`Lease`), `run.py` |
| A run whose record failed leaves its lease to go stale within 5 minutes. **Choice:** the runner releases it instead, unless the lease was lost, so the next run need not wait. | run.rs `:321` (`run_one`: "Its lease goes stale by itself within 5 minutes") | `run.py` (`_run_and_finish`, `_fail_and_record`) |
| A wait that a stop ends early, so a stop never waits on the server. | run.rs `:458` (`unless_stopped`) | `run.py` |
| The agent runs beside the renewer and the stop signal. | run.rs `:965` (`run_agent`) | `run.py` |
| How an agent run ended, and what its session showed. | run.rs `:120` (`Ended`), `:853` (`Session`) | `judge.py` (`Ended`, `Session`) |
| The beat: read the status, run each due domain, log a refused prompt or take and go on. | run.rs `:1066` (`watch_loop`) | `beats.py` |
| A run shares when sharing is on and the agent ended by itself, with exit code 0 or not. | run.rs `:263` | `run.py` |
| A failed share puts `RUN_NOT_SHARED` first in the recorded summary. | run.rs `:279`, `:381` | `contract.py`, `run.py` |
| A tool call writes when it is a Crystalline tool outside `HEADLESS_READ_TOOLS`, or a harness tool that edits files or runs a command (`Bash`, `Edit`, `MultiEdit`, `Write`, `NotebookEdit`). The runner's agent has no harness tools, so only the first half applies. | run.rs `:884` (`writes`), `:879` (`WRITING_HARNESS_TOOLS`) | `agent.py` (`_flags`) |
| A session succeeded when Claude Code's result is `success` and not an error, whatever its text. | run.rs `:898` | `agent.py`, `judge.py` |
| The outcome rules. | run.rs `:585` (`judge`) | `judge.py` and `tests/test_judge.py` |
| The summary block parser. | core `:437` (`parse_run_summary`), `:460` (`count`), `:478` (`next_count`) | `judge.py` and `tests/test_judge.py` |
| The texts `The agent wrote and ended without a summary block.` and `The agent wrote and reached its turn limit.` | core `:60` (`NO_SUMMARY_AFTER_WRITES`), `:64` (`MAX_TURNS_AFTER_WRITES`) | `contract.py` |
| A summary is cut to 2048 bytes at a character boundary. | core `:22` (`SUMMARY_MAX_BYTES`), `:198` (`cap_summary`) | `log.py` (`cut` keeps error text under it) |
| The read-only tools: `skills`, `search_engrams`, `read_engram`, `build_context`, `recent_activity`, `list_domains`, `browse_domain`, `validate_engrams`, `infer_schema`, `vocabulary`, `evolve_engrams`, `reflect`, `read_reflection`, `origin_status`. Any other tool call counts as a write. | core `:242` (`HEADLESS_READ_TOOLS`) | `contract.py` |
| The tools a headless run may never call are sent in the prompt answer's `disallowed_tools`. | core `:266` (`HEADLESS_DISALLOWED_TOOLS`) | `agent.py` (filters the toolset) |

## The MCP session

| Fact | Source at v0.40.2 | Used in |
|---|---|---|
| The MCP endpoint is the server URL with a trailing `/` trimmed and one `/` added. | `crates/cli/src/automation/client.rs:172-177` (`remote_mcp_config`) | `agent.py` |
| A run's session sends `Authorization: Bearer <token>`, `X-Crystalline-Run-Domain` and `X-Crystalline-Run-Loop`. | `crates/cli/src/automation/client.rs:178-181`; `crates/service/src/mcp.rs:7707` (`RUN_DOMAIN_HEADER`), `:7714` (`RUN_LOOP_HEADER`) | `contract.py`, `agent.py` |
| The server reads both run headers with `HeaderValue::to_str` and trims them, so only visible ASCII arrives. Since 0.40.3 the run domain is sent percent-encoded (`run_domain_header_value`) and decoded (`run_domain_of_header`, both in `mcp.rs`); the drift test covers the encoding. | `crates/service/src/mcp.rs:1627` (`header_text`), `:1631` (`to_str`) | `contract.py` (`run_domain_header`, `bindable`), `run.py` |
| Since 0.41.0 an agent with both loops may call `write_engram`, `edit_engram` and `split_engram` in a session bound to reflect, on the domain of its reflect lease. The server decides it on every call from the agent behind the token; the headers only narrow. An agent with only the reflect loop is refused, and its prompt does not name the `crystalline-capture` skill and tells it to answer feedback in a thread or settle it as kept. (Read at 0.41.0.) | `crates/service/src/agent_gate.rs` (`loops_that_may`), engine (`automation_prompt`) | nothing: the runner sends the same token and headers, and the share carries the engrams |
| A domain name may hold any alphanumeric character, Unicode included, plus `-`, `_` and `.`; so a valid domain name can need the encoding above, which v0.40.2 does not decode. | `crates/core/src/config/registration.rs:67` (`validate_domain_name`) | `run.py` (skips such a domain on a server before 0.40.3, `domain_unbindable`) |
| The server sends its routing block as the instructions of the session, in `server/discover` and `initialize` alike: the domains the run may read, and what each is for. It is a short pointer instead when `skills.serve` is `auto` and the process was started for a harness with a session hook, when the caller's domains cannot be read, or when an agent holds no lease. (Read at 0.41.0.) | `crates/service/src/mcp.rs` (`http_arrival_info`, `instructions_variant`) | `agent.py` (reflect only) |

The time of an agent's handshake is no fixed fact. Before 0.40.4 the server compares the readers of every pair of domains
in it, so it grows with the square of their number. `agent.py` (`MCP_INIT_LIMIT_S`) gives it 60 s.

## The log

| Fact | Source at v0.40.3 | Used in |
|---|---|---|
| The server keeps an incoming `x-request-id` of 1 to 64 letters, digits, `.`, `_` or `-`, and writes it as `request_id` on its own lines. | `crates/engine/src/request_id.rs` (`HEADER`, `accepted`) | `ctl.py`, `agent.py` |
| A JSON line starts with `timestamp`, `level`, `message` and `target`, with the event's fields beside them. | `crates/service/src/logging.rs` | `log.py` |

## Not read from source

- **The queue tool of each loop** (`reflect` for reflect, `evolve_engrams` for evolve) comes from the two prompts,
  `crates/core/src/automation/reflect-prompt.md` and `evolve-prompt.md`, not from a constant.
- **The setup steps** in the README (`crystalline agents add`, `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`) were read from
  `docs/automation.md:56` and `:87-94` at v0.40.2, not run.
