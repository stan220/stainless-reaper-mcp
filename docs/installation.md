# Installation details

Back to [README](../README.md) · Client configs: [clients.md](clients.md)

Building from source is **not required**: no Rust toolchain, `cargo`, `rustc` or Python runtime is needed. Building from source is only a developer workflow documented in [Development](development.md).

## Download and verify the binary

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

## One-command built-in installer (`stainless-reaper-mcp install`)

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
- `--profile <list>`, `--surface compact|typed`, `--read-only`: also embedded into written client config `args` (for example `"args": ["--profile", "core", "--read-only"]`) so clients start the MCP server with that tool surface.
- `--autostart`: writes the managed block to REAPER's `__startup.lua` (see below).
- `--dry-run`: prints the plan and writes **nothing** (does not even create the Scripts folder).
- `--uninstall` (alias `--remove-autostart`): removes only our managed block from `__startup.lua`, preserving all other user lines. Add `--remove-files` to also delete the two bridge files from `Scripts` (`install --uninstall --remove-files`).
- `--scripts-dir <dir>`: override the REAPER Scripts directory. Default directories:
  - Windows: `%APPDATA%\REAPER\Scripts` (or `<REAPER_RESOURCE_PATH>\Scripts` if `REAPER_RESOURCE_PATH` env is set)
  - macOS: `~/Library/Application Support/REAPER/Scripts`
  - Linux: `~/.config/REAPER/Scripts` (or `$XDG_CONFIG_HOME/REAPER/Scripts`)
- `--json`: print a machine-readable JSON report instead of the text summary.

### Safety and backup rules of `install`

- **Bridges**: writes `stainless_reaper_mcp_bridge.lua` and `stainless_reaper_mcp_bridge.eel` from embedded bytes; if an existing bridge file differs it is backed up once to `<name>.stainless-reaper-mcp.bak`.
- **`--autostart` and `__startup.lua`**: adds one block between exact markers `-- === BEGIN STAINLESS REAPER MCP BRIDGES ===` and `-- === END STAINLESS REAPER MCP BRIDGES ===`. That block registers both bridge scripts in the REAPER Action List via `reaper.AddRemoveReaScript` and launches them with `reaper.Main_OnCommand`. All other lines/blocks already in `__startup.lua` are left untouched, an existing file is backed up once to `__startup.lua.stainless-reaper-mcp.bak`, and running `install --autostart` again is idempotent. Without `--autostart` (or `--uninstall`), `__startup.lua` is **never touched**.
- **Client configs**: JSON configs (`claude-code`, `claude-desktop`, `kimi`) are merged preserving all other `mcpServers` entries and keys; an existing file gets a one-time `<name>.stainless-reaper-mcp.bak` backup (if JSON is invalid, install fails and refuses to overwrite). For `codex` a marked block (`# === BEGIN STAINLESS REAPER MCP ===` … `# === END STAINLESS REAPER MCP ===`) with `[mcp_servers.stainless-reaper-mcp]` is maintained in `config.toml`; install refuses to overwrite an unmanaged `[mcp_servers.stainless-reaper-mcp]` table already present outside that block. Auto-written JSON entries use `"command": "<absolute binary path with forward slashes>", "args": []` by default (surface flags passed to `install` are placed in `"args"`, plus `"env"` when `--adapter` is passed).

If you use `--autostart` with REAPER currently running, automatic startup takes effect on the **next REAPER launch** — or use automatic setup below to bring bridges up **without restarting REAPER**. You can also run `install --client` to write client configs without touching REAPER autostart.

## Zero-touch automatic REAPER and bridge setup

Once the client is configured to launch the binary as an MCP stdio server (no arguments), you and the agent do **not** need to open REAPER menus, load scripts in the Action List or manually restart REAPER:

- On server startup a **background automatic setup task** runs (`initialize` and `tools/list` answer immediately without waiting for it). Disable it with `STAINLESS_REAPER_MCP_AUTO_SETUP=false` (or `0`), `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1`, or the CLI flag `--no-startup-auto-setup` (recommended for multi-session stdio hosts and Python helpers spawning short-lived servers). Background auto-setup rate-limits attempts to at most one per 120 s across server processes on the same bridge root.
- Heartbeats are checked first: **already-live bridges are never restarted**. Ownership locks (`bridge.lock`) use a separate 120 s ownership grace (not the 5 s transport heartbeat staleness) so main-thread renders >30 s never make a live bridge look lock-expired.
- **Render/job/modal guard:** before touching `stop.flag`, `bootstrap_start_bridges.lua`, bridge locks or processes, setup checks (pure Rust/Win32, no Lua main-thread dependency) for non-terminal `jobs/*.json` render/freeze jobs, recent job files, render modals and modals blocking a stale bridge heartbeat. If a render/job/modal is active, setup skips cleanly with `{ok: false, skipped: true, reason: "render_or_job_in_progress", active_job_ids: [...]}` (on MCP `reaper_setup`, `success: true` so it is not an MCP `isError` error).
- If bridges are missing or stopped, setup writes embedded bridge files, ensures the `__startup.lua` autostart block, locates the REAPER binary and:
  - **when REAPER is already running**: NEVER spawns `reaper.exe <script>` (which could open an `Untitled` project in a second process and steal `bridge.lock`). Instead it delegates `bootstrap_start_bridges.lua` through a **surviving bridge loop** via `script.run_top_level` (`persist=false`, no project retargeting). If NO bridge loop survives while REAPER is running, it returns `skipped: true, reason: "bridge_unreachable_while_reaper_running"` and leaves REAPER running for the caller to inspect (check `track_job_status` / modal state / restart manually).
  - **when REAPER is closed** (and `launch_reaper` is true): plain-launches REAPER normally, lets `__startup.lua` start bridges, and only delegates/runs the bootstrap for still-missing bridges.
- **Bridge lock & wrong-project safety**: Lua and EEL2 loops that see a fresh foreign `bridge.lock` owner enter a non-destructive standby probe (every 2 s — never deleting foreign lock, never writing heartbeat or executing inbox commands) instead of exiting `defer` forever, and reclaim cleanly (`BRIDGE_LOCK_RECLAIMED` in `bridge.log`) once the foreign lock is stale (120 s and no active render job) or held by an `Untitled` (`project_file_path: ""`, ≥5 s old) foreign instance while this bridge has a saved project open. Every command envelope sent by `BridgeClient` carries `expected_project_file` (from heartbeat/lock `project_file_path`); the bridge refuses with `PROJECT_MISMATCH` (`{expected, actual}`, no side effects) if its active project differs (`bridge.ping`/`bridge.capabilities` exempt).
- CLI equivalent and preview: `stainless-reaper-mcp setup` (flags: `--no-launch` to never start REAPER if closed, `--dry-run` to preview without writing/spawning, `--no-autostart` to skip `__startup.lua`, `--scripts-dir <dir>`, `--json`).

## Verify installation inside the AI agent

After the client connects to `stainless-reaper-mcp`:
1. (Optional, if tools load on demand in your client such as Kimi Code) use `select_tools` to load schemas for `reaper_setup`, `bridge_get_status` and any domain tools you need.
2. Call **`reaper_setup`** — expect `ok: true` and `success: true` with `lua_bridge_alive: true` and `eel2_bridge_alive: true` (safe to call when already running; it never restarts live bridges).
3. Call **`bridge_get_status`** — expect `alive: true` and `lua_adapter_alive: true`.
4. Read **`reaper_guide`** for the full REAPER concepts and workflows manual (or `reaper_api_list` to discover methods in the ReaScript API catalog).

## REAPER versions and adapter selection

**Recommended REAPER version:** **REAPER 7.86+** (developed and verified on REAPER 7.86). It also works on earlier REAPER versions — most tools run fine, while individual tools or API catalog methods that call newer ReaScript APIs (for example `GetTakeMarkerInfo`/`SetTakeMarkerInfo`, added in 7.86) simply fail or are unavailable there. On versions older than 7.86 use the **Lua adapter** (`--adapter lua` during `install`, or `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER=lua` in the client config `env`), because the full native EEL2 bridge compiles the 569-method catalog statically and requires 7.86+.

## Manual REAPER bridge setup

Bridges live in `bridge/`:
- `bridge/stainless_reaper_mcp_bridge.lua`
- `bridge/stainless_reaper_mcp_bridge.eel`

Fastest: run the self-contained binary installer:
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
