# Development

Back to [README](../README.md)

**Developer workflow only.** Users and AI agents installing or running the server do **not** need to compile from source — download prebuilt release assets as described in [Installation](installation.md).

## Core scope rule: REAPER mechanisms and stock plugins only

**Postulate (mandatory for all SRM changes):** SRM core supports REAPER native APIs and stock Cockos plugins (ReaEQ, ReaComp, etc.) only. Do **not** add third-party VST-specific logic to SRM core — no vendor plugin format parsers, product magics, internal DSP State JSON schemas, vendor parameter key names, or plugin-brand-specific branches in `src/` or `bridge/` (and no vendor-specific Cargo dependencies pulled in solely for a plugin format). Hardcoding one vendor's plugin internals makes SRM unsuitable or confusing for users who do not own that plugin and creates a maintenance tail of plugin-version breakage.

- Third-party VST-specific mastering/mixing tools live in **separate companion MCP servers** outside the SRM repository (e.g. `stainless-mastering-mcp`) that call SRM's public generic MCP tools (`fx_get_chunk`, `fx_set_chunk`, `fx_get_chain`, `fx_set_param`, `script_run`) over stdio MCP. Vendor-specific bugs belong there (or in user scripts/skills), never in SRM core.
- Generic REAPER bugs (rendering, routing, `render_via_cli`, track chunk round-trips) must be fixed using **generic REAPER mechanisms** that work for any plugin.

## Building

Requirements: Rust toolchain (edition 2024, `rust-version = 1.88` or newer). Tested on Windows.

```bash
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
```

Release binary: `target/release/stainless-reaper-mcp` (Windows: `target\release\stainless-reaper-mcp.exe`).

## Tests

The repository includes Rust unit tests (WAV/DSP, path safety, schemas, normalization) and integration tests that execute the real Lua bridge inside an embedded Lua 5.4 VM with ReaScript mocks:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

### Live Windows REAPER functional tests

`tests/live/reaper_windows_e2e.py` (stdlib Python 3 on Windows) exercises the compiled MCP server against a real, isolated Windows REAPER instance. It downloads the REAPER x64 installer and extracts it with `7z` without running the installer (or copies an existing install via `--reaper-exe`), passes `-cfgfile` pointing to a temporary resource directory and isolated `APPDATA` so bridge roots never overlap the user's real `%APPDATA%\REAPER`, dismisses startup/evaluation dialogs via Win32, and drives MCP over stdio.

It verifies:
- bridge liveness and `script_sha256_prefix` match on both Lua and EEL2 adapters;
- native EEL2 routing vs safety Lua fallback (`item.take_set_pitch`/`take_rename`, `marker.add_region`, `project.undo`, `transport.set_metronome`);
- `reaper_tool_call` `dry_run` guards (`DRY_RUN_UNSUPPORTED`, `DESCRIBE_REQUIRED`) and `transport_control` dry-run;
- `script.run` timeout and bridge recovery, legacy tool aliases and `reaper_setup` on live bridges;
- EEL2 cooperative stop (`stop.flag` + owner-bound `stop_ack.txt`) and `.cancel` tombstone at-most-once behavior after timeout and bridge restart;
- official fixed-lane fields (`fixed_lanes` summary from `I_FREEMODE`/`C_LANEPLAYS:N`);
- structure/batch/freeze lifecycle and feature roadmap checks (`project_get_structure`, `send_batch_*`, `item_batch_apply`, `track_freeze` sync/async, `compare_audio_files`, `fx_tune_multi`, `verify_audio`);
- **extended suites** in `tests/live/reaper_extended_suites.py` (stdlib only, run inside the same REAPER instance, strategy and rationale in [Testing strategy](testing-strategy.md)):
  - `lua_eel2_native_command_parity_matrix` — 100 of 103 `EEL2_NATIVE_COMMANDS` executed on both Lua and EEL2 adapters from identical A/B `.rpp` reloads, comparing normalized bridge responses and native-Lua post-state snapshots (3 documented skips; anti-drift partition check against `EEL2_NATIVE_COMMANDS`);
  - stock-REAPER field regressions (#34/#37 render format + stem parity + `preserve_dirty` verified via on-disk RIFF headers and sample peaks, #24 send-fed return track non-silent + mute/solo restoration, #33/#35 non-UTF-8 JSON transport + `chunk_base64`/`state` round-trips with zero `outbox` orphans, #29 `script_run` mode-0 block + warnings/`output_tail` preservation + `atomic_undo` rollback, #25/#21/#38 ReaEQ band count + non-linear FX envelope PT + `envelope_evaluate` domain, #39 real EEL2 parser executed on decimal-comma strings, #40 concurrent setup processes + owner-scoped Lua `stop.flag` + lock grace during a 6.5 s main-thread stall);
  - new live field regressions for #41 (`issue41_setup_render_guard_and_auto_setup_opt_out`: active `rendering` job file blocks MCP `reaper_setup` and CLI `setup` with zero `stop.flag`/bootstrap/lock/process side effects; `--no-startup-auto-setup` and `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1` suppress startup auto-setup even with `STAINLESS_REAPER_MCP_AUTO_SETUP=true`, positive control default runs), #42 (`issue42_token_economy_and_journal_live`: FX chunk `output_path`/`chunk_path`/`summary_only`, compact/fields rows, `append` track indices verified natively, `bridge_batch_execute` MCP names, real `RemoveTrackSend` bad-argument ReaScript signature, `compare_audio_files` `diff_only`, journal `server_started` split and >2 KiB `code` redaction) and #43 (`issue43_cli_render_and_offline_mix_live`: `render_stems` manifest, offline stem sum -6.02 dB peak oracle, `render_via_cli` child render non-silent & peak-matched to bridge render with live lock/bridge unblocked, isolated child `reaper.ini` (Dummy Audio/MIDI disabled) and bridge kill-switch (#47), continuous heartbeat/`bridge.lock` staleness sampling < 5 s and stable lock owner across async+sync CLI renders + 3 s post-window, item-less audio return stem via `render_via_cli` matching bridge stem peak within 1.0 dB with `render_delay_seconds` pre-roll echo, and `slow_render: false` without `slow_render_warning`/`retry_advice` on CLI results, sync CLI stems, `track_job_cancel` idempotency), #44 (`issue44_plan_execute_and_calls_live`: `reaper_api_call` named `track_index` alias, real-bridge `api` dry-run preflight aborts group with mutating step 0 untouched and `lua_signature` in error, greedy grouping stats with `$ref` break + `expect` + `lua` + offline `tool`, 20 `bridge` steps in 1 `batch.execute` round-trip, `on_error: "continue"` `dependency_failed` skip, `calls` read-only undo-block skip + `output_results_json_path`), #45 (`issue45_track_guid_selectors_live`: stale-index reorder survival via `track_guid`, `track_batch_configure`/`fx_*`/`send_batch_*` `track_guid` writes verified natively, `track_guids` in `render_stems`, `INVALID_PARAMETER`/`TRACK_GUID_NOT_FOUND`/`AMBIGUOUS_TRACK_NAME` candidates, unique `track_name`) and #46 (`issue46_render_metrics_and_compare_live`: sync `analyze`+`compare_to` `lufs_delta_db`/`summary_text` and `mutes_verified`, `metrics_only` implied analyze and compact fields, `analyze_window` trim, pre-render `INVALID_PARAMETER` on missing baseline, async `track_job_status` cached metrics persisted into `jobs/<id>.json` `result` without internal markers);
  - three agent journeys (FX + Volume envelope → ~6 dB rendered peak change; save → close tab → reopen → param/envelope persistence → freeze/unfreeze; `.mid` insert → ReaSynth VSTi → non-silent stem render);
  - additional safety/item checks (live `item_glue` real glue of contiguous stock audio items into one WAV item, live `--read-only` MCP client proving mutating calls via meta `reaper_tool_call`, legacy aliases and direct typed `tools/call` never change project state while read-only calls still work, and a parametrized `dry_run` invariant verifying selected tools that declare `dry_run` never return `DRY_RUN_UNSUPPORTED` nor mutate any project state/cursor/notes/render format).

Offline `cargo test` additionally covers: `plan_execute` `$ref`/`expect`/grouping/budget unit tests + MCP stdio tests with fake `batch.execute` bridge (batching, preflight zero live commands, continue skip, `calls` quick wins), Lua VM tests for `reaper.api_call` named args/friendly aliases and `batch.execute` dry-run preflight calling zero target ReaScript functions, `track_guid`/`track_name` Lua selector resolution (`TRACK_GUID_NOT_FOUND`/`AMBIGUOUS_TRACK_NAME`/`batch.execute` preflight) and planner tests, pure-Rust `render_metrics` ground-truth tests and `track_job_status` cached job analysis integration test, plus pure-Rust `mix_stems_offline` sample-level ground-truth oracles (gain/pan/mute/piecewise automation/manifest relative fader/window slicing, float32/int24 RIFF headers), `render_cli` supervisor tests with real child processes (success/failure backup restore & stderr tail/timeout kill/cancel marker kill), `track_job_cancel` live child PID kill over MCP stdio, `track_job_status` poll-timeout success contract and `slow_render` fields over MCP stdio, `config_get`/`config_set` `srm.log.max_result_bytes` persistence, journal argument redaction and blob summary tests, universal `FieldProjection` / FX chunk file mode / compact preset / `compare_audio_files` projection integration tests over MCP stdio with fake bridge, `script_run` official ReaScript signature hints (including `GetSetProjectNotes` outside 569 catalog), Lua lock standby/reclaim/`PROJECT_MISMATCH` VM tests, and setup render guard / bridge-mediated delegation / startup opt-out unit tests. Also covered previously: PNG/spectrogram rendering (`ab_plots` CRC/Adler/zlib structural decode, spectral peak bin accuracy, diff/determinism), ground-truth `compare_to_reference` and BS.1770 LRA gates via a disk fake bridge and synthetic WAVs, a mass MCP smoke test where every domain tool's schema-generated required args pass its own `reaper_tool_call` validator (no `unknown_fields`/`missing_required`), an `--read-only` sweep proving every mutating domain tool is blocked via meta calls with zero bridge requests, `reaper_api_list` schema↔Lua `allowed_keys` equality, and Lua VM tests for `item.glue` source/duplicate/count/dry-run guards and `item.add_reverse_reverb` planning/validation gates.

Opt-in commercial VST checks (`--include-vst`, never enabled in CI because of licenses) run the field regressions on user-installed plugins on a workstation with licenses:

```powershell
python tests/live/reaper_windows_e2e.py `
  --binary target/release/stainless-reaper-mcp.exe `
  --reaper-exe "C:/path/to/reaper.exe" `
  --include-vst --vst-fx-name "Ozone 9,Neutron 5"
```

`--vst-fx-name` defaults to `Ozone` (env `REAPER_E2E_VST_FX`). See [docs/testing-strategy.md](testing-strategy.md) for the manual Ozone/Neutron pre-release checklist and the rules for adding new parity or regression cases.

Probes for formerly open issues (EEL2 `item.set_fade` fractional `-0.5` validation parity and leftover `stop.flag` killing a new EEL2 instance) are gated with `--strict-known-issues` in the workflow so any regression fails CI; both are expected to pass now. The workflow also passes `--include-hang-probe` to verify live that the script hang scenario now times out cleanly instead of hanging REAPER's main thread (the probe only force-kills isolated REAPER if it actually hangs). Nothing is saved to `.rpp` and the temp directory is deleted on exit.

Local example:

```bash
cargo build --release --locked
python tests/live/reaper_windows_e2e.py --binary target/release/stainless-reaper-mcp.exe --reaper-exe "C:/path/to/reaper.exe"
# Omit --reaper-exe to download and 7z-extract the installer (requires 7-Zip; version via REAPER_E2E_REAPER_VERSION, default 7.86).
```

### Live Linux REAPER functional tests (Xvfb + Dummy Audio)

The same `tests/live/reaper_windows_e2e.py` script also runs on **Linux** (filename kept for CI compatibility). It downloads and extracts the official Linux `reaper7.x.tar.xz` via stdlib `tarfile`, runs REAPER with isolated `-cfgfile`/`APPDATA`, sets `linux_audio_mode=2` (Dummy Audio — prevents the modal `Error opening devices` dialog) and uses a minimal ctypes X11/XTest guardian (`LinuxDialogGuardian`) that closes only `About REAPER` and records ReaScript error dialogs.

Requires `xvfb`, `libgtk-3-0` (Ubuntu 24.04: `libgtk-3-0t64`) and `libxtst6`:

```bash
sudo apt-get install -y xvfb libgtk-3-0t64 libxtst6
cargo build --release --locked
xvfb-run -a -s "-screen 0 1280x800x24" python3 tests/live/reaper_windows_e2e.py \
  --binary target/release/stainless-reaper-mcp \
  --report /tmp/reaper-linux-e2e.json
```

On Linux the core checks gate CI and all run (including parity matrix, field regressions, agent journeys, live `item_glue`, live `--read-only` client and `dry_run` invariants); the Windows-specific non-gating probes (`--strict-known-issues` / `--include-hang-probe`) are run by the Windows job. CI runs this automatically in **`.github/workflows/reaper-linux-functional.yml` (`REAPER Linux Functional`)** on `ubuntu-latest` with a JSON report artifact.

## Tool-surface benchmark

**UTF-8 everywhere on stdio and bridge JSON:** MCP stdio and the bridge file JSON protocol use UTF-8 exclusively. On Windows Python, `subprocess.Popen(..., text=True)` defaults to locale encoding (`cp1251` on Russian Windows), which decodes UTF-8 `—` into mojibake `вЂ”` — always pass `encoding="utf-8"` explicitly when spawning the server or reading bridge JSON files from Python.

`scripts/mcp_surface_eval.py` (stdlib Python 3, dev-only) compares `compact`/`typed`, profile and `--read-only` surfaces over real MCP stdio against the 291-tool legacy baseline, and can run an LLM tool-selection eval with simulated bridge calls:

```bash
cargo build
python3 scripts/mcp_surface_eval.py --mode static
```

## CI builds and releases (GitHub Actions)

Main CI and release workflows under `.github/workflows/` (plus `reaper-linux-functional.yml` described above):

- **`reaper-windows-functional.yml` (REAPER Windows Functional)** — runs on pushes to `main` and `fix/code-review-fixes`, pull requests and manually:
  - runs `cargo test --locked` and `cargo clippy --all-targets -- -D warnings` on `windows-latest` (the native Windows unit-test job complements Linux-only tests in `build.yml`);
  - builds the release MCP binary on `windows-latest`, downloads REAPER Windows x64, and runs `tests/live/reaper_windows_e2e.py` against an isolated REAPER instance on the runner, uploading the JSON report as an artifact.

- **`build.yml` (Build)** — runs on pushes to `main`/`master`, pull requests and manually (`workflow_dispatch`), and is reusable (`workflow_call`).
  - Runs unit/integration tests (`cargo test --locked`) on Linux.
  - Builds release binaries for **Windows x86_64** (`.exe` + `.zip`), **Linux x86_64** (Ubuntu 22.04 baseline, `.tar.gz`) and **macOS** (`macos-latest`, `.tar.gz`). Every archive bundles the server binary together with `bridge/stainless_reaper_mcp_bridge.lua`, `bridge/stainless_reaper_mcp_bridge.eel`, README and licenses.
  - On every push to the default branch, updates a **rolling dev pre-release** tagged with the `-dev` version from `Cargo.toml` and attaches `SHA256SUMS.txt`. Stale `-dev` pre-releases are cleaned up.
- **`release.yml` (Release)** — manual release, no tag pushes needed from your machine:
  1. Open **GitHub → Actions → Release → Run workflow** and enter a version like `1.2.0`.
  2. `prepare` validates `X.Y.Z`, bumps `Cargo.toml`/`Cargo.lock` via `scripts/set-version.sh`, creates commit `Release 1.2.0` and tag `v1.2.0`, then commits the next dev version (`1.2.1-dev`) and pushes branch and tag in one push.
  3. `build` reuses `build.yml` against the tag; `publish` creates a permanent **latest** GitHub Release with `--generate-notes` release notes, all platform archives and `SHA256SUMS.txt`.

Releases use only the built-in `GITHUB_TOKEN` (`contents: write` is scoped per job); no extra secrets are required.
