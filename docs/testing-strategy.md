# Testing strategy (ROI-first, risk-based)

Back to [Development](development.md) · Related: [Architecture](architecture.md), [Tools](tools.md)

## Core decision: do NOT chase 100% live E2E coverage

Stainless REAPER MCP has three execution layers (Rust MCP server, Lua ReaScript bridge, EEL2 ReaScript bridge) communicating over atomic file-based JSON v4 inside a running REAPER GUI process.

Covering every MCP tool and every validation branch through live REAPER is **not cost-effective**:

1. **Validation branches are already cheap to test offline.** `tests/lua_bridge.rs` runs the real Lua bridge inside an embedded Lua 5.4 VM (`mlua`) with ReaScript mocks and touches Lua bridge handlers offline. Re-testing every invalid `track_index` or enum value through a GUI REAPER process on a Windows VM repeats what mocks already prove, with orders of magnitude slower feedback and higher flakiness.
2. **Live E2E cost scales with wall-clock side effects, not assertion count.** Real renders, freezes, FX parameter settles, modal dialogs and bridge restarts all run on REAPER's main/defer threads. Growing a live suite into hundreds of independent REAPER launches or full-length renders blows the CI job timeout (`reaper-windows-functional.yml` allows 35 min for build + live run) and produces flaky failures that erode trust.
3. **Real field bugs do not distribute uniformly across tools.** Reviewing closed field issues (#19–#38) shows recurring root causes that mocks structurally cannot catch:
   - adapter divergence (EEL2 handler behavior differing from Lua while offline tests only check EEL2 source strings and parenthesis balance);
   - real VST/VST3 parameter behavior (async settle, cached getters, locale-formatted display values, `GetParamNormalized` vs `GetParam` vs envelope `PT` domains);
   - binary/non-UTF-8 state chunks breaking JSON transport into orphaned `outbox/*.json` files and 5 s `BRIDGE_TRANSPORT_ERROR` timeouts;
   - routing/render semantics (Solo-In-Place vs mute on send-fed return tracks, WAV sink format bytes, stem render format parity);
   - undo/dialog/selection side effects on main-thread modals and deferred project/tab teardown.
   Commercial plugins involved in the worst reports (iZotope Ozone 9, Neutron 5) cannot be installed on GitHub-hosted runners (licenses, activation, module cache), so "full live coverage" is physically unreachable in CI anyway and would give false confidence.

**Principle:** keep exhaustive logic/validation coverage in Rust unit tests and the Lua VM harness; spend live E2E budget on the three things only a real REAPER proves — **EEL2↔Lua native parity**, **regressions of observed field failures on stock REAPER components**, and **a few realistic end-to-end agent journeys verified against actual audio/project state**.

## The test pyramid as implemented

| Layer | Where | Speed / where it runs | What belongs here | What it cannot prove |
|---|---|---|---|---|
| Rust unit & integration | `src/**` `#[test]`, `tests/consolidated.rs`, `surface.rs`, `legacy_aliases.rs`, `lanes.rs`, `cli.rs` + fake bridge in `src/server.rs` | Milliseconds–seconds; Linux + Windows CI | Argument mapping, consolidated action→command plans, schemas/surface/read-only, routing tables, WAV/DSP/math, logs/rotation, MCP stdio behavior against fake bridge | Real ReaScript API semantics or Lua/EEL2 bridge handlers |
| Lua bridge in embedded VM | `tests/lua_bridge.rs` (`mlua` Lua 5.4 + `reaper` mocks) | ~12 s per full run; Linux + Windows CI | Lua handler logic branches, validation errors, sandbox behavior, error shapes, undo/rollback logic | EEL2 code, real REAPER plugin/render/modal behavior |
| EEL2 static checks | `src/bridge/client.rs` (`client.rs` unit tests) | Instant; every `cargo test` | Command table membership, dispatch string presence, paren balance, targeted regression substrings | **Runtime EEL2 correctness** — substring checks alone do not prove an EEL2 handler computes the right values (see preset bug below) |
| Live isolated REAPER | `tests/live/reaper_windows_e2e.py` + `tests/live/reaper_extended_suites.py` | Single disposable REAPER 7.86 instance; Windows CI (`reaper-windows-functional.yml`) | EEL2 execution, adapter routing/fallback, cooperative stop/cancel/timeout, real FX/envelopes/chunks, real render files, `.rpp` save/open persistence | Commercial VSTs by default (covered opt-in on local machines) |

### Live harness architecture rules (both Windows CI and local runs)

- **One REAPER session per `run_all`, not one per check.** All core and extended suites run inside the same isolated REAPER process (`-cfgfile` + isolated `APPDATA` + `REAPER_UNIFIED_BRIDGE_DIR`), started before checks and torn down at the end.
- **Order matters:** core checks → extended parity/regression/journey suites → non-gating probes → optional hang probe (`--include-hang-probe`, last because it may force-kill REAPER).
- **Isolation and cleanup:** each suite creates tracks under a known name prefix (e.g. `E2E Reg `, `E2E J1 `, `Parity `) and deletes them via prefix in `finally` (`safe_delete_tracks` — cleanup failures never mask the real assertion failure).
- **Describe before mutating calls:** non-read-only `reaper_tool_call` returns `DESCRIBE_REQUIRED` until `reaper_tool_describe` unlocks the tool. `reaper_tool_describe` accepts **at most 20 names per call** — `describe_tools()` batches by 20.
- **UTF-8 everywhere:** all bridge files, `.rpp`/JSON and MCP stdio use explicit `encoding="utf-8"`. Never rely on Windows Python locale default (`cp1251` mojibake trap).
- **No modal traps in fixture code:**
  - Never call `reaper.Main_SaveProject(0, ...)` on an unsaved project — it opens a modal Save As dialog that blocks main thread and bridge work. Use `project_save_as` with an explicit path inside `self.work` (or `self.res`).
  - Never call `reaper.InsertMedia(path, 0)` in production scripts without explicit opt-in — in `script_run` mode 0 is intentionally blocked with `ACTION_BLOCKED`.
- **Verify against independent oracles, not tool self-reports (no circular self-verification):**
  - Render format tests read the **RIFF/WAVE header and compute sample peak from PCM/float bytes in Python** (`wav_info` — handles `fmt ` tag 1, tag 3 and `WAVE_FORMAT_EXTENSIBLE` `0xFFFE` subformat), instead of trusting only `bit_depth`/`sample_format` fields of the response (issue #34 reported the requested format in JSON while writing another format).
  - FX envelope checks compare envelope `pt_value` against **native Lua `TrackFX_SetParamNormalized` + `TrackFX_GetParam` readback**, not just the inverse formula used by the writer (#21 circular `min/max` verification).
  - Track envelope checks verify `value` in PT linear-amplitude domain and `value_db` (`20*log10(value)`), catching raw `Envelope_Evaluate` scaled numbers like `663.17` (#38).
  - Post-state readback via native Lua API verifies state restoration (`B_MUTE`, `I_SOLO`, `I_FREEZECOUNT`, item counts, native normalized params) and that `.rpp` on disk survives without partial orphans.

## 1. EEL2 ↔ Lua native parity matrix

Location: `tests/live/reaper_extended_suites.py` → `run_eel2_lua_parity(e2e, c)` (registered as check `lua_eel2_native_command_parity_matrix`).

- **Scope:** 100 of the 103 `EEL2_NATIVE_COMMANDS` (`src/bridge/client.rs`) run once on the Lua bridge and once on the EEL2 bridge.
- **How commands are invoked:** `bridge_direct_call` sends an exact `BridgeRequest` (`version: 4`) directly into `bridge_root/inbox` (Lua) and `bridge_root/adapters/eel2/inbox` (EEL2), polling `outbox/<id>.json` and removing all `inbox`/`outbox` files and `.done`/`.claim`/`.cancel` markers in `finally`. This avoids domain-tool parameter-translation noise and also covers native bridge commands with no MCP tool mapping (such as `track.get_state_chunk`).
- **What is compared:**
  1. Both calls return `ok == True` (any transport timeout, `UNKNOWN_COMMAND` or validation divergence fails with per-command detail) and `engine` fields do not contradict the target adapter.
  2. Response `data` compared structurally with float tolerance `1e-4` via `diff_values` (bounded, readable diff list in failure message — never a giant raw dict dump).
  3. For **mutating** commands, a full native-Lua oracle snapshot (`tracks`, `items`, `markers`, `sends`, MIDI note checksum, `bpm`, `playrate`, `play_state`) is compared between Lua and EEL2 runs — catching silent no-ops or partial writes even when responses are just `{ok: true}`.
- **Fixture reset (critical REAPER gotcha):** `reaper.Main_openProject("noprompt:<path>")` on an **already-open file path** only activates its tab in REAPER and does **not** re-read from disk. To force a true disk reload for every pass, the fixture is saved once and copied to two byte-identical `.rpp` files (`parity_fixture_a.rpp`, `parity_fixture_b.rpp`); `reload_fixture()` **alternates** A/B paths, stops transport first, and polls until `EnumProjects` filename matches AND the full oracle `state()` matches the saved baseline snapshot (up to 4 open retries to tolerate a deferred project-open tick).
- **Representation-only normalization (`normalize_parity`):** lowercases `guid`/`item_guid` (Lua uppercase vs EEL2 lowercase hex), compares `sample_filenames` basenames, treats explicit JSON `null` like an omitted optional key, and ignores only global timing/request ids plus narrow per-case fields (newly generated GUID on `item.split`, wall-clock position during `transport.play`).
- **`PARITY_OPTIONAL_KEYS` rule:** additive response extras that one adapter currently emits and the other omits (`freeze_count`, `recmon`, `total_params`, etc.) are allowed to be missing on one side, **but their values are strictly compared whenever both sides emit them**. Do not move wrong values into `ignore`; fix the bridge handler or route unsafe handlers to Lua via `EEL2_SAFETY_LUA_FALLBACK` with a documented reason.
- **Documented skips (`PARITY_SKIPS`):**
  - `transport.record` — needs a real audio input device, writes recording media and risks modal device-error dialogs on headless CI;
  - `fx.show_ui` — opens a floating plugin UI window on the main thread and steals focus;
  - `script.run_top_level` — async `Main_OnCommand` top-level script registration, already covered live by `bridge_run_script_file_top_level_and_reload_lock`.
- **Anti-drift partition check (mandatory):** the test asserts `tested_cases ∪ PARITY_SKIPS == EEL2_NATIVE_COMMANDS` (read from `src/bridge/client.rs`, with an embedded fallback list), disjointness, no duplicate commands, and `len(tested) >= 100`. **Adding a native EEL2 command without adding a parity case or a justified skip fails CI.**

### Bugs already caught and fixed by this strategy on first run

Building these suites and running them against a real REAPER 7.86 instance immediately surfaced four real bridge bugs that offline mocks/substring checks missed:

1. **EEL2 `fx.get_preset` / `fx.set_preset` / `fx.navigate_preset` preset index swap:** EEL2 called `TrackFX_GetPresetIndex(tr, fx, pi, tp)` with **4 args** while the signature is `int TrackFX_GetPresetIndex(MediaTrack track, int fx, int &numberOfPresets)`. The return value was discarded; `pi` received `numberOfPresets` and `tp` stayed `0` (e.g. `preset_index: 24, total_presets: 0` instead of `-1, 24`). Fixed by assigning `pi = TrackFX_GetPresetIndex(tr, fx, tp)` in all three handlers.
2. **EEL2 point-marker `region_end` garbage:** `emit_marker_info_idx` used EEL2 `local` `rend` without initializing it to 0; EEL2 locals are not zero-reset per call and `EnumProjectMarkers3` left `rgnend` stale (`region_end: 6` on a point marker instead of `0.0`). Fixed by zero-initializing `isr/pos/rend/num/col` before the call.
3. **Lua `script_run` `atomic_undo` correctness and prior-history safety:** three bugs in `try_rollback_atomic` (`script.run`):
   - Lua `return rolled, rolled and nil or "atomic_undo Undo_DoUndo2 failed"` always produced `rollback_warning` because `rolled and nil` is `nil` (the `and nil or` trap).
   - `Undo_DoUndo2` returns **integer `1` on success, `0` on failure**, but the check was `ok_ret ~= false` — and in Lua `0 ~= false` is true, so failed undos reported `rolled_back: true`.
   - Rollback matched only the top undo label via substring `find` and undid once. When the failed script created **no** new undo entry (e.g. a blocked pre-effect action with `atomic_undo=true`), its default label `MCP: script_run` still matched the **previous successful script's** entry — `atomic_undo` undid unrelated earlier work (observed live: a failed `InsertMedia` block test undid the fixture track creation and deleted tracks).

   Fixed by capturing `Undo_GetCurEntry(0)` before the script block and undoing in a bounded loop **only down to that exact cursor position**, checking label match on every step and treating integer `0`/`false` as failure. Scripts that added no undo entries never trigger `Undo_DoUndo2` at all.

Offline regression tests for these live alongside the suites: `client.rs::audit_eel_fix_tests::eel2_preset_index_and_marker_region_end_parity_fixes` and `lua_bridge.rs::e_script_run_partial_effects_warnings_fuzzy_and_atomic_undo`.

## 2. Field-bug regression groups on stock REAPER (always on in live CI)

Each is an independent `self.check(...)` entry so failures identify the exact regression group, all run on stock Cockos plugins included with REAPER (no licenses needed):

| Check name | Issues | What it verifies |
|---|---|---|
| `field_regression_render_formats_and_stems_parity` | #34, #37 | Master `int24`/`int16`/`float32` overrides switch RIFF `fmt` tag & bit depth on disk (`int24` before `float32` so float cannot pass by default coincidence); actual PCM/float peaks non-silent; `render_stems` `sample_format` parity (`float32` tag 3/32, `int24` tag 1/24), `render_format_effective` present; `preserve_dirty=True` from clean `.rpp` keeps live `IsProjectDirty(0) == 0` |
| `field_regression_return_track_track_indices_non_silent` | #24 | Feeder with `B_MAINSEND=0` + track send into an item-less return bus: `render_project` with `track_indices=[bus]` renders non-silent audio (not `-400 dBFS` from muting the feeder) and restores every track's prior `B_MUTE`/`I_SOLO` |
| `field_regression_chunk_utf8_and_base64_roundtrip` | #33, #35 | Raw non-UTF-8 Lua bytes (`string.char(0xB1, 0xC7, 0x80, 0xFE, 0x41)`) returned via `script_run` do not break bridge JSON UTF-8 or cause 5 s transport timeouts; `fx_export_state` → `fx_import_state` via `state` and `fx_set_chunk` via `chunk_base64` + `expected_params` both verify `verified: true` and restore native normalized params; **zero orphan `outbox/*.json` files** |
| `field_regression_script_run_failure_atomic_undo` | #29 | `InsertMedia` mode 0 fails pre-effect with `ACTION_BLOCKED` and leaves item count unchanged; `Main_OnCommand` block error (`40860`) preserves `warnings` and `blocked_actions` in error response; `atomic_undo=True` runtime error rolls back inserted track+item counts, reports `rolled_back=true` with **no bogus `rollback_warning`**, preserves `output_tail`; non-atomic error reports `partial_effects`. Offline `lua_bridge.rs` additionally covers integer `0` failure return and the same-label prior-entry protection |
| `field_regression_fx_eq_band_and_envelope_domains` | #25, #21, #38 | Fresh ReaEQ `fx_eq_set_band` with both `band_index: 0` and `band: 0` does not append a 6th band (`BANDENABLED` list, enabled count and total param count unchanged); `fx_envelope_set_points` on non-linear ReaEQ band Gain (norm 0.5 → native raw PT 0.25) round-trips exact PT in `fx_envelope_evaluate` with `formatted_value`; Volume envelope `envelope_batch_apply` → `envelope_get_points` → `envelope_evaluate` returns identical PT amplitude and matching `value_db` |
| `field_regression_eel2_locale_comma_display_value` | #39 | Executes the **real EEL2 `emit_display_value_roundtrip` function source extracted from the installed `.eel` bridge** inside REAPER's EEL2 VM on comma-decimal strings (`"0,90"`, `"1,50 dB"`, `"1,234.56 Hz"`, unicode `inf`, etc.) — works on any CI locale (en-US included). Rust `execute_bridge_inner` also normalizes `params[*].value` from `display` via a Lua-matching parser for `fx.get_params` / `fx.get_instrument` so even older running EEL2 bridges return consistent `value` |
| `issue41_setup_render_guard_and_auto_setup_opt_out` | #41 | Active `rendering` job file blocks MCP `reaper_setup` and CLI `setup` (zero side effects on `stop.flag`/`bootstrap_start_bridges.lua`/lock/process count); `--no-startup-auto-setup` and `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1` opt-outs + enabled positive control |
| `issue42_token_economy_and_journal_live` | #42 | Disk FX chunk paths round-trip, `summary_only`, `compact`/`fields` projections, `fx_get_params` columnar rows, `append` exact indices verified via native Lua, `bridge_batch_execute` MCP names, real `RemoveTrackSend` bad-arg signature/hint, `diff_only`, journal `server_started` separation & `code` redaction |
| `issue43_cli_render_and_offline_mix_live` | #43 | `render_stems` manifest on disk; `mix_stems_offline` -6.0206 dB half-peak RIFF oracle; `render_via_cli` child render duration/window & peak parity vs bridge render with zero lock loss and responsive live bridge; sync CLI stems + manifest; `track_job_cancel` idempotency |
| `issue44_plan_execute_and_calls_live` | #44 | `plan_execute` real bridge `api` preflight aborts before mutating step 0 (native `D_VOL` unchanged), `lua_signature` on preflight error, greedy `bridge`/`api` groups + `$ref` + `expect` + `lua` + offline `tool` verified live, 20 `bridge` steps in one `batch.execute`, `on_error: "continue"` `dependency_failed` skip, `calls` read-only undo skip & file output |
| `issue45_track_guid_selectors_live` | #45 | `track_guid` writes land on GUID track after manual track-order change (stale index untouched), `track_batch_configure`/`fx_*`/`send_batch_*`/`fx_remove_batch` GUID selectors verified natively, `render_stems` `track_guids` + `resolved_tracks`, `TRACK_GUID_NOT_FOUND` / `AMBIGUOUS_TRACK_NAME` / exact-one-of `INVALID_PARAMETER` |
| `issue46_render_metrics_and_compare_live` | #46 | Sync `analyze` `metrics` keys + `compare_to` positive `lufs_delta_db` and 3-line `summary_text` + `mutes_verified`; `metrics_only` implied analyze & compact fields; `analyze_window` trim; pre-render `INVALID_PARAMETER` on missing baseline; async `jobs/<id>.json` `result.metrics` + `analysis_done` cached across polls |
| `field_regression_concurrent_setup_and_lock_ownership` | #40 | Runs 4 parallel CLI `setup` processes plus 4 parallel mixed setup/`--reload-stale-bridges` processes plus 3 parallel MCP `reaper_setup` calls from separate stdio clients against one REAPER; verifies Lua ignores a `stop.flag` for another owner (neither consumes it nor stops); runs a 6.5 s main-thread stall overlapping a concurrent `reaper_setup` and asserts **zero new `BRIDGE_LOCK_LOST`** lines and both bridges alive, `matched` and ticking |

## 3. End-to-end agent journeys (always on in live CI)

Narrow scenario journeys that mirror how an agent actually chains MCP domain tools — not parameter sweeps:

1. **`agent_journey_mix_fx_envelope_to_render`:** `track_create` → `item_insert_media` → `fx_add` ReaEQ → `fx_eq_set_band` → write Volume envelope 1.0 and render float32 master slice → rewrite envelope to 0.5 and render again. Verifies `envelope_evaluate` reads back 0.5 AND the rendered WAV sample peak drops by **~6.02 dB ± 0.8 dB** (proves automation actually modulates rendered audio).
2. **`agent_journey_save_close_reopen_freeze`:** build track + audio item + ReaComp param change + Volume envelope → `project_save_as` → mutate live params → `project_close` (active `tab_index`, `on_unsaved_changes="discard"`) → wait for deferred last-tab close (`project.close` intentionally schedules last-tab close on the next defer tick after writing its response; sleep ~0.8 s and verify bridge liveness before reopening) → `project_open` → find track by name via `track_read` list, verify item count, FX `normalized_value` and envelope point `value` restored → `track_freeze` verified and `track_unfreeze` returning `I_FREEZECOUNT` to 0.
3. **`agent_journey_midi_vsti_stem_render`:** generate a tiny format-0 `.mid` file in Python (4 notes) → `item_insert_midi_file` → `midi_get_notes` (by global `item_index`) returns all 4 notes → `fx_add` ReaSynth (`VSTi: ReaSynth`) → `render_stems` float32 → on-disk WAV has real non-silent synthesized audio (`peak_linear > 0.01`).

## 4. Commercial VST field checks (opt-in `--include-vst`, local only)

Commercial plugins with licenses (iZotope Ozone 9, Neutron 5, etc.) are **never enabled in GitHub Actions**. Run them locally on a workstation where REAPER has them installed and licensed:

```powershell
python tests/live/reaper_windows_e2e.py `
  --binary target/release/stainless-reaper-mcp.exe `
  --reaper-exe "C:/path/to/reaper.exe" `
  --include-vst --vst-fx-name "Ozone 9,Neutron 5" `
  --report "$env:TEMP/reaper-vst-e2e.json"
```

- `--include-vst` registers the extra `opt_in_vst_plugin_field_regressions` check.
- `--vst-fx-name` (or env `REAPER_E2E_VST_FX`, default `"Ozone"`) is a comma-separated list of FX name filters passed to `fx_add`. Any filter that fails to add (not installed / not licensed / wrong name) fails the check explicitly.
- Per plugin it runs the generic version of the field regressions: param `normalized_value` set with readback verification (`fx_set_param` `verified: true`), `fx_export_state` non-UTF-8/`chunk_base64` consistency + `fx_import_state` `state` verification after perturbing the param (`verify_mode="auto"` param equivalence), FX envelope point write → `fx_envelope_evaluate` readback → `fx_envelope_delete`, and zero outbox orphans. All created `E2E VST ` tracks are removed in `finally`.

### Manual pre-release checklist for commercial mastering chains (Ozone 9 / Neutron 5 / Pro-Q / Pro-L)

Some bugs only reproduce with specific plugin builds/caches and locale settings. Before a major release, run a short real mastering session (or check these items manually) on the target DAW machine:

1. **FX param round-trip and locale (#19, #30, #36):** set Ozone EQ band gain / Q and Neutron module params via `fx_set_param`; confirm `verified: true` only when actual plugin audio/params moved (especially on Ozone 9 EQ Q async VST3 and Neutron 5 cached-getter modules); test formatted values under a locale with decimal comma if the user runs one.
2. **Binary chunk export/import (#33, #35):** `fx_export_state` on Ozone 9 (`fx_index` on a track with Ozone) completes in <2 s without `BRIDGE_TRANSPORT_ERROR` and leaves **no** orphaned `outbox/*.json` files; `fx_import_state` with `state` from that export returns `verified: true` (`params_mismatched_count == 0`) even if Ozone recompresses binary preset bytes.
3. **FX envelopes in real renders (#21, #23):** write FX parameter envelope points, evaluate via `fx_envelope_evaluate`, verify `render_stems` / master render audio actually reflects the envelope (ReaEQ `PARMENV` and VST3 envelopes), and clean up with `fx_envelope_delete` (verify envelope removed or deactivated, not left active with stale points).
4. **Freeze & render format on real chains:** `track_freeze` on a chain with Ozone/Neutron (async + `track_job_status` wait) and `render_project` `float32` with boosted pre-limiter signal confirm peaks > 0 dBFS are preserved (`tag == 3, bits == 32`) and `preserve_dirty: true` does not rewrite `.rpp`.

## Lessons from #39 and #40: why tests missed these bugs

- **Multi-adapter duplication + partial fix propagation (#36 → #39):** the same logic lives in Lua bridge, EEL2 bridge and (sometimes) Rust post-processing. Commit `c7fa353` fixed decimal commas on `fx_set_param` (write path, Lua + Rust settle) and Lua's `parse_locale_number` already handled commas, but EEL2 `emit_display_value_roundtrip` kept an ASCII-dot-only parser — and `fx.get_params`/`fx.get_instrument` route to EEL2 by default. Lua VM tests tested Lua with dot-formatted mock strings; EEL2 offline tests only grepped source text; the parity matrix ran on en-US Windows CI where REAPER formats `"1.50 dB"` with a dot so both parsers agreed.
  - **Rule 1 — fix horizontally:** when fixing a parsing/formatting/protocol bug, grep every implementation of the same function across Lua, EEL2, Rust wrappers and compact/legacy dispatch paths before committing. Never assume a fix on one adapter propagates to the other.
  - **Rule 2 — run real EEL2 code on inputs mocks would never produce:** for pure EEL2 helpers, extract the real function source from the installed `.eel` and execute it on REAPER's EEL2 VM inside a tiny self-contained `.eel` harness (numeric string slots like `31010`, plain slot handle argument — do not pass high memory addresses or `#` of numeric globals as string handles). This gives genuine EEL2 behavioral coverage of locale/special inputs even on en-US CI.
  - **Rule 3 — normalize cross-adapter invariants at the MCP boundary too:** a shared Rust parser/format normalizer in `execute_bridge_inner` guarantees consistent `value` semantics even when a stale EEL2 bridge from a previous version is still running in memory.
- **Concurrency and file-protocol blind spots (#40):**
  - Setup unit tests called `run_inner` directly with synchronous mock `spawn` closures in one process, where no real file races occur. Worse, an existing test `reload_lock_is_independent_of_auto_setup_lock` **asserted** that reload and auto-setup used separate locks — testing the mechanism (two lock files) instead of the invariant (no two bootstraps run concurrently), which locked the race into the test suite.
  - Lua `stop.flag` was never owner-scoped (EEL2 was already upgraded to owner tokens — another partial protocol migration between adapters). And Lua startup unconditionally deleted `stop.flag`, so a duplicate script launch disarmed a cooperative stop aimed at the running owner.
  - Lock ownership staleness was originally set to `LOCK_STALE_MS = 5000` (transport heartbeat staleness) and later raised to 30 s (`1.4.19`) — still shorter than real 61–84 s main-thread renders (#41). Lock ownership grace is now **120 s** (`LOCK_STALE_MS = 120000`) in Lua and EEL2, separate from 5 s transport heartbeat staleness, and **losing `bridge.lock` no longer kills the `defer` loop**: non-owner bridges stay in a non-destructive 2 s standby probe (no lock writes, no heartbeat, no inbox processing) and reclaim stale or stale/Untitled foreign locks via `BRIDGE_LOCK_RECLAIMED`. Earlier lesson remains: ownership liveness and transport request liveness are different concerns.
  - Final `setup` health check sampled `heartbeat_fresh` once after a bounded wait and reported `ok: false, lua_bridge_alive: false` during a transition window, provoking blind retries that made the storm worse.
  - **Rule 4 — test invariants under real contention, not mock choreography:** assert one shared cross-process serialization for the whole operation (`auto_setup.lock` + `setup_lock` held across bootstrap delegation AND heartbeat wait), owner-scoped stop signals in **both** bridges, and non-destructive handling of unknown/unowned signals. Verify with multiple real OS processes (`ThreadPoolExecutor` spawning concurrent CLI/MCP clients) and a real main-thread stall overlapping setup.
  - **Rule 5 — preserve backward compatibility with already-running older processes:** field machines run old `1.4.17` MCP server processes in parallel with new ones. Keep legacy token forms supported safely (only obey legacy unscoped `stop.flag` when `held.owner == OWNER`), never depend on all clients upgrading atomically.

- **Lessons from #41, #42, #43 (render-aware setup, response contracts and token economy):**
  - **Command-line script delegation into an already-running REAPER is unsafe during main-thread blocks:** `reaper.exe bootstrap.lua` can spawn a second OS `reaper.exe` with `Untitled` instead of delegating. Automatic and explicit setup now delegates via `script.run_top_level` through a surviving bridge loop (or skips with `bridge_unreachable_while_reaper_running` when none survives) and refuses any bootstrap before a pure-Rust render/job/modal guard passes. Reloads stop/reload one adapter at a time through the surviving sibling.
  - **SaveProjectEx flags matter:** official `Main_SaveProjectEx` docs define `&8` as "set as the new project filename for this ReaProject" — `options = 8` DOES retarget active project path. CLI render snapshots use `options = 0` and verify `EnumProjects` path unchanged + `dirty`/undo restoration in tests. Out-of-process child REAPER uses `-newinst` so `-renderproject` never delegates into the live instance.
  - **Normal poll timeouts must not look like job failure:** `call_tool` marks any `success: false` body as MCP `isError: true`, which made `JOB_WAIT_TIMEOUT (retryable:false)` crash polling helpers and trigger blind re-renders. Normal `wait` poll timeouts now return `success: true, data.wait_timed_out: true` and tests assert `isError == false` over real MCP stdio.
  - **Budget invariants caught by tests:** compact `tools/list` byte budget (`tests/surface.rs` < 45 KB), per-property `description` presence on mutating schemas, exact domain tool counts and `wave1` schema↔validator/read-only matrices catch token bloat and schema drift immediately — update counts intentionally when adding tools and keep anchor descriptions tight.

## How to add a new test safely (contributor checklist)

1. **Pick the cheapest layer that can catch the bug.** Argument validation/mapping → Rust planner test or `lua_bridge.rs` mock test. Only host semantics, EEL2 runtime behavior, real audio output, modal/undo/persistence behavior justify a live check.
2. **Ground new live tests in a real field failure or known REAPER trap** — link the issue number in the docstring and check names.
3. **Reuse the running `E2E` instance.** Add a function in `reaper_extended_suites.py` and register it with `self.check(...)` in `run_all` before non-gating probes (before hang probe). Do not spawn extra REAPER processes.
4. **Create fixtures via explicit `track_index` domain tools or non-copying Lua (`AddMediaItemToTrack` + `PCM_Source_CreateFromFile`)**, never `InsertMedia` mode 0. Save via `project_save_as` to `self.work`, never raw `Main_SaveProject` on an unsaved project.
5. **Use independent oracles and assert restoration.** Check RIFF bytes / native Lua `Get*Value` readbacks / `.rpp` reload, and assert pre-existing mutes, solos, selection or dirty flags restored where the tool promises restoration. Clean up all created tracks in `finally` by name prefix via `safe_delete_tracks`.
6. **Keep runs short and deterministic.** Render 0.5–2 s windows (REAPER renders faster than realtime); pass `overwrite=True` on renders into unique `self.work` filenames; don't depend on audio input hardware or transport playback wall-clock position.
7. **If extending `EEL2_NATIVE_COMMANDS` (or discovering an EEL2 mismatch):** update `_parity_cases` or `PARITY_SKIPS` in `tests/live/reaper_extended_suites.py` (partition check enforces full coverage). Fix semantic divergences rather than widening `ignore` — reserve `ignore` for true identity/format noise and `PARITY_OPTIONAL_KEYS` for documented additive response extras.
8. **Verify locally:**
   - `cargo test --locked`, `cargo clippy --all-targets -- -D warnings` (plus targeted Lua mock tests when editing the Lua bridge);
   - live run on Windows: `python tests/live/reaper_windows_e2e.py --binary target/release/stainless-reaper-mcp.exe --strict-known-issues --include-hang-probe`;
   - inspect uploaded `reaper-windows-e2e-report-*.json` artifact (`summary.core_failed == 0` and per-check `seconds` budget).

> Note: `reaper_windows_e2e.py` uses Win32 window management (`DialogGuardian`, `kernel32`/`user32`) and is intended for Windows. Offline pure helpers in `reaper_extended_suites.py` (`wav_info`, `write_tone_wav`, `write_midi_file`, `normalize_parity`, `diff_values`) are stdlib-only and testable on any platform.

## Second wave additions (offline ground truth, schema↔bridge mass tests and Linux live CI)

- **Ground-truth DSP / measurement tests (`compare_to_reference`, LRA, `ab_plots`):**
  - `compare_to_reference` is exercised end-to-end through a **real disk-protocol fake `BridgeClient`** that answers `item.get_all` and `render.project` by rendering a pre-generated synthetic WAV trimmed to the requested `start_time`/`end_time` (records exact render args for assertions). Tests assert: explicit `mix_start_time`/`mix_end_time` wins over `seconds` (and `seconds` is listed in `ignored_arguments`); pure +6 dB gain yields ~+6 LU delta and opposite master offset suggestion with near-zero tonal zone deltas (pure volume is not misdiagnosed as EQ imbalance); short windows (<30 s) and mismatched window durations both gate LRA with `lra_comparison_meaningful=false` and no `"check bus compression"` advice (audit P1-2 contract); auto-matching reference window (when reference times omitted) locates the loud segment with matching loudness rather than `t=0`.
  - BS.1770 gating is respected in test design: integrated LUFS uses a `-10 LU` relative gate and LRA uses a `-20 LU` relative gate (a 26 dB quiet step is intentionally excluded by LRA's spec — testing LRA with 26 dB step wrongly expects >12 LU). Tests use realistic verse/chorus steps (~9.5 dB) for LRA and <10 dB steps for integrated LUFS between-segment checks, plus float `>0 dBFS` sample counting vs hard-clamped ±1.0 `flat_top` ratio and silence floor.
  - `ab_plots` (`render_overview_png`, `render_spectrograms_png`) is tested by decoding the written PNG **fully in test code** (chunk CRC32, IHDR depth/color type, stored-deflate `LEN/NLEN`, Adler32, filter byte 0) plus direct `heat_spectrogram` matrix checks (1 kHz sine peak maps to ~1 kHz row — `y=0` is top `f_max`; short `<256`-sample and silent inputs uniform; byte-identical determinism; diff panel changes with A content) and via `compare_audio_files` `output_plot_path`/`output_spectrogram_plot_path` integration.
- **Mass offline schema↔bridge↔read-only matrix (`src/server.rs` `wave1_safety_tests`):**
  - Every domain tool from typed `tools/list` (all domain tools) is called over **real MCP stdio** against `start_fake_bridge_env` with arguments synthesized from its own `inputSchema.required` (handling `enum`, `anyOf`, `$ref`, nested arrays/objects and setting `dry_run: true` when declared). Test fails on any `unknown_fields` or `missing_required` validator rejection — catches schema↔validator drift like #37/#26.
  - `--read-only` meta sweep calls `reaper_tool_call` for **every mutating tool** in `domain_catalog()` and asserts none returns `success: true` and **`seen` bridge request count never increases** (blocked before bridge dispatch), and no mutating tool leaks into `tools/list`.
  - `reaper_api_list` Rust schema `properties` set is asserted **equal** to the Lua bridge's manual `allowed_keys` whitelist (7 keys) and forwarded bridge args keys are verified ⊆ `allowed_keys` — preventing Rust from sending a key Lua rejects as unknown.
- **Lua bridge untested handlers:** `item.glue` (`item_indices` min-count/duplicate validation, missing-source refusal before `Main_OnCommand(40362)` so glue never renders silence, `dry_run` zero-action plan, real glue callback reduction of 3→2 items with combined length) and `item.add_reverse_reverb` (`rr_plan` `dry_run` words/defaults plan and 9 validation gates: empty/negative words, lead_in bounds, filter frequency, handoff outside swell, word snap outside tolerance, word spacing < `length_s` — all verified to never enter `rr_execute`/`InsertTrackAtIndex`). Live `item_glue` additionally verifies real REAPER glue of two contiguous items into one item with exact bounds and a non-empty rendered WAV file on disk.
- **Live safety invariants (in shared REAPER session):**
  - `live_read_only_client_blocks_mutations`: spawns real MCP server processes with `--read-only` (compact and typed) on the same live REAPER and verifies mutating attempts via meta `reaper_tool_call`, legacy alias `track_set_volume` and direct typed `tools/call` all fail and leave native Lua state (`D_VOL`, track/item counts, `project.get_notes`) unchanged, while `project_get_info` still succeeds.
  - `live_dry_run_leaves_project_unchanged`: 21 tool calls that declare `dry_run` (including ReaEQ `fx_eq_set_band` and `fx_set_param` since #50) in their schema are called with `dry_run: true` on a fixture (audio/MIDI tracks, ReaEQ, send, marker, tempo marker); asserts **never `DRY_RUN_UNSUPPORTED`** and full native state snapshot unchanged (volumes/pans/mutes, item pos/len/track, markers, cursor position, time/loop ranges, BPM/tempo marker count, `RENDER_FORMAT`, `IsProjectDirty`, project notes), with ≥14 plans succeeding on fixture data.
- **Linux live CI (`reaper-linux-functional.yml`):** `reaper_windows_e2e.py` natively supports Linux (`is_linux` branch — Windows `DialogGuardian`/Win32 download paths untouched): stdlib downloads and extracts official Linux REAPER `.tar.xz` (`REAPER/reaper`), sets `linux_audio_mode=2` (Dummy Audio — avoids audio-device modal), uses `LinuxDialogGuardian` (ctypes X11 + XTest closing only `About REAPER` and capturing ReaScript error dialogs), sets explicit `REAPER_UNIFIED_BRIDGE_DIR` so server and both bridges share one root, and uses `os.kill`/`reaper_proc.wait` for cleanup. Runs all core suites on `ubuntu-latest` under `xvfb-run` (Windows-specific strict/hang probes stay on Windows CI).

## Local developer verification on Linux REAPER

Just build and run the script directly under `xvfb-run` (stdlib only on Python side):

```bash
sudo apt-get install -y xvfb libgtk-3-0t64 libxtst6   # or libgtk-3-0 on older distros
cargo build --release --locked
xvfb-run -a -s "-screen 0 1280x800x24" python3 tests/live/reaper_windows_e2e.py \
  --binary target/release/stainless-reaper-mcp --report /tmp/reaper-linux-e2e.json
```

Key environment facts learned while building it: `linux_audio_mode=2` in `reaper.ini` `[reaper]` is Dummy Audio on Linux and prevents the `Error opening devices` dialog completely; REAPER Linux's `libSwell.so` needs GTK3 (`libgtk-3.so.0`) installed; on unlicensed builds the main window title is `REAPER v7.86 - EVALUATION LICENSE` (do not send synthetic keys to it — close only `About REAPER`); `reaper.close` last-tab and `Main_openProject` last-tab semantics are deferred (allow a tick). On Linux omit `--strict-known-issues` and `--include-hang-probe` (those probes assert Win32-specific behavior and run on Windows CI).
