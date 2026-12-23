# vex MCP — editor and agent integrations

Install [both binaries](../README.md#mcp-server). The client launches `vex-mcp` over stdio on demand; the server runs `vex` for each call. There is no daemon or listening port to start.

## Quick start

Choose one command for a **user-wide** server that follows the current project:

| Client | Register | Verify | Remove |
| --- | --- | --- | --- |
| [Codex](https://developers.openai.com/codex/mcp/) | `codex mcp add vex -- vex-mcp` | `codex mcp get vex` | `codex mcp remove vex` |
| [Gemini CLI](https://geminicli.com/docs/tools/mcp-server/) | `gemini mcp add --scope user vex vex-mcp` | `gemini mcp list` | `gemini mcp remove --scope user vex` |
| [Claude Code](claude-code/README.md) | `claude mcp add --scope user --transport stdio vex -- vex-mcp` | `claude mcp get vex` | `claude mcp remove --scope user vex` |

Restart the client. Ask it to call `capabilities` (no index needed), then `status` with the absolute `project_root`. Try `search(query="retry", project_root="/path/to/repo")` in an indexed project. See [agent instructions](../README.md#agent-instructions) to share search guidance across clients.

### Choosing the repository

- For global use leave `VEX_ROOT` unset. The server uses its working directory unless the tool call supplies `project_root`. Pass the absolute path when the client launches outside your checkout. The `index` and `update` tools always require it.
- To default to one checkout, set `VEX_ROOT` in the server's environment. This is what the built-in installer does, even for user-level configs. An explicit `project_root` still wins.
- For manual setup, merge only the `vex` entry from the table below. If the client doesn't inherit your shell's `PATH`, use absolute paths for `command` (the server) and `env.VEX_BIN` (the CLI). On Windows, forward slashes work in both TOML and JSON, e.g. `C:/Users/me/.cargo/bin/vex.exe`.

### Built-in installer (fixed default root)

The installer skips an existing server name, even if its settings differ.
`--force` **replaces** that entry, including custom options. Use
`--dry-run --force` to preview just the replacement without printing
existing settings or writing anything.

```bash
vex mcp install --agent codex-cli
vex mcp install --agent gemini-cli --dry-run
vex mcp install --agent gemini-cli
vex mcp list --agent gemini-cli
vex mcp uninstall --agent codex-cli
```

Codex uses `$CODEX_HOME/config.toml` when set. Gemini CLI uses
`$GEMINI_CLI_HOME/.gemini/settings.json` when set. Both are included
in `--agent all`. These file-based handlers reserialize on write, so TOML
formatting and comments can change. For Gemini settings with JSON comments,
use the native command above; vex refuses invalid JSON rather than rewriting it.
For Claude Code, the installer needs `claude` on `PATH`; otherwise it only prints the command.

## Clients

| Agent              | Snippet                                                            | Target file on disk                                                  |
| ------------------ | ------------------------------------------------------------------ | -------------------------------------------------------------------- |
| Claude Code        | [`claude-code/`](claude-code/README.md) (`mcp.json` for project scope) | registered via `claude mcp add --scope user` *or* `<project>/.mcp.json` |
| Cursor             | [`cursor/mcp.json`](cursor/mcp.json)                               | `~/.cursor/mcp.json` *or* `<project>/.cursor/mcp.json`               |
| Codex CLI (OpenAI) | [`codex-cli/config.toml`](codex-cli/config.toml)                   | `~/.codex/config.toml` *or* `<project>/.codex/config.toml`           |
| Gemini CLI (Google) | [`gemini-cli/settings.json`](gemini-cli/settings.json) | `~/.gemini/settings.json` or `<project>/.gemini/settings.json` |
| Windsurf (Codeium) | [`windsurf/mcp_config.json`](windsurf/mcp_config.json)             | `~/.codeium/windsurf/mcp_config.json`                                |
| Cline (VS Code)    | [`cline/mcp.json`](cline/mcp.json)                                 | Cline panel → MCP Servers → Configure tab (or `~/.cline/mcp.json` for the CLI variant) |
| Continue.dev       | [`continue/vex.yaml`](continue/vex.yaml)                           | `<project>/.continue/mcpServers/vex.yaml`                            |
| Zed                | [`zed/settings.json`](zed/settings.json)                           | `~/.config/zed/settings.json` (merge into your existing settings)    |

## Per-agent caveats

- **Cursor** — project-scoped config (`<project>/.cursor/mcp.json`) wins over global (`~/.cursor/mcp.json`) when both are present. Restart Cursor after editing.
- **Codex** — set `tool_timeout_sec` in the server table if the first semantic index exceeds the tool deadline. `startup_timeout_sec` is for connecting to the server, not indexing.
- **Gemini CLI** — `gemini mcp add` defaults to project scope. Use `--scope user` for all projects and `/mcp` inside a session to check discovery. In an untrusted folder even user-level servers can appear as **Disabled**. Review the folder's trust status before troubleshooting the binary.
- **Cline** — `disabled` and `autoApprove` are Cline-specific. `autoApprove: ["search", "show"]` whitelists read-only tools to skip per-call confirmation; the default is prompt-every-time.
- **Continue.dev** — MCP servers are only active in **Agent** mode (not Chat / Edit / Autocomplete).
- **Zed** — MCP tools surface as **context servers** in the Agent Panel. Verify with the status indicator (green dot = active).

## See also

- [`README.md` → Integration](../README.md#integration) — CLI setup and full MCP tool catalog.
- [`docs/COOKBOOK.md`](../docs/COOKBOOK.md) — recipes for chaining vex's MCP tools end-to-end (refactor, PR-impact, code archaeology, dead-code cleanup, multi-repo orchestration).
- [`docs/MCP-SCHEMA.md`](../docs/MCP-SCHEMA.md) — canonical MCP parameter vocabulary (v1.7+).
- [`CONTRIBUTING.md` → Adding an MCP tool](../CONTRIBUTING.md#adding-an-mcp-tool) — for contributors extending the server.
