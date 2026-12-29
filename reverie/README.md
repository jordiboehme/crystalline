# crystalline-reverie

A runner for Crystalline's two maintenance loops, **reflect** and **evolve**, with Claude on AWS Bedrock. It is one
small Python service. It runs as one Kubernetes pod that reaches only the Crystalline server and Bedrock.

- The **reflect loop** answers the people who use a domain's Reflection: feedback on a page, a thread that waits for an
  answer, a page whose engrams changed or whose freshness ran out.
- The **evolve loop** works the mechanical findings of `evolve_engrams` on the engrams themselves and shares the result
  as a pull request.

Crystalline never starts a program itself. A runner outside it asks which domains are due, takes the domain's lease for
that loop, starts an agent with the prompt the server gives, shares the result, records the run and releases the lease.
This service is such a runner.

**The name.** A reverie is a daydream, a mind at rest that works through what it has seen (said "REV-uh-ree"). At rest is
also when a memory is sorted, linked and strengthened, and weak ones let go. Reverie does that for a domain while nobody is
at the keyboard: evolve tidies the engrams, and reflect brings what people read in line with them.

The design, with every decision and its reason, is [`docs/design.md`](docs/design.md). Where this README and the code
differ, the code is right and this README has a bug.

## Contents

- [How it relates to `crystalline <loop> run`](#how-it-relates-to-crystalline-loop-run)
- [What the Crystalline server needs](#what-the-crystalline-server-needs)
- [Schedules](#schedules)
- [Settings](#settings)
- [Bedrock](#bedrock)
- [The Helm chart](#the-helm-chart)
- [Operations](#operations)
- [Known limits](#known-limits)
- [What was checked live and what was not](#what-was-checked-live-and-what-was-not)
- [Development](#development)

## How it relates to `crystalline <loop> run`

Crystalline ships its own runner, `crystalline <loop> run` and `crystalline <loop> watch`. It starts Claude Code, one
process per run, and works the due domains one after another.

This service behaves the same way towards the server. Its rules for leases, renewing, sharing, outcomes, failure kinds,
retries and the run record are ported from Crystalline's `crates/cli/src/automation/run.rs` at **v0.40.2**, and each
ported rule names the `run.rs` function it comes from. A domain cannot tell which runner worked it, except by the runner
label on the lease and the record.

It differs in four ways:

| | `crystalline <loop> run` / `watch` | crystalline-reverie |
|---|---|---|
| Agent | Claude Code, one process per run | Pydantic AI in one Python process, no shell, no files, no web |
| Model | Claude as Claude Code is set up | Claude on AWS Bedrock |
| Domains | one after another | several at once, up to `REVERIE_MAX_PARALLEL` runs, never two runs of one loop on one domain |
| Loops | one loop per command | both loops in one process, each on its own schedule |

The agent sees only the Crystalline MCP tools, minus the tools the server forbids for that loop. It gets no other tool.

The agent starts with the server's prompt. A reflect run also gets the server's routing block: the domains the run may
read and what each one is for. The block comes after the prompt. An evolve run works on the findings of one domain, so it
does not get the block.

The contract (the request and answer shapes, the headers, the read-only tool list) was read from Crystalline v0.40.2's
source. At start the runner reads the server's version from one prompt and refuses a server older than v0.40.2. It can
read the version only when an enabled loop lists a domain it may work; otherwise it logs `version_not_checked` and starts
anyway, and the first run's prompt checks the version then, before that run takes its lease: an older server stops the
process with exit code 2 and no lease is taken. An evolve run has worked against a real Crystalline
server, with a stand-in for the model (see [What was checked live](#what-was-checked-live-and-what-was-not)).

## What the Crystalline server needs

1. **Crystalline v0.40.2 or newer.**
2. **`auth.mcp` on.** Agents of the loops exist only then.
3. **An agent of the loops** with each loop this runner works. Run this where the server keeps its accounts (on its
   machine, or inside its container or pod):

   ```sh
   crystalline agents add reverie --loops reflect,evolve
   ```

   It prints the agent's token once: `cag_` and 64 hex characters. One token can carry both loops, or you make one agent
   per loop (`--loops reflect`, `--loops evolve`) and give each loop its own token (see [Settings](#settings)).
   From Crystalline 0.41.0 on, an agent with both loops may also change engrams in its reflect runs, so what a person
   corrects on a page reaches the engrams. The change goes out as a pull request at the end of the run. With one agent
   per loop, reflect runs change no engram.
   The token expires after 90 days unless `--expires DAYS` (1 to 365) says otherwise. Issue a new one with
   `crystalline agents token` before then, put it in the runner's Secret and restart the pod.
4. **The `skills` tool served** on the MCP endpoint. The runner checks this at start and refuses to run without it. It
   waits up to 60 seconds for the MCP handshake, at start and in every run.
5. **The host name in `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`.** The server checks the `Host` header of every request. When
   the runner reaches the server by a name people do not use, such as a cluster service name
   (`crystalline.knowledge.svc`), add that name to the server's `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`.

Where a loop may run is the server's decision. Reflect runs only on a domain's Reflection home (the instance that serves
the domain's Reflection pages). Evolve on a team domain runs only on its evolve home (the one instance a team domain's
evolve runs on); elsewhere the status says `runs on <home>`, the domain is never due here, and the runner
logs `domain_runs_elsewhere` once.

The runner talks to two routes, both derived from `CRYSTALLINE_REMOTE_URL`:

- the control route, `POST <url>/api/v1/ctl`, with `Authorization: Bearer <token>`;
- the MCP endpoint, `<url>/` over Streamable HTTP. A run's session sends three headers: `Authorization`,
  `X-Crystalline-Run-Domain` and `X-Crystalline-Run-Loop`. It opens only after the lease is taken.

## Schedules

Each loop has a schedule of its own:

| Value | Meaning |
|---|---|
| `@due` | Ask the loop's status every `REVERIE_POLL_INTERVAL_SECONDS` (default 30) and run what is due as soon as it is due. For reflect, also wake early when the status says a page falls due before the next check. |
| a five-field cron expression | `minute hour day-of-month month day-of-week`. Ask the status once at each tick and run whatever is due then. A tick with nothing due starts nothing. A tick missed while the process was down is not made up. |
| empty (`""`) | The loop is off. |

Defaults: reflect is `@due` when `REVERIE_REFLECT_SCHEDULE` is unset; evolve is off when
`REVERIE_EVOLVE_SCHEDULE` is unset. Setting the reflect schedule to `""` turns reflect off. At least one loop must be
on, or the process does not start.

Only `@due` and five cron fields are accepted. Shortcuts such as `@daily` or `@hourly` are refused at start, as are a bad
cron expression and one with six fields (seconds first); the message names the variable.

Cron times are in `REVERIE_SCHEDULE_TZ`, an IANA time zone name such as `Europe/Berlin` (default `UTC`). Across a
daylight-saving change there are two cases:

- When the minute and the hour are both fixed (neither field starts with `*`, as in `30 2 * * *`), a time that does not
  exist moves to the first moment after it, and a time that happens twice ticks once, at its first occurrence.
- When the minute or the hour field starts with `*` (as in `*/30 * * * *` or `30 * * * *`), ticks follow real time: none
  in the skipped hour, and one at each occurrence in the repeated hour.

When all `REVERIE_MAX_PARALLEL` slots are busy, a beat waits for a free slot rather than dropping a due domain, so a
loop that ticks once a day still starts what was due at its tick. Each cron loop logs its next tick at start
(`next_tick`).

### Examples

Reflect as soon as something is due, evolve once a day at 03:00 Berlin time:

```sh
REVERIE_REFLECT_SCHEDULE="@due"
REVERIE_EVOLVE_SCHEDULE="0 3 * * *"
REVERIE_SCHEDULE_TZ="Europe/Berlin"
```

Reflect at set times (07:00, 12:00 and 17:00 UTC, Monday to Friday), evolve weekly on Sunday at 03:00 UTC:

```sh
REVERIE_REFLECT_SCHEDULE="0 7,12,17 * * 1-5"
REVERIE_EVOLVE_SCHEDULE="0 3 * * 0"
```

Evolve only, every day at 02:30 UTC:

```sh
REVERIE_REFLECT_SCHEDULE=""
REVERIE_EVOLVE_SCHEDULE="30 2 * * *"
```

## Settings

Every setting is an environment variable, read once at start. The process takes no command-line arguments except
`-h`/`--help`, which prints a short usage text. A missing or bad value stops the process with exit code 2 and one log line
`config_error` that names the variable.

A value that is empty or only spaces counts as unset, except for the two schedules, where `""` means off.

### Per-loop settings

Settings marked **per loop** below have three forms. For the reflect loop the runner reads, in order:

1. `REVERIE_REFLECT_<NAME>`, the loop's own value;
2. `REVERIE_<NAME>`, the shared value;
3. the default.

The evolve loop does the same with `REVERIE_EVOLVE_<NAME>`. Example: `REVERIE_MODEL_ID` for both loops, and
`REVERIE_REFLECT_MODEL_ID` to give reflect a different model.

### Tokens

Each token can be given as a value or as a file. The value wins when both are set. A file's content is read once at
start, with surrounding white space removed; an empty or unreadable file stops the process.

| Variable | Default | Meaning |
|---|---|---|
| `CRYSTALLINE_REMOTE_TOKEN` or `CRYSTALLINE_REMOTE_TOKEN_FILE` | required unless every enabled loop has its own | The `cag_` token of an agent of the loops, shared by both loops. The file is read only when a loop has no token of its own. |
| `REVERIE_REFLECT_TOKEN` or `REVERIE_REFLECT_TOKEN_FILE` | the shared token | A token for the reflect loop only. |
| `REVERIE_EVOLVE_TOKEN` or `REVERIE_EVOLVE_TOKEN_FILE` | the shared token | A token for the evolve loop only. |

`CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN(_FILE)` are the names Crystalline's own runner reads, so one
Kubernetes Secret serves both.

A token shorter than 8 characters is refused. Every token is cut out of every log line, and a very short one would cut
ordinary words.

### All settings

| Variable | Default | Meaning |
|---|---|---|
| `CRYSTALLINE_REMOTE_URL` | required | The Crystalline server's base URL, `http://` or `https://`. |
| `AWS_REGION` | required | Bedrock's region. |
| `REVERIE_MODEL_ID` (per loop) | required | The Bedrock model or inference profile id, for example `eu.anthropic.claude-sonnet-5-5`. Required for every enabled loop. |
| `REVERIE_REFLECT_SCHEDULE` | `@due` | When the reflect loop runs (see [Schedules](#schedules)). `""` is off. |
| `REVERIE_EVOLVE_SCHEDULE` | off | When the evolve loop runs. |
| `REVERIE_SCHEDULE_TZ` | `UTC` | The IANA time zone of the cron times. |
| `REVERIE_POLL_INTERVAL_SECONDS` | `30` | Seconds between status checks of a `@due` loop. A whole number, 1 or more. |
| `REVERIE_MAX_PARALLEL` | `2` | Runs at once in the whole process, both loops together. 1 or more. |
| `REVERIE_DOMAINS` (per loop) | every domain | A comma-separated list of the domains the loop may work. Unset means every domain the token may run the loop on. An empty per-loop value counts as unset, so it falls back to the shared one. |
| `REVERIE_MAX_ITEMS` (per loop) | `20` | The most queue items one run works; passed to the server's prompt. 1 to 4294967295 (the server reads a 32-bit number). |
| `REVERIE_MAX_TURNS` (per loop) | `60` | The most model requests in one run. Reaching it fails the run. 1 or more. |
| `REVERIE_MAX_COST_USD` (per loop) | none | A cost cap per run, in US dollars, above zero. See [The cost cap](#the-cost-cap). |
| `REVERIE_PRICE_INPUT_PER_MTOK` (per loop) | none | US dollars per million input tokens, for a model the bundled price data does not know. |
| `REVERIE_PRICE_OUTPUT_PER_MTOK` (per loop) | none | The same for output tokens. |
| `REVERIE_SHARE` (per loop) | `true` | `false` keeps a run's changes unshared, like `crystalline <loop> run --no-share`. |
| `REVERIE_LABEL` | `reverie` | The runner label on the lease and on the run record. 1 to 128 bytes after trimming, the server's limit. |
| `REVERIE_TRANSCRIPT` | `false` | `true` logs each model response as a `transcript` line, for debugging. Tokens are still cut out. |
| `REVERIE_HEARTBEAT_PATH` | `/tmp/reverie-heartbeat` | The file the liveness timer touches. The chart sets it. |
| `AWS_BEARER_TOKEN_BEDROCK` | none | A Bedrock API key. When set, Bedrock is called with it instead of the AWS credential chain. It has no `_FILE` form. |

Booleans are exactly `true` or `false`; any other spelling is refused. Cost values are finite numbers, not negative.

## Bedrock

The agent calls Claude through Bedrock's Converse API, with prompt caching on (cache points after the tool definitions,
the instructions and the messages). The runner sets no `max_tokens`, so for a Claude model whose maximum output Pydantic
AI knows, Pydantic AI asks for that maximum and streams each request (`ConverseStream`), so that the read timeout limits
only the wait between chunks, not the whole answer. For a model it does not know, it calls `Converse` without streaming.

**Time limits.** Opening a connection may take 15 seconds, and the runner waits up to 300 seconds for the next piece of a
streamed answer, or for the whole answer of a model that is not streamed. A request that was sent and gets no answer in
that time fails the run and is not sent again. Throttling, a server error and a connection that does not open are tried
again a few times within one request. After 60 seconds without the whole answer the runner logs `model_slow` once.

### Credentials

Pick one:

| Way | How | What the pod needs on the network |
|---|---|---|
| **IRSA** (IAM roles for service accounts) | Annotate the service account with `eks.amazonaws.com/role-arn: arn:aws:iam::<account>:role/<role>`. | STS (AWS's security token service), to trade the service account token for role credentials. |
| **EKS Pod Identity** | Associate the role with the pod's service account in EKS. No annotation. | The Pod Identity agent at `169.254.170.23`, port 80. |
| **Bedrock API key** | Set `AWS_BEARER_TOKEN_BEDROCK`. | Bedrock only. |

The first two use the default AWS credential chain, which tries IRSA before Pod Identity. When
`AWS_BEARER_TOKEN_BEDROCK` is set in the environment, Bedrock is called with that key and the pod's AWS role is not used
for Bedrock at all. The client library reads that variable from the environment by itself, so set it only when you mean
to use a key.

### IAM permissions

The role needs both actions: `InvokeModel` for `Converse`, and `InvokeModelWithResponseStream` for `ConverseStream`,
which a Claude model gets (see above):

- `bedrock:InvokeModel`
- `bedrock:InvokeModelWithResponseStream`

Grant them on the model or inference profile you name in `REVERIE_MODEL_ID`. A cross-region inference profile (an id
such as `eu.anthropic.claude-sonnet-5-5`) routes to foundation models in several regions, so grant them on those too. The
foundation model's id is the profile's id without its geographic prefix (`anthropic.claude-sonnet-5-5` for
`eu.anthropic.claude-sonnet-5-5`). These ARN forms are AWS's documented ones; they have not been checked against a real
account here.

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": [
        "bedrock:InvokeModel",
        "bedrock:InvokeModelWithResponseStream"
      ],
      "Resource": [
        "arn:aws:bedrock:<region>:<account>:inference-profile/<profile id>",
        "arn:aws:bedrock:*::foundation-model/<model id>"
      ]
    }
  ]
}
```

The model must be enabled for the account in Bedrock.

With a Bedrock API key, the IAM identity behind the key needs the same two actions. AWS's documentation on Bedrock API keys
names any further permission the key itself needs.

### The check at start

At each start the runner logs `bedrock_ready`: the region, the models and the kind of credentials it found (`api_key`,
`irsa`, `pod_identity`, `other` or `none`), never a value. Then it sends one very small request to each distinct model,
beside the loops:

- A model that answers is one `bedrock_check_passed` line with the time it took.
- A model that does not is one `bedrock_check_failed` line with AWS's error code, the HTTP status, AWS's request id, the
  reason and a hint. The process goes on, because an outage passes. When Bedrock calls an id invalid that ends like
  `-v1:0`, the hint says to try it without that ending, because newer models have none.

The check uses the same operation as a run, so it needs the same IAM permission and the same network route. It ends after
30 seconds and never holds up the loops or a stop. It costs some tokens per start and model.

### The model and its price

`REVERIE_MODEL_ID` (or per loop) names the model or inference profile. There is no default.

The runner uses a price for the cost in the log and for the cost cap. Only the cap needs one. The runner first looks the
model up in the price data bundled with Pydantic AI (never fetched from the network). For a model that data does not
know, give `REVERIE_PRICE_INPUT_PER_MTOK` and `REVERIE_PRICE_OUTPUT_PER_MTOK`. Configured prices are used only then: for
a model the bundled data knows, they are ignored. With those configured prices, a cache read costs 10 % of the input
price and a cache write 125 %. The newest Claude models take only 5 % for a cache read, so for them the cost in the log
is higher than the real one, and a cost cap is reached earlier. A model the bundled data knows uses its own cache prices.

### The cost cap

`REVERIE_MAX_COST_USD` (or per loop) caps the cost of one run. The runner adds up the cost of each model response
and stops the agent as soon as the total reaches the cap. The run is recorded `failed` (transient), and its changes are
shared like those of any run whose agent ended by itself.

A cap with no known price for the model stops the process at start (exit 2, `config_error`). Without a cap no price is
needed, and the log then says that the cost is unknown.

`REVERIE_MAX_TURNS` caps the number of model requests in one run, with or without a cost cap.

## The Helm chart

The chart is in [`chart/`](chart). It makes:

- a Deployment with one replica, `strategy: Recreate`, `terminationGracePeriodSeconds: 30`, user 65532, a read-only root
  file system, all capabilities dropped and `automountServiceAccountToken: false` (the process never calls the
  Kubernetes API);
- a ServiceAccount (`serviceAccount.create`, default on) with free annotations, for IRSA or Pod Identity;
- a NetworkPolicy that denies all ingress and allows egress only to the peers below;
- with `network.cilium.enabled`, a CiliumNetworkPolicy that allows Bedrock and STS by host name.

It creates no Secret. The settings of [Settings](#settings) go under `env` as strings. A key set to `""` is passed as
`""` (for `REVERIE_REFLECT_SCHEDULE` that turns reflect off); remove a key, or set it to `null`, to get the
process's default.

The image is `ghcr.io/jordiboehme/crystalline-reverie`, tagged with the Crystalline version whose release
published it (since 0.40.3). For a build of your own, set `image.repository` and `image.tag`. The image is distroless and built for linux/amd64 and linux/arm64 (see [The image](#the-image)).

### Required values

| Value | Why |
|---|---|
| `env.CRYSTALLINE_REMOTE_URL` | The server. |
| `env.AWS_REGION` | Bedrock's region; the Cilium option builds its host names from it. |
| `env.REVERIE_MODEL_ID`, or `env.REVERIE_<LOOP>_MODEL_ID` for each enabled loop | The model. |
| `secrets.remoteToken`, unless every enabled loop has its own (`secrets.reflectToken`, `secrets.evolveToken`) | The agent token. |
| `network.crystalline`: `podSelector` (with `namespaceSelector` for another namespace) or `cidrs`, and `port` | The route to the server. |
| one Bedrock route: `network.bedrock.endpointCidrs` or `network.cilium.enabled` | The route to Bedrock. |
| one credential route: `secrets.bedrockApiKey`, `network.podIdentity`, or for IRSA `network.sts.endpointCidrs` or `network.cilium.enabled` | What the AWS credentials need. |

No egress peer has a default, so an install never quietly opens or quietly blocks a path.

### Secrets, by reference

Each entry under `secrets` names an existing Secret and a key in it:

```yaml
secrets:
  remoteToken:
    name: reverie-tokens
    key: agent
```

- The agent tokens (`remoteToken`, `reflectToken`, `evolveToken`) are mounted as files under
  `/var/run/secrets/reverie/` and passed through the `_TOKEN_FILE` settings. They never appear in the environment.
- The Bedrock key (`bedrockApiKey`) is passed as `AWS_BEARER_TOKEN_BEDROCK` through a `secretKeyRef`, because the AWS
  client reads it from the environment.

### Network routes

A Kubernetes NetworkPolicy cannot match host names, so every route outside the cluster is given as address ranges. For
AWS services that means a VPC interface endpoint: a private address of the service inside your VPC, whose subnet ranges
the policy allows.

| Route | Values | What the policy allows |
|---|---|---|
| DNS | `network.dns.namespace`, `network.dns.podSelector` (default `kube-system`, `k8s-app: kube-dns`); `network.dns.cidrs` (default none) | Port 53, UDP and TCP, to the cluster DNS pods. Always on. A cluster with NodeLocal DNSCache resolves through a node address (often `169.254.20.10`): add it to `cidrs` (on Cilium it gets the same DNS proxy rule), or the pod gets no DNS and exits 2 saying the server could not be reached. |
| Crystalline | `network.crystalline.podSelector` (and `namespaceSelector`) or `network.crystalline.cidrs`, and `network.crystalline.port` | That port, TCP. |
| Bedrock by VPC endpoint | `network.bedrock.endpointCidrs`: the subnet ranges of the `bedrock-runtime` VPC interface endpoint | Port 443 to those ranges. |
| STS by VPC endpoint (IRSA) | `network.sts.endpointCidrs`: the subnet ranges of the STS VPC interface endpoint | Port 443 to those ranges. |
| Pod Identity agent | `network.podIdentity: true` | `169.254.170.23/32`, port 80. |
| Bedrock and STS by host name (Cilium) | `network.cilium.enabled: true` | `bedrock-runtime.<region>.amazonaws.com` and `sts.<region>.amazonaws.com` on 443, through Cilium's DNS proxy. |

About the Crystalline port: a NetworkPolicy sees the port after a Service has translated it. With `podSelector`, give the
Crystalline container's own port, which may differ from the Service port in `CRYSTALLINE_REMOTE_URL`. With `cidrs`, give
the port actually dialled. A wrong port blocks the path, and the pod exits 2 saying the server could not be reached.

**Cilium does not cover Pod Identity.** The Cilium option opens Bedrock and STS by host name, which covers IRSA. The Pod
Identity agent is a link-local address, not a host name: with Pod Identity set `network.podIdentity: true` as well.

An IRSA annotation always needs an STS route (`network.sts.endpointCidrs` or `network.cilium.enabled`), even when you mean
to use Pod Identity, because the AWS client tries IRSA first. A Bedrock API key needs no credential route.

**Resources.** The defaults request 100m CPU, 256Mi memory and 64Mi ephemeral storage, and limit them to 1 CPU, 512Mi
and 128Mi. They are starting points until the live check measures a real run. Memory grows with
`REVERIE_MAX_PARALLEL` (each run holds its message history and an MCP session), so raise the memory limit with it.
Keep a CPU limit of 500m or more: a lower one can throttle the agent's JSON and TLS work. The chart refuses to render
without a memory and a CPU limit.

Two example value files, used by CI, are in [`chart/ci/`](chart/ci): `cidr-values.yaml` (VPC endpoints and IRSA) and
`cilium-values.yaml` (Cilium, Pod Identity, a Bedrock API key and one token per loop).

### When the chart does not render

The chart checks the values and lists every problem at once. Each message and its fix:

| Message | Fix |
|---|---|
| `env.CRYSTALLINE_REMOTE_URL is required`, `env.AWS_REGION is required` | Set it under `env`. |
| `env.REVERIE_MODEL_ID (or REVERIE_<LOOP>_MODEL_ID) is required: the <loop> loop is on` | Set a model for that loop, or turn the loop off. |
| `env.<name> must not be set: give credentials by reference in secrets.*` | A token or an AWS credential (`CRYSTALLINE_REMOTE_TOKEN(_FILE)`, `REVERIE_<LOOP>_TOKEN(_FILE)`, `AWS_BEARER_TOKEN_BEDROCK`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`) was put in `env`. Move it to a Secret and name it under `secrets`. |
| `env.REVERIE_HEARTBEAT_PATH is set by the chart` | Remove it: the liveness probe reads the path the chart sets. |
| `secrets.<key> needs both name and key` | Give both, or neither. |
| `secrets.remoteToken (name and key) is required unless every enabled loop has its own token` | Name the shared token's Secret, or give each enabled loop its own. |
| `network.crystalline needs the Crystalline server as podSelector ... or as cidrs` | Set one of them. |
| `network.crystalline.namespaceSelector needs network.crystalline.podSelector` | A namespace selector only narrows a pod selector. Add `podSelector`, or use `cidrs` alone. |
| `network.crystalline.port is required` | Set the port (see the note on Service ports above). |
| `network.dns needs namespace and podSelector` | Name the cluster DNS pods. |
| `network.bedrock.endpointCidrs ... is required, or network.cilium.enabled` | Give the Bedrock VPC endpoint's ranges, or turn on the Cilium option. |
| `serviceAccount.annotations names eks.amazonaws.com/role-arn (IRSA), which needs STS` | Set `network.sts.endpointCidrs` or `network.cilium.enabled`, or give `secrets.bedrockApiKey`. |
| `a credential route for Bedrock is required` | Give `secrets.bedrockApiKey`, set `network.podIdentity`, or for IRSA set `network.sts.endpointCidrs` or `network.cilium.enabled`. |
| `resources.limits.memory is required`, `resources.limits.cpu is required` | Set both limits (see Resources above). |
| `serviceAccount.name is required when serviceAccount.create is false` | Name the existing service account. |

`helm lint` reports a template's failure only as information, so run `helm template` to see these messages.

### Installing

```sh
helm install reverie ./chart -n knowledge -f my-values.yaml
```

## Operations

### Exit codes

| Code | When |
|---|---|
| 0 | A clean stop after SIGTERM or SIGINT (also a stop during the start checks), or `--help`. |
| 1 | A loop ended by itself, or an unexpected error ended the process (`crashed`). Both are bugs. The process exits so the pod restarts, rather than living on with a heartbeat and no beat. |
| 2 | A bad setting or an unknown command-line argument; a cost cap with no price; a start check that refused the server (an older version, no `skills` tool, a server that cannot be reached, a refused status or prompt); or the version and `skills` re-check refused after a run saw the server's version change. |

Every refusal is one log line, never a stack trace and never a token. Under Kubernetes, a refusal shows as a pod that
restarts and backs off; its last log line says why.

### Liveness

The process touches its heartbeat file every 10 seconds, on a timer of its own (a cron loop may beat once a day). The
chart's liveness probe is an exec probe that fails when the file is older than 60 seconds. The process opens no port.

### Stopping

On SIGTERM the runner starts no new run, stops every agent, records each run as `failed` (transient) and releases its
lease, all within 25 seconds. A request to AWS that still waits for its answer does not hold the process. The chart's
grace period is 30 seconds. A lease the runner could not release goes stale on the server within 5 minutes, as with
Crystalline's own runner. The runner keeps no state on disk.

### Server version changes

When a run's prompt names a server version other than the one checked (or the first version, when none could be checked
at start), the runner checks the server again: the version and the `skills` tool. The run that saw the version waits for
that check and takes its lease only when it passed; every other run is held meanwhile, with no lease taken. A refusal
holds the run that saw it too, and stops the process with exit code 2 once the runs already holding a lease have ended.

### Logs

Every event is one JSON line on stdout:

```json
{"timestamp": "2026-12-18T03:04:12.123456Z", "level": "INFO", "message": "recorded the evolve run on team: done", "target": "reverie", "event": "run_recorded", "loop": "evolve", "domain": "team", "outcome": "done", "done": 3}
```

The line has the same shape as Crystalline's own JSON log:

- `timestamp` is the time in UTC.
- `level` is `INFO`, `WARN` or `ERROR`. ERROR means something stops or breaks. WARN means it is tried again or is odd.
- `message` is a short sentence with the reason in it, for a log viewer that shows nothing else.
- `target` is `reverie`, or the name of the Python library that wrote the line.
- `event` is the event's name. The other fields depend on the event. A field with the name of one of these five gets a
  trailing `_`. So does a field named `status`, `severity`, `host`, `service` or `source`, because log viewers such as
  Datadog can give these names a meaning of their own.

Fields that say why something failed:

| Field | Meaning |
|---|---|
| `cause` | `dns`, `refused`, `unreachable`, `tls`, `timeout`, `proxy`, `closed`, `http` (an HTTP status), `aws` (an error of AWS), `credentials`, `setting` (a wrong region or endpoint) or `other`. |
| `cause_type` | The names of the Python exceptions, the outer one first. |
| `http_status` | The HTTP status. |
| `request_id` | The id of the request to Crystalline. The runner sends it as `x-request-id` and Crystalline writes the same id on its own lines, so one search finds both sides. A proxy may replace it. |
| `aws_code`, `aws_operation`, `aws_request_id` | AWS's error code, the operation that failed and AWS's id of the request, which AWS support asks for. |
| `hint` | What to check. |
| `elapsed` | How long the step took. |

The record a run sends to the server holds what it used: the model, the tokens and, when it is known, the cost. When
one answer had no token counts, the tokens are left out too. A run without an answer from the model sends none. A
server before 0.42.0 ignores it.

Every run that took a lease writes one line with its duration and its cost: `run_outcome`, or `run_not_started` when the
agent could not start. The sentence says both, for example "the evolve run on team ended: done, 3 items, after 4m 12s,
about $0.42". A run that broke with an unexpected error has the line too, with `ended` `crashed`, and `run_error`
follows it. So does a run that was still going when the stop budget ran out (`stop_slow`), with `ended` `stopped` and
"the run was cancelled before it was over". The fields are numbers, so a log viewer can add them up:

| Field | Meaning |
|---|---|
| `duration_s` | The seconds from the lease to the end of the agent, without the share and the record. For a crashed or stopped run it goes to that moment, and for `run_not_started` to the failed start. `elapsed` is the same time as text. |
| `cost_usd` | The cost in US dollars, or null when it is unknown. |
| `cost_error` | Why the cost is unknown, else null: `no price known for the model`, `no token counts in the answer`, or `pricing failed` with the names of the Python exceptions. |
| `requests` | How many answers the model gave. |
| `input_tokens` | All input tokens, with the cache reads and the cache writes. Bedrock counts these apart, and the runner adds them up. |
| `cache_read_tokens`, `cache_write_tokens` | The part of `input_tokens` that was read from the cache or written to it. |
| `output_tokens` | The output tokens. |
| `routing_chars` | The size of the routing block that a reflect run got, in characters. 0 means the server sent none. A small number, a few hundred, can mean the server sent only its short pointer. It is null for an evolve run, and when the MCP session did not open. The block itself is never logged. |

The cost is an estimate from known prices. It is not the AWS bill:

- The prices are the ones of [The model and its price](#the-model-and-its-price). When no price is known, or an answer
  came without its token counts, the cost is unknown. The run goes on.
- A request that a stop or a lost lease cut off is not in the numbers. AWS may still bill it.
- The check of the model at start is not in it either.

Tokens, API keys, `Authorization` headers, signed URLs, AWS credentials and the login in a URL are replaced by `[secret]`.
A tool call is logged with its name, whether it succeeded and, when it failed, a code for the reason: `refused` (the
server answered with an error), `arguments`, `session`, `timeout` or `other`. Its arguments, its result and the text of
its error are never logged, because they can quote the domain. An error of AWS can name the account and the role.

The events:

| Event | Level | Meaning |
|---|---|---|
| `config_error` | ERROR | A setting is missing or bad; the process exits 2. |
| `bedrock_ready` | INFO, WARN | Bedrock's region, the models and the kind of credentials. WARN when the file that holds them is missing. |
| `bedrock_check_passed` | INFO | A model answered the check at start, with the time it took. |
| `bedrock_check_failed` | ERROR | A model did not answer the check at start, with the reason and a hint. The process goes on. |
| `start_checks_passed` | INFO | The checks of the Crystalline server at start passed. The model has a check of its own, see the two rows above. |
| `start_refused` | ERROR | A check at start, or a re-check after a version change, refused the server; the process exits 2. |
| `server_version` | INFO | The server's version, after a check passed (at start, or when the first run read it after `version_not_checked`). |
| `server_version_changed` | INFO | A run's prompt named a server version other than the one checked; a re-check starts, and that run waits for it. |
| `version_not_checked` | WARN | No enabled loop listed a domain this runner may work, so the version could not be read at start. |
| `next_tick` | INFO | A cron loop's next tick, logged at start and after each tick. |
| `beat` | INFO | What a check of the status found: nothing is due, or the domains that are due (`due`, a list). A `@due` loop writes it when the result differs from the last one, after a failed beat, and else once an hour, so the log shows that the loop lives. A cron loop writes it at every tick. |
| `status_slow` | WARN | The status has not answered for 30 s (`seconds`). The runner waits on, up to 240 s in a beat and up to 300 s at start. At most once per status call. |
| `status_answered` | INFO | A status that was logged as slow has answered, with the time it took. |
| `beat_failed` | WARN, ERROR when it stays | A beat could not read the status, or the status did not answer within 240 s; the next beat tries again. |
| `domain_runs_elsewhere` | INFO | The status says the loop runs on another instance for this domain (logged when it changes). |
| `domain_waiting` | INFO | The status gives a reason the domain is not due, such as a backoff or a hold (logged when it changes). |
| `domain_notes` | WARN | The status carries notes for the domain, such as a connected server that did not answer, so nothing is due from it (logged when they change). |
| `domain_unbindable` | WARN | The domain's name is not ASCII and the server is older than 0.40.3, so it is skipped (see [Known limits](#known-limits)). Once per domain and loop. |
| `run_held` | INFO | A run was not started, with no lease taken, because the server's version is being re-checked (a later beat tries again) or a re-check refused the server (the run that saw the new version included). |
| `run_not_started` | WARN, ERROR | The prompt or the lease was refused, or a run that had its lease could not start; the reason is given. A run that had its lease also has its duration and its cost, which is 0. |
| `run_error` | ERROR | A run ended with an unexpected error; the beat goes on. |
| `lease_busy` | INFO | Another run holds the lease, or the loop runs elsewhere; the run ends quietly with no record. |
| `lease_taken` | INFO | The lease was taken, with the renew interval. |
| `lease_note` | INFO | What the lease take said about the domain's evolve home. |
| `run_start` | INFO | The agent starts. |
| `tool_call` | INFO, WARN when it failed | The agent called a tool: its name, whether it succeeded, the time and, when it failed, a `reason`. |
| `model_slow` | WARN | A model request has no complete answer after 60 s (`seconds`). The runner waits on. Once per request. |
| `transcript` | INFO | One model response's text and tool names. Only with `REVERIE_TRANSCRIPT=true`. |
| `ctl_renew_failed` | WARN | One lease renew failed; it is tried again. |
| `lease_renew_broken` | ERROR | The renewer itself broke (a bug); the agent stops and a new renewer keeps the lease for the record. |
| `lease_lost` | WARN | A renew was refused: another run holds the lease. The agent stops. |
| `agent_stop_slow` | WARN | The agent did not stop within its grace; the run goes on to its record. |
| `run_outcome` | INFO, WARN, ERROR when it failed | How the agent ended, the outcome, the count done, the failure kind, the duration, the cost, the tokens, the size of the routing block and, when it failed, the reason. |
| `share` | INFO | The share's answer: its outcome and, when there is one, the pull request's URL. |
| `share_failed` | ERROR | The share failed; the run record says the changes stay unshared. |
| `share_stopped` | WARN | A stop came before the share answered. |
| `ctl_record_retry` | WARN | A run record failed and is tried again. |
| `run_recorded` | INFO | The run was recorded; that releases the lease. |
| `run_not_recorded` | ERROR | The record failed after every try. |
| `lease_released` | INFO | The lease was released after a failed record, or after a run that raised or was cancelled. |
| `lease_release_failed` | WARN | That release failed too; the lease goes stale within 5 minutes. |
| `heartbeat_failed` | ERROR | The heartbeat file could not be touched (logged once until it works again). |
| `heartbeat_restored` | INFO | The heartbeat file can be touched again. |
| `loop_died` | ERROR | A loop ended by itself; the process exits 1. |
| `signal` | INFO | SIGTERM or SIGINT arrived. |
| `stopping` | INFO | The stop begins with runs going; the number of runs. |
| `stop_slow` | WARN | Runs were still going when the stop budget ran out. |
| `stopped` | INFO | The process stops. |
| `crashed` | ERROR | An unexpected error ended the process (a bug); it exits 1. |
| `library_log` | WARN, ERROR | A Python library logged something or gave a warning. Only WARN and above, because the lines below can hold credentials. |

### Transcript

`REVERIE_TRANSCRIPT=true` adds one `transcript` line per model response, with the agent's text and the names of the
tools it called. Use it for debugging only: the text can be long, and it can quote the domain's content. Tokens are still
replaced by `[secret]`.

### When something does not work

Look for lines with the level ERROR first, then WARN. The `message` says the reason, and `hint` what to check.

| What you see | The line | What to do |
|---|---|---|
| The pod restarts again and again. | `config_error` | Correct the setting it names. |
| The pod restarts again and again. | `start_refused` with `cause` `dns`, `refused`, `unreachable` or `tls` | Check `CRYSTALLINE_REMOTE_URL`, the network policy and the certificate. |
| The pod restarts again and again. | `start_refused` with `cause` `timeout` | The server is too slow or does not answer. See [Known limits](#known-limits) and search the server's log for the `request_id`. |
| The pod restarts again and again. | `start_refused` with `http_status` 401 | The token is wrong or has expired. |
| The pod restarts again and again. | `start_refused` with `http_status` 403 or 421 | Check `auth.mcp`, the agent's loops and `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` on the server. |
| The pod restarts again and again. | `start_refused` with `http_status` 502, 503 or 504 | A proxy in front of the server could not reach it. Check the server and the ingress. |
| The pod runs and every run fails. | `bedrock_check_failed`, or `run_outcome` with `cause` `aws` | Read `aws_code` and `hint`: the model id, the region, the IAM policy or the quota. |
| The pod runs and every run fails. | `bedrock_check_failed` or `run_outcome` with `cause` `credentials` | Check the service account's role, or set `AWS_BEARER_TOKEN_BEDROCK`. `bedrock_ready` says which kind was found. When the line names a character that is not allowed, look for a line break in the key or token. |
| The pod runs and every run fails. | `bedrock_check_failed` or `run_outcome`, and `error` or `detail` says the model identifier is invalid | Check the id and the region. When the id ends like `-v1:0`, try it without that ending: newer models have none. |
| The pod runs and every run fails. | `run_outcome` with `aws_operation` `AssumeRoleWithWebIdentity` | AWS does not let the service account use the role. Check the role's trust policy. |
| A run takes very long. | `model_slow`, `status_slow` | The runner waits. Look for the line that follows. |
| No run starts. | `domain_waiting`, `domain_notes`, `domain_runs_elsewhere`, `lease_busy` | The server gives the reason. |
| No run starts and there is only `beat`. | `beat` with an empty `due` | Nothing is due. For a `@due` loop the line comes again after an hour when nothing changes. A cron loop writes it at every tick. |
| Changes are not in a pull request. | `share_failed` | Read the reason in the line. The changes stay on the server. |

## Known limits

- **A domain whose name is not ASCII (`café`) needs Crystalline 0.40.3 or newer.** The runner sends such a name
  percent-encoded, and an older server does not decode it, so the run's session could not be bound to the domain. On an
  older server the runner skips it before taking its lease, logs `domain_unbindable` once and tries it again when the
  server's version changes.
- **The cost is not checked against an AWS bill yet.** Bedrock counts the cache tokens apart from the input tokens.
  Pydantic AI adds them to `input_tokens`, and with configured prices the runner takes them off again to price them. This
  is tested against a local server that answers like Bedrock, not against Bedrock.
- **An expired agent token shows only in the logs.** The runner does not read the token's expiry. Once it expires,
  every beat logs `beat_failed` with the error `the server did not accept the token` (the server's 401) while the pod
  stays live; only a restart turns it into exit code 2. Renew the token before it ends (see
  [What the Crystalline server needs](#what-the-crystalline-server-needs)).
- **The server allows an agent 30 lease takes in 10 minutes.** Crystalline v0.40.2 counts every take an agent tries,
  refused ones included, in a sliding window of 10 minutes, and refuses the 31st with "This agent tried to take 30
  leases in the last 10 minutes … Try again in N seconds." Both loops share that budget when they share a token; a token
  per loop gives each its own. A beat that waited for a free slot can spend takes on domains that are no longer due. When
  the budget is spent, each refused take logs `run_not_started` with that text, and the next beats try again.
- **A large server can be slow, and the runner waits for it.** The status of the evolve loop looks at every engram of
  every domain, which can take a minute or more. A beat waits up to 240 seconds for a status, the start up to 300, and
  both log `status_slow` after 30. While one loop waits, the other goes on; only at start are the two asked one after the
  other, and a status that does not answer in time there refuses the start. The server finishes a status it has begun,
  also when the runner has stopped waiting.
- **The MCP handshake has 60 seconds.** On a server before 0.40.4 with many domains and its database over the network, an
  agent's handshake can take more than 10 seconds. After 10 seconds the MCP client sends a second request beside the
  first, so the server does the work twice.
- **The start waits for the status of both loops.** A status that takes longer than 300 seconds refuses the start.
- **An answer cut at the model's maximum length counts as done** when it has a complete summary block. The `run_outcome`
  line is then a WARN with `finish_reason` `length`.
- **An instance role is not seen at start.** `bedrock_ready` reads variables and files only, so it says `none` for
  credentials that come from the instance's metadata service. That is no error: the check after it uses them.
- **A Bedrock request can wait 300 seconds.** Only `model_slow` tells of it before that.
- **No webhook trigger.** The runner polls or follows its schedule; it accepts no incoming connection.
- **Remote mode only.** It works against the server that is the domain's home; it does not run an instance of its own.
- **Bedrock only.** No other model provider is built.

## What was checked live and what was not

**The service ran against a real server, with a stand-in for the model.** On 2026-12-22 the whole service worked with a real
Crystalline 0.40.4 on Postgres: 42 domains and a round trip of about 2 ms to the database. Both loops were on. It passed
its start checks after 9 seconds, read the status, took the lease of a domain that was due for evolve, called
`evolve_engrams`, recorded the run and stopped on SIGTERM with exit code 0. The server then showed the run and no longer
called the domain due. The model was a local server that answers like Bedrock, so the run changed no engram and shared
nothing.

**An older server is slower to start with.** Against Crystalline 0.40.3 with the same data the start checks took 37 seconds,
because that server needs about 16 seconds for one MCP handshake of an agent. Reverie 0.40.3 waits only 5 seconds,
which is not enough there.

**The rest is not live yet.** It is tested against a fake Crystalline server (the control route and a Streamable HTTP MCP
server, in `tests/fakes/`) and a scripted model. The Bedrock check and Bedrock's errors ran with the real AWS client
against the local server, not against AWS. The chart is checked with `helm lint` and `helm template`; it has not been
installed on a cluster.

Not checked live:

- the Bedrock check at start and AWS's own error texts, on which the hints rely;
- the Bedrock call itself (`ConverseStream` for a Claude model, prompt caching, both auth modes);
- the token counts and the cost of a run against the AWS bill;
- IRSA and EKS Pod Identity with `automountServiceAccountToken: false`;
- the NetworkPolicy's Crystalline port as seen after Service translation;
- the Cilium host-name rules, and that `toFQDNs` learns the addresses through Cilium's DNS proxy;
- `network.dns.cidrs` with NodeLocal DNSCache, with and without Cilium;
- on Cilium, whether `toCIDR` matches a node-local DNS address at all: Cilium may give such an address the `host`
  identity, which a CIDR rule does not select (if DNS is blocked there, try a DNS rule with `toEntities: [host]`);
- the version re-check against a real server whose version changes;
- a reflect run, a run that changes an engram, renewing a lease during a long run, and sharing as a pull request;
- the `crystalline agents add` command and the server settings above (read from v0.40.2's documentation, not run);
- the IAM resource ARNs for a cross-region inference profile;
- whether the bundled price data knows the real Bedrock model id, and so whether the cost in the log and a cost cap need
  configured prices.

The live check is for a person with Bedrock access. Against a real Crystalline v0.40.2 with a test domain and real
Bedrock, it runs: a reflect run that answers a feedback item and shares, an evolve run that fixes a mechanical finding and
opens its pull request, reflect and evolve on one domain at once, two domains at once, a cron tick, a stop mid-run, and
the run records and backoff the server shows afterwards. Its record goes into `docs/live-check.md`, and this section is
updated then.

## Development

Python 3.15 and uv 0.14.0. Dependencies are locked with hashes in `uv.lock`; change the lock only with uv 0.14.0 (for
example `uvx uv@0.14.0 lock`), since an older uv rewrites it. The chart tests need Helm 4 (CI uses v4.3.3).

From this folder:

```sh
uv sync --locked
uv run pytest            # unit tests, the fake server and the chart tests
uv run ruff check
uv run ruff format --check
uv run pyright           # strict, on src/
```

The chart:

```sh
for values in chart/ci/*.yaml; do
  helm lint --strict chart -f "$values"
  helm template reverie chart -f "$values" > /dev/null
done
```

### The image

The image is distroless: `gcr.io/distroless/cc-debian13:nonroot` (the C runtime and CA certificates, user 65532) with a
standalone CPython 3.15 that uv installs at `/python`, and the locked dependencies in `/app/.venv`. It has no shell and no
package manager. It is built for linux/amd64 and linux/arm64, from wheels only; nothing is compiled. TLS uses the
distroless CA bundle, which the image names in `SSL_CERT_FILE` (`/etc/ssl/certs/ca-certificates.crt`), and, for
Bedrock, botocore's own bundle.

```sh
docker build -t crystalline-reverie:dev .
docker build --platform linux/amd64 -t crystalline-reverie:amd64 .   # the other architecture, emulated
docker run --rm --read-only --tmpfs /tmp crystalline-reverie:dev --help
```

With no shell, `kubectl exec` cannot open one. To look inside a running pod, attach a debug container that shares its
process namespace:

```sh
kubectl debug -it <pod> --image=<a debug image with a shell> --target=reverie -- sh
```

To update the pins:

- **Python patch:** change `ARG PYTHON_VERSION` in the `Dockerfile` to a version that the pinned uv offers
  (`uv python list --only-downloads`). uv checks the download against its own checksum.
- **Distroless and builder bases:** resolve the new index digest with
  `docker buildx imagetools inspect gcr.io/distroless/cc-debian13:nonroot` (and the same for `debian:trixie-slim`),
  check that it lists linux/amd64 and linux/arm64, and replace the digest and the date on the line above it.
- **uv:** the same, for `ghcr.io/astral-sh/uv:<version>`; also move `version:` in the workflow's `setup-uv` step.

CI runs all of the above on every change under this folder (`.github/workflows/reverie.yml` at the repository
root). It builds the image on a native runner for each architecture and checks each one: the usage on a read-only root,
exit code 2 with no settings, user 65532, CA certificates, and no shell. It never pushes an
image; a Crystalline release does (`release.yml`).
