# Crystalline Reverie: design

**Status:** built 2026-12-18 and tested against fakes; the live check (D14) has not been run. Since 2026-12-22 (0.40.4)
the runner waits longer for a slow server (D2, D8).

## Intent

Crystalline has two loops that keep a domain in shape. The reflect loop answers the people who use a domain's Reflection:
feedback on a page, a thread that waits for an answer, a page whose engrams changed or whose freshness ran out. The evolve
loop works the mechanical findings of `evolve_engrams` on the knowledge itself and shares the result as a pull request.
Crystalline never starts a program. A runner outside it asks what is due, takes the domain's lease for that loop, starts an
agent with the prompt the server gives, shares the result, records the run and releases the lease (`docs/automation.md` in
Crystalline).

Crystalline ships one runner, `crystalline <loop> run` and `watch`. It starts Claude Code, a large proprietary binary, one
process per run, and works the due domains one after another. This project is a second runner with four differences:

- **Light and open.** A small Python service on Pydantic AI (MIT), no JavaScript runtime and no Claude Code. It can be
  handed over to the Crystalline project as is.
- **Claude on Amazon Bedrock.** Authenticated by the pod's AWS role (the default AWS credential chain: IRSA or EKS Pod
  Identity), or by a Bedrock API key.
- **Domains side by side.** One process works several due domains at once, never two runs of one loop on one domain.
- **Both loops, each on its own schedule.** Reflect as soon as something is due, evolve once a day, or any cron schedule.

**The name.** A reverie is a daydream, a mind at rest that works through what it has seen (said "REV-uh-ree"). At rest is
also when a memory is sorted, linked and strengthened, and weak ones let go. Reverie does that for a domain while nobody is
at the keyboard: evolve tidies the engrams, and reflect brings what people read in line with them.

It runs as one pod, from a Helm chart whose network policy lets it reach only the Crystalline server and Bedrock.

## Goals

- G1. Work each enabled loop for every domain the agent token may run it on, or for a configured list, on that loop's
  schedule (D1).
- G2. Behave like `crystalline <loop> run` towards the server: the same ctl verbs, lease rules, headers, share, run record,
  outcomes and failure kinds. A domain cannot tell which runner worked it, except by the runner label.
- G3. The agent sees only Crystalline's MCP tools, minus the server's forbidden list for that loop. No shell, no files, no
  web, no other MCP server.
- G4. Up to `max_parallel` runs at once in one process, each in its own MCP session with its own headers.
- G5. Bedrock through the AWS credential chain, or through `AWS_BEARER_TOKEN_BEDROCK` when it is set.
- G6. A Helm chart: one Deployment, a ServiceAccount for the AWS role, Secrets by reference, and network policies that deny
  all ingress and allow egress only to DNS, the Crystalline server, Bedrock and what the AWS credentials need.
- G7. Everything provable without a live model is proven by tests against a fake Crystalline and a scripted model.

## Non-goals

- The webhook trigger. It needs ingress to the pod. The runner polls or follows its schedule. Webhooks can come later.
- Reading any other system (issue trackers, code hosts, chat). A Reflection that needs outside facts gets them as engrams
  written into the domain by something else, before the run. The runner never reaches anything but Crystalline and Bedrock.
- Running evolve on an instance of its own (a pod with its own daemon that joins the domain from its origin). The runner
  works in remote mode only, against the server that is the domain's home.
- A UI, a dashboard or an HTTP API of the runner's own.
- Other model providers. The design does not block them (Pydantic AI has many), but only Bedrock is built and tested.

## Anti-goals

Any of these makes the runner a failure even if it works:

- The agent gets a shell, a file tool, a web tool or any MCP server besides Crystalline.
- A token (an agent token, a lease token, the Bedrock key) appears in a log, an error message, the agent's context or the
  run record.
- Two runs of one loop work one domain at once, or a run keeps working after its lease is lost.
- A run's session is not bound to its loop, so one loop's writes could land in the other loop's lease.
- A pod stop leaves a run unrecorded when there was time to record it.
- Any company, product or customer name other than Crystalline, Claude, Amazon Bedrock, AWS, Pydantic, Kubernetes, Helm,
  Cilium, EKS, GitHub and the libraries used (an identifier such as an image reference or an action name excepted).

## Constraints

- **Crystalline's automation API is the contract.** Verify every request and answer shape against Crystalline's source at
  the pinned release **v0.40.2** (`crates/service/src/automation_ctl.rs`, `crates/engine/src/engine/automation.rs`,
  `crates/core/src/automation.rs`, `crates/cli/src/automation/run.rs`, `docs/automation.md`), not against this document
  and not against `main`. Pin that version in one constant and in the README.
- **The ctl route.** `POST <server>/api/v1/ctl` with `Authorization: Bearer <cag_ token>`. An agent of the loops reaches
  only the automation verbs: `automation_status`, `automation_prompt`, `automation_lease_take`, `automation_lease_renew`,
  `automation_lease_release`, `automation_share`, `automation_run_record`, `automation_runs`. Each takes the loop.
- **The MCP endpoint.** Streamable HTTP at the server's MCP URL, with three headers per session:
  `Authorization: Bearer <cag_ token>`, `X-Crystalline-Run-Domain: <domain>` and `X-Crystalline-Run-Loop: <loop>`. The
  server believes the two run headers only while the token holds that domain's lease for that loop, so the session opens
  after the lease is taken. The loop header binds the session: a write is noted only in that loop's lease, and the other
  loop's work is refused. The runner always sends it.
- **Who may run which loop.** An agent of the loops is made with `--loops reflect`, `evolve` or both. Reflect runs only on
  the domain's Reflection home. Evolve on a team domain runs only on its evolve home; elsewhere the status says
  `runs on <home>` and is never due. The runner treats that as "not due" and logs it once per domain.
- **The lease.** Renewed on the interval the take answers (`renew_secs`), stale after 5 minutes. Its token is a secret held
  in memory only.
- **The Host header.** The server checks it. A cluster service name must be in the server's
  `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`. The README says so.
- **Kubernetes network policies cannot match host names.** Bedrock is reached through a VPC interface endpoint for
  `bedrock-runtime`, whose subnet ranges the chart allows. A cluster with Cilium can use a host-name rule instead (see D10).
- **Pinned dependencies.** The base image by digest with a trailing comment naming the version, Python packages through a
  lock file with hashes.

## Approaches considered

### The harness

| Approach | Trade-off |
|---|---|
| **Python with Pydantic AI (chosen)** | MIT, small (`pydantic-ai-slim[bedrock,mcp]`). Bedrock Converse with Claude prompt caching, both Bedrock auth modes, an MCP toolset with headers per connection, a tool filter, no built-in tools, limits on requests, tool calls, tokens and cost (`UsageLimits`, `cost_limit` included), async, so N runs are N tasks in one process. |
| An agent of our own on the model vendor's SDK and the MCP SDK, in a JavaScript runtime | The smallest image and the Messages API on Bedrock, but about 150 to 300 lines of agent loop of our own, cost from usage by hand, and the tool runner is still beta. |
| A single-binary open-source agent CLI, one process per run | No agent-loop code, Apache-2.0, about 54 MB. No cost cap, the headers go into a recipe file, a large refactor is in progress, and a spike would have to prove no extra tool appears. |
| Claude Code or the Claude Agent SDK | What `crystalline <loop> run` uses: every control is a flag. Proprietary, about 290 to 320 MB, one process per session. The point of this project is not to need it. |
| A desktop-oriented agent framework | Rejected: its only Bedrock login is an API key, it has no tool allow or deny list and it reaches MCP through its one `bash` tool. |
| An AWS-native agent framework | Close to Pydantic AI and the most AWS-native, but no built-in turn or cost cap. |
| A workflow tool with a UI | Rejected: a workflow server, far from light. |

The comparison was made on 2026-12-18 against the projects' current docs and source.

### One runner for both loops, or one per loop

Chosen: **one runner, the loop as a setting.** Crystalline's own `run.rs` works both loops through one code path; they
differ in a handful of values (the loop name, the tool that reads the queue, the prompt and forbidden list the server
answers, where the loop may run). A runner per loop would copy the lease, session, outcome, share and record code, and the
copies would drift. One `cag_` token can carry both loops; a token per loop is allowed too (D9).

## Decisions

### D1. Schedules

Each loop has a schedule, `REVERIE_REFLECT_SCHEDULE` and `REVERIE_EVOLVE_SCHEDULE`. A value is one of:

- **`@due`**: check the loop's status every `REVERIE_POLL_INTERVAL_SECONDS` (default 30) and run what is due as soon as
  it is due. For reflect, also wake when `next_stale_in_secs` says a page falls due before the next check.
- **A cron expression** (five fields: minute, hour, day of month, month, day of week): check the loop's status once at each
  tick and run whatever is due then. A tick with nothing due starts nothing. A tick missed while the process was down is not
  made up; the next tick checks again.
- **Empty or unset**: the loop is off.

Cron times are in `REVERIE_SCHEDULE_TZ` (an IANA zone, default `UTC`). At least one loop must be on, or the process
refuses to start. A bad expression or zone stops the process at start with a message that names the variable. Defaults:
reflect `@due`, evolve off.

The README shows examples:

```sh
REVERIE_REFLECT_SCHEDULE="@due"            # answer as soon as something is due
REVERIE_EVOLVE_SCHEDULE="0 3 * * *"        # evolve every day at 03:00
REVERIE_SCHEDULE_TZ="Europe/Berlin"

REVERIE_REFLECT_SCHEDULE="0 7,12,17 * * 1-5"   # reflect three times on working days
REVERIE_EVOLVE_SCHEDULE="0 3 * * 0"            # evolve weekly, Sunday 03:00

REVERIE_REFLECT_SCHEDULE=""                # evolve only
REVERIE_EVOLVE_SCHEDULE="30 2 * * *"
```

### D2. One process, one beat per loop

A beat for a loop, started by its schedule:

1. `automation_status` for the loop (with counts; a status without counts cannot say what is due), bounded by 240 s
   (at start by the 300 s of every verb),
   below the 300 s of every ctl verb. It was 30 s until 0.40.4: the evolve status of a large server takes longer, so
   every beat failed, evolve never started, and each beat left one more sweep running on the server, which finishes it
   after the client has left. After 30 s without an answer the runner logs `status_slow` once, so the wait shows in the
   log. A status over the limit ends the beat as failed, and the next beat asks again. Keep only the domains that are due, not running, not
   backing off, not held, not `runs on` another instance, and in `domains` when that list is set. Then log `beat` with
   these domains, before any run starts (D12).
2. For each such domain, while fewer than `max_parallel` runs are active in the whole process and none is active for that
   loop and domain: start a run task (D3).

The two loops' beats run independently. Reflect and evolve may work one domain at once: their leases are separate and the
loop header keeps their writes apart, as with Crystalline's own runners. The runner's own state is in memory only: after a
restart a lease it held goes stale by itself within 5 minutes, as with Crystalline's runner.

### D3. One run, step by step

1. `automation_prompt` with the loop, the domain, `max_items` and `skills_loaded: false`. Keep the prompt and
   `disallowed_tools`. Any refusal ends the run before the lease, as Crystalline's runner does.
2. `automation_lease_take` with the loop and `runner: <label>` (default `reverie`). "Already running" or "runs on …"
   ends the run quietly, with no record (`run.rs: is_busy`). Any other refusal, "Nothing is due …" included, ends the
   run with no lease and is logged by the caller, as `run.rs` returns it. When the answer carries `share_refused` and
   sharing is on, end the run as Crystalline's runner does (`run.rs:209`). Log what the take says about the evolve home,
   as `run.rs:187` reads it.
3. Open the MCP session with the three headers. List its tools. Remove every tool named in `disallowed_tools`.
4. Start the agent (D5) and renew the lease every `renew_secs` seconds as the take answered it, read the way `run.rs` reads
   it (`renew_secs()`, `run.rs:535`). A refused renew (the lease is lost) stops the agent at once. A renewer that ends any
   other way (a bug: `run.rs`'s renewer has no such end) is logged and started again, and the agent stops; the run is
   recorded `failed`/`transient` with "Renewing the lease failed, so the agent was stopped: <error>." (the error redacted)
5. Parse the summary block from the agent's last message (D6) and work out the outcome.
6. When the agent ended by itself (not stopped, not cut off by a lost lease, not broken), whatever the outcome, and
   unless sharing is off for the loop: `automation_share` with the summary (`run.rs:263`).
7. `automation_run_record` with the outcome, the counts, the summary and, for `failed`, the `failure_kind`. The record
   releases the lease. Call `automation_lease_release` only when the record failed, unless the lease was lost (another
   run holds it then). Retry as `run.rs` retries.

Every exit path after step 2, an exception included, reaches step 7 or the release. The lease token and the agent token are
never logged, never put in an exception message and never passed to the model.

### D4. `run.rs` is the rule

Where this document and Crystalline's `crates/cli/src/automation/run.rs` at v0.40.2 differ on what the server sees (the
outcome, the failure kind, renewing, sharing, recording, retries), `run.rs` wins, and the difference is a bug in this
document. D6 and D7 summarise it; they do not replace it. Each rule ported carries a comment naming the `run.rs` function it
comes from, and its tests are ported from `run.rs`'s own, for both loops.

One deliberate exception: after a record that failed, the runner releases the lease (D3 step 7), unless the lease was
lost; `run.rs` leaves it to go stale within 5 minutes. So the next run of that loop on that domain need not wait 5
minutes.

The values that differ per loop live in one table in the code, with the version they came from:

| | reflect | evolve |
|---|---|---|
| loop name in ctl calls and the header | `reflect` | `evolve` |
| the tool whose call means "read its queue" (`run.rs:867`) | `reflect` | `evolve_engrams` |
| `next_stale_in_secs` used by `@due` | yes | no (always null) |

### D5. The agent

- Pydantic AI `Agent` with the Bedrock model `model_id` (an inference profile id such as `<geo>.anthropic.claude-<model>`;
  required, no default), the server's prompt, verbatim, as the system prompt, and one toolset: the filtered Crystalline
  MCP toolset of D3 step 3. No other tools. No prefix on tool names.
- A reflect run also gets the routing block, which the server sends as the instructions of the MCP session: the domains
  the run may read and what each is for. The skill the prompt has the agent read first says to start from it. It goes
  after the prompt, as a system block of its own, and the cache point behind it covers both. An evolve run works on the
  findings of one domain and gets no block. The server may send its short pointer or nothing; the run goes on either way.
  Since 0.41.0.
- Prompt caching on for the system prompt, the tool definitions and the messages.
- `UsageLimits`: `request_limit = max_turns`, always passed. Reaching it is a failed run (D7).
- The cost cap is checked by the runner after each model response, not by Pydantic AI's `cost_limit`, which only warns
  when it has no price for the model (checked at Pydantic AI 2.85.0). Reaching it is a failed run (D7).
- The cost cap needs a price for the model. When Pydantic AI's price data does not know `model_id`, the prices come from
  `REVERIE_PRICE_INPUT_PER_MTOK` and `REVERIE_PRICE_OUTPUT_PER_MTOK` (USD per million tokens; cache reads and
  writes at the model family's usual ratios, stated in the code). With a cap set and no price known, the runner refuses to
  start. Without a cap, no price is needed.
- A Bedrock request waits up to 300 s for the next piece of a streamed answer, and is not sent again after that:
  botocore's own three tries made it 15 minutes without a line. The limit itself stays, because it counts over the whole
  answer of a model that is not streamed. `model_slow` is logged once after 60 s.
- One agent run per lease. No memory carries from one run to the next.

### D6. The summary block and the outcome

The server's prompt tells the agent to end with a fixed block: `Done: <n>`, `Left for a person: <n>`, `Errors: <n>` and a
few lines. Port the parser and the outcome rules from `run.rs` rather than inventing new ones:

- `done`: a summary block, below the item cap. Also a session that ended without an error, read its queue (D4's table),
  wrote nothing and gave no summary block: it found nothing to do (`run.rs:574`, `:645`).
- `stopped_at_cap`: a summary block that reached the cap.
- `failed`: otherwise, for example no summary block after a write, a limit reached, an error, a stop signal or a lost
  lease.

The summary block stays in the agent's text, not in a structured output, so the server's prompt remains the one place that
defines it.

### D7. Failure kinds

Copy Crystalline's rules: a run that wrote and ended without a summary block, or wrote and reached its turn limit, is
`deterministic`; every other failure is `transient`. "Wrote" means the agent called any tool that is not in Crystalline's
`HEADLESS_READ_TOOLS` (`crates/core/src/automation.rs`), whether or not the call succeeded (`run.rs:882`). Pin that list in
one constant with the version it came from. The two-strike hold is the server's job; the runner only reports the kind.

### D8. Checks at start, before any lease

At start, and again when a beat finds the server's version changed, the runner:

- calls `automation_prompt` once for an enabled loop and reads the server's version from it, and refuses to run against a
  server older than v0.40.2, with a message that names both versions (only the numeric `major.minor.patch` prefix is
  compared, so a build with a suffix such as `0.40.2-custom` is accepted);
- opens one MCP session per token with no run headers (an agent outside a lease still reaches `tools/list` and the
  `skills` tool) and refuses to run when no `skills` tool is served. The handshake gets 60 s, as in a run (the library's
  own 5 s are too short for an agent on a large server before 0.40.4), and the whole check 90 s per token, so the
  handshake always ends by its own limit and the refusal names it. Checking this per run, after the lease, would fail
  every run and back the domain off up to 6 hours for a setting only an admin can change.

When a run's prompt names a version other than the one checked (or the first one, when no enabled loop listed a domain
at start, so none could be checked), the run waits for that re-check before its lease: it takes the lease only when the
re-check passed, and when it refused the run ends with no lease and no record, like every other run held meanwhile. So no
run ever works on a server whose version was not checked.

Beside these checks each distinct model gets one very small request (since 0.40.4, `bedrock.py`). A failure is an ERROR
line and nothing more: an outage passes, and a wrong setting is told at once instead of at the first run. It is bounded at
30 s and runs in a daemon thread, so it holds up neither the loops nor a stop.

A refusal at start stops the process with a non-zero exit, so the pod's restarts make it visible. A token that does not
carry an enabled loop shows up as a refusal of the first status call for that loop, which also stops the process. The
README names the server settings this needs: `auth.mcp` on, an agent of the loops with each loop the runner works, the
`skills` tool served, and the runner's host name in `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` when it uses a name people do not.

### D9. Configuration

Environment variables, read once at start. A bad value stops the process with a message that names the variable. A setting
with a per-loop form (`REVERIE_<LOOP>_...`, where `<LOOP>` is `REFLECT` or `EVOLVE`) uses the per-loop value when set,
else the shared one, else the default.

| Variable | Default | Meaning |
|---|---|---|
| `CRYSTALLINE_REMOTE_URL` | required | The server's base URL. The ctl route and the MCP URL derive from it, as in Crystalline's runner. |
| `CRYSTALLINE_REMOTE_TOKEN` or `CRYSTALLINE_REMOTE_TOKEN_FILE` | required unless both loops have their own | The `cag_` token of an agent of the loops. |
| `REVERIE_<LOOP>_TOKEN` or `..._TOKEN_FILE` | the shared token | A token for one loop only. |
| `REVERIE_REFLECT_SCHEDULE` | `@due` | D1. |
| `REVERIE_EVOLVE_SCHEDULE` | empty (off) | D1. |
| `REVERIE_SCHEDULE_TZ` | `UTC` | D1. |
| `REVERIE_POLL_INTERVAL_SECONDS` | 30 | Seconds between checks of a `@due` loop. |
| `REVERIE_DOMAINS`, `REVERIE_<LOOP>_DOMAINS` | empty: every domain the token may run | A comma-separated allowlist. |
| `REVERIE_MAX_PARALLEL` | 2 | Runs at once in the whole process, both loops together. |
| `REVERIE_MAX_ITEMS`, `REVERIE_<LOOP>_MAX_ITEMS` | 20 | Passed to `automation_prompt`; 1 to 4294967295. |
| `REVERIE_MAX_TURNS`, `REVERIE_<LOOP>_MAX_TURNS` | 60 | Model requests per run. |
| `REVERIE_MAX_COST_USD`, `REVERIE_<LOOP>_MAX_COST_USD` | unset | A cost cap per run. |
| `REVERIE_MODEL_ID`, `REVERIE_<LOOP>_MODEL_ID` | required | The Bedrock model or inference profile id. |
| `REVERIE_PRICE_INPUT_PER_MTOK`, `REVERIE_PRICE_OUTPUT_PER_MTOK` (and per loop) | unset | D5. |
| `REVERIE_SHARE`, `REVERIE_<LOOP>_SHARE` | `true` | `false` keeps the changes unshared, like `--no-share`. |
| `REVERIE_LABEL` | `reverie` | The runner label on the lease and the record; 1 to 128 bytes. |
| `AWS_REGION` | required | Bedrock's region. |
| `AWS_BEARER_TOKEN_BEDROCK` | unset | When set, Bedrock is called with this key instead of the credential chain. |
| `REVERIE_HEARTBEAT_PATH` | `/tmp/reverie-heartbeat` | The file the liveness timer touches (D10). |
| `REVERIE_TRANSCRIPT` | `false` | `true` prints a per-run transcript to stdout for debugging (D12), still without tokens. |

Values are checked at start, and a bad one stops the process with the variable's name: booleans are `true` or `false`
exactly; `CRYSTALLINE_REMOTE_URL` names a host; cost values (`MAX_COST_USD`, the prices) are finite numbers, not negative,
and a cost cap is above zero; a token
(`CRYSTALLINE_REMOTE_TOKEN`, `REVERIE_<LOOP>_TOKEN`, `AWS_BEARER_TOKEN_BEDROCK`) has at least 8 characters, because
every token is cut out of every log line and a shorter one would cut plain words. A token file is read only when a loop
uses it.

The names `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN(_FILE)` are the ones Crystalline's own runner reads, so a
Secret written for one works for the other.

### D10. Container and chart

- **Image:** distroless (`gcr.io/distroless/cc-debian13:nonroot`, pinned by its index digest) with a standalone CPython
  3.15 installed by uv, because Debian's distroless Python is 3.13; the locked dependencies, a non-root user (65532), a
  read-only root file system, no shell. Built for linux/amd64 and linux/arm64 from wheels only. Liveness through a
  heartbeat file the process touches on a timer of its own (not on a beat, since a cron loop may tick once a day),
  checked by an exec probe; no port is opened.
- **Chart** (`chart/`):
  - Deployment, 1 replica, `strategy: Recreate`, `terminationGracePeriodSeconds: 30`, security context as above.
  - The schedules and the other settings of D9 as values, with the README's examples in the values file's comments.
  - ServiceAccount with free annotations, so IRSA (`eks.amazonaws.com/role-arn`) or EKS Pod Identity both work.
  - Secrets by reference only: the agent token or tokens and, optionally, the Bedrock key. The chart never creates a
    Secret with a value in it.
  - NetworkPolicy: deny all ingress. Egress only to DNS (kube-dns, 53 UDP and TCP), the Crystalline server (a pod and
    namespace selector, or CIDRs, and its port), the Bedrock VPC endpoint's CIDRs on 443, and what the credentials need:
    the STS VPC endpoint's CIDRs on 443 for IRSA, or the EKS Pod Identity agent (`169.254.170.23/32` on 80) for Pod
    Identity.
  - Optional `CiliumNetworkPolicy` (off by default) with `toFQDNs` for `bedrock-runtime.<region>.amazonaws.com` and
    `sts.<region>.amazonaws.com`, for a cluster without VPC endpoints.
  - No egress peer has a default: the chart fails to render until the Crystalline peer and one Bedrock route (VPC
    endpoint CIDRs or the Cilium option) are set, so an install never quietly opens or quietly blocks a path.
- **Image registry:** `ghcr.io/jordiboehme/crystalline-reverie`, published by a Crystalline release for amd64 and
  arm64 under its version. The chart takes the repository and tag as values; CI builds the image without pushing it.

A cron loop is scheduled inside the process, not by a Kubernetes CronJob: one Deployment serves both loops, and a
long-lived process is what `@due` needs anyway.

### D11. Stopping

On SIGTERM the runner starts no new run, stops every agent, records each run as `failed`/`transient` and releases its
lease, all within 25 seconds (the chart's grace period is 30). Then it exits 0.

An AWS request that hangs holds up neither the stop nor the loops (since 0.40.4). The Bedrock model is built in a daemon
thread, because the AWS client asks for its credentials while it is built. A request to the model runs in a thread of
Pydantic AI's that Python would wait for at its end, and a lookup of a host name in one of the event loop's. The loop is
closed without a wait for its threads, and the process ends with `os._exit` when such a thread is left,
after `stopped` is written and with the same exit code.

### D12. Logging

One JSON line per event on stdout, each with the loop: beat, run start, lease taken or refused, renew failed, tool call
(name and whether it succeeded, never its arguments), outcome, share and record answers, and the next tick of each cron
loop at start.

Since 0.40.4:

- A line has the shape of Crystalline's JSON log: `timestamp`, `level`, `message`, `target`, then `event` and the fields.
  The message holds the reason, because a log viewer may show nothing else.
- A failed step names its cause. The libraries wrap it in several exceptions, so `failure.py` walks the chain and groups
  to the first one that says what happened. It gives type names and sentences of ours, never a transport error's text,
  which can hold a URL, a proxy login or a header. The text of an error about a bad header is left out everywhere,
  because it quotes the header.
- An error of AWS is logged with its code, status, request id and text. The text can name the account and the role, which
  is no secret and is what an operator needs. For a wrong signature only the code is logged, because AWS quotes the whole
  signed request there.
- A failed tool call has a code for the reason and never the text, which can quote the domain.
- Each request to Crystalline has an `x-request-id`. An `httpx2.Auth` on the MCP session sets it and keeps the HTTP
  status, which the MCP client drops. It needs no HTTP client of our own, so the handshake's limit stays where it was.
- Secrets are cut out twice: every value we know (tokens, the Bedrock key, the login of the server's URL) and everything
  with the shape of a secret, for errors that carry what a library sent. The agent's own summary goes into a pull
  request, so there only the known values and forms that can be nothing but a token are cut out.
- The libraries' own lines come out in the same shape from WARN on. Their DEBUG lines stay off: botocore prints
  credentials there.

Since 0.41.0:

- The HTTP status is the field `http_status`. It was `status`, and Datadog reads a field of that name as the severity by
  default, so an ERROR line could show as something else. `log.py` renames a field called `status`, `severity`, `host`,
  `service` or `source` by a trailing `_`, as it does for the line's own keys.
- `beat` is written after the status came and says what is due. A `@due` loop writes it when the result differs from the
  last one, after a failed beat, and else once an hour. A cron loop writes it at every tick.
- `start_checks_passed` speaks of the server only. The model's check runs beside it and has its own line.
- Every run that took a lease has one line with its duration, tokens and cost: `run_outcome`, or `run_not_started` when no
  agent started. `run.py` makes the meter and hands it to the agent, because a stop or a lost lease cancels the agent and
  its result is lost. The meter counts with and without a cost cap. Without a cap no pricing error ends a run.
- The same line has `routing_chars`, the size of the routing block, and never its text, which holds what the domains
  say of themselves. It is not in `run_start`, because the MCP session opens after that line.

Agent text is not logged by default; a setting turns on a per-run transcript to stdout for debugging, still
without tokens.

### D13. Tests

- **Unit:** configuration with the per-loop fallbacks, the schedule parser and next-tick computation (time zones and
  daylight-saving changes included), the summary parser and outcome rules (cases ported from `run.rs`, for both loops), the
  tool filter, the failure kinds, the beat's choice of domains.
- **Against fakes:** a fake Crystalline (ctl route and a Streamable HTTP MCP server, built with the MCP Python SDK) and a
  scripted model (Pydantic AI's `FunctionModel`), with a clock the tests control. Cover: nothing due; one domain done for
  each loop; reflect and evolve on one domain at once, each session sending its own loop header; two domains at once;
  `max_parallel` reached across loops; a cron tick runs and a `@due` loop polls; `runs on` another instance is skipped;
  lease already held; a lost lease mid-run; no summary block after a write (deterministic); read-only and no summary
  (done); a limit reached; a forbidden tool never offered to the model; the headers sent on every MCP request; SIGTERM
  mid-run records and releases; a token never appears in captured logs.
- **Chart:** `helm lint` and `helm template` with each network option, checked by a test that the rendered policies allow
  only the expected peers, and that rendering fails with no egress peer set.
- A fake proves our idea of Crystalline, not Crystalline. The README lists what was checked live and what was not.

### D14. Live check before anyone relies on it

Against a real Crystalline v0.40.2 with a test domain and real Bedrock: a reflect run that answers a feedback item and
shares, an evolve run that fixes a mechanical finding and opens its pull request, reflect and evolve on one domain at once,
two domains at once, a cron tick, a stop mid-run, and the run records and backoff the server shows afterwards. Record it in
`docs/live-check.md`.

## Layout

```
reverie/
  README.md            what it is, configuration and schedule examples, the Crystalline version it was checked against,
                       what is not live-checked
  pyproject.toml       uv project; uv.lock with hashes
  src/reverie/     config, schedule, ctl client, mcp session, agent, summary parser, run, beats, main
  tests/
  Dockerfile
  chart/               the Helm chart
  HANDOVER.md          the state it arrived in: what is not checked live, the pinned versions, the open questions
  docs/design.md       this file
  docs/crystalline-contract.md   the Crystalline v0.40.2 facts the code depends on, with file and line
  docs/live-check.md   written by D14
```

The image is `crystalline-reverie`. The folder is self-contained: nothing in it imports or names anything outside it,
so it can move to the Crystalline repository as is. The one file outside it is its CI workflow,
`.github/workflows/reverie.yml`, which `ci.yml` calls when this folder changes (lint, type check, tests, `helm lint`
and `helm template`, an image build without push). It moves with the folder. The checks of the repository it was built in
ignore the folder.

## Out of this design

Deploying this runner to a real cluster is separate work that follows a passed live check. Any other runner of the loops
on the same server, `crystalline <loop> run` included, is kept off a domain while this one works it by the lease, so both
may run side by side.

## Left to the builder

- Exact request and answer shapes, read from Crystalline v0.40.2 source.
- Versions: the newest stable of each, pinned, with their changelogs read for breaking changes and bugs that touch this
  runner (`HANDOVER.md`'s "Pinned versions" holds the result of 2026-12-18: Python 3.15, Pydantic AI 2.82, MCP SDK 2.3,
  httpx2, Helm 4).
- A status call's own bound: decided, 240 s since 0.40.4 (D2).
