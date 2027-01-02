# Stainless REAPER MCP

[![Build](https://github.com/stan220/stainless-reaper-mcp/actions/workflows/build.yml/badge.svg)](https://github.com/stan220/stainless-reaper-mcp/actions/workflows/build.yml)
[![stainless-reaper-mcp MCP server – quality and maintenance score on Glama](https://glama.ai/mcp/servers/stan220/stainless-reaper-mcp/badges/score.svg)](https://glama.ai/mcp/servers/stan220/stainless-reaper-mcp)

**Your AI music producer for REAPER via MCP** — talk to your AI and it composes, mixes, masters, and measures your music. Write a groove, build a drum bus with sidechain, tune your master to -14 LUFS, or clean up silence in vocal takes — just ask in plain language with **Claude Code**, **Claude Desktop**, **ChatGPT** (desktop app / Codex), **Kimi Code**, Cursor or any other MCP client.

**270 domain tools + 3 discovery meta-tools, built for safe and affordable AI sessions.** A single Rust binary (zero Python runtime) with Lua/EEL2 bridges, native DSP measurement and analysis, `dry_run` previews, atomic multi-tool transactions and named undo blocks. By default the AI sees a compact searchable tool surface instead of hundreds of schemas (~93% less tool-definition context; pass `--surface typed` for full typed listings or `--read-only` for read-only sessions), leaving more context for your music. Everything stays 100% local on your machine — no open network ports.

**Requirements:**
- **REAPER** — **7.86+ recommended** (earlier versions work too; on older than 7.86 the installer can use the Lua adapter — see [Installation details](docs/installation.md)).
- **An AI client that supports local MCP servers** — installed on the same computer as REAPER.

## Works with

Stainless REAPER MCP works with any AI agent or client that supports local [MCP](https://modelcontextprotocol.io) stdio servers:

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) — Anthropic's CLI agent
- [Claude Desktop](https://claude.ai/download) — Anthropic's desktop app
- [Kimi Code](https://www.kimi.com/code) — CLI / TUI agent (and Kimi Work with the default compact tool surface)
- [ChatGPT desktop app](https://chatgpt.com/download) — OpenAI's desktop app (local MCP via Codex config)
- [Codex CLI / IDE extension](https://developers.openai.com/codex/mcp) — OpenAI's coding agent
- [Cursor](https://www.cursor.com/) — AI code editor with MCP support
- Any other MCP-compatible stdio client — see [AI client configuration](docs/clients.md) for config snippets and per-client notes

> **ChatGPT on the web** cannot connect: it only supports remote HTTP connectors, while this server runs locally over stdio.

## Quick start (no compiling, no Python)

### 1. Download the binary

Open the [Releases page](https://github.com/stan220/stainless-reaper-mcp/releases) and download the file for your OS (choose a stable release that includes `SHA256SUMS.txt`, or a `*-dev` pre-release with full assets):

| OS | File to download | Where to extract it |
|---|---|---|
| Windows x86_64 | `stainless-reaper-mcp-windows-x86_64.zip` | `%LOCALAPPDATA%\Programs\stainless-reaper-mcp\` |
| macOS | `stainless-reaper-mcp-macos.tar.gz` | `~/.local/share/stainless-reaper-mcp/` |
| Linux x86_64 | `stainless-reaper-mcp-linux-x86_64.tar.gz` | `~/.local/share/stainless-reaper-mcp/` |

Extract it to a **permanent folder** (not Downloads or a temp folder that gets cleaned). You only need the server binary — the REAPER bridge scripts are embedded inside it.

Checksum verification and macOS Gatekeeper (`chmod +x` / `xattr`) steps are in [Installation details](docs/installation.md#download-and-verify-the-binary).

### 2. Run the built-in installer

The installer copies the REAPER bridges, sets them to start automatically with REAPER (`--autostart`), and writes MCP config for your AI client (`--client`). Existing configs and scripts are backed up.

**Windows (PowerShell):**
```powershell
& "$env:LOCALAPPDATA\Programs\stainless-reaper-mcp\stainless-reaper-mcp.exe" install --autostart --client all
```

**macOS / Linux:**
```bash
~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp install --autostart --client all
```

`--client all` configures Claude Code, Kimi Code, Codex and Claude Desktop. You can pass specific clients instead, e.g. `--client claude-code --client codex`. Add `--dry-run` to preview without changing anything.

### 3. Connect and check

1. Restart your AI client (or run `/mcp` reconnect where available). If REAPER was already running with the bridges loaded, nothing needs restarting — otherwise the server sets up bridges in the background on first connect.
2. Ask your AI to **run `reaper_setup` and `bridge_get_status`**, or call them yourself. You want `success: true` and `alive: true`. You never need to load scripts via REAPER's Action List by hand.

That's it — `reaper_guide` is also available to the AI with the full REAPER workflow manual.

## What you can ask your AI

- *"Create a drum bus, route my kick/snare/hats to it, add compression and sidechain from the kick."*
- *"Write a 16-bar drum groove in D minor with swing and humanization, and put a bassline on a new track."*
- *"Render stems and measure integrated LUFS and true peak; tune the master chain to hit -14 LUFS."*
- *"Find silence in the vocal items and remove it with crossfades."*

## Good to know

- **Local only:** the server talks to REAPER over local files and stdio — no open network ports, no Python required. **ChatGPT on the web** cannot connect to local stdio servers; use the **ChatGPT desktop app**, **Codex CLI/IDE**, Claude Code/Desktop or Kimi Code on the same machine as REAPER.
- **Safe edits:** changes are checked before they are applied, most support `dry_run: true`, and project edits are grouped under named `MCP: …` undo steps so you can undo them in REAPER. Global REAPER Preferences (`config_*` tools) are the exception — they use file backups and confirmation prompts instead of project undo.
- **Render-safe by default:** background auto-setup never bootstraps during an active render/job or render modal and never spawns a second `reaper.exe` when REAPER is already running (short-lived stdio hosts can pass `--no-startup-auto-setup` or `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1`). `render_project`/`render_stems` support `render_via_cli: true` to render in a separate child `reaper -renderproject` process without blocking the live bridge; `mix_stems_offline` sums cached stems for balance iterations in pure Rust without touching REAPER.
- **Token-lean inspection:** universal `fields`/`exclude_fields` projections and `compact: true` on key getters, disk-backed FX chunks (`output_path`/`chunk_path`/`state_path`), columnar `fx_get_params` rows and exact ReaScript signatures on `script_run` bad-argument errors keep preset/chunk dumps out of LLM context.
- **One-call pipelines, stable GUID addressing and render metrics:** `plan_execute` runs `$ref`-chained multi-step pipelines with `expect` checks, preflight validation and real server-side `batch.execute` batching of `bridge`/`api` steps; `track_guid` (and `track_guids` on renders) resolves tracks on the bridge at execution time so manual track reorders never redirect edits to the wrong track; `render_project`/`render_stems` `analyze`/`compare_to`/`metrics_only` return loudness metrics and baseline deltas directly in render results.
- **Older REAPER / manual setup:** both manual bridge loading and adapter selection are covered in [Installation details](docs/installation.md).

## Documentation

| Topic | What's inside |
|---|---|
| [Installation details](docs/installation.md) | Checksums, macOS Gatekeeper, all `install` / `setup` flags, backups and uninstall, manual bridge setup, older REAPER versions |
| [AI client configuration](docs/clients.md) | Per-client config paths, CLI commands (`claude mcp add`, `codex mcp add`), JSON/TOML snippets, manual config |
| [Tools & safety](docs/tools.md) | Full tool categories, global Preferences (`config_*`) reference, undo/dry-run model, audio analysis notes |
| [Architecture & diagnostics](docs/architecture.md) | EEL2/Lua bridge routing, environment variables, logs and log rotation, agent bug-reporting workflow |
| [Development](docs/development.md) | Building from source, running tests, CI builds and release workflow |
| [Testing strategy](docs/testing-strategy.md) | Test pyramid trade-offs, EEL2↔Lua native parity matrix, field-bug regression groups, opt-in commercial VST checks |

## Bug reports and support

Found a bug? Open an issue at <https://github.com/stan220/stainless-reaper-mcp/issues>. AI agents using this server are instructed to collect bridge logs and error context automatically — and to **ask for your permission** before filing anything.

## License

Released under the **MIT License** — see [`LICENSE`](LICENSE). Third-party license notices are in [`licenses/`](licenses/) and [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).
