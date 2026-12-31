# Security

This page collects the facts a security review of Crystalline needs: what it does next to the agent harness, what it sends, where it listens, what it writes and how to verify a release. Known gaps are named plainly in the last section.

## What Crystalline is, next to the agent harness

Crystalline is an MCP server with a background daemon, a CLI and a web UI in one binary. The agent loop runs in a harness such as Claude Code. The two have different jobs:

| | Crystalline | The agent harness (for example Claude Code) |
|---|---|---|
| Runs a language model | No. The only models are small local ones that generate no text: an embedding model for search vectors and, while `evolve.contradictions` is on, a classifier that reads two lines and scores whether they contradict | Yes, through its provider |
| Sends data to an LLM provider | No, unless you set a remote embedding endpoint (see below) | Yes, including everything Crystalline returns to it |
| Runs shell commands | No. There is no shell or exec tool. The only processes it starts are its own daemon, the `crystalline` on the PATH (a version check during install) and the harness CLIs (`claude`, `codex`, `copilot`, or `gh copilot` as the fallback) during install, uninstall and provisioning. `crystalline update now`, which only you or an agent in a shell runs, also starts `brew upgrade` and `brew --prefix` on a Homebrew install (after a yes or `--yes`), and on a tar.gz install `/usr/bin/codesign` (macOS), the new binary's `--version` and its internal handover step (`update finish`) | Yes, under its own permission rules |
| Reads files | Files in registered domain folders, its own config, state and model folders, and the harness settings during install and uninstall | Whatever its permissions allow |
| Network | See [Outbound connections](#outbound-connections) | Its provider, and whatever its tools reach |

Everything Crystalline returns (search hits, engram text, the routing block) goes to the LLM provider through the harness. That includes the per-prompt recall hook, which hands the agent matching engrams on each prompt (up to three by default) while `recall.enabled` is on, which is the default.

The `--harness` argument in an MCP registration grants or denies no tool. It only decides whether the skills are served again over MCP to a harness that already has them as files.

Tool permissions for an agent are set in the harness. Claude Code, for example, has permission rules that allow or deny an MCP tool by name, such as `mcp__crystalline__delete_engram`. This is a feature of the harness, not of Crystalline.

## Outbound connections

One connection happens by default. Every other one exists only after you turn it on.

- **Hugging Face, for the embedding model.** The download starts on its own on first start, or with `crystalline model download`. It sends no engram data. The files are fetched at a fixed commit (for the default model `835ad14087e140460703cf0fae09f97d469d65c2`), not at a branch. When the cache already holds that commit, no call is made at all. When it holds only an older snapshot of the same model, that one is used with no call at startup, and a daemon then tries once per start, in the background, to fetch the fixed commit.
  - To use a mirror, set `HF_ENDPOINT`. To use a copy fetched ahead of time, set `CRYSTALLINE_MODELS_DIR`. The `with-model` container image has the model built in. See [Air-gapped or egress-restricted](deployment.md#air-gapped-or-egress-restricted).
  - If a Hugging Face token is present, it is sent with the download. The token is read from `HF_TOKEN`, from the file `HF_TOKEN_PATH` names, or from the token file a Hugging Face login leaves in `HF_HOME`. Set `HF_HUB_DISABLE_IMPLICIT_TOKEN` to stop that.
  - The model weights are stored with Hugging Face's Xet storage. The storage host is handed out by huggingface.co at download time. An egress allowlist that holds only `huggingface.co` may therefore not be enough. A mirror or a pre-fetched copy avoids the question.
  - The Xet client can report each download to the Xet storage server. Crystalline turns that off (it sets `HF_XET_TELEMETRY_ENABLED=false` when it starts), so no such report is sent.
- **Hugging Face, for the contradiction model** (opt-in, `evolve.contradictions`). With the setting on `full`, the daemon downloads an NLI checkpoint on its first pass, from the same host, into the same cache and with the same token and mirror rules as the embedding model, at a fixed commit (`b5113eb38ab63efdd7f280f8c144ea8b13f978ce`). It sends no engram data. No container image bundles it. The key is in the settings registry, so an agent that may change settings can turn it on with the `configure` tool.
- **GitHub and Hugging Face, for the GPU add-on on Windows** (opt-in, `crystalline gpu install`). Only this command and `crystalline update now` download the add-on, never the daemon. It comes from the GitHub release of the installed version. The command checks both signatures of `SHA256SUMS`, then the zip against it, and then every file against a list of SHA-256 values that is built into Crystalline. `update now` fetches the add-on of the new version only when one is installed. The model files for the add-on come from Hugging Face, at the same fixed commits and with the same token and mirror rules as the models above, and each one must have the SHA-256 that is built in. No engram data is sent.
- **GitHub** (opt-in, `github.enabled`). Team collaboration talks to `api.github.com`, to `codeload.github.com` for repository downloads (the API redirects archive downloads there, which is GitHub behaviour), and to `github.com` for the sign-in device flow. `github.api_url` points it at a GitHub Enterprise server instead. While collaboration is on and connected, the daemon polls each GitHub-backed domain every `github.poll_secs` seconds (default 300, minimum 60). It also asks for the commits and the old texts of a page when a signed-in person opens the [history of that page](teams.md#the-history-of-a-page), not before. With a GitHub App, the daemon also asks the API which accounts have access to each connected repository (again after five minutes, or at once after a webhook), exchanges the code of a person's link at `github.com`, and receives GitHub's webhook deliveries on `POST /api/v1/github/webhook` when the App has a webhook. Creating the App from Fluid posts a form from the admin's browser to `github.com`, and the daemon then fetches the new App's credentials from the API. See [A GitHub App and its tokens](#a-github-app-and-its-tokens).
- **Your single sign-on provider** (opt-in). When OIDC sign-in is configured for the web UI, Crystalline talks to the issuer you name in `auth.oidc.issuer`. The token endpoint and the key set come from the issuer's discovery document and can be on other hosts of the provider.
- **A remote embedding service** (opt-in). With `embeddings.provider: openai-compatible` or `embeddings.provider: bedrock` in `config.yaml` (or `CRYSTALLINE_EMBEDDINGS_PROVIDER`), the text of your engrams is sent to the endpoint you configure, or to Amazon Bedrock in your AWS Regions. The default provider is local and sends nothing. This key is not in the settings registry, so an agent cannot switch it with the `configure` tool.
- **A PostgreSQL server** (opt-in). With `database.backend: postgres` and `database.url`, the search index lives in that database, and the index holds engram text. These keys are set with `crystalline config set` or their environment variables; no agent can change them, and the change applies at the next daemon start. The accounts, sessions and tokens live in the same database, and so do the settings and the domain registry, with `config.yaml` as a read-only base. A secret set with `crystalline config set` is stored there in plain text. One active instance owns it at a time; see [Run on PostgreSQL](deployment.md#run-on-postgresql).
- **A connected Crystalline server** (opt-in). After `crystalline connect <url>`, or with `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` set, the daemon talks to that server with your token for it. A call for one of the server's domains goes to that server only, with what the call carries (for a write, the engram text). A search over all domains also sends the search text to every connected server. Your local engrams are never sent there. A small cache of each server's routing text and maintenance status stays on this machine. Sources are not in the settings registry, so an agent cannot add one with the `configure` tool. A connected server's domains can install skills, commands and agents into your harnesses. When the server's MANIFEST says `provisioning: allow`, they install without your decision, as a local team domain's do; an MCP server from it needs an explicit `provision apply`. An agent session can create and remove domains and change settings on the server with `server`, under your account's rights there. The bundles and your provisioning status are cached under `<state_dir>/remote/<host>/`, and the pages of a personal domain on this machine hold text drawn from the server's domains. Every admin account of this instance counts as you for those pages: in the web UI and the JSON API an admin's Reflection pages and queue of a personal domain ask the server, under your account, for the titles, status and change times of the engrams they cite or cover. An HTTP MCP session never reaches a connected server. If the daemon is served on a network or behind a sign-in proxy, give the admin role only to people who may see that. See [A local Crystalline with domains from shared servers](deployment.md#a-local-crystalline-with-domains-from-shared-servers).
- **GitHub, for the update check** (opt-in, `update.check`, off by default). With the check on, the daemon sends one request a day, `GET https://api.github.com/repos/jordiboehme/crystalline/releases/latest`; after a failed request it tries again after four hours. The request carries no token and no cookie: `CRYSTALLINE_GITHUB_TOKEN` and the keychain are never read for it. It sends the User-Agent `crystalline/<version>` and, after the first answer, the ETag GitHub gave back (`If-None-Match`), which only saves bandwidth. GitHub sees your address and the version, nothing else (and, after the first answer, that ETag). When the API answers with its rate limit, the lookup sends a second request, `HEAD https://github.com/jordiboehme/crystalline/releases/latest`, and reads the tag from its redirect. A proxy comes from the usual proxy environment variables (for example `HTTPS_PROXY` and `NO_PROXY`). The check never runs with `NO_UPDATE_NOTIFIER` or `CI` set, in Docker or in the Claude Desktop-only bundle, and the key is an operator setting, so an agent cannot turn it on with the `configure` tool. `crystalline update check` and `crystalline update now` make the same lookup when you run them, whatever the setting says, and `update now` then downloads the release files from `github.com` (which redirects to GitHub's download host). See [Updating](deployment.md#updating).
- **A metrics receiver** (opt-in, `CRYSTALLINE_METRICS=otlp`). The daemon then sends numbers about itself once a minute to the receiver you name in `OTEL_EXPORTER_OTLP_ENDPOINT`: how long requests, tool calls and background jobs take, how many fail, and how many runs of the loops there were and what they cost. The variable is read from the environment only, so an agent cannot turn it on with the `configure` tool.
  - Never sent with the default settings: the name of a person, an account, an agent or a domain, the title, address or text of an engram, search text, tokens, the path of an unknown request and the host name of your GitHub server.
  - Sent as the runner of a loop reports it: the id of the model a run used. An id that could hold an account number is sent as `other`.
  - Sent only when you ask for it: the names of domains (`CRYSTALLINE_METRICS_DOMAINS=true`), also of one that is named after a person, and how many people use the server and with which programs (`CRYSTALLINE_METRICS_USAGE=true`). A program names itself, and a name that holds the login or a part of the display name of its user is sent as `other`. Not every such name is noticed, and a program named after a colleague is sent with that name.
  - What you write into `OTEL_RESOURCE_ATTRIBUTES` and `OTEL_EXPORTER_OTLP_HEADERS` is sent as you wrote it.
  - The connection is encrypted only when the address starts with `https`. See [Metrics](deployment.md#metrics).

Nothing else. There is no telemetry to the developer: metrics go only to the receiver you name.

## The GPU add-on for Windows

The optional [GPU add-on](deployment.md#windows-with-the-gpu-add-on) contains libraries from Microsoft: ONNX Runtime, its WebGPU plug-in and the DirectX shader compiler. They run inside the daemon.

- **Telemetry.** Crystalline itself sends nothing. The libraries from Microsoft contain two kinds of telemetry. The graphics plug-in can upload error reports to Microsoft. ONNX Runtime writes a few events to the tracing of Windows each time it loads, with its version, the processor and the memory size. Crystalline switches both off as the first thing when it starts, before any of these libraries can load. For the upload it sets the variable Microsoft documents (`ORT_DISABLE_TELEMETRY=1`). This variable does not stop the events, so Crystalline also sets `ORT_RUNNING_UNIT_TESTS=1`, a variable that Microsoft uses for its own tests and does not document. If one of the two is not set at the moment of loading, Crystalline does not load the libraries and the models run on the CPU. An automatic test on Windows checks after each change to the add-on that no upload and no event is left.
- **Checked at every start.** Before the daemon loads the libraries, it compares every file with the built-in SHA-256 values and keeps the files open, so nobody can change them in between. A file that does not fit means that nothing is loaded.
- **No other libraries.** Before the first load, Crystalline tells Windows to look for further libraries only in its own system folder.
- **One process.** A graphics driver that crashes ends the daemon too. After two such ends in a row Crystalline leaves the card alone (see [The GPU add-on on Windows](operations.md#the-gpu-add-on-on-windows)).
- **Switch it off.** With `embeddings.acceleration: off` or `CRYSTALLINE_ACCELERATION=off` none of these libraries is loaded.

## A GitHub App and its tokens

A team server can reach GitHub through a GitHub App of its own (see [Team server with a GitHub App](deployment.md#team-server-with-a-github-app)). What that means for security:

- **The App's secrets.** The private key, the client secret and the webhook secret are never shown: `github app status`, `configure`, Fluid and `doctor` say only which secrets are set. The CLI reads them from files, never from the command line. When Fluid creates the App, the answer from GitHub goes straight into the store and is never logged. See [Where credentials and tokens are kept](deployment.md#where-credentials-and-tokens-are-kept).
- **The installation token's reach.** Crystalline asks GitHub for four permissions: Contents read and write, Pull requests read and write, Metadata read, and Members read in the organization. An installation token can do this on every repository the App is installed on, not only on the repositories of your team domains. So install the App only on the repositories you connect. Installation tokens live in memory for at most an hour and are never written to disk.
- **People's tokens.** A linked person's user token can do what that person may do on GitHub, within the App's permissions. It is kept in the token store and used for that person's own shares in `personal` mode (the default with a GitHub App, unless `github.share_identity` says `instance`), and to revoke it when they unlink. It goes when the account is removed. When an account is made, any token left under its name is deleted first, and if that fails the account is not made, so a new person never writes on an old token.
- **A removed account's drafts.** The draft links a removed account held go with it. Its drafts stay until an admin ends them with `crystalline users discard-drafts <name>` or the matching route, which is logged. Until then a new account under that name is refused, so nobody inherits another person's unshared work.
- **The webhook.** `POST /api/v1/github/webhook` needs no sign-in. The only proof that a delivery comes from GitHub is its `X-Hub-Signature-256`, an HMAC-SHA256 of the raw body under the App's webhook secret. Without a webhook secret every delivery is refused. A delivery with a wrong signature changes nothing. At most four deliveries are handled at once, and a body is limited to 25 MiB. A delivery id seen in the last day is not handled again. A captured body could still be sent again under a new id, so no event can widen access: Crystalline never reads a role from a payload. An event only makes Crystalline ask GitHub again, or closes a domain. A rename is followed only after GitHub's API confirms it, and a transfer to another owner closes the domain until an admin connects it again. An organization rename is followed only after GitHub's API confirms the repository and owner ids. An organization delete closes its domains. A repository archived on GitHub makes its domain read-only, and only GitHub's own answer makes it writable again.
- **Linking.** The browser flow is bound to the session that started it, and the single-use link from an agent session works only for the account it was made for. See [Team server with a GitHub App](deployment.md#team-server-with-a-github-app).

## The local listener

The daemon opens one HTTP endpoint, `127.0.0.1:7411` by default. It binds loopback only. The container image is the exception: it binds `0.0.0.0:7411` inside the container.

That endpoint carries MCP over HTTP, the JSON API and the web UI.

- The JSON API and the web UI require an account. A daemon with no account yet lets a caller on loopback create the first admin. On any other bind it asks for a one-time setup token that it prints at startup.
- A new password needs at least 12 characters, wherever it is chosen: the first-admin form, an invite link, an admin creating an account or setting a password, and `crystalline users add` and `users passwd`. A password set before 0.38.0 keeps working until it is changed. `crystalline users passwd --allow-short` still sets a shorter one, for a scripted recovery on the machine that holds the accounts, and an admin password from `CRYSTALLINE_ADMIN_PASSWORD` that is shorter makes the admin with a warning in the log.
- Passwords are stored as argon2id hashes with 64 MiB of memory, three passes and one lane (the second recommendation of RFC 9106). A hash made with weaker parameters, such as every hash from before 0.38.0, is made again with these the next time its password signs in. Nothing else about the account changes then.
- Invite links are the other way in without an account. A link is single use, expires after at most 30 days and can be revoked. Its token is stored only as a hash, and it travels in the part of the link after `#`, so it does not reach an access log or a `Referer` header. Opening a link redeems nothing. The two routes that read and take a link (`POST /api/v1/invites/confirm` and `POST /api/v1/invites/redeem`) take the token in the body and count wrong tokens per address on a throttle of their own, which uses the `auth.login.*` settings of the login throttle. On an instance with single sign-on or a forward-auth proxy, a link makes no account with a password unless an admin made it a local-account link, and for single sign-on the token stays on the server during the sign-in. See [Invite links](deployment.md#invite-links).
- An agent of the loops has a `cag_` token of its own (see [Agents of the loops](deployment.md#agents-of-the-loops)). The token is stored only as a hash, expires (90 days by default, at most 365), and an agent holds at most two live tokens. It works only with `auth.mcp` on, and only during a run of its loop: outside a live lease its MCP session reaches the handshake, the lists and the skills, and on the ctl route only the eight automation verbs. The JSON API takes no agent token. Inside a run the server refuses the tools a run may not use, `delete_asset` and `overwrite: true`, and the agent writes only on a domain where it holds the lease of the loop that does that work. The lease is a trace and a guard between domains, not a sandbox: an agent reaches every domain of the instance for its loops, private ones included, and a leaked token can take a lease wherever its loop is due. What limits that: a take is refused when nothing is due, an agent may try at most 30 takes in 10 minutes, and every MCP tool call and ctl command of an agent is logged with its name. Revoke a leaked token with `crystalline agents revoke`.
- MCP over HTTP is open by default on loopback (`auth.mcp` unset is off there). Any process that can reach the port is served without a token. It can read and write every domain that is not private, and it can change settings, register domains and apply provisioning. On a shared host this includes processes of other users. Where other machines can reach the server, by a bind such as `0.0.0.0` or by a `service.public_url` on another host, an unset `auth.mcp` is on, so only an explicit `false` opens it there.
- The `Host` allow-list guards the MCP endpoint, the JSON API and the OAuth endpoints, as a guard against DNS rebinding. By default it allows loopback and the host of `service.public_url`. `service.allowed_hosts` adds more names, so a browser that opens the web UI by another name needs that name listed. The MCP endpoint also refuses a browser `Origin` that does not name one of these hosts. The allow-list is not access control: a program that is not a browser can send any `Host`. Accounts and `auth.mcp` keep people and agents out.
- There is no built-in TLS. For anything other than localhost, put a TLS terminator in front (see [TLS in front of the daemon](deployment.md#tls-in-front-of-the-daemon), with a Caddy example). A current terminator negotiates the hybrid post-quantum key exchange `X25519MLKEM768` with browsers that offer it.
- The daemon sends `Strict-Transport-Security: max-age=31536000` on every answer that went out over https: when a proxy reports `https` in `X-Forwarded-Proto` or `Forwarded`, or when the request names the host of an `https` `service.public_url`. It never sends it to a loopback host or on plain http, and never with `includeSubDomains` or `preload`.

How to close it:

- `crystalline config set auth.mcp true`: every MCP connection over HTTP then needs a personal token, issued in Fluid or from the CLI (see [Authenticated agents](deployment.md#authenticated-agents)).
- `crystalline config set service.http false`: no HTTP endpoint at all, if your agents only use stdio. The web UI goes away with it.

Both apply the next time the daemon starts. The config file is per user, so the setting holds for every daemon that user starts. An environment variable of the same key (`CRYSTALLINE_AUTH_MCP`, `CRYSTALLINE_SERVICE_HTTP`) wins over the config file; the container image sets `CRYSTALLINE_SERVICE_HTTP=0.0.0.0:7411`.

The daemon also has a local control channel: a Unix socket (`service.sock` in the state directory) on macOS and Linux, and a named pipe on Windows. It carries the stdio MCP sessions that `crystalline mcp` relays to the daemon, and the operator commands of the CLI, for example `sync`, `status`, `reindex`, `configure`, `tool` and `shutdown`. A stdio session is treated as the machine owner and passes every access check.

## Hardening settings

Set these with `crystalline config set <key> <value>` or their `CRYSTALLINE_*` variables. They are operator settings: the `configure` tool does not list them and refuses to change them, over stdio and over HTTP, for an admin's agent too. So no agent can turn token checks off, open the network bind or point the search index at another database. Watch `config.yaml` for changes you did not make. A read-only daemon refuses every settings change.

With `auth.mcp` off, an agent may set a domain's policies and rule overrides through `configure` wherever it may edit that domain's MANIFEST, which excludes a domain in review mode.

| Setting | Effect | Default |
|---|---|---|
| `auth.mcp` | `true` requires a personal token for every MCP connection over HTTP | on where other machines can reach the server (a bind that is not loopback, or a `service.public_url` on another host), off on loopback |
| `service.http` | `false` turns the HTTP endpoint off; a `host:port` value binds that address | `127.0.0.1:7411` |
| `service.read_only` (or `--read-only`) | Serves the knowledge read-only: write tools leave the tool list and are refused when called. Daemon-wide, not per domain; host CLI commands such as `import` still write. See [Read-only deployments](deployment.md#read-only-deployments) | `false` |
| `github.enabled` | Turns GitHub team collaboration on; while off, the six collaboration tools are not listed and the daemon does not poll GitHub | `false` |
| `index.files` | Keeps a generated `index.md` in every folder of a file domain (see below) | `true` |
| `recall.enabled` | The per-prompt hook hands the agent matching engrams | `true` |
| `reflection.cite_shared` | `on` lets a Reflection page cite another shared domain even when some of its readers read only the Reflection (operator setting) | `on` |
| `reflection.backup_sources` | What a page backed up to GitHub may carry from domains the repository's readers may not read: `full` backs it up, `hold_back` keeps it out of the backup, `refuse` refuses the write. With `full` that text, and an unattended run's thread answers and engram writes, reach every reader of the repository, the whole internet for a public one (operator setting) | `full` |
| `skills.serve` | Serves the agent skills over MCP; `auto` skips a stdio session whose harness already has them as files | `auto` |
| `auth.anonymous` | `true` serves JSON API requests with no identity at viewer level | `false` |
| `service.allowed_hosts` | Extra `Host` header values the MCP endpoint, the JSON API and the OAuth endpoints accept; `*` accepts any | loopback and the host of `service.public_url` |
| `service.ui` | `false` stops serving the web UI | `true` |
| `service.api` | `false` stops serving the JSON API, and the web UI with it | `true` |

`auth.mcp`, `service.http`, `service.read_only`, `skills.serve`, `auth.anonymous`, `service.allowed_hosts`, `service.ui` and `service.api` apply the next time the daemon starts. The others apply at once.

## What Crystalline writes

In a registered domain folder:

- Engram files, through writes, edits, moves, splits and deletes by an agent or in the web UI. A delete removes the file. There is no recycle bin.
- `MANIFEST.md`, when a folder is registered that has none.
- Attachments under `assets/`.
- Generated `index.md` files, one in every folder that holds knowledge. This happens on its own, after every write and after every sync that picked up outside changes. The pass overwrites any `index.md` whose content differs in a folder that holds knowledge, a hand-written one included. In a folder that holds no knowledge it removes only a listing it generated itself; an `index.md` you wrote there stays. Turn it off with `crystalline config set index.files false`. A read-only daemon skips it.

A team domain on GitHub also receives the merged content of every pull from its repository.

In its own folders:

| Folder | macOS and Linux | Windows |
|---|---|---|
| Config | `~/.config/crystalline` | `%APPDATA%\crystalline` |
| State | `~/.local/state/crystalline` | `%APPDATA%\crystalline` |
| Model cache | `~/.cache/crystalline/models` | `%LOCALAPPDATA%\crystalline\models` |

On macOS and Linux the `XDG_*` variables move these folders. On Windows, config and state are in the roaming profile.

- The config folder holds `config.yaml`. An OIDC client secret or a `database.url` password set with `crystalline config set` is stored there in plain text. The environment variables `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET` and `CRYSTALLINE_DATABASE_URL` keep them out of the file. With a PostgreSQL database the settings live in the database instead, and a secret set with `crystalline config set` is stored there in plain text in the same way. The environment variables keep it out of the database too. On Amazon RDS, `database.iam_auth` removes the database password altogether: each connection signs in with a short-lived IAM token made from the pod's role, which is never written or logged (see [Use RDS IAM authentication for the database](deployment.md#use-rds-iam-authentication-for-the-database)).
- The state folder holds:
  - `index.db`, the search index, which holds engram text;
  - `web-auth.db`, the accounts and sessions (with a PostgreSQL database they live in the database and this file is not used);
  - `service.lock`, `service.json` and `daemon.log`, and `service.sock` on macOS and Linux;
  - `tmp/`, the daemon's scratch folder;
  - `origins/`, the state of team domains (with the recorded ids of each repository connected through a GitHub App), and `origins/github-token.json` (plus `origins/github-token-personal-<name>.json` for personal GitHub identities and linked GitHub accounts, and `origins/github-app.json` for a GitHub App) only when the OS keychain cannot be used (on Windows these files get no extra access restriction; on macOS and Linux they are readable by the owner only). A GitHub App saved in the keychain leaves `origins/github-app.present`, which holds only the GitHub host;
  - `overlays/`, the review-mode drafts;
  - `instance-id`, `installs.json` and `hooks/maintenance.json`;
  - `addons/gpu/<version>/`, the GPU add-on on Windows, only after `crystalline gpu install`, and `gpu-in-use`, a small file that notes whether a model is on the graphics card and how many such runs ended badly;
  - `update-check.json`, the last result of the update check (written by the daemon's check and by `crystalline update check`), and `update-hint.json` and `update-notice.json`, which remember when the stderr hint and the session-start block last named a version.

  The cache folder (`~/.cache/crystalline`, on Windows `%LOCALAPPDATA%\crystalline`) holds, beside the model cache, `updates/` with the files `crystalline update now` downloaded and verified, one folder per release tag, and its lock file.

  On macOS and Linux the state folder is readable by its owner only (mode `0700`), and so are both databases with their `-wal` and `-shm` files and `daemon.log` (mode `0600`). The daemon sets these modes when it starts, so an older install is tightened on its first start after an upgrade. On Windows nothing is changed.
- The GitHub tokens and a saved GitHub App are otherwise kept in the OS keychain (Credential Manager on Windows). An App from the `CRYSTALLINE_GITHUB_APP_*` variables is never written down, and the App's installation tokens are kept in memory only.

With a PostgreSQL database the secrets are not kept on this machine. The GitHub tokens, a saved GitHub App and the sign-ins to connected servers are rows of the table `instance_secret`, and the keychain and the token files above are not used. See [Run on PostgreSQL](deployment.md#run-on-postgresql).

- Each row is sealed with XChaCha20-Poly1305 under a 32 byte key from `CRYSTALLINE_SECRET_KEY` or `CRYSTALLINE_SECRET_KEY_FILE`. The key never enters the database. A row stores only the id of its key, the first 16 hex characters of the key's SHA-256, and the name of the row is bound to the sealed bytes, so a row copied to another name does not open.
- The key is never logged. The start line names its id and the number of sealed rows, never a row name. A row that does not open with the key is warned about by its name (never its content). `status` and `doctor` say only whether a key is configured and how many rows are sealed.
- A lost key means lost secrets: nothing can open the rows without it. A start with a new key stops while rows of the old key remain, so delete them first (`DELETE FROM instance_secret`), then save the App and link GitHub again.
- Keep the key apart from the database backups. A backup together with its key gives away every secret in it.
- There is no key rotation yet. The key id in each row keeps it possible for a later version.
- A Crystalline process without the key never touches the sealed rows: it does not read, write or delete them. `status` and `doctor` only count them. Commands that change a secret run where the key is set, for example inside the active instance.
- Someone with direct SQL access to the database can delete rows, but cannot read them. The database permissions guard the rows against deletion.

Apart from these sealed secrets, nothing is encrypted at rest. Use disk encryption, and the encryption of your database server.

`crystalline install claude-code` registers the MCP server with the `claude` CLI, adds four hooks to `~/.claude/settings.json` (`SessionStart`, `Stop`, `UserPromptSubmit` and `SubagentStart`) and copies six skills into `~/.claude/skills`. The `SubagentStart` hook tells each subagent to store what it learned without asking you, and what it stores comes back as recall in later sessions; see [The learning loop](learning-loop.md#the-learning-loop) for how to limit it. With `--project` it writes the hooks and skills into the project's `.claude/` folder and registers the MCP server with project scope instead. Hook entries of other tools are kept. `crystalline uninstall claude-code` removes what install added.

### What the usage metrics store

With `CRYSTALLINE_METRICS_USAGE=true` the server stores data about people, because it has to count them. This is off by default. Where data protection rules or a works council apply, ask the people responsible before you turn it on.

Two tables in the accounts database hold it. That is the Postgres database, or `web-auth.db` in the state folder on Turso:

- `account_use`: per account and program, the time of the last activity and the time of the last visit.
- `account_day`: per account, the days on which it was active, without a time of day and without the program.

They hold no action, no search and no page. Both are kept for 30 days, and the rows of an account are deleted with the account. After you turn the option off, nothing new is stored. Rows younger than 30 days stay until a start of the server that finds them older than that. To delete them at once, stop the server and run `DELETE FROM account_use; DELETE FROM account_day;` on the accounts database. Do that too before you go back to a version older than 0.42.0 on Turso, because an older server leaves the two tables as they are.

## A secret in a page

When a password, a token or a key was in a page of a domain connected to GitHub, change that secret. Deleting the text does not remove it: once it was shared or backed up, it stays in the [history of the page](teams.md#the-history-of-a-page) for every signed-in person who may read the domain, and in the repository for everyone who can read that. Crystalline has no way to take a text out of the history. The same holds for text that came from a domain with fewer readers.

## What a scheduled run may change

A reflect or evolve run works without a person watching it. When the server knows a session is such a run, it keeps it within limits on the server, not only in its prompt:

- It reads only the domains every reader of its domain may read, and writes only into the domains it works on (see [What an unattended run may read](reflection.md#what-an-unattended-run-may-read)).
- It never deletes a Reflection page or a page pact. It retires a page instead, and a person deletes it later in Fluid or in an attended session.
- It never writes pact text: no create, change or overwrite of `PACT.md` or any page pact. It never moves a page that has its own page pact, and it never changes a page's `freshness` or `follows`. A curator makes these changes in Fluid or in an attended session.

The server knows it for an agent of the loops, a session started with `crystalline mcp --unattended` and a session with a run header (`X-Crystalline-Run-Domain` or `X-Crystalline-Run-Loop`), so for every `crystalline <loop> run`. A runner that uses an account and sends no run header, such as an n8n workflow with a `cmt_` token, is kept to the last two points by its prompt only. Give such a runner an agent of the loops. See [What an unattended run may not change](reflection.md#what-an-unattended-run-may-not-change).

Pact files and a page's settings are a curator's in every session. Only a curator writes, moves or deletes `PACT.md` or a page pact, changes a page's `freshness`, `follows` or a `status` that retires it, retires or restores a page, and moves or deletes a page that has a page pact. The co-editing editor never shows these keys, and a write below curate that changes them is refused (see [Who may do what](reflection.md#who-may-do-what)).

## A runner at home

[`examples/docker-claude/`](../examples/docker-claude/) runs the loops at home with Claude Code on a person's own subscription (see [At home: Claude Code on your subscription](automation.md#at-home-claude-code-on-your-subscription)).

- **Who holds the token.** With Docker Compose the subscription token is in one file on the machine of the runner, in a Docker Swarm it is a secret of the Swarm. In both it is also in the memory of the runner containers. Claude Code uses it. The Crystalline server never gets it, and Crystalline itself only looks whether it is set.
- **What the containers reach.** The runners are in a network without a way out. The proxy beside them opens tunnels on port 443 to two host names, `api.anthropic.com` and the one of your Crystalline. It refuses a tunnel to any other name, to an IP address and to another port. It does not limit what is asked for inside a tunnel (see the last points). A runner has no DNS for the internet and no address of the Docker host.
- **What a runner may do on the machine.** It runs as user 65532 with no capabilities, a read-only file system and limits on memory and processes. It writes to memory only, so its files are gone when the container stops. It cannot gain new privileges. In a Docker Swarm this last point needs a setting on each node, which `stack.yaml` names.
- **What the proxy does not stop: other sites on the same address.** The proxy checks only the name in the request for the tunnel. Inside the tunnel a runner can ask for any site that the same address serves on port 443. At home these are the other services behind the same reverse proxy as Crystalline. Behind a shared CDN these can be other sites of that CDN. Give those services a sign-in of their own, or give Crystalline an address of its own. The proxy does not open the encryption to check more, because it would then read the subscription token too.
- **What the proxy does not stop: what the agent reads and writes.** The proxy sees no content. Whatever the agent reads in Crystalline goes to Anthropic. Text in a page can still try to mislead the agent, and the agent can write into Crystalline what its run allows (see [What a scheduled run may change](#what-a-scheduled-run-may-change)).

## Verify a release

Every release has a `SHA256SUMS` file that lists every other asset except its own signatures, `SHA256SUMS.minisig` and, since 0.38.0, `SHA256SUMS.minisig2`. The optional GPU add-on for Windows, `crystalline-gpu-v<version>-windows-amd64.zip` (since 0.43.0), is listed there like every other asset.

```sh
sha256sum -c SHA256SUMS --ignore-missing
```

On macOS the command is `shasum -a 256 -c SHA256SUMS --ignore-missing`. On Windows, run `Get-FileHash <file>` in PowerShell and compare the hash with the line in `SHA256SUMS` by hand.

`SHA256SUMS` carries two signatures, made by two different schemes:

- `SHA256SUMS.minisig` (since 0.34.0) is a minisign signature with an Ed25519 key.
- `SHA256SUMS.minisig2` (since 0.38.0) is a Minisign 2 signature with an SLH-DSA-SHA2-128s key (FIPS 205). SLH-DSA is a post-quantum scheme: its security rests only on SHA-256, so a future quantum computer that breaks Ed25519 cannot forge it.

Both trusted comments name the release tag, for example `tag:v0.38.0`, so an old signature cannot pass for a new release. Each signature protects only against a break of its own scheme, so check both: then a forger has to break both. For each scheme two public keys are built into Crystalline, and a signature by either one is accepted. The Ed25519 keys for `SHA256SUMS.minisig`:

- the online key, which the release workflow signs with (`crates/core/src/update/keys/online.pub`, key ID `AC457F93DB463C6F`):

  ```
  RWRvPEbbk39FrPS6oJA1keoQXJx9cF7aI8k9m6JcK2eFUyKIIxAYmfJC
  ```

- the offline key, kept off GitHub by the maintainer for a key rotation (`crates/core/src/update/keys/offline.pub`, key ID `3E3AEE836F215E0C`):

  ```
  RWQMXiFvg+46PrA7BssVKUH1T/ibuk7rN1eGcLPhGWgizLaUgC2QclPK
  ```

The SLH-DSA keys for `SHA256SUMS.minisig2`:

- the online key, which the release workflow signs with (`crates/core/src/update/keys/pq-online.pub`, key ID `E836F06919AF5931`):

  ```
  U0wxWa8ZafA26MRGfhtZcFZrzv0Kt9MWJ3WyhnFQGSyijE6MYKNGcvvC
  ```

- the offline key, kept off GitHub by the maintainer for a key rotation (`crates/core/src/update/keys/pq-offline.pub`, key ID `F0EB57D3CA001399`):

  ```
  U0yZEwDK01fr8HzXQHm3SJ3+QShH9Udatlk//h3t+uKCC1p4tT5OCcmP
  ```

Check the signatures by hand with [minisign](https://jedisct1.github.io/minisign/), with the files in the current folder, then check that the trusted comment each command prints names the tag you downloaded. The SLH-DSA signature needs minisign 2.0.0 or later; minisign 0.12 and earlier cannot read it. minisign 2.0.0 checks the Ed25519 signature too, and 0.12 checks only that one:

```sh
minisign -Vm SHA256SUMS -x SHA256SUMS.minisig -P RWRvPEbbk39FrPS6oJA1keoQXJx9cF7aI8k9m6JcK2eFUyKIIxAYmfJC
minisign -Vm SHA256SUMS -x SHA256SUMS.minisig2 -P U0wxWa8ZafA26MRGfhtZcFZrzv0Kt9MWJ3WyhnFQGSyijE6MYKNGcvvC
```

`-p online.pub` or `-p pq-online.pub` reads the same key from the file in the repository. `crystalline update now` runs these checks itself before it uses a download (see [Updating](deployment.md#updating)): the digest GitHub lists for the file, the file's line in `SHA256SUMS`, both signatures with the tag, and on macOS the code signature of the new binary. When a release has no `SHA256SUMS.minisig2` (every release before 0.38.0), 0.38.0 accepts it on the Ed25519 signature alone; a later release will refuse such a release. Only a "not found" from GitHub counts as "no second signature": when the file cannot be fetched for any other reason, or GitHub's API lists it and the download is not found, the update stops. The release workflow checks both signatures with the freshly built binary before it publishes anything, so a broken key stops the release and not the next update.

What the signature protects: a file that was changed after the release was built, on GitHub or on the way to you, and an old release offered as the newest one. What it does not protect: anything that was built from the repository itself, such as a malicious change merged on main, because the workflow signs what it built. See [Known gaps](#known-gaps).

Since 0.21.2, every release asset, `SHA256SUMS` included, has a build provenance attestation. It proves that the file was built by this repository's release workflow from the tagged commit. Verify it with the GitHub CLI. `gh` must be signed in (`gh auth login`) for this and for the `gh release verify` commands below; offline, download the attestation with `gh attestation download` and pass it with `--bundle`.

```sh
gh attestation verify crystalline-v0.21.2-windows-amd64.msi --repo jordiboehme/crystalline
```

Each release also has CycloneDX 1.5 SBOMs in JSON: `crystalline-<version>-<platform>.cdx.json` for the binary of each platform, and `crystalline-fluid-<version>.cdx.json` for the web UI that every binary embeds. The SBOMs are attested against the files that carry that binary, so you verify an SBOM attestation on the MSI, zip, archive, `.deb` or `.mcpb` itself:

```sh
gh attestation verify crystalline-v0.21.2-windows-amd64.msi --repo jordiboehme/crystalline --predicate-type https://cyclonedx.org/bom
```

The container images `crystalline`, its `with-model` variant, `crystalline-fluid` and (since 0.40.3) `crystalline-reverie` are attested in the registry. Image tags carry no `v`:

```sh
gh attestation verify oci://ghcr.io/jordiboehme/crystalline:0.21.2 --repo jordiboehme/crystalline
```

Since 0.21.2, releases are immutable: once a release is published, its files and its tag cannot change. GitHub attests each immutable release as well. Check the release as a whole, or one downloaded file against it:

```sh
gh release verify v0.21.2 --repo jordiboehme/crystalline
gh release verify-asset v0.21.2 crystalline-v0.21.2-windows-amd64.msi --repo jordiboehme/crystalline
```

How a release is built:

- On GitHub-hosted runners, from the tagged commit.
- Every action in the workflows is pinned by commit.
- `cargo build --locked` with the committed `Cargo.lock`. WiX, the mcpb packer and the cargo tools are pinned to exact versions. The mcpb packer's own npm dependencies are not pinned; they are resolved when the release is built.
- Dependencies are audited in CI on every pull request and every push to main: `cargo-deny` with `deny.toml` checks RustSec advisories, a license allowlist and crates.io as the only source, and `pnpm audit --prod` checks the web UI's runtime dependencies. Ignored advisories are listed with a dated reason in `deny.toml`.

The Windows binaries and the MSI are not Authenticode signed yet. SmartScreen warns, and AppLocker or WDAC cannot allow them by a publisher rule (general Windows behaviour for unsigned files). The macOS binaries are signed and notarized.

## License

Crystalline is licensed under the Mozilla Public License 2.0 (see [LICENSE](../LICENSE)). The third-party licenses the binary may contain are the allowlist in [`deny.toml`](../deny.toml). The SBOMs list the dependencies that ship, with their versions and, where a package declares one, its license. The Rust SBOMs also name the build-time crates and mark them as excluded, because they are not part of the binary.

## What a domain can install

A domain can ship skills, commands, agents and MCP servers. A skill, a command and an agent are instructions your coding agent follows. An MCP server is a program your harness starts, or an address it talks to, with your rights. So whoever can change such a domain can run things on your machine.

By default Crystalline installs nothing of a domain until you decide. A domain changes this for everybody who made no decision with one line in its MANIFEST, `provisioning: allow`:

- It lets the domain install commands, agents and MCP servers without a question, not only skills. There is no separate switch for skills.
- The files arrive at the next session start. MCP servers are registered only when somebody runs `crystalline provision` (or the `provision` tool with a decision or `apply`) on that machine. That run covers the whole machine, so a decision about one domain also registers the waiting MCP servers of every other domain that is allowed.
- On a local domain, whoever can write the MANIFEST file can set it. Through Crystalline it needs the right to change the domain's policies: a domain manager, the owner or an instance admin. Without `auth.mcp` any local process can set it over MCP, like the other policy keys. An unattended run cannot set it.
- On a team domain the MANIFEST arrives by pull. Whoever can merge to the team's branch can set the line, and can later add a new command, agent or MCP server to a domain that has it. Nobody is asked on the machines that pull. Protect the branch and review such a change like code.
- On a shared server it also counts for the server's own machine, when the admin made no decision there. The admin's next `crystalline provision` then registers the domain's MCP servers on the server. An admin who does not want this denies the domain there.
- The first install is named once at session start, with every MCP server. What a later pull adds is installed without a new list: the session start only counts the files and says that MCP server changes are waiting. `crystalline provision status` always shows everything.

Your own decision always wins. `crystalline provision deny <domain>` before the first session keeps everything out. A domain defined by an environment variable is the exception: the machine cannot keep a decision there, so remove the variable or the domain if you do not trust it.

## Known gaps

- MCP over HTTP is open to any local process by default on loopback (`auth.mcp` unset is off there).
- The Windows binaries and the MSI have no Authenticode signature.
- The DLLs in the GPU add-on carry Microsoft's signature. The zip around them has no signature of its own: the signed `SHA256SUMS` and the built-in SHA-256 values are what checks it.
- On Windows the config and state folders, including the search index and the accounts database, are in the roaming profile.
- The generated `index.md` files are rewritten and removed on their own while `index.files` is on.
- `provision` can register MCP servers, skills and agents that a domain's MANIFEST ships into your harnesses, and the server asks for no confirmation. A MANIFEST with `provisioning: allow` installs without a decision of yours, see [What a domain can install](#what-a-domain-can-install).
- `add_domain` accepts any folder the daemon's user can read.
- An agent that may change settings can change every key in the settings registry that is not an operator setting, for example `github.enabled`, `evolve.contradictions` or `recall.enabled`. There is no confirmation step. The operator settings (the network, the database, sign-in, the GitHub server address and OAuth client, the automation settings, the update check and the two `reflection.*` settings, which decide what a Reflection page may carry from other domains and so what an unattended run may read) change only with the CLI, `config.yaml` or their `CRYSTALLINE_*` variables.
- A session with a read limit (an unattended run, also one without a loop lease) cannot change an instance setting, add a domain or change what `provision` installs, so it cannot widen its own limit.
- There is no server-side allowlist of tools and no read-only flag per local domain. Read-only is daemon-wide.
- There is no encryption at rest and no built-in TLS.
- The builds are not reproducible.
- The release signature does not protect against a malicious change on main: the release workflow signs whatever it built from the tagged commit.
- A leaked signing key cannot be revoked in binaries that are already installed. They accept a signature by that key until they are updated. The rule for a rotation, the same for the Ed25519 keys and for the SLH-DSA keys: when the online key leaks or is lost, the next release is signed by hand with the offline key, and it builds in the offline key and a new online key and drops the old one. Both keys of one scheme are never changed in the same release. A release carries both signatures, and while the updater still accepts a release without `SHA256SUMS.minisig2` (see [Verify a release](#verify-a-release)), the Ed25519 keys alone decide for anyone who can hide that file from a download.

These are tracked, and a report about any of them is welcome (see [SECURITY.md](../SECURITY.md)).
