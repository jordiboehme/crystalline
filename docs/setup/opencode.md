# OpenCode

The same knowledge as in Claude Code, one command. It needs OpenCode 2 or later.

```sh
crystalline install opencode
```

`crystalline install` never edits instruction files such as CLAUDE.md, AGENTS.md, GEMINI.md or QWEN.md. It writes only these files, and only for you (user scope, `--project` is refused):

- `~/.config/opencode/opencode.json`: the `crystalline` entry under `mcp.servers`, started with `--harness opencode`. When you only have an `opencode.jsonc`, the entry goes there. Your comments and line endings stay as they are.
- `~/.config/opencode/skills`: the shipped skills. OpenCode also reads `~/.claude/skills` and `~/.agents/skills`. So when Claude Code, Codex, Cursor or Gemini CLI already has the skills there, OpenCode uses that folder and gets no copy of its own.

OpenCode uses the same folder on every platform. When `XDG_CONFIG_HOME` is set, the files are in `$XDG_CONFIG_HOME/opencode` instead.

Before an existing file is changed, the installer keeps a copy of it under `<state dir>/backups/opencode/`, once per file path. Only you can read these copies. The entry uses the bare `crystalline` command, which OpenCode finds on your PATH.

An entry with settings of your own, for example `disabled`, `environment` or `codemode`, is yours: the install leaves it alone, and `crystalline uninstall opencode` keeps it unless you pass `--force`.

## How it works

OpenCode has no session-start hook, so the install says `SessionStart hook: not needed`:

- The routing block comes with the instructions of the MCP server. OpenCode puts them into its system prompt.
- After an update of Crystalline the skills are brought up to date when OpenCode starts the MCP server (`crystalline mcp --harness opencode`). For the other harnesses the session-start hook does this. The session that starts the MCP server may still show the old skills. The next one has the new ones.
- OpenCode normally runs a server in the background, which keeps the MCP server running over many sessions. So the refresh can take a while. Run `crystalline install opencode` after an update to get the new skills in your next session. When OpenCode uses the skills of another harness, run the install of that harness instead, for example `crystalline install claude-code`.

OpenCode has Code Mode on by default. The agent then finds the tools of Crystalline with a search and calls them from code, for example `tools.crystalline.search_engrams(...)`.

## Uninstall

`crystalline uninstall opencode` takes the entry out of both files and removes the skills it wrote. Everything else in those files stays as it was. An `opencode.json` that the install created stays as an empty `{}`.

## Known limits

- There is no reminder at the end of a session to save what was learned, because OpenCode has no stable hook for it. Ask the agent to save it.
- Only for you as a user, not for a single project.
- Only OpenCode 2 or later. The install asks `opencode --version` and stops with a sentence when it finds version 1. Preview builds (`0.0.0-...`) are accepted.
- On Windows an `opencode` that is only a `.cmd` file is not found, so the check for version 1 is skipped there.
- OpenCode gets skills from Crystalline, but no commands, agents or MCP servers of a domain. The skills of a domain arrive when you run `crystalline provision`, or when another harness on this machine starts a session.
- The skills also stay available over MCP. The setting `skills.mcp.opencode: on` doesn't remove the copied files, because only a session-start hook does that.
