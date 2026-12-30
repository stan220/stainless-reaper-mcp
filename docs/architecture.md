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
- `bridge_get_status` exposes `server_version`, `lua_bridge_build_version` / `eel2_bridge_build_version`, running `lua_script_sha256_prefix` / `eel2_script_sha256_prefix`, `expected_lua_sha256_prefix` / `expected_eel2_sha256_prefix`, `stale_lua_bridge` / `stale_eel2_bridge` and per-bridge identities (`matched`, `hash_mismatch`, `legacy_unversioned` for older bridges without hash field, `not_running`).
- `reaper_setup` (and `stainless-reaper-mcp setup`) never restarts REAPER or closes its project automatically. If live bridges are stale it returns `restart_required: true`, `stale_*_bridge: true` and clear instructions instead of only "already alive". Pass `reload_stale_bridges: true` (`--reload-stale-bridges` on CLI) to perform cooperative in-place reload: Lua loop consumes `stop.flag`, EEL2 loop exits on lock stop signal (writing `{}` marker), server confirms the old loop stopped before delegating a bootstrap `.lua` script for only the stale bridges. If old loop does not confirm stop in time (e.g. modal dialog), no second copy is started. `allow_reaper_restart` (default false) is accepted as an explicit intent flag, but full REAPER process restarts are never forced in order to protect open projects.

## Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `STAINLESS_REAPER_MCP_BRIDGE_ADAPTER` | `eel2` | Primary adapter (`eel2` or `lua`) |
| `STAINLESS_REAPER_MCP_EEL2_FALLBACK` | `true` | Route non-EEL2 commands to the Lua bridge automatically |
| `STAINLESS_REAPER_MCP_AUTO_SETUP` | `true` | Run background automatic REAPER/bridge setup on server startup (`false` or `0` disables) |
| `STAINLESS_REAPER_MCP_REAPER_EXE` / `REAPER_EXE` | auto-detected | Explicit path to the REAPER executable used by automatic setup |
| `REAPER_UNIFIED_BRIDGE_DIR` | `%APPDATA%\REAPER\Scripts\reaper_unified_bridge_data` | Override bridge JSON/heartbeat root directory |
| `REAPER_UNIFIED_LOG_MAX_RESULT_BYTES` | `65536` | Max result bytes embedded verbatim in operation log (oversized results stored as excerpts) |
| `REAPER_UNIFIED_LOG_MAX_FILE_BYTES` | `67108864` (64 MiB) | Active `operations.jsonl` segment size before rotation into timestamped archives |
| `REAPER_UNIFIED_LOG_MAX_TOTAL_BYTES` | `1073741824` (1 GiB, ~1 GB) | Maximum combined size of all `operations*.jsonl` segments (active + rotated); oldest archives deleted to stay within cap |
| `RUST_LOG` | `info` | Rust tracing filter (logs go to stderr only, never MCP stdio) |
| `REAPER_MCP_SURFACE` | `compact` | `compact` (21 anchor tools by default — plus `script_run` and `fx_batch_set_params` under `--profile mix`/`mixing` — + `reaper_tool_search`/`describe`/`call` in `tools/list`) or `typed` (all enabled domain tools in `tools/list`) |
| `REAPER_MCP_PROFILE` | `all` | Comma-separated domain profiles: `all`, `core`, `midi`, `mix`, `analysis` |
| `REAPER_MCP_READ_ONLY` | `false` | `true`/`1` exposes and allows only read-only tools (cannot be bypassed via meta calls) |

Equivalent CLI flags on the binary (`--surface`, `--profile`, `--read-only`) override these env vars and work with `install` too (written into generated client config `args`). Compact meta-calls dispatch through the same `#[tool_router]` handlers and preserve target tool names in undo labels and the operation journal.

## Agent diagnostics and log rotation

AI agents can inspect what happened and why a call failed **without asking the user to open logs**, and even when REAPER or bridges are hung:

- **`bridge_get_operation_log`** — reads and aggregates `logs/operations.jsonl` directly from disk (bounded tail read from the end of the file, ordered newest-first). Pairs `operation_started`/`operation_finished` by `operation_id` and classifies each operation as `succeeded`, `failed` or `unfinished` (in-flight, crashed, or hung >30s). Returns `error_code`, `error_message`, `outcome_unknown`, duration and a ready `diagnosis_hint` explaining how to recover.
  - Common usage: `{"only_errors": true, "limit": 20}` for recent errors; `{"tool": "midi", "only_errors": true}` for one domain; `include_arguments: true` or `include_results: true` for full payloads.
- **`bridge_get_logs`** — reads bridge state and logs from files without talking to REAPER: Lua `bridge.log` tail (`only_error_lines: true` filters error/timeout lines), Lua and EEL2 `heartbeat` age/alive, pending `inbox` requests, commands currently in `processing/` (if non-empty and heartbeat is stale, the bridge is likely blocked on a modal dialog inside that command), outbox leftovers and `last_auto_setup_report`.

### Log rotation (≤ 1 GB cap)

- Active journal `<bridge_root>/logs/operations.jsonl` rotates when it would exceed `max_file_bytes` (default **64 MiB**) into a new timestamped archive `operations-<13-digit-ms>-<n>.jsonl`.
- After rotation/append (and in a **startup sweep** when the server starts), if total bytes of all `operations*.jsonl` files exceed `max_total_bytes` (default **1 GiB = 1,073,741,824 bytes**, i.e. ≤ ~1 GB), **oldest rotated archives are deleted first**. The active file is never rewritten or deleted mid-run (the invariant `max_file_bytes ≤ max_total_bytes / 4` guarantees budget can always be met via archives).
- Counters are cached in memory and updated O(1) per write; appends use O_APPEND line writes and `flush()`. As before, any logging error is non-fatal and never fails the user's tool call.

## Bug reporting for AI agents

Agent `instructions` and `reaper_guide` instruct agents to report suspected bugs and unexpected errors to **https://github.com/stan220/stainless-reaper-mcp** (open a new issue: `https://github.com/stan220/stainless-reaper-mcp/issues/new`). Agents are guided to:
- gather read-only context first with `bridge_get_operation_log` (`only_errors: true`) and `bridge_get_logs`;
- include server/bridge versions, adapter (`lua`/`eel2`), tool + arguments, expected vs actual result and `outcome_unknown` state;
- **ask the user's consent before filing an issue** (the server itself makes zero network connections) and redact personal paths, project names and file contents unless the user approves.
