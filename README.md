# Stainless REAPER MCP

[![Build](https://github.com/stan220/stainless-reaper-mcp/actions/workflows/build.yml/badge.svg)](https://github.com/stan220/stainless-reaper-mcp/actions/workflows/build.yml)
[![stainless-reaper-mcp MCP server – quality and maintenance score on Glama](https://glama.ai/mcp/servers/stan220/stainless-reaper-mcp/badges/score.svg)](https://glama.ai/mcp/servers/stan220/stainless-reaper-mcp)

**Built for AI assistants and coding agents:** **Claude Code**, **ChatGPT** (Codex / MCP-enabled clients), **Kimi**, Cursor, and other clients supporting the **Model Context Protocol (MCP)**.

**Recommended REAPER version:** **REAPER 7.86+** (developed and verified on REAPER 7.86). It also works on earlier REAPER versions — most tools run fine, while individual tools or API catalog methods that call newer ReaScript APIs (for example `GetTakeMarkerInfo`/`SetTakeMarkerInfo`, added in 7.86) simply fail or are unavailable there. On versions older than 7.86 use the **Lua adapter** (`STAINLESS_REAPER_MCP_BRIDGE_ADAPTER=lua`), because the full native EEL2 bridge compiles the 569-method catalog statically and requires 7.86+.

Unified Model Context Protocol (MCP) server for **REAPER** written in **Rust**, paired with self-contained **Lua** and **EEL2** ReaScript bridges running inside REAPER.

- **286 tools**: 279 domain tools covering project/transport, tracks, sends and routing, global REAPER Preferences, MIDI, track and take FX, items/takes, markers/regions/tempo, rendering, envelopes and automation, mixing and mastering, native file/reference analysis (`analyze_file`, `measure_compare_to_reference`, `render_spectrogram`, `audio_detect_bpm_file`), closed-loop analysis and parameter tuning, measurement, composition and instrument library workflows, plus 7 agent/bridge tools (`reaper_guide`, `reaper_setup`, `reaper_api_list`, `reaper_api_call`, `bridge_get_capabilities`, `bridge_get_operation_log`, `bridge_get_logs`).
- **127 native EEL2 bridge commands** (tracks, items, sends, FX, MIDI, selection, transport, markers, take FX, global Preferences `config.*`, capabilities and the ReaScript API catalog), with Lua fallback for the rest.
- **Canonical tool set** with native parameter types (arrays and objects are native JSON where supported; legacy JSON-string `entries`/`notes` fields also validated by the Rust server). `loop_bpm_from_filenames` parses loop BPM numbers from filenames only (not audio; use `audio_detect_bpm_file` for tempo detection from audio content).
- **Zero Python at runtime**: the server and bridges never spawn a Python interpreter, worker, or CLI.
- **No network listeners, proxies or background services**: communication between the Rust process and REAPER uses an atomic local file-based JSON protocol (`version: 4`).

## Installing and connecting to AI agents without compiling from source

**For users and AI agents installing the server, building from source is not required**: no Rust toolchain, `cargo`, `rustc` or Python runtime is needed. Building from source is only a developer workflow documented separately in [Building](#building).

### 1. Download a prebuilt release binary

1. Open **https://github.com/stan220/stainless-reaper-mcp/releases**.
2. Choose a release whose page lists the full set of platform assets and `SHA256SUMS.txt`:
   - Prefer a **stable release** with all platform assets (for example `v1.1.1` or newer).
   - If a stable release with full assets is not available yet, pick the latest **`*-dev` pre-release** that has all platform assets and `SHA256SUMS.txt`.
3. Download the archive matching your OS:
   - **Windows x86_64**: `stainless-reaper-mcp-windows-x86_64.zip` (the standalone `stainless-reaper-mcp-windows-x86_64.exe` also works on its own)
   - **Linux x86_64**: `stainless-reaper-mcp-linux-x86_64.tar.gz`
   - **macOS**: `stainless-reaper-mcp-macos.tar.gz`
   - Always download `SHA256SUMS.txt` alongside the archive.
4. Verify the SHA-256 checksum against `SHA256SUMS.txt`:
   - Windows PowerShell: `(Get-FileHash .\stainless-reaper-mcp-windows-x86_64.zip -Algorithm SHA256).Hash` (or `certutil -hashfile .\stainless-reaper-mcp-windows-x86_64.zip SHA256`) and compare with the matching line in `SHA256SUMS.txt`.
   - Linux: `sha256sum -c --ignore-missing SHA256SUMS.txt`
   - macOS: `shasum -a 256 -c SHA256SUMS.txt` (or `shasum -a 256 <archive>` and compare manually)
5. Extract to a **permanent folder** that will not be deleted by temp cleanup:
   - Windows: `%LOCALAPPDATA%\Programs\stainless-reaper-mcp\` (extracted server binary: `stainless-reaper-mcp.exe`)
   - macOS / Linux: `~/.local/share/stainless-reaper-mcp/` (extracted binary: `stainless-reaper-mcp`)
6. On macOS and Linux make the binary executable (`chmod +x`):
   - `chmod +x ~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp`
   - On macOS, if the binary was downloaded from the internet and Gatekeeper quarantines it, clear the quarantine attribute: `xattr -d com.apple.quarantine ~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp` (use the path to your extracted binary).

Both bridge scripts (`stainless_reaper_mcp_bridge.lua` and `stainless_reaper_mcp_bridge.eel`) are **embedded into the binary at compile time** via `include_str!` (see `src/install.rs`), so the binary is **self-contained** and can install everything even when moved outside the extracted archive folder. Archives still include the `bridge/` files for manual inspection.

### 2. One-command built-in installer (`stainless-reaper-mcp install`)

Running the binary **with no arguments** starts the MCP stdio server (this is what AI clients do). Running it with the `install` subcommand installs REAPER bridges and optionally writes client MCP configuration:

Windows PowerShell:
```powershell
# Copy embedded bridges to REAPER Scripts and enable automatic start on REAPER launch:
& "$env:LOCALAPPDATA\Programs\stainless-reaper-mcp\stainless-reaper-mcp.exe" install --autostart

# Also write MCP config for specific clients:
& "$env:LOCALAPPDATA\Programs\stainless-reaper-mcp\stainless-reaper-mcp.exe" install --autostart --client claude-code --client kimi --client codex
```

macOS / Linux:
```bash
~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp install --autostart --client all
```

Supported `install` flags (matching `src/install.rs`):
- `--client <name>`: target client — `claude-code`, `kimi`, `codex`, `claude-desktop`, or `all` (expands to all four). Repeatable or comma-separated (`--client=all` also works).
- `--adapter eel2|lua`: adds `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` with the given value to the `env` of written client configs. Without it, default server behavior applies (`eel2` primary with Lua fallback).
- `--autostart`: writes the managed block to REAPER's `__startup.lua` (see below).
- `--dry-run`: prints the plan and writes **nothing** (does not even create the Scripts folder).
- `--uninstall` (alias `--remove-autostart`): removes only our managed block from `__startup.lua`, preserving all other user lines. Add `--remove-files` to also delete the two bridge files from `Scripts` (`install --uninstall --remove-files`).
- `--scripts-dir <dir>`: override the REAPER Scripts directory. Default directories:
  - Windows: `%APPDATA%\REAPER\Scripts` (or `<REAPER_RESOURCE_PATH>\Scripts` if `REAPER_RESOURCE_PATH` env is set)
  - macOS: `~/Library/Application Support/REAPER/Scripts`
  - Linux: `~/.config/REAPER/Scripts` (or `$XDG_CONFIG_HOME/REAPER/Scripts`)
- `--json`: print a machine-readable JSON report instead of the text summary.

Safety and backup rules of `install`:
- **Bridges**: writes `stainless_reaper_mcp_bridge.lua` and `stainless_reaper_mcp_bridge.eel` from embedded bytes; if an existing bridge file differs it is backed up once to `<name>.stainless-reaper-mcp.bak`.
- **`--autostart` and `__startup.lua`**: adds one block between exact markers `-- === BEGIN STAINLESS REAPER MCP BRIDGES ===` and `-- === END STAINLESS REAPER MCP BRIDGES ===`. That block registers both bridge scripts in the REAPER Action List via `reaper.AddRemoveReaScript` and launches them with `reaper.Main_OnCommand`. All other lines/blocks already in `__startup.lua` are left untouched, an existing file is backed up once to `__startup.lua.stainless-reaper-mcp.bak`, and running `install --autostart` again is idempotent. Without `--autostart` (or `--uninstall`), `__startup.lua` is **never touched**.
- **Client configs**: JSON configs (`claude-code`, `claude-desktop`, `kimi`) are merged preserving all other `mcpServers` entries and keys; an existing file gets a one-time `<name>.stainless-reaper-mcp.bak` backup (if JSON is invalid, install fails and refuses to overwrite). For `codex` a marked block (`# === BEGIN STAINLESS REAPER MCP ===` … `# === END STAINLESS REAPER MCP ===`) with `[mcp_servers.stainless-reaper-mcp]` is maintained in `config.toml`; install refuses to overwrite an unmanaged `[mcp_servers.stainless-reaper-mcp]` table already present outside that block. Auto-written JSON entries use `"command": "<absolute binary path with forward slashes>", "args": []` (plus `"env"` when `--adapter` is passed).

If you use `--autostart` with REAPER currently running, automatic startup takes effect on the **next REAPER launch** — or use automatic setup below to bring bridges up **without restarting REAPER**. You can also run `install --client` to write client configs without touching REAPER autostart.

#### Client-specific config paths, CLI commands and snippets

- **Claude Code**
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

- **Kimi Code (CLI / TUI)**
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

- **ChatGPT desktop app / Codex CLI / IDE extension**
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

- **Claude Desktop**
  - Auto-config file (`claude_desktop_config.json`): Windows `%APPDATA%\Claude\claude_desktop_config.json` (`C:/Users/<you>/AppData/Roaming/Claude/claude_desktop_config.json`), macOS `~/Library/Application Support/Claude/claude_desktop_config.json` (Linux `$XDG_CONFIG_HOME/Claude/claude_desktop_config.json` or `~/.config/Claude/claude_desktop_config.json`). Use `--client claude-desktop` or merge the `mcpServers` JSON block above. Restart Claude Desktop after editing.

**ChatGPT web limitation:** **ChatGPT on the web** only connects to remote Streamable HTTP plugins/connectors. This server is intentionally **local stdio-only** (no network listeners). Use **ChatGPT desktop app**, **Codex CLI / IDE**, Claude Code or Kimi Code on the same machine as REAPER.

### 3. Zero-touch automatic REAPER and bridge setup

Once the client is configured to launch the binary as an MCP stdio server (no arguments), you and the agent do **not** need to open REAPER menus, load scripts in the Action List or manually restart REAPER:

- On server startup a **background automatic setup task** runs (`initialize` and `tools/list` answer immediately without waiting for it). Disable it with `STAINLESS_REAPER_MCP_AUTO_SETUP=false` (or `0`).
- Heartbeats are checked first: **already-live bridges are never restarted**, and an already-running REAPER is never relaunched with `-new`.
- If bridges are missing or stopped, setup writes embedded bridge files, ensures the `__startup.lua` autostart block, locates the REAPER binary (`STAINLESS_REAPER_MCP_REAPER_EXE` or `REAPER_EXE` env, standard install paths, or `PATH`) and:
  - **when REAPER is already running**: passes a tiny one-shot bootstrap Lua script path to `reaper.exe` so it executes inside the **already running instance** — no REAPER restart, no project open/close, no touching tracks or items. The bootstrap script only registers and starts the non-alive bridge scripts;
  - **when REAPER is closed** (and `launch_reaper` is true): launches REAPER normally, waits for its script engine and then delegates the bootstrap script.
- CLI equivalent and preview: `stainless-reaper-mcp setup` (flags: `--no-launch` to never start REAPER if closed, `--dry-run` to preview without writing/spawning, `--no-autostart` to skip `__startup.lua`, `--scripts-dir <dir>`, `--json`).

### 4. Verify installation inside the AI agent

After the client connects to `stainless-reaper-mcp`:
1. (Optional, if tools load on demand in your client such as Kimi Code) use `select_tools` to load schemas for `reaper_setup`, `bridge_get_status` and any domain tools you need.
2. Call **`reaper_setup`** — expect `ok: true` and `success: true` with `lua_bridge_alive: true` and `eel2_bridge_alive: true` (safe to call when already running; it never restarts live bridges).
3. Call **`bridge_get_status`** — expect `alive: true` and `lua_adapter_alive: true`.
4. Read **`reaper_guide`** for the full REAPER concepts and workflows manual (or `reaper_api_list` to discover methods in the ReaScript API catalog).

### 5. Bug reporting for AI agents

Agent `instructions` and `reaper_guide` instruct agents to report suspected bugs and unexpected errors to **https://github.com/stan220/stainless-reaper-mcp** (open a new issue: `https://github.com/stan220/stainless-reaper-mcp/issues/new`). Agents are guided to:
- gather read-only context first with `bridge_get_operation_log` (`only_errors: true`) and `bridge_get_logs`;
- include server/bridge versions, adapter (`lua`/`eel2`), tool + arguments, expected vs actual result and `outcome_unknown` state;
- **ask the user's consent before filing an issue** (the server itself makes zero network connections) and redact personal paths, project names and file contents unless the user approves.

## Architecture

```
MCP client ──(stdio, MCP JSON-RPC)──> stainless-reaper-mcp (Rust)
                                            │
                                            │  file-based JSON protocol v4
                                            │  (inbox / outbox, atomic writes, heartbeats)
                                            ▼
                     ┌────────────────────────────────────┐
                     │  REAPER ReaScript bridges          │
                     │  • stainless_reaper_mcp_bridge.eel │  (default adapter)
                     │  • stainless_reaper_mcp_bridge.lua │  (Lua adapter + fallback)
                     └────────────────────────────────────┘
                                            │
                                            ▼
                                     REAPER ReaScript API
```

By default, commands supported natively by the EEL2 bridge (127 bridge commands) run there; the remaining commands automatically fall back to the Lua bridge. Both bridges run inside REAPER using the deferred script model. Set `STAINLESS_REAPER_MCP_EEL2_FALLBACK=false` to enforce strict native-only EEL2 routing (commands without an EEL2 native handler then return `UNKNOWN_COMMAND` instead of running in Lua).

## Tool categories

| Area | Highlights |
|---|---|
| Project & transport | project info/overview/notes/metadata, save/open/backup/create, play/stop/pause/record, cursor, repeat and metronome setters, tempo markers and conversion |
| Tracks & routing | create/delete/batch rename/mix/folder/channel/monitor/phase/width, templates, bus creation, hardware/master sends, sends CRUD and routing diagrams |
| MIDI | notes/CC/pitch bend/aftertouch insert/edit/delete, batch events, transpose/nudge/humanize/quantize/legato/strum/scale, CC ramps, event readback |
| FX (track & take) | add/find/copy/remove, params read/set by index or name, presets and navigation, chains save/load/import/list, ReaEQ band control, parallel compression, sidechain setup, oversampling, preferences |
| Items & takes | insert media, MIDI items, move/split/duplicate/copy/paste/glue/reverse/normalize, takes management, fades, silence find/remove, crossfades, global item indices |
| Markers & regions | add/edit/delete/go-to, batch region operations |
| Render & measurement | project/region/regions/stems/item-FX renders, metadata read/write; native ITU-R BS.1770-4 LUFS, true peak and FFT spectrum measures on isolated renders with automatic temp cleanup |
| Envelopes & automation | read/write/add/clear envelope points, arm envelopes, automation mode, transactional automation apply |
| Mixing | 35 built-in style profiles for track mixing, mastering chains and corrective `fix` mode, local mix recipes (capture/diff/rebuild), closed-loop `fx_tune_param` and `measure_verify_change` |
| Global REAPER Preferences | `config_list_keys`, `config_get`, `config_set`, `config_restore`, `config_backups` — verified global Preferences dictionary (79 keys, 10 categories), snapshots (last 50) + per-session `reaper.ini` backup, `dry_run` and `CONFIRM_REQUIRED` gates, `config_restore` rollback instead of project undo |
| Composition & drums | drum step-grid DSL engine (humanization, swing, meters, kick L/R alternation, golden-rule velocity spacing), guitar/bass/keys riff engine, band jam builder, song sheet planner (`check`/`show`/`approve`/`draft`), chops, chord progressions, loop loading |
| Instruments & tools | named instrument chain library and plugin-cache discovery, performance audition MIDI, audio folder loop scanning, sandboxed Lua script runner, batch command execution, action list/run |
| Agent onboarding & ReaScript API | Every client receives built-in REAPER/agent **server `instructions`** in the MCP `initialize` response; `reaper_guide` returns the full REAPER concepts + workflows manual; `reaper_api_list` / `reaper_api_call` expose **569 verified ReaScript API methods** natively in both Lua and EEL2 (positional `args` array, `{method, ret, out}` result, `dry_run` and named undo `MCP: reaper_api_call` for mutating methods); `bridge_get_capabilities` reports live command lists of both bridges |

## Global REAPER settings (Preferences, `config_*`)

Global Preferences (REAPER **Preferences** / `reaper.ini` values: CPU worker threads, buffer/loopback settings, default project/BPM/metronome/save settings, render defaults, plugins/UI flags, etc.) are **not project settings** and are **NOT covered by project undo**. Five tools expose them natively in both Lua and EEL2 bridges (all five are in the 127 native EEL2 commands):

| Tool | Bridge command | Kind | Purpose |
|---|---|---|---|
| `config_list_keys` | `config.list_keys` | read-only | Search/filter the embedded dictionary of **79 empirically verified keys** (`verified: true`) by `search`, `category` (10 categories: `audio_device`, `buffer_performance`, `cpu_threads`, `midi_devices`, `recording`, `project_defaults`, `media`, `plugins`, `render`, `ui`), `requires_restart`; returns metadata + optional live `value` (`include_current`, default `true`), `limit`/`offset` and `catalog_hash`. |
| `config_get` | `config.get` | read-only | Read specific `keys` (native string array or JSON array string, up to 500) or filter by `category`/`search`. Returns `value`, `found`, `known`, metadata, `ini_path`, `changed_since_last_snapshot`, `last_backup_id` and `audio_status` (`GetAudioDeviceInfo`). Unknown keys are read raw with `known: false`. |
| `config_set` | `config.set` | mutation (no project undo) | Write one (`key`+`value`) or up to 32 (`entries` array or JSON array string) keys. Validates all types, ranges, enums, duplicate keys and `persist` 0..3 **before any write**. Returns `changed`, `unchanged`, `verified_count`, per-key `results` (`old_value`/`value`/`readback`/`verified`/`changed`/`applied_live`), `applied_live`, `requires_restart`, `pending_restart`, `pending_audio_reinit`, `backup_id`, `undo_supported: false`. |
| `config_restore` | `config.restore` | mutation (no project undo) | Revert keys from a snapshot `backup_id` (requires `confirm: true` when snapshot contains high-risk/raw keys; supports `dry_run: true`). Writes a pre-restore safety snapshot first and verifies readback. |
| `config_backups` | `config.backups` | read-only | List recent snapshots (`limit` 1..50, newest first) or fetch one full snapshot JSON via `backup_id`. |

Safety rules and key semantics:
- **Undo / rollback**: global Preferences never use `project_undo` (`request.undo_label` is never set; responses carry `undo_supported: false`). Roll back only with `config_restore` and the returned `backup_id` (or pick one via `config_backups`).
- **Automatic backups**: before every real write `config_set` saves `<bridge_root>/backups/config/<id>.json` (plus `.tsv` sidecar, `latest.json`/`latest.tsv`, `index.txt` and `backup_id`) and keeps the **last 50 active snapshots** (Lua removes pruned files from disk; EEL2 truncates pruned `.json`/`.tsv` files to 0 bytes and removes them from `index.txt` because EEL2 has no file-unlink API). A **full `reaper.ini` copy** is saved once per bridge script session in `backups/config/ini/` (`ini_backup_path`). `dry_run: true` never writes snapshots, backups or values.
- **Confirmation gates**: keys with `risk: "high"` (e.g. `loopback_size`, `deftrackrecinput`), raw keys outside the dictionary (`allow_raw: true`, default `persist: 3`) and `reinit_audio: true` require `confirm: true` for real writes; otherwise the tool returns structured `error.code == "CONFIRM_REQUIRED"` with `error.requires_confirm: true`, `error.suggest_dry_run: true` and no changes. Unknown keys without `allow_raw: true` return `INVALID_CONFIG_KEY`.
- **`dry_run: true`**: returns the full plan (`entries` with `old_value`, `new_value`, `persist`, `risk`, `requires_restart`, `requires_audio_reinit`, `would_apply_live`) and `confirm_required` without writing or creating backups/undo.
- **`applied_live` vs `requires_restart`**: `applied_live` is `true` only when every key read back verified and none of them have `requires_restart`, `requires_audio_reinit` or `persist: 3`. `persist: 3` (`WritePrivateProfileString` straight to ini) bypasses some in-memory application and is flagged `requires_restart`. `reinit_audio: true` calls `Audio_Init()` only after explicit `confirm: true` (experimental; avoid in unattended scripts). Never claim new audio device/buffer settings are active until verified after reinit/restart.
- **Read-only audio keys**: `set_config_var_string` only writes the `[reaper]` section, so keys in `[audioconfig]` (ASIO/WASAPI driver/buffer/sample-rate config values, exposed as `ini.audioconfig.*`) and `GetAudioDeviceInfo` attributes (`audio_device.info.*`, like current `SRATE`/`BSIZE`/`MODE`) are exposed **read-only** (`writable: false`, `source: "ini_section"` or `"audio_device_info"`). Writing them returns `KEY_READ_ONLY`. Raw ini editing of a running REAPER is unsafe and intentionally not done.
- **Agent instruction**: for project-level settings (project BPM, project sample rate, project render/project defaults) use `project_*` tools or numeric `GetSetProjectInfo` via `reaper_api_call` — those belong to project undo/history; use `config_*` for global application-wide Preferences and always run `dry_run: true` first for high-risk keys.

## Safety and mutation model

- Project mutations validate all arguments **before** writing, including range and entity-existence checks.
- Most mutating tools support `dry_run: true` to return a structured plan without changing the project, selection, or creating an undo step.
- Real project edits run inside named undo points labelled `MCP: <snake_case_tool_name>`.
- Mutations read back actual state from REAPER after applying changes and return the confirmed values.
- Global Preferences mutations (`config_set`, `config_restore`) deliberately **bypass** project undo and instead write file snapshots before any write (see [Global REAPER settings](#global-reaper-settings-preferences-config)).
- A detailed append-only JSONL operation journal (`operation_started` / `operation_finished`, arguments, before/after project snapshots, duration, success) is written to `<bridge_root>\logs\operations.jsonl`. Logging failure never breaks a command.

## Building

**Developer workflow only.** Users and AI agents installing or running the server do **not** need to compile from source — download prebuilt release assets as described in [Installing and connecting to AI agents without compiling from source](#installing-and-connecting-to-ai-agents-without-compiling-from-source).

Requirements: Rust toolchain (edition 2024, `rust-version = 1.88` or newer). Tested on Windows.

```bash
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
```

Release binary: `target/release/stainless-reaper-mcp` (Windows: `target\release\stainless-reaper-mcp.exe`).

## CI builds and releases (GitHub Actions)

Two workflows under `.github/workflows/`:

- **`build.yml` (Build)** — runs on pushes to `main`/`master`, pull requests and manually (`workflow_dispatch`), and is reusable (`workflow_call`).
  - Runs unit/integration tests (`cargo test --locked`) on Linux.
  - Builds release binaries for **Windows x86_64** (`.exe` + `.zip`), **Linux x86_64** (Ubuntu 22.04 baseline, `.tar.gz`) and **macOS** (`macos-latest`, `.tar.gz`). Every archive bundles the server binary together with `bridge/stainless_reaper_mcp_bridge.lua`, `bridge/stainless_reaper_mcp_bridge.eel`, README and licenses.
  - On every push to the default branch, updates a **rolling dev pre-release** tagged with the `-dev` version from `Cargo.toml` (currently `v1.1.2-dev`) and attaches `SHA256SUMS.txt`. Stale `-dev` pre-releases are cleaned up.
- **`release.yml` (Release)** — manual release, no tag pushes needed from your machine:
  1. Open **GitHub → Actions → Release → Run workflow** and enter a version like `1.2.0`.
  2. `prepare` validates `X.Y.Z`, bumps `Cargo.toml`/`Cargo.lock` via `scripts/set-version.sh`, creates commit `Release 1.2.0` and tag `v1.2.0`, then commits the next dev version (`1.2.1-dev`) and pushes branch and tag in one push.
  3. `build` reuses `build.yml` against the tag; `publish` creates a permanent **latest** GitHub Release with `--generate-notes` release notes, all platform archives and `SHA256SUMS.txt`.

Releases use only the built-in `GITHUB_TOKEN` (`contents: write` is scoped per job); no extra secrets are required.

## REAPER bridge setup

Bridges live in `bridge/`:

- `bridge/stainless_reaper_mcp_bridge.lua`
- `bridge/stainless_reaper_mcp_bridge.eel`

Fastest: run the self-contained binary installer from [Installing and connecting to AI agents without compiling from source](#installing-and-connecting-to-ai-agents-without-compiling-from-source):
- `stainless-reaper-mcp install --autostart` — copies both scripts into REAPER Scripts and registers a managed `__startup.lua` block.
- `stainless-reaper-mcp install --dry-run --autostart` — preview only, no files written.

Manual alternative:

1. Copy both files into your REAPER Scripts directory (typically `%APPDATA%\REAPER\Scripts\`), or reference them in place.
2. In REAPER open **Actions → Show action list…**, click **New action → Load ReaScript…** and load both files. Assign a shortcut or toolbar button.
3. Run both scripts so the deferred loops are active (for automatic start on REAPER launch either use `install --autostart` or REAPER's native `__startup.lua`).
4. Verify heartbeat: call the `bridge_get_status` MCP tool — it reports `alive: true` and `lua_adapter_alive: true`.

Default bridge data root:

```
%APPDATA%\REAPER\Scripts\reaper_unified_bridge_data
```

### Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` | `eel2` | Primary adapter (`eel2` or `lua`) |
| `STAINLESS_REAPER_MCP_EEL2_FALLBACK` | `true` | Route non-EEL2 commands to the Lua bridge automatically |
| `REAPER_UNIFIED_BRIDGE_DIR` | `%APPDATA%\REAPER\Scripts\reaper_unified_bridge_data` | Override bridge JSON/heartbeat root directory |
| `REAPER_UNIFIED_LOG_MAX_RESULT_BYTES` | `65536` | Max result bytes embedded verbatim in operation log (oversized results stored as excerpts) |
| `REAPER_UNIFIED_LOG_MAX_FILE_BYTES` | `67108864` (64 MiB) | Active `operations.jsonl` segment size before rotation into timestamped archives |
| `REAPER_UNIFIED_LOG_MAX_TOTAL_BYTES` | `1073741824` (1 GiB, ~1 GB) | Maximum combined size of all `operations*.jsonl` segments (active + rotated); oldest archives deleted to stay within cap |
| `RUST_LOG` | `info` | Rust tracing filter (logs go to stderr only, never MCP stdio) |

### Bug reporting for AI agents

Agent `instructions` and `reaper_guide` instruct agents to report suspected bugs and unexpected errors to **https://github.com/stan220/stainless-reaper-mcp** (open a new issue: `https://github.com/stan220/stainless-reaper-mcp/issues/new`). Agents are guided to:
- gather read-only context first with `bridge_get_operation_log` (`only_errors: true`) and `bridge_get_logs`;
- include server/bridge versions, adapter (`lua`/`eel2`), tool + arguments, expected vs actual result and `outcome_unknown` state;
- **ask the user's consent before filing an issue** (the server itself makes zero network connections) and redact personal paths, project names and file contents unless the user approves.

## Agent diagnostics and log rotation

AI agents can inspect what happened and why a call failed **without asking the user to open logs**, and even when REAPER or bridges are hung:

- **`bridge_get_operation_log`** — reads and aggregates `logs/operations.jsonl` directly from disk (bounded tail read from the end of the file, ordered newest-first). Pairs `operation_started`/`operation_finished` by `operation_id` and classifies each operation as `succeeded`, `failed` or `unfinished` (in-flight, crashed, or hung >30s). Returns `error_code`, `error_message`, `outcome_unknown`, duration and a ready `diagnosis_hint` explaining how to recover.
  - Common usage: `{"only_errors": true, "limit": 20}` for recent errors; `{"tool": "midi", "only_errors": true}` for one domain; `include_arguments: true` or `include_results: true` for full payloads.
- **`bridge_get_logs`** — reads bridge state and logs from files without talking to REAPER: Lua `bridge.log` tail (`only_error_lines: true` filters error/timeout lines), Lua and EEL2 `heartbeat` age/alive, pending `inbox` requests, commands currently in `processing/` (if non-empty and heartbeat is stale, the bridge is likely blocked on a modal dialog inside that command), outbox leftovers and `last_auto_setup_report`.

### Log rotation (≤ 1 GB cap)

- Active journal `<bridge_root>/logs/operations.jsonl` rotates when it would exceed `max_file_bytes` (default **64 MiB**) into a new timestamped archive `operations-<13-digit-ms>-<n>.jsonl`.
- After rotation/append (and in a **startup sweep** when the server starts), if total bytes of all `operations*.jsonl` files exceed `max_total_bytes` (default **1 GiB = 1,073,741,824 bytes**, i.e. ≤ ~1 GB), **oldest rotated archives are deleted first**. The active file is never rewritten or deleted mid-run (the invariant `max_file_bytes ≤ max_total_bytes / 4` guarantees budget can always be met via archives).
- Counters are cached in memory and updated O(1) per write; appends use O_APPEND line writes and `flush()`. As before, any logging error is non-fatal and never fails the user's tool call.

## MCP client configuration

See [Installing and connecting to AI agents without compiling from source](#installing-and-connecting-to-ai-agents-without-compiling-from-source) for per-client paths and CLI commands (`claude mcp add`, `codex mcp add`, Kimi `mcp.json`). Minimal generic stdio entry:

```json
{
  "mcpServers": {
    "stainless-reaper-mcp": {
      "command": "C:/path/to/stainless-reaper-mcp/target/release/stainless-reaper-mcp.exe",
      "args": []
    }
  }
}
```

Make sure the Lua and EEL2 bridge scripts are running in REAPER before issuing project commands.

## Analysis notes

- Loudness measurement follows ITU-R BS.1770-4 K-weighting with 4x windowed-sinc true-peak estimation in native Rust. Measurement renders go to temporary folders and are deleted immediately after measurement; no project undo step is created.
- Drum transcription is a native Rust DSP heuristic (spectral/energy-flux onsets + band energy and decay features). It requires no neural runtime or external model downloads, but its kick/snare/hat/tom classification is heuristic and should be reviewed on complex mixes.
- `analyze_profile_track` and `drum_riff_grid` read a saved `.RPP` project file and its WAV stems directly from disk without needing a REAPER round trip.

## Tests

The repository includes Rust unit tests (WAV/DSP, path safety, schemas, normalization) and integration tests that execute the real Lua bridge inside an embedded Lua 5.4 VM with ReaScript mocks:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## License

Released under the **MIT License** — see [`LICENSE`](LICENSE).

Bundled third-party license texts and notices for embedded codecs or ported algorithms are provided in [`licenses/`](licenses/) without affecting the project's MIT licensing. See `THIRD_PARTY_LICENSES.md`.
