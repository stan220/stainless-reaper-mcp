# AI client configuration

Back to [README](../README.md) · Installer flags and backups: [installation.md](installation.md)

Use the installer flags below, or edit the files / run the CLI commands manually.

## Tool surface, profiles and read-only (`args` in client config)

By default the server runs in **compact** surface (`"args": []`): clients see 21 core anchor tools plus `reaper_tool_search`, `reaper_tool_describe` and `reaper_tool_call` (~28 KB of tool JSON instead of ~231 KB), and can reach all 239 domain tools through discovery. You can also pass server flags in each client's `"args"` array:

- Clients **without** native tool deferral (or small context budgets): keep compact (default), or narrow with `"args": ["--profile", "core", "midi"]`.
- Clients **with** native tool deferral/search (Kimi Code `select_tools`, Claude Code / Codex tool search): `"args": ["--surface", "typed"]` or `"args": ["--surface", "typed", "--profile", "core"]` lets the client load exact typed schemas on demand without discovery meta-turns.
- Strictly read-only agents: `"args": ["--read-only"]` — enforced on the server for both direct and meta calls.
- Generate client configs with flags already embedded via installer:
  `stainless-reaper-mcp install --client claude-code --client kimi --profile core --surface typed`
  (writes `"args": ["--profile", "core", "--surface", "typed"]`).

## Claude Code

- Auto-config file: `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/claude.json` if `CLAUDE_CONFIG_DIR` is set), or use installer `--client claude-code`.
- CLI command:
  ```bash
  claude mcp add --transport stdio stainless-reaper-mcp -- "C:/full/path/to/stainless-reaper-mcp.exe"
  ```
- JSON snippet (user `~/.claude.json` or project `.mcp.json`):
  ```json
  {
    "mcpServers": {
      "stainless-reaper-mcp": {
        "type": "stdio",
        "command": "C:/full/path/to/stainless-reaper-mcp.exe",
        "args": []
      }
    }
  }
  ```
- Check with `claude mcp list` or `/mcp` in Claude Code.

## Kimi Code (CLI / TUI)

- Auto-config file: `~/.kimi-code/mcp.json` (or `$KIMI_CODE_HOME/mcp.json` if `KIMI_CODE_HOME` is set); project-level `.kimi-code/mcp.json`. Use `--client kimi` or edit manually.
- JSON snippet:
  ```json
  {
    "mcpServers": {
      "stainless-reaper-mcp": {
        "command": "C:/full/path/to/stainless-reaper-mcp.exe",
        "args": []
      }
    }
  }
  ```
- In Kimi TUI run `/mcp` to check status or `/mcp-config` to edit interactively. Kimi loads MCP tools on demand by default — use `select_tools` to load tool schemas you need. Reference: https://www.kimi.com/code/docs/en/kimi-code-cli/customization/mcp.html

## ChatGPT desktop app / Codex CLI / IDE extension

- Shared config file: `~/.codex/config.toml` (or `$CODEX_HOME/config.toml` if `CODEX_HOME` is set) — all three OpenAI local clients share it. Use `--client codex` or CLI.
- CLI command:
  ```bash
  codex mcp add stainless-reaper-mcp -- "C:/full/path/to/stainless-reaper-mcp.exe"
  # Optional explicit adapter env:
  codex mcp add stainless-reaper-mcp --env STAINLESS_REAPER_MCP_BRIDGE_ADAPTER=eel2 -- "C:/full/path/to/stainless-reaper-mcp.exe"
  ```
- TOML snippet in `config.toml`:
  ```toml
  [mcp_servers.stainless-reaper-mcp]
  command = "C:/full/path/to/stainless-reaper-mcp.exe"
  args = []
  ```
- Verify with `codex mcp list` or `/mcp` inside Codex TUI. Codex reads server `instructions` during initialization (provided by this server). Reference: https://developers.openai.com/codex/mcp

## Claude Desktop

- Auto-config file (`claude_desktop_config.json`): Windows `%APPDATA%\Claude\claude_desktop_config.json` (`C:/Users/<you>/AppData/Roaming/Claude/claude_desktop_config.json`), macOS `~/Library/Application Support/Claude/claude_desktop_config.json` (Linux `$XDG_CONFIG_HOME/Claude/claude_desktop_config.json` or `~/.config/Claude/claude_desktop_config.json`). Use `--client claude-desktop` or merge the `mcpServers` JSON block below. Restart Claude Desktop after editing.

## Generic MCP stdio client

Minimal generic stdio entry:

```json
{
  "mcpServers": {
    "stainless-reaper-mcp": {
      "command": "C:/path/to/stainless-reaper-mcp.exe",
      "args": []
    }
  }
}
```

Make sure the Lua and EEL2 bridge scripts are running in REAPER before issuing project commands (automatic setup handles this by default — see [installation.md](installation.md#zero-touch-automatic-reaper-and-bridge-setup)).

## ChatGPT web limitation

**ChatGPT on the web** only connects to remote Streamable HTTP plugins/connectors. This server is intentionally **local stdio-only** (no network listeners). Use **ChatGPT desktop app**, **Codex CLI / IDE**, Claude Code or Kimi Code on the same machine as REAPER.
