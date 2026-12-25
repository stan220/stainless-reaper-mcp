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

By default, commands supported natively by the EEL2 bridge (127 bridge commands) run there; the remaining commands automatically fall back to the Lua bridge. Both bridges run inside REAPER using the deferred script model. Set `STAINLESS_REAPER_MCP_EEL2_FALLBACK=false` to enforce strict native-only EEL2 routing (commands without an EEL2 native handler then return `UNKNOWN_COMMAND` instead of running in Lua).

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
| `REAPER_MCP_SURFACE` | `compact` | `compact` (21 anchor tools + `reaper_tool_search`/`describe`/`call` in `tools/list`) or `typed` (all enabled domain tools in `tools/list`) |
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
