# AI client configuration

Back to [README](../README.md) · Installer flags and backups: [installation.md](installation.md)

Use the installer flags below, or edit the files / run the CLI commands manually.

## Tool surface, profiles and read-only (`args` in client config)

By default the server runs in **compact** surface (`"args": []`): clients see 21 core anchor tools plus `reaper_tool_search`, `reaper_tool_describe` and `reaper_tool_call` (**~42.8 KiB / 43,861 bytes** serialized `tools/list` JSON instead of **~602.3 KiB / 616,719 bytes** in `typed` listing all 269 domain tools). With `--profile mix` or `--profile mixing` in compact mode, `script_run` and `fx_batch_set_params` are also listed directly as anchors.

**Why `compact` should stay the default:** clients that load the full `tools/list` into model context may refuse or silently drop a ~240 KB (`~60k`-token) `typed` payload — heavy-tool-budget clients, including Kimi Work native MCP loading, can hit tool-schema budget limits and end up with no working REAPER tools at all. `compact` keeps `tools/list` tiny yet still reaches **all 269 domain tools** via `reaper_tool_search` / `reaper_tool_describe` (batch up to 20 `names` in one call) / `reaper_tool_call` (including `calls` batch transactions with shared undo and `atomic` rollback; read-only/dry-run `calls` skip bridge undo transaction; `include_results: false`, `pick` and `output_results_json_path` trim both batch and single-call output — #55). Use `reaper_tool_describe(names=[...], compact=true)` for ~80-char property schemas and `bridge_get_status(brief=true)` (~424 B) for lightweight health polling (#56; `bridge_get_status` shape note: compact `reaper_tool_search` results carry descriptions shortened to <=180 chars or `plan_execute` (`$ref` chaining + real `batch.execute` grouping). Trim large getter responses further with `fields`/`exclude_fields` or `compact: true` inside `arguments`. Legacy 1.4.0 tool names (like `track_set_volume` or `transport_set_position`) also keep working through built-in legacy aliases with automatic argument translation (returned responses carry `deprecation_warning`), so older saved prompts do not hard-fail. You can also pass server flags in each client's `"args"` array:

- Clients **without** native tool deferral (or small context budgets): keep compact (default), or narrow with `"args": ["--profile", "core", "midi"]`.
- Clients **with** native tool deferral/search (Kimi Code `select_tools`, Claude Code / Codex tool search): `"args": ["--surface", "typed"]` or `"args": ["--surface", "typed", "--profile", "core"]` lets the client load exact typed schemas on demand without discovery meta-turns.
- Strictly read-only agents: `"args": ["--read-only"]` — enforced on the server for both direct and meta calls.
- Multi-server hosts / short-lived helper scripts (many stdio server processes per machine): add `"--no-startup-auto-setup"` to `"args"` (or set env `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1`) so each new server process does NOT run startup REAPER bootstrap logic. Explicit `reaper_setup` calls still work and are render-safe.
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
- In Kimi TUI run `/mcp` to check status or `/mcp-config` to edit interactively. Kimi Code CLI loads MCP tools on demand by default (`select_tools` can load typed schemas when running `--surface typed`), whereas clients such as Kimi Work with native MCP loading benefit most from keeping the default `compact` surface so large typed schemas are never bulk-loaded. After upgrading the server binary while REAPER is already open, call `bridge_get_status` — if `stale_lua_bridge` or `stale_eel2_bridge` is `true`, call `reaper_setup` with `reload_stale_bridges: true` to reload bridge scripts in place without restarting REAPER. Reference: https://www.kimi.com/code/docs/en/kimi-code-cli/customization/mcp.html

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

## Kimi native plugin manifest (`kimi.plugin.json`)

The rules below apply specifically to an MCP server packaged **inside a Kimi plugin** (`kimi.plugin.json`), not to standalone `mcpServers` client config files:

- **Relative or bare command only.** Kimi's plugin loader drops `mcpServers` entries whose `command` contains `/` or is an absolute path. Bundle the binary inside the plugin and use a relative path starting with `./` (or a bare PATH command):
  ```json
  {
    "mcpServers": {
      "srm": {
        "transport": "stdio",
        "command": "./bin/stainless-reaper-mcp.exe",
        "args": []
      }
    }
  }
  ```
  Keep the matching key in `interface.mcpOverrides` in sync with the `mcpServers` key.
- **Keep the `mcpServers` key short so native tool names stay readable.** Kimi builds tool names as `mcp__plugin-<plugin_name>_<mcpServers key>__<tool_name>` and hashes names longer than ~64 characters. With `plugin.name = "stainless-reaper-mcp"` (20 chars), a key of `"stainless-reaper-mcp"` leaves only ~9 characters before hashing (23 of 24 compact tools become hashes, including `reaper_tool_search`). Using the key `"srm"` gives a 38-character prefix so every compact tool (even `midi_insert_events_batch` at 62 chars) stays readable.
- **Bump `version` when updating the package.** Kimi's daemon skips re-copying source files into its managed plugin directory when the version string is unchanged (`versionUnchanged: true`). Bump `version` (e.g. to the release version) and update `SKILL.md` references to the entry key.

## ChatGPT web limitation

**ChatGPT on the web** only connects to remote Streamable HTTP plugins/connectors. This server is intentionally **local stdio-only** (no network listeners). Use **ChatGPT desktop app**, **Codex CLI / IDE**, Claude Code or Kimi Code on the same machine as REAPER.
