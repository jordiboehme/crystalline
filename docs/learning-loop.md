# How an agent learns

Onboarding at session start, recall while it works, capture before it ends: this page is the loop, the tools behind it and the skills that teach an agent to run it well.

## How it works

- **Domains** are folders of knowledge. Each one carries a `MANIFEST.md` describing its scope and when an agent should route a task there.
- **Engrams** are the unit of knowledge: one markdown file with YAML frontmatter, holding prose, observations (`- [category] a captured fact or lesson`) and relations (`- rel_type [[Other Engram]]`) to other engrams.
- **Built on an open format.** The engram format extends [Google's Open Knowledge Format (OKF) v0.2](https://github.com/GoogleCloudPlatform/knowledge-catalog/tree/main/okf): plain markdown with YAML frontmatter, readable by any OKF tooling, with no lock-in. Unknown keys are always preserved, and every engram records who wrote it and when, and an agent's capture records which model it was. Crystalline layers its routing, temporal and knowledge-graph conventions on top, so OKF documents drop straight into a domain and your knowledge stays portable, diffable files whatever tools come next.
- **Knowledge retires, it does not disappear.** When a fact stops holding, the old engram is superseded rather than overwritten: its `status` marks it as no longer current, `valid_from`/`valid_to` keep the past addressable by date ("what applied last June") and the lessons it taught carry forward as unbounded knowledge - the way a person still draws on a past job without mistaking it for the present. A retired engram stays in every search; it is only softly faded in ranking, so current knowledge surfaces first without the past ever going missing.
- **MANIFEST routing** lets an agent (or a person) figure out which domain owns a task without reading every file: `crystalline prompt system` turns each domain's `## When to Use` bullets into a compact session-start briefing.
- **Fluid** is the browser UI for an instance, and it is the half of this that is for people: Crystalline stores what was learned, [Fluid](fluid.md) is where you read, edit and think with it.

## Session onboarding

Every MCP client is onboarded automatically: the crystalline server's instructions, returned when a client connects, carry a live routing block. That block is one line per registered domain summarizing when to use it, plus the behavior rules. The first rule is to search before you answer: run `search_engrams` before any answer from memory or a web search, also for research, compare, evaluate and recommend questions. The second rule says that a task starts with a search on its subject, and the other rules say that a narrow question searches that domain, a broad question sweeps all of them and writes always name a domain. A client with no session hook, such as Claude Desktop, gets everything it needs to search first from this block and the tool list alone. The block names the exact crystalline tools each rule refers to (`search_engrams`, `write_engram` and the rest), so an agent with several MCP servers connected knows which tool on which server to call.

Domain lists and file-domain MANIFESTs are read fresh for every new connection; virtual-domain routing lines follow the daemon's latest snapshot, refreshed on every stdio connection and on every local virtual write. Claude Desktop and any harness that shows the model its MCP server instructions need no further setup. A harness installed on this machine with `crystalline install` is the one exception, and it needs no setup either: its own session hook delivers the block, so the server recognizes it at connect time and hands it a one-line pointer instead of a second copy (see [Skills over MCP](#skills-over-mcp)).

The block is sized for clients that truncate server instructions: the intro and the behavior rules come first and always fit, and the domain lines that follow shrink to one bullet each, then to one line of domain names with the first words of each domain's Scope (or of its routing line when it has no Scope), and only to a single count line when even the bare names do not fit, rather than pushing the rules out of view. This reaches every client. A stdio client (Claude Desktop, Claude Code) is the machine owner and gets every domain. An HTTP client, such as the claude.ai connector to a central server, gets the same block over the domains its caller may read, both on `initialize` and on `server/discover`; a domain it may not read is not named and not counted. When the server cannot tell what the caller may read, or the caller may read no domain, the handshake carries a short pointer at `list_domains` instead, which names no domain. The budget counts the note on the TOON response format that the server adds after the block, so the served text stays under the 2 KB cut. An old Claude Desktop launcher appends a short upgrade note after it. Nothing is lost either way, since `list_domains` with `include_routing=true` returns the whole index on demand.

The same routing block is available outside MCP: `crystalline prompt system` renders it to stdout from every registered domain's `MANIFEST.md`, to feed to an agent as session context. Over MCP there is no workspace, so `prompt.rules` filters and repo-local `preferred_domains` apply only on this path. `crystalline prompt system --workspace .` scopes it to the current repository; a relative workspace is made absolute before the rules are matched, and a rule key ending in `/**` (say `~/work/website/**`) matches that folder itself as well as everything under it. `--domain <name>`, repeatable, renders only the domains you name, in the same order, in every output format. `prompt` takes a subcommand naming the kind of prompt to generate: `system` for hook-driven harnesses, `connector` for the snippet on [Remote clients](setup/remote-clients.md).

The generic harness recipe: run `crystalline prompt system` at session start and inject its stdout as context before the agent does anything else. In Claude Code that is a `SessionStart` hook in `settings.json`, matched on `startup|clear|compact` so the routing block is re-injected after `/clear` and after a compaction as well as on a fresh start (a resumed session is deliberately excluded, since its transcript already carries the earlier routing block). [Get started](../README.md#get-started) covers `crystalline install`, which writes this hook for you; by hand it is:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "startup|clear|compact",
        "hooks": [
          { "type": "command", "command": "crystalline prompt system --harness claude-code" }
        ]
      }
    ]
  }
}
```

Any harness with an equivalent session-start hook can run the same command the same way. `crystalline install` writes that hook for Cursor (`~/.cursor/hooks.json`, `--format cursor`), Kiro (`~/.kiro/hooks/crystalline.json`), Gemini CLI (`~/.gemini/settings.json`, `--format hook-specific`) and Qwen Code (`~/.qwen/settings.json`, `--format hook-specific`). It never edits an instruction file such as CLAUDE.md, AGENTS.md, GEMINI.md or QWEN.md. [OpenCode](setup/opencode.md) has no such hook: it puts the instructions of an MCP server into its system prompt, so the routing block arrives over MCP.

## The learning loop

Experience only compounds when capture actually happens. The loop has three beats: the agent recalls what is known at session start, works with it and captures what it learned before the session ends. The last beat is the one agents skip when nothing reminds them, so `crystalline install` wires the reminder.

It is a `Stop` hook running `crystalline hook stop`: a once-per-session, late nudge that fires on the first stop after a session gains real substance. It stays silent otherwise: below the substance threshold, once it has already fired, in read-only mode or with no domain registered. When it fires, it asks the agent to review the conversation for durable learnings, propose capturing each one into the fitting domain (the same propose-first, wait-for-a-yes shape the capture skill follows) and raise the salience of any recalled engram that proved key to the task. Where a team domain holds work the team has not seen, one more line counts it and asks the agent to propose sharing it with `share_changes`. It is still a proposal to say yes to, since sharing publishes somebody's work for review.

The reminder costs about 175 tokens, at most once per session. Remove it with `crystalline uninstall <harness>`, or leave it out from the start with `--skip-hooks`.

There is a third hook: a `UserPromptSubmit` hook running `crystalline hook prompt`, installed for Claude Code, Codex and Copilot alike, so what an earlier session learned meets the agent when it is relevant, without it having to decide to search first. In Claude Code and Codex each prompt arrives with at most three engrams, named by `crystalline://` address, one line each - a head start to read with `read_engram`, not the answer itself. A given engram is named once per session, and again after `/clear` or a compaction. It costs about 200 tokens when it has something to say, and nothing when it does not: it stays silent without a running daemon, before the index has embeddings, or once `recall.enabled` is turned off; `recall.limit` and `recall.min_score` are its cap and its floor (3 and 0.69 by default). Copilot gets the same hook entry but has no channel yet for what it would say, so it stays installed and inert there.

Inside a subagent every one of these hooks stays quiet. A hook call that names a subagent (`agent_id`) gets no routing block, no recall and no capture or maintenance ask, and it leaves the main session's state alone. A session started with `claude --agent <name>` is still a main session and keeps its hooks. Claude Code gives each subagent one short block when it starts instead, through a fourth hook: `SubagentStart`, which runs `crystalline hook stop` so that an older binary ignores it and any uninstall removes it. The block reads:

```text
Crystalline (you are a subagent):
- Search Crystalline (search_engrams, read_engram) before you start.
- Never ask the user; decide, or name what is open in your report.
- Skip reflect, evolve_engrams and Crystalline maintenance notices.
- Before you finish, store what saves a later session from reinventing the wheel or stepping into the same trap: facts, decisions with their reason, gotchas. Never what you did, what the files you read already say or what any model knows anyway. Search first; edit the engram that covers it (expected_checksum, re-read and retry on a conflict), else write one with an explicit domain. Domain unclear: name it in your report. Your task's instructions win.
```

So a subagent searches freely, never asks you anything and leaves reflect and evolve to the main session. It stores what it learned itself, without asking anybody and without handing it back: facts, decisions and gotchas that save a later session from the same work or the same trap, never what the files already say or what any model knows. The store bullet is left out in read-only mode, when no domain is writable, and for the built-in `Explore` and `Plan` agents, which only read. With no domain at all, or for an internal agent without a type, there is no block. A task that says not to write, or gives the writes to someone else (an ingestion split over several subagents, for example), wins over the block. The block reaches foreground and background subagents alike, and a nested subagent gets its own. Inside a Claude Code subagent no `SessionStart`, `UserPromptSubmit` or `Stop` fires anyway, and when a background subagent finishes, its notice reaches the main session as a prompt the recall hook leaves alone. In Codex and Copilot a hook call that carries the subagent's id stays quiet in the same way; neither gets a block yet. Cursor, Kiro, Gemini CLI and Qwen Code have only the session-start hook. For OpenCode the install sets up no hook.

A subagent with the store bullet writes engrams without asking you, and what it stores comes back as recall in later sessions. To give the block only to some agents or to turn it off, edit the `SubagentStart` entry in the settings file instead of deleting it: give it a `matcher` that names the agent types that should get the block, a regular expression such as `^general-purpose$`, or one no agent type has, such as `^none$`, to turn it off. A later install, and the update of the hooks after an upgrade, keep an edited entry as it is; a deleted one comes back.

One session, hook by hook:

```mermaid
sequenceDiagram
    participant H as Harness
    participant C as crystalline hooks
    participant D as Daemon
    participant A as Agent
    participant F as Domain files
    participant S as Subagent
    H->>C: SessionStart
    C->>D: prompt system
    D-->>A: routing block, one line per domain
    H->>C: UserPromptSubmit
    C->>D: hook prompt
    D-->>A: up to three engram addresses
    A->>D: search_engrams, read_engram
    D-->>A: recalled engrams
    A->>D: write_engram
    D->>F: engram written, index updated
    H->>C: SubagentStart
    C-->>S: subagent block, once per subagent
    S->>D: search_engrams, write_engram
    H->>C: Stop
    C-->>A: capture nudge, once per session
    A->>D: write_engram after a yes
```

## Teach and learn

The MCP server exposes 24 tools on a default writable instance: 23 in a harness whose install already carries the skills as files, 11 serving read-only. The six collaboration tools appear beside them once `github.enabled` is turned on (see [Share knowledge with a team](teams.md#share-knowledge-with-a-team)). That takes a read-only instance to 13, not 17, since only `update_domain` and `origin_status` read without writing. The list is the same for every client connected at that moment. Capturing knowledge as a byproduct of work is the core loop:

- **`write_engram`** - capture a new engram. `domain` is always required (there is no default domain for writes, so an agent never writes into the wrong place). `permalink`, `status` and `recorded_at` are filled in for you. The receipt may name the three existing engrams closest in meaning to what was written, so the write is also a search.
- **`search_engrams`** - call it first, before you answer from memory, before you guess and before you run a web search (also for research, compare, evaluate and recommend questions), before writing, and to recall what is already known. Its description opens with that, and `build_context` opens with where its anchor comes from: a hit of `search_engrams` or a routing line. Defaults to hybrid text-plus-semantic ranking across every domain; pass `domains` to narrow it, or filter by `type`, `tags`, `status` or arbitrary `metadata_filters` with no query text at all.
- **`edit_engram`** - refine an engram in place (`append`, `prepend`, `find_replace`, `replace_section`, `insert_before_section`, `insert_after_section`, `set_frontmatter`) instead of creating a duplicate for the same topic. `set_frontmatter` assigns one field by name: `tags` as a whole new list in `values`, or one `value` for `status`, `valid_from`, `valid_to`, `stale_after` (legacy spelling `review_after`), `source_date`, `resource`, `source_version`, `salience` or `verified`. Retiring an engram, retagging it or recording a re-check is then a field assignment rather than a text substitution.
- **`split_engram`** - move part of an engram into a new engram of its own, in one step. Validity is set per engram rather than per bullet, so when one fact in a bundle stops holding while the rest still does, split before you retire. Name the observation lines or the section headings that move, and the call writes the new engram with the source's tags and a `stable` status and links the pair with `derived_from` and `split_into`. That leaves the source holding exactly what expired, and the facts that still hold addressable on their own.
- **`build_context`** - given a `crystalline://domain/permalink` anchor, follow its relations and links (across domains too) to assemble the neighbourhood around a task before diving in. The neighbourhood comes back ranked by how strongly each engram connects to the anchor, salience-aware, so `max_related` keeps the most relevant. Each node carries its `status` and `tags` beside its title and `type`, so a tentative engram (status `draft`, `proposed`, `idea`, `poc` or `open`) shows as one without a read; there is no content, so read an engram before citing it.
- **`vocabulary`** - list the tags, observation categories, relation types and engram types and statuses already in use, with counts, and reuse an existing term before coining a near-duplicate.
- **`remove_domain`** - unregister a domain the agent should stop learning from, the counterpart to `add_domain`. The registration and the search index rows go and the knowledge does not: a folder domain's markdown stays on disk (point `add_domain` at the folder again and it is re-adopted) and a team domain's GitHub repository is never touched. A team domain is reconnected with its repository rather than with its folder, which is what the confirmation says. A virtual domain is the exception, since its engrams live in the database and are deleted with it, so every surface refuses until the removal says `purge`. On a client that can ask, the tool puts one question to the person first. Its checkbox is already checked, so Accept removes the domain and Decline keeps everything. On your own machine you may remove any domain; on a shared instance it takes an instance admin, or a private domain's owner.
- **`evolve_engrams`** - ask what the archive needs instead of waiting to trip over it: a read-only sweep of one domain or all of them that returns a ranked maintenance queue, every finding carrying the evidence it fired on and the exact next action. It sees temporal and lifecycle debt (a `valid_to` that elapsed while the status still reads current, a `stale_after` past due, a replacement that landed while the retirement was never finished), structural gaps (unresolved `[[links]]`, one-sided relation pairs, orphans, oversized engrams and stubs), the still-valid observations a retirement is about to take down with it, redundancy (near-duplicate clusters and drifted tags), and meaning (semantic twins - the same knowledge in different words - and, with the contradiction check on, a possible contradiction between two observation lines). A finding marked `mechanical` completes intent the archive already records; one marked `judgment` changes what the archive claims and wants a yes first. It is the tool behind `crystalline evolve`.

Attachments run the same loop in the other direction: files enter through Fluid (or a domain archive), never through an agent write, and reach an agent as resource links on `read_engram` that `resources/read` fetches by URI. So the slide deck a person drops onto an engram is something the next session reads and learns from rather than an opaque blob, and `evolve_engrams` raises a finding whenever a fresh or changed file still needs capturing.

Observations are the atomic unit of an engram's body: top-level bullets like `- [decision] we chose Postgres for the write path #database`. Categories are free text; useful ones are `decision`, `fact`, `pattern`, `gotcha`, `convention`, `lesson`, `risk`, `insight`, `idea`, `proposal` and `poc`. Relations connect engrams: `- depends_on [[Other Engram]]`, or `- "relates to" [[Other Engram]]` for a multi-word relation type.

A long source can be kept word for word, but only beside its distillation, never instead of it. The summary is an ordinary engram where its topic lives; the full text goes in as a `type: source` engram under a `sources/` folder, and the two link both ways with `summarizes` and `summarized_by`. A `type: source` engram may be four times the ordinary verify token budget (10000 tokens by default), and a text still over that becomes sequential part engrams.

Temporal fields are plain and easy to get wrong by overthinking them: an absent `valid_from` means the engram has always been valid, an absent `valid_to` means it is valid forever. When set, the fields are plain ISO dates (YYYY-MM-DD) at day granularity, and the write drops a sentinel far-future value outright, since absence already means forever. Set them only when a fact is genuinely time-bounded (a policy that changes on a known date, a temporary workaround). `status` and `type` have recommended value sets stated in the tool descriptions themselves (status: `stable`, `implemented`, `draft`, `proposed`, `idea`, `poc`, `open`, `deprecated`, `superseded`, `archived`, `legacy`; type: `engram`, `guide`, `decision`, `architecture`, `runbook`, `reference`). `stable` is the default, and `current` is its older spelling for the same state. The sets exist so an agent can tell an idea apart from current fact, and they are guidance, never a global enum a write is rejected for.

`crystalline://<domain>/<permalink>` is the one absolute form of an address. An identifier without the scheme is domain-relative, so pass a bare permalink and name the domain separately. A file path is not an identifier; a miss names the permalink it probably meant.

Exceptionally valuable knowledge can carry a numeric `salience` key (0 to 10) in `metadata`, the way a memory formed during an exceptional event encodes more strongly: hybrid search adds a small bounded lift for it, so a salient engram ranks above equally relevant unmarked ones while relevance keeps the upper hand and nothing is ever filtered out by it. An agent raises it later on an engram that proved to be the key to a task; the lift's strength is the `search.salience_weight` setting (0.0 to 1.0, default 0.15, 0 disables it). An engram that only the semantic half of the search found gets a smaller share of the lift, because such hits lie close together in score: with the defaults at most about 0.028, so a clearly closer meaning stays ahead of a high salience. The counterpart on the way out is `search.retired_weight` (0.0 to 1.0, default 0.6, 1.0 disables it): an engram whose `status` is `deprecated`, `superseded`, `archived` or `legacy` is softly faded by it in ranking, never filtered out.

The CLI mirrors the mutating and read tools directly for scripting and quick edits outside an agent session: `crystalline write`, `read`, `edit`, `move`, `split`, `delete`, `search`, `context`, `recent` and `vocabulary` take the same parameters as their MCP counterparts.

Tag identity is case-folded, so `Foo` and `foo` are the same tag; the files keep whatever case you wrote. For the rest of tag drift - a separator swap or a plural - `crystalline vocabulary` and `crystalline doctor` surface near-duplicate clusters, and two CLI-only commands consolidate them: `crystalline tags rename <old> <new>` and `crystalline tags merge <old> <into>`. Both rewrite only the tag tokens, preview before writing and take `--dry-run`, `--yes` and `--domain`. A merge also records the fold in the MANIFEST's `## Tag Aliases` section, one line per fold as `- old -> canonical`, so a search for the old name keeps resolving forever. Bulk rewrites are deliberate maintenance, which is why these live on the CLI rather than as MCP tools.

## Skills

The `skills/` folder ships six harness-agnostic agent skills plus one consolidated skill, teaching an agent how to use Crystalline well:

- **`crystalline-routing`** - which domain(s) to search for a task, when to sweep every domain instead, temporal filtering for "what is true now", and when to fall back to reading a MANIFEST directly.
- **`crystalline-capture`** - when captured knowledge is worth writing down, searching before writing to avoid duplicates, editing an existing engram instead of forking the topic, and the observation-category and temporal-field conventions that keep engrams useful later.
- **`crystalline-schema`** - authoring a Picoschema schema engram for a domain that wants structure, inferring one from what is already captured, and validating conformance.
- **`crystalline-collaboration`** - working in a domain that has a team origin: checking status at session start, updating before deep work, sharing a coherent unit of knowledge as a proposal and relaying its review URL, conflict etiquette and connecting a new teammate end to end.
- **`crystalline-provisioning`** - setting up and managing what a domain ships: where the tools repo lives, the folder layout and names, bringing in skills you already have, the MANIFEST section, the allow or deny decision and updating later.
- **`crystalline-presentation`** - writing Reflection pages for people: the PACT's `## Presentation` first, plain language, the shape of the content shown (a status chip in one colour scheme, a table, a diagram, a chart or a callout at a risky step), never decoration, and the syntax of each element. Engrams stay the agent's own knowledge, in whatever form serves the model.
- **`crystalline-intelligence`** - a single consolidated skill for Claude Desktop and other harnesses that install one skill at a time: recall, capture, read-only stand-down and team sharing essentials in one file.

`crystalline install claude-code` (or `codex` or `copilot`) copies these same six skills into place automatically - `~/.claude/skills` for Claude Code, `~/.agents/skills` for Codex, `~/.copilot/skills` for the Copilot CLI - and leaves `crystalline-intelligence` alone, since it is Claude Desktop's own consolidated skill. `crystalline install` also fills `~/.kiro/skills` for Kiro and `~/.qwen/skills` for Qwen Code. OpenCode gets its own copy in `~/.config/opencode/skills`, unless another harness already has the skills in `~/.claude/skills` or `~/.agents/skills`, which OpenCode reads too. Gemini CLI, Cursor and Codex share `~/.agents/skills`: it holds one copy of each skill, and the folder is emptied only when no installed harness still writes it. Cursor also reads `~/.claude/skills`, so with Claude Code installed it writes no skills of its own. A harness that gets its skills over MCP gets no files from the install, see [Skills as files or over MCP](#skills-as-files-or-over-mcp). Each is a plain folder with a `SKILL.md`; to do it by hand instead, copy the folder into wherever your harness looks for skills. For Claude Code, that is `.claude/skills/` in a project or `~/.claude/skills/` globally:

```sh
cp -r skills/crystalline-routing skills/crystalline-capture skills/crystalline-schema skills/crystalline-collaboration skills/crystalline-provisioning skills/crystalline-presentation ~/.claude/skills/
```

Installed skills stay current on their own: each install is recorded in a local receipt and when a new crystalline version first runs it refreshes the installed skills at session start - updating changed ones (an edited copy is kept beside the new one as `SKILL.md.bak`) and removing ones the new version no longer ships. OpenCode has no session-start hook, so there it happens when OpenCode starts the MCP server.

### Skills as files or over MCP

Each harness gets its skills one of two ways: as copied files in its skills folder, or over MCP. Crystalline always offers its skills over MCP. When a harness asks for them there (a `skills/list` request from its own MCP session), the next session start removes the copied files for that harness. When that request is less than 2 minutes old at the start, the files go one start later, since that session's MCP connection may not show the skills yet. The copies of domain skills and skill engrams go in the same start as the built-in files. A harness that never asks keeps its files. When a harness on MCP has not asked for 14 days, its files come back. One session after a long break does not count, so a holiday does not move files around. An edited copy is never deleted: it stays as `SKILL.md.bak`. Only the newest `SKILL.md.bak` of a skill is kept: a new one replaces the old one. Cursor reads the Claude Code skills folder, so when Claude Code moves to MCP, Cursor gets its own copies.

Skill engrams follow the same choice. For a harness on files they are copied as files too, from file domains and from virtual domains alike. The copies come from a running Crystalline server. Without one they stay as they are until the next session start with a server.

Some cases remove no files:

- A project install (`crystalline install <harness> --project`) keeps its files. A project's skills folder may be committed and shared.
- A session started with `ANTHROPIC_BASE_URL` set removes no files, since such a session reads no skills over MCP. A harness on files keeps its files. A harness that already gets its skills over MCP stays on MCP and keeps the `skills` tool, but its files do not come back.

To choose by hand, set the override in `config.yaml`. It is `auto` by default; `on` uses MCP and `off` uses files. With `skills.serve: false`, or for an install without the MCP part, the harness keeps its files even with `on`:

```yaml
skills:
  mcp:
    claude-code: off
```

The key is `skills.mcp.<harness>`, with the same harness names `crystalline install` takes. It applies at the next session start. OpenCode has no session-start hook, so it stays on files whatever the key says. For a harness on MCP each session start moves an edited built-in skill file to `SKILL.md.bak` again. To keep an edited built-in skill as a file, set `skills.mcp.<harness>: off`. `crystalline doctor` shows for each harness how it gets its skills, why, when it last asked for the skill list and any override. It also counts the skills served over MCP and warns above 100, since a harness may read only the first 100 skills of one server, and it names every skill name that two sources serve.

Some known costs:

- A harness that goes to MCP and back to files gets the full built-in set again, even a skill you removed.
- An edited copy of a skill engram is kept, even through an explicit `crystalline provision apply`, while the engram itself is unchanged.
- A run of `crystalline prompt system` typed at a terminal neither counts as a session nor moves files.
- A harness on MCP that reads a folder another harness on files still writes sees each skill twice, as a file and over MCP. Codex, Cursor and Gemini CLI all use `~/.agents/skills`, so this happens when one of them is on MCP and another is on files. To avoid it, set `skills.mcp.<harness>: off` for one of them, or give both the same delivery.
- After a downgrade below 0.38.0, run `crystalline install <harness>` to get the files back.

Installing from a release instead of a clone: download `crystalline-agent-skills-v<version>.zip` from the [latest release](https://github.com/jordiboehme/crystalline/releases/latest) and unpack it into `~/.claude/skills/`. Zip installs are not tracked by the receipt, so re-unpack the zip after upgrading crystalline (or run `crystalline install` once to switch to managed skills). For a harness on MCP the next session start removes copied built-in skill files again: a clean copy goes, a changed one stays as `SKILL.md.bak`. That harness reads its skills over MCP, so nothing is lost. The Claude Desktop upload is on [its setup page](setup/claude-desktop.md).

Other harnesses that support a similar skill or instruction-file convention can point at the same folders directly; the content only assumes the MCP tools documented in [Teach and learn](#teach-and-learn), never a specific harness.

### Skills over MCP

Installing the folders is not the only way in: every server also serves the skills to remote clients that never run the CLI at all. Six built-in skills are served at `skill://builtin/<name>/SKILL.md`; the old `skill://<name>/SKILL.md` still answers in 0.38 for all seven. A host that reads the Skills extension gets them with `skills/list`, together with the skills folders and skill engrams of the domains the person may read and that are allowed with `provision`. The decision that counts is the caller's own: the machine owner, an instance admin and the agents they made go by this machine's `config.yaml`, and a member of a shared server goes by the decision kept on their account there. A domain with no decision yet serves no domain skills, the machine owner included, unless its MANIFEST says `provisioning: allow` (see [Ship tools with a domain](#ship-tools-with-a-domain)). The answers of `skills/list` and `skills/get` depend on who asks, so a modern client is told to cache them privately (`cacheScope: private`), even when they hold only the built-ins. Domain skills are at `skill://domain/<domain>/<name>/...`. A skills folder must lie inside its domain to be served to others: when the MANIFEST points `skills` at a folder outside the domain (for example `../tools/skills`), only the machine owner (the CLI and a local stdio session) gets those skills. A chat surface calls the `skills` tool instead - with no arguments it lists all of them, by name it returns one skill's full `SKILL.md`, and `name` and `file` read any file of a skill. And a harness that shows the model MCP prompts can insert the `onboarding` or `connector` prompt directly, the same text described in [Remote clients](setup/remote-clients.md). All four (the skill resources, `skills/list`, the `skills` tool and the prompts) are governed by the one `skills.serve` setting. Its default, `auto`, serves them to every client except a session spawned by a harness this machine has already onboarded: `crystalline install` registers the MCP server as `crystalline mcp --harness <name>`, and a session started that way asks the local install receipt whether that harness has its session hooks wired. If it has, it gets its routing block from its own hook, so its instructions shrink to a short pointer instead of a second copy of the onboarding block. A harness that gets the skills as files is served no skill surface, but only when a live check confirmed that it loads that block and the skills as files (Claude Code, Codex and Copilot today); for Cursor, Kiro, Gemini CLI, Qwen Code and OpenCode the skills stay available over MCP. A harness on MCP keeps the `skills` tool, so a run such as `claude -p` still reaches every skill. The Skills extension (`skills/list`) is declared in both cases, unless `skills.serve` is `false` or the harness's override is `off`; for a verified harness on files it lists no skill. Everything else is served in full, including a registration made before that flag existed, a harness the receipt does not know and every HTTP client - a remote client never ran the CLI here, so nothing on this machine says what it has.

`claude mcp get crystalline` (and the Codex and Copilot equivalents) shows whether a registration carries the flag, which is how to tell which answer a stdio session will get. Set `skills.serve` to `true` to serve everything to everyone regardless, or to `false` to serve the skills to nobody, for an operator who would rather ship them only as zips; either explicit value overrides the resolved answer and makes every client identical, on both transports. The value is read once when the daemon starts, so changing it with `configure` applies from the next start.

After upgrading from a version before this flag existed, an existing registration still reads plain `crystalline mcp` and the skill surface simply stays on, exactly as it was. To pick the flag up:

- **Claude Code:** rerun `crystalline install claude-code`. It reads the existing entry back and re-registers it in place. It only does that for an entry it recognizes as its own, in the scope it would write, carrying no environment block of yours; anything else it leaves untouched and prints the command you can run yourself.
- **Codex and Copilot:** rerun `crystalline install` does *not* repair those, because their `mcp get` output format has not been verified and an install that cannot read what it is repairing must not touch it. Replace the entry yourself: `codex mcp remove crystalline && codex mcp add crystalline -- crystalline mcp --harness codex`, and the same shape for `copilot`.

Either way this is an optimisation, not a fix: leaving it alone costs a duplicated routing block and eight listed entries, nothing more. Setting `skills.serve` explicitly to `true` or `false` sidesteps it entirely.

### Skill engrams

A domain can teach a skill as an engram instead of a folder. A skill engram is an engram with `type: skill`. Its files live under `assets/skills/<name>/` and it is served over MCP next to the folder skills, with the same `skills` tool and `skills/list`.

**Shape.** `name`, `description` and `version` are top-level frontmatter keys. The name uses lowercase letters, digits and single hyphens, 1 to 64 characters, and is unique among the skills of one domain (engram and folder skills together, in any letter case). The description is at most 1024 characters. The version is `MAJOR.MINOR.PATCH`. The optional Agent Skills keys are checked too: `license` is text that is not empty, `compatibility` is text of 1 to 500 characters, `allowed-tools` is one text of tool names separated by spaces (not a list), and `metadata` maps text keys to text values. In 0.38.0 a new skill engram without `name` or `description`, or with a name that breaks these rules, is refused. A write through `write_engram` passes them in `metadata` as plain keys. The served `SKILL.md` carries `name`, `description` and the other Agent Skills keys, and nests the version under `metadata` by itself.

**Where it lives.** The recommended folder is `agent-skills/`; a write without a folder lands at the root. A skill engram is never filed in a folder the MANIFEST's `## Provisioning` section declares: a write, an edit to `type: skill` or a `move_engram` into such a folder is refused, and the refusal names the folder and suggests `agent-skills/`. One that arrived through sync is reported as K008.

**Files and folder ownership.** The skill engram owns the whole folder `assets/skills/<name>/`. Every file in it belongs to the skill, linked or not, and the evolve sweep leaves them alone while the engram exists. Upload a file with `write_engram` `path` plus `content` or `base64`. Markdown is allowed there, but a file named `SKILL.md`, `index.md` or `log.md` is refused. HTML, JS and shell files are shown as plain text and never run. A rename of the skill moves its folder. A delete of the skill engram deletes its files. A folder that another skill engram links into is neither taken over nor deleted, and its skill cannot be renamed while that link stands: the refusal names the linking engram. Such a link keeps the name taken after its own skill engram is deleted. A move into another domain carries the whole folder, unless another skill of the same name still keeps it: then no file of the folder travels, and the receipt says so. A skill engram whose name breaks the name rules (one that came in through sync or a merge, such as `Foo`) owns no folder, so its rename, delete or move touches no file. An edit or an overwrite that changes the type away from `skill` leaves the files where they are, and the receipt says so. In a domain in review mode the move or delete happens in the author's draft only. A rename that lands in an open editor room leaves the files under the old name, and the receipt says how to move them. `edit_engram` `set_frontmatter` accepts `name` and `version` on a skill engram.

**Version.** On create, `version` is `1.0.0`: Crystalline sets it when you leave it out and says so in `skill_notice`. Raise it on every change: patch for a fix, minor for new behaviour, major when the way to use the skill changes. A write that sets or changes `version` to something other than `MAJOR.MINOR.PATCH` is refused. A change that leaves the version as it was still lands, with a `skill_hint` on the receipt. An upload into the skill's folder gets the same hint. A receipt with `skill_findings` names what keeps the skill from being served yet.

**Status.** A skill with status `draft`, `archived`, `superseded` or `retired`, or a `valid_to` before today, is not served. In a domain in review mode a skill is served to its author only until the proposal is merged.

**Links.** Link a skill's files with relative markdown links, written from the domain root, such as `[check.sh](assets/skills/<name>/scripts/check.sh)` (from a subfolder, `../assets/skills/<name>/...`). Never use wikilinks for files, and never a path relative to the engram's own folder such as `scripts/check.sh`: it points nowhere. When the skill is served, the links are rewritten so they point at the served files.

**Limits.** At most 512 files and 16 MiB per skill. Each file is still capped at 10 MiB.

**Adopt a folder skill.** `crystalline skill adopt <domain> <name>` turns a folder skill into a skill engram: the body and frontmatter become an engram in `agent-skills/` (or the folder `--folder` names), titled after the first heading of `SKILL.md`, the other files move to `assets/skills/<name>/` and the links are rewritten. The version comes from `metadata.version`, or starts at 1.0.0. A number or a boolean in `metadata` is carried as text, a key with no value is left out, and a nested `metadata` value stops the adoption. It prints the plan and asks before it changes anything; `--yes` skips the question, and without a terminal it is required. A file that cannot be an attachment (a hidden file, a symbolic link, a type outside the allowlist) stops the adoption before anything moves; a `.DS_Store` or `Thumbs.db` is skipped and listed. If an adoption is cut off, the next run names the parked `.adopting-<name>` folder and how to put it back. A domain that reviews changes cannot adopt.

An agent learns to write skill engrams from the `crystalline-capture` skill.

The verify rules for skills are:

| Rule | Severity | What it checks |
|------|----------|----------------|
| K001 | error | A skill engram has `name`, `description` and `version`. |
| K002 | warning | A skill name follows the rules above, the description has at most 1024 characters, and `license`, `compatibility`, `allowed-tools` and `metadata` have the shape above. |
| K003 | warning | A skill version is `MAJOR.MINOR.PATCH`. |
| K004 | warning | Every folder under `assets/skills/` belongs to a skill engram of that name. |
| K005 | error | A skill holds at most 512 files and 16 MiB. |
| K006 | error | No two skills in a domain share a name, in any letter case. |
| K007 | warning | The domains checked together serve at most 100 skills, built-ins included. It is reported on the first domain checked, so that domain's settings decide its severity. |
| K008 | error | No skill engram lives inside a folder the Provisioning section declares. |
| K009 | info | A skill engram that is not served because of its status or `valid_to`. |
| K010 | warning | No skill name is served by two of the domains checked together. An agent sees such a skill twice, and as files each copy gets its domain's name in front. |

K001 is an error, so `crystalline verify` fails CI on an incomplete skill engram. A domain from before 0.38.0 that used `type: skill` for something else now fails too. Fix it in one of two ways: change the engram's type, or add the missing `name`, `description` and `version`. An edit of such an engram still lands and only notes what is missing; only a new skill engram is refused without `name` or `description`.

## Ship tools with a domain

Teaching an agent what a domain knows is half the story. The other half is the working tools that knowledge depends on to act on it: skills, slash commands, subagent definitions and MCP server configs. A domain's `MANIFEST.md` can declare a `## Provisioning` section naming the folders it ships, one bullet per kind:

```
## Provisioning

- skills: skills
- commands: commands
- agents: agents
- mcps: mcps
```

Each bullet is `type: path`, one of `skills`, `commands`, `agents` or `mcps` (a folder of JSON configs for `mcps`). `path` is relative to the MANIFEST itself and may climb out of the domain root with `../` to point at a folder that lives beside it. The starter MANIFEST `crystalline domain init` scaffolds does not include this section - add it by hand once a domain actually ships something. Every artifact is authored once and translated into whichever harnesses' formats allow it, a markdown agent becoming Codex's TOML dialect and back again.

To set this up or change it, an agent follows the `crystalline-provisioning` skill: it proposes the tools folder and each command first and acts only on a yes.

By default nothing ships until a person decides to: an undecided domain surfaces at session start so the agent can raise it with the person at the keyboard, then applies the answer with the `provision` MCP tool or from the terminal:

```sh
crystalline provision allow engineering   # opt in, then reconcile
crystalline provision deny engineering    # opt out, removing anything already shipped
crystalline provision status              # every domain's decision, every harness's installed state
```

`allow` installs everything except the optional artifacts you did not take. `deny` installs nothing.

Where the decision lives depends on who decides. This machine and the instance admin keep it in `config.yaml`, or in the database when the settings live there (see [Postgres](deployment.md#run-on-postgresql)). A member of a shared server keeps it on their account there, decided with `provision` in that server's own MCP session, and it decides which of the domain's skills that server serves them; nothing is installed on the server's machine.

A team can save its people this question. One line in the MANIFEST frontmatter allows what the domain ships for everybody who made no decision:

```yaml
provisioning: allow
```

`ask` is the default, including for a MANIFEST that says nothing: the domain waits for each person's decision. `allow` means exactly what `crystalline provision allow` means: skills, commands, agents and MCP servers, all but the optional artifacts. There is no value that takes the choice away. A decision of your own always wins: `skip` leaves one artifact out and keeps the rest, `deny` takes nothing, and both stay when the MANIFEST changes. The default is never saved as your decision. When the team turns the key back to `ask`, the next session start removes the files again for everybody who never decided, and the next `crystalline provision` removes the MCP servers.

The first time a domain installs something this way, the session start says so once. It names what arrives, lists every MCP server and shows how to opt out. MCP servers are never registered by a session start: that happens when you run `crystalline provision`, as for a domain you allowed yourself. `provision status` shows such a domain as "allowed by the domain" (`default` in the JSON output).

On a shared server the key counts for every member who made no decision, and it decides which of the domain's skills the server serves them. In a domain that reviews changes the merged MANIFEST counts, never a draft. A virtual domain has no such default. A value that is neither word is read as `ask`, and `crystalline verify` reports it as `M014`. A domain manager changes the key on the domain page in Fluid, and an agent changes it with `configure` and the domain when a person asks for it. A scheduled run cannot change it. Before you set it, read what it means for the people who trust your domain: [what a domain can install](security.md#what-a-domain-can-install).

`provision status` lists the allowed domains first (the ones allowed by the domain among them), then the undecided ones, then the denied ones, each group by name, and `crystalline doctor` uses the same order. Domains that declare no provisioning and virtual domains fold into one summary line each; add `--all` to list every one of them. The JSON output (and the MCP `provision` tool's `status`) always lists every domain in that order.

A session start reconciles the files too. When the settings live in a Postgres database, it asks the running Crystalline for them and waits at most one second. Without an answer it installs and removes nothing, and the next session start tries again. The same holds when a running Crystalline does not say where its settings are, for example while an older version still runs or while the service is still starting. One case remains: when only the Crystalline service has the variables that name the database, and no service runs at all, a session start cannot know of the database. It then goes by `config.yaml` alone and removes the files of domains that are only in the database. They come back at the next session start with a running service. To avoid this, name the database in `config.yaml` or set the variables for your sessions too.

Bare `crystalline provision` reconciles every opted-in domain into every harness this machine has onboarded. It is idempotent and safe to rerun: installing what is missing, updating what changed and retiring what a domain no longer ships. A provisioned file you edited by hand is still brought current on the next reconcile, with your edited version kept beside it as a `.bak` copy rather than lost. A foreign file Crystalline never wrote is adopted when it already matches byte for byte and otherwise left untouched, never overwritten.

### Two domains with a skill of the same name

Two domains can ship a skill with the same name. Over MCP both are served under their own address, as always. Copied as files they would land in one folder, so each copy gets the name of its domain in front. When `eng` and `ops` both ship `release-checks`, your harness gets `eng-release-checks` and `ops-release-checks`, each with all its files. The `name` in the copied `SKILL.md` is the new one. The skill in the domain is not changed, and its key stays `skills/release-checks` in `take`, `skip` and `status`.

- This happens only while two domains really bring you the name. A skill you denied, skipped or did not decide on does not count. Upper and lower case do not make a difference.
- The front part is the `domain_name` from the MANIFEST, or the name on this machine when there is none or when another domain here has it. It is written in lowercase letters, digits and hyphens: `Team.Design` gives `team-design-`.
- When only one of the skills is left, it gets its plain name back at the next `crystalline provision` or session start. An edited copy is kept as `.bak`.
- A skill is left out, with a notice, when its new name cannot be used: it is longer than 64 characters, another skill has it or a built-in skill has it. Rename the skill, or skip it.

For commands, agents and MCP servers the first domain in your configuration wins, and a notice names both.

### Pick single artifacts

A person can also decide per artifact. `skip` leaves artifacts out and `take` installs only the artifacts it names:

```sh
crystalline provision skip engineering skills/storm-warnings agents/night-owl
crystalline provision take engineering skills/tide-tables
```

On a domain with no decision yet, `skip` installs everything else, and `take` installs only the named artifacts. Where the MANIFEST says `provisioning: allow` you start from everything it allows, so `take` adds an optional artifact and keeps the rest. A skipped artifact that is installed is removed, an adopted original included. Skipping an optional artifact you did not take changes nothing. The decision is saved in `config.yaml` in one of four forms:

```yaml
provision: true                      # everything except optional artifacts not taken
provision: false                     # nothing
provision:
  except: [skills/storm-warnings]    # everything except these
  also: [skills/tide-tables]         # plus these optional ones
provision:
  only: [skills/tide-tables]         # only these
```

Keys name the source artifact and compare exactly, so the case must match:

| Kind | Key |
| --- | --- |
| Skill | `skills/<dir>`, the skill's folder name |
| Command | `commands/<path>`, the path without `.md`, a namespace slash kept (`commands/ops/restart`) |
| Agent | `agents/<stem>`, the file name without its extension |
| MCP server | `mcps/<name>` |

`crystalline provision status` lists every artifact with its key. `allow` and `deny` replace a pick. `allow` keeps the optional artifacts you took: it clears `except` and keeps `also`. A name in a decision that the domain no longer ships is stale. It does no harm, and `status` and `crystalline doctor` name it with the command that drops it. A kind whose folder is missing on this machine makes no name stale.

### Mark an artifact optional

An author marks a tool that most people do not need as optional. An optional artifact is not installed by `allow`: each person takes it on purpose with `take`. The mark is `metadata: { provision: optional }`. Only the exact string `optional` counts. A skill, a command and a markdown agent carry it in their frontmatter:

```markdown
---
name: storm-warnings
description: Weather alerts for the harbor.
metadata:
  provision: optional
---
```

An MCP config carries it as a member of its JSON:

```json
{ "name": "tide-tables", "metadata": { "provision": "optional" }, "server": { "command": "tide-mcp" } }
```

A `.toml` agent cannot carry the mark, because Codex refuses an agent TOML with a `[metadata]` table. Write the agent in markdown to mark it optional. A `.toml` agent with the same stem as a marked `.md` agent shares that mark.

If the file that carries the mark cannot be read, the artifact counts as optional until it is fixed, and a notice names the file. This covers a frontmatter that is not valid YAML or has no closing `---` line, a frontmatter after a byte order mark or after blank lines, and a file that is not UTF-8 text.

If an author marks an artifact that already shipped, the next reconcile removes it for everyone who did not take it. Crystalline raises one notice with the `take` command that keeps it.

### Older versions

Versions before 0.38.2 mix the files of two skills with the same name in one folder. After an upgrade the next session start repairs such a folder.

Older Crystalline versions cannot read a pick, that is any decision that is not a plain `true` or `false`. This matters after a downgrade, while an old daemon still runs, with the Desktop-only macOS bundle that carries its own binary, and when an older instance reads a shared config in document mode during a rolling upgrade. Crystalline adds a notice when it writes a pick. `deny`, or `allow` when no optional artifact is taken, writes a plain value they read.

Versions before 0.38.1 do not know `provisioning: allow` in a MANIFEST. They ignore the line and ask each person, as before. Nothing in `config.yaml` or on an account changes its shape for it. After a downgrade, such a domain waits for a decision again: the next `crystalline provision` removes the files and MCP servers it brought, for a person who never decided. `crystalline provision allow <domain>` keeps them.
