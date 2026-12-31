# What to look for when Crystalline goes wrong

This page is for the person who runs a shared server. A user tells you something broke. You open the log. This page says what to search for and what each line means.

The log setup itself is in [Logs](deployment.md#logs): where the log goes, the JSON format, the default level and which refusals are written only once in a while. This page does not repeat it.

## Follow one request

Every answer of the server carries a request id. It is in the `x-request-id` header. A failed answer also has it in the body, as `request_id`. An id that comes from your ingress or load balancer is kept when it is 1 to 64 characters of letters, digits, dot, dash and underscore. Otherwise the server makes a new one.

Fluid shows the id with the error. The "Copy details" button copies a short text for the user to send you. It has the message, the status, the method, the path, the time, the request id, the cause and the Fluid version. A failed share adds the job id, the step, the number of files sent and the id of the request that started it.

A tool call over MCP has an id of the form `<request id>-<JSON-RPC id>`. The first part is the request id. The second part is the id of the call in the client, cut to 16 characters. Search for the whole text or for the first part.

The JSON log has two kinds of fields. Event fields are at the top level of the line, next to `timestamp`, `level`, `message` and `target`. The context of a request or a share job is in the span objects: `span` is the innermost one and `spans` is the list of all of them. Every line written while a request or a share job runs also has `request_id` and `job` at the top level, also a line written inside a library's span. So one filter on `request_id` or `job` finds every line.

| Field | Where | What it holds |
|---|---|---|
| `request_id` | top level of every line written while the request runs, and of every line of a share job the request started | The id above |
| `method`, `route`, `account` | top level of `request failed`; in the `request` span for other lines | The HTTP method, the matched route and the signed-in account. Three routes are fixed names: `mcp` is the MCP endpoint, `ctl` is the control route for connected machines and `unmatched` is an unknown path |
| `domain` | top level of `share failed`, `share refused` and `tool failed`; `span.domain` in a share job | The domain a share or a tool call works on |
| `job` | top level of every line of a share job | The id of a share job. A share runs after its request has ended, so its lines also carry the `request_id` that started it |
| `github_request_id` | top level of `GitHub answered an error` | The id GitHub gave to its answer. Give it to GitHub support when GitHub is at fault |

The span objects stay as they were, so a filter on `span.request_id` still works for the lines it found before. Search for the id as plain text in the line when a field search finds nothing.

The steps for a user report:

1. Take the request id from the copied details.
2. Search your log platform for that id. Use the filters below.
3. Read the line with level `error`. Its `error` field holds the whole chain of causes.
4. For a share, search for the job id as well.

## Lines that matter at the default level

At the default level these lines are written. The table lists them by message.

| Message | Level | What it means | Check first |
|---|---|---|---|
| `request failed` | error | A request ended with a server error (status 500 or more, but not 503, see `request refused`). Fields: `request_id`, `method`, `route`, `status`, `account`, `error` | The `error` field. Then the lines of the same `request_id` just before it |
| `tool failed` | error | An MCP tool call failed on the server. Fields: `tool`, `domain`, `account`, `client`, `request_id`, `rpc_id`, `reported_id`, `error`. The caller got only a fixed sentence with `reported_id` | The `error` field. Search for `reported_id` to find the call |
| `panic` | error | Code stopped with a panic. Fields: `thread`, `location`, `payload` and, when it is on, `backtrace` | `location` and `payload`. Send them with your report. A panic is always a bug |
| `share failed` | error | A share stopped because of a fault. Fields: `job`, `request_id`, `domain`, `actor`, `step`, `files_sent`, `files_total`, `error`. The person saw only a sentence with the request id, or the job id when no request started it | `step` tells where it stopped: `preparing`, `uploading`, `committing` or `recording`. Then look for `GitHub answered an error` with the same time |
| `share refused` | warn | A share stopped for a reason the person can fix, for example a read-only domain, a missing permission or a conflict. Fields: the same as `share failed`. It is not a fault of the server, so alert on `error` and not on this line | The `error` field. Tell the user |
| `request refused` | warn | The server turned a request away with status 503: a stream cap, the sign-in limiter, a busy co-editing session, or a database that is busy or does not answer. Fields: `request_id`, `method`, `route`, `status`, `account`, `error`, `suppressed`. One line per route every 10 minutes; `suppressed` counts the ones left out. The person got a sentence that says to try again | The `error` field. Many in a row means the server is at a limit |
| `<job> failing` | warn | A background job failed for the first time. `job` names it and `key` says for what. Jobs are `origin poll`, `reflection backup`, `host lock renewal`, `co-editing save`, `team record read` (the record of the team's copy of a domain connected to GitHub cannot be read, so Reflection cannot be switched on there; repair or remove the file the line names, the next pull writes it again; the record is read only when somebody tries to switch Reflection on, so the lines after this one come with the next try), `origin state read` (the saved state of a domain connected to GitHub cannot be read, so the domain is missing from `origins` in `crystalline status --json`; it is read whenever a command asks the server for its status, for example `crystalline status`, `domain list`, `doctor`, `agents add` and sometimes the start of an agent session, so the lines after this one come with the next of these), `sealed secret read`, `config file` (the server goes on with the domains it knows until the file can be read again; when the reason changes, this line comes again at once; a command on the server's own machine that names an unknown domain or changes a setting says the path and the reason too, a caller over HTTP is only sent to this log) and `domain folder` (a domain was added to the config file, but its folder is missing, cannot be read or does not answer in time; the server looks again every few seconds and serves the domain once the folder can be read) | The `error` field. The job tries again on its own |
| `<job> failing for another reason` | warn | Only for `co-editing save`: while the saves of a domain fail, a page fails for a reason that was not named yet. Each reason is named at most once an hour | The `error` field, as above |
| `<job> still failing` | warn | The job fails still. The line comes again after some time, with `since` and `failures`. In between the repeats are at debug level | How long it has been going on (`since`). For `co-editing save` both fields are about the reason in `error`, not about all failing saves of the domain. A job that fails for hours needs you |
| `<job> recovered` | info | The job works again. Fields: `failures`, `since` | Nothing. It closes the `failing` line of the same `job` and `key` |
| `slow statement: execution time exceeded alert threshold` | warn | On a Postgres server: a database statement took 1 second or more, measured in the server. Fields: `summary`, `db.statement`, `elapsed`, `elapsed_secs`, `slow_threshold`, `rows_affected`, `rows_returned` | First look for `the server was late` at the same time. With that line the statement may have waited for the server. Without it, look at the database first. The server can still be the reason, because one busy worker does not always delay the timer |
| `the server was late: for a while it had no free worker or got no CPU, so statements logged as slow at this moment may have waited for the server and not for the database` | warn | A small timer of the server woke 500 ms or more too late: its worker threads were all busy, or the machine gave the process no CPU. Fields: `late_ms`, `workers`, and when lines were left out `left_out` and `longest_ms`. At most one line in 10 seconds. `left_out` counts the late wake-ups since the last line that got no line, `longest_ms` is the longest of them | The CPU limit of the container. The number of worker threads (`workers`), which the server's runtime takes from the CPUs it sees or from `TOKIO_WORKER_THREADS`. What ran at that time, for example a sync or an `evolve` |
| `GitHub answered an error` | warn | GitHub answered with an error status. Fields: `method`, `path`, `status`, `github_message`, `github_request_id`, `ratelimit_remaining`, `ratelimit_resource` | `status` and `github_message`. A `403` or `429` with a low `ratelimit_remaining` is a limit |
| `GitHub asked to wait` | warn | GitHub asked for a pause, for example at a secondary rate limit. The server waits and tries again. Fields: `repo`, `wait`, `path` | How often it comes. Many in a row means too many shares at the same time |
| `GitHub unreachable` | warn | The server could not reach GitHub at all. Fields: `host`, `cause` | The `cause`. Check the network, DNS and the proxy of the server |
| `the history of a page could not be read from GitHub` | warn | Somebody opened the history of a page and GitHub did not give it. Field: `error`. The person saw a sentence without the reason, except at a rate limit | The `error` field. At a rate limit the person was told when to try again, and there is nothing to do. Else check the server's GitHub connection and whether it may still read the repository |
| `engram could not be read` | warn | A file in a domain could not be read or parsed. Fields: `domain`, `path`, `error`, `failures`. After many such files one line says how many more there are | The `path` and the `error`. Open the file |
| `engram readable again` | info | A file that failed before can be read now | Nothing |
| `unreadable engram gone` | info | A file that failed before was deleted | Nothing |
| `metrics could not be sent` | warn | The receiver of the metrics is down, slow or refuses them. Fields: `endpoint`, `suppressed`. At most one line every 10 minutes. The server itself is not affected | Whether the receiver runs, and whether it takes OTLP over HTTP at that address |
| `metrics are sent again` | info | The receiver takes the metrics again. Field: `endpoint` | Nothing |
| `the last metrics were not sent in time` | warn | The server stopped and the receiver did not take the last numbers within 2 seconds | Nothing, when it comes once. Else the receiver |
| `metrics on` | info | Metrics are on. Fields: `endpoint`, `domains`, `usage`. It does not say that the receiver answers | Nothing |
| `metrics off` | info | An address for metrics is set, but `CRYSTALLINE_METRICS` is not. Field: `reason` | Set `CRYSTALLINE_METRICS=otlp` when you want metrics. See [Metrics](deployment.md#metrics) |
| `schema migrated` | info | A start changed the database schema. Fields: `backend`, `from`, `to`, `elapsed` | A migration that took very long, or one at a time you did not plan an update |
| `ready` | info | The start is done. Fields: `version`, `pid`, `backend`, `embedding`, `auth`, `github`, `read_only`, `http`, `domains`, `workers`, `elapsed` | The `version`. It is the version of the instance for your report. Check `auth` and `github` too |

The start also writes one line about MCP sign-in. It reads `MCP sign-in is on because this server listens on <address>` or `MCP sign-in is on because this server is published at <host>`. An explicit `auth.mcp: false` on an address other machines can reach writes a warning at every start. See [Authenticated agents](deployment.md#authenticated-agents).

The pause lines of the embedding work are listed in [deployment.md](deployment.md). This page does not list them again.

Some more lines you may see on a Postgres server: a request that gets no database connection in time gets a short answer, and the log has one line for it with `kind` set to `busy` or `unreachable`. `busy` is a warning and means the pool held all its connections. `unreachable` is an error and means the pool had room, so the time went into connecting. Details are in [Logs](deployment.md#logs).

## Filters for your log platform

The server writes one JSON object per line with `CRYSTALLINE_LOG_FORMAT=json`. The names below are the generic form. Use the query syntax of your log platform.

| Question | Filter |
|---|---|
| Everything that went wrong | `level:error` |
| Everything that went wrong or may soon | `level:error OR level:warn` |
| The error lines of one request | `level:error @request_id:<id>` |
| Every line of one request | `@request_id:<id>` |
| Every line of one share | `@job:<job id>` |
| One MCP call of a user | `@reported_id:<id>` or `@request_id:<request id>` |
| A job that does not recover | `msg:"<job> still failing"`, for example `msg:"origin poll still failing"` |
| Every failed or refused share of one domain | `(msg:"share failed" OR msg:"share refused") @domain:<name>` |
| What GitHub said | `msg:"GitHub answered an error"` |
| One GitHub answer for GitHub support | `@github_request_id:<id>` |
| What one person did | `@account:<name>` |
| The start of an instance and its version | `msg:"ready"` |

Some platforms read the message from `message` and some from `msg`. The JSON from Crystalline has `message` at the top level.

An alert needs only two rules to start with. Alert on `level:error`. Alert on any `<job> still failing` that stays for an hour.

## More detail when a question stays open

Turn on more lines only for the time you need them. Set `RUST_LOG` and restart the server. The default is `info,xet=warn,rmcp=warn`. A `RUST_LOG` you set replaces the whole default, so keep `xet=warn,rmcp=warn` in it, or the download and MCP library lines come back.

| Question | `RUST_LOG` |
|---|---|
| Which job or call is slow | `info,xet=warn,rmcp=warn,crystalline_engine::timing=debug` writes every job pass with its time |
| What does the engine do between the lines | `info,xet=warn,rmcp=warn,crystalline_engine=debug` |
| What does GitHub get and answer | `info,xet=warn,rmcp=warn,crystalline_remote=debug` writes the answers GitHub gave that the code expected, with `github_request_id` |
| What does the store do | `info,xet=warn,rmcp=warn,crystalline_index=debug` |
| What does an MCP client send | `info,xet=warn,crystalline_service=debug,rmcp=debug` |
| Only trouble | `warn` |

Do not leave debug on for a server with many users. A line per request fills the log fast. The library `rmcp` writes the payload of requests and results only at `trace`, so a debug level does not write tool arguments.

## Stopping and restarting

A graceful stop waits up to 60 seconds for a share that is running. After that the server needs up to 10 more seconds to stop. If you run Crystalline under Kubernetes, set `terminationGracePeriodSeconds` above 70 seconds. With a shorter time the share is cut off in the middle. Docker waits only 10 seconds by default, so set `stop_grace_period: 75s` on the Crystalline service. The compose examples in `examples/docker` and `deploy/fluid` do.

A foreground `serve` that cannot bind its HTTP address stops with exit status 1 and an error. In a container that shows as a container that restarts at once. Look at the first lines of the log.

## The GPU add-on on Windows

This section is about the optional add-on that lets the local models run on a graphics card, and faster on the CPU without one, see [Windows with the GPU add-on](deployment.md#windows-with-the-gpu-add-on). It exists only for Windows x64. On any other system the four commands end with exit code 2.

| Command | What it does |
|---|---|
| `crystalline gpu install` | Downloads and installs the add-on and the model files it needs. It asks first, `--yes` skips the question. `--from <zip>` takes the add-on from a file. Run it again to repair a damaged add-on |
| `crystalline gpu status` | Shows the add-on, its files, the graphics cards, which one fits and why another does not, and what the running daemon does. `--json` gives the same for a program |
| `crystalline gpu retry` | Forgets the runs on the card that ended badly, so the next start tries the card again |
| `crystalline gpu remove` | Removes the add-on and its model files |

`install`, `remove` and `retry` stop a running daemon when they have to change something. It finishes a running share first. The next agent session starts it again. If you started it yourself, start it again the same way.

To restart Crystalline, run `crystalline ctl shutdown`. A model keeps its reason until then, also after you fixed the cause. The last row of the table has the one exception.

`crystalline status` shows the device of each model. When a model is not on the card, the reason stands in brackets after `cpu`. Search still works in all these cases, because the model then runs on the CPU. `cpu (onnx runtime; <reason>)` means that the add-on runs the model on the CPU, and the reason says why it is not on the card. `cpu (<reason>)` without `onnx runtime` means that the built-in engine runs it and the add-on does not. When the card and ONNX Runtime on the CPU are out for different reasons, both stand there, with a `;` between them. Plain `device: cpu` means that the add-on is not installed.

| Reason in `crystalline status` | What to do |
|---|---|
| `off by CRYSTALLINE_ACCELERATION`, `off by embeddings.acceleration` | Somebody switched it off. Remove the variable, or run `crystalline config unset embeddings.acceleration`, and restart Crystalline |
| `no dedicated card: <why>` | Nothing. The computer has no card that fits: it is integrated, it has too little video memory, or Windows does not rank it first for high performance. `crystalline gpu status` lists all cards. The contradiction model needs more than 6144 MB, so it can stay on the CPU while the embedding model is on the card. ONNX Runtime runs it there |
| `only the running Crystalline uses the add-on` | Nothing. A command that runs a model on its own always uses the CPU and the built-in engine |
| `Windows Developer Mode is on, the graphics card cannot be used with it` | Turn Developer Mode off in the Windows settings and restart Crystalline |
| `could not read whether Windows Developer Mode is on` | This counts as on. Check that the user of the daemon may read the setting (`AllowDevelopmentWithoutDevLicense` in the registry) |
| `could not confirm which graphics card ran: <why>` | The memory use of the cards did not show which one did the work. This can happen on a remote desktop, in a virtual machine or when another program uses the card heavily at that moment. Restart Crystalline when the computer is quiet |
| `Crystalline ended twice while it used the graphics card, to try again run crystalline gpu retry` | Update the graphics driver, then run `crystalline gpu retry` |
| `fallback: gpu add-on is for another version, run crystalline gpu install` | Run `crystalline gpu install`. This happens after an update by hand |
| `fallback: gpu add-on is damaged: <file>, run crystalline gpu install` | Run `crystalline gpu install` |
| `fallback: gpu add-on cannot be read now: <file>, maybe another program uses it, restart Crystalline to try again` | Often a virus scanner has the file open. Restart Crystalline |
| `fallback: the Visual C++ runtime is missing`, `is too old`, or its version `cannot be read` | Install it from Microsoft: <https://aka.ms/vs/17/release/vc_redist.x64.exe>. Then restart Crystalline |
| `fallback: the model file for the add-on is missing, run crystalline gpu install` | Run `crystalline gpu install`. For the contradiction model this happens when the check was turned on after the install |
| `fallback: the model file for the add-on has the wrong content, ...` | Run `crystalline gpu install`. In a model folder of your own (`CRYSTALLINE_MODELS_DIR`) delete the file yourself first |
| `fallback: the model file for the add-on cannot be read now, maybe another program uses it, restart Crystalline to try again` | Restart Crystalline |
| `fallback: the index uses an older version of the model, and the add-on has no file for it` | Nothing. The model stays on the CPU. The current version of the model would need every engram embedded again, so Crystalline does not switch on its own |
| `fallback: the add-on folder <folder> has letters that the graphics plug-in cannot read` | The path has letters that the language setting of Windows does not know. The card is not used, and ONNX Runtime runs the models on the CPU |
| `fallback: telemetry could not be switched off (<variable> not set to 1), the add-on is not loaded` | This should not happen. Please report it |
| `fallback: Windows cannot open the graphics card with Direct3D 12: <why>` | Update the graphics driver |
| `fallback: webgpu vectors differ by <value>`, `fallback: webgpu logits differ by <value>` | The card calculated wrong results, so it is not used. Update the graphics driver, and report it when that does not help |
| `fallback: webgpu failed: <error>`, `fallback: onnxruntime did not load: <error>` | Update the graphics driver and restart Crystalline. Report it when it stays |
| `fallback: onnx runtime vectors differ by <value>`, `fallback: onnx runtime logits differ by <value>`, `fallback: onnx runtime failed: <error>` | ONNX Runtime gave wrong results on the CPU or could not run the model. The built-in engine runs the model until Crystalline restarts. Please report it |
| `onnx runtime failed at runtime: <error>` | ONNX Runtime failed on the CPU after the model had loaded. The built-in engine runs the model until Crystalline restarts. Report it when it happens again |
| `webgpu failed at runtime: <error>` | The card failed after the model had loaded. The model now runs on the CPU. The embedding model gets one new try on the card without a restart, as soon as no other model uses the card. In all other cases restart Crystalline |

`crystalline doctor` shows the same reasons for both models, and a warning where you can do something about it. The warnings do not count as problems. When you report a problem with the card, include the output of `crystalline gpu status` and of `crystalline status`. Read both before you send them, because they contain paths on your computer.

## Report a problem

When you send a problem to the maintainers, include:

1. The details a user copied from Fluid, with the request id.
2. The time of the failure, with the time zone.
3. The `version` from the `ready` line of the instance.
4. The lines of that request id and the lines just before the first error. Remove names and tokens first.
5. The `backend` from the `ready` line (the index store).
6. What the user did and what they expected.
