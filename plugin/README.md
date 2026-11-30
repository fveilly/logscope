# LogScope Claude Code plugin (M3.5)

Minimal plugin for the M3.5 vertical slice: the LogScope MCP server (three tools) and the
`investigate` Skill. No hooks.

| Path | Role |
|---|---|
| `.claude-plugin/plugin.json` | Manifest |
| `.mcp.json` | Starts `logscope mcp` on stdio |
| `skills/investigate/SKILL.md` | Investigation policy (`/logscope:investigate`) |

## Local installation

1. Put the `logscope` binary on `PATH`, from the repository root:

   ```bash
   cargo install --path crates/logscope-cli --locked
   ```

2. Start Claude Code with the plugin for one session:

   ```bash
   claude --plugin-dir ./plugin
   ```

The tools then appear to the model as `mcp__plugin_logscope_logscope__open_investigation`,
`mcp__plugin_logscope_logscope__search_events` and `mcp__plugin_logscope_logscope__read_evidence`.
Claude Code asks for permission on first use, as for any MCP tool; to allow them for a project,
add these names to `permissions.allow` in `.claude/settings.local.json`.

## What the server can read

Files under the project directory that Claude Code gives the server (`CLAUDE_PROJECT_DIR`,
otherwise its working directory), plus the directories listed in `LOGSCOPE_ALLOWED_ROOTS`
(OS path-list syntax) until the configuration file arrives in M6. Any other path is refused
with `PERMISSION_DENIED`, without saying whether it exists.

State (registry, index cache) lives under `LOGSCOPE_HOME`, by default
`$XDG_STATE_HOME/logscope` (`~/.local/state/logscope`) on Linux and `%LOCALAPPDATA%\LogScope`
on Windows.

## When the server is unavailable

If `logscope` is not on `PATH`, Claude Code reports the MCP server as failed and the Skill's
tools are missing; Claude then falls back to its normal tools. Run `claude mcp list` or `/mcp`
to check the server state.
