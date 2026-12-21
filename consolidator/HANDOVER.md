# Handover: crystalline-consolidator

This file was written for the move of this folder into the Crystalline repository, which is done. It stays because it
says what state the runner is in, what is not checked live and what is still open.

**In one paragraph.** `crystalline-consolidator` is a runner for Crystalline's two maintenance loops, reflect and evolve.
It does what `crystalline <loop> run` does, with one difference: the agent is Pydantic AI calling Claude on AWS Bedrock,
not Claude Code. It runs as one Kubernetes pod that reaches only the Crystalline server and Bedrock. Its rules for leases,
sharing, outcomes and the run record are ported from `crates/cli/src/automation/run.rs` at **v0.40.2**. It was built and
tested against a fake Crystalline server. **It has never run against a live Crystalline, against Bedrock, or on a
cluster.**

## What arrives

```
consolidator/
  HANDOVER.md                 this file
  README.md                   for operators: settings, schedules, Bedrock, the chart, logs, known limits
  docs/design.md              the decision record: intent, constraints, decisions D1 to D14 with their reasons
  docs/crystalline-contract.md  every Crystalline v0.40.2 fact the code depends on, with its file and line
  pyproject.toml, uv.lock     the uv project; every runtime and dev dependency locked with hashes
  .python-version             3.15
  src/consolidator/           the service (see below)
  tests/                      the test suite; tests/fakes/ holds the fake Crystalline server
  Dockerfile, .dockerignore   the distroless image
  chart/                      the Helm chart; chart/ci/ holds two example value files that CI renders
```

The modules in `src/consolidator/`:

| Module | What it does |
|---|---|
| `contract.py` | Constants copied from Crystalline v0.40.2: loop names, `HEADLESS_READ_TOOLS`, time limits, header names, fixed texts. |
| `ctl.py` | The client of the control route (`POST /api/v1/ctl`) and the lease. |
| `judge.py` | The summary block parser and the outcome rules, ported from `parse_run_summary` and `judge`. |
| `agent.py` | The Pydantic AI agent: the Bedrock model, the MCP toolset minus the server's forbidden tools, the cost and turn caps. |
| `run.py` | One run: prompt, lease, agent, share, record. Ported from `run_one`. |
| `beats.py` | One loop's beat: read the status, run each due domain, at most `CONSOLIDATOR_MAX_PARALLEL` at once. |
| `schedule.py` | `@due` and five-field cron schedules. |
| `config.py` | Settings from the environment. |
| `pricing.py` | Model prices for the cost cap. |
| `log.py` | One JSON line per event; every token is cut out. |
| `main.py` | Start checks, both loops, the heartbeat, the stop. |

`docs/design.md` is the decision record. Read it before you change anything structural: most questions are answered there,
with the reason.

## What state it is in

### Tests

- 356 tests pass and 1 is an expected failure (`uv run pytest`). The expected failure is strict and marks a gap in
  Crystalline, not in this runner (see "Gaps to hand to Crystalline").
- The tests run against a fake Crystalline server (`tests/fakes/crystalline.py`, a control route and a Streamable HTTP MCP
  server) and a scripted model. A fake proves the runner against our reading of Crystalline's source, not against
  Crystalline.
- `tests/test_chart.py` renders the chart with `helm template`. It needs `helm` on `PATH`.
- `ruff check`, `ruff format --check` and `pyright` (strict, on `src/`) are clean. `helm lint --strict` and
  `helm template` pass for both files in `chart/ci/`.
- The image was built and checked locally for linux/amd64 and linux/arm64. The CI workflow first ran on GitHub with the pull request
  that brought the folder in.

### Nothing has run live

There is no `docs/live-check.md`: the live check was not run. Nothing has run against a live Crystalline server, against
real Bedrock, or on a cluster. Not checked live:

- the Bedrock call itself (`ConverseStream` for a Claude model, prompt caching, the AWS credential chain and an API key);
- whether Bedrock's `input_tokens` include the cache tokens, which the cost cap with configured prices relies on;
- IRSA and EKS Pod Identity with `automountServiceAccountToken: false`;
- the NetworkPolicy's Crystalline port as seen after Service translation;
- the Cilium host-name rules, and that `toFQDNs` learns the addresses through Cilium's DNS proxy;
- `network.dns.cidrs` with NodeLocal DNSCache, with and without Cilium;
- on Cilium, whether `toCIDR` matches a node-local DNS address at all: Cilium may give such an address the `host`
  identity, which a CIDR rule does not select (if DNS is blocked there, try a DNS rule with `toEntities: [host]`);
- the version re-check against a real server whose version changes;
- every request and answer shape against a real Crystalline v0.40.2 (they were read from its source);
- the `crystalline agents add` command and the server settings the README names (read from v0.40.2's documentation);
- the IAM resource ARNs for a cross-region inference profile;
- whether the price data bundled with Pydantic AI knows the real Bedrock model id.

**The live check comes before anyone relies on this runner.** Against a real Crystalline with a test domain and real
Bedrock, run at least: one reflect run that answers a feedback item and shares, and one evolve run that fixes a mechanical
finding and opens its pull request. Run them with IRSA or Pod Identity on a cluster, with the Cilium host-name rules if
the cluster uses them. Check whether a run's cost matches Bedrock's bill (the cache-token assumption above), and that the
runner refuses a server older than its version floor. `docs/design.md` D14 lists the full check; write its record into
`docs/live-check.md` and update the README's "What was checked live" section.

### Pinned versions

Crystalline: checked against **v0.40.2** (`contract.CHECKED_AGAINST`). The runner refuses a server older than v0.40.2
(`contract.CRYSTALLINE_VERSION`). Every Crystalline release moves the first one, after somebody read the contract against
it; `scripts/version-pins.sh` fails the release's pull request until then. The second one moves only when a ported change
needs the newer server.

| What | Pin | Where |
|---|---|---|
| CPython | 3.15.3 in the image; `>=3.15,<3.16` for the project | `Dockerfile` (`ARG PYTHON_VERSION`), `pyproject.toml`, `.python-version` |
| uv | 0.14.0, image `ghcr.io/astral-sh/uv:0.14.0@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f` | `Dockerfile`, CI `setup-uv` |
| Build stage base | `debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0` (resolved 2026-12-18) | `Dockerfile` |
| Final image base | `gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd` (resolved 2026-12-18) | `Dockerfile` |
| pydantic-ai-slim[bedrock,mcp] | 2.82.0 | `pyproject.toml`, `uv.lock` |
| mcp | 2.3.0 | `pyproject.toml`, `uv.lock` |
| httpx2 | 2.18.1 | `pyproject.toml`, `uv.lock` |
| boto3 / botocore | 1.45.3 / 1.45.3 | `pyproject.toml`, `uv.lock` |
| cronsim | 2.9 | `pyproject.toml`, `uv.lock` |
| uv_build (build backend) | `>=0.14.0,<0.15`, a range that `uv.lock` does not lock | `pyproject.toml` (`[build-system]`) |
| pydantic (through pydantic-ai) | 2.14.4 | `uv.lock` |
| fastmcp-slim (through pydantic-ai) | 4.2.5 | `uv.lock` |
| genai-prices (through pydantic-ai) | 0.4.0 | `uv.lock` |
| pytest / pytest-asyncio | 9.2.0 / 1.5.0 | `pyproject.toml` (dev) |
| uvicorn / starlette (fake server) | 0.58.0 / 1.10.0 | `pyproject.toml` (dev) |
| ruff / pyright / pyyaml | 0.17.8 / 1.1.414 / 6.0.5 | `pyproject.toml` (dev) |
| Helm | v4.3.3 (chart `apiVersion: v2`) | CI `setup-helm` |
| actions/checkout | `3d3c42e5aac5ba805825da76410c181273ba90b1` (v7.0.1) | CI |
| astral-sh/setup-uv | `36300bab3f61b84e19f32b6bd26b7897f3c7e951` (v10.4.2) | CI |
| azure/setup-helm | `2f5e7bc67f1f9972ab16657bb795f36d8f04de0e` (v5.1.0) | CI |
| docker/setup-buildx-action | `f87e5991a6d7451dcb8d9637bfbc97413f497069` (v4.4.1) | CI |
| docker/build-push-action | `c3c9e263c25d99ce0380d002d59b67737d91b0dc` (v7.4.0) | CI |

Change `uv.lock` only with uv 0.14.0 (for example `uvx uv@0.14.0 lock`): an older uv rewrites it. The README's "The image"
section says how to move the image pins.

## Where it went

It is a top-level folder of the Crystalline repository, beside `fluid/`, since 2026-12-21. Its CI workflow is
`.github/workflows/consolidator.yml`; it runs when this folder or the workflow changes. `ci/` and
`scripts/pack-handover.sh`, which existed only for the handover, are gone.

## What to do first

1. **Read `docs/crystalline-contract.md` against the repository's current `main`.** For every automation change after
   v0.40.2 (the ctl verbs, the lease, the prompt and its answer, the run headers, `HEADLESS_READ_TOOLS`, `judge` and
   `parse_run_summary`), update `contract.py`, `judge.py`, `ctl.py` or `run.py` and the tests that port the Rust cases
   (`tests/test_judge.py`, `tests/test_ctl.py`, `tests/test_run.py`). Every ported rule carries a comment naming its Rust
   function, so `grep -n "run.rs" src/consolidator/*.py` finds them. If the newer server is the new floor, raise
   `CRYSTALLINE_VERSION` too.
2. **Run the checks** from the folder:

   ```sh
   uv sync --locked
   uv run pytest
   uv run ruff check
   uv run ruff format --check
   uv run pyright
   for values in chart/ci/*.yaml; do
     helm lint --strict chart -f "$values"
     helm template consolidator chart -f "$values" > /dev/null
   done
   docker build -t crystalline-consolidator:dev .
   docker run --rm --read-only --tmpfs /tmp crystalline-consolidator:dev --help
   ```

3. **Run the live check** (see "Nothing has run live").

## What is wired in

- `docs/automation.md`, "On Bedrock: the consolidator", and the runner list in `docs/deployment.md` link here.
- `crates/cli/src/automation/run/consolidator_drift.rs` compares the Rust constants with `contract.py` and runs
  `parse_run_summary` and `judge` over `tests/fixtures/run-outcomes.json`. `tests/test_judge.py` runs the port over the
  same file, so a rule that changes on one side only fails a test.

## Open questions this project should decide, not the agent alone

- **Publishing the image.** Whether the project's release workflow builds and publishes the image, under which name and
  in which registry. Today CI builds and checks it but never pushes it, and the chart has no default repository.
- **One multi-arch image.** CI builds linux/amd64 and linux/arm64 separately and makes no combined index. Publishing would
  need one (`docker buildx imagetools create` over the two, or one multi-platform build).
- **ARM runners.** The `image` job builds linux/arm64 on a native runner, `ubuntu-24.04-arm`. GitHub offers that runner
  to public repositories. A private fork needs a plan with arm64 runners, or builds arm64 under emulation (QEMU) on
  `ubuntu-latest`, which is slower.

## Gaps to hand to Crystalline

### A domain whose name is not visible ASCII cannot be worked over MCP

Crystalline accepts any alphanumeric character in a domain name, Unicode included
(`crates/core/src/config/registration.rs:67`, `validate_domain_name`). But the server reads the run headers with
`HeaderValue::to_str` (`crates/service/src/mcp.rs:1627` `header_text`, the call at `:1631`), which refuses any byte that is
not visible ASCII. A domain such as `café` cannot be named in `X-Crystalline-Run-Domain`, so no runner can bind a run's
MCP session to it. HTTP clients also refuse such header values (httpx2 encodes a header value as ASCII).

This runner skips such a domain before it takes the lease, logs `domain_unbindable` once, and never retries it in that
process (a restart tries it again). `tests/test_agent.py::test_non_ascii_domain` is a strict expected failure that pins
the gap; when the gap closes, replace it with a test of the encoded header.

**Proposed fix in Crystalline:** let the runner percent-encode the domain name in `X-Crystalline-Run-Domain` (UTF-8, then
RFC 3986 percent-encoding) and have `header_text`'s caller percent-decode it for the run-domain header. A domain name can
never hold `%`, so decoding an ASCII name changes nothing and old runners keep working. Then `bindable` in `contract.py`
and the encoding in `agent.py` change with it, and the expected failure gives way to that test.

### Three rules for the shipped reflect prompt

Learned from headless reflect runs, for the project to weigh. They would go into
`crates/core/src/automation/reflect-prompt.md`. The runner itself adds nothing to the server's prompt.

1. **Never call a write tool to find out what it accepts, and never send placeholder content to a real page.** Read the
   tool's description and the `crystalline-presentation` skill first. At v0.40.2 the prompt asks for the skill when a
   section is written (`reflect-prompt.md:7`), but says nothing about probing a write tool.
2. **Read a page with `read_reflection` right before changing it**, so the change works on its current text and
   checksum. The prompt at v0.40.2 does not say this.
3. **A refused write is a signal to read the answer and change the call, not to try variants.** At v0.40.2 the prompt
   says this only for a refused engram write (`reflect-prompt.md:18`: "do not try it again"). The rule would widen it to
   every write, a Reflection write included.
