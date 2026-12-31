# FAQ

Short answers to the questions that come up first.

## Why not just a folder of markdown files?

It is one: that is the point. Your knowledge stays plain markdown you can read, diff and back up with anything. Crystalline adds what a folder cannot: domain routing, hybrid text-plus-semantic search, a knowledge graph and temporal filtering, so the ten-thousandth engram is exactly as findable as the tenth.

Crystalline is the evolution of approaches that many teams have walked through in the same order. Giving an agent a single markdown file of instructions works, until it grows past what fits in context. Splitting it into a folder of markdown files works, until nobody can tell which file to read for a given task. Adding index files that point at folders and other files works, until maintaining the pointers becomes its own job and every lookup still means walking a tree by hand. Each step scales further than the last, and each one quietly breaks somewhere in the hundreds of files.

Once knowledge grows into the thousands or tens of thousands of units, reading and pointer-walking stop being viable at all. What is needed at that scale is what any large knowledge system needs: real indexes. Crystalline keeps the plain markdown files (they remain the source of truth, readable and diffable) and adds domain routing, full-text and semantic search, a knowledge graph and temporal filtering on top.

## Why not a vector database or a RAG framework?

Retrieval is the easy half. A vector index finds similar text, but it does not know which domain owns a task, that a fact was superseded in March, who verified a claim or when something new is worth capturing. Crystalline treats embeddings as one ranking signal inside a knowledge system: routing, temporal semantics, provenance and a capture workflow on top of files you own, with no pipeline to operate.

## Where does the name come from?

From psychology. Crystallized intelligence is the knowledge and skill a person accumulates through education and experience; its counterpart, fluid intelligence, is the on-the-spot reasoning applied to problems never seen before. A model ships with fluid intelligence in abundance and none of your crystallized kind: every session starts as a brilliant stranger. Crystalline is the crystallized half: the store of what an agent has learned, so experience compounds instead of evaporating. (An engram, fittingly, is neuroscience's word for the physical trace a memory leaves.)

## Can Crystalline use my graphics card?

On a Mac with Apple Silicon it uses the GPU on its own. On Windows x64 with a dedicated graphics card, install the optional add-on with `crystalline gpu install` (see [Windows with the GPU add-on](deployment.md#windows-with-the-gpu-add-on)). Without such a card the add-on makes the models faster on the CPU. Everywhere else the local models run on the CPU. The search results are the same on both. `crystalline status` shows where the models run.

## When does the daemon start?

Two ways. Explicitly: `crystalline serve` runs it in the foreground, `crystalline serve --daemon` in the background. Implicitly: the first agent that connects through `crystalline mcp` attaches to a running daemon or starts one on the spot. Either way an advisory lock guarantees a single instance. Every later agent, terminal or CLI command attaches to that one.

## When does the daemon stop?

Only when told to. It does not exit when the last agent disconnects or on idle: watching, embedding and origin polling keep running so the index stays warm for the next session. It shuts down cleanly on `crystalline ctl shutdown`, on Ctrl-C in a foreground `serve` and on SIGTERM (which is how the container image stops). On the way out it releases its host locks and removes its socket and lock files.

## How do I stop it manually?

`crystalline ctl shutdown` from any terminal asks the running daemon to stop cleanly over the local socket. If a crash ever leaves a stale lock or socket file behind, `crystalline doctor --fix` cleans them up. A daemon that is still alive but has stopped answering is replaced automatically by the next client that connects, and `crystalline doctor --fix` forces the same replacement on the spot. `crystalline doctor` also shows where the daemon runs. That is its working directory and, on Windows, its job and its package identity. It warns when this could keep the files of another program in use.

## Is the HTTP endpoint authenticated?

Off on loopback, on where other machines can reach the server. `auth.mcp` makes every HTTP MCP connection present a personal token, and a hosted client can sign in over OAuth instead (see [Authenticated agents](deployment.md#authenticated-agents) and [MCP clients over OAuth](deployment.md#mcp-clients-over-oauth)). Unset, it is on when the HTTP endpoint binds an address that is not loopback, such as `0.0.0.0`, or on loopback behind a reverse proxy that `service.public_url` names, and off on loopback otherwise. The endpoint is on by default at `127.0.0.1:7411`, so there `auth.mcp` is off and on a shared machine any local process can reach MCP; `crystalline config set service.http false` (or `CRYSTALLINE_SERVICE_HTTP=false`) turns the endpoint off. The web UI and the JSON API on that same port are a separate surface with accounts of their own: the browser shell is served to anyone who connects, while every request for knowledge needs a session, and the first visit to an instance with no accounts is what creates the first one, see [Web UI from the daemon](deployment.md#web-ui-from-the-daemon). That is the trade on the `127.0.0.1` default. The container image binds `0.0.0.0` (see [Run in a container](deployment.md#run-in-a-container)) so agents on the host can reach it, so `auth.mcp` is on there unless you set it `false`; with it off, treat the network boundary around the container (a private network, a reverse proxy, firewall rules) as the access control. It does validate the request `Host` header to block DNS rebinding: loopback is accepted by default, and any other hostname (a reverse proxy, a LAN name, a compose service-name) must be added with `crystalline config set service.allowed_hosts <host>` (or `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`) so every daemon on the machine accepts it, however it was started. `serve --allowed-host` is the per-invocation override, for that one process only (see [Configure through environment variables](deployment.md#configure-through-environment-variables)).

## Where does my knowledge actually live?

In your domain folders, as plain markdown you can read, edit and back up with anything. By default those folders sit under `~/.crystalline` (on Windows `%USERPROFILE%\.crystalline`), one per domain, which is where a domain lands when nobody names a path. It is a hidden folder: press Cmd+Shift+. in the Finder, use `ls -a` in a terminal, or turn on "Hidden items" in the Windows Explorer to see it. A folder you registered yourself lives where you put it, and the `domains_root` setting moves the default. An install from before 0.37.0 with domains in `~/Documents/Crystalline` keeps that folder: Crystalline writes `domains_root: ~/Documents/Crystalline` into its config once, so new domains land beside the old ones. A `config.yaml` that is a symbolic link stays a link: Crystalline writes the file it points to. That this was done is noted in the state directory; if the state directory is lost, Crystalline can write `domains_root: ~/Documents/Crystalline` once more, even after you unset it, so run `crystalline config unset domains_root` again in that case. Update the CLI together with the daemon: a 0.36 CLI that adds a domain on its own still puts it under `~/Documents/Crystalline`, also on a fresh 0.37 install. A backup that covers only `~/Documents` (or iCloud's "Desktop & Documents") may not cover a hidden folder in your home, so check that your backup includes `~/.crystalline`. Everything Crystalline derives from it is disposable: the search index lives in the state directory and `crystalline reindex --full` rebuilds it from the files at any time. The config file, the index and the model cache live in the platform config, state and cache directories (`~/.config/crystalline`, `~/.local/state/crystalline` and `~/.cache/crystalline` on Linux and macOS).

## How do I get an older version of a page back?

On a domain connected to GitHub, open the page in Fluid, open History in its details and restore the version you want (see [The history of a page](teams.md#the-history-of-a-page)). A domain that is not connected has no history in Crystalline, so there you need your own backup of the folder.

## Do I need git to share knowledge with a team?

No. Team domains talk to GitHub directly over its API: no git, no gh, no local clones. Members connect once with a browser code and Crystalline handles the rest.
