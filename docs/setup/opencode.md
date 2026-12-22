# OpenCode

The same integration as Claude Code, one command. **Supports OpenCode V2.**

```sh
crystalline install open-code
```

`crystalline install` never edits instruction files such as CLAUDE.md, AGENTS.md or OPENCODE.md. It writes only the files below, and only for you (user scope, `--project` is refused). With `--skip-hooks` the routing block still reaches the agent, through the MCP server instructions.

Before an existing file is changed, the installer keeps a copy of it under `<state dir>/backups/opencode/`, once per file path. Only you can read these copies. OpenCode uses the bare `crystalline` command, which it finds on your PATH.

## Configuration

- `~/.config/opencode/opencode.jsonc`: the `crystalline` entry under `mcp.servers`, with `type: "local"` and the command as an array: `["crystalline", "mcp", "--harness", "opencode"]`. OpenCode V2 does not have a hooks system; the routing block reaches the agent through the MCP server instructions returned during initialization.
- The skills: in `~/.config/opencode/skills`.

**Note**: This integration is designed for OpenCode V2. If you are using an older version of OpenCode, the configuration paths and format may differ.

## Uninstall

`crystalline uninstall open-code` takes out the entries and the skills they wrote and leaves the rest of the settings file as it was. A shared skills folder is emptied only when no installed harness still writes it. The one exception to a byte-for-byte give-back: an empty `mcp.servers` object you had before the install goes away too.

## Known limits

- OpenCode V2 does not support the Stop hook for automatic knowledge capture prompting (unlike Claude Code). Users can manually capture knowledge using the crystalline-capture skill or by asking the agent to suggest items.
- The Windows paths are not verified.

Run `crystalline uninstall open-code` before you downgrade Crystalline below 0.22.1.