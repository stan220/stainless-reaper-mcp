//! Agent-facing documentation served via MCP server `instructions` and the `reaper_guide` tool.

pub const MCP_SERVER_INSTRUCTIONS: &str = r#"stainless-reaper-mcp controls REAPER (Cockos Digital Audio Workstation) running locally: tracks, takes, MIDI/audio, FX, routing, markers and rendering. Golden rules: read state before edits; prefer `dry_run: true`; NEVER blindly retry after timeout/outcome_unknown; avoid modal dialogs (no freeze on empty tracks); never touch user files/tracks without consent. Bridges auto-setup on server start (tool `reaper_setup` re-runs/checks it). Read error history via `bridge_get_operation_log` (`only_errors: true`) and `bridge_get_logs` — direct file reads that work even when REAPER hangs. Global Preferences (`config_*` tools) are NOT covered by project_undo: use dry_run and revert via config_restore with backup_id. Full manual: `reaper_guide`.

Architecture: MCP client -> Rust MCP server (stdio) -> atomic file JSON protocol v4 -> deferred Lua and EEL2 ReaScript bridges inside REAPER. Commands in the native EEL2 routing set (103 bridge commands) run in EEL2 by default; the rest fall back to the Lua adapter. A further 25 commands that EEL2 implements natively are deliberately routed to Lua in default Eel2 mode to avoid known EEL2 parity/validation bugs (use bridge_get_capabilities to inspect the routed set). Inspect `engine` in tool responses ("eel2" or "lua"), `bridge_get_status` for health and `bridge_get_capabilities` for adapter command lists.

Before complex work call `reaper_guide` (full REAPER concepts, units, safety rules and recipes). Use `tools/list` inputSchema for listed tools, or `reaper_tool_search` -> `reaper_tool_describe` -> `reaper_tool_call` to reach any non-listed tool in default compact mode.

Golden rules:
1. Read before you write: inspect project/tracks/items/FX first (`project_get_structure` for full hierarchy/groups/sidechains/FX in one call, or `project_read` (section=`overview`), `track_read` (action=`list`), `item_get_all`, `fx_get_chain`).
2. Prefer `dry_run: true` for mutating plans when supported. Real edits use named undo points (`MCP: ...`).
3. NEVER blindly retry a mutating call after a timeout or unknown outcome: it may already have executed. Read actual state (`track_read` (action=`list`), `item_get_all`, `fx_get_chain`, `send_get_all`, `marker_get_all`) first and only act on what is missing.
4. Avoid actions that can open modal dialogs (e.g. freezing/rendering an empty track opens "Render Error: Nothing to render!"; file-open/save prompts block bridges). Do not open/save/overwrite user project files or delete user tracks/items unless the user explicitly asked.
5. Conventions (always confirm per tool inputSchema): `track_index` is 0-based (`-1` for master where supported); `send_index`/`fx_index` are 0-based; `item_index` is often a project-global index; times are in seconds unless `time_unit`/`bar` is given (`time_unit="beats"` is beats from item start for MIDI notes); `volume_db` is in dB; `pan` is -1.0..1.0; MIDI pitch 0..127 (60 = C4), velocity 1..127; FX params may use display units (`value`), `normalized_value` 0..1 or `formatted_value`.

Extended ReaScript access: `reaper_api_list` discovers 569 cross-checked ReaScript API methods (filter by category, case-insensitive `search` or its alias `query`, or `mutating`; unknown filter keys are rejected); `reaper_api_call` executes them natively in Lua or EEL2 with positional `args` and returns `{method, ret, out}` (mutating methods support `dry_run` and named undo; pure getters and `GetSet*` with `isSet` false skip the compact `reaper_tool_call` describe-first guard). For custom Lua automation `script_run` runs Lua source inside REAPER using raw REAPER Lua bindings: `reaper.GetTrack(0, idx)` and `reaper.GetMasterTrack(0)` need explicit proj=0; `SetEditCurPos(time, moveview, seekplay)` has NO proj arg (use `SetEditCurPos2(0, ...)` for proj); `(boolean_ok, string)` getters like `TrackFX_GetPreset`/`GetTrackName` return boolean first (`local _, name = reaper.TrackFX_GetPreset(tr, fx)`); `TrackFX_GetPinMappings(tr, fx, isoutput, pin)` returns `(low32, high32)`; use `undo_label` or `suppress_undo=true` on `script_run` for diagnostic scripts that restore state themselves. `script_run` also adds targeted hints to type/argument-count sandbox errors. Inside `script_run` `pairs(reaper)` is empty (the proxy exposes functions via `__index` only): probe available functions with `reaper.APIExists("FunctionName")` or `type(reaper.Fn)` instead of enumerating keys. `math.log10` is provided (`math.log(x, 10)` also works). Lua table fields with `nil` values are omitted by the JSON encoder (use `or json.null` defaults when a key must be present). `reaper.DeleteTrackEnvelope` is NOT a REAPER API function (nil everywhere, not a sandbox block) — use `fx_envelope_delete` tool. `PCM_Source_BuildFromFile` is NOT an exported ReaScript method here — to create an item from a file with exact trim without moving the edit cursor, clone an item state chunk containing `<SOURCE WAVE` + `FILE` via `SetItemStateChunk` (strip `GUID`, `IGUID`, `IID` lines and set `SEL 0`, pass the chunk string via the `args` JSON parameter rather than embedding Windows paths in inline Lua, and verify `GetMediaSourceLength(src) >= D_STARTOFFS + D_LENGTH`). `script_run` mutations are grouped into one named undo block (`undo_label`); note failed scripts do NOT auto-revert — revert via `project_undo` if needed. For multi-tool atomic batches with Rust schema validation and automatic rollback prefer `reaper_tool_call` with `calls` (`atomic: true` default).

Disambiguation rule: when multiple tracks, sends, FX or items match a caller-supplied name or substring (for example `fx_batch_set_preset` with `fx_name`), do NOT silently pick the first match and do NOT apply the edit to all matches. List the matching candidates and ask the user which one is intended — unless the caller explicitly supplied exact indices/IDs or confirmed applying to all matches.

Install without compiling: for prebuilt release download, SHA-256 verification and one-command install see reaper_guide section "Installing and connecting to AI agents without compiling from source". If you can read this guide via reaper_guide in a session, the server binary is already running — verify or repair REAPER bridges with reaper_setup and bridge_get_status rather than reinstalling.

Bug reporting: if you notice bugs, wrong/unexpected tool results, schema mismatches, bridge error dialogs, or repeated unexplained errors/timeouts, report them at https://github.com/stan220/stainless-reaper-mcp (new issue: https://github.com/stan220/stainless-reaper-mcp/issues/new). First collect context via bridge_get_operation_log (only_errors=true) and bridge_get_logs. Never post a GitHub issue automatically without the user's consent; redact personal paths, project names and file contents unless the user approves sharing them."#;

pub const REAPER_USAGE_GUIDE: &str = r#"# Working with REAPER via stainless-reaper-mcp — Agent Guide

## Installing and connecting to AI agents without compiling from source

**First decide which situation you are in:**

### Case A — This MCP server is already running (you are reading this guide via `reaper_guide` inside a working session)

The server binary is **already installed and running** — you do **not** need to download a binary, compile anything or reinstall. Your job is only to make sure REAPER bridges are running:

1. Call **`reaper_setup`** (parameters: `launch_reaper` default `true`, `ensure_autostart` default `true`, `dry_run` default `false`). Use `dry_run: true` to preview without writing anything. When bridges are already alive and match the server build it returns `ok: true` and restarts **nothing**. If running bridge build is stale (`stale_*_bridge` / `restart_required: true` in `bridge_get_status` and `reaper_setup`), reload bridges in place via `reaper_setup` with `reload_stale_bridges: true` — this cooperatively stops old bridge loops and starts updated scripts without restarting REAPER or touching the project. Full REAPER process restarts are never forced (`allow_reaper_restart` default false).
2. Call **`bridge_get_status`** and confirm `alive: true` and `lua_adapter_alive: true`.
3. In clients that defer tool schemas (for example Kimi Code), load schemas for tools you need with `select_tools` (Kimi loads MCP tools on demand by default).
4. Only if the user explicitly asks to write MCP client configs or REAPER `__startup.lua` autostart from the CLI, run the binary's `install` flags below (with the absolute path to the already running server binary, which you can find via `reaper_setup` or `bridge_get_status` executable metadata / client config).

Skip the download steps below unless you are setting up a machine that has **no** server binary yet.

### Case B — No server binary on this machine yet (clean install; also used when reading README or this text outside an MCP session)

**Users and AI agents do not need Rust, Cargo (`cargo`/`rustc`) or Python to install or run this server.** Compiling from source is only a developer path (`docs/development.md`). Follow the prebuilt release steps:

#### 1. Download the prebuilt release binary

- Releases page: **https://github.com/stan220/stainless-reaper-mcp/releases**
- Choose a release that includes all platform assets and `SHA256SUMS.txt`: use a stable release with full assets (for example `v1.1.1` or newer); if a stable release with full files is not available, use the newest **`*-dev` pre-release** that has all platform assets and `SHA256SUMS.txt`.
- Asset names:
  - Windows x86_64: `stainless-reaper-mcp-windows-x86_64.zip` (or standalone `stainless-reaper-mcp-windows-x86_64.exe`)
  - Linux x86_64: `stainless-reaper-mcp-linux-x86_64.tar.gz`
  - macOS: `stainless-reaper-mcp-macos.tar.gz`
- Verify SHA-256 against `SHA256SUMS.txt`:
  - Windows PowerShell: `(Get-FileHash .\stainless-reaper-mcp-windows-x86_64.zip -Algorithm SHA256).Hash` or `certutil -hashfile .\stainless-reaper-mcp-windows-x86_64.zip SHA256`
  - Linux: `sha256sum -c --ignore-missing SHA256SUMS.txt`
  - macOS: `shasum -a 256 -c SHA256SUMS.txt`
- Extract to a permanent folder:
  - Windows: `%LOCALAPPDATA%\Programs\stainless-reaper-mcp\` (binary `stainless-reaper-mcp.exe`)
  - macOS / Linux: `~/.local/share/stainless-reaper-mcp/` (binary `stainless-reaper-mcp`)
- On macOS / Linux run `chmod +x` on the binary:
  `chmod +x ~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp`
- On macOS, for an internet-downloaded binary blocked by Gatekeeper quarantine, run:
  `xattr -d com.apple.quarantine ~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp`
- Bridge scripts (`stainless_reaper_mcp_bridge.lua` and `stainless_reaper_mcp_bridge.eel`) are embedded inside the binary via `include_str!` (`src/install.rs`), so the binary is self-contained even outside the archive directory.

#### 2. Run the built-in installer (`install` subcommand)

Run the binary with **no arguments** to run the MCP stdio server; run with `install` to install bridges and client configs.

Windows PowerShell:
```powershell
& "$env:LOCALAPPDATA\Programs\stainless-reaper-mcp\stainless-reaper-mcp.exe" install --autostart --client claude-code --client kimi --client codex
```
macOS / Linux:
```bash
~/.local/share/stainless-reaper-mcp/stainless-reaper-mcp install --autostart --client all
```

Exact `install` flags (`src/install.rs`):
- `--client <name>`: `claude-code`, `kimi`, `codex`, `claude-desktop`, or `all` (all four). Repeatable or comma-separated.
- `--adapter eel2|lua`: writes `env.STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` into client configs (`eel2` is default when omitted, with Lua fallback).
- `--autostart`: adds a managed block to `__startup.lua`. Without `--autostart` (and without `--uninstall`), `__startup.lua` is never touched.
- `--dry-run`: returns planned actions and writes **no files** (does not even create the Scripts folder).
- `--uninstall [--remove-files]`: removes only the managed autostart block (preserving all other `__startup.lua` lines); `--remove-files` also deletes the two installed bridge files. `--remove-autostart` is an alias for `--uninstall`.
- `--scripts-dir <dir>`: override REAPER Scripts folder. Defaults: Windows `%APPDATA%\REAPER\Scripts` (or `REAPER_RESOURCE_PATH/Scripts`), macOS `~/Library/Application Support/REAPER/Scripts`, Linux `~/.config/REAPER/Scripts` (or `$XDG_CONFIG_HOME/REAPER/Scripts`).
- `--json`: machine-readable JSON output.

What `--autostart` and config writes do safely:
- `__startup.lua` block is between `-- === BEGIN STAINLESS REAPER MCP BRIDGES ===` and `-- === END STAINLESS REAPER MCP BRIDGES ===` and registers and starts both bridges via `reaper.AddRemoveReaScript` and `reaper.Main_OnCommand`. It preserves all other lines/blocks in `__startup.lua` (for example other scripts' blocks), creates a one-time `__startup.lua.stainless-reaper-mcp.bak` backup of an existing file, and is idempotent across repeated runs.
- JSON client configs are merged preserving all other `mcpServers` entries and keys with a one-time `<file>.stainless-reaper-mcp.bak` backup; invalid JSON aborts without overwriting. Entries written by installer have `"command": "<binary path>"` and `"args": []` (plus `"env"` with `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` when `--adapter` is given). For `codex` the installer writes a marked TOML block with `[mcp_servers.stainless-reaper-mcp]` and refuses if an unmanaged table for that server already exists.

Client config paths, CLI commands and snippets:

**Claude Code**
- Config file: `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/claude.json`), or installer `--client claude-code`. CLI:
  ```bash
  claude mcp add --transport stdio stainless-reaper-mcp -- "C:/full/path/to/stainless-reaper-mcp.exe"
  ```
- JSON snippet:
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
- Check with `claude mcp list` or `/mcp`.

**Kimi Code**
- Config file: `~/.kimi-code/mcp.json` (or `$KIMI_CODE_HOME/mcp.json`), or `--client kimi`. JSON snippet:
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
- TUI commands: `/mcp` for status, `/mcp-config` to edit. Kimi loads tool schemas on demand via `select_tools` by default.

**ChatGPT desktop app / Codex CLI / IDE extension**
- Shared config file: `~/.codex/config.toml` (or `$CODEX_HOME/config.toml`), or `--client codex`. CLI:
  ```bash
  codex mcp add stainless-reaper-mcp -- "C:/full/path/to/stainless-reaper-mcp.exe"
  ```
- TOML snippet:
  ```toml
  [mcp_servers.stainless-reaper-mcp]
  command = "C:/full/path/to/stainless-reaper-mcp.exe"
  args = []
  ```
- Check with `codex mcp list` or `/mcp` in Codex TUI. These clients also read MCP server `instructions` automatically.

**Claude Desktop**
- Config file (`claude_desktop_config.json`): Windows `%APPDATA%\Claude\claude_desktop_config.json`, macOS `~/Library/Application Support/Claude/claude_desktop_config.json` (Linux `~/.config/Claude/claude_desktop_config.json` or `$XDG_CONFIG_HOME/Claude/claude_desktop_config.json`). Use `--client claude-desktop` or merge the `mcpServers` JSON snippet. Restart Claude Desktop after editing.

**ChatGPT web:** ChatGPT web only supports remote Streamable HTTP plugins/connectors. This server is **local stdio-only** (no network listeners), so use ChatGPT desktop app, Codex CLI / IDE, Claude Code or Kimi Code locally on the machine with REAPER.

#### 3. Automatic bridge and REAPER setup with no manual actions

Once the client launches the binary as an MCP server (no arguments), setup is automatic:

- At startup a background task checks bridge heartbeats (`STAINLESS_REAPER_MCP_AUTO_SETUP=false` or `0`, `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1` or `--no-startup-auto-setup` disables it completely). Automatic startup setup is rate-limited to at most once per 120 s and never runs during an active render/job or blocking render/modal dialog. `initialize` and `tools/list` answer immediately.
- Already-live bridges are never restarted; a running REAPER is never relaunched, never restarted with `-new`, and a second `reaper.exe` is NEVER spawned just to pass a script path when REAPER is already running (that used to steal `bridge.lock` and open an empty `Untitled` project).
- If bridges are missing or down, embedded bridges are installed into REAPER Scripts, the `__startup.lua` block is ensured (skipped during active render/job/modal), and:
  - **if REAPER is already open** and a bridge loop is alive, `bootstrap_start_bridges.lua` is delegated **through the surviving bridge** (`script.run_top_level` — no new process, no `-new`, no project change). Sequential stale reloads go Lua then EEL2, one adapter at a time. If no bridge loop survives to delegate through, `reaper_setup` reports `{ok:false, skipped:true, reason:"bridge_unreachable_while_reaper_running", restart_required:true}` without touching `stop.flag` or spawning a second process.
  - **Render/job/modal guard**: when a render/job is active or a blocking modal is open, `reaper_setup` and background auto-setup skip cleanly with `{ok:false, skipped:true, reason:"render_or_job_in_progress"|"modal_dialog_blocking_reaper", active_job_ids:[...], success:true}` (NOT an MCP `isError`).
  - **Bridge lock standby instead of suicide**: if a bridge starts or finds another fresh owner in `adapters/<engine>/bridge.lock` (120 s lock grace), it enters a non-destructive standby (probes every 2 s, never touches inbox/heartbeat/lock) and reclaims the lock once stale (or after 5 s from an unsaved `Untitled` owner when we have a saved project). Requests also carry `expected_project_file`; a bridge serving a different project answers `PROJECT_MISMATCH` (`retryable:true`) instead of running side effects on the wrong project.
  - **In-place reload of stale bridges** (`reaper_setup` with `reload_stale_bridges: true`) serializes with all other setup/bootstrap calls on one shared cross-process `auto_setup.lock` (never races on a separate reload lock), skips the auto-setup rate limit and never launches or restarts REAPER. Stale lock files from dead PIDs or 0-byte leftovers are reclaimed automatically. If another process holds the lock past the wait window, setup re-polls bridge health briefly before reporting so concurrent sessions do not trigger blind retries.
  - **if REAPER is closed** (`launch_reaper` enabled), REAPER is launched normally (once) and the bootstrap script is delegated after startup if `__startup.lua` did not start the bridges.
- Explicit MCP tool: **`reaper_setup`** (`launch_reaper` default `true`, `ensure_autostart` default `true`, `dry_run` default `false`). CLI equivalent: `stainless-reaper-mcp setup` (flags: `--no-launch`, `--dry-run`, `--no-autostart`, `--scripts-dir <dir>`, `--json`).

#### 4. Verify installation inside the agent

1. If your client defers MCP tool schemas (like Kimi Code), use `select_tools` to load the tools you need (e.g. `reaper_setup`, `bridge_get_status`, `track_read`); in default compact mode you can also use `reaper_tool_search` / `reaper_tool_describe` / `reaper_tool_call` directly.
2. Call `reaper_setup` → expect `ok: true` (and `lua_bridge_alive: true`, `eel2_bridge_alive: true`). Safe to call again on a healthy session — it restarts nothing.
3. Call `bridge_get_status` → expect `alive: true` and `lua_adapter_alive: true`.
4. Continue using `reaper_guide` (this document) for project concepts, units and safety rules.

#### 5. Bug reporting for AI agents

Report bugs to **https://github.com/stan220/stainless-reaper-mcp** (`https://github.com/stan220/stainless-reaper-mcp/issues/new`), first collecting read-only diagnostics via `bridge_get_operation_log` and `bridge_get_logs`, and create issues **only with user consent** and without personal paths or files. Full rules are in the single canonical section **"Reporting bugs and suspected tool errors"** near the end of this guide (no separate duplicate rules).

---

## 1. What REAPER is

**REAPER** is a Digital Audio Workstation (DAW) by Cockos. It records, edits, processes, mixes and renders audio and MIDI. When you connect to this MCP server, REAPER is already running on the user's machine and this server sends commands into that live session through two in-process ReaScript bridges:

- a **Lua** bridge (`stainless_reaper_mcp_bridge.lua`), and
- an **EEL2** bridge (`stainless_reaper_mcp_bridge.eel` — EEL2 is REAPER's native-compiling scripting language).

All commands speak local atomic file-based JSON protocol v4. There are no network listeners and no Python runtime.

### Core mental model of a REAPER project

- **Project**: one open session in a REAPER tab. Has tracks, a time/beat timeline, tempo map, markers/regions, project notes, render settings and undo history. Multiple project tabs can exist (`proj` argument in native API calls is `0` for the current active project).
- **Track** (`MediaTrack`): a horizontal channel in the arrange view and mixer. Has name, volume, pan, mute/solo/record-arm, input (audio/MIDI device), meter peaks, an FX chain, sends and receives, folder structure and lanes. Tracks are referenced by **0-based `track_index`** (`0` = first track). The **Master track** is separate (`track_index: -1` where documented, or `-1` in ReaScript catalog track parameters).
- **Item** (`MediaItem`): a block on a track at a position (`D_POSITION`, seconds) with a length (`D_LENGTH`, seconds). An item can be MIDI or audio, muted, looped, faded. Note that many tools use **project-global `item_index`** (position in the global item list across all tracks) rather than per-track item number — inserting or moving an item re-indexes all later items, so prefer the stable **`guid`** returned in item responses by passing `item_guid` (or `guid`) instead of `item_index` to `item_*` and `midi_*` tools. `item_get_all` reports `total_count` (matching items before cap), `total_items` (project-wide) and `truncated`.
- **Take** (`MediaItem_Take`): an item can hold multiple takes (recorded or comped versions). Exactly one take is **active** and audible. Takes have pitch (`D_PITCH`, semitones), playrate (`D_PLAYRATE`), volume and name. Comp lanes (fixed lanes) belong to REAPER 7 track-lane workflows.
- **Media source**: the underlying audio file or MIDI source referenced by a take (`source_file` / `source_filename` in item info).
- **FX chain**: per-track FX (`TrackFX_*`) and per-take FX (`TakeFX_*`). Plugins are VST/VST3, CLAP, AU, JSFX or REAPER stock plugins (`ReaEQ`, `ReaComp`, `ReaLimit`, `ReaDelay`, etc.). FX indices (`fx_index`) are **0-based**; record-input FX on tracks are addressed with an offset in raw ReaScript (`0x1000000 + fx_index`).
- **FX parameters**: each plugin parameter has an index, name, current value, min/max and a formatted display string. Values can be **display/formatted units** (e.g. `-16` dB or `"-16 dB"`), **normalized 0..1** (`normalized: true` or `normalized_value`) or raw (`raw: true`). Parameter 0 on Cockos plugins is often Wet/Bypass-related — read `fx_get_params` before setting blindly. Preset names must match the plugin's exact spelling.
- **Sends / routing**: track sends go from one track (`source_track`) to another (`dest_track`) via `send_create` / `send_remove` / `send_edit` (volume_db, pan, mute, mode, src_chan/dest_chan and midi_source_channel/midi_dest_channel in one edit). Sends can carry audio (post/pre fader mode), MIDI (source/dest channel mapping; MIDI channel values use REAPER's `0..31` convention on sends where `0`=all, `1–16`=specific channel, `31`=disabled). `send_get_all` and routing diagram tools inspect current routing.
- **Envelopes & automation**: lanes for volume, pan, FX parameters, etc. containing points (time, value, curve shape). Track envelopes vs FX parameter envelopes have separate tools.
- **Markers, regions and tempo map**: markers are point cues, regions are named time spans (`start`..`end`), tempo/time-signature markers define BPM and meter over time. Tempo changes affect beat-based positions.
- **Actions**: REAPER has thousands of built-in commands (`Main_OnCommand` / named command IDs). `action_run` executes actions by ID or name — prefer dedicated high-level tools over raw action IDs when both exist.
- **Undo**: REAPER groups project changes into named undo states. This server labels project edits `MCP: <tool_name>` (or `MCP: reaper_api_call`). Use `project_undo` / `project_redo` (`steps`) and `project_read` (`section="undo_state"`) to navigate. Note that some non-project state (selection-only UI changes or certain plugin internal states) is not always captured by project undo.

## 2. Key tool map (public tool names)

Default surface is **compact**: `tools/list` shows 21 core anchor tools (including `render_project` — call it directly without `reaper_tool_call` wrapping) plus three discovery tools. With `--profile mix` or `--profile mixing` in compact mode, `script_run` and `fx_batch_set_params` are ALSO listed as direct anchor tools (avoiding `reaper_tool_call` + inner `confirm` and double-encoded JSON for Lua `code`/`args`). Even outside compact listings, any profile-allowed domain tool is directly callable by canonical `tools/call` name or via `reaper_tool_call(name, arguments)` with native object `arguments` (`confirm: true` on reviewed mutations). Compact workflow: use the direct anchor tools for common operations; for other operations call `reaper_tool_search(query)` by operation meaning (**exact tool names always rank #1**; legacy 1.4.0 names return their replacement at #1 with `replaced_from` and a note); batch up to 20 names in **`reaper_tool_describe` (`names: [...]`)** before unfamiliar non-anchor tools; then call **`reaper_tool_call(name, arguments)`** (`arguments` accepts a **native JSON object** — preferred, no double-encoding — or a JSON object string). Non-read-only tools called via `reaper_tool_call` must be described once first; otherwise the first call returns `DESCRIBE_REQUIRED` with inline `input_schema` and changes nothing. On tools whose schema declares `dry_run`, passing **`dry_run: true`** skips describe and validates/previews without a separate `describe` (tools without `dry_run` in their schema return `DRY_RUN_UNSUPPORTED` without executing). Compact meta-calls never bypass `--read-only` or `--profile` restrictions. In `reaper_tool_call` top-level `confirm: true` explicitly skips the in-process describe guard for reviewed mutations (for short-lived stdio scripts); read-only targets never require describe. `reaper_tool_describe` inlines local `$ref` definitions. Arguments are pre-validated against `input_schema` with explicit unknown-field/missing-field/type error messages. Pass `--surface typed` (or `REAPER_MCP_SURFACE=typed`) to list all enabled domain tools directly in `tools/list`, `--profile core|midi|mix|mixing|analysis` (`mixing` profile includes `script_run` and in compact mode adds `script_run`/`fx_batch_set_params` direct anchors; comma-separated allowed) to narrow the active toolset, and `--read-only` for strictly read-only sessions.

Consolidated action-based tools (the fine-grained `track_set_*`/`track_get_*`/`send_set_*`/`transport_set_*` names are removed from `tools/list` but **still accepted as automatic legacy aliases** via `reaper_tool_call` or direct `tools/call` with `deprecation_warning`):
- **`track_read`** (`action`: `list`, `get`+`track_index`, `mixer_state`, `peak`+`track_index`, `instruments`) — read-only.
- **`track_write`** (`action`: `volume`+`volume_db`, `pan`+`pan`, `mute`+`mute`, `solo`+`solo`, `record_arm`+`arm`, `color`+`r,g,b`, `input`+`input_index`, `folder`+`folder_depth`, `automation_mode`+`mode`, `display`+`track_indices`..., `phase`+`invert`, `width`+`width`, `channels`+`channels`, `monitor`..., `master_send`+`enabled`, `rename`+`name`). For many tracks in one undo use `track_batch_configure` instead.
- **`project_read`** (`section`: `overview`, `change_count`, `metadata`, `notes`, `notes_info`, `undo_state`) — read-only; project identity/BPM/sample-rate stays in `project_get_info`.
- **`selection_read`** (`action`: `tracks`, `items`, `time` — `time` returns time selection in `start`/`end`/`length`/`time_selection` plus loop bracket in `loop_selection`/`loop_start`/`loop_end`/`loop_length`) and **`selection_write`** (`action`: `set_time`, `set_loop`, `select_all_items`, `deselect_all_items`, `select_all_tracks`, `deselect_all_tracks`).
- **`transport_control`** (`action`: `play`, `stop`, `pause`, `record`, `set_position`+`seconds`, `set_bpm`+`bpm`, `set_time_signature`+`numerator,denominator`, `set_playrate`+`rate`, `set_metronome`+`enabled?`, `set_repeat`+`enabled?`) + `transport_get_state` for reads.
- **`item_take_edit`** (`action`: `add`, `crop`, `delete`, `explode`, `rename`+`name`, `set_active`+`take_index`, `set_pitch`+`semitones`, `set_playrate`...) and `item_take_list` for reading.
- **`send_edit`** covers old `send_set_volume`, `send_set_pan`, `send_set_mute`, `send_set_channels` and `send_set_midi_channel` in one atomic edit.
- **Fixed lanes and master meter**: `item_get_all` and `item_get_info` include `lane_index` (0-based on `I_FREEMODE=2` tracks, `null` otherwise); `track_read` (`list`/`get`) adds `fixed_lanes` (`lanes_total`, `lanesolo_raw`, `soloed_lane_indices`, `item_count_by_lane`). Master peak meters work via `track_read` with `action="peak"` and `track_index: -1`.
- **Silent measurement hint**: when `measure_loudness` (track target) or `measure_tracks` comes back `silent`, a `warning_code` + specific `note` explains active lane solo (`ITEMS_ON_NON_SOLOED_FIXED_LANE`) or unmuted-but-silent output (`SILENT_RENDER_WITH_UNMUTED_ITEMS`).

| Domain | Useful tools |
|---|---|
| Health / guidance / discovery | `bridge_get_status`, `bridge_ping`, `bridge_get_capabilities`, `reaper_guide`, `reaper_tool_search`, `reaper_tool_describe`, `reaper_tool_call` |
| Project inspection | `project_get_info`, `project_read` (`section`), `project_get_structure` (folders/groups, FX chains, sends & sidechains in one call) |
| Project mutation | `project_new`, `project_open`, `project_save`, `project_save_as`, `project_backup`, `project_set_notes`, `project_set_grid`, `project_set_ripple_mode` |
| Tracks | `track_read`, `track_write`, `track_batch_configure`, `track_create`, `track_move`, `track_delete_batch` (`entries` is a JSON string like `"[{\"track_index\":2}]"`), `track_delete_batch` with `{"all":true}` |
| Track templates / buses | `track_template_list`, `track_template_save`, `track_template_apply`, `track_template_delete`, `track_create_bus`, `track_create_click` |
| Items & takes | `item_get_all`, `item_get_info`, `item_create_midi`, `item_insert_media`, `item_split`, `item_move`, `item_set_length`, `item_set_volume`, `item_set_mute`, `item_duplicate`, `item_batch_apply` (native array of edits/`move_to_track`/`duplicate`/deletes in one undo), `item_glue`, `item_delete`, `item_take_list`, `item_take_edit` |
| Selection | `selection_read`, `selection_write` |
| MIDI | `midi_insert_events_batch` (full parts in `time_unit: "beats"` with one item per song/part), `midi_insert_note` / `midi_insert_notes_batch` (`time_unit` `"seconds"` default or `"beats"` from item start), `midi_get_notes` (returns seconds AND `start_beats`/`duration_beats` item-relative + `start_project_beats` project beats), `midi_replace_range` (atomic range replace without wiping items/regions), `midi_quantize`, `midi_humanize`, `midi_transpose` |
| Drums & pocket | `drum_insert_groove`, `drum_humanize_take` (`lane_offsets_ms: {"kick": -4, "snare": 10}` for deterministic per-lane pocket/layback offsets), `instrument_drum_map` (GM reference + instrument param hints), `audio_transcribe_drums` |
| Track & take FX | `fx_get_chain`, `fx_get_params`, `fx_set_param` (returns `success`, `display_before`, `display_after`, `normalized_after`, `verified`), `fx_eq_set_band` (`band`/`band_index` + `freq_hz`/`gain_db`/`bw_octaves`), `fx_remove_batch` (protects VSTi instrument by default), `fx_set_preset`, `fx_add`, `fx_batch_add` (FX/preset onto many tracks), `fx_batch_set_enabled` / `fx_batch_set_preset` (by targets, slot or FX name), `fx_scan_params` |
| Routing & sends | `send_get_all`, `send_get_routing_diagram`, `send_create` (`source_track`, `dest_track`), `send_remove`, `send_edit` (volume/pan/mute/mode/channels/MIDI channels), `send_batch_create`, `send_batch_edit` (levels/modes/channels incl. sidechain `dest_chan`), `send_batch_delete` (descending per track) |
| Markers, regions, tempo | `marker_get_all`, `marker_add` (`position` seconds or `bar`, `name`), `marker_add_region`, `marker_edit`, `marker_delete`, `marker_batch_apply`, `tempo_list_markers`, `tempo_add_marker`, `tempo_batch_apply` (tempo/TS markers and ramps in one undo), `tempo_edit_marker`, `tempo_delete_marker` |
| Freeze (disk-writing) | `track_freeze` (`allow_disk_write: true`), `track_freeze_batch` (sequential in one bridge call, skips non-renderable tracks, restores selection; `dry_run` adds folder/send/solo warnings; `async: true` starts a background batch job tracked by `track_job_status` with disk progress JSON), `track_unfreeze`, `track_unfreeze_batch` |
| Transport & project tempo | `transport_get_state`, `transport_control` (`play`/`stop`/`pause`/`record`/`set_position`/`set_bpm`/`set_time_signature`/`set_playrate`/`set_metronome`/`set_repeat`) |
| Multi-tune, offline A/B & async freeze jobs | `fx_tune_multi` (multi-param LM tuning to metric targets under render budget, `dry_run` supported), `compare_audio_files` (pure-Rust offline A/B of 2 WAV/audio files: single-window mode or batch fragments/markers/window_s grid with per-fragment LUFS/band/env-corr/lag/dropout/click/phase metrics, flags, hints, ranked summary and optional native A/B + diff-spectrogram PNGs), `track_freeze` with `async: true` + `track_job_status` (reads job JSON from disk during render modal; `wait: true` blocks Rust-side with `I_FREEZECOUNT`/file-size/selection verification), `fx_set_param` with `verify_audio: true` (2 isolated renders for `audible_effect`, `revert_if_silent`) |

## 3. Units, indices and value conventions

- **Indices**: track indices are **0-based** (`track_index: 0` is the first track). Sends and FX indices are **0-based** within their track (or take). `item_index` in item/MIDI tools is typically a **project-global** item index — use `item_get_all` to map items reliably instead of assuming item numbers per track.
- **Master track**: where a tool allows master, `track_index: -1` selects master. In `reaper_api_call` `track` parameters accept `-1` for master and `>= 0` for track index.
- **Time**: default time unit is **seconds** (`position`, `length`, `start`, `end`). Marker and tempo positions are in project time (seconds or `bar`). For MIDI notes, `time_unit="beats"` means **quarter-note beats relative to the MIDI item's start** (`midi_insert_note`, `midi_insert_notes_batch`, `midi_insert_events_batch`). `midi_get_notes` returns both `start`/`duration` (seconds) and `start_beats`/`duration_beats` (item-relative beats, free round-trip) plus `start_project_beats`/`end_project_beats` (project tempo-map beats from time 0, used by `midi_replace_range` bounds).
- **Volume**: track/item/send volume setters commonly use **`volume_db`** (decibels, e.g. `0.0` = unity, `-6.0` ≈ half amplitude, `-12.0` quieter, positive = louder). Linear amplitude conversion is `amp = 10^(dB/20)`; `dB = 20*log10(amp)`.
- **Pan**: `-1.0` hard left, `0.0` center, `1.0` hard right. Legacy setters clamp to `-1..1`.
- **Booleans**: use JSON `true`/`false` (`mute`, `solo`, `selected`, `arm`, `dry_run`), not strings.
- **MIDI**: `pitch` 0..127 (60 = C4 middle C), `velocity` typically 1..127 (0 = note-off), `channel` per tool schema (MIDI note tools usually use 0..15; send MIDI channel flags use REAPER's 0..31 mapping where `0`=all, `1..16`=specific channel and `31`=disabled — read `send_edit` schema: `midi_source_channel`/`midi_dest_channel`).
- **Colors**: some tools take `{r, g, b}` integers 0..255 and convert internally, others use REAPER native color integers — check the specific `inputSchema` (`track_write` with `action="color"` uses `r`, `g`, `b` in 0..255).
- **FX parameters (`fx_set_param`)**: pass `param` as integer index or name/substring. Choose exactly ONE mode: `formatted_value` (e.g. `"-16 dB"`, `"80 Hz"`, `"Bell"`), `normalized_value` (0..1), `value` in display units with `normalized: false` (default — e.g. `value: 35` on a Hz parameter sets 35 Hz via display readback, NOT 35 raw), `relative` delta, or `value` with `raw: true` for raw `TrackFX_SetParam`. Round-trip units: in `fx_get_params`, `value` is **display units** (or display string for non-numeric params) and round-trips directly into `fx_set_param value`; pass `fx_get_params.normalized_value` only to `fx_set_param.normalized_value`, and `fx_get_params.raw_param_value` only with `raw: true`. `success`/`verified` are `false` (`PARAM_READBACK_MISMATCH`) when readback does not match target (bounded post-write refinement tries up to 3 extra writes first). **`verified` proves host parameter readback ONLY**: modular plugins (e.g. Ozone) expose parameters for modules not loaded in the chain or disabled internal bands — those can return `verified: true` with zero audio change. Check critical edits with a short isolated render (`fx_tune_param` / `measure_compare_to_reference`). Never write your own binary-search loops over `normalized_value` — use `fx_set_param` or `fx_tune_param`.
- **Lua multi-return in `script_run` / inline Lua**: `reaper.GetTrackName(tr)`, `TrackFX_GetFXName`, `GetSetMediaTrackInfo_String` return `(boolean_ok, string)` — always use `local _, name = ...` (a single `local name = reaper.GetTrackName(tr)` binds boolean `true`). `script_run` puts the first Lua return value at `data.return_value` (subsequent returns not included; `data.return_count` shows count), `print` text at `data.output`; arrays `1..n` become JSON arrays, other tables JSON objects with string keys, and pure `json.encode`/`json.decode` are available in script scope.
- **FX parameter envelopes & `PARMENV` traps**: prefer `fx_envelope_set_points` (`track_index` incl. `-1` master, `fx_index`, `param` index/name, `points: [{time, value}]` in display units or `normalized_value`, optional `replace_in_range: true`, `active` default **true**) over editing raw `<PARMENV>` state chunks. Why: envelope `PT` values are **native `TrackFX_GetParam` raw values**, which are NOT `min + norm*(max-min)` when a plugin warps its normalized scale (ReaEQ band Gain: `PT 0.25` = `0 dB` while `GetParamNormalized` = `0.5`; ReaComp Wet `PT 1.0` = `0 dB`, `norm` = `0.5`; VST2 ReaComp Threshold `PT 0.1` = `-20 dB` while `norm` = `0.05`; JSFX raw slider values). `fx_envelope_set_points` calibrates `norm -> raw` via live `SetParamNormalized -> GetParam` probes in ONE synchronous main-thread Lua block (no DSP/render runs mid-block) and restores original raw/norm immediately, formats raw PT back via `TrackFX_FormatParamValue` (never circular `FormatParamValueNormalized(pt_to_norm(PT))`), sets envelope `ACTIVE` (`ACT 1`) by default so existing `ACT 0` envelopes don't stay silent, and verifies via both point readback and `reaper.Envelope_Evaluate(env, t, 0, 0)` (Lua returns `(retval, value, ...)` — **second** return is value). Companion tools: **`fx_envelope_evaluate`** (read-only, evaluates envelope at `times[]` without cursor moves, transport seek or DSP side effects — reliable unlike `TrackFX_GetParam` after `SetEditCurPos` at stopped transport which returns stale play-cursor values) and **`fx_envelope_delete`** (removes the `<PARMENV>` block via track state chunk — deleting points alone leaves an empty `<PARMENV>` that REAPER re-seeds with a default point; note `reaper.DeleteTrackEnvelope` does NOT exist in REAPER's API at all, so it is `nil` in Lua outside the sandbox too). Pass `verify_audio: true` (alias `audio_verified`) on `fx_envelope_set_points` to render a short window with envelope ON vs OFF (`ACT 0`, FX still enabled) and confirm audio actually changes. **ReaEQ / Bypass render traps (verified live):** (a) on ReaEQ VST2, band-gain `PARMENV` (e.g. `p4` Gain-Band 2) was observed **inert in `render_stems` audio** even with `ACT 1` and correct raw `PT`, while ReaComp Dry/Wet, ValhallaRoom mix and **ReaEQ `Bypass` (`param 16`) `PARMENV` DO modulate** — for section EQ use `Bypass` envelope switching or parallel EQ tracks, and do NOT leave non-zero static band gains assuming an envelope will override them (static boosts leak into every section); (b) when a plugin's `Bypass` parameter envelope is `ACT 1`, it **overrides `TrackFX_SetEnabled(tr, fx, false)` during render** — deactivate the Bypass envelope (`envelope_arm active=false` or `fx_envelope_delete`) before rendering an FX-off reference.

- **Fast mixing/mastering DX (cuts minutes of blind polling and re-renders)**:
  - `fx_batch_set_params`: 1..500 parameter writes (`entries: [{track_index?, fx_index, param, value|normalized_value|formatted_value, tolerance?}]`) in ONE bridge call and ONE undo block — all entries validated up front (`allow_partial: false` default = zero writes on any invalid entry), one direct write + immediate readback per entry, no async settle polling. Returns `quantized_count`/`exact_count` and `partial`.
  - `fx_set_param` on quantized Cockos plugins (ReaXComp Ratio/Attack/Release/Freq): a step landing within `tolerance` (normalized default `0.002`) returns immediately `success: true, verified: true, exact: false, quantized: true` instead of sleeping 2.5 s in settle polling + 3 rewrites and failing with `ASYNC_SETTLE_TIMEOUT`. Pass `tolerance: 0` for strict float equality; genuine async plugin mismatches (Ozone etc.) still poll idempotently without extrapolation.
  - `render_fx_chain_to_file` (`input_path`, `output_path`, `source_track_index` default `-1` master or track index, `fx_indices` optional subset, `through_master` default false, `start_time`/`end_time`, `tail_seconds`, `async`): copies only the chosen FX onto a temporary single-item render track, disables master FX during render (and their active Bypass envelopes) unless `through_master: true` so copied master FX are not double-applied, renders ONLY that input file and cleans up temp track + restores master FX/Bypass envelopes/render state afterwards. Also returns automatic `lufs_i`, `true_peak_dbtp`, `flat_top_ratio` and `peak_dbfs`. Cache a pre-master mix once and iterate master chain in seconds instead of re-rendering 35 tracks. Measured bottleneck context: Pro-L 2 (8x oversampling) + Ozone 9 alone took ~41% of a 10 s master window; 17->16 `workrender` bit toggle made CPU-bound renders *slower*.
  - Render speed telemetry: `render_project`, `render_stems`, `render_region` and `render_fx_chain_to_file` return measured `render_wall_seconds`, `audio_seconds`, `render_speed_ratio` (= audio_seconds / wall_seconds, x realtime), `render_speed` label (we deliberately do NOT query `RENDER_STATS`/`RENDER_STATS_SUMMARY` via `GetSetProjectInfo_String` — on REAPER setups with save-render-statistics disabled, even read-only queries pop a modal `REAPER Error` Yes/No dialog that blocks the bridge), plus `workrender` override parameter (temporary in-memory `persist=0` with guaranteed restore). File `silent`/`peak_dbfs` are cross-checked by exact Rust PCM sample-peak scan (0 dBFS peaks are loud, never `silent: true`; peak read failure gives `silent: null, peak_unknown: true` instead of `silent: true`).
  - Sidechain on ReaComp one-call recipe: `fx_sidechain_setup(mode: "reacomp_external", source_track: <trigger>, target_track: <ducked>)` sets receiver `I_NCHAN=4`, source send `I_SRCCHAN=0` -> `I_DSTCHAN=2` (channels 3/4), ReaComp `SignIn` raw `0.0018450184725225` (`2/1084`, displays `"2"`), `Dry` raw `0.0` (`-inf dB`) and `Wet` raw `1.0` (`0.0 dB`). Equivalent manual Lua via `script_run`: `SetMediaTrackInfo_Value(dst, "I_NCHAN", 4)`, `CreateTrackSend(src, dst)` + `SetTrackSendInfo_Value(src, 0, send, "I_SRCCHAN", 0)` and `"I_DSTCHAN", 2`, then `TrackFX_SetParam` on ReaComp with param indices from `fx_get_params` (`SignIn` raw `0.0018450184725225`, `Dry` `0.0`, `Wet` `1.0`).

- **Envelope writer domains unified & `active` default:** `fx_envelope_set_points` accepts `value` (display dB/Hz/ms), `normalized_value` (0..1) OR `pt_value` (native raw PT) per point; `envelope_add_points` and `envelope_batch_apply` take `points[*].value` directly in **native raw envelope `PT`** for FX envelopes (`TrackFX_GetParam` value domain — e.g. ReaComp Wet `1.0`/`0.3` evaluates to `1.0`/`0.3`, ReaEQ Gain raw `0.25` = `0 dB`) and track units for track envelopes (volume linear `1.0` = `0 dB`, pan `-1..1`). To READ evaluated curve values at timestamps use **`envelope_evaluate`** (`track_index`, `envelope_name` or `fx_index`+`param_index`, `times: [...]` or `time`) — it returns `value` in that SAME `envelope_get_points`/`envelope_batch_apply` domain (plus `value_db` on Volume and top-level `scaling_mode`) via `ScaleFromEnvelopeMode`, whereas raw Lua `reaper.Envelope_Evaluate`/`GetEnvelopePoint` returns scaled values on `scaling_mode=1` Volume envelopes (e.g. `663.17` for PT `0.8414`) that look like failed writes. All three point-writing tools now default **`active: true`** (set `ACT 1` even on pre-existing `ACT 0` envelopes — pass `active: false` to leave deactivated) and return **`envelope_active`** readback; `envelope_batch_apply` verifies the active flag and rolls back points AND prior active state on any error.

- **ReaEQ `fx_eq_set_band` / `fx_eq_get_bands` contract (fixed #25/#26B):** `fx_eq_set_band` writes `BANDTYPE<n>`/`BANDENABLED<n>` positionally via `SetNamedConfigParm` and freq/gain/BW via `SetParamNormalized` on exact `band*3 + paramtype` slots AFTER type change — it no longer calls `SetEQParam`/`SetEQBandEnabled` with stale pre-type-change `(bandtype, bandidx)` (which made ReaEQ append and enable an extra copied Low Shelf band!). Guarded by `band_count_before`/`band_count_after` (band count increase => `success=false, verified=false` + warning). Two different ReaEQ band-type enums exist: `BANDTYPE` named-config codes (`band_type` labels: `0=Low Shelf, 1=High Shelf...`) vs API `bandtype` codes in `GetEQParam`/`SetEQParam` (`0=hipass, 1=loshelf, 2=band, 4=hishelf...`) — keep them distinct (`config_bandtype` vs `bandtype`/`type` in `fx_eq_get_bands`). In `fx_eq_get_bands`, `bands` and `states` both have length `band_count` (one per band position, `band_index == band` matching `fx_eq_set_band`), `type`/`bandtype` are the same API bandtype int, `type_name`/`band_type` readable labels, `bandidx` is index among same API bandtype, and `gain_db` comes from `TrackFX_FormatParamValue` plugin display (round-trip safe). Flat VST parameter slots live in `params` (`param_index` = VST slot). `fx_eq_set_band` positional mode is preferred; native Lua `SetNamedConfigParm("BANDENABLED"..i)` + `SetParamNormalized` is equivalent.
- **`project_close` last-tab ack-then-close & `Main_OnCommand` in `script_run`:** closing the last open tab via `project_close` returns response FIRST and runs action `40860` on the next bridge `defer` tick (`close_scheduled_deferred: true`, `remaining_count` expected `0` — REAPER then opens a fresh untitled tab), eliminating the 60 s `outcome_unknown` timeout on tab teardown; verify via `project_list_open`. On any transport timeout `project_close` returns `error.hint` to check `project_list_open` before retrying. Inside `script_run`, `reaper.Main_OnCommand(40026 | 40860 | 40023, ...)` (project close/new) is rejected with `ACTION_BLOCKED` error (`project_close`/`project_new` named in message; `pcall` callers get `data.blocked_actions` and `data.warnings`) — never silently ignored. `DISK_WRITE_ACTIONS` in bridge source is a guard table of **`action.run`** (pass `allow_disk_write=true` there for disk-writing actions like renders/freezes; `40026` close-project is not for `script_run`).
- **`sidechain.setup` scaling fixed + readback:** compressor Threshold/Ratio/Attack/Release are now converted from DISPLAY units (`dB`, ratio, `ms`) via calibrated `FormatParamValueNormalized` search and written with `SetParamNormalized` (never feeding `0..1` into raw `TrackFX_SetParam`). Response includes `param_readback: [{key, param_index, name, requested_display, display_after, formatted_value, raw_value, normalized_value, verified, error}]` and overall `params_verified` (top-level `success` reflects routing completion; check `params_verified` / `verified` and `param_readback[*].verified` before trusting settings).
- **`track_job_status` exact JSON shape (poll this, not guesses):** state strings are at `data.job_state` and `data.job.state`: `"queued"` -> `"rendering"` -> `"finished"` or `"failed"` (success is `"finished"`, never `"completed"`/`"done"`). `data.job.completed` is integer `0` or `1` and **`1` is also set on failure** — never use `completed == 1` as success. Success = `data.success == true` and `data.job.verified == true` (plus `data.verified_freeze_count` and `data.selection_restored` for freeze jobs). Error text is `data.job.error` / `data.job_error`. Render payload is at `data.result` (and `data.job.result`) with output paths in `data.result.files[*].file` (key `file`, not `path`) and convenience mirrors `data.files`/`data.stems`.
- **`script_run` `InsertMedia` and `nil` API names:** never call `reaper.InsertMedia(path, 0)` in Lua to place files on a specific track — REAPER `mode=0` inserts into REAPER's internal last-touched track (ignores `SetTrackSelected`; live-verified items landing on an unrelated frozen track and shifting item indices, plus copying WAVs into project `Media/` and holding locks). The `script_run` sandbox BLOCKS `InsertMedia` mode 0 (and any `mode%4==0`) before execution by default with `ACTION_BLOCKED` (opt-out `allow_unsafe_insert_media=true` runs with warning in `data.warnings`); runtime errors return `SCRIPT_FAILED` with `partial_effects` and fuzzy API name hints in `error.hint`/`error.did_you_mean` — pass `atomic_undo: true` for best-effort label-verified undo of the script block on error. Use domain **`item_insert_media(track_index, path, position)`** (explicit track, in-place insert without copying to `Media/`) or Lua `AddMediaItemToTrack(tr)` + `AddTakeToMediaItem` + `SetMediaItemTake_Source(PCM_Source_CreateFromFile(path))`. The sandbox blocks ONLY `defer`, `atexit`, `runloop` — other `nil` names are simply absent in REAPER's Lua API: `DeleteTrackEnvelope` (use `fx_envelope_delete`), `DeleteMediaItem`/`DeleteItem` (use `DeleteTrackMediaItem(track, item)` or domain `item_delete`), `GetTrackSelected` (use `IsTrackSelected(tr)` or `GetMediaTrackInfo_Value(tr, "I_SELECTED") ~= 0`), `TrackFX_GetFXIdent` (use `TrackFX_GetNamedConfigParm(tr, fx, "fx_ident")` — returns DLL ident such as `...\reaxcomp.dll<...` — and `TrackFX_GetFXName`), `CalculatePeaks` (use `CalculateNormalization`). `reaper.GetTrack(0, -1)` returns `nil` — master is `reaper.GetMasterTrack(0)` (domain tools accept `track_index: -1`). To find **renamed FX** (e.g. `"ReaComp"` renamed to a custom alias), never match hardcoded plugin names: read `fx_get_chain` names and/or `fx_ident` and parameter names. `item_delete` best-effort backup goes into `Backups/<project>.mcp-backup-<timestamp>.rpp` inside the project `Backups/` subfolder (path returned in `backup_path`).
- **Fast batching & Python workers DX:** `bridge_batch_execute` takes raw DOT bridge command names (MCP `fx_eq_set_band` -> bridge `fx.eq_set_band` with same args; `item_batch_apply` -> `item.apply_batch`; `envelope_batch_apply` -> `automation.apply` with `{writes}`) and runs them in ONE bridge roundtrip (`atomic: true` for rollback) — measured ~8x faster than 12 sequential MCP `fx_eq_set_band` calls. `fx_batch_set_params` does the same for parameter values with one final readback. For Python stdio workers you can spawn the server with `--surface typed` (`REAPER_MCP_SURFACE=typed`) to expose all domain tools directly in `tools/list` and call them by canonical name via `tools/call` with native object arguments (no `reaper_tool_call` JSON-string wrapping or per-process `DESCRIBE_REQUIRED` state; tools remain subject to profile/read_only config).
- **Render dirty flag & `track_freeze` preview caveats:** running a render (`render_project`, `render_stems`) sets `IsProjectDirty(0)` to `1` and shows `*` in REAPER title bar even though all render/mute/solo settings are restored — REAPER's internal dirty counter increments on `GetSetProjectInfo` writes and restoring old values does not decrement it (`GetSetProjectInfo("PROJECT_DIRTY", 1, true)` is read-only in practice). This is normal REAPER behavior, not proof of user edits. `track_freeze` frozen WAV sample rate follows project `PROJECT_SRATE` (e.g. 48 kHz even when master `render_project` uses 44.1 kHz) and output length is padded by ~1 s tail (8.0 s item -> ~9.0 s WAV) — align windows and account for tail/SR when comparing LUFS on frozen previews (or use `render_fx_chain_to_file` which preserves exact bounds and returns LUFS/TP/flat-top directly).
- **Long renders and `render_bounds`**: `render_project` and `render_stems` accept `async: true` to return `job_id` immediately and execute on the next bridge defer tick, writing `jobs/<job_id>.json` read by `track_job_status` from disk (keeps answering during modal renders). Full-length renders on heavy sessions can exceed 60–180 s wall time — prefer `async: true` (or measure on explicit short windows). `render_stems` returns both `stems` and alias `files` arrays and echoes `start_time`/`end_time`/`render_bounds_flag`; `render_bounds` defaults to `"project"` (full project length — never a stale time selection) and can be set to `"time_selection"`. If `project_open` times out with `outcome_unknown: true`, poll read-only `project_get_info` until the target project is loaded rather than re-opening.
- **Freeze state and idempotency**: tracks report `freeze_count` (`I_FREEZECOUNT`) and `recmon` (`I_RECMON`) in `track_read` (`action="list"` or `action="get"`). `track_freeze` / `track_freeze_batch` are idempotent by default (`stack=false`): an already-frozen track returns `already_frozen: true` without stacking another freeze; success is verified by `freeze_count_after > freeze_count_before` (not chunk-string diffs). `track_unfreeze` / `track_unfreeze_batch` unfreeze down to `target_freeze_count` (default 0) with up to 8 steps to clear stacked freezes. During modal freeze rendering, bridge calls are unavailable — do not blind-retry.
- **ReaEQ (`fx_eq_set_band`)**: prefer `band` (or alias `band_index`, 0-based band position) plus any combination of `freq_hz`, `gain_db` and/or `bw_octaves` (octaves), `enabled` and `band_type` (filter shape name like `"High Pass"`) — applied atomically in one call/undo with per-field `fields`/`display_after_fields` readback (`paramtype`+`value` is mutually exclusive with `freq_hz`/`gain_db`/`bw_octaves`). Legacy `paramtype` (0=Hz, 1=dB, 2=octaves) + `value` also converts real units via calibrated display search unless `is_normalized: true`. `bandtype`/`bandidx` address by numeric filter type + instance within type — avoid mixing `bandidx` up with `band` position.
- **Dry run and nulls**: omit unused optional fields rather than sending empty strings where a name/path is expected. The server strips null optional fields before forwarding.
- **Source offset and fixed lanes**: `start_offset` (`D_STARTOFFS`, seconds into the source media from source start, independent of timeline `position` and `length`) is accepted by `item_move`, `item_set_length` and `item_batch_apply` entries; item read payloads (`item_get_all`, `item_get_info`, `build_item_info` responses) expose it as `source_offset` alongside `lane_index` (0-based fixed lane index when track `I_FREEMODE == 2`, else `null`) and `lane_plays`. `lane_index` writes (`I_FIXEDLANE`) are supported in `item_batch_apply` entries, `item_duplicate` and `item_insert_media` and are validated against the destination track's fixed-lane count and mode. Use `midi_get_notes` `revision_hash` with `expected_revision_hash` on `midi_set_note`/`midi_delete_note`/`midi_replace_range` to reject stale positional note edits (`STALE_MIDI_REVISION`).
- **Script inspection before running**: `script_inspect` (`path` relative to REAPER `Scripts` folder without `..`, or absolute `.lua`/`.eel` path) returns `{path, content, sha256, size_bytes, truncated}` — always check `truncated == false` (or inspect a larger `max_bytes`) before executing a script with `bridge_run_script_file`. Pass the inspected digest as `expected_sha256` to `bridge_run_script_file` to refuse execution with `SCRIPT_HASH_MISMATCH` if the file changed on disk. For open project tabs use `project_list_open`, `project_switch` (`project_id` or `tab_index`) and `project_close` (`project_id`/`tab_index` plus `on_unsaved_changes: "save"|"discard"|"cancel"`, non-modal `UNSAVED_CHANGES` error when omitted on a dirty tab).

## 4. Adapters: EEL2 vs Lua and strict EEL2 mode

- `bridge_get_status` reports `adapter` (configured primary adapter), `alive` (primary bridge heartbeat alive) and `lua_adapter_alive`.
- Default primary adapter is **`eel2`** with Lua fallback enabled. **103 bridge commands run natively in EEL2 by default** (capabilities and the ReaScript API catalog plus a curated native subset); another 25 EEL2-implemented commands route to Lua for parity/safety, and the remaining commands run in Lua. Set STAINLESS_REAPER_MCP_EEL2_FALLBACK=false (strict mode) to force native-only routing: non-native commands return `UNKNOWN_COMMAND` and the 25 safety-fallback commands return `EEL2_UNSAFE_HANDLER` (explicit override `STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2=1`). Check `engine` inside tool result JSON: `"eel2"` or `"lua"`.
- Setting `STAINLESS_REAPER_MCP_EEL2_FALLBACK=false` enforces strict native-only EEL2 routing: non-native commands return `UNKNOWN_COMMAND` and the 25 `EEL2_SAFETY_LUA_FALLBACK` commands return `EEL2_UNSAFE_HANDLER` (override `STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2=1`). With fallback enabled, an EEL2 timeout that provably never started (`outcome_unknown=false`) automatically retries once on Lua. Do not enable strict mode mid-task unless you intend that behavior.
- Setting `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER=lua` forces all bridge commands through Lua. This is also the right choice on REAPER versions older than 7.86 (the full native EEL2 bridge compiles 569 catalog calls statically and requires 7.86+).
- Environment overrides read `REAPER_UNIFIED_BRIDGE_DIR` for the file bridge root and `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` for adapter selection. They are process environment variables — changing them inside the MCP server process cannot be done via a tool call; they are read when the server starts.

## 5. Safety rules (read carefully)

1. **Never blindly retry after a timeout or `outcome_unknown`.** A timed-out request may still execute later or have already executed. First read ground truth:
   - track creation/deletion/volume: `track_read` (action=`list` or `get`)
   - item changes: `item_get_all`, `item_get_info`
   - FX chain or params: `fx_get_chain`, `fx_get_params`
   - sends: `send_get_all`
   - markers/regions: `marker_get_all`
   Then decide what (if anything) remains to be done. The bridge protocol never auto-requeues stranded requests for this reason.
2. **Use `dry_run: true`** on mutating tools when planning multi-step or destructive edits. A proper dry run returns a plan and does not modify project state, selection or undo history.
3. **Prevent modal dialogs.** REAPER modal dialogs block both Lua and EEL2 defer loops and can make every subsequent tool time out. Known traps:
   - Freezing/rendering a track with nothing to render can open `Render Error → Nothing to render!`. `track_freeze` and `track_freeze_batch` pre-check renderable items and refuse/skip empty tracks (plus require `allow_disk_write: true`), but raw `action_run` with freeze command IDs (e.g. 41223) bypasses this guard — never run it on empty or silent tracks.
   - File pickers, preset save prompts, plugin external editors or confirmation prompts can block. Avoid `project_open`/`render_project` paths that trigger overwrite prompts (`overwrite: true` where supported and user requested).
   - `project_open` and `project_new` refuse to prompt when the current project has unsaved changes: they fail with code `UNSAVED_CHANGES` unless you pass `on_unsaved_changes: "save"` (saves first, using a safety copy for untitled projects), `"discard"` (`Main_openProject("noprompt:...")`) or `"cancel"`. Call `project_backup` BEFORE `project_open` so autosave never overwrites a backup snapshot. If REAPER is already showing a modal dialog, tools return `REAPER_MODAL_DIALOG_OPEN` with `error.modal_dialogs` (window title + button labels) — close that dialog in REAPER rather than restarting REAPER.
   - `fx_remove_batch` (`all: true` or explicit indices) **protects the track's VSTi instrument slot** by default: it skips the instrument, lists it in `skipped_instruments`, and returns `removed_names` / `removed_fx` of removed effects. Only set `include_instrument: true` when you explicitly want the instrument deleted. This prevents accidentally silencing drum/piano tracks.
4. **Respect user work.** Never delete or overwrite user tracks, items, FX or project files unless explicitly requested. For experiments use new temporary tracks (`track_create` with a distinctive name) and clean them up at the end (`track_delete_batch`). Do not call `project_new` or `project_open` over unsaved user work without explicit consent.
5. **`action_run` and `script_run` are powerful escape hatches.** Only use known action IDs or reviewed Lua code; `script_run` blocks nested `defer`/`atexit` to protect the bridge loop and supports `dry_run` and `timeout_seconds`.
6. **Undo granularity:** grouping via `Undo_OnStateChangeEx2` labels state transitions after edits; not every plugin parameter tweak or MIDI editor state is guaranteed to be its own undo step. Use `project_read` (section=`undo_state`) to verify when undo matters. For typed multi-tool sequences (`reaper_tool_call` with `calls`) all steps run inside one shared named undo group (`undo_label`, default `MCP: batch_call`) and with `atomic: true` (default) roll back via project undo on failure; Global Preferences (`config_*`) are never rolled back by project undo. Note `script_run` itself groups partial edits into one undo block on error/timeout but requires `project_undo` to revert them.
7. **Disambiguation by name/substring:** when a caller-supplied name or substring matches more than one track, send, FX or item (e.g. `fx_batch_set_preset` `fx_name`), do NOT silently pick the first match and do NOT apply to all matches. List the candidates and ask the user which one is intended — unless explicit indices/IDs were given or the caller confirmed applying to all.

## 6. Universal ReaScript API catalog (569 methods in Lua and EEL2)

When a dedicated tool does not exist or you want exact native ReaScript semantics, use:

1. **`reaper_api_list`** — discover methods and their exact signatures and positional inputs:
   - `{ "method": "TrackFX_AddByName" }` → exact method metadata (`inputs` with `position`, `kind`, `optional`; `out` output names; `eel2` and `lua` signatures).
   - `{ "category": "track_fx", "mutating": false, "limit": 50 }` or `{ "search": "Marker", "limit": 50 }`.
The catalog also includes numeric `GetSet*` functions without `char*` output buffers (for example `GetSetProjectInfo` with `args: ["BPM", 0, false]` — `project` is filled automatically — and `GetSet_LoopTimeRange2`) plus `get_config_var_string` (`out.buf`) and `set_config_var_string`. Prefer dedicated `config_*` tools for global Preferences changes.

2. **`reaper_api_call`** — call it natively:
   - `method`: exact ReaScript function name.
   - `args`: positional array (or JSON array string) for the method's `inputs` in `position` order (out-params `&`/`#` do NOT appear in `args`).
   - Parameter kinds in catalog `inputs`:
     - `track`: integer `track_index` (`-1` = master, `0..N-1` track).
     - `item`: integer project-global `item_index`.
     - `take`: integer `item_index` (uses active take) OR object `{"item_index": I, "take_index": T}`.
     - `int`/`num`/`bool`/`in_string`: plain JSON number/boolean/string.
     - `project` parameters are supplied automatically (`0` = current project).
   - Result shape: `{"method": "...", "ret": <native return value>, "out": {<out name>: <value>}}`. Pointer return values are converted to safe indices (`item_index`, `track_index`, take index) or `null` when null — never raw pointers. Out numeric booleans come back as JSON booleans and out strings as strings.
   - **Validation & undo:** all arguments and entity indices are validated **before** executing. Read-only methods never create undo steps. Mutating methods support `dry_run: true` (plan only, no execution, no undo) and on success record named undo `MCP: reaper_api_call`.

Concrete verified examples:

- Count tracks: `{"method": "CountTracks", "args": [0]}` → `ret` = track count.
- Read track volume (linear amplitude): `{"method": "GetMediaTrackInfo_Value", "args": [0, "D_VOL"]}`.
- Set track volume by amplitude: `{"method": "SetMediaTrackInfo_Value", "args": [0, "D_VOL", 0.25]}` (0.25 amplitude ≈ -12.04 dB; mutating → supports `dry_run`).
- Add ReaLimit to track 0: `{"method": "TrackFX_AddByName", "args": [0, "ReaLimit", false, -1]}` (params: track, fxname, recFX, instantiate; `instantiate: -1` appends/adds). Returns `ret` = new FX index (`-1` on failure).
- Read FX parameter + min/max: `{"method": "TrackFX_GetParam", "args": [0, 0, 0]}` → `ret` = current value, `out.minval`, `out.maxval`.
- Read FX parameter name: `{"method": "TrackFX_GetParamName", "args": [0, 0, 0]}` → `out.buf` (or out key listed in catalog `out` array).
- Count MIDI notes/CCs on active take of item 0: `{"method": "MIDI_CountEvts", "args": [0]}` → `out.notecnt`, `out.ccevtcnt`, `out.textsyxevtcnt` (check exact `out` keys via `reaper_api_list`).

Methods intentionally excluded from the catalog: interactive file-picker functions (`GetUserFileName*`), binary MIDI blob getters (`MIDI_GetEvt`, `MIDI_GetAllEvts`) that are not UTF-8 JSON-safe, raw pointer-out parameters, and `GetSet*String` string setters (use the dedicated tools `track_write` with `action="rename"`, `item_take_edit` with `action="rename"`, `project_set_notes` which handle them properly). For anything else, `script_run` can run arbitrary Lua ReaScript code with `reaper.*` access and `pcall` error handling.

## 6.5 Global REAPER Preferences (`config_*` tools) vs project settings

REAPER has two different scopes of settings. Mixing them up is a common agent mistake:

- **Project settings** belong to the current project (`.rpp`), change `project_change_count`, and are rolled back by `project_undo` / `project_redo`: project BPM/time signature, project sample rate override, project render settings, metronome/project notes/grid settings via `project_*` and `transport_*` tools, or numeric `GetSetProjectInfo` via `reaper_api_call`.
- **Global Preferences** belong to the REAPER application profile (`reaper.ini` / Preferences dialog): CPU worker threads, audio/buffer/loopback variables, default project and default tempo/metronome/autosave settings, plugin scan/DX flags, UI and recent-file settings. They are managed by **`config_list_keys`, `config_get`, `config_set`, `config_restore`, `config_backups`** and are **NOT covered by `project_undo`** (`undo_supported: false`, no undo label is attached, `project_undo` will NOT revert them).

How to use them safely:
1. **Discover and read**: `config_list_keys` with `search`/`category` (10 categories: `audio_device`, `buffer_performance`, `cpu_threads`, `midi_devices`, `recording`, `project_defaults`, `media`, `plugins`, `render`, `ui`), `requires_restart`, `include_current` (default `true`). All 79 dictionary keys are `verified: true` (66 writable via `set_config_var_string`, 13 read-only). `config_get` accepts `keys` (native array or JSON array string of strings) or `category`/`search` and returns `value`, `found`, `known`, `ini_path`, `changed_since_last_snapshot`, `audio_status`.
2. **Always preview with `dry_run: true` before risky writes**: `config_set` with `dry_run: true` returns `entries` (`old_value`, `new_value`, `persist`, `risk`, `requires_restart`, `requires_audio_reinit`, `would_apply_live`) and `confirm_required`. Dry-run never writes values, never creates snapshots/backups and never creates undo steps. `config_restore` also supports `dry_run: true`.
3. **Know the confirmation gates (`CONFIRM_REQUIRED`)**: `config_set` requires `confirm: true` for real writes when:
   - any target key has `risk == "high"` (for example `loopback_size`, `deftrackrecinput`), OR
   - a key is outside the catalog: then `allow_raw: true` is also required (unknown keys without `allow_raw: true` fail with `INVALID_CONFIG_KEY`), OR
   - `reinit_audio: true` is passed (calls `Audio_Init()` after writes — experimental, avoid in automated runs).
   Without `confirm: true` you get `success: false` and `error.code == "CONFIRM_REQUIRED"` plus `error.requires_confirm: true` and `error.suggest_dry_run: true`. Show the dry-run plan to the user before confirming. Never blindly retry a failed `config_set` — inspect `config_get` first.
4. **Snapshots and rollback instead of project undo**: before any real write a snapshot is written to `<bridge_root>/backups/config/<id>.json` (plus `.tsv`, `latest.json`/`latest.tsv`, `index.txt`) and a full copy of `reaper.ini` is saved once per bridge session under `backups/config/ini/`. Only the last **50** active snapshots are kept in rotation (`config_backups` lists them, or fetch one by `backup_id`). To revert, call **`config_restore` with `backup_id`** (pass `confirm: true` when the snapshot includes high-risk/raw keys; restore creates a pre-restore snapshot of current values first). Note: Lua deletes rotated-out snapshot files; EEL2 truncates them to 0 bytes and removes them from `index.txt` (EEL2 has no file-unlink API). `config.restore` on an already-rotated-out backup returns `BACKUP_NOT_FOUND`.
5. **Interpret `applied_live` and `requires_restart` honestly**:
   - `persist` modes: `0` = session memory only (not written to `reaper.ini`), `1` = global preference (memory + ini; if value equals REAPER's default, REAPER may remove the ini line while `get_config_var_string` still reads the right value), `2` = project default, `3` = direct ini `WritePrivateProfileString` write (raw `allow_raw` keys default to `persist: 3`; catalog default is usually `1`). `persist: 3` always marks `requires_restart: true` / `applied_live: false`.
   - `applied_live: true` is reported only when all readbacks verified and no key requires restart (`requires_restart` metadata or `persist: 3`) or audio reinit (`requires_audio_reinit`). `pending_restart` and `pending_audio_reinit` list affected keys. Do not claim an audio buffer/driver change is live until it is actually verified after reinit/restart.
6. **Read-only audio keys (`KEY_READ_ONLY`)**: `set_config_var_string` writes ONLY `[reaper]` ini section. Therefore `ini.audioconfig.*` (ASIO/WASAPI settings stored in `[audioconfig]`, read from the ini file) and `audio_device.info.*` (live `GetAudioDeviceInfo` values `MODE`, `SRATE`, `BSIZE`, `BPS`, `IDENT_IN`, `IDENT_OUT`) have `writable: false` and are read-only. `config_set` on them returns `KEY_READ_ONLY` and changes nothing.
7. **Both bridges natively**: all five `config.*` bridge commands run natively in Lua and EEL2 (`engine` reflects the executing bridge) and share the same catalog (`catalog_hash`), snapshots and restore format — a snapshot created by Lua can be restored by EEL2 and vice versa. Only use `reaper_api_call` with `get_config_var_string`/`set_config_var_string` for one-off raw access you understand (its mutating catalog flag for `set_config_var_string` uses normal `reaper_api_call` semantics; prefer `config_set` for guided Preferences changes with snapshots and `CONFIRM_REQUIRED` protection).

## 7. Step-by-step recipes

### A. Understand a project safely (read-only)

1. `bridge_get_status` → confirm `alive: true` and note `adapter` / `track_count` / `item_count`.
2. `project_get_structure` → one-call snapshot of folder groups/hierarchy, per-track FX chains (with sidechain/aux pins), master FX, sends and sidechains with consuming FX. For tempo/selection summaries use `project_get_info` and `project_read` (`section="overview"`).
3. `track_read` (`action="list"`) → indices, names, volume_db, pan, mute/solo, `fx_count`, `send_count`, `item_count` (when only mixer properties are needed).
4. For interesting tracks call `fx_get_chain` (`track_index`) and `item_get_all` (optionally filter by `track_index`).

### B. Build a MIDI part from scratch

1. `track_create` with `{"name": "Agent MIDI Fixture", "index": -1}` → note returned `index` (or look it up by name via `track_read` with `action="list"`).
2. Create a MIDI item on that track: `item_create_midi` with `{"track_index": <index>, "position": 0.0, "length": 4.0}` (seconds; check schema for defaults). Look up its global `item_index` via `item_get_all`.
3. Add notes: for an authored multi-track score, `midi_insert_events_batch` with `time_unit: "beats"` (beats relative to item start, one item per song/part) is fast and deterministic. For small edits `midi_insert_note` / `midi_insert_notes_batch` with `time_unit: "beats"`. Rebuilding only one bar/section on a drum track? Use **`midi_replace_range`** (`track_index`, `start_beats`/`end_beats` in project beats — see `start_project_beats` in `midi_get_notes` — and `notes` with offsets relative to `start_beats`), never `midi_wipe_all` which deletes all MIDI items on the track. For pocket/layback feel use `drum_humanize_take` `lane_offsets_ms` (deterministic per-lane ms offsets, distinct from random jitter).
4. Verify: `midi_get_notes` with `{"item_index": ...}` — read `start_beats`/`duration_beats` to edit and write back without manual BPM conversions (works cleanly under tempo changes too).
5. When done experimenting on a scratch track, remove it with `track_delete_batch` (`entries: "[{\"track_index\": <index>}]"`).

### C. Add an effect and set parameters with verification

1. Inspect existing chain: `fx_get_chain` with `track_index` → get current FX count and indices.
2. Add FX: use `fx_add` (check schema) or `reaper_api_call` `TrackFX_AddByName` (`args: [track_index, "ReaComp", false, -1]`). If you get a timeout, do NOT re-add — call `fx_get_chain` first to see whether it was added.
3. List parameters: `fx_get_params` with `track_index`, `fx_index`, `max_results` — find parameter index/name and current display string.
4. Set parameter: `fx_set_param` using `param` plus one value field (`formatted_value` like `"-18 dB"` or `"80 Hz"`, numeric `value` in display units, or `normalized_value`). Check `verified: true` and `display_after` in the response. For ReaEQ use `fx_eq_set_band` with `band` and `freq_hz` / `gain_db` / `bw_octaves` — never pass Hz values as raw normalized floats.
5. Read back with `fx_get_params` or `fx_eq_get_bands` if you want an independent confirmation.

### D. Sends and sidechain routing

1. Ensure at least two distinct tracks exist (`track_read` with `action="list"`).
2. Create send: `send_create` with `{"source_track": 0, "dest_track": 1}` (for sidechain audio into a compressor on track 1; optional MIDI channels require both `midi_source_channel` and `midi_dest_channel`).
3. Set level/mute if needed: `send_edit` (`volume_db`, `mute` in one call).
4. Verify with `send_get_all` and read `send_index`, destination and volume/pan/mute fields. Note audio send creation and MIDI flags alone do not mute audio — use `send_edit` (`mute: true`) or channel mapping explicitly.

### E. Markers, rendering and loudness

1. Add a marker: `marker_add` with `{"position": 10.0, "name": "Chorus 1"}` (or `bar`). Read back with `marker_get_all`.
2. Render project to a fresh path the user approved: `render_project` with `{"output_path": "...", "overwrite": false}` (and optional `start_time`, `end_time`, `format`, `tail_seconds` per schema). Use `project_set_notes`/render metadata tools for metadata tags if needed.
3. Measure loudness (`measure_loudness`) or spectrum (`measure_spectrum`, supports `resolution: "1/3"` or `"1/6"`) on the render/track/item — these tools use isolated measurement workflows and report LUFS, true peak, `flat_top_ratio` or spectral bands without creating undo steps.

### F. Mixing and mastering against an external reference (without contaminating the project)

1. **Best path — keep the reference OUT of the project entirely:**
   - Call `analyze_file` with `{"path": "C:/path/reference.mp3", "resolution": "1/3"}` — decodes WAV/FLAC/MP3/OGG natively in Rust and returns LUFS, LRA, true peak, `flat_top_ratio`, spectrum, 5 perceptual zones (sub/low_mid/mid/presence/air), narrow resonances (`excess_db`, `estimated_q`), harmonic pitch (`f0_hz`, `harmonics_rel_db`), time-windowed L/R correlation dips, musical key and audio BPM. No track is created.
   - Call `measure_compare_to_reference` with `{"mix_track_index": -1, "reference_path": "..."}` (or a specific `mix_track_index` for an isolated stem). It renders the mix via an isolated master render and compares it to the reference file: LUFS delta + `suggested_master_offset_db`, LRA/crest factor comparison, loudness-compensated 5-zone tonal deltas, and `reaeq_suggestions_on_master` containing ready-to-run `fx_eq_set_band_calls` arrays.
   - Visual check when helpful: `render_spectrogram` with `{"path": ...}` or `{"track_index": ...}` writes a PNG natively (no Python/matplotlib) and returns its path. For section-by-section DAW-port verification (Sonar/Logic/etc. bounce vs REAPER master render) prefer ONE `compare_audio_files` batch call with `fragments` (or `from_project_markers: true` when bridge is live), `normalize: "none"` and `output_plot_path`/`output_spectrogram_plot_path` — it reports ranked suspicious sections, worst bands, dropouts and global lag without Python scripts.
2. **If you DO have a reference track inside the project:** never run plain `render_project` while it is unmuted — it renders every unmuted track into the master (and extends length to the longest item). Instead pass `exclude_track_indices: [<ref_track_index>]` or `track_indices: [...]` to `render_project` (or `exclude_track_indices` to `measure_loudness`/`measure_spectrum`), or use `render_stems` with `track_indices` and `through_master: true` for selected-track mastering. `render_project` temporarily changes mutes for the offline render and restores them immediately afterwards.
3. **True peak / limiter ceiling:** watch `true_peak_dbtp` (target e.g. `-1.0` dBTP) and `flat_top_ratio` (flat-topped waveform peaks even below 0 dBFS indicate limiter clamping). Use `fx_tune_param` with `target: {"metric": "true_peak", "value": -1.0, "tolerance": 0.2}` or `band_db` with `freq_hz` for closed-loop tuning.

### G. Which composition and mix path to choose

- **Authored score for specific instruments & harmony (your own notes/rhythm):** go straight to `track_batch_configure` (batch track creation, names, colors, pans) → `fx_add` by VSTi name → `midi_insert_events_batch` with `time_unit: "beats"`. Skip `compose_*` plan/SHA approval ceremony — it is unnecessary overhead for a fixed score. Use `midi_replace_range` for targeted revisions.
- **Demo / jam from a style or DSL:** `compose_*` tools (`compose_song_plan`, `compose_band_jam`, `drum_insert_groove`, `compose_riff_insert`) and `mix_apply` presets give fast structured starting points.
- **Transparent, controllable mix:** balance with `measure_tracks` (single-pass stem loudness per track — dead tracks show ~-70 LUFS) and `measure_compare_tracks` (masking between tracks), then apply precise `fx_eq_set_band` / `fx_set_param` and verify with `analyze_track` / `measure_compare_to_reference`. This gives exact control over EQ targets instead of treating auto-mix as a black box.
- **Tempo and key:** `loop_bpm_from_filenames` parses BPM numbers out of loop filenames only. For actual tempo/key estimation from audio content use `audio_detect_bpm_file` or `analyze_file` on a path.

### H. Copy trimmed items across fixed-lane vocal comp tracks and clear old comp safely

Use this pattern to reproduce hand-trimmed vocal phrases (relative position to a section marker, `D_STARTOFFS` source window, `D_LENGTH`, fades, volume, `I_FIXEDLANE`) from e.g. Chorus 1 onto Choruses 2 and 3 without wiping pre-chorus lead-ins or alternate takes:

1. **Read lane truth first.** Call `track_read` (`action="get"`) on the comp tracks: confirm `freemode == 2` and note `fixed_lanes.soloed_lane_indices` (`lanes_total`). Call `item_get_all` on the source track (`track_index`) and inspect each item's `guid`, `position`, `length`, `source_offset`, `lane_index`, `will_play`, `lane_plays` and `mute`.
2. **Clear old comp items in target windows without touching lead-ins or silent lanes.** Use `item_delete_in_range` with:
   - `track_index` (or `all_tracks: true` deliberately), `start_time`/`range` + `end_time` (seconds, project timeline),
   - `trim_boundary_items: true` (or `mode: "trim_to_range"`): boundary-crossing clips are split with `SplitMediaItem` and only the portion inside `[start_time, end_time]` is removed — pre-chorus clips ending near/at the boundary keep their lead-in outside the window,
   - `lanes: [<target_lane_indices>]` and/or `only_playing: true` (skips muted items and non-playing lanes `C_LANEPLAYS == 0` on fixed-lane tracks, preserving alternate take lanes),
   - First call with `dry_run: true`: verify the returned `items` list (`item_index`, `guid`, `position`, `length`, `lane_index`, `take_name`, `track_index`) and planned trims/deletes are exactly what you intend, then run without `dry_run`.
3. **Copy exact trim + lane in one validated undo group.** Use `item_batch_apply` (`dry_run: true` first to inspect `edits`/`duplicates` previews, then live — or wrap single calls in `reaper_tool_call` `calls` with `atomic: true`):
   - Prefer `item_guid` per entry (positional `item_index` shifts as copies are added; `item_batch_apply` resolves pointers up front, still `guid` is safest across separate calls).
   - For an existing comp copy to retarget, one entry can set `position`, `length`, `start_offset` (`D_STARTOFFS` in seconds), `lane_index`, `volume_db`, `fade_in`, `fade_out`, `move_to_track`.
   - To create copies from a source item onto destination lanes/tracks, use entries with `item_guid` (or `item_index`) of the source item, `duplicate: true`, `duplicate_track` (destination track index), `spacing_sec` (or position the new copy via `position` — when both edit fields and `duplicate` are set, edits apply to the source item and copies are chunk-clones placed at source position + `spacing_sec`; to place copies at exact section-relative positions on target tracks, duplicate via `item_duplicate` or `item_insert_media` with `lane_index` and then batch-set `position` and `start_offset` on the returned fresh clone indices/guids in a second `item_batch_apply` call).
   - `item_duplicate` also accepts `lane_index` directly (`I_FIXEDLANE` set on every clone, validated against track fixed-lane count). `item_insert_media` accepts `lane_index` for inserting a file onto a specific lane.
4. **Verify.** `item_get_all(track_index=...)` on target tracks: check `lane_index`, `source_offset`, `position`, `length`, fades, `will_play` and that pre-section lead-in items and non-target lanes are untouched. Undo (`project_undo`) reverts each batch step as one named block.

**Lua chunk-cloning notes (for `script_run` when custom logic is unavoidable):**
- Strip `GUID`, `IGUID`, and `IID` lines from the cloned chunk so REAPER assigns fresh IDs, and set `SEL 0`.
- Pass the chunk string into Lua through `script_run`'s `args` JSON parameter rather than embedding paths in inline Lua source: Windows backslashes in `FILE "..."` get mangled by string-escape layers (`\b`, `\1`, `\m`), silently producing an offline/zero-length source. `pairs(reaper)` is empty on the sandbox proxy — probe functions via `reaper.APIExists(name)`. `PCM_Source_BuildFromFile` is not exported; build sources with `PCM_Source_CreateFromFile` or chunk `<SOURCE WAVE` + `FILE`.
- After insertion verify `GetMediaItemTake_Source` → `GetMediaSourceLength(src)` is `> 0` and `>= SOFFS + D_LENGTH` (compare against `SOFFS + LENGTH`, never a fixed minimum length — bounced phrase files can be a few seconds long).
- `IP_TRACKNUMBER` is **1-based**, while `reaper.GetTrack(0, ti)` and tool `track_index` are **0-based**. `item_index` in tool payloads is the **project-global** item index (0-based), whereas `IP_ITEMNUMBER` / per-track position is per-track.

### I. Atomic multi-tool batches, MIDI optimistic concurrency and script SHA-256 pinning

1. **Typed multi-tool transaction:** `reaper_tool_call` with `calls: [{name, arguments}, ...]`, `atomic: true` (default), `undo_label` (default `MCP: batch_call`) and optional `confirm: true`. All steps are schema-validated before step 1 runs (any invalid step returns `INVALID_PARAMETER` with zero writes). Steps run in one shared undo group; on step failure with `atomic: true` earlier steps are undone and the response reports `{success: false, failed_index, rolled_back, error, completed}`. Use `atomic: false` to keep completed steps on failure (stop after failure by default). For raw bridge commands `bridge_batch_execute` also accepts `atomic: true`.
2. **MIDI note edit concurrency:** `midi_get_notes` returns `revision_hash` (hash over positional note order/content and CC event count). Pass it as `expected_revision_hash` (alias `if_match_revision`) to `midi_set_note`, `midi_delete_note` or `midi_replace_range`. If notes changed in the piano roll or another script meanwhile, the call fails with `STALE_MIDI_REVISION` (`error.details.expected_hash` / `current_hash`, or same fields at `error` level where emitted) and performs **zero writes**; re-read `midi_get_notes` and rebuild the edit.
3. **Run an existing script safely:** `script_list` → `script_inspect(path, max_bytes?)` (read `content` and confirm `truncated: false`; read returned `sha256`) → `bridge_run_script_file(script_path=path, expected_sha256=sha256, dry_run=true)` then live run. Hash mismatch returns `SCRIPT_HASH_MISMATCH` without executing.

## 8. Quick troubleshooting

- **`alive: false` / bridge timeout at startup**: the Lua and/or EEL2 script is not running in REAPER. Start `stainless_reaper_mcp_bridge.lua` and/or `stainless_reaper_mcp_bridge.eel` in REAPER's Actions list (or run REAPER startup setup). Check `bridge_get_status` `lua_adapter_alive` and `heartbeat_error`.
- **All calls timing out while heartbeat stays stale**: a modal dialog or plugin UI prompt may be blocking REAPER's main thread. Check `error.code == "REAPER_MODAL_DIALOG_OPEN"` and `error.modal_dialogs` (title + buttons); close dialogs on the REAPER window before issuing more commands. Never blindly retry the blocked mutating call — verify project state with `project_get_info` afterwards.
- **`REAPER_MODAL_DIALOG_OPEN` from `project_open` / `project_new`**: REAPER already has a modal dialog open (or the project is dirty — then the error code is `UNSAVED_CHANGES`). Close existing dialogs first; for dirty projects pass `on_unsaved_changes` and consider `project_backup` first.
- **Unexpected extra REAPER windows**: `bridge_get_status` now includes `reaper_pids` and `reaper_process_count`, `lua_adapter_alive` and `eel2_adapter_alive` read from separate per-adapter heartbeat files. Automatic background setup uses a cross-process lock file, a 120-second attempt rate limit and OS process enumeration so multiple MCP stdio clients will not each spawn their own REAPER. Close duplicate REAPER windows manually and leave one open; bridges attach to the existing instance.
- **NEVER restart or launch bridge loops via `script_run`**: the `script_run` sandbox blocks `reaper.defer`/`atexit`, so starting a bridge there kills or strands it. For bridge reloads use `reaper_setup(reload_stale_bridges=true)`. If one bridge is completely dead and cooperative reload cannot delegate into it, run its script file through the **surviving** bridge with **`bridge_run_script_file(script_path="<absolute path to stainless_reaper_mcp_bridge.lua or .eel>", engine="lua" or "eel2", allow_bridge_script=true)`** — `bridge_run_script_file` registers and runs script files at top level (outside the sandbox) via `AddRemoveReaScript` + `Main_OnCommand`, and bridge duplicate guards exit quietly without error dialogs. For normal non-bridge `.lua`/`.eel` scripts leave `allow_bridge_script` false (default).
- **Responses show `engine: "lua"` when you expected EEL2**: that bridge command is not in the 103 default-routed native EEL2 set (or is in the 25-command parity/safety fallback set), so routing sent it to Lua — this is expected and produces compatible data. Use `bridge_get_capabilities` to compare both command lists.
- **`project_set_notes` returns `UNKNOWN_COMMAND`**: you enabled strict EEL2 mode (`STAINLESS_REAPER_MCP_EEL2_FALLBACK=false`); notes setting intentionally runs on Lua because EEL2 cannot write `GetSetProjectNotes`. Re-enable fallback or use Lua adapter for that call.

## 9. Reading error history and bridge logs (self-diagnosis)

Both tools read local files directly from Rust and **never send a command to REAPER**, so they still respond when REAPER or a bridge is frozen by a modal dialog or heavy render:

- **`bridge_get_operation_log`** — aggregated history from `<bridge_root>/logs/operations.jsonl` (bounded tail read, newest first):
  - `only_errors: true` returns failed (`status: "failed"`) and unfinished (`status: "unfinished"`) operations.
  - Each entry gives `tool`, `status`, `error_code`, `error_message`, `duration_ms`, `outcome_unknown`, `started_unix_ms`, `mcp_request_id` and a concrete `diagnosis_hint`. Failed/unfinished entries also include `arguments_preview` (set `include_arguments: true` for full arguments, `include_results: true` for full result).
  - Filters: `tool` (substring, e.g. `"track"`), `operation_kind` (`read_only` / `mutation`), `since_unix_ms`, `limit` (1..500, default 50) and `offset` for pagination.
  - Understanding `status` and `outcome_unknown`:
    - `failed` + `outcome_unknown: true` (`timed out; outcome unknown: true`): mutation may already have executed — never blind-retry; inspect actual project state.
    - `failed` + `outcome_unknown: false` (bridge transport timeout where bridge never confirmed starting it): still safer to verify state once before retrying a mutation.
    - `unfinished`: `operation_started` has no matching `operation_finished`. The current `bridge_get_operation_log` call itself appears here (its finish line is written after responding); other entries with large `unfinished_age_ms` (>30s, counted in `window_stats.unfinished_over_30s`) mean the server was killed/crashed mid-call or a call is still hanging. Check `recent_server_events` (`server_started`) to correlate restarts.
- **`bridge_get_logs`** — bridge text logs and live file-queue diagnostics (`source`: `all` | `lua` | `eel2`, `tail_lines` default 80, `only_error_lines: true` to filter error/timeout lines from `bridge.log`):
  - Per bridge: `heartbeat` (`alive`, `age_ms`, project/track/item counts), `lock_owner`, `queue.inbox_pending` (queued commands not yet picked up, with command name and age), `queue.processing_commands` (commands the bridge moved into `processing/` — either executing right now or stranded from a crashed run) and `outbox_unread_files` (leftover responses from timed-out callers are harmless).
  - **Modal block signature**: `processing_commands` is non-empty AND `heartbeat.age_ms` grows/stale (>4s, `suspected_blocker_hint` set) → bridge is likely stuck inside the listed `command` waiting on a modal dialog in REAPER. Check REAPER window and dismiss dialog on the machine rather than sending more tool calls.
  - `last_auto_setup_report` shows the latest automatic bridge setup result/errors (written after non-dry auto-setup runs).
- **Log rotation and 256 MiB cap:** active `operations.jsonl` rotates at `max_file_bytes` (default 64 MiB) into `operations-<timestamp>-<n>.jsonl` inside `<bridge_root>/logs/`. Oldest rotated segments are deleted automatically so all `operations*.jsonl` files stay within `max_total_bytes` (default **256 MiB**), including a startup sweep when the server starts. `operations.jsonl` holds ONLY `operation_started`/`operation_finished` — `server_started` lifecycle events go to `logs/server_lifecycle.jsonl` (still surfaced in `bridge_get_operation_log` `recent_server_events`). Large opaque arguments (`chunk`/`chunk_base64`/`state`/`data_base64`, `code` >2 KB, large `notes`/`events`/`commands` arrays) are redacted to `{omitted_bytes, sha256, preview}` / `{count, preview_first}` capped at ~8 KB per `arguments` object; opaque FX chunk results log `result_blob_summary` + `result_sha256` instead of a 64 KB blob `result_excerpt`, and non-blob excerpts default to `max_result_bytes` = **8192** (configurable via `config_get`/`config_set` key `srm.log.max_result_bytes` or `REAPER_UNIFIED_LOG_MAX_RESULT_BYTES`; total/file caps via `REAPER_UNIFIED_LOG_MAX_FILE_BYTES` and `REAPER_UNIFIED_LOG_MAX_TOTAL_BYTES`).

## 10. Reporting bugs and suspected tool errors

If you notice a bug in this MCP server or its bridges — wrong return values, state readback contradicting what a tool reported, schema mismatches, bridge error dialogs, repeated unexplained timeouts (`outcome_unknown: true`), or behavior that contradicts this guide — **report it to the project repository: https://github.com/stan220/stainless-reaper-mcp** (open an issue at **https://github.com/stan220/stainless-reaper-mcp/issues/new**).

**Before reporting, gather read-only diagnostics** (these tools never touch project state and work even if REAPER is unresponsive):
1. `bridge_get_status` → `server_version`, `bridge_version`, `adapter`, `alive`, `lua_adapter_alive`, `protocol_version`.
2. `bridge_get_operation_log` with `{"only_errors": true, "limit": 15, "include_arguments": true}` → recent failed/unfinished operations with `error_code`, `error_message`, `outcome_unknown` and `diagnosis_hint`. Note: do not confuse the current `bridge_get_operation_log` call's own `unfinished` entry with a real hang.
3. `bridge_get_logs` with `{"tail_lines": 60, "only_error_lines": true}` → Lua `bridge.log` errors, bridge heartbeat age and any commands stuck in `processing/`.

**What a good bug report contains:**
- Clear title and short summary of the problem.
- Environment: `server_version` / `bridge_version`, adapter (`lua` or `eel2`) and `engine` reported by failing tool responses, REAPER version, OS.
- Exact tool name and input arguments (or `reaper_api_call` `method` and `args`) needed to reproduce, and whether it happens with `dry_run: true`.
- Expected result vs actual result (quote the relevant `error.code` / `error.message` or conflicting readback fields).
- Whether `outcome_unknown` was `true` and what a subsequent state readback (`track_read` `action="list"`, `item_get_all`, etc.) showed — never re-run a mutating repro blindly after a timeout.
- Short, trimmed log excerpts (not multi-megabyte raw dumps).

**Consent and privacy rules (mandatory):**
- The MCP server itself never makes network connections or posts reports anywhere. You (the agent) may only submit an issue **after the user agrees** to file it. Otherwise present the ready-to-paste report text and the URL `https://github.com/stan220/stainless-reaper-mcp/issues/new` to the user.
- Redact personal file paths, usernames, private project names and credentials. Never upload `.rpp` project files, audio files or full `reaper.ini` without explicit user permission.
- If the user consents and you have GitHub access (for example `gh issue create --repo stan220/stainless-reaper-mcp --title ... --body ...`), submit a concise report and give the user the resulting issue URL; otherwise give them the report text to paste manually.

"#;

pub const GUIDE_TOPIC_KEYS: &[&str] = &[
    "overview",
    "safety",
    "conventions",
    "concepts",
    "tools",
    "adapters",
    "api",
    "config",
    "workflows",
    "troubleshooting",
    "logs",
    "reporting",
    "install",
];

fn extract_heading_section<'a>(full: &'a str, heading_prefix: &str) -> Option<&'a str> {
    let start = full.find(heading_prefix)?;
    let rest = &full[start..];
    let after_heading = rest.find('\n').map(|i| i + 1).unwrap_or(rest.len());
    let end = rest[after_heading..]
        .find("\n## ")
        .map(|i| start + after_heading + i + 1)
        .unwrap_or(full.len())
        .min(full.len());
    Some(full[start..end].trim_end())
}

pub fn guide_for_topic(topic: &str) -> Option<String> {
    let t = topic.trim().to_lowercase();
    let prefix = match t.as_str() {
        "install" | "installation" => "## Installing",
        "concepts" | "what_is_reaper" | "reaper" => "## 1. What REAPER is",
        "tools" | "tool_map" => "## 2. Key tool map",
        "conventions" | "units" => "## 3. Units",
        "adapters" | "lua_eel2" | "adapters_lua_eel2" => "## 4. Adapters",
        "safety" | "safety_rules" => "## 5. Safety rules",
        "api" | "reaper_api_catalog" => "## 6. Universal ReaScript API",
        "config" | "preferences" => "## 6.5 Global REAPER Preferences",
        "workflows" | "recipes" => "## 7. Step-by-step recipes",
        "troubleshooting" => "## 8. Quick troubleshooting",
        "logs" | "error_history" => "## 9. Reading error history",
        "reporting" | "bugs" => "## 10. Reporting bugs",
        _ => {
            if matches!(t.as_str(), "overview" | "compact") {
                let safety = extract_heading_section(REAPER_USAGE_GUIDE, "## 5. Safety rules")?;
                let units = extract_heading_section(REAPER_USAGE_GUIDE, "## 3. Units")?;
                let batch = concat!(
                    "## Fast batches & token-saving calls\n\n",
                    "- Prefer ONE `reaper_tool_call` with `calls` per mixing stage instead of N sequential calls: one shared undo group, up-front schema validation and `atomic` rollback on failure:\n",
                    "```json\n",
                    "{\"calls\":[{\"name\":\"track_write\",\"arguments\":{\"track_index\":2,\"action\":\"volume\",\"volume_db\":-3}},{\"name\":\"fx_set_param\",\"arguments\":{\"track_index\":2,\"fx_index\":0,\"param\":0,\"normalized_value\":0.5}}],\"atomic\":true,\"confirm\":true,\"undo_label\":\"Batch tweak\"}\n",
                    "```\n",
                    "- Describe up to 20 tools in ONE `reaper_tool_describe` call with `names`: `{\"names\":[\"track_read\",\"fx_set_param\"]}` (or `reaper_tool_search` to find names).\n",
                    r#"- Need real bridge batching, `$ref` chaining and per-step `expect` checks in one MCP call? Use `plan_execute` (`api`/`bridge`/`tool`/`lua` steps; consecutive `bridge`/`api` steps batch into single `batch.execute` hops, unlike `calls` which still does one bridge hop per step): `{"steps":[{"api":"GetTrackName","args":{"track_index":2},"id":"t","pick":["out.buf"]},{"bridge":"track.rename","args":{"track_index":"$t.ret","name":"New"}}]}`.\n"#,
                    "- Address tracks by `track_guid` (or unique `track_name` / `track_guids` on renders) to stay safe when tracks reorder; pass `analyze: true` and/or `compare_to` on `render_project`/`render_stems` to get loudness metrics + baseline deltas (and `mutes_verified`) without extra tool calls.\n",
                    "- Trim big getter payloads: `fields` (dotted allowlist, e.g. `[\"tracks.name\",\"tracks.volume_db\"]`) / `exclude_fields` on any tool's arguments (and per-step inside `calls`), and `compact: true` on `track_read`/`send_get_all` (`track_indices` batch too)/`item_get_all`/`fx_get_params`/`compare_audio_files` (`diff_only: true`). Keep 100 KB VST chunks out of context with `fx_get_chunk(output_path=...)` + `fx_set_chunk(chunk_path=...)` or `fx_import_state(state_path=...)`. For async renders poll `track_job_status(wait=true)` — a normal poll timeout returns `success:true, wait_timed_out:true` (keep polling, never re-render).\n"
                );
                return Some(format!(
                    "# Stainless REAPER MCP quick guide (overview)\n\nPass `topic` to `reaper_guide` for one section ({}) or omit `topic` for the full guide.\n\n{}\n\n{}\n\n{}\n",
                    GUIDE_TOPIC_KEYS.join(", "),
                    batch,
                    safety,
                    units
                ));
            }
            return None;
        }
    };
    extract_heading_section(REAPER_USAGE_GUIDE, prefix).map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn overview_promotes_calls_batch_and_names_describe_and_projection() {
        let ov = super::guide_for_topic("overview").unwrap();
        assert!(ov.contains("calls"), "overview must promote calls batch");
        assert!(
            ov.contains("atomic") && ov.contains("undo_label"),
            "overview calls example with atomic + undo_label"
        );
        assert!(
            ov.contains("action") && ov.contains("volume"),
            "valid track_write example includes action=volume"
        );
        assert!(
            ov.contains("names"),
            "overview promotes reaper_tool_describe names batch"
        );
        assert!(
            ov.contains("reaper_tool_describe"),
            "mentions reaper_tool_describe by name"
        );
        assert!(ov.contains("## Fast batches & token-saving calls"));
        let start = ov.find("## Fast batches & token-saving calls").unwrap();
        let tail = &ov[start..];
        let end = tail[4..].find("\n## ").map(|i| i + 4).unwrap_or(tail.len());
        assert!(
            end < 3_500,
            "new batch/projection overview block must stay compact: {end}"
        );
    }

    #[test]
    fn instructions_and_guide_are_non_empty_and_cover_core_safety() {
        assert!(super::MCP_SERVER_INSTRUCTIONS.contains("REAPER"));
        assert!(super::MCP_SERVER_INSTRUCTIONS.contains("reaper_guide"));
        assert!(super::MCP_SERVER_INSTRUCTIONS.contains("dry_run"));
        let first512 = &super::MCP_SERVER_INSTRUCTIONS[..512];
        assert!(first512.contains("REAPER") && first512.contains("NEVER"));
        assert!(super::REAPER_USAGE_GUIDE.contains("## 1. What REAPER is"));
        assert!(super::REAPER_USAGE_GUIDE.contains("Never blindly retry"));
        assert!(super::REAPER_USAGE_GUIDE.contains("reaper_api_call"));
        assert!(super::REAPER_USAGE_GUIDE.contains("track_delete_batch"));
        assert!(
            super::MCP_SERVER_INSTRUCTIONS
                .contains("https://github.com/stan220/stainless-reaper-mcp")
        );
        assert!(
            super::REAPER_USAGE_GUIDE
                .contains("https://github.com/stan220/stainless-reaper-mcp/issues")
        );
        assert!(super::MCP_SERVER_INSTRUCTIONS.contains("consent"));
        assert!(super::MCP_SERVER_INSTRUCTIONS.contains("without compiling"));
        assert!(
            super::REAPER_USAGE_GUIDE.contains(
                "## Installing and connecting to AI agents without compiling from source"
            )
        );
        assert!(super::REAPER_USAGE_GUIDE.contains("Case A — This MCP server is already running"));
        assert!(
            super::REAPER_USAGE_GUIDE.contains("Case B — No server binary on this machine yet")
        );
        assert!(super::REAPER_USAGE_GUIDE.contains("xattr -d com.apple.quarantine"));
        assert!(super::REAPER_USAGE_GUIDE.contains("stainless-reaper-mcp-windows-x86_64.zip"));
        assert!(
            super::REAPER_USAGE_GUIDE.contains("install --uninstall --remove-files")
                || super::REAPER_USAGE_GUIDE.contains("--uninstall [--remove-files]")
        );
    }
}
