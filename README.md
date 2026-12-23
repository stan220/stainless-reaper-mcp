# Stainless REAPER MCP

[![Build](https://github.com/stan220/stainless-reaper-mcp/actions/workflows/build.yml/badge.svg)](https://github.com/stan220/stainless-reaper-mcp/actions/workflows/build.yml)

**Built for AI assistants and coding agents:** **Claude Code**, **ChatGPT** (Codex / MCP-enabled clients), **Kimi**, Cursor, and other clients supporting the **Model Context Protocol (MCP)**.

**Recommended REAPER version:** **REAPER 7.86+** (developed and verified on REAPER 7.86). It also works on earlier REAPER versions — most tools run fine, while individual tools or API catalog methods that call newer ReaScript APIs (for example `GetTakeMarkerInfo`/`SetTakeMarkerInfo`, added in 7.86) simply fail or are unavailable there. On versions older than 7.86 use the **Lua adapter** (`STAINLESS_REAPER_MCP_BRIDGE_ADAPTER=lua`), because the full native EEL2 bridge compiles the 555-method catalog statically and requires 7.86+.

Unified Model Context Protocol (MCP) server for **REAPER** written in **Rust**, paired with self-contained **Lua** and **EEL2** ReaScript bridges running inside REAPER.

- **272 tools**: 268 canonical domain tools covering project/transport, tracks, sends and routing, MIDI, track and take FX, items/takes, markers/regions/tempo, rendering, envelopes and automation, mixing and mastering, closed-loop analysis and parameter tuning, measurement, composition and instrument library workflows, plus 4 agent/bridge tools (`reaper_guide`, `reaper_api_list`, `reaper_api_call`, `bridge_get_capabilities`).
- **122 native EEL2 bridge commands** (tracks, items, sends, FX, MIDI, selection, transport, markers, take FX, capabilities and the ReaScript API catalog), with Lua fallback for the rest.
- **One canonical tool set** with no duplicate aliases and consistent native parameter types (arrays and objects are native JSON, not double-encoded strings where supported).
- **Zero Python at runtime**: the server and bridges never spawn a Python interpreter, worker, or CLI.
- **No network listeners, proxies or background services**: communication between the Rust process and REAPER uses an atomic local file-based JSON protocol (`version: 4`).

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

By default, commands supported natively by the EEL2 bridge (122 bridge commands) run there; the remaining commands automatically fall back to the Lua bridge. Both bridges run inside REAPER using the deferred script model. Set `STAINLESS_REAPER_MCP_EEL2_FALLBACK=false` to enforce strict native-only EEL2 routing (commands without an EEL2 native handler then return `UNKNOWN_COMMAND` instead of running in Lua).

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
| Mixing | 35 built-in style profiles for track mixing, mastering chains and corrective `fix` mode, local mix recipes (capture/diff/rebuild), closed-loop `fx_tune_param` and `verify_change` |
| Composition & drums | drum step-grid DSL engine (humanization, swing, meters, kick L/R alternation, golden-rule velocity spacing), guitar/bass/keys riff engine, band jam builder, song sheet planner (`check`/`show`/`approve`/`draft`), chops, chord progressions, loop loading |
| Instruments & tools | named instrument chain library and plugin-cache discovery, performance audition MIDI, audio folder loop scanning, sandboxed Lua script runner, batch command execution, action list/run |
| Agent onboarding & ReaScript API | Every client receives built-in REAPER/agent **server `instructions`** in the MCP `initialize` response; `reaper_guide` returns the full REAPER concepts + workflows manual; `reaper_api_list` / `reaper_api_call` expose **555 verified ReaScript API methods** natively in both Lua and EEL2 (positional `args` array, `{method, ret, out}` result, `dry_run` and named undo `MCP: reaper_api_call` for mutating methods); `bridge_get_capabilities` reports live command lists of both bridges |

## Safety and mutation model

- Project mutations validate all arguments **before** writing, including range and entity-existence checks.
- Most mutating tools support `dry_run: true` to return a structured plan without changing the project, selection, or creating an undo step.
- Real project edits run inside named undo points labelled `MCP: <snake_case_tool_name>`.
- Mutations read back actual state from REAPER after applying changes and return the confirmed values.
- A detailed append-only JSONL operation journal (`operation_started` / `operation_finished`, arguments, before/after project snapshots, duration, success) is written to `<bridge_root>\logs\operations.jsonl`. Logging failure never breaks a command.

## Building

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
  - Builds release binaries for **Windows x86_64** (`.exe` + `.zip`), **Linux x86_64** (Ubuntu 22.04 baseline, `.tar.gz`), **macOS Apple Silicon** (`aarch64`, `.tar.gz`) and **macOS Intel** (`x86_64`, `.tar.gz`). Every archive bundles the server binary together with `bridge/stainless_reaper_mcp_bridge.lua`, `bridge/stainless_reaper_mcp_bridge.eel`, README and licenses.
  - On every push to the default branch, updates a **rolling dev pre-release** tagged with the `-dev` version from `Cargo.toml` (currently `v0.2.0-dev`) and attaches `SHA256SUMS.txt`. Stale `-dev` pre-releases are cleaned up.
- **`release.yml` (Release)** — manual release, no tag pushes needed from your machine:
  1. Open **GitHub → Actions → Release → Run workflow** and enter a version like `0.2.0`.
  2. `prepare` validates `X.Y.Z`, bumps `Cargo.toml`/`Cargo.lock` via `scripts/set-version.sh`, creates commit `Release 0.2.0` and tag `v0.2.0`, then commits the next dev version (`0.2.1-dev`) and pushes branch and tag in one push.
  3. `build` reuses `build.yml` against the tag; `publish` creates a permanent **latest** GitHub Release with `--generate-notes` release notes, all platform archives and `SHA256SUMS.txt`.

Releases use only the built-in `GITHUB_TOKEN` (`contents: write` is scoped per job); no extra secrets are required.

## REAPER bridge setup

Bridges live in `bridge/`:

- `bridge/stainless_reaper_mcp_bridge.lua`
- `bridge/stainless_reaper_mcp_bridge.eel`

To install them into REAPER:

1. Copy both files into your REAPER Scripts directory (typically `%APPDATA%\REAPER\Scripts\`), or reference them in place.
2. In REAPER open **Actions → Show action list…**, click **New action → Load ReaScript…** and load both files. Assign a shortcut or toolbar button (for example to run them on startup or restart them together).
3. Run both scripts so the deferred loops are active (you can also configure them to run at REAPER startup via SWS/startup action or script auto-run).
4. Verify heartbeat: call the `get_status` MCP tool — it reports `alive: true` and `lua_adapter_alive: true`.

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
| `RUST_LOG` | `info` | Rust tracing filter (logs go to stderr only, never MCP stdio) |

## MCP client configuration

Add the server to your MCP client configuration (stdio transport):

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
