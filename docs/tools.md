# Tools, safety and audio analysis

Back to [README](../README.md)

## Overview

- **287 tools**: 280 domain tools covering project/transport, tracks, sends and routing, global REAPER Preferences, MIDI, track and take FX, items/takes, markers/regions/tempo, rendering, envelopes and automation, mixing and mastering, native file/reference analysis (`analyze_file`, `measure_compare_to_reference`, `render_spectrogram`, `audio_detect_bpm_file`), closed-loop analysis and parameter tuning, measurement, composition and instrument library workflows, plus 7 agent/bridge tools (`reaper_guide`, `reaper_setup`, `reaper_api_list`, `reaper_api_call`, `bridge_get_capabilities`, `bridge_get_operation_log`, `bridge_get_logs`).
- **127 native EEL2 bridge commands** (tracks, items, sends, FX, MIDI, selection, transport, markers, take FX, global Preferences `config.*`, capabilities and the ReaScript API catalog), with Lua fallback for the rest.
- **Canonical tool set** with native parameter types (arrays and objects are native JSON where supported; legacy JSON-string `entries`/`notes` fields also validated by the Rust server). `loop_bpm_from_filenames` parses loop BPM numbers from filenames only (not audio; use `audio_detect_bpm_file` for tempo detection from audio content).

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
- Global Preferences mutations (`config_set`, `config_restore`) deliberately **bypass** project undo and instead write file snapshots before any write (see [Global REAPER settings](#global-reaper-settings-preferences-config_)).
- A detailed append-only JSONL operation journal (`operation_started` / `operation_finished`, arguments, before/after project snapshots, duration, success) is written to `<bridge_root>\logs\operations.jsonl`. Logging failure never breaks a command.

## Analysis notes

- Loudness measurement follows ITU-R BS.1770-4 K-weighting with 4x windowed-sinc true-peak estimation in native Rust. Measurement renders go to temporary folders and are deleted immediately after measurement; no project undo step is created.
- Drum transcription is a native Rust DSP heuristic (spectral/energy-flux onsets + band energy and decay features). It requires no neural runtime or external model downloads, but its kick/snare/hat/tom classification is heuristic and should be reviewed on complex mixes.
- `analyze_profile_track` and `drum_riff_grid` read a saved `.RPP` project file and its WAV stems directly from disk without needing a REAPER round trip.
- `midi_analyze_harmony` analyzes existing MIDI notes (no render, read-only) via `midi.get_notes` and native Rust theory analysis (`src/music_theory.rs`): chord timeline with bass/inversions/slash chords, Roman numerals, key/mode detection (or manual `root`/`mode` override using the same mode names as `midi_snap_to_scale`), out-of-scale notes, and heuristic theory issues. Pass `item_index`, OR `track_index`/`track`, OR `track_indices` (multiple tracks together enable cross-track semitone clash and bass-vs-accompaniment checks; voice-leading checks such as parallel fifths/octaves and voice crossing run only for single-track/single-item scope). Positions are project quarter-note beats (`start_project_beats`), convertible to seconds and bars using the project tempo map (`tempo.list_markers`). Use `slice_beats` (default 1.0) to set the chord sampling window; adjacent identical chords are merged.
