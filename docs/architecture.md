# Architecture, configuration and diagnostics

Back to [README](../README.md)

## Architecture

Unified Model Context Protocol (MCP) server for **REAPER** written in **Rust**, paired with self-contained **Lua** and **EEL2** ReaScript bridges running inside REAPER.

- **Zero Python at runtime**: the server and bridges never spawn a Python interpreter, worker, or CLI.
- **No network listeners, proxies or background services**: communication between the Rust process and REAPER uses an atomic local file-based JSON protocol (`version: 4`).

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

By default, commands in the native EEL2 routing set (103 bridge commands) run there; the remaining commands automatically fall back to the Lua bridge. Additionally, 25 commands that the EEL2 bridge implements natively (`EEL2_SAFETY_LUA_FALLBACK`) are intentionally routed to Lua in default `Eel2` mode because the EEL2 versions had verified correctness/validation/undo bugs; strict mode (`EEL2_FALLBACK=false`) refuses those 25 commands with `EEL2_UNSAFE_HANDLER` by default (explicit `STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2=1` overrides). In default `Eel2` mode, if an EEL2 request provably never started (`outcome_unknown=false` on timeout), `BridgeClient` automatically retries it once on the live Lua adapter when fallback is enabled. Both bridges run inside REAPER using the deferred script model. Set `STAINLESS_REAPER_MCP_EEL2_FALLBACK=false` to enforce strict native-only EEL2 routing (commands without an EEL2 native handler then return `UNKNOWN_COMMAND` instead of running in Lua).

## Bridge build identity, stale bridge detection and safe reload

Running bridge scripts keep executing the code loaded into REAPER memory, even after `install` replaces `.lua`/`.eel` files on disk. Server and bridge heartbeats now carry build identity:

- Bridge heartbeat adds `build_version` (package version stamped into the installed script copy) and `script_sha256_prefix` (12-hex SHA-256 prefix of the embedded script template, computed deterministically from the placeholder template and stamped into installed copies).
- `bridge_get_status` also reports `lock_owner`, `lock_project_file_path` and `lock_alive_age_ms` from `bridge.lock` and a `suspected_main_thread_stall` flag (+ actionable `stall_hint`) when heartbeat is stale while `bridge.lock` timestamps under the same owner also stopped advancing within the 120 s lock grace (main-thread loop freeze signal — `stall_hint` explicitly warns NOT to run `reaper_setup`). It exposes `server_version`, `lua_bridge_build_version` / `eel2_bridge_build_version`, running `lua_script_sha256_prefix` / `eel2_script_sha256_prefix`, `expected_lua_sha256_prefix` / `expected_eel2_sha256_prefix`, `stale_lua_bridge` / `stale_eel2_bridge` and per-bridge identities (`matched`, `hash_mismatch`, `legacy_unversioned` for older bridges without hash field, `not_running`).
- `reaper_setup` (and `stainless-reaper-mcp setup`) never restarts REAPER or closes its project automatically. If live bridges are stale it returns `restart_required: true`, `stale_*_bridge: true` and clear instructions instead of only "already alive". Pass `reload_stale_bridges: true` (`--reload-stale-bridges` on CLI) to perform cooperative in-place reload: Lua loop consumes `stop.flag`, EEL2 loop exits on lock stop signal (writing `{}` marker), server confirms the old loop stopped before delegating a bootstrap `.lua` script for only the stale bridges. If old loop does not confirm stop in time (e.g. modal dialog), no second copy is started. `allow_reaper_restart` (default false) is accepted as an explicit intent flag, but full REAPER process restarts are never forced in order to protect open projects.

## Bridge lock ownership, standby survival and project-identity guard

Transport liveness and lock ownership are separate concerns:

- `heartbeat.json` freshness (`HEARTBEAT_STALE_MS = 5 s`) answers "is the bridge main loop ticking for transport right now?". During a main-thread modal/offline render `reaper.defer` does not run, so heartbeats freeze — that is normal.
- `bridge.lock` ownership grace (`LOCK_STALE_MS = 120 s` in both Lua and EEL2 bridges) protects lock ownership during main-thread blocks >30 s (real renders of 61–84 s stay under it, plus active render jobs on disk block reclaim in Lua). Both `bridge.lock` and `heartbeat.json` include `owner` and `project_file_path`.
- Startup refuses to create a second `defer` loop when a fresh non-stale lock exists (with an asymmetric exception for an `Untitled` `project_file_path: ""` foreign lock vs our saved non-empty project path).
- In `loop()`, a bridge that sees a foreign `bridge.lock` owner does **not** permanently `return` from `defer`. It enters **standby**: never deletes or overwrites a fresh foreign lock, never writes heartbeat and never processes `inbox/` commands while non-owner, and probes every ~2 s (`BRIDGE_LOCK_STANDBY` logged once in `bridge.log`). It reclaims (`BRIDGE_LOCK_RECLAIMED`) when:
  - the foreign lock age exceeds 120 s (or missing timestamp) and no `jobs/*.json` on disk has an active render state (`queued`/`rendering`/`running`); or
  - the foreign lock explicitly has `project_file_path == ""` (an `Untitled` scratch bridge) that is ≥5 s old while this bridge has a non-empty saved `project_file_path` and no active render job.
- **Project-identity envelope guard:** Rust `BridgeClient` attaches `expected_project_file` (from target root `heartbeat.json` `project_file_path`, falling back to `bridge.lock` `project_file_path`) to non-`bridge.ping`/`bridge.capabilities` requests. Both Lua (`process_file`) and EEL2 (`process_one_file_eel`) compare it against normalized active `EnumProjects(-1)` path (slash/case normalized on Windows) before invoking any handler and return `PROJECT_MISMATCH` with `{expected, actual}` details and zero handler side effects on mismatch (`retryable: true` so re-reading `project_get_info` and retrying after a legitimate tab switch recovers).

## Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` | `eel2` | Primary adapter (`eel2` or `lua`) |
| `STAINLESS_REAPER_MCP_EEL2_FALLBACK` | `true` | Route non-EEL2 commands to the Lua bridge automatically |
| `STAINLESS_REAPER_MCP_AUTO_SETUP` | `true` | Run background automatic REAPER/bridge setup on server startup (`false` or `0` disables) |
| `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP` | unset (`false`) | Set `1`/`true`/`yes`/`on` to disable startup auto-setup for this process (equivalent to CLI flag `--no-startup-auto-setup`; overrides `STAINLESS_REAPER_MCP_AUTO_SETUP=true`) |
| `STAINLESS_REAPER_MCP_REAPER_EXE` / `REAPER_EXE` | auto-detected | Explicit path to the REAPER executable used by automatic setup |
| `REAPER_UNIFIED_BRIDGE_DIR` | `%APPDATA%\REAPER\Scripts\reaper_unified_bridge_data` | Override bridge JSON/heartbeat root directory |
| `STAINLESS_REAPER_MCP_DISABLE_BRIDGE` | unset | Set to `1` (or `true`) to make Lua bridge exit immediately before creating directories, locks, heartbeats, `atexit` or `defer` loops. `render_via_cli` sets it for its child REAPER process alongside a `.stainless_disable_bridge` marker file in the child resource directory (also checked by Lua and EEL2 bridges) |
| `REAPER_UNIFIED_LOG_MAX_RESULT_BYTES` | `8192` (8 KiB) | Max `result_excerpt` bytes for non-blob oversized operation results (overridable live/persisted via `config_set` key `srm.log.max_result_bytes`, stored in `logs/srm_server_settings.json`). Opaque FX chunk results never write blob excerpts — they log `result_blob_summary` + `result_sha256` |
| `REAPER_UNIFIED_LOG_MAX_FILE_BYTES` | `67108864` (64 MiB) | Active `operations.jsonl` segment size before rotation into timestamped archives |
| `REAPER_UNIFIED_LOG_MAX_TOTAL_BYTES` | `268435456` (256 MiB) | Maximum combined size of all `operations*.jsonl` segments (active + rotated); oldest archives deleted to stay within cap. Lifecycle events (`server_started`) go to `logs/server_lifecycle.jsonl` and are excluded from `operations.jsonl` |
| `RUST_LOG` | `info` | Rust tracing filter (logs go to stderr only, never MCP stdio) |
| `REAPER_MCP_SURFACE` | `compact` | `compact` (21 anchor tools by default — plus `script_run` and `fx_batch_set_params` under `--profile mix`/`mixing` — + `reaper_tool_search`/`describe`/`call` in `tools/list`) or `typed` (all enabled domain tools in `tools/list`) |
| `REAPER_MCP_PROFILE` | `all` | Comma-separated domain profiles: `all`, `core`, `midi`, `mix`, `analysis` |
| `REAPER_MCP_READ_ONLY` | `false` | `true`/`1` exposes and allows only read-only tools (cannot be bypassed via meta calls) |

Equivalent CLI flags on the binary (`--surface`, `--profile`, `--read-only`) override these env vars and work with `install` too (written into generated client config `args`). Server-only flag `--no-startup-auto-setup` disables background startup auto-setup for that MCP process (not written by `install` by default — add it to client `"args"` manually on multi-session hosts). Compact meta-calls dispatch through the same `#[tool_router]` handlers and preserve target tool names in undo labels and the operation journal.

## Agent diagnostics and log rotation

AI agents can inspect what happened and why a call failed **without asking the user to open logs**, and even when REAPER or bridges are hung:

- **`bridge_get_operation_log`** — reads and aggregates `logs/operations.jsonl` directly from disk (bounded tail read from the end of the file, ordered newest-first; `recent_server_events` merges `logs/server_lifecycle.jsonl` with any legacy `server_started` rows so server restarts remain visible without polluting the operation journal). Large opaque arguments (`chunk`, `chunk_base64`, `state`, `data_base64`, `code` >2 KiB, arrays `notes`/`events`/`commands` >32 items) are logged redacted (`omitted_bytes`/`sha256`/`preview` or `count`/`preview_first`, total `arguments` capped at ~8 KiB). Pairs `operation_started`/`operation_finished` by `operation_id` and classifies each operation as `succeeded`, `failed` or `unfinished` (in-flight, crashed, or hung >30s). Returns `error_code`, `error_message`, `outcome_unknown`, duration and a ready `diagnosis_hint` explaining how to recover.
  - Common usage: `{"only_errors": true, "limit": 20}` for recent errors; `{"tool": "midi", "only_errors": true}` for one domain; `include_arguments: true` or `include_results: true` for full payloads.
- **`bridge_get_logs`** — reads bridge state and logs from files without talking to REAPER: Lua `bridge.log` tail (`only_error_lines: true` filters error/timeout lines), Lua and EEL2 `heartbeat` age/alive, pending `inbox` requests, commands currently in `processing/` (if non-empty and heartbeat is stale, the bridge is likely blocked on a modal dialog inside that command), outbox leftovers and `last_auto_setup_report`.

### Log rotation (≤ 256 MiB operations cap + separate lifecycle log)

- Active journal `<bridge_root>/logs/operations.jsonl` rotates when it would exceed `max_file_bytes` (default **64 MiB**) into a new timestamped archive `operations-<13-digit-ms>-<n>.jsonl`.
- After rotation/append (and in a **startup sweep** when the server starts), if total bytes of all `operations*.jsonl` files exceed `max_total_bytes` (default **256 MiB = 268,435,456 bytes**), **oldest rotated archives are deleted first**. The active file is never rewritten or deleted mid-run (the invariant `max_file_bytes ≤ max_total_bytes / 4` guarantees budget can always be met via archives).
- Counters are cached in memory and updated O(1) per write; appends use O_APPEND line writes and `flush()`. As before, any logging error is non-fatal and never fails the user's tool call.

## Bug reporting for AI agents

Agent `instructions` and `reaper_guide` instruct agents to report suspected bugs and unexpected errors to **https://github.com/stan220/stainless-reaper-mcp** (open a new issue: `https://github.com/stan220/stainless-reaper-mcp/issues/new`). Agents are guided to:
- gather read-only context first with `bridge_get_operation_log` (`only_errors: true`) and `bridge_get_logs`;
- include server/bridge versions, adapter (`lua`/`eel2`), tool + arguments, expected vs actual result and `outcome_unknown` state;
- **ask the user's consent before filing an issue** (the server itself makes zero network connections) and redact personal paths, project names and file contents unless the user approves.
