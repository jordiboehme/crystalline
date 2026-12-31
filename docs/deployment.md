# Deploy Crystalline

Crystalline runs the same way in every scenario: a daemon in the middle keeps one search index in sync with knowledge, and one or more agents connect to it, whether that connection is a local stdio pipe or a network HTTP endpoint. A browser is one more client of that same endpoint, since the daemon serves the web UI itself. The scenarios below are variations on that one architecture.

See [Get started](../README.md#get-started) in the README to install the binary and wire up an agent; this guide covers where the daemon, its knowledge and its index live in each shape.

## Personal workstation

The default shape: install the binary, point one or more agents at `crystalline mcp` over stdio, and the first connection spawns a background daemon that loads the embedding model once and watches every registered domain. Knowledge lives in ordinary local folders, read-write, so capturing what an agent learns as it works is the entire point. See [Get started](../README.md#get-started) in the README for the stdio setup.

That daemon serves the web UI too, however it started: a hand-typed `crystalline serve` and the one an agent's stdio connection spawns behave the same, and both open the HTTP endpoint at `http://localhost:7411` unless it is turned off. So there is nothing to deploy to browse what your agents have learned - open that address, and the first visit to an instance with no accounts yet asks you to create your admin account right there in the browser (see [Web UI from the daemon](#web-ui-from-the-daemon)). `crystalline config set service.http false` closes the endpoint for every daemon that user starts, since the config file is per user rather than per machine, and `CRYSTALLINE_SERVICE_HTTP=false` closes it for the one process it is set on.

```mermaid
flowchart LR
    A1[Agent] -->|stdio| D[Daemon]
    A2[Agent] -->|stdio| D
    B[Browser] -->|HTTP :7411| D
    D --> K[Knowledge files]
    D --> I[Index]
```

### Daemon lifecycle

It does not matter who or where starts the daemon. The first `crystalline mcp` connection spawns it as a fully detached process (its own session, no controlling terminal, stdio closed) that serves the user's state directory and outlives every client that connects to it; later connections and plain CLI verbs attach to the same daemon over its local socket. Stopping it is one command, `crystalline ctl shutdown`, and the next connection simply spawns a fresh one. The one exception is the Claude Desktop only extension on macOS: its daemon runs from inside Claude Desktop's own extension folder, so it is not detached from Desktop and exits on its own five seconds after its last client disconnects (a browser tab on the web UI does not count as a client). Desktop's next session starts a fresh one; a Claude Code session attached to the same daemon keeps it alive for as long as it is connected. The standard extension starts the installed binary, whose daemon is the normal detached one.

A daemon can also end up in a third state: alive and holding the index lock, but answering nothing on its socket. Nobody can attach to it and nobody can take the index from it, so it would block every client until the process died on its own. The next client that connects ends that state instead of waiting it out. It probes the socket for two seconds, and only when nothing answers and the service record names a process that is both alive and identifiably a Crystalline binary does it ask that process to stop, force it if it will not, clean up the record and start a fresh daemon. Anything less than certain about who holds the lock is refused rather than signalled, with an error naming the lock file. `crystalline status` reports the same state read-only as `unresponsive`, and `crystalline doctor --fix` performs the replacement on demand.

Upgrades need no manual restart: attaching is version aware, so the first client built from a newer binary (after a `brew upgrade`, say) asks the older daemon to shut down gracefully and a new daemon starts on the current version. The takeover is one-way - an older client attaches to a newer daemon rather than displacing it back. Agent sessions ride through the swap, because the stdio bridge reconnects when its daemon goes away, replays the MCP handshake and answers any request the restart orphaned with a retryable error instead of silence.

A domain you add to the config file, by hand or with `crystalline domain add`, is served by the running daemon within seconds. No restart is needed. Its folder has to exist: until it does, the daemon looks again every few seconds and writes a warning to its log, at most once an hour. This waiting is only for a domain you add while the daemon runs. A domain whose folder was missing when the daemon started needs a restart once the folder is there. Taking a domain out of the file is not enough to stop it. Use `crystalline domain remove <name>`, or restart the daemon after the edit. Other changes you make in the file, a new path for a domain too, also count from the next start. When the configuration lives in the database (PostgreSQL), the daemon does not look at the file for new domains.

The daemon and your commands should read the same config file. `crystalline status` shows the file the daemon reads as `Config: <path>`. When your command reads another one, `crystalline status` and `crystalline doctor` say so and name both files. This happens when the daemon was started with `crystalline serve --config`, or when `CRYSTALLINE_CONFIG`, or on Linux and macOS `XDG_CONFIG_HOME`, was set where the daemon started and is not set in your shell, or the other way round. The daemon then does not serve a domain that is only in your file, and `crystalline doctor` says that instead of asking you to sync. Decide which file is the right one:

- **The file of your command.** Run `crystalline ctl shutdown` and start the daemon again from this shell.
- **The file of the daemon.** Set or remove the variable in your shell so that both agree, then add the missing domains with `crystalline domain add`.

A command with `--config` or `--db` reads another file on purpose and gets no such line. Inside Claude Desktop on Windows both sides can show the same path and still read two files, because Windows gives the app its own private copy. `crystalline domain list`, `sync` and `domain add` tell you there which domains only the private copy has. See "A second state inside Claude Desktop's package" under [Claude Desktop extension](#claude-desktop-extension-1).

Unregistering a domain stops it being served the moment it happens, whatever became of its index rows: nothing answers for a domain nobody registered, so the knowledge you deliberately removed cannot outrank what you kept. What is left after that is only disk, and the daemon tidies it in the background rather than leaving it there forever. Once an hour it checks every domain its index knows against the current configuration and stamps each one still registered, so it always has evidence of when a domain was last seen; a domain that has gone seven days without being registered has its engram rows collected, and its domain row goes with them so the name is free again. Seven days give a `config.yaml` typo or a machine left off for a week room to recover before anything is dropped, and since nothing is served from those rows regardless, the only thing the wait costs is disk. A domain the sweep cannot be sure about is left alone rather than guessed at: a virtual domain's engrams are its only copy and are never swept away unattended (end one on purpose with `crystalline domain remove <domain> --purge`, which asks first), a domain another instance still holds the host lock of stays that instance's to keep, and a read-only instance collects nothing at all. `crystalline doctor` reports what the sweep would collect and how long each candidate has gone unregistered, and `crystalline doctor --fix` collects them right away, grace period ignored, and also drops the empty domain rows older versions left behind after a removal (an explicit `domain remove` drops its own row at once) - the immediate path for someone who just removed a domain on purpose and does not want to wait the week out.

### Install markers

Each package writes a one-line `install-source` file that tells `crystalline update` how this binary was installed. The marker is read relative to the binary's real path, so a copy of the binary somewhere else does not inherit it. The .deb ships `/usr/lib/crystalline/install-source` with `deb`. The Homebrew formula writes `install-source` with `homebrew` into the formula's `libexec` folder. The MSI installs `install-source` with `msi` beside `crystalline.exe` in `bin\`, in the default folder or a custom one. The container image ships `/usr/local/lib/crystalline/install-source` with `docker`, owned by root and read-only. The tar.gz and zip archives carry no marker, and the Claude Desktop only bundle is known by `CRYSTALLINE_CHANNEL=mcpb`. Only a binary the release workflow built for a tagged release is an official build. Any other build (a `cargo build`, a dry run of the workflow, a distribution package) never replaces itself with `crystalline update now`.

## Updating

Two commands update Crystalline, and they work the same in every shape:

- `crystalline update check` asks GitHub now for the newest stable release. It prints both versions, when the release was published, how this binary was installed, what `update now` would do and the link to the release notes. It asks whether or not the daily check is on. Exit code 0 means up to date, or the newer release is still younger than the release-age gate (the output says when it is offered). 10 means an update is available. 1 means the check failed. `--json` prints the same plan as JSON.
- `crystalline update now` prints the same plan and then does what the install method allows. Exit code 0 means done, or nothing to do. 10 means an update is available but nothing was done. 1 means refused (the reason is printed) or failed.

Only a stable release newer than the running binary is offered: never a pre-release, never a downgrade. A release is offered once it is 24 hours old (`update.min_age_hours`, 0 to 720, or `CRYSTALLINE_UPDATE_MIN_AGE_HOURS`), so a release that is pulled again soon after it came out reaches nobody. `--ignore-age` on either command skips the wait. When GitHub's API does not answer (its rate limit), the age counts from the first time this machine saw the release.

`update now` reads the [install marker](#install-markers) of the binary you run and refuses before it downloads anything when it should not act: on a build that is not official ("not an official release build"), inside an app package such as Claude Desktop's ("run it in a normal terminal"), when the marker and the binary's path disagree (both are named), in a Docker install, in the Claude Desktop-only bundle and when the method cannot be told.

Homebrew and tar.gz installs change installed files, so `update now` asks first (`Update to <version> now? [y/N]`), and `--yes` skips the question. Without `--yes` and without a terminal, as in an agent's shell, it prints the plan, ends with "Nothing was changed. Run crystalline update now --yes to update." and exits with 10. The .deb, MSI and zip are only downloaded and verified, which changes nothing installed, so `update now` does that without a question and then prints the command or the steps that install it. You run those yourself.

Every download is verified before it is used, and a failed check stops the update: the sha256 digest GitHub lists for the file (when the API answered), the file's line in `SHA256SUMS`, and the signatures over `SHA256SUMS`, whose signed comments must name the release being installed: the Ed25519 minisign signature and, from 0.38.0 on, the post-quantum SLH-DSA signature `SHA256SUMS.minisig2`, which is checked whenever the release carries it. On macOS the new binary must also carry Crystalline's code signature, and on a tar.gz install it must print the release's version before it is put in place. A line such as "Verified: the sha256 digest GitHub lists, the minisign signature over SHA256SUMS for v0.34.0, the line in SHA256SUMS." says which checks ran. `update now` refuses a release without a valid signature, so it cannot install anything older than 0.34.0, the first signed release. How to check a download by hand: [Verify a release](security.md#verify-a-release).

Downloads go to `~/.cache/crystalline/updates/<tag>/` on macOS and Linux (`XDG_CACHE_HOME` moves it) and to `%LOCALAPPDATA%\crystalline\updates\<tag>\` on Windows. The folder of the release you install stays until a newer one was downloaded and verified. A lock file in `updates/` keeps two runs apart.

Going back to an older version can take a step first, on a workstation too. 0.42.0, 0.38.1, 0.38.0 and 0.35.0 change the tables of the index. A binary older than one of them refuses an index that it has used, and its own `crystalline reindex --wipe` refuses it as well. The statements for both databases are under "Going back to an older version" in [Run on PostgreSQL](#run-on-postgresql). On a workstation only the part "Going back on Turso" applies, on `index.db` in the state folder.

### Homebrew

`crystalline update now` runs `brew upgrade jordiboehme/tap/crystalline` after you said yes, then reads the version Homebrew installed. It says "upgraded to <version>", or fails with "brew did not upgrade (tap not refreshed?)" when `brew upgrade` ended without a new version: run `brew update` and try again. By hand, run the same `brew upgrade` command. The next `crystalline` command or agent session hands the daemon over to the new version ([Daemon lifecycle](#daemon-lifecycle)).

### .deb

`crystalline update now` downloads and verifies the package and prints how to install it, with the full path of the download folder, for example:

```
Install it with:
  cd /home/ada/.cache/crystalline/updates/v0.34.0
  sudo apt install ./crystalline_0.34.0_amd64.deb
```

It never runs apt. As root the line has no `sudo`. Run as `sudo crystalline update now`, it downloads into a new folder of root's and prints `sudo apt install` with the full path of the package. Upgrading the package restarts the systemd service only if it is running. The service reads its settings from `/etc/default/crystalline`, so its daily check is turned on there, not with `update auto on` ([Linux server with systemd](#linux-server-with-systemd)).

### tar.gz on macOS and Linux

`crystalline update now` downloads and verifies the archive, takes only the `crystalline` binary out of it, checks it (the code signature on macOS, then its version) and puts it in place of the binary you ran. Then the new binary hands the running daemon over to the new version with the same start options (database, config, read-only mode, HTTP address, allowed hosts). An agent session that is connected at that moment waits for the new daemon instead of starting one of its own, and its connection carries on with it. Then the new binary refreshes the installed hooks and skills for user scope and for the project of the current folder. Other projects refresh when a session starts in them. When the daemon read a `CRYSTALLINE_*` variable that this shell does not have, it is left running on the old version and the output says why; run `crystalline status` from a shell that has the variable.

When you cannot write to the binary's folder, `update now` refuses before it downloads anything and names the folder. For a folder of root's (such as `/usr/local/bin` on Linux) it suggests `sudo crystalline update now`. Under `sudo` it downloads into a new folder of root's and replaces only the binary. The daemon is not touched, and the output says to run `crystalline status` as yourself, which hands the daemon over. By hand: take `crystalline` from the newest release's tar.gz and move it over the old binary.

### Windows MSI and zip

On Windows `crystalline update now` runs nothing. It downloads and verifies the .msi or the zip into the download folder (for the zip it also takes `crystalline.exe` out of it), prints the steps with exact paths for Windows PowerShell 5.1 and PowerShell 7, and saves them as `steps.txt` in the same folder, whose path it prints. Every agent session that uses Crystalline holds `crystalline.exe` open, so the steps start with closing them. An agent can run `update now` and show you the steps, and you run them when your sessions are closed.

For the MSI the steps are:

1. Close every agent session that uses Crystalline. When a daemon runs, stop it with `crystalline ctl shutdown`, or the installer may ask for a reboot.
2. Run the installer and wait for it, with the folder of your current install as `APPLICATIONFOLDER`, so a custom folder is kept. `update now` prints the full line, for example `$p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList '/i', '"<download folder>\crystalline-v0.34.0-windows-amd64.msi"', '/passive', '/norestart', 'APPLICATIONFOLDER="C:\Program Files\Crystalline"'; $p.ExitCode`. In the default folder a double click on the .msi works too. Windows asks for administrator rights. The MSI has no Authenticode signature yet, so the prompt names an unknown publisher. The signed `SHA256SUMS` that `update now` checked is what tells you the file is the release.
3. Read the exit code: 0 means installed, 3010 means installed and active after a reboot (reboot first), 1602 means cancelled (for example a no at the administrator prompt; nothing changed), 1618 means another installation is running (wait and run step 2 again). Any other number means it did not install.
4. Start the daemon again as it was started, then run `crystalline status`. The steps say how: the task `\Crystalline\Daemon` (`schtasks.exe /Run /TN '\Crystalline\Daemon'`), the same `crystalline serve` command with the variables it had then, or nothing, because the next agent session starts it.

For the zip the steps do not stop the daemon:

1. Close every agent session that uses Crystalline.
2. Copy the new `crystalline.exe` from the download folder beside the old one, as `crystalline.new.exe`.
3. Rename the old `crystalline.exe` to `crystalline.old.exe` (Windows allows that for an exe in use).
4. Rename `crystalline.new.exe` to `crystalline.exe`. If this fails, the steps say how to put the old one back.
5. Run `crystalline --version`. It must print the new version.
6. Run `crystalline status`. It hands the daemon over to the new version with its start options.

**With the GPU add-on.** When the [GPU add-on](#windows-with-the-gpu-add-on) is installed, `update now` also looks whether the new version has another one. If so, it downloads and verifies it, and both lists of steps get one more step before the daemon is used again: `crystalline gpu install --from <download folder>\crystalline-gpu-v<version>-windows-amd64.zip`. If the add-on did not change, it stays as it is and there is no such step. When you update by hand, with the MSI or the zip from the release page, look at `crystalline status` afterwards. If it says `gpu add-on is for another version`, run `crystalline gpu install`. Until then the models run on the CPU.

Run the steps one at a time and stop at the first error. The copy comes first, so a step that fails never leaves the folder without its exe. The next `update now` and `crystalline doctor` remove a `crystalline.old.exe` that is no longer in use.

### Docker

The image has its update check off, and `update now` refuses ("a Docker install; pull the new image"). Pull the new image and recreate the container, for example `docker compose pull && docker compose up -d`. See [Run in a container](#run-in-a-container).

### Claude Desktop extension

The standard extension starts the `crystalline` you installed, so update that one with the method above. Claude Desktop then offers the new extension in an update dialog ([Claude Desktop setup](setup/claude-desktop.md#updating)). The Claude Desktop-only bundle carries its own Crystalline: its update check is off and `update now` refuses. Download the newer `crystalline-claude-desktop-only-v<version>-macos.mcpb` from the releases page and open it, so it installs over the old one.

### A binary you built yourself

A binary from `cargo build`, `cargo install` or a distribution package is not an official build, so `update now` refuses and never replaces it. Build the new version the same way. `update check` still tells you whether a newer release exists.

### The daily update check

The daily check is off by default. Turn it on with `crystalline update auto on` (it prints "Update check on. Turn it off with: crystalline update auto off") and off with `crystalline update auto off`. Both set `update.check`, the same as `crystalline config set update.check true`; the variable is `CRYSTALLINE_UPDATE_CHECK`. The key is an operator setting, so an agent cannot switch it with the `configure` tool. `crystalline install` in a terminal asks once per machine:

```
Check once a day for a newer Crystalline? Nothing is installed without you. [y/N]
```

Yes turns the check on. No, Enter or Ctrl-C leave it off and print "Daily update check: off (`crystalline update auto on` turns it on).". It never asks when `update.check` or `CRYSTALLINE_UPDATE_CHECK` is set already, with `--json`, on a build `update now` does not act on, when the check is kept off (see below) or when a session start refreshes an install. An install without a terminal prints only that second line, once per machine.

Once a day (after a failed check, after four hours) Crystalline asks GitHub for the newest release, with no token and the User-Agent `crystalline/<version>`. GitHub sees your address and the version, nothing else; the details are in [Outbound connections](security.md#outbound-connections). The check never makes the daemon's start or its requests wait. The check only looks: it installs nothing. With the check off the daemon makes no request; `update check` and `update now` still ask when you run them.

The check stays off, whatever `update.check` says, when `NO_UPDATE_NOTIFIER` or `CI` is set to a value in the daemon's environment, in a Docker install and in the Claude Desktop-only bundle. A systemd service reads its settings from `/etc/default/crystalline`: add `CRYSTALLINE_UPDATE_CHECK=true` there and restart the service. `crystalline update auto on` says so on a machine with the .deb and its unit.

An admin sees the state of the check in Fluid, on the General page of the Administration area (Updates): on, with when it last ran and what it found, or off and why, with what to do instead (the command to turn it on, `/etc/default/crystalline` for a .deb install, pulling the new image for Docker). The page only shows the state; the check is turned on or off on the server.

When a check finds a newer release that passed the age gate, it shows in these places:

- `crystalline status` and `crystalline doctor` show how this binary was installed, whether it is an official build and what the last check found, for example "update check on; Crystalline 0.35.0 is available (this is 0.34.0); run: crystalline update now". With the check off they say "update check off" and why.
- After most commands at a terminal, one line on stderr, at most once a day per version: "Crystalline 0.35.0 is available (this is 0.34.0). Update with: crystalline update now". It never shows with `--json`, when stderr is not a terminal, or after `status`, `doctor`, `update`, `install` and the commands that programs and hooks run.
- At the start of an agent session, the routing block that the session-start hook from `crystalline install` delivers carries one short block, at most once a day per version. Never in a subagent, never on a resumed, cleared or compacted session, and only for an install `update now` acts on:

  ```
  Crystalline 0.35.0 is available (this is 0.34.0, homebrew). Notes: https://github.com/jordiboehme/crystalline/releases/tag/v0.35.0
  Tell the user once. If they want it: run crystalline update now --yes. No user here: do nothing.
  ```

  The last line names what to run for the install method: `update now --yes` for Homebrew and tar.gz, `update now` and the apt command it prints for the .deb, `update now` and the steps it prints for the MSI and the zip. The block reads only the cached result: no network, no daemon call, no wait.
- In Fluid, an admin sees a small note in the avatar menu ([Web UI from the daemon](#web-ui-from-the-daemon)) and the release, its notes and the command on the General page of the Administration area. Nobody else sees them.

```mermaid
flowchart LR
    D[Daemon, check on] -->|once a day, no token| G[GitHub releases API]
    D --> C[update-check.json]
    C --> S[status and doctor]
    C --> H[stderr hint]
    C --> B[Session-start block]
    D -->|admins only| F[Fluid note]
    P[Person or agent] -->|crystalline update now| V[Download, verify, act per method]
```

## Claude Desktop extension

The standard extension (macOS and Windows) carries no Crystalline. `crystalline install claude-desktop` builds it on your machine, saves it as `crystalline.mcpb` in Crystalline's state folder and opens it in Claude Desktop. The release does not carry it. The command pins the path of the first crystalline on `PATH` (or its own, when `PATH` has none) in `CRYSTALLINE_BINARY`. The extension is a small Node launcher that Claude Desktop runs with its own Node. It tries the pinned binary first and falls back to a search (Homebrew's two folders, then `PATH` on macOS; `Program Files`, then `PATH` on Windows). It checks that it is 0.24.0 or newer and relays stdio to `crystalline mcp`, which lands on the same daemon as the personal workstation shape. So a Desktop user keeps one Crystalline up to date, the same one Claude Code and the CLI use. After an upgrade, the first `crystalline mcp` the older extension starts builds the extension again at its own version and opens it, so Claude Desktop shows an update dialog. It does this once per version and only when `crystalline install claude-desktop` ran once (its record in the state folder), with a lock so that only one offer runs at a time. On Windows the bridge inside Claude Desktop's package writes nothing: it sends `desktop_offer` to the daemon outside the package, which offers it when it runs the same version, and the bridge does not wait for the answer. Declined, or no dialog: run `crystalline install claude-desktop`. Without a usable binary the launcher answers by itself: one `status` tool, and instructions that tell the model (and through it the user) what to install. Someone who uses only Claude Desktop on a Mac, and neither Claude Code nor the `crystalline` command, can take `crystalline-claude-desktop-only-v<version>-macos.mcpb` instead. It carries a universal binary and keeps the 0.18.2 behaviour: its daemon stays attached to Desktop and exits five seconds after Desktop quits. Both bundles take no configuration and start with no domains. The daemon opens the web UI at `http://localhost:7411` by default, so the extension is also how a Desktop user gets the browser half (`service.http: false`, or `CRYSTALLINE_SERVICE_HTTP=false`, turns it off). The agent creates a domain whenever it needs somewhere to capture knowledge, with the `add_domain` tool - a folder of markdown files under the hidden `~/.crystalline` folder (the default domains root, overridable with `domains_root` or `CRYSTALLINE_DOMAINS_ROOT`), a database-backed virtual domain or a GitHub team domain. Onboarding is automatic, and the same command saves the `crystalline-intelligence` skill as a zip in Downloads, which adds capture and collaboration best practices as an uploadable skill (see [Skills](learning-loop.md#skills)).

**On Windows the process inside Desktop is only a bridge.** Claude Desktop is an MSIX app, and a process it starts can run inside its package, where new files under `AppData` are written to a hidden copy that only the app sees and the process ends when the app ends. So `crystalline mcp` inside the package never hosts a daemon, never takes one over and never runs the knowledge stack itself, and it writes nothing under `AppData`. The same holds since 0.30.0 for every `crystalline` command that runs inside Claude Desktop, such as one from Claude Code's shell or a Claude Code hook there: it sends its writes to the daemon (`domain add`, `config set` and every data command among them) or refuses, and it never opens an index of its own, not even for a read. Without a daemon such a command runs the task like the bridge does, and when no daemon comes up it says why and names a terminal outside Claude Desktop. `crystalline serve` does not run inside the package at all, and the terminal setup steps (`connect`, `disconnect`, `install`, `uninstall`, `daemon-task register`, `doctor --fix`, `doctor --discard-rename`, `users`, `kept drop`, `model download`, `gpu install`, `gpu remove`, `gpu retry`) refuse there and name the terminal. Only the per-session hook files under `hooks\` are still written there; the daemon's own `hooks\maintenance.json` is not, and the Stop hook sends its stamps to the daemon instead. The reason: Windows keeps every new file such a process creates under `AppData` in the package's private copy, and our saves always create a new file, so a write from inside would build a second state the daemon never sees. The bridge finds the daemon by its pipe first (never by `service.json` alone), resolves the state folder from the known folder rather than an `APPDATA` the package may have changed, and when no daemon answers runs the Windows task `\Crystalline\Daemon` and waits up to 15 seconds. The MSI registers that task for the Users group: it starts `crystalline serve --daemon --from-task` at every sign-in, outside any package, with no time limit. A daemon the task starts reads the system environment, not your shell's. So a variable such as `CRYSTALLINE_CONFIG` or `CRYSTALLINE_SERVICE_HTTP` that you set only in a terminal does not reach it. Outside Claude Desktop the task stands in for a daemon only when no such variable is set; otherwise the client starts the daemon itself. When the running daemon serves another config file or HTTP address than your shell would, `crystalline status` and `crystalline doctor` name the variable. When no variable explains another config file, they name both files instead (see [Daemon lifecycle](#daemon-lifecycle)). With a variable the line on Windows reads "The daemon serves <its value>, not <this shell's value> from <VARIABLE>: a daemon the sign-in task started reads the system environment. Set <VARIABLE> as a user environment variable, or stop the daemon (`crystalline ctl shutdown`) and start it from this shell." On macOS and Linux there is no sign-in task, so the line reads "The daemon serves <its value>, not <this shell's value> from <VARIABLE>: the daemon was started without this shell's environment. Stop it (`crystalline ctl shutdown`) and start it from this shell, or set <VARIABLE> where it starts." The daemon stops cleanly on sign-out and on shutdown. When Crystalline is removed, the MSI ends every running Crystalline task, the machine task and each per-user task, with `schtasks /End`. From 0.24.2 on that includes the removal of the old version during an update. The update from 0.24.1 has no such step and relies on Restart Manager. That stops a daemon hard, without its clean shutdown, and it reaches only a daemon a task started. A daemon started another way in another user's session is left to Windows' Restart Manager, which may ask for a restart. After the upgrade, Claude Desktop's next request starts the task again, and so does the next sign-in. `crystalline doctor` checks the task. When it is missing, `crystalline doctor --fix` registers one for the current user, but only for the crystalline the MSI installed in its default folder, `Program Files\Crystalline\bin`. For a copy anywhere else it reports the task and registers none. Install the MSI, or run it again, to get the task. The task `crystalline doctor --fix` registers for the current user is named `\Crystalline Daemon for <name> (<SID>)`, so two accounts with the same user name never share one. A task with the name 0.24.0 gave it, `\Crystalline Daemon for <name>`, still works. `crystalline doctor` points it out, and `crystalline doctor --fix` and `crystalline daemon-task register` move it to the new name. When the machine task `\Crystalline\Daemon` works, `--fix` only removes the old task, because every bridge finds the machine task first. A task under the old name that belongs to another account is left alone. When the machine-wide task is broken, `--fix` asks for an administrator instead of fixing it. For details, run `crystalline doctor`. A daemon older than the installed binary is used as it is. Run `crystalline status` in a terminal outside Claude Desktop to replace it.

```mermaid
flowchart LR
    I[crystalline install claude-desktop] -->|builds and opens| CD[Claude Desktop]
    CD -->|runs with its Node| S[Launcher shim.js]
    S -->|stdio| M[crystalline mcp, pinned or found]
    M -->|pipe first| D[Daemon outside the package]
    M -.->|Windows, no daemon| T[Task Crystalline Daemon]
    T -->|at sign-in or on demand| D
    M -.->|newer than the extension, once per version| U[Update offer: build and open]
    D -.->|desktop_offer, Windows package| U
    U -->|update dialog| CD
    A[Agent] -->|add_domain| D
    D --> K[Domains under ~/.crystalline]
    B[Browser] -->|HTTP :7411| D
```

**A second state inside Claude Desktop's package.** Up to 0.23.1 the extension carried its own binary, and before 0.30.0 every `crystalline` command that ran inside Claude Desktop (Claude Code's shell and hooks there) wrote its state itself. On Windows either could leave a second state inside Claude Desktop's package. Its symptom: searches find no domains, or fewer, while the routing block at session start lists them. `crystalline doctor` and `crystalline status` report it and name the domains it registers that the daemon does not serve, and the bridge tells the agent about it at the start of a session. A folder there that is only another name for the real state folder (the same `config.yaml`) is not reported, and one that shares any state file with it is never merged. `crystalline doctor --fix --merge-desktop-state`, run with Claude Desktop closed, merges it: the union of both domain lists and the database-backed domains that exist only there. It also takes over the `github` settings, such as `github.enabled`, that only Claude Desktop's config had, and names each one. A setting this machine already has is never changed. It never overwrites or deletes anything, and it renames the folder to `crystalline.merged-<date>` only when everything was merged.

## Team server

For a team, run the GHCR image (see [Run in a container](#run-in-a-container)) via `examples/docker/compose.yaml`: the image's `CRYSTALLINE_SERVICE_HTTP=0.0.0.0:7411` default has the daemon listening on the network already, and every agent on the network reaches it over streamable HTTP instead of stdio. Knowledge is bind-mounted from the host so it stays exactly the same markdown files, a `/data` volume holds the disposable index, and the slim `latest` image downloads the model into that same volume once (pick `with-model` instead to skip the download). The compose file sets `CRYSTALLINE_AUTH_MCP=true`, so each agent signs in with a personal MCP token (see [An account per agent](#an-account-per-agent)), and a scheduled reflect or evolve runner with the token of an agent of the loops (see [Agents of the loops](#agents-of-the-loops)). Since 0.40.0 that is also what an unset `auth.mcp` gives on `0.0.0.0`; only `CRYSTALLINE_AUTH_MCP=false` serves anyone who reaches the port with no sign-in. Agents that reach the daemon by a hostname rather than `localhost` need that host in `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` (the daemon validates the `Host` header against DNS rebinding, which is not access control; see [Configure through environment variables](#configure-through-environment-variables)). The MCP transport caps a request body at 15 MiB, room for a 10 MiB file an agent uploads as base64 (13,981,016 bytes) plus the JSON-RPC envelope; the JSON API applies 10 MiB to everything but its two archive-upload routes, so a text write between 10 and 15 MiB is served by MCP and refused by the browser route, and a body past 15 MiB is refused with `413 Payload Too Large` before any tool runs; an operator meets this through a proxy first, which is why anything in front of the port needs its own body limit raised to match (see [Team server with Fluid](#team-server-with-fluid)). See [Run in a container](#run-in-a-container) for the compose file and image tags.

```mermaid
flowchart LR
    A1[Agent] -->|HTTP :7411| D[Daemon]
    A2[Agent] -->|HTTP :7411| D
    D -->|bind mount| K[Knowledge files]
    D -->|volume| I[Index]
```

### An account per agent

An agent that runs on another machine does not need a password, because it never signs in to the web UI. Give it its own account with no password and one personal MCP token, in one step. This is for an agent that works with people or on its own, at any time. A scheduled reflect or evolve runner gets an agent of the loops instead, which works only during a run (see [Agents of the loops](#agents-of-the-loops)).

```bash
crystalline users add agent-build --role editor --mcp-token build
```

The command creates the account `agent-build` and prints the token once. Add `--json` to get `name`, `role`, `id`, `token` and `label` as one object for a script. `--mcp-token` and `--password-stdin` cannot be used together, and a name that already exists is refused: a token for an existing account is `crystalline users mcp-token <name>`. The account is created with the role you give (viewer if you give none), so an agent that writes needs `--role editor`. Password sign-in never works for it, and `crystalline users list` shows it as "active, no password". You can still list, rotate and revoke its tokens with `crystalline users mcp-token`, change its role with `users role`, set what it may write with `users writes` and turn it off with `users disable`.

An account can also carry a write list: the domains it may write to. Every other domain is read-only for that account, while it still reads every domain it can see. An entry is a domain name (`agents-bot`) or a name prefix ending in `*` (`agents-*`). Without a list nothing changes. A list only lowers rights: a domain on the list still needs the role and, for a private domain, the membership. A read-only domain stays read-only for everybody. An admin sets the list with `crystalline users writes`, on the account's page in Fluid (Administration, Users), or with `PUT /api/v1/users/<name>/writes` and the whole list as `{"writes": ["agents-*"]}` (`null` removes it). All three accept the same entries.

A worked example: every agent gets its own domain, reads all company knowledge and writes only its own domain.

```bash
crystalline domain init /srv/knowledge/agents-bot --name agents-bot
crystalline domain add agents-bot /srv/knowledge/agents-bot
crystalline users add bot --mcp-token bot --role editor --writes agents-bot
```

`crystalline users writes bot agents-bot,agents-shared` replaces the list, `crystalline users writes bot` prints it, and `crystalline users writes bot --clear` removes it. `crystalline users list` shows each account's list. An entry that names no registered domain is accepted with a warning, since the domain may be created later. A domain rename updates the entries that name the domain exactly; an entry with `*` stays as it is.

What the agent sees: its routing block marks every other domain "(read-only)", and a domain row in `list_domains` carries `read_only: true` for it. A write to any other domain, `eng` for example, is refused with "'eng' is not on the write list of 'bot'; an instance admin changes it with crystalline users writes".

On the agent's machine, set the server and the token and nothing else:

```bash
export CRYSTALLINE_REMOTE_URL=https://crystalline.example.com
export CRYSTALLINE_REMOTE_TOKEN=cmt_...
```

See [A local Crystalline with domains from shared servers](#a-local-crystalline-with-domains-from-shared-servers) for what that offers the agent.

## Web UI from the daemon

The daemon serves Fluid itself, and it does so by default. The browser UI is built into the binary and the HTTP endpoint opens at `127.0.0.1:7411` unless something turns it off, so one process on one port answers both the agents that speak MCP and the people who want to read what those agents learned: point a browser at `http://localhost:7411` and the app is there, with no second container, no static bundle to deploy and no version to keep in step. `service.http: <host:port>` (or `CRYSTALLINE_SERVICE_HTTP`) moves the endpoint somewhere else and `service.http: false` closes it - that is the machine's answer, read by every daemon on it however it was started. `serve --http <host:port>` and `serve --http off` are the one-invocation override: a daemon whose flag disagrees with the configured value says so out loud at startup (see [Linux server with systemd](#linux-server-with-systemd)). It is the same UI the compose variant below runs - domains down the side, an engram with its frontmatter, observations, relations, backlinks and neighborhood graph, faceted search and Cmd+K to jump anywhere - served straight from the daemon that holds the index.

Agents hand people links into it. Every read, write, edit and move an agent makes over MCP comes back with `web_url`, the engram's page, and a list result comes back with one `web_url_template` to fill in; a URL may end in `#` and a heading's slug to open the page scrolled to that section, and the link symbol beside every heading copies exactly that URL. The link is the same for everybody on a shared instance and carries no token: on a default install it opens the login screen first and lands on the page after sign-in, and with `auth.anonymous` on it opens directly. Where the daemon cannot work out the address people reach it at - behind a proxy that rewrites the `Host`, inside a container, or with the UI served by a separate Fluid deployment - `service.public_url` names it (see [Configure through environment variables](#configure-through-environment-variables)), path included when the UI is served under one (see [Under a path](#under-a-path)).

```mermaid
flowchart LR
    B[Browser] -->|HTTP :7411| D[Daemon]
    A[Agent] -->|MCP over HTTP :7411| D
    D --> K[Knowledge files]
    D --> I[Index]
```

The web UI and the JSON API are both on by default wherever the HTTP endpoint is on, so there is nothing to enable. Two settings turn them off: `service.ui: false` (or `CRYSTALLINE_SERVICE_UI=false`) serves the API and MCP without the UI, which is the shape a separate Fluid deployment fronts, and `service.api: false` leaves MCP and `GET /health` alone on the port and takes the UI down with it, since a UI without its API is a shell that can only render a login error. Both are read once when the HTTP surface starts, like `service.read_only`, so changing one needs a daemon restart, and the line the daemon prints on start names which of the two is off.

Accounts work exactly as in [Team server with Fluid](#team-server-with-fluid), because it is the same API behind the same UI: nothing is readable until an account exists. The browser is where that first account is normally made. A daemon that has no accounts yet greets the first visit with a create-first-admin form instead of a login form: fill in a name and a password of at least 12 characters, and you are that instance's admin and signed in already. There is no second chance for a passer-by, because once any account exists the endpoint behind that form is gone for good and answers `410 Gone` to everyone, forever. `crystalline users add ada --role admin` does the same job from a terminal (it prompts for a password, or `--password-stdin` reads it from a pipe) and stays the scripted and recovery path; it writes the accounts database directly, so a running daemon picks the new account up on its next lookup with nothing to restart. One platform is the exception: on Windows the accounts database cannot be shared between two processes (the database engine has no cross-process coordination there yet), so `crystalline users` has to wait until the daemon is stopped, and the browser is the way to manage accounts while it serves. The static shell is served to anyone who connects, exactly as nginx serves it in the compose variant; every byte of knowledge still comes through the JSON API, which answers `401` to a request that carries no identity.

Who may fill that form in is decided by the connection itself, never by anything a request can claim. A caller on the machine that serves the instance is trusted on the strength of its loopback peer address and is asked for nothing more. A bind anyone else can reach cannot be, so a `serve` that binds anything but loopback (`0.0.0.0`, a LAN address, the container default) mints a one-time setup token for that process and prints it as it starts, on the same startup banner as the rest of its startup lines, for as long as the instance has no account yet. Read it wherever that banner goes: the terminal for a `serve` you typed, `docker logs` for a container and `journalctl -u crystalline` under systemd (both of those run `serve` in the foreground and collect what it prints), or the daemon log for a daemon running in the background. To choose the token yourself, set `CRYSTALLINE_SETUP_TOKEN` (or `CRYSTALLINE_SETUP_TOKEN_FILE` for a Docker secret) to at least 32 characters; the daemon then prints only which variable it uses. The form asks for the token only when the server says it is required, so a loopback user never sees the field, and a remote one pastes in the printed value. The token belongs to that one serve process: restart the daemon and the next one prints a fresh token, unless you set one with `CRYSTALLINE_SETUP_TOKEN`. That lasts until the first admin exists. After that the form is gone for good, so there is nothing left for a token to open and a restart prints none.

The same rule has a caveat worth knowing before a proxy goes in front. A request carrying `X-Forwarded-For`, `Forwarded` or the other forwarding headers is never counted as local, even when the proxy that sent it runs on this very machine, since a loopback peer with proxy headers is a reverse proxy relaying somebody remote. So the wizard behind a proxy asks for a token, and a daemon bound to loopback has none to give. Create the first admin before you put a proxy in front of the daemon, or bind a network address so that `serve` prints a token to paste.

The `Host` allow-list guards the JSON API as well as the MCP endpoint, so the name people open the UI at needs an entry in it, just like the name agents use. `http://localhost:7411` works with nothing configured. To open `http://server.lan:7411`, put `server.lan` in `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` (see [Configure through environment variables](#configure-through-environment-variables)); the host of `service.public_url` is allowed without an entry. Without it the page loads, but every API call is answered `403` with a detail that names the setting. The check stops a web page that points its own name at your machine (DNS rebinding) from using the API, for example to create the first admin on an instance that has no account yet. The GitHub App's webhook is not checked, because each delivery carries a signature a web page cannot make.

Serve it over TLS anywhere but localhost. The session cookie is marked `Secure` for any browser `Host` that is not loopback, so a browser on a plain `http://team.lan` is handed a cookie it refuses to store and signing in never sticks. Put a TLS terminator in front of the daemon ([TLS in front of the daemon](#tls-in-front-of-the-daemon) has a Caddy example); it has to forward the `Host` header verbatim, leave `Origin` alone, pass WebSocket upgrades through for `/api/v1/collab/` or the editor runs solo-only, and accept a request body at least as large as the daemon does - an nginx terminator here carries the same 1 MiB default as the compose config and needs the same `client_max_body_size` raised to match, 10 MiB for the API in general, 15 MiB for the MCP endpoint and the remote tool route (`/api/v1/ctl`), which both carry a file an agent uploads as base64, 64 MiB for the two archive paths (`/api/v1/domains/*/archive/preview` and `.../import`), which carry a whole domain rather than one document, and 25 MiB for the GitHub App's webhook (`/api/v1/github/webhook`), the most GitHub sends in one delivery. [Team server with Fluid](#team-server-with-fluid) spells out the full proxy requirements, and they are the same here.

The web UI keeps one stream open per browser, `GET /api/v1/events`, a server-sent event stream that tells the page what changed so it refetches in place. All tabs of a browser share that one stream, so any number of tabs work over plain HTTP/1.1, where a browser allows only six connections per host; an HTTP/2 proxy (Caddy, or nginx with `http2` on a TLS listener) lifts that per-host limit altogether. A reverse proxy in front of the daemon must not buffer the stream, or the page hears nothing until the buffer fills. The daemon sends `X-Accel-Buffering: no` on the response, which a default nginx honors in proxy mode; add `proxy_buffering off;` to the `location /api/` block all the same, for a configuration that strips upstream headers. Caddy flushes `text/event-stream` responses as they arrive; `flush_interval -1` inside `reverse_proxy { ... }` is the same safeguard there. The stream starts with a comment (`: open`) that is sent with the headers, so a proxy or a dev server that holds the headers back until the first body bytes still opens it at once. It then carries a comment every fifteen seconds, so a read timeout of a minute or more never cuts it (the bundled template's `proxy_read_timeout 120s` is fine).

Read-only and anonymous serving need no extra parts either. `--read-only` refuses every write inside the API while the UI, which is GETs, is served in full and renders itself read-only from its own capability probe; `auth.anonymous: true` answers identityless requests at viewer level. The two together are the published archive anyone who can reach the port may browse without signing in at all, with no nginx anywhere in it (see [Read-only deployments](#read-only-deployments)).

With `update.check` on, an admin sees a small chip in the avatar menu when the server found a newer stable release, for example "0.35.0 available". It opens a note with both versions, the release notes and the command to run on the server, `crystalline update now`. Editors, viewers, anonymous readers and agent tokens never see it. The update check runs on the server, never in the browser, and the note is read with the same probe the page already makes. Fluid does not update anything itself.

A binary built without the bundle says so rather than pretending: the startup line reads `web UI not built into this binary`, and a navigation gets a `503` page naming `pnpm --dir fluid build` while the JSON API and MCP carry on unaffected. That is the state of a clone built without node, or of a `--no-default-features` build; every release binary carries the bundle, and so does the container image, which repackages the same binary. One combination is unsupported on such a build: OAuth for MCP clients needs the consent page, which lives in the bundle, so set `auth.oauth: false` there. It is otherwise derived on wherever `auth.mcp` is on and `service.ui` has not been turned off, and a start in that state prints a warning naming the key - nothing is granted, but a client that tries to connect is sent to a consent page that is not there.

## Team server with Fluid

The scale-out variant. The daemon serves the UI itself now ([Web UI from the daemon](#web-ui-from-the-daemon)), so reach for this shape when the front door deserves a tier of its own: nginx replicas that scale independently of the daemon, gzip on the wire, one obvious place to terminate TLS, and an upgrade decoupling where the UI image can move ahead of the daemon (which is why Fluid tells a browser when the two versions have drifted apart). It is the team server with a browser tier in front of it. `deploy/fluid/docker-compose.yml` runs two containers on one network: the same Crystalline daemon as above, and Fluid, the web UI, as an nginx image (`ghcr.io/jordiboehme/crystalline-fluid`) that serves a static bundle on port 80 and forwards `/api/` to the daemon. Agents keep reading and writing over MCP, each signing in with its own token (the compose file sets `CRYSTALLINE_AUTH_MCP=true`, see [An account per agent](#an-account-per-agent)); people get the same knowledge as pages they can browse, search, link to and read side by side with what an agent was taught. Crystalline stores what was learned; Fluid is where you think with it.

```mermaid
flowchart LR
    B[Browser] -->|HTTP :80| F[Fluid, nginx]
    F --> S[Static bundle]
    F -->|/api to crystalline:7411| D[Daemon]
    A[Agent] -->|MCP over HTTP| D
    D -->|bind mount| K[Knowledge files]
    D -->|volume| I[Index]
```

Fluid forwards the browser's `Host` to the daemon, and the daemon answers the JSON API only for a `Host` on its allow-list (see [Web UI from the daemon](#web-ui-from-the-daemon)). `http://localhost` works as it is. Any other name people open Fluid at, a LAN name or a public host name, goes into `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` on the crystalline service, or into `CRYSTALLINE_SERVICE_PUBLIC_URL`, whose host is always allowed. The image also refuses to be framed by another site: every app route, the OAuth consent page included, carries `Content-Security-Policy: frame-ancestors 'none'` and `X-Frame-Options: DENY`, as the daemon's own UI does.

The bundled nginx config carries its own dedicated location for the collab WebSocket, `/api/v1/collab/`, with the Upgrade and Connection headers the plain `/api/` block does not send. Anyone who replaces the Fluid image's nginx config with their own has to carry that block over, or the upgrade never reaches the daemon and the editor runs solo-only with nothing on screen to explain why. The config also raises `client_max_body_size` to 10 MiB to match the daemon's own limit, and a replacement config that leaves nginx's 1 MiB default in place turns every save and every archive import of a larger engram into a proxy refusal. The archive routes get a second, larger directive of their own, in a regex location matching `^/api/v1/domains/[^/]+/archive`: a domain export is re-imported as one zip with its `assets/` attachments inside it, so those two paths accept 64 MiB where everything else keeps 10 MiB, exactly as the daemon does. A replacement config that carries the server-level directive over but not that location refuses an archive the same deployment produced, which reads on screen like a Fluid bug rather than a proxy one. The remote tool route gets an exact location too, `= /api/v1/ctl` with 15 MiB: a file an agent on a connected machine uploads travels as base64 in that body (13,981,016 bytes for a 10 MiB file), and the daemon takes 15 MiB on that route. A replacement config without it refuses a full-size upload with a proxy error the agent cannot read. That location also waits 180 s for the daemon, longer than the 120 s a connected machine waits for a forwarded call: a shorter proxy timeout cuts off a slow upload. The GitHub App's webhook gets an exact location of its own too, `= /api/v1/github/webhook` with 25 MiB, the most GitHub sends in one delivery and what the daemon takes on that route. A replacement config without it refuses a large delivery, and the access change it carried then waits for the five minute cache. The same template turns proxy buffering off in its `/api/` location, for the change stream the web UI keeps open (see [Web UI from the daemon](#web-ui-from-the-daemon)); a replacement config that leaves buffering on gives a page that never follows a change.

Nothing is readable until an account exists: the JSON API answers `401` to a request that carries no identity. Creating the first admin is the one bootstrap step, and there are three ways to take it. From the host, `users add` writes the accounts database directly (never through the daemon), so a running instance picks the new account up on its next lookup with nothing to restart:

```sh
docker compose -f deploy/fluid/docker-compose.yml up -d

printf '%s' 'the-password' | docker compose -f deploy/fluid/docker-compose.yml \
  exec -T crystalline crystalline users add ada --role admin --password-stdin
```

Or mount the password as a file and pass `--password-file /run/secrets/<name>` instead of `--password-stdin`; one trailing line break is dropped.

Or let the daemon create it at its first start, from the environment. Set `CRYSTALLINE_ADMIN_NAME` and `CRYSTALLINE_ADMIN_PASSWORD_FILE` on the crystalline service, and mount the password as a Docker secret:

```yaml
services:
  crystalline:
    environment:
      CRYSTALLINE_ADMIN_NAME: ada
      CRYSTALLINE_ADMIN_PASSWORD_FILE: /run/secrets/crystalline_admin_password
      CRYSTALLINE_GITHUB_TOKEN_FILE: /run/secrets/crystalline_github_token
      CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE: /run/secrets/crystalline_oidc_secret
    secrets:
      - crystalline_admin_password
      - crystalline_github_token
      - crystalline_oidc_secret

secrets:
  crystalline_admin_password:
    file: ./admin-password.txt
  crystalline_github_token:
    file: ./github-token.txt
  crystalline_oidc_secret:
    file: ./oidc-client-secret.txt
```

The admin is created at a start only while no account exists. A later start never changes it, and it never brings back an admin you deleted. Once it exists the browser form asks for nothing, because the instance has an account, and the daemon prints no setup token. The plain `CRYSTALLINE_ADMIN_PASSWORD` works too, but it shows up in `docker inspect`, so use the file form. A file loses one trailing line break and nothing else. If the name or the password is missing, or the file cannot be read, or the password is empty, the first start stops with a message that names the variable. A password shorter than 12 characters still makes the admin, and the log warns about it; change it with `crystalline users passwd`. It also stops when a variable and its file form are both set, and when the store refuses the name (for example a name with a space in it); the message names the variable and the reason. When an account exists already, the variables are ignored, and a password variable that is still set logs one warning per start so you can remove it.

The GitHub token and the OIDC client secret lines are only needed when you use team domains or single sign-on; leave out what you do not use.

Or take it in the browser instead: open Fluid and an instance with no accounts renders the create-first-admin form ([Web UI from the daemon](#web-ui-from-the-daemon)). The daemon binds `0.0.0.0` inside its container, so that form asks for the one-time setup token the daemon printed when it started, and `docker compose -f deploy/fluid/docker-compose.yml logs crystalline` is where to read it (a restarted daemon prints a new one, until the admin exists and none is printed again). Every route mints the same admin, and each one closes the form for good.

Restart the daemon after upgrading the binary, before editing accounts, so both sides open the accounts database the same way. A container upgrade recreates the container and has this covered already; a native install upgraded underneath a daemon that keeps running does not.

`-T` because `--password-stdin` reads a pipe and compose would otherwise allocate a terminal there is nothing to read from. Everyone else is `--role viewer` or `--role editor`. Two other identity modes need no accounts at all: `CRYSTALLINE_AUTH_ANONYMOUS=true` serves an identityless request at viewer level, which together with `--read-only` is a published archive anyone who can reach it may browse, and `CRYSTALLINE_AUTH_TRUSTED_HEADER=remote-user` takes the already-authenticated user from a header an SSO proxy sets, creating that account at viewer role the first time it is seen. The trusted header is only safe when the proxy sets it itself and strips whatever a client sent, which means that proxy has to sit in front of Fluid rather than behind it: nginx forwards client headers untouched. A proxy that speaks the standard forward-auth quartet has `CRYSTALLINE_AUTH_PROXY_HEADERS=true` instead, on the same terms and with the same warning: see [Proxy forward auth](#proxy-forward-auth). Provisioning is capped by `auth.max_users`, default 100; existing accounts always resolve, and `crystalline users` is never capped.

Those three modes are about the people using Fluid. The agents connecting over HTTP MCP are governed separately, by `auth.mcp`, which is its own scenario with its own token-issuance story and its own consequences for what an authenticated agent may see: see [Authenticated agents](#authenticated-agents).

An admin can also manage domains from Fluid itself: create local, virtual or GitHub team domains, connect GitHub under Administration > GitHub connection in the avatar menu, and download or import a domain as a zip archive. Download archive and Import archive on the domain page are the plain backup and restore story - the zip holds the domain's markdown files (MANIFEST included) and imports through the normal write path, so the index stays in sync.

Serve it over TLS anywhere but localhost. The session cookie is marked `Secure` for any browser `Host` that is not loopback, and for any request a proxy in front reports as `https`, so a browser on a plain `http://team.lan` is handed a cookie it refuses to store and signing in never sticks. Put a TLS terminator in front of the Fluid container (see [TLS in front of the daemon](#tls-in-front-of-the-daemon)) and the same deployment works unchanged: Fluid passes an existing `X-Forwarded-Proto` through rather than overwriting it with its own hop.

Any proxy in front of the daemon's HTTP endpoint needs WebSocket upgrade pass-through for `/api/v1/collab/` as well as plain HTTP forwarding: nginx needs `proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection "upgrade";` (the bundled `nginx.conf.template` carries the full block). The Origin header must reach the daemon unmodified, and the Host header must stay the browser-facing host rather than being rewritten to an internal name - the server's same-host Origin check compares the two, and a proxy that breaks either the upgrade or that comparison gets a `403 Forbidden` whose detail names Origin, not the proxy, which is the tell for diagnosing it. Forward the Host header verbatim: in nginx that is `proxy_set_header Host $http_host;` and not `$host`, which drops the port, so a deployment published on any port but the default answers every join with that 403 while the Origin the browser sent carries `:8080`.

Fluid holds no state of its own, so it scales to as many replicas as a deployment wants. Two variables configure the image: `CRYSTALLINE_UPSTREAM`, the daemon's `host:port`, `crystalline:7411` by default, and `CRYSTALLINE_BASE_PATH`, empty by default, which serves the app under a path such as `/crystalline` (see [Under a path](#under-a-path)); the daemon behind it then needs `service.public_url` with the same path. nginx resolves the upstream once, when it loads its configuration, which is why the compose file gates Fluid on the daemon's healthcheck and why a daemon that moves to a new address needs the Fluid container restarted rather than only itself. Reading is what the UI is for: the sidebar lists what this instance knows about, an engram page carries its frontmatter, observations, relations, backlinks and an interactive neighborhood graph, and Cmd+K (Ctrl+K where there is no Cmd key) opens a command palette that jumps to any domain, or to any engram by title, from anywhere in the app.

## TLS in front of the daemon

Crystalline terminates no TLS itself. The daemon speaks plain HTTP on its port, and anything beyond localhost needs a TLS terminator in front of it: a reverse proxy that holds the certificate, speaks https to the browsers and agents, and forwards to the daemon on the same machine or the same private network. This is not a new deployment shape. It is the front door of every shape above that people reach by a name other than `localhost`.

```mermaid
flowchart LR
    B[Browser] -->|https :443| T[TLS terminator]
    A[Agent] -->|MCP over https :443| T
    T -->|HTTP :7411, X-Forwarded-Proto: https| D[Daemon]
    D --> K[Knowledge files]
```

[examples/caddy/Caddyfile](../examples/caddy/Caddyfile) is a complete example with Caddy, which gets and renews its certificate on its own:

```caddyfile
{
	key_type p256
}

kb.example.com {
	reverse_proxy 127.0.0.1:7411 {
		flush_interval -1
	}
}
```

Set `service.public_url` to the https address (`crystalline config set service.public_url https://kb.example.com`), so the name is on the `Host` allow-list and the links agents hand out point there. Caddy already does what the daemon asks of a proxy: it forwards `Host` and `Origin` unchanged, sets `X-Forwarded-Proto`, passes the WebSocket upgrade for `/api/v1/collab/` through and has no request body limit. With nginx, Traefik or HAProxy, check the list in [Web UI from the daemon](#web-ui-from-the-daemon) and [Team server with Fluid](#team-server-with-fluid).

**MCP sign-in.** The daemon binds loopback here, but other machines reach it through the proxy. A `service.public_url` whose host is not loopback says so, and since 0.40.0 an unset `auth.mcp` is on then: every agent signs in with a token or through OAuth. The start log says `MCP sign-in is on because this server is published at kb.example.com` (the host only), and `crystalline status` says `auth.mcp: on (default, public URL kb.example.com)`. Set `auth.mcp` to `false` only when nobody outside may reach the proxy; the daemon then warns at every start.

**Post-quantum key exchange.** A current terminator protects the connection against "record now, decrypt later" with no setting: it negotiates the hybrid key exchange `X25519MLKEM768` (classical X25519 together with ML-KEM-768) with every client that offers it and falls back to classical X25519 for the rest. Caddy and Traefik do this when they are built with Go 1.24 or newer, nginx and HAProxy when they are linked against OpenSSL 3.5 or newer. Browsers offer it from Chrome and Edge 131, Firefox 132 and Safari 26. Crystalline's own outbound connections are a separate matter (see [docs/security.md](security.md#outbound-connections)).

**Certificates.** Use an ECDSA certificate (P-256). Caddy makes one by default (`key_type p256` only writes the default out); with certbot it is `--key-type ecdsa`. The key exchange above is what gives forward secrecy and the post-quantum part, so an RSA key of more bits adds no protection here, only a slower handshake.

**HSTS.** The daemon sends `Strict-Transport-Security: max-age=31536000` itself on every answer that went out over https: when the proxy reports `https` in `X-Forwarded-Proto` or `Forwarded`, or when the request names the host of an `https` `service.public_url` and no proxy header says the hop was plain http. It never sends it to a loopback host or on plain http, and it never adds `includeSubDomains` or `preload`, because the other hosts under your domain are not Crystalline's to pin. If the terminator sets its own `Strict-Transport-Security`, the browser gets both; keep them equal or leave it to the daemon.

## Linux server with systemd

The team server shape without a container: the `.deb` ships a systemd unit,
installed disabled, so installing the package never starts anything. Put any
overrides in `/etc/default/crystalline` (bind address, read-only mode, team
domains - the same variables as [Configure through environment
variables](#configure-through-environment-variables)) and turn the service on.
The unit's own `ExecStart` carries no bind address of its own, and it stays
that way in any unit file an operator writes: an agent's `crystalline mcp`
connection can start a daemon of its own on this same machine, and a daemon
that did not read the same configuration would bind loopback while the LAN
endpoint the unit exists for quietly disappears. Exposure belongs to
configuration, not to a flag on one process's command line.

```sh
sudo systemctl enable --now crystalline
```

The unit runs `serve` in the foreground, so since 0.40.0 the service stops with exit status 1 when its HTTP port is taken, for example by a daemon a user started on 7411. The unit has `Restart=on-failure` and `RestartSec=2`, so systemd starts it again every 2 seconds, and each try writes the error line to the journal. It comes up on its own once the port is free. Free the port, or move the endpoint with `CRYSTALLINE_SERVICE_HTTP` and run `sudo systemctl restart crystalline`.

The unit runs `crystalline serve` in the foreground under a dynamic service
user: the index and socket live in `/var/lib/crystalline`, the model cache in
`/var/cache/crystalline` and the config in `/etc/crystalline/config.yaml`.
HTTP is on at `127.0.0.1:7411` by default, so the unit serves MCP, the JSON
API and the web UI there as installed, and `CRYSTALLINE_SERVICE_HTTP=false`
in `/etc/default/crystalline` closes the endpoint (the file is read after the
unit's own defaults, so a line there wins). Set
`CRYSTALLINE_SERVICE_HTTP=0.0.0.0:7411` there instead to let agents on the
network learn from it, and probe `GET /health` from a load balancer or uptime
monitor without an MCP handshake. That network bind is also the one that makes `serve` print a
one-time setup token for the browser's create-first-admin form ([Web UI from
the daemon](#web-ui-from-the-daemon)), for as long as the instance has no
account; the service user has no terminal, so read it back with
`journalctl -u crystalline`. The sandbox makes the
filesystem read-only outside those directories, so grant each knowledge
folder a write allowance with a drop-in: `sudo systemctl edit crystalline`,
then `ReadWritePaths=/srv/knowledge` under `[Service]`. Check on the daemon
with `systemctl status crystalline` and `journalctl -u crystalline` rather
than `crystalline ctl` (the daemon's socket lives under the service user, out
of reach of a login shell). A tarball install gets the same unit from the
repository at `crates/cli/debian/crystalline.service`, copied to
`/etc/systemd/system/` with ExecStart adjusted to where the binary landed (a
standalone binary is often `/usr/local/bin/crystalline`). Upgrading the
package restarts the service only if it is running; a disabled unit stays
untouched. The shipped unit also carries `RestartPreventExitStatus=3` beside
its `Restart=on-failure`: exit code 3 means another Crystalline instance
already owns the index, which a restart cannot fix, so the unit stays
`failed` there instead of flapping between active and failed where
monitoring cannot see it. Carry that line into a hand-written unit too.

The service runs as its own user and reads its settings from
`/etc/default/crystalline`, not from the config of the person who installed
it, so `crystalline update auto on` in a login shell does not reach it. To
let the service check once a day for a newer release, add
`CRYSTALLINE_UPDATE_CHECK=true` to `/etc/default/crystalline` and run
`sudo systemctl restart crystalline`; `crystalline update auto on` says so
on a machine with the .deb and its unit.

```mermaid
flowchart LR
    M[Uptime monitor] -->|GET /health| D[Daemon under systemd]
    A1[Agent] -->|HTTP :7411| D
    A2[Agent] -->|HTTP :7411| D
    D --> K[Knowledge folders]
    D --> I[Index in /var/lib/crystalline]
```

## Published read-only domains

When a team curates knowledge as a reviewed git repository instead of writing into the container directly, `examples/docker/compose.git-sync.yaml` adds a sidecar that pulls the repository into a shared volume every 60 seconds and mounts it read-only into Crystalline. The compose file also sets `CRYSTALLINE_AUTH_MCP=true`, because read-only stops writes and not reads: each agent signs in with its own token (see [An account per agent](#an-account-per-agent)). The daemon runs with `--read-only`, so the write-gated tools disappear from the MCP tool list (they are named under [Read-only deployments](#read-only-deployments), with the three more that leave the list beside them) and agents can only search and read, while sync, the file watcher and embedding keep following every pull. A team domain connected to a GitHub origin (see [Team knowledge on GitHub](#team-knowledge-on-github)) gets the same effect natively, no sidecar container needed: `update_domain` and `origin_status` stay visible even in read-only mode once `github.enabled` is on (with it off no collaboration tool is listed at all), so a read-only instance keeps a team domain current on its own background poll schedule. A third option needs no mounted config and no sidecar at all: an immutable image started with `CRYSTALLINE_SERVICE_READ_ONLY=true`, `CRYSTALLINE_GITHUB_ENABLED=true`, one or more `CRYSTALLINE_DOMAIN_<NAME>` and `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` pairs and `CRYSTALLINE_GITHUB_TOKEN` for a headless sign-in bootstraps each team domain itself on first start and keeps it current on the same background poll schedule, with nothing left to mount or edit ever again. See [Read-only deployments](#read-only-deployments) and [Configure through environment variables](#configure-through-environment-variables) for the full behavior and variable list.

```mermaid
flowchart LR
    G[Git repository] -->|pull every 60s| S[Sidecar]
    S --> K[Knowledge files]
    K -->|read only| D[Daemon]
    D -->|HTTP, read and search only| A[Agent]
```

## Air-gapped or egress-restricted

When a host has no outbound network access, or the first-start model download delay is unwanted for any other reason, use the `with-model` image, or set `CRYSTALLINE_MODELS_DIR` on any install to point at a model directory fetched ahead of time, so nothing in the runtime path ever needs the network. This is orthogonal to read access: combine it with either the read-write [team server](#team-server) shape or the read-only git-sync shape, since air-gapping is about the model rather than about who can write. See [Run in a container](#run-in-a-container) for the image variants and `CRYSTALLINE_MODELS_DIR`. The model is fetched at a fixed commit (for the default model `835ad14087e140460703cf0fae09f97d469d65c2`), and `crystalline model download` of the same release writes exactly that snapshot. A directory that holds only another complete snapshot of the same model (a copy fetched earlier, or by another tool) still works: the daemon starts on it with no network call, logs a warning with both commits, and `crystalline doctor` shows the same warning. Such a daemon is the one exception to "never needs the network": once per start it tries to fetch the pinned commit in the background, never blocking the start, and without network access that attempt fails with one log line. Once the pinned commit is there, the next start switches to it when its weights and tokenizer are the same; if they differ, it stays on the older snapshot, because the index would have to be embedded again. After the switch, a writable instance removes the older snapshot from the default model cache only; a `CRYSTALLINE_MODELS_DIR` is your folder and is never cleaned.

The contradiction check is another exception. With `evolve.contradictions` set to anything but `off`, the daemon downloads an NLI checkpoint on its first pass, and no image bundles one. To keep such a host offline, set the same profile once on a machine with network access, let its daemon download the checkpoint into its `CRYSTALLINE_MODELS_DIR`, and copy that directory to the offline host. The checkpoint is fetched at a fixed commit too (`b5113eb38ab63efdd7f280f8c144ea8b13f978ce`), and only that commit is used: unlike the embedding model there is no start on another snapshot, so a copy of any other commit makes the daemon try a download.

```mermaid
flowchart LR
    M[Model] -->|baked into image| D[Daemon]
    D -->|HTTP, no egress| A[Agent]
```

## Embedding model hardware

On a Mac with Apple Silicon the local embedding model runs on the GPU through Metal. On Windows x64 it can run on a dedicated graphics card with an optional add-on, and without such a card the add-on makes it faster on the CPU, see [Windows with the GPU add-on](#windows-with-the-gpu-add-on). Everywhere else it runs on the CPU: Linux, containers, Intel Macs, and Windows without the add-on. Intel Macs are left out because the GPU kernels the model needs use matrix instructions only Apple Silicon GPUs have. Nothing needs to be set up for Metal. Crystalline (the daemon, or a CLI command that embeds on its own) opens the GPU, loads the model there and embeds one test text. If any of that fails, it logs one warning with the reason and runs on the CPU, so a Mac without a usable GPU (a virtual machine, for example) works as before. Set `CRYSTALLINE_ACCELERATION=off` to keep the model on the CPU, or save it with `crystalline config set embeddings.acceleration off`, which applies at the next start of the daemon.

The GPU takes the embedding work off the CPU, which matters for a daemon that shares the machine with other work. The results are the same to the last float digits on both devices (in a measurement on real engrams, the cosine between the CPU and the GPU vector of a chunk was never below 0.9999998), so an index embedded partly on the CPU and partly on the GPU needs no re-embedding. The GPU costs some more memory while the model is loaded. The very first start after an install compiles the GPU programs, which can take about 15 seconds once; macOS keeps them, so later starts are fast.

The NLI model of the contradiction check (`evolve.contradictions`) makes the same choice when it loads: Metal when the model loads there and scores one test pair, the CPU otherwise, with the same warning and the same `CRYSTALLINE_ACCELERATION=off` switch. Each model makes this choice on its own, so one can run on the GPU while the other runs on the CPU. Its scores are the same on both devices too (on the parity pairs the contradiction probability differed by less than 0.00001 between GPU and CPU, far away from the threshold of 0.95), so pairs scored on one device need no new scoring on the other. With both models loaded on the GPU the daemon uses more memory than with the embedding model alone.

`crystalline status` shows the device the loaded model runs on now, for example `device: metal`, `device: cpu (fallback: <reason>)`, `device: cpu (metal failed at runtime: <error>)` or `device: cpu (off by CRYSTALLINE_ACCELERATION)`. The contradictions line shows the same for the NLI model while it is loaded; the daemon drops that model after ten idle minutes, and then the line shows no device. `crystalline doctor` shows the same device as `status` under the embeddings block and under the contradictions row when a running daemon answers and has the model loaded. Without that, it shows the device a model load would pick on this machine; it does not load a model for this, so a failure that shows only when a model runs is not part of that answer.

The GPU can also fail later, after the model has loaded and passed its test. Then that model switches to the CPU on its own: Crystalline logs one warning with the model and the error, loads the model again on the CPU and runs the failed request again there. A search whose query was being embedded still answers, and an NLI batch is still scored, so no pairs are parked. The model stays on the CPU until the process ends, also when the daemon loads it again (the NLI model after ten idle minutes, for example), and `crystalline status` shows `device: cpu (metal failed at runtime: <error>)`. Only the model that failed moves; the other one keeps its device unless it fails too. Nothing needs to be set and nothing needs a restart. There is one exception, on Windows with the GPU add-on: when the card failed for the embedding model and no model uses the card any more, Crystalline loads the embedding model on the card once more and checks it like the first time. Until then, and when this fails too, it runs on the CPU. A restart tries the GPU again; set `CRYSTALLINE_ACCELERATION=off` if it keeps failing on your machine.

```mermaid
flowchart LR
    S[Daemon start] --> Q{Apple Silicon and not off?}
    Q -->|yes| G[Metal: load and test]
    Q -->|no| C[CPU]
    G -->|ok| M[Model on GPU]
    G -->|any error| C
```

## Windows with the GPU add-on

On Windows the local models run on the CPU. An optional add-on makes them faster. If the computer has a dedicated graphics card that fits, the card does the work. If not, the models still run on the CPU, but with ONNX Runtime, a library in the add-on that is faster than the built-in engine. The add-on exists only for Windows on x64 processors, and only since 0.43.0.

```powershell
crystalline gpu install
```

The command says what it downloads and asks first. A running Crystalline is stopped for a moment. At the end the command says whether the next start uses the add-on. After that start, `crystalline status` shows where each model runs, for example `device: webgpu (<name of the card>)` or `device: cpu (onnx runtime; no dedicated card: <why>)`.

```mermaid
flowchart LR
    I[crystalline gpu install] -->|add-on, checked against the signed SHA256SUMS| F[Add-on folder]
    I -->|model files, checked by SHA-256| M[Model cache]
    F --> D[Daemon loads a model]
    M --> D
    D --> Q{Does a dedicated card pass every check?}
    Q -->|yes| G[Model on the graphics card]
    Q -->|no, status says why| O[Model on the CPU with ONNX Runtime]
    O -->|does not load, wrong results or an error later| C[Model on the CPU with the built-in engine]
    G -->|an error later| C
```

**What it needs:**

| | Embedding model | Contradiction model |
|---|---|---|
| Used for | The search vectors | The contradiction check, only with `evolve.contradictions: full` |
| Video memory that Windows reports | 2048 MB or more | More than 6144 MB, because both models can be on the card at the same time |
| A card with 4 or 6 GB | runs on the card | runs on the CPU with ONNX Runtime |
| No dedicated card | runs on the CPU with ONNX Runtime | runs on the CPU with ONNX Runtime |
| A card with 8 GB | runs on the card | runs on the card |
| Extra model file, from Hugging Face | about 390 MB | about 1.1 GB, downloaded only while the check is on |

- **A dedicated card, for the card part.** An integrated one is never used. With several cards Crystalline takes the one that Windows ranks first for high performance, and only when that is a dedicated card.
- **The Visual C++ runtime, version 14.44 or newer.** Many computers have it already. If not, install it from Microsoft: <https://aka.ms/vs/17/release/vc_redist.x64.exe>.
- **Windows Developer Mode is off, for the card part.** With Developer Mode on, the graphics library would end the whole Crystalline process. So Crystalline does not use the card then, and also not when it cannot read the setting. The models run on the CPU with ONNX Runtime, which does not have this problem.
- **Disk space.** The add-on is a download of about 21 MB. The model files need twice their size on the disk, because the model cache keeps two copies of each file on Windows: about 780 MB for the embedding model and about 2.2 GB more for the contradiction model.
- **The embedding model.** The default model (`granite-embedding-97m-multilingual-r2`) has a file for the add-on. `bge-small-en-v1.5` has none and stays on the CPU with the built-in engine. With `embeddings.provider: openai-compatible` or `bedrock` no embedding model runs on this computer at all.

When you turn the contradiction check on later, run `crystalline gpu install` again. It then downloads only the file that is missing. A model that is not on the computer yet is downloaded together with its file.

**When the card is used.** Only the running daemon uses the card, and only the daemon uses the add-on at all. A command that computes vectors on its own stays on the CPU with the built-in engine, because for one short text the add-on takes longer to load than it saves. This is also true for `crystalline reindex --embed` and `crystalline sync --embed` when no daemon runs: the built-in engine then embeds the whole index. When there is much to embed, start Crystalline first (`crystalline serve`). The daemon then does the work with the add-on, which is faster. At each load Crystalline runs a few texts whose results it knows and compares them. It also looks at the video memory of each card to see which one did the work. Only when the results are right and it was the dedicated card does the model stay there. In all other cases the model runs on the CPU with ONNX Runtime, after the same comparison of the results. When ONNX Runtime does not load or gives wrong results, the built-in engine runs the model as before. `crystalline status` and `crystalline doctor` name the reason. [The GPU add-on on Windows](operations.md#the-gpu-add-on-on-windows) lists every reason and what to do.

When the card or ONNX Runtime fails later, the model moves to the built-in engine on the CPU, as described in [Embedding model hardware](#embedding-model-hardware). After that, for example after a reset of the graphics driver, the embedding model gets one new try on the card without a restart, as soon as no model uses the card any more. The contradiction model stays on the CPU until the next start. When Crystalline ends badly twice while it uses the card, it leaves the card alone until you run `crystalline gpu retry`.

**Your index stays as it is.** The model is the same and its results are the same up to tiny rounding differences. So nothing is embedded again when you install or remove the add-on, or when a model moves between the card and the CPU or between ONNX Runtime and the built-in engine.

**How fast is it?** There are numbers from one laptop with a dedicated card. They were measured with test scripts and the libraries of the add-on, not with Crystalline itself. The card computed the vectors of 119 texts per second (1,200 characters each), and the CPU of the same laptop 27 with ONNX Runtime. For the contradiction check it was 173 pairs per second on the card and 45 on the CPU. Without a card ONNX Runtime was compared with the built-in engine on the same CPU, on two Windows test machines with 2 threads each. For the embedding model it was 1.8 to 3.0 times as fast with long texts and 1.4 to 2.0 times with texts of mixed lengths. For the contradiction model it was 2.4 to 3.2 times as fast with short lines, 1.7 to 2.5 times with long ones and 1.6 to 2.6 times with mixed lengths. The memory was about the same. Other computers give other numbers. Cards of other makers were not tested.

**Turn it off.** `crystalline config set embeddings.acceleration off` keeps both models on the CPU with the built-in engine from the next start on, and the add-on is not loaded at all. `crystalline config unset embeddings.acceleration` takes that back. `CRYSTALLINE_ACCELERATION=off` does the same for one process and wins over the setting. `crystalline gpu remove` deletes the add-on and its model files. The models themselves stay. In a model folder of your own (`CRYSTALLINE_MODELS_DIR`) nothing is deleted.

**Without internet.** Download `crystalline-gpu-v<version>-windows-amd64.zip` from the release of your Crystalline version, copy it to the computer and run `crystalline gpu install --from <zip>`. The model files still come from Hugging Face or from the mirror in `HF_ENDPOINT`. When the computer reaches neither, the command installs the add-on, says which model file is missing and ends with an error. Until the file is there, that model stays on the CPU with the built-in engine.

**After an update** the add-on may need an update too, see [Windows MSI and zip](#windows-msi-and-zip). What the add-on contains and what it sends (nothing) is in [Security](security.md#the-gpu-add-on-for-windows).

## Embeddings through Amazon Bedrock

A server can compute its search vectors with a model on Amazon Bedrock instead of the local model. This suits a pod with no GPU and a small CPU limit. A pod that is set up through the environment sets it with environment variables:

```yaml
          env:
            - name: CRYSTALLINE_EMBEDDINGS_PROVIDER
              value: bedrock
            - name: CRYSTALLINE_EMBEDDINGS_MODEL
              value: us.cohere.embed-v4:0
            - name: CRYSTALLINE_EMBEDDINGS_REGION
              value: us-west-2
            - name: CRYSTALLINE_EMBEDDINGS_DIMENSIONS
              value: "1024"
```

The same in `config.yaml`:

```yaml
embeddings:
  provider: bedrock
  model: us.cohere.embed-v4:0
  region: us-west-2
  dimensions: 1024
```

`dimensions` is 256, 512, 1024 or 1536. `endpoint` is optional and takes the URL of a VPC endpoint for `bedrock-runtime`. Each key of the `embeddings` block has its own variable, `CRYSTALLINE_EMBEDDINGS_` plus the key in capitals (see [Configure through environment variables](#configure-through-environment-variables)). A variable wins over the same key in `config.yaml`. Without an `embeddings` block in `config.yaml`, set both the provider and the model. The server reads them at start and checks them like the file. A wrong value stops the start, and the message names the variable. Except for `embeddings.acceleration`, these keys are not in the settings registry, so `crystalline config set`, `configure` and the web UI do not change them: a new model means that every engram is embedded again.

The text of your engrams goes to Bedrock, in the Regions of your AWS account. The default provider is local and sends nothing.

### Credentials

Crystalline reads its credentials from the standard AWS chain. On EKS the way to give them is EKS Pod Identity. On EKS Auto Mode the Pod Identity agent is built in. The steps are:

1. Create an IAM role with a trust policy for the service `pods.eks.amazonaws.com` that allows `sts:AssumeRole` and `sts:TagSession`.
2. Create a pod identity association that links the namespace and the service account to that role.
3. Set that service account on the Deployment of Crystalline.

IRSA, environment variables and `~/.aws` work through the same chain. Never put keys in `config.yaml`. Long-term Bedrock API keys are not used.

Pod Identity does not set a Region. Set `embeddings.region` (`CRYSTALLINE_EMBEDDINGS_REGION`) or the environment variable `AWS_REGION`.

### The IAM policy

The `us.` model ID is an inference profile. A call to it can run in any of three Regions, so the role needs the inference profile in the Region you call and the foundation model in each of the three Regions:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": "bedrock:InvokeModel",
      "Resource": [
        "arn:aws:bedrock:us-west-2:<account>:inference-profile/us.cohere.embed-v4:0",
        "arn:aws:bedrock:us-east-1::foundation-model/cohere.embed-v4:0",
        "arn:aws:bedrock:us-east-2::foundation-model/cohere.embed-v4:0",
        "arn:aws:bedrock:us-west-2::foundation-model/cohere.embed-v4:0"
      ]
    }
  ]
}
```

Replace `<account>` with your account ID. If a service control policy limits Regions, it must allow all three.

When the pod has no internet route, create a VPC endpoint for `bedrock-runtime` and set its URL as `embeddings.endpoint` (`CRYSTALLINE_EMBEDDINGS_ENDPOINT`).

```mermaid
flowchart LR
    P[Crystalline pod] -->|credentials| A[Pod Identity agent]
    A -->|assumes| R[IAM role]
    P -->|embed request| V[VPC endpoint bedrock-runtime]
    V --> B[Bedrock]
    B --> W[us-west-2]
    B --> E1[us-east-1]
    B --> E2[us-east-2]
```

### Quota and pacing

The Bedrock quota counts requests per minute. One request carries up to 96 chunks.

Background embedding has its own cap, `embeddings.background_requests_per_minute` (`CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE`), a positive whole number. When it is absent there is no cap, except for `provider: bedrock`, where it means 30. The cap counts per instance, so with N pods Bedrock sees up to N times the value. A search query never counts against it and never waits.

To choose a value, read the quota of the model in AWS Service Quotas (requests per minute). Divide it by the number of pods and take about half, so searches keep room.

### When Bedrock is down

Background embedding pauses. The first pause is 30 seconds. It doubles after each failed try, up to 10 minutes. When access is refused, the pause is 10 minutes at once. Writes do not restart it during the pause. Search answers in text mode while embedding is paused, without asking Bedrock. It also answers in text mode when a query cannot be embedded, or when Bedrock takes more than 10 seconds to embed it.

The daemon logs these lines:

- WARN `embedding paused`, with provider, model, kind, pending, retry_in and error
- WARN `the Bedrock call failed`, with kind (`credentials`, `connection`, `timeout`, `response` or `request`), cause and suppressed, at most once per kind every 10 minutes. The cause is the real reason, for example a DNS, TLS or credentials error. When the credentials cannot be had, embedding takes the 10 minute pause, as when access is refused
- WARN `embedding still paused`, at most once an hour
- INFO `embedding resumed`
- INFO `embedding caught up`, after a large backlog

`crystalline status` shows the pause and the backlog.

The standalone `crystalline embed` command, with no daemon, has no pause and no cap. On a server, let the daemon do this work.

### Switching the model

A new model or a new dimension embeds everything again. Meanwhile search answers in text mode. `crystalline status` shows the progress.

### Run it in a pod on EKS

These are the manual steps, in order:

1. **Image.** Use the slim image (`latest` or `vX.Y.Z`), not `with-model`. With `provider: bedrock` the local embedding model is never downloaded or loaded, so the model in `with-model` only adds size (about 235 MB against about 15 MB). The contradiction check uses its own NLI model. That model still downloads when `evolve.contradictions` is not `off`.
2. **First call from an admin.** Cohere Embed v4 is a third-party model. The first call from an AWS account starts an AWS Marketplace subscription in the background. That needs `aws-marketplace:Subscribe`, `aws-marketplace:Unsubscribe` and `aws-marketplace:ViewSubscriptions`, and a valid payment method on the account. The pod's role has only `bedrock:InvokeModel`. If the pod makes the first call, the subscription fails and every call returns `AccessDeniedException`. Crystalline then pauses embedding for 10 minutes and searches in text mode. So make the first call once as someone with those rights, for example in the Bedrock playground in the console, and wait up to 15 minutes. Keep the pod's role as it is. See [Access Amazon Bedrock foundation models](https://docs.aws.amazon.com/bedrock/latest/userguide/model-access.html).
3. **IAM role and Pod Identity association.** Follow [Credentials](#credentials) and [The IAM policy](#the-iam-policy).
4. **Without an internet route.** The credentials need endpoints too. With Pod Identity the agent on the node calls the `eks-auth` API, so a private cluster needs a VPC endpoint for `eks-auth`. With IRSA the pod calls `sts`, so it needs a VPC endpoint for `sts`. Both need one for `bedrock-runtime`. A VPC endpoint with private DNS on needs no `embeddings.endpoint`. Set it only when private DNS is off. A policy condition on `aws:SourceIp` does not apply to calls through a VPC endpoint.
5. **The Deployment.** Add the `CRYSTALLINE_EMBEDDINGS_*` entries for the provider, the model, the Region and the dimensions to `env` (see the example at the top of this section). Set `terminationGracePeriodSeconds: 75`, as in the Kubernetes example under [Run in a container](#run-in-a-container): a graceful stop waits up to 60 seconds for a running share (see [Stopping and restarting](operations.md#stopping-and-restarting)).
6. **Check.** After the start, the `ready` line in the log shows `embedding="bedrock:<model>"`. `crystalline status` shows the Bedrock model in its `Embeddings` line, the number of embedded chunks grows, and there is no line "Embedding is paused". The log has no `embedding paused` and no `the Bedrock call failed` line.

### Use RDS IAM authentication for the database

With the database on Amazon RDS or Aurora PostgreSQL, the pod can sign in with its IAM role instead of a stored password. Crystalline then makes an IAM authentication token for each new connection and uses it as the password. The token is signed in the pod; no AWS call is made for it. Only the pod's credentials come from AWS, the same way as for Bedrock (see [Credentials](#credentials)). A token is good for 15 minutes, and never longer than the credentials that signed it. Crystalline makes a new one every 5 minutes. A connection that is already open stays open when its token ends.

These are the manual steps, in order:

1. **Turn on IAM database authentication** on the instance or the cluster. With the Upbound provider for AWS (provider-aws) set `spec.forProvider.iamDatabaseAuthenticationEnabled: true` on the `Instance` or the `Cluster`. In the console it is the option "IAM database authentication".
2. **Create the database user.** As the master user run `CREATE USER crystalline; GRANT rds_iam TO crystalline;`, plus the grants Crystalline needs (it creates its tables, so give it `CREATE` on the database, or own the schema it uses). A user with `rds_iam` can no longer sign in with a password. The name is case sensitive and must match the policy.
3. **The IAM policy.** Give the pod's role `rds-db:connect` on `arn:aws:rds-db:<region>:<account>:dbuser:<DbiResourceId>/crystalline`. For Aurora use the `DbClusterResourceId`, for RDS Proxy the proxy's `prx-...` id. The conditions `aws:SourceIp`, `aws:SourceVpc` and `aws:SourceVpce` are not supported for this action.
4. **The CA bundle.** RDS certificates come from Amazon's own CAs, which are not in the system trust store. Mount the bundle from `https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem`, for example as a ConfigMap at `/etc/rds/global-bundle.pem`, and point `sslrootcert` at it. `sslmode` must be `verify-full` (or `verify-ca`, see below). Any weaker mode, `require` included, is refused at the start: the token works from any address for 15 minutes, so it must only go to the real server.
5. **The Deployment.** Set the URL without a password and turn IAM on:

   ```yaml
   env:
     - name: CRYSTALLINE_DATABASE_BACKEND
       value: postgres
     - name: CRYSTALLINE_DATABASE_URL
       value: postgres://crystalline@<endpoint>:5432/<db>?sslmode=verify-full&sslrootcert=/etc/rds/global-bundle.pem
     - name: CRYSTALLINE_DATABASE_IAM_AUTH
       value: "true"
   ```

   The Region is read from the endpoint name. Set `CRYSTALLINE_DATABASE_IAM_REGION` when the name holds none, for example for an Aurora Global Database endpoint; otherwise the Region of the AWS chain (`AWS_REGION`) is used. With a custom DNS name for the database, set `CRYSTALLINE_DATABASE_IAM_HOST` to the RDS endpoint and use `sslmode=verify-ca`, because the certificate names only the endpoint. Through a tunnel to an address, keep the endpoint as the URL host and add `hostaddr=<ip>` to the URL; set `CRYSTALLINE_DATABASE_IAM_HOST` as `<endpoint>:<port>` only when the local port differs from the database's port.
6. **Check.** The log has one line `RDS IAM database authentication is on` with the host, the port, the user, the Region and where the Region came from. `crystalline status` shows `Database auth: IAM as <user>@<host>:<port> (token good until ...)`. A refused sign-in names what to check: the `rds_iam` grant, the resource id and the user in the policy, the Region and the signing host.

Notes:

- Without an internet route the pod needs the `eks-auth` (Pod Identity) or `sts` (IRSA) endpoint from the Bedrock steps above. Signing itself needs no endpoint.
- IAM database authentication needs 300 to 1000 MiB more memory on the database instance.
- The Aurora cluster group endpoint is not supported.
- Commands run with `kubectl exec <pod> -- crystalline ...` sign with the pod's role too.
- This build has no SSO and no credential process support, so a CLI on a laptop needs plain keys or a role to sign.

## Run on PostgreSQL

Crystalline can keep its durable state in a PostgreSQL database with pgvector instead of in local files. This suits a stateless container or pod that has no volume: a redeploy then keeps every account, session and token, the settings and the domain registry, and the sealed GitHub tokens, App and server sign-ins, so nobody has to sign in or link GitHub again. Use `examples/docker/compose.postgres.yaml` as a start: an immutable image with `CRYSTALLINE_DATABASE_BACKEND=postgres`, `CRYSTALLINE_DATABASE_URL` and `CRYSTALLINE_SECRET_KEY` set, no mounted config.yaml needed. Like the other compose files it sets `CRYSTALLINE_AUTH_MCP=true`, so each agent signs in with its own token (see [An account per agent](#an-account-per-agent)). PostgreSQL 14 or newer is needed. The example runs pgvector 1.0, which needs PostgreSQL 15 or newer; on PostgreSQL 14 keep a pgvector 0.8 image. A new pgvector image does not update a database that already has the extension: a volume made with an older image keeps the old extension version until you run `ALTER EXTENSION vector UPDATE;` in that database.

**One active instance per database.** Exactly one Crystalline instance is active on a database, or on a schema inside it. The active instance holds a session advisory lock in the database. A second `crystalline serve` on the same database does not fail. It waits as a standby, with no time limit, and logs one line about it every minute. Several active instances on one database are not supported. Earlier versions allowed it; if you ran that way, stop every old instance before you start the new version.

**The standby.** A standby answers `GET /health` with 200 and `"role": "standby"`, so a liveness probe stays green. `GET /ready` answers 503, and every other route answers 503 with `Retry-After: 5`. The active instance answers `/health` with `"role": "active"` and `/ready` with 200. `crystalline status` shows the role, the owner and how long the standby has waited.

**Takeover.** The standby tries the lock every two seconds. It takes over at once when the active instance stops gracefully. After a crash the lock comes free at once, and the new owner waits a grace of about 15 seconds before it serves. When the node of the active instance vanished without closing its connections, the server ends the dead session after up to 15 seconds more, and then the same grace follows. The first start on a database that has no owner row yet (an upgrade from 0.32, or an empty schema) waits the same grace once. Before the grace, the new owner ends the sessions of its predecessor in the database. For that it must use the same database role as the predecessor, or have the `pg_signal_backend` role. A predecessor that runs as a superuser can only be ended by an instance that uses the same role or is a superuser itself. When the grant is missing, the start stops with a message that names it.

**Fencing.** The active instance checks every few seconds that it still holds the lock. When it has lost it, for example after a network break, it stops writing and exits with code 4. That is the fenced exit. Under systemd, `Restart=on-failure` starts it again, and it comes back as a standby. Exit code 3 means that the daemon found its state folder held by another process, and the shipped unit does not restart on it, so it does not flap. The compose policy `restart: unless-stopped` restarts on exit 3 too, so a container whose state folder is held tries again after each restart. A second `serve` instance on the same database never exits 3: it waits as a standby. A transaction-mode connection pooler cannot hold a session lock, so with one the owner fences itself and restarts in a loop. Connect directly, or through a pooler in session mode.

**Accounts live in the database.** Accounts, sessions, MCP tokens, OAuth clients and grants are stored in Postgres. `web-auth.db` is not used there. A file that an earlier run left behind is not read; the start logs one warning about it. Nothing is imported from it: the accounts start empty, every client signs in once, and the first admin comes from `CRYSTALLINE_ADMIN_NAME` with `CRYSTALLINE_ADMIN_PASSWORD_FILE`, or from the setup token the daemon prints (see [Team server with Fluid](#team-server-with-fluid)).

**Secrets are sealed in the database.** The GitHub tokens of the instance and of each person, a saved GitHub App and the sign-ins to connected Crystalline servers are stored in the table `instance_secret`, one row each. Each row is encrypted with XChaCha20-Poly1305 under a 32 byte key that you supply in `CRYSTALLINE_SECRET_KEY`, or in a file named by `CRYSTALLINE_SECRET_KEY_FILE`. Make a key with `openssl rand -base64 32` (64 hex characters work too) and keep it safe and apart from the database backups: without it the sealed secrets cannot be read. A lost key means deleting the old rows (`DELETE FROM instance_secret`, or `DELETE FROM team_a.instance_secret` with `database.schema` set to `team_a`), because a start stops while rows of another key remain, then saving the App and linking GitHub again. There is no key rotation yet. The key is required on Postgres. A `serve` without it does not start, and the message names the variable. The keychain and the state folder are never used for secrets there, so nothing falls back to a local file. Each row records the id of the key that sealed it (the first 16 hex characters of its SHA-256). When the database holds rows sealed with another key, the start stops and names both ids, and the rows are kept as they are. Run commands that change a secret inside the active instance (`kubectl exec <pod> -- crystalline ...`), where the key is set. There `connect github`, `connect <url>`, `disconnect <name>` and `github app set` and `remove` seal or delete the secret themselves on a connection of their own, then tell the daemon, which reads it again from the database. The secret never goes over the control socket. `users add`, `users disable` and `users remove` ask the daemon to delete the token. A key that does not match the sealed rows is refused before anything is written, and both key ids are named. Only the daemon that owns the database is asked: a daemon of the same machine that serves another database (a Turso one, or another schema) is passed by. Without such a daemon, a command needs the key too. It takes the database for its run when no instance owns it, and it is refused before it writes anything while another instance owns it or when the key is missing. Server sign-ins are the exception: `connect <url>` and `disconnect <name>` are made in the pod only, where the daemon keeps `sources.json` and the vault together, and they are refused elsewhere with the `kubectl exec` example. An `origin` command without a daemon checks for the key before its first write as well. Token files, an App file and server sign-in files that an earlier run left in the state folder are not read, and the start warns about them: people link GitHub again once. Turso ignores the key, with one warning at the start.

**Settings and domains live in the database.** The settings and the domain registry are one document in the table `instance_config`. Only the active instance writes it. `config.yaml` is optional. When it exists, it is a read-only base under the document. The order is: flags, then environment variables, then the document, then `config.yaml`, then the defaults. Settings merge key by key: a key in the document overrides the same key in `config.yaml`, and keys the document does not hold come from `config.yaml`. Domains merge by name, and a document entry replaces the whole entry of the same name from `config.yaml`. A redeploy with an empty disk keeps all of it. Nothing is imported: a setting or a domain you saved in `config.yaml` stays visible as the base, and a change saved there later is not copied into the document. A running instance reads `config.yaml` once, at its start, so a change saved there applies at the next start.

These rules follow from that:

- A domain that `config.yaml` registers cannot be removed, purged or renamed on Postgres. Edit `config.yaml` for that. Its settings can still be changed, and the change goes into the document.
- The `database` block is never stored in the document. `crystalline config set database.url` and the other `database.*` keys write `config.yaml` and need no owner. That is how you point a laptop away from a database that another instance owns.
- The bind address, the base path and the label of the owner row come from the environment or `config.yaml`. The instance reads them before it takes over, and so before it reads the document. `crystalline config set service.http` is refused, and so is a `service.public_url` whose path differs from the path that the environment or `config.yaml` gives (for example `https://kb.example/crystalline` when they give none): a different path saved in the document would apply to only part of the server. Set them with `CRYSTALLINE_SERVICE_HTTP` and `CRYSTALLINE_SERVICE_PUBLIC_URL` or in `config.yaml`. A `service.public_url` with the same path can be saved in the document; the label of the owner row still comes from the environment or `config.yaml`. `service.allowed_hosts` and `service.read_only` do apply from the document, because the instance reads them after the takeover.
- `service.read_only` makes the instance refuse knowledge writes. It does not lock the settings: `crystalline config set` and `config unset` still work from the command line, so `crystalline config unset service.read_only` takes a saved value out again. Provisioning decisions (`provision allow`, `deny`, `skip`, `take` and `apply`) are refused while it is on. The change applies at the next start.
- Every other `config set` and `config unset` needs the owner. Run the command inside the active instance (`exec`), or on a free database, where the command claims the database for its run. A save that ended with an unknown result ("the save may have been stored") is read again before it is reported.
- `crystalline config show`, `status`, `domain list`, `doctor` and `provision status` read the document without taking the lock, so they work while another instance owns the database.
- A secret you set with `crystalline config set`, for example an OIDC client secret, is stored in the document as plain text, as `config.yaml` does today. Use the environment variables to keep secrets out of the database.
- One database has one registry. Two machines cannot register the same domain name for different folders.
- A document the instance cannot read stops the start, and the commands that need it are refused. This happens when the stored body was changed by hand, or after a downgrade to a version that reads a setting with another type. To recover, keep a copy of the body (`SELECT body FROM instance_config`), then empty it with `UPDATE instance_config SET body = '{}' WHERE id = 1` or remove the row with `DELETE FROM instance_config`. With `database.schema` set, name the table in that schema, for example `team_a.instance_config`. The instance then starts on `config.yaml` and the defaults. The settings and domains of the old document are gone until you set them again. A saved `embeddings.acceleration` causes this with 0.42.1 and older, see "Going back to an older version" below.

**Schemas.** `CRYSTALLINE_DATABASE_SCHEMA` (`database.schema`) names the schema an instance uses. One instance owns one schema. Teams that must not share an owner use one schema each, or one database each. Set the schema with this variable and not with `options` in the URL. When both name a schema, this variable wins: every connection sets its search path to it right after it connects, over a `search_path` from the URL `options` or a role default. Those two only take effect when the variable is unset, and the owner lock does not see them, so two instances that differ only there count as one instance: one owns the database and the other waits. To share knowledge between instances, use a team domain on GitHub (see [Team knowledge on GitHub](#team-knowledge-on-github)) or connect to another server (see [A local Crystalline with domains from shared servers](#a-local-crystalline-with-domains-from-shared-servers)).

**IAM sign-in on RDS.** On Amazon RDS or Aurora the instance can sign in with its IAM role instead of a password in the URL: set `CRYSTALLINE_DATABASE_IAM_AUTH=true` (`database.iam_auth`), and `CRYSTALLINE_DATABASE_IAM_REGION` (`database.iam_region`) or `CRYSTALLINE_DATABASE_IAM_HOST` (`database.iam_host`) where needed. Every connection then uses a fresh IAM token as its password. See [Use RDS IAM authentication for the database](#use-rds-iam-authentication-for-the-database).

**Connections.** An active instance opens up to eleven connections: up to four in the write pool, up to four for reads, one for the accounts, one that holds the lock and one for the configuration document and the sealed secrets, plus one short probe at start. A command in the pod that seals a secret beside the daemon opens one more short connection of its own while it writes. A standby uses one. Size `max_connections` of the server for the instances that can be active or standby at the same time.

**TLS to the database.** When the database runs on another host, add `sslmode=verify-full` to the URL, for example `postgres://crystalline:<password>@db.example:5432/crystalline?sslmode=verify-full`. Then the connection is always encrypted, and the server's certificate must come from a trusted CA and name the host in the URL. When the certificate comes from a private CA, add `sslrootcert=/path/to/ca.pem` as well (in a container, mount the file, for example as a Docker or Kubernetes secret). Without an `sslmode` the connection uses `prefer`: it does not check the certificate, and it uses plain text when the server offers no TLS. `require` encrypts but does not check that the certificate belongs to the host, and `verify-ca` checks the CA but not the host name. The `PGSSLMODE` and `PGSSLROOTCERT` environment variables work too, when the URL does not set the value. The connection uses the same TLS stack as every other connection of Crystalline (rustls with aws-lc-rs) and offers the post-quantum hybrid key exchange X25519MLKEM768 first. The server answers with it when it is built against OpenSSL 3.5 or newer; otherwise the connection uses a classical group. A Unix socket and a loopback address (`localhost`, `127.0.0.1`, `::1`) stay on the machine and need no TLS.

**Commands.** While an instance owns the database, run commands inside that instance. In Kubernetes use `kubectl exec <pod> -- crystalline ...`, with compose use `docker compose exec crystalline crystalline ...`. A command on another machine that would open the database is refused, and the message names the owner. The same holds for a daemon that a client starts on its own, for `crystalline mcp` and for `crystalline mcp --embedded`: they never wait as a standby. For a short time an owner can hold the database while no name is recorded for it, because it is just stopping or has just started. Then all of them look again for up to 20 seconds, and refuse when there is still no name. A client with a short start timeout may give up before that. On a free database a command takes the lock for as long as it runs and gives it back when it ends. `crystalline users` and `crystalline members` may write the accounts beside the owner. Reports such as `crystalline status` never take the lock or open the store on Postgres. They read the owner row and say who owns it.

**Diagnostics.** The start logs one "durable state" line with the database, the schema, where the accounts live, when the configuration document was last saved, which `config.yaml` is read as the base, the id of the secret key with the number of sealed secrets, and where the GitHub App comes from (`env`, `vault` or `none`). It never names a sealed secret. An earlier info line, written when the vault is installed, names the same key id and row count. When `config.yaml` registers domains, another info line names them. Credential files that an earlier run left in the state folder (`origins/github-token*.json`, `origins/github-app.json`, `origins/github-app.present` and the `credential.json` of each connected server under `remote/`) get one warning: they are not read while Postgres is configured. Only their names are looked at. `crystalline status` and `crystalline doctor` show an "ownership and durable state" block. It says whether a secret key is set for the command and how many sealed secrets the database holds, never a key id or a row name, and a missing key fails neither. It also says where the GitHub App comes from. A command without the vault only knows an App from the environment, so otherwise it says "not checked (a saved App would be sealed in the database)". App variables that do not make a usable App are reported as an error of the environment. The block repeats the warning about leftover credential files. When the database URL names a host other than a Unix socket or a loopback address and its `sslmode` is weaker than `verify-full` (no `sslmode` counts as `prefer`), every start, active or standby, logs one warning, and `status` and `doctor` show it in the block (see "TLS to the database" above). The warning names the host, the port and the mode, never the user or the password. `crystalline doctor --fix` is refused while another machine owns the database.

**Going back to an older version.** A newer version can change the tables of the database, and an older binary refuses a database that a newer one has used, with a "too new" error. So does a standby of an older version, and `crystalline reindex --wipe` of an older version. Two ledgers hold the version of the tables: `auth_schema_migration` for the accounts and `schema_migration` for the index.

The setting `embeddings.acceleration` needs one step before you go back from 0.43.0 to 0.42.1 or older. Those versions cannot read the settings in the database when this setting is saved there, also with the value `auto`, and they do not start (`the stored configuration document is invalid`). So run `crystalline config unset embeddings.acceleration` with 0.43.0 first. Do the same before a rolling update while a standby of an older version still waits, because that standby could take over. If you never set it, there is nothing to do. With the settings in `config.yaml`, 0.42.1 ignores the setting, as long as the `embeddings` block also has `provider` and `model`. `crystalline config set` always writes both.

To go back, make a backup of the database and stop every instance. Then run the blocks below from the top and stop when you have the version you go back to. For example, for 0.40.0 run the blocks "older than 0.42.0" and "older than 0.40.2". Start only the old version after that. The blocks reach back to 0.33.0. For an older version there are no statements here. With `database.schema` set, run `SET search_path TO team_a;` with the name of your schema first, in the same session.

Older than 0.42.0. This deletes when each account was active (see [How is Crystalline used?](#how-is-crystalline-used)) and the tokens and cost of the recorded runs:

```sql
DROP TABLE account_use;
DROP TABLE account_day;
DELETE FROM auth_schema_migration WHERE version = 5;
ALTER TABLE automation_run DROP COLUMN model_usage;
DELETE FROM schema_migration WHERE version = 40;
```

Older than 0.40.2. This deletes only the column of the text search, which is built from the engrams:

```sql
DROP TRIGGER engram_content_search ON engram_content;
DROP TRIGGER engram_content_row ON engram;
DROP TRIGGER engram_search_follow ON engram;
DROP FUNCTION engram_content_search();
DROP FUNCTION engram_search_follow();
ALTER TABLE engram_content DROP COLUMN search;
DELETE FROM schema_migration WHERE version = 39;
```

Older than 0.38.1. This deletes which folders an agent left without a Reflection page on purpose, so they come back into the queue once:

```sql
DROP TABLE reflection_dismissal;
DELETE FROM schema_migration WHERE version = 38;
```

Older than 0.38.0. This deletes what each account decided about the skills and tools of a domain, and two facts about the recorded runs:

```sql
DROP TABLE account_provision;
DELETE FROM auth_schema_migration WHERE version = 4;
ALTER TABLE automation_run DROP COLUMN failure_kind;
ALTER TABLE automation_run DROP COLUMN due_at_start;
DELETE FROM schema_migration WHERE version IN (36, 37);
```

Older than 0.35.0. This deletes every agent, agent token and invite link. It also deletes when each Reflection page was last checked and which engrams a page with a freshness cited and later dropped. Each page then counts as checked when it last changed, and an engram no page cites shows as unreflected again:

```sql
DROP TABLE invites;
DROP TABLE agent_tokens;
DROP TABLE agents;
DELETE FROM auth_schema_migration WHERE version IN (2, 3);
DROP TABLE reflection_covered;
DROP TABLE reflection_reconcile;
DELETE FROM schema_migration WHERE version IN (34, 35);
```

**Going back on Turso.** On Turso an older binary ignores the new tables in `web-auth.db`, but it refuses the index. Stop Crystalline and run the statements on `index.db` in the state folder, for example with `sqlite3`, from the top down to your version. They reach back to 0.31.0:

```sql
-- older than 0.42.0
ALTER TABLE automation_run DROP COLUMN model_usage;
DELETE FROM schema_migration WHERE version = 36;
-- older than 0.38.1
DROP TABLE reflection_dismissal;
DELETE FROM schema_migration WHERE version = 35;
-- older than 0.38.0
ALTER TABLE automation_run DROP COLUMN failure_kind;
ALTER TABLE automation_run DROP COLUMN due_at_start;
DELETE FROM schema_migration WHERE version IN (33, 34);
-- older than 0.35.0
DROP TABLE reflection_covered;
DROP TABLE reflection_reconcile;
DELETE FROM schema_migration WHERE version IN (31, 32);
```

`web-auth.db` in the same folder is the accounts database. A version older than 0.42.0 leaves the data of the [usage metrics](#how-is-crystalline-used) in it and never deletes it. If that option was ever on, delete the data there too:

```sql
DELETE FROM account_use;
DELETE FROM account_day;
```

**Text search.** The text search uses the `pg_trgm` extension when the database has it: a trigram index over the title, the description and the body of every engram finds the matching engrams without reading every body. Crystalline creates the extension at start (`CREATE EXTENSION IF NOT EXISTS pg_trgm`), which needs the CREATE privilege on the database. RDS and Aurora allow it, because `pg_trgm` is a trusted extension there. The first start that finds the extension builds the index, which takes some seconds on a large index and holds back writes to it for that time. Without the extension the search finds the same engrams, only more slowly, and every start logs one warning that names `pg_trgm` and the cause. To fix it, run `CREATE EXTENSION pg_trgm;` in the database as its owner and restart Crystalline: the next start builds the index.

**File domains.** The files of a domain stay on the disk of the instance that serves them. The index in Postgres is built from those files, so keep the knowledge folder on a volume or restore it from its Git remote, and a lost index is rebuilt with `crystalline reindex --full`. The engrams of a virtual domain live only in the database, so back it up or export it with `crystalline domain export`.

```mermaid
flowchart LR
    A[Agents and browsers] --> LB[Service or load balancer]
    LB -->|/ready 200| ACT[Active instance]
    LB -.->|/ready 503| SB[Standby instance]
    ACT -->|holds the session lock| PG[(PostgreSQL + pgvector)]
    SB -.->|tries the lock every 2 s| PG
    PG --- ST[Accounts, sessions, tokens, settings, sealed secrets, index]
```

## Team knowledge on GitHub

For a team that keeps a domain in a GitHub repository instead of a shared filesystem or database, each repository (optionally a subfolder of one) becomes a team domain, with an origin recording which repository, subfolder and branch it tracks. Members connect once with a short code confirmed in a browser they are already signed into: no git, no SSH keys and no token to paste for someone who only knows the GitHub web UI. Crystalline shares new knowledge as a proposal the team reviews and merges on GitHub itself, or commits it straight to the branch on a domain whose MANIFEST says `sharing: direct`, and brings each team domain up to date automatically in the background once its proposals merge; a genuine disagreement between local and team knowledge surfaces as a conflict, settled locally. A fleet of worker or agent hosts can join the same team domain with no interactive connect step at all: three environment variables - `CRYSTALLINE_DOMAIN_<NAME>`, `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` and `CRYSTALLINE_GITHUB_TOKEN` - register the domain, attach its origin and supply this machine's GitHub identity, so a new node bootstraps the domain itself and starts polling for updates on first start. See [Share knowledge with a team](teams.md#share-knowledge-with-a-team) for the full verb set and the one-time connect flow, and [Configure through environment variables](#configure-through-environment-variables) for the fleet variant.

A team server can also reach GitHub through a GitHub App of its own, and then who may use each team domain follows the repository on GitHub. See [Team server with a GitHub App](#team-server-with-a-github-app).

```mermaid
flowchart LR
    A1[Agent] --> D[Daemon]
    A2[CLI] --> D
    D -->|propose| P[Pull request]
    P -->|reviewed and merged on GitHub| G[GitHub repository]
    G -.->|poller, auto-update| D
    D --> K[Team domain files]
```

## Team server with a GitHub App

A team server can reach GitHub through a GitHub App of its own instead of one person's sign-in. The App reads, pulls and shares every team domain with a short-lived installation token for its repository. Who may use each team domain then follows the repository on GitHub: a person links their GitHub account once, and their role on the repository decides what they may do with the domain here. [Access that follows GitHub](teams.md#access-that-follows-github) describes the rules; this section is about setting it up.

```mermaid
flowchart LR
    P[Person in Fluid] -->|signs in, links GitHub once| S[Team server]
    A[Agent over MCP] --> S
    S -->|installation token: pull, share| R[(GitHub repository)]
    S -->|who may read and write| R
    R -.->|signed webhook: access changed| S
    S --> K[Team domain files and Reflection]
```

**Set it up.**

1. Set `service.public_url` to the address people and GitHub use to reach the server, and turn on collaboration with `crystalline config set github.enabled true`.
2. As an admin, open Administration > GitHub connection in Fluid (the avatar menu, or `/admin/github`) and press Create GitHub App, optionally with the organization that should own it (empty is your own account). Crystalline hands GitHub a manifest with the name `Crystalline <host>`, the callback URL, the four permissions below and, when GitHub can reach `service.public_url`, the webhook. You confirm on GitHub, GitHub sends you back, and Crystalline stores the App. A `service.public_url` on a loopback or private address, on a host name without a dot (such as `kb`), or on a host name under `.local`, `.lan`, `.internal`, `.home.arpa` or `.localhost`, gets an App without a webhook; access changes then take up to five minutes.
3. Press Install on repositories and choose the repositories of your team domains. Install it only where it is needed: see [the installation token's reach](security.md#a-github-app-and-its-tokens).
4. In the App's settings on GitHub, enable Device Flow, so people can link GitHub from a terminal as well. A manifest cannot switch it on.
5. Connect each team domain and say who may read it: `shared` (everyone signed in) or `private` (only people with access to the repository on GitHub). Fluid's connect dialog, `crystalline domain add <name> --origin <owner>/<repo> --readers shared|private` and MCP `add_domain` with `readers` all ask; nothing is defaulted.
6. Each person links their GitHub account from their profile in Fluid (see below).

The Create button is only there while no App is configured. To create a new App, remove the old one first with `crystalline github app remove`. Creating needs `service.public_url`, an admin session and a writable instance. The state handed to GitHub works once, for the browser session that asked, within an hour.

**Save an App from the CLI.** For a server without a browser, save an App you created on GitHub with `crystalline github app set --app-id <id> --client-id <id> --private-key-file <path>`, plus `--client-secret-file <path>` and `--webhook-secret-file <path>` when the App has those secrets. The private key and the secrets are read from files and never from the command line. `set` asks GitHub first whether it accepts the key and refuses an App that GitHub knows under another id. When the keychain cannot be read, `crystalline github app remove` still deletes the file copy and the marker (see [Where credentials and tokens are kept](#where-credentials-and-tokens-are-kept)), so origin operations run again, and says when an App saved in the keychain may remain; run it again once the keychain is unlocked. This is also the way out of a stale marker, for example after the keychain item was deleted by hand. Without a marker an unreadable keychain changes nothing: `origin status` and `doctor` read as on an instance without an App. `crystalline github app status` shows the App (its source, id, client id and slug, which secrets are set, the accounts it is installed on), `crystalline github app remove` deletes it, and a running daemon picks up either change at once. The `configure` tool reports the same App read only.

**Check it.** `crystalline doctor` checks the App: the key parses, GitHub accepts the signed token, the App has the four permissions it needs, the installations can be listed, this machine's clock is within a minute of GitHub's, and a webhook secret is set when `service.public_url` is. A missing permission is named, with the hint to change it in the App's settings on GitHub. GitHub then asks the owner of each installation to accept the new permissions, and the change only works there after that. When a daemon runs, doctor also names each closed domain, the time since GitHub last answered, and a `github.agent_identity` that names an instance admin.

**Linking a person's GitHub account.** With a GitHub App, each signed-in person can link their own GitHub account from their profile in Fluid, viewers included. This uses the App's web flow, so it needs two things: `service.public_url`, and the App's client secret (`--client-secret-file` on `crystalline github app set`, or `CRYSTALLINE_GITHUB_APP_CLIENT_SECRET`; an App created from Fluid has it). In the GitHub App's settings, add `<service.public_url>/api/v1/github/link/callback` as a callback URL, spelled exactly like `service.public_url`. Without `service.public_url` or without the client secret, starting a link answers 409 and names what is missing. The link is bound to the browser session that started it: GitHub sends the browser back to the callback, the session cookie comes with it, and a callback from any other session is refused: nothing is exchanged, and the browser lands on the profile with a sentence that says to connect again. A browser that lost its session on the way lands on the sign-in page and comes back to the profile. The state is good for one callback and ten minutes. A person can also start from an agent session: MCP `configure` with `connect: "github"` answers a single-use link (`<service.public_url>/api/v1/github/link/go?n=...`) that the agent relays, and the person opens it in a browser signed in as the same account, which goes on into the same flow. The link works once within ten minutes, a browser without a session is sent to the sign-in page and back (its single sign-on button comes back too), and a link opened by another account is refused, so a forwarded link never links someone else's GitHub account. Links are kept in the server's memory: a link opened after a restart is not valid any more, and the person asks the agent for a new one. Unlinking revokes the person's token at GitHub; when GitHub cannot be reached the link is still removed here and the answer says to revoke the token in the GitHub settings. An admin can unlink any account with `DELETE /api/v1/users/{name}/github-link`, for example to free a GitHub account that was linked to the wrong Crystalline account.

### Use an existing GitHub App

For infrastructure as code, supply the App through the environment instead of creating it in Fluid: `CRYSTALLINE_GITHUB_APP_ID`, `CRYSTALLINE_GITHUB_APP_CLIENT_ID` and `CRYSTALLINE_GITHUB_APP_PRIVATE_KEY` (all three required together), plus `CRYSTALLINE_GITHUB_APP_CLIENT_SECRET` for linking in the browser and `CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET` for the webhook. The private key and the two secrets have `_FILE` forms (`CRYSTALLINE_GITHUB_APP_PRIVATE_KEY_FILE` and so on), which suit a Docker or Kubernetes secret mounted as a file. See [Configure through environment variables](#configure-through-environment-variables) for each variable.

The variables win over an App saved in the keychain or on disk. While they are set, `crystalline github app set` and `remove` refuse, and Fluid shows the App without the Create button. Nothing from them is written to `config.yaml` or to the state folder.

Check the App's settings on GitHub once:

- Callback URL: `<service.public_url>/api/v1/github/link/callback`, spelled exactly like `service.public_url`.
- Device Flow: enabled, for linking from a terminal.
- Webhook: active, URL `<service.public_url>/api/v1/github/webhook`, with the same secret as `CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET`.
- Repository permissions: Contents read and write, Pull requests read and write, Metadata read.
- Organization permissions: Members read.
- Events: Member, Membership, Organization, Repository and Team. GitHub sends installation events to every App without a subscription.
- Setup URL (optional): `<service.public_url>/api/v1/github/app/setup`, which brings you back to the GitHub connection page in Fluid after an install.
- Request user authorization (OAuth) during installation: off. Crystalline links people through its own flow.

`crystalline doctor` warns when one of the four permissions is missing.

### Where credentials and tokens are kept

- **The App** (its id, client id, private key and secrets), when created in Fluid or saved with `github app set`: in the OS keychain, as the item `github-app` (or `github-app:<host>` for an Enterprise Server). A keychain save also writes `github-app.present` into the origin state folder (`origins/` in the state folder). It holds only the host, so a keychain that later cannot be read refuses origin operations instead of falling back to the instance sign-in. Without a working keychain (a container, a server without a desktop session) the App goes to `origins/github-app.json`, readable by this user only (mode `0600`).
- **An App from the environment** stays in the environment. It is never written anywhere.
- **Installation tokens** are never stored. They live in the daemon's memory, are renewed five minutes before they expire, and are gone on a restart.
- **People's tokens** (the user token of each GitHub link and its refresh token) live in the token store, like the instance's own GitHub token: in the keychain, or without one in `origins/github-token-personal-<name>.json`, readable by this user only.
- **The link records** (which account is linked to which GitHub id and login) live with the accounts: in `web-auth.db` in the state folder, or in the database on [PostgreSQL](#run-on-postgresql).
- **On PostgreSQL** the App, the instance token, the people's tokens and the sign-ins to connected Crystalline servers are not kept in the keychain or the state folder. Each is one row of the table `instance_secret`, sealed with the key in `CRYSTALLINE_SECRET_KEY` (see [Run on PostgreSQL](#run-on-postgresql)). No `github-app.present` marker and no token file is written there, and a file that an earlier run left behind is not read. The start, `status` and `doctor` name such files in a warning, so you can move them away. An App or a token from the environment still wins over a sealed row.

See [What Crystalline writes](security.md#what-crystalline-writes) for the state folder of each platform.

**Keep the origin state folder.** `origins/` holds, for each domain connected through the App, the ids of its repository and of the owner (see [Access that follows GitHub](teams.md#access-that-follows-github)), and without a keychain also the App and the people's tokens. In a container it is under the `/data` volume (`/data/state/crystalline/origins`). Keep that volume across restarts and upgrades. Without a keychain, a lost folder means the App is saved again and every person links GitHub again. And a domain whose repository was transferred on GitHub in the meantime is not noticed, because its recorded ids are gone. `origins/<domain>/` also holds what a [Reflection takeover](reflection.md#move-the-home-to-another-server), or a restore an admin started, leaves: the old folders in `reflections-set-aside/`, which can be the only copy of pages that were not in the backup, and the record that stops this server's backup from writing over another server's changes. On PostgreSQL the App and the tokens are in the database, but these old folders and that record are not. So there a lost folder costs the recorded ids, those old folders and that record.

### Webhooks

With a webhook, a change of who may read a repository takes effect within seconds. Without one, the five minute cache decides. GitHub delivers the events to `POST /api/v1/github/webhook`, signed with the App's webhook secret. The route needs no sign-in, so an authenticating proxy in front of the server must let that one path through: see [Proxy forward auth](#proxy-forward-auth). [Security](security.md#a-github-app-and-its-tokens) says how a delivery is checked.

### GitHub Enterprise Server

Set `github.api_url` to `https://<host>/api/v3`. Every App call goes there, and the browser steps (creating the App, installing it, linking people, the device flow) go to `https://<host>`. Notes:

- Support for an Enterprise Server was tested against a simulated server, not against a real one. Please report what you find.
- Creating the App from Fluid needs Enterprise Server 3.0 or later; with an older server the error names its version. Then create the App on the server by hand and save it with `crystalline github app set` or the environment.
- An App saved for github.com is not used against an Enterprise Server address, and the other way round.
- Commits name a linked person by `<id>+<login>@users.noreply.<host>`. GitHub documents this address form for github.com only, so it may not link to the profile on your server.
- An older server that does not say whether a repository is internal makes Crystalline read an internal repository as private.

## Reflection on a team server

A domain shared through GitHub keeps its [Reflection](reflection.md), its documents for people, on one home instance: the team server whose `service.public_url` is the domain's `reflection_home`. That key is filled in when Reflection is switched on at the team server, so switch it on there and not on a laptop. Switching it off turns `reflections/` into ordinary engram content, which "share changes" then offers, so do not share changes while it is off. To move the home, see [Move the home to another server](reflection.md#move-the-home-to-another-server). Every other instance that holds the domain answers `this domain's Reflection lives at <url>`, and people and agents work on the Reflection at the home.

On PostgreSQL only the active instance serves a Reflection (see [Run on PostgreSQL](#run-on-postgresql)). A standby serves nothing until it takes over. After a takeover the new owner serves the Reflection from its own disk, so it needs the domain folder (see [One home, one backup](reflection.md#one-home-one-backup)).

The home backs the whole `reflections/` folder up to the branch `crystalline/reflections` of the domain's repository. The branch never carries an engram, and sharing engram changes never carries a file under `reflections/`. A runner can work the Reflection's queue on its own, against the home: see [Loop runners](#loop-runners), and [Restore from the backup](reflection.md#restore-from-the-backup) for the way back.

```mermaid
flowchart LR
    people[People, through their agents, the files or the JSON API] -->|edit, comment| home[Team server: the home instance]
    agents[Agents over MCP] -->|reflect, write_reflection, discuss| home
    cron[Scheduled agent run] -->|reflect| home
    home -->|share changes: engrams| main[(GitHub: tracked branch)]
    home -->|backup: reflections/| backup[(GitHub: crystalline/reflections)]
    laptop[A laptop subscribed to the domain] -.->|points to the home| home
```

## Loop runners

The reflect loop and the evolve loop can run without a person starting an agent. Crystalline never starts a program: a runner outside it asks whether work is due, takes a lease, runs a headless agent, shares what the agent changed as a pull request and records the run. With nothing due it ends at once. The full guide is [Run the loops on their own](automation.md).

A runner is one of these:

- `crystalline reflect run` or `crystalline evolve run` from cron, a systemd timer or a CI schedule. It needs Claude Code on the same machine.
- `crystalline reflect watch` as a long-running process: a systemd unit, a login item or one replica in a cluster. It checks the status every minute and runs when something is due.
- A Kubernetes CronJob or a GitHub Actions job in remote mode: `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` point it at the team server, with the `cag_` token of an agent of the loops. [`examples/runner/`](../examples/runner/) has the runner image, [`examples/kubernetes/`](../examples/kubernetes/) the manifests and [`examples/github/`](../examples/github/) the workflow.
- Two Docker containers at home, one per loop, with Claude Code on your own subscription ([`examples/docker-claude/`](../examples/docker-claude/)). Their only way out is a proxy that opens tunnels to two host names, Crystalline and `api.anthropic.com`. See [At home: Claude Code on your subscription](automation.md#at-home-claude-code-on-your-subscription).
- An n8n workflow that calls the same steps through the ctl route and runs its own AI Agent with the MCP Client Tool, with the token of an agent that runs that one loop ([`examples/n8n/`](../examples/n8n/)).
- Reverie, one pod that runs both loops with Claude on Amazon Bedrock and without Claude Code, from a Helm chart ([`reverie/`](../reverie/README.md)). It is new: it ran against a real Crystalline server with a stand-in for the model, not against Bedrock itself or on a cluster yet. Every release since 0.40.3 publishes its image as `ghcr.io/jordiboehme/crystalline-reverie` for amd64 and arm64. See [On Bedrock: Reverie](automation.md#on-bedrock-reverie).

The reflect loop runs against the domain's Reflection home. The evolve loop on a team domain runs against its evolve home, the instance whose `service.public_url` is the MANIFEST's `evolve_home`; the first scheduled evolve run at an instance with an address fills it in (see [One evolve runner per team domain](teams.md#one-evolve-runner-per-team-domain)). On PostgreSQL only the active instance runs it (see [Run on PostgreSQL](#run-on-postgresql)); a standby runs nothing until it takes over. An evolve runner can also be an instance of its own that joins the team domain from its GitHub origin with `CRYSTALLINE_DOMAIN_<NAME>`, `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` and `CRYSTALLINE_GITHUB_TOKEN`, runs and ends; give it a fixed `CRYSTALLINE_SERVICE_PUBLIC_URL`, so it can be the evolve home. A runner that reaches the server by a name people do not use needs that name in the server's `CRYSTALLINE_SERVICE_ALLOWED_HOSTS`.

A domain can also ask its instance to send a signed webhook when work becomes due (`reflect_trigger: webhook`, `evolve_trigger: webhook`), so a runner such as n8n starts without polling. The webhook URL and its secret are instance settings: `automation.webhook.url` and `automation.webhook.secret`.

```mermaid
flowchart LR
    S[Scheduler: CronJob, GitHub Actions, n8n, cron] -->|start| R[Runner]
    W[watch process] --> R
    R -->|status, lease, share, record: ctl route| D[Team server]
    D -.->|signed webhook when work is due| S
    R -->|starts| A[Headless agent]
    A -->|MCP over HTTP with the agent token, during the run| D
    D -->|the run's changes as a pull request| G[(GitHub)]
```

The Docker containers at home have no way out but the proxy:

```mermaid
flowchart LR
    subgraph inside[Network without a way out]
        R1[Runner: reflect]
        R2[Runner: evolve]
    end
    P[Proxy, in both networks]
    subgraph outside[Normal network]
        A[api.anthropic.com]
        C[Crystalline over https]
    end
    R1 -->|port 3128| P
    R2 -->|port 3128| P
    P -->|tunnel, port 443| A
    P -->|tunnel, port 443| C
```

### Agents of the loops

A remote runner acts as an agent of the loops: an identity of its own for scheduled runs, with a `cag_` token. It is not an account, it never signs in and it needs no GitHub link, because its run shares the way the machine's own run does. It needs `auth.mcp` on. An instance admin makes it on the server, and the command prints the token once:

```bash
docker compose exec crystalline crystalline agents add nightly --display "Nightly Curator" --loops reflect
```

The runner needs the `crystalline` binary and Claude Code (`claude` on `PATH`), the server, the token and an Anthropic credential:

```bash
export CRYSTALLINE_REMOTE_URL=https://crystalline.example.com
export CRYSTALLINE_REMOTE_TOKEN=cag_...
export ANTHROPIC_API_KEY=sk-ant-...   # or CLAUDE_CODE_OAUTH_TOKEN for a Claude subscription
crystalline reflect run --domain eng
```

The token ends after 90 days unless `--expires` says otherwise. From 14 days before its end, `crystalline reflect run`, `status` and `watch` print a warning line on the runner (`watch` once a day), and `crystalline doctor` on the server names the token and the agent with no live token. Issue the next token with `crystalline agents token nightly`, put it in the runner's secret, then revoke the old one (see [An agent of the loops](automation.md#an-agent-of-the-loops)).

`crystalline <loop> run` sends the run's domain and loop to the server with every MCP request (`X-Crystalline-Run-Domain` and `X-Crystalline-Run-Loop`), so a write is noted only in that loop's lease. An agent works only during a run: outside a live lease of its loop it reaches the handshake, the lists, its skills and the eight automation verbs of the ctl route, and nothing else. Inside the run it may do its loop's work only on the domain it holds the lease of. An agent with both loops may also write, edit and split engrams in its reflect run there; an agent with only the reflect loop may not. It reaches every domain of the instance for its loops, private ones included. A token lives 90 days by default (`--expires`, up to 365), an agent holds at most two live tokens, and `crystalline agents list` shows when each one expires. An agent token does not work with `crystalline connect`; a runner uses the two variables above. The full rules, the commands and how to move a runner from an account to an agent are in [Who may run a loop](automation.md#who-may-run-a-loop).

Runners that use an account with a `cmt_` token keep working as before; nothing converts them. With a GitHub App such an account still needs its own GitHub link.

A commit of an agent's run names the agent as its author: `<display name> (agent:<name>)`. Its address is the noreply address of the App's bot, which is also the committer. Without an App the share uses the instance's GitHub credential, and the address is the noreply address of that credential's own GitHub account, which GitHub then credits. `generated.by` of an agent's write is `<client>-for-agent:<name>`. On a domain that reviews changes the agent writes into a draft under its own name, and removing the agent ends those drafts and the draft links it gave. See [Sharing as a pull request](automation.md#sharing-as-a-pull-request).

## Run in a container

Crystalline publishes a multi-arch OCI image (`linux/amd64` and `linux/arm64`) to GHCR on every release, for Linux server deployments. macOS and Windows have no OCI container runtime worth targeting here, so those platforms run the native binary (see [Get started](../README.md#get-started) in the README); the container covers the Linux server case.

Two image variants ship under the same name, tag-selected:

| Tag | Size | Embedding model | Best for |
|---|---|---|---|
| `latest` (or a pinned `vX.Y.Z`) | ~15 MB | Downloads in the background on first daemon start (needs egress to huggingface.co once) | The common case: a host with normal internet access, where a short model download on first start is fine |
| `with-model` (or a pinned `vX.Y.Z-with-model`) | ~235 MB | Baked into the image, no download | Air-gapped or otherwise offline hosts, or anywhere semantic search must work from the very first `search` call with no warm-up delay |

Pick `with-model` whenever the host has no outbound network access or the first-start download delay is unwanted; pick the slim `latest` otherwise, since it is the smaller image to pull and update.

A Raspberry Pi 5 is a fine `arm64` host for either variant: the daemon holds about 390 MB of model weights once loaded, an 8 GB board carries the idle daemon and a bulk re-embed of a corpus in the ten-thousand-engram class with room to spare, and a 4 GB board carries the idle daemon comfortably and that same bulk embed with little else running, so the 8 GB board is the one to pick for a corpus that size; a laptop or a desktop notices none of this.

```sh
docker pull ghcr.io/jordiboehme/crystalline:latest
# or: docker pull ghcr.io/jordiboehme/crystalline:with-model

docker run -d \
  --name crystalline \
  -p 7411:7411 \
  -v "$(pwd)/knowledge:/knowledge" \
  -v crystalline-data:/data \
  ghcr.io/jordiboehme/crystalline:latest
```

That one published port carries the browser too: the image serves the web UI built in, so `open http://localhost:7411` lands on Fluid while agents keep speaking MCP to the same address (see [Web UI from the daemon](#web-ui-from-the-daemon) for accounts, TLS and the two toggles). A fresh container has no accounts, so that first visit renders the create-first-admin form. The container binds `0.0.0.0`, which is not loopback, so the form asks for the one-time setup token the daemon prints as it starts: `docker logs crystalline` is where to read it, and a restarted container prints a new one until that first admin exists. To choose the token yourself, set `CRYSTALLINE_SETUP_TOKEN` (or `CRYSTALLINE_SETUP_TOKEN_FILE` for a Docker secret) to at least 32 characters; the daemon then prints only which variable it uses. To skip the form, set `CRYSTALLINE_ADMIN_NAME` and `CRYSTALLINE_ADMIN_PASSWORD_FILE` and the container creates the admin at its first start (see [Team server with Fluid](#team-server-with-fluid)).

What persists where:

- `./knowledge` (bind mount) holds the engrams of every file domain, one subfolder per domain - the durable state for file-backed knowledge, exactly the same markdown-plus-frontmatter files the native binary reads.
- `crystalline-data` (named volume, mounted at `/data`) holds the search index and the embedding model cache. For file domains those two are fully rebuildable: losing them costs a `crystalline reindex --full` (a lost volume leaves no index to destroy, so the ordinary rebuild does the whole job; the `--wipe` recovery path is for a database that is still there and will not open) and a model re-download (skipped entirely on `with-model`, since its model lives outside `/data` and is never affected by the volume), never knowledge. Four things on this volume are not rebuildable, though. If you run virtual domains, their engrams are the source of truth and live here, so back this volume up or `crystalline domain export` them to the bind mount to keep a file copy, or download the domain as a zip from Fluid's domain page (admin). `web-auth.db` holds the JSON API's accounts and sessions, which are data rather than derived state: losing it means creating every user again with `crystalline users add`. On [PostgreSQL](#run-on-postgresql) the accounts live in the database instead and this file is not used. And for a domain in [review mode](teams.md#review-mode), every actor's private drafts are journaled under the daemon's state directory on this same volume rather than in the bind-mounted folder - they are unshared knowledge that exists nowhere else, so losing this volume loses them too, not merely an index to rebuild. With a [GitHub App](#team-server-with-a-github-app), the origin state under `/data/state/crystalline/origins` holds the App, the people's GitHub tokens (a container has no keychain) and the recorded ids of each connected repository: losing it means saving the App and linking every person again. On [PostgreSQL](#run-on-postgresql) the App and the tokens are sealed in the database instead.

Local domains created from Fluid land under the server's domains root, which defaults to `~/.crystalline` in the daemon's home. In the image that is `/home/nonroot/.crystalline`, which is not on the volume, so in a container set `CRYSTALLINE_DOMAINS_ROOT` to a persistent path (a bind mount, or a folder under the `/data` volume such as `/data/domains`) so UI-created domains survive the container.

The maintenance pending state lives in the daemon's state directory, so a containerized daemon paired with a host-side Stop hook never arms the pending ask: the two processes see different state directories, and the domains one records a human writing to are not the ones the other reads before it nudges. The hook still asks on its weekly arm, from its own clock on the host.

The per-prompt recall hook has the same split: it looks for the daemon's socket in the host's state directory, finds none beside a containerized daemon and stays silent.

The image runs as the non-root user `65532:65532` and ships `/data` owned by it, so an empty named volume mounted there is writable from the first start: Docker copies the image directory's ownership into the volume when it initializes it. A bind mount never inherits that - the host directory keeps its own ownership - so a host folder mounted at `/data` instead of a named volume has to be made writable by that uid first, or the daemon cannot create its state directory and the container restarts in a loop:

```sh
mkdir -p ./crystalline-data
sudo chown 65532:65532 ./crystalline-data
```

The same applies to the bind-mounted knowledge folder whenever the daemon writes into it (an agent's `write_engram`, or the generated `index.md` files), which includes the case where `docker run` creates a missing bind-mount source itself: Docker creates it root-owned. A named volume put in that folder's place is no different, because the ownership Docker copies into a fresh volume is the mount point's in the image and the image ships no `/knowledge`: it comes up root-owned exactly like a bind-mount source Docker created, so give it to the daemon's uid once - `docker run --rm -v crystalline-knowledge:/knowledge alpine chown -R 65532:65532 /knowledge`, from an image that has a shell, since Crystalline's is distroless - before `domain init` writes anything into it. A knowledge folder mounted read-only, as in `compose.git-sync.yaml`, needs nothing.

The `with-model` variant sets `CRYSTALLINE_MODELS_DIR` (also settable directly, on any install, to relocate the model cache anywhere else) to a path outside `/data` so the baked model is never shadowed by the `/data` volume mount. The bundled model is [ibm-granite/granite-embedding-97m-multilingual-r2](https://huggingface.co/ibm-granite/granite-embedding-97m-multilingual-r2), Apache-2.0 licensed. The image bundles no NLI checkpoint: a profile other than `off` for `evolve.contradictions` downloads one into `CRYSTALLINE_MODELS_DIR` on the first pass, so that directory must be writable then, or hold the checkpoint already (see [Air-gapped or egress-restricted](#air-gapped-or-egress-restricted)).

A daemon prunes the model directories its configured embedding model does not use right after that model loads, but only among the models Crystalline itself can download; a directory for anything else in `CRYSTALLINE_MODELS_DIR` is never touched. The models Crystalline can download include the NLI checkpoints of the contradiction check: the daemon keeps the one the `evolve.contradictions` profile uses and removes the others, all of them while the setting is `off`, even when another Hugging Face tool put them there. So a shared cache is safe to point Crystalline at, with two exceptions. Another tool's copy of one of those NLI checkpoints is removed. And two daemons sharing one host's `CRYSTALLINE_MODELS_DIR` but configured with different `embeddings.model` values would each delete the other's weights and re-download them on every start, because both models are ones Crystalline knows; give such hosts separate `CRYSTALLINE_MODELS_DIR` values. A read-only instance never prunes, and neither does one configured for a remote embedding provider.

Both variants ship a built-in Docker `HEALTHCHECK` that probes `GET /health` with no shell involved (the image is distroless), so `docker ps` reports health directly and a Compose service can gate on `condition: service_healthy`. External monitors (a Kubernetes `httpGet` probe, an uptime checker such as Gatus, a load balancer) can probe the same `/health` endpoint directly rather than going through Docker's own health state. `/health` answers with a `role` field: `active` for a normal instance, `standby` for an instance that waits for a PostgreSQL database another instance owns (see [Run on PostgreSQL](#run-on-postgresql)). A standby is alive, so `/health` stays 200 for it. `GET /ready` answers 200 once the instance serves requests and 503 for a standby, so use `/ready` to decide where traffic goes.

On Kubernetes, run one replica with the `Recreate` strategy. A `RollingUpdate` starts the new pod before it stops the old one, and the new pod then waits as a standby that is never ready, so the rollout never finishes. Probe `/health` for liveness and `/ready` for readiness:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: crystalline
spec:
  replicas: 1
  strategy:
    type: Recreate
  selector:
    matchLabels:
      app: crystalline
  template:
    metadata:
      labels:
        app: crystalline
    spec:
      terminationGracePeriodSeconds: 75
      containers:
        - name: crystalline
          image: ghcr.io/jordiboehme/crystalline:latest
          ports:
            - containerPort: 7411
          env:
            - name: CRYSTALLINE_SERVICE_HTTP
              value: "0.0.0.0:7411"
            - name: CRYSTALLINE_AUTH_MCP
              value: "true"
            - name: CRYSTALLINE_DATABASE_BACKEND
              value: postgres
            - name: CRYSTALLINE_DATABASE_URL
              valueFrom:
                secretKeyRef:
                  name: crystalline-db
                  key: url
            - name: CRYSTALLINE_SECRET_KEY
              valueFrom:
                secretKeyRef:
                  name: crystalline-db
                  key: secret-key
          livenessProbe:
            httpGet:
              path: /health
              port: 7411
          readinessProbe:
            httpGet:
              path: /ready
              port: 7411
```

A graceful stop waits up to 60 seconds for a running share, so the grace period is 75 seconds. With the Kubernetes default of 30 seconds a rollout cuts a running share. See [Stopping and restarting](operations.md#stopping-and-restarting).

The secret `crystalline-db` holds the database URL and the secret key, for example `kubectl create secret generic crystalline-db --from-literal=url=postgres://... --from-literal=secret-key="$(openssl rand -base64 32)"`. Run commands in the pod, for example `kubectl exec deploy/crystalline -- crystalline users add agent-build --role editor --mcp-token build`.

Sample Compose files ship under [`examples/docker/`](../examples/docker/), and the one deployment that is meant to be run rather than read from under [`deploy/`](../deploy/):

- **`compose.yaml`** - the single-container setup above, plus a commented one-shot `domain init` / `domain add` recipe for bootstrapping a fresh domain (`domain add` indexes it immediately, routed to the running daemon over the shared `/data` volume).
- **`compose.git-sync.yaml`** - a scale-deployment variant that adds a sidecar keeping the knowledge folder synced from a git remote every 60 seconds, mounted read-only into Crystalline. This is the pattern for a team that manages engrams as a reviewed git repository rather than writing into the container directly.
- **`compose.postgres.yaml`** - the [Run on PostgreSQL](#run-on-postgresql) setup: a Postgres service with pgvector plus one Crystalline instance pointed at it via environment variables, and a commented standby that waits for the first one and takes over when it stops. Reach for it when a container has no volume and must keep its accounts and sessions over a redeploy.
- **`deploy/fluid/docker-compose.yml`** - the [Team server with Fluid](#team-server-with-fluid) setup: the daemon plus the browser UI on port 80, with the first-admin bootstrap in a comment. It can build the Fluid image locally (`docker compose build fluid`) as well as pull it.

All four set `CRYSTALLINE_AUTH_MCP=true`, so every agent that connects over HTTP signs in with a personal MCP token (see [Authenticated agents](#authenticated-agents)). Give an agent its own account and token with `docker compose -f <file> exec crystalline crystalline users add agent-build --role editor --mcp-token build`; the token is printed once. The `docker run` line above does not set it, and it does not need to: since 0.40.0 an unset `auth.mcp` is on where the daemon binds an address other machines can reach, such as the image's `0.0.0.0`. The start log says so in one line: `MCP sign-in is on because this server listens on 0.0.0.0:7411`. Only `CRYSTALLINE_AUTH_MCP=false` serves anyone who can reach the published port with no sign-in, and a daemon that does that logs a warning at every start.

### Configure through environment variables

An immutable image with no `config.yaml` to mount or edit configures purely through the environment: every settings key maps mechanically to `CRYSTALLINE_` plus the key uppercased with dots replaced by underscores (`github.enabled` becomes `CRYSTALLINE_GITHUB_ENABLED`), plus a handful of variables covering what has no settings-registry key of its own:

| Variable | Maps to | Notes |
|---|---|---|
| `CRYSTALLINE_SERVICE_READ_ONLY` | `service.read_only` | `serve --read-only` still forces it on |
| `CRYSTALLINE_SERVICE_HTTP` | `service.http` | the HTTP endpoint carrying MCP, the JSON API and the web UI: on at `127.0.0.1:7411` by default, `false` turns it off, `true` spells the default out, or give it a `host:port` to bind instead. `serve --http` wins over it, `serve --http off` closes it - but only for that one invocation, and a `serve` whose flag disagrees with this value says so at startup |
| `CRYSTALLINE_SERVICE_UI` | `service.ui` | `true` (default) serves the embedded Fluid web UI on the HTTP endpoint; `false` serves the JSON API and MCP only, the shape a separate Fluid deployment fronts. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_SERVICE_API` | `service.api` | `true` (default) serves the JSON API under `/api/v1`; `false` leaves MCP and `GET /health` alone on the port and disables the web UI with it, since a UI without its API is a shell that can only render a login error. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` | `service.allowed_hosts` | comma-separated `Host` allow-list for the MCP endpoint and the JSON API (the GitHub App's webhook excepted); loopback and the host of `service.public_url` are always allowed and a single `*` allows any Host; `serve --allowed-host` wins over it. A browser `Origin` on an MCP request has to name one of the same hosts, over `http` or `https`; a request without `Origin` is not affected. **With `auth.oauth` in effect this key does a second job**: a derived origin - what both well-known documents publish and what an authorization records as a grant's audience - is named only for a `Host` on this list, and a request arriving at any other is answered `403` rather than handed a document naming it. An `auth.oidc.redirect_uri` override is exempt, being the operator's own answer to what this instance is called. See [MCP clients over OAuth](#mcp-clients-over-oauth) |
| `CRYSTALLINE_SERVICE_PUBLIC_URL` | `service.public_url` | the address people open the Fluid web UI at, for example `https://knowledge.example.com`: an absolute `http` or `https` url with no query or fragment, used verbatim as the base of every `web_url` the tools hand back and as the OAuth resource identifier. A path such as `https://example.com/crystalline` serves the whole server under it (see [Under a path](#under-a-path)): each segment uses lower-case letters, digits, `.`, `_` and `-`, a trailing slash is dropped, and a first segment the server answers at itself (`api`, `assets`, `health`, `.well-known`, a page of the web UI) is refused. Unset (default) derives the address per caller - from the request's `Host` and forwarded scheme for an HTTP client, from the bound port as loopback for a local one - and a caller it cannot be derived for gets a `web_url_note` instead of a link, saying the operator sets the address with the crystalline CLI. An instance served over plain `http` on a non-loopback address still derives an `https` address it does not serve, so set this key there. Set it where a proxy rewrites the `Host`, in a container whose outside port is not its inside port, or where a separate Fluid deployment fronts an API-only daemon. `0.0.0.0` and `::` are refused: a bind wildcard is not an address. Setting the key through `crystalline config set` refuses a value that cannot work, so the mistake is caught while somebody is reading; a value that cannot work arriving through this variable or hand-edited into `config.yaml` is ignored instead, with one startup warning naming the key, the value and the reason, and the address falls back to being derived per caller. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_SERVICE_RESPONSE_FORMAT` | `service.response_format` | `toon` (token-efficient list results, default) or `json` |
| `CRYSTALLINE_SKILLS_SERVE` | `skills.serve` | `auto` (default), `true` or `false`. Governs the agent skills over MCP: the `skills` tool, `skill://` resources, the Skills extension (`skills/list`) and the onboarding and connector prompts. `false` does not declare the extension and serves no domain skills; `auto` declares it for every harness. `auto` serves them to every client except a stdio session spawned by a harness this machine has already onboarded that gets the skills as files, when a live check confirmed that the harness loads them as files (Claude Code, Codex and Copilot today). A session of an onboarded harness gets its routing block from its own hook, so it gets a one-line pointer instead of the full instructions block, whether it gets the skills as files or over MCP. That is resolved by the spawned `crystalline mcp` process, from the `--harness <name>` argument `crystalline install` writes into the harness's MCP registration plus the local install receipt, never from anything the connecting client says. `true` always serves them, `false` never does. Read once when the daemon starts, like `service.read_only`, so a `configure` write applies at the next start. See [The stdio and HTTP surfaces can differ](#the-stdio-and-http-surfaces-can-differ) |
| `CRYSTALLINE_DATABASE_BACKEND` | `database.backend` | `turso` or `postgres` |
| `CRYSTALLINE_DATABASE_URL` | `database.url` | may carry a password, so it is always treated as a secret: `config show` renders it as `(set)` whatever it holds, an embedded-backend file path included, and `crystalline doctor` reports the variable as set without its value |
| `CRYSTALLINE_SECRET_KEY` | n/a, environment only | the 32 byte key the secrets are sealed with on PostgreSQL, as base64 (`openssl rand -base64 32`) or as 64 hex characters. Required with `database.backend: postgres`: a `serve` without it does not start. Ignored on the embedded backend, with one warning. Never logged; only its id (the first 16 hex characters of its SHA-256) is. See [Run on PostgreSQL](#run-on-postgresql) |
| `CRYSTALLINE_SECRET_KEY_FILE` | n/a, environment only | a path to a file holding that key (a Docker or Kubernetes secret); set one of the two, never both. Surrounding whitespace is dropped |
| `CRYSTALLINE_DATABASE_SCHEMA` | `database.schema` | the Postgres schema every connection uses, a plain lowercase identifier (letters, digits and `_`, not starting with a digit, at most 63 bytes); unset means the database default. Ignored on the embedded backend. Use it, not URL `options` or a role default `search_path`, to keep several teams apart on one database |
| `CRYSTALLINE_DATABASE_IAM_AUTH` | `database.iam_auth` | `true` signs in to Postgres with an RDS IAM authentication token instead of a password (default `false`). The URL then names the user and no password, and needs `sslmode=verify-full` (or `verify-ca`) with `sslrootcert`. Refused on the embedded backend and in a build without the `rds-iam` feature. See [Use RDS IAM authentication for the database](#use-rds-iam-authentication-for-the-database) |
| `CRYSTALLINE_DATABASE_IAM_REGION` | `database.iam_region` | the AWS Region the token is signed for, for example `eu-central-1`; unset reads it from the RDS endpoint in the URL, then from the AWS chain |
| `CRYSTALLINE_DATABASE_IAM_HOST` | `database.iam_host` | the RDS endpoint the token is signed for, as `host` or `host:port`, when the URL names another host or port (a custom DNS name, a tunnel); unset signs for the host and port the connection uses |
| `CRYSTALLINE_EMBEDDINGS_PROVIDER` | `embeddings.provider` | `local` (the default when no provider is set), `openai-compatible` or `bedrock`. Like the other `CRYSTALLINE_EMBEDDINGS_*` variables except `CRYSTALLINE_EMBEDDINGS_ACCELERATION` it is no settings key: it is read at start and wins over the same key in `config.yaml`. Without an `embeddings` block in `config.yaml`, set the provider and the model together. A block that fails the checks of `config.yaml` stops the start, and the message names the variables. See [Embeddings through Amazon Bedrock](#embeddings-through-amazon-bedrock) |
| `CRYSTALLINE_EMBEDDINGS_MODEL` | `embeddings.model` | the model ID, for example `us.cohere.embed-v4:0` for Bedrock. A new model means that every engram is embedded again |
| `CRYSTALLINE_EMBEDDINGS_ENDPOINT` | `embeddings.endpoint` | the endpoint of a remote provider, or the URL of a VPC endpoint for `bedrock-runtime` |
| `CRYSTALLINE_EMBEDDINGS_API_KEY_ENV` | `embeddings.api_key_env` | the name of the environment variable that holds the API key of an `openai-compatible` provider. It names a variable and holds no key, so `crystalline doctor` shows it |
| `CRYSTALLINE_EMBEDDINGS_REGION` | `embeddings.region` | the AWS Region of the Bedrock endpoint. Unset means the AWS chain decides (`AWS_REGION`, then the profile) |
| `CRYSTALLINE_EMBEDDINGS_DIMENSIONS` | `embeddings.dimensions` | a whole number. For `bedrock` 256, 512, 1024 or 1536, default 1024. The other providers ignore it. A value that is not a number stops the start |
| `CRYSTALLINE_EMBEDDINGS_BACKGROUND_REQUESTS_PER_MINUTE` | `embeddings.background_requests_per_minute` | a positive whole number: the most provider calls a minute the background embedding pass may make on this instance. Unset means no cap, except for `bedrock`, where it means 30. A value that is not a positive whole number stops the start |
| `CRYSTALLINE_EMBEDDINGS_ACCELERATION` | `embeddings.acceleration` | `auto` (the default) or `off`. `off` keeps both local models on the CPU, on an Apple Silicon Mac and on Windows with the [GPU add-on](#windows-with-the-gpu-add-on), also with a remote embedding provider. This one is a settings key, so `crystalline config set`, `configure` and the web UI can change it. Applies at the next daemon start. Unset it before you go back to 0.42.1 with the settings in PostgreSQL, see [Run on PostgreSQL](#run-on-postgresql) |
| `CRYSTALLINE_GITHUB_ENABLED` and the other `github.*` keys | `github.enabled`, `github.poll_secs`, `github.api_url`, `github.oauth_client_id` | `github.stacks`, `github.share_identity` and `github.agent_identity` are `github.*` keys too and have their own rows below |
| `CRYSTALLINE_GITHUB_STACKS` | `github.stacks` | `true` (default) lets a share stack a new proposal on the domain's open one where the forge serves stacked pull requests, so each share gets its own focused review and reviewers merge the chain bottom-up; `false` keeps one proposal per domain, updated in place |
| `CRYSTALLINE_GITHUB_SHARE_IDENTITY` | `github.share_identity` | `instance` credentials everything with the one connected instance token or the GitHub App; `personal` credentials every origin write with the acting person's own connected GitHub identity, while pulling stays on the instance credential. Unset: `personal` with a GitHub App configured, `instance` without one. On a server with an App and no key, a scheduled reflect or evolve run with no account goes through the App, so its bot opens the proposal. With an explicit `personal` such a run needs `crystalline connect github --personal`, and `crystalline doctor` says when that is missing. A value this variable sets that this build does not know stops the daemon at startup naming the variable, the same check `config set` makes. Only a hand-edited value in `config.yaml` that this build does not know reads as `instance`, so a typo there never flips the mode |
| `CRYSTALLINE_GITHUB_AGENT_IDENTITY` | `github.agent_identity` | the Crystalline account whose connected GitHub identity unauthenticated agent shares over HTTP MCP run under in personal mode - typically a bot account an admin connected. Consulted only where agents are not made to authenticate: with `auth.mcp` on, an agent shares as the account it authenticated as. With a GitHub App it is also the account the MCP open tier acts as on domains GitHub governs, with that account's GitHub role and never more than editor, even when that account is an instance admin. Unset (default) means those shares are refused rather than falling back to the instance token, and the open tier is an anonymous visitor on such a domain; an empty value is no override, so clearing a configured name happens through `configure` or `config set`. Lowercase letters, digits, `.`, `_` and `-` only |
| `CRYSTALLINE_SEARCH_SALIENCE_WEIGHT` | `search.salience_weight` | 0.0 to 1.0 (default 0.15); how strongly a salient engram is lifted in hybrid ranking; a hit found only by meaning, not by its words, gets a smaller share of it |
| `CRYSTALLINE_SEARCH_RETIRED_WEIGHT` | `search.retired_weight` | 0.0 to 1.0 (default 0.6, 1.0 disables); the ranking multiplier for deprecated, superseded, archived or legacy engrams |
| `CRYSTALLINE_IDENTITY_ACTOR` | `identity.actor` | who is recorded as the writer of an engram (`generated.by`), for example `team-bot/1.0` or `human:jordi`; unset means the connected MCP client identifies itself |
| `CRYSTALLINE_INDEX_FILES` | `index.files` | `true` (default) keeps a generated `index.md` in every folder of a file domain |
| `CRYSTALLINE_CAPTURE_SIMILAR` | `capture.similar` | attach the nearest existing engrams to every `write_engram` and content `edit_engram` receipt as a `similar` list with guidance to merge, supersede, link or ignore them (default `true`); `false` switches the advisory off everywhere, MCP and Fluid alike |
| `CRYSTALLINE_EVOLVE_CONTRADICTIONS` | `evolve.contradictions` | `off` (default) or `full`: the daemon reads the observation lines of related engrams with a local NLI model after each embedding pass, and `evolve` raises `V302` for a pair the model reads as a possible contradiction, a question and never a verdict. `full` runs mDeBERTa-v3-base-xnli-multilingual-nli-2mil7 (German, English and mixed, a 558 MB download, about 550 MB on disk). A loaded model adds about 2.6 GB of memory on the CPU (Linux, Windows, Intel Mac, Raspberry Pi) and about 1.8 GB on Apple Silicon, up to about 3.2 GB while it scores there (on Windows it can run on a graphics card, see [Windows with the GPU add-on](#windows-with-the-gpu-add-on)), and the daemon unloads it after 10 to 15 idle minutes. A pair counts at a contradiction probability of 0.95 or more, and the model can be wrong. `full` needs a build with the `local-embeddings` feature (every published image and binary has it) and downloads its model on first use into the same cache as the embedding model. At each start the daemon keeps only the configured profile's checkpoint in that cache, or none at all while the setting is `off`, and removes the other known NLI checkpoints, including another Hugging Face tool's copy of them if the cache directory is shared. A read-only instance and one with a remote embedding provider skip this pruning and leave the cache as it is. A changed profile rescores every pair, and the next daemon start removes the previous profile's checkpoint. Switching it back to `off` deletes the stored scores on the daemon's next pass, and the observation line vectors too on the embedded database. On PostgreSQL it works the same with one instance as with several: it deletes only the scores of the file domains this instance hosts, once the startup sync has claimed them, and keeps the line vectors, unread while the check is off. It never deletes a virtual domain's scores there, which stay until the domain is removed. On PostgreSQL only the active instance scores a virtual domain. After a takeover the new owner finds the pairs the old one already scored |
| `CRYSTALLINE_RECALL_ENABLED` | `recall.enabled` | `true` (default) lets the per-prompt hook that `crystalline install` wires hand the agent the engrams that may apply to each prompt; it works today in Claude Code and Codex, while Copilot gets the same hook entry but has no channel yet for its output. `false` keeps the hook installed but silent |
| `CRYSTALLINE_RECALL_LIMIT` | `recall.limit` | 1 to 5 (default 3); how many engrams the per-prompt hook may name at once |
| `CRYSTALLINE_RECALL_MIN_SCORE` | `recall.min_score` | 0.0 to 1.0 (default 0.69); the hybrid score an engram must reach before the per-prompt hook names it |
| `CRYSTALLINE_UPDATE_CHECK` | `update.check` | `true` lets the daemon check the public release feed once a day for a newer stable release and say so at session start; `false` (default) makes no request. The lookup sends no token and installs nothing: GitHub sees the address, the User-Agent `crystalline/<version>` and, after the first answer, the ETag it gave back (`If-None-Match`). A proxy is read from the environment only (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`), not from the Windows or macOS proxy settings. A systemd service reads it from `/etc/default/crystalline`. `crystalline install` in a terminal asks once per machine whether to turn it on, unless it is set already; `crystalline update auto on` or `off` changes it later |
| `CRYSTALLINE_UPDATE_MIN_AGE_HOURS` | `update.min_age_hours` | 0 to 720 (default 24); how many hours a release must be old before the check offers it |
| `CRYSTALLINE_REFLECTION_CITE_SHARED` | `reflection.cite_shared` | `on` (default) or `off`. `on`: a Reflection page may cite another shared domain on this server even when some of its readers read only the Reflection (an account at knowledge `none` with a Reflection level). `off`: every reader of the page must read the source's engrams. A private source always needs that. Changed only by the operator (CLI, `config.yaml` or this variable). See [Sources from other domains](reflection.md#sources-from-other-domains) |
| `CRYSTALLINE_REFLECTION_BACKUP_SOURCES` | `reflection.backup_sources` | `full` (default), `hold_back` or `refuse`: what happens to a page backed up to GitHub that cites a domain some reader of its repository may not read (a local or virtual domain, or another repository). `full` backs it up like any other page, so that text reaches everyone who can read the repository, the whole internet for a public one, and so do an unattended run's thread answers and engram writes. `hold_back` serves the page here and leaves it out of the backup. `refuse` refuses the write. Under `hold_back` and `refuse` an unattended run reads no such domain. Changed only by the operator (CLI, `config.yaml` or this variable). See [Sources from other domains](reflection.md#sources-from-other-domains) |
| `NO_UPDATE_NOTIFIER` | n/a, environment only | any value but an empty one in the daemon's environment keeps its update check off whatever `update.check` says; `CI` set to a value there does the same, and so do a Docker install and the Claude Desktop-only bundle (the standard extension starts the installed `crystalline` and keeps its check). The daemon reads its environment once at start, and a daemon inherits the environment of the client that started it, so set it where the daemon starts. `crystalline status` then says why the check is off |
| `CRYSTALLINE_REMOTE_DEADLINE_MS` | `remote.deadline_ms` | 100 to 60000 (default 3000); how long a call over all domains waits for each connected server before its domains are left out of that answer and named. See [A local Crystalline with domains from shared servers](#a-local-crystalline-with-domains-from-shared-servers) |
| `CRYSTALLINE_AUTH_TRUSTED_HEADER` | `auth.trusted_header` | the request header a trusted reverse proxy sets to name the already-authenticated user, for example `remote-user`. Unset (default) means no header is believed, whatever a client sends; an account named by a configured header is created at viewer role the first time it is seen. Only safe when the proxy in front of Crystalline strips the header from client requests and sets it itself. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_PROXY_HEADERS` | `auth.proxy_headers` | `true` trusts the standard forward-auth quartet a reverse proxy sets - `Remote-User` names the person, `Remote-Name` and `Remote-Email` say how to show them, `Remote-Groups` is parsed and ignored until claim mapping exists. `false` (default) believes none of them, whatever a client sends. **Trust-the-proxy: only safe when Crystalline is unreachable except through that proxy and the proxy strips client-supplied copies of those headers.** Mutually exclusive with `CRYSTALLINE_AUTH_TRUSTED_HEADER`; setting both leaves the HTTP endpoint refusing to start (a warning names both keys and says to pick one) while the daemon keeps running and MCP over stdio is unaffected. See [Proxy forward auth](#proxy-forward-auth). Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_ANONYMOUS` | `auth.anonymous` | `true` serves JSON API requests that carry no identity at all, at viewer level; `false` (default) answers them `401`. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_MCP` | `auth.mcp` | `true` requires every MCP connection over HTTP to authenticate with a personal MCP token: a request without a valid `Authorization: Bearer cmt_...` header is answered `401` before the transport sees it, so no session ever opens. The challenge that `401` carries follows whether OAuth is served beside it: a bare `WWW-Authenticate: Bearer` with `auth.oauth` off, and one naming `resource_metadata` where it is on - which is what an unset `auth.oauth` derives to wherever the UI is served, see [MCP clients over OAuth](#mcp-clients-over-oauth). A signed-in user issues a token in Fluid under profile > Agent access; an admin issues one for any account from the CLI. `false` is the legacy open tier, where any client that can reach the port is served. Unset (default), it follows the address the HTTP endpoint binds: on where other machines can reach it (anything but loopback, such as `0.0.0.0` in the image, `::`, a LAN address or a host name), off on loopback (`127.0.0.0/8`, `::1`, `localhost`) and with no HTTP endpoint. A loopback bind behind a reverse proxy counts as reachable when `service.public_url` names a host that is not loopback (see [TLS in front of the daemon](#tls-in-front-of-the-daemon)); the start log then says `MCP sign-in is on because this server is published at <host>`. The address is the one the daemon actually binds, from `serve --http`, `CRYSTALLINE_SERVICE_HTTP` or `service.http`. A start with it on there logs `MCP sign-in is on because this server listens on <addr>` with `source=default` or `source=config`; an explicit `false` on such an address logs a warning at every start instead. `crystalline status` and `crystalline doctor` show the value and where it came from, for example `auth.mcp: on (default, listens on 0.0.0.0:7411)`, `on (default, public URL kb.example.com)`, `on (set)`, `off (default, loopback)`, `off (default, no HTTP endpoint)` or `off (set)`. The Agents page in Fluid shows the same line without the address and the host, which are operator settings: `on (default, listens on the network)` or `on (default, public URL)`. The compose files under `examples/docker/` and `deploy/` set it to `true`. Local stdio clients are unaffected: those are the machine owner. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OAUTH` | `auth.oauth` | Serve OAuth for MCP clients: the well-known metadata, dynamic client registration, authorization with a consent page and a token endpoint, so a hosted client such as Claude.ai connects without a pasted token. Unset (default) follows the effective `auth.mcp`, the one derived from the bind address included: on where every agent authenticates and the UI is served, off otherwise. `false` turns it off outright. `true` insists, and needs `auth.mcp`, since the tokens it issues are checked at that gate, `service.api`, since its endpoints live under `/api/v1`, and `service.ui`, since the authorization leg redirects the browser to the consent page at `/authorize`, a Fluid route - with any of the three off the daemon refuses to start. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_MAX_USERS` | `auth.max_users` | how many accounts external provisioning may mint in total - the trusted header, the forward-auth headers and single sign-on all count against it (default 100). A new invite link is refused once the accounts plus the pending links reach it, and redeeming a link that makes an account is refused once the accounts reach it. Only minting a *new* account (or a new invite link) is refused past the cap, and the person reads a plain sentence while the log names this setting; an existing account always resolves, and `crystalline users` is never capped. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_LOGIN_FREE_ATTEMPTS` | `auth.login.free_attempts` | how many consecutive failed sign-ins a name may make before each further one is delayed (default 3). The count is kept per submitted name, whether or not an account by that name exists, and a successful sign-in clears it. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_LOGIN_MAX_DELAY` | `auth.login.max_delay` | how many seconds the delay on a failing name may grow to before a `429` with `Retry-After` is sent instead (default 8). The delay doubles from one second. `0` turns the whole throttle off, which is why there is no separate switch. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_INVITES_MANAGERS` | `auth.invites.managers` | `true` lets the owner or a manager of a private domain make invite links to that domain; `false` (default) leaves invite links to admins. See [Invite links](#invite-links). Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OIDC_ISSUER` | `auth.oidc.issuer` | the single sign-on provider's issuer url, the one discovery appends `/.well-known/openid-configuration` to. Unset (default) means SSO is off and only the local accounts sign in: single sign-on is opt-in on top of them, never a replacement. On Entra this is the tenant-specific url `https://login.microsoftonline.com/<your-tenant-id>/v2.0`; the tenant-independent `{tenantid}` template a portal page shows, and the `common`, `organizations` and `consumers` endpoints, are all refused with a correction naming the fix (see [Enterprise SSO](#enterprise-sso)'s Entra notes). Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OIDC_CLIENT_ID` | `auth.oidc.client_id` | the client id (application id) the provider issued for this Crystalline instance. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET` | `auth.oidc.client_secret` | the client secret that goes with the client id. A credential, and it is never echoed back: `crystalline config show` renders it as `(set)`, and `crystalline doctor` reports the variable as set without its value. Setting it here is how a deployment keeps the secret out of `config.yaml` entirely; the variable wins over a value in the file either way. Read once when the HTTP surface starts, like `service.read_only`. The file form `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE` reads it from a Docker secret |
| `CRYSTALLINE_AUTH_OIDC_NAME` | `auth.oidc.name` | the provider's display name, the label on the sign-in button. Unset means the generic wording. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OIDC_SCOPES` | `auth.oidc.scopes` | the scopes requested at authorization, space separated. Unset means the standard set. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OIDC_DEFAULT_ROLE` | `auth.oidc.default_role` | the role an account provisioned through single sign-on is created at: `none`, `viewer`, `editor` or `admin`. Unset means `viewer`, the least privileged one. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTH_OIDC_REDIRECT_URI` | `auth.oidc.redirect_uri` | the address the provider sends the browser back to, used verbatim instead of the one derived from each request's `Host` and forwarded scheme. An absolute `https` url (`http` only on loopback) ending in `/api/v1/auth/oidc/callback`, under the path of `service.public_url` when it has one, with no query and no fragment, spelled exactly as it is registered with the provider. Unset (default) derives it per request, which is right wherever the browser reaches this instance at the address the request says it does; set it where a proxy rewrites the `Host` and cannot be made to forward the public one. A value that cannot work leaves single sign-on off with a startup warning naming the key, rather than failing every sign-in at the provider's error page. **With `auth.oauth` on this key does a second job**: its origin (scheme, host and port, the callback path dropped) is the OAuth resource identifier, so it is what both well-known documents publish as `resource` and `issuer` and the audience every access token is minted for and checked against; unset, that identifier is derived from each request's `Host` by the same rule, and a value that cannot be parsed as an absolute `http` or `https` url falls back to that derivation with a startup warning. `service.public_url` outranks it as the OAuth resource identifier when both are set. A callback address under a path is accepted only when the path before `/api/v1/auth/oidc/callback` equals the path of `service.public_url` (`crystalline config set` and `crystalline config unset` refuse a pair that disagrees, naming both values; at startup a pair that disagrees leaves single sign-on off with a warning), so the origin rule above is the one that applies to an instance without `service.public_url`. Read once when the HTTP surface starts, like `service.read_only` |
| `CRYSTALLINE_AUTOMATION_WEBHOOK_URL` | `automation.webhook.url` | where this instance posts a signed webhook when reflect or evolve work is waiting, so a runner (a scheduled job with an agent, for example) starts. An `http://` or `https://` url. Unset (default) means no webhook is sent, whatever a domain's `reflect_trigger` and `evolve_trigger` say. Changed only with the CLI or the environment, never by an agent through `configure` |
| `CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET` | `automation.webhook.secret` | the secret the webhook body is signed with, so the receiver can check that it came from this instance. A credential, and it is never echoed back: `crystalline config show` renders it as `(set)`. The variable wins over a value in the file. The file form `CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET_FILE` reads it from a Docker secret |
| `CRYSTALLINE_AUTOMATION_EVOLVE_THRESHOLD` | `automation.evolve_threshold` | how many mechanical maintenance findings make the evolve trigger send its webhook. Default `20`, minimum `1`. A run is due from the first one. Changed only with the CLI or the environment, never by an agent through `configure` |
| `CRYSTALLINE_DOMAINS_ROOT` | `domains_root` | the default parent folder for a local domain created without an explicit path (by `add_domain`, the CLI or Fluid); defaults to `~/.crystalline` in the daemon's home |
| `CRYSTALLINE_UPSTREAM` | n/a (Fluid image only) | not a Crystalline setting: it is read by the Fluid image, and names where its nginx forwards `/api/`, as `host:port` (default `crystalline:7411`). Read once, when nginx loads its configuration, so an upstream that changes address needs the Fluid container restarted. See [Team server with Fluid](#team-server-with-fluid) |
| `CRYSTALLINE_BASE_PATH` | n/a (Fluid image only) | not a Crystalline setting: it is read by the Fluid image, and serves the app and forwards the API under a path such as `/crystalline` (one leading slash, no trailing slash, segments of lower-case letters, digits, `.`, `_` and `-`). Empty by default, which serves at the root exactly as before. A value that cannot be a path stops the container at start with a sentence naming the variable, and the image's healthcheck asks for the prefix. The daemon behind the image needs `service.public_url` with the same path. See [Under a path](#under-a-path) |
| `CRYSTALLINE_CONFIG` | an alternate config file path | `--config` wins over it |
| `CRYSTALLINE_READ_CONNECTIONS` | n/a, environment only | `0` turns the read connections off. By default a store opens four read connections beside its writer, so a search or a read does not wait for a sync or a write: on Turso four more connections of the index file, on Postgres a second pool of four connections beside the four writer connections. With `0` every read goes through the writer again, as before 0.32.1. Read once when the store opens |
| `CRYSTALLINE_EMBED_THREADS` | n/a, environment only | A positive whole number: how many threads the embedding model uses. By default the model picks its own count. When the process may use fewer CPUs than the machine has cores, a container CPU limit for example, the count follows that limit. `RAYON_NUM_THREADS`, when set to a positive number, wins and this variable is ignored with a warning. `CANDLE_CPU_MASK` also keeps the default. A value that is not a positive number is ignored with a warning. A value above 4 times the usable CPUs is lowered to that, with a warning. A count set here also sizes the evolve sweep: its comparisons get half as many threads, at least 1. The start-up log says which count is used. Read once at start |
| `CRYSTALLINE_LOG_FORMAT` | n/a, environment only | `json` writes one JSON object per line, with `timestamp`, `level`, `message` and `target` at the top level. Datadog and similar tools read `level` as the log status. `text` or unset keeps the plain format. Any other value keeps text and logs one warning. The startup lines of a foreground `serve` are JSON too. Applies to the daemon and to every command. Read once at start |
| `CRYSTALLINE_METRICS` | n/a, environment only | `otlp` sends metrics to an OpenTelemetry receiver. `off` or unset sends nothing. Any other value logs a warning and sends nothing. Read once when the daemon starts. See [Metrics](#metrics) |
| `CRYSTALLINE_METRICS_DOMAINS` | n/a, environment only | `true` adds the names of domains to the metrics. Default `false`. Works only with `CRYSTALLINE_METRICS=otlp` |
| `CRYSTALLINE_METRICS_USAGE` | n/a, environment only | `true` adds metrics about how much the server is used, and stores when each account was active. Default `false`. Works only with `CRYSTALLINE_METRICS=otlp`. See [How is Crystalline used?](#how-is-crystalline-used) |
| `CRYSTALLINE_DOMAIN_<NAME>` | a domain rooted at that path, overlay only | never written to `config.yaml` |
| `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` | `owner/repo[/subpath][@branch]` | bootstraps the domain on first start. Without `@branch` the domain tracks `main`, not the repository's default branch: the variable is read at startup with no call to GitHub, so name the branch when it is not `main`. A repository name GitHub cannot have, or a subfolder with a `..`, `.` or empty segment, stops the start with a message naming the variable |
| `CRYSTALLINE_DOMAIN_<NAME>_REVIEW` | `overlay`, the only value it takes | puts the domain in review mode: every write joins its author's own draft and the folder goes on saying what the team reviewed. Pair it with an origin - the `_ORIGIN` variable here, or an origin in `config.yaml` for a domain the file defines - because a reviewed change is proposed to the team on GitHub, and a reviewing domain with no origin collects drafts nobody can propose. The mode is taken as written: `crystalline domain review` refuses to turn it on without an origin, but a variable and a hand-edited config are believed. Any other value refuses at startup naming the variable, rather than being read as off |
| `CRYSTALLINE_DOMAIN_<NAME>_READERS` | `shared` or `private` | says who may read the team domain on an instance with a GitHub App, where access follows GitHub: `shared` is everyone signed in, `private` is only the people with access to the repository on GitHub. Without the variable the domain is private, and the start logs one warning naming the variable, so nobody opens a confidential repository by accident. It is applied on every start, before anything is served, whether or not `github.enabled` is on, and it only ever closes: `shared` never opens a domain that is already private (the start logs one warning: set the variable to private, or remove the private record with `crystalline domain visibility <name> default`). A private record that cannot be written stops the start. It needs the `_ORIGIN` variable beside it; any other value, or no origin, refuses at startup naming the variable. Without an App it changes nothing |
| `CRYSTALLINE_GITHUB_TOKEN` | this machine's GitHub token | read-only; `connect github` refuses while set. `CRYSTALLINE_GITHUB_TOKEN_FILE` reads it from a file instead |
| `CRYSTALLINE_GITHUB_APP_ID` | `github.app.id`: the numeric id of this instance's GitHub App | read-only. Any `CRYSTALLINE_GITHUB_APP_*` variable set requires this one, `CRYSTALLINE_GITHUB_APP_CLIENT_ID` and `CRYSTALLINE_GITHUB_APP_PRIVATE_KEY` together, and a start with one of the three missing stops naming it. Never written to `config.yaml`; the variables win over an App saved in the keychain or on disk, and `crystalline github app set` and `remove` refuse while they are set |
| `CRYSTALLINE_GITHUB_APP_CLIENT_ID` | `github.app.client_id`: the App's client id | the issuer of the App's signed requests. Required with the App id and the private key |
| `CRYSTALLINE_GITHUB_APP_CLIENT_SECRET` | `github.app.client_secret`: the App's client secret | optional. A credential, shown as `(set)` and never echoed back. `CRYSTALLINE_GITHUB_APP_CLIENT_SECRET_FILE` reads it from a file instead |
| `CRYSTALLINE_GITHUB_APP_PRIVATE_KEY` | `github.app.private_key`: the App's PEM private key (RSA, as GitHub's download gives it) | required with the App id and the client id. A credential, shown as `(set)`. `CRYSTALLINE_GITHUB_APP_PRIVATE_KEY_FILE` reads it from a file instead, which suits a Docker secret since the key spans several lines. One trailing line break is dropped |
| `CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET` | `github.app.webhook_secret`: the secret GitHub signs the App's webhook deliveries with | optional. A credential, shown as `(set)`. `CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET_FILE` reads it from a file instead |
| `CRYSTALLINE_REMOTE_URL` | a server this machine offers domains from | a source only together with `CRYSTALLINE_REMOTE_TOKEN`; added after the servers `crystalline connect` saved, and never written down. See [A local Crystalline with domains from shared servers](#a-local-crystalline-with-domains-from-shared-servers) |
| `CRYSTALLINE_REMOTE_TOKEN` | a personal MCP token for that server | read-only; `crystalline disconnect` cannot remove this source, unset the two variables instead. `CRYSTALLINE_REMOTE_TOKEN_FILE` reads it from a file instead |
| `CRYSTALLINE_REMOTE_DOMAINS` | the domains that server's source takes | with `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN`: the domains by their names on the server, comma separated, for example `alpha,beta`. Unset or empty takes every domain it offers. A value that is not a list of domain names leaves that server out with a startup warning, rather than taking every domain. See "Choosing domains" in [A local Crystalline with domains from shared servers](#a-local-crystalline-with-domains-from-shared-servers) |
| `CRYSTALLINE_ADMIN_NAME` | the name of the first admin | read at every `serve` start and used only while no account exists. Needs a password variable too. A name that still holds a removed account's drafts is refused like any other new account: the daemon starts with no admin, the log says why, and the next start tries again. See [Team server with Fluid](#team-server-with-fluid) |
| `CRYSTALLINE_ADMIN_NAME_FILE` | a path to a file holding that name | the file form of the variable above; set one of the two, never both. One trailing line break is dropped |
| `CRYSTALLINE_ADMIN_PASSWORD` | the password of the first admin | works, but shows up in `docker inspect`; prefer the file form. Never logged. Ignored, with one warning per start, once an account exists |
| `CRYSTALLINE_ADMIN_PASSWORD_FILE` | a path to a file holding that password (a Docker secret, `/run/secrets/<name>`) | the file form of the variable above; set one of the two, never both. One trailing line break is dropped |
| `CRYSTALLINE_SETUP_TOKEN` | the first-run setup token | sets the one-time token the create-first-admin form asks for on a bind that is not loopback, instead of the one `serve` mints. At least 32 characters, or `serve` refuses to start. Never printed or logged; `serve` prints only which variable it came from. It stops working once the first admin exists |
| `CRYSTALLINE_SETUP_TOKEN_FILE` | a path to a file holding that token | the file form of the variable above |
| `CRYSTALLINE_MODELS_DIR` | the model cache path | pre-existing, unchanged |
| `CRYSTALLINE_ACCELERATION` | n/a (environment only) | `off` keeps the local embedding model and the contradiction check's NLI model on the CPU: on an Apple Silicon Mac, where they otherwise run on the GPU through Metal, and on Windows x64 with the [GPU add-on](#windows-with-the-gpu-add-on), which is then not loaded at all. Any other value, and no value, leaves the GPU on. It wins over `embeddings.acceleration`. Has no effect on other platforms, which always use the CPU. Read when the model loads. A model that fails on the GPU after it loaded moves to the CPU on its own, without this switch. See [Embedding model hardware](#embedding-model-hardware) |
| `CRYSTALLINE_CHANNEL` | install channel marker | `desktop` when the launcher of the Claude Desktop extension that `crystalline install claude-desktop` builds starts the installed binary, `mcpb` from the Claude Desktop only bundle; it changes what the degraded status server tells the user to update, and with `desktop` it also lets the bridge check the launcher version (`CRYSTALLINE_LAUNCHER_VERSION`). Not meant to be set by hand |
| `CRYSTALLINE_BINARY` | n/a (set by the extension) | the crystalline the extension runs first, written by `crystalline install claude-desktop`; the launcher drops it before it starts `crystalline mcp`. Not meant to be set by hand |
| `CRYSTALLINE_LAUNCHER_VERSION` | Claude Desktop launcher version | set by the Claude Desktop extension's launcher to its own version; the bridge uses it to tell the agent when the extension is too old. Not meant to be set by hand |
| `RUST_LOG` | n/a (not a Crystalline setting) | the log filter, in the tracing `EnvFilter` syntax: a level (`debug`) or per-crate directives (`crystalline_engine=debug,warn`); the daemon's own crates are `crystalline_service`, `crystalline_engine`, `crystalline_rest` and `crystalline_identity`. Unset means `info` for `serve`, with the model download crates (`xet`) and the MCP library (`rmcp`) at `warn`, and `warn` for `crystalline mcp` and every other command. Logs always go to stderr, never to stdout, and a lifecycle hook (`crystalline hook ...`) logs only when this is set. How long the periodic jobs (the reflect count, embed and evolve ticks, and the origin poll of each domain), each GitHub access lookup (repository, outcome) and each `automation_status` and `automation_overview` call took is logged under the target `crystalline_engine::timing`: at `info` when it took 10 seconds or more, at `debug` always, so `RUST_LOG=info,xet=warn,rmcp=warn,crystalline_engine::timing=debug` shows every pass |

These eleven variables have a file form: `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE`, `CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET_FILE`, `CRYSTALLINE_GITHUB_TOKEN_FILE`, `CRYSTALLINE_GITHUB_APP_CLIENT_SECRET_FILE`, `CRYSTALLINE_GITHUB_APP_PRIVATE_KEY_FILE`, `CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET_FILE`, `CRYSTALLINE_REMOTE_TOKEN_FILE`, `CRYSTALLINE_SETUP_TOKEN_FILE`, `CRYSTALLINE_ADMIN_NAME_FILE`, `CRYSTALLINE_ADMIN_PASSWORD_FILE` and `CRYSTALLINE_SECRET_KEY_FILE`. `CRYSTALLINE_DATABASE_URL` has none, so a database password still sits in that variable or in `config.yaml`. Point a file form at a Docker secret (`/run/secrets/<name>`) so the value never shows up in `docker inspect`. The rules are the same for all of them: an empty value counts as unset, the file loses one trailing line break and nothing else, and the start stops with a message naming the variable when both forms are set, the file cannot be read or the file holds nothing after that line break. The secret key is the one exception: a key never holds a space, so its file loses all surrounding whitespace.

`<NAME>` in a domain variable is lowercased with underscores turned into hyphens for the domain name itself (`CRYSTALLINE_DOMAIN_TEAM_KNOWLEDGE` becomes the domain `team-knowledge`). The three suffixes are read before the name is, so a `<NAME>` ending in `_ORIGIN`, `_REVIEW` or `_READERS` names no domain: `CRYSTALLINE_DOMAIN_CODE_REVIEW` is review mode for a domain called `code`, never a domain called `code-review`, and a domain that wants one of those words at the end of its name is registered in `config.yaml` instead. A suffix variable naming a domain no `CRYSTALLINE_DOMAIN_<NAME>` defines refuses at startup naming both variables, so a node never comes up believing it attached an origin or turned review on somewhere it did not. Precedence, highest first: a command-line flag, then an environment variable, then `config.yaml`, then the built-in default; an environment value is never written back to the config file.

Review mode adds nothing else to this surface: no new transport, no new `serve` flag and no separate image variant. It is exactly the `CRYSTALLINE_DOMAIN_<NAME>_REVIEW` row above (or the equivalent `review: overlay` key in `config.yaml`) plus the `crystalline domain review` CLI verb and its REST counterpart, both already gated by the same roles as every other domain-admin action. See [Review mode](teams.md#review-mode) for what it does to reads, writes and sharing.

### Logs

The daemon writes its log to stderr, as text or as JSON (`CRYSTALLINE_LOG_FORMAT=json`). A `--daemon` run started by a client writes to `daemon.log` in the state folder.

At the default level (`info`) the log shows:

- one `ready` line after the start, with `version`, `pid`, `backend`, `embedding` (provider and model), `auth` (the sign-in modes in effect), `github` (`app`, `token` or `off`), `read_only`, `http`, `domains`, `workers` (the worker threads of the server) and `elapsed`
- one `schema migrated` line when a start changed the database schema, with `backend`, `from`, `to` and `elapsed`
- warnings and errors, and the lines that say a background job failed or recovered
- a job pass that took 10 seconds or more

Routine work is at `debug`: a sync that passes over a domain another instance hosts, an allowed ctl call of an agent and a job pass under 10 seconds.

Refusals that come with every request are written once per key every 10 minutes, with `suppressed`, the number of lines left out since. This holds for a `Host` that is not allowed (per host), a co-editing `Origin` that does not match its `Host` (per host and origin), an MCP credential that was refused (per peer and reason, with `reason` and `kind`, never the token; `reason` is `no_token`, `unknown` or `no_audience`, and an expired token reads as `unknown`) and a paused sign-in (per account, at `info`). An event stream cap that refuses is written again after 5 minutes, with `refusals_since`.

An HTTP address that cannot be bound is an error. A foreground `serve`, as in a container, then stops with exit status 1, because HTTP is the only way in. A `--daemon` run keeps its socket. On Postgres a request that gets no database connection within 5 seconds gets a short answer that says to try again. When the pool held all its connections, the answer says the database is busy. Otherwise the pool had room, so the time went into connecting, and the answer says the database did not answer and may be down or unreachable. The log has one line for each case at most every 30 seconds, `the database pool had no connection ready in time`, with `kind` (`busy` or `unreachable`), `size` and `idle`. It is an error for `unreachable`, because the database did not answer, and a warning for `busy`. At start a first connect that gets no connection within 5 seconds stops the start with an error that names the host.

For what each line means and what to check first, see [What to look for when Crystalline goes wrong](operations.md).

Some `RUST_LOG` examples:

- `RUST_LOG=info,xet=warn,rmcp=warn` is the default. A `RUST_LOG` you set replaces all of it.
- `RUST_LOG=warn` shows only warnings and errors.
- `RUST_LOG=info,xet=warn,rmcp=warn,crystalline_engine::timing=debug` adds every job pass with its time.
- `RUST_LOG=info,xet=warn,rmcp=warn,crystalline_engine=debug` adds the routine lines of the engine.
- `RUST_LOG=info,xet=warn,rmcp=debug` adds the MCP library's own lines. Its error for an answer to a client that already left (`fail to response message` with `channel closed`) is never written: it is normal and nothing can be done about it.

### Metrics

The daemon can send numbers about itself to a monitoring system: how long requests take, how often they fail, what the scheduled loops cost. It speaks OpenTelemetry (OTLP), a common standard that an OpenTelemetry Collector, a Datadog Agent and many other systems take. Metrics are off by default, and only the daemon (`crystalline serve`) sends them.

```mermaid
flowchart LR
    P[People and agents] -->|requests and tool calls| D[Crystalline server]
    R[Loop runners] -->|status, runs and their cost| D
    D -->|OTLP over HTTP, once a minute| A[Receiver: OpenTelemetry Collector or Datadog Agent]
    A --> M[(Your monitoring system)]
```

#### Turn metrics on

Set two variables and restart the server:

```bash
CRYSTALLINE_METRICS=otlp
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
```

The receiver must take OTLP over HTTP with protobuf, which is usually port 4318. gRPC (port 4317) does not work. For Datadog also set the variable under [Datadog](#datadog).

The start then writes the line `metrics on` to the log, with `endpoint` (the host and the port of the receiver), `domains` and `usage` (whether the two options below are on). It only says what is set. When the receiver cannot be reached, the warning `metrics could not be sent` follows.

`OTEL_EXPORTER_OTLP_ENDPOINT` alone turns nothing on, because it is often set for other programs. The start then writes `metrics off` with the reason. With none of these variables set, the log says nothing about metrics.

Two options add more. Both are off by default:

- `CRYSTALLINE_METRICS_DOMAINS=true` adds the names of your domains, so you can see which domain a job or a loop worked for. A domain that is named after a person then sends that name.
- `CRYSTALLINE_METRICS_USAGE=true` adds how many people use the server. Read [How is Crystalline used?](#how-is-crystalline-used) first, because it stores data about people.

#### Three alarms to start with

Start with these values and change them after a week of your own numbers.

| Alarm | Metric | Start with |
|---|---|---|
| A runner no longer asks for work | `crystalline.loop.runner.last_seen` | over 2 hours for a runner that watches all the time (Reverie with `@due`, `crystalline <loop> watch`). For a cron schedule: the time between two runs plus the longest run. The runner needs an agent token, see below |
| Many calls fail | `http.server.request.duration` and `mcp.server.operation.duration`, one alarm each | over 5 % failed for 10 minutes, with at least 50 calls in that time |
| The server is late | `crystalline.server.lateness` | 95th percentile over 0.5 seconds for 10 minutes |

- **A runner no longer asks.** The metric counts only a runner with the token of an [agent of the loops](#agents-of-the-loops) (`cag_`). A runner on the server's own machine without a token, or one with a person's token (`cmt_`), does not count as asking. When the loop has no agent, the metric is not there and this alarm stays silent. When the loop has an agent, the value grows although that runner works, so the alarm rings. There is one value per loop: when two runners work on one loop, the one that lives hides the one that is down. A watching runner may not ask while it works or waits for a free slot, so the value must be longer than your longest run. A runner that only a webhook starts asks only when it is told, so set no alarm on it.
- **No data.** A server that is down sends nothing, so none of these alarms rings. Set one more alarm for the case that no numbers arrive, for example from `crystalline.server.lateness`, which a running server always sends.
- **Many calls fail.** For HTTP, count the answers with a status of 500 or more and leave out the route `mcp`: a failed tool call is normally a 200 there, and many of them hide an API that fails. For tool calls, count only `error.type` = `-32603`. That is a fault of the server or of something it needs: GitHub is offline or limits the rate, a person's GitHub sign-in has ended, or the database is busy. Leave out `-32600`, `-32601`, `-32602`, `-32700` and `-32002`: those are mistakes of the caller. Leave out `_OTHER` too, because it holds wrong arguments and refusals.
- **The server is late.** It had no free worker thread or got no CPU, so everything is slow at that moment. Look at the CPU limit first.

#### How to read the numbers

- A **histogram** holds many measured times, always in seconds. Ask it for the number of calls, the average or a percentile. The 95th percentile is the time that 95 of 100 calls stayed under.
- A **counter** only goes up. Ask it for the increase in a time span.
- A **gauge** is the value at this moment.
- A **tag** splits a metric, for example by route. Some systems call it an attribute or a label. `_OTHER` stands for every value that is not in a fixed list, so a caller cannot make up new tags.
- `domain` is there only with `CRYSTALLINE_METRICS_DOMAINS=true`. It is marked with `*` below.
- One metric keeps at most 2000 combinations of tags. More of them are put together into one.

#### Is the server slow, and does it fail?

| Question | Metric | Tags | Good to know |
|---|---|---|---|
| How long do requests of the web UI and the API take, and how many fail? | `http.server.request.duration` (histogram) | `http.request.method`, `http.route`, `http.response.status_code`, `url.scheme` | The time ends with the first part of the answer, so a stream that stays open does not look slow. Routes are written without `/api/v1`. All of MCP is the route `mcp`, the route of the runners is `ctl` and an unknown path is `unmatched`. Health checks and the files of the web UI are not measured, and neither is a request whose client left before the answer |
| Which tool is slow for agents, and which one fails? | `mcp.server.operation.duration` (histogram) | `mcp.method.name` (always `tools/call`), `gen_ai.tool.name`, `error.type` | `error.type` is there only when the call failed. It is the error code, or `_OTHER` when the tool answered with an error, for example for wrong arguments. A mistake of the caller has an `error.type` too. A tool that does not exist is named `_OTHER`. A call that the protocol layer refuses first is not measured, for example one with `"arguments": null`. A call counts also when its client left |
| Is the server itself late? | `crystalline.server.lateness` (histogram) | none | A small timer should wake every 100 ms. This is how much later it woke. High values mean busy worker threads or no CPU, not a slow database. A gap of more than 60 seconds is left out, because the machine was asleep |
| Does a background job take too long? | `crystalline.job.duration` (histogram) | `job`, `domain`* | `job` is `origin poll`, `embed pass`, `embed tick`, `reflect count tick`, `evolve tick` or `evolve sweep`. `evolve sweep` also counts when somebody opens the queue and when a runner asks what is due |

#### Is it the database?

| Question | Metric | Tags | Good to know |
|---|---|---|---|
| Do requests wait for a database connection? | `db.client.connection.wait_time` (histogram) | `db.client.connection.pool.name` (`read` or `write`), `db.system.name` (`turso` or `postgresql`) | On Turso, the built-in database, only the `read` pool has it. There the wait for writing is `crystalline.store.lock.wait` |
| How long does the work on a connection take? | `db.client.connection.use_time` (histogram) | the same | On Turso the `write` pool counts only transactions |
| Does a request get no connection at all? | `db.client.connection.timeouts` (counter) | the same | Postgres only. It also counts a database that did not answer in time while connecting |
| How many connections are open, and how many work? | `db.client.connection.count` (up-down counter, read it like a gauge) | the same, and `db.client.connection.state` (`idle` or `used`) | On Turso only the `read` pool has it |
| Do writes wait for each other inside the server? | `crystalline.store.lock.wait` (histogram) | none | Inside one server only one piece of work uses the write connection at a time. Look at the 95th percentile and not at the average, because most waits are close to 0. With `CRYSTALLINE_READ_CONNECTIONS=0` reads wait here too |
| What holds the others up? | `crystalline.store.lock.hold` (histogram) | none | How long that work kept the connection. A time is sent only when the work is done, so a store that hangs shows as missing points and not as a high value |

The connections for the accounts and for the ownership of a Postgres database are not in these numbers.

#### Do search vectors keep up?

| Question | Metric | Tags | Good to know |
|---|---|---|---|
| How much text still waits for its vector? | `crystalline.embedding.backlog` (gauge) | `kind` (`engram` or `reflection`) | It may read a little low during a long pass, and it stops 30 minutes after the last count. Servers on one Postgres database all report the same backlog, so do not add them up |
| Is the embedding service slow, or does it refuse? | `crystalline.embedding.duration` (histogram) | `provider` (`local`, `bedrock`, `openai-compatible` or `_OTHER`), `use` (`query` or `background`), `error.type` (`unavailable`, `refused`, `input` or `timeout`) | `query` is a person or an agent who waits for a search. The time includes the retries of the provider. A query that is given up after 10 seconds counts as `timeout` |

#### Does GitHub answer?

| Question | Metric | Tags | Good to know |
|---|---|---|---|
| Is GitHub slow, or does it refuse? | `http.client.request.duration` (histogram) | `http.request.method`, `server.address` (`github.com` or `enterprise`), `http.response.status_code`, `error.type` (`redirect`, `timeout`, `connect` or `_OTHER`) | Every try counts. The time ends before the body of the answer. The address of your own GitHub server is not sent. A request that was given up in less than 4 seconds is missing. The update check is not in it |
| How close is GitHub's rate limit? | `crystalline.github.rate_limit.remaining` (gauge) | `resource` (`core`, `graphql`, `search` or `other`) | The lowest number that any of the server's credentials had left since the last sending. It is sent once and then only after the next answer. A request without a token has only 60 per hour, so it can pull the number down |

#### What do the loops do, and what do they cost?

These numbers come from the [loop runners](#loop-runners). The tag `loop` is `reflect` or `evolve`.

| Question | Metric | Tags | Good to know |
|---|---|---|---|
| Does a runner still ask for work? | `crystalline.loop.runner.last_seen` (gauge, seconds) | `loop` | How long ago an agent of the loop asked last. It needs an [agent of the loops](#agents-of-the-loops): a runner with a person's account does not count. When no agent has asked yet, it counts from the start of the server or from the moment the loop got its first agent. After `crystalline agents remove` it stays until the agents are listed or the server restarts. With several servers on one database take the lowest value |
| How much work waits? | `crystalline.loop.due` (gauge) | `loop`, `domain`* | The number the last caller was told, never a new count. A caller who may read less makes it smaller. It is left out after 60 minutes, so it says nothing while the runner is down |
| How do runs end, and how long do they take? | `crystalline.loop.run.duration` (histogram) | `loop`, `outcome`, `domain`* | `outcome` is the one of [the run record](automation.md#the-lease-and-the-run-record). A run whose runner died counts as `expired`, and only when the next run takes over |
| What do the loops cost? | `crystalline.loop.cost` (counter, US dollars) | `loop`, `model`, `billing`, `domain`* | An estimate from list prices and not your bill. `billing` is `api` for calls you pay for and `plan` for a subscription, where the cost is only what the calls would have cost. Never add the two up. A cost without `billing` is not counted here. Only from runs whose runner knows the cost. `crystalline <loop> run` reports the one Claude Code names, see [the run record](automation.md#the-lease-and-the-run-record) |
| How many tokens do they use? | `crystalline.loop.tokens` (counter) | `loop`, `model`, `kind` (`input`, `output`, `cache_read` or `cache_write`), `domain`* | Only from runners that report them, see [the run record](automation.md#the-lease-and-the-run-record). The model id is sent as the runner reports it. One that could hold an account number or has unusual characters is sent as `other`, and so is every model after the first 20 |

#### How is Crystalline used?

This part is off until you set `CRYSTALLINE_METRICS_USAGE=true` beside `CRYSTALLINE_METRICS=otlp`.

> **Before you turn it on:** the numbers are made to name nobody (for the exception see `access` below), but to count people the server stores when each account was active. Depending on where you are, that may need a check of data protection first, and where there is a works council, its agreement. In a small team a number can also point to one person: "1 active user" is somebody. Talk to the people responsible before you turn it on.

What is stored, in the accounts database (on Turso `web-auth.db` in the state folder):

- per account and program: the time of the last activity and the time of the last visit
- per account: the days on which it was active, without a time of day and without the program

Both are kept for 30 days. The rows of an account are deleted with the account. When you turn the option off, nothing new is stored. Rows younger than 30 days then stay until a start of the server that finds them older than that. [Security](security.md#what-the-usage-metrics-store) has the same in short form.

| Question | Metric | Tags | Good to know |
|---|---|---|---|
| How many people use it? | `crystalline.users.active` (gauge) | `period` (`1h`, `1d`, `7d` or `30d`), `access` | For the number of people take `access` = `any`. Never add up the other values, because one person can use several programs |
| Do they come back? | `crystalline.users.frequency` (gauge) | `days` (`1`, `2-4`, `5-11` or `12-30`) | People by the number of days they were active in the last 30 days. Days are in UTC. In the first 30 days it shows too few frequent people |
| How often do they come? | `crystalline.users.visits` (counter) | `access` | A visit begins after a break of 30 minutes |
| What do they do? | `crystalline.users.actions` (counter) | `action` (`search`, `read`, `write`, `discuss` or `share`), `access` | Only actions that worked |
| How many could use it? | `crystalline.users.accounts` (gauge) | none | Accounts that are not disabled |

- **`access`** is `web` for the web UI, or the name a program gives itself over MCP. `unknown` gave no name, and `crystalline` is another Crystalline that is connected to this server. A name that holds the login or a part of the display name of its user is sent as `other`. Not every such name is noticed, for example another spelling or the name of a colleague. At most 20 names are sent, and the rest is `other`. `active` chooses the names anew at each count, but `visits` and `actions` keep their first 20 until the server restarts. So after months a program can have its name in `active` and be `other` in the two counters.
- **A person** is an account. An account that several people share counts as one person.
- **What counts:** a page or a search that a person opened in the web UI, reloading it included, and every tool call an agent makes for a person. An open tab does not count. Over MCP the listing tools, settings and checks do not count.
- **What does not count:** runs of the loops, the lookups of the recall hook, visitors without an account, and agents on the server's own machine that connect over stdio.
- The numbers are counted every 5 minutes.
- With several servers on one database take the highest value of `active`, `frequency` and `accounts`, and add up `visits` and `actions`.

#### What is never sent

With the default settings: no name of a person, account, agent or domain, no title, address or text of an engram, no search text, no path of an unknown request, no host name of your GitHub server, no token.

Two texts come from outside:

- The model id in the cost and the tokens of a run is sent as the runner reports it, also with the default settings. An id that could hold an account number is sent as `other`.
- The name of a program is sent only with the usage option. A program that is named after a colleague of its user is sent with that name, see `access` above.

Every sending names the service, its version (`service.version`) and an id of this instance (`service.instance.id`), which keeps two servers apart. The id is a file in the state folder, so a container without a volume gets a new one each time it is replaced, and a monitoring system that uses it as a tag then starts new series: keep the state folder on a volume, or leave this attribute out in the receiver. Crystalline adds no host name. What you write into `OTEL_RESOURCE_ATTRIBUTES` is sent as you wrote it, a `host.name` there too. Only the version and the instance id always come from Crystalline.

#### Variables

Three variables belong to Crystalline:

| Variable | What it does |
|---|---|
| `CRYSTALLINE_METRICS` | `otlp` turns metrics on. `off` or unset means nothing is sent |
| `CRYSTALLINE_METRICS_DOMAINS` | `true` adds the names of domains. Default `false` |
| `CRYSTALLINE_METRICS_USAGE` | `true` adds how much the server is used. Default `false` |

Everything else uses the standard OpenTelemetry variables:

| Variable | What it does |
|---|---|
| `OTEL_EXPORTER_OTLP_ENDPOINT` | the address of the receiver. `/v1/metrics` is added to it. Default `http://localhost:4318` |
| `OTEL_EXPORTER_OTLP_HEADERS` | headers for every request, as `name=value` pairs with commas between them, for example an API key |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | how long one sending may take, in milliseconds. Default `10000` |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | only `http/protobuf`, which is the default. Any other value keeps metrics off, with a warning |
| `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` | `cumulative` (default) sends totals since the start, `delta` only what is new since the last sending, `lowmemory` a mix of both. Datadog recommends `delta` |
| `OTEL_METRIC_EXPORT_INTERVAL` | the time between two sendings, in milliseconds. Default `60000` |
| `OTEL_SERVICE_NAME` | the name of the service. Default `crystalline` |
| `OTEL_RESOURCE_ATTRIBUTES` | more facts about this server, as `name=value` pairs with commas between them |

The endpoint, the headers, the timeout and the protocol also have a form for metrics only, for example `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`. It wins over the general one. That address is used as it is, so write the whole path. An interval or a time limit that cannot be used, such as `0` or `10s`, is replaced by the default, with a warning. Metrics are always sent without compression.

A user or a password in the address is not sent. The start logs a warning about it. Use `OTEL_EXPORTER_OTLP_HEADERS` to sign in to a receiver. An address with `@` in its path or query keeps metrics off, with a warning, because a password with a `/` in it looks the same. Write `%40` there instead.

#### Datadog

Send the metrics to a Datadog Agent on the same host, not to an Agent on another one. For Datadog, `delta` is the right temporality:

```bash
OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta
```

Datadog stores a histogram as a distribution. A percentile, as in the third alarm, has to be turned on for each metric first: open the Metrics Catalog and choose Manage Percentile Aggregations.

With two or more servers, Datadog does not keep them apart by itself, because it does not make a tag of `service.instance.id`. The setting `resource_attributes_as_tags` under `otlp_config.metrics` in the configuration of the Agent does that.

**On Docker.** Let the Agent take OTLP, and put both containers into one network. The example shows only the lines for metrics. The rest of the Agent's setup is in [Datadog's own guide](https://docs.datadoghq.com/containers/docker/):

```yaml
services:
  datadog-agent:
    image: registry.datadoghq.com/agent:7
    environment:
      DD_API_KEY: ${DD_API_KEY}
      DD_OTLP_CONFIG_RECEIVER_PROTOCOLS_HTTP_ENDPOINT: 0.0.0.0:4318
  crystalline:
    environment:
      CRYSTALLINE_METRICS: otlp
      OTEL_EXPORTER_OTLP_ENDPOINT: http://datadog-agent:4318
      OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE: delta
```

Do not publish port 4318 to the outside: it takes numbers from anybody.

**On Kubernetes.** With Datadog's Helm chart, turn the receiver on in the values of the chart:

```yaml
datadog:
  otlp:
    receiver:
      protocols:
        http:
          enabled: true
```

An Agent runs on every node. The pod of Crystalline sends to the Agent of its own node, whose address it gets from `status.hostIP`. Add this to `env` in the Deployment under [Run in a container](#run-in-a-container), with `HOST_IP` first:

```yaml
- name: HOST_IP
  valueFrom:
    fieldRef:
      fieldPath: status.hostIP
- name: CRYSTALLINE_METRICS
  value: otlp
- name: OTEL_EXPORTER_OTLP_ENDPOINT
  value: "http://$(HOST_IP):4318"
- name: OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE
  value: delta
```

These steps follow Datadog's documentation of December 2026 ([OTLP in the Agent](https://docs.datadoghq.com/opentelemetry/setup/otlp_ingest_in_the_agent/), [delta temporality](https://docs.datadoghq.com/opentelemetry/guide/otlp_delta_temporality/)). They were not tried with a Datadog account.

#### When the receiver is down

A receiver that is down, slow or does not answer does not hold up the server or a request. The log has one warning `metrics could not be sent`, at most one every 10 minutes, and one line `metrics are sent again` when it works again. With `delta` the numbers of a failed sending are lost. With `cumulative` the totals of the counters and histograms are right again with the next one. Numbers that the receiver takes only in part are not in the log.

When the daemon stops, it sends the last numbers and waits at most 2 seconds for the receiver, and with the usage option at most 2 more seconds to count the last people. The warning `the last metrics were not sent in time` means that this was not enough. A standby, and a server that is stopped while it still starts, do not send last numbers.

## Private domains

Every domain starts shared: every account on the instance may read it, following the roles [Team server with Fluid](#team-server-with-fluid) describes. A domain may instead be made private - visible to its owner, the accounts invited into it and instance admins, and to nobody else. A private domain a caller cannot see answers exactly as a domain nobody registered: absent from the domain list, absent from search, "not registered" when named directly. There is no way to tell "private" apart from "does not exist" from the outside, which is the point.

**Membership levels**, from least to most: viewer (read and search, nothing more), editor (everything a viewer may do, plus writing and editing its engrams), manager (everything an editor may do, plus inviting, removing and re-leveling members, including other managers, and changing the domain's policies, its MANIFEST and its name). The owner sits above all three: only the owner of a private domain, or an instance admin, changes its visibility, transfers it or removes it, so a manager may fill a domain with people but cannot re-share it, hand it to someone else or delete it. A shared domain has no owner, so only an instance admin removes one; privatizing an existing shared domain is admin-only too, even for the account about to own it.

**Instance admins always see and administer every domain**, private ones included - the same rule a GitHub organization owner already knows about its repositories. And whoever holds the machine administers every domain too, invited or not: the CLI runs on the host that already holds the domain's files and the accounts database beside them, so a permission check there would protect nothing that is not already open to whoever is sitting at that terminal. Private domains protect an account from other accounts, never from whoever operates the machine.

Manage membership from Fluid's Members card on the domain, or from the CLI:

- **`crystalline domain members <domain> list`** - who owns the domain and who is invited, with each member's level.
- **`crystalline domain members <domain> add <user> [--level viewer|editor|manager]`** - invite an account, or move one to a different level. Defaults to viewer.
- **`crystalline domain members <domain> remove <user>`** - end a membership. The owner holds no membership row of its own; hand the domain to someone else with `domain transfer` instead.
- **`crystalline domain members <domain> reflection add <user> --level reader|contributor`** and **`... reflection remove <user>`** - give an account the Reflection of this one domain, or take it away, on a shared or a private domain. See [Who may do what](reflection.md#who-may-do-what).
- **`crystalline domain visibility <domain> private --owner <account>`** - close a shared domain, naming who owns it from here.
- **`crystalline domain visibility <domain> default`** - share it with every account again; this forgets who was invited.
- **`crystalline domain transfer <domain> <new-owner>`** - hand a private domain to a different account. The old owner keeps nothing; invite them back if they should stay.
- **`crystalline domain add <name> <path> --private --owner <account>`** - register a domain already private, owned by the account named, in one step. With `--origin` on an instance without a GitHub App the domain becomes private after its first load, so until then every account can read it.

Every one of these writes the accounts database directly from the host, the same way `crystalline users` does, so each works whether or not a daemon is running. With the settings in a Postgres database, run them with the same `CRYSTALLINE_DATABASE_*` variables as the service, otherwise they look in the local file and the local accounts.

### Invite links

An invite link brings a person in without anyone typing their login name first. It is shown once, to copy and hand over yourself; Crystalline never mails it. The token sits in the part of the address after `#`, so it never reaches an access log or a `Referer` header.

**Who makes one.** An instance admin makes links for any instance role below admin (`none`, `viewer` or `editor`; `viewer` when none is given), with or without a private domain to join and a level there, and may mark a link as a local-account link (it may create an account with a password where single sign-on or a proxy would otherwise be the only way in). With `auth.invites.managers` on (off by default), the owner or a manager of a private domain may make links too, only to that domain: such a link gives instance role `none` and a level there not above their own. No link reaches a shared domain or one whose access follows GitHub.

**What holds.** A link lives 7 days unless its maker picks 1 to 30 days, and it is single use and revocable. An admin holds at most 50 pending links at once, an owner or manager 10. Every pending link counts against `auth.max_users` like an account, so a link is refused once the accounts and the pending links reach the cap. A link is built from `service.public_url` and keeps its path, `https://kb.example.com/crystalline/invite#cin_...`; without `public_url` the server answers the path alone and Fluid completes it with the address the browser is on.

**Taking a link.** Opening a link shows a page that names who made it, the domain and the level, and asks the person to accept; nothing is redeemed by opening it, so a link preview in a chat cannot use it up. The page reads the token from the address, takes it off the address bar at once and asks `POST /api/v1/invites/confirm` with the token in the body, which answers what the link gives and which sign-in this instance offers: `local` (a login name and a password made here), `oidc` (see [Enterprise SSO](#enterprise-sso)) or `proxy` (see [Proxy forward auth](#proxy-forward-auth)), plus whether a local account may be made. A local account with a password is made only where `local` is the offer or an admin made the link a local-account link, so an invite never walks around the identity provider. Accepting is `POST /api/v1/invites/redeem`: with a login name and a password it makes the account, at the link's role, and signs it in; a person who is signed in already redeems for their own account. Redeeming is one transaction: the link is marked used only while it is unused, unrevoked and unexpired, the account is made or found, and the membership is written. An existing account keeps its own role and gets the membership only, raised and never lowered, and no account is ever found by its address. What the link gives is checked again at that moment: its maker is still an enabled account, still an admin where the link needs one (any role but `none`, a local-account link, a link without a domain), still the owner or a manager of the domain at the link's level, `auth.invites.managers` is still on for a link an owner or a manager made, and the domain is still private and not governed by GitHub. A new account counts against `auth.max_users` here too. The confirm route answers one sentence, "This invite link is not valid any more.", for a link that is unknown, used, revoked, expired or no longer allowed, so it cannot be used to find out which; the redeem route says which once the token matched a link. Both routes count wrong tokens per address on a throttle of their own, which uses the `auth.login.*` settings of the login throttle; behind a reverse proxy every person shares the proxy's address there. A read-only instance answers confirm and refuses redeem. Every redemption is logged at INFO with the account, the link, whether the account was made, the domain and the level.

**The routes.** `POST /api/v1/invites` makes a link and answers its token and address once. `GET /api/v1/invites` lists links without their tokens, filtered with `state=pending|used|revoked|expired`: every link for an admin, the caller's own for anyone else. `DELETE /api/v1/invites/{id}` revokes an unused link: an admin any, its maker their own. A read-only instance refuses both changes and still serves the list. Every link made and revoked is logged at INFO with who did it. `GET /api/v1/domains/{domain}/members` answers `can_invite`, true where `POST /api/v1/invites` would make a link to that domain for the caller (the same checks), so Fluid's Members card offers "Invite someone new" only where it works.

## Authenticated agents

`auth.mcp` (or `CRYSTALLINE_AUTH_MCP=true`) decides whether an HTTP MCP connection has to authenticate, separately from the three modes above that govern people in a browser. Off is the legacy open tier: any client that can reach the port is served, with no account behind the connection. Unset, it is on where other machines can reach the server, by a bind that is not loopback or by a `service.public_url` on another host, and off on loopback or with no HTTP endpoint (since 0.40.0; before, unset was off everywhere). An explicit `true` or `false` always wins. On, every one of them presents a personal MCP token exactly like a human user, as `Authorization: Bearer cmt_...`, and a request without a valid one is answered `401` before the transport sees it, so the session never opens. The `WWW-Authenticate` challenge in that `401` is a bare `Bearer` while this instance serves no OAuth, and carries `resource_metadata="<origin>/.well-known/oauth-protected-resource"` where it does - which an unset `auth.oauth` makes the default on any instance that serves the UI, so the recipe in [MCP clients over OAuth](#mcp-clients-over-oauth) is the shape most shared instances answer with. One case reads like the first even where OAuth is on: a request whose `Host` is not on `service.allowed_hosts` gets the bare `Bearer`, since the address it named is not one this instance will publish as a resource - and the transport refuses that same request `403` a moment later anyway. Every rejected credential gets the identical answer, so nothing about the response says which token exists or why it failed. Local stdio clients are unaffected either way, since those are the machine's owner. A daemon that binds a non-loopback address with `auth.mcp` set to `false` says so in a warning at every start, and the compose files under `examples/docker/` and `deploy/` turn it on explicitly. A hosted client that speaks OAuth needs no token pasted at all: see [MCP clients over OAuth](#mcp-clients-over-oauth).

**Issuing a token.** A signed-in user issues one for themselves in Fluid, under profile > Agent access. From the host that holds the accounts database, an admin issues one for any account instead: `crystalline users mcp-token <name>` (`--label <text>` names what it is for; `--list` shows the tokens an account already holds without ever printing one back, `--rotate <id>` replaces one keeping its label, `--revoke <id>` stops one at once). Either way the token is shown exactly once, at issuance - only its hash is stored, so a lost one is revoked and replaced rather than looked up. Both routes stay open on a read-only instance, which is the one place this API serves a write under `service.read_only`: a token is account state rather than knowledge, and an agent there cannot connect at all without one.

**Agent tokens.** A token that starts with `cag_` belongs to an agent of the loops, not to an account (see [Agents of the loops](#agents-of-the-loops)). It opens the MCP door like a personal token, but the session may work only during a run of its loop, and the JSON API takes it as no sign-in at all. With `auth.mcp` off the door reads no token, so a request with an agent token gets `403` with a sentence that says agents need `auth.mcp` on, and no `Bearer` challenge. An unknown, expired or revoked agent token gets the same `401` as any other wrong token.

**Registering a harness against it.** However a harness spells a custom header for a remote MCP server, name `Authorization` carrying the printed token:

```json
{
  "mcpServers": {
    "crystalline": {
      "type": "http",
      "url": "https://team.example.com/",
      "headers": {
        "Authorization": "Bearer cmt_xxxxxxxxxxxxxxxxxxxxxxxxxxxx"
      }
    }
  }
}
```

That is the shape most remote-server-capable MCP clients use for a custom header; consult the harness's own docs for its exact spelling. Each request carries the header, not just the handshake: a session belongs to the account that opened it, and another account naming it - even with a valid token of its own - is answered `403` without being told whose session it is.

**What an authenticated agent may see.** It acts as its account: it reads the domains that account may read, its writes are refused where that account is only a viewer - of the instance, or of a private domain it was invited into as one - and a private domain it is not a member of is answered exactly as a domain nobody registered: absent from `list_domains`, absent from search, "not registered" when named (see [Private domains](#private-domains)). With `auth.mcp` off there is no account to be, so every agent on the open tier is the anonymous tier: it reads and writes what is shared and sees no private domain at all. On an instance where nobody has made a domain private, both tiers behave exactly as they always did. Every write an authenticated agent makes carries who it acted as in the engram's own provenance, unless `identity.actor` is set: `generated.by` records `<client>-for-<account>` - the MCP client's own name and the account it authenticated as, joined by the word `for` (a client calling itself `claude-code/2.0`, authenticated as `ada`, lands `claude-code/2.0-for-ada`) - so a later reader can tell which person's session made a given write. Fluid shows this one as `claude-code for Ada Lovelace`, with the account's display name and without the version, and keeps the recorded text in the tooltip. `identity.actor`, where configured, overrides this and every other actor string with its own fixed value (see the `CRYSTALLINE_IDENTITY_ACTOR` row above).

**Write-result nudges.** Every write, edit, move, delete or split answers with a short trailer of its own once in a while: a `---` rule followed by at most one line starting `[crystalline] `, asking the agent to propose sharing unshared work, to run maintenance or to work a Reflection's queue with `reflect` - the same standing practice a Stop hook teaches, reaching here the one kind of session a hook can never nudge at its end. It is throttled per authenticated identity, at most once every four hours per nudge kind, so two agents working as different accounts are nudged on their own independent clocks; with `auth.mcp` off there is no identity to key it by and the whole instance shares one cooldown instead. A client parsing the receipt text as structured data should cut at the `---` rule rather than trying to parse the trailer itself, since that rule is the one boundary this server guarantees never appears inside the written content.

**What an authenticated agent may change about the instance itself.** Registering a domain (`add_domain`), changing settings (`configure` with `set`, `unset` or a connect, never an operator setting, which is refused for every caller) and deciding what a domain installs into this machine's harnesses (`provision` `apply`, and a decision in `config.yaml`) are instance-state changes, and with `auth.mcp` on they need the instance admin role, exactly as the same actions do over the JSON API. An agent authenticated as a viewer or an editor is refused with a message naming the role and the way to ask for the change; reading the settings back with a bare `configure`, or the decisions back with `provision` `status`, is a read and stays open to everyone (a bare `configure` shows only the settings an agent may change; the network, the database and sign-in are operator settings that only `crystalline config` shows and changes; `provision` `status` names only domains the caller may see). `provision` `allow`, `deny`, `take` and `skip` by a member are that member's own decision and need no admin role. The decision is kept on the member's account on this server. It decides which of the domain's skills the server serves that member over MCP, and it installs nothing on the server's machine. An admin decides in the instance's `config.yaml`, the same as the terminal, and the agents an admin made go by it. An agent never changes a decision: it goes by the decision of the account that made it. `apply` stays admin only. A member may also decide on a domain that is defined by environment variables, and is then served its skills. The machine cannot decide there, because `config.yaml` cannot hold a decision for such a domain. `configure` with a `domain` is about that domain rather than the instance: it lists the domain's MANIFEST policy keys (the same keys as the domain policies card in Fluid, see [Share knowledge with a team](teams.md#share-knowledge-with-a-team)), its sections and its `.crystalline.yaml` rule overrides (`rules.<ID>` set to `off`, `error`, `warning` or `info`, plus `token_budget`), and with `set` and `unset` it changes the policy keys and the rule overrides. A domain manager, its owner or an instance admin may change them; with `auth.mcp` off, the open tier may change them wherever it may edit the MANIFEST with `edit_engram`, which excludes a domain in review mode. A domain in review mode takes a policy change as a draft and refuses a rule override, since `.crystalline.yaml` is not an engram. A virtual domain has no `.crystalline.yaml`. Comments in `.crystalline.yaml` are not kept when `configure` writes it. `token_budget` must be a positive whole number, and 0 is refused. Two rules read it: verify's `Q002` and the evolve sweep's `V105`. `rules.Q002: off` turns `Q002` off. For a mounted domain, one served by a connected server, a local stdio session forwards the call to that server, where its rules and your account's rights there apply. An HTTP session never forwards it. A read-only instance is the exception for `configure`: it is not listed there and refuses every call, a bare one included, since an agent there can act on none of the settings and a public instance would otherwise show its paths and sign-in setup to anonymous readers (see [Read-only deployments](#read-only-deployments)); the operator reads them with `crystalline config show`. Unregistering a domain (`remove_domain`) follows the private-domain rule instead of the admin one, since it is narrower: an instance admin, or the owner of a private domain, and a domain the agent cannot see is answered as one nobody registered. With `auth.mcp` off there is nobody to hold a role, so the open tier keeps exactly the powers it had - `add_domain` and `configure` are served as before - with one exception: `remove_domain` is new and refuses the open tier outright, because ending a domain is not something nobody in particular does. A local stdio session is the machine owner throughout and is never gated here at all.

**One removal is destructive, and every surface refuses it until it is confirmed.** A file or team domain's files are never deleted by a removal, so unregistering one loses nothing: the folder stays and registering it again re-adopts it (a team domain is reconnected with its repository rather than with its folder, which is what keeps its origin). A virtual domain's engrams live in the database and go with it, so the engine refuses that removal unless the request says the loss was intended - `purge: true` on the `remove_domain` tool, `?purge=true` on `DELETE /api/v1/domains/{domain}` (answered `409` without it), and `--purge` on `crystalline domain remove`. Fluid sends it after its own confirmation. The rule is the engine's rather than any one client's, because this route serves a private domain's owner now and not only an admin.

```mermaid
flowchart LR
    A[Agent] -->|Authorization: Bearer cmt_...| G{MCP gate}
    G -->|no token, or an invalid one| R[401 and a Bearer challenge]
    G -->|valid token| S[Session bound to the account]
    S --> D[Daemon: reads and writes as that account]
```

## MCP clients over OAuth

`auth.oauth` turns Crystalline into an OAuth 2.1 authorization server for its own MCP endpoint, so a hosted client - Claude.ai's remote connector first of all - reaches this instance without a person pasting a token into it. The client discovers that the endpoint is protected, registers itself, sends the person to sign in and consent, and from then on holds a credential the MCP gate checks exactly like a personal MCP token from [Authenticated agents](#authenticated-agents). The identity provider is whatever this instance already signs people in with - local accounts, [Enterprise SSO](#enterprise-sso), or [Proxy forward auth](#proxy-forward-auth) - since the consent page is an ordinary signed-in Fluid page: whoever can sign in there can consent.

`auth.oauth` is tri-state, unset by default. Unset, it follows `auth.mcp`: a shared instance where every agent has to authenticate and the UI is served gets OAuth for free, no second switch to flip - see [A shared instance in three steps](#a-shared-instance-in-three-steps) below. Set it `false` (or `CRYSTALLINE_AUTH_OAUTH=false`) to keep issuing personal MCP tokens only, whatever `auth.mcp` says. Set it `true` to insist: it then needs `auth.mcp` on, since the tokens it issues are checked at that gate; `service.api`, since its endpoints live under `/api/v1`; and `service.ui`, since consent happens on a Fluid route - with the UI off, `/authorize` falls to the MCP transport and nobody can ever consent - and the daemon refuses to start against any of the three missing, naming which one. A followed value never trips those refusals, since it only ever turns on where all three already hold. Wherever `auth.oauth` ends up off, the two well-known documents below answer `404`.

**Discovery.** Two documents, mounted at the origin root beside `/health` rather than under `/api/v1`, since the specification places them there: `GET /.well-known/oauth-protected-resource` names this endpoint as a protected resource (its `resource` and the one entry in `authorization_servers`, both the instance's own origin), and `GET /.well-known/oauth-authorization-server` names the three OAuth endpoints below plus what this server supports (authorization code and refresh token grants, PKCE `S256` only, public clients only). A client that shows up with no credential is refused the way [Authenticated agents](#authenticated-agents) already describes, with one addition: the `401`'s `WWW-Authenticate` header carries `resource_metadata` pointing at the protected-resource document, and the teaching text in the body says a client that speaks OAuth can connect without a token at all. Under a path (see [Under a path](#under-a-path)) the two documents are also served at their RFC 9728 and RFC 8414 addresses, `/.well-known/oauth-protected-resource/<path>` and `/.well-known/oauth-authorization-server/<path>` at the host root, which the proxy has to forward, and `resource_metadata` names the first.

**The origin.** Both documents, the challenge above, and every access token's audience all name the same address: this instance's base, its origin (scheme, host, optional port) plus the path of `service.public_url` when it has one (see [Under a path](#under-a-path)). Derived per request from the incoming `Host` by default (an origin with no path, since only `service.public_url` can name a path), the same rule the [Enterprise SSO](#enterprise-sso) callback address uses - and overridden the same way, by `auth.oidc.redirect_uri` when that key is set, since it is the one place an operator behind a Host-rewriting proxy has already named the public address (see that key's row in [the environment table](#configure-through-environment-variables)). A deployment that rewrites `Host` and has not set that key mints tokens for an address nobody outside the machine can reach. Separately, the public host itself has to be on `service.allowed_hosts` (see [Configure through environment variables](#configure-through-environment-variables)): the MCP transport validates the `Host` header and answers `403 Forbidden` for a name it was not told to trust, and a derived origin holds to the same list - the two well-known documents and the authorize leg refuse an unlisted `Host` with their own `403` rather than publishing it, so no client is handed a resource identifier the transport then refuses, and no grant records one. With the list unset (the default) the origin rule narrows nothing, while the transport and the JSON API keep their own default of loopback plus the host of `service.public_url`; a single `*` turns all of them off. A configured `auth.oidc.redirect_uri` is exempt, since it is the operator's answer rather than the request's - but a proxy that forwards the public hostname still needs that hostname listed, because the transport checks it either way. `service.public_url`, when set, is that base (its path included) and outranks the origin of `auth.oidc.redirect_uri`; the redirect uri keeps its own job as the callback address.

**The endpoints**, all under `/api/v1` and public by path - no session or MCP token is needed to reach any of them, since none of them exist yet for a client that has not registered:

| Route | What it is for |
| --- | --- |
| `POST /api/v1/oauth/register` | Dynamic client registration (RFC 7591): a client posts its redirect URIs and gets back a `client_id` (`coc_` plus hex), no secret - only public clients exist here |
| `GET /api/v1/oauth/authorize` | Starts an authorization: validates the client, redirect URI and PKCE challenge, then redirects the browser to the Fluid consent screen |
| `GET /api/v1/oauth/authorizations/{id}` and `POST /api/v1/oauth/authorizations/{id}` | The consent screen's own read and decision, guarded like any other Fluid page - the account making the decision has to be signed in |
| `POST /api/v1/oauth/token` | Turns an authorization code into a token pair, or a refresh token into a fresh one |
| `POST /api/v1/oauth/revoke` | Ends a grant by its access or refresh token (RFC 7009); `crystalline disconnect` calls it. Answers `200` whether or not the token was live |

**Registration is open, and bounded rather than gated.** Anything may call `POST /api/v1/oauth/register`, the way any browser may load a login page: at most 30 registrations per 10 minutes per process, a 64 KiB request body, and at most 1000 stored registrations at once. A registration nobody ever brings to consent is pruned an hour after it was made, so an anonymous caller filling the table costs an operator nothing to wait out; one that has completed at least one consent is pruned only after 30 days with no further use. `client_name` is optional and shown on the consent screen (default "an MCP client" when a client sends none); `client_uri` and `redirect_uris` are the rest of what a client controls about how it is described.

**Starting an authorization is bounded the same way, per registration.** `GET /api/v1/oauth/authorize` carries no credential - it cannot, since there is no account yet at the moment a client sends its person here - so the bound is the `client_id` every request must name, which came from a registration and is therefore already inside the limits above. One registration may have at most 4 authorizations waiting for a decision at once, and past that its next request is answered `temporarily_unavailable` until one of its own is decided, expires, or is 30 seconds old and gives way to the newcomer. A flood therefore fills its own four slots and refuses itself, rather than filling the instance-wide pending map and refusing everyone else's consent. Behind that sits a global cap of 1000 pending authorizations, which the per-registration bound keeps an anonymous caller from reaching, and a ten-minute expiry on any request nobody decides. None of this replaces a rate limit at the proxy: if this instance is on the public internet, give `/api/v1/oauth/` and `/api/v1/auth/login` a limit there like any other unauthenticated endpoint. The login route carries its own per-name delay (see `CRYSTALLINE_AUTH_LOGIN_MAX_DELAY`), which bounds guessing against one account but not one attempt each against many, and a failed sign-in is logged so a tool like fail2ban can read it.

**What the consent screen shows.** The signed-in account's name, the client's name and (when it set one) its own URL, the host its redirect address points at - with a warning when that host is this machine itself rather than a service on the web, which is what a loopback redirect during local development looks like - and how long the request has left before it expires. There is exactly one decision to make: Allow or Deny, for the whole account, until revoked; there are no scopes narrower than that to choose among. The page carries `Content-Security-Policy: frame-ancestors 'none'` and `X-Frame-Options: DENY` like every other Fluid route, from the daemon and from the nginx Fluid image alike, worth naming here because this is the one page in the product where a single click hands a client everything an account can do, exactly the target clickjacking goes after.

**Tokens, lifetimes and rotation.** A successful exchange returns an access token (`coa_` plus hex, one hour) and a refresh token (`cor_` plus hex, thirty days from issue). Every refresh rotates both: the predecessor stops working immediately, and the new refresh token's thirty days start again from that moment - so a client that refreshes regularly never has to send anyone through consent again. A refresh token presented again less than 60 seconds after it was rotated gets a fresh pair of its own, at most twice per rotation, and the pair from the first refresh keeps working too; such a pair is then a session like any other: several sessions of one client that share one stored credential often refresh with the same token at the same moment, and a client that lost an answer retries with the token it still holds. Any later use of a rotated refresh token is treated as a stolen or replayed credential, not an ordinary invalid one: it revokes the whole grant, so the client has to be re-authorized from `/oauth/authorize` like the first time. The same is true inside the 60 seconds for a third presentation of one token, when the token it was rotated into (or a pair minted from it) has itself been rotated already, or when another client presents it. Rotated tokens are remembered for thirty days, however often the grant rotates. The server logs both cases at INFO with the seconds since the rotation (`a refresh token reused inside the grace window got its own pair` and `a replayed refresh token revoked an oauth grant`), never with token material. PKCE with `S256` is mandatory on every authorization; the code it produces is single use and lives 60 seconds, long enough to reach the token endpoint and no longer.

**Connect a hosted client - Claude.ai's connector, as the worked example.** In Claude.ai's connector settings, add a custom connector and paste this instance's origin with no trailing slash (the metadata's `resource` has to equal the address the person typed exactly, and a client that adds a path or a slash where the person didn't will not match it). The connector registers itself against `/oauth/register` on the spot; there is nothing to create by hand first. It then opens this instance's sign-in - whichever of local accounts, single sign-on or a forward-auth proxy this instance is configured with - and lands on the consent screen described above. Allow, and Claude.ai holds a token pair and connects over MCP as that account from then on, refreshing on its own. The connection shows up afterward on the account's own profile, under the Connected clients card next to Agent access - client name, redirect host, when it was granted, when it was last used, and a Revoke button for ending it early, the same place a personal MCP token is issued and revoked. A grant that ended in the last seven days stays listed under Recently ended with one sentence on why: an old sign-in token was used again, it was revoked there, the client signed out, or the password was reset.

**Forward-auth proxies and OAuth are unrelated, and both may run at once.** The consent screen is a browser page like any other, so a forward-auth proxy in front of this instance ([Proxy forward auth](#proxy-forward-auth)) may sign the person in for it exactly as it signs them into everything else; the MCP gate itself never reads `Remote-*` headers, whichever credential opens the session. What the proxy must not do is authenticate the machine-to-machine legs: `/api/v1/oauth/token`, `/api/v1/oauth/register` and both well-known documents are public by path and have to reach this instance unauthenticated. See [Proxy forward auth](#proxy-forward-auth) for the one footgun in getting that wrong.

**Pending authorizations and codes live in memory, not the database.** A daemon restart between the redirect to the consent screen and the code exchange loses the request; the client simply starts over from `/oauth/authorize` (or, in practice, from the person clicking connect again), since it was already going to open a browser. Issued tokens are different: they live in the accounts database beside personal MCP tokens and survive a restart untouched, so an ordinary restart never disconnects an already-authorized client.

```mermaid
flowchart LR
    C[Client] -->|1. connect, no token| G{MCP gate}
    G -->|2. 401 + resource_metadata| C
    C -->|3. GET well-known documents| M[Metadata]
    C -->|4. POST /oauth/register| S[OAuth endpoints]
    C -->|5. GET /oauth/authorize| F[Fluid: sign in, then consent]
    F -->|6. code| C
    C -->|7. POST /oauth/token| S
    S -->|8. coa_... access token| C
    C -->|9. Authorization: Bearer coa_...| G
```

### A shared instance in three steps

This is what following `auth.mcp` buys a [Team server with Fluid](#team-server-with-fluid): nobody sets `auth.oauth` at all, and hosted clients connect anyway.

1. **Create the first admin.** [Team server with Fluid](#team-server-with-fluid) covers the ways to take that bootstrap step - `users add` from the host, the admin variables in the compose file, or the create-first-admin form in Fluid.
2. **Make sure `auth.mcp` is on**, so every agent over HTTP MCP presents a credential instead of connecting on the open tier: see [Authenticated agents](#authenticated-agents). On a server that listens on the network it is on already unless somebody set it `false`; `crystalline status` says `auth.mcp: on (default, listens on <addr>)` then.
3. **Nothing.** `auth.oauth` is unset, so it follows: the UI is serving (the default) and every agent now has to authenticate, so OAuth is on. A hosted client such as Claude.ai connects through the sign-in and consent flow above with no token pasted anywhere; a harness that cannot speak OAuth keeps using a personal MCP token from step 2's world, issued in Fluid or with `crystalline users mcp-token`. Either way, whichever human sign-in this instance uses - local accounts, `auth.oidc` for an external provider such as Authelia or Keycloak, or `auth.proxy_headers` - is what the consent page rides on, since it is an ordinary signed-in Fluid page: nothing about OAuth itself asks which one an instance chose.

To keep tokens only on a shared instance, set `auth.oauth: false` and stop there - `auth.mcp` still governs agents, only the OAuth surface is off.

## A local Crystalline with domains from shared servers

Your own domains live on your laptop; your team's live on a shared server, and maybe a second team runs another one. Until 0.23 an agent saw one or the other: the hooks and the CLI only knew the local daemon, and a second MCP registration per server pushed every name collision onto you. `crystalline connect` adds a server as a **source**. From then on your local Crystalline offers its own domains and the domains of every connected server at the same time, through the same local daemon, the one MCP registration and the unchanged hooks.

**Connecting.** `crystalline connect https://crystalline.acme.com` checks that a Crystalline server answers there, then signs in through the server's own OAuth: it registers itself as a public client, opens your browser on the consent page and waits on a loopback port for the answer (PKCE with `S256`, a redirect to `http://127.0.0.1:<port>/callback`). A server without `auth.oauth` asks for a personal MCP token instead, issued in Fluid (profile > Agent access). On a machine without a browser, run `crystalline connect https://crystalline.acme.com --token`. Either way the token is read from stdin or a prompt, never from the command line. Plain `http` is refused unless the server is on this machine. The address keeps its path, so `crystalline connect https://example.com/crystalline` connects to a server under a path (see [Under a path](#under-a-path)), and two servers on one host under two paths are two sources. A backslash, a query or a fragment in the address is refused, and redirects are never followed. Each source gets a short name, the most specific word of its host (`acme` here); `--name` picks another. Connect as many servers as you like; `crystalline disconnect acme` removes one.

**Choosing domains.** A server can offer far more domains than you need. `crystalline connect https://crystalline.acme.com --domains alpha,beta` takes only those two, by their names on the server. The others are left out: your agent never sees them, a search never asks the server about them, and they hide none of your local copies. Connect again with `--domains` to change the list. A connect without it keeps the list as it is, so signing in again never adds domains on its own. `--all-domains` takes everything again. A listed name the server does not offer (no rights yet, or not created yet) stays on the list and `connect` says so; it shows up once the server offers it. When two servers offer the same domain, the one that lists it serves it, even when the other one served it before; the domain keeps its name on this machine and `connect` says it moved. Take a domain off the list and its name is free again, and a local copy it hid comes back. `crystalline status` shows each server's list, and `crystalline doctor` notes listed names a server does not offer. For the server from `CRYSTALLINE_REMOTE_URL`, `CRYSTALLINE_REMOTE_DOMAINS=alpha,beta` sets the list. `remote.deadline_ms` stays one setting for all servers.

A domain the server marks read-only for your account (it is locked there, your role only reads it, or it is not on your write list) is marked "(read-only)" in your routing block too. The server decides; this machine only shows it, and a write there gets the server's own answer, which names the domain by its name on the server.

**One name per domain.** Every domain has exactly one source and one name on this machine. A server's domain keeps its own name when it is free. A name, once given, never changes on its own: whoever comes later gets a suffix, `<domain>-<source name>` (`jordi-acme`), whether that is a second server, a domain that appears on a server later, or a local domain you add later. `connect` says so at once and `crystalline status` keeps showing it; `crystalline domain rename jordi-acme acme-notes --local` picks another name. Your agent only ever sees plain names, never a server qualifier.

**The same domain twice.** A team domain you cloned locally and the same domain on a server (the same repository, folder and branch) are one domain. The server wins: its copy is used and your local copy is hidden while you are connected, untouched on disk, and back on `disconnect`. `connect` warns when the hidden copy holds changes you have not shared yet. The same domain on two servers is taken from the one you connected first, unless a list of domains names it (see "Choosing domains" above).

**What it costs.** A call for one domain (read, write, edit, browse) goes only to that domain's source: one hop. A call over all domains (`search_engrams` without `domains`, `recent_activity`, `list_domains`, `evolve_engrams` or `reflect` without a domain) asks your local index and every server in parallel and waits at most `remote.deadline_ms` (3 seconds by default) for each. A server that is slower, or down, is left out of that answer and named in it. `evolve_engrams` and `reflect` are the exception: a sweep runs long on a server, so its part waits two minutes, as it does when you name one of its domains. Search hits from several indexes are merged by rank (reciprocal rank fusion), because their scores cannot be compared; each server is asked for up to 100 hits per call. A Reflection page, the reflect queue and a reflect run's due check ask a server for the facts of the engrams a personal domain cites or covers, one call per mounted domain, each within `remote.deadline_ms`. A large `## Covers` folder over a slow link can take longer than that; the server then counts as down for 30 seconds. Raise `remote.deadline_ms`, or name a narrower folder in `## Covers`. Live documents and draft links work on a server's domain: the server sees your agent by name in the participant strip, and a `dl_` share link opens its draft for the agent session that presented it, not for your other sessions. The draft is let go when that session closes (your local Crystalline tells the server), or 30 minutes after the session's last call when the server cannot be told. The server never sees your session's own id, only a digest of it.

**Timeouts and the down window.** A call for one domain waits at most ten seconds for its server. The verbs that run long on a server wait two minutes: `move_engram`, `split_engram`, `validate_engrams`, `infer_schema`, `vocabulary`, `write_reflection`, `discuss`, `evolve_engrams`, `reflect`, `share_changes`, `update_domain`, `withdraw_proposal`, `add_domain` and a file upload or download. While a call waits longer than ten seconds, your local Crystalline sends the agent a progress notification every ten seconds (when its request asked for progress), so a client with a strict timeout does not give up. Two different things can go wrong, and they are told apart:

- **The server cannot be reached** (a refused connection, a name that does not resolve, a TLS failure, or a connect that does not finish). The call fails within `remote.deadline_ms` (3 seconds by default), also for a verb that may wait two minutes, because the connect has that limit of its own. A verb that may wait two minutes always opens a connection of its own, so a connection left over from an earlier call cannot hold it after the network went away. The server is then skipped for 30 seconds: every call for its domains answers at once with the same sentence, without touching the network. The first call after the 30 seconds tries again, and the first answer brings it back.
- **The server took a long call and answered too slowly.** For one of the verbs that may wait two minutes, which always open a connection of their own, only that call fails, with a sentence that says the server is up. Its domains stay available and the next call goes out as usual. Any other call that gets no answer in time (a call for one domain, a routing refresh at session start) cannot tell a slow server from a network that went away, so it reads as a server that cannot be reached, as above. A write that got no answer says it may or may not have happened and how to check.

**Sharing a domain from a server.** A team domain on a server is shared, proposed, updated and settled from this machine as a local team domain is. `share_changes`, `update_domain`, `origin_status`, `resolve_conflict`, `withdraw_proposal` and `discard_changes` on a server's domain go to that server, and so do `crystalline origin status`, `update`, `share`, `withdraw`, `resolve`, `diff` and `discard`. `origin status` names the server whose GitHub connection it shows. `origin discard` asks you on the terminal as it does for a local domain (or takes `--yes`), and the server discards only what its preview showed: a change on the server since then is refused. The server decides every right with your account there, so a proposal is made as you, and an account that may only read the domain is refused in the server's words. `configure` with a server's domain shows and changes that domain's policies under the server's manager rule; `configure` without a domain is this machine's settings page unless it names a server (see the next paragraph). The six tools are listed when your local Crystalline has `github.enabled` on or a server connected. A write to a server's team domain that leaves work unshared gets the same share ask a local write gets, and the end-of-session nudge counts that work from the server's cached status. This needs 0.39.0 on both ends: a server that is older answers with a sentence that says so and links the domain's page on the server, where it can be shared in the meantime.

**Places: this machine and each server.** This machine and every connected server are the places you work in, each server named by the name `crystalline connect` gave it (`acme` here). A call that names a domain already says where it goes. A call that creates something or is about an instance takes an optional `server`; without it, it acts on this machine as before.

- `add_domain` with `server` creates a virtual domain (`virtual: true`) or a team domain (`repo`) on that server, under your account's rights there, as a direct MCP session would. A folder domain lives on this machine's disk and refuses `server`. After the server answered, this machine reads that server's routing again at once and mounts the new domain under the usual naming rule (a name taken here gets the suffix), and the answer names it as this machine does. A server you took only chosen domains from (`--domains`) gets the new one added to its list. A team domain is cloned on the server and may take up to two minutes. While it runs, your agent gets the usual progress notification every ten seconds that it is still waiting for the server, not the server's own clone stages.
- `remove_domain` on a server's domain removes it on that server under its owner rule, after the same question a direct session asks, led by the server's name ("On acme: ..."), and the mount goes at once. `crystalline disconnect` still drops a whole server.
- One name can stand for two domains: a server's domain mounted under it and your own local copy it hides (a team domain you cloned, or a local domain that came later). Reads and writes go to the server's domain, as before. `remove_domain` and `configure` with that name ask which one you mean, with what each is: the local copy's kind, folder, engram count and that it is hidden, and the server's domain with what a removal there does for everyone who uses it, plus cancel. A choice is never the yes to a removal: the chosen place then asks its own removal question, the server's led by its name. A server that refuses the removal for your account is named and not offered. `server: "local"` picks the local copy and `server: "acme"` the server's domain without the choice; a removal still asks its own question. The local copy is reached for that call only, and nothing on the server is touched. A client that cannot be asked gets the options in its refusal. An HTTP session or the JSON API never routes: it refuses `server`, `local` included, and never asks this question.
- `configure` with `server` and no domain shows that server's instance settings as your account there sees them; the server's admin rule decides a change. `configure` with `server` and `connect: github` starts your own GitHub link on that server and answers its single-use link to open in the browser; this machine relays it unchanged and never keeps it.
- On the command line: `crystalline domain add <name> --virtual --server acme` (or `--origin owner/repo --server acme`), `crystalline domain remove <a server's domain>` and `crystalline config show|set|unset --server acme`. `domain remove` on a server's domain shows the server's question and asks on the terminal, or takes `--yes`; every answer names the server. For a name of two domains it offers a numbered choice on a terminal, and otherwise lists both and says to pick with `--local` or `--server acme`.
- An unknown name is refused with "no connected server named '<name>'; crystalline connect lists them". The JSON API and an HTTP MCP session never route, so they refuse `server` in one sentence. A run (a session under a read limit) refuses it too. A stdio run on domains that are all owner-private reads the connected domains its pages cite or its pact covers, and only those: it sends that list with each call, and the server answers only from those domains. A server older than 0.39.0 cannot apply that list, so a run does not read from it.
- A server that cannot be reached answers in one sentence within `remote.deadline_ms`, and nothing changes on this machine: nothing is mounted or unmounted. A removal the server took and never answered is not taken as done: the domain stays mounted until the next refresh shows otherwise. A server older than 0.39.0 answers with a sentence that says it needs 0.39.0.
- The MCP instructions of a local session name the places: this machine and each connected server by its name.

**Skills and tools from a server's domain.** A server's domain that ships skills, commands, agents or MCP servers in its `## Provisioning` section is provisioned on this machine like a local domain. `provision status` lists it with the server it comes from, and `provision allow`, `deny`, `take` or `skip` on it go to that server, which keeps the decision on your account there (never in the server's own `config.yaml`, whatever your role). The server answers which artifacts your decision admits as one bundle per domain (`provision_bundle`, with an etag, at most 15 MiB); this machine checks every file against its sha256 and refuses a path that leaves the bundle's folder, keeps the bundle in `<state_dir>/remote/<host>/provision/<domain>/`, checks it again and installs it through the same installer and receipts as a local domain. The daemon fetches the bundles every three minutes and updates the installed files on its own, as session start does; an MCP server is added or removed only by an explicit `provision apply`, which fetches the bundles first, and session start says when one waits. The three-minute fetch takes at most `remote.deadline_ms` for all bundles of one server. Bundles it did not get in time follow at the next fetch, and the server is not marked down for that. A bundle the server refuses for one domain is named, and the other domains still get theirs. An explicit `provision apply` waits up to ten seconds per bundle. A domain the server's MANIFEST allows for everybody who made no decision is installed at the next session start, with the same one-time notice a local domain's default gets. Session start reads only the cache. A server that cannot be reached keeps what it installed, with one sentence that names it, also in the `skills` index; a decision the server cannot read removes nothing either; only a new answer without an artifact, a changed decision or `crystalline disconnect` removes something. A connected domain you have not decided on is named at session start from the server's cached status. The `skills` tool and the skills extension of your local Crystalline serve the installed skills of a server's domain under its name on this machine. A server older than 0.39.0 answers `provision` with a sentence that says so.

**Questions from the server.** Some writes need a person's yes first, for example a Reflection page that cites a domain fewer people may read, or a `discard_changes`. For a domain from a server, the server asks the question and your local Crystalline puts it to you the way a direct session does (an `input_required` result or an elicitation request, one unchecked box). Your yes goes back with the call as a digest of what you were asked; the server works the question out again and accepts the yes only while the answer is the same, so a change in between asks you again. A client that cannot ask you gets the refusal with a note that says how you still can. A discard asks only a client that can put the question to you, with the box checked, as a direct session does; any other client discards at once, as it would on the server itself. A server older than 0.39.0 never asks and refuses as before.

**What reaches the server.** The local daemon forwards calls to `POST /api/v1/ctl`, the control protocol over HTTPS, with the source's token and the name of the calling agent (for example `claude-code`). The route always needs a token, whatever `auth.mcp` says, runs as the token's account (the same domain rights as over MCP) and serves a fixed list of commands, among them `status`, `tool`, `routing_bullets`, `hook_status`, `origin_status`, `origin_changes` and `provision_bundle`. Every other command answers "not available over a remote connection". A `tool` call goes through the same per-tool checks an MCP call by that account does. `configure` without a domain is the server's settings page, a read for any account, with the server's admin rule deciding a change; `add_domain` creates only a virtual or a team domain there, `remove_domain` follows the server's owner rule, and `provision` is reachable only for your own account's decisions (its `apply` installs on your machine, never on the server). A server never forwards a call it got this way to its own sources. Only your own sessions reach the servers: an HTTP client of your local daemon never borrows your sign-in.

**What stays on this machine.** The credential of each source lives in the OS keychain under `crystalline-server:<host>`, or in a file only you can read when no keychain works; the token only ever travels to its own server. Per source, `<state_dir>/remote/<host>/` keeps small cached answers: the routing model with the domain list (`routing.json`), the maintenance status the end-of-session nudge reads (`hook_status.json`), your provisioning status there (`provision_status.json`) and the bundle of each domain you provision from it (`provision/<domain>/`). Nothing else of a server's knowledge is stored there. The pages of a personal domain (see [A personal domain over connected domains](reflection.md#a-personal-domain-over-connected-domains)) hold text drawn from the server's domains, on this machine only. With a server down, session start prints its cached part of the routing block with one line saying it may be out of date, and its domains are missing from answers until it is back; the hidden local copy of a replaced domain is never used in its place. The local web UI shows your local domains and lists the servers' domains with a link to each server's Fluid.

**Headless machines.** `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` (a personal MCP token) add one source without running `connect`, for CI jobs and containers. It is never written down, so its names are worked out again at each start. `CRYSTALLINE_REMOTE_TOKEN_FILE` reads the token from a file instead.

```mermaid
flowchart LR
    H[Harness] -->|stdio MCP| D[Local daemon: mount table]
    K[Hooks and CLI] -->|socket| D
    D --> L[(Local domains)]
    D -->|HTTPS, Bearer, POST /api/v1/ctl| A[Server acme]
    D -->|HTTPS, Bearer, POST /api/v1/ctl| B[Server beta]
    D -.->|server down| C[(routing.json and hook_status.json per server)]
    N[crystalline connect] -->|OAuth consent in the browser, or a pasted token| A
    N --> T[(keychain: crystalline-server:host)]
```

## Under a path

Crystalline can share a host name with other services. Put it at `https://example.com/crystalline` behind your reverse proxy and everything works under that path: Fluid, sign-in with a password or single sign-on, OAuth for hosted clients such as Claude.ai, MCP over HTTP and `crystalline connect`.

```mermaid
flowchart LR
    B[Browser or agent] -->|example.com/crystalline/...| P[Reverse proxy]
    C[crystalline connect] -->|example.com/crystalline| P
    P -->|path stripped or passed through| D[Daemon with public_url]
    P -->|two OAuth documents at the host root| D
    D --> K[Knowledge files]
```

**The rule.** Set `service.public_url` to the address with its path, for example `CRYSTALLINE_SERVICE_PUBLIC_URL=https://example.com/crystalline`. That is the only setting. The daemon cannot guess a path from a request, so without `public_url` there is no prefix, and the path is read from that one key and from nothing else (no forwarded-prefix header is looked at). Each segment of the path uses lower-case letters, digits, `.`, `_` and `-`. A trailing slash is dropped, so `https://example.com/crystalline/` and `https://example.com/crystalline` are the same address. A dot segment (`.` or `..`), a query and a fragment are refused. So is a first segment the server answers at itself: `api`, `assets`, `health`, `.well-known`, `robots.txt`, `humans.txt` and the top-level pages of the web UI (`login`, `d`, `draft`, `search`, `graph`, `authorize`, `maintenance`, `users`, `settings`, `profile`, `admin`, `invite` and `π`). That one is required, not cautious: the daemon accepts a request with and without its prefix, so a prefix that is also a route of its own would be stripped twice behind a stripping proxy. A path whose first segment is free (`/crystalline`, `/kb`, `/team/knowledge`) is fine. `crystalline config set` and `crystalline config unset` refuse a bad value with a sentence. A bad value in the environment variable or in a hand-edited `config.yaml` is ignored with one startup warning, and the daemon then serves at the root. The check at the end of this section shows that state.

**The proxy.** It may strip the path or pass it through, and the daemon accepts both. The daemon removes the prefix once and only as a whole segment: `/crystalline`, `/crystalline/` and `/crystalline/api/...` lose it, `/crystallinex` and `/CRYSTALLINE/...` do not, and `/crystalline/crystalline/health` becomes `/crystalline/health` and stops there. Forward the bare `/crystalline` as well, without a redirect: the daemon answers it like `/crystalline/`, and an MCP client never follows a redirect. With OAuth on (see [MCP clients over OAuth](#mcp-clients-over-oauth)), also forward the two documents at the host root. RFC 9728 and RFC 8414 insert the path after the host name, so a client asks `https://example.com/.well-known/oauth-protected-resource/crystalline` and `https://example.com/.well-known/oauth-authorization-server/crystalline`, and those two paths are not under `/crystalline`. The daemon also serves both documents inside the prefix, for a client that appends the path instead, and the `WWW-Authenticate` challenge of a refused agent names the RFC 9728 address.

nginx, passing the path through (no URI after the address; this form forwards the request as sent, which is the one the [Fluid image](#team-server-with-fluid) uses and the one to prefer):

```nginx
server {
    server_name example.com;
    client_max_body_size 10m;

    # The Host header verbatim, port included, and no buffering for the change stream.
    proxy_set_header Host $http_host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_http_version 1.1;
    proxy_buffering off;

    # A file an agent uploads travels as base64 in the body of an MCP call
    # (served at the prefix itself and below it) and of a remote tool call,
    # so those two paths take 15m where the rest keeps 10m. A connected
    # machine waits up to 120 s for an upload, so the proxy waits longer.
    location = /crystalline {
        client_max_body_size 15m;
        proxy_read_timeout 180s;
        proxy_send_timeout 180s;
        proxy_pass http://127.0.0.1:7411;
    }
    location /crystalline/ {
        client_max_body_size 15m;
        proxy_read_timeout 180s;
        proxy_send_timeout 180s;
        proxy_pass http://127.0.0.1:7411;
    }

    location /crystalline/api/v1/collab/ {
        proxy_set_header Host $http_host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 300s;
        proxy_pass http://127.0.0.1:7411;
    }

    location = /.well-known/oauth-protected-resource/crystalline   { proxy_pass http://127.0.0.1:7411; }
    location = /.well-known/oauth-authorization-server/crystalline { proxy_pass http://127.0.0.1:7411; }
}
```

Keep the read and send timeouts above 120 s, the time a connected machine waits for a forwarded call. A shorter proxy timeout (nginx's default is 60 s) cuts off a slow upload, and the agent then cannot know whether the file was written.

nginx, stripping the path: give each `proxy_pass` of the first two locations a trailing slash, `proxy_pass http://127.0.0.1:7411/;`. Leave the two well-known locations as they are, since they are at the host root already, and keep the collab location's `proxy_pass` without a URI. Know the cost: with a URI after the address nginx forwards a decoded and normalized path, so a permalink holding an escaped `%2F` or `%25` reaches the daemon meaning something else. The pass-through form has no such problem. The three other requirements of [Web UI from the daemon](#web-ui-from-the-daemon) stay: `Origin` untouched, the WebSocket upgrade for `/crystalline/api/v1/collab/`, and `client_max_body_size` raised (64 MiB for the archive paths, as in [Team server with Fluid](#team-server-with-fluid)). A plain `location /crystalline/` without the exact `location = /crystalline` answers the bare path with a redirect, which is why both are there.

Caddy, stripping the path:

```caddy
example.com {
    @crystalline path /crystalline /crystalline/*
    handle @crystalline {
        uri strip_prefix /crystalline
        reverse_proxy 127.0.0.1:7411
    }
    handle /.well-known/oauth-protected-resource/crystalline {
        reverse_proxy 127.0.0.1:7411
    }
    handle /.well-known/oauth-authorization-server/crystalline {
        reverse_proxy 127.0.0.1:7411
    }
}
```

Caddy, passing the path through: the same file without the `uri strip_prefix` line. Caddy keeps the `Host` header, upgrades WebSockets and flushes the event stream by itself.

The [Fluid image](#team-server-with-fluid) does this work for you when it is the front door: `CRYSTALLINE_BASE_PATH=/crystalline` serves the app under the path, forwards `/crystalline/api/` and answers the bare path, the two OAuth documents at the host root and the copies inside the path. Give the daemon behind it `service.public_url` with the same path. The proxy in front of that image still has to forward `/crystalline` and the two host root paths to it.

**The web UI.** The daemon's embedded Fluid works under the prefix with nothing to build: it serves `index.html` with `<base href="/crystalline/" />` in place of the root tag, so every asset, API call, link and WebSocket of the page goes under the path. A server at the root serves the file as built.

**Sign-in.** Every cookie the server sets, the session and the single sign-on state, is scoped to the path (`Path=/crystalline`), so two instances on one host keep separate sessions. A server at the root keeps `Path=/`. `auth.oidc.redirect_uri` may carry the same path in front of the callback: `https://example.com/crystalline/api/v1/auth/oidc/callback`, and it has to be that exact path. A redirect address whose path disagrees with `service.public_url` is refused by `config set` and `config unset`, and found at startup it leaves single sign-on off with a warning naming both values. Without `auth.oidc.redirect_uri`, the daemon builds the callback from the host the browser used, the path of `public_url` and `/api/v1/auth/oidc/callback`; register that with the provider. See [Enterprise SSO](#enterprise-sso).

**OAuth.** The resource and the issuer are both the base, `https://example.com/crystalline`, and every access token is minted for that string: a token for the bare `https://example.com` is refused here, and the other way round. There is no check in the daemon or in `crystalline doctor` that the two host root paths reach it, because from inside it cannot tell. The check below does.

**Connecting.** `crystalline connect https://example.com/crystalline` (and `CRYSTALLINE_REMOTE_URL`) keeps the path. A client looks for each OAuth document at the host root address first and then at the copy inside the path. Under a path every document and endpoint the server names has to stay inside the base, and `connect` is refused otherwise. Two paths on one host are two servers: two sources, each with its own sign-in. The keychain entry is `crystalline-server:example.com/crystalline` and the cache folder is `remote/example.com~crystalline/`, where each `/` of the path becomes `~`. A server at the root keeps the key and folder it always had, so an existing connection is untouched. See [A local Crystalline with domains from shared servers](#a-local-crystalline-with-domains-from-shared-servers).

**Check it from outside.** Run each line from a machine on the other side of the proxy, and say `Accept: text/html` where the line does, because a browser says it and curl does not.

```sh
curl -s https://example.com/crystalline/health
curl -s -H 'Accept: text/html' https://example.com/crystalline/ | grep -o '<base href="[^"]*"'
curl -s https://example.com/.well-known/oauth-protected-resource/crystalline
curl -s https://example.com/.well-known/oauth-authorization-server/crystalline
```

- Health: `{"status":"ok",...}`. Anything else means the proxy does not forward the path to the daemon. Behind the Fluid image `/crystalline/health` is not forwarded and answers the app shell, so ask `https://example.com/crystalline/api/v1/auth/providers` instead, which answers JSON.
- The shell: `<base href="/crystalline/" />`. `<base href="/" />` means the daemon has no prefix: `public_url` is unset, has no path, or was refused at startup (read the daemon's first log lines for the warning). Another path means `public_url` and the proxy disagree. No line at all means the proxy answers the page itself.
- The protected-resource document (OAuth on): `"resource"` equals `https://example.com/crystalline`. The authorization-server document: `"issuer"` equals it. A 404 on either means the proxy does not forward that host root path to the daemon, so the two root lines are missing. Another address means `public_url` is wrong, or unset while `auth.oidc.redirect_uri` names the address (see [MCP clients over OAuth](#mcp-clients-over-oauth)). With OAuth off the daemon serves no such document at all, which is a 404 too.
- The bare prefix: `curl -s -o /dev/null -w '%{http_code}\n' -H 'Accept: text/html' https://example.com/crystalline` prints `200`. A `301` or a `302` means the proxy redirects it, and an MCP client cannot follow that.

## Enterprise SSO

Setting `auth.oidc.issuer`, `auth.oidc.client_id` and `auth.oidc.client_secret` (or the three matching `CRYSTALLINE_AUTH_OIDC_*` variables) turns on a sign-in button beside the local one. It is opt-in and additive: local accounts keep working, and an instance with none of the three set behaves exactly as it did before. All seven keys are read once when the HTTP surface starts, like `service.read_only`, so a change takes effect at the next start; a block missing any of the three required keys leaves single sign-on off and says which key is missing in a startup warning rather than refusing to come up.

Three routes come with it, all public because a browser reaching them has no session yet, and all under the existing `/api/v1` mount, so a reverse proxy that already forwards `/api/` needs no new rule:

| Route | What it is for |
| --- | --- |
| `GET /api/v1/auth/providers` | Whether to draw the button, and its label. Carries no issuer, client id or secret |
| `GET /api/v1/auth/oidc/login` | Starts the sign-in: redirects to the provider with PKCE (S256), a state and a nonce |
| `GET /api/v1/auth/oidc/callback` | Where the provider sends the browser back |

**Register the callback with the provider as the redirect uri**, spelled with the scheme and host your users reach the instance at: `https://<your-host>/api/v1/auth/oidc/callback`. Crystalline derives that address from each request's own `Host` header, and the scheme by one rule: a loopback `Host` (`localhost`, `127.0.0.1`, `[::1]`) with no forwarded scheme is `http`, and everything else is `https` - which is the same rule that decides whether a session cookie gets `Secure`. So a reverse proxy that passes the public hostname through as `Host` needs nothing more; a proxy that rewrites `Host` to `127.0.0.1:7411` must also set `X-Forwarded-Proto: https` (or RFC 7239 `Forwarded: proto=https`), or the redirect uri is built with `http://` and the provider refuses it. The rule has one consequence worth stating plainly: an instance served over plain HTTP on a non-loopback address gets an `https://` redirect uri it does not serve, so single sign-on is not supported on plain-HTTP deployments off loopback. An instance reachable under more than one hostname needs every one of them registered.

**Where that derivation cannot work, name the address instead.** `auth.oidc.redirect_uri` (or `CRYSTALLINE_AUTH_OIDC_REDIRECT_URI`) is used verbatim, and the request's own `Host` is not consulted at all: it has to be an absolute `https` url ending in `/api/v1/auth/oidc/callback` (under the path of `service.public_url` when it has one) - `http` is allowed only on loopback, for a development server - and it is refused at the moment it is set, with teaching text naming the key, rather than at the provider. That is the key for a proxy that rewrites `Host` to an internal address and cannot be made to forward the public one, and for a deployment whose public entrance simply is not what the process sees. One address, so an instance reachable under several hostnames still derives per request instead.

**With `auth.oauth` on, that key also names this instance to OAuth clients.** The origin of `auth.oidc.redirect_uri` (for an instance without `service.public_url`) - its scheme, host and port, with the callback path dropped - is the OAuth resource identifier: the `resource` and `issuer` both well-known documents publish, the address in the `WWW-Authenticate` challenge a refused agent reads, and the audience every access token is minted for and checked against. Unset, the identifier is derived from each request's `Host` by the same rule the callback address uses. So a deployment behind a proxy that rewrites `Host` wants this key set even with single sign-on switched off: without it, tokens are minted for the upstream's `127.0.0.1:7411` and the published `resource` is an address nobody outside the machine can reach. A value that is not an absolute `http` or `https` url falls back to per-request derivation with a startup warning, rather than publishing something unusable. `service.public_url`, when set, is that base (its path included) and outranks the origin of `auth.oidc.redirect_uri`; the redirect uri keeps its own job as the callback address.

**A first sign-in creates the account it signs in.** The durable key is the pair of the provider's issuer and the token's `sub` claim, and nothing else: a subject nobody has seen before gets a fresh account at `auth.oidc.default_role` (`viewer` unless you set it), with a login name derived from `preferred_username`, or from the local part of the address when the provider sends no username, folded and uniquified with `-2`, `-3` and so on when the name is taken. The account carries no password, so it signs in through the provider only, and it counts against `auth.max_users` like any other. A subject that has signed in before returns to the same account whatever the provider now calls that person: only the address follows a rename, never the login name, the role or the disabled flag, and a disabled account is refused the same way it is refused everywhere else. The provider's `name` claim sets the display name once, when the account is created; a later sign-in never overwrites it, so a person can change their display name in Fluid's Profile screen (`PATCH /api/v1/me`) and keep it.

**An invite link is taken by signing on.** On an instance with single sign-on the invite page offers that sign-in only, unless an admin made the link a local-account link. Accepting sends the browser to the provider as an ordinary sign-in does; the invite's token stays on the server, in the sign-in's pending record beside the state and the nonce, and never rides in a URL. The callback then redeems it: an identity that has signed in before gets the membership on its account, and one nobody has seen gets a fresh account at the link's role (not `auth.oidc.default_role`), linked and made a member in the same transaction that uses the link. The browser then lands on the invited domain's page, or on the start page for a link without a domain. A link that can no longer be redeemed when the browser comes back (revoked, expired, its maker no longer allowed) signs nobody in, and the browser reads a page that says why; the person can still sign in the ordinary way. See [Invite links](#invite-links).

**An address never joins an existing account.** An account created locally, and an account created by an earlier sign-on, are reached by their identity link or not at all: a provider that will hand anybody an `email` claim cannot hand anybody somebody else's account, and a person who has both a local account and a provider identity gets two accounts until the two are deliberately linked.

**Linking an identity to an existing account is an explicit act, by the person or by an administrator.** There are exactly two ways, and neither of them is an address matching:

- **From the profile.** A signed-in account presses "Link" on the SSO identity card. That is a `POST /api/v1/auth/oidc/login` carrying the session's CSRF token, answering with the provider's authorization endpoint in `location` for the browser to navigate to; the sign-on then runs as usual and the callback ties the identity to the account that started it. A POST rather than a link on purpose: the session cookie is `SameSite=Lax` and would ride a cross-site top-level navigation, so a GET that started a link could be started by any other page on the internet. `GET /api/v1/auth/oidc/login` stays the ordinary sign-in, and the same GET carrying `link=true` is refused with a 400 that says where linking lives. The account that started the link has to be the account that finishes it, resolved the same way on both ends (the session cookie, or the trusted header on an instance that uses one): a callback arriving with no live account is refused with 401 (sign in again and start over), one arriving on another account's session with 409, and an identity another account already holds with a 409 that never says which account that is - an operator can move it, and a sign-on must not become a probe for who holds an identity here. The same card lists what is linked (`GET /api/v1/me/identity-links`) and gives one up (`DELETE /api/v1/me/identity-links/{issuer}`, the issuer percent-encoded as one path segment).
- **From the command line.** `crystalline users link <name> --issuer <issuer> --subject <sub>` ties a pair to an account, and `crystalline users unlink <name> --issuer <issuer>` takes it away. This is the repair for a provider that re-issues its subjects - an Entra tenant re-registration, where every `sub` changes and every account is suddenly unreachable: unlink the stale identity, then link the new subject to the same account. Both commands write the accounts database directly, so they work whether or not a daemon is running.

**An account is never left with no way in.** An account a first sign-on provisioned has no password, so its identity link is its only credential, and unlinking the last one is refused - on the profile card and on the command line alike, in one sentence that names `crystalline users passwd`. Give it a password first, or, when the repair genuinely needs the account unreachable for a moment, pass `--force` to `crystalline users unlink`: it says what it left behind, and the account stays unreachable until it is linked again or given a password.

The client secret is stored but never rendered: `crystalline config show` and `crystalline doctor` print `(set)`, and the `configure` tool does not show it at all, and a failure from the provider reaches the browser as a sentence written by Crystalline, with the provider's own words going only to the daemon's `debug` log. Set the secret through `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET` where a deployment keeps credentials out of `config.yaml` entirely. `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE` reads it from a Docker secret. An `http://` issuer anywhere but loopback is accepted with a startup warning, because the secret and every ID token then cross the network in clear text.

What an operator sees in the daemon's log at its default level: every refused sign-in is one `WARN` line naming the reason category (a state that did not match, an expired sign-in, a token whose signature, issuer, audience, expiry or nonce did not validate, a discovery or key-set fetch that failed, a userinfo answer for another subject) and the issuer, and every validated sign-in is one `INFO` line naming the issuer and the subject (the pseudonymous key, which is what makes a sign-in traceable). No refusal line carries a state, a code, a nonce, a token or the secret, and no line at any level carries a presentation claim - a name, a username or an address. The `debug` lines that render a validation failure carry the validator's own text, which for a mismatched issuer or an expired token names the value in question (`iss`, `exp`) - a refusal an operator cannot locate is not much of a refusal - and `debug` is off at the default level. A provider that keeps `preferred_username`, `name` and `email` out of the ID token (Authelia 4.38 and later without a claims policy) has the missing ones fetched from its userinfo endpoint; an unreachable userinfo costs the sign-in those fields, not the sign-in. Two more limits protect the public login route: at most 10,000 sign-ins may be in flight at once, and past that a new one is answered `503` rather than evicting somebody mid-consent, and a provider whose discovery fails is not asked again for five seconds.

```mermaid
flowchart LR
    B[Browser] -->|1. GET /auth/oidc/login| D[Daemon]
    D -->|2. 302 with PKCE, state, nonce| B
    B -->|3. authenticate| P[Identity provider]
    P -->|4. 302 back with a code| B
    B -->|5. GET /auth/oidc/callback| D
    D -->|6. code plus client secret| P
    P -->|7. ID token| D
    D -->|8. session cookie, 302 to /| B
```

**Notes for Microsoft Entra ID**, gathered in one place since a tenant's setup touches all four of the following:

- **Tenant-specific issuer.** `auth.oidc.issuer` has to be the tenant-specific `https://login.microsoftonline.com/<your-tenant-id>/v2.0`, never the `common`, `organizations` or `consumers` endpoint a portal page shows by default (its literal `{tenantid}` template breaks issuer checks and is refused with that correction, and so are the three tenant-independent aliases). See the `CRYSTALLINE_AUTH_OIDC_ISSUER` row above.
- **A certificate over a secret.** Entra can authenticate a confidential client with a certificate credential instead of a client secret, and an organization's app-registration policy may require it. Crystalline speaks `auth.oidc.client_secret` only in 0.18.0 - register a client-secret credential for the app, or hold off on certificate-only tenants until that support lands.
- **Pairwise subjects move.** An Entra `sub` is tenant- and application-specific by default (pairwise), and it can change on a tenant reconfiguration - an app re-registration, a directory merge - which strands every account that first sign-on ever provisioned. The repair is the linking commands above: `crystalline users unlink <name> --issuer <issuer>` takes the stale identity off, then `crystalline users link <name> --issuer <issuer> --subject <new-sub>` puts the new one back on the same account, with `--force` on the unlink half when the account has no other way in for the moment between them.
- **App Roles over the `groups` claim.** Crystalline reads no group or role claim in 0.18.0 - every account provisioned through single sign-on lands at `auth.oidc.default_role`, whatever the person's Entra groups or App Roles say. If claim-based role assignment is ever added, App Roles is the better source to build it on than the `groups` claim: it rides the ID token directly, where `groups` needs a Microsoft Graph lookup past 200 memberships and is easy to get wrong at tenant scale.

## Proxy forward auth

A proxy that has already authenticated the person - a forward-auth deployment, the shape [Authelia](https://www.authelia.com/) or [oauth2-proxy](https://oauth2-proxy.github.io/oauth2-proxy/) sit in front of an application as - can name them to Crystalline in the standard `Remote-*` quartet instead of anybody signing in twice. `auth.proxy_headers` (or `CRYSTALLINE_AUTH_PROXY_HEADERS=true`) turns that on, and it is off in every install that has not asked for it: with the mode off, a request carrying `Remote-User` is resolved exactly as one carrying nothing at all, so a header a client made up buys nothing.

**This is trust-the-proxy, and the trust is total.** With the mode on, whoever can set `Remote-User` on a request that reaches this instance is whoever they say they are. That is safe under exactly two conditions, and both of them are the operator's to hold:

- Crystalline is unreachable except through that proxy. A port that is also reachable directly is an open door, not a protected one.
- The proxy strips client-supplied copies of all four headers and sets them itself. A proxy that forwards what a client sent (nginx does, unless told otherwise) hands every browser the ability to name any account.

There is nothing Crystalline can check about either one, which is why the mode is opt-in and why this paragraph is where it is.

| Header | What it is used for |
| --- | --- |
| `Remote-User` | The person. The identity key, and the only header that matters for who the request is |
| `Remote-Name` | The display name, set when the account is created and never overwritten later, so a name the person changes in their profile stays |
| `Remote-Email` | The address, refreshed when it changes |
| `Remote-Groups` | Parsed and discarded. Claim mapping is not built in 0.18.0: no group decides a role, a membership or a visibility. Read as a list header, so a proxy may send one comma-separated value or one header line per group; the other three are single-valued and a second copy of one of them is refused |

**A forwarded identity gets an account of its own.** The durable key is the pair `("proxy", <the forwarded user, folded>)`, stored in the same identity-link table single sign-on uses, and a first arrival provisions a fresh account at `auth.oidc.default_role` (`viewer` unless you set it, the same key both external-authenticator modes read) counting against `auth.max_users` like any other. It is never an existing local account of the same name: a `Remote-User: ada` beside a local admin called `ada` provisions `ada-2` at viewer and leaves the admin exactly as it was. That is the same no-silent-linking rule single sign-on follows, applied to a mode that asserts nothing but a name - and it means a person who has both a proxy identity and a provider identity has two accounts until somebody links them, with `crystalline users link <name> --issuer proxy --subject <the forwarded user>`.

**An invite link gives a forwarded identity the membership only.** The proxy names the person on every request, and the first one makes their account, so by the time the invite page accepts a link the account exists already: it gets the link's domain and level, raised and never lowered, and keeps the role it was made with; the link's own role never applies here. The forward-auth headers make the account at `auth.oidc.default_role`, and `auth.trusted_header` always makes it a viewer. The page offers no local account unless an admin made the link a local-account link, and accepting needs the forwarded identity and the CSRF token the first `/api/v1/auth/me` minted, like every other write. See [Invite links](#invite-links).

**Create the admin account before turning this mode on.** The first proxied request provisions an account and so ends the first-run wizard, and if that account is a viewer the instance has no admin and the way back is `crystalline users add --role admin` on the host.

The rest follows the modes already documented above: a disabled account is refused, a request that carries no `Remote-User` falls through to the ordinary session cookie (turning the mode on escalates nobody), the first `/api/v1/auth/me` mints the session whose CSRF token this identity's writes echo, and a `Remote-User` that cannot be a login name is refused `403` naming why rather than provisioning something unusable.

**One header mode at a time.** `auth.trusted_header` names a single custom header and `auth.proxy_headers` trusts the standard set; an instance configured with both leaves the HTTP endpoint refusing to start (a warning naming both keys and saying to pick one), while the daemon itself keeps running - MCP over stdio, and every other background task, is unaffected. Note what switching between them costs: accounts the trusted-header mode created carry no identity link, so an instance that turns that mode off and this one on provisions a second account for every person, and the old accounts (with their roles and memberships) stay behind. Link them rather than re-granting: `crystalline users link <old-name> --issuer proxy --subject <the forwarded user>` makes the account they already have the one the proxy signs them into.

**Agents are governed separately.** `auth.mcp` is what decides whether an HTTP MCP connection has to authenticate, and it is answered with a personal MCP token and nothing else. No `Remote-*` header is a way past that gate, whatever this mode is set to: a proxy vouches for a browser, and an agent presents its own credential.

**This mode and `auth.oauth` coexist by design, and the two are unrelated except at one seam.** With OAuth on ([MCP clients over OAuth](#mcp-clients-over-oauth)), the consent screen a client's browser lands on is signed in the same way every other Fluid page is here, forward-auth included. But `/api/v1/oauth/token`, `/api/v1/oauth/register` and both well-known documents are machine-to-machine legs, public by path and never read through `Remote-*` headers - a proxy in front of an OAuth-enabled instance must pass those paths through unauthenticated. Getting that wrong has a specific failure shape worth knowing before it is met in production: the request guard checks CSRF before it checks whether a path is public, so a proxy that injects `Remote-User` on every request hands the token endpoint a trusted-header identity with no CSRF token yet, which the guard answers `403` - silently breaking every token exchange and refresh a connected client attempts. Exempt `/api/v1/oauth/*` from whatever forwards the identity header at the proxy, rather than routing around it here.

**The GitHub App's webhook has to pass through without authentication, too.** GitHub delivers the App's events to `POST /api/v1/github/webhook` with no session and no sign-in of any kind; the proof is the signature over the body under the App's webhook secret, which the daemon checks itself. A proxy that asks for a sign-in on that path answers GitHub with a login page or a 401, every delivery fails, and access changes on GitHub then wait for the five minute cache. Let `POST /api/v1/github/webhook` through unauthenticated, at an authenticating proxy, a forward-auth proxy or a single sign-on gate in front of the instance alike. A forwarded identity header on it does no harm (the daemon reads none on this route), but there is nothing for it to do either.

```mermaid
flowchart LR
    B[Browser] -->|1. request| P[Forward-auth proxy]
    P -->|2. authenticate, strip client headers| P
    P -->|3. request plus Remote-User, -Name, -Email, -Groups| D[Daemon]
    D -->|4. look up proxy plus user in the identity links| A[(Accounts)]
    A -->|5. the linked account, or a fresh one| D
    D -->|6. answer, and a session on the first probe| B
```

## The stdio and HTTP surfaces can differ

One daemon can serve a local agent over stdio and a remote one over HTTP at the same time, and with `skills.serve` at its `auto` default those two clients are deliberately not served the same skill surface. An operator who notices that is looking at a decision rather than a bug, so here is the whole of it.

A stdio session runs in a `crystalline mcp` process the harness itself started, so that process knows which harness it belongs to: `crystalline install` registers it as `crystalline mcp --harness <name>`, and at startup it asks the local install receipt whether that harness has session hooks wired. If it has, the harness delivers the routing block from its own hook, so the session gets no second copy of the block. A harness that gets the skills as files is also served no skill surface (the `skills` tool, the six built-in `skill://` resources and the domains' skills over `skills/list`, the two prompts), when a live check confirmed that it loads them as files (Claude Code, Codex and Copilot today). A harness that gets its skills over MCP keeps that surface. Which of the two a harness gets is decided at its session start, see [Skills as files or over MCP](learning-loop.md#skills-as-files-or-over-mcp). Nothing in that decision comes from the connecting client, and it is fixed before the session starts.

An HTTP client gets no such treatment and never will: one daemon serves every HTTP connection, and a remote client never ran `crystalline install` on this machine, so nothing here says what it already has. A remote client is exactly who the served surface exists for.

There is a second asymmetry: the routing block a stdio session gets on arrival names every registered domain, while the one an HTTP session gets names only the domains its caller may read. A stdio session is the machine owner and keeps the whole block. Over HTTP the legacy `initialize` handshake and `server/discover` (the 2026-07-28 era's own onboarding path) both resolve the caller and render the block over its scope, as the `onboarding` prompt and `list_domains` do. A signed-in account sees the domains its account may read: the shared domains (none when its instance knowledge level is `none`) and the private ones it is a member of. An instance admin sees every domain. A session on the open tier (`auth.mcp` off) sees the shared domains only. A private domain the caller may not read is not named, not hinted at and not counted. The handshake carries a short pointer at `list_domains` with `include_routing: true` instead, which names no domain, when the server cannot read what the caller may see, when the caller may read no domain at all and when an agent of the loops is outside a run of its loop. The text depends on who asks, so it is rendered for each request and never cached across callers; `server/discover` marks its answer `cacheScope: private`.

Two things make the skills difference inspectable and overridable rather than mysterious:

- **See which answer a stdio session will get:** `claude mcp get crystalline` (and the Codex and Copilot equivalents) prints the registered command. If it reads `crystalline mcp --harness <name>` the session can be suppressed; if it reads plain `crystalline mcp` - which is what every registration written before that flag existed reads - it is served the full surface. Rerunning `crystalline install claude-code` repairs a flagless registration in place; it leaves a hand-edited one alone (a command that is not the one it writes, an entry in another scope, an environment block of your own) and prints the command you can run yourself. **It repairs Claude Code only.** Codex and Copilot registrations are read back through their own CLIs, whose `mcp get` output format has not been verified, and an install that cannot read what it is repairing must not touch it, so those are reported and left alone; replace one by hand with `codex mcp remove crystalline && codex mcp add crystalline -- crystalline mcp --harness codex` (the same shape for `copilot`), or set `skills.serve` explicitly and sidestep the whole question.
- **Turn the difference off:** set `skills.serve` explicitly to `true` or `false`. An explicit value always wins over the resolved answer, on both transports, so every client on the machine is served identically. Only the `auto` default produces the asymmetry.

Cursor, Kiro, Gemini CLI and Qwen Code keep the full skills surface until a live check confirms that they load the skills as files. OpenCode keeps it too, because only a harness with a session-start hook is served less. OpenCode has none, so its session also gets the full routing block over MCP.

## Read-only deployments

Pass `--read-only` to `serve` (or to `mcp`), set `service.read_only: true` in the config, or set `CRYSTALLINE_SERVICE_READ_ONLY=true` (the container-native spelling, see [Configure through environment variables](#configure-through-environment-variables)) to serve the content API read-only. Thirteen tools leave the MCP tool list on a default install, and seventeen once `github.enabled` is on, since the four collaboration verbs that write (`share_changes`, `resolve_conflict`, `withdraw_proposal` and `discard_changes`) follow the same gate. The seven write-gated ones (`write_engram`, `edit_engram`, `split_engram`, `move_engram`, `delete_engram`, plus `add_domain` and `remove_domain`, which register and unregister domains) are also refused if a client calls one by name, and so is `configure`, which writes settings. `evolve_engrams` and `provision` leave the list for a different reason and keep answering: the sweep is a pure read, but every finding it returns prescribes a mutation, and a queue of work nobody can work is noise where mutation is impossible; `provision` follows the write gate because every action but `status` writes. Of the Reflection tools, `write_reflection` and `discuss` leave because they write and `reflect` for the reason `evolve_engrams` does; `read_reflection` stays. Meanwhile `search_engrams`, `read_engram`, `list_domains` and the rest of the read tools stay. Sync, the file watcher and embedding keep running, so the index still follows external edits such as a git pull. On PostgreSQL a read-only instance does not reparse virtual domains after a parser change. A writable instance does, and so does a `crystalline sync` run on a machine where no read-only daemon serves that database; where one does, the command goes to that daemon and skips the reparse too. A read-only instance refuses a collaborative editing session too, along with every other write to the knowledge: the collab WebSocket upgrade is refused, so a Fluid page opens an engram to read but never to co-edit. The one exception is the MCP token surface (`/api/v1/me/mcp-tokens` in the API, the Agent access card in Fluid), which keeps working: what `read_only` protects is the knowledge, and a token is account state in the accounts database rather than knowledge - a read-only server with `auth.mcp` on is exactly where an agent cannot connect at all until somebody issues it one. The routes that manage agents of the loops and invite links (`/api/v1/agents`, `/api/v1/invites`) are not part of that exception: like the users routes, they still answer their lists but refuse every change on a read-only instance. `crystalline agents` on the server still works. `crystalline prompt system` and the routing block the server hands each connecting agent follow the same mode: both drop the write guidance and state that the knowledge is curated externally, and `prompt system --read-only` forces that variant on demand. The block reaches an agent by whichever channel its protocol revision uses - `initialize` for every revision before 2026-07-28, `server/discover` from then on, where the handshake no longer exists - and carries the read-only variant either way. This is the natural pairing for the git-sync setup in `compose.git-sync.yaml`, where knowledge arrives by reviewed git commits and agents only consume it. The mode is fixed for the daemon's lifetime, so an agent attaching to a running daemon gets that daemon's mode. Most operator tooling on the host (`verify`, `import`, `domain init`/`add` and `model download`) is unaffected: the boundary is that the served API is read-only, not the machine. `crystalline domain remove` is the exception and follows the mode like `crystalline config set` does, because it goes through the same engine entry point every other surface removes a domain through, and a read-only instance's registry is frozen along with its knowledge. That entry point also clears the domain's index rows, so the command needs the index open: on a Postgres deployment a removal while the database is unreachable fails rather than editing the config file alone, which is the right answer on a database - the rows are the owner's, and a config-only removal here would leave the domain live for the next owner. The error says as much and names the config file to edit by hand if the database is gone for good. The web UI is served in full, because reading it is all GETs: the daemon hands out the shell and the app renders itself read-only, so a read-only instance is browsable as well as searchable, and with `auth.anonymous: true` it is browsable logged out (see [Web UI from the daemon](#web-ui-from-the-daemon)).

Agents connect to the containerized daemon over its HTTP MCP endpoint, `http://localhost:7411` from the host (the image sets `CRYSTALLINE_SERVICE_HTTP=0.0.0.0:7411` by default, since a container has to bind every interface to be reachable at all - binding `127.0.0.1` inside a container is only reachable from inside that same container). The stdio `crystalline mcp` transport (see [Get started](../README.md#get-started) in the README) is for local, non-containerized processes; point a harness at the HTTP endpoint instead when Crystalline runs in a container. A browser reaches the web UI at that same address, since the image serves it built in ([Web UI from the daemon](#web-ui-from-the-daemon)). Every HTTP endpoint also answers `GET /health` with a JSON body carrying `status`, `version`, `started_by` (`serve`, `autostart` or `unknown`) and `http` (the bound address, `off`, or `unrecorded`), so a load balancer or uptime monitor can probe the daemon without an MCP handshake, and can tell a managed daemon from one a connecting agent started on its own. A script reading both surfaces should not read that pair as disagreeing: `/health` spells a closed HTTP endpoint as the string `"off"`, while the same state comes back as `null` in a `crystalline status --json`/ctl reply's own `http` field.

The HTTP transport is Streamable HTTP: every exchange is a POST whose response arrives as a minimal SSE stream carrying exactly the JSON-RPC message, with no optional SSE fields (no retry hints, no priming frames), so strict intermediary parsers - AWS Bedrock AgentCore Gateway among them - consume it cleanly. Streamable HTTP is the transport MCP revision 2025-03-26 introduced, and it carries every protocol revision this server serves: `2024-11-05`, `2025-03-26`, `2025-06-18`, `2025-11-25` and `2026-07-28`. What is not served is the older HTTP+SSE transport that 2025-03-26 replaced: a client opening the old-style GET stream is answered with an immediate `400 Bad Request` naming the missing session id rather than a silent hang. A client declaring a version string this server does not serve is refused at the handshake with the protocol's own `-32022 Unsupported protocol version`, which names the revisions it can retry with, rather than being half-served.

**The session model differs by revision, and an operator meets that at the load balancer.** A client on any revision before `2026-07-28` opens with an `initialize` handshake and is handed an `Mcp-Session-Id` it presents on every later request, so those requests have to reach the same instance. From `2026-07-28` there is no handshake and no session at all: each POST carries its own protocol metadata and is answered on its own, which is what SEP-2575 exists for, so **a modern client needs no session affinity** and any instance can answer any of its requests. The client-opened GET stream is gone in that revision too; a modern client that wants notifications opens a `subscriptions/listen` POST stream instead, and receives on it only the categories it asked for. The daemon's `http_sessions` figure in `crystalline status --json` counts the legacy sessions alone, by construction: a modern client creates none. Results a modern client gets also carry the revision's caching hints, and they authorize nothing: the scope is `public`, but `ttlMs` is `0` on every one, so a caching proxy or CDN in front of the port may share what it holds but may not treat any response as fresh, which means it may not reuse one, and a legacy client is sent no hints at all because the fields do not exist below that revision.

The HTTP transport and the JSON API validate the request `Host` header to block DNS-rebinding attacks, where a malicious web page tries to drive a reachable server from inside the victim's browser. They answer only requests whose `Host` is on the allow-list, which is loopback by default (`localhost`, `127.0.0.1`, `::1`) plus the host of `service.public_url` when it is set. The MCP transport also checks the `Origin` header a browser sends against the same hosts; a client that sends no `Origin`, which is every client that is not a browser, is not affected. That default already covers the `http://localhost:7411` access above with no extra configuration, and the bind address is independent of it: binding `0.0.0.0` changes nothing about which `Host` values are accepted. Reaching the daemon by any other name needs that name added - a compose service-name (`http://crystalline:7411`), a LAN hostname or IP, or a public hostname forwarded by a reverse proxy. Add it with `CRYSTALLINE_SERVICE_ALLOWED_HOSTS` (comma-separated) or the repeatable `serve --allowed-host <host>` flag; loopback stays allowed either way. A single `*` accepts any `Host` and turns the guard off, which is only safe behind a trusted reverse proxy or firewall that validates `Host` itself. The guard is not access control: it stops a web page in somebody's browser, but any other program can send `Host: localhost`. What keeps agents out is `auth.mcp` (see [Authenticated agents](#authenticated-agents)). A blocked request gets `403 Forbidden`; `GET /health` and the GitHub App's webhook are never guarded, so probes and deliveries keep working regardless. With OAuth served, the same list decides which `Host` the two well-known documents will name as this instance's origin - see [MCP clients over OAuth](#mcp-clients-over-oauth). A reverse proxy that rewrites the upstream `Host` to `localhost` needs no allow-list entry; one that forwards the original public `Host` (the common default) needs that hostname listed.
