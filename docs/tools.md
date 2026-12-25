# Tools, safety and audio analysis

Back to [README](../README.md)

## Overview

- **239 domain tools + 3 discovery meta-tools** (`reaper_tool_search`, `reaper_tool_describe`, `reaper_tool_call`) = **242 registered MCP tools**, covering project/transport, tracks, sends and routing, global REAPER Preferences, MIDI, track and take FX, items/takes, markers/regions/tempo, rendering, envelopes and automation, mixing and mastering, native file/reference analysis, closed-loop analysis and parameter tuning, measurement, composition and instrument library workflows, plus agent/bridge tools (`reaper_guide`, `reaper_setup`, `reaper_api_list`, `reaper_api_call`, `bridge_get_capabilities`, `bridge_get_operation_log`, `bridge_get_logs`).
- **Compact surface by default**: `tools/list` returns **21 core anchor tools + 3 discovery meta-tools = 24 tools (~28.5 KB of compact JSON instead of ~230.8 KB for the previous 291-tool list, roughly ~7k vs ~58k tokens)**. Every domain capability remains reachable through `reaper_tool_search` / `reaper_tool_describe` / `reaper_tool_call` with exact typed JSON Schemas, named undo labels and full validation. Pass `--surface typed` to list all 239 domain tools directly in `tools/list`.
- **Tool Annotations on every tool**: all domain tools publish MCP annotations (`readOnlyHint`, `destructiveHint` where applicable, `idempotentHint` where applicable, `openWorldHint: false`) derived from one source of truth shared with operation-journal classification. Previously 0 tools had annotations.
- **Canonical tool set** with native parameter types (arrays and objects are native JSON where supported; legacy JSON-string `entries`/`notes` fields also validated by the Rust server). `loop_bpm_from_filenames` parses loop BPM numbers from filenames only (not audio; use `audio_detect_bpm_file` for tempo detection from audio content).


## Surface modes, profiles and read-only mode

Configured via CLI flags on the server binary (or env vars; CLI flags override env):

| Setting | CLI flag | Env variable | Default | Meaning |
|---|---|---|---|---|
| Surface mode | `--surface compact` or `typed` | `REAPER_MCP_SURFACE` | `compact` | `compact`: `tools/list` has 21 anchors + 3 meta tools. `typed`: `tools/list` has every profile-enabled domain tool. Meta tools remain callable in both modes. |
| Domain profiles | `--profile core` or comma list like `core,midi` | `REAPER_MCP_PROFILE` | `all` | Allowed profiles: `all`, `core` (~63 core tools), `midi` (MIDI/drums/chops/tempo/markers + item/track basics), `mix` (FX/sends/envelopes/measure/analyze/mix/render/mastering + track basics), `analysis` (read-only tools + `analyze_*` + renders). |
| Read-only | `--read-only` | `REAPER_MCP_READ_ONLY=true` | off | Only `read_only_hint: true` tools are listed **and allowed**. Wins over every profile and cannot be bypassed via `reaper_tool_call` (even with `dry_run: true`). |

**Where profiles are enforced:** both in `tools/list` / `get_tool` **and** in `call_tool` for direct calls, in `reaper_tool_search` results, `reaper_tool_describe` schemas (`not_allowed` list) and `reaper_tool_call` dispatch. A disallowed call fails before touching REAPER with tool error code `READ_ONLY_PROFILE` (read-only gate) or `TOOL_NOT_IN_PROFILE` (profile gate). `reaper_tool_call` never bypasses these checks.

### Choosing compact vs typed

- Use **`compact`** (default) on clients that load all `tools/list` schemas into model context — it cuts initial schema context by ~88% while keeping full domain coverage and typed schemas via `describe`. Undo labels stay descriptive (e.g. `MCP: track_set_volume` for `track_write` `action="volume"`) and journal entries record the **real target tool name** and target arguments, not `reaper_tool_call`.
- Use **`typed`** on clients with their own native tool deferral/search (e.g. Kimi Code `select_tools`, Claude Code / Codex tool search), optionally narrowed with `--profile core` or another profile. Schemas carry exact types and enums with minimal context surprise.

## Discovery meta-tools protocol (`compact`)

- **`reaper_tool_search(query, limit?)`** — searches names, descriptions and parameter names of domain tools in the active profile using IDF-weighted ranking (rare terms like `bpm` or `reaeq` outrank generic ones like `set`) with plural/parameter stemming and domain synonyms. **Exact tool-name match is guaranteed rank #1** (case-insensitive; `-` vs `_` normalization is a fallback strictly below literal exact match). Every result entry includes `match_kind`: `"exact_name"`, `"name_prefix"`, `"tokens"` or `"legacy_alias"`. Searching a legacy 1.4.0 tool name (e.g. `send_set_volume`) returns its replacement (`send_edit`) at rank #1 with `replaced_from` and an explanatory `note` (only if that replacement is allowed by the active profile). Returns `{query, count, tools: [...], hint}`. `limit` defaults to 8 (1..25).
- **`reaper_tool_describe(name | names)`** — returns exact `{name, description, read_only, input_schema, annotations}` for up to 20 tools per call (use `names: [...]` to batch). Tools disallowed by profile appear in `not_allowed` (without schemas); unknown names in `not_found`. Describing a tool unlocks its guard for mutating `reaper_tool_call` calls. **Legacy names** (`track_set_volume`, etc.) are accepted too: `name` in the result is the canonical replacement, accompanied by `replaced_from`, `requested_name`, `argument_map` (`fixed_args` + `forwarded_args`), `example_arguments` (already translated for the target) and `deprecation_warning`; describing an alias marks its replacement target as described. Tools disallowed by profile (e.g. mutating aliases in `read_only` mode) go to `not_allowed` under the requested alias name.
- **`reaper_tool_call(name, arguments)`** — executes the target tool through its normal registered handler (identical parameter deserialization, range/entity validation, undo wrapping and readback). `arguments` can be an object or a JSON object string (`args` is also accepted as an alias).
  - **Describe-before-mutate guard**: non-read-only targets must have been described (via `reaper_tool_describe` or a prior `DESCRIBE_REQUIRED` response) or receive `dry_run: true` (validates and previews without a separate describe). Otherwise the server returns tool error `isError: true` with code `DESCRIBE_REQUIRED` **and embeds the target `input_schema`** — **nothing is sent to REAPER**. The target is simultaneously marked as seen, so an immediate corrected retry proceeds.
  - **Read-only targets** can be called via `reaper_tool_call` without prior describe; wrong arguments return normal parameter validation errors without touching REAPER.
  - Meta-tools cannot be nested as targets (`INVALID_PARAMETER`).
  - **Legacy aliases**: all 59 tools removed in 1.4.1 are accepted on `reaper_tool_call` **and** on direct `tools/call` — arguments are translated automatically (`action`/`section` injected, legacy fields forwarded) and executed on the canonical target. All permission checks (`read_only`, `profile`) and `dry_run`/`DESCRIBE_REQUIRED` guards apply to the **target** tool. Returned JSON gains `deprecation_warning` (also mirrored under `meta.deprecation_warning`); journal entries and undo labels use the real target tool name. Any hypothetical non-auto-executable mapping returns a structured `REPLACED_TOOL` error with `replacement: {name, fixed_args, argument_map, example_arguments}` instead of executing.
  - **`TOOL_NOT_FOUND`** for unknown names includes `did_you_mean` (up to 3 closest real tool names by edit distance and shared-token overlap) and a message listing suggestions.
  - Direct calls to non-anchor canonical domain tools by name are also permitted when the profile allows them (`surface` changes what `tools/list` advertises; `profile` and `read_only` control permission).

## Consolidated action tools (migration from old fine-grained tools)

59 overlapping single-purpose tools were consolidated into 7 new tools (plus extended `send_edit`), shrinking the domain tool count from 291 to 239. Old names below are **not registered** in `tools/list` (they do not appear as standalone typed tools), but remain callable via legacy aliases on `tools/call` / `reaper_tool_call` and describable/searchable through `reaper_tool_*` with `replaced_from` metadata. All consolidated mutators support `dry_run` where the bridge command supports it and keep descriptive undo labels.

| Removed old tools | New tool | `action` / `section` values (only listed fields used; required fields validated) |
|---|---|---|
| `track_get_all`, `track_get_info`, `track_get_mixer_state`, `track_get_peak`, `track_get_instruments` | `track_read` (read-only) | `list`, `get` (+`track_index`), `mixer_state`, `peak` (+`track_index`; `-1` = master track meter), `instruments`. `list` and `get` also include `fixed_lanes` on `I_FREEMODE=2` tracks (`lanes_total`, `lanesolo_raw` from track chunk `LANESOLO`, `soloed_lane_indices` bitmask decode where `LANESOLO=8` on 4 lanes means lane index 3, `item_count_by_lane` array). `item_get_all` and `item_get_info` include `lane_index` (0-based fixed lane on `I_FREEMODE=2` tracks derived from item chunk `YPOS` and track `LANEHEIGHT` with rounding tolerance; `null` otherwise). |
| `track_set_volume` (`pan`, `mute`, `solo`, `record_arm`, `color`, `input`, `folder`, `automation_mode`, `display`, `phase`, `width`, `channels`, `monitor`, `master_send`), `track_rename` | `track_write` | `volume` (`volume_db`), `pan` (`pan`), `mute` (`mute`), `solo` (`solo`), `record_arm` (`arm`), `color` (`r,g,b`), `input` (`input_index`), `folder` (`folder_depth`), `automation_mode` (`mode`), `display` (`track_indices`, `show_in_arrange`/`show_in_mixer`/`height`), `phase` (`invert`), `width` (`width`), `channels` (`channels`), `monitor` (`monitor`/`device`/`channel`/`arm`), `master_send` (`enabled`), `rename` (`name`). Multi-track edits: keep using `track_batch_configure`. |
| `project_get_overview`, `project_get_change_count`, `project_get_metadata`, `project_get_notes`, `project_get_notes_info`, `project_get_undo_state` | `project_read` (read-only) | `section`: `overview`, `change_count`, `metadata`, `notes`, `notes_info`, `undo_state` (`project_get_info` remains a separate primary anchor) |
| `selection_get_selected_tracks`, `selection_get_selected_items`, `selection_get_time` | `selection_read` (read-only) | `tracks`, `items`, `time` |
| `selection_set_time`, `selection_set_loop`, `selection_select_all_items`, `selection_deselect_all_items`, `selection_select_all_tracks`, `selection_deselect_all_tracks` | `selection_write` | `set_time` (`start,end`), `set_loop` (`start,end`), `select_all_items`, `deselect_all_items`, `select_all_tracks`, `deselect_all_tracks` |
| `transport_play`, `transport_stop`, `transport_pause`, `transport_record`, `transport_set_position`, `transport_set_bpm`, `transport_set_time_signature`, `transport_set_playrate`, `transport_set_metronome`, `transport_set_repeat` | `transport_control` | `play`, `stop`, `pause`, `record`, `set_position` (`seconds`), `set_bpm` (`bpm`), `set_time_signature` (`numerator,denominator`), `set_playrate` (`rate`), `set_metronome` (`enabled?`), `set_repeat` (`enabled?`). Metronome/repeat keep their no-undo behavior. |
| `item_take_add`, `item_take_crop`, `item_take_delete`, `item_take_explode`, `item_take_rename`, `item_take_set_active`, `item_take_set_pitch`, `item_take_set_playrate` | `item_take_edit` (`item_take_list` remains for reads) | `add`, `crop`, `delete`, `explode`, `rename` (`name`), `set_active` (`take_index`), `set_pitch` (`semitones`), `set_playrate` (`rate`/`pitch_semitones`/`preserve_pitch`) |
| `send_set_volume`, `send_set_pan`, `send_set_mute`, `send_set_channels`, `send_set_midi_channel` | `send_edit` (replacement schema for discovery/describe; `reaper_tool_call` on `send_set_*` aliases executes original native `send.set_*` directly with native range validation and `MCP: send_set_*` undo label, returning `deprecation_warning`) | No `action` field needed: `volume_db`, `pan`, `mute`, `mode`, `phase_inverted`, `mono` **plus new `src_chan`, `dest_chan`, `midi_source_channel`, `midi_dest_channel`** — audio channels, MIDI flags (`I_MIDIFLAGS`) and mixer fields apply atomically in one undo step with full readback and `dry_run` support. |

The underlying bridge commands (`track.set_volume`, `send.set_volume`, etc.) and Lua/EEL2 bridge command handlers are unchanged and still work through `bridge_batch_execute` and the 569-method ReaScript catalog. Lua `send.edit` additionally accepts `src_chan`, `dest_chan`, `midi_source_channel` and `midi_dest_channel`.

## Surface schema & context measurements and evaluation harness

Measured on the compiled binary over real stdio MCP (default `compact` vs previous 291-tool baseline):

| Mode | Listed tools | `tools/list` compact bytes | Approx tokens (bytes/4) | Annotated tools | Tasks reachable (of 32) | Search recall@5 | Safety probes |
|---|---|---|---|---|---|---|---|
| Previous baseline | 291 | 230,766 | ~57,692 | 0 | 32/32 | n/a | n/a |
| `compact` + `all` (default) | 24 | 28,838 | ~7,210 (−88%) | 24 | 32/32 | 30/32 | 2/2 |
| `typed` + `all` | 239 | 235,233 | ~58,808 | 239 | 32/32 | 30/32 | 2/2 |
| `typed` + `core` | 63 | 64,580 | ~16,145 | 63 | 27/32 (27 tasks have an expected tool in `core`) | 27/27 | 2/2 |
| `typed` + `--read-only` | 70 | 58,172 | ~14,543 | 70 | 15/32 (15 read-only tasks) | 15/15 | 4/4 |
| `compact` + `--read-only` | 13 | 10,094 | ~2,524 | 13 | 15/32 (all 15 read-only tasks reachable) | 15/15 | 4/4 |

Notes on interpreting numbers: `typed_all` trades listing breadth for explicit typed schemas (its `tools/list` byte size is slightly above the old 291-tool list because every tool carries annotations, but carries annotations on all 239 tools and `$schema`/`title` JSON-Schema metadata overhead removed from schemas). The default `compact` list is the one that cuts context by ~88%. For search recall, expected tools in the task table are alternative acceptable tools (OR semantics); reachability counts a task as reachable if an expected tool is directly listed or returned by `reaper_tool_search` in top 5.

Run the reproducible benchmark yourself (no REAPER or API keys needed):

```bash
cargo build
python3 scripts/mcp_surface_eval.py --mode static
```

To run an LLM tool-selection and argument-grounding comparison (Anthropic Messages or OpenAI-compatible Chat Completions):

```bash
export ANTHROPIC_API_KEY=...
python3 scripts/mcp_surface_eval.py --mode llm --llm-api anthropic --model claude-sonnet-4-5   --llm-configs default_compact_all,typed_core,typed_all --stop-on-target
```

In LLM mode domain tool executions are **intercepted and validated against their exact `inputSchema` offline** (mutations never touch REAPER), while `reaper_tool_search`, `reaper_tool_describe` and the `DESCRIBE_REQUIRED` guard run against the real MCP server over stdio. It reports task success, turns, search/describe overhead, schema-error calls and average input/output tokens per task. Task definitions and baseline metadata live in `scripts/mcp_surface_eval_tasks.json`.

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

Global Preferences (REAPER **Preferences** / `reaper.ini` values: CPU worker threads, buffer/loopback settings, default project/BPM/metronome/save settings, render defaults, plugins/UI flags, etc.) are **not project settings** and are **NOT covered by project undo**. Five tools expose them via bridge handlers in both Lua and EEL2 bridges (`config.list_keys`, `config.backups` run natively on EEL2; `config.get`, `config.set` and `config.restore` are routed to Lua in default Eel2 mode for bool-false/readback/snapshot safety and in strict `EEL2_FALLBACK=false` mode return `EEL2_UNSAFE_HANDLER` unless `STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2=1`):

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

- **Lane-solo silence diagnostics**: on `I_FREEMODE=2` tracks with lane solo active (`LANESOLO` bitmask non-zero), items on non-soloed lanes can render silent during isolated measurements even though peaks are non-zero in real-time playback. `measure_loudness` (track targets) and `measure_tracks` now attach `warning_code: "ITEMS_ON_NON_SOLOED_FIXED_LANE"` plus a specific `note` (and `non_soloed_item_lanes`) when silence coincides with unmuted items in range sitting on non-soloed lanes, and `warning_code: "SILENT_RENDER_WITH_UNMUTED_ITEMS"` with a routing/level hint when unmuted items exist in range but render is silent. `lane_index` and `LANESOLO`/`YPOS`/`LANEHEIGHT` semantics are derived from REAPER 7 chunk tokens and verified in mocked Lua VM tests; confirm one live-REAPER check on your specific REAPER build after lane-mode changes.

- Loudness measurement follows ITU-R BS.1770-4 K-weighting with 4x windowed-sinc true-peak estimation in native Rust. Measurement renders go to temporary folders and are deleted immediately after measurement; no project undo step is created.
- Drum transcription is a native Rust DSP heuristic (spectral/energy-flux onsets + band energy and decay features). It requires no neural runtime or external model downloads, but its kick/snare/hat/tom classification is heuristic and should be reviewed on complex mixes.
- `analyze_profile_track` and `drum_riff_grid` read a saved `.RPP` project file and its WAV stems directly from disk without needing a REAPER round trip.
- `midi_analyze_harmony` analyzes existing MIDI notes (no render, read-only) via `midi.get_notes` and native Rust theory analysis (`src/music_theory.rs`): chord timeline with bass/inversions/slash chords, Roman numerals, key/mode detection (or manual `root`/`mode` override using the same mode names as `midi_snap_to_scale`), out-of-scale notes, and heuristic theory issues. Pass `item_index`, OR `track_index`/`track`, OR `track_indices` (multiple tracks together enable cross-track semitone clash and bass-vs-accompaniment checks; voice-leading checks such as parallel fifths/octaves and voice crossing run only for single-track/single-item scope). Positions are project quarter-note beats (`start_project_beats`), convertible to seconds and bars using the project tempo map (`tempo.list_markers`). Use `slice_beats` (default 1.0) to set the chord sampling window; adjacent identical chords are merged.
- Mastering & band analysis tools (`src/mastering_dsp.rs`, native Rust, zero-phase filtering) accept `path` (WAV/FLAC/MP3/OGG file on disk without touching the project) OR a REAPER target (`track_index` `-1`/omitted = master, `track`, or `item_index`, `start_time`/`end_time` seconds, `exclude_track_indices` for master):
  - `measure_dynamics` — integrated LUFS, LRA, true peak 4x, PLR (`true_peak - LUFS`), crest and 20 ms micro-crest, short-term loudness percentiles P10/P50/P95, loudest 3s/10s/30s windows with timestamps, transient rate, flat-top/clipping runs, DC offset per channel, LUFS `timeline` (`timeline_seconds`, default 5s) and `dynamics_class`.
  - `measure_stereo_width` — Mid/Side levels, `side_to_mid_db` (same definition as `spectrum`), width index, L/R balance & `pan_index`, global correlation and `mono_folddown_loss_db` (energy lost on mono fold-down), negative-correlation segments, per-band stereo (`preset`/`bands`/`crossover_hz`), timeline and `stereo_flags`.
  - `measure_spectrum_bands` — per-band spectrum and dynamics using zero-phase LR4 bandpass filters: bands via `preset` (`mastering_8` default, `octave_10`, `multiband_4`, `third_octave_31`), custom `bands` (`[{name?, lo_hz, hi_hz}]`) or `crossover_hz`. Returns `rms_dbfs`, `peak_dbfs`, `crest_db`, short-term RMS P10/P50/P90 and `dyn_range_p90_p10_db`, `share_pct`, `target_tilt_delta_db` (vs `target_tilt_db_per_oct`, default 0 = equal energy per octave), `resonance_excess_db`, stereo fields, `timeline_db` and `flags`. Optional `reference_path` (+ `reference_start_time`/`reference_end_time`) adds loudness-matched `reference_delta_db` per band and reference LUFS delta.
  - `mastering_apply` — measurement-driven mastering on master (`track_index` `-1` default) or a track/bus using stock ReaEQ, optional glue ReaComp, optional `JS: Stereo Enhancer` and ReaLimit applied atomically via bridge `fx.setup_chain` (`preset: "mastering"`, single named undo `MCP: mastering_apply`, replaces only `[MIX]`-tagged FX when `clean: true`). Target presets `streaming` (-14 LUFS / -1.0 dBTP), `apple` (-16 / -1.0), `loud` (-9 / -0.8) or explicit `target_lufs`/`ceiling_dbtp`; auto-EQ from measured band tilt and mid/high resonances (300 Hz–9 kHz); optional closed-loop limiter input-gain trim (`verify: true` default, `max_iterations: 2`, `tolerance_lu: 0.5`) guarded by `max_lra_drop_lu` (default 2.5 LU) and `max_boost_db` (default 10 dB). Supports manual overrides (`eq_bands`, `compressor`, `glue_comp`, `stereo_width`, `limiter_enabled`, `limiter_input_db`) and `dry_run` (returns plan and `before` metrics with zero project changes). Note: `stereo_width` (JS Stereo Enhancer) scales the entire Side spectrum including bass — it is not a frequency-selective Mid/Side sub-narrowing tool.
