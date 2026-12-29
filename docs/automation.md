# Run the loops on their own

Two loops keep a domain in shape. The reflect loop works a domain's [Reflection](reflection.md): feedback people left on a page, threads waiting for an answer and pages whose engrams changed. The evolve loop works the maintenance findings of [`crystalline evolve`](evolve.md). Both can run without a person starting an agent.

Crystalline never starts a program. A runner outside it does the work: `crystalline reflect run` started by you or by a scheduler, a container job or an n8n workflow. Crystalline answers five questions for that runner: is something due, which prompt does the agent start with (the prompt), may I run now (the lease), what did the run change (the share) and how did it end (the run record). It can also send a signed webhook when work becomes due, so a runner starts without polling.

Every runner asks first. When nothing is due, it ends at once and starts no agent.

## The commands

`<loop>` is `reflect` or `evolve`.

| Command | What it does |
|---|---|
| `crystalline <loop> status [--domain D]... [--no-counts]` | Shows per domain what is due, as counts, plus a run that is going, the last run and the webhook state. `--no-counts` works out nothing that is due (see [A frequent poll](#a-frequent-poll)). For reflect it also prints when the next page falls due, for example `next page due: 2026-11-25T06:00:00Z (in 22h)`. `--json` prints the answer as it came. |
| `crystalline <loop> run [--domain D]` | Works what is due with a headless Claude Code agent: takes the lease, runs the agent with the prompt the server answers (`automation_prompt`), shares its changes as a pull request, records the run and releases the lease. Without `--domain` it works every due domain in turn. |
| `crystalline <loop> watch [--domain D]... [--interval S]` | Checks the status every `--interval` seconds (default 60) and runs when something is due. Runs until it gets SIGTERM or Ctrl-C. |
| `crystalline <loop> prompt --domain D [--max-items N] [--skills-loaded [true\|false]] [--config FILE]` | Prints the shipped prompt, for a runner that starts its own agent, with the skills line this machine's `skills.serve` gives. `--json` prints what the `automation_prompt` verb answers (see [The prompt for your own agent](#the-prompt-for-your-own-agent)). |

`run` and `watch` take the same settings:

| Flag | Default | Meaning |
|---|---|---|
| `--max-items N` | 20 | The most items the agent works in one run. A `stale` item counts per page: the owner and each page it owns count as one item each. |
| `--max-turns N` | 60 | The most agent turns in one run. |
| `--model M` | Claude Code's default | The model the agent uses. |
| `--log-dir P` | `runs/` in the state directory | Where the agent's stream is written, one file per run, readable by you only. The newest 50 per loop and domain are kept. |
| `--runner LABEL` | `cli` | The label the lease and the run record show, for example `k8s` or `n8n`. |
| `--no-share` | off | Keep the run's changes local instead of sharing them. |
| `--dry-run` | off | `run` only: show the command it would start, take no lease and start no agent. |
| `--force` | off | `run` only: run even while the loop backs off after failed runs, or while it is held after two runs that wrote without finishing on the same items. |

Exit codes, so a shell `if` reads naturally:

| Command | 0 | 1 | 2 |
|---|---|---|---|
| `status` | something is due, or `--no-counts` | nothing is due | an error |
| `run` | the run is done or stopped at its item cap | nothing is due, or a run already holds the lease | the run failed, or an error |

A scheduler reads every code that is not 0 as a failed job. The Kubernetes and GitHub examples use a small wrapper, [`examples/runner/crystalline-loop.sh`](../examples/runner/crystalline-loop.sh), that turns 1 into 0 and passes SIGTERM on to the run.

### A frequent poll

To work out what is due, the status sweeps each domain: the reflect queue reads every page and its threads, the evolve sweep reads every engram. That is fine once a minute, but too much for a dashboard that polls every second. Send `"counts": false` with `automation_status` (`crystalline <loop> status --no-counts`): the answer still says per domain whether a run is going (`running`), the last run, where the loop runs (`runs_on`), the backoff (`reason`) and the webhook state, but `due`, `counts` and `left_for_person` are `null`. Without `counts`, or with `true`, the answer is the full one. A reflect answer also names when the next page falls due, with counts and without: `next_stale_at` (RFC 3339) and `next_stale_in_secs`. For a page that is due already they name when its next period starts. Both are null for evolve, for a domain whose loop runs on another instance and when no page has a freshness. A runner that polls rarely can sleep until then. `GET /api/v1/domains/{domain}/automation` carries the same two keys.

The reflect `counts` are `waiting_for_the_agent` (threads), `feedback`, `updates`, `pages_to_update` and `stale`. `stale` counts the due pages, one per page: a page whose freshness ran out and a page that a person marked not fresh: an owner's item covers its owned pages, which are not counted on their own (see [Pages that keep themselves current](reflection.md#pages-that-keep-themselves-current)); `updates` and `pages_to_update` leave them out. Once a page is due, its own source changes are counted under `stale` too, so they move from `updates` to `stale` when the page falls due. A `stale` page is due work: `run`, `watch` and the webhook start a run for it.

The status reads through the store's read connections, so a poll does not wait for a write in progress. It uses the writer only in rare cases: once after a start to load the virtual domains, for a domain the index does not hold yet, and on a shared database to claim a domain whose host lock no live instance holds. A lease taken or a run recorded is seen by the next status.

### Local or remote

Without anything set, the commands talk to the daemon on this machine, and the agent reaches Crystalline through the stdio entry `crystalline mcp`. With no daemon running they fail with "Start the daemon (crystalline serve)".

With `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` set (or `CRYSTALLINE_REMOTE_TOKEN_FILE`), they talk to that server instead, through its ctl route (`POST /api/v1/ctl`), as the token's agent of the loops or account (see [Who may run a loop](#who-may-run-a-loop)). The agent then reaches the server's MCP endpoint, which is the root of that URL, with the token as a bearer header. A runner job needs nothing but the binary, Claude Code, those two variables and the Anthropic credential (`ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN`). Remote mode never uses `crystalline connect`: the runner calls only the automation verbs, so an agent token works here, while `connect` does not take one.

The server checks the `Host` header of every request. When a runner reaches the server by a name people do not use (a cluster service name, a container name), add that name to the server's `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`.

### What `run` starts

`run` needs `claude` on `PATH`; without it, it names the [install docs](https://code.claude.com/docs/en/setup). It writes the agent's MCP config into a new folder only you can read and starts:

```sh
claude --mcp-config <config> --strict-mcp-config --setting-sources "" --tools "" \
  --allowedTools mcp__crystalline --disallowedTools <the forbidden tools> \
  --output-format stream-json --verbose --max-turns 60 -p "<the prompt>"
```

When the server does not serve the `skills` tool (`skills.serve: false`), its prompt says the skills are already loaded, and `run` makes that true: it writes the text of the skills the prompt names, as this binary ships them, into a file in the same private folder and adds `--append-system-prompt-file <file>` before `-p`, so Claude Code appends them to the agent's system prompt. The file goes away with the config.

So the agent sees only the Crystalline MCP server, no built-in tools, no settings files and no hooks. The local MCP config starts `crystalline mcp --unattended --domain <domain> --loop <loop>`, one agent per domain. Against a server the config carries the bearer and the headers `X-Crystalline-Run-Domain: <domain>` and `X-Crystalline-Run-Loop: <loop>`, which the server believes only while that agent or account holds the run's lease there. Both mark the session as one nobody is behind and bind it to the domain the run works on: it is never asked to share Reflection text from a domain fewer people may read, and it reads only the domains every reader of that domain may read, which `reflection.cite_shared` and `reflection.backup_sources` widen or narrow (see [What an unattended run may read](reflection.md#what-an-unattended-run-may-read)). You set none of this: `run` writes it into the config. Custom automation that starts its own agent marks it the same way. When something is due and `claude` is on `PATH`, `crystalline reflect run --dry-run` prints the command, with placeholders for the config, the prompt and, when the skills are handed over, the skills file. These flags were checked against Claude Code 2.1.355.

The agent gets no Crystalline credentials in its environment: every variable that starts with `CRYSTALLINE_` and holds `TOKEN`, `SECRET` or `PASSWORD` is removed. The remote bearer is in the MCP config only, and the config with its folder is removed when the run ends, also after an error or a stop. Your Anthropic credential (`ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN`) is passed on as it is.

A `stale` owner and its owned pages are recorded one by one, the owned pages first and the owner last. A run that stops at its cap part way through them leaves the owner due, and the next run skips the owned pages in `owned_reconciled`, which are done for this period.

`run` renews the lease every 60 seconds while the agent works, reads the summary block at the end of the agent's last message, shares, records the run and releases the lease. The outcome is `done` when the agent ended with a summary below its cap, `stopped_at_cap` when it reached the cap and `failed` otherwise (no summary, an agent exit code that is not 0, a stop or a lost lease).

## Who may run a loop

A run acts as someone. A local run against your own daemon is the machine owner. A remote run, such as a runner job or n8n, is whoever owns its token: an agent of the loops with a `cag_` token, or an account with a `cmt_` token. Use an agent of the loops for every new runner.

### An agent of the loops

An agent of the loops is an identity made for scheduled runs. It is not an account: it never signs in, it does not show in the list of people, and it needs no GitHub link. An instance admin makes it on the server:

```bash
crystalline agents add nightly --display "Nightly Curator" --loops reflect
```

The command prints the agent's first token once: `cag_` and 64 hex characters. Only its hash is stored, so a lost token is revoked and replaced. Run the command where the server keeps its accounts: on the server's machine as the server's user, or inside the server's container, for example `docker compose exec crystalline crystalline agents add nightly --loops reflect` or `kubectl exec <pod> -- crystalline agents add nightly --loops reflect`. On PostgreSQL run it inside the active instance, like the other commands (see [Run on PostgreSQL](deployment.md#run-on-postgresql)).

| Command | What it does |
|---|---|
| `crystalline agents add <name> [--display TEXT] [--loops L] [--expires DAYS] [--label TEXT]` | Makes the agent and prints its first token. `--loops` is `reflect`, `evolve` or `reflect,evolve` (the default). `--expires` is the token's life in days, 1 to 365 (default `90d`). `--label` names the token (default: the day it was issued). |
| `crystalline agents list` | Shows each agent with its loops and its tokens: the id, the label, until when it is live (or when it expired or was revoked) and when it was last used. Never a token. |
| `crystalline agents token <name> [--expires DAYS] [--label TEXT]` | Issues another token and prints it once. An agent holds at most two live tokens. |
| `crystalline agents revoke <name> <id>` | Stops one token at once. |
| `crystalline agents remove <name>` | Removes the agent and every token it holds. Its drafts on domains that review changes, and the draft links it gave, end too. |

`--json` prints the answer as one object, the token included where one is issued. An admin can do the same over the JSON API under `/api/v1/agents`. Names of agents and accounts share one list: a name an account holds cannot be an agent's, and the other way round. No new account or agent may have a name that starts with `agent:`.

To change a token before it expires, issue a second one with `crystalline agents token`, put it in the runner's secret, then revoke the old one with `crystalline agents revoke`. An expired or revoked token gets the same `401` as any wrong token. Two weeks before a token ends, Crystalline warns: `crystalline doctor` names each live agent token that ends within 14 days and each agent with no live token (whether `auth.mcp` is on or off), `automation_status` tells an agent `token_id`, `token_expires_at` and `token_expires_in_secs` of the token it called with (on the server's clock; an account gets none of it), and `crystalline <loop> status`, `run` and `watch` with an agent token print a warning line on stderr, `watch` at most once a day.

What an agent of the loops may do:

- It needs `auth.mcp` on. While it is off, `crystalline agents add` and `POST /api/v1/agents` are refused, every request with a `cag_` token gets `403` with a sentence that says so, and `crystalline doctor` warns about the agents the instance holds.
- It reaches every domain of the instance for its loops, private domains and domains added later included. Evolve writes the knowledge and reads the Reflection. Reflect curates the Reflection and reads the knowledge. An agent with both loops also changes engrams in its reflect run, so what a person corrects on a page reaches the engrams. A domain that is closed because its GitHub App is gone stays closed. A locked or archived domain is left out of the status and refused by name, as for the machine's own run. An agent is never an admin and never a member of a domain, and it never counts as a reader of a domain.
- It works only during a run. Outside a live lease of its loop, its MCP session reaches the handshake (`initialize`, `server/discover`, which then name no domain), the lists (`tools/list`, `resources/list` with the skills only, and the resource template and prompt lists, which name no engram and no domain) and the `skills` tool with the skill resources. Every other call is refused with a sentence. Status, prompt and lease take are ctl verbs, not MCP calls.
- On the ctl route it reaches only the eight automation verbs: `automation_status`, `automation_prompt`, `automation_lease_take`, `automation_lease_renew`, `automation_lease_release`, `automation_run_record`, `automation_share` and `automation_runs`. `tool`, `file` and every other command are refused. The JSON API takes no agent token: a request with one is answered like a request without a sign-in.
- Inside a run the server refuses, when the tool is called, the tools of the prompt's `disallowed_tools`, the `write_reflection` action `delete_asset` and every call with `overwrite: true`. Like every unattended session, it may not delete a Reflection page or a page pact, write pact text, move a page that has its own page pact or change a page's `freshness` or `follows` (see [What a headless run leaves for a person](#what-a-headless-run-leaves-for-a-person)).
- A loop's work needs a live lease of that loop on that domain, and the call must name the domain. Evolve work is `write_engram`, `edit_engram`, `move_engram`, `split_engram`, `delete_engram` and `evolve_engrams`. Reflect work is `write_reflection`, `discuss` (every action, `list` included) and `reflect`. A read goes ahead within what the run may read. So an evolve run cannot call `discuss`, and a session bound to one loop is refused the other loop's work, whatever leases the agent holds, with one exception: an agent set up for both loops may call `write_engram`, `edit_engram` and `split_engram` in its reflect run, on the domain of its reflect lease only. Such a write is noted in the reflect lease and goes out in that run's pull request. A session without the loop header does the same where the agent holds only the reflect lease; where it holds both leases, the engram write is evolve's. An agent with only the reflect loop changes no engram: the refusal says that it is not set up for the evolve loop. The server reads the agent's loops again on every call. To keep a runner's reflect runs off the engrams, give it two agents, one for each loop. When an engram write is refused, the reflect prompt says what to do: answer the feedback in a thread or settle it as kept, and name it in the summary.
- A lease take by an agent is refused when nothing is due for its loop on that domain. `force` (`crystalline <loop> run --force`) lifts the wait after failed runs and the hold after two runs that wrote without finishing, never this rule. An agent may try at most 30 lease takes in 10 minutes, refused tries included. The instance that answers keeps this count in memory, so it starts over after a restart or a takeover.
- Every MCP tool call and every ctl command of an agent is logged at INFO with the agent's name, the tool or command, the domain and whether it was refused.
- An agent token does not work with `crystalline connect`: `connect` asks the server's `status`, which an agent token is refused. A runner sets `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` instead (see [Local or remote](#local-or-remote)).

The display name (`--display`, the name by default) is what people see. Records use the unique name: see [Sharing as a pull request](#sharing-as-a-pull-request).

### An account as runner

A runner that uses an account with a `cmt_` token keeps working as before. Nothing turns such an account into an agent. The account needs the right for each loop:

- The reflect loop needs the right to curate the domain's Reflection.
- The evolve loop needs the right to write the domain.

With a GitHub App, access to a team domain follows GitHub, so such an account needs a GitHub link too. An admin runs `crystalline connect github --personal --as <account>` on the server and signs in to GitHub, in the device flow, as a bot user with write on the repository. The device flow must be switched on in the App's settings on GitHub. Write gives editor and lets the account curate the Reflection, which is enough for reflect and evolve.

To move such a runner to an agent of the loops:

1. On the server, make the agent with the loops the runner works: `crystalline agents add nightly --loops reflect`. Make sure `auth.mcp` is on.
2. Put the printed `cag_` token where the runner had the `cmt_` token: `CRYSTALLINE_REMOTE_TOKEN` (its Secret in Kubernetes, the repository secret in GitHub Actions) or the Bearer Auth credential in n8n. Nothing else in the runner changes.
3. After the next run worked, revoke the account's token with `crystalline users mcp-token <account> --revoke <id>`, or remove the account with `crystalline users remove <account>` when nothing else uses it.

### What a runner sees

`status` without `--domain` shows only the domains the token may run the loop on.

Reflect runs on one instance per domain, the domain's Reflection home (see [One home, one backup](reflection.md#one-home-one-backup)). Evolve on a team domain runs on the domain's evolve home: the instance whose `service.public_url` is the MANIFEST's `evolve_home`. The first scheduled evolve run at an instance with a `service.public_url` claims it, and its pull request carries the line (see [One evolve runner per team domain](teams.md#one-evolve-runner-per-team-domain)). Every other clone shows `runs on <home>` and is never due, and `run` refuses there. Until an instance claims the home, every clone may run evolve; the run says so, and `crystalline doctor` warns. On PostgreSQL only the active instance runs evolve (see [Run on PostgreSQL](deployment.md#run-on-postgresql)). A standby runs nothing until it takes over. After a takeover the new owner is asked for the home as before; if the home names another address than the owner has, nobody runs, so give the owner the home's `service.public_url` or [move the home](teams.md#one-evolve-runner-per-team-domain). A local domain has no evolve home: without a PostgreSQL database every instance with its own copy of it may run evolve.

A run names its loop to the server (`--loop` locally, the header `X-Crystalline-Run-Loop` with `reflect` or `evolve` over HTTP, beside `X-Crystalline-Run-Domain`). `crystalline <loop> run` sends both. The loop binds the session: a write is noted only in that loop's lease, so a reflect run and an evolve run of one agent or one account on one domain never carry each other's writes. An agent that runs one loop is bound to it without the header. An agent with both loops and no header is noted by the path it writes: a file under `reflections/` in the reflect lease, everything else in the evolve lease, or in the reflect lease when that is the only one it holds on the domain. For an agent, a header that names no loop, or a loop the agent does not run, refuses every tool call of the session, every resource read but a skill, and every prompt; the handshake and the lists still answer. Outside a run, and with such a header, the handshake names no domain. For an account the header only narrows: a valid one binds, any other value is ignored. Custom automation for an account that names no loop has its writes noted in every lease the account holds on that domain, so give its reflect runner and its evolve runner separate tokens, or each pull request would carry the other run's writes.

## Headless means nobody to ask

The shipped prompts (`crystalline <loop> prompt` prints them) tell the agent that nobody is there to answer:

- Start by loading the skills through the `skills` tool. Where the server does not serve that tool, the prompt says the skills are already loaded instead (see [The prompt for your own agent](#the-prompt-for-your-own-agent)).
- Never wait for a yes and never ask a question in the session. The reflect agent asks people in a Reflection thread with `discuss`. The evolve agent names its questions in the summary.
- Reflect writes every page for people with the `crystalline-presentation` skill, read with the `skills` tool when it is not loaded: short plain sentences, every term explained and the shape of the content shown. The PACT's `## Presentation` wins over the skill. A section built from tentative engrams shows a status chip such as `:status[Proposed]{purple}`. A chip is text, so it stays on a page whose PACT allows only plain text and tables, unless the PACT says no chips.
- Before its first engram change (`write_engram`, `edit_engram`, `split_engram`) a reflect run reads the `crystalline-capture` skill with the `skills` tool, so a person's change lands in engrams without a duplicate and with the right links. A run that changes no engram does not read it, and the skill does not ask the run to store insights of its own. The prompt leaves this rule out where the server does not serve the `skills` tool, and for an agent with only the reflect loop, which changes no engram. Such an agent is told to answer feedback in a thread or to settle it as kept.
- Stop at the item cap. What it did not reach stays due for the next run.
- End with a fixed summary block: `Done: <n>`, `Left for a person: <n>`, `Errors: <n>` and a few lines that name each item it left and why. The prompt asks the agent to name no people there, since the summary becomes the text of the pull request, and to write into engrams what is true now and not who said it. A name that an engram already holds stays, unless the fact itself changed. A model can still miss this, so read the summary before you merge.
- Reflect works the queue. It reads every page of it (`page` 1, then the next while `total` is larger than the items seen) before it stops, and reads again from `page` 1 after it worked them. Evolve pages through its findings the same way. A page whose freshness ran out comes as a `stale` item: the agent brings it in line with its pacts and records `write_reflection` action `reconciled`, the owned pages first and the owner last (see [Pages that keep themselves current](reflection.md#pages-that-keep-themselves-current)). Evolve asks `evolve_engrams` for `mechanical` findings only and never touches a `judgment` finding.
- A tool answer that says the domain was renamed in its MANIFEST is left for a person and named in the summary.

The agent may not call these tools, and `run` passes the same list to `--disallowedTools`: `delete_engram`, `move_engram`, `remove_domain`, `add_domain`, `configure`, `provision`, `share_changes`, `update_domain`, `resolve_conflict`, `withdraw_proposal` and `discard_changes`. Two more rules are parameters, not tools: no `write_reflection` action `delete_asset` and no `write_engram` with `overwrite: true`. For an account they are rules of the prompt only. For an agent of the loops the server refuses them too, when the tool is called (see [An agent of the loops](#an-agent-of-the-loops)).

A few Reflection rules the server refuses to every unattended session, whoever it runs as: every agent of the loops, and every session marked as a run, by `crystalline mcp --unattended` or by a run header (`X-Crystalline-Run-Domain` or `X-Crystalline-Run-Loop`). So they hold for every `crystalline <loop> run`, locally through `--unattended` and remotely through the headers. Such a session never deletes a Reflection page or a page pact (it retires a page instead), never writes pact text (`PACT.md` or any page pact), never moves a page that has its own page pact and never changes a page's `freshness` or `follows`. The prompt says the same. A runner that uses an account and sends no run header, such as an n8n workflow with a `cmt_` token, gets these rules from the prompt only: give it an agent of the loops, or send the header. Since 0.38.0 the prompt asks `reflect` for `stale` pages itself, so such a runner gets the pages that are due too; before 0.38.0 it got them only with a run header or as the lease holder. See [What an unattended run may not change](reflection.md#what-an-unattended-run-may-not-change).

### The prompt for your own agent

A runner that starts its own agent asks the server for the prompt at the start of every run, so it never runs on an old copy after an upgrade. The ctl verb `automation_prompt` (on the local socket and on `POST /api/v1/ctl`) takes the loop, the domain, the item cap and an optional `skills_loaded`:

```json
{"v": 1, "cmd": "automation_prompt", "loop": "reflect", "domain": "eng", "max_items": 10}
```

It answers the prompt as a run of this server starts its agent with, filled in for that domain and cap, plus what the runner needs to set the agent up the same way:

```json
{"v": 1, "ok": true, "data": {
  "prompt": "You run the reflect loop of the Crystalline domain `eng` on your own. ...",
  "disallowed_tools": ["delete_engram", "move_engram", "..."],
  "version": "0.34.0",
  "checksum": "sha256:..."
}}
```

- `max_items` is a whole number from 0 to 4294967295. Without it the cap is 20, as for `run`.
- `disallowed_tools` are the bare MCP tool names, in order. Give exactly these to the agent's harness as the tools it may not call (for Claude Code `--disallowedTools`, with the `mcp__<server>__` prefix).
- `checksum` is `sha256:` and the lowercase hex SHA-256 of the prompt's UTF-8 bytes, one NUL byte, then the tool names joined by a line feed, with nothing after the last one. In JavaScript: `prompt + "\0" + disallowed_tools.join("\n")`. A change to the prompt or to the tools changes it, and `version` is not part of it. A runner that adds its own rules on top can keep the last checksum and stop for a person when it changes. The prompt is filled in for the domain and the cap, so the checksum differs per domain and cap. 0.35.0 changed the reflect prompt (the reconcile of `stale` pages and the rules for pact text and page settings), so every reflect checksum changed with it. 0.35.1 changes it again (pages written for people with `crystalline-presentation`, and a status chip for a section built from tentative engrams). 0.37.0 changes it again (a page a person marked not fresh is reconciled without the shortcut). 0.38.0 changes it again (the run asks for `stale` pages itself). 0.41.0 changes it again (the capture skill before the first engram change, and no names of people in the summary, which changes every evolve checksum too), and an agent with only the reflect loop gets the reflect prompt without that rule and without the advice to take feedback into the engrams, so its checksum differs from that of an agent with both loops. 0.42.0 changes both prompts again (no names of people in the summary and in the engrams a run writes).
- The rights are those of `automation_status` for that loop and domain: a token that may not run the loop there is refused, and a domain it may not see is answered as an unknown one. An agent token may ask for the prompt outside a run.

The prompt starts by calling the `skills` tool. Where the server does not serve it (`skills.serve: false`, or `CRYSTALLINE_SKILLS_SERVE=false`), that sentence becomes "Your skills are already loaded" with the skills it names, and the runner hands the skills to its agent in another way (`crystalline <loop> run` appends them to the agent's system prompt, see [What `run` starts](#what-run-starts)). `skills_loaded: true` asks for that sentence on any server, and `skills_loaded: false` asks for the call to the `skills` tool. `crystalline <loop> run` takes its prompt and the forbidden tools from the server the same way, so a run against a newer server never misses a tool it forbids. Only a server older than the verb, which does not know it, makes the run fall back to the prompt and the list of its own binary; any other refusal ends the run with its error before it takes the lease. `--dry-run` asks too and shows the server's list.

`crystalline <loop> prompt --json --domain eng` prints the same `data` without asking a server, from the prompt in this binary. It reads `skills.serve` and the domain names from this machine's configuration, the config file and the environment (`CRYSTALLINE_SKILLS_SERVE` included), as a daemon started here reads them, so for the same configuration it gives the prompt and the checksum the verb gives: an alias names the domain by its local name, as the verb does. `--config` names the config file of a daemon started with `--config`. `--skills-loaded` (or `--skills-loaded true`) and `--skills-loaded false` mirror the field and win over the configuration. Two things it cannot read without the server: a configuration kept in PostgreSQL (`skills.serve` set with `configure` there), and the declared name of a virtual domain. Against such a server pass `--skills-loaded` and the local domain name, or ask the verb.

### What a headless run leaves for a person

- Every item that needs a yes: a judgment finding, a delete, a move, a page a person wrote.
- Every item that needs a person's answer: the agent asks in a Reflection thread and leaves the thread open for that person.
- A change of pact text, of a page's `freshness` or of its `follows`, and the move of a page that has its own page pact. Feedback or a thread that asks for one is answered in its thread and left to a curator. So is an item on a pact file whose fix would change its text, such as a missing file or an embedded engram attachment.
- A file only a person can add.
- A pending rename question.

A `done` run records each item that was due when it started and is still due when it ends, at its version at that moment. `status` leaves such an item out of what is due and counts it as "left for a person" instead, until the item changes: a new message in the thread, a new edit of the feedback, a new source change, new evidence for the finding. So an item no run can settle does not start a run every 5 minutes all day. A run that stopped at its cap, failed or expired adds nothing for a person, so what it did not reach stays due. But every run carries on what the run before it left, as long as it did not change. So the newest run always says what is left, and an item left long ago does not come back when its run is no longer among the 50 runs kept. A failed run copies the list as it is, because it may be recorded on a stop signal with little time left.

An agent that ends without a summary block is a failed run, unless its session ended without an error, it read its queue (`reflect` for the reflect loop, `evolve_engrams` for evolve) and it called no tool that writes. Such an agent looked and found nothing to do, so the run is `done` and what was due is left for a person. An agent that never read its queue did not look: its MCP server may not have connected, or it only answered in prose. That run fails.

A run also keeps the items that were due when it started. Some failures happen again on every try. The agent wrote and ended without a summary block while its session ended without an error, or the agent wrote and then reached its turn limit (`--max-turns`). `run` records such a run with `failure_kind: deterministic`, and its summary starts with `The agent wrote and ended without a summary block.` or `The agent wrote and reached its turn limit.` Every other failed run is recorded with `failure_kind: transient`. When the last two runs both failed the deterministic way and started with the same items, and every item due now is one of them at the same version, the loop is held: it is not due, status says `the last two runs wrote without finishing on the same items; nothing changed since` in `reason`, the counts still show what waits, and the webhook does not send. The backoff comes first, so one failure still gets its retry. A new item or a change to an item ends the hold. Other failures never count toward it and keep only the backoff: a session that ended with an error, an exit code that is not 0 (unless the agent wrote and reached its turn limit), a kill by a signal (even at the turn limit), a stop signal and a lost lease. The hold reads only the recorded `failure_kind`, never the summary text. Custom automation that records a run (`automation_run_record`) may send `failure_kind` (`deterministic` or `transient`) with a failed run; a failed run without it is transient. An older failed run, recorded without a kind, got one from its summary when the index was upgraded. `crystalline <loop> run --force` starts a run anyway. An agent of the loops takes no lease while the loop is held, unless it passes `force`. With `"counts": false` the status does not work this out.

## Sharing as a pull request

On a team domain with a GitHub origin, `run` itself (not the agent) shares the run's changes as a pull request, whatever the domain's `sharing` says. So a headless change is always reviewed. The title names the loop, the domain and the date, for example `Evolve run on eng, 2026-10-22`. The description is the run summary. The run record keeps the pull request's address. A second run while the first pull request is still open adds to it.

- Only the runner's own MCP writes are shared: the paths the lease's agent or account wrote through the MCP tools while it held the lease, in that loop. A write through the JSON API, Fluid, the files or a sync is never part of it, also when it is made under the same account.
- Reflection pages are never part of it. The home backs them up to the `crystalline/reflections` branch as always.
- A file a person had unshared work on when the run started is held back, even when the run changed it too. The answer lists it in `held_back`, and the pull request says how many files were held back, so a person shares them. For a run with an account or an agent, two kinds of files its own runs wrote are not a person's work, so the run may change and share them: an engram that is still exactly as the same runner's run of the other loop wrote it, while that run is still going, and a file that is still exactly as an open pull request of an earlier run carries it. When a person changed the file before the run started, the other run's lease went stale, or the pull request was closed, the file is held back. On a domain that reviews changes, an agent's own drafts are never held back, because nobody else writes them.
- A person's edit can still end up in a run's pull request. A person who edits an engram while a run works on it may see that edit there, when the run changes the engram again after them. The same goes for `split_engram` on an engram with a person's unshared lines: the new engram is the run's own, and the lines moved into it are shared with it. The pull request shows these lines, so check them before you merge.
- The changes of a run that was stopped are not shared, by this run or by a later one. They stay local for a person. There are two exceptions. On a domain that reviews changes, a stopped run of an agent leaves its changes in the agent's own draft, and a later run shares such a file when it changes it again. And when a stopped evolve run wrote the `evolve_home` line into the MANIFEST, the next evolve run's pull request carries that line, unless a person also has an unshared change in the MANIFEST.
- A domain with no origin, or an instance with GitHub off, shares nothing (`no_origin`). `--no-share` keeps everything local too.

A local `run` against your own daemon acts as the machine owner, not as an account, so it cannot tell its own writes from yours. With a GitHub App and `github.share_identity` unset, its proposal goes through the App, so the App's bot opens it. With `personal` set it needs `crystalline connect github --personal`. It shares the files that are new or changed since the lease was taken instead, still holding back what you had unshared at the start. Do not edit the domain on that machine while such a run works it, or give the runner an agent of the loops and run it in remote mode.

A run by an agent of the loops (a `cag_` token, not an account) shares the way the machine's own run does, so it needs no GitHub link. With a GitHub App, and `github.share_identity` unset or `instance`, the share goes through the App. The commit names the agent as its author, for example `Nightly Curator (agent:nightly)`, at the App bot's own noreply address (`<bot id>+<slug>[bot]@users.noreply.github.com`, or `users.noreply.<host>` on GitHub Enterprise Server), and the bot is the committer. Without an App the share goes out on the instance credential: the commit names the agent as its author at the noreply address of that credential's own GitHub account (`<id>+<login>@users.noreply.github.com`), and that account is the committer. When the account cannot be read, GitHub records it as author and committer as before. Either way the pull request description ends with `Run by Nightly Curator (agent:nightly).` An agent has no GitHub identity of its own, so where an admin set `github.share_identity: personal` by name, its share is refused with a sentence and the changes stay on the server; the lease take says so too, in `share_refused`. On a domain that reviews changes, the agent writes into a draft under its own name, never into the machine owner's, and its pull request carries that draft.

Everywhere a record names an agent it uses `agent:<name>`: the actor in `generated.by` (`<client>-for-agent:<name>`), the lease, and the run record, which the JSON API shows as `agent` with the agent's display name beside it. In a comment and in the details of an engram Fluid shows the agent's display name, with the recorded name in the tooltip. No account or agent can be made under a name that starts with `agent:`, so these records never read as a person's.

## The lease and the run record

Each domain has one lease per loop. A reflect lease and an evolve lease never block each other; two runs of the same loop on one domain never overlap. A runner renews its lease every 60 seconds. A lease that was not renewed for 5 minutes is stale: its runner is taken for crashed, the loop is due again and the next run takes the lease over and records the old run as `expired`.

The lease token is a bearer secret. Whoever holds it can renew, share and record for that lease. Keep it out of logs.

A run record keeps when the run started and ended, the runner label, the account or the agent, the outcome (`done`, `stopped_at_cap`, `failed`, `nothing_due` or `expired`), for a failed run its `failure_kind`, the items done, the items left for a person, the judgment findings waiting (evolve), a summary of at most 2 KiB, the pull request and what the run used. The last 50 runs per domain and loop are kept in the index, so a full reindex that rebuilds the index loses them.

A runner can say what the run used, so that `status` and the [metrics](deployment.md#what-do-the-loops-do-and-what-do-they-cost) can show tokens and cost. It adds the list `usage` to the `report` it sends with `automation_run_record`, with one entry per model. `token` is the lease token that `automation_lease_take` gave back. This is the whole body of the request to `POST /api/v1/ctl`:

```json
{
  "v": 1,
  "cmd": "automation_run_record",
  "loop": "reflect",
  "domain": "eng",
  "token": "the-lease-token",
  "report": {
    "started_at": "2026-10-22T06:00:00Z",
    "outcome": "done",
    "done": 4,
    "summary": "Answered four threads.",
    "usage": [
      {
        "model": "claude-sonnet-5-6",
        "input": 300,
        "output": 1200,
        "cache_read": 60000,
        "cache_write": 8000,
        "cost_microusd": 12346,
        "billing": "api"
      }
    ]
  }
}
```

| Field | Meaning |
|---|---|
| `model` | The model id. Needed in every entry. |
| `input` | Input tokens, without the cached ones. |
| `output` | Output tokens. |
| `cache_read` | Tokens read from the cache. |
| `cache_write` | Tokens written to the cache. |
| `cost_microusd` | The cost in millionths of a US dollar. 12346 is 0.012346 dollars. |
| `billing` | `api` when every call is paid. `plan` when the run used a subscription, so the cost is only the list price. |

- The numbers are whole numbers from 0. Leave a field out when you do not know it. Do not send 0 for it.
- `usage` is optional. A server before 0.42.0 ignores it, and a runner that does not send it keeps working.
- A wrong value never loses the run record. The server leaves out only that field and writes one warning to its log with the names of the fields. An entry without a `model` is left out as a whole. Only the first 20 entries are kept.
- A model id may have letters, digits, `.`, `_`, `:` and `-`, at most 128 characters. Every other id is stored as `other`. This includes an AWS address (`arn:aws:...`) and an id with a run of exactly 12 digits, because both can hold an account number.
- An `expired` run has no usage, because its runner never reported.
- `automation_status` and `automation_runs` show the list for a run that has one. The JSON API shows it as `usage` in `last_run`, only to someone who may run the loop. For everyone else it is `null`. For a run without usage it is `[]`.

`crystalline <loop> run` and `watch` fill `usage` by themselves. Claude Code names the tokens and an estimated cost per model at the end of a session, and the runner puts them into the record:

- The cost is Claude Code's estimate from list prices. It is not a bill. On a subscription nobody pays it.
- When Claude Code does not name a number, it is left out. A run that was stopped before Claude Code named any has no usage.
- When several entries of one model are added up and one of them does not name a number, that number is left out for the model.
- The runner looks at which login variables are set to decide `billing`. It never prints or logs them. An empty variable counts as not set.

| Login variables | `billing` |
|---|---|
| `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` or a cloud provider such as `CLAUDE_CODE_USE_BEDROCK` | `api`, also when `CLAUDE_CODE_OAUTH_TOKEN` is set, because Claude Code then does not use the subscription |
| only `CLAUDE_CODE_OAUTH_TOKEN` | `plan` |
| none | left out. The run record keeps the cost, but the metrics leave it out, because nobody said how it is paid. They still count the tokens |

The last row is a machine where a person signed in with `/login`. The runner cannot tell there if the login is a subscription. Set `CLAUDE_CODE_OAUTH_TOKEN` (from `claude setup-token`) when the runs should count as `plan`.

After a failed run the loop backs off on that domain: status says `backing off after N failed runs` and is not due, and the webhook waits too, until 5 minutes after the last failure, doubled for each further failed run in a row and at most 6 hours. A run that did not fail ends the wait; an `expired` run neither counts nor ends it. `crystalline <loop> run --force` starts a run anyway, also while the loop is held after two runs that wrote without finishing.

When Claude Code says why a session failed, the recorded summary ends with `Claude Code said:` and that message, on one line and cut to 300 bytes. At a plan limit Claude Code ends with an error such as `You've hit your session limit · resets 3:45pm`. The run is recorded as failed with that sentence, and the loop waits 5 minutes up to 6 hours as after any failed run. The runner hides three things in the message: a word with an API key that starts with `sk-`, a word with an AWS resource name (`arn:`) and a word with 12 or more digits in a row. Everything else in the message is stored as Claude Code wrote it, and everyone who may run the loop can read it. `crystalline <loop> run` also prints it on stderr. The text of the pull request does not carry the message.

A stop signal (SIGTERM or Ctrl-C) stops the agent, records the run as failed and releases the lease. All of it ends within about 25 seconds, so a Kubernetes pod with the default grace period of 30 seconds records its run. A run that cannot record leaves a lease that goes stale by itself within 5 minutes.

If the local daemon dies during a run, the agent's `crystalline mcp` bridge may start a new daemon. That daemon has the agent's filtered environment, so it has no `CRYSTALLINE_GITHUB_TOKEN` and no admin password until it is restarted.

## On your machine: `watch`

`crystalline reflect watch` is a long-running process for a login item or a user service. It needs the daemon. As a systemd user unit, `~/.config/systemd/user/crystalline-reflect.service`:

```ini
[Unit]
Description=Work the Reflection queue of eng when something is due

[Service]
Environment=PATH=/usr/local/bin:/usr/bin:/bin:%h/.local/bin
ExecStart=/usr/local/bin/crystalline reflect watch --domain eng --max-items 10
Restart=on-failure

[Install]
WantedBy=default.target
```

`claude` must be on the `PATH` of the run; Claude Code's own installer puts it in `~/.local/bin`. Turn the unit on with `systemctl --user enable --now crystalline-reflect`. Or start a single run from cron, which ends at once when nothing is due. Cron's `PATH` is short, so name the folders:

```bash
PATH=/usr/local/bin:/usr/bin:/bin:/home/you/.local/bin
30 6 * * * crystalline evolve run --domain eng >> /home/you/crystalline-evolve.log 2>&1
```

A local run acts as the machine owner (see [Sharing as a pull request](#sharing-as-a-pull-request)), so use it on a machine only you use. On a team server, use remote mode with an agent of the loops, as [A scheduled run](reflection.md#a-scheduled-run) shows for systemd. Its run shares as the machine's own run does, so it needs no GitHub link. A runner that still uses an account needs that account's own link with a GitHub App (see [An account as runner](#an-account-as-runner)).

## At home: Claude Code on your subscription

[`examples/docker-claude/`](../examples/docker-claude/) runs both loops in Docker with Claude Code, on your own Claude subscription. Each loop has a container of its own, and a small proxy stands beside them. The runners' network has no way out. The proxy opens encrypted tunnels to two host names and refuses every other request:

```
                              +---->  api.anthropic.com
 runner  ---->  proxy  -------+
                              +---->  https address of Crystalline
 [ network without internet ]   [ normal network ]
```

The token of a subscription is yours and for your own use (see [Legal and compliance](https://code.claude.com/docs/en/legal-and-compliance) of Claude Code). A team server uses Amazon Bedrock (see [Reverie](#on-bedrock-reverie)) or an API key.

You need Docker 28 or newer and a Crystalline server that answers with https on port 443 and has `auth.mcp` on. Another port does not work, because the proxy opens port 443 only.

1. Get the folder. It is part of the repository, so clone it at the tag of a release: `git clone --depth 1 --branch v0.42.1 https://github.com/jordiboehme/crystalline.git`. Keep `examples/runner/` beside `examples/docker-claude/`, because the runner image is built from it.
2. On the server, make an agent of the loops: `crystalline agents add home-runner --loops reflect,evolve`. It prints its `cag_` token once.
3. On a machine with a browser, run `claude setup-token`. It prints a token for your subscription.
4. In `examples/docker-claude/`, make a folder for the two tokens with `mkdir -m 700 secrets`. Save them as `secrets/crystalline-token` and `secrets/claude-token` and run `chmod 644` on both files. The user in the containers must be able to read the files, and the folder keeps the other users of the machine out.
5. Copy `.env.example` to `.env` and set `CRYSTALLINE_HOST` to the host name of your server. When Crystalline lives under a path, set `CRYSTALLINE_PATH` too, with a slash at its start.
6. Start it with `docker compose up -d --build`.

`docker compose logs reflect` then shows the version of Claude Code and `Crystalline answers.`

**The tokens.** Both tokens end. After you wrote a new one into its file, run `docker compose restart reflect evolve`, so that both runners read it. Name only the runners you use, because `restart` also starts one that you stopped.

- The `cag_` token of Crystalline is valid for 90 days, or for the days you give with `--expires`, up to 365. Make a new one on the server with `crystalline agents token home-runner` and write it into `secrets/crystalline-token`. Then take the old one back with `crystalline agents revoke home-runner <id>`; `crystalline agents list` shows the id.
- From 14 days before the end of the `cag_` token, the log of each runner has a warning at each start and then once a day. When the log says that the server `refused the token from CRYSTALLINE_REMOTE_TOKEN`, the token is wrong, expired or revoked: make a new one as above and restart the runners. `crystalline connect` does not help, because it does not work with an agent token.
- The token from `claude setup-token` is valid for one year. Make a new one the same way and write it into `secrets/claude-token`.

Anthropic documents no command to take a token of `claude setup-token` back (checked on 2026-12-28, see [Generate a long-lived token](https://code.claude.com/docs/en/authentication#generate-a-long-lived-token)). So keep the file as safe as a password.

**Your plan.** The runs count against the limits of your plan, together with your own use of Claude. Both loops can run at the same time. To spare the plan, stop one with `docker compose stop evolve`. A later `docker compose up -d` starts it again, so name only the runner you use there: `docker compose up -d reflect`. When the limit is reached, the run ends as failed, and the server waits longer after each failure before it offers the work again (see [The lease and the run record](#the-lease-and-the-run-record)). The last run in Fluid shows the tokens and what they would have cost at API prices.

**When it runs.** `watch` starts a run when something is due, not at a time of day. If you want a time of day for evolve, stop its container and let a scheduler such as cron start one run:

```bash
docker compose run --rm evolve sh -c \
  'CLAUDE_CODE_OAUTH_TOKEN="$(cat /run/secrets/claude-token)" crystalline-loop evolve --runner docker'
```

**An API key.** The example passes no API key. If you add `ANTHROPIC_API_KEY` to the runners, Claude Code uses the key instead of your subscription, and every call costs money. The runner prints a warning then.

**A certificate from your own CA.** Mount the root certificate into both runners and name it in `SSL_CERT_FILE` (for Crystalline) and `NODE_EXTRA_CA_CERTS` (for Claude Code). `compose.yaml` has both lines as comments.

**Other sites at home.** The proxy checks only the host name of a tunnel. Through the tunnel to Crystalline a runner also reaches other sites that answer on the same address and port 443, for example behind the same reverse proxy. Read [A runner at home](security.md#a-runner-at-home) before you start it.

**What was refused.** `docker compose logs proxy | grep TCP_DENIED` shows each connection the proxy refused, with the host and the port. An allowed one has `TCP_TUNNEL`.

**Updates.** To update the runners to a new release, get its files in your clone with `git fetch --depth 1 origin tag v<version>` and `git checkout v<version>`. Then run `docker compose down` and `docker compose up -d --build` in `examples/docker-claude/`, or `docker compose up -d --build reflect` when you use only that one. Your `.env` and `secrets/` stay. If you changed `compose.yaml`, run `git stash` before the checkout and `git stash pop` after it. Raise the version of Claude Code only when a newer Crystalline names a newer one in [`examples/runner/Dockerfile`](../examples/runner/Dockerfile). A later Claude Code may handle the subscription token in another way.

For a Docker Swarm use `stack.yaml` in the same folder. Its first lines have the steps. What the containers can reach, and what the proxy does not stop, is in [A runner at home](security.md#a-runner-at-home).

## At home: n8n

[`examples/n8n/`](../examples/n8n/) has four workflows to import into n8n:

- `reflect-loop.json` and `evolve-loop.json`: a Schedule trigger at a fixed time (reflect every day at 06:00, evolve every Sunday at 03:00), an optional Webhook trigger with the signature check, the status check, the lease, an AI Agent with the MCP Client Tool, the share and the run record.
- `renew-lease.json`: a small workflow the two loop workflows start, without waiting for it, right after they take the lease. It renews the lease every 60 seconds while the agent works.
- `capture.json`: send text to a webhook, and an agent writes it as an engram with `write_engram`. It is no loop run, so it uses the `cmt_` token of an account that may write the domain. An agent token would be refused, since an agent of the loops works only during a run.

Each workflow has a note with its setup steps. In short:

1. On the server, make one agent of the loops per loop workflow, each with that one loop: `crystalline agents add n8n-reflect --loops reflect` and `crystalline agents add n8n-evolve --loops evolve`. Create a Bearer Auth credential with the agent's `cag_` token and pick it on every HTTP Request node and on the MCP Client Tool. The MCP Client Tool's endpoint is the server root URL with a trailing slash, over HTTP Streamable. As shipped it sends no run headers (it uses a Bearer Auth credential), so the agent must run one loop only: then its session is bound to that loop without them.
2. Create an Anthropic credential and pick a model.
3. Edit the Settings node: the server address, the domain and the item cap.
4. There is nothing to paste: the node Fetch the prompt asks the server for the prompt with `automation_prompt` at the start of every run, so after an upgrade the agent gets the new prompt at once. When the server refuses it (a token that may not run the loop, an unknown domain, a server older than 0.34.0), the node Prompt refused stops the workflow with the server's error, and no lease is taken. The node Same forbidden tools? then compares the server's `disallowed_tools` with the list the node Crystalline MCP excludes. When a later release forbids one more tool, the node Forbidden tools changed stops the workflow before a lease is taken and names the list to set on Crystalline MCP and in Same forbidden tools?.
5. Import `renew-lease.json`, pick the credential on its HTTP Request node and pick that workflow on the node Keep the lease fresh.

The MCP Client Tool leaves out the eleven tools a headless run may not call. n8n cannot set that list from the answer, so the workflow keeps it as a fixed list, and the node Same forbidden tools? compares it with the `disallowed_tools` that Fetch the prompt answers on every run. When they differ, update both lists: the excluded tools of the MCP Client Tool and the list in Same forbidden tools?. The HTTP Request nodes send the ctl verbs the CLI sends: `automation_prompt`, `automation_status`, `automation_lease_take`, `automation_lease_renew`, `automation_share` and `automation_run_record`, each a `POST /api/v1/ctl` with a body such as `{"v": 1, "cmd": "automation_status", "loop": "reflect", "domains": ["eng"]}`. The answer is `{"v": 1, "ok": true, "data": ...}`, or `ok: false` with an `error` such as `already running`. The workflows report no tokens and no cost. To add them, put `usage` into the report of the node that records the run, as [The lease and the run record](#the-lease-and-the-run-record) shows.

An instance has one webhook URL (`automation.webhook.url`) for both loops and every domain whose trigger is on. So only one of the two loop workflows takes the webhook, and the other runs on its schedule. Its signature check drops an event for the other loop, and a webhook for another domain only starts a status check of the domain in Settings.

An n8n node cannot renew the lease while the AI Agent node works, so the renewing runs in `renew-lease.json` beside it. It stops when a renew is refused: the run was recorded (which releases the lease) or another run took it over. It also stops after 2 hours. A failed call is tried 3 times, 5 seconds apart. If that fails too, the renewing stops and the lease is stale 5 minutes after the last renew. The next schedule or a webhook may then start a second run that takes the lease over. Two agents then work the same queue, the first run's share and record are refused (`ok: false`), and the writes the first run made are in no pull request. Keep the item cap and the agent's iterations small. For long runs use `crystalline <loop> run` in a container.

## At work: a runner job

[`examples/runner/`](../examples/runner/) has the runner image that every example uses: Claude Code 2.1.355 on a Node base image, plus the `crystalline` binary copied from the published image. The published image is distroless, so nothing can be installed on top of it. The runner image is an example, not a published image. Build it with `docker build -t crystalline-runner examples/runner`. It has two scripts:

- `crystalline-loop <reflect|evolve>` runs the loop once and turns the exit code 1 into 0. The Kubernetes CronJobs and the GitHub example use it.
- `crystalline-runner <reflect|evolve>` checks the login and the way to Crystalline first and then starts `crystalline <loop> watch`. It takes the token from `claude setup-token` out of the file that `CLAUDE_CODE_OAUTH_TOKEN_FILE` names, or `CLAUDE_CODE_OAUTH_TOKEN`. An Anthropic API key or a cloud provider works too. Without a login, or without a token for the server in `CRYSTALLINE_REMOTE_URL`, it stops with exit code 2. It warns when an API key or a cloud provider (such as `CLAUDE_CODE_USE_BEDROCK`) is set beside the subscription token, because Claude Code then uses that login and every call costs money.

[`examples/kubernetes/`](../examples/kubernetes/) has three manifests. They run in remote mode against the team server.

- `reflect-cronjob.yaml`: `crystalline reflect run --runner k8s` every 5 minutes, with `concurrencyPolicy: Forbid` and a grace period of 30 seconds. `CRYSTALLINE_REMOTE_TOKEN`, the `cag_` token of an agent of the loops, and the Anthropic credential come from a Secret by reference. Nothing due means the pod ends within seconds.
- `evolve-cronjob.yaml`: the same shape, weekly, with its own agent.
- `watch-deployment.yaml`: one replica of `crystalline reflect watch`, for answers within a minute instead of within 5 minutes.

[`examples/github/crystalline-loops.yml`](../examples/github/crystalline-loops.yml) runs the same image on a GitHub Actions schedule, for a team without a cluster. GitHub may start a scheduled job some minutes late.

The evolve loop can also run on an instance of its own instead of in remote mode. The pod starts its own daemon and joins the team domain from its GitHub origin with `CRYSTALLINE_DOMAIN_<NAME>`, `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` and `CRYSTALLINE_GITHUB_TOKEN` (see [Configure through environment variables](deployment.md#configure-through-environment-variables)), runs `crystalline evolve run`, shares as a pull request and ends. Give every such pod the same `CRYSTALLINE_SERVICE_PUBLIC_URL`, so its first run claims the domain's evolve home and every later pod is that home too. Crystalline never calls that address for the home, it only compares it. A pod without one runs only while the domain has no `evolve_home`. The reflect loop cannot run that way, since the Reflection lives on its home.

## On Bedrock: Reverie

[`reverie/`](../reverie/README.md) is a second runner for a cluster. It does what `crystalline <loop> run` does in remote mode, with the same lease, share, outcome and run record, but its agent is a small Python service that calls Claude on Amazon Bedrock instead of starting Claude Code. A domain can tell the two apart only by the runner label (`reverie`).

Take it when your Claude runs on Bedrock, or when you want one pod for everything:

- One pod runs both loops, each on its own schedule: as soon as something is due, or a cron expression.
- It works several domains at once, two by default. It never runs one loop twice on the same domain.
- The agent gets the Crystalline tools only, without the ones a headless run may not call. It has no shell, no files and no web.
- The Helm chart lets the pod reach the Crystalline server, Bedrock, DNS and what the AWS credentials need, and nothing else.

It needs Crystalline 0.40.2 or newer, `auth.mcp` on and an agent of the loops with a `cag_` token (see [An agent of the loops](#an-agent-of-the-loops)). Its [README](../reverie/README.md) has the settings, the Bedrock permissions and the chart.

**Try it on a test domain first.** It ran an evolve run against a real Crystalline server with a stand-in for the model. It has not been tested against Bedrock itself or on a cluster yet. Every release since 0.40.3 publishes the image `ghcr.io/jordiboehme/crystalline-reverie` for amd64 and arm64.

Both runners may work the same server side by side. The lease keeps them off each other's domains.

## Triggers

A trigger is off by default. Two MANIFEST keys turn it on per domain: `reflect_trigger` and `evolve_trigger`, each `off` or `webhook`. A domain manager, its owner or an instance admin changes them, in the MANIFEST or in the domain policies card in Fluid.

Where the webhook goes is the instance's choice, never the MANIFEST's, since a MANIFEST travels with a shared domain. There is one URL for both loops and every domain; the body says which loop and which domain:

| Setting | Variable | Meaning |
|---|---|---|
| `automation.webhook.url` | `CRYSTALLINE_AUTOMATION_WEBHOOK_URL` | Where the webhook is posted, an `http://` or `https://` url. |
| `automation.webhook.secret` | `CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET` (or `_FILE`) | The secret the body is signed with. Shown only as `(set)`. |
| `automation.evolve_threshold` | `CRYSTALLINE_AUTOMATION_EVOLVE_THRESHOLD` | How many mechanical findings make the evolve webhook go out (default 20, minimum 1). |

The three settings are for the operator only: `crystalline config set` or the environment, never an agent through `configure`. A URL without a secret never sends, and status says so: nothing unsigned leaves the instance.

Only the instance that may run the loop sends: the Reflection home for reflect, for evolve the evolve home of a team domain, the active instance on a PostgreSQL database, and any instance with its own copy of the domain otherwise. Nothing is sent while the lease is held.

When it sends:

- Reflect, people waiting (a thread for the agent, feedback): within 60 seconds of the first event, so what arrives in that window is one webhook. It sends again on new events once the 5-minute cap below has passed.
- Reflect, page updates only: after 30 minutes without a further source change on that domain, so a busy day or a bulk import sends one webhook, not hundreds. The quiet clock is per domain.
- Reflect, a page whose freshness ran out or that a person marked not fresh (`stale`): when it falls due, without the 30-minute quiet rule. The trigger looks again at the time the status names for the next page, so a page falls due with no event at all. While it stays due, a later look sends it again, at most once per 5 minutes like everything else.
- Evolve: when the mechanical count reaches `automation.evolve_threshold`, once per crossing. A weekly schedule in the runner stays the normal case.
- When a lease is released and work is still due: within a minute (for evolve the threshold still applies). This is how a thread that arrived during a run gets its own run.

The trigger works out what is due as the machine owner, not as the runner: it does not know which agent or account takes the webhook. So when the runner may read less of the domain than the machine owner, a webhook can go out for work the run does not see. The run then finds nothing to do, the work still counts as due, and another webhook follows, at most once per 5 minutes. Give the runner an agent of the loops, or an account, that may read the whole domain, so the trigger and the run see the same work.

At most one webhook per domain and loop per 5 minutes, and that cap wins over everything above. A failed attempt is tried again after 10, 30 and 90 seconds, unless a run took the lease in the meantime. A delivery that failed every attempt is sent again while the work is due, after 5, 10, 20, 40 and then every 60 minutes. A delivery that gets through starts the list over.

The delivery state ("last sent", "last error") shows in `status` and under the trigger rows of the policies card. It is kept in memory on each instance, so a restart clears it.

### The webhook

```http
POST <automation.webhook.url>
Content-Type: application/json
X-Crystalline-Event: reflect
X-Crystalline-Timestamp: 1792648800
X-Crystalline-Signature: sha256=<hex>

{"counts":{"feedback":1,"pages_to_update":0,"stale":0,"updates":0,"waiting_for_the_agent":2},"domain":"eng","event":"reflect","instance":"crystalline.example.com","sent_at":"2026-10-22T06:00:00Z"}
```

The body carries counts only, never content or paths. `event` is `reflect` or `evolve`; evolve counts are `mechanical` and `judgment`. The signature is the lowercase hex HMAC-SHA256, under the secret, of the timestamp, a dot and the raw body. The timestamp is unix seconds and is part of what is signed, so a receiver that refuses an old one refuses a replay.

Check it on the raw bytes, not on a body parsed and written out again. In a shell, to check a webhook by hand:

```sh
now=$(date +%s)
age=$(( now > timestamp ? now - timestamp : timestamp - now ))
expected="sha256=$(printf '%s.%s' "$timestamp" "$body" | openssl dgst -sha256 -hmac "$secret" | sed 's/^.* //')"
if [ "$age" -le 300 ] && [ "$expected" = "$signature" ]; then echo "signed by the instance"; fi
```

A receiver in code compares in constant time, as the n8n Code node below does.

In an n8n Code node after a Webhook node with the option Raw Body on (the n8n templates do this):

```js
const crypto = require('crypto');
const headers = $input.first().json.headers || {};
const timestamp = String(headers['x-crystalline-timestamp'] || '');
const signature = String(headers['x-crystalline-signature'] || '');
// A missing or old timestamp fails: NaN is not <= 300.
const age = Math.abs(Date.now() / 1000 - Number(timestamp));
if (!timestamp || !(age <= 300)) {
  throw new Error('The webhook has no timestamp or is older than 5 minutes.');
}
const body = await this.helpers.getBinaryDataBuffer(0, 'data');
const expected = 'sha256=' + crypto.createHmac('sha256', $env.CRYSTALLINE_WEBHOOK_SECRET)
  .update(timestamp + '.')
  .update(body)
  .digest('hex');
const given = Buffer.from(signature);
const wanted = Buffer.from(expected);
if (given.length !== wanted.length || !crypto.timingSafeEqual(given, wanted)) {
  throw new Error('The webhook signature does not match.');
}
```

n8n allows `require('crypto')` only with `NODE_FUNCTION_ALLOW_BUILTIN=crypto`, and `$env` only with `N8N_BLOCK_ENV_ACCESS_IN_NODE=false`.

## In Fluid

The Reflection home shows "Last reflected" with the time, the runner and the outcome. It also shows how many items wait for a person. The Maintenance screen shows "Last maintained" per domain and the judgment findings waiting. Nothing is shown when a loop never ran. When a reflect run started after a page fell due and ended without it, an admin sees a banner, and the Maintenance screen lists such pages under "Reflection pages a reflect run missed"; `crystalline doctor` warns about them too (see [Overdue and missed pages](reflection.md#overdue-and-missed-pages)).

Both screens say what the last run used, when the run reported it:

- `The run used 120,000 tokens, about $0.42.` for a run paid per call, and for a run that did not say how it is paid
- `The run used 120,000 tokens on a Claude plan (about $0.42 at API prices).` for a run on a Claude plan. Every model of the run must be on a plan for this form
- `The run used 120,000 tokens.` or `The run used 120,000 tokens on a Claude plan.` when no cost is known

The tokens are all input, output and cache tokens of all models added up. When a model did not name one kind of tokens, that kind is not in the sum. The cost is an estimate. It is shown only when every model of the run has one, and below one cent it reads "less than $0.01".

What you see depends on your rights. A reader sees the last run without its summary, its pull request and what it used. Someone who may run the loop also sees the summary, the pull request, what the run used and the counts. A Reflection contributor without the right to the knowledge sees no "Last reflected" line. The webhook state shows only for a domain manager or an admin.
