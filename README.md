```
                                             ◆───◆───◆
                                            ╱ ╲ ╱ ╲ ╱ ╲
                                           ◆───◆───◆───◇
                                          ╱ ╲ ╱ ╲ ╱ ╲ ╱ ╲
                                 ◆───◆───◆╌╌╌◆╌╌╌◆───◇───◇
                                ╱ ╲ ╱ ╲ ╱ · · · · · ╱ ╲ ╱
                               ◆───◆───◆───◇╌╌╌·╌╌╌◇───◇
                              ╱ ╲ ╱ ╲ ╱ ╲ ╱ · · · · · ╱
                             ◆╌╌╌◆╌╌╌◆───◇───◆╌╌╌◆╌╌╌◆
                              · · · · · ╱ ╲ ╱ ╲ ╱ ╲ ╱ ╲
                               ·╌╌╌·╌╌╌◇───◆───◆───◆───◇
                                · · · · · ╱ ╲ ╱ ╲ ╱ ╲ ╱ ╲
                                 ·╌╌╌·╌╌╌◆╌╌╌◆╌╌╌◆───◇───◇
                                          · · · · · ╱ ╲ ╱
                                           ·╌╌╌·╌╌╌◇───◇
                                            · · · · · ╱
                                             ·╌╌╌·╌╌╌◇

 ░░░░░░╗░░░░░░╗ ░░╗   ░░╗░░░░░░░╗░░░░░░░░╗ ░░░░░╗ ░░╗     ░░╗     ░░╗░░░╗   ░░╗░░░░░░░╗
▒▒╔════╝▒▒╔══▒▒╗╚▒▒╗ ▒▒╔╝▒▒╔════╝╚══▒▒╔══╝▒▒╔══▒▒╗▒▒║     ▒▒║     ▒▒║▒▒▒▒╗  ▒▒║▒▒╔════╝
▓▓║     ▓▓▓▓▓▓╔╝ ╚▓▓▓▓╔╝ ▓▓▓▓▓▓▓╗   ▓▓║   ▓▓▓▓▓▓▓║▓▓║     ▓▓║     ▓▓║▓▓╔▓▓╗ ▓▓║▓▓▓▓▓╗
██║     ██╔══██╗  ╚██╔╝  ╚════██║   ██║   ██╔══██║██║     ██║     ██║██║╚██╗██║██╔══╝
╚██████╗██║  ██║   ██║   ███████║   ██║   ██║  ██║███████╗███████╗██║██║ ╚████║███████╗
 ╚═════╝╚═╝  ╚═╝   ╚═╝   ╚══════╝   ╚═╝   ╚═╝  ╚═╝╚══════╝╚══════╝╚═╝╚═╝  ╚═══╝╚══════╝
```

[![CI](https://github.com/jordiboehme/crystalline/actions/workflows/ci.yml/badge.svg)](https://github.com/jordiboehme/crystalline/actions/workflows/ci.yml)
[![License: MPL-2.0](https://img.shields.io/github/license/jordiboehme/crystalline)](LICENSE)
[![Latest release](https://img.shields.io/github/v/release/jordiboehme/crystalline)](https://github.com/jordiboehme/crystalline/releases/latest)
[![OKF BundleDex](https://bundledex.net/static-badge.svg)](https://bundledex.net)

**Crystalline intelligence for AI agents. Plain markdown underneath.**

Psychology splits intelligence in two: fluid intelligence reasons about a new problem in the moment, crystallized intelligence is what learning left behind, the vocabulary, the judgment and the lessons already paid for. A language model is fluid intelligence in its purest form, brilliant in the moment and a stranger at the start of every session. Crystalline is the other half: the crystalline intelligence an agent builds up and keeps, session by session, until it stops being a stranger and becomes a peer.

The difference it makes, in one exchange:

```text
Moving day
  You:    Here's the washing machine's manual as a PDF. Learn it - I am
          never reading 60 pages about laundry.
  Agent:  Learned it. Captured programs, error codes and maintenance
          into home (#appliances), manual attached.

Eight months later, a fresh session
  You:    The machine is blinking E18 and the display is in Italian??
  Agent:  Recalled from home: E18 is a blocked drain pump filter.
          Front panel, bottom right, quarter turn - towel down first,
          about a liter of water comes out.
```

## Get started

Crystalline is one binary. Two commands on a Mac with [Homebrew](https://brew.sh) and Claude Code:

```sh
brew install jordiboehme/tap/crystalline
crystalline install claude-code
```

Start Claude Code and say:

> Add two domains: books for what I read, and work for this repository. Here is my reading log from the last three years - work out what I actually like. Then capture what this repository is about.

The agent creates both domains with its `add_domain` tool, a folder with a starter MANIFEST each, captures what it learns from the log and from the repository as engrams, and the next session starts from them.

Fluid, the web UI, is at http://localhost:7411 and the first visit creates your admin account. What the install command wired, and how to undo it: [Claude Code setup](docs/setup/claude-code.md).

Using Claude Desktop? Install Crystalline first (Homebrew above, or the MSI below), then run `crystalline install claude-desktop` and confirm the dialog in Claude Desktop: [Claude Desktop setup](docs/setup/claude-desktop.md). If you use only Claude Desktop on a Mac, you can take the Desktop-only extension from the releases page, which carries Crystalline inside.

<details>
<summary>Linux</summary>

Via `.deb` package (Debian, Ubuntu and derivatives, amd64 or arm64):

```sh
version=$(curl -fsSL https://api.github.com/repos/jordiboehme/crystalline/releases/latest | grep -m1 '"tag_name"' | cut -d '"' -f4)
arch=amd64   # or arm64
curl -fsSLO "https://github.com/jordiboehme/crystalline/releases/download/${version}/crystalline_${version#v}_${arch}.deb"
sudo dpkg -i "crystalline_${version#v}_${arch}.deb"
crystalline --version
```

The package ships a systemd unit, installed disabled: see [Linux server with systemd](docs/deployment.md#linux-server-with-systemd) to run the daemon as a service. Then `crystalline install claude-code` and the prompt above.

</details>

<details>
<summary>Windows</summary>

Via MSI: download `crystalline-<version>-windows-amd64.msi` (or `crystalline-<version>-windows-arm64.msi` for Arm devices) from the [latest release](https://github.com/jordiboehme/crystalline/releases/latest) and double-click it, or install silently with `msiexec /i <file> /qn`. The installer adds Crystalline to the system PATH and upgrades in place. Windows releases are not code signed yet. Verify the download against `SHA256SUMS` or with `gh attestation verify <file> --repo jordiboehme/crystalline` ([how](docs/security.md#verify-a-release)), then confirm the SmartScreen prompt (More info > Run anyway).

The MSI also registers a Windows task that starts the Crystalline daemon when you sign in, which is what the Claude Desktop extension connects to.

</details>

<details>
<summary>Other harnesses and clients</summary>

| Client | Setup |
|---|---|
| Claude Desktop | [`crystalline install claude-desktop`](docs/setup/claude-desktop.md) |
| Codex CLI | [`crystalline install codex`](docs/setup/codex.md) |
| GitHub Copilot CLI | [`crystalline install copilot`](docs/setup/copilot.md) |
| Cursor | [`crystalline install cursor`](docs/setup/cursor.md) |
| Kiro | [`crystalline install kiro`](docs/setup/kiro.md) |
| Gemini CLI | [`crystalline install gemini`](docs/setup/gemini.md) |
| Qwen Code | [`crystalline install qwen`](docs/setup/gemini.md#qwen-code) |
| OpenCode | [`crystalline install opencode`](docs/setup/opencode.md) |
| Any MCP harness | [`crystalline mcp` over stdio, wired by hand](docs/setup/mcp-harness.md) |
| Remote clients | [A standing instruction for chat surfaces and the Messages API](docs/setup/remote-clients.md) |
| From the terminal | [The CLI mirrors everything an agent can do](docs/setup/terminal.md) |

</details>

Every [release](https://github.com/jordiboehme/crystalline/releases/latest) also ships the standalone `crystalline` binary for macOS (Apple Silicon and Intel), Linux (x86_64 and arm64, statically linked) and Windows (x64 and Arm64), with a `SHA256SUMS` file and its minisign signatures (Ed25519 and, since 0.38.0, post-quantum SLH-DSA), or build from a clone with `cargo build --release`. The macOS binaries are code signed and notarized, so Gatekeeper runs them without a prompt.

To update:

- `crystalline update check` says if a newer stable release is out and what `update now` would do on your install.
- `crystalline update now` updates the install, or downloads and verifies the package and prints the command or steps that install it.

See [Updating](docs/deployment.md#updating) for each install method and the opt-in daily check.

## Why not a memory feature

A chat memory is a hidden blob. One vendor owns it, it is tied to one model, and nobody around the agent can see it, review it, version it or share it. Crystalline is files you own: plain markdown, read by every agent and every person on the team, reviewed like code and kept in your own repositories. Change the model and the knowledge stays.

## What sets it apart

- **Plain markdown, an open format.** An engram is a markdown file with YAML frontmatter in [Google's Open Knowledge Format (OKF) v0.2](https://github.com/GoogleCloudPlatform/knowledge-catalog/tree/main/okf). Any tool reads it, nothing locks you in and the index is disposable: `crystalline reindex --full` rebuilds it from the files. Files are written as UTF-8 with LF line endings; a file with CRLF line endings is read as it is and converted to LF on its next write.
- **Scales past a folder of files.** Domains with MANIFEST routing, hybrid text-plus-semantic search, a knowledge graph and temporal filtering: the ten-thousandth engram is as findable as the tenth.
- **Knowledge retires, it does not disappear.** A fact that stopped holding is superseded, not overwritten. The old engram stays addressable by date ("what applied last June"), retired knowledge fades in ranking instead of vanishing and `crystalline evolve` tells you what the archive needs next.
- **Agents and people share one intelligence.** Agents work over MCP, people work in Fluid, and a team shares through GitHub pull requests, with review mode and private drafts for a domain that wants a gate.
- **Many ways to the right engram, and all of them fast.** An agent does not have to guess one query. It searches by meaning, follows typed relations through the graph, filters by tag or status, walks the links between engrams and pulls a whole neighborhood in one call. At ten thousand engrams a search comes back in well under half a second, so looking before answering costs it nothing.
- **Hello · Hallo · Hola · Bonjour · Ciao · Olá · Hoi · Ahoj · مرحبا · こんにちは · 안녕하세요 · 你好.** Search is multilingual: the built-in embedding model reads more than 200 languages, 52 of them with retrieval training, so a German engram answers an English question and the other way round, and a domain that mixes languages needs no translation.

## Fluid

The primary author in Crystalline is the agent. Fluid is how you take part: read what was learned, correct a fact, add knowledge of your own, in the browser, without spending a token. It is built into the binary and on by default at `http://localhost:7411`. An engram is a page, the editor previews live, everyone in the same engram sees each other's cursors, search is the same hybrid ranking the agents use and a maintenance page shows what the knowledge needs next. The full tour: [Fluid, the web UI](docs/fluid.md). Pages can use callouts, status labels, math, task lists, footnotes and diagrams, and pasting from a wiki or a browser becomes clean Markdown: [The Markdown Crystalline understands](docs/markdown.md).

![An engram in Fluid in the light theme: the learn, evolve, remember lifecycle as a diagram, observations, typed relations and the details rail](assets/fluid-engram.jpg)

## Deployment

Crystalline runs the same way in every scenario: a daemon in the middle keeps one search index in sync with knowledge, and one or more agents connect to it, whether over a local stdio pipe or a network HTTP endpoint. [docs/deployment.md](docs/deployment.md) walks through every shape with one diagram per scenario, plus running the container image, configuring through environment variables and read-only serving.

| Scenario | In one line |
|---|---|
| [Personal workstation](docs/deployment.md#personal-workstation) | The default: local folders, agents over stdio, one shared background daemon |
| [Updating](docs/deployment.md#updating) | `crystalline update check` and `update now` per install method, signed release checksums and an opt-in daily check |
| [Claude Desktop extension](docs/deployment.md#claude-desktop-extension) | `crystalline install claude-desktop` builds a small extension that connects Claude Desktop to the Crystalline you installed; a Desktop-only bundle with Crystalline inside exists for Mac users of Claude Desktop alone |
| [Team server](docs/deployment.md#team-server) | One container on the network, every agent connects over HTTP with its own token, and scheduled runners use agents of the loops |
| [Web UI from the daemon](docs/deployment.md#web-ui-from-the-daemon) | The browser UI ships built into the binary, on by default at localhost - browse what your agents know with zero extra moving parts, and follow the links they hand you into it |
| [Team server with Fluid](docs/deployment.md#team-server-with-fluid) | The scale-out variant: nginx replicas in front when one daemon port is not enough |
| [Linux server with systemd](docs/deployment.md#linux-server-with-systemd) | The .deb ships a unit, disabled by default; enable it once and agents connect over HTTP |
| [Published read-only domains](docs/deployment.md#published-read-only-domains) | Knowledge curated in a git repository, served read-only to agents |
| [Air-gapped or egress-restricted](docs/deployment.md#air-gapped-or-egress-restricted) | The `with-model` image or a pre-fetched model directory; nothing at runtime needs the network (with `evolve.contradictions` off, or its checkpoint pre-fetched too) |
| [Windows with the GPU add-on](docs/deployment.md#windows-with-the-gpu-add-on) | `crystalline gpu install` lets the local models run on a dedicated graphics card on Windows x64; without a fitting card the add-on runs them on the CPU, faster than the built-in engine |
| [Embeddings through Amazon Bedrock](docs/deployment.md#embeddings-through-amazon-bedrock) | A pod computes its search vectors with a Bedrock model, with credentials from EKS Pod Identity, and no local model on the CPU |
| [Run on PostgreSQL](docs/deployment.md#run-on-postgresql) | One active instance owns a PostgreSQL database with its accounts, settings, domain registry, sealed secrets and index, a standby takes over; a redeploy keeps everyone signed in; on RDS it can sign in with the pod's IAM role instead of a password |
| [Team knowledge on GitHub](docs/deployment.md#team-knowledge-on-github) | A domain tracks a GitHub repository; sharing goes through reviewed proposals, or straight to the branch where the domain says so |
| [Team server with a GitHub App](docs/deployment.md#team-server-with-a-github-app) | An App of your own reads, pulls and shares; access to each domain follows the repository on GitHub |
| [Reflection on a team server](docs/deployment.md#reflection-on-a-team-server) | People and agents work on a domain's Reflection on one home instance, backed up to its own branch |
| [Loop runners](docs/deployment.md#loop-runners) | A CronJob, a `watch` process, [Docker containers at home](examples/docker-claude/) with Claude Code on your own subscription, an n8n workflow or [Reverie](reverie/README.md) (Claude on Amazon Bedrock) runs the reflect and evolve loops when work is due, as an agent of the loops with a token that works only during a run, and shares the changes as a pull request |
| [Authenticated agents](docs/deployment.md#authenticated-agents) | HTTP MCP requires a personal token per agent, issued in Fluid or from the CLI; agents of the loops get `cag_` tokens from `crystalline agents` |
| [MCP clients over OAuth](docs/deployment.md#mcp-clients-over-oauth) | A hosted client such as Claude.ai signs the person in and consents once; no token is pasted |
| [A local Crystalline with domains from shared servers](docs/deployment.md#a-local-crystalline-with-domains-from-shared-servers) | `crystalline connect` adds a server as a source; your agent sees your local domains and every server's at once, through one registration |
| [Under a path](docs/deployment.md#under-a-path) | Share a host name: `https://example.com/crystalline` behind nginx or Caddy, with the proxy stripping the path or passing it through |
| [Enterprise SSO](docs/deployment.md#enterprise-sso) | Sign in through an OpenID Connect provider; an account is provisioned on first sign-in, and an invite link is taken by signing in |
| [Proxy forward auth](docs/deployment.md#proxy-forward-auth) | A forward-auth proxy (Authelia, oauth2-proxy) names the signed-in person in a header quartet; an invite link gives that person the membership it offers |
| [Metrics](docs/deployment.md#metrics) | Response times, errors, background work and the cost of the loops, sent to an OpenTelemetry receiver such as a Datadog Agent; off by default |
| [What to look for when Crystalline goes wrong](docs/operations.md) | The log lines that matter, how a request id leads to them, filters for your log platform and what to send in a report |

## Go deeper

- The Crystalline Handbook is the book-length guide: the idea, the system, installation and the full working loop, written to be read in an evening or to run a training from. Read it online at https://jordiboehme.github.io/crystalline/, or download the [PDF](https://raw.githubusercontent.com/jordiboehme/crystalline/handbook-downloads/crystalline-handbook.pdf) or the [EPUB](https://raw.githubusercontent.com/jordiboehme/crystalline/handbook-downloads/crystalline-handbook.epub).
- [The docs](docs/README.md): setup per harness, how an agent learns, teams, verify and evolve, the Reflection, virtual domains, architecture.
- [FAQ](docs/faq.md): the short answers, and why not just a folder of files.
- [Deployment](docs/deployment.md): every scenario from a laptop to an air-gapped server, one diagram each.
- [Security](docs/security.md): what Crystalline reads, writes and sends, how to close the local listener, and how to verify a release.
- Found a rough edge or a missing piece? [Open an issue](https://github.com/jordiboehme/crystalline/issues) - and if Crystalline made your agent a better peer, a star helps others find it.

## Feedback and contributing

Found a bug or have an idea? Open an [issue](https://github.com/jordiboehme/crystalline/issues). Report a security problem in private, as [SECURITY.md](SECURITY.md) describes. How to propose a change, and which tests and checks it needs, is in [CONTRIBUTING.md](CONTRIBUTING.md).

## Support

Crystalline is free and open source. If it earned its place in your workflow, you can support the work here:

[![ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/V7V31T6CL9)

## Privacy Policy

Crystalline is local-first: no telemetry, no analytics, no accounts and no data collection by the developer. Every engram lives as a markdown file plus a local search index on your own machine, entirely under your control.

Crystalline never sends your knowledge to a language model: the model runs in your agent harness, which receives what Crystalline answers and passes it to the provider you chose there.

One outbound connection happens by default:

- **Hugging Face**, for a one-time download of the local embedding model. It starts automatically on first start, or explicitly with `crystalline model download`, and sends no engram data. Once the model is cached, no further call is made. Point `HF_ENDPOINT` at a mirror, or `CRYSTALLINE_MODELS_DIR` at a pre-fetched copy, to avoid the connection. Governed by the [Hugging Face privacy policy](https://huggingface.co/privacy).

Every other connection exists only after you turn it on:

- **GitHub**, once you turn on team collaboration (`crystalline config set github.enabled true` and `crystalline connect github`). It uses your own OAuth token, and engram data flows only to the repositories you choose to share it with. `github.api_url` points it at a GitHub Enterprise server instead. Governed by [GitHub's privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement) or your own server's terms.
- **Hugging Face again**, once you turn on the contradiction check (`evolve.contradictions`), for a one-time download of its local NLI model into the same cache. It sends no engram data.
- **GitHub and Hugging Face**, when you run `crystalline gpu install` on Windows, for the optional GPU add-on and its model files. It sends no engram data and needs no account. The add-on contains Microsoft's ONNX Runtime, whose telemetry Crystalline switches off before it loads.
- **Your single sign-on provider**, when you configure OIDC sign-in for the web UI. Crystalline talks to the issuer you name.
- **A remote embedding service**, when you set `embeddings.provider: openai-compatible` or `embeddings.provider: bedrock` in `config.yaml` or through `CRYSTALLINE_EMBEDDINGS_PROVIDER`. The text of your engrams is then sent to the endpoint you configure, or to Amazon Bedrock in your AWS Regions, to compute its embeddings. The default provider is local and sends nothing.
- **A PostgreSQL server**, when you set `database.backend: postgres` and `database.url` to keep the accounts and the search index in the database, with one active instance and a standby that takes over. The index holds the text of your engrams.
- **A Crystalline server you connect to**, after `crystalline connect <url>` (or with `CRYSTALLINE_REMOTE_URL` and `CRYSTALLINE_REMOTE_TOKEN` set). Searches and engram reads and writes for its domains go to that server, under your account there. A search over all domains also sends the search text to it. Your local engrams stay on your machine. Its domains can also install skills and tools into your harnesses, and an agent session can change domains and settings there; see [what a connection means](docs/deployment.md#a-local-crystalline-with-domains-from-shared-servers).
- **A metrics receiver**, when you set `CRYSTALLINE_METRICS=otlp`. The server then sends numbers about itself to the address you name, for example how long requests take. With the default settings they hold no engram text, no search text and no name of a person. See [Metrics](docs/deployment.md#metrics).

Nothing else leaves the machine.

The developer shares nothing with anyone. Data retention is entirely user-controlled: deleting an engram deletes its file. Removing a domain leaves its Markdown files on your disk, only a virtual domain is deleted with its engrams. What was shared or backed up to a GitHub repository stays in that repository's history. Uninstalling Crystalline leaves your Markdown untouched.

Questions: jordi@boehme-lopez.de.

## License

Mozilla Public License 2.0 - see [LICENSE](LICENSE).
