use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::{tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    bridge::{BridgeClient, EEL2_NATIVE_COMMANDS},
    guide, host,
    logging::OperationLogger,
    logs::{self, OperationLogQuery},
    setup,
};

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackInfoParams {
    /// Zero-based track index.
    track_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendGetAllParams {
    /// Zero-based track index to read sends for (required unless track_indices is given).
    #[serde(default)]
    track_index: Option<i64>,
    /// Batch of track indices to read sends for in ONE call (grouped in data.tracks by track_index).
    #[serde(default)]
    track_indices: Option<Vec<i64>>,
    /// Return flat compact send rows {src_track, send_index, dest_track, volume_db, pan, mute, src_chan, dst_chan} instead of nested audio/send_mode objects.
    #[serde(default)]
    compact: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GuideParams {
    /// Optional section topic to return only a small slice of the guide instead of the full text: overview (compact quick guide), safety, conventions, concepts, tools, adapters, api, config, workflows, troubleshooting, logs, reporting, install. Omit for full guide.
    #[serde(default)]
    topic: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
struct ProjectStructureParams {
    /// Include up to 256 parameter values per FX in each fx_chain entry (default false).
    #[serde(default)]
    include_fx_params: bool,
    /// Include lightweight per-track item lists (item_index, name, position, length, is_midi) (default false).
    #[serde(default)]
    include_items: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackFreezeParams {
    /// Zero-based track index (>= 0).
    track_index: i64,
    /// Required true for real runs that render: freeze writes rendered audio files to disk.
    #[serde(default)]
    allow_disk_write: bool,
    /// Stack another freeze even if track already has I_FREEZECOUNT > 0 (default false: already-frozen track returns already_frozen=true without re-rendering).
    #[serde(default)]
    stack: bool,
    /// Start freeze asynchronously as a background job and return immediately with job_id (Lua schedules the freeze on next defer tick and writes status to a job JSON file). Poll track_job_status(job_id) from disk during render modal, or track_job_status(job_id, wait=true) to block Rust-side until verified completion.
    #[serde(default, rename = "async")]
    run_async: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackJobCancelParams {
    /// Job id of a render_via_cli out-of-process job (1-64 chars of [A-Za-z0-9_-]).
    job_id: String,
    /// Max seconds to wait for terminal job state after cancel signal (default 10, clamp 0.5..120).
    #[serde(default)]
    wait_seconds: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackJobStatusParams {
    /// Job id returned by track_freeze/track_freeze_batch with async=true or render_project/render_stems with async=true (1-64 chars of [A-Za-z0-9_-]).
    job_id: String,
    /// When true, block in Rust (polling job JSON on disk and Win32 modal windows, never sending bridge commands during modal render) until job finishes/fails, a Render Error modal appears, or timeout_seconds elapses. Default false returns immediately from disk.
    #[serde(default)]
    wait: bool,
    /// Maximum wait time in seconds for wait=true (default 600, clamped 1..3600).
    #[serde(default)]
    timeout_seconds: Option<f64>,
    /// For wait=true only: close a Render Error modal window via Win32 WM_CLOSE if one appears (never closes windows without this explicit flag and never blind-retries the freeze). Default false.
    #[serde(default)]
    close_modal_on_error: bool,
    /// Optional slow-render ratio threshold override: slow_render=true when render_wall_seconds > max(20.0, audio_seconds * slow_render_ratio) (default 3.0).
    #[serde(default)]
    slow_render_ratio: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackUnfreezeParams {
    /// Zero-based track index (>= 0).
    track_index: i64,
    /// Unfreeze down to this I_FREEZECOUNT (default 0 = fully unfreeze stacked freezes; max 8 unfreeze steps per track).
    #[serde(default)]
    target_freeze_count: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackFreezeBatchParams {
    /// Zero-based track indices to freeze sequentially (1-200 unique indices >= 0).
    track_indices: Vec<i64>,
    /// Required true for real runs with newly frozen tracks: freeze writes audio files to disk.
    #[serde(default)]
    allow_disk_write: bool,
    /// Stack another freeze on tracks with I_FREEZECOUNT > 0 (default false: already-frozen tracks are idempotent no-ops reported with already_frozen=true).
    #[serde(default)]
    stack: bool,
    /// Continue freezing remaining tracks if one fails (default true).
    #[serde(default)]
    continue_on_error: Option<bool>,
    /// Preview plan and skipped tracks without writing files (default false).
    #[serde(default)]
    dry_run: bool,
    /// Start batch freeze asynchronously and return immediately with job_id. Job JSON on disk updates completed/total/current_track_index and per-track results between tracks; query track_job_status(job_id) or track_job_status(job_id, wait=true). Ignored when dry_run=true.
    #[serde(default, rename = "async")]
    run_async: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackUnfreezeBatchParams {
    /// Zero-based track indices to unfreeze sequentially (1-200 unique indices >= 0).
    track_indices: Vec<i64>,
    /// Unfreeze each track down to this I_FREEZECOUNT (default 0 = fully unfreeze stacked freezes; max 8 steps per track).
    #[serde(default)]
    target_freeze_count: Option<i64>,
    /// Continue unfreezing remaining tracks if one fails (default true).
    #[serde(default)]
    continue_on_error: Option<bool>,
    /// Preview plan without changing tracks (default false).
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxBatchAddParams {
    /// Target zero-based track indices (-1 allowed for master; 1-100 unique).
    track_indices: Vec<i64>,
    /// Plugin name to add to every track (or give fx_names).
    #[serde(default)]
    fx_name: Option<String>,
    /// Multiple plugin names added in order to every track (or give fx_name).
    #[serde(default)]
    fx_names: Option<Vec<String>>,
    /// Optional preset name applied to each added FX and verified.
    #[serde(default)]
    preset_name: Option<String>,
    /// Enabled state for each added FX (default true).
    #[serde(default)]
    enabled: Option<bool>,
    /// Continue after a failed add/preset on a track (default true).
    #[serde(default)]
    continue_on_error: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct FxTargetEntry {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxBatchSetEnabledParams {
    /// Explicit {track_index, fx_index} targets (or use track_indices + fx_index / fx_name).
    #[serde(default)]
    targets: Option<Vec<FxTargetEntry>>,
    /// Track indices (-1 master allowed) when using fx_index or fx_name mode.
    #[serde(default)]
    track_indices: Option<Vec<i64>>,
    /// FX slot index applied to each track in track_indices.
    #[serde(default)]
    fx_index: Option<i64>,
    /// Case-insensitive FX name substring resolved per track in track_indices.
    #[serde(default)]
    fx_name: Option<String>,
    /// New enabled state for all resolved targets.
    enabled: bool,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxBatchSetPresetParams {
    /// Explicit per-FX target entries [{track_index, fx_index}] to disambiguate exactly which plugin instance receives the preset (overrides track_indices/fx_name targeting).
    #[serde(default)]
    targets: Option<Vec<FxTargetEntry>>,
    /// Zero-based track indices array whose FX chain should be targeted (0-based track indices).
    #[serde(default)]
    track_indices: Option<Vec<i64>>,
    /// Zero-based FX index on each target track (used when fx_name is omitted). 0 = first FX slot on track.
    #[serde(default)]
    fx_index: Option<i64>,
    /// FX plugin name or substring to target (used with track_indices or targets). Avoid ambiguous substrings when multiple FX share names — prefer explicit targets or fx_index.
    #[serde(default)]
    fx_name: Option<String>,
    /// Exact plugin preset name (verified against active preset readback).
    preset_name: String,
    /// When true, include FX parameter values after preset load in the response (heavier payload; default false).
    #[serde(default)]
    include_params: bool,
    /// When true, continue applying preset to remaining targets after a single target fails (per-target errors returned; default false stops).
    #[serde(default)]
    continue_on_error: Option<bool>,
    /// Preview preset targeting and planned changes without loading presets or writing FX state.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct SendBatchEditEntry {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based send slot index on the source track (0 = first send; from send_get_all).
    send_index: i64,
    /// Volume/fader gain in decibels (dB) relative to unity: 0.0 dB = unity gain, -6 dB ≈ half amplitude, positive = boost. Omit to keep unchanged in batch entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_db: Option<f64>,
    /// Stereo pan position from -1.0 (full left) through 0.0 (center) to 1.0 (full right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan: Option<f64>,
    /// Mute state (true = mute, false = unmute; omit in batch entries to keep unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mute: Option<bool>,
    /// Operation mode string selecting behavior variant (see tool description or `enum` values for allowed modes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    /// When true, invert signal polarity/phase (180 degrees); false = normal polarity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase_inverted: Option<bool>,
    /// When true, render/convert or analyze in mono instead of stereo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mono: Option<bool>,
    /// Source audio channel number/mask for send channel routing (1-based channel pair convention where 1 = channels 1/2 stereo, 3 = channels 3/4 — check send docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    src_chan: Option<i64>,
    /// Destination channel pair start: 0=ch1/2, 2=ch3/4 (sidechain), etc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dest_chan: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendBatchEditParams {
    /// 1-200 send edits on distinct (track_index, send_index) pairs; all validated before any write.
    sends: Vec<SendBatchEditEntry>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct SendBatchDeleteEntry {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based send slot index on the source track (0 = first send; from send_get_all).
    send_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendBatchDeleteParams {
    /// 1-200 distinct {track_index, send_index} targets; deleted per track in descending send_index order.
    sends: Vec<SendBatchDeleteEntry>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct TempoBatchMarkerSpec {
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position: Option<f64>,
    /// Bar number (1-based musical bar numbering on the project tempo map).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bar: Option<i64>,
    /// Tempo in beats per minute (BPM, > 0, typically 20..300).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bpm: Option<f64>,
    /// Time signature numerator (beats per bar, e.g. 4 for 4/4, 3 for 3/4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_sig_num: Option<i64>,
    /// Time signature denominator (beat value: 2, 4, 8, 16) for new tempo/time-signature marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time_sig_denom: Option<i64>,
    /// When true, tempo marker uses linear BPM interpolation to next marker; false = square (step) interpolation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linear: Option<bool>,
    /// When true, preserve audio item timing relative to source under tempo map changes (stretch/position behavior of TimeMap marker edit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_audio_in_place: Option<bool>,
    /// Target BPM at ramp_to_bar for a one-step tempo ramp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ramp_to_bpm: Option<f64>,
    /// End bar (bar number) of a one-step linear tempo ramp target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ramp_to_bar: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TempoBatchApplyParams {
    /// 1-200 tempo/time-signature marker specs (same fields as tempo_add_marker; distinct resolved times).
    markers: Vec<TempoBatchMarkerSpec>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

fn default_all_tracks() -> i64 {
    -1
}

fn default_item_limit() -> i64 {
    200
}

fn default_marker_limit() -> i64 {
    500
}

fn default_fx_param_limit() -> i64 {
    64
}

fn default_midi_note_limit() -> i64 {
    500
}

fn default_envelope_point_limit() -> i64 {
    2000
}

fn default_envelope_name() -> String {
    "Volume".into()
}

fn default_score_tracks() -> String {
    "all".into()
}

fn default_score_end() -> f64 {
    -1.0
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ChopAnalysisParams {
    /// JSON array of up to 200 non-negative global item indices.
    item_indices: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ScoreAnalysisParams {
    /// JSON array of track indices, or "all".
    #[serde(default = "default_score_tracks")]
    tracks: String,
    /// Range start in seconds.
    #[serde(default)]
    start_time: f64,
    /// Range end in seconds, or -1 for the project end.
    #[serde(default = "default_score_end")]
    end_time: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxInventoryParams {
    /// Optional category: eq, compressor, limiter, reverb, deesser, gate, saturator, multiband or stereo. With category returns compact {category, best, available, user_override}.
    #[serde(default)]
    category: String,
    /// Return the FULL uncapped all_installed list (FX-only by default; pair with include_instruments=true to include VSTi/VST3i/DXi). By default without full_list or include_all_installed, all_installed array is omitted and only best_* picks/metadata are returned (~1 KB).
    #[serde(default)]
    full_list: bool,
    /// Include all_installed array in default (no category) response, capped at 150 entries (use full_list=true for uncapped).
    #[serde(default)]
    include_all_installed: bool,
    /// Include VSTi/VST3i/DXi instrument plugins in all_installed (default false = FX only).
    #[serde(default)]
    include_instruments: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ScriptListParams {
    /// Optional case-insensitive substring matched against relative script paths.
    #[serde(default)]
    filter: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiNotesParams {
    /// Zero-based global MIDI item index.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Maximum notes to return, from 1 to 10000.
    #[serde(default = "default_midi_note_limit")]
    max_results: i64,
    /// When true, return only notes currently selected in REAPER (covers selected-midi-notes queries).
    #[serde(default)]
    selected_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiReplaceRangeParams {
    /// Optional optimistic-concurrency precondition: expected revision hash of the primary target MIDI item (obtained from `midi_get_notes` `revision_hash` of that item). On mismatch fails with STALE_MIDI_REVISION and performs zero writes.
    #[serde(default)]
    expected_revision_hash: Option<String>,
    /// Alias for expected_revision_hash.
    #[serde(default)]
    if_match_revision: Option<String>,
    /// Track index (0-based) whose MIDI notes inside the range should be replaced. Existing MIDI items/regions are kept; a new MIDI item is created only if no existing MIDI item covers the full range.
    track_index: i64,
    /// Range start: beats (quarter notes on project tempo map from project start — matches midi_get_notes start_project_beats) when time_unit="beats" (default), or seconds when time_unit="seconds".
    start_beats: f64,
    /// Range end in the same unit as start_beats (must be > start_beats).
    end_beats: f64,
    /// Replacement notes JSON array (or JSON-encoded string): objects with pitch, velocity?, channel?, start (offset from range start in time_unit), and duration (or end offset). Pass [] to only delete in range.
    #[schemars(schema_with = "crate::any_json_schema")]
    notes: Value,
    /// "beats" (default, quarter notes) or "seconds".
    #[serde(default)]
    time_unit: Option<String>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct InstrumentDrumMapParams {
    /// Track index (0-based) with a drum VSTi instrument.
    track_index: i64,
    /// Optional FX chain index; defaults to the track's instrument slot.
    #[serde(default)]
    fx_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopePointsParams {
    /// Zero-based track index, or -1 for the master track.
    track_index: i64,
    /// Named track envelope; ignored when FX and parameter indices are nonnegative.
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    /// Zero-based FX index, or -1 for a track envelope.
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    /// Zero-based FX parameter index, or -1 for a track envelope.
    #[serde(default = "default_all_tracks")]
    param_index: i64,
    /// Maximum automation points to return, from 1 to 20000.
    #[serde(default = "default_envelope_point_limit")]
    max_results: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopeGetParams {
    track_index: i64,
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    #[serde(default = "default_all_tracks")]
    param_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopeEvaluateParams {
    /// Zero-based track index on the project track list (-1 = master track).
    track_index: i64,
    /// Named track envelope (Volume, Pan, Mute, Width, Volume (Pre-FX), Pan (Pre-FX), Width (Pre-FX)); ignored when fx_index and param_index are both >= 0. Default "Volume".
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    /// Zero-based FX chain index for an FX parameter envelope, or -1 for a track envelope (default -1). Also requires param_index >= 0.
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    /// Zero-based FX parameter index for an FX parameter envelope, or -1 for a track envelope (default -1).
    #[serde(default = "default_all_tracks")]
    param_index: i64,
    /// Timestamps (project timeline seconds, >= 0) at which to evaluate the envelope: array of 1..5000 numbers (or JSON array string). Give `times` or `time`.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    times: Option<Value>,
    /// Single timestamp shorthand (project seconds, >= 0) when `times` omitted.
    #[serde(default)]
    time: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
struct EnvelopePointInput {
    /// Automation point time in project timeline seconds (>= 0; matches envelope_get_points `time`).
    time: f64,
    /// Parameter or automation point value in tool-specific units (track volume envelope: linear amplitude where 1.0 = 0 dB, 0.5 ≈ -6 dB; pan: -1.0..1.0; FX parameter: per plugin scale).
    value: f64,
    /// Envelope point shape index (REAPER envelope shape code, e.g. 0 = linear, 1 = square, 2/3 = bezier/log — default 0 linear).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shape: Option<i64>,
    /// Envelope curve tension value (typically -1.0..1.0; 0 = default curve) shaping point-to-point segment curve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tension: Option<f64>,
    /// Whether this automation point is marked selected in REAPER (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopeAddPointsParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Envelope selector name (e.g. "Volume", "Pan", "Mute", or FX parameter name for FX parameter envelopes).
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    /// Zero-based FX parameter index on the plugin (0-based; discover via fx_get_params).
    #[serde(default = "default_all_tracks")]
    param_index: i64,
    /// Automation point objects array: each has `time` (project timeline seconds), `value` (envelope units — track volume linear 1.0=0 dB, pan -1..1, or for FX envelopes NATIVE RAW PT = TrackFX_GetParam value domain, NOT display dB on warped VST params like ReaEQ Gain where raw 0.25 = 0 dB; for display units use fx_envelope_set_points), optional `shape`, `tension`, `selected`.
    points: Vec<EnvelopePointInput>,
    /// When true, create the target envelope/track if it does not exist (default true for envelope writes).
    #[serde(default = "default_true")]
    create: bool,
    /// Set envelope ACTIVE flag when writing points (default true — prevents writing into an existing ACT 0 envelope that stays inert). Pass false to write deactivated.
    #[serde(default)]
    active: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopeDeletePointParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Envelope selector name (e.g. "Volume", "Pan", "Mute", or FX parameter name for FX parameter envelopes).
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    /// Zero-based FX parameter index on the plugin (0-based; discover via fx_get_params).
    #[serde(default = "default_all_tracks")]
    param_index: i64,
    /// Zero-based envelope automation point index (0 = first point, matching envelope_get_points indices).
    point_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopeClearParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Envelope selector name (e.g. "Volume", "Pan", "Mute", or FX parameter name for FX parameter envelopes).
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    /// Zero-based FX parameter index on the plugin (0-based; discover via fx_get_params).
    #[serde(default = "default_all_tracks")]
    param_index: i64,
    /// Start time on the project timeline in seconds (>= 0; range must end after start_time).
    #[serde(default)]
    start_time: Option<f64>,
    /// Range end position in project timeline seconds (must be greater than start time).
    #[serde(default)]
    end_time: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EnvelopeArmParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Envelope selector name (e.g. "Volume", "Pan", "Mute", or FX parameter name for FX parameter envelopes).
    #[serde(default = "default_envelope_name")]
    envelope_name: String,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default = "default_all_tracks")]
    fx_index: i64,
    /// Zero-based FX parameter index on the plugin (0-based; discover via fx_get_params).
    #[serde(default = "default_all_tracks")]
    param_index: i64,
    /// Record-arm state to set on the track (true = arm for recording, false = unarm).
    #[serde(default)]
    arm: Option<bool>,
    /// Target active state for the action (true = enable/activate, false = deactivate).
    #[serde(default)]
    active: Option<bool>,
    /// When true, make envelope/panel visible in the envelope view; false hides it.
    #[serde(default)]
    visible: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
struct AutomationRangeInput {
    /// Start time on the project timeline in seconds (>= 0; range must end after start_time).
    start_time: f64,
    /// Range end position in project timeline seconds (must be greater than start time).
    end_time: f64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
struct AutomationWriteSpec {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Envelope selector name (e.g. "Volume", "Pan", "Mute", or FX parameter name for FX parameter envelopes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    envelope_name: Option<String>,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fx_index: Option<i64>,
    /// Zero-based FX parameter index on the plugin (0-based; discover via fx_get_params).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    param_index: Option<i64>,
    /// When true, create the target envelope/track if it does not exist (default true for envelope writes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    create: Option<bool>,
    /// Automation point objects array: each has `time` (project timeline seconds), `value` (envelope units — track volume linear 1.0=0 dB, pan -1..1, or for FX envelopes NATIVE RAW PT = TrackFX_GetParam value domain, NOT display dB on warped VST params like ReaEQ Gain where raw 0.25 = 0 dB; for display units use fx_envelope_set_points), optional `shape`, `tension`, `selected`.
    points: Vec<EnvelopePointInput>,
    /// Time ranges array of {start_time, end_time} in project seconds (inclusive replacement ranges for automation points; must have end_time >= start_time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ranges: Option<Vec<AutomationRangeInput>>,
    /// When true, clear existing envelope points in the target range before inserting points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clear_existing_in_range: Option<bool>,
    /// Per-write override for setting envelope ACTIVE flag (default: top-level active or true). `value` in `points` for FX envelopes is native raw PT (TrackFX_GetParam domain), not display dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AutomationApplyParams {
    /// Non-empty array of envelope writes applied atomically in one undo with rollback on error.
    writes: Vec<AutomationWriteSpec>,
    /// Default ACTIVE flag applied to every written envelope after point writes (default true — existing ACT 0 envelopes get activated so they are not inert; each write's `active` overrides). Returned as `envelope_active` per write summary.
    #[serde(default)]
    active: Option<bool>,
    /// Preview automation writes without mutating envelopes: per-envelope selector, ranges, existing/replaced/appended point counts and point preview. Same validation as a live run.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemListParams {
    /// Zero-based track filter, or -1 for all tracks.
    #[serde(default = "default_all_tracks")]
    track_index: i64,
    /// Maximum items to return, from 1 to 2000.
    #[serde(default = "default_item_limit")]
    max_results: i64,
    /// Compact flat item rows.
    #[serde(default)]
    compact: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemInfoParams {
    /// Zero-based global item index.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemSelectParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Whether this automation point is marked selected in REAPER (default false).
    #[serde(default = "default_true")]
    selected: bool,
    /// When true, select this item alone (deselect other items); when false, add/toggle without clearing others.
    #[serde(default)]
    exclusive: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemSplitParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    position: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemSplitPositionsParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// JSON array of absolute project-time positions in seconds.
    positions: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemDuplicateParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Number of copies to create (1..100).
    count: i64,
    /// Spacing in project seconds from source position to first copy (default 0 = item length). Copies are placed at position + k*spacing for k=1..count.
    #[serde(default)]
    spacing_sec: f64,
    /// Optional 0-based fixed lane (`I_FIXEDLANE`) for every created copy; track must be in fixed-lane mode (`I_FREEMODE=2`) and lane_index < fixed lane count. Omit to keep the source item's lane.
    #[serde(default)]
    lane_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemMoveParams {
    /// Project-global 0-based item index (from item_get_all). Ignored when item_guid/guid is given.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// New absolute item start position on the project timeline in seconds (>= 0).
    new_position: f64,
    /// Optional source start offset in seconds (`D_STARTOFFS`, offset into source media from source start, independent of item position). Omit to keep current offset.
    #[serde(default)]
    start_offset: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemLengthParams {
    /// Project-global 0-based item index (from item_get_all). Use item_guid/guid to avoid positional index shifts.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// New item length in project seconds (> 0).
    length: f64,
    /// Optional source start offset in seconds (`D_STARTOFFS`, offset into source media from source start). Omit to keep current offset.
    #[serde(default)]
    start_offset: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemVolumeParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Volume/fader gain in decibels (dB) relative to unity: 0.0 dB = unity gain, -6 dB ≈ half amplitude, positive = boost. Omit to keep unchanged in batch entries.
    volume_db: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemMuteParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Mute state (true = mute, false = unmute; omit in batch entries to keep unchanged).
    mute: bool,
}

fn default_unchanged() -> f64 {
    -1.0
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemFadeParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Fade-in length in seconds (>= 0; on batch entries omit to keep unchanged).
    #[serde(default = "default_unchanged")]
    fade_in: f64,
    /// Fade-out length in seconds (>= 0; on batch entries omit to keep unchanged).
    #[serde(default = "default_unchanged")]
    fade_out: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemInsertMediaParams {
    /// Zero-based destination track index (>= 0).
    track_index: i64,
    /// Absolute path to an audio or MIDI file.
    path: String,
    /// Insert position in project timeline seconds (default 0, >= 0).
    #[serde(default)]
    position: f64,
    /// Optional 0-based fixed lane index (`I_FIXEDLANE`) on a track in fixed-lane mode (`I_FREEMODE=2`); validated against track lane count. Omit for default lane.
    #[serde(default)]
    lane_index: Option<i64>,
}

fn default_midi_item_length() -> f64 {
    4.0
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemCreateMidiParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Item position in project seconds (default 0). Alias start_seconds also accepted.
    #[serde(default)]
    position: Option<f64>,
    /// Alias for position in project seconds; conflicts with a different position value are rejected.
    #[serde(default)]
    start_seconds: Option<f64>,
    /// Item length in project timeline seconds (> 0), unless tool specifies beats or time_unit.
    #[serde(default = "default_midi_item_length")]
    length: f64,
    /// Optional 0-based fixed lane index on tracks in fixed-lane mode (I_FREEMODE=2).
    #[serde(default)]
    lane_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemMoveToTrackParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Destination zero-based track index for move/copy operations (>= 0).
    dest_track_index: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct ItemBatchEntrySpec {
    /// Project-global 0-based item index (from item_get_all). Prefer `item_guid`/`guid` — positional indices shift when items are inserted; ignored when item_guid/guid is given.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Set true to delete this item (deletes run last in descending index order).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delete: Option<bool>,
    /// New item start position on project timeline in seconds (>= 0). Omit to keep current position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position: Option<f64>,
    /// New item length in project timeline seconds (> 0). Omit to keep current length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    length: Option<f64>,
    /// New item take/item volume in dB (0 dB = unity, -6 dB ≈ half amplitude). Omit to keep current volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_db: Option<f64>,
    /// Item mute state (true = mute, false = unmute). Omit to keep current mute state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mute: Option<bool>,
    /// Item fade-in length in seconds (>= 0). Omit to keep current fade-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fade_in: Option<f64>,
    /// Item fade-out length in seconds (>= 0). Omit to keep current fade-out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fade_out: Option<f64>,
    /// Move the item to this destination zero-based track index (position preserved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    move_to_track: Option<i64>,
    /// Set true to create one chunk-cloned copy after the source item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duplicate: Option<bool>,
    /// Optional destination track for the duplicated copy (defaults to source/move target track).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duplicate_track: Option<i64>,
    /// Offset of the duplicate from source position in seconds (defaults to source length).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spacing_sec: Option<f64>,
    /// Optional source start offset in seconds (`D_STARTOFFS`, offset into source media from source start >= 0). Sets it on the item, or on the created copy when `duplicate: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_offset: Option<f64>,
    /// Optional 0-based fixed lane index (`I_FIXEDLANE`) on destination track (`move_to_track`/`duplicate_track` or item's track; requires `I_FREEMODE=2` and lane_index < fixed lane count). Applied after move on the edited item, or on the created copy when `duplicate: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lane_index: Option<i64>,
}

fn string_or_array_schema<T: JsonSchema>(
    _generator: &mut schemars::SchemaGenerator,
) -> schemars::Schema {
    let mut settings = schemars::generate::SchemaSettings::default();
    settings.inline_subschemas = true;
    let mut generator = schemars::SchemaGenerator::new(settings);
    let array_schema = generator.subschema_for::<Vec<T>>();
    let value = serde_json::json!({
        "anyOf": [
            array_schema,
            { "type": "string", "description": "Legacy JSON-encoded array string (native array preferred)" }
        ]
    });
    serde_json::from_value(value).expect("valid schema")
}

fn items_apply_entries_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    string_or_array_schema::<ItemBatchEntrySpec>(generator)
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemsApplyParams {
    /// Native array (preferred, or JSON-encoded string) of up to 200 entries addressed by `item_guid` (preferred; `guid` alias) or positional `item_index`: {item_guid, position?, length?, start_offset?, volume_db?, mute?, fade_in?, fade_out?, lane_index?, move_to_track?, duplicate?, duplicate_track?, spacing_sec?} or {item_guid, delete:true}.
    #[schemars(schema_with = "items_apply_entries_schema")]
    entries: Value,
    /// By default any invalid entry aborts the whole batch before writing. Pass true to apply valid entries and return success=true with partial=true and per-entry errors.
    #[serde(default)]
    allow_partial: Option<bool>,
    /// Preview planned changes without mutating the project. Runs the exact same pre-validation as a live run (invalid entries with allow_partial=false return BATCH_VALIDATION_FAILED) and returns before/after `edits`, `moves`, `duplicates` and `deletes` details.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertNoteParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    channel: i64,
    /// MIDI pitch/note number 0..127 (60 = C4 middle C), or -1 to keep current on edits where documented.
    pitch: i64,
    /// MIDI note velocity 1..127 (1 = softest, 127 = hardest; 0 is note-off).
    velocity: i64,
    /// Note start in seconds (default time_unit) or in beats from item start when time_unit="beats".
    start_position: f64,
    /// Note end in seconds (default time_unit) or in beats from item start when time_unit="beats".
    end_position: f64,
    /// "seconds" (default) or "beats" (start_position/end_position interpreted as beats from item start, tempo-map aware).
    #[serde(default)]
    time_unit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct FxRemoveBatchEntrySpec {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Set true to apply to all FX on the target track (instead of fx_index/fx_indices).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    all: Option<bool>,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fx_index: Option<i64>,
    /// Array of zero-based FX indices on the track (0-based; use fx_get_chain to look up indices).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fx_indices: Option<Vec<i64>>,
    /// When true, include the track's virtual instrument slot (VSTi, FX index 0) in FX operations/removal (default false protects the instrument).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    include_instrument: Option<bool>,
}

fn fx_remove_entries_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    string_or_array_schema::<FxRemoveBatchEntrySpec>(generator)
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct MidiBatchNoteSpec {
    /// MIDI pitch/note number 0..127 (60 = C4 middle C), or -1 to keep current on edits where documented.
    pitch: i64,
    /// MIDI note velocity 1..127 (1 = softest, 127 = hardest; 0 is note-off).
    velocity: i64,
    /// Note start position (project seconds by default, or beats relative to item start when time_unit='beats' and schema allows).
    start: f64,
    /// Note end position in the same time reference/unit as `start` (must be after `start`).
    end: f64,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<i64>,
}

fn midi_notes_batch_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    string_or_array_schema::<MidiBatchNoteSpec>(generator)
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertNotesBatchParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Native array (preferred, or JSON-encoded string) of {pitch, velocity, start, end, channel} note objects.
    #[schemars(schema_with = "midi_notes_batch_schema")]
    notes: Value,
    /// "seconds" (default) or "beats" (note start/end interpreted as beats from item start).
    #[serde(default)]
    time_unit: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiSetNoteParams {
    /// Project-global 0-based MIDI item index (ignored when item_guid/guid is given).
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted. Not a note ID — notes are addressed by positional `note_index`.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid (item GUID, not note GUID).
    #[serde(default)]
    guid: Option<String>,
    /// Positional note index in the take (0-based, after MIDI sort — get it from `midi_get_notes` `notes[].index`).
    note_index: i64,
    /// New MIDI pitch 0..127 (60 = C4), or -1 to keep current pitch.
    #[serde(default = "default_unchanged_i64")]
    pitch: i64,
    /// New MIDI velocity 1..127, or -1 to keep current velocity.
    #[serde(default = "default_unchanged_i64")]
    velocity: i64,
    /// New note start position in absolute project timeline seconds (>= 0), or -1 to keep current start. Pass together with end_position so end > start.
    #[serde(default = "default_unchanged")]
    start_position: f64,
    /// New note end position in absolute project timeline seconds (> start_position), or -1 to keep current end.
    #[serde(default = "default_unchanged")]
    end_position: f64,
    /// MIDI channel 0..15 (0 = channel 1), or -1 to keep current channel.
    #[serde(default = "default_unchanged_i64")]
    channel: i64,
    /// Optional optimistic-concurrency token from `midi_get_notes.revision_hash` (or alias `if_match_revision`). If the take's note state changed since it was read, returns STALE_MIDI_REVISION with {expected_hash, current_hash} and performs zero writes.
    #[serde(default)]
    expected_revision_hash: Option<String>,
    /// Alias for expected_revision_hash.
    #[serde(default)]
    if_match_revision: Option<String>,
}

fn default_unchanged_i64() -> i64 {
    -1
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiNoteIndexParams {
    /// Project-global 0-based MIDI item index (ignored when item_guid/guid is given).
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted. Item GUID, not a note ID.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Positional note index in the take (0-based, matching `midi_get_notes` `notes[].index`).
    note_index: i64,
    /// Optional optimistic-concurrency token from `midi_get_notes.revision_hash` (or alias `if_match_revision`). On mismatch returns STALE_MIDI_REVISION with {expected_hash, current_hash} and deletes nothing.
    #[serde(default)]
    expected_revision_hash: Option<String>,
    /// Alias for expected_revision_hash.
    #[serde(default)]
    if_match_revision: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiSelectNotesParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// When true, select all notes/events; when false, deselect them.
    #[serde(default = "default_true")]
    select_all: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiProgramChangeParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    channel: i64,
    /// MIDI Program Change number 0..127 (0-based program index; e.g. 0 = Acoustic Grand Piano in GM).
    program: i64,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    position: f64,
    /// MIDI Bank Select MSB (CC0) value 0..127 sent before program change; omit to skip.
    #[serde(default)]
    #[schemars(schema_with = "nullable_integer_schema")]
    bank_msb: Option<i64>,
    /// MIDI Bank Select LSB (CC32) value 0..127 sent before program change; omit to skip.
    #[serde(default)]
    #[schemars(schema_with = "nullable_integer_schema")]
    bank_lsb: Option<i64>,
}

fn nullable_integer_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"anyOf": [{"type": "integer"}, {"type": "null"}]})
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertCcParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    channel: i64,
    /// MIDI Control Change number 0..127 (e.g. 7 = volume, 10 = pan).
    cc_number: i64,
    /// MIDI Control Change value 0..127.
    cc_value: i64,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    position: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiExtentsParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Start position in quarter-note beats (QN from project beat 0 / pattern origin per tool).
    start_qn: f64,
    /// End position in quarter-note beats (from project or pattern start per tool).
    end_qn: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiQuantizeParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Grid step size in seconds for position snapping.
    grid_seconds: f64,
    /// Effect/humanization/quantization strength from 0.0 (no effect) to 1.0 (full strength) unless tool specifies otherwise.
    #[serde(default = "default_one")]
    strength: f64,
}

fn default_one() -> f64 {
    1.0
}

fn default_midi_timing_ms() -> f64 {
    15.0
}

fn default_midi_velocity_amount() -> i64 {
    8
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiHumanizeParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Timing offset in milliseconds (negative = early/layback, positive = late, 0 = on grid).
    #[serde(default = "default_midi_timing_ms")]
    timing_ms: f64,
    /// Velocity humanization/scaling amount (0..1 proportion or velocity delta per tool).
    #[serde(default = "default_midi_velocity_amount")]
    velocity_amount: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkerListParams {
    /// Maximum markers and regions to return, from 1 to 5000.
    #[serde(default = "default_marker_limit")]
    max_results: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxTrackParams {
    /// Zero-based track index, or -1 for the master track.
    track_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxIndexParams {
    /// Zero-based track index, or -1 for the master track.
    track_index: i64,
    /// Zero-based FX chain index.
    fx_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxScanParams {
    /// Zero-based track index, or -1 for the master track.
    track_index: i64,
    /// Zero-based FX chain index.
    fx_index: i64,
    /// Preview parameter scan without touching FX parameters.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxRemoveBatchParams {
    /// Native array (preferred, or JSON-encoded string) with track_index and exactly one of all, fx_index or fx_indices. Entries may set include_instrument=true to override instrument protection.
    #[schemars(schema_with = "fx_remove_entries_schema")]
    entries: Value,
    /// Allow removing the track's VSTi instrument slot (default false: instrument is skipped and reported in skipped_instruments).
    #[serde(default)]
    include_instrument: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxSetPresetParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
    /// Exact FX preset name to apply and verify by readback (from fx_list_presets).
    preset_name: String,
    /// When true, include full FX parameter values/readback in the returned payload (larger response; default false).
    #[serde(default)]
    include_params: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxNavigatePresetParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
    /// 1 selects the next preset; -1 selects the previous preset.
    direction: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxMoveParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
    /// Target zero-based index to move the item/FX to (0-based within its chain/container).
    new_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxRenameParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
    /// Non-empty display label, at most 1000 characters.
    new_name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxParamsParams {
    /// Zero-based track index, or -1 for the master track.
    track_index: i64,
    /// Zero-based FX chain index.
    fx_index: i64,
    /// Page size 1..2000 (default 64, safe for 300-650-param VSTs); 0 = all parameters.
    #[serde(default = "default_fx_param_limit")]
    max_results: i64,
    /// Return all matching parameters in one page (default false).
    #[serde(default)]
    all: bool,
    /// Return only these parameter indices (preserving real index numbers; disables default junk-band filtering).
    #[serde(default)]
    param_indices: Option<Vec<i64>>,
    /// Return a single parameter by index (alternative to param_indices).
    #[serde(default)]
    param: Option<i64>,
    /// Case-insensitive substring filter on parameter name (also disables default junk-band filtering).
    #[serde(default)]
    name_contains: Option<String>,
    /// Skip this many matched parameters before returning results (pagination without re-reading earlier pages; default 0).
    #[serde(default)]
    offset: Option<i64>,
    /// Minimum parameter index (inclusive) to include.
    #[serde(default)]
    min_index: Option<i64>,
    /// Maximum parameter index (inclusive) to include.
    #[serde(default)]
    max_index: Option<i64>,
    /// Columnar {fields, rows} output instead of per-param objects (4-5x smaller).
    #[serde(default)]
    compact: Option<bool>,
    /// Include raw_param_value in rows (default false omits it).
    #[serde(default)]
    raw: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendCreateParams {
    /// Source zero-based track index for a routing send (0-based track number, >= 0).
    source_track: i64,
    /// Destination zero-based track index receiving the send/sidechain (0-based, >= 0).
    dest_track: i64,
    /// Source MIDI channel mapping flag (REAPER channel flags: 0 = all/default, 1..16 = specific source channel — check send docs).
    #[serde(default)]
    #[schemars(schema_with = "nullable_integer_schema")]
    midi_source_channel: Option<i64>,
    /// Destination MIDI channel mapping flag (REAPER channel flags: 0 = all/original, 1..16 = specific MIDI channel, 31 = disabled — check send docs).
    #[serde(default)]
    #[schemars(schema_with = "nullable_integer_schema")]
    midi_dest_channel: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendIndexParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Zero-based send slot index on the source track (0 = first send; from send_get_all).
    send_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkerAddParams {
    /// Position in seconds (give position or bar).
    #[serde(default)]
    position: Option<f64>,
    /// Bar number as REAPER numbers bars (alternative to position).
    #[serde(default)]
    bar: Option<i64>,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default)]
    name: String,
    /// Native REAPER marker color integer (0 = default).
    #[serde(default)]
    color: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkerAddRegionParams {
    /// Start position (unit/reference frame per tool: project seconds by default, or beats when time_unit='beats'; for MIDI notes in batch specs absolute or relative per tool time_unit).
    #[serde(default)]
    start: Option<f64>,
    /// End position (unit and reference frame per tool: project seconds by default, or beats when time_unit='beats').
    #[serde(default)]
    end: Option<f64>,
    /// First bar (alternative to start/end; give with end_bar).
    #[serde(default)]
    start_bar: Option<i64>,
    /// Last bar, inclusive (converted to start of end_bar + 1).
    #[serde(default)]
    end_bar: Option<i64>,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default)]
    name: String,
    /// Marker/item/track color: REAPER native color integer (or RGB array/hex where schema allows).
    #[serde(default)]
    color: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkerTargetParams {
    /// Zero-based enumeration index from marker_get_all (marker_index or marker_number).
    #[serde(default)]
    marker_index: Option<i64>,
    /// Persistent REAPER marker/region number (alternative to marker_index).
    #[serde(default)]
    marker_number: Option<i64>,
    /// Optional type guard: refuse operation if target kind does not match.
    #[serde(default)]
    is_region: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkerGoToParams {
    /// Zero-based enumeration index from marker_get_all (marker_index or marker_number).
    #[serde(default)]
    marker_index: Option<i64>,
    /// Persistent REAPER marker/region number (alternative to marker_index).
    #[serde(default)]
    marker_number: Option<i64>,
    /// Optional type guard: refuse operation if target kind does not match.
    #[serde(default)]
    is_region: Option<bool>,
    /// Preview cursor move without moving the edit cursor.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TempoClearAllParams {
    /// Preview removal without deleting tempo or time-signature markers.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkerEditParams {
    /// Zero-based marker enumeration index (from marker_get_all `index`, as returned by EnumProjectMarkers).
    #[serde(default)]
    marker_index: Option<i64>,
    /// Marker/region number (REAPER user-facing marker number from AddProjectMarker2 / marker_get_all `number`, 1-based user numbering).
    #[serde(default)]
    marker_number: Option<i64>,
    /// When true, entry/target is a time region (start+end) rather than a point marker; false = point marker.
    #[serde(default)]
    is_region: Option<bool>,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default)]
    position: Option<f64>,
    /// Bar number (1-based musical bar numbering on the project tempo map).
    #[serde(default)]
    bar: Option<i64>,
    /// Start position (unit/reference frame per tool: project seconds by default, or beats when time_unit='beats'; for MIDI notes in batch specs absolute or relative per tool time_unit).
    #[serde(default)]
    start: Option<f64>,
    /// End position (unit and reference frame per tool: project seconds by default, or beats when time_unit='beats').
    #[serde(default)]
    end: Option<f64>,
    /// Start bar number (1-based musical bar).
    #[serde(default)]
    start_bar: Option<i64>,
    /// End bar number (1-based bar index; region end or exclusive/inclusive per tool description).
    #[serde(default)]
    end_bar: Option<i64>,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default)]
    name: Option<String>,
    /// Marker/item/track color: REAPER native color integer (or RGB array/hex where schema allows).
    #[serde(default)]
    color: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
struct MarkerApplyEntry {
    /// add (default), edit, or delete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    /// Zero-based marker enumeration index (from marker_get_all `index`, as returned by EnumProjectMarkers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marker_index: Option<i64>,
    /// Marker/region number (REAPER user-facing marker number from AddProjectMarker2 / marker_get_all `number`, 1-based user numbering).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marker_number: Option<i64>,
    /// When true, entry/target is a time region (start+end) rather than a point marker; false = point marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    is_region: Option<bool>,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position: Option<f64>,
    /// Bar number (1-based musical bar numbering on the project tempo map).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bar: Option<i64>,
    /// Start position (unit/reference frame per tool: project seconds by default, or beats when time_unit='beats'; for MIDI notes in batch specs absolute or relative per tool time_unit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start: Option<f64>,
    /// End position (unit and reference frame per tool: project seconds by default, or beats when time_unit='beats').
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<f64>,
    /// Start bar number (1-based musical bar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_bar: Option<i64>,
    /// End bar number (1-based bar index; region end or exclusive/inclusive per tool description).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end_bar: Option<i64>,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Marker/item/track color: REAPER native color integer (or RGB array/hex where schema allows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MarkersApplyParams {
    /// Non-empty array (up to 1000) of add/edit/delete entries; validated before any write.
    entries: Vec<MarkerApplyEntry>,
    /// Preview resolved marker/region add/edit/delete entries (`entries` with before/after positions, names, colors) without writing. Same validation as a live run.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TempoAddMarkerParams {
    /// Position in seconds (give position or bar).
    #[serde(default)]
    position: Option<f64>,
    /// Bar number (1-based musical bar numbering on the project tempo map).
    #[serde(default)]
    bar: Option<i64>,
    /// Tempo > 0 and <= 960. Omit for a time-signature-only change.
    #[serde(default)]
    bpm: Option<f64>,
    /// Time signature numerator (beats per bar, e.g. 4 for 4/4, 3 for 3/4).
    #[serde(default)]
    time_sig_num: Option<i64>,
    /// Time signature denominator (beat value: 2, 4, 8, 16) for new tempo/time-signature marker.
    #[serde(default)]
    time_sig_denom: Option<i64>,
    /// When true, tempo marker uses linear BPM interpolation to next marker; false = square (step) interpolation.
    #[serde(default)]
    linear: bool,
    /// When true, preserve audio item timing relative to source under tempo map changes (stretch/position behavior of TimeMap marker edit).
    #[serde(default)]
    keep_audio_in_place: bool,
    /// Optional one-step linear ramp target tempo (give with ramp_to_bar).
    #[serde(default)]
    ramp_to_bpm: Option<f64>,
    /// End bar (bar number) of a one-step linear tempo ramp target.
    #[serde(default)]
    ramp_to_bar: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TempoEditMarkerParams {
    /// Zero-based marker enumeration index (from marker_get_all `index`, as returned by EnumProjectMarkers).
    #[serde(default)]
    marker_index: i64,
    /// Tempo in beats per minute (BPM, > 0, typically 20..300).
    #[serde(default)]
    bpm: Option<f64>,
    /// Time signature numerator (beats per bar, e.g. 4 for 4/4, 3 for 3/4).
    #[serde(default)]
    time_sig_num: Option<i64>,
    /// Time signature denominator (beat value: 2, 4, 8, 16) for new tempo/time-signature marker.
    #[serde(default)]
    time_sig_denom: Option<i64>,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default)]
    position: Option<f64>,
    /// Bar number (1-based musical bar numbering on the project tempo map).
    #[serde(default)]
    bar: Option<i64>,
    /// When true, tempo marker uses linear BPM interpolation to next marker; false = square (step) interpolation.
    #[serde(default)]
    linear: Option<bool>,
    /// When true, preserve audio item timing relative to source under tempo map changes (stretch/position behavior of TimeMap marker edit).
    #[serde(default)]
    keep_audio_in_place: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TempoDeleteMarkerParams {
    /// Zero-based marker enumeration index (from marker_get_all `index`, as returned by EnumProjectMarkers).
    #[serde(default)]
    marker_index: i64,
    /// When true, preserve audio item timing relative to source under tempo map changes (stretch/position behavior of TimeMap marker edit).
    #[serde(default)]
    keep_audio_in_place: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TempoConvertPositionParams {
    #[serde(default)]
    seconds: Option<f64>,
    #[serde(default)]
    bar: Option<i64>,
    /// Beat within bar for bar->seconds conversion (1 = downbeat).
    #[serde(default)]
    beat: Option<f64>,
}

fn default_undo_steps() -> i64 {
    1
}

fn default_track_index() -> i64 {
    -1
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UndoParams {
    /// Number of steps to undo or redo, from 1 to 100.
    #[serde(default = "default_undo_steps")]
    steps: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProjectNotesParams {
    /// Project notes plain-text string (stored in .rpp <NOTES>; max 100 KB; empty string clears all project notes). NOT a MIDI note array.
    notes: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
struct ProjectMetadataParams {
    /// Title metadata tag string (song/item/preset title written to metadata).
    #[serde(default)]
    title: String,
    /// Author metadata tag string written to project or render metadata.
    #[serde(default)]
    author: String,
    /// Album tag string written to rendered media metadata.
    #[serde(default)]
    album: String,
    /// Optional comment/note string stored in metadata or item/track notes.
    #[serde(default)]
    comment: String,
    /// Musical genre or style name string (e.g. "rock", "electronic") influencing pattern/tempo defaults.
    #[serde(default)]
    genre: String,
    /// Release/production year string or integer written to media metadata.
    #[serde(default)]
    year: String,
    /// Track number (1-based IP_TRACKNUMBER convention where noted; prefer 0-based track_index in tool APIs).
    #[serde(default)]
    track_number: String,
    /// Composer metadata tag string written to media/project metadata.
    #[serde(default)]
    composer: String,
    /// ISRC metadata code string (12 characters) for render metadata.
    #[serde(default)]
    isrc: String,
    /// Copyright metadata tag string written to rendered audio metadata.
    #[serde(default)]
    copyright: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
struct ProjectNotesInfoParams {
    /// Title metadata tag string (song/item/preset title written to metadata).
    #[serde(default)]
    title: String,
    /// Author metadata tag string written to project or render metadata.
    #[serde(default)]
    author: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GridParams {
    /// Musical grid division string/number (e.g. "1/8", 8) used to quantize/snap timing.
    grid_division: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RippleParams {
    /// Operation mode string selecting behavior variant (see tool description or `enum` values for allowed modes).
    mode: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackCreateParams {
    /// Insert position, or -1 for the end.
    #[serde(default = "default_track_index")]
    index: i64,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackSelectParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Whether this automation point is marked selected in REAPER (default false).
    #[serde(default = "default_true")]
    selected: bool,
    /// When true, select this item alone (deselect other items); when false, add/toggle without clearing others.
    #[serde(default)]
    exclusive: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProjectPathParams {
    /// Absolute project or backup file path.
    path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProjectOpenParams {
    /// Absolute .rpp project path to open.
    path: String,
    /// How to handle unsaved changes in the current project: "save" (save first, then open without prompt), "discard" (open via noprompt: without saving), or "cancel" (abort if dirty). Omit when project is clean; dirty project without this flag returns UNSAVED_CHANGES instead of blocking on a modal Save dialog.
    #[serde(default)]
    on_unsaved_changes: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProjectNewParams {
    /// How to handle unsaved changes in the current project: "save", "discard" or "cancel". Default avoids modal prompts by refusing when project is dirty.
    #[serde(default)]
    on_unsaved_changes: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ScriptInspectParams {
    /// Path to a .lua or .eel script: absolute path, or relative path under REAPER's Scripts folder (must not contain '..').
    #[serde(alias = "script_path")]
    path: String,
    /// Maximum bytes of script content to return (default 262144 = 256 KiB, max 4194304 = 4 MiB). Full file sha256 and size_bytes are always computed over the whole file; `truncated` indicates content was cut (cut at a UTF-8 boundary).
    #[serde(default)]
    max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProjectSwitchParams {
    /// Project tab identifier returned by `project_list_open` (stable within session). Pass either `project_id` or `tab_index`.
    #[serde(default)]
    project_id: Option<String>,
    /// Zero-based project tab index from `project_list_open`. Pass either `tab_index` or `project_id`.
    #[serde(default)]
    tab_index: Option<i64>,
    /// Preview target switch without changing the active project tab.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ProjectCloseParams {
    /// Project tab identifier returned by `project_list_open`. Pass either `project_id` or `tab_index`.
    #[serde(default)]
    project_id: Option<String>,
    /// Zero-based project tab index from `project_list_open`. Pass either `tab_index` or `project_id`.
    #[serde(default)]
    tab_index: Option<i64>,
    /// How to handle unsaved changes in the target tab: "save" (save first, safety copy for untitled), "discard" (discard unsaved changes via non-modal noprompt load of clean template then close), or "cancel" (abort if dirty). Omit on a dirty tab -> UNSAVED_CHANGES error without closing or showing a modal dialog.
    #[serde(default)]
    on_unsaved_changes: Option<String>,
    /// Preview close plan (`would_close`, `dirty`, `unsaved_blocked`) without closing anything.
    #[serde(default)]
    dry_run: bool,
}

fn validate_unsaved_mode(mode: Option<&str>) -> Result<(), String> {
    match mode {
        None | Some("save") | Some("discard") | Some("cancel") => Ok(()),
        Some(other) => Err(format!(
            "on_unsaved_changes must be 'save', 'discard' or 'cancel', got '{other}'"
        )),
    }
}

fn modal_dialog_block_error() -> Option<String> {
    let dialogs = crate::win32::find_reaper_modal_dialogs();
    if dialogs.is_empty() {
        return None;
    }
    Some(
        serde_json::to_string_pretty(&json!({
            "success": false,
            "error": {
                "code": "REAPER_MODAL_DIALOG_OPEN",
                "message": format!("REAPER currently has {} open modal dialog(s); bridge operations are likely blocked. Close them before opening or creating a project.", dialogs.len()),
                "retryable": false,
                "modal_dialogs": crate::win32::modal_dialogs_json(&dialogs),
            }
        }))
        .unwrap_or_else(|e| format!("{{\"success\":false,\"error\":\"{e}\"}}")),
    )
}

fn default_wav_format() -> String {
    "wav".into()
}

fn default_stem_pattern() -> String {
    "$track".into()
}

fn fx_param_opt_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"anyOf": [{"type": "integer"}, {"type": "string"}, {"type": "null"}]})
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
enum FxParamSelector {
    Index(i64),
    Name(String),
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
enum FxParamInput {
    Number(f64),
    Text(String),
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxAddParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// Plugin name or partial name as REAPER resolves it (e.g. "ReaComp", "ReaEQ", "ReaLimit").
    fx_name: String,
    /// Insert position (0-based), or -1 to append at end.
    #[serde(default = "default_track_index")]
    position: i64,
    /// Add to record-input FX chain instead of normal track FX chain.
    #[serde(default)]
    is_input: bool,
    /// Open the FX window after adding.
    #[serde(default)]
    show: bool,
    /// Reset newly added plugin to factory preset rather than saved default preset (default true).
    #[serde(default = "default_true")]
    factory_preset: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxFindParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// Plugin name or substring to find (default "ReaEQ", which uses REAPER ReaEQ lookup).
    #[serde(default = "default_reaeq_name")]
    fx_name: String,
    /// Instantiate the plugin if not already present (default false).
    #[serde(default)]
    instantiate: bool,
}

fn default_reaeq_name() -> String {
    "ReaEQ".into()
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxSetParamParams {
    /// Track index (0-based) or -1 for master.
    #[serde(default)]
    track_index: Option<i64>,
    /// FX chain index (0-based).
    fx_index: i64,
    /// Parameter index (integer) or name/substring. Give `param` or `param_index` (not both).
    #[serde(default)]
    #[schemars(schema_with = "fx_param_opt_schema")]
    param: Option<FxParamSelector>,
    /// Alias for `param` (matches output `param_index` for round-trip).
    #[serde(default)]
    #[schemars(schema_with = "fx_param_opt_schema")]
    param_index: Option<FxParamSelector>,
    /// Default true. Set false for cached-getter VSTs (Neutron 5 modules, bypassed FX): write once, no settle/getter check (returns written=true, readback_verified=false).
    #[serde(default)]
    verify_readback: Option<bool>,
    /// Parameter value in DISPLAY units (dB/Hz, e.g. 8.7 or "+8.70 dB") unless normalized=true or raw=true; or formatted label string ("Bell", "on"). Never pass a 0..1 position from raw_param_value here without normalized=true — use normalized_value.
    #[serde(default)]
    value: Option<FxParamInput>,
    /// Explicit normalized value 0..1 (mutually exclusive with value/formatted_value/relative).
    #[serde(default)]
    normalized_value: Option<f64>,
    /// Explicit formatted value string such as "-16 dB" or "80 Hz" (mutually exclusive with value/normalized_value/relative).
    #[serde(default)]
    formatted_value: Option<String>,
    /// Relative normalized delta such as 0.05 or -0.1 applied to current normalized value (clamped to 0..1).
    #[serde(default)]
    relative: Option<f64>,
    /// When true, numeric `value` is treated as normalized 0..1 instead of formatted units.
    #[serde(default)]
    normalized: bool,
    /// When true, numeric `value` is written via raw SetParam instead of SetParamNormalized.
    #[serde(default)]
    raw: bool,
    /// Optional global item index (from item_get_all) to address a take's FX chain instead of track FX.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional take index on the item (default -1 = active take) when item_index is given.
    #[serde(default)]
    take_index: Option<i64>,
    /// Render before/after windows to verify audible effect (adds metric_delta and warning if silent).
    #[serde(default)]
    verify_audio: bool,
    /// Window start on project timeline in seconds for audio verification renders (give with verify_end_time; default computed from target items).
    #[serde(default)]
    verify_start_time: Option<f64>,
    /// Window end on project timeline in seconds for audio verification renders (must be > verify_start_time).
    #[serde(default)]
    verify_end_time: Option<f64>,
    /// Audio verification window length in seconds when explicit verify_start_time/end_time omitted (default 8, clamped 1..60).
    #[serde(default)]
    verify_seconds: Option<f64>,
    /// When verify_audio finds no audible effect, revert parameter back to normalized_before and verify revert readback (fields reverted and revert_display).
    #[serde(default)]
    revert_if_silent: bool,
    /// Async settle budget in ms (default 2500, max 30000; 0 disables polling and returns PARAM_READBACK_MISMATCH immediately). Sleeps run in Rust between bridge polls; up to 3 exact-target rewrites at 650 ms spacing.
    #[serde(default)]
    settle_timeout_ms: Option<u64>,
    /// Quantized step tolerance (default 0.002 normalized, raw-span with raw=true; 0 = strict exact). Landing within tolerance returns success=true, verified=true, exact=false, quantized=true immediately without settle loop.
    #[serde(default)]
    tolerance: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxCopyToTrackParams {
    /// Source track index (0-based) or -1 for master.
    src_track_index: i64,
    /// Source FX index (0-based).
    fx_index: i64,
    /// Destination track index (0-based) or -1 for master.
    dest_track_index: i64,
    /// Destination position (0-based), or -1 to append.
    #[serde(default = "default_track_index")]
    position: i64,
    /// Move instead of copy (requires different destination track).
    #[serde(default, rename = "move")]
    move_fx: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxOversamplingParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// FX index (0-based).
    fx_index: i64,
    /// Oversampling shift: 0=off, 1=~96kHz, 2=192kHz, 3=384kHz, 4=768kHz.
    level: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxSaveChainParams {
    /// Track index (0-based) or -1 for master.
    #[serde(default)]
    track_index: Option<i64>,
    /// Chain name (without .RfxChain extension).
    name: String,
    /// Optional subset of FX indices to save (all FX when omitted).
    #[serde(default)]
    fx_indices: Option<Vec<i64>>,
    /// Optional global item index to save take FX chain instead of track FX chain.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional take index when item_index is given (default -1 = active take).
    #[serde(default)]
    take_index: Option<i64>,
    /// Overwrite an existing chain file with the same name (default false).
    #[serde(default)]
    overwrite: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxLoadChainParams {
    /// Track index (0-based) or -1 for master.
    #[serde(default)]
    track_index: Option<i64>,
    /// Saved FX chain name (top-level chain in REAPER's FXChains folder).
    name: String,
    /// Insert position (0-based) or -1 to append.
    #[serde(default)]
    position: Option<i64>,
    /// Optional global item index to load onto a take's FX chain instead.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional take index when item_index is given (default -1 = active take).
    #[serde(default)]
    take_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxListChainsParams {
    /// Optional case-insensitive substring filter on chain name.
    #[serde(default)]
    name_contains: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxProjectFileParams {
    /// Absolute path to a saved .RPP project file.
    rpp_path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxImportFromProjectParams {
    /// Absolute path to a saved .RPP project file.
    rpp_path: String,
    /// Track index in that project (0-based, or -1 for master FX).
    src_track_index: i64,
    /// FX index on that source track, or -1 to import the whole chain.
    fx_index: i64,
    /// Destination track index in the open project (0-based, or -1 for master).
    dest_track_index: i64,
    /// Insert position (0-based) or -1 to append.
    #[serde(default = "default_track_index")]
    position: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxListPresetsParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// FX index (0-based).
    fx_index: i64,
    /// Enumerate preset names by stepping preset index and restoring the original preset (default true). If false, only returns count and current preset.
    #[serde(default = "default_true")]
    enumerate_names: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxEqBandsParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// ReaEQ FX index (0-based). Omit or pass -1 to find ReaEQ automatically (or add a default ReaEQ if none).
    #[serde(default)]
    fx_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxEqSetBandParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// ReaEQ FX index (0-based). Omit or pass -1 to find ReaEQ automatically (or add a default ReaEQ if none).
    #[serde(default)]
    fx_index: Option<i64>,
    /// Band position in ReaEQ (0-based). Give either `band`/`band_index` or `bandtype`.
    #[serde(default)]
    band: Option<i64>,
    /// Clear alias for `band` (0-based band position 0..4).
    #[serde(default)]
    band_index: Option<i64>,
    /// ReaEQ band type for set_eq_band addressing: -1=master gain, 0=hipass, 1=loshelf, 2=band, 3=notch, 4=hishelf, 5=lopass, 6=bandpass, 7=parallel bandpass.
    #[serde(default)]
    bandtype: Option<i64>,
    /// Band index within bandtype (default 0). Prefer `band`/`band_index` to address by band position.
    #[serde(default)]
    bandidx: Option<i64>,
    /// Parameter type for generic value: 0=frequency (Hz), 1=gain (dB), 2=bandwidth (octaves). Required with value; omit when using freq_hz/gain_db/bw_octaves.
    #[serde(default)]
    paramtype: Option<i64>,
    /// Value in real units (Hz, dB, octaves) unless is_normalized=true.
    #[serde(default)]
    value: Option<f64>,
    /// Frequency in Hz (1..100000 unless is_normalized). Can be combined with gain_db, bw_octaves, band_type and enabled in one atomic call.
    #[serde(default)]
    freq_hz: Option<f64>,
    /// Gain in dB. Can be combined with freq_hz, bw_octaves, band_type and enabled in one atomic call.
    #[serde(default)]
    gain_db: Option<f64>,
    /// Bandwidth in octaves (0..10 unless is_normalized). Can be combined with freq_hz, gain_db, band_type and enabled in one atomic call.
    #[serde(default)]
    bw_octaves: Option<f64>,
    /// Write value directly as normalized 0..1 (default false).
    #[serde(default)]
    is_normalized: bool,
    /// Enable or disable the band.
    #[serde(default)]
    enabled: Option<bool>,
    /// Change band filter type: "Low Shelf", "High Shelf", "Band", "Low Pass", "High Pass", "Notch", "Band Pass", "All Pass", "Band (alt)", "Band (alt 2)", "Parallel Band Pass".
    #[serde(default)]
    band_type: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxEnvelopeSetPointsParams {
    /// Zero-based track index (>= 0) or -1 for master track whose FX parameter envelope is written.
    track_index: i64,
    /// Zero-based FX index on the track's FX chain (0-based; discover via fx_get_chain).
    fx_index: i64,
    /// FX parameter selector: zero-based parameter index (integer) or parameter name/substring (string).
    #[serde(alias = "param_index")]
    param: FxParamSelector,
    /// Points to insert: array (or JSON array string) of {time, value} (display units), {time, normalized_value} (0..1) or {time, pt_value} (native raw PT = TrackFX_GetParam domain directly, same domain `value` uses in envelope_add_points — never mix domains in one entry; give exactly one per point), plus optional shape/tension. `value` is in DISPLAY units (dB, Hz, ms, etc. — calibrated via FormatParamValueNormalized without moving cursor); `time` is absolute project timeline seconds (>= 0). Converted to native envelope PT domain (TrackFX_GetParam raw values — JSFX raw slider values, VST raw PT which may be non-linearly related to GetParamNormalized, e.g. ReaEQ Gain PT 0.25 = norm 0.5) via live SetParamNormalized->GetParam probes restored immediately in one Lua block (fallback to min/max linear if probing unsupported).
    #[schemars(schema_with = "crate::any_json_schema")]
    points: Value,
    /// When true, existing envelope points inside [start_time, end_time] (default min..max time of given points) are deleted before inserting the new points so ranges do not stack duplicates (default false).
    #[serde(default)]
    replace_in_range: bool,
    /// Optional range start in project seconds for replace_in_range (default earliest point time).
    #[serde(default)]
    start_time: Option<f64>,
    /// Optional range end in project seconds for replace_in_range (default latest point time).
    #[serde(default)]
    end_time: Option<f64>,
    /// When true (default), create the FX envelope via GetFXEnvelope if it does not exist (no raw PARMENV chunk header editing). Set false to fail if envelope is absent.
    #[serde(default = "default_true")]
    create: bool,
    /// Preview converted PT/normalized/display points and envelope existence without creating or mutating any envelope.
    #[serde(default)]
    dry_run: bool,
    /// Set envelope ACTIVE flag (ACT 1) when writing points. Defaults to true (an existing ACT 0 envelope would otherwise stay inert in audio). Pass false to write points with envelope deactivated.
    #[serde(default)]
    active: Option<bool>,
    /// After writing points, prove the envelope actually modulates audio: render a short window with envelope active vs the same envelope deactivated (ACT 0, FX still enabled) and compare offline PCM (LUFS/RMS delta and max sample diff). Restores prior active flag afterwards. Adds two short renders.
    #[serde(default, alias = "audio_verified")]
    verify_audio: bool,
    /// Optional window start (seconds) for verify_audio (default min point time - 0.5 s, clamped >= 0).
    #[serde(default)]
    verify_start_time: Option<f64>,
    /// Optional window end (seconds) for verify_audio (default window start + verify_seconds).
    #[serde(default)]
    verify_end_time: Option<f64>,
    /// Window length in seconds for verify_audio when verify_end_time omitted (default 8, clamped 1..30).
    #[serde(default)]
    verify_seconds: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxBatchSetParamsParams {
    /// Default track index (0-based or -1 master) for entries that omit their own track_index.
    #[serde(default)]
    track_index: Option<i64>,
    /// Array (or JSON array string) of 1..500 entries `{track_index?, fx_index, param (index or name, or param_index), value | normalized_value | formatted_value | relative, raw?, normalized?, tolerance?, verify_readback?, item_index?}`.
    #[schemars(schema_with = "crate::any_json_schema")]
    entries: Value,
    /// Default normalized tolerance for quantized step landings in this batch (0..1, default 0.002). Per-entry tolerance overrides.
    #[serde(default)]
    tolerance: Option<f64>,
    /// Default readback verification for entries that omit it (default true). Set false for cached-getter plugins (write once, no getter check, readback_skipped=true). Per-entry verify_readback overrides.
    #[serde(default)]
    verify_readback: Option<bool>,
    /// When true, invalid entries are skipped and reported in errors instead of failing the whole batch before any write. Default false validates all entries before any write.
    #[serde(default)]
    allow_partial: bool,
    /// Preview planned values without writing any parameters. Also bypasses reaper_tool_call describe guard when true.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxEnvelopeDeleteParams {
    /// Zero-based track index or -1 for master track.
    track_index: i64,
    /// Zero-based FX chain index (0-based).
    fx_index: i64,
    /// FX parameter selector: parameter index (integer) or parameter name (string). `param_index` also accepted.
    #[serde(alias = "param_index")]
    param: FxParamSelector,
    /// Preview which envelope would be deleted without changing anything.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxEnvelopeEvaluateParams {
    /// Zero-based track index or -1 for master track.
    track_index: i64,
    /// Zero-based FX chain index (0-based).
    fx_index: i64,
    /// FX parameter selector: parameter index (integer) or parameter name (string). `param_index` also accepted.
    #[serde(alias = "param_index")]
    param: FxParamSelector,
    /// Timestamps (project timeline seconds, >= 0) at which to evaluate the envelope: array of 1..5000 numbers (or JSON array string). Give `times` or `time`.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    times: Option<Value>,
    /// Single timestamp shorthand when `times` omitted (project seconds, >= 0).
    #[serde(default)]
    time: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxParallelCompressionParams {
    /// Single source track index (0-based) or -1 for master. Provide this or source_tracks.
    #[serde(default)]
    track_index: Option<i64>,
    /// Source track indices to feed the parallel bus. Provide this or track_index.
    #[serde(default)]
    source_tracks: Option<Vec<i64>>,
    /// Bus track name (default "Parallel Comp Bus").
    #[serde(default = "default_parallel_bus_name")]
    bus_name: String,
    /// Bus placement mode or relative position where the bus track is inserted (e.g. after source tracks / at end).
    #[serde(default)]
    bus_position: Option<i64>,
    /// Blend/send level from source to bus in dB (alias for send_db).
    #[serde(default)]
    blend_db: Option<f64>,
    /// Send level in dB (defaults to blend_db or 0).
    #[serde(default)]
    send_db: Option<f64>,
    /// Bus output return volume in dB (default -8).
    #[serde(default)]
    return_db: Option<f64>,
    /// Compressor threshold in dB (default -24).
    #[serde(default)]
    threshold_db: Option<f64>,
    /// Compressor ratio (default 10).
    #[serde(default)]
    ratio: Option<f64>,
    /// Compressor attack in ms (default 1).
    #[serde(default)]
    attack_ms: Option<f64>,
    /// Compressor release in ms (default 100).
    #[serde(default)]
    release_ms: Option<f64>,
}

fn default_parallel_bus_name() -> String {
    "Parallel Comp Bus".into()
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SidechainSetupParams {
    /// full = aux send ch3/4 + pin mapping + comp tuning (default); send_only = only aux send; compress = send + ReaComp aux detector; reacomp_detector = set ReaComp detector param only; reacomp_external = exact ReaComp external sidechain recipe (I_NCHAN=4, send I_SRCCHAN=0/I_DSTCHAN=2, SignIn raw 0.0018450184725225 [displays 2], Dry raw 0 [-inf dB], Wet raw 1.0 [0 dB]).
    #[serde(default = "default_sidechain_mode")]
    mode: String,
    /// Trigger/source track index (required except for reacomp_detector).
    #[serde(default)]
    source_track: Option<i64>,
    /// Ducked/target track index (required except optional override for reacomp_detector).
    #[serde(default)]
    target_track: Option<i64>,
    /// Target track index for mode=reacomp_detector (alternative to target_track).
    #[serde(default)]
    track_index: Option<i64>,
    /// Pump amount 0..1 used to derive threshold/ratio when not explicit (default 0.7).
    #[serde(default)]
    amount: Option<f64>,
    /// Compressor/envelope attack time in milliseconds.
    #[serde(default)]
    attack_ms: Option<f64>,
    /// Release time in milliseconds (>= 1) for compressor/envelope release.
    #[serde(default)]
    release_ms: Option<f64>,
    /// Ratio value (> 1.0 for compressor ratio; or gain ratio factor per tool).
    #[serde(default)]
    ratio: Option<f64>,
    /// Threshold level in decibels (dB, e.g. -40.0 dBFS) for gating/silence/compression detection.
    #[serde(default)]
    threshold_db: Option<f64>,
    /// Compressor plugin name when finding/adding on target (default "ReaComp").
    #[serde(default = "default_reacomp_name")]
    compressor_name: String,
    /// Existing FX index on target track (omit to find-or-add by compressor_name).
    #[serde(default)]
    fx_index: Option<i64>,
    /// Send level in dB (default 0).
    #[serde(default)]
    send_db: Option<f64>,
    /// Alias for send_db.
    #[serde(default)]
    volume_db: Option<f64>,
    /// For reacomp_detector: true = aux sidechain input, false = main input (default true).
    #[serde(default = "default_true")]
    use_sidechain: bool,
}

fn default_sidechain_mode() -> String {
    "full".into()
}
fn default_reacomp_name() -> String {
    "ReaComp".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct FxChainEntrySpec {
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fx_index: Option<i64>,
    /// "add" (default), "find_or_add" or "find_only".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    add_mode: Option<String>,
    /// Map of parameter name/substring to numeric raw value or formatted string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    params: Option<BTreeMap<String, Value>>,
    /// Map of parameter index (string key, 0-based) to parameter value: numeric = raw TrackFX_SetParam value; string = formatted display string calibrated via FormatParamValueNormalized search (e.g. "-18 dB", "5 ms").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    params_by_index: Option<BTreeMap<String, Value>>,
    /// Named config parameters (e.g. BANDTYPE0 / BANDENABLED0 for ReaEQ).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    named_config: Option<BTreeMap<String, Value>>,
    /// FX preset name string to load onto the plugin after adding (must exist in FX preset list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preset: Option<String>,
    /// FX/envelope/feature enabled state (true = enabled, false = bypassed/disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    /// Optional new name to rename an FX chain instance to in the chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renamed_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct FxChainTrackSpec {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Ordered FX chain specification array (plugin names or chain spec objects) to instantiate/setup on the track.
    fx_chain: Vec<FxChainEntrySpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct FxChainSendSpec {
    /// Source zero-based track index for a routing send (0-based track number, >= 0).
    source_track: i64,
    /// Volume/fader gain in decibels (dB) relative to unity: 0.0 dB = unity gain, -6 dB ≈ half amplitude, positive = boost. Omit to keep unchanged in batch entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_db: Option<f64>,
    /// Stereo pan position from -1.0 (full left) through 0.0 (center) to 1.0 (full right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct FxSetupChainParams {
    /// Multi-track chain specification: array of {track_index, fx_chain: [...]}.
    #[serde(default)]
    tracks: Option<Vec<FxChainTrackSpec>>,
    /// Built-in recipe: "mastering", "vocal", "drum_bus" or "effect_bus". Omit for generic tracks setup.
    #[serde(default)]
    preset: Option<String>,
    /// Target track index for single-track recipes ("vocal") or single-track generic setup; -1 master for "mastering" (default).
    #[serde(default)]
    track_index: Option<i64>,
    /// Display name for the created bus/aux track (e.g. "Reverb Bus").
    #[serde(default)]
    bus_name: Option<String>,
    /// Bus placement mode or relative position where the bus track is inserted (e.g. after source tracks / at end).
    #[serde(default)]
    bus_position: Option<i64>,
    /// Bus RGB color as [r, g, b] integers 0..255.
    #[serde(default)]
    bus_color: Option<Vec<i64>>,
    /// Bus track fader volume in decibels (0 dB = unity).
    #[serde(default)]
    bus_volume_db: Option<f64>,
    /// FX entries for bus/master recipe or single-track setup.
    #[serde(default)]
    fx_chain: Option<Vec<FxChainEntrySpec>>,
    /// Source track specs array for routing sends to the bus (each with `source_track` 0-based track index, optional `volume_db` and `pan`).
    #[serde(default)]
    sends_from: Option<Vec<FxChainSendSpec>>,
    /// Source zero-based track indices array used as inputs/references for the operation.
    #[serde(default)]
    source_tracks: Option<Vec<i64>>,
    /// Send level in decibels (dB, e.g. -12 = quieter send; -inf or very low = muted per bridge).
    #[serde(default)]
    send_db: Option<f64>,
    /// Remove previously [MIX]-tagged FX before applying mastering chain (default true for mastering).
    #[serde(default = "default_true")]
    clean: bool,
    /// Mastering limiter ceiling in dB (default -1.0).
    #[serde(default)]
    true_peak_db: Option<f64>,
    /// High-pass filter cutoff frequency in Hz (e.g. 30 for master HP, 0 = off).
    #[serde(default)]
    hp_freq: Option<f64>,
    /// Compressor threshold in dBFS (negative values, e.g. -18).
    #[serde(default)]
    comp_threshold_db: Option<f64>,
    /// Compressor ratio (> 1.0, e.g. 4 = 4:1).
    #[serde(default)]
    comp_ratio: Option<f64>,
    /// High-air shelf boost in dB for mastering chain preset (0 = no boost).
    #[serde(default)]
    air_boost_db: Option<f64>,
    /// Low-mid mud cut depth in dB (typically negative, e.g. -2.5).
    #[serde(default)]
    mud_cut_db: Option<f64>,
    /// High-mid harshness cut depth in dB (negative or positive magnitude per description, e.g. -3).
    #[serde(default)]
    harsh_cut_db: Option<f64>,
    /// Plate reverb bus track name created/found for the mix FX chain.
    #[serde(default)]
    plate_bus_name: Option<String>,
    /// Send level into plate reverb bus in decibels (dB, typically negative like -12).
    #[serde(default)]
    plate_send_db: Option<f64>,
    /// Glue compressor threshold in dBFS (e.g. -14).
    #[serde(default)]
    glue_threshold_db: Option<f64>,
    /// Glue compressor ratio (> 1.0, e.g. 2 or 4).
    #[serde(default)]
    glue_ratio: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackCreateBusParams {
    /// Bus track name.
    name: String,
    /// Source track indices (non-empty array). Their master sends are disabled unless keep_direct=true.
    source_track_indices: Vec<i64>,
    /// Keep sources' master/parent sends enabled (for parallel buses).
    #[serde(default)]
    keep_direct: bool,
    /// Optional insert position for the bus (default at end).
    #[serde(default)]
    bus_position: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxSetPreferencesParams {
    /// Map of category ("eq", "compressor", "limiter", "reverb", "deesser", "gate", "saturator", "multiband", "stereo") to plugin name override. Merged with existing preferences.
    preferences: BTreeMap<String, String>,
}

fn fx_chunk_bridge_args(params: &FxSetChunkParams) -> Result<Value, String> {
    if let Some(vm) = &params.verify_mode
        && !matches!(vm.as_str(), "auto" | "params" | "chunk_text")
    {
        return Err("verify_mode must be auto, params or chunk_text".into());
    }
    if let Some(pt) = params.param_tolerance
        && (!pt.is_finite() || !(0.0..=0.1).contains(&pt))
    {
        return Err("param_tolerance must be a finite number in 0..0.1".into());
    }
    let chunk_text = params
        .chunk
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            params
                .state
                .as_ref()
                .and_then(|st| st.get("chunk").and_then(Value::as_str))
                .filter(|c| !c.trim().is_empty())
                .map(str::to_string)
        });
    let chunk_b64 = params
        .chunk_base64
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            params
                .state
                .as_ref()
                .and_then(|st| st.get("chunk_base64").and_then(Value::as_str))
                .filter(|c| !c.trim().is_empty())
                .map(str::to_string)
        });
    if chunk_text.is_none() && chunk_b64.is_none() {
        return Err("Provide non-empty `chunk`, `chunk_base64`, or `state` object containing chunk/chunk_base64".into());
    }
    let expected_params: Option<Value> = params
        .expected_params
        .as_ref()
        .map(|v| json!(v))
        .or_else(|| {
            params
                .state
                .as_ref()
                .and_then(|st| st.get("param_values").cloned())
                .filter(|v| v.is_array() && !v.as_array().is_none_or(|a| a.is_empty()))
        });

    Ok(json!({
        "track_index": params.track_index, "fx_index": params.fx_index,
        "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
        "take_index": params.take_index,
        "chunk": chunk_text, "chunk_base64": chunk_b64,
        "prefer_base64": params.chunk_base64.is_some() || (chunk_text.is_none() && chunk_b64.is_some()),
        "expected_params": expected_params,
        "param_tolerance": params.param_tolerance,
        "verify_mode": params.verify_mode,
        "dry_run": params.dry_run,
    }))
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct FxSetChunkParams {
    /// Target track index (0-based) or -1 for master (or item target for take FX).
    #[serde(default)]
    track_index: Option<i64>,
    /// Target existing FX slot index (0-based) whose state will be replaced.
    fx_index: i64,
    /// Optional global item index for take FX target.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID for take FX target (preferred over item_index).
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional take index on item (default active take).
    #[serde(default)]
    take_index: Option<i64>,
    /// FX block text starting with BYPASS or <VST (as returned by fx_get_chunk `data.chunk` or fx_export_state `chunk`). Alternatively pass `state`.
    #[serde(default)]
    chunk: Option<String>,
    /// Alternative to `chunk`: export object returned by fx_export_state (containing `.chunk`, `.chunk_base64` and `.param_values`).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    state: Option<Value>,
    /// Base64 of exact raw FX block bytes (byte-lossless for binary PRESETNAME non-UTF-8 bytes). Takes precedence over `chunk` when supplied; `state.chunk_base64` also used automatically.
    #[serde(default)]
    chunk_base64: Option<String>,
    /// Read exact raw FX chunk bytes from this absolute file on disk server-side (byte-lossless, avoids passing chunk/base64 through LLM context).
    #[serde(default)]
    chunk_path: Option<String>,
    /// Read FX state from file on disk: either full fx_export_state JSON file (with chunk/chunk_base64 and param_values) or a raw chunk file (also auto-loads `<path>.export.json` sidecar param_values when present).
    #[serde(default)]
    state_path: Option<String>,
    /// Expected post-write normalized parameter values (GetParamNormalized snapshot) to verify against after import (or from `state.param_values` / `fx_export_state`). Enables `verified` by param equivalence even when plugin recompresses `<VST>` payload on load.
    #[serde(default)]
    expected_params: Option<Vec<f64>>,
    /// Max allowed |actual - expected| normalized diff per parameter (default 0.0001, range 0..0.1).
    #[serde(default)]
    param_tolerance: Option<f64>,
    /// Verification mode for `verified`: "auto" (default: param equivalence when expected_params/state.param_values available, else `<VST>` text match), "params" (require expected params; `params_mismatched_count == 0`), or "chunk_text" (exact `<VST>` block text equality).
    #[serde(default)]
    verify_mode: Option<String>,
    /// When true, validate and return splice preview without writing chunk or dirtying project.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxGetChunkParams {
    /// Track index (0-based) or -1 for master.
    #[serde(default)]
    track_index: Option<i64>,
    /// FX index (0-based).
    fx_index: i64,
    /// Write exact raw chunk bytes to this absolute file path server-side and return only compact {path, bytes, sha256, fx_name, ...} metadata instead of inline chunk text.
    #[serde(default)]
    output_path: Option<String>,
    /// Return only {bytes, sha256, fx_name, preview (first ~8 lines), ...} without inline chunk or base64.
    #[serde(default)]
    summary_only: Option<bool>,
    /// Optional global item index to read take FX chunk instead.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    #[serde(default)]
    take_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TakeFxTargetParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check; item must belong to this track.
    #[serde(default)]
    track_index: Option<i64>,
    /// Take index on the item, or -1 for active take (default -1).
    #[serde(default = "default_take_index_minus_one")]
    take_index: i64,
}

fn default_take_index_minus_one() -> i64 {
    -1
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TakeFxAddParams {
    #[serde(flatten)]
    target: TakeFxTargetParams,
    /// FX/plugin name or substring to match (e.g. "ReaEQ" or VST name). Disambiguation: if multiple FX match a substring, pass explicit track/fx indices instead of relying on first match.
    fx_name: String,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default = "default_track_index")]
    position: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TakeFxRemoveParams {
    #[serde(flatten)]
    target: TakeFxTargetParams,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TakeFxSetEnabledParams {
    #[serde(flatten)]
    target: TakeFxTargetParams,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
    /// FX/envelope/feature enabled state (true = enabled, false = bypassed/disabled).
    enabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TakeFxGetParamsParams {
    #[serde(flatten)]
    target: TakeFxTargetParams,
    fx_index: i64,
    /// Optional single parameter index; omit to list all parameters.
    #[serde(default)]
    param_index: Option<i64>,
    #[serde(default)]
    max_results: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxBatchSetParamNormalizedValue {
    /// Parameter index (integer) or name/substring (string). Give either param or param_index.
    #[serde(default)]
    param: Option<FxParamSelector>,
    /// Alias for param.
    #[serde(default)]
    param_index: Option<FxParamSelector>,
    /// Normalized target value in 0..1 (written via TrackFX_SetParamNormalized).
    normalized_value: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FxBatchSetParamNormalizedParams {
    /// Track index (0-based) or -1 for master.
    track_index: i64,
    /// Zero-based FX chain index.
    fx_index: i64,
    /// 1..128 entries applied together in one undo point.
    values: Vec<FxBatchSetParamNormalizedValue>,
    /// Optional per-entry getter readback comparison (default false = write-only, no polling).
    #[serde(default)]
    verify_readback: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TakeFxSetParamParams {
    #[serde(flatten)]
    target: TakeFxTargetParams,
    /// Zero-based FX index on the track's FX chain (0 = first FX; matches fx_get_chain `index`).
    fx_index: i64,
    /// Zero-based FX parameter index on the plugin (0-based; discover via fx_get_params).
    param_index: i64,
    /// Raw TakeFX_SetParam value (in parameter range).
    value: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackCompLaneParams {
    /// Zero-based track index.
    track_index: i64,
    /// Zero-based fixed lane index to make play exclusively (track must be in fixed-lane mode).
    lane_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemReverseParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Array of project-global zero-based item indices (0-based from item_get_all).
    #[serde(default)]
    item_indices: Option<Vec<i64>>,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Desired reversed state when not toggling (default true).
    #[serde(default)]
    reversed: Option<bool>,
    /// Flip each item's current reverse state instead of setting a fixed state.
    #[serde(default)]
    toggle: bool,
    /// Use action 40270 to create a reversed copy as a new take preserving the original take.
    #[serde(default)]
    as_new_take: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemNormalizeParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Array of project-global zero-based item indices (0-based from item_get_all).
    #[serde(default)]
    item_indices: Option<Vec<i64>>,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Target measurement: peak, true_peak, rms, lufs_i, lufs_m_max, lufs_s_max (default peak).
    #[serde(default = "default_norm_target")]
    target: String,
    /// Target level in dB (dBFS for peak/rms/true_peak, LUFS for loudness targets; default -1.0).
    #[serde(default)]
    level_db: Option<f64>,
    /// Apply a single shared minimum gain across all items (default false).
    #[serde(default)]
    together: bool,
}

fn default_norm_target() -> String {
    "peak".into()
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemGlueParams {
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Global item indices to glue (at least 2 items).
    #[serde(default)]
    item_indices: Option<Vec<i64>>,
    /// Track whose items to glue.
    #[serde(default)]
    track_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemClipboardParams {
    /// One of copy, cut, paste.
    action: String,
    /// Optional edit cursor position in seconds for paste (cursor restored afterwards).
    #[serde(default)]
    position: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemFindSilenceParams {
    #[serde(default)]
    track_index: Option<i64>,
    /// Global item index; omit to scan all audio items on track_index.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    #[serde(default)]
    threshold_db: Option<f64>,
    #[serde(default)]
    min_length_s: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemRemoveSilenceParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Threshold level in decibels (dB, e.g. -40.0 dBFS) for gating/silence/compression detection.
    #[serde(default)]
    threshold_db: Option<f64>,
    /// Minimum segment length in seconds kept when splitting/removing silence (shorter pieces filtered).
    #[serde(default)]
    min_length_s: Option<f64>,
    /// Extra padding in seconds kept around non-silent audio when trimming silence (>= 0).
    #[serde(default)]
    padding_s: Option<f64>,
    /// Crossfade/fade duration in seconds (>= 0) applied around edits or removed silence cuts.
    #[serde(default)]
    fade_s: Option<f64>,
    /// "none" (default), "track" or "all".
    #[serde(default)]
    ripple: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct ReverseReverbHandoffPoint {
    /// Seconds relative to the word start (lead_in_s is added when placing the envelope point).
    time_s: f64,
    /// Level in dB at this point (omit/null for silence, mapped to 0 amplitude).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    level_db: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ItemAddReverseReverbParams {
    /// Vocal/audio track index whose lines drive the reverse reverb swells.
    track_index: i64,
    /// Approximate line start times in seconds (native array). Each snaps to the nearest word start within snap_s.
    words: Vec<f64>,
    /// Lead-in time in seconds before the target point/phrase start for generated reverse reverb swell.
    #[serde(default)]
    lead_in_s: Option<f64>,
    /// Phrase duration in seconds to slice for reverse-reverb swells (> 0).
    #[serde(default)]
    phrase_s: Option<f64>,
    /// Duration/length in seconds (s = seconds; > 0).
    #[serde(default)]
    length_s: Option<f64>,
    /// Level in decibels (dB, relative to unity 0 dB or target per tool).
    #[serde(default)]
    level_db: Option<f64>,
    /// Center-swell level offset in dB relative to target reverse-reverb peak.
    #[serde(default)]
    center_db: Option<f64>,
    /// Reverb room size parameter 0..1 (larger = bigger room/longer tail).
    #[serde(default)]
    room_size: Option<f64>,
    /// Dampening amount (0..1 or dB per tool description) reducing high frequencies in the generated effect.
    #[serde(default)]
    dampening: Option<f64>,
    /// High-pass filter cutoff frequency in Hz (0 or omitted disables HPF where supported).
    #[serde(default)]
    highpass_hz: Option<f64>,
    /// Low-pass filter starting cutoff frequency in Hz (for filter sweep).
    #[serde(default)]
    lowpass_from_hz: Option<f64>,
    /// Low-pass filter ending cutoff frequency in Hz (for filter sweep).
    #[serde(default)]
    lowpass_to_hz: Option<f64>,
    /// Low-pass filter cutoff curve progression points/tokens for reverse-reverb filter sweep.
    #[serde(default)]
    lowpass_curve: Option<f64>,
    /// Handoff timing parameter (seconds or normalized curve parameter per reverse-reverb planner).
    #[serde(default)]
    handoff: Option<Vec<ReverseReverbHandoffPoint>>,
    /// Phrase fade length in seconds at phrase boundary in reverse-reverb generation.
    #[serde(default)]
    phrase_fade_s: Option<f64>,
    /// Center-swell fall/decay time in seconds (>= 0).
    #[serde(default)]
    center_fall_s: Option<f64>,
    /// Snap/grid step in seconds for reverse-reverb slice boundaries (>= 0).
    #[serde(default)]
    snap_s: Option<f64>,
    /// Threshold level in decibels (dB, e.g. -40.0 dBFS) for gating/silence/compression detection.
    #[serde(default)]
    threshold_db: Option<f64>,
    /// Minimum silence duration in seconds required to qualify for silence detection/removal.
    #[serde(default)]
    min_silence_s: Option<f64>,
    /// Destination folder path for rendered output files (absolute path or relative to project media path per tool).
    #[serde(default)]
    output_folder: Option<String>,
    /// Source track/item/marker name string used to look up source material.
    #[serde(default)]
    source_name: Option<String>,
    /// Track name or substring to find (exact names avoid ambiguity when several tracks share a substring).
    #[serde(default)]
    track_name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemInsertMidiFileParams {
    /// Destination track index (0-based).
    track_index: i64,
    /// Absolute path to an existing .mid file (parsed natively in Lua; never opens a MIDI import dialog).
    midi_path: String,
    /// Position: seconds number or object {"type":"cursor"|"time","seconds":..}|{"type":"bar","bar":..}|{"type":"time_selection"}|{"type":"marker","name":..}|{"type":"region","name":..} (default cursor).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    position: Option<Value>,
    /// Length: seconds number or {"type":"bars","bars":n}|{"type":"seconds","seconds":..}|{"type":"as_generated"} (default computed from events).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    length: Option<Value>,
    /// Whether loop source mode is enabled on the inserted/created item (`loop` key in JSON).
    #[serde(default = "default_true", rename = "loop")]
    loop_on: bool,
    /// When true, clear existing MIDI events in the target range before inserting new events.
    #[serde(default)]
    replace_existing_in_range: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemDeleteInRangeParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Range object (e.g. {"type":"time_selection"} or {"type":"time","seconds":start} with end_time/length_seconds, or range with end).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    range: Option<Value>,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    position: Option<Value>,
    /// Range end position in project timeline seconds (must be greater than start time).
    #[serde(default)]
    end_time: Option<f64>,
    /// Length/duration in project timeline seconds (must be > 0).
    #[serde(default)]
    length_seconds: Option<f64>,
    /// Length expressed in musical bars (bar count on project tempo map; must be > 0).
    #[serde(default)]
    length_bars: Option<f64>,
    /// When true, apply to every track in the project (ignores track_index).
    #[serde(default)]
    all_tracks: bool,
    /// Preview deletion without removing media items. Returns `items` array with item_index, guid, position, length, lane_index, take_name and planned action.
    #[serde(default)]
    dry_run: Option<bool>,
    /// Optional start time in project seconds (alternative to range/position start).
    #[serde(default)]
    start_time: Option<f64>,
    /// Optional lane filter: only affect items with `I_FIXEDLANE` in this array of 0-based fixed lane indices. Protects non-target fixed lanes.
    #[serde(default)]
    lanes: Option<Vec<i64>>,
    /// When true, only affect playing unmuted items (item `B_MUTE == 0` and fixed-lane `C_LANEPLAYS` in {1,2} with `C_ALLLANESPLAY != 0`), preserving silent/alternate take lanes.
    #[serde(default)]
    only_playing: Option<bool>,
    /// When true, split boundary-crossing items with SplitMediaItem and remove only the overlapping portion inside the range, keeping non-overlapping lead-in/tail pieces intact (instead of deleting boundary items whole).
    #[serde(default)]
    trim_boundary_items: Option<bool>,
    /// Optional boundary mode: "delete" (default: delete whole overlapping items) or "trim_to_range" (same as trim_boundary_items=true).
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackMoveParams {
    /// Track indices in their current order to move together (native array).
    track_indices: Vec<i64>,
    /// Target position: move to immediately above this track index counted BEFORE the move (track_count = move to end).
    before_index: i64,
    /// When true, move tracks inside the target folder track context rather than outside it.
    #[serde(default)]
    into_folder: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackClickParams {
    /// Start position (unit/reference frame per tool: project seconds by default, or beats when time_unit='beats'; for MIDI notes in batch specs absolute or relative per tool time_unit).
    #[serde(default)]
    start: Option<f64>,
    /// End of click item in seconds (defaults to project length; required on empty projects).
    #[serde(default)]
    end: Option<f64>,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct RoutingSendSpec {
    /// Source zero-based track index for a routing send (0-based track number, >= 0).
    pub source_track: i64,
    /// Destination zero-based track index receiving the send/sidechain (0-based, >= 0).
    pub dest_track: i64,
    /// Volume/fader gain in decibels (dB) relative to unity: 0.0 dB = unity gain, -6 dB ≈ half amplitude, positive = boost. Omit to keep unchanged in batch entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_db: Option<f64>,
    /// Stereo pan position from -1.0 (full left) through 0.0 (center) to 1.0 (full right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan: Option<f64>,
    /// Source MIDI channel mapping flag (REAPER channel flags: 0 = all/default, 1..16 = specific source channel — check send docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    midi_source_channel: Option<i64>,
    /// Destination MIDI channel mapping flag (REAPER channel flags: 0 = all/original, 1..16 = specific MIDI channel, 31 = disabled — check send docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    midi_dest_channel: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RoutingApplyParams {
    /// Sends to create in one named undo step (native array; all entries validated before any send is created).
    sends: Vec<RoutingSendSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct TrackConfigEntry {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Volume/fader gain in decibels (dB) relative to unity: 0.0 dB = unity gain, -6 dB ≈ half amplitude, positive = boost. Omit to keep unchanged in batch entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_db: Option<f64>,
    /// Stereo pan position from -1.0 (full left) through 0.0 (center) to 1.0 (full right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan: Option<f64>,
    /// Mute state (true = mute, false = unmute; omit in batch entries to keep unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mute: Option<bool>,
    /// Solo state of the track (true = solo, false = unsolo; omit to leave unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    solo: Option<bool>,
    /// RGB array [r, g, b] (0..255) or "#RRGGBB" hex string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "crate::any_json_schema")]
    color: Option<Value>,
    /// Track folder depth offset (-1 closes folder, 0 = normal, 1 = opens child folder depth).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder_depth: Option<i64>,
    /// When true, track master/parent send is enabled (audio routed to master/folder parent); false disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master_send: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct TrackAppendEntry {
    /// Track name for the appended track (omit to keep REAPER default name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Volume/fader gain in dB (0 dB = unity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume_db: Option<f64>,
    /// Pan -1.0..1.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan: Option<f64>,
    /// Mute state for appended track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mute: Option<bool>,
    /// Solo state for appended track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    solo: Option<bool>,
    /// Track color RGB array [r,g,b] or #RRGGBB hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "crate::any_json_schema")]
    color: Option<Value>,
    /// Folder depth offset (-1 closes folder, 0 normal, 1 opens folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder_depth: Option<i64>,
    /// Master/parent send enabled (default true in REAPER).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master_send: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TracksConfigureParams {
    /// Track property specs with explicit track_index (omit when using `append` alone).
    #[serde(default)]
    tracks: Option<Vec<TrackConfigEntry>>,
    /// Append new tracks at the END of the project in order (no track_index needed; no filler tracks created) and return their exact `created_track_indices` in order.
    #[serde(default)]
    append: Option<Vec<TrackAppendEntry>>,
    /// Create tracks up to max track_index when missing (default false: missing tracks are rejected before any write).
    #[serde(default)]
    create_missing: bool,
    /// Preview per-track before/after property diffs (and tracks `create_missing` would create) without writing tracks. Same validation as a live run.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertCcRampParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// MIDI Control Change controller number 0..127 (alias of cc_number on MIDI tools).
    cc: i64,
    /// Starting parameter value at the beginning of an automation ramp (tool-specific units).
    start_value: i64,
    /// Target parameter value at the end of the automation ramp/curve (tool units).
    end_value: i64,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    start_beat: f64,
    /// End beat position (beats; reference frame per tool description).
    end_beat: f64,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default)]
    channel: Option<i64>,
    /// Curve shape: square, linear, slow_start_end, fast_start, fast_end, bezier (default linear for the ramp segment).
    #[serde(default)]
    shape: Option<String>,
    /// Envelope curve tension value (typically -1.0..1.0; 0 = default curve) shaping point-to-point segment curve.
    #[serde(default)]
    tension: Option<f64>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertPitchBendParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Bend amount in semitones (within bend_range).
    semitones: f64,
    /// Position in beats from item start.
    beat: f64,
    /// Pitch-bend range in semitones (default 2).
    #[serde(default)]
    bend_range: Option<f64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default)]
    channel: Option<i64>,
    /// Envelope point shape index (REAPER envelope shape code, e.g. 0 = linear, 1 = square, 2/3 = bezier/log — default 0 linear).
    #[serde(default)]
    shape: Option<String>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertPitchBendRampParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Starting pitch offset in semitones for pitch ramp/transpose start.
    start_semitones: f64,
    /// Ending pitch offset in semitones for a glide/ramp target (semitones, e.g. -12 = octave down).
    end_semitones: f64,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    start_beat: f64,
    /// End beat position (beats; reference frame per tool description).
    end_beat: f64,
    /// Pitch-bend range in semitones (default 2).
    #[serde(default)]
    bend_range: Option<f64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default)]
    channel: Option<i64>,
    /// Envelope point shape index (REAPER envelope shape code, e.g. 0 = linear, 1 = square, 2/3 = bezier/log — default 0 linear).
    #[serde(default)]
    shape: Option<String>,
    /// Envelope curve tension value (typically -1.0..1.0; 0 = default curve) shaping point-to-point segment curve.
    #[serde(default)]
    tension: Option<f64>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiInsertAftertouchParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Aftertouch pressure 0..127.
    pressure: i64,
    /// Beat within the bar (1-based; 1 = downbeat).
    beat: f64,
    /// Optional note pitch for polyphonic aftertouch; omit for channel pressure.
    #[serde(default)]
    pitch: Option<i64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default)]
    channel: Option<i64>,
    /// Envelope point shape index (REAPER envelope shape code, e.g. 0 = linear, 1 = square, 2/3 = bezier/log — default 0 linear).
    #[serde(default)]
    shape: Option<String>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct MidiBatchEventInput {
    /// Event type: cc, pitch_bend, program_change, aftertouch or note.
    #[serde(rename = "type")]
    event_type: String,
    /// Position in beats from item start (mutually exclusive with time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    beat: Option<f64>,
    /// Offset in seconds from item start (or beats when time_unit="beats" and item is new).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time: Option<f64>,
    /// Note duration (beats with beat placement, or seconds; see time_unit / duration_seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration: Option<f64>,
    /// Duration in beats (quarter-note beats on project/item tempo map; must be > 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_beats: Option<f64>,
    /// Duration in project timeline seconds (must be > 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_seconds: Option<f64>,
    /// Start time in project timeline seconds (>= 0; alternative to position/range).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_seconds: Option<f64>,
    /// MIDI Control Change controller number 0..127 (alias of cc_number on MIDI tools).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cc: Option<i64>,
    /// Parameter or automation point value in tool-specific units (track volume envelope: linear amplitude where 1.0 = 0 dB, 0.5 ≈ -6 dB; pan: -1.0..1.0; FX parameter: per plugin scale).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<i64>,
    /// Transposition interval in semitones (negative = down, positive = up, 0 = unison).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    semitones: Option<f64>,
    /// MIDI Program Change number 0..127 (0-based program index; e.g. 0 = Acoustic Grand Piano in GM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<i64>,
    /// MIDI Bank Select MSB (CC0) value 0..127 sent before program change; omit to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bank_msb: Option<i64>,
    /// MIDI Bank Select LSB (CC32) value 0..127 sent before program change; omit to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bank_lsb: Option<i64>,
    /// MIDI aftertouch / channel pressure value 0..127.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pressure: Option<i64>,
    /// MIDI pitch/note number 0..127 (60 = C4 middle C), or -1 to keep current on edits where documented.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pitch: Option<i64>,
    /// MIDI note velocity 1..127 (1 = softest, 127 = hardest; 0 is note-off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    velocity: Option<i64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<i64>,
    /// Envelope point shape index (REAPER envelope shape code, e.g. 0 = linear, 1 = square, 2/3 = bezier/log — default 0 linear).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shape: Option<String>,
    /// Envelope curve tension value (typically -1.0..1.0; 0 = default curve) shaping point-to-point segment curve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tension: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct MidiInsertEventsBatchParams {
    /// Global item index of an existing MIDI item to insert into. Omit to create a new MIDI item on track_index.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Target track index (required when creating a new item; optional cross-check for existing item).
    #[serde(default)]
    track_index: Option<i64>,
    /// Native array of event objects (all validated before any write).
    events: Vec<MidiBatchEventInput>,
    /// Pitch-bend range in semitones (default 2).
    #[serde(default)]
    bend_range: Option<f64>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    #[serde(default)]
    replace: Option<bool>,
    /// Time unit for event time/duration on a new item: "seconds" or "beats".
    #[serde(default)]
    time_unit: Option<String>,
    /// Start time in project timeline seconds (>= 0; alternative to position/range).
    #[serde(default)]
    start_seconds: Option<f64>,
    /// Start position in quarter-note beats (on project tempo map from time 0 unless tool states item-relative; must be >= 0).
    #[serde(default)]
    start_beats: Option<f64>,
    /// Start bar number (1-based musical bar).
    #[serde(default)]
    start_bar: Option<f64>,
    /// Length/duration in project timeline seconds (must be > 0).
    #[serde(default)]
    length_seconds: Option<f64>,
    /// Length in beats (quarter-note beats; must be > 0).
    #[serde(default)]
    length_beats: Option<f64>,
    /// Timeline position in project seconds (absolute project time from time 0; bar/cursor object also accepted where position is an object).
    #[serde(default)]
    position: Option<f64>,
    /// Optional 0-based fixed lane index (on fixed-lane tracks I_FREEMODE=2) for the created item.
    #[serde(default)]
    lane_index: Option<i64>,
    /// Alias for length_seconds.
    #[serde(default)]
    length: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiGetEventsParams {
    #[serde(default)]
    track_index: Option<i64>,
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Event type filter: all (default), cc, pitch_bend, program_change or aftertouch.
    #[serde(rename = "type", default)]
    event_type: Option<String>,
    #[serde(default)]
    cc: Option<i64>,
    /// MIDI channel -1 (all, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    #[serde(default)]
    start_beat: Option<f64>,
    #[serde(default)]
    end_beat: Option<f64>,
    #[serde(default)]
    bend_range: Option<f64>,
    #[serde(default)]
    fields: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiSetEventParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Event index from midi_get_events.
    event_index: i64,
    /// Parameter or automation point value in tool-specific units (track volume envelope: linear amplitude where 1.0 = 0 dB, 0.5 ≈ -6 dB; pan: -1.0..1.0; FX parameter: per plugin scale).
    #[serde(default)]
    value: Option<f64>,
    /// Beat within the bar (1-based; 1 = downbeat).
    #[serde(default)]
    beat: Option<f64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default)]
    channel: Option<i64>,
    /// Envelope point shape index (REAPER envelope shape code, e.g. 0 = linear, 1 = square, 2/3 = bezier/log — default 0 linear).
    #[serde(default)]
    shape: Option<String>,
    /// Envelope curve tension value (typically -1.0..1.0; 0 = default curve) shaping point-to-point segment curve.
    #[serde(default)]
    tension: Option<f64>,
    /// Pitch-bend range in semitones (default 2).
    #[serde(default)]
    bend_range: Option<f64>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiDeleteEventsParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    track_index: Option<i64>,
    /// Project-global zero-based item index (from item_get_all). Prefer item_guid/guid when supplied; 0-based global index across all tracks.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// all (default), cc, pitch_bend, program_change or aftertouch. Notes are never deleted.
    #[serde(rename = "type", default)]
    event_type: Option<String>,
    /// Specific CC number (0..127) filter.
    #[serde(default)]
    cc: Option<i64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    #[serde(default)]
    channel: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// Delete only a specific CC event by its current index (replaces old midi_delete_cc).
    #[serde(default)]
    event_index: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiTransposeParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// Signed pitch shift in semitones (-127..127).
    semitones: i64,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiNudgeParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// Signed beat shift (+ later, - earlier).
    amount_beats: f64,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiRampVelocityParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// Starting MIDI note velocity 1..127 at start of velocity ramp.
    start_velocity: i64,
    /// Target MIDI note velocity 1..127 at the end of a velocity ramp.
    end_velocity: i64,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiScaleVelocityParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// "multiply", "set" or "compress".
    #[serde(default)]
    mode: Option<String>,
    /// Ratio value (> 1.0 for compressor ratio; or gain ratio factor per tool).
    #[serde(default)]
    ratio: Option<f64>,
    /// Parameter or automation point value in tool-specific units (track volume envelope: linear amplitude where 1.0 = 0 dB, 0.5 ≈ -6 dB; pan: -1.0..1.0; FX parameter: per plugin scale).
    #[serde(default)]
    value: Option<i64>,
    /// Pivot point value for stretching/scaling timing or velocity around a reference point.
    #[serde(default)]
    pivot: Option<i64>,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiStrumParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// Total first-to-last onset span within each chord in beats (>= 0).
    spread_beats: f64,
    /// Direction mode string (e.g. "forward"/"reverse"/"up"/"down") for the operation.
    #[serde(default)]
    direction: Option<String>,
    /// Window length in beats over which harmony/chords are analyzed.
    #[serde(default)]
    chord_window_beats: Option<f64>,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiSnapToScaleParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// Root pitch class 0..11 (0=C).
    root: i64,
    /// Scale name (major, minor, harmonic_minor, dorian, phrygian, lydian, mixolydian, locrian, major_pentatonic, minor_pentatonic, blues, whole_tone, chromatic) or custom interval array.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    mode: Option<Value>,
    /// Direction mode string (e.g. "forward"/"reverse"/"up"/"down") for the operation.
    #[serde(default)]
    direction: Option<String>,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiStretchParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// Timing stretch factor (> 0, e.g. 2.0 for double length, 0.5 for half).
    factor: f64,
    /// Pivot beat position (beats from reference start) around which MIDI timing stretches.
    #[serde(default)]
    pivot_beat: Option<f64>,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiLegatoParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// "connect" or "fixed".
    #[serde(default)]
    mode: Option<String>,
    /// "chordal" or "per_pitch".
    #[serde(default)]
    voice: Option<String>,
    /// Maximum allowed note/phrase gap in beats (notes separated by larger gaps form new phrases).
    #[serde(default)]
    max_gap_beats: Option<f64>,
    /// Length in beats (quarter-note beats; must be > 0).
    #[serde(default)]
    length_beats: Option<f64>,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiRemoveOverlapsParams {
    /// Global item index as returned by item_get_all.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Optional track index cross-check.
    #[serde(default)]
    track_index: Option<i64>,
    /// "trim" or "delete".
    #[serde(default)]
    mode: Option<String>,
    /// Minimum kept note/item segment length in beats (shorter pieces are dropped or merged).
    #[serde(default)]
    min_length_beats: Option<f64>,
    /// Lower MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_low: Option<i64>,
    /// Upper MIDI pitch bound 0..127 (inclusive) for filtering/selecting notes.
    #[serde(default)]
    pitch_high: Option<i64>,
    /// Start beat position (beats; reference frame per tool: project beats or item-relative beats).
    #[serde(default)]
    start_beat: Option<f64>,
    /// End beat position (beats; reference frame per tool description).
    #[serde(default)]
    end_beat: Option<f64>,
    /// MIDI channel -1 (all channels, default) or 0..15.
    #[serde(default)]
    channel: Option<i64>,
    /// When true, include note arrays/details in the returned analysis or plan payload.
    #[serde(default)]
    return_notes: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct MidiSummarizeByBarParams {
    /// Track index (0-based) to summarize; omit only if item_index is given.
    #[serde(default)]
    track_index: Option<i64>,
    /// Optional global item index to summarize a single MIDI item.
    #[serde(default)]
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    #[serde(default)]
    start_bar: Option<i64>,
    #[serde(default)]
    end_bar: Option<i64>,
    /// "auto", "gm" or "none" (default auto).
    #[serde(default)]
    drum_names: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiRewriteCcParams {
    /// "all" (default) or native array of {"track_index": i64, "ccs": [{"cc_number", "cc_value", "position", "channel"}]}.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    tracks: Option<Value>,
    /// Range start in project seconds (>= 0).
    start_time: f64,
    /// Range end in project seconds (> start_time).
    end_time: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MidiWipeAllParams {
    /// Track indices to wipe MIDI items on (native array). Omit to wipe MIDI items on all tracks. Audio items untouched.
    #[serde(default)]
    track_indices: Option<Vec<i64>>,
    /// Also clear all project markers/regions (legacy full-wipe behavior; default false for safety).
    #[serde(default)]
    clear_markers: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ActionListParams {
    /// Search words (every word must appear in action name or _SWS/_RS id).
    #[serde(default)]
    query: Option<String>,
    /// Action section: main (default), main_alt, midi_editor, midi_event_list, midi_inline, media_explorer (or numeric section id).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    section: Option<Value>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ActionRunParams {
    /// Numeric action command ID (alternative: action_id).
    #[serde(default)]
    command_id: Option<i64>,
    /// REAPER action command ID (integer or named action ID string) to trigger via Main_OnCommand / NamedCommandLookup.
    #[serde(default)]
    action_id: Option<i64>,
    /// Named command ID such as "_RS..." or "_SWS_..." (leading underscore optional).
    #[serde(default)]
    named_id: Option<String>,
    /// Named command ID, numeric string, or exact action display name.
    #[serde(default)]
    action_name: Option<String>,
    /// Action section (default "main").
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    section: Option<Value>,
    /// Explicitly allow actions that write files to disk (render/save/freeze/apply-FX; default false blocks them).
    #[serde(default)]
    allow_disk_write: bool,
    /// Preview resolved action without running it.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ViewZoomParams {
    /// "project" (default: zoom whole project) or "selection" (zoom to active time selection).
    #[serde(default = "default_view_zoom_mode")]
    mode: String,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
}

fn default_view_zoom_mode() -> String {
    "project".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct BatchCommandSpec {
    /// Bridge command name (e.g. "fx.set_param", "track.rename"). Alternative key: type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    /// Alternative key for bridge command name (`type` in JSON); give either `command` or `type` per step.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "type")]
    cmd_type: Option<String>,
    /// Arguments object for this bridge command step (JSON object matching bridge command payload keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "crate::any_json_schema")]
    args: Option<Value>,
    /// Alias for `args`: JSON object of arguments for this bridge command step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "crate::any_json_schema")]
    payload: Option<Value>,
    /// Per-step dry_run override (true previews this step without applying it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReaperApiListParams {
    /// Exact ReaScript API method name to look up (returns single entry in methods).
    #[serde(default)]
    method: Option<String>,
    /// Filter by category (e.g. track, track_fx, take_fx, midi, item, markers_regions, tempo_time).
    #[serde(default)]
    category: Option<String>,
    /// Filter by mutating flag.
    #[serde(default)]
    mutating: Option<bool>,
    /// Case-insensitive substring filter on method name or description. `query` is accepted as an alias.
    #[serde(default)]
    search: Option<String>,
    /// Alias for search (case-insensitive substring filter on method name or description).
    #[serde(default)]
    query: Option<String>,
    /// Pagination offset, integer >= 0 (default 0).
    #[serde(default)]
    offset: Option<i64>,
    /// Page size 1..2000 (default 100).
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ReaperSetupParams {
    /// Allow launching REAPER executable when REAPER is not running (default true).
    #[serde(default)]
    launch_reaper: Option<bool>,
    /// Ensure managed autostart block in __startup.lua (default true).
    #[serde(default)]
    ensure_autostart: Option<bool>,
    /// Report plan without writing files or launching processes when true.
    #[serde(default)]
    dry_run: bool,
    /// Opt-in cooperative in-place reload of stale running bridge scripts (stop old loop cleanly, then start updated script). Never restarts REAPER or closes the project. Default false.
    #[serde(default)]
    reload_stale_bridges: Option<bool>,
    /// Explicit permission flag for a full REAPER restart. Default false; this server never force-closes REAPER to protect open/unsaved projects — use reload_stale_bridges for in-place bridge reload.
    #[serde(default)]
    allow_reaper_restart: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
struct BridgeRunScriptFileParams {
    /// Absolute path (or path relative to REAPER resource folder, without '..') to a .lua or .eel file. Bridge scripts require allow_bridge_script=true.
    script_path: String,
    /// Which bridge executes registration + Main_OnCommand: "auto" (default: EEL2 native with Lua failover), "lua", or "eel2". Use the surviving bridge to run scripts or recover a dead bridge.
    #[serde(default)]
    engine: Option<String>,
    /// Keep script registered in REAPER Action List after REAPER restart (default false).
    #[serde(default)]
    persist: Option<bool>,
    /// Allow script_path to reference stainless_reaper_mcp_bridge scripts (default false guard). Prefer reaper_setup(reload_stale_bridges=true) for normal reloads; use true deliberately to recover a stopped bridge via the surviving bridge.
    #[serde(default)]
    allow_bridge_script: Option<bool>,
    /// Preview validation and planned script registration without executing. Also usable via reaper_tool_call dry_run gate.
    #[serde(default)]
    dry_run: bool,
    /// Bridge response timeout in seconds (default 30, max 650).
    #[serde(default)]
    timeout_seconds: Option<f64>,
    /// Optional SHA-256 hex digest (64 hex chars, optional "sha256:" prefix) of the script file's exact bytes (from `script_inspect`). Verified before executing — on mismatch fails with SCRIPT_HASH_MISMATCH without running anything. Recommended after inspecting via script_inspect.
    #[serde(default)]
    expected_sha256: Option<String>,
}

fn sha256_file_digest(path: &std::path::Path) -> Result<(String, u64), String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read script file {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    h.update(&bytes);
    let digest = h.finalize();
    let hex = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok((hex, bytes.len() as u64))
}

fn normalize_expected_sha256(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let trimmed = raw.trim().to_ascii_lowercase();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(&trimmed).trim().to_string();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("expected_sha256 must be a 64-character hex SHA-256 digest".into());
    }
    Ok(Some(hex))
}

fn bridge_script_file_args(params: &BridgeRunScriptFileParams) -> Result<Value, String> {
    let path = params.script_path.trim();
    if path.is_empty() || path.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err("script_path must be non-empty and contain no control characters".into());
    }
    let lower = path.to_ascii_lowercase();
    if !lower.ends_with(".lua") && !lower.ends_with(".eel") {
        return Err("script_path must end with .lua or .eel".into());
    }
    let engine = params.engine.as_deref().unwrap_or("auto").trim();
    if !matches!(engine, "auto" | "lua" | "eel2") {
        return Err("engine must be one of auto, lua, eel2".into());
    }
    if params
        .timeout_seconds
        .is_some_and(|t| !t.is_finite() || t < 0.1 || t > 650.0)
    {
        return Err("timeout_seconds must be finite and between 0.1 and 650".into());
    }
    let expected_sha = normalize_expected_sha256(params.expected_sha256.as_deref())?;
    let mut args = json!({
        "script_path": path,
        "persist": params.persist.unwrap_or(false),
        "allow_bridge_script": params.allow_bridge_script.unwrap_or(false),
        "dry_run": params.dry_run,
        "expected_sha256": expected_sha,
    });
    if engine != "auto" {
        args["engine"] = json!(engine);
    }
    Ok(args)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct GetOperationLogParams {
    /// Max operations to return (1..500, default 50), ordered newest_first.
    #[serde(default)]
    limit: Option<usize>,
    /// Skip N most recent matching operations for pagination (default 0).
    #[serde(default)]
    offset: Option<usize>,
    /// Only return failed and unfinished (in-flight/hung) operations (default false).
    #[serde(default)]
    only_errors: bool,
    /// Substring filter on tool name (e.g. "track", "midi", "fx").
    #[serde(default)]
    tool: Option<String>,
    /// Filter by operation_kind ("read_only", "mutation", "diagnostic").
    #[serde(default)]
    operation_kind: Option<String>,
    /// Include full arguments object per entry (default false; failed/unfinished entries always include arguments_preview).
    #[serde(default)]
    include_arguments: bool,
    /// Include full raw result payload per entry (default false; compact error_message is always included on failures).
    #[serde(default)]
    include_results: bool,
    /// Only include operations started at or after this unix timestamp in milliseconds.
    #[serde(default)]
    since_unix_ms: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct GetBridgeLogsParams {
    /// Which bridge files to inspect: "all" (default), "lua", or "eel2".
    #[serde(default)]
    source: Option<String>,
    /// Lines of bridge.log text log to return (1..1000, default 80).
    #[serde(default)]
    tail_lines: Option<usize>,
    /// Only return bridge.log lines containing error/fail/exception/panic/timeout (default false).
    #[serde(default)]
    only_error_lines: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ReaperApiCallParams {
    /// Exact ReaScript API function name (discover names and positional inputs with reaper_api_list).
    method: String,
    /// Positional arguments array (or JSON array string). Track/item/take params accept item_index/track_index integers; take also accepts {"item_index", "take_index"}.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    args: Option<Value>,
    /// Validate arguments and return a plan without executing when true.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ConfigListKeysParams {
    /// Case-insensitive substring filter on key, title and description.
    #[serde(default)]
    search: Option<String>,
    /// Category filter: audio_device, buffer_performance, cpu_threads, midi_devices, recording, project_defaults, media, plugins, render, ui.
    #[serde(default)]
    category: Option<String>,
    /// Filter keys by requires_restart flag.
    #[serde(default)]
    requires_restart: Option<bool>,
    /// Include live current value and found flag from REAPER (default true).
    #[serde(default)]
    include_current: Option<bool>,
    /// Page size 1..500 (default 100).
    #[serde(default)]
    limit: Option<i64>,
    /// Pagination offset, integer >= 0 (default 0).
    #[serde(default)]
    offset: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ConfigGetParams {
    /// Keys to read: native array of strings or JSON array string (up to 500). Unknown catalog keys are read raw with known=false.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    keys: Option<Value>,
    /// Category filter when keys is omitted (same 10 categories as config_list_keys).
    #[serde(default)]
    category: Option<String>,
    /// Case-insensitive substring filter when keys is omitted.
    #[serde(default)]
    search: Option<String>,
    /// Page size 1..500 (default 200 when keys omitted).
    #[serde(default)]
    limit: Option<i64>,
    /// Pagination offset >= 0 (default 0).
    #[serde(default)]
    offset: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ConfigSetParams {
    /// Array of {key, value, persist?} objects (1..32 items) or a JSON array string of them. Alternative: key + value for a single entry.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    entries: Option<Value>,
    /// Single config key name (use instead of entries).
    #[serde(default)]
    key: Option<String>,
    /// Single config value (boolean, integer, finite number or string, matching the key value_type).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    value: Option<Value>,
    /// Persist mode 0..3: 0=session memory only, 1=memory+ini global preference, 2=project default, 3=WritePrivateProfileString to ini. Default from catalog (usually 1).
    #[serde(default)]
    persist: Option<i64>,
    /// Allow keys outside the verified catalog (requires confirm=true for real writes). Default false.
    #[serde(default)]
    allow_raw: Option<bool>,
    /// Explicit confirmation after reviewing dry_run plan. Required for risk=high keys, raw allow_raw keys and reinit_audio=true.
    #[serde(default)]
    confirm: Option<bool>,
    /// Opt-in Audio_Init() after writes (requires confirm=true; experimental, may drop audio briefly). Default false.
    #[serde(default)]
    reinit_audio: Option<bool>,
    /// Return a full plan (old/new/persist/confirm_required) with no writes, no snapshots and no undo steps.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ConfigRestoreParams {
    /// Snapshot backup_id returned by config.set (or listed by config_backups).
    backup_id: String,
    /// Explicit confirmation (required when restoring high-risk/raw keys).
    #[serde(default)]
    confirm: Option<bool>,
    /// Preview restore plan without writing.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ConfigBackupsParams {
    /// Max snapshots to list (1..50, default 20).
    #[serde(default)]
    limit: Option<i64>,
    /// Optional specific backup_id to fetch with full items payload.
    #[serde(default)]
    backup_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct BatchExecuteParams {
    /// Native array of commands to run as ONE named undo block ("MCP: batch_execute"). Use command/args for a single raw command instead.
    #[serde(default)]
    commands: Option<Vec<BatchCommandSpec>>,
    /// Single raw bridge command name to execute (alternative to `commands` array). Bridge command name, NOT MCP tool name.
    #[serde(default)]
    command: Option<String>,
    /// Arguments object for the single raw bridge `command` (used together with top-level `command`).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    args: Option<Value>,
    /// When true (default), stop executing subsequent batch steps on the first failing step. Ignored when atomic=true (which always stops and rolls back).
    #[serde(default)]
    stop_on_error: Option<bool>,
    /// When true, on step failure roll back already-completed steps in the batch (undo of the shared MCP: batch_execute block) and return rolled_back=true. Implies stop_on_error=true. Default false preserves earlier partial-apply behavior.
    #[serde(default)]
    atomic: bool,
    /// Preview all batch steps without executing mutations (passes dry_run to each bridge step handler).
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ScriptRunParams {
    /// Inline Lua source (mutually exclusive with path; `args` via global `args` and vararg). 3 TRAPS: (1) Runtime errors are NOT no-ops — partial edits may remain in project (check error.partial_effects and run project_undo, or pass atomic_undo=true); prefer atomic domain batch tools. (2) NEVER use reaper.InsertMedia(path, 0) — mode 0 is BLOCKED by default (wrong internal last-touched track, returns int not MediaItem, copies to Media/): use domain item_insert_media(track_index, path, position) or non-copying AddMediaItemToTrack(tr)+PCM_Source_CreateFromFile. (3) Real Lua names: DeleteTrackMediaItem(tr, item) (DeleteMediaItem/DeleteItem are nil), master is GetMasterTrack(0) (GetTrack(0,-1) is nil; domain track_index=-1). reaper.defer/atexit blocked. Nil API calls get a fuzzy Closest API hint.
    #[serde(default)]
    code: Option<String>,
    /// Path to a .lua file (absolute path or relative to REAPER's Scripts folder).
    #[serde(default)]
    path: Option<String>,
    /// Alias for path.
    #[serde(default)]
    script_path: Option<String>,
    /// Optional JSON value passed to the script as global `args` and first argument.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    args: Option<Value>,
    /// Execution timeout in seconds via debug hook (default 30, max 600).
    #[serde(default)]
    timeout_seconds: Option<f64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    dry_run: bool,
    /// Explicitly opt out of timeout enforcement if debug.sethook is unavailable (risk of hanging REAPER).
    #[serde(default)]
    allow_no_timeout: Option<bool>,
    /// Custom undo block label for this script (default "MCP: script_run"). Use one label for related edits or batch_execute for one combined undo entry.
    #[serde(default)]
    undo_label: Option<String>,
    /// Skip wrapping execution in an undo block (for self-restoring diagnostic scripts that must not pollute Undo history). Default false; if the script errors/times out without undo grouping, verify/restore state manually.
    #[serde(default)]
    suppress_undo: bool,
    /// Optional atomic rollback on script runtime error or timeout (default false): reverts the script's named undo block via Undo_DoUndo2 ONLY when the current REAPER undo entry label matches our block label (protects unrelated user undo history). Reports rolled_back=true/false. Note: undo does NOT delete files already copied into project Media/ or external file writes.
    #[serde(default)]
    atomic_undo: Option<bool>,
    /// Explicit opt-in to legacy unsafe reaper.InsertMedia mode 0 execution inside script_run sandbox (default false = mode%4==0 is BLOCKED with ACTION_BLOCKED before any side effect). Prefer item_insert_media domain tool instead.
    #[serde(default)]
    allow_unsafe_insert_media: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ChopPipelineParams {
    /// Global source audio item index.
    #[serde(default = "crate::default_missing_item_index")]
    item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Chop style: future_bass, chillstep, porter, trap, mura_masa, odesza.
    style: Option<String>,
    /// slice-preserve or melody.
    mode: Option<String>,
    /// Number of bars (1..32, default 4).
    bars: Option<i64>,
    /// Tempo BPM for grid (0 or omit = project tempo).
    bpm: Option<f64>,
    /// Source musical key root (e.g. "C", "Am").
    source_key: Option<String>,
    /// Target key root for uniform transpose.
    target_key: Option<String>,
    /// Chord progression string ("Am - F - C - G" or comma separated).
    chord_progression: Option<String>,
    /// Name of the main chop track.
    target_track_name: Option<String>,
    /// Mute the original source track (default true).
    mute_original: Option<bool>,
    /// PRNG seed for permutations.
    seed: Option<i64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ChopToChordTonesParams {
    /// Global item indices of the chop items (1..200).
    item_indices: Vec<i64>,
    /// Target chord progression string (required, non-empty).
    chord_progression: String,
    /// Layout: follow, ascending, porter, root.
    layout: Option<String>,
    /// Beats per chord (1..16, default 4).
    beats_per_chord: Option<f64>,
    /// Tempo BPM for layout timing (0 or omit = project tempo).
    bpm: Option<f64>,
    /// Source root note name (e.g. "C").
    source_root: Option<String>,
    /// Source musical key string (original key of material being transposed/analyzed).
    source_key: Option<String>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ChopStackParams {
    /// Global item indices of chop items to stack layers from.
    item_indices: Vec<i64>,
    /// Layer pitch intervals in semitones (default [7, 12]).
    intervals_semitones: Option<Vec<f64>>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeArrangementParams {
    /// Native array of track objects {track_index, track_name?, position?, length?, notes?, ccs?} or shorthand string "0|C4:1:100 r:1 ...|...".
    #[schemars(schema_with = "crate::any_json_schema")]
    tracks: Value,
    /// Replace existing items on target tracks (default false; required to rewrite previously composed tracks).
    clear_existing: Option<bool>,
    /// Allow more than 2 tracks or 30 notes (max 64 tracks / 5000 notes).
    allow_large: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeEditSectionParams {
    /// Start time on the project timeline in seconds (>= 0; range must end after start_time).
    start_time: f64,
    /// Range end position in project timeline seconds (must be greater than start time).
    end_time: f64,
    /// "all" (default) or array of {track_index, notes?, ccs?}.
    #[schemars(schema_with = "crate::any_json_schema")]
    tracks: Option<Value>,
    /// all, ccs_only, or notes_only (default all).
    mode: Option<String>,
    /// Trim touched MIDI items to [start_time, end_time] (default false).
    trim_item: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeChordsParams {
    /// Destination track index used when creating a new MIDI item.
    #[serde(default)]
    track_index: Option<i64>,
    /// Chord list string separated by commas or " - ", e.g. "Cmaj7, Fmaj7, G7, C".
    chords: String,
    /// Optional global item index of an existing MIDI item to write into.
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Start position in quarter-note beats (QN from project beat 0 / pattern origin per tool).
    start_qn: Option<f64>,
    /// Duration of each chord in quarter-note beats (QN >= 0).
    chord_duration_qn: Option<f64>,
    /// MIDI note velocity 1..127 (1 = softest, 127 = hardest; 0 is note-off).
    velocity: Option<i64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    channel: Option<i64>,
    /// Base MIDI octave for chord voicings (e.g. 4 = around C4/middle C).
    base_octave: Option<i64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeDrumPatternParams {
    /// Destination track index used when creating a new MIDI item.
    track_index: i64,
    /// Drum lanes text, one lane per line using k/s/h/o/c/r/t/l/i/p/b and '.' rests.
    pattern: String,
    /// Optional global item index of an existing MIDI item.
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Grid subdivisions per bar (e.g. 16 for 16th-note grid in 4/4, integer >= 1).
    steps_per_bar: Option<i64>,
    /// Number of bars to generate or cover (integer >= 1).
    bar_count: Option<i64>,
    /// MIDI note velocity 1..127 (1 = softest, 127 = hardest; 0 is note-off).
    velocity: Option<i64>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    channel: Option<i64>,
    /// Start position in quarter-note beats (QN from project beat 0 / pattern origin per tool).
    start_qn: Option<f64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeResetParams {
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeDemoProjectParams {
    /// Project tempo BPM to set (20..400, default 140).
    bpm: Option<f64>,
    /// Delete existing MIDI items first (default true; pass false to preserve them).
    clean_first: Option<bool>,
    /// Delete markers when clean_first is true (default false).
    clear_markers: Option<bool>,
    /// Prefix for the 7 demo track names.
    name_prefix: Option<String>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct LoopEntryInput {
    /// Destination track name (matched case-sensitively, created if absent).
    track_name: String,
    /// Absolute path to the audio loop file.
    file_path: String,
    /// Start position in project seconds (default 0).
    position_sec: Option<f64>,
    /// Override loop source BPM (40..300) when filename has none or wrong BPM.
    source_bpm: Option<f64>,
    /// Per-entry tempo-match override.
    match_tempo: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct LoopLoadParams {
    /// Native array of up to 100 loop entries.
    loops: Vec<LoopEntryInput>,
    /// Project tempo to set before loading (0 = keep current; else 40..300).
    project_bpm: Option<f64>,
    /// Stretch loops to project tempo preserving pitch (default true).
    match_tempo: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct AudioScanFolderParams {
    /// Absolute path to an existing audio loop folder.
    path: String,
    /// Descend into subdirectories (default true).
    recursive: Option<bool>,
    /// Maximum results (1..5000, default 500; with filters caps matches up to 50000 visited).
    max_files: Option<i64>,
    /// Space-separated AND terms matched against full path (case-insensitive).
    query: Option<String>,
    /// Minimum parsed BPM filter (0 = no filter).
    min_bpm: Option<i64>,
    /// Maximum parsed BPM filter (0 = no filter).
    max_bpm: Option<i64>,
    /// Parsed role filter (kick, snare, hat, ride, perc, bass, pad, lead, vocal, fx, drums).
    role: Option<String>,
    /// Key filter root + optional accidental, e.g. "D", "F#", "Dm".
    key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct AudioListSubfoldersParams {
    /// Absolute path to an existing folder.
    path: String,
    /// Depth levels to descend (>=1, default 2).
    max_depth: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct AudioDetectBpmParams {
    /// Native array of file paths (max 1000) whose filename BPMs are tallied.
    file_paths: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct InstrumentInventoryParams {
    /// Action: discover (default), list, show, save, load, remove.
    action: Option<String>,
    /// Search needle for plugin cache and preset file discovery.
    query: Option<String>,
    /// Content folders to scan recursively for presets (.serumpreset, .fxp, .rfxchain, .nki, .sfz).
    content_roots: Option<Vec<String>>,
    /// Max results per category (1..2000, default 200).
    limit: Option<i64>,
    /// Override REAPER resource directory for cache discovery.
    resource_dir: Option<String>,
    /// Instrument name (lowercase letters, digits, - or _) for library actions.
    name: Option<String>,
    /// Role filter (guitar, bass, drums, synth, keys, orchestral, vocal, other).
    role: Option<String>,
    /// Tag filter for action=list.
    tag: Option<String>,
    /// Track name (string) or index (integer) target for save/load.
    #[schemars(schema_with = "crate::any_json_schema")]
    track: Option<Value>,
    /// Zero-based track index target for save/load.
    track_index: Option<i64>,
    /// Sample/library name or category filter string for instrument library lookup.
    library: Option<String>,
    /// Plugin/FX name string (e.g. "ReaEQ", VSTi name) used to look up presets/instruments.
    plugin: Option<String>,
    /// Custom mapping overrides object or map names array for drum/instrument maps.
    #[schemars(schema_with = "crate::any_json_schema")]
    maps: Option<Value>,
    /// Playable MIDI range [low, high].
    range: Option<Vec<i64>>,
    /// Articulation names array to include/filter for the drum map or instrument.
    #[schemars(schema_with = "crate::any_json_schema")]
    articulations: Option<Value>,
    /// Tags array of strings categorizing the library item, preset or style search.
    tags: Option<Vec<String>>,
    /// Optional free-text comment/notes string for library metadata (reserved optional field, plain text — not MIDI note objects).
    notes: Option<String>,
    /// Allow replacing an existing saved user chain/entry.
    overwrite: Option<bool>,
    /// Allow loading onto a track that already has FX.
    allow_existing_fx: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct InstrumentInsertAuditionParams {
    /// GUID of target track (preferred selector).
    target_track_guid: Option<String>,
    /// Exact track name selector when guid is not given.
    track: Option<String>,
    /// Zero-based track index selector.
    track_index: Option<i64>,
    /// Start position in seconds (>=0, default 0).
    start_seconds: Option<f64>,
    /// Base MIDI pitch 0..115 (default 69).
    pitch: Option<i64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct RiffGridToolParams {
    /// Path to a saved .RPP project file on disk (read-only parse).
    project: String,
    /// Exact track name in the project whose first audio item drives onset detection.
    track: String,
    /// Number of bars in the kick lane (1..128, default 4).
    bars: Option<i64>,
    /// Starting bar offset (0-based bar number, default 0).
    start_bar: Option<i64>,
    /// Grid cells per bar (default 16).
    grid: Option<i64>,
    /// Percent of strongest attacks to keep (0..100, default 100).
    keep_pct: Option<f64>,
    /// Calibration shift in grid steps (+1 = one step later).
    offset_steps: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ProfileTrackToolParams {
    /// Path to a saved .RPP project file on disk (read-only parse).
    project: String,
    /// Exact track name in the project.
    track: String,
    /// Number of bars to profile (omit, null or 0 for whole item).
    bars: Option<i64>,
    /// Starting bar offset (0-based, default 0).
    start_bar: Option<i64>,
    /// Optional cap on music seconds from start_bar (must fit at least one bar).
    max_seconds: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct DrumInsertGrooveParams {
    /// Inline drum DSL text (exclusive with dsl_path, unless comparing candidates).
    dsl_text: Option<String>,
    /// Path to a .dsl file (exclusive with dsl_text).
    dsl_path: Option<String>,
    /// Target track name or zero-based integer index.
    #[schemars(schema_with = "crate::any_json_schema")]
    track: Option<Value>,
    /// Target track index (takes precedence).
    track_index: Option<i64>,
    /// Target track display name used to find destination track by name.
    target_track_name: Option<String>,
    /// Insert position: seconds number or position object {type:"bar",bar:N} (default cursor).
    #[schemars(schema_with = "crate::any_json_schema")]
    position: Option<Value>,
    /// Absolute position on project timeline in seconds (>= 0).
    position_sec: Option<f64>,
    /// Default drum kit map name if DSL omits @map (default GM Standard).
    map: Option<String>,
    /// Random seed integer for reproducible humanization/variation/generation (same seed = same output).
    seed: Option<i64>,
    /// Humanize amount 0..100 (default 20).
    humanize: Option<f64>,
    /// Delete overlapping items on target track before inserting (default false).
    replace: Option<bool>,
    /// Informational pattern tempo metadata (project tempo map governs grid timing).
    tempo: Option<f64>,
    /// Set project BPM to tempo/DSL tempo before inserting (default false).
    set_project_tempo: Option<bool>,
    /// MIDI channel 0..15 (default 9, GM drums).
    channel: Option<i64>,
    /// Workshop mode: compare up to 20 candidate DSL strings without writing MIDI (unless apply_best=true).
    candidates: Option<Vec<String>>,
    /// In candidates mode, also insert the winning DSL candidate (default false).
    apply_best: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct DrumHumanizeTakeParams {
    /// Target track name (when item_index omitted).
    track: Option<String>,
    /// Target track index (when item_index omitted).
    track_index: Option<i64>,
    /// Optional global item index of a MIDI item (overrides track lookup).
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Humanize strength 0..100 (default 25).
    amount: Option<f64>,
    /// Deterministic seed (default 20260827).
    seed: Option<i64>,
    /// Meter N/D for metric velocity contour (default 4/4).
    meter: Option<String>,
    /// Softer contour pull (follow performance dynamics more).
    follow_lead: Option<bool>,
    /// Deterministic per-lane timing offsets in ms (-200..200), e.g. {"kick": -4, "snare": 10}. Keys are GM drum roles (kick, snare, hihat_closed, hihat_open, low_tom, mid_tom, high_tom, ride, crash, clap) or MIDI pitch numbers as strings. Shifts note start and end together (pocket/layback).
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    lane_offsets_ms: Option<Value>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct RiffInsertParams {
    /// Destination track name or integer index.
    #[schemars(schema_with = "crate::any_json_schema")]
    track: Option<Value>,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: Option<i64>,
    /// Optional global item index of an existing MIDI item to write into.
    item_index: Option<i64>,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    guid: Option<String>,
    /// Instrument part: guitar (default), bass, or keys.
    part: Option<String>,
    /// Built-in riff preset: demo (default) or dropcs.
    riff: Option<String>,
    /// Inline bar-structure/DSL text describing sections/chords (alternative to bars_file).
    bars_text: Option<String>,
    /// Path to a JSON file containing bar structure/DSL (alternative to inline bars_text).
    bars_file: Option<String>,
    /// Chord chart e.g. "Am | F | C G" (required for part=keys, feeds '*' cells and bass roots).
    chords: Option<String>,
    /// Musical key e.g. "E phrygian" or "A minor" (reinterprets melodic intervals as scale degrees).
    key: Option<String>,
    /// Meter N/D (default 4/4).
    meter: Option<String>,
    /// Low string MIDI root pitch (default 28, or key tonic near 28 for guitar).
    low_string: Option<i64>,
    /// Insert position in seconds or position object (default 0.0).
    #[schemars(schema_with = "crate::any_json_schema")]
    position: Option<Value>,
    /// Tempo in beats per minute (BPM) for generated material.
    tempo: Option<f64>,
    /// When true, also set project tempo map to the tool's tempo (default false leaves project tempo untouched).
    set_project_tempo: Option<bool>,
    /// Random seed integer for reproducible humanization/variation/generation (same seed = same output).
    seed: Option<i64>,
    /// When true, replace existing content in the target range/track instead of adding on top.
    replace: Option<bool>,
    /// Keys pattern for part=keys: pad, block, arp, broken, stabs, strings (default pad).
    pattern: Option<String>,
    /// Chord voicing style string (e.g. "close", "open", "drop2", "rootless") controlling chord inversions/spread.
    voicing: Option<String>,
    /// Number of bars (or bar count array) defining pattern length.
    bars: Option<i64>,
    /// Grid subdivisions per bar (e.g. 16 for 16th-note grid in 4/4, integer >= 1).
    steps_per_bar: Option<i64>,
    /// Humanization amount/strength (0..1 or timing/velocity variation per tool description; 0 = exact grid).
    #[schemars(schema_with = "crate::any_json_schema")]
    humanize: Option<Value>,
    /// MIDI channel index 0..15 (0 = MIDI channel 1) unless tool specifies otherwise; check tool description.
    channel: Option<i64>,
    /// Allowed MIDI pitch range [min_pitch, max_pitch] (0..127) constraining generated notes.
    #[schemars(schema_with = "crate::any_json_schema")]
    note_range: Option<Value>,
    /// Optional articulation -> MIDI keyswitch pitch (or {pitch, channel}) map to emit keyswitches on articulation changes.
    #[schemars(schema_with = "crate::any_json_schema")]
    articulation_map: Option<Value>,
    /// MIDI channel 0..15 reserved for keyswitch articulation notes.
    keyswitch_channel: Option<i64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeBandJamParams {
    /// Track name or index for left guitar (default name "guitar-l"; created if missing).
    #[schemars(schema_with = "crate::any_json_schema")]
    guitar_l: Option<Value>,
    /// Right rhythm guitar part/voicing option or boolean enabling right guitar layer.
    #[schemars(schema_with = "crate::any_json_schema")]
    guitar_r: Option<Value>,
    /// Bass voice/instrument config object or boolean enabling bass in the generated arrangement.
    #[schemars(schema_with = "crate::any_json_schema")]
    bass: Option<Value>,
    /// Drums voice/pattern configuration object (or false to omit drums in generated arrangement).
    #[schemars(schema_with = "crate::any_json_schema")]
    drums: Option<Value>,
    /// Riff preset: demo (default) or dropcs.
    riff: Option<String>,
    /// Inline bar-structure/DSL text describing sections/chords (alternative to bars_file).
    bars_text: Option<String>,
    /// Path to a JSON file containing bar structure/DSL (alternative to inline bars_text).
    bars_file: Option<String>,
    /// Optional drum DSL for drums leg (otherwise a groove aligned to riff tempo and bars).
    dsl_text: Option<String>,
    /// Path to a saved arrangement/compose DSL file to load (alternative to inline spec).
    dsl_path: Option<String>,
    /// Seeds array of integers (default [101,202,303]).
    seeds: Option<Vec<i64>>,
    /// Lowest string/note reference (pitch number or note name) limiting arrangement voicings.
    low_string: Option<i64>,
    /// Start position in seconds or position object (default 0).
    #[schemars(schema_with = "crate::any_json_schema")]
    position: Option<Value>,
    /// Tempo in beats per minute (BPM) for generated material.
    tempo: Option<f64>,
    /// When true, also set project tempo map to the tool's tempo (default false leaves project tempo untouched).
    set_project_tempo: Option<bool>,
    /// Replace overlapping items on target tracks (default true).
    replace: Option<bool>,
    /// Mapping name or object specifying note/drum/pitch mapping.
    map: Option<String>,
    /// Drum key/instrument mapping name, preset ID or path used to interpret MIDI pitches as drum pieces.
    drum_map: Option<String>,
    /// Time signature/meter string (e.g. "4/4", "3/4", "6/8") for the generated composition.
    meter: Option<String>,
    /// Chord progression array or string (e.g. ["Am", "F", "C", "G"] or "Am F C G") for generation/arrangement.
    chords: Option<String>,
    /// Musical key string (e.g. "A", "C#", "Bb") for composition, transpose or key detection.
    key: Option<String>,
    /// Optional articulation/sound mapping object or map filename for drum keyswitch articulations.
    #[schemars(schema_with = "crate::any_json_schema")]
    articulation_map: Option<Value>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct ComposeSongPlanParams {
    /// Action: check, show, approve, or draft.
    action: String,
    /// Sheet JSON file path (string) or inline sheet object.
    #[schemars(schema_with = "crate::any_json_schema")]
    sheet: Option<Value>,
    /// Alternative sheet file path argument.
    path: Option<String>,
    /// PRNG seed for draft generation (default 101).
    seed: Option<i64>,
    /// Prefix for drafted track names (useful for isolation).
    track_prefix: Option<String>,
    /// After verifying draft in its new tab, empty that tab's tracks/markers and keep original project active (default false).
    cleanup_tab: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct MixRecipeParams {
    /// Recipe action: capture (exclusive new file), diff (compare with current session), rebuild (into new project tab).
    action: String,
    /// Recipe JSON file path.
    path: String,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct MixEngineParams {
    /// Engine mode: mix (default), master (master chain on master bus), or fix (corrective EQ pass).
    mode: Option<String>,
    /// Catalog style name from the 35 built-in styles (e.g. modern_pop, alt_rock, future_bass, melodic_dubstep).
    style: Option<String>,
    /// Remove previously tagged [MIX] FX before applying (never touches user FX). Default true.
    clean: Option<bool>,
    /// Apply master chain in fix mode (default true).
    include_master: Option<bool>,
    /// Also apply style master chain in mix mode (default false).
    include_master_in_mix: Option<bool>,
    /// Create "MIX: ..." reverb bus tracks and route role sends (default false).
    reverb_buses: Option<bool>,
    /// Apply profile sidechain specs via sidechain.setup (default false).
    apply_sidechains: Option<bool>,
    /// Explicit map of track_index (string key) to role name overriding name matching.
    #[schemars(schema_with = "crate::any_json_schema")]
    role_overrides: Option<Value>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct FxLinkMidiCcParams {
    /// Target track name or index.
    #[schemars(schema_with = "crate::any_json_schema")]
    track: Option<Value>,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: Option<i64>,
    /// FX chain index (exclusive with fx_name_contains).
    fx_index: Option<i64>,
    /// Substring of FX name (must match exactly 1 FX).
    fx_name_contains: Option<String>,
    /// Alias for fx_name_contains.
    fx: Option<String>,
    /// FX parameter index (0..num_params-1).
    param_index: Option<i64>,
    /// Parameter index alias.
    #[schemars(schema_with = "crate::any_json_schema")]
    param: Option<Value>,
    /// MIDI CC number 0..127.
    controller: Option<i64>,
    /// Alias for controller.
    cc: Option<i64>,
    /// MIDI channel 1..16 (default 1).
    channel: Option<i64>,
    /// Link scale -1..1 (default 1).
    scale: Option<f64>,
    /// Link offset -1..1 (default 0).
    offset: Option<f64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    dry_run: Option<bool>,
}

fn check_finite_min(value: Option<f64>, name: &str, minimum: f64) -> Result<(), String> {
    if let Some(v) = value
        && (!v.is_finite() || v < minimum)
    {
        return Err(format!("{name} must be a finite number >= {minimum}"));
    }
    Ok(())
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderProjectParams {
    /// Render in child reaper -renderproject process (live bridge free).
    #[serde(default)]
    render_via_cli: bool,
    /// CLI timeout seconds (default 600, alias timeout_seconds).
    #[serde(default, alias = "timeout_seconds")]
    cli_timeout_seconds: Option<f64>,
    /// Sync CLI failure fallback to bridge (default true).
    #[serde(default)]
    fallback_to_bridge: Option<bool>,
    /// Absolute output file path (its extension selects format unless format is given).
    output_path: String,
    /// Start time in project seconds (>= 0; give together with end_time for exact RENDER_BOUNDSFLAG=0 range).
    #[serde(default)]
    start_time: Option<f64>,
    /// Range end in project seconds (> start_time; give together with start_time).
    #[serde(default)]
    end_time: Option<f64>,
    /// Extra tail seconds after range end to capture reverb/release decay (default 0).
    #[serde(default)]
    tail_seconds: Option<f64>,
    /// Overwrite existing file (default false fails).
    #[serde(default)]
    overwrite: bool,
    /// Skip post-insertion cleanup/processing.
    #[serde(default)]
    skip_postprocessing: bool,
    /// Delay before render (0..300 s, default 0).
    #[serde(default)]
    delay_seconds: Option<f64>,
    /// Format override: wav, mp3, ogg, flac, aiff (default from extension).
    #[serde(default)]
    format: Option<String>,
    /// Silence threshold dB (default -60).
    #[serde(default)]
    sound_threshold_db: Option<f64>,
    /// Isolate tracks via I_SOLO=2 keeping send feeds (#24); restored after.
    #[serde(default)]
    track_indices: Option<Vec<i64>>,
    /// Exclude these tracks from render (not track_indices).
    #[serde(default)]
    exclude_track_indices: Option<Vec<i64>>,
    /// Temporarily solo these tracks for render and restore prior solos after.
    #[serde(default)]
    solo_tracks: Option<Vec<i64>>,
    /// Temporarily mute these tracks on top of other settings and restore after.
    #[serde(default)]
    mute_tracks: Option<Vec<i64>>,
    /// Bounds when start/end omitted: "project" (default) or "time_selection".
    #[serde(default)]
    render_bounds: Option<String>,
    /// Async job: returns job_id, poll track_job_status(wait=true).
    #[serde(default, rename = "async")]
    run_async: bool,
    /// Temporary workrender 0..255 override (in-memory, restored after).
    #[serde(default)]
    workrender: Option<i64>,
    /// WAV sample format: "float32" (32-bit, avoids clipping >0 dBFS peaks), "int16" or "int24" (WAV only, header-verified).
    #[serde(default)]
    sample_format: Option<String>,
    /// WAV bit depth 16, 24 or 32 (32 = float32); verified in result bit_depth/channels.
    #[serde(default)]
    bit_depth: Option<u32>,
    /// Base64 render sink config passthrough overriding default WAV/config (mutually exclusive with sample_format).
    #[serde(default)]
    render_cfg_base64: Option<String>,
    /// Restore clean IsProjectDirty via net-zero undo block (never saves .rpp; see dirty_before/dirty_after).
    #[serde(default)]
    preserve_dirty: Option<bool>,
    /// slow_render ratio threshold (default 3.0; slow when wall > max(20s, audio_s*ratio)).
    #[serde(default)]
    slow_render_ratio: Option<f64>,
    /// Include plan in async start (default false).
    #[serde(default)]
    include_plan: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderStemsParams {
    /// Render stems out-of-process via child `reaper -renderproject` on temp snapshot (through_master=false).
    #[serde(default)]
    render_via_cli: bool,
    /// CLI child render timeout seconds (default 600, alias timeout_seconds).
    #[serde(default, alias = "timeout_seconds")]
    cli_timeout_seconds: Option<f64>,
    /// Sync render_via_cli: fall back to live bridge render if CLI fails (default true; never on cancel).
    #[serde(default)]
    fallback_to_bridge: Option<bool>,
    /// Absolute output folder path (created if needed).
    #[serde(alias = "output_dir")]
    output_folder: String,
    /// Optional array of track indices (default: all tracks with items).
    #[serde(default)]
    track_indices: Option<Vec<i64>>,
    /// When true, render/route through the master FX chain; false bypasses master processing.
    #[serde(default)]
    through_master: bool,
    /// Start time on the project timeline in seconds (>= 0; range must end after start_time).
    #[serde(default)]
    start_time: Option<f64>,
    /// Range end position in project timeline seconds (must be greater than start time).
    #[serde(default)]
    end_time: Option<f64>,
    /// REAPER filename pattern; defaults to $track.
    #[serde(default = "default_stem_pattern")]
    name_pattern: String,
    /// When true, overwrite an existing file at the target path without prompting; false fails if file exists.
    #[serde(default)]
    overwrite: bool,
    /// When true, skip automatic post-insertion cleanup/sorting/extra processing.
    #[serde(default)]
    skip_postprocessing: bool,
    /// Output/render format string or codec token (e.g. "wav", "flac" — check tool schema).
    #[serde(default = "default_wav_format")]
    format: String,
    /// Render bounds mode when start_time/end_time omitted: "project" (default: full project length 0..GetProjectLength, avoiding stale time-selection truncation) or "time_selection" (uses current REAPER time selection).
    #[serde(default)]
    render_bounds: Option<String>,
    /// Queue stem render as an asynchronous background job and return immediately with job_id (job runs on next bridge defer tick and writes jobs/<job_id>.json). Poll track_job_status(job_id) from disk during modal renders or track_job_status(job_id, wait=true, timeout_seconds=...).
    #[serde(default, rename = "async")]
    run_async: bool,
    /// Optional temporary `workrender` render-threading flag override (integer 0..255, default 17; note bit 0 clear 17->16 measured SLOWER on CPU-bound heavy VST chains — benchmark with returned render_speed_ratio). Applied in-memory (persist=0) only for this render and guaranteed restored afterwards. Works for sync and async renders.
    #[serde(default)]
    workrender: Option<i64>,
    /// WAV sample format override: "float32" (32-bit, avoids clipping >0 dBFS peaks on stems), "int16" or "int24" (WAV only, header-verified per stem in format_matches_requested).
    #[serde(default)]
    sample_format: Option<String>,
    /// WAV bit depth override 16, 24 or 32 (32 = float32); mutually exclusive with render_cfg_base64.
    #[serde(default)]
    bit_depth: Option<u32>,
    /// Base64 render sink config passthrough overriding default WAV/config (mutually exclusive with sample_format/bit_depth).
    #[serde(default)]
    render_cfg_base64: Option<String>,
    /// slow_render ratio threshold (default 3.0; slow when wall > max(20s, audio_s*ratio)).
    #[serde(default)]
    slow_render_ratio: Option<f64>,
    /// Include plan in async start (default false).
    #[serde(default)]
    include_plan: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderFxChainToFileParams {
    /// Include full dry_run plan in async job start response (default false omits it).
    #[serde(default)]
    include_plan: Option<bool>,
    /// Input audio file path (e.g. a cached pre-master WAV mix or stem group). Must exist on disk.
    input_path: String,
    /// Absolute output audio file path (extension selects format unless format is given).
    output_path: String,
    /// Source track index (0-based) or -1 (default) for master track FX chain.
    #[serde(default)]
    source_track_index: Option<i64>,
    /// Optional subset of source FX chain indices to copy onto the temporary render track (default: all FX in chain order).
    #[serde(default)]
    fx_indices: Option<Vec<i64>>,
    /// When false (default), master bus FX are temporarily disabled (and their active Bypass envelopes deactivated) during render so a copied master chain is not applied twice; set true to also run remaining master FX.
    #[serde(default)]
    through_master: bool,
    /// Start time on project timeline in seconds (>= 0; default 0). Input file is placed at position 0 on the temp track, so timeline seconds map 1:1 to input file seconds.
    #[serde(default)]
    start_time: Option<f64>,
    /// Range end in project timeline seconds (must be > start_time; default input audio length). Give start_time and end_time together.
    #[serde(default)]
    end_time: Option<f64>,
    /// Extra tail seconds appended to render bounds end for reverb/release decay (default 0).
    #[serde(default)]
    tail_seconds: Option<f64>,
    /// Overwrite an existing output file (default false).
    #[serde(default)]
    overwrite: bool,
    /// Skip project render normalization/limiting post-processing (default false).
    #[serde(default)]
    skip_postprocessing: bool,
    /// Optional format override: wav, mp3, ogg, flac or aiff (default derived from output extension).
    #[serde(default)]
    format: Option<String>,
    /// Sound threshold in dB below which passages are treated as silence (default -60).
    #[serde(default)]
    sound_threshold_db: Option<f64>,
    /// Optional temporary workrender flag override (0..255) restored after render.
    #[serde(default)]
    workrender: Option<i64>,
    /// Queue render as an asynchronous background job via render.job_start and return job_id immediately. Poll track_job_status(job_id, wait=true).
    #[serde(default, rename = "async")]
    run_async: bool,
    /// Preview source chain/FX indices, bounds and cleanup plan without creating a temp track or rendering (also bypasses reaper_tool_call describe guard).
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderRegionParams {
    /// Enumeration index of a region from marker_get_all (is_region=true).
    region_index: i64,
    /// Destination file path for output/rendered file (absolute path preferred).
    output_path: String,
    /// Extra tail length in seconds appended after the render range end to capture reverb/release decay.
    #[serde(default)]
    tail_seconds: Option<f64>,
    /// When true, overwrite an existing file at the target path without prompting; false fails if file exists.
    #[serde(default)]
    overwrite: bool,
    /// When true, skip automatic post-insertion cleanup/sorting/extra processing.
    #[serde(default)]
    skip_postprocessing: bool,
    /// Output/render format string or codec token (e.g. "wav", "flac" — check tool schema).
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderRegionsParams {
    /// Destination folder path for rendered output files (absolute path or relative to project media path per tool).
    output_folder: String,
    /// Optional array of region indices from marker_get_all (default: all regions).
    #[serde(default)]
    region_indices: Option<Vec<i64>>,
    /// Naming pattern string with tokens (e.g. "$track", "$region", "$number") for naming tracks/items/render files.
    #[serde(default)]
    name_pattern: Option<String>,
    /// Extra tail length in seconds appended after the render range end to capture reverb/release decay.
    #[serde(default)]
    tail_seconds: Option<f64>,
    /// When true, overwrite an existing file at the target path without prompting; false fails if file exists.
    #[serde(default)]
    overwrite: bool,
    /// When true, skip automatic post-insertion cleanup/sorting/extra processing.
    #[serde(default)]
    skip_postprocessing: bool,
    /// Output/render format string or codec token (e.g. "wav", "flac" — check tool schema).
    #[serde(default = "default_wav_format")]
    format: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderItemFxParams {
    /// Array of global item indices (as in item_get_all).
    item_indices: Vec<i64>,
    /// When true, include track FX chains in returned track/structure details (default false).
    #[serde(default)]
    include_track_fx: bool,
    /// Preview render without creating takes.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RenderMetadataParams {
    /// Title metadata tag string (song/item/preset title written to metadata).
    #[serde(default)]
    title: Option<String>,
    /// Artist metadata tag string for render/file metadata.
    #[serde(default)]
    artist: Option<String>,
    /// Album tag string written to rendered media metadata.
    #[serde(default)]
    album: Option<String>,
    /// Release/production year string or integer written to media metadata.
    #[serde(default)]
    year: Option<String>,
    /// Musical genre or style name string (e.g. "rock", "electronic") influencing pattern/tempo defaults.
    #[serde(default)]
    genre: Option<String>,
    /// Track number (1-based IP_TRACKNUMBER convention where noted; prefer 0-based track_index in tool APIs).
    #[serde(default)]
    track_number: Option<String>,
    /// ISRC metadata code string (12 characters) for render metadata.
    #[serde(default)]
    isrc: Option<String>,
    /// Optional comment/note string stored in metadata or item/track notes.
    #[serde(default)]
    comment: Option<String>,
    /// Explicitly set embed-metadata option; omitted leaves automatic behavior.
    #[serde(default)]
    embed_metadata: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackDeleteParams {
    /// JSON array of {all:true}, {track_index:N} or {track_indices:[N,...]} entries.
    entries: String,
    /// By default any invalid entry aborts the whole batch before deleting. Pass true to delete valid targets only and return success=true with partial=true and errors.
    #[serde(default)]
    allow_partial: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackTemplateSaveParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackTemplateApplyParams {
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    name: String,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    track_index: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TrackTemplateDeleteParams {
    /// Name string (track/item/marker/preset or property value depending on the tool — see tool description).
    name: String,
}

fn api_catalog_meta() -> &'static std::collections::HashMap<String, (bool, i64, i64)> {
    static CATALOG: std::sync::OnceLock<std::collections::HashMap<String, (bool, i64, i64)>> =
        std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        let rows: Vec<(String, bool, i64, i64)> =
            serde_json::from_str(include_str!("api_catalog_meta.json"))
                .expect("valid embedded API catalog metadata");
        rows.into_iter()
            .map(|(name, m, sp, vp)| (name, (m, sp, vp)))
            .collect()
    })
}

fn reaper_api_call_is_read_only(map: &serde_json::Map<String, Value>) -> bool {
    let Some(method) = map.get("method").and_then(Value::as_str) else {
        return false;
    };
    let Some(&(mutating, set_pos, val_pos)) = api_catalog_meta().get(method) else {
        return false;
    };
    if !mutating {
        return true;
    }
    let arr: Vec<Value> = match map.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.clone(),
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_default(),
        _ => return false,
    };
    let bool_at = |idx: usize| -> Option<bool> {
        arr.get(idx).and_then(|v| {
            v.as_bool().or_else(|| v.as_f64().map(|n| n != 0.0))
        })
    };
    if method == "Track_GetPeakHoldDB" {
        // Signature track, channel, clear: clear at compact position 2 (true only when clear=true).
        return bool_at(2) != Some(true);
    }
    if method == "MIDIEditorFlagsForTrack" {
        return set_pos >= 0 && bool_at(set_pos as usize) == Some(false);
    }
    if !method.starts_with("GetSet") {
        return false;
    }
    if val_pos >= 0 {
        return arr.get(val_pos as usize).and_then(Value::as_f64) == Some(-1.0);
    }
    if set_pos >= 0 {
        return bool_at(set_pos as usize) == Some(false);
    }
    false
}

fn result_schema_for_tool(t: &Tool) -> Value {
    if let Some(os) = &t.output_schema {
        crate::surface::inline_local_schema_refs(&Value::Object(os.as_ref().clone()))
    } else {
        json!({
            "type": "object",
            "properties": {
                "success": {"type": "boolean", "description": "False on failure; error details are in `error`."},
                "data": {"type": "object", "description": "Bridge payload on success for bridge-backed tools (fields documented in tool description). Some tools return their result fields at top level instead."},
                "error": {"type": "object", "description": "Present when success is false: {code, message, retryable, details?}."}
            },
            "additionalProperties": true
        })
    }
}

fn inlined_tool_schema(tool: &Tool) -> Value {
    crate::surface::inline_local_schema_refs(&Value::Object(
        tool.input_schema.as_ref().clone(),
    ))
}

fn json_schema_type_names(ty: Option<&Value>) -> Option<Vec<&str>> {
    match ty {
        Some(Value::String(s)) => Some(vec![s.as_str()]),
        Some(Value::Array(items)) => {
            let names: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            if names.is_empty() { None } else { Some(names) }
        }
        _ => None,
    }
}

fn value_matches_json_type(v: &Value, ty: &str) -> bool {
    match ty {
        "integer" => {
            v.as_i64().is_some()
                || v.as_u64().is_some()
                || v.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        "number" => v.is_number(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        _ => true,
    }
}

fn json_type_label(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_reaper_tool_call_args(
    tool_name: &str,
    map: &serde_json::Map<String, Value>,
    tool: &Tool,
) -> Option<CallToolResponse> {
    let schema: &serde_json::Map<String, Value> = tool.input_schema.as_ref();
    let props = schema.get("properties")?.as_object()?;
    if props.is_empty() {
        return None;
    }
    let additional_ok = matches!(
        schema.get("additionalProperties"),
        Some(Value::Bool(true)) | Some(Value::Object(_))
    ) || schema.get("allOf").is_some();

    let include_schema = map
        .get("include_schema")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut unknown: Vec<String> = Vec::new();
    if !additional_ok {
        for k in map.keys() {
            if k == "include_schema" && map.get("include_schema").and_then(Value::as_bool).is_some() {
                continue;
            }
            if !props.contains_key(k.as_str()) {
                unknown.push(k.clone());
            }
        }
        unknown.sort();
    }
    let mut missing: Vec<String> = Vec::new();
    if let Some(req) = schema.get("required").and_then(Value::as_array) {
        for r in req.iter().filter_map(Value::as_str) {
            if map.get(r).map(|v| v.is_null()).unwrap_or(true) {
                missing.push(r.to_string());
            }
        }
    }
    let mut type_errors: Vec<String> = Vec::new();
    for (k, v) in map.iter() {
        if v.is_null() {
            continue;
        }
        let Some(ps) = props.get(k.as_str()).and_then(Value::as_object) else {
            continue;
        };
        if ps.get("anyOf").is_some() || ps.get("oneOf").is_some() {
            continue;
        }
        let Some(types) = json_schema_type_names(ps.get("type")) else {
            continue;
        };
        if !types.iter().any(|t| value_matches_json_type(v, t)) {
            type_errors.push(format!(
                "field '{k}' expected {}, got {}",
                types.join("/"),
                json_type_label(v)
            ));
        }
    }

    let mut action_hint: Option<String> = None;
    if tool_name == "transport_control"
        && let Some(action) = map.get("action").and_then(Value::as_str)
    {
        let expected_fields: &[&str] = match action {
            "set_position" => &["seconds"],
            "set_bpm" => &["bpm"],
            "set_playrate" => &["rate"],
            "set_time_signature" => &["numerator", "denominator"],
            _ => &[],
        };
        if !expected_fields.is_empty() {
            let absent: Vec<&str> = expected_fields
                .iter()
                .copied()
                .filter(|f| map.get(*f).map(|v| v.is_null()).unwrap_or(true))
                .collect();
            if !absent.is_empty() {
                let quoted: Vec<String> = absent.iter().map(|f| format!("'{f}'")).collect();
                action_hint = Some(format!(
                    "action '{action}' requires field(s) {} (number)",
                    quoted.join(", ")
                ));
            }
        }
        if action == "set_position" && map.get("position").is_some() {
            action_hint = Some(match action_hint {
                Some(h) => format!("{h}; 'position' is not used — pass 'seconds' (number)"),
                None => "action 'set_position' uses 'seconds' (number), not 'position'".into(),
            });
        }
    }

    if unknown.is_empty()
        && missing.is_empty()
        && type_errors.is_empty()
        && action_hint.is_none()
    {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    if !unknown.is_empty() {
        let quoted: Vec<String> = unknown.iter().map(|u| format!("'{u}'")).collect();
        let mut u = format!("unknown field(s) {}", quoted.join(", "));
        if unknown.len() <= 3 {
            let names: Vec<&str> = props.keys().map(String::as_str).collect();
            let mut hints: Vec<String> = Vec::new();
            for u0 in &unknown {
                for h in crate::surface::did_you_mean(u0, &names, 2) {
                    if !hints.contains(&h) {
                        hints.push(h);
                    }
                }
            }
            if !hints.is_empty() {
                u.push_str(&format!(
                    " (closest fields by name similarity: {}; check input_schema)",
                    hints.join(", ")
                ));
            }
        }
        parts.push(u);
    }
    if !missing.is_empty() {
        parts.push(format!("missing required field(s): {}", missing.join(", ")));
    }
    if !type_errors.is_empty() {
        parts.push(type_errors.join("; "));
    }
    if let Some(h) = action_hint {
        parts.push(h);
    }
    let msg = format!("Tool '{tool_name}' invalid arguments — {}", parts.join("; "));
    let mut extra = json!({
        "unknown_fields": unknown,
        "missing_required": missing,
        "type_errors": type_errors,
        "valid_properties": props.keys().cloned().collect::<Vec<_>>(),
        "hint": "Pass include_schema: true to also receive full input_schema on this error; run reaper_tool_describe to review schema.",
    });
    if include_schema && let Some(obj) = extra.as_object_mut() {
        obj.insert("input_schema".into(), inlined_tool_schema(tool));
    }
    Some(tool_error_json("INVALID_PARAMETER", &msg, Some(extra)))
}

fn bridge_request_timeout(command: &str, timeout: Option<Duration>) -> Option<Duration> {
    match timeout {
        Some(t) => Some(t),
        None
            if matches!(
                command,
                "fx.add" | "fx.copy_to_track" | "fx.load_chain" | "fx.batch_add"
            ) =>
        {
            Some(Duration::from_secs(45))
        }
        None => None,
    }
}

fn strip_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let filtered = map
                .into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, strip_nulls(v)))
                .collect();
            Value::Object(filtered)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(strip_nulls).collect()),
        other => other,
    }
}

fn tool_error_json(code: &str, message: &str, extra: Option<Value>) -> CallToolResponse {
    let mut err = json!({"code": code, "message": message, "retryable": false});
    if let (Some(obj), Some(Value::Object(extra_obj))) = (err.as_object_mut(), extra) {
        for (k, v) in extra_obj {
            obj.insert(k, v);
        }
    }
    let text = serde_json::to_string_pretty(&json!({"success": false, "error": err}))
        .unwrap_or_else(|e| format!(r#"{{"success":false,"error":"{e}"}}"#));
    CallToolResult::error(vec![ContentBlock::text(text)]).into()
}

fn round3_timeout_wait(timeout_s: f64, deadline: std::time::Instant) -> f64 {
    let remaining = deadline.saturating_duration_since(std::time::Instant::now()).as_secs_f64();
    ((timeout_s - remaining).max(0.0) * 100.0).round() / 100.0
}

fn normalize_fx_set_param_response(raw: String) -> String {
    if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
        && payload.get("success").and_then(Value::as_bool) == Some(true)
    {
        let mut fixed_readback_flag = false;
        if let Some(d) = payload.get_mut("data").and_then(Value::as_object_mut)
            && d.get("verified").and_then(Value::as_bool) == Some(true)
            && d.get("readback_skipped").and_then(Value::as_bool) != Some(true)
            && d.get("readback_verified").and_then(Value::as_bool) == Some(false)
        {
            d.insert("readback_verified".into(), json!(true));
            fixed_readback_flag = true;
        }
        let mismatch = payload
            .get("data")
            .and_then(|d| d.get("verified"))
            .and_then(Value::as_bool)
            == Some(false)
            && payload
                .get("data")
                .and_then(|d| d.get("readback_skipped"))
                .and_then(Value::as_bool)
                != Some(true);
        if fixed_readback_flag && !mismatch {
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }
        if mismatch {
            let data = payload.get("data").cloned().unwrap_or(json!({}));
            let pending_settle = data.get("pending_settle").and_then(Value::as_bool) == Some(true);
            let code = if pending_settle {
                "ASYNC_SETTLE_TIMEOUT".to_string()
            } else {
                data.get("error_code")
                    .and_then(Value::as_str)
                    .unwrap_or("PARAM_READBACK_MISMATCH")
                    .to_string()
            };
            let msg = data
                .get("warning")
                .and_then(Value::as_str)
                .unwrap_or("Parameter value changed but readback did not match target")
                .to_string();
            payload["success"] = json!(false);
            let mut err = json!({
                "code": code, "message": msg, "retryable": pending_settle,
                "verification_scope": "host_parameter_readback",
            });
            if pending_settle {
                err["pending_settle"] = json!(true);
                if let Some(tn) = data.get("target_norm_value").or_else(|| data.get("target_normalized")) {
                    err["target_norm"] = tn.clone();
                }
                if let Some(ln) = data.get("last_landed_norm_unrounded").or_else(|| data.get("normalized_after")) {
                    err["last_landed_norm"] = ln.clone();
                }
            }
            payload["error"] = err;
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }
    }
    raw
}

fn normalize_verified_false_outer_success(raw: String, code: &str) -> String {
    if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
        && payload.get("success").and_then(Value::as_bool) == Some(true)
        && payload
            .get("data")
            .and_then(|d| d.get("verified"))
            .and_then(Value::as_bool)
            == Some(false)
        && payload
            .get("data")
            .and_then(|d| d.get("dry_run"))
            .and_then(Value::as_bool)
            != Some(true)
    {
        let data = payload.get("data").cloned().unwrap_or(json!({}));
        let msg = data
            .get("warning")
            .and_then(Value::as_str)
            .unwrap_or("Operation reported verified=false — parameter/field readback did not match target")
            .to_string();
        payload["success"] = json!(false);
        if let Some(d) = payload.get_mut("data").and_then(Value::as_object_mut) {
            d.insert("success".into(), json!(false));
        }
        payload["error"] = json!({
            "code": code, "message": msg, "retryable": false,
            "verification_scope": "host_parameter_readback",
        });
        return serde_json::to_string_pretty(&payload).unwrap_or(raw);
    }
    raw
}

fn normalize_fx_batch_outer_success(raw: String) -> String {
    if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
        && payload.get("success").and_then(Value::as_bool) == Some(true)
        && payload
            .get("data")
            .and_then(|d| d.get("success"))
            .and_then(Value::as_bool)
            == Some(false)
    {
        let data = payload.get("data").cloned().unwrap_or(json!({}));
        let failed = data.get("failed").and_then(Value::as_u64).unwrap_or(0);
        let total = data.get("total").and_then(Value::as_u64).unwrap_or(0);
        let applied = data.get("applied").and_then(Value::as_u64).unwrap_or(0);
        let first_msg = data
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errs| errs.first())
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("One or more FX parameter entries failed verification");
        payload["success"] = json!(false);
        payload["error"] = json!({
            "code": "BATCH_SET_PARAMS_PARTIAL_FAILURE",
            "message": format!("{failed}/{total} FX parameter writes failed (applied={applied}): {first_msg}"),
            "partial": data.get("partial").and_then(Value::as_bool).unwrap_or(false),
            "retryable": false,
            "verification_scope": "host_parameter_readback",
        });
        return serde_json::to_string_pretty(&payload).unwrap_or(raw);
    }
    raw
}

fn wav_sample_peak_db(wav: &crate::audio_dsp::WavData) -> Option<f64> {
    let mut peak = 0.0_f32;
    for ch in &wav.channels {
        for &x in ch {
            let a = x.abs();
            if a > peak {
                peak = a;
            }
        }
    }
    if peak > 0.0 {
        Some(20.0 * (peak as f64).log10())
    } else {
        None
    }
}

fn wav_rms_db(wav: &crate::audio_dsp::WavData) -> f64 {
    let mut sum = 0.0_f64;
    let mut n = 0usize;
    for ch in &wav.channels {
        for &x in ch {
            sum += (x as f64) * (x as f64);
            n += 1;
        }
    }
    if n == 0 || sum <= 1e-20 {
        -120.0
    } else {
        10.0 * (sum / n as f64).log10()
    }
}

/// Cross-checks bridge-rendered file peaks with an exact Rust PCM sample-peak scan so
/// loud files peaking near 0 dBFS are never reported as silent:true.
fn hoist_error_details(v: &mut Value) {
    let details_hoist: Vec<(String, Value)> = v
        .get("details")
        .and_then(Value::as_object)
        .map(|d| {
            [
                "partial_effects",
                "pre_execution",
                "warnings",
                "blocked_actions",
                "output_tail",
                "undo_label",
                "rolled_back",
                "rollback_warning",
                "hint",
                "did_you_mean",
                "project_change_count_before",
                "project_change_count_after",
                "tool",
                "command_id",
                "reascript_signature",
                "argument_hint",
            ]
            .iter()
            .filter_map(|k| d.get(*k).map(|val| ((*k).to_string(), val.clone())))
            .collect()
        })
        .unwrap_or_default();
    if let Some(obj) = v.as_object_mut() {
        for (k, val) in details_hoist {
            if !obj.contains_key(&k) {
                obj.insert(k, val);
            }
        }
    }
}

fn normalize_decimal_token_rust(tok: &str) -> Option<f64> {
    let mut s = tok.replace(['\u{2212}', '\u{2013}'], "-");
    let has_comma = s.contains(',');
    let has_dot = s.contains('.');
    if has_comma && has_dot {
        let lc = s.rfind(',').unwrap_or(0);
        let ld = s.rfind('.').unwrap_or(0);
        if lc > ld {
            s = s.replace('.', "").replace(',', ".");
        } else {
            s = s.replace(',', "");
        }
    } else if has_comma {
        s = s.replace(',', ".");
    }
    let trimmed = s.trim_end_matches(['.', ',']);
    let n: f64 = trimmed.parse().ok()?;
    n.is_finite().then_some(n)
}

fn parse_locale_number_rust(lower: &str) -> Option<f64> {
    let b = lower.as_bytes();
    let n = b.len();
    for i in 0..n {
        let c = b[i];
        let is_digit = c.is_ascii_digit();
        let is_sign_num = (c == b'-' || c == b'+')
            && i + 1 < n
            && b[i + 1].is_ascii_digit();
        if is_digit || is_sign_num {
            let tok_s = i;
            let mut e = if c == b'-' || c == b'+' { i + 1 } else { i };
            while e < n && (b[e].is_ascii_digit() || b[e] == b'.' || b[e] == b',') {
                e += 1;
            }
            return normalize_decimal_token_rust(&lower[tok_s..e]);
        }
    }
    for i in 0..n {
        let c = b[i];
        let plain_sep = (c == b'.' || c == b',')
            && i + 1 < n
            && b[i + 1].is_ascii_digit();
        let sign_sep = (c == b'-' || c == b'+')
            && i + 2 < n
            && (b[i + 1] == b'.' || b[i + 1] == b',')
            && b[i + 2].is_ascii_digit();
        if plain_sep || sign_sep {
            let tok_s = i;
            let mut e = if c == b'-' || c == b'+' { i + 2 } else { i + 1 };
            while e < n && b[e].is_ascii_digit() {
                e += 1;
            }
            return normalize_decimal_token_rust(&lower[tok_s..e]);
        }
    }
    None
}

fn display_roundtrip_value_rust(display: &str, raw_fallback: &Value) -> Value {
    let lower = display
        .replace(['\u{2212}', '\u{2013}'], "-")
        .to_lowercase();
    if lower.contains("inf") {
        return Value::String(display.to_owned());
    }
    if let Some(n) = parse_locale_number_rust(&lower) {
        return json!(n);
    }
    if !display.is_empty() {
        Value::String(display.to_owned())
    } else {
        raw_fallback.clone()
    }
}

/// Ensure `value` in fx.get_params / fx.get_instrument matches display units on both adapters,
/// even when an older running EEL2 bridge parsed locale comma displays incorrectly (#39).
fn normalize_fx_display_values(command: &str, payload: &mut Value) {
    if command != "fx.get_params" && command != "fx.get_instrument" {
        return;
    }
    if payload.get("success").and_then(Value::as_bool) != Some(true) {
        return;
    }
    let Some(params) = payload
        .get_mut("data")
        .and_then(|d| d.get_mut("params"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for item in params.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let Some(display) = obj.get("display").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        if !obj.contains_key("value") {
            continue;
        }
        let fallback = obj.get("value").cloned().unwrap_or(Value::Null);
        obj.insert("value".into(), display_roundtrip_value_rust(&display, &fallback));
    }
}

fn encode_base64_std(bytes: &[u8]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] as u32 } else { 0 };
        let v = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHA[((v >> 18) & 0x3F) as usize] as char);
        out.push(ALPHA[((v >> 12) & 0x3F) as usize] as char);
        if i + 1 < bytes.len() { out.push(ALPHA[((v >> 6) & 0x3F) as usize] as char); } else { out.push('='); }
        if i + 2 < bytes.len() { out.push(ALPHA[(v & 0x3F) as usize] as char); } else { out.push('='); }
        i += 3;
    }
    out
}

fn wav_header_sample_info(path: &str) -> Option<(u32, u16, String)> {
    use std::io::Read as _;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(65_536).read_to_end(&mut buf).ok()?;
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    while pos + 8 <= buf.len() {
        let cid = &buf[pos..pos + 4];
        let sz = u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
        let b0 = pos + 8;
        if cid == b"fmt " && sz >= 16 && b0 + 16 <= buf.len() {
            let tag0 = u16::from_le_bytes([buf[b0], buf[b0 + 1]]);
            let channels = u16::from_le_bytes([buf[b0 + 2], buf[b0 + 3]]) as u32;
            let bits = u16::from_le_bytes([buf[b0 + 14], buf[b0 + 15]]);
            let tag = if tag0 == 0xFFFE && sz >= 40 && b0 + 26 <= buf.len() {
                u16::from_le_bytes([buf[b0 + 24], buf[b0 + 25]])
            } else {
                tag0
            };
            let sf = match tag {
                3 if bits == 32 => "float32".to_string(),
                3 if bits == 64 => "float64".to_string(),
                1 => format!("int{bits}"),
                6 => "alaw".to_string(),
                7 => "mulaw".to_string(),
                _ => format!("format_{tag}"),
            };
            return Some((channels, bits, sf));
        }
        pos = b0.saturating_add(sz + (sz & 1));
    }
    None
}

fn resolve_wav_sample_format(
    sample_format: Option<&str>,
    bit_depth: Option<u32>,
) -> Result<Option<(String, [u8; 3], u32)>, String> {
    let mut out: Option<(String, [u8; 3], u32)> = None;
    if let Some(sf_raw) = sample_format {
        let sf = sf_raw.trim().to_lowercase();
        let parsed = match sf.as_str() {
            "float32" | "f32" | "32f" | "float" => ("float32".to_string(), [32u8, 0, 1], 32u32),
            "int16" | "pcm16" | "s16" | "16" => ("int16".to_string(), [16u8, 0, 1], 16u32),
            "int24" | "pcm24" | "s24" | "24" => ("int24".to_string(), [24u8, 0, 1], 24u32),
            _ => {
                return Err(format!(
                    "sample_format must be float32, int16 or int24, got '{sf_raw}' (32-bit is float32; for 32-bit integer PCM pass calibrated render_cfg_base64)"
                ));
            }
        };
        out = Some(parsed);
    }
    if let Some(bd) = bit_depth {
        let parsed = match bd {
            16 => ("int16".to_string(), [16u8, 0, 1], 16u32),
            24 => ("int24".to_string(), [24u8, 0, 1], 24u32),
            32 => match sample_format.map(str::trim).map(str::to_lowercase).as_deref() {
                Some("int16") | Some("int24") => {
                    return Err(format!(
                        "sample_format ({}) conflicts with bit_depth (32)",
                        sample_format.unwrap_or("")
                    ));
                }
                _ => ("float32".to_string(), [32u8, 0, 1], 32u32),
            },
            _ => return Err(format!("bit_depth must be 16, 24 or 32 (32 = float32), got {bd}")),
        };
        if let Some(ref prev) = out
            && prev.1 != parsed.1
        {
            return Err(format!("sample_format ({}) conflicts with bit_depth ({bd})", prev.0));
        }
        out = Some(parsed);
    }
    Ok(out)
}

fn apply_format_match_check(
    data: &mut serde_json::Map<String, Value>,
    exp_sf: &str,
    exp_bits: u32,
) {
    let mut targets: Vec<(String, String, u64)> = Vec::new();
    if let Some(arr) = data.get("files").and_then(Value::as_array)
        && !arr.is_empty()
    {
        for entry in arr {
            if entry.get("missing").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let f = entry.get("file").and_then(Value::as_str).unwrap_or("").to_string();
            let sf = entry.get("sample_format").and_then(Value::as_str).unwrap_or("").to_string();
            let bits = entry.get("bit_depth").and_then(Value::as_u64).unwrap_or(0);
            targets.push((f, sf, bits));
        }
    }
    if targets.is_empty() {
        let got_sf = data.get("sample_format").and_then(Value::as_str).unwrap_or("").to_string();
        let got_bits = data.get("bit_depth").and_then(Value::as_u64).unwrap_or(0);
        targets.push((String::new(), got_sf, got_bits));
    }
    let failed: Vec<&(String, String, u64)> = targets
        .iter()
        .filter(|(_, sf, bits)| !(sf == exp_sf && (exp_bits == 0 || *bits == u64::from(exp_bits))))
        .collect();
    let ok_match = failed.is_empty();
    data.insert("format_matches_requested".into(), json!(ok_match));
    if !ok_match {
        let (f, got_sf, got_bits) = failed[0];
        let prefix = if f.is_empty() { String::new() } else { format!("file {f}: ") };
        data.insert("format_mismatch_warning".into(), json!(format!(
            "{prefix}requested WAV sample_format='{exp_sf}' ({exp_bits} bit) but rendered file header reports sample_format='{got_sf}', bit_depth={got_bits} — inspect actual header before comparing levels."
        )));
    }
}

fn enhance_render_result_json(raw: String) -> String {
    enhance_render_result_json_with(raw, None)
}

fn copy_render_summary_fields(res_v: &Value, target: &mut serde_json::Map<String, Value>) {
    for k in [
        "silent",
        "peak_dbfs",
        "render_wall_seconds",
        "render_speed_ratio",
        "audio_seconds",
        "slow_render",
        "slow_render_warning",
        "retry_advice",
    ] {
        if let Some(v) = res_v.get(k) {
            target.insert(k.to_string(), v.clone());
        } else if matches!(k, "slow_render_warning" | "retry_advice") {
            target.remove(k);
        }
    }
}

fn enhance_render_result_json_with(raw: String, slow_render_ratio: Option<f64>) -> String {
    let Ok(mut payload) = serde_json::from_str::<Value>(&raw) else {
        return raw;
    };
    if payload.get("success").and_then(Value::as_bool) != Some(true) {
        return raw;
    }
    let mut paths: Vec<String> = Vec::new();
    if let Some(data) = payload.get("data").and_then(Value::as_object) {
        for key in ["files", "stems"] {
            if let Some(arr) = data.get(key).and_then(Value::as_array) {
                for entry in arr {
                    if entry.get("missing").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(f) = entry.get("file").and_then(Value::as_str)
                        && !paths.iter().any(|p| p == f)
                    {
                        paths.push(f.to_string());
                    }
                }
            }
        }
    }
    let mut peaks: std::collections::HashMap<String, (Option<f64>, bool)> = std::collections::HashMap::new();
    let mut hdrs: std::collections::HashMap<String, (u32, u16, String)> = std::collections::HashMap::new();
    for path in paths {
        if let Some(h) = wav_header_sample_info(&path) {
            hdrs.insert(path.clone(), h);
        }
        if let Ok(wav) = crate::audio_dsp::read_audio_file(&path) {
            let pk = wav_sample_peak_db(&wav);
            let silent = pk.is_none_or(|db| db < -80.0);
            peaks.insert(path, (pk, silent));
        }
    }
    if let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut) {
        for key in ["files", "stems"] {
            if let Some(arr) = data.get_mut(key).and_then(Value::as_array_mut) {
                for entry in arr.iter_mut() {
                    let Some(f) = entry.get("file").and_then(Value::as_str).map(str::to_string) else { continue };
                    if let Some((ch, bits, sf)) = hdrs.get(&f)
                        && let Some(obj) = entry.as_object_mut()
                    {
                        obj.insert("channels".into(), json!(ch));
                        obj.insert("bit_depth".into(), json!(bits));
                        obj.insert("sample_format".into(), json!(sf));
                    }
                    let Some((pk, silent)) = peaks.get(&f) else { continue };
                    entry["silent"] = json!(silent);
                    match pk {
                        Some(db) => entry["peak_dbfs"] = json!((db * 100.0).round() / 100.0),
                        None => {
                            if let Some(obj) = entry.as_object_mut() {
                                obj.remove("peak_dbfs");
                            }
                        }
                    }
                    if let Some(obj) = entry.as_object_mut() {
                        obj.remove("peak_unknown");
                    }
                }
            }
        }
        let first_file = data
            .get("files")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned();
        if let Some(first) = first_file {
            for hk in ["channels", "bit_depth", "sample_format"] {
                if let Some(hv) = first.get(hk).cloned() {
                    data.insert(hk.into(), hv);
                }
            }
            if let Some(s) = first.get("silent").cloned() {
                data.insert("silent".into(), s);
            }
            if let Some(pk) = first.get("peak_dbfs").cloned() {
                data.insert("peak_dbfs".into(), pk);
            }
        }
        let req_sf = data
            .get("requested_sample_format")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(req_sf) = req_sf {
            let exp_bits = match req_sf.as_str() {
                "float32" => 32,
                "int24" => 24,
                "int16" => 16,
                _ => 0,
            };
            apply_format_match_check(data, &req_sf, exp_bits);
        }
        for tk in ["render_wall_seconds", "render_speed_ratio", "audio_seconds"] {
            if data.get(tk).is_none()
                && let Some(v) = data.get("result").and_then(|r| r.get(tk)).cloned()
            {
                data.insert(tk.to_string(), v);
            }
        }
        let wall = data
            .get("render_wall_seconds")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());
        if let Some(w) = wall {
            let audio = data
                .get("audio_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let mult = slow_render_ratio
                .filter(|r| r.is_finite() && *r > 0.0)
                .unwrap_or(3.0);
            let threshold = 20.0_f64.max(audio * mult);
            let is_slow = w > threshold;
            data.insert("slow_render".into(), json!(is_slow));
            if is_slow {
                let ratio = data
                    .get("render_speed_ratio")
                    .and_then(Value::as_f64)
                    .unwrap_or_else(|| if w > 0.0 { audio / w } else { 0.0 });
                data.insert(
                    "slow_render_warning".into(),
                    json!(format!("Rendered {audio:.2}s of audio in {w:.2}s wall time ({ratio:.2}x realtime) — abnormally slow render pass (threshold {threshold:.2}s).")),
                );
                data.insert(
                    "retry_advice".into(),
                    json!("Do NOT blind-retry with identical settings. Check for extra running reaper.exe/reaper processes (multi-server auto-setup interference, see #41), modal dialogs, ASIO device contention or heavy FX offline re-init. Render results on disk may already be valid (peak_dbfs/silent fields checked)."),
                );
            } else {
                data.remove("slow_render_warning");
                data.remove("retry_advice");
            }
        }
    }
    serde_json::to_string_pretty(&payload).unwrap_or(raw)
}

fn enhance_fx_chain_result_json(raw: String) -> String {
    let enriched = enhance_render_result_json(raw);
    let Ok(mut payload) = serde_json::from_str::<Value>(&enriched) else {
        return enriched;
    };
    if payload.get("success").and_then(Value::as_bool) != Some(true) {
        return enriched;
    }
    let out_path = payload
        .get("data")
        .and_then(|d| d.get("output").or_else(|| d.get("files").and_then(Value::as_array).and_then(|a| a.first())).and_then(|x| x.get("file").or(Some(x))))
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(path) = out_path
        && let Ok(wav) = crate::audio_dsp::read_audio_file(&path)
    {
        let l = crate::audio_dsp::loudness(&wav.channels, wav.sample_rate);
        if let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut) {
            data.insert("measurements".into(), l.clone());
            data.insert("lufs_i".into(), l.get("integrated_lufs").cloned().unwrap_or(Value::Null));
            data.insert("true_peak_dbtp".into(), l.get("true_peak_dbtp").cloned().unwrap_or(Value::Null));
            data.insert("flat_top_ratio".into(), l.get("flat_top_ratio").cloned().unwrap_or(Value::Null));
        }
    }
    serde_json::to_string_pretty(&payload).unwrap_or(enriched)
}

fn parse_string_list_value(v: &Value) -> Option<Vec<String>> {
    if let Some(arr) = v.as_array() {
        let out: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        if out.len() == arr.len() {
            return Some(out);
        }
        return None;
    }
    if let Some(s) = v.as_str() {
        let dec: Value = serde_json::from_str(s).ok()?;
        return parse_string_list_value(&dec);
    }
    None
}

fn parse_entries_value(v: &Value) -> Option<Vec<Value>> {
    if let Some(arr) = v.as_array() {
        return Some(arr.clone());
    }
    if let Some(s) = v.as_str() {
        let dec: Value = serde_json::from_str(s).ok()?;
        return parse_entries_value(&dec);
    }
    None
}

fn decode_base64_std(input: &str) -> Result<Vec<u8>, String> {
    fn val(b: u8) -> Result<u32, String> {
        match b {
            b'A'..=b'Z' => Ok((b - b'A') as u32),
            b'a'..=b'z' => Ok((b - b'a') as u32 + 26),
            b'0'..=b'9' => Ok((b - b'0') as u32 + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte {b:#x}")),
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let first_eq = bytes.iter().position(|&b| b == b'=').unwrap_or(bytes.len());
    if bytes[first_eq..].iter().any(|&b| b != b'=') || bytes.len() - first_eq > 2 {
        return Err("invalid base64 padding".into());
    }
    let body = &bytes[..first_eq];
    if body.len() % 4 == 1 {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    for chunk in body.chunks(4) {
        let b0 = val(chunk[0])?;
        let b1 = val(*chunk.get(1).ok_or("truncated base64 group")?)?;
        let n = (b0 << 18)
            | (b1 << 12)
            | (chunk.get(2).map(|&c| val(c)).transpose()?.unwrap_or(0) << 6)
            | (chunk.get(3).map(|&c| val(c)).transpose()?.unwrap_or(0));
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn parse_field_list_value(v: &Value) -> Option<Vec<String>> {
    if let Some(arr) = v.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for x in arr {
            out.push(x.as_str()?.to_string());
        }
        return Some(out);
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.starts_with('[')
            && let Ok(dec) = serde_json::from_str::<Value>(trimmed)
        {
            return parse_field_list_value(&dec);
        }
        if trimmed.contains(',') {
            return Some(
                trimmed
                    .split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect(),
            );
        }
        if !trimmed.is_empty() {
            return Some(vec![trimmed.to_string()]);
        }
    }
    None
}

#[derive(Debug, Clone, Default)]
struct FieldProjection {
    include: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

fn schema_has_prop(tool: &Tool, key: &str) -> bool {
    tool.input_schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(key))
}

fn extract_projection_from_map_flags(
    map: &mut serde_json::Map<String, Value>,
    allow_fields: bool,
    allow_excl: bool,
) -> FieldProjection {
    let mut out = FieldProjection::default();
    if allow_fields
        && let Some(v) = map.get("fields")
        && !v.is_null()
        && let Some(list) = parse_field_list_value(v)
        && !list.is_empty()
    {
        out.include = Some(list);
        map.remove("fields");
    }
    if allow_excl
        && let Some(v) = map.get("exclude_fields")
        && !v.is_null()
        && let Some(list) = parse_field_list_value(v)
        && !list.is_empty()
    {
        out.exclude = Some(list);
        map.remove("exclude_fields");
    }
    out
}

fn extract_projection_for_tool(
    map: &mut serde_json::Map<String, Value>,
    tool: &Tool,
) -> Option<FieldProjection> {
    let p = extract_projection_from_map_flags(
        map,
        !schema_has_prop(tool, "fields"),
        !schema_has_prop(tool, "exclude_fields"),
    );
    if p.is_empty() { None } else { Some(p) }
}

fn project_allow_value(val: &Value, parts: &[&str]) -> Option<Value> {
    if parts.is_empty() {
        return Some(val.clone());
    }
    if let Value::Array(arr) = val {
        let rows: Vec<Value> = arr
            .iter()
            .filter_map(|el| project_allow_value(el, parts))
            .collect();
        return Some(Value::Array(rows));
    }
    if let Value::Object(map) = val {
        let child = map.get(parts[0])?;
        let projected = project_allow_value(child, &parts[1..])?;
        let mut m = serde_json::Map::new();
        m.insert(parts[0].to_string(), projected);
        return Some(Value::Object(m));
    }
    None
}

fn merge_projected(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(dm), Value::Object(sm)) => {
            for (k, v) in sm {
                if let Some(existing) = dm.get_mut(&k) {
                    merge_projected(existing, v);
                } else {
                    dm.insert(k, v);
                }
            }
        }
        (Value::Array(da), Value::Array(sa)) => {
            for (i, v) in sa.into_iter().enumerate() {
                if i < da.len() {
                    merge_projected(&mut da[i], v);
                } else {
                    da.push(v);
                }
            }
        }
        (slot, s) => *slot = s,
    }
}

fn project_allowlist(target: &Value, paths: &[String]) -> Value {
    if let Value::Array(arr) = target {
        return Value::Array(arr.iter().map(|el| project_allowlist(el, paths)).collect());
    }
    let mut out = Value::Object(serde_json::Map::new());
    for p in paths {
        let clean = p.strip_prefix("data.").unwrap_or(p.as_str());
        let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        if let Some(piece) = project_allow_value(target, &parts) {
            merge_projected(&mut out, piece);
        }
    }
    out
}

fn remove_key_recursive(val: &mut Value, key: &str) {
    match val {
        Value::Object(map) => {
            map.remove(key);
            for v in map.values_mut() {
                remove_key_recursive(v, key);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                remove_key_recursive(v, key);
            }
        }
        _ => {}
    }
}

fn remove_dotted_path(val: &mut Value, parts: &[&str]) {
    if parts.is_empty() {
        return;
    }
    match val {
        Value::Object(map) => {
            if parts.len() == 1 {
                map.remove(parts[0]);
            } else if let Some(child) = map.get_mut(parts[0]) {
                remove_dotted_path(child, &parts[1..]);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                remove_dotted_path(v, parts);
            }
        }
        _ => {}
    }
}

impl FieldProjection {
    fn is_empty(&self) -> bool {
        self.include.is_none() && self.exclude.is_none()
    }

    fn apply(&self, body: &mut Value) {
        let has_data = body
            .get("data")
            .is_some_and(|d| d.is_object() || d.is_array());
        let target = if has_data {
            body.get_mut("data").expect("data checked above")
        } else {
            body
        };
        if let Some(inc) = &self.include
            && !inc.is_empty()
        {
            let projected = project_allowlist(target, inc);
            *target = projected;
        }
        if let Some(excl) = &self.exclude {
            for pat in excl {
                if pat.contains('.') {
                    let clean = pat.strip_prefix("data.").unwrap_or(pat.as_str());
                    let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
                    if !parts.is_empty() {
                        remove_dotted_path(target, &parts);
                    }
                } else {
                    remove_key_recursive(target, pat);
                }
            }
        }
    }
}

fn postprocess_fx_chunk_disk_result(
    raw: String,
    output_path: Option<&str>,
    summary_only: bool,
    is_export: bool,
) -> String {
    if output_path.is_none() && !summary_only {
        return raw;
    }
    let Ok(mut payload) = serde_json::from_str::<Value>(&raw) else {
        return raw;
    };
    if payload.get("success").and_then(Value::as_bool) != Some(true) {
        return raw;
    }
    let Some(d) = payload.get("data").and_then(Value::as_object).cloned() else {
        return raw;
    };
    let chunk_str = d.get("chunk").and_then(Value::as_str);
    let b64_str = d.get("chunk_base64").and_then(Value::as_str);
    let non_utf8 = d
        .get("chunk_non_utf8")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let raw_bytes = if non_utf8 {
        match b64_str.map(decode_base64_std).transpose() {
            Ok(Some(b)) => b,
            Ok(None) => chunk_str.map(|s| s.as_bytes().to_vec()).unwrap_or_default(),
            Err(e) => {
                return command_error(
                    "CHUNK_DECODE_ERROR",
                    format!("Failed to decode bridge chunk_base64: {e}"),
                );
            }
        }
    } else if let Some(cs) = chunk_str {
        cs.as_bytes().to_vec()
    } else if let Some(b64) = b64_str {
        match decode_base64_std(b64) {
            Ok(b) => b,
            Err(e) => {
                return command_error(
                    "CHUNK_DECODE_ERROR",
                    format!("Invalid chunk_base64 from bridge: {e}"),
                );
            }
        }
    } else {
        return command_error(
            "FX_CHUNK_EMPTY",
            "Bridge fx.get_chunk returned no chunk or chunk_base64 bytes",
        );
    };

    let sha = sha256_hex_bytes(&raw_bytes);
    let mut new_data = serde_json::Map::new();
    new_data.insert("bytes".into(), json!(raw_bytes.len()));
    new_data.insert("sha256".into(), json!(sha));
    new_data.insert(
        "fx_name".into(),
        d.get("fx_name")
            .or_else(|| d.get("name"))
            .cloned()
            .unwrap_or(Value::Null),
    );
    new_data.insert(
        "fx_index".into(),
        d.get("fx_index").cloned().unwrap_or(Value::Null),
    );
    if let Some(pc) = d.get("param_count").cloned() {
        new_data.insert("param_count".into(), pc);
    }
    if non_utf8 {
        new_data.insert("chunk_non_utf8".into(), json!(true));
    }

    if let Some(out_p) = output_path {
        let path = match host::safe_path(out_p) {
            Ok(p) => p,
            Err(e) => return command_error("INVALID_PARAMETER", format!("output_path: {e}")),
        };
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return command_error(
                "FILE_WRITE_ERROR",
                format!("Cannot create parent directory for {}: {e}", path.display()),
            );
        }
        if let Err(e) = std::fs::write(&path, &raw_bytes) {
            return command_error(
                "FILE_WRITE_ERROR",
                format!("Cannot write FX chunk to {}: {e}", path.display()),
            );
        }
        new_data.insert("path".into(), json!(path.to_string_lossy()));
        if is_export {
            let sidecar_path =
                std::path::PathBuf::from(format!("{}.export.json", path.to_string_lossy()));
            let mut export_obj = d.clone();
            export_obj.insert("state_format".into(), json!("rpp_fx_block"));
            export_obj.insert("export_version".into(), json!(1));
            let sidecar_str = serde_json::to_string(&Value::Object(export_obj)).unwrap_or_default();
            if let Err(e) = std::fs::write(&sidecar_path, sidecar_str.as_bytes()) {
                return command_error(
                    "FILE_WRITE_ERROR",
                    format!(
                        "Cannot write sidecar state JSON {}: {e}",
                        sidecar_path.display()
                    ),
                );
            }
            new_data.insert(
                "state_json_path".into(),
                json!(sidecar_path.to_string_lossy()),
            );
        }
        new_data.insert(
            "import_hint".into(),
            json!("Use fx_set_chunk(chunk_path=...) or fx_import_state(state_path=...) on this file to apply without inline chunk."),
        );
    }
    if summary_only {
        let text_view = chunk_str
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(&raw_bytes).into_owned());
        let mut preview_lines: Vec<String> = Vec::new();
        for line in text_view.lines().take(8) {
            let clean: String = line
                .chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .take(160)
                .collect();
            preview_lines.push(clean);
        }
        let mut preview = preview_lines.join("\n");
        if preview.chars().count() > 512 {
            preview = preview.chars().take(512).collect();
        }
        new_data.insert("preview".into(), json!(preview));
    }

    if let Some(obj) = payload.get_mut("data").and_then(Value::as_object_mut) {
        obj.clear();
        obj.extend(new_data);
    }
    serde_json::to_string_pretty(&payload).unwrap_or(raw)
}

fn read_chunk_file_limited(path_str: &str) -> Result<Vec<u8>, String> {
    const MAX_CHUNK_FILE_BYTES: u64 = 64 * 1024 * 1024;
    let p = host::safe_path(path_str)?;
    let md =
        std::fs::metadata(&p).map_err(|e| format!("Cannot access file {}: {e}", p.display()))?;
    if !md.is_file() {
        return Err(format!("Path is not a regular file: {}", p.display()));
    }
    if md.len() > MAX_CHUNK_FILE_BYTES {
        return Err(format!(
            "File {} exceeds 64 MiB chunk file limit",
            p.display()
        ));
    }
    std::fs::read(&p).map_err(|e| format!("Cannot read file {}: {e}", p.display()))
}

fn sidecar_expected_params(file_path_str: &str) -> Option<Vec<f64>> {
    let sidecar = format!("{file_path_str}.export.json");
    let raw = std::fs::read_to_string(sidecar).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let arr = v.get("param_values")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    arr.iter().map(Value::as_f64).collect()
}

fn fx_chunk_bridge_args_with_files(params: &FxSetChunkParams) -> Result<Value, String> {
    let mut p2 = params.clone();
    if let Some(sp) = params
        .state_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let raw = read_chunk_file_limited(sp)?;
        let as_json = std::str::from_utf8(&raw)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| {
                v.is_object()
                    && (v
                        .get("chunk")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                        || v.get("chunk_base64")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty()))
            });
        if let Some(state_json) = as_json {
            if p2.state.is_none() {
                p2.state = Some(state_json);
            }
        } else {
            if p2.chunk_base64.is_none() {
                p2.chunk_base64 = Some(encode_base64_std(&raw));
            }
            if p2.expected_params.is_none()
                && p2.state.is_none()
                && let Some(ep) = sidecar_expected_params(sp)
            {
                p2.expected_params = Some(ep);
            }
        }
    }
    if let Some(cp) = params
        .chunk_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let raw = read_chunk_file_limited(cp)?;
        if p2.chunk_base64.is_none() {
            p2.chunk_base64 = Some(encode_base64_std(&raw));
        }
        if p2.expected_params.is_none()
            && p2.state.is_none()
            && let Some(ep) = sidecar_expected_params(cp)
        {
            p2.expected_params = Some(ep);
        }
    }
    fx_chunk_bridge_args(&p2)
}

fn compact_track_row(t: &Value) -> Value {
    json!({
        "track_index": t.get("track_index").or_else(|| t.get("index")).cloned().unwrap_or(Value::Null),
        "name": t.get("name").cloned().unwrap_or(Value::Null),
        "volume_db": t.get("volume_db").cloned().unwrap_or(Value::Null),
        "pan": t.get("pan").cloned().unwrap_or(Value::Null),
        "mute": t.get("mute").cloned().unwrap_or(Value::Null),
        "solo": t.get("solo").cloned().unwrap_or(Value::Null),
        "folder_depth": t.get("folder_depth").cloned().unwrap_or(Value::Null),
        "master_send": t.get("master_send").cloned().unwrap_or(Value::Null),
        "fx_count": t.get("fx_count").cloned().unwrap_or(Value::Null),
        "item_count": t.get("item_count").cloned().unwrap_or(Value::Null),
    })
}

fn compact_send_row(src_track: i64, s: &Value) -> Value {
    json!({
        "src_track": src_track,
        "send_index": s.get("index").cloned().unwrap_or(Value::Null),
        "dest_track": s.get("dest_track_index").cloned().unwrap_or(Value::Null),
        "volume_db": s.get("volume_db").cloned().unwrap_or(Value::Null),
        "pan": s.get("pan").cloned().unwrap_or(Value::Null),
        "mute": s.get("mute").cloned().unwrap_or(Value::Null),
        "src_chan": s.pointer("/audio/source_channel_raw").cloned().unwrap_or(Value::Null),
        "dst_chan": s.pointer("/audio/destination_channel_raw").cloned().unwrap_or(Value::Null),
    })
}

fn compact_send_data(src_track: i64, data: &Value, compact: bool) -> Value {
    if !compact {
        return data.clone();
    }
    let sends: Vec<Value> = data
        .get("sends")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(|s| compact_send_row(src_track, s)).collect())
        .unwrap_or_default();
    json!({
        "send_count": data.get("send_count").and_then(Value::as_i64).unwrap_or(sends.len() as i64),
        "receive_count": data.get("receive_count").and_then(Value::as_i64).unwrap_or(0),
        "master_send": data.get("master_send").cloned().unwrap_or(Value::Null),
        "sends": sends,
    })
}

fn num_or_int(v: Option<&Value>, default: f64) -> Value {
    if let Some(v) = v
        && let Some(f) = v.as_f64()
        && f.is_finite()
    {
        if f.fract() == 0.0 {
            return json!(f as i64);
        }
        return json!(f);
    }
    if default.fract() == 0.0 {
        json!(default as i64)
    } else {
        json!(default)
    }
}

fn build_tracks_configure_args(params: &TracksConfigureParams) -> Result<Value, String> {
    let t_non_empty = params.tracks.as_ref().filter(|v| !v.is_empty());
    let a_non_empty = params.append.as_ref().filter(|v| !v.is_empty());
    if t_non_empty.is_none() && a_non_empty.is_none() {
        return Err("Provide non-empty `tracks` (explicit track_index specs) or `append` (entries appended at the end of the project).".into());
    }
    let t_count = t_non_empty.map(Vec::len).unwrap_or(0);
    let a_count = a_non_empty.map(Vec::len).unwrap_or(0);
    if t_count + a_count > 200 {
        return Err("tracks + append must contain at most 200 entries total".into());
    }
    if let Some(tl) = t_non_empty {
        for (i, t) in tl.iter().enumerate() {
            if t.track_index < 0 {
                return Err(format!(
                    "tracks[{i}].track_index must be >= 0 (use `append` to append at the end)"
                ));
            }
            if t.volume_db.is_some_and(|v| !v.is_finite()) || t.pan.is_some_and(|v| !v.is_finite())
            {
                return Err(format!("tracks[{i}] volume_db/pan must be finite"));
            }
        }
    }
    if let Some(al) = a_non_empty {
        for (i, a) in al.iter().enumerate() {
            if a.volume_db.is_some_and(|v| !v.is_finite()) || a.pan.is_some_and(|v| !v.is_finite())
            {
                return Err(format!("append[{i}] volume_db/pan must be finite"));
            }
        }
    }
    Ok(json!({
        "tracks": t_non_empty.map(|v| serde_json::to_value(v).unwrap_or_else(|_| json!([]))).unwrap_or_else(|| json!([])),
        "append": a_non_empty.map(|v| serde_json::to_value(v).unwrap_or_else(|_| json!([]))),
        "create_missing": params.create_missing,
        "dry_run": params.dry_run,
    }))
}

fn bridge_handler_names() -> &'static std::collections::HashSet<String> {
    static NAMES: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut out = std::collections::HashSet::new();
        let src = include_str!("../bridge/stainless_reaper_mcp_bridge.lua");
        let marker = "handlers[\"";
        let mut pos = 0usize;
        while let Some(rel) = src[pos..].find(marker) {
            let start = pos + rel + marker.len();
            if let Some(end_rel) = src[start..].find("\"]") {
                let name = &src[start..start + end_rel];
                if !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
                {
                    out.insert(name.to_string());
                }
                pos = start + end_rel + 2;
            } else {
                break;
            }
        }
        out
    })
}

fn resolve_non_dot_batch_command(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let known = bridge_handler_names();
    if known.contains(cmd) {
        return Some(cmd.to_string());
    }
    if let Some(alias) = crate::legacy_aliases::find_legacy_alias(cmd)
        && let Some(direct) = alias.direct_bridge_command
        && known.contains(direct)
    {
        return Some(direct.to_string());
    }
    const OVERRIDES: &[(&str, &str)] = &[
        ("track_batch_configure", "tracks.configure"),
        ("item_batch_apply", "item.apply_batch"),
        ("marker_batch_apply", "marker.apply_batch"),
        ("tempo_batch_apply", "tempo.apply_batch"),
        ("envelope_batch_apply", "automation.apply"),
        ("fx_batch_set_params", "fx.batch_set_params"),
        (
            "fx_batch_set_params_normalized",
            "fx.batch_set_params_normalized",
        ),
        ("track_create", "track.create"),
    ];
    for (from, to) in OVERRIDES {
        if *from == cmd && known.contains(*to) {
            return Some((*to).to_string());
        }
    }

    let positions: Vec<usize> = cmd
        .bytes()
        .enumerate()
        .filter(|(_, b)| *b == b'_')
        .map(|(i, _)| i)
        .collect();
    if positions.is_empty() || positions.len() > 10 {
        return None;
    }
    let bytes = cmd.as_bytes();
    let mut candidates: Vec<String> = Vec::new();
    let combos = 1usize << positions.len();
    for mask in 1usize..combos {
        let mut b = bytes.to_vec();
        for (bit, &pos) in positions.iter().enumerate() {
            if (mask >> bit) & 1 == 1 {
                b[pos] = b'.';
            }
        }
        if let Ok(cand) = String::from_utf8(b)
            && known.contains(&cand)
            && cand != "batch.execute"
            && !candidates.contains(&cand)
        {
            candidates.push(cand);
        }
    }
    if candidates.len() == 1 {
        return candidates.into_iter().next();
    }
    if candidates.len() > 1 {
        let min_dots = candidates
            .iter()
            .map(|c| c.matches('.').count())
            .min()
            .unwrap_or(0);
        let best: Vec<String> = candidates
            .into_iter()
            .filter(|c| c.matches('.').count() == min_dots)
            .collect();
        if best.len() == 1 {
            return best.into_iter().next();
        }
    }
    None
}

fn resolve_bridge_batch_command_name(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if cmd.contains('.') {
        return Some(cmd.to_string());
    }
    resolve_non_dot_batch_command(cmd)
}

fn resolve_non_dot_with_args(
    name: &str,
    args_map: &serde_json::Map<String, Value>,
) -> Result<(String, serde_json::Map<String, Value>), String> {
    if name == "track_write" {
        let p: crate::consolidated::TrackWriteParams =
            serde_json::from_value(Value::Object(args_map.clone())).map_err(|e| {
                format!("track_write arguments invalid for bridge_batch_execute planner: {e}")
            })?;
        let plan = crate::consolidated::plan_track_write(&p).map_err(|e| e.message)?;
        let out_args = plan.args.as_object().cloned().unwrap_or_default();
        return Ok((plan.command.to_string(), out_args));
    }
    if let Some(dot) = resolve_bridge_batch_command_name(name) {
        return Ok((dot, args_map.clone()));
    }
    Err(format!(
        "bridge_batch_execute cannot resolve non-dot command '{name}' to a unique bridge command. Pass exact dot bridge command (e.g. 'fx.eq_set_band'), or use reaper_tool_call(calls=[...]) for domain tools with custom argument mapping."
    ))
}

fn build_bridge_batch_args(params: &BatchExecuteParams) -> Result<(Value, Vec<Value>), String> {
    struct Entry {
        name: String,
        args_map: serde_json::Map<String, Value>,
        dry_run: Option<bool>,
    }
    let mut entries: Vec<Entry> = Vec::new();
    if let Some(list) = &params.commands {
        if list.is_empty() || list.len() > 100 {
            return Err("commands must contain 1..100 items".into());
        }
        for e in list {
            let name = e
                .command
                .as_deref()
                .or(e.cmd_type.as_deref())
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                return Err("each commands entry needs a non-empty command or type string".into());
            }
            let raw_args = e
                .args
                .clone()
                .or_else(|| e.payload.clone())
                .unwrap_or_else(|| json!({}));
            let args_map = raw_args
                .as_object()
                .cloned()
                .ok_or_else(|| format!("args for command '{name}' must be a JSON object"))?;
            entries.push(Entry {
                name,
                args_map,
                dry_run: e.dry_run,
            });
        }
    } else if let Some(cmd) = &params.command {
        if cmd.trim().is_empty() {
            return Err("command must be non-empty".into());
        }
        let raw_args = params.args.clone().unwrap_or_else(|| json!({}));
        let args_map = raw_args
            .as_object()
            .cloned()
            .ok_or("args must be a JSON object")?;
        entries.push(Entry {
            name: cmd.trim().to_string(),
            args_map,
            dry_run: None,
        });
    } else {
        return Err("Provide commands array or command for a single command".into());
    }

    let mut steps: Vec<Value> = Vec::with_capacity(entries.len());
    let mut resolution_log: Vec<Value> = Vec::new();
    for (idx, ent) in entries.into_iter().enumerate() {
        let orig_name = ent.name;
        let (resolved, mut final_args) = if orig_name.contains('.') {
            (orig_name.clone(), ent.args_map)
        } else if let Some(alias) = crate::legacy_aliases::find_legacy_alias(&orig_name) {
            let translated = crate::legacy_aliases::translate_alias_args(alias, &ent.args_map);
            if let Some(direct) = alias.direct_bridge_command {
                if direct.contains('.') {
                    (direct.to_string(), translated)
                } else {
                    resolve_non_dot_with_args(direct, &translated)?
                }
            } else {
                resolve_non_dot_with_args(alias.new_name, &translated)?
            }
        } else {
            resolve_non_dot_with_args(&orig_name, &ent.args_map)?
        };
        if let Some(d) = ent.dry_run {
            final_args.insert("dry_run".into(), json!(d));
        }
        if resolved != orig_name {
            resolution_log.push(json!({"index": idx, "input": orig_name, "command": resolved}));
        }
        steps.push(json!({"command": resolved, "args": Value::Object(final_args)}));
    }

    let mut val = serde_json::to_value(params).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.remove("command");
        obj.remove("args");
        obj.remove("commands");
    }
    if params.commands.is_some() {
        val["commands"] = Value::Array(steps);
    } else if let Some(first) = steps.into_iter().next() {
        val["command"] = first["command"].clone();
        val["args"] = first["args"].clone();
    }
    Ok((val, resolution_log))
}

fn response_body_is_failure(v: &Value) -> bool {
    if v.get("skipped") == Some(&json!(true)) && v.get("success") == Some(&json!(true)) {
        return false;
    }
    v.get("success") == Some(&json!(false)) || v.get("ok") == Some(&json!(false))
}

fn command_error(code: &str, message: impl Into<String>) -> String {
    serde_json::to_string_pretty(&json!({
        "success": false,
        "error": {"code": code, "message": message.into(), "retryable": false},
    }))
    .unwrap_or_else(|error| format!(r#"{{"success":false,"error":"{error}"}}"#))
}

struct TypedBatchStep {
    orig_index: usize,
    target_name: String,
    arguments: serde_json::Map<String, Value>,
    projection: Option<FieldProjection>,
    direct_cmd: Option<String>,
    legacy_from: Option<String>,
}

struct TypedBatchPlan {
    steps: Vec<TypedBatchStep>,
    atomic: bool,
    stop_on_error: bool,
    undo_label: String,
}

fn calltool_response_value(resp: &CallToolResponse) -> Value {
    if let CallToolResponse::Complete(res) = resp
        && let Some(ContentBlock::Text(t)) = res.content.first()
    {
        return serde_json::from_str::<Value>(&t.text)
            .unwrap_or_else(|e| json!({"success": false, "text": t.text, "parse_error": e.to_string()}));
    }
    json!({"success": false, "error": {"code": "INTERNAL_ROUTING", "message": "Unexpected non-text tool response"}})
}

fn batch_call_response(body: &Value, is_error: bool) -> CallToolResponse {
    let text = serde_json::to_string_pretty(body)
        .unwrap_or_else(|e| format!(r#"{{"success":false,"error":{{"code":"SERIALIZE","message":"{e}"}}}}"#));
    let res = if is_error {
        CallToolResult::error(vec![ContentBlock::text(text)])
    } else {
        CallToolResult::success(vec![ContentBlock::text(text)])
    };
    CallToolResponse::Complete(res)
}

#[derive(Debug, Clone)]
pub struct ReaperUnifiedServer {
    bridge: Arc<BridgeClient>,
    backed_up_projects: Arc<Mutex<HashSet<String>>>,
    operation_logger: Arc<OperationLogger>,
    surface: crate::surface::SurfaceConfig,
    described_tools: Arc<Mutex<HashSet<String>>>,
    undo_label_override: Arc<Mutex<Option<String>>>,
    batch_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ReaperUnifiedServer {
    pub fn domain_catalog() -> Vec<Tool> {
        static DOMAIN: std::sync::OnceLock<Vec<Tool>> = std::sync::OnceLock::new();
        DOMAIN
            .get_or_init(|| {
                crate::surface::enrich_catalog(
                    Self::tool_router()
                        .list_all()
                        .into_iter()
                        .filter(|t| !crate::surface::is_meta_tool(&t.name))
                        .collect(),
                )
            })
            .clone()
    }

    pub fn meta_catalog() -> Vec<Tool> {
        static META: std::sync::OnceLock<Vec<Tool>> = std::sync::OnceLock::new();
        META.get_or_init(|| {
            crate::surface::enrich_catalog(
                Self::tool_router()
                    .list_all()
                    .into_iter()
                    .filter(|t| crate::surface::is_meta_tool(&t.name))
                    .collect(),
            )
        })
        .clone()
    }

    pub fn surface_config(&self) -> &crate::surface::SurfaceConfig {
        &self.surface
    }

    pub fn with_surface_config(surface_cfg: crate::surface::SurfaceConfig) -> Self {
        Self::with_bridge_and_surface_config(BridgeClient::new(), surface_cfg)
    }

    pub fn with_bridge_and_surface_config(
        bridge_client: BridgeClient,
        surface_cfg: crate::surface::SurfaceConfig,
    ) -> Self {
        let bridge = Arc::new(bridge_client);
        let operation_logger = Arc::new(OperationLogger::new(
            bridge.root().join("logs").join("operations.jsonl"),
        ));
        operation_logger.server_event(
            "server_started",
            json!({
                "bridge_root": bridge.root().to_string_lossy(),
                "operation_log": operation_logger.path().to_string_lossy(),
                "executable": std::env::current_exe().ok().map(|path| path.to_string_lossy().into_owned()),
                "surface": crate::surface::config_json(&surface_cfg),
            }),
        );
        Self {
            bridge,
            backed_up_projects: Arc::new(Mutex::new(HashSet::new())),
            operation_logger,
            surface: surface_cfg,
            described_tools: Arc::new(Mutex::new(HashSet::new())),
            undo_label_override: Arc::new(Mutex::new(None)),
            batch_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    async fn execute_planned(&self, plan: crate::consolidated::BridgePlan) -> String {
        self.execute_bridge_inner(
            plan.command,
            plan.args,
            plan.undo_label,
            None,
            plan.read_only,
        )
        .await
    }
}

impl ReaperUnifiedServer {
    fn set_undo_label_override(&self, val: Option<String>) -> Option<String> {
        match self.undo_label_override.lock() {
            Ok(mut g) => std::mem::replace(&mut *g, val),
            Err(_) => None,
        }
    }

    async fn execute_bridge_json_direct(
        &self,
        command: &str,
        args: Value,
        undo_label: Option<String>,
    ) -> Value {
        let cleaned = strip_nulls(args);
        let mut request = self.bridge.new_request(command, cleaned.clone());
        request.dry_run = cleaned.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
        request.undo_label = undo_label;
        match self.bridge.execute(request).await {
            Ok(response) if response.ok => json!({
                "success": true,
                "id": response.id,
                "engine": response.engine.unwrap_or_else(|| "lua".into()),
                "data": response.data,
            }),
            Ok(response) => {
                let mut eb = response
                    .error
                    .and_then(|e| serde_json::to_value(e).ok())
                    .unwrap_or_else(|| json!({"code": "COMMAND_FAILED", "message": "Unknown bridge error"}));
                if let Some(obj) = eb.as_object_mut()
                    && obj.get("message").and_then(Value::as_str).is_some_and(|m| m.starts_with("UNSAVED_CHANGES"))
                {
                    obj.insert("code".into(), json!("UNSAVED_CHANGES"));
                    obj.insert("retryable".into(), json!(false));
                }
                json!({"success": false, "id": response.id, "engine": response.engine, "error": eb})
            }
            Err(err) => {
                let outcome_unknown = matches!(
                    &err,
                    crate::bridge::client::BridgeError::Timeout { outcome_unknown: true, .. }
                );
                json!({
                    "success": false,
                    "error": {"code": "BRIDGE_TRANSPORT_ERROR", "message": err.to_string(), "retryable": false, "outcome_unknown": outcome_unknown}
                })
            }
        }
    }

    fn prepare_tool_calls_batch(
        &self,
        p: &crate::surface::ToolCallParams,
    ) -> Result<TypedBatchPlan, Box<CallToolResponse>> {
        use crate::surface as s;
        let calls = p.calls.as_ref().cloned().unwrap_or_default();
        if calls.is_empty() || calls.len() > 100 {
            return Err(Box::new(tool_error_json(
                "INVALID_PARAMETER",
                "reaper_tool_call `calls` must contain 1..100 step objects",
                Some(json!({"pre_validation_failed": true, "executed_steps": 0, "completed": [], "rolled_back": false})),
            )));
        }
        let undo_label = p
            .undo_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("MCP: batch_call")
            .to_string();
        if undo_label.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) || undo_label.chars().count() > 120 {
            return Err(Box::new(tool_error_json(
                "INVALID_PARAMETER",
                "undo_label must be 1..120 printable characters without line breaks",
                None,
            )));
        }
        let atomic = p.atomic.unwrap_or(true);
        let stop_on_error = if atomic { true } else { p.stop_on_error.unwrap_or(true) };
        let caller_confirmed = p.confirm.unwrap_or(false);
        let domain = Self::domain_catalog();

        let mut steps = Vec::with_capacity(calls.len());
        let mut validation_errors: Vec<Value> = Vec::new();
        let mut describe_missing: Vec<(String, Value)> = Vec::new();
        let mut seen_describe: HashSet<String> = HashSet::new();

        for (idx, step) in calls.iter().enumerate() {
            let requested_name = step.name.trim().to_string();
            let mut push_err = |code: &str, message: String, extra: Option<Value>| {
                let mut e = json!({"code": code, "message": message});
                if let (Some(obj), Some(Value::Object(ex))) = (e.as_object_mut(), extra) {
                    for (k, v) in ex { obj.insert(k, v); }
                }
                validation_errors.push(json!({"index": idx, "name": requested_name, "error": e}));
            };

            if requested_name.is_empty() || s::is_meta_tool(&requested_name) {
                push_err(
                    "INVALID_PARAMETER",
                    if requested_name.is_empty() {
                        "step name must be a non-empty domain tool name".into()
                    } else {
                        format!("meta-tool '{requested_name}' cannot be nested inside `calls` batch (use domain tools only)")
                    },
                    None,
                );
                continue;
            }
            let alias = if domain.iter().any(|t| t.name == requested_name) {
                None
            } else {
                crate::legacy_aliases::find_legacy_alias(&requested_name)
            };
            let target_name = alias
                .map(|a| a.new_name.to_string())
                .unwrap_or_else(|| requested_name.clone());
            let Some(target) = domain.iter().find(|t| t.name == target_name) else {
                let names: Vec<&str> = domain.iter().map(|t| t.name.as_ref()).collect();
                let hints = s::did_you_mean(&requested_name, &names, 3);
                push_err(
                    "TOOL_NOT_FOUND",
                    format!("Unknown tool '{requested_name}'. Did you mean: {}?", hints.join(", ")),
                    Some(json!({"did_you_mean": hints})),
                );
                continue;
            };
            let target_ro = s::tool_is_read_only(target);
            if !s::domain_tool_allowed(&self.surface, &target_name, target_ro) {
                let code = if self.surface.read_only && !target_ro {
                    "READ_ONLY_PROFILE"
                } else {
                    "TOOL_NOT_IN_PROFILE"
                };
                push_err(
                    code,
                    format!("Tool '{target_name}' is not allowed by the active surface configuration"),
                    None,
                );
                continue;
            }
            if let Some(a) = alias.filter(|a| !a.auto_execute) {
                push_err(
                    "REPLACED_TOOL",
                    format!("Legacy tool '{requested_name}' cannot be auto-executed safely; use replacement '{target_name}' directly"),
                    Some(json!({"replaced_from": a.old_name, "replacement": crate::legacy_aliases::replacement_details(a)})),
                );
                continue;
            }
            let caller_map = match s::parse_arguments_object(step.arguments.as_ref()) {
                Ok(m) => m,
                Err(msg) => {
                    push_err("INVALID_PARAMETER", msg, None);
                    continue;
                }
            };
            let mut map = if let Some(a) = alias {
                crate::legacy_aliases::translate_alias_args(a, &caller_map)
            } else {
                caller_map
            };
            if let Some((code, msg)) = alias.and_then(|a| crate::legacy_aliases::validate_direct_args(a, &map)) {
                push_err(code, msg, None);
                continue;
            }
            let target_supports_dry_run = target
                .input_schema
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|props| props.contains_key("dry_run"));
            let caller_dry_run = map.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            let is_dry_run = target_supports_dry_run && caller_dry_run;
            if caller_dry_run && !target_supports_dry_run {
                push_err(
                    "DRY_RUN_UNSUPPORTED",
                    format!("Tool '{target_name}' does not declare dry_run support in its input_schema; dry_run would be ignored"),
                    Some(json!({"input_schema": inlined_tool_schema(target)})),
                );
                continue;
            }
            let step_projection = extract_projection_for_tool(&mut map, target);
            if let Some(schema_resp) = validate_reaper_tool_call_args(&target_name, &map, target) {
                let err_obj = calltool_response_value(&schema_resp)
                    .get("error")
                    .cloned()
                    .unwrap_or_else(|| json!({"code": "INVALID_PARAMETER", "message": format!("Invalid arguments for '{target_name}'")}));
                let code_s = err_obj.get("code").and_then(Value::as_str).unwrap_or("INVALID_PARAMETER").to_string();
                let msg_s = err_obj.get("message").and_then(Value::as_str).unwrap_or("Invalid arguments").to_string();
                let mut extra_obj = err_obj.as_object().cloned().unwrap_or_default();
                extra_obj.remove("code");
                extra_obj.remove("message");
                push_err(&code_s, msg_s, Some(Value::Object(extra_obj)));
                continue;
            }
            let already_described = self
                .described_tools
                .lock()
                .map(|set| set.contains(&target_name))
                .unwrap_or(false);
            if !target_ro
                && !already_described
                && !is_dry_run
                && !caller_confirmed
                && !(target_name == "reaper_api_call" && reaper_api_call_is_read_only(&map))
                && seen_describe.insert(target_name.clone())
            {
                if let Ok(mut set) = self.described_tools.lock() {
                    set.insert(target_name.clone());
                }
                describe_missing.push((
                    target_name.clone(),
                    json!({
                        "name": target_name,
                        "input_schema": inlined_tool_schema(target),
                    }),
                ));
            }
            let direct_cmd = alias.and_then(|a| a.direct_bridge_command.map(str::to_string));
            let legacy_from = alias.map(|a| a.old_name.to_string());
            steps.push(TypedBatchStep {
                orig_index: idx,
                target_name,
                arguments: map,
                projection: step_projection,
                direct_cmd,
                legacy_from,
            });
        }

        if !validation_errors.is_empty() {
            let first_idx = validation_errors
                .first()
                .and_then(|e| e.get("index").and_then(Value::as_u64))
                .unwrap_or(0) as usize;
            let first_err = validation_errors
                .first()
                .and_then(|e| e.get("error"))
                .cloned()
                .unwrap_or_else(|| json!({"code": "INVALID_PARAMETER"}));
            let mut first_err_obj = first_err.as_object().cloned().unwrap_or_default();
            first_err_obj.insert("pre_validation_failed".into(), json!(true));
            first_err_obj.insert("executed_steps".into(), json!(0));
            first_err_obj.insert("rolled_back".into(), json!(false));
            return Err(Box::new(batch_call_response(
                &json!({
                    "success": false,
                    "pre_validation_failed": true,
                    "executed_steps": 0,
                    "failed_index": first_idx,
                    "rolled_back": false,
                    "completed": [],
                    "completed_count": 0,
                    "error": Value::Object(first_err_obj),
                    "errors": validation_errors,
                    "undo_label": undo_label,
                }),
                true,
            )));
        }

        if !describe_missing.is_empty() {
            let names: Vec<&String> = describe_missing.iter().map(|(n, _)| n).collect();
            let schemas: Vec<Value> = describe_missing.iter().map(|(_, s)| s.clone()).collect();
            let single_schema = if schemas.len() == 1 { schemas[0].get("input_schema").cloned() } else { None };
            let mut body = json!({
                "success": false,
                "error": {
                    "code": "DESCRIBE_REQUIRED",
                    "message": format!("{} mutating tool(s) in `calls` were not described first: {}. Review included input_schema, then retry the same batch (now unlocked) or pass confirm: true. Zero steps were executed.", describe_missing.len(), names.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ")),
                    "retryable": false,
                    "tools": names,
                    "schemas": schemas,
                    "pre_validation_failed": true,
                    "executed_steps": 0,
                    "rolled_back": false,
                },
                "pre_validation_failed": true,
                "executed_steps": 0,
                "rolled_back": false,
                "completed": [],
            });
            if let Some(sc) = single_schema {
                body["error"]["input_schema"] = sc;
            }
            return Err(Box::new(batch_call_response(&body, true)));
        }

        Ok(TypedBatchPlan { steps, atomic, stop_on_error, undo_label })
    }

    async fn run_tool_calls_batch(
        &self,
        plan: TypedBatchPlan,
        context: RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let _batch_guard = self.batch_lock.lock().await;
        let begin_resp = self
            .execute_bridge_json_direct(
                "transaction.begin",
                json!({"undo_label": plan.undo_label}),
                Some(plan.undo_label.clone()),
            )
            .await;
        if begin_resp.get("success").and_then(Value::as_bool) != Some(true) {
            let err_obj = begin_resp.get("error").cloned().unwrap_or_else(|| begin_resp.clone());
            return batch_call_response(
                &json!({
                    "success": false,
                    "failed_index": Value::Null,
                    "executed_steps": 0,
                    "rolled_back": false,
                    "completed": [],
                    "completed_count": 0,
                    "error": err_obj,
                    "hint": "Could not open shared bridge undo block on Lua bridge (is Lua bridge running? bridge_get_status / reaper_setup). Zero batch steps were executed.",
                }),
                true,
            );
        }

        let prev_undo_override = self.set_undo_label_override(Some(plan.undo_label.clone()));
        let router = Self::tool_router();
        let mut completed: Vec<Value> = Vec::new();
        let mut results: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut first_failed: Option<usize> = None;
        let mut first_error: Value = Value::Null;
        let mut saw_outcome_unknown = false;
        let mut executed_steps = 0usize;

        for step in &plan.steps {
            let (body, failed) = if let Some(cmd) = &step.direct_cmd {
                let raw = self
                    .execute_mutation(
                        cmd,
                        Value::Object(step.arguments.clone()),
                        step.legacy_from.as_deref().unwrap_or(&step.target_name),
                    )
                    .await;
                let v = serde_json::from_str::<Value>(&raw)
                    .unwrap_or_else(|e| json!({"success": false, "error": {"code": "PARSE_ERROR", "message": e.to_string()}}));
                let f = v.get("success") == Some(&json!(false)) || v.get("ok") == Some(&json!(false));
                (v, f)
            } else {
                let mut inner_req = CallToolRequestParams::default();
                inner_req.name = step.target_name.clone().into();
                inner_req.arguments = Some(step.arguments.clone());
                match router
                    .call(ToolCallContext::new(self, inner_req, context.clone()))
                    .await
                {
                    Ok(resp) => {
                        let b = calltool_response_value(&resp);
                        let flag_err = match &resp {
                            CallToolResponse::Complete(r) => r.is_error == Some(true),
                            _ => false,
                        };
                        let f = flag_err
                            || b.get("success") == Some(&json!(false))
                            || b.get("ok") == Some(&json!(false));
                        (b, f)
                    }
                    Err(e) => (
                        json!({"success": false, "error": {"code": "MCP_TOOL_ERROR", "message": e.message.to_string()}}),
                        true,
                    ),
                }
            };
            executed_steps += 1;
            if failed {
                let err_obj = body
                    .get("error")
                    .cloned()
                    .unwrap_or_else(|| body.clone());
                let ou = body.get("outcome_unknown").and_then(Value::as_bool) == Some(true)
                    || err_obj.get("outcome_unknown").and_then(Value::as_bool) == Some(true);
                if ou {
                    saw_outcome_unknown = true;
                }
                results.push(json!({"index": step.orig_index, "name": step.target_name, "success": false, "data": body}));
                errors.push(json!({"index": step.orig_index, "name": step.target_name, "error": err_obj}));
                if first_failed.is_none() {
                    first_failed = Some(step.orig_index);
                    first_error = err_obj;
                }
                if plan.atomic || plan.stop_on_error {
                    break;
                }
            } else {
                completed.push(json!({"index": step.orig_index, "name": step.target_name}));
                let mut b = body;
                if let Some(proj) = &step.projection {
                    proj.apply(&mut b);
                }
                results.push(json!({"index": step.orig_index, "name": step.target_name, "success": true, "data": b}));
            }
        }

        self.set_undo_label_override(prev_undo_override);

        let has_failure = first_failed.is_some();
        let do_rollback = has_failure && plan.atomic && !saw_outcome_unknown;
        let end_resp = self
            .execute_bridge_json_direct(
                "transaction.end",
                json!({"committed": !do_rollback, "undo_label": plan.undo_label}),
                Some(plan.undo_label.clone()),
            )
            .await;
        let end_data = end_resp.get("data").cloned().unwrap_or_else(|| json!({}));
        let rolled_back = if do_rollback {
            end_data.get("rolled_back").and_then(Value::as_bool).unwrap_or(false)
        } else {
            false
        };
        let undone_steps = end_data.get("undone_steps").and_then(Value::as_u64).unwrap_or(0);
        let completed_count = completed.len();

        if let Some(failed_idx) = first_failed {
            let mut body = json!({
                "success": false,
                "failed_index": failed_idx,
                "rolled_back": rolled_back,
                "undone_steps": undone_steps,
                "completed": completed,
                "completed_count": completed_count,
                "completed_indices": completed.iter().map(|c| c["index"].clone()).collect::<Vec<_>>(),
                "executed_steps": executed_steps,
                "total_steps": plan.steps.len(),
                "error": first_error,
                "errors": errors,
                "results": results,
                "atomic": plan.atomic,
                "undo_label": plan.undo_label,
            });
            if !do_rollback && plan.atomic && saw_outcome_unknown {
                body["outcome_unknown"] = json!(true);
                body["hint"] = json!("Batch aborted after outcome_unknown timeout; partial changes are grouped in the named undo block and were NOT auto-undone (late execution may still land). Inspect project state with read tools before acting.");
            } else if !plan.atomic {
                body["hint"] = json!("atomic=false: earlier completed steps were kept and remain grouped in the named undo block.");
            } else if !rolled_back {
                body["hint"] = json!("Rollback requested but undo stack did not return to pre-batch top (or transaction.end failed); inspect undo state via project_read section='undo_state' and project_undo if needed.");
            }
            return batch_call_response(&body, true);
        }

        if end_resp.get("success").and_then(Value::as_bool) != Some(true) {
            return batch_call_response(
                &json!({
                    "success": false,
                    "failed_index": Value::Null,
                    "rolled_back": false,
                    "completed": completed,
                    "completed_count": completed_count,
                    "error": end_resp.get("error").cloned().unwrap_or(end_resp),
                    "warning": "All steps executed but closing the shared undo block failed; inspect undo history before undoing manually.",
                }),
                true,
            );
        }

        batch_call_response(
            &json!({
                "success": true,
                "committed": true,
                "rolled_back": false,
                "completed": completed,
                "completed_count": completed_count,
                "completed_indices": completed.iter().map(|c| c["index"].clone()).collect::<Vec<_>>(),
                "total_steps": plan.steps.len(),
                "results": results,
                "atomic": plan.atomic,
                "undo_label": plan.undo_label,
            }),
            false,
        )
    }
}

#[tool_router]
impl ReaperUnifiedServer {
    pub fn new() -> Self {
        let cfg = crate::surface::SurfaceConfig::from_env().unwrap_or_else(|err| {
            tracing::warn!(%err, "invalid MCP surface configuration from env; using defaults");
            crate::surface::SurfaceConfig::default()
        });
        Self::with_surface_config(cfg)
    }

    async fn execute_bridge(
        &self,
        command: &str,
        args: Value,
        undo_label: Option<String>,
    ) -> String {
        self.execute_bridge_inner(command, args, undo_label, None, false)
            .await
    }

    async fn execute_bridge_with_timeout(
        &self,
        command: &str,
        args: Value,
        undo_label: Option<String>,
        timeout: Duration,
    ) -> String {
        self.execute_bridge_inner(command, args, undo_label, Some(timeout), false)
            .await
    }

    async fn execute_bridge_inner(
        &self,
        command: &str,
        args: Value,
        undo_label: Option<String>,
        timeout: Option<Duration>,
        read_only_op: bool,
    ) -> String {
        let cleaned_args = strip_nulls(args);
        let is_dry_run = cleaned_args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut request = self.bridge.new_request(command, cleaned_args);
        request.dry_run = is_dry_run;
        request.undo_label = self
            .undo_label_override
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .or(undo_label);
        let effective_timeout = bridge_request_timeout(command, timeout);
        let result = match effective_timeout {
            Some(timeout) => self.bridge.execute_with_timeout(request, timeout).await,
            None => self.bridge.execute(request).await,
        };
        let mut payload = match result {
            Ok(response) => {
                let engine = response.engine.clone().unwrap_or_else(|| "lua".into());
                if response.ok {
                    json!({
                        "success": true,
                        "id": response.id,
                        "engine": engine,
                        "data": response.data,
                    })
                } else {
                    let mut err_body = response.error.map(|e| {
                        let mut v = serde_json::to_value(&e).unwrap_or_else(|_| json!({}));
                        if e.message.starts_with("UNSAVED_CHANGES") {
                            v["code"] = json!("UNSAVED_CHANGES");
                            v["retryable"] = json!(false);
                        }
                        let hoist_pair = v
                            .get("details")
                            .and_then(|d| match (d.get("expected_hash"), d.get("current_hash")) {
                                (Some(eh), Some(ch)) => Some((eh.clone(), ch.clone())),
                                _ => None,
                            });
                        if let Some((eh, ch)) = hoist_pair
                            && let Some(obj) = v.as_object_mut()
                        {
                            obj.insert("expected_hash".into(), eh);
                            obj.insert("current_hash".into(), ch);
                        }
                        hoist_error_details(&mut v);
                        v
                    });
                    if let Some(ref mut eb) = err_body {
                        eb["modal_dialogs"] = crate::win32::modal_dialogs_json(
                            &crate::win32::find_reaper_modal_dialogs(),
                        );
                    }
                    json!({
                        "success": false,
                        "id": response.id,
                        "engine": engine,
                        "error": err_body,
                    })
                }
            }
            Err(error) => {
                let is_invalid_file = matches!(
                    &error,
                    crate::bridge::client::BridgeError::InvalidResponseFile { .. }
                );
                let outcome_unknown = !read_only_op
                    && (is_invalid_file
                        || matches!(
                            &error,
                            crate::bridge::client::BridgeError::Timeout {
                                outcome_unknown: true,
                                ..
                            }
                        ));
                let transport_code = if is_invalid_file {
                    "BRIDGE_RESPONSE_ENCODING_ERROR"
                } else {
                    "BRIDGE_TRANSPORT_ERROR"
                };
                let msg = error.to_string();
                let modal = crate::win32::find_reaper_modal_dialogs();
                if !modal.is_empty() {
                    let first_title = modal[0].title.clone();
                    json!({
                        "success": false,
                        "error": {
                            "code": "REAPER_MODAL_DIALOG_OPEN",
                            "message": format!(
                                "REAPER modal dialog '{first_title}' is blocking the bridge. Bridge transport error: {msg}"
                            ),
                            "retryable": false,
                            "outcome_unknown": outcome_unknown,
                            "read_only_timeout": read_only_op,
                            "modal_dialogs": crate::win32::modal_dialogs_json(&modal),
                            "hint": "Close the modal dialog in REAPER (or click one of its buttons). If it asked about saving changes, retry project_open with on_unsaved_changes='discard' or 'save'. Do not blindly retry mutating commands."
                        }
                    })
                } else {
                    json!({
                        "success": false,
                        "error": {
                            "code": transport_code,
                            "message": msg,
                            "retryable": false,
                            "outcome_unknown": outcome_unknown,
                            "read_only_timeout": read_only_op,
                        }
                    })
                }
            }
        };
        normalize_fx_display_values(command, &mut payload);
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|error| format!(r#"{{"success":false,"error":"{error}"}}"#))
    }

    fn srm_config_row(&self) -> Value {
        json!({
            "key": crate::logging::SRM_LOG_MAX_RESULT_KEY,
            "value": self.operation_logger.max_result_bytes(),
            "found": true,
            "known": true,
            "category": "srm_server",
            "title": "SRM operation journal max result excerpt bytes",
            "description": "Maximum result_excerpt size in bytes for non-blob oversized results (default 8192). Persisted in <bridge_root>/logs/srm_server_settings.json; env REAPER_UNIFIED_LOG_MAX_RESULT_BYTES overrides on process start.",
            "value_type": "int",
            "unit": "bytes",
            "min": 1024,
            "max": 10_485_760,
            "writable": true,
            "verified": true,
            "persist_mode": 1,
            "risk": "low",
            "requires_restart": false,
            "undo_supported": false,
            "is_srm_server_setting": true,
        })
    }

    fn srm_config_get_local_response(&self) -> String {
        let row = self.srm_config_row();
        serde_json::to_string_pretty(&json!({
            "success": true,
            "engine": "rust_disk",
            "data": {
                "count": 1,
                "keys": [row],
                "ini_path": Value::Null,
                "srm_server_setting": true,
                "note": "SRM server setting from <bridge_root>/logs/srm_server_settings.json (not a REAPER preference). Not covered by config_restore — set value back to revert.",
            }
        }))
        .unwrap_or_else(|_| r#"{"success":false}"#.to_string())
    }

    async fn execute_config_command(&self, command: &str, args: Value) -> String {
        let cleaned_args = strip_nulls(args);
        let is_dry_run = cleaned_args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut request = self.bridge.new_request(command, cleaned_args);
        request.dry_run = is_dry_run;
        // Global Preferences are never rolled back by project undo: never attach an undo label.
        request.undo_label = None;
        let result = self
            .bridge
            .execute_with_timeout(request, Duration::from_secs(60))
            .await;
        let payload = match result {
            Ok(response) => {
                let engine = response.engine.clone().unwrap_or_else(|| "lua".into());
                if response.ok {
                    json!({
                        "success": true,
                        "id": response.id,
                        "engine": engine,
                        "data": response.data,
                    })
                } else {
                    let raw_err = response
                        .error
                        .as_ref()
                        .and_then(|e| serde_json::to_value(e).ok())
                        .unwrap_or_else(|| json!({"code": "COMMAND_FAILED", "message": "Unknown config bridge error"}));
                    json!({
                        "success": false,
                        "id": response.id,
                        "engine": engine,
                        "error": crate::config::normalize_config_error_object(&raw_err),
                    })
                }
            }
            Err(error) => {
                let outcome_unknown = matches!(
                    &error,
                    crate::bridge::client::BridgeError::Timeout {
                        outcome_unknown: true,
                        ..
                    }
                );
                json!({
                    "success": false,
                    "error": {
                        "code": "BRIDGE_TRANSPORT_ERROR",
                        "message": error.to_string(),
                        "retryable": false,
                        "outcome_unknown": outcome_unknown,
                        "undo_supported": false,
                    }
                })
            }
        };
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|error| format!(r#"{{"success":false,"error":"{error}"}}"#))
    }

    async fn ensure_backup(&self) -> Option<Value> {
        let response = self
            .bridge
            .execute(self.bridge.new_request("project.get_info", json!({})))
            .await
            .ok()?;
        if !response.ok {
            return None;
        }
        let info = response.data?;
        let file_path = info.get("file_path")?.as_str()?;
        if file_path.is_empty() {
            return None;
        }
        if info.get("track_count").and_then(Value::as_i64).unwrap_or(0) == 0
            && info.get("item_count").and_then(Value::as_i64).unwrap_or(0) == 0
        {
            return None;
        }
        {
            let backed_up = self.backed_up_projects.lock().ok()?;
            if backed_up.contains(file_path) {
                return None;
            }
        }
        let path = std::path::Path::new(file_path);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let extension = path
            .extension()
            .map(|value| format!(".{}", value.to_string_lossy()))
            .unwrap_or_else(|| ".rpp".into());
        let parent = path.parent()?;
        let backups_dir = parent.join("Backups");
        std::fs::create_dir_all(&backups_dir).ok()?;
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project".into());
        let backup_path = backups_dir.join(format!("{stem}.mcp-backup-{timestamp}{extension}"));
        let backup_path = host::safe_path(&backup_path.to_string_lossy()).ok()?;
        let backup_text = backup_path.to_string_lossy().into_owned();
        let response = self
            .bridge
            .execute(
                self.bridge
                    .new_request("project.backup", json!({"path": backup_text})),
            )
            .await
            .ok()?;
        if !response.ok {
            return None;
        }
        self.backed_up_projects
            .lock()
            .ok()?
            .insert(file_path.into());
        Some(json!({"backup_path": backup_text}))
    }

    async fn execute_read_only(&self, command: &str, args: Value) -> String {
        self.execute_bridge_inner(command, args, None, None, true)
            .await
    }

    async fn execute_mutation(&self, command: &str, args: Value, legacy_name: &str) -> String {
        self.execute_bridge(command, args, Some(format!("MCP: {legacy_name}")))
            .await
    }

    #[tool(
        name = "project_get_info",
        description = r#"Primary project summary: name, file paths, sample rate, BPM, time signature, track/item counts and length. Call this first for project identity and tempo metadata. For region list, change counter and lightweight selection use project_read with section="overview" or section="change_count". Read-only."#
    )]
    async fn project_get_info(&self) -> String {
        self.execute_read_only("project.get_info", json!({})).await
    }

    #[tool(name = "project_get_structure",
        description = r#"Full project structure in one read-only call: folder hierarchy (root_track_indices, parent_index, children, level, groups with bus tracks and member tracks), per-track FX chains (with aux/sidechain input pins and ReaComp detector mode), master FX chain, all sends/receives and sidechains (sends to channels >= 3 with volume_db, channels, mute and consuming FX). Also includes project tempo/metadata, regions/markers and a unique FX summary. Prefer this over separate track_read, fx_get_chain, send_get_all and sidechain lookups when you need the whole routing/group/FX picture. Use include_fx_params/include_items to opt into heavier detail."#)]
    async fn project_get_structure(
        &self,
        Parameters(params): Parameters<ProjectStructureParams>,
    ) -> String {
        self.execute_read_only(
            "project.get_structure",
            json!({
                "include_fx_params": params.include_fx_params,
                "include_items": params.include_items,
            }),
        )
        .await
    }


    #[tool(
        description = "Get transport play/record state, position, BPM, time signature, repeat, playrate and project length. Read-only."
    )]
    async fn transport_get_state(&self) -> String {
        self.execute_read_only("transport.get_state", json!({}))
            .await
    }

    #[tool(
        name = "item_get_all",
        description = r#"List media items (track_index=-1 all or specific track, max_results cap): rows carry index (global item_index), guid, track_index, position, length, volume_db, mute, name, is_midi, source_file, lane_index, will_play; total_count/truncated. compact=true flat rows; fields/exclude_fields supported. Read-only."#
    )]
    async fn item_get_all(&self, Parameters(params): Parameters<ItemListParams>) -> String {
        let compact = params.compact.unwrap_or(false);
        let raw = self
            .execute_read_only(
                "item.get_all",
                json!({"track_index": params.track_index, "max_results": params.max_results}),
            )
            .await;
        if !compact {
            return raw;
        }
        if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
            && payload.get("success").and_then(Value::as_bool) == Some(true)
            && let Some(items) = payload
                .get_mut("data")
                .and_then(|d| d.get_mut("items"))
                .and_then(Value::as_array_mut)
        {
            let rows: Vec<Value> = items.iter().map(|it| json!({
                "item_index": it.get("item_index").or_else(|| it.get("index")).cloned().unwrap_or(Value::Null),
                "track_index": it.get("track_index").cloned().unwrap_or(Value::Null),
                "position": it.get("position").cloned().unwrap_or(Value::Null),
                "length": it.get("length").cloned().unwrap_or(Value::Null),
                "volume_db": it.get("volume_db").cloned().unwrap_or(Value::Null),
                "mute": it.get("mute").cloned().unwrap_or(Value::Null),
                "name": it.get("name").cloned().unwrap_or(Value::Null),
                "is_midi": it.get("is_midi").cloned().unwrap_or(Value::Null),
                "guid": it.get("guid").cloned().unwrap_or(Value::Null),
            })).collect();
            *items = rows;
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }
        raw
    }

    #[tool(
        name = "item_get_info",
        description = r#"Get full detail (including lane_index on fixed-lane tracks) and audio source path for ONE media item by global item_index. Use item_get_all to list and discover item indices, or selection_read (action="items") for currently selected items. Read-only."#
    )]
    async fn item_get_info(&self, Parameters(params): Parameters<ItemInfoParams>) -> String {
        self.execute_read_only("item.get_info", json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}))
            .await
    }

    #[tool(description = "List all takes on an item with active and MIDI status. Read-only.")]
    async fn item_take_list(&self, Parameters(params): Parameters<ItemInfoParams>) -> String {
        self.execute_read_only("item.take_list", json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}))
            .await
    }

    #[tool(
        description = "Get all project markers and regions, including numbers, positions, colors and region ends. Read-only."
    )]
    async fn marker_get_all(&self, Parameters(params): Parameters<MarkerListParams>) -> String {
        self.execute_read_only("marker.get_all", json!({"max_results": params.max_results}))
            .await
    }

    #[tool(
        description = "List tempo and time-signature markers with time, measure, beat, BPM and interpolation. Read-only."
    )]
    async fn tempo_list_markers(&self) -> String {
        self.execute_read_only("tempo.list_markers", json!({}))
            .await
    }

    #[tool(
        description = "Add a marker at position (seconds) or bar (bar number as REAPER numbers bars), with optional name and native color. One undoable step."
    )]
    async fn marker_add(&self, Parameters(params): Parameters<MarkerAddParams>) -> String {
        if params.position.is_some() == params.bar.is_some() {
            return command_error("INVALID_PARAMETER", "Give exactly one of position or bar");
        }
        self.execute_mutation(
            "marker.add",
            json!({
                "position": params.position,
                "bar": params.bar,
                "name": params.name,
                "color": params.color,
            }),
            "marker_add",
        )
        .await
    }

    #[tool(
        description = "Add a region by start/end seconds or start_bar/end_bar (inclusive end bar), with optional name and native color. One undoable step."
    )]
    async fn marker_add_region(
        &self,
        Parameters(params): Parameters<MarkerAddRegionParams>,
    ) -> String {
        self.execute_mutation(
            "marker.add_region",
            json!({
                "start": params.start,
                "end": params.end,
                "start_bar": params.start_bar,
                "end_bar": params.end_bar,
                "name": params.name,
                "color": params.color,
            }),
            "marker_add_region",
        )
        .await
    }

    #[tool(
        description = "Edit a marker or region by marker_index (enumeration index) or marker_number (persistent id): position/bounds, name and/or color. Also covers renaming markers and regions. One undoable step."
    )]
    async fn marker_edit(&self, Parameters(params): Parameters<MarkerEditParams>) -> String {
        self.execute_mutation(
            "marker.edit",
            json!({
                "marker_index": params.marker_index,
                "marker_number": params.marker_number,
                "is_region": params.is_region,
                "position": params.position,
                "bar": params.bar,
                "start": params.start,
                "end": params.end,
                "start_bar": params.start_bar,
                "end_bar": params.end_bar,
                "name": params.name,
                "color": params.color,
            }),
            "marker_edit",
        )
        .await
    }

    #[tool(
        description = "Delete a marker or region by marker_index or marker_number. Optional is_region guards against deleting the wrong kind. One undoable step."
    )]
    async fn marker_delete(&self, Parameters(params): Parameters<MarkerTargetParams>) -> String {
        self.execute_mutation(
            "marker.delete",
            json!({
                "marker_index": params.marker_index,
                "marker_number": params.marker_number,
                "is_region": params.is_region,
            }),
            "marker_delete",
        )
        .await
    }

    #[tool(
        description = "Move the edit cursor to a marker or region start by marker_index (enumeration index) or marker_number. Supports dry_run without moving the cursor."
    )]
    async fn marker_go_to(&self, Parameters(params): Parameters<MarkerGoToParams>) -> String {
        self.execute_mutation(
            "marker.go_to",
            json!({
                "marker_index": params.marker_index,
                "marker_number": params.marker_number,
                "is_region": params.is_region,
                "dry_run": params.dry_run,
            }),
            "marker_go_to",
        )
        .await
    }

    #[tool(
        description = r#"Atomically apply a batch of marker/region add, edit and delete entries in one undo step. Every entry is validated before any write; edits/adds run before deletes so indices cannot shift under deletes. Supports dry_run: true (same validation, returns `entries` preview list with action, resolved position/end time, name and before/after objects without writing). Live run returns applied counts and full post-edit `markers` list. Prefer this over individual marker_add/marker_edit/marker_delete or bridge_batch_execute for multi-marker changes."#
    )]
    async fn marker_batch_apply(
        &self,
        Parameters(params): Parameters<MarkersApplyParams>,
    ) -> String {
        if params.entries.is_empty() {
            return command_error("INVALID_PARAMETER", "entries must be non-empty");
        }
        self.execute_mutation(
            "markers.apply",
            json!({"entries": params.entries, "dry_run": params.dry_run}),
            "markers_apply",
        )
        .await
    }

    #[tool(
        description = "Add or update a tempo and/or time-signature marker by seconds position or bar. Supports time_sig_num/denom, linear ramp flag, one-step ramp_to_bpm/ramp_to_bar, and keep_audio_in_place. One undoable step."
    )]
    async fn tempo_add_marker(
        &self,
        Parameters(params): Parameters<TempoAddMarkerParams>,
    ) -> String {
        if params.position.is_some() == params.bar.is_some() {
            return command_error("INVALID_PARAMETER", "Give exactly one of position or bar");
        }
        self.execute_mutation(
            "tempo.add_marker",
            json!({
                "position": params.position,
                "bar": params.bar,
                "bpm": params.bpm,
                "time_sig_num": params.time_sig_num,
                "time_sig_denom": params.time_sig_denom,
                "linear": params.linear,
                "keep_audio_in_place": params.keep_audio_in_place,
                "ramp_to_bpm": params.ramp_to_bpm,
                "ramp_to_bar": params.ramp_to_bar,
            }),
            "tempo_add_marker",
        )
        .await
    }

    #[tool(description = "Add or update 1-200 tempo and/or time-signature markers (and BPM ramps) in ONE undo block. Each marker entry takes the same fields as tempo_add_marker (position or bar, bpm, time_sig_num/time_sig_denom, linear, keep_audio_in_place, ramp_to_bpm/ramp_to_bar). Every entry is validated against project state before writing and entries must resolve to distinct times; results report marker_index and success/failure per entry. Supports dry_run.")]
    async fn tempo_batch_apply(&self, Parameters(params): Parameters<TempoBatchApplyParams>) -> String {
        if params.markers.is_empty() || params.markers.len() > 200 {
            return command_error("INVALID_PARAMETER", "markers must contain 1-200 entries");
        }
        self.execute_mutation(
            "tempo.apply_batch",
            json!({"markers": params.markers, "dry_run": params.dry_run}),
            "tempo_batch_apply",
        )
        .await
    }

    #[tool(
        description = "Edit an existing tempo marker by marker_index: only provided fields change (bpm, time signature, position/bar, linear flag). Supports keep_audio_in_place. One undoable step."
    )]
    async fn tempo_edit_marker(
        &self,
        Parameters(params): Parameters<TempoEditMarkerParams>,
    ) -> String {
        self.execute_mutation(
            "tempo.edit_marker",
            json!({
                "marker_index": params.marker_index,
                "bpm": params.bpm,
                "time_sig_num": params.time_sig_num,
                "time_sig_denom": params.time_sig_denom,
                "position": params.position,
                "bar": params.bar,
                "linear": params.linear,
                "keep_audio_in_place": params.keep_audio_in_place,
            }),
            "tempo_edit_marker",
        )
        .await
    }

    #[tool(
        description = "Delete a tempo marker by marker_index (from tempo_list_markers). Optional keep_audio_in_place keeps audio items in place. One undoable step."
    )]
    async fn tempo_delete_marker(
        &self,
        Parameters(params): Parameters<TempoDeleteMarkerParams>,
    ) -> String {
        self.execute_mutation(
            "tempo.delete_marker",
            json!({
                "marker_index": params.marker_index,
                "keep_audio_in_place": params.keep_audio_in_place,
            }),
            "tempo_delete_marker",
        )
        .await
    }

    #[tool(
        description = "Delete all tempo and time-signature markers in one undoable step. Supports dry_run."
    )]
    async fn tempo_clear_all(&self, Parameters(params): Parameters<TempoClearAllParams>) -> String {
        self.execute_mutation(
            "tempo.clear_all",
            json!({"dry_run": params.dry_run}),
            "tempo_clear_all",
        )
        .await
    }

    #[tool(
        description = "Convert seconds to bar/beat or bar (with optional beat) to seconds through the project tempo and time-signature map. Read-only."
    )]
    async fn tempo_convert_position(
        &self,
        Parameters(params): Parameters<TempoConvertPositionParams>,
    ) -> String {
        self.execute_read_only(
            "tempo.convert_position",
            json!({
                "seconds": params.seconds,
                "bar": params.bar,
                "beat": params.beat,
            }),
        )
        .await
    }

    #[tool(
        name = "fx_get_chain",
        description = r#"List insert FX plugins on a track's FX chain with names, enabled state, presets, parameter counts and instrument index (track_index=-1 for master). For FX attached to a media item's take use take_fx_get_list. Read-only."#
    )]
    async fn fx_get_chain(&self, Parameters(params): Parameters<FxTrackParams>) -> String {
        self.execute_read_only("fx.get_chain", json!({"track_index": params.track_index}))
            .await
    }

    #[tool(
        description = r#"Read FX params — filter with name_contains (e.g. {"track_index":0,"fx_index":0,"name_contains":"Threshold"}), param_indices or min_index/max_index instead of all=true on huge synths. compact=true returns {fields,rows}; raw=true adds raw_param_value. Default page 64 (total_matched, next_offset, has_more); `value` display, `normalized_value` 0..1. Read-only."#
    )]
    async fn fx_get_params(&self, Parameters(params): Parameters<FxParamsParams>) -> String {
        if params.offset.is_some_and(|v| v < 0)
            || params.min_index.is_some_and(|v| v < 0)
            || params.max_index.is_some_and(|v| v < 0)
            || params.param.is_some_and(|v| v < 0)
            || params.param_indices.as_ref().is_some_and(|list| list.iter().any(|&v| v < 0))
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "offset, param, min_index, max_index and param_indices values must be >= 0",
            );
        }
        if let (Some(lo), Some(hi)) = (params.min_index, params.max_index)
            && hi < lo
        {
            return command_error("VALUE_OUT_OF_RANGE", "max_index must be >= min_index");
        }
        let all_params = params.all || params.max_results == 0;
        if !all_params && (params.max_results < 1 || params.max_results > 2000) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "max_results must be between 1 and 2000 (or pass 0 / all=true for all parameters)",
            );
        }
        let compact = params.compact.unwrap_or(false);
        let include_raw = params.raw.unwrap_or(false);
        let raw = self
            .execute_read_only(
                "fx.get_params",
                json!({
                    "track_index": params.track_index,
                    "fx_index": params.fx_index,
                    "max_results": if all_params { Value::Null } else { json!(params.max_results) },
                    "all": all_params,
                    "param_indices": params.param_indices,
                    "param": params.param,
                    "name_contains": params.name_contains,
                    "offset": params.offset,
                    "min_index": params.min_index,
                    "max_index": params.max_index,
                }),
            )
            .await;
        let Ok(mut payload) = serde_json::from_str::<Value>(&raw) else {
            return raw;
        };
        if payload.get("success").and_then(Value::as_bool) != Some(true) {
            return raw;
        }
        let Some(d) = payload.get_mut("data").and_then(Value::as_object_mut) else {
            return raw;
        };
        if compact {
            let params_arr = d
                .get("params")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut fields: Vec<Value> =
                vec![json!("index"), json!("name"), json!("normalized_value")];
            if include_raw {
                fields.push(json!("raw_param_value"));
            }
            let mut rows: Vec<Value> = Vec::with_capacity(params_arr.len());
            for p in &params_arr {
                let mut row = vec![
                    p.get("index").cloned().unwrap_or(Value::Null),
                    p.get("name").cloned().unwrap_or(Value::Null),
                    p.get("normalized_value").cloned().unwrap_or(Value::Null),
                ];
                if include_raw {
                    row.push(p.get("raw_param_value").cloned().unwrap_or(Value::Null));
                }
                rows.push(Value::Array(row));
            }
            let first = params_arr.first();
            let pmin = num_or_int(first.and_then(|x| x.get("param_min")), 0.0);
            let pmax = num_or_int(first.and_then(|x| x.get("param_max")), 1.0);
            let total = d
                .get("total_matched")
                .and_then(Value::as_i64)
                .unwrap_or(rows.len() as i64);
            let returned = rows.len();
            d.insert("fields".into(), Value::Array(fields));
            d.insert("rows".into(), Value::Array(rows));
            d.insert("param_min".into(), pmin);
            d.insert("param_max".into(), pmax);
            d.insert("total".into(), json!(total));
            d.insert("returned".into(), json!(returned));
            if !d.contains_key("offset") {
                d.insert("offset".into(), json!(params.offset.unwrap_or(0)));
            }
            d.remove("params");
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }
        if let Some(params_arr) = d.get_mut("params").and_then(Value::as_array_mut) {
            for item in params_arr.iter_mut() {
                let Some(obj) = item.as_object_mut() else {
                    continue;
                };
                if obj.get("display").is_some() && obj.get("display") == obj.get("value") {
                    obj.remove("display");
                }
                if !include_raw {
                    obj.remove("raw_param_value");
                }
            }
        }
        serde_json::to_string_pretty(&payload).unwrap_or(raw)
    }

    #[tool(
        description = "Get the current FX preset name, index and total preset count. Read-only."
    )]
    async fn fx_get_preset(&self, Parameters(params): Parameters<FxIndexParams>) -> String {
        self.execute_read_only(
            "fx.get_preset",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
        )
        .await
    }

    #[tool(
        description = "Remove FX from one or more chains in a single undoable batch. Entries is a native array (preferred) or JSON string with track_index and exactly one selector: all=true, fx_index or fx_indices. Protects the VSTi instrument slot by default (set include_instrument=true to remove it) and returns removed_names/removed_fx plus skipped_instruments."
    )]
    async fn fx_remove_batch(&self, Parameters(params): Parameters<FxRemoveBatchParams>) -> String {
        let entries = match host::normalize_fx_remove_entries(&params.entries) {
            Ok(entries) => entries,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        self.execute_mutation(
            "fx.remove_batch",
            json!({"entries": entries, "include_instrument": params.include_instrument}),
            "fx_remove_batch",
        )
        .await
    }

    #[tool(description = "Add one FX (fx_name) or several FX in order (fx_names) to multiple tracks (-1 master allowed) in one named undo step. Optionally applies and verifies preset_name and sets enabled state on every added FX. All tracks validated before any add; returns actual new fx_index per added FX plus per-track added/errors lists. Prefer over repeated fx_add or bridge_batch_execute.")]
    async fn fx_batch_add(&self, Parameters(params): Parameters<FxBatchAddParams>) -> String {
        if params.track_indices.is_empty() || params.track_indices.len() > 100 {
            return command_error("INVALID_PARAMETER", "track_indices must contain 1-100 indices");
        }
        if params.fx_name.is_some() == params.fx_names.is_some() {
            return command_error("INVALID_PARAMETER", "Give exactly one of fx_name or fx_names");
        }
        self.execute_mutation(
            "fx.batch_add",
            json!({
                "track_indices": params.track_indices,
                "fx_name": params.fx_name,
                "fx_names": params.fx_names,
                "preset_name": params.preset_name,
                "enabled": params.enabled,
                "continue_on_error": params.continue_on_error,
                "dry_run": params.dry_run,
            }),
            "fx_batch_add",
        )
        .await
    }

    #[tool(description = "Enable or bypass FX on many tracks at once in one named undo step. Target via targets=[{track_index, fx_index}], or track_indices + fx_index (slot on each track), or track_indices + fx_name (case-insensitive name substring matched per track; -1 allowed for master). All targets resolved and validated before any write; returns verified enabled readback per FX.")]
    async fn fx_batch_set_enabled(&self, Parameters(params): Parameters<FxBatchSetEnabledParams>) -> String {
        self.execute_mutation(
            "fx.batch_set_enabled",
            json!({
                "targets": params.targets,
                "track_indices": params.track_indices,
                "fx_index": params.fx_index,
                "fx_name": params.fx_name,
                "enabled": params.enabled,
                "dry_run": params.dry_run,
            }),
            "fx_batch_set_enabled",
        )
        .await
    }

    #[tool(description = "Apply a preset to FX across multiple tracks in one named undo step, with preset readback verification per FX. Target via targets=[{track_index, fx_index}], or track_indices + fx_index, or track_indices + fx_name substring. All targets validated before applying; continue_on_error defaults to true. Disambiguation: if fx_name matches multiple plugins and intent is ambiguous, do not assume first match — list candidates and confirm exact track_index/fx_index (or use targets) with the user.")]
    async fn fx_batch_set_preset(&self, Parameters(params): Parameters<FxBatchSetPresetParams>) -> String {
        if params.preset_name.is_empty() {
            return command_error("INVALID_PARAMETER", "preset_name must be non-empty");
        }
        self.execute_mutation(
            "fx.batch_set_preset",
            json!({
                "targets": params.targets,
                "track_indices": params.track_indices,
                "fx_index": params.fx_index,
                "fx_name": params.fx_name,
                "preset_name": params.preset_name,
                "include_params": params.include_params,
                "continue_on_error": params.continue_on_error,
                "dry_run": params.dry_run,
            }),
            "fx_batch_set_preset",
        )
        .await
    }

    #[tool(
        description = "Calibrate FX parameter ranges, units and curves with an on-demand scan. Every changed value is restored; results are cached by plugin name. Supports dry-run without touching parameters."
    )]
    async fn fx_scan_params(&self, Parameters(params): Parameters<FxScanParams>) -> String {
        self.execute_bridge_with_timeout(
            "fx.scan_params",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "max_params": 200, "dry_run": params.dry_run}),
            Some("MCP: fx_scan_params".into()),
            Duration::from_secs(300),
        )
        .await
    }

    #[tool(description = "Enable an FX plugin in one undoable operation.")]
    async fn fx_enable(&self, Parameters(params): Parameters<FxIndexParams>) -> String {
        self.execute_mutation(
            "fx.enable",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
            "fx_enable",
        )
        .await
    }

    #[tool(description = "Bypass an FX plugin in one undoable operation. Note: if the plugin's Bypass parameter envelope is active (ACT 1), automation overrides TrackFX_SetEnabled during render — deactivate that envelope first (envelope_arm active=false or fx_envelope_delete) to render an FX-off reference.")]
    async fn fx_disable(&self, Parameters(params): Parameters<FxIndexParams>) -> String {
        self.execute_mutation(
            "fx.disable",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
            "fx_disable",
        )
        .await
    }

    #[tool(description = "Open an FX plugin UI window without changing project content.")]
    async fn fx_show_ui(&self, Parameters(params): Parameters<FxIndexParams>) -> String {
        self.execute_mutation(
            "fx.show_ui",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
            "fx_show_ui",
        )
        .await
    }

    #[tool(
        description = "Load an exactly named FX preset and verify it became active. Optionally include the full parameter list."
    )]
    async fn fx_set_preset(&self, Parameters(params): Parameters<FxSetPresetParams>) -> String {
        if params.preset_name.is_empty() {
            return command_error("MISSING_PARAMETER", "preset_name cannot be empty");
        }
        self.execute_mutation(
            "fx.set_preset",
            json!({
                "track_index": params.track_index,
                "fx_index": params.fx_index,
                "preset_name": params.preset_name,
                "include_params": params.include_params,
            }),
            "fx_set_preset",
        )
        .await
    }

    #[tool(description = "Navigate to the next (1) or previous (-1) FX preset.")]
    async fn fx_navigate_preset(
        &self,
        Parameters(params): Parameters<FxNavigatePresetParams>,
    ) -> String {
        if ![-1, 1].contains(&params.direction) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "Direction must be 1 (next) or -1 (previous)",
            );
        }
        self.execute_mutation(
            "fx.navigate_preset",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "direction": params.direction}),
            "fx_navigate_preset",
        )
        .await
    }

    #[tool(description = "Move an FX plugin to another existing chain position.")]
    async fn fx_move(&self, Parameters(params): Parameters<FxMoveParams>) -> String {
        self.execute_mutation(
            "fx.move",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "new_index": params.new_index}),
            "fx_move",
        )
        .await
    }

    #[tool(description = "Rename an FX instance display label without replacing the plugin.")]
    async fn fx_rename(&self, Parameters(params): Parameters<FxRenameParams>) -> String {
        if params.new_name.is_empty() || params.new_name.chars().count() > 1000 {
            return command_error(
                "INVALID_PARAMETER",
                "new_name must be non-empty and at most 1000 characters",
            );
        }
        self.execute_mutation(
            "fx.rename",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "new_name": params.new_name}),
            "fx_rename",
        )
        .await
    }

    #[tool(
        description = "Find the instrument on a track and return its preset and lightweight parameter list. Read-only."
    )]
    async fn fx_get_instrument(&self, Parameters(params): Parameters<FxTrackParams>) -> String {
        self.execute_read_only(
            "fx.get_instrument",
            json!({"track_index": params.track_index}),
        )
        .await
    }

    #[tool(
        description = "Inspect FX audio input and output pin mappings as channel lists and raw 32-bit masks. Read-only."
    )]
    async fn fx_get_pin_mappings(&self, Parameters(params): Parameters<FxIndexParams>) -> String {
        self.execute_read_only(
            "fx.get_pin_mappings",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
        )
        .await
    }

    #[tool(
        description = "Get MIDI notes (channel, pitch, velocity, project seconds start/end/duration, item-relative start_beats/end_beats/duration_beats for time_unit='beats' round-trip, selection, mute, 0-based `index`) plus `revision_hash` (take content hash). Pass `revision_hash` as `expected_revision_hash` to midi_set_note/midi_delete_note to reject stale note_index edits with STALE_MIDI_REVISION. Read-only."
    )]
    async fn midi_get_notes(&self, Parameters(params): Parameters<MidiNotesParams>) -> String {
        self.execute_read_only(
            "midi.get_notes",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "max_results": params.max_results, "selected_only": params.selected_only}),
        )
        .await
    }

    #[tool(description = "Count MIDI notes, CC and text/sysex events in an item. Read-only.")]
    async fn midi_count_events(&self, Parameters(params): Parameters<ItemInfoParams>) -> String {
        self.execute_read_only(
            "midi.count_events",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}),
        )
        .await
    }

    #[tool(description = "Get the standard MIDI note-name to pitch-number reference. Read-only.")]
    async fn midi_get_note_names(&self) -> String {
        self.execute_read_only("midi.get_note_names", json!({}))
            .await
    }

    #[tool(description = "List program names exposed by a numbered track's instrument. Read-only.")]
    async fn midi_list_programs(&self, Parameters(params): Parameters<TrackInfoParams>) -> String {
        self.execute_read_only(
            "midi.list_programs",
            json!({"track_index": params.track_index}),
        )
        .await
    }

    #[tool(
        description = "Get sends (and receives) with gain, pan, mute, MIDI channels, send mode and audio channel pairs. compact=true returns flat send rows {src_track, send_index, dest_track, volume_db, pan, mute, src_chan, dst_chan} (ints src_chan/dst_chan instead of nested audio objects). Batch: pass track_indices=[...] (up to 200, instead of track_index) to fetch sends for many tracks in ONE MCP call — returns data.tracks array grouped by track_index in requested order (plus data.errors for per-track failures). Universal fields/exclude_fields projection also supported. Read-only."
    )]
    async fn send_get_all(&self, Parameters(params): Parameters<SendGetAllParams>) -> String {
        let compact = params.compact.unwrap_or(false);
        let indices: Vec<i64> = match (&params.track_index, &params.track_indices) {
            (Some(_), Some(list)) if !list.is_empty() => {
                return command_error(
                    "INVALID_PARAMETER",
                    "Give either track_index or track_indices, not both",
                );
            }
            (_, Some(list)) => {
                if list.is_empty() || list.len() > 200 {
                    return command_error(
                        "INVALID_PARAMETER",
                        "track_indices must contain 1..200 indices",
                    );
                }
                if list.iter().any(|&i| i < 0) {
                    return command_error(
                        "VALUE_OUT_OF_RANGE",
                        "track_indices values must be >= 0",
                    );
                }
                list.clone()
            }
            (Some(ti), None) => {
                if *ti < 0 {
                    return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= 0");
                }
                vec![*ti]
            }
            (None, None) => {
                return command_error(
                    "INVALID_PARAMETER",
                    "Provide track_index (single track) or track_indices (batch array)",
                );
            }
        };

        if params.track_indices.is_none() {
            let ti = indices[0];
            let raw = self
                .execute_read_only("send.get_all", json!({"track_index": ti}))
                .await;
            if !compact {
                return raw;
            }
            if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
                && payload.get("success").and_then(Value::as_bool) == Some(true)
                && let Some(d) = payload.get_mut("data")
            {
                let cd = compact_send_data(ti, d, true);
                *d = cd;
                return serde_json::to_string_pretty(&payload).unwrap_or(raw);
            }
            return raw;
        }

        let futs: Vec<_> = indices
            .iter()
            .map(|ti| self.execute_read_only("send.get_all", json!({"track_index": ti})))
            .collect();
        let results = futures::future::join_all(futs).await;
        let mut tracks: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        for (ti, raw) in indices.iter().zip(results.into_iter()) {
            let parsed = serde_json::from_str::<Value>(&raw).unwrap_or_else(
                |e| json!({"success": false, "error": {"message": format!("parse error: {e}")}}),
            );
            if parsed.get("success").and_then(Value::as_bool) == Some(true) {
                let d = parsed.get("data").cloned().unwrap_or(json!({}));
                let mut row = compact_send_data(*ti, &d, compact)
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                row.insert("track_index".into(), json!(ti));
                tracks.push(Value::Object(row));
            } else {
                errors.push(json!({"track_index": ti, "error": parsed.get("error").cloned().unwrap_or(json!({"message": raw}))}));
            }
        }
        if tracks.is_empty() {
            return serde_json::to_string_pretty(&json!({
                "success": false,
                "error": {"code": "SEND_GET_ALL_FAILED", "message": "send.get_all failed for every requested track_index", "retryable": false, "errors": errors},
            }))
            .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
        }
        let track_count = tracks.len();
        let mut data = json!({
            "tracks": tracks,
            "track_count": track_count,
            "requested_tracks": indices.len(),
        });
        if !errors.is_empty()
            && let Some(obj) = data.as_object_mut()
        {
            obj.insert("errors".into(), Value::Array(errors));
        }
        serde_json::to_string_pretty(
            &json!({"success": true, "engine": "lua_or_eel2", "data": data}),
        )
        .unwrap_or_else(|_| r#"{"success":false}"#.to_string())
    }

    #[tool(description = "Get the project-wide send and receive routing diagram. Each send entry includes volume_db, mute, pan, send_mode (post_fader / pre_fader_post_fx / pre_fader_pre_fx / post_fx_only), send_mode_raw, src_chan (I_SRCCHAN) and dest_chan (I_DSTCHAN) for direct round-trip into send_edit. Read-only.")]
    async fn send_get_routing_diagram(&self) -> String {
        self.execute_read_only("send.get_routing_diagram", json!({}))
            .await
    }

    #[tool(
        description = "Create send between tracks. To create a MIDI-only send to a multi-timbral VSTi track, pass midi_source_channel and midi_dest_channel (0=all, 1-16). Audio on the send can be muted separately via send_edit (mute=true)."
    )]
    async fn send_create(&self, Parameters(params): Parameters<SendCreateParams>) -> String {
        if params.source_track < 0 || params.dest_track < 0 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "source_track and dest_track must be >= 0",
            );
        }
        match (params.midi_source_channel, params.midi_dest_channel) {
            (None, None) => {}
            (Some(source), Some(dest))
                if (0..=31).contains(&source) && (0..=31).contains(&dest) => {}
            (Some(_), Some(_)) => {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    "midi_source_channel and midi_dest_channel must be integers 0-31 (0=all, 1-16=specific)",
                );
            }
            _ => {
                return command_error(
                    "INVALID_PARAMETER",
                    "midi_source_channel and midi_dest_channel must be provided together",
                );
            }
        }
        self.execute_mutation(
            "send.create",
            json!({
                "source_track": params.source_track,
                "dest_track": params.dest_track,
                "midi_source_channel": params.midi_source_channel,
                "midi_dest_channel": params.midi_dest_channel,
            }),
            "send_create",
        )
        .await
    }

    #[tool(description = "Remove a send.")]
    async fn send_remove(&self, Parameters(params): Parameters<SendIndexParams>) -> String {
        if params.track_index < 0 || params.send_index < 0 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index and send_index must be >= 0",
            );
        }
        self.execute_mutation(
            "send.remove",
            json!({"track_index": params.track_index, "send_index": params.send_index}),
            "send_remove",
        )
        .await
    }

    #[tool(
        description = "Read track or FX-parameter automation points with scaling conversion, shape, tension and selection. If the envelope does not exist yet returns success with {envelope_exists: false, active: false, points: [], count: 0, total_points: 0} (never creates anything — there is no `create` parameter on this read-only tool). To create automation use fx_envelope_set_points or envelope_batch_apply (create defaults true). To evaluate curve values at arbitrary timestamps in this same PT domain without reading all points use envelope_evaluate (NOT raw Lua Envelope_Evaluate which returns scaled numbers). Read-only."
    )]
    async fn envelope_get_points(
        &self,
        Parameters(params): Parameters<EnvelopePointsParams>,
    ) -> String {
        self.execute_read_only(
            "envelope.get_points",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
                "max_results": params.max_results,
            }),
        )
        .await
    }

    #[tool(
        description = "Evaluate a track envelope (e.g. Volume, Pan, Width) or FX parameter envelope at `times` (array of 1..5000 project seconds, or single `time`) WITHOUT moving edit cursor, transport seek or rendering. Read-only; never creates a missing envelope (`envelope_exists: false` returned if absent). IMPORTANT: output `value` is in the EXACT same domain as `envelope_get_points` and `envelope_batch_apply` (PT = linear amplitude for Volume, e.g. 0.9694 = -0.27 dB, plus `value_db` per point on Volume), NOT the scaled value raw Lua `reaper.Envelope_Evaluate`/`GetEnvelopePoint` returns on scaling_mode=1 Volume envelopes (e.g. 663.17 vs 0.8414). Top-level `scaling_mode` and `envelope_active` included. Prefer this over raw Lua Envelope_Evaluate to verify track automation."
    )]
    async fn envelope_evaluate(&self, Parameters(params): Parameters<EnvelopeEvaluateParams>) -> String {
        if params.track_index < -1 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1 (-1 = master)");
        }
        if (params.fx_index >= 0) != (params.param_index >= 0) {
            return command_error(
                "INVALID_PARAMETER",
                "fx_index and param_index must both be >= 0 (FX envelope) or both -1 (track envelope)",
            );
        }
        if params.times.is_none() && params.time.is_none() {
            return command_error("INVALID_PARAMETER", "Provide times array or single time");
        }
        if let Some(t) = params.time
            && (!t.is_finite() || t < 0.0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "time must be finite and >= 0");
        }
        if let Some(arr) = params.times.as_ref().and_then(Value::as_array) {
            if arr.is_empty() || arr.len() > 5000 {
                return command_error("VALUE_OUT_OF_RANGE", "times must contain 1..5000 timestamps");
            }
            for (i, v) in arr.iter().enumerate() {
                let Some(n) = v.as_f64() else {
                    return command_error("INVALID_PARAMETER", format!("times[{i}] must be a number"));
                };
                if !n.is_finite() || n < 0.0 {
                    return command_error("VALUE_OUT_OF_RANGE", format!("times[{i}] must be finite and >= 0"));
                }
            }
        }
        self.execute_read_only(
            "envelope.evaluate",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
                "times": params.times,
                "time": params.time,
            }),
        )
        .await
    }

    #[tool(
        description = "Get envelope metadata and state (active, visible, armed, point_count, scaling_mode) for a track envelope or FX parameter envelope. Read-only; does not create missing envelopes."
    )]
    async fn envelope_get(&self, Parameters(params): Parameters<EnvelopeGetParams>) -> String {
        self.execute_read_only(
            "envelope.get",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
            }),
        )
        .await
    }

    #[tool(
        description = "Add automation points in one undoable operation to a track envelope or FX parameter envelope, creating the envelope by default. UNITS: for FX envelopes `value` is written DIRECTLY as native raw envelope PT (TrackFX_GetParam domain — e.g. ReaComp Wet raw 1.0 = 0 dB, ReaEQ Gain raw PT 0.25 = 0 dB at norm 0.5), NOT display dB; use fx_envelope_set_points for display-unit dB/Hz/ms values (it also accepts per-point pt_value for direct raw PT). By default sets envelope ACTIVE (active=true default; pass active=false to keep deactivated) and returns `envelope_active` readback plus `envelope` state. Points validated before any write."
    )]
    async fn envelope_add_points(
        &self,
        Parameters(params): Parameters<EnvelopeAddPointsParams>,
    ) -> String {
        if params.points.is_empty() {
            return command_error("INVALID_PARAMETER", "points must be non-empty");
        }
        self.execute_mutation(
            "envelope.add_points",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
                "points": params.points,
                "create": params.create,
                "active": params.active,
            }),
            "envelope_add_points",
        )
        .await
    }

    #[tool(description = "Delete one envelope point by point_index in one undoable operation.")]
    async fn envelope_delete_point(
        &self,
        Parameters(params): Parameters<EnvelopeDeletePointParams>,
    ) -> String {
        if params.point_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "point_index must be >= 0");
        }
        self.execute_mutation(
            "envelope.delete_point",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
                "point_index": params.point_index,
            }),
            "envelope_delete_point",
        )
        .await
    }

    #[tool(
        description = "Clear all envelope points, or points in [start_time, end_time], in one undoable operation with readback of remaining points."
    )]
    async fn envelope_clear(&self, Parameters(params): Parameters<EnvelopeClearParams>) -> String {
        if params.start_time.is_some() != params.end_time.is_some() {
            return command_error(
                "INVALID_PARAMETER",
                "Give both start_time and end_time for a range clear, or neither",
            );
        }
        self.execute_mutation(
            "envelope.clear",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
                "start_time": params.start_time,
                "end_time": params.end_time,
            }),
            "envelope_clear",
        )
        .await
    }

    #[tool(
        description = "Set envelope arm (arm), active or visible flags via verified state-chunk rewrite in one undoable step. Covers arming track and FX envelopes."
    )]
    async fn envelope_arm(&self, Parameters(params): Parameters<EnvelopeArmParams>) -> String {
        if params.arm.is_none() && params.active.is_none() && params.visible.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "Give at least one of arm, active or visible",
            );
        }
        self.execute_mutation(
            "envelope.arm",
            json!({
                "track_index": params.track_index,
                "envelope_name": params.envelope_name,
                "fx_index": params.fx_index,
                "param_index": params.param_index,
                "arm": params.arm,
                "active": params.active,
                "visible": params.visible,
            }),
            "envelope_arm",
        )
        .await
    }

    #[tool(
        description = r#"Atomically apply automation point writes to one or more envelopes in one named undo step. Declared ranges mean inclusive replacement; no ranges mean append. UNITS: for FX envelopes `points[*].value` is written DIRECTLY as native raw PT (TrackFX_GetParam domain — e.g. ReaComp Wet raw 1.0/0.3 -> Envelope_Evaluate 1.0/0.3), NOT display dB; for display dB/Hz use fx_envelope_set_points. By default sets envelope ACTIVE=true after writing points (top-level `active` or per-write `active` overrides; false leaves ACT 0) and verifies flag readback — returns `envelope_active` per write summary so ACT 0 inert envelopes cannot pass silently (previously ACT 0 stayed 0 and point-only readback missed it). Any failure rolls back all mutated envelopes (including their prior active flags) and creates no undo step. Supports dry_run: true (same validation; returns `writes` preview with active without writing). For a single envelope's simple point add use envelope_add_points or envelope_clear."#
    )]
    async fn envelope_batch_apply(
        &self,
        Parameters(params): Parameters<AutomationApplyParams>,
    ) -> String {
        if params.writes.is_empty() {
            return command_error("INVALID_PARAMETER", "writes must be non-empty");
        }
        self.execute_mutation(
            "automation.apply",
            json!({"writes": params.writes, "active": params.active, "dry_run": params.dry_run}),
            "automation_apply",
        )
        .await
    }

    #[tool(
        description = "Inspect up to 200 chops, classify their durations, and return per-chop and summary statistics. Read-only."
    )]
    async fn analyze_chop_set(&self, Parameters(params): Parameters<ChopAnalysisParams>) -> String {
        self.execute_read_only(
            "analysis.chop_set",
            json!({"item_indices": params.item_indices}),
        )
        .await
    }

    #[tool(
        description = "Analyze MIDI notes on selected tracks within a time range, including pitch, velocity, duration and gaps. Read-only."
    )]
    async fn analyze_score(&self, Parameters(params): Parameters<ScoreAnalysisParams>) -> String {
        let trimmed = params.tracks.trim().trim_matches('"').trim_matches('\'');
        let tracks = if trimmed == "all" {
            "all"
        } else {
            params.tracks.as_str()
        };
        self.execute_read_only(
            "analysis.score",
            json!({
                "tracks": tracks,
                "start_time": params.start_time,
                "end_time": params.end_time,
            }),
        )
        .await
    }

    #[tool(
        description = "List installed FX with ranked category picks. Default (no category) returns compact best_<category> for all 9 categories, user_overrides, suite, racks_detected and installed_fx_count (all_installed array omitted by default; pass full_list=true for full list or include_all_installed=true for 150-capped list). With category=... returns compact {category, best, available, user_override}. all_installed is FX-only by default (VSTi/VST3i/DXi instruments excluded unless include_instruments=true). Parameter name is `category` (not `filter`); unknown fields are rejected on both reaper_tool_call and direct tools/call. Read-only."
    )]
    async fn fx_list_installed(&self, Parameters(params): Parameters<FxInventoryParams>) -> String {
        self.execute_read_only(
            "fx.list_installed",
            json!({
                "category": params.category,
                "full_list": params.full_list,
                "include_all_installed": params.include_all_installed,
                "include_instruments": params.include_instruments,
                "user_overrides": host::load_fx_preferences(),
            }),
        )
        .await
    }

    #[tool(
        description = "List up to 300 .lua/.eel ReaScripts under REAPER's Scripts folder, optionally filtering relative paths. Read-only."
    )]
    async fn script_list(&self, Parameters(params): Parameters<ScriptListParams>) -> String {
        self.execute_read_only("script.list", json!({"filter": params.filter}))
            .await
    }

    #[tool(
        name = "track_template_list",
        description = r#"List track templates saved in the MCP server's track template store. Read-only."#
    )]
    async fn track_template_list(&self) -> String {
        let path = match host::ensure_track_template_dir() {
            Ok(path) => path,
            Err(error) => {
                return serde_json::to_string_pretty(&json!({
                    "success": false,
                    "error": {
                        "code": "COMMAND_FAILED",
                        "message": format!("Could not list templates: {error}"),
                        "retryable": false,
                    }
                }))
                .unwrap_or_else(|error| format!(r#"{{"success":false,"error":"{error}"}}"#));
            }
        };
        self.execute_read_only(
            "track.template_list",
            json!({"path": path.to_string_lossy()}),
        )
        .await
    }

    #[tool(
        description = "Select or deselect an item, optionally clearing all other item selections first."
    )]
    async fn item_select(&self, Parameters(params): Parameters<ItemSelectParams>) -> String {
        self.execute_mutation(
            "item.select",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "selected": params.selected, "exclusive": params.exclusive}),
            "item_select",
        )
        .await
    }

    #[tool(description = "Split an item at a non-negative absolute project-time position.")]
    async fn item_split(&self, Parameters(params): Parameters<ItemSplitParams>) -> String {
        self.execute_mutation(
            "item.split",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "position": params.position}),
            "item_split",
        )
        .await
    }

    #[tool(
        description = "Split an item at every detected transient and return chops in playback order."
    )]
    async fn item_split_at_transients(
        &self,
        Parameters(params): Parameters<ItemInfoParams>,
    ) -> String {
        self.execute_mutation(
            "item.split_at_transients",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}),
            "item_split_at_transients",
        )
        .await
    }

    #[tool(
        description = "Split an item at a JSON array of absolute project-time positions in seconds."
    )]
    async fn item_split_at_positions(
        &self,
        Parameters(params): Parameters<ItemSplitPositionsParams>,
    ) -> String {
        self.execute_mutation(
            "item.split_at_positions",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "positions": params.positions}),
            "item_split_at_positions",
        )
        .await
    }

    #[tool(
        description = "Clone an item 1-100 times with independent item/take identities and fixed spacing. Supports optional lane_index (I_FIXEDLANE) on fixed-lane tracks. Returns clones with item_index, guid, position, length and lane_index."
    )]
    async fn item_duplicate(&self, Parameters(params): Parameters<ItemDuplicateParams>) -> String {
        self.execute_mutation(
            "item.duplicate",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "count": params.count, "spacing_sec": params.spacing_sec, "lane_index": params.lane_index}),
            "item_duplicate",
        )
        .await
    }

    #[tool(
        description = "Delete an item by item_index or stable item_guid, taking a best-effort backup first on a non-empty saved project. Note: the backup is written into a `Backups/` subfolder next to the project (`Backups/<project>.mcp-backup-<timestamp>.rpp`, created automatically) so project root stays clean; `backup_path` in the result gives the exact path. Works by `item_guid` on frozen tracks without touching other original freeze items."
    )]
    async fn item_delete(&self, Parameters(params): Parameters<ItemInfoParams>) -> String {
        let backup = self.ensure_backup().await;
        let result = self
            .execute_mutation(
                "item.delete",
                json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}),
                "item_delete",
            )
            .await;
        if let Some(backup) = backup
            && let Ok(mut payload) = serde_json::from_str::<Value>(&result)
            && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
        {
            data.insert("backup".into(), backup);
            return serde_json::to_string_pretty(&payload).unwrap_or(result);
        }
        result
    }

    #[tool(description = "Move an item to a non-negative absolute project-time position (seconds). Optional start_offset (seconds into source media, D_STARTOFFS) slides the source window independently of position. Returns observed post-edit item readback (position, length, source_offset, guid, lane_index, etc.).")]
    async fn item_move(&self, Parameters(params): Parameters<ItemMoveParams>) -> String {
        if params.start_offset.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "start_offset must be finite and >= 0");
        }
        self.execute_mutation(
            "item.move",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "new_position": params.new_position, "start_offset": params.start_offset}),
            "item_move",
        )
        .await
    }

    #[tool(
        description = "Move an item to another numbered track without changing its timeline position."
    )]
    async fn item_move_to_track(
        &self,
        Parameters(params): Parameters<ItemMoveToTrackParams>,
    ) -> String {
        self.execute_mutation(
            "item.move_to_track",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "dest_track_index": params.dest_track_index}),
            "item_move_to_track",
        )
        .await
    }

    #[tool(description = "Set an item's length in seconds (length must be > 0) with optional start_offset (seconds into source media, D_STARTOFFS). Returns observed post-edit item readback (length, position, source_offset, guid, etc.).")]
    async fn item_set_length(&self, Parameters(params): Parameters<ItemLengthParams>) -> String {
        if params.start_offset.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "start_offset must be finite and >= 0");
        }
        self.execute_mutation(
            "item.set_length",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "length": params.length, "start_offset": params.start_offset}),
            "item_set_length",
        )
        .await
    }

    #[tool(description = "Set an item's volume in dB, where 0 dB is unity gain. Returns observed post-edit item readback (volume_db, position, length, guid, source_offset, etc.).")]
    async fn item_set_volume(&self, Parameters(params): Parameters<ItemVolumeParams>) -> String {
        self.execute_mutation(
            "item.set_volume",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "volume_db": params.volume_db}),
            "item_set_volume",
        )
        .await
    }

    #[tool(description = "Mute or unmute an item. Returns observed post-edit item readback (mute, position, length, guid, lane_index, will_play, etc.).")]
    async fn item_set_mute(&self, Parameters(params): Parameters<ItemMuteParams>) -> String {
        self.execute_mutation(
            "item.set_mute",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "mute": params.mute}),
            "item_set_mute",
        )
        .await
    }

    #[tool(description = "Set item fade-in/out from 0 to 60 seconds; -1 leaves a fade unchanged. Returns observed post-edit item readback (fade_in, fade_out, guid, etc.).")]
    async fn item_set_fade(&self, Parameters(params): Parameters<ItemFadeParams>) -> String {
        self.execute_mutation(
            "item.set_fade",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "fade_in": params.fade_in, "fade_out": params.fade_out}),
            "item_set_fade",
        )
        .await
    }

    #[tool(
        description = "Insert an audio or MIDI file on a numbered track at a non-negative position (seconds). Optional lane_index sets I_FIXEDLANE on a fixed-lane track (validated). Returns full item info readback."
    )]
    async fn item_insert_media(
        &self,
        Parameters(params): Parameters<ItemInsertMediaParams>,
    ) -> String {
        let path = match host::safe_path(&params.path) {
            Ok(path) => path,
            Err(error) => return command_error("INVALID_PATH", error),
        };
        self.execute_mutation(
            "item.insert_media",
            json!({"track_index": params.track_index, "path": path.to_string_lossy(), "position": params.position, "lane_index": params.lane_index}),
            "item_insert_media",
        )
        .await
    }

    #[tool(
        description = "Create an empty MIDI item on a numbered track and return its global item index."
    )]
    async fn item_create_midi(
        &self,
        Parameters(params): Parameters<ItemCreateMidiParams>,
    ) -> String {
        if let (Some(p), Some(s)) = (params.position, params.start_seconds)
            && (p - s).abs() > 1e-9
        {
            return command_error("INVALID_PARAMETER", "position and start_seconds must not conflict");
        }
        let pos = params.position.or(params.start_seconds).unwrap_or(0.0);
        self.execute_mutation(
            "item.create_midi",
            json!({"track_index": params.track_index, "position": pos, "length": params.length, "lane_index": params.lane_index}),
            "item_create_midi",
        )
        .await
    }

    #[tool(
        description = r#"Apply up to 200 item edits/moves/duplicates/deletes across the project in one batch undo step. Each entry in `entries` (native array preferred, or legacy JSON string) targets an item by `item_guid`/`guid` (preferred, stable) or positional `item_index` (0-based global, resolved to item pointers up front) and may set position (seconds, project timeline), length (seconds > 0), start_offset (seconds into source media, D_STARTOFFS), volume_db, mute, fade_in/fade_out (seconds), lane_index (0-based I_FIXEDLANE on fixed-lane destination track, validated), move_to_track (0-based track index), or duplicate=true (with optional duplicate_track and spacing_sec). `lane_index` and `start_offset` apply to the edited item after move, or to the created copy when duplicate=true (other edit fields on a duplicate entry still edit the source item as before). Set delete:true to delete (deletes run last in descending item index order; duplicates run after non-delete edits). By default every entry is validated before any write and any invalid entry aborts the whole batch with BATCH_VALIDATION_FAILED (no partial writes); allow_partial=true applies valid entries and returns success=true with partial=true and per-entry errors. Supports dry_run: true: same pre-validation (returns BATCH_VALIDATION_FAILED on invalid entries when allow_partial=false, with preview in error.details) and rich planned-change preview {dry_run, would_apply_count, edits:[{item_guid, item_index, before, after}], moves:[...], duplicates:[...], deletes:[...], errors} without mutating. Live run returns {success, applied, moved, duplicated, clones:[{item_index, guid, track_index, position, lane_index}], errors}. Prefer this over bridge_batch_execute or script_run for multi-item edits."#
    )]
    async fn item_batch_apply(&self, Parameters(params): Parameters<ItemsApplyParams>) -> String {
        let entries = match host::normalize_items_apply_entries(&params.entries) {
            Ok(entries) => entries,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        self.execute_mutation(
            "item.apply_batch",
            json!({"entries": entries, "allow_partial": params.allow_partial, "dry_run": params.dry_run}),
            "items_apply",
        )
        .await
    }

    #[tool(
        description = "Insert one validated MIDI note. time_unit defaults to 'seconds' (absolute project seconds); pass time_unit='beats' for item-relative quarter-note beats matching midi_get_notes start_beats."
    )]
    async fn midi_insert_note(
        &self,
        Parameters(params): Parameters<MidiInsertNoteParams>,
    ) -> String {
        if params
            .time_unit
            .as_deref()
            .is_some_and(|u| u != "seconds" && u != "beats")
        {
            return command_error("INVALID_PARAMETER", "time_unit must be seconds or beats");
        }
        self.execute_mutation(
            "midi.insert_note",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "channel": params.channel,
                "pitch": params.pitch,
                "velocity": params.velocity,
                "start_position": params.start_position,
                "end_position": params.end_position,
                "time_unit": params.time_unit,
            }),
            "midi_insert_note",
        )
        .await
    }

    #[tool(
        description = "Validate and batch-insert MIDI notes (native array preferred, or JSON array string) in one undoable operation."
    )]
    async fn midi_insert_notes_batch(
        &self,
        Parameters(params): Parameters<MidiInsertNotesBatchParams>,
    ) -> String {
        if params
            .time_unit
            .as_deref()
            .is_some_and(|u| u != "seconds" && u != "beats")
        {
            return command_error("INVALID_PARAMETER", "time_unit must be seconds or beats");
        }
        let notes = match host::normalize_midi_notes(&params.notes) {
            Ok(notes) => notes,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        self.execute_mutation(
            "midi.insert_notes_batch",
            json!({"track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "notes": notes, "time_unit": params.time_unit}),
            "midi_insert_notes_batch",
        )
        .await
    }

    #[tool(
        description = "Edit a MIDI note by 0-based positional `note_index` in a MIDI item (identified by `item_guid`/`guid` or `item_index`); each -1 value keeps the corresponding current property. Units: `start_position`/`end_position` are absolute project timeline seconds (not beats and not item-relative — convert with midi_get_notes `start`/`end`); `pitch` 0..127, `velocity` 1..127, `channel` 0..15. Optional `expected_revision_hash` (alias `if_match_revision`) from `midi_get_notes.revision_hash` guards against concurrent piano-roll/script edits: on mismatch returns STALE_MIDI_REVISION ({expected_hash, current_hash} in error and error.details) with zero writes. Returns observed post-edit readback {index, channel, pitch, velocity, start, end, revision_hash} reflecting host state after write and MIDI sort (pass fresh `revision_hash` to chain subsequent note edits)."
    )]
    async fn midi_set_note(&self, Parameters(params): Parameters<MidiSetNoteParams>) -> String {
        self.execute_mutation(
            "midi.set_note",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "note_index": params.note_index,
                "expected_revision_hash": params.expected_revision_hash.as_ref().or(params.if_match_revision.as_ref()),
                "pitch": params.pitch,
                "velocity": params.velocity,
                "start_position": params.start_position,
                "end_position": params.end_position,
                "channel": params.channel,
            }),
            "midi_set_note",
        )
        .await
    }

    #[tool(description = "Delete one MIDI note by its current 0-based positional index (`note_index` from midi_get_notes `notes[].index`; `item_guid` is the item GUID, REAPER notes have no GUID). Supports optional `expected_revision_hash` (alias `if_match_revision`) from `midi_get_notes.revision_hash`: stale hash returns STALE_MIDI_REVISION ({expected_hash, current_hash}) without deleting anything. Returns observed post-delete readback {deleted_index, remaining_notes, deleted:{pitch, velocity, channel, start, end}, revision_hash} — use fresh `revision_hash` before the next positional note edit.")]
    async fn midi_delete_note(
        &self,
        Parameters(params): Parameters<MidiNoteIndexParams>,
    ) -> String {
        self.execute_mutation(
            "midi.delete_note",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "note_index": params.note_index, "expected_revision_hash": params.expected_revision_hash.as_ref().or(params.if_match_revision.as_ref())}),
            "midi_delete_note",
        )
        .await
    }

    #[tool(description = "Select or deselect all notes in a MIDI item.")]
    async fn midi_select_notes(
        &self,
        Parameters(params): Parameters<MidiSelectNotesParams>,
    ) -> String {
        self.execute_mutation(
            "midi.select_notes",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "select_all": params.select_all}),
            "midi_select_notes",
        )
        .await
    }

    #[tool(description = "Delete all notes from a MIDI item in one undoable operation.")]
    async fn midi_delete_all_notes(
        &self,
        Parameters(params): Parameters<ItemInfoParams>,
    ) -> String {
        self.execute_mutation(
            "midi.delete_all_notes",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}),
            "midi_delete_all_notes",
        )
        .await
    }

    #[tool(description = "Insert MIDI Program Change with optional Bank Select MSB/LSB before it.")]
    async fn midi_insert_program_change(
        &self,
        Parameters(params): Parameters<MidiProgramChangeParams>,
    ) -> String {
        self.execute_mutation(
            "midi.insert_program_change",
            json!({
                "track_index": params.track_index,
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "channel": params.channel,
                "program": params.program,
                "position": params.position,
                "bank_msb": params.bank_msb,
                "bank_lsb": params.bank_lsb,
            }),
            "midi_insert_program_change",
        )
        .await
    }

    #[tool(description = "Insert one validated MIDI Control Change event.")]
    async fn midi_insert_cc(&self, Parameters(params): Parameters<MidiInsertCcParams>) -> String {
        self.execute_mutation(
            "midi.insert_cc",
            json!({
                "track_index": params.track_index,
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "channel": params.channel,
                "cc_number": params.cc_number,
                "cc_value": params.cc_value,
                "position": params.position,
            }),
            "midi_insert_cc",
        )
        .await
    }

    #[tool(description = "Sort MIDI notes and CC events by time.")]
    async fn midi_sort(&self, Parameters(params): Parameters<ItemInfoParams>) -> String {
        self.execute_mutation(
            "midi.sort",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref())}),
            "midi_sort",
        )
        .await
    }

    #[tool(description = "Set MIDI item boundaries in non-negative quarter notes.")]
    async fn midi_set_item_extents(
        &self,
        Parameters(params): Parameters<MidiExtentsParams>,
    ) -> String {
        self.execute_mutation(
            "midi.set_item_extents",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "start_qn": params.start_qn, "end_qn": params.end_qn}),
            "midi_set_item_extents",
        )
        .await
    }

    #[tool(
        description = "Quantize every MIDI note start to a positive seconds grid with strength from 0 to 1."
    )]
    async fn midi_quantize(&self, Parameters(params): Parameters<MidiQuantizeParams>) -> String {
        self.execute_mutation(
            "midi.quantize",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "grid_seconds": params.grid_seconds, "strength": params.strength}),
            "midi_quantize",
        )
        .await
    }

    #[tool(description = "Humanize MIDI note timing and velocity with bounded random jitter.")]
    async fn midi_humanize(&self, Parameters(params): Parameters<MidiHumanizeParams>) -> String {
        self.execute_mutation(
            "midi.humanize",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "timing_ms": params.timing_ms, "velocity_amount": params.velocity_amount}),
            "midi_humanize",
        )
        .await
    }

    #[tool(
        description = "Create a new empty REAPER project. Replaces the current project. If project has unsaved changes, pass on_unsaved_changes ('save' or 'discard') or it fails with UNSAVED_CHANGES instead of opening a blocking modal Save dialog."
    )]
    async fn project_new(&self, Parameters(params): Parameters<ProjectNewParams>) -> String {
        if let Err(e) = validate_unsaved_mode(params.on_unsaved_changes.as_deref()) {
            return command_error("INVALID_PARAMETER", e);
        }
        if let Some(blocked) = modal_dialog_block_error() {
            return blocked;
        }
        self.execute_mutation(
            "project.new",
            json!({"on_unsaved_changes": params.on_unsaved_changes}),
            "project_new",
        )
        .await
    }

    #[tool(
        description = "Open an absolute .rpp project path without modal hangs: supports on_unsaved_changes ('save'|'discard'|'cancel'); dirty project with no flag returns UNSAVED_CHANGES, and an already open modal dialog returns REAPER_MODAL_DIALOG_OPEN with its title and buttons. If project_open times out with outcome_unknown: true (heavy projects with Kontakt/Melodyne plugins and peak rebuilding can load ~30 s after timeout), NEVER re-invoke project_open blindly: poll read-only project_get_info (and bridge_get_status) until the target file_path/project name is active and tracks have loaded."
    )]
    async fn project_open(&self, Parameters(params): Parameters<ProjectOpenParams>) -> String {
        if let Err(e) = validate_unsaved_mode(params.on_unsaved_changes.as_deref()) {
            return command_error("INVALID_PARAMETER", e);
        }
        if let Some(blocked) = modal_dialog_block_error() {
            return blocked;
        }
        let path = match host::safe_path(&params.path) {
            Ok(path) => path,
            Err(error) => return command_error("INVALID_PATH", error),
        };
        self.execute_mutation(
            "project.open",
            json!({
                "path": path.to_string_lossy(),
                "on_unsaved_changes": params.on_unsaved_changes,
            }),
            "project_open",
        )
        .await
    }

    #[tool(description = "Save the current REAPER project and return confirmation.")]
    async fn project_save(&self) -> String {
        self.execute_mutation("project.save", json!({}), "project_save")
            .await
    }

    #[tool(
        description = "Save the project to an absolute .rpp path and make it the active project file."
    )]
    async fn project_save_as(&self, Parameters(params): Parameters<ProjectPathParams>) -> String {
        let path = match host::safe_path(&params.path) {
            Ok(path) => path,
            Err(error) => return command_error("INVALID_PATH", error),
        };
        self.execute_mutation(
            "project.save_as",
            json!({"path": path.to_string_lossy()}),
            "project_save_as",
        )
        .await
    }

    #[tool(
        description = "Save a snapshot copy to an absolute .rpp path without changing the active project file."
    )]
    async fn project_backup(&self, Parameters(params): Parameters<ProjectPathParams>) -> String {
        let path = match host::safe_path(&params.path) {
            Ok(path) => path,
            Err(error) => return command_error("INVALID_PATH", error),
        };
        self.execute_mutation(
            "project.backup",
            json!({"path": path.to_string_lossy()}),
            "project_backup",
        )
        .await
    }

    #[tool(
        description = r#"Render master mix to file (wav/mp3/ogg/flac/aiff). Bounds: exact start_time+end_time (RENDER_BOUNDSFLAG=0) or render_bounds (default project). `track_indices` Solo-In-Place isolation (#24); also exclude/solo/mute_tracks. WAV `sample_format` float32/int16/int24 verified per header (`format_matches_requested`); `preserve_dirty: true` restores IsProjectDirty. `async: true` -> job_id for track_job_status; `render_via_cli: true` renders in child `reaper -renderproject` process so live bridge stays free (cancel via track_job_cancel). Returns peak_dbfs, silent, render_wall_seconds, render_speed_ratio, slow_render advisory. Marks project dirty unless preserve_dirty."#
    )]
    async fn render_project(&self, Parameters(params): Parameters<RenderProjectParams>) -> String {
        let path = match host::safe_path(&params.output_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        let tail = params.tail_seconds.unwrap_or(0.0);
        if let Err(error) = check_finite_min(Some(tail), "tail_seconds", 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        if let Err(error) = check_finite_min(params.start_time, "start_time", 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        if let Err(error) = check_finite_min(params.end_time, "end_time", 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        if let Err(error) =
            check_finite_min(params.sound_threshold_db, "sound_threshold_db", -200.0)
        {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        let delay = params.delay_seconds.unwrap_or(0.0);
        if !delay.is_finite() || !(0.0..=300.0).contains(&delay) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "delay_seconds must be a finite number between 0 and 300",
            );
        }
        let format_code = match &params.format {
            Some(fmt) => match host::render_format_code(fmt) {
                Ok(code) => Some(code),
                Err(error) => return command_error("INVALID_FORMAT", error),
            },
            None => None,
        };
        if delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
        }
        if params.track_indices.is_some() && params.exclude_track_indices.is_some() {
            return command_error(
                "INVALID_PARAMETER",
                "Give either track_indices or exclude_track_indices, not both",
            );
        }
        if params.solo_tracks.is_some()
            && (params.track_indices.is_some() || params.exclude_track_indices.is_some())
        {
            return command_error(
                "INVALID_PARAMETER",
                "Give solo_tracks without track_indices or exclude_track_indices",
            );
        }
        for list in [
            params.track_indices.as_ref(),
            params.exclude_track_indices.as_ref(),
            params.solo_tracks.as_ref(),
            params.mute_tracks.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if list.iter().any(|i| *i < 0) {
                return command_error("VALUE_OUT_OF_RANGE", "track indices must be non-negative");
            }
        }
        if params.track_indices.as_ref().is_some_and(|v| v.is_empty()) {
            return command_error("INVALID_PARAMETER", "track_indices must be non-empty");
        }
        if let Some(rb) = &params.render_bounds
            && rb != "project"
            && rb != "time_selection"
        {
            return command_error(
                "INVALID_PARAMETER",
                "render_bounds must be 'project' or 'time_selection'",
            );
        }
        if params.workrender.is_some_and(|w| !(0..=255).contains(&w)) {
            return command_error("VALUE_OUT_OF_RANGE", "workrender must be an integer between 0 and 255");
        }
        if params.render_cfg_base64.is_some() && (params.sample_format.is_some() || params.bit_depth.is_some()) {
            return command_error(
                "INVALID_PARAMETER",
                "render_cfg_base64 is mutually exclusive with sample_format/bit_depth",
            );
        }
        let resolved_sf = match resolve_wav_sample_format(params.sample_format.as_deref(), params.bit_depth) {
            Ok(v) => v,
            Err(e) => return command_error("INVALID_PARAMETER", e),
        };
        let is_wav_target = params.format.as_deref() == Some("wav")
            || (params.format.is_none() && path.to_lowercase().ends_with(".wav"));
        if (resolved_sf.is_some()) && !is_wav_target {
            return command_error(
                "INVALID_PARAMETER",
                "sample_format/bit_depth override requires WAV output (format='wav' or .wav output_path)",
            );
        }
        let render_cfg_b64 = if let Some(cf) = &params.render_cfg_base64 {
            if cf.trim().is_empty() || !cf.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=') {
                return command_error("INVALID_PARAMETER", "render_cfg_base64 must be a non-empty base64 string");
            }
            Some(cf.trim().to_string())
        } else {
            resolved_sf.as_ref().map(|(_, tail, _)| {
                encode_base64_std(&[101, 118, 97, 119, tail[0], tail[1], tail[2]])
            })
        };
        let expected_sf_label = resolved_sf.as_ref().map(|x| x.0.clone());
        let expected_sf_bits = resolved_sf.as_ref().map(|x| x.2);
        let render_args_job = json!({
            "output_path": path.clone(),
            "start_time": params.start_time,
            "end_time": params.end_time,
            "tail_seconds": tail,
            "overwrite": params.overwrite,
            "skip_postprocessing": params.skip_postprocessing,
            "delay_seconds": 0.0,
            "format_code": format_code,
            "sound_threshold_db": params.sound_threshold_db.unwrap_or(-60.0),
            "track_indices": params.track_indices.clone(),
            "exclude_track_indices": params.exclude_track_indices.clone(),
            "solo_tracks": params.solo_tracks.clone(),
            "mute_tracks": params.mute_tracks.clone(),
            "render_bounds": params.render_bounds.clone(),
            "workrender": params.workrender,
            "render_cfg_base64": render_cfg_b64.clone(),
            "sample_format": expected_sf_label.clone(),
            "preserve_dirty": params.preserve_dirty,
        });
        if params.render_via_cli {
            let timeout_s = params.cli_timeout_seconds.unwrap_or(600.0);
            return self
                .execute_render_via_cli(
                    "render.project",
                    render_args_job,
                    params.run_async,
                    timeout_s,
                    params.overwrite,
                    params.fallback_to_bridge.unwrap_or(true),
                    params
                        .slow_render_ratio
                        .filter(|r| r.is_finite() && *r > 0.0),
                    expected_sf_label.clone(),
                    expected_sf_bits,
                    is_wav_target,
                )
                .await;
        }
        if params.run_async {
            let render_args = render_args_job;
            return self
                .execute_bridge_with_timeout(
                    "render.job_start",
                    json!({
                        "kind": "render.project",
                        "job_id": uuid::Uuid::new_v4().simple().to_string(),
                        "include_plan": params.include_plan,
                        "render_args": render_args,
                    }),
                    Some("MCP: render_project".into()),
                    Duration::from_secs(30),
                )
                .await;
        }
        let raw = self
            .execute_bridge_with_timeout(
                "render.project",
                json!({
                    "output_path": path,
                    "start_time": params.start_time,
                    "end_time": params.end_time,
                    "tail_seconds": tail,
                    "overwrite": params.overwrite,
                    "skip_postprocessing": params.skip_postprocessing,
                    "delay_seconds": delay,
                    "format_code": format_code,
                    "sound_threshold_db": params.sound_threshold_db.unwrap_or(-60.0),
                    "track_indices": params.track_indices,
                    "exclude_track_indices": params.exclude_track_indices,
                    "solo_tracks": params.solo_tracks,
                    "mute_tracks": params.mute_tracks,
                    "render_bounds": params.render_bounds,
                    "workrender": params.workrender,
                    "render_cfg_base64": render_cfg_b64,
                    "sample_format": expected_sf_label,
                    "preserve_dirty": params.preserve_dirty,
                }),
                Some("MCP: render_project".into()),
                Duration::from_secs(600),
            )
            .await;
        let enhanced = enhance_render_result_json_with(
            raw,
            params
                .slow_render_ratio
                .filter(|r| r.is_finite() && *r > 0.0),
        );
        if let Some(exp_sf) = expected_sf_label.as_deref()
            && let Ok(mut payload) = serde_json::from_str::<Value>(&enhanced)
            && payload.get("success").and_then(Value::as_bool) == Some(true)
            && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
        {
            apply_format_match_check(data, exp_sf, expected_sf_bits.unwrap_or(0));
            return serde_json::to_string_pretty(&payload).unwrap_or(enhanced);
        }
        enhanced
    }

    #[tool(
        description = r#"Render one stem file per selected track (or all tracks with items by default) into an output folder (data.stems array of {track_index, track_name, file, peak_dbfs, silent, bit_depth, sample_format, missing?} — also returned under alias key data.files for parity with render_project). Includes track FX, volume and pan; optional through_master pass. WAV `sample_format` (`float32` prevents clipping >0 dBFS peaks on stems; int16/int24) or `bit_depth` (32=float32) overrides are applied via RENDER_FORMAT and verified per stem header in `format_matches_requested` + `render_format_effective`; or pass `render_cfg_base64` (mutually exclusive with sample_format/bit_depth). Uses native array track_indices. Bounds: when start_time/end_time are given renders exact [start_time, end_time] (RENDER_BOUNDSFLAG=0). When omitted, `render_bounds` defaults to "project" (0..project length — avoids silently rendering a stale time selection and truncating tail); pass render_bounds="time_selection" to use current REAPER time selection (RENDER_BOUNDSFLAG=1). Response echoes `start_time`, `end_time`, `render_bounds` and `render_bounds_flag` actually rendered, plus measured `render_wall_seconds`, `audio_seconds`, `render_speed_ratio` (x realtime) and `workrender` temporary override. Peaks cross-checked via Rust PCM sample scan (0 dBFS never silent:true). NOTE: active plugin `Bypass` parameter envelope overrides SetEnabled during render — deactivate Bypass envelope first for FX-off reference renders; ReaEQ band-gain PARMENV can be inert in stems (verify with fx_envelope_set_points verify_audio=true). Rendering marks project dirty (`IsProjectDirty=1`) despite full settings restoration (REAPER dirty tracking). render_via_cli: true (with through_master=false) renders stems out-of-process in child `reaper -renderproject` (live bridge free; cli_timeout_seconds / timeout_seconds sets timeout). Supports async: true: returns job_id immediately and runs render on next bridge defer tick, writing jobs/<job_id>.json — poll track_job_status(job_id, wait=true, timeout_seconds=...) (reads disk JSON and Win32 modal state, so it works during modal stem renders; full-length stem renders with heavy VSTs can exceed 60 s)."#
    )]
    async fn render_stems(&self, Parameters(params): Parameters<RenderStemsParams>) -> String {
        let folder = match host::safe_path(&params.output_folder) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        let format_code = match host::render_format_code(&params.format) {
            Ok(code) => code,
            Err(error) => return command_error("INVALID_FORMAT", error),
        };
        if params.render_cfg_base64.is_some() && (params.sample_format.is_some() || params.bit_depth.is_some()) {
            return command_error(
                "INVALID_PARAMETER",
                "render_cfg_base64 is mutually exclusive with sample_format/bit_depth",
            );
        }
        let resolved_sf = match resolve_wav_sample_format(params.sample_format.as_deref(), params.bit_depth) {
            Ok(v) => v,
            Err(e) => return command_error("INVALID_PARAMETER", e),
        };
        if resolved_sf.is_some() && format_code != "evaw" {
            return command_error(
                "INVALID_PARAMETER",
                "sample_format/bit_depth override requires WAV output (format='wav')",
            );
        }
        let render_cfg_b64 = if let Some(cf) = &params.render_cfg_base64 {
            if cf.trim().is_empty() || !cf.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=') {
                return command_error("INVALID_PARAMETER", "render_cfg_base64 must be a non-empty base64 string");
            }
            Some(cf.trim().to_string())
        } else {
            resolved_sf.as_ref().map(|(_, tail, _)| {
                encode_base64_std(&[101, 118, 97, 119, tail[0], tail[1], tail[2]])
            })
        };
        let expected_sf_label = resolved_sf.as_ref().map(|x| x.0.clone());
        let expected_sf_bits = resolved_sf.as_ref().map(|x| x.2);
        if let Err(error) = check_finite_min(params.start_time, "start_time", 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        if let Err(error) = check_finite_min(params.end_time, "end_time", 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        if params.track_indices.as_ref().is_some_and(Vec::is_empty) {
            return command_error(
                "INVALID_PARAMETER",
                "track_indices must be non-empty when provided",
            );
        }
        if let Some(rb) = &params.render_bounds
            && rb != "project"
            && rb != "time_selection"
        {
            return command_error(
                "INVALID_PARAMETER",
                "render_bounds must be 'project' or 'time_selection'",
            );
        }
        if params.workrender.is_some_and(|w| !(0..=255).contains(&w)) {
            return command_error("VALUE_OUT_OF_RANGE", "workrender must be an integer between 0 and 255");
        }
        let render_args_job = json!({
            "output_folder": folder.clone(),
            "track_indices": params.track_indices.clone(),
            "through_master": params.through_master,
            "start_time": params.start_time,
            "end_time": params.end_time,
            "name_pattern": params.name_pattern.clone(),
            "overwrite": params.overwrite,
            "skip_postprocessing": params.skip_postprocessing,
            "format_code": format_code,
            "render_bounds": params.render_bounds.clone(),
            "workrender": params.workrender,
            "render_cfg_base64": render_cfg_b64.clone(),
            "sample_format": expected_sf_label.clone(),
        });
        if params.render_via_cli {
            if params.through_master {
                return command_error(
                    "INVALID_PARAMETER",
                    "render_via_cli on render_stems supports through_master=false (single stems pass); omit render_via_cli or pass through_master=false",
                );
            }
            let timeout_s = params.cli_timeout_seconds.unwrap_or(600.0);
            return self
                .execute_render_via_cli(
                    "render.stems",
                    render_args_job,
                    params.run_async,
                    timeout_s,
                    params.overwrite,
                    params.fallback_to_bridge.unwrap_or(true),
                    params
                        .slow_render_ratio
                        .filter(|r| r.is_finite() && *r > 0.0),
                    expected_sf_label.clone(),
                    expected_sf_bits,
                    true,
                )
                .await;
        }
        if params.run_async {
            let render_args = render_args_job;
            return self
                .execute_bridge_with_timeout(
                    "render.job_start",
                    json!({
                        "kind": "render.stems",
                        "job_id": uuid::Uuid::new_v4().simple().to_string(),
                        "include_plan": params.include_plan,
                        "render_args": render_args,
                    }),
                    Some("MCP: render_stems".into()),
                    Duration::from_secs(30),
                )
                .await;
        }
        let raw = self
            .execute_bridge_with_timeout(
                "render.stems",
                json!({
                    "output_folder": folder,
                    "track_indices": params.track_indices,
                    "through_master": params.through_master,
                    "start_time": params.start_time,
                    "end_time": params.end_time,
                    "name_pattern": params.name_pattern,
                    "overwrite": params.overwrite,
                    "skip_postprocessing": params.skip_postprocessing,
                    "format_code": format_code,
                    "render_bounds": params.render_bounds,
                    "workrender": params.workrender,
                    "render_cfg_base64": render_cfg_b64,
                    "sample_format": expected_sf_label,
                }),
                Some("MCP: render_stems".into()),
                Duration::from_secs(900),
            )
            .await;
        let enhanced = enhance_render_result_json_with(
            raw,
            params
                .slow_render_ratio
                .filter(|r| r.is_finite() && *r > 0.0),
        );
        if let Some(exp_sf) = expected_sf_label.as_deref()
            && let Ok(mut payload) = serde_json::from_str::<Value>(&enhanced)
            && payload.get("success").and_then(Value::as_bool) == Some(true)
            && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
        {
            apply_format_match_check(data, exp_sf, expected_sf_bits.unwrap_or(0));
            return serde_json::to_string_pretty(&payload).unwrap_or(enhanced);
        }
        enhanced
    }

    #[tool(
        name = "render_fx_chain_to_file",
        description = r#"Fast mastering/mixing iteration tool: render ONE existing audio file (a cached pre-master mix or stem group WAV) through a selected FX chain instead of re-rendering 35 live tracks and buses. Copies FX from `source_track_index` (-1 default = master chain, or any track index) or chosen `fx_indices` onto a temporary 1-track item render (temp track, item, master FX bypass changes and render settings are all cleaned up/restored afterwards in all cases, including errors), renders through `render_fx_chain_to_file` logic to `output_path`, and automatically returns LUFS-I (`lufs_i`), true peak (`true_peak_dbtp`), flat-top ratio (`flat_top_ratio`), exact sample `peak_dbfs` and measured render speed telemetry (`render_wall_seconds`, `render_speed_ratio`). Typical use: cache a full mix once via render_project, then iterate master EQ/limiter with render_fx_chain_to_file in seconds instead of minutes. Default `through_master: false` disables master FX during the pass so the copied chain is not applied twice. Supports `start_time`/`end_time` window, `tail_seconds`, `workrender` temporary override, `dry_run: true` preview, and `async: true` background job (poll with track_job_status)."#
    )]
    async fn render_fx_chain_to_file(
        &self,
        Parameters(params): Parameters<RenderFxChainToFileParams>,
    ) -> String {
        let input_path = match host::safe_path(&params.input_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        let output_path = match host::safe_path(&params.output_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        if params.source_track_index.is_some_and(|t| t < -1) {
            return command_error("VALUE_OUT_OF_RANGE", "source_track_index must be >= -1 (-1 = master)");
        }
        if params.fx_indices.as_ref().is_some_and(|v| v.is_empty()) {
            return command_error("INVALID_PARAMETER", "fx_indices must be non-empty when provided");
        }
        if params.fx_indices.as_ref().is_some_and(|v| v.iter().any(|i| *i < 0)) {
            return command_error("VALUE_OUT_OF_RANGE", "fx_indices must be non-negative integers");
        }
        if params.start_time.is_some() != params.end_time.is_some() {
            return command_error("INVALID_PARAMETER", "Give start_time and end_time together (or neither)");
        }
        for (name, val) in [("start_time", params.start_time), ("end_time", params.end_time)] {
            if val.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return command_error("VALUE_OUT_OF_RANGE", format!("{name} must be finite and >= 0"));
            }
        }
        if let (Some(sv), Some(ev)) = (params.start_time, params.end_time)
            && ev <= sv
        {
            return command_error("VALUE_OUT_OF_RANGE", "end_time must be greater than start_time");
        }
        if params.tail_seconds.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "tail_seconds must be finite and >= 0");
        }
        if params.workrender.is_some_and(|w| !(0..=255).contains(&w)) {
            return command_error("VALUE_OUT_OF_RANGE", "workrender must be an integer between 0 and 255");
        }
        if let Err(error) = check_finite_min(params.sound_threshold_db, "sound_threshold_db", -200.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        let format_code = match &params.format {
            Some(fmt) => match host::render_format_code(fmt) {
                Ok(code) => Some(code),
                Err(error) => return command_error("INVALID_FORMAT", error),
            },
            None => None,
        };
        let threshold = params.sound_threshold_db.unwrap_or(-60.0);
        let render_args = json!({
            "input_path": input_path,
            "output_path": output_path,
            "source_track_index": params.source_track_index,
            "fx_indices": params.fx_indices,
            "through_master": params.through_master,
            "start_time": params.start_time,
            "end_time": params.end_time,
            "tail_seconds": params.tail_seconds.unwrap_or(0.0),
            "overwrite": params.overwrite,
            "skip_postprocessing": params.skip_postprocessing,
            "format_code": format_code,
            "sound_threshold_db": threshold,
            "workrender": params.workrender,
            "dry_run": params.dry_run,
        });
        if params.run_async {
            if params.dry_run {
                return command_error("INVALID_PARAMETER", "Give either async:true or dry_run:true, not both");
            }
            return self
                .execute_bridge_with_timeout(
                    "render.job_start",
                    json!({
                        "kind": "render.fx_chain_to_file",
                        "job_id": uuid::Uuid::new_v4().simple().to_string(),
                        "include_plan": params.include_plan,
                        "render_args": render_args,
                    }),
                    Some("MCP: render_fx_chain_to_file".into()),
                    Duration::from_secs(30),
                )
                .await;
        }
        let raw = self
            .execute_bridge_with_timeout(
                "render.fx_chain_to_file",
                render_args,
                Some("MCP: render_fx_chain_to_file".into()),
                Duration::from_secs(600),
            )
            .await;
        enhance_fx_chain_result_json(raw)
    }

    #[tool(
        description = "Render master mix over one region (region_index from marker_get_all where is_region=true) to an output file. One undo-free file render with settings restoration."
    )]
    async fn render_region(&self, Parameters(params): Parameters<RenderRegionParams>) -> String {
        if params.region_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "region_index must be >= 0");
        }
        let path = match host::safe_path(&params.output_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        if let Err(error) = check_finite_min(params.tail_seconds, "tail_seconds", 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", error);
        }
        let format_code = match &params.format {
            Some(fmt) => match host::render_format_code(fmt) {
                Ok(code) => Some(code),
                Err(error) => return command_error("INVALID_FORMAT", error),
            },
            None => None,
        };
        self.execute_bridge_with_timeout(
            "render.region",
            json!({
                "region_index": params.region_index,
                "output_path": path,
                "tail_seconds": params.tail_seconds.unwrap_or(0.0),
                "overwrite": params.overwrite,
                "skip_postprocessing": params.skip_postprocessing,
                "format_code": format_code,
            }),
            Some("MCP: render_region".into()),
            Duration::from_secs(600),
        )
        .await
    }

    #[tool(
        description = "Render master mix of each chosen region (or all regions by default) to separate files in an output folder, named after the region or a $region/$regionnumber pattern."
    )]
    async fn render_regions(&self, Parameters(params): Parameters<RenderRegionsParams>) -> String {
        let folder = match host::safe_path(&params.output_folder) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        let format_code = match host::render_format_code(&params.format) {
            Ok(code) => code,
            Err(error) => return command_error("INVALID_FORMAT", error),
        };
        if params.region_indices.as_ref().is_some_and(Vec::is_empty) {
            return command_error(
                "INVALID_PARAMETER",
                "region_indices must be non-empty when provided",
            );
        }
        self.execute_bridge_with_timeout(
            "render.regions",
            json!({
                "output_folder": folder,
                "region_indices": params.region_indices,
                "name_pattern": params.name_pattern,
                "tail_seconds": params.tail_seconds.unwrap_or(0.0),
                "overwrite": params.overwrite,
                "skip_postprocessing": params.skip_postprocessing,
                "format_code": format_code,
            }),
            Some("MCP: render_regions".into()),
            Duration::from_secs(900),
        )
        .await
    }

    #[tool(
        description = "Render items' take FX into a new active take (original take stays) for global item indices, optionally including track FX. One undoable project edit with dry_run support via bridge."
    )]
    async fn render_item_fx(&self, Parameters(params): Parameters<RenderItemFxParams>) -> String {
        if params.item_indices.is_empty() {
            return command_error("INVALID_PARAMETER", "item_indices must be non-empty");
        }
        self.execute_bridge_with_timeout(
            "render.item_fx",
            json!({
                "item_indices": params.item_indices,
                "include_track_fx": params.include_track_fx,
                "dry_run": params.dry_run,
            }),
            Some("MCP: render_item_fx".into()),
            Duration::from_secs(600),
        )
        .await
    }

    #[tool(
        description = "Read title, artist, album, year, genre, track number, ISRC, comment metadata and embed_metadata state written into rendered files. Read-only."
    )]
    async fn render_get_metadata(&self) -> String {
        self.execute_read_only("render.get_metadata", json!({}))
            .await
    }

    #[tool(
        description = "Set rendered-file metadata fields (empty string clears a field) in one undoable step; non-empty values turn on project embed-metadata option. Returns readback."
    )]
    async fn render_set_metadata(
        &self,
        Parameters(params): Parameters<RenderMetadataParams>,
    ) -> String {
        let fields = [
            ("title", &params.title),
            ("artist", &params.artist),
            ("album", &params.album),
            ("year", &params.year),
            ("genre", &params.genre),
            ("track_number", &params.track_number),
            ("isrc", &params.isrc),
            ("comment", &params.comment),
        ];
        if !fields.iter().any(|(_, value)| value.is_some()) && params.embed_metadata.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "Give at least one metadata field or embed_metadata to change",
            );
        }
        for (name, value) in fields {
            if let Some(text) = value
                && text.len() > 1000
            {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("{name} must be at most 1000 bytes"),
                );
            }
        }
        self.execute_mutation(
            "render.set_metadata",
            json!({
                "title": params.title,
                "artist": params.artist,
                "album": params.album,
                "year": params.year,
                "genre": params.genre,
                "track_number": params.track_number,
                "isrc": params.isrc,
                "comment": params.comment,
                "embed_metadata": params.embed_metadata,
            }),
            "render_set_metadata",
        )
        .await
    }

    #[tool(
        description = "Delete one, several or all numbered tracks in one undoable batch. Takes a best-effort project backup first on non-empty saved projects."
    )]
    async fn track_delete_batch(
        &self,
        Parameters(params): Parameters<TrackDeleteParams>,
    ) -> String {
        let entries = match host::normalize_track_delete_entries(&params.entries) {
            Ok(entries) => entries,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        let backup = self.ensure_backup().await;
        let result = self
            .execute_mutation(
                "track.delete_batch",
                json!({"entries": entries, "allow_partial": params.allow_partial}),
                "track_delete_batch",
            )
            .await;
        if let Some(backup) = backup
            && let Ok(mut payload) = serde_json::from_str::<Value>(&result)
            && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
        {
            data.insert("backup".into(), backup);
            return serde_json::to_string_pretty(&payload).unwrap_or(result);
        }
        result
    }

    #[tool(
        description = "Freeze a track to stereo audio using REAPER action 41223 with I_FREEZECOUNT readback. Idempotent by default: if I_FREEZECOUNT > 0 and stack=false (default), returns already_frozen=true without re-running freeze or stacking I_FREEZECOUNT. For a new freeze: requires allow_disk_write=true (writes audio files), refuses tracks with no renderable non-muted items to avoid modal 'Nothing to render!', restores previous track selection after Main_OnCommand returns (render modal closed on main thread) and verifies freeze_count_after > freeze_count_before (never fakes success from selection/chunk diffs). While render modal is open, other bridge tools are unavailable — never blind-retry with stack=true. For many tracks use track_freeze_batch. MASTERING PREVIEW WORKFLOW & CAVEATS: copying FX onto a temp track (`fx_copy_to_track` with src_track_index=-1) + `track_freeze(allow_disk_write=true)` renders that chain in seconds without master render, but frozen WAV sample rate follows project `PROJECT_SRATE` (e.g. 48 kHz even when master `render_project` renders at 44.1 kHz) and frozen output length is padded by ~1 s tail (e.g. 8.0 s item -> ~9.0 s WAV) — account for tail offset and SR in LUFS comparisons, or use render_fx_chain_to_file for exact bounds/SR + LUFS/TP."
    )]
    async fn track_freeze(&self, Parameters(params): Parameters<TrackFreezeParams>) -> String {
        if params.run_async {
            if params.track_index < 0 {
                return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= 0");
            }
            let job_id = uuid::Uuid::new_v4().to_string();
            let raw = self
                .execute_bridge_with_timeout(
                    "track.freeze_start",
                    json!({
                        "job_id": job_id, "track_index": params.track_index,
                        "allow_disk_write": params.allow_disk_write, "stack": params.stack,
                        "action": "freeze",
                    }),
                    Some("MCP: track_freeze".into()),
                    Duration::from_secs(30),
                )
                .await;
            if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
                && payload.get("success").and_then(Value::as_bool) == Some(true)
            {
                let job_file = self
                    .bridge
                    .lua_root()
                    .join("jobs")
                    .join(format!("{job_id}.json"));
                if let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut) {
                    data.insert("job_file".into(), json!(job_file.to_string_lossy()));
                    data.insert("status_tool".into(), json!("track_job_status"));
                    data.insert(
                        "note".into(),
                        json!("Async freeze job started. Poll track_job_status(job_id) — it reads status from disk and answers even while the render modal blocks the bridge — or call track_job_status(job_id, wait=true)."),
                    );
                }
                return serde_json::to_string_pretty(&payload).unwrap_or(raw);
            }
            return raw;
        }
        self.execute_bridge_with_timeout(
            "track.freeze",
            json!({"track_index": params.track_index, "allow_disk_write": params.allow_disk_write, "stack": params.stack}),
            Some("MCP: track_freeze".into()),
            Duration::from_secs(600),
        )
        .await
    }

    #[tool(
        description = r#"Read status of an asynchronous freeze OR render job (track_freeze/track_freeze_batch with async=true, render_project/render_stems/render_fx_chain_to_file with async=true). Reads jobs/<job_id>.json directly from disk so it keeps answering DURING modal render when normal bridge tools are busy, and attaches current Win32 modal dialog info. EXACT RESPONSE SHAPE (poll these fields — do NOT guess): `data.job_state` and `data.job.state` are strings `"queued"` -> `"rendering"` -> `"finished"` or `"failed"` (success is `"finished"`, NEVER `"completed"` or `"done"`). `data.job.completed` is integer 0 or 1 and **`1` is also set on failure** — never treat `completed==1` as success! Success check: `data.success == true` / `data.job_state == "finished"` and `data.job.verified == true` (for freeze jobs also `data.verified_freeze_count == true` and `data.selection_restored == true`). Failure reason string is at `data.job.error` (mirrored at `data.job_error`). For render jobs the normal sync render payload is at `data.result` (and `data.job.result`), with output paths at `data.result.files[*].file` (key `file`, NOT `path`; `render.stems` also has `data.result.stems`) and mirrored convenience arrays `data.files` / `data.stems`; finished render results are PCM-peak cross-checked and `render_fx_chain_to_file` results include `lufs_i`/`true_peak_dbtp`/`flat_top_ratio`. Default (`wait=false`) returns `{job_state, job, modal_dialogs, modal_dialog_count}` (plus enriched `result`/`files`/`stems` once a render job finishes). With `wait=true` blocks only in Rust until state finished/failed, a 'Render Error' modal appears (RENDER_MODAL_ERROR, never blind-retried) or `timeout_seconds` (default 600) expires. NORMAL WAIT POLL TIMEOUT IS NOT A JOB FAILURE: when deadline expires and job state on disk is still queued/rendering, returns success=true (NOT MCP isError) with data.wait_timed_out=true, data.job_state, data.poll_again_after_ms=1000, data.job_file and hint to keep polling and NEVER start another render for the window. All responses include data.job_file (or error.job_file). Finished render jobs hoist render_wall_seconds/render_speed_ratio/audio_seconds onto data (plus files/stems/peak_dbfs/silent) and attach slow_render / slow_render_warning / retry_advice advisory (slow when render_wall_seconds > max(20.0, audio_seconds*slow_render_ratio), default ratio 3.0)."#
    )]
    async fn track_job_status(
        &self,
        Parameters(params): Parameters<TrackJobStatusParams>,
    ) -> String {
        let job_id = params.job_id.trim();
        if job_id.is_empty()
            || job_id.len() > 64
            || !job_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return command_error(
                "INVALID_PARAMETER",
                "job_id must be 1-64 characters of [A-Za-z0-9_-]",
            );
        }
        let job_path = self
            .bridge
            .lua_root()
            .join("jobs")
            .join(format!("{job_id}.json"));
        let job_file_str = job_path.to_string_lossy().into_owned();
        let slow_ratio = params
            .slow_render_ratio
            .filter(|r| r.is_finite() && *r > 0.0);
        let timeout_secs = params.timeout_seconds.unwrap_or(600.0);
        if !timeout_secs.is_finite() || timeout_secs <= 0.0 {
            return command_error("INVALID_PARAMETER", "timeout_seconds must be > 0");
        }
        let timeout = timeout_secs.clamp(1.0, 3600.0);
        let deadline = std::time::Instant::now() + Duration::from_secs_f64(timeout);

        if !params.wait {
            // Windows atomic rename fallback briefly removes the target file while replacing
            // status (queued -> rendering); retry briefly on NotFound before reporting JOB_NOT_FOUND.
            let mut read_result = tokio::fs::read_to_string(&job_path).await;
            for _ in 0..5 {
                if read_result.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                read_result = tokio::fs::read_to_string(&job_path).await;
            }
            let Ok(text) = read_result else {
                return command_error(
                    "JOB_NOT_FOUND",
                    format!("Job file not found at {} for job_id {job_id} (job may not have been started on Lua bridge root {})", job_path.display(), self.bridge.lua_root().display()),
                );
            };
            match serde_json::from_str::<Value>(&text) {
                Ok(mut job) => {
                    let dialogs = crate::win32::find_reaper_modal_dialogs();
                    let mut data = json!({
                        "job_id": job_id, "job_state": job.get("state"),
                        "job": job, "job_file": job_file_str, "modal_dialogs": crate::win32::modal_dialogs_json(&dialogs),
                        "modal_dialog_count": dialogs.len(),
                        "source": "job_json_on_disk",
                    });
                    if let Some(res) = job.get("result").cloned() {
                        let mut res_v = res;
                        let kind = job
                            .get("kind")
                            .and_then(Value::as_str)
                            .or_else(|| job.get("action").and_then(Value::as_str))
                            .unwrap_or("");
                        if job.get("state").and_then(Value::as_str) == Some("finished")
                            && matches!(
                                kind,
                                "render.project" | "render.stems" | "render.fx_chain_to_file"
                            )
                        {
                            let wrapped = json!({"success": true, "data": res_v}).to_string();
                            let enhanced = if kind == "render.fx_chain_to_file" {
                                enhance_fx_chain_result_json(wrapped)
                            } else {
                                enhance_render_result_json_with(wrapped, slow_ratio)
                            };
                            if let Ok(ev) = serde_json::from_str::<Value>(&enhanced)
                                && let Some(d) = ev.get("data")
                            {
                                res_v = d.clone();
                            }
                            if let Some(job_obj) = job.as_object_mut() {
                                job_obj.insert("result".into(), res_v.clone());
                            }
                            data["job"] = job.clone();
                        }
                        if let Some(dobj) = data.as_object_mut() {
                            dobj.insert("result".into(), res_v.clone());
                            if let Some(files) = res_v.get("files").cloned() {
                                dobj.insert("files".into(), files);
                            }
                            if let Some(stems) = res_v.get("stems").cloned() {
                                dobj.insert("stems".into(), stems);
                            }
                            if let Some(fm) = res_v.get("format_matches_requested").cloned() {
                                dobj.insert("format_matches_requested".into(), fm);
                            }
                            copy_render_summary_fields(&res_v, dobj);
                        }
                    }
                    return serde_json::to_string_pretty(&json!({
                        "success": true, "engine": "rust_disk", "data": data,
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }
                Err(e) => {
                    return command_error(
                        "JOB_STATUS_INVALID_JSON",
                        format!("Job file for {job_id} unreadable as JSON: {e}"),
                    );
                }
            }
        }

        let mut last_job: Option<Value> = None;
        loop {
            if let Ok(text) = tokio::fs::read_to_string(&job_path).await
                && let Ok(j) = serde_json::from_str::<Value>(&text)
            {
                last_job = Some(j.clone());
                let state = j.get("state").and_then(Value::as_str).unwrap_or("unknown");
                let dialogs = crate::win32::find_reaper_modal_dialogs();
                let err_dlg = dialogs.iter().find(|d| {
                    let t = d.title.to_ascii_lowercase();
                    t.contains("render error") || t.contains("nothing to render")
                });
                if let Some(ed) = err_dlg {
                    let closed_info: Vec<crate::win32::ModalDialogInfo> = if params.close_modal_on_error {
                        crate::win32::close_modal_dialogs_matching_with_info(&[
                            "render error",
                            "nothing to render",
                        ])
                    } else {
                        Vec::new()
                    };
                    let closed = closed_info.len();
                    return serde_json::to_string_pretty(&json!({
                        "success": false,
                        "error": {
                            "code": "RENDER_MODAL_ERROR", "retryable": false,
                            "message": format!("REAPER opened a render error modal dialog: '{}' (never blind-retrying freeze)", ed.title),
                            "modal_dialog": ed, "closed_modal_dialogs": closed,
                            "closed_modal_dialog_details": crate::win32::modal_dialogs_json(&closed_info),
                            "job": j, "job_file": job_file_str,
                        },
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }

                if state == "finished" || state == "failed" {
                    let verified_flag = j.get("verified").and_then(Value::as_bool) == Some(true);
                    let mut file_size_stable: Option<bool> = None;
                    if state == "finished"
                        && j.get("action").and_then(Value::as_str) == Some("freeze")
                        && let Some(files) = j.get("source_files_after").and_then(Value::as_array)
                        && !files.is_empty()
                    {
                        let proj_dir = j
                            .get("project_dir")
                            .and_then(Value::as_str)
                            .map(std::string::ToString::to_string);
                        let snap_sizes = |paths: &[Value]| -> Vec<(std::path::PathBuf, u64)> {
                            paths
                                .iter()
                                .filter_map(Value::as_str)
                                .filter_map(|p| {
                                    let raw = std::path::Path::new(p);
                                    let resolved = if raw.is_absolute() {
                                        raw.to_path_buf()
                                    } else if let Some(pd) = proj_dir.as_deref().filter(|s| !s.is_empty())
                                    {
                                        std::path::Path::new(pd).join(raw)
                                    } else {
                                        raw.to_path_buf()
                                    };
                                    std::fs::metadata(&resolved).ok().map(|m| (resolved, m.len()))
                                })
                                .collect()
                        };
                        let s1 = snap_sizes(files);
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        let s2 = snap_sizes(files);
                        if !s1.is_empty() {
                            file_size_stable = Some(s1 == s2);
                        }
                    }
                    let size_ok = file_size_stable.unwrap_or(true);
                    let selection_ok = j
                        .get("selection_restored")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let success = state == "finished" && verified_flag && size_ok && selection_ok;
                    let mut data_body = json!({
                        "job_id": job_id, "job_state": state, "job": j,
                        "job_file": job_file_str, "success": success,
                        "verified_freeze_count": verified_flag,
                        "file_size_stable": file_size_stable,
                        "selection_restored": selection_ok,
                        "waited_seconds": round3_timeout_wait(timeout, deadline),
                        "source": "job_json_on_disk",
                    });
                    if let Some(res) = j.get("result") {
                        let mut res_v = res.clone();
                        let kind = j
                            .get("kind")
                            .and_then(Value::as_str)
                            .or_else(|| j.get("action").and_then(Value::as_str))
                            .unwrap_or("");
                        if state == "finished"
                            && matches!(
                                kind,
                                "render.project" | "render.stems" | "render.fx_chain_to_file"
                            )
                        {
                            let wrapped = json!({"success": true, "data": res_v}).to_string();
                            let enhanced = if kind == "render.fx_chain_to_file" {
                                enhance_fx_chain_result_json(wrapped)
                            } else {
                                enhance_render_result_json_with(wrapped, slow_ratio)
                            };
                            if let Ok(ev) = serde_json::from_str::<Value>(&enhanced)
                                && let Some(d) = ev.get("data")
                            {
                                res_v = d.clone();
                            }
                        }
                        if let Some(fm) = res_v.get("format_matches_requested").cloned() {
                            data_body["format_matches_requested"] = fm;
                        }
                        if let Some(job_obj) = data_body.get_mut("job").and_then(Value::as_object_mut) {
                            job_obj.insert("result".into(), res_v.clone());
                        }
                        data_body["result"] = res_v.clone();
                        if let Some(files) = res_v.get("files").cloned() {
                            data_body["files"] = files;
                        }
                        if let Some(stems) = res_v.get("stems").cloned() {
                            data_body["stems"] = stems;
                        }
                        if let Some(obj) = data_body.as_object_mut() {
                            copy_render_summary_fields(&res_v, obj);
                        }
                    }
                    if let Some(jerr) = j.get("error") {
                        data_body["job_error"] = jerr.clone();
                    }
                    return serde_json::to_string_pretty(&json!({
                        "success": success, "engine": "rust_disk", "data": data_body,
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }
            }

            if std::time::Instant::now() >= deadline {
                let last_state = last_job
                    .as_ref()
                    .and_then(|j| j.get("state"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if matches!(last_state, "queued" | "rendering" | "running") {
                    let dialogs = crate::win32::find_reaper_modal_dialogs();
                    let job_val = last_job.clone().unwrap_or(Value::Null);
                    return serde_json::to_string_pretty(&json!({
                        "success": true,
                        "engine": "rust_disk",
                        "data": {
                            "job_id": job_id,
                            "job_state": last_state,
                            "job": job_val,
                            "job_file": job_file_str,
                            "modal_dialogs": crate::win32::modal_dialogs_json(&dialogs),
                            "modal_dialog_count": dialogs.len(),
                            "wait_timed_out": true,
                            "retryable": true,
                            "error_kind": "wait_timeout",
                            "waited_seconds": round3_timeout_wait(timeout, deadline),
                            "poll_again_after_ms": 1000,
                            "outcome_unknown": false,
                            "source": "job_json_on_disk",
                            "hint": format!("Job {job_id} is still running normally ({last_state}). Continue polling track_job_status (wait=true or wait=false); do NOT start another render for this window. Job state on disk is not lost."),
                        }
                    }))
                    .unwrap_or_else(|_| r#"{"success":true}"#.to_string());
                }
                if last_job.is_none() {
                    return serde_json::to_string_pretty(&json!({
                        "success": false,
                        "error": {
                            "code": "JOB_NOT_FOUND", "retryable": false,
                            "message": format!("Job file not found at {} after waiting {timeout}s — verify job_id and that job was started on this bridge root ({})", job_path.display(), self.bridge.lua_root().display()),
                            "job_file": job_file_str,
                            "outcome_unknown": false,
                        },
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }
                return serde_json::to_string_pretty(&json!({
                    "success": false,
                    "error": {
                        "code": "JOB_WAIT_TIMEOUT", "retryable": true, "error_kind": "wait_timeout",
                        "message": format!("Async job {job_id} still not in terminal state after {timeout}s (last state: {last_state}; job state on disk is not lost)"),
                        "job_file": job_file_str,
                        "outcome_unknown": false,
                        "last_known_job": last_job,
                        "modal_dialogs": crate::win32::modal_dialogs_json(&crate::win32::find_reaper_modal_dialogs()),
                    },
                }))
                .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }

    #[tool(
        description = "Offline pure-Rust sum of cached stems (never contacts REAPER bridge — works while REAPER renders or is closed; project read-only). Two input modes: explicit `stems: [{path, track_index?, volume_db?, volume_delta_db?, pan?, mute?}]` OR manifest from a prior `render_stems` run via `manifest_path` (path to stem_manifest.json) or `from_render_dir` (folder containing stem_manifest.json), plus per-track `overrides: [{track_index, volume_db?, volume_delta_db?, pan?, mute?}]` matched by track_index. Gain semantics: explicit `volume_db`/`volume_delta_db` scale file audio in dB (summed); on manifest stems `overrides.volume_db` sets absolute fader and converts to relative dB = override volume_db - stem's manifest volume_db (so caller need not know render fader), `overrides.volume_delta_db` adds relative dB directly. `pan` (-1..1, default 0 = unchanged stereo) is attenuation-only balance (cos taper mutes opposite side at extremes). `mute: true` skips stem. Optional `gain_automation: [{track_index, points: [[time_s, gain_db], ...]}]` piecewise-linear gain rides on the timeline basis. Window `start_time`/`end_time` (timeline seconds: project seconds for manifest stems, `stem_base_time` for explicit stems — sample 0 of file = manifest.start_time for manifest stems, 0 for explicit stems by default, override via `stem_base_time`); default window = full stem coverage. Writes stereo WAV `output_wav` (absolute path; `format`: `float32` default avoids clipping >0 dBFS, `int24`, `int16`; `overwrite` default false). Returns `source`: `cached_stem_sum`, `applied_relative_volume_db`, per-stem summary, optional compact `metrics` (LUFS-I, LRA, true peak dBTP, sample peak, short-term max, 5 zone RMS dBFS — `include_metrics` default true) and clear `boundary_note`: \"Pre-master-bus sum of cached post-track-FX stems; reflects only track fader/pan/mute (and passed gain_automation) changes. FX moves, MIDI/clip edits, track FX parameter changes or master-bus FX changes require a new render_stems/render_project pass. Always run one final live render for delivery/mastering decisions.\""
    )]
    async fn mix_stems_offline(
        &self,
        Parameters(params): Parameters<crate::stem_mix::MixStemsOfflineParams>,
    ) -> String {
        let task =
            tokio::task::spawn_blocking(move || crate::stem_mix::mix_stems_offline(&params)).await;
        match task {
            Ok(Ok(data)) => serde_json::to_string_pretty(&json!({
                "success": true, "engine": "rust_stem_mix", "data": data,
            }))
            .unwrap_or_else(|_| r#"{"success":false}"#.to_string()),
            Ok(Err(msg)) => command_error("INVALID_PARAMETER", msg),
            Err(e) => command_error(
                "STEM_MIX_TASK_FAILED",
                format!("Offline stem mix worker task failed: {e}"),
            ),
        }
    }

    #[tool(
        description = r#"Cancel an out-of-process CLI render job started by render_project/render_stems with render_via_cli: true. Writes atomic `<jobs>/<job_id>.cancel` marker (checked by supervisor thread every ~120ms, safe across multiple MCP server processes) and best-effort terminates child PID immediately, then waits up to `wait_seconds` (default 10) for terminal job JSON (`state: "failed", cancelled: true`). Idempotent on already-finished/failed jobs (`already_terminal: true`, success=true). Terminates ONLY the render child process — live REAPER session is never touched. Non-CLI bridge jobs (without child_pid) return JOB_CANCEL_UNSUPPORTED instead of guessing."#
    )]
    async fn track_job_cancel(
        &self,
        Parameters(params): Parameters<TrackJobCancelParams>,
    ) -> String {
        let job_id = params.job_id.trim();
        if !crate::render_cli::is_valid_job_id(job_id) {
            return command_error(
                "INVALID_PARAMETER",
                "job_id must be 1-64 characters of [A-Za-z0-9_-]",
            );
        }
        let job_path = self
            .bridge
            .lua_root()
            .join("jobs")
            .join(format!("{job_id}.json"));
        let job_file_str = job_path.to_string_lossy().into_owned();
        let read_job = |text: &str| -> Option<Value> { serde_json::from_str(text).ok() };
        let text = match tokio::fs::read_to_string(&job_path).await {
            Ok(t) => t,
            Err(_) => {
                return command_error(
                    "JOB_NOT_FOUND",
                    format!(
                        "Job file not found at {} for job_id {job_id}",
                        job_path.display()
                    ),
                );
            }
        };
        let mut job = match read_job(&text) {
            Some(v) => v,
            None => {
                return command_error(
                    "JOB_STATUS_INVALID_JSON",
                    format!("Job file {job_id} unreadable as JSON"),
                );
            }
        };
        let state0 = job.get("state").and_then(Value::as_str).unwrap_or("");
        if matches!(state0, "finished" | "failed") {
            return serde_json::to_string_pretty(&json!({
                "success": true, "engine": "rust_disk",
                "data": {
                    "job_id": job_id, "already_terminal": true, "job_state": state0,
                    "cancelled": job.get("cancelled").and_then(Value::as_bool).unwrap_or(false),
                    "job_file": job_file_str,
                }
            }))
            .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
        }

        let child_pid = job
            .get("child_pid")
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        let Some(pid) = child_pid else {
            return serde_json::to_string_pretty(&json!({
                "success": false,
                "error": {
                    "code": "JOB_CANCEL_UNSUPPORTED", "retryable": false,
                    "message": "track_job_cancel terminates out-of-process render_via_cli child jobs (jobs with child_pid). This job runs on the live REAPER bridge and has no child_pid — check track_job_status without restarting it.",
                    "job_id": job_id, "job_file": job_file_str,
                }
            }))
            .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
        };

        let wait_s = params.wait_seconds.unwrap_or(10.0);
        if !wait_s.is_finite() || wait_s <= 0.0 {
            return command_error(
                "INVALID_PARAMETER",
                "wait_seconds must be a finite number > 0",
            );
        }
        let wait_clamped = wait_s.clamp(0.5, 120.0);

        let marker_path = self
            .bridge
            .lua_root()
            .join("jobs")
            .join(format!("{job_id}.cancel"));
        let now_ms = chrono::Utc::now().timestamp_millis();
        let _ = crate::render_cli::write_job_json_atomic(
            &marker_path,
            &json!({"cancel_requested_unix_ms": now_ms, "requested_by_pid": std::process::id()}),
        );
        let pid_bg = pid;
        let _ = tokio::task::spawn_blocking(move || crate::render_cli::kill_pid_now(pid_bg)).await;

        let deadline = std::time::Instant::now() + Duration::from_secs_f64(wait_clamped);
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Ok(t) = tokio::fs::read_to_string(&job_path).await
                && let Some(j) = read_job(&t)
            {
                let st = j.get("state").and_then(Value::as_str).unwrap_or("");
                if matches!(st, "finished" | "failed") {
                    return serde_json::to_string_pretty(&json!({
                        "success": true, "engine": "rust_disk",
                        "data": {
                            "job_id": job_id, "cancelled": j.get("cancelled").and_then(Value::as_bool).unwrap_or(true),
                            "confirmed": true, "job_state": st, "child_pid": pid, "job_file": job_file_str,
                        }
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }
            }
        }

        if let Some(obj) = job.as_object_mut() {
            obj.insert("state".into(), json!("failed"));
            obj.insert("cancelled".into(), json!(true));
            obj.insert("verified".into(), json!(false));
            obj.insert("completed".into(), json!(1));
            obj.insert(
                "finished_unix_ms".into(),
                json!(chrono::Utc::now().timestamp_millis()),
            );
            obj.insert(
                "error".into(),
                json!("Cancelled via track_job_cancel (marked failed on cancel wait deadline)"),
            );
        }
        let _ = crate::render_cli::write_job_json_atomic(&job_path, &job);
        let _ = tokio::fs::remove_file(&marker_path).await;
        serde_json::to_string_pretty(&json!({
            "success": true, "engine": "rust_disk",
            "data": {
                "job_id": job_id, "cancelled": true, "confirmed": true, "confirmed_by": "track_job_cancel_fallback",
                "job_state": "failed", "child_pid": pid, "job_file": job_file_str,
            }
        }))
        .unwrap_or_else(|_| r#"{"success":true}"#.to_string())
    }

    #[tool(description = "Unfreeze a track via REAPER action 41644 down to target_freeze_count (default 0). If track has stacked freezes (I_FREEZECOUNT > 1 from earlier repeated freezes) it repeats unfreeze up to 8 steps until I_FREEZECOUNT <= target_freeze_count, verifying counter decrease each step, and restores previous track selection. Already at/below target returns already_unfrozen=true without running the action.")]
    async fn track_unfreeze(&self, Parameters(params): Parameters<TrackUnfreezeParams>) -> String {
        self.execute_mutation(
            "track.unfreeze",
            json!({"track_index": params.track_index, "target_freeze_count": params.target_freeze_count}),
            "track_unfreeze",
        )
        .await
    }

    #[tool(
        description = "Freeze a list of tracks sequentially in ONE bridge call (up to 200 unique track_indices) with I_FREEZECOUNT verification and idempotency. Tracks with I_FREEZECOUNT > 0 (and stack=false default) return already_frozen=true without re-rendering or stacking. Other non-renderable tracks go to skipped instead of opening modal 'Nothing to render'. Verifies freeze_count_after > freeze_count_before per newly frozen track (no chunk-string false positives), restores track selection once for the batch, per-step native freeze undo. Requires allow_disk_write=true for real runs when any track still needs a new freeze. Returns freeze_count_before/after per track and succeeded/newly_frozen/already_frozen_count/failed/skipped counts. Use dry_run=true to preview (includes non-blocking warnings for folder parents, tracks inside folders, outgoing sends and solo states on track/folder chain). Pass async=true to run as a background batch job with disk job JSON progress (completed, total, current_track_index, per-track results) readable via track_job_status during render modals."
    )]
    async fn track_freeze_batch(
        &self,
        Parameters(params): Parameters<TrackFreezeBatchParams>,
    ) -> String {
        if params.track_indices.is_empty() || params.track_indices.len() > 200 {
            return command_error(
                "INVALID_PARAMETER",
                "track_indices must contain 1-200 indices",
            );
        }
        if params.run_async && !params.dry_run {
            let job_id = uuid::Uuid::new_v4().to_string();
            let raw = self
                .execute_bridge_with_timeout(
                    "track.freeze_batch_start",
                    json!({
                        "job_id": job_id,
                        "track_indices": params.track_indices,
                        "allow_disk_write": params.allow_disk_write,
                        "stack": params.stack,
                        "continue_on_error": params.continue_on_error,
                    }),
                    Some("MCP: track_freeze_batch".into()),
                    Duration::from_secs(30),
                )
                .await;
            if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
                && payload.get("success").and_then(Value::as_bool) == Some(true)
            {
                let job_file = self
                    .bridge
                    .lua_root()
                    .join("jobs")
                    .join(format!("{job_id}.json"));
                if let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut) {
                    data.insert("job_file".into(), json!(job_file.to_string_lossy()));
                    data.insert("status_tool".into(), json!("track_job_status"));
                    data.insert(
                        "note".into(),
                        json!("Async batch freeze started. Poll track_job_status(job_id) for completed/total/current_track_index/results (reads job JSON from disk even during render modal), or call track_job_status(job_id, wait=true)."),
                    );
                }
                return serde_json::to_string_pretty(&payload).unwrap_or(raw);
            }
            return raw;
        }
        self.execute_bridge_with_timeout(
            "track.freeze_batch",
            json!({
                "track_indices": params.track_indices,
                "allow_disk_write": params.allow_disk_write,
                "stack": params.stack,
                "continue_on_error": params.continue_on_error,
                "dry_run": params.dry_run,
            }),
            Some("MCP: track_freeze_batch".into()),
            Duration::from_secs(1800),
        )
        .await
    }

    #[tool(description = "Unfreeze a list of tracks sequentially in ONE bridge call (up to 200 unique track_indices) down to target_freeze_count (default 0, fully unfreezing stacked I_FREEZECOUNT layers up to 8 steps per track) with continue_on_error, selection save/restore, per-track freeze_count_before/after and dry_run support.")]
    async fn track_unfreeze_batch(&self, Parameters(params): Parameters<TrackUnfreezeBatchParams>) -> String {
        if params.track_indices.is_empty() || params.track_indices.len() > 200 {
            return command_error("INVALID_PARAMETER", "track_indices must contain 1-200 indices");
        }
        self.execute_bridge_with_timeout(
            "track.unfreeze_batch",
            json!({
                "track_indices": params.track_indices,
                "target_freeze_count": params.target_freeze_count,
                "continue_on_error": params.continue_on_error,
                "dry_run": params.dry_run,
            }),
            Some("MCP: track_unfreeze_batch".into()),
            Duration::from_secs(900),
        )
        .await
    }

    #[tool(
        description = "Save a track's full native state chunk, including FX, routing and automation, as a named template."
    )]
    async fn track_template_save(
        &self,
        Parameters(params): Parameters<TrackTemplateSaveParams>,
    ) -> String {
        let (path, name) = match host::track_template_path(&params.name) {
            Ok(result) => result,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        self.execute_mutation(
            "track.template_save",
            json!({
                "track_index": params.track_index,
                "name": name,
                "path": path.to_string_lossy(),
            }),
            "track_template_save",
        )
        .await
    }

    #[tool(
        description = "Apply a saved track template, replacing the target track state and regenerating its TRACKID."
    )]
    async fn track_template_apply(
        &self,
        Parameters(params): Parameters<TrackTemplateApplyParams>,
    ) -> String {
        let (path, name) = match host::track_template_path(&params.name) {
            Ok(result) => result,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        self.execute_mutation(
            "track.template_apply",
            json!({
                "track_index": params.track_index,
                "name": name,
                "path": path.to_string_lossy(),
            }),
            "track_template_apply",
        )
        .await
    }

    #[tool(description = "Delete a saved track template from the compatible template store.")]
    async fn track_template_delete(
        &self,
        Parameters(params): Parameters<TrackTemplateDeleteParams>,
    ) -> String {
        let (path, name) = match host::track_template_path(&params.name) {
            Ok(result) => result,
            Err(error) => return command_error("INVALID_PARAMETER", error),
        };
        self.execute_mutation(
            "track.template_delete",
            json!({"name": name, "path": path.to_string_lossy()}),
            "track_template_delete",
        )
        .await
    }

    #[tool(
        description = "Undo the last 1-100 project steps and report the resulting undo/redo history."
    )]
    async fn project_undo(&self, Parameters(params): Parameters<UndoParams>) -> String {
        self.execute_mutation(
            "project.undo",
            json!({"steps": params.steps}),
            "project_undo",
        )
        .await
    }

    #[tool(
        description = "Redo the last 1-100 undone project steps and report the resulting history."
    )]
    async fn project_redo(&self, Parameters(params): Parameters<UndoParams>) -> String {
        self.execute_mutation(
            "project.redo",
            json!({"steps": params.steps}),
            "project_redo",
        )
        .await
    }

    #[tool(
        name = "project_undo_group",
        description = r#"Undo all steps in the most recent multi-command batch group. For a single standard undo step use project_undo."#
    )]
    async fn project_undo_group(&self) -> String {
        self.execute_mutation("project.undo_group", json!({}), "project_undo_group")
            .await
    }

    #[tool(description = "Set project notes plain-text string (stored in .rpp <NOTES> block; max 100 KB; empty string clears; readable via project_read section=\"notes\"), and return the stored value. `notes` is a single text string — NOT an array of MIDI note objects (for MIDI notes use midi_insert_notes_batch / midi_insert_events_batch).")]
    async fn project_set_notes(
        &self,
        Parameters(params): Parameters<ProjectNotesParams>,
    ) -> String {
        self.execute_mutation(
            "project.set_notes",
            json!({"notes": params.notes}),
            "project_set_notes",
        )
        .await
    }

    #[tool(
        description = "Set non-empty project render metadata fields and return written values and tags."
    )]
    async fn project_set_metadata(
        &self,
        Parameters(params): Parameters<ProjectMetadataParams>,
    ) -> String {
        self.execute_mutation(
            "project.set_metadata",
            json!({
                "title": params.title,
                "author": params.author,
                "album": params.album,
                "comment": params.comment,
                "genre": params.genre,
                "year": params.year,
                "track_number": params.track_number,
                "composer": params.composer,
                "isrc": params.isrc,
                "copyright": params.copyright,
            }),
            "project_set_metadata",
        )
        .await
    }

    #[tool(description = "Set non-empty Project Settings > Notes Title and Author fields.")]
    async fn project_set_notes_info(
        &self,
        Parameters(params): Parameters<ProjectNotesInfoParams>,
    ) -> String {
        self.execute_mutation(
            "project.set_notes_info",
            json!({"title": params.title, "author": params.author}),
            "project_set_notes_info",
        )
        .await
    }

    #[tool(
        description = "Set project grid division in quarter notes and return the stored division."
    )]
    async fn project_set_grid(&self, Parameters(params): Parameters<GridParams>) -> String {
        self.execute_mutation(
            "project.set_grid",
            json!({"grid_division": params.grid_division}),
            "project_set_grid",
        )
        .await
    }

    #[tool(description = "Set ripple editing: 0=off, 1=per-track, 2=all tracks.")]
    async fn project_set_ripple_mode(
        &self,
        Parameters(params): Parameters<RippleParams>,
    ) -> String {
        self.execute_mutation(
            "project.set_ripple_mode",
            json!({"mode": params.mode}),
            "project_set_ripple_mode",
        )
        .await
    }

    #[tool(
        description = "Create a track at an index or at the end, optionally assigning its name."
    )]
    async fn track_create(&self, Parameters(params): Parameters<TrackCreateParams>) -> String {
        let legacy_name = format!("track_create {}", params.name);
        self.execute_mutation(
            "track.create",
            json!({"index": params.index, "name": params.name}),
            &legacy_name,
        )
        .await
    }

    #[tool(description = "Select or deselect a track, optionally clearing other selections first.")]
    async fn track_select(&self, Parameters(params): Parameters<TrackSelectParams>) -> String {
        self.execute_mutation(
            "track.select",
            json!({"track_index": params.track_index, "selected": params.selected, "exclusive": params.exclusive}),
            "track_select",
        )
        .await
    }

    #[tool(
        description = "Add an FX plugin by name (ReaComp, ReaEQ, ReaLimit or any installed plugin) to a track or master. Supports insert position, optional factory preset reset and readback of the resulting chain."
    )]
    async fn fx_add(&self, Parameters(params): Parameters<FxAddParams>) -> String {
        if params.track_index < -1 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index must be >= -1 (-1 = master)",
            );
        }
        if params.fx_name.trim().is_empty() || params.fx_name.len() > 1024 {
            return command_error(
                "INVALID_PARAMETER",
                "fx_name must be non-empty and <= 1024 bytes",
            );
        }
        if params.position < -1 {
            return command_error("VALUE_OUT_OF_RANGE", "position must be >= -1");
        }
        self.execute_mutation(
            "fx.add",
            json!({
                "track_index": params.track_index, "fx_name": params.fx_name,
                "position": params.position, "is_input": params.is_input,
                "show": params.show, "factory_preset": params.factory_preset,
            }),
            "fx_add",
        )
        .await
    }

    #[tool(
        description = "Find a plugin on a track by name (default ReaEQ, uses REAPER's native ReaEQ lookup) and optionally instantiate it with factory settings when absent."
    )]
    async fn fx_find(&self, Parameters(params): Parameters<FxFindParams>) -> String {
        if params.track_index < -1 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1");
        }
        let args = json!({
            "track_index": params.track_index, "fx_name": params.fx_name, "instantiate": params.instantiate,
        });
        if params.instantiate {
            self.execute_mutation("fx.find", args, "fx_find").await
        } else {
            self.execute_read_only("fx.find", args).await
        }
    }

    #[tool(
        name = "fx_set_param",
        description = r#"Set FX parameter with readback (or write-only `verify_readback: false`). Units: numeric `value` is DISPLAY (dB/Hz) unless normalized=true or raw=true; 0..1 position -> `normalized_value`. `formatted_value` and `value` accept both `.` and `,` decimal separators (locale displays like `0,71`). `param` = index or name (`param_index` alias; output returns both). Round-trip fx_get_params: `value`->`value`, `normalized_value`->`normalized_value`. Quantized steps within `tolerance` return `verified=true, exact=false, quantized=true, coerced=true` without settle. Async plugins (Ozone): never extrapolates; if immediate readback mismatches, polls `settle_timeout_ms` (default 2500, 0=off) until TWO consecutive post-write readbacks agree with target and each other (<=3 idempotent rewrites); timeout -> ASYNC_SETTLE_TIMEOUT. `verified` and `readback_verified` agree and all after-fields come from the same settled read. Cached-getter/bypassed VSTs (Neutron 5 modules): `verify_readback: false` writes once with no settle/getter check -> `success: true, written: true, readback_verified: false, readback_skipped: true` (verify via render + compare_audio_files). 1..128 writes in one undo: `fx_batch_set_params_normalized`. `verified` is host readback only; `verify_audio=true` renders before/after (`verify_seconds` or verify_start_time/end_time) for `audible_effect` (`revert_if_silent` restores). Track FX: track_index (-1=master); take FX: item_index."#
    )]
    async fn fx_set_param(&self, Parameters(params): Parameters<FxSetParamParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1) {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1");
        }
        if params.track_index.is_none()
            && params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
        {
            return command_error(
                "INVALID_PARAMETER",
                "track_index (or item_index/item_guid for take FX) is required",
            );
        }
        if params.fx_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "fx_index must be >= 0");
        }
        let modes = [
            params.value.is_some(),
            params.normalized_value.is_some(),
            params.formatted_value.is_some(),
            params.relative.is_some(),
        ]
        .into_iter()
        .filter(|x| *x)
        .count();
        if modes != 1 {
            return command_error(
                "INVALID_PARAMETER",
                "Provide exactly one of value, normalized_value, formatted_value or relative",
            );
        }
        if let Some(nv) = params.normalized_value
            && (!nv.is_finite() || !(0.0..=1.0).contains(&nv))
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "normalized_value must be a finite number 0..1",
            );
        }
        if let Some(rel) = params.relative
            && !rel.is_finite()
        {
            return command_error("VALUE_OUT_OF_RANGE", "relative must be a finite number");
        }
        if params.settle_timeout_ms.is_some_and(|ms| ms > 30_000) {
            return command_error("VALUE_OUT_OF_RANGE", "settle_timeout_ms must be between 0 and 30000");
        }
        if params.tolerance.is_some_and(|t| !t.is_finite() || !(0.0..=1.0).contains(&t)) {
            return command_error("VALUE_OUT_OF_RANGE", "tolerance must be a finite number between 0 and 1");
        }
        let param_val: &FxParamSelector = match (&params.param, &params.param_index) {
            (Some(p), None) | (None, Some(p)) => p,
            (Some(_), Some(_)) => {
                return command_error(
                    "INVALID_PARAMETER",
                    "Pass either param or param_index, not both",
                );
            }
            (None, None) => {
                return command_error(
                    "INVALID_PARAMETER",
                    "param (or alias param_index) is required",
                );
            }
        };
        let mut args = json!({
            "track_index": params.track_index, "fx_index": params.fx_index, "param": param_val,
            "verify_readback": params.verify_readback.unwrap_or(true),
            "settle_timeout_ms": params.settle_timeout_ms,
            "tolerance": params.tolerance,
            "normalized": params.normalized, "raw": params.raw,
            "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "take_index": params.take_index,
        });
        if let Some(v) = &params.value {
            args["value"] = match v {
                FxParamInput::Number(n) => {
                    if !n.is_finite() {
                        return command_error(
                            "VALUE_OUT_OF_RANGE",
                            "value must be a finite number",
                        );
                    }
                    json!(n)
                }
                FxParamInput::Text(s) => {
                    if s.trim().is_empty() {
                        return command_error(
                            "INVALID_PARAMETER",
                            "value string must be non-empty",
                        );
                    }
                    json!(s)
                }
            };
        }
        if let Some(nv) = params.normalized_value {
            args["normalized_value"] = json!(nv);
        }
        if let Some(fv) = &params.formatted_value {
            args["formatted_value"] = json!(fv);
        }
        if let Some(rv) = params.relative {
            args["relative"] = json!(rv);
        }
        if params.verify_audio {
            let Some(verify_track_index) = params.track_index else {
                return command_error(
                    "INVALID_PARAMETER",
                    "verify_audio requires explicit track_index",
                );
            };
            let verify_req = crate::analysis_tools::FxAudioVerifyRequest {
                track_index: verify_track_index,
                fx_index: params.fx_index,
                args,
                item_index: params.item_index,
                verify_start_time: params.verify_start_time,
                verify_end_time: params.verify_end_time,
                verify_seconds: params.verify_seconds,
                revert_if_silent: params.revert_if_silent,
            };
            return match crate::analysis_tools::verify_audio_fx_set_param(&self.bridge, verify_req)
                .await
            {
                Ok(data) => {
                    let raw = json!({
                        "success": true, "engine": "lua+rust_audio_verify", "data": data,
                    })
                    .to_string();
                    normalize_fx_set_param_response(raw)
                }
                Err(msg) => command_error("FX_VERIFY_AUDIO_FAILED", msg),
            };
        }
        let raw = self
            .execute_mutation("fx.set_param", args.clone(), "fx_set_param")
            .await;
        if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
            && payload.get("success").and_then(Value::as_bool) == Some(true)
            && payload["data"].get("pending_settle").and_then(Value::as_bool) == Some(true)
        {
            let timeout_ms = params.settle_timeout_ms.unwrap_or(2500);
            if timeout_ms == 0 {
                payload["data"]["pending_settle"] = json!(false);
                return normalize_fx_set_param_response(
                    serde_json::to_string_pretty(&payload).unwrap_or(raw),
                );
            }
            let data = payload["data"].clone();
            let settled_data = crate::analysis_tools::run_fx_param_settle(
                &self.bridge,
                data.clone(),
                args,
                timeout_ms,
            )
            .await;
            if settled_data.get("verified").and_then(Value::as_bool) == Some(true) {
                payload["data"] = settled_data;
                return normalize_fx_set_param_response(
                    serde_json::to_string_pretty(&payload).unwrap_or(raw),
                );
            }
            let last_norm = settled_data
                .get("last_landed_norm_unrounded")
                .and_then(Value::as_f64)
                .or_else(|| settled_data.get("normalized_after").and_then(Value::as_f64));
            let mut err_body = json!({
                "code": "ASYNC_SETTLE_TIMEOUT",
                "message": format!("FX parameter did not settle to target within {timeout_ms} ms (async plugin queue may still apply queued writes later — read fx_get_params before assuming final value and never stack blind new guesses)"),
                "retryable": false,
                "pending_settle": true,
                "target_norm": data.get("target_norm_value").cloned().unwrap_or(Value::Null),
                "last_landed_norm": last_norm,
                "settle_timeout_ms": timeout_ms,
            });
            if let Some(tr) = data.get("target_raw_value").filter(|v| v.is_number()) {
                err_body["target_raw"] = tr.clone();
            }
            return serde_json::to_string_pretty(&json!({
                "success": false, "engine": "lua+rust_settle_poll", "data": settled_data, "error": err_body,
            }))
            .unwrap_or_else(|e| command_error("ASYNC_SETTLE_TIMEOUT", e.to_string()));
        }
        normalize_fx_set_param_response(raw)
    }

    #[tool(
        name = "fx_batch_set_params_normalized",
        description = "Write 1..128 FX parameters with normalized 0..1 values in ONE bridge round-trip and ONE named undo point (fast batch alternative to looping fx_set_param). Each entry: {param: index or name (or param_index), normalized_value: 0..1}. Pre-validates all param indices/names and ranges before writing anything (nothing written on validation error). Default verify_readback=false: no getter polling or extrapolation (ideal for cached-getter iZotope Neutron 5 module VST3s with closed UI); entries return {param, param_index, name, requested_norm, written, readback_verified, formatted_from_target} where formatted_from_target is TrackFX_FormatParamValueNormalized of the requested norm (hypothetical format, NOT plugin state). Set verify_readback=true to compare GetParamNormalized within 0.01 per entry (fails outer success with BATCH_SET_PARAMS_PARTIAL_FAILURE if verified_count != total). Verify audibly via render_project + compare_audio_files."
    )]
    async fn fx_batch_set_params_normalized(
        &self,
        Parameters(params): Parameters<FxBatchSetParamNormalizedParams>,
    ) -> String {
        if params.track_index < -1 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1 (-1 = master)");
        }
        if params.fx_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "fx_index must be >= 0");
        }
        if params.values.is_empty() || params.values.len() > 128 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "values must contain 1..128 entries",
            );
        }
        let mut values_json = Vec::with_capacity(params.values.len());
        for (i, v) in params.values.iter().enumerate() {
            if !v.normalized_value.is_finite() || !(0.0..=1.0).contains(&v.normalized_value) {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("values[{i}].normalized_value must be a finite number in 0..1"),
                );
            }
            let p = match (&v.param, &v.param_index) {
                (Some(p), None) | (None, Some(p)) => p,
                _ => {
                    return command_error(
                        "INVALID_PARAMETER",
                        format!("values[{i}] needs exactly one of param or param_index"),
                    );
                }
            };
            values_json.push(json!({"param": p, "normalized_value": v.normalized_value}));
        }
        let raw = self
            .execute_mutation(
                "fx.batch_set_params_normalized",
                json!({
                    "track_index": params.track_index,
                    "fx_index": params.fx_index,
                    "values": values_json,
                    "verify_readback": params.verify_readback,
                }),
                "fx_batch_set_params_normalized",
            )
            .await;
        if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
            && payload.get("success").and_then(Value::as_bool) == Some(true)
        {
            let total = payload["data"].get("total").and_then(Value::as_u64);
            let written_ok = payload["data"]
                .get("written_count")
                .and_then(Value::as_u64)
                == total;
            let readback_ok = !params.verify_readback
                || payload["data"].get("verified_count").and_then(Value::as_u64) == total;
            let data_ok = written_ok && readback_ok;
            if !data_ok {
                payload["success"] = json!(false);
                if let Some(d) = payload.get_mut("data").and_then(Value::as_object_mut) {
                    d.insert("success".into(), json!(false));
                }
                payload["error"] = json!({
                    "code": "BATCH_SET_PARAMS_PARTIAL_FAILURE",
                    "message": if written_ok {
                        format!("{} of {:?} FX parameter writes failed verify_readback comparison (readback_verified=false); see data.results — async plugins may apply queued writes later, re-read fx_get_params", payload["data"].get("verified_count").and_then(Value::as_u64).map(|v| (total.unwrap_or(0) - v).to_string()).unwrap_or_else(|| "?".into()), total)
                    } else {
                        "Some normalized FX parameter writes failed; see data.results".to_string()
                    },
                    "retryable": false,
                    "verification_scope": "host_parameter_readback",
                });
                return serde_json::to_string_pretty(&payload).unwrap_or(raw);
            }
        }
        raw
    }

    #[tool(
        description = "Copy (or move) an FX with all settings from one track/master to another track/master at position (or -1 to append), with chain-count readback."
    )]
    async fn fx_copy_to_track(
        &self,
        Parameters(params): Parameters<FxCopyToTrackParams>,
    ) -> String {
        if params.src_track_index < -1 || params.dest_track_index < -1 {
            return command_error("VALUE_OUT_OF_RANGE", "track indices must be >= -1");
        }
        if params.fx_index < 0 || params.position < -1 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "fx_index >= 0 and position >= -1 required",
            );
        }
        self.execute_mutation(
            "fx.copy_to_track",
            json!({
                "src_track_index": params.src_track_index, "fx_index": params.fx_index,
                "dest_track_index": params.dest_track_index, "position": params.position,
                "move": params.move_fx,
            }),
            "fx_copy_to_track",
        )
        .await
    }

    #[tool(
        description = "Set FX oversampling shift level 0..4 (0=off, 1=~96kHz, 2=192kHz, 3=384kHz, 4=768kHz) via instance_oversample_shift with named-config readback."
    )]
    async fn fx_set_oversampling(
        &self,
        Parameters(params): Parameters<FxOversamplingParams>,
    ) -> String {
        if params.track_index < -1 || params.fx_index < 0 || !(0..=4).contains(&params.level) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1, fx_index >= 0 and level in 0..4 required",
            );
        }
        self.execute_mutation(
            "fx.set_oversampling",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "level": params.level}),
            "fx_set_oversampling",
        )
        .await
    }

    #[tool(
        description = "Save all or selected FX (track or take chain) to a named .RfxChain file in REAPER's FXChains folder. Refuses to overwrite unless overwrite=true. Native fx_indices array."
    )]
    async fn fx_save_chain(&self, Parameters(params): Parameters<FxSaveChainParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1) {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1");
        }
        if params.name.trim().is_empty() {
            return command_error("INVALID_PARAMETER", "name must be non-empty");
        }
        if params.fx_indices.as_ref().is_some_and(Vec::is_empty) {
            return command_error(
                "INVALID_PARAMETER",
                "fx_indices must be non-empty when provided",
            );
        }
        self.execute_mutation(
            "fx.save_chain",
            json!({
                "track_index": params.track_index, "name": params.name,
                "fx_indices": params.fx_indices, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "take_index": params.take_index, "overwrite": params.overwrite,
            }),
            "fx_save_chain",
        )
        .await
    }

    #[tool(
        description = "Load a saved .RfxChain into a track/master or an item's take FX chain at position (or append) and verify added FX names and indices."
    )]
    async fn fx_load_chain(&self, Parameters(params): Parameters<FxLoadChainParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1) || params.name.trim().is_empty() {
            return command_error(
                "INVALID_PARAMETER",
                "track_index >= -1 and non-empty name required",
            );
        }
        if params.position.is_some_and(|p| p < -1) {
            return command_error("VALUE_OUT_OF_RANGE", "position must be >= -1");
        }
        self.execute_mutation(
            "fx.load_chain",
            json!({
                "track_index": params.track_index, "name": params.name,
                "position": params.position, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "take_index": params.take_index,
            }),
            "fx_load_chain",
        )
        .await
    }

    #[tool(
        description = "List saved FX chains in REAPER's FXChains folder (including subfolders; loadable=false for subfolder chains). Read-only."
    )]
    async fn fx_list_chains(&self, Parameters(params): Parameters<FxListChainsParams>) -> String {
        self.execute_read_only(
            "fx.list_chains",
            json!({"name_contains": params.name_contains}),
        )
        .await
    }

    #[tool(
        description = "List each track's and master's FX in a saved .RPP project file without opening it. Read-only."
    )]
    async fn fx_list_project_file(
        &self,
        Parameters(params): Parameters<FxProjectFileParams>,
    ) -> String {
        let path = match host::safe_path(&params.rpp_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PATH", error),
        };
        self.execute_read_only("fx.list_project_file", json!({"rpp_path": path}))
            .await
    }

    #[tool(
        description = "Import one FX or a whole FX chain from a saved .RPP file into a track or master of the open project (staging track deleted, rollback on error, readback of imported FX)."
    )]
    async fn fx_import_from_project(
        &self,
        Parameters(params): Parameters<FxImportFromProjectParams>,
    ) -> String {
        let path = match host::safe_path(&params.rpp_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PATH", error),
        };
        if params.src_track_index < -1
            || params.fx_index < -1
            || params.dest_track_index < -1
            || params.position < -1
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "indices must be >= -1 (src_track/fx/dest_track/position)",
            );
        }
        self.execute_mutation(
            "fx.import_from_project",
            json!({
                "rpp_path": path, "src_track_index": params.src_track_index,
                "fx_index": params.fx_index, "dest_track_index": params.dest_track_index,
                "position": params.position,
            }),
            "fx_import_from_project",
        )
        .await
    }

    #[tool(
        description = "List FX presets (enumerates preset names when possible and restores original preset) plus preset count and active preset. Read-only."
    )]
    async fn fx_list_presets(&self, Parameters(params): Parameters<FxListPresetsParams>) -> String {
        if params.track_index < -1 || params.fx_index < 0 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1 and fx_index >= 0 required",
            );
        }
        self.execute_read_only(
            "fx.list_presets",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "enumerate_names": params.enumerate_names}),
        )
        .await
    }

    #[tool(
        description = "Get ReaEQ band settings with unambiguous field semantics: `bands` (and identical `states`) is ONE entry PER BAND POSITION — `band_count == #bands` (`band_index` == `band` == band position 0..band_count-1, directly round-trippable into `fx_eq_set_band` `band_index`). Per-band fields: `bandtype`/`type` (same API bandtype int from GetEQParam: 0=hipass,1=loshelf,2=band,3=notch,4=hishelf...), `bandtype_name` (API short name e.g. `hishelf`), `type_name`/`band_type` (readable label string e.g. `High Shelf`), `config_bandtype` (raw BANDTYPE named-config enum, distinct from API bandtype), `bandidx` (index among bands of the same API bandtype, NOT position), `enabled`, `freq_hz`, `gain_db` (parsed from plugin `TrackFX_FormatParamValue` display — plugin display precision, round-trip safe, NOT approximate norm formula), `bw_octaves`, explicit `freq_param_index`/`gain_param_index`/`bw_param_index` and `*_formatted` strings. Flat VST parameter-slot list is in separate `params` key (`param_index` = VST slot, `band` = owning band position); `param_count` = raw VST param count (incl. global/wrapper params, so param_count > band_count is normal). Read-only."
    )]
    async fn fx_eq_get_bands(&self, Parameters(params): Parameters<FxEqBandsParams>) -> String {
        if params.track_index < -1 || params.fx_index.is_some_and(|i| i < -1) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1 and fx_index >= -1 required",
            );
        }
        self.execute_read_only(
            "fx.eq_get_bands",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
        )
        .await
    }

    #[tool(
        description = "Atomically update one ReaEQ band in ONE call and one undo step: give band (or band_index, 0-based position — matches fx_eq_get_bands `bands[*].band_index`) plus ANY combination of freq_hz (Hz), gain_db (dB), bw_octaves (octaves), band_type (shape name) and enabled. All fields are converted and validated up front (physical fields convert via readback-calibrated search; is_normalized=true writes 0..1 directly) before any write. Generic paramtype + value also works but is mutually exclusive with freq_hz/gain_db/bw_octaves (single matching paramtype alongside one physical field allowed). Returns overall verified + success plus per-field readback in fields[{field, paramtype, value_requested, display_after, normalized_after, units, verified}] and display_after_fields{freq_hz, gain_db, bw_octaves}; single-field calls also keep legacy top-level display_after/verified/paramtype/units. Positional writes use direct BANDTYPE/BANDENABLED named-config + SetParamNormalized on exact band*3+pt slots AFTER type change — never SetEQParam/SetEQBandEnabled with stale pre-change bandtype (which could spawn an extra band); guarded by `band_count_before`/`band_count_after` (if band count increases unexpectedly, returns success=false, verified=false + warning)."
    )]
    async fn fx_eq_set_band(&self, Parameters(params): Parameters<FxEqSetBandParams>) -> String {
        if params.track_index < -1 || params.fx_index.is_some_and(|i| i < -1) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1 and fx_index >= -1 required",
            );
        }
        if params.band.is_some() && params.band_index.is_some() && params.band != params.band_index
        {
            return command_error("INVALID_PARAMETER", "band and band_index disagree");
        }
        let effective_band = params.band.or(params.band_index);
        if effective_band.is_none() && params.bandtype.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "Give band / band_index (position) or bandtype",
            );
        }
        if effective_band.is_some_and(|b| b < 0)
            || params.bandtype.is_some_and(|b| !(-1..=7).contains(&b))
        {
            return command_error("VALUE_OUT_OF_RANGE", "Invalid band or bandtype (-1..7)");
        }
        if params.bandidx.is_some_and(|b| b < 0) {
            return command_error("VALUE_OUT_OF_RANGE", "bandidx must be >= 0");
        }
        let physical = [params.freq_hz, params.gain_db, params.bw_octaves];
        let physical_count = physical.iter().filter(|v| v.is_some()).count();
        if physical_count > 0 && params.value.is_some() {
            return command_error(
                "INVALID_PARAMETER",
                "Provide either freq_hz/gain_db/bw_octaves or paramtype + value, not both",
            );
        }
        if let Some(pt) = params.paramtype
            && physical_count > 0
        {
            let single_pt = match (params.freq_hz, params.gain_db, params.bw_octaves) {
                (Some(_), None, None) => Some(0),
                (None, Some(_), None) => Some(1),
                (None, None, Some(_)) => Some(2),
                _ => None,
            };
            if single_pt != Some(pt) {
                return command_error(
                    "INVALID_PARAMETER",
                    "paramtype conflicts with physical fields (omit paramtype with freq_hz/gain_db/bw_octaves)",
                );
            }
        }
        if params.value.is_some() && params.paramtype.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "paramtype (0=freq, 1=gain, 2=bandwidth) is required with value",
            );
        }
        if params.paramtype.is_some_and(|pt| !(0..=2).contains(&pt)) {
            return command_error("VALUE_OUT_OF_RANGE", "paramtype must be 0, 1 or 2");
        }
        if physical
            .iter()
            .flatten()
            .chain(params.value.as_ref())
            .any(|v| !v.is_finite())
        {
            return command_error("VALUE_OUT_OF_RANGE", "value must be finite");
        }
        let raw = self.execute_mutation(
            "fx.eq_set_band",
            json!({
                "track_index": params.track_index, "fx_index": params.fx_index,
                "band": effective_band, "band_index": effective_band,
                "bandtype": params.bandtype, "bandidx": params.bandidx,
                "paramtype": params.paramtype, "value": params.value,
                "freq_hz": params.freq_hz, "gain_db": params.gain_db, "bw_octaves": params.bw_octaves,
                "is_normalized": params.is_normalized, "enabled": params.enabled,
                "band_type": params.band_type,
            }),
            "fx_eq_set_band",
        )
        .await;
        normalize_verified_false_outer_success(raw, "PARAM_READBACK_MISMATCH")
    }

    #[tool(
        description = r#"Set FX parameter automation points in physical/display units (dB, Hz, ms, etc.) in one undo step: `track_index` (-1 = master) + `fx_index` + `param` (index or name) + `points: [{time, value}]` (display units), `{time, normalized_value}` (0..1) or `{time, pt_value}` (native raw PT direct, same raw domain that `envelope_add_points`/`envelope_batch_apply` take in their `value` field — exactly one per point). PT stores NATIVE TrackFX_GetParam raw values (NOT linear min+norm*(max-min) of normalized — e.g. ReaEQ Gain PT 0.25 = 0 dB while GetParamNormalized = 0.5); SRM calibrates norm->raw with live SetParamNormalized->GetParam probes in one main-thread block restoring original parameter value immediately, then formats raw PT back via TrackFX_FormatParamValue (non-circular). Writes via GetFXEnvelope + InsertEnvelopePointEx and sets envelope ACTIVE by default (`active` arg, default true — existing ACT 0 envelopes are activated so audio is actually modulated). Verification reads back PT points and independently evaluates `Envelope_Evaluate` at each point time. Pass `verify_audio: true` to also render window with envelope ON vs envelope OFF (ACT 0) and confirm audio actually changes (`audio_verified` flag — catches inert plugin PARMENV like ReaEQ band Gain in stem renders). Use `replace_in_range: true` to clear overlapping old points first. Cleanup: `fx_envelope_delete` removes an FX envelope entirely; `fx_envelope_evaluate` reads envelope values at timestamps without cursor moves. KNOWN HOST TRAP: an active `Bypass` parameter envelope overrides `TrackFX_SetEnabled` during render, and ReaEQ band-gain PARMENV can be ignored in stem renders (Bypass envelope on same ReaEQ works). Supports dry_run."#
    )]
    async fn fx_envelope_set_points(
        &self,
        Parameters(params): Parameters<FxEnvelopeSetPointsParams>,
    ) -> String {
        if params.track_index < -1 || params.fx_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1 (-1 = master) and fx_index >= 0");
        }
        if params.start_time.is_some_and(|v| !v.is_finite() || v < 0.0)
            || params.end_time.is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "start_time/end_time must be finite and >= 0");
        }
        if let Some(sv) = params.start_time
            && let Some(ev) = params.end_time
            && ev < sv
        {
            return command_error("INVALID_PARAMETER", "end_time must be >= start_time");
        }
        if params.verify_start_time.is_some_and(|v| !v.is_finite() || v < 0.0)
            || params.verify_end_time.is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "verify_start_time/verify_end_time must be finite and >= 0");
        }
        if params.verify_seconds.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "verify_seconds must be finite and > 0");
        }
        let raw = self
            .execute_mutation(
                "fx.envelope_set_points",
                json!({
                    "track_index": params.track_index, "fx_index": params.fx_index,
                    "param": params.param, "points": params.points,
                    "replace_in_range": params.replace_in_range,
                    "start_time": params.start_time, "end_time": params.end_time,
                    "create": params.create, "active": params.active, "dry_run": params.dry_run,
                }),
                "fx_envelope_set_points",
            )
            .await;
        if !params.verify_audio || params.dry_run {
            return raw;
        }
        let Ok(mut payload) = serde_json::from_str::<Value>(&raw) else {
            return raw;
        };
        if payload.get("success").and_then(Value::as_bool) != Some(true) {
            return raw;
        }
        let (ti, fx_i, p_idx) = (
            params.track_index,
            params.fx_index,
            payload["data"].get("param_index").and_then(Value::as_i64).unwrap_or(0),
        );
        let restore_active = payload["data"]
            .get("envelope_active")
            .and_then(Value::as_bool)
            .unwrap_or(params.active.unwrap_or(true));
        let min_t = payload["data"]
            .get("written")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|w| w.get("time").and_then(Value::as_f64))
            .fold(f64::INFINITY, f64::min);
        let min_t = if min_t.is_finite() { min_t } else { 0.0 };
        let vs = params.verify_seconds.unwrap_or(8.0).clamp(1.0, 30.0);
        let s_win = params.verify_start_time.unwrap_or_else(|| (min_t - 0.5).max(0.0));
        let e_win = params.verify_end_time.unwrap_or(s_win + vs);
        if e_win <= s_win {
            payload["data"]["audio_verified"] = json!(false);
            payload["data"]["audio_check_error"] = json!("verify_end_time must be greater than verify_start_time");
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }

        let unique = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir();
        let path_a = dir.join(format!("srm-env-verify-a-{unique}.wav")).to_string_lossy().into_owned();
        let path_b = dir.join(format!("srm-env-verify-b-{unique}.wav")).to_string_lossy().into_owned();

        let arm_on = self
            .execute_mutation(
                "envelope.arm",
                json!({"track_index": ti, "fx_index": fx_i, "param_index": p_idx, "active": true}),
                "envelope_arm",
            )
            .await;
        let ra = self
            .execute_bridge_with_timeout(
                "render.project",
                json!({
                    "output_path": path_a, "start_time": s_win, "end_time": e_win, "tail_seconds": 0,
                    "overwrite": true, "skip_postprocessing": true, "track_indices": [ti],
                }),
                None,
                Duration::from_secs(240),
            )
            .await;
        let arm_off = self
            .execute_mutation(
                "envelope.arm",
                json!({"track_index": ti, "fx_index": fx_i, "param_index": p_idx, "active": false}),
                "envelope_arm",
            )
            .await;
        let rb = self
            .execute_bridge_with_timeout(
                "render.project",
                json!({
                    "output_path": path_b, "start_time": s_win, "end_time": e_win, "tail_seconds": 0,
                    "overwrite": true, "skip_postprocessing": true, "track_indices": [ti],
                }),
                None,
                Duration::from_secs(240),
            )
            .await;
        let arm_restore = self
            .execute_mutation(
                "envelope.arm",
                json!({"track_index": ti, "fx_index": fx_i, "param_index": p_idx, "active": restore_active}),
                "envelope_arm",
            )
            .await;

        let bridge_call_ok = |raw: &str| {
            serde_json::from_str::<Value>(raw)
                .ok()
                .and_then(|v| v.get("success").and_then(Value::as_bool))
                .unwrap_or(false)
        };
        let steps_ok = [(&arm_on, "envelope ON"), (&arm_off, "envelope OFF"), (&arm_restore, "envelope restore"), (&ra, "render A"), (&rb, "render B")]
            .into_iter()
            .filter(|(r, _)| !bridge_call_ok(r))
            .map(|(_, label)| label)
            .collect::<Vec<_>>();
        let mut check_value: Option<Value> = None;
        if !steps_ok.is_empty() {
            payload["data"]["audio_verified"] = json!(false);
            payload["data"]["audio_check_error"] = json!(format!(
                "Envelope audio verification steps failed: {}. Verify envelope active flag via fx_envelope_evaluate before interpreting.",
                steps_ok.join(", ")
            ));
        }
        if steps_ok.is_empty()
            && let (Ok(wa), Ok(wb)) = (
            crate::audio_dsp::read_audio_file(&path_a),
            crate::audio_dsp::read_audio_file(&path_b),
        ) {
            let rms_a = wav_rms_db(&wa);
            let rms_b = wav_rms_db(&wb);
            let la = crate::audio_dsp::loudness(&wa.channels, wa.sample_rate);
            let lb = crate::audio_dsp::loudness(&wb.channels, wb.sample_rate);
            let lufs_delta = la.get("integrated_lufs").and_then(Value::as_f64).unwrap_or(0.0)
                - lb.get("integrated_lufs").and_then(Value::as_f64).unwrap_or(0.0);
            let mut max_diff = 0.0_f32;
            for (ca, cb) in wa.channels.iter().zip(wb.channels.iter()) {
                for (&x, &y) in ca.iter().zip(cb.iter()) {
                    let d = (x - y).abs();
                    if d > max_diff {
                        max_diff = d;
                    }
                }
            }
            let max_diff_db = if max_diff > 0.0 { 20.0 * (max_diff as f64).log10() } else { -120.0 };
            let rms_delta_db = rms_a - rms_b;
            let audible = rms_delta_db.abs() >= 0.05 || lufs_delta.abs() >= 0.05 || max_diff_db >= -50.0;
            check_value = Some(json!({
                "audio_verified": audible,
                "inert_in_render": !audible,
                "reference": "render with envelope ACTIVE vs render with same envelope ACT 0 (FX still enabled); if curve equals static gain in window, identical audio is expected",
                "window": {"start_time": s_win, "end_time": e_win},
                "envelope_on": {"rms_dbfs": (rms_a * 100.0).round() / 100.0, "lufs_i": la.get("integrated_lufs")},
                "envelope_off": {"rms_dbfs": (rms_b * 100.0).round() / 100.0, "lufs_i": lb.get("integrated_lufs")},
                "diff": {
                    "rms_delta_db": (rms_delta_db * 100.0).round() / 100.0,
                    "lufs_delta": (lufs_delta * 100.0).round() / 100.0,
                    "max_sample_diff_dbfs": (max_diff_db * 100.0).round() / 100.0,
                },
                "envelope_active_restored_to": restore_active,
                "render_a_success": serde_json::from_str::<Value>(&ra).ok().and_then(|v| v.get("success").cloned()),
                "render_b_success": serde_json::from_str::<Value>(&rb).ok().and_then(|v| v.get("success").cloned()),
            }));
        }
        let _ = std::fs::remove_file(&path_a);
        let _ = std::fs::remove_file(&path_b);

        if let Some(v) = check_value {
            let audible = v.get("audio_verified").and_then(Value::as_bool).unwrap_or(false);
            payload["data"]["audio_verified"] = json!(audible);
            payload["data"]["audio_check"] = v;
            if !audible {
                let w = "verify_audio: envelope did NOT change rendered audio in window (inert_in_render=true). Possible causes: ReaEQ VST2 band-gain PARMENV not modulating in renders (host quirk — Bypass param envelope does work), curve equal to static value in window, or plugin ignoring parameter. Check fx_envelope_evaluate for envelope values.";
                let prev = payload["data"].get("warning").and_then(Value::as_str).unwrap_or("");
                payload["data"]["warning"] = json!(if prev.is_empty() { w.to_string() } else { format!("{prev}; {w}") });
            }
        } else if payload["data"].get("audio_check_error").is_none() {
            payload["data"]["audio_verified"] = json!(false);
            payload["data"]["audio_check_error"] = json!("Could not render or read back both verification WAV files (envelope points were still written and active flag restored)");
        }
        serde_json::to_string_pretty(&payload).unwrap_or(raw)
    }

    #[tool(
        description = r#"Batched FX parameter writes in ONE bridge call and ONE undo block — ideal for ReaXComp band setups or 10-track mix passes (replaces 30-60 sequential fx_set_param roundtrips and settle sleeps). `entries` is a native array (or JSON string) of 1..500 objects `{track_index?, fx_index, param (index or name, or param_index), value (display units) | normalized_value (0..1) | formatted_value, raw?, normalized?, tolerance?, verify_readback?, item_index?}`. All entries are validated up front via pure planning — any invalid entry returns error with ZERO writes unless `allow_partial: true`. Applies direct writes with one immediate readback pass per entry (NO async settle-poll loops) and shared tolerance (default 0.002 normalized; per-entry `tolerance` overrides). `verify_readback: false` (top-level default or per-entry override) writes once with no getter comparison (`readback_skipped: true`, `success: true` on write completion) — use for cached-getter VST3s (Neutron modules) and verify via render. Top-level `success` is false whenever any entry fails (`data.success` false). Returns `{success, partial, total, applied, failed, exact_count, quantized_count, results, errors}`. For async plugins like Ozone where queued writes land later, use fx_set_param individually. Supports dry_run."#
    )]
    async fn fx_batch_set_params(&self, Parameters(params): Parameters<FxBatchSetParamsParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1) {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1");
        }
        if params.tolerance.is_some_and(|t| !t.is_finite() || !(0.0..=1.0).contains(&t)) {
            return command_error("VALUE_OUT_OF_RANGE", "tolerance must be between 0 and 1");
        }
        if let Some(arr) = params.entries.as_array()
            && (arr.is_empty() || arr.len() > 500)
        {
            return command_error("VALUE_OUT_OF_RANGE", "entries must contain 1..500 parameter edits");
        }
        let raw = self
            .execute_mutation(
                "fx.batch_set_params",
                json!({
                    "track_index": params.track_index, "entries": params.entries,
                    "tolerance": params.tolerance, "allow_partial": params.allow_partial,
                    "verify_readback": params.verify_readback,
                    "dry_run": params.dry_run,
                }),
                "fx_batch_set_params",
            )
            .await;
        normalize_fx_batch_outer_success(raw)
    }

    #[tool(
        description = r#"Delete an FX parameter envelope entirely. Tries `<PARMENV>` block removal via track state chunk update; on VST3 parameter envelopes (where REAPER rejects SetTrackStateChunk or retains a handle) automatically falls back to deactivating the envelope (ACT 0) and deleting all points — verified live to make `GetFXEnvelope(..., false)` return nil on VST3 too. Response reports `method` (`track_state_chunk` or `deactivate_and_clear_points`), `deleted`, `envelope_exists_after` (and `cleared_and_deactivated` + warning if REAPER still exposes an empty inactive handle with 0 points). Use this to clean up test envelopes or clear a Bypass envelope before FX-off reference renders. `track_index` -1 = master. `reaper.DeleteTrackEnvelope` does NOT exist in REAPER's Lua API — use this tool. Supports dry_run."#
    )]
    async fn fx_envelope_delete(&self, Parameters(params): Parameters<FxEnvelopeDeleteParams>) -> String {
        if params.track_index < -1 || params.fx_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1 (-1 = master) and fx_index >= 0");
        }
        self.execute_mutation(
            "fx.envelope_delete",
            json!({
                "track_index": params.track_index, "fx_index": params.fx_index,
                "param": params.param, "dry_run": params.dry_run,
            }),
            "fx_envelope_delete",
        )
        .await
    }

    #[tool(
        description = r#"Read evaluated FX parameter envelope values at arbitrary project timestamps via `reaper.Envelope_Evaluate` — fast, read-only, NO edit-cursor movement, NO transport seek and NO DSP/LFO side effects. `times` is a native array of 1..5000 timestamps in seconds (or single `time`). Returns `envelope_exists`, `envelope_active` and per-time `{time, pt_value, formatted_value, normalized_value}` where `pt_value` is native PT (TrackFX_GetParam raw domain) and `formatted_value` is raw PT formatted via TrackFX_FormatParamValue (`normalized_value` is a linear min/max estimate). Prefer this over TrackFX_GetParam after SetEditCurPos, which reads stale play-cursor/DSP values when transport is stopped. Read-only."#
    )]
    async fn fx_envelope_evaluate(&self, Parameters(params): Parameters<FxEnvelopeEvaluateParams>) -> String {
        if params.track_index < -1 || params.fx_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= -1 (-1 = master) and fx_index >= 0");
        }
        if params.times.is_none() && params.time.is_none() {
            return command_error("INVALID_PARAMETER", "Provide times array or single time");
        }
        if let Some(t) = params.time
            && (!t.is_finite() || t < 0.0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "time must be finite and >= 0");
        }
        if let Some(arr) = params.times.as_ref().and_then(Value::as_array)
            && (arr.is_empty() || arr.len() > 5000)
        {
            return command_error("VALUE_OUT_OF_RANGE", "times must contain 1..5000 timestamps");
        }
        self.execute_read_only(
            "fx.envelope_evaluate",
            json!({
                "track_index": params.track_index, "fx_index": params.fx_index,
                "param": params.param, "times": params.times, "time": params.time,
            }),
        )
        .await
    }

    #[tool(
        description = "Create a NY-style parallel compression bus with ReaComp tuned for crushing and route one or more source tracks to it via sends (native source_tracks array supported)."
    )]
    async fn fx_parallel_compression(
        &self,
        Parameters(params): Parameters<FxParallelCompressionParams>,
    ) -> String {
        if params.track_index.is_none() && params.source_tracks.as_ref().is_none_or(Vec::is_empty) {
            return command_error(
                "INVALID_PARAMETER",
                "Provide track_index or a non-empty source_tracks array",
            );
        }
        for (val, name) in [
            (params.blend_db, "blend_db"),
            (params.send_db, "send_db"),
            (params.return_db, "return_db"),
            (params.threshold_db, "threshold_db"),
            (params.ratio, "ratio"),
            (params.attack_ms, "attack_ms"),
            (params.release_ms, "release_ms"),
        ] {
            if let Some(v) = val
                && !v.is_finite()
            {
                return command_error("VALUE_OUT_OF_RANGE", format!("{name} must be finite"));
            }
        }
        self.execute_mutation(
            "fx.parallel_compression",
            json!({
                "track_index": params.track_index, "source_tracks": params.source_tracks,
                "bus_name": params.bus_name, "bus_position": params.bus_position,
                "blend_db": params.blend_db, "send_db": params.send_db, "return_db": params.return_db,
                "threshold_db": params.threshold_db, "ratio": params.ratio,
                "attack_ms": params.attack_ms, "release_ms": params.release_ms,
            }),
            "fx_parallel_compression",
        )
        .await
    }

    #[tool(
        description = r#"Set up sidechain compressor routing and tuning: mode full (ch3/4 send + pin mapping + pump parameters), send_only, compress (ReaComp aux detector + send), reacomp_detector, or reacomp_external (one-call ReaComp external sidechain recipe: receiver I_NCHAN=4, source send I_SRCCHAN=0 -> I_DSTCHAN=2 [ch3/4], ReaComp SignIn raw 0.0018450184725225 = 2/1084 [displays "2"], Dry raw 0.0 [-inf dB], Wet raw 1.0 [0.0 dB] — saves trial-and-error with raw values). For ordinary audio/MIDI sends use send_create; for non-sidechain FX parameters use fx_set_param."#
    )]
    async fn fx_sidechain_setup(
        &self,
        Parameters(params): Parameters<SidechainSetupParams>,
    ) -> String {
        if !matches!(
            params.mode.as_str(),
            "full" | "send_only" | "compress" | "reacomp_detector" | "reacomp_external"
        ) {
            return command_error(
                "INVALID_PARAMETER",
                "mode must be full, send_only, compress, reacomp_detector or reacomp_external",
            );
        }
        if params.mode == "reacomp_detector" {
            if params.target_track.is_none() && params.track_index.is_none() {
                return command_error(
                    "INVALID_PARAMETER",
                    "reacomp_detector needs target_track or track_index",
                );
            }
        } else if params.source_track.is_none() || params.target_track.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "source_track and target_track are required",
            );
        }
        let raw = self.execute_mutation(
            "sidechain.setup",
            json!({
                "mode": params.mode, "source_track": params.source_track,
                "target_track": params.target_track, "track_index": params.track_index,
                "amount": params.amount, "attack_ms": params.attack_ms,
                "release_ms": params.release_ms, "ratio": params.ratio,
                "threshold_db": params.threshold_db, "compressor_name": params.compressor_name,
                "fx_index": params.fx_index, "send_db": params.send_db,
                "volume_db": params.volume_db, "use_sidechain": params.use_sidechain,
            }),
            "sidechain_setup",
        )
        .await;
        normalize_verified_false_outer_success(raw, "PARAM_READBACK_MISMATCH")
    }

    #[tool(
        description = "Apply FX chains across tracks in one undo step, or built-in recipes via preset: mastering (master chain), vocal (HP/EQ/comp + plate reverb send bus), drum_bus (glue bus), effect_bus. Built-in ReaComp/ReaLimit/ReaVerbate preset parameters use calibrated display-string conversion (never raw SetParam with guessed formulas). Note: ReaEQ preset helper uses default 5 slots with HP on slot 4 — extra bell points beyond available middle slots are reported in entry `warning` rather than silently dropped. User entry `params_by_index` numeric values remain raw TrackFX_SetParam; string values are calibrated display strings. Uses native arrays for tracks/fx_chain/sends_from."
    )]
    async fn fx_setup_chain(&self, Parameters(params): Parameters<FxSetupChainParams>) -> String {
        if let Some(p) = &params.preset
            && !matches!(
                p.as_str(),
                "mastering" | "vocal" | "drum_bus" | "effect_bus"
            )
        {
            return command_error(
                "INVALID_PARAMETER",
                "preset must be mastering, vocal, drum_bus or effect_bus",
            );
        }
        self.execute_mutation(
            "fx.setup_chain",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "fx_setup_chain",
        )
        .await
    }

    #[tool(
        description = "Create a submix/stem bus track and route source tracks to it, disabling their master sends unless keep_direct=true. Source pointers resolved before insertion so track index shifts are safe."
    )]
    async fn track_create_bus(
        &self,
        Parameters(params): Parameters<TrackCreateBusParams>,
    ) -> String {
        if params.name.trim().is_empty() || params.source_track_indices.is_empty() {
            return command_error(
                "INVALID_PARAMETER",
                "name and non-empty source_track_indices are required",
            );
        }
        if params.bus_position.is_some_and(|p| p < 0) {
            return command_error("VALUE_OUT_OF_RANGE", "bus_position must be >= 0");
        }
        self.execute_mutation(
            "track.create_bus",
            json!({
                "name": params.name, "source_track_indices": params.source_track_indices,
                "keep_direct": params.keep_direct, "bus_position": params.bus_position,
            }),
            "track_create_bus",
        )
        .await
    }

    #[tool(
        description = "Save per-category FX plugin preferences (eq, compressor, limiter, reverb, deesser, gate, saturator, multiband, stereo) to the bridge's fx_prefs.json. Honored by plugin selection and fx_list_installed."
    )]
    async fn fx_set_preferences(
        &self,
        Parameters(params): Parameters<FxSetPreferencesParams>,
    ) -> String {
        if params.preferences.is_empty() {
            return command_error(
                "INVALID_PARAMETER",
                "preferences must be a non-empty object",
            );
        }
        self.execute_bridge(
            "fx.set_preferences",
            json!({"preferences": params.preferences}),
            Some("MCP: fx_set_preferences".into()),
        )
        .await
    }

    #[tool(
        description = "Read raw RPP FX state chunk block (BYPASS..WAK, including plugin state/preset data) for a track FX or take FX. TOKEN-SAVING DISK MODE: pass output_path (absolute path) to write exact raw chunk bytes to disk server-side (byte-lossless from chunk_base64 for binary chunks) and get back only {path, bytes, sha256, fx_name} (~200 B instead of 113 KB); pass summary_only=true for {bytes, sha256, fx_name, preview(first ~8 lines)} without inline chunk/base64. Inline chunk is returned only when neither output_path nor summary_only is set. Read-only."
    )]
    async fn fx_get_chunk(&self, Parameters(params): Parameters<FxGetChunkParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1)
            || params.fx_index < 0
            || params.item_index.is_some_and(|i| i < 0)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1, fx_index >= 0 and item_index >= 0 required",
            );
        }
        let raw = self.execute_read_only(
            "fx.get_chunk",
            json!({"track_index": params.track_index, "fx_index": params.fx_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "take_index": params.take_index}),
        )
        .await;
        postprocess_fx_chunk_disk_result(
            raw,
            params.output_path.as_deref(),
            params.summary_only.unwrap_or(false),
            false,
        )
    }

    #[tool(
        name = "fx_export_state",
        description = "Export one FX slot's state for cross-DAW cloning: pass `output_path` (absolute path) to write raw chunk bytes to disk + full `<output_path>.export.json` sidecar (with param_values) and return only compact {path, bytes, sha256, state_json_path, fx_name} metadata — use state_json_path directly as `state_path` in fx_import_state. Default inline response has RPP `chunk` text, `param_values` (all GetParamNormalized snapshot values for param verification on fx_set_chunk), and `chunk_base64` automatically when `chunk` contains non-UTF-8 binary bytes (e.g. Ozone binary PRESETNAME) so JSON transport never breaks UTF-8 or byte lengths; `chunk_non_utf8` flag indicates use of `chunk_base64`. Pass whole result via `state` to fx_import_state/fx_set_chunk (it auto-uses param_values and chunk_base64) or pass `chunk_base64` directly. Read-only."
    )]
    async fn fx_export_state(&self, Parameters(params): Parameters<FxGetChunkParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1)
            || params.fx_index < 0
            || params.item_index.is_some_and(|i| i < 0)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1, fx_index >= 0 and item_index >= 0 required",
            );
        }
        let raw = self
            .execute_read_only(
                "fx.get_chunk",
                json!({"track_index": params.track_index, "fx_index": params.fx_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "take_index": params.take_index, "include_params": true}),
            )
            .await;
        if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
            && payload.get("success").and_then(Value::as_bool) == Some(true)
            && let Some(d) = payload.get_mut("data").and_then(Value::as_object_mut)
        {
            d.insert("state_format".into(), json!("rpp_fx_block"));
            d.insert("export_version".into(), json!(1));
            d.insert("track_index".into(), json!(params.track_index));
            if params.item_index.is_some() { d.insert("item_index".into(), json!(params.item_index)); }
            d.insert("import_hint".into(), json!("Pass chunk directly to fx_set_chunk or fx_import_state on target track_index/fx_index (or pass whole export object via state field)."));
            let out_str = serde_json::to_string_pretty(&payload).unwrap_or(raw);
            return postprocess_fx_chunk_disk_result(
                out_str,
                params.output_path.as_deref(),
                params.summary_only.unwrap_or(false),
                true,
            );
        }
        raw
    }

    #[tool(
        name = "fx_set_chunk",
        description = "Write an FX RPP state block into an EXISTING FX slot on a track (or take FX via item_index/item_guid) by splicing only that FX's block inside <FXCHAIN>/<TAKEFX> via SetTrackStateChunk/SetItemStateChunk, preserving target FXID GUID (envelopes stay bound) and all other lines. Input: `chunk` (BYPASS or <VST text) OR `chunk_base64` OR `chunk_path` (absolute file with exact raw chunk bytes read server-side — byte-lossless, zero chunk tokens in context; auto-loads `<chunk_path>.export.json` param_values sidecar when present) OR `state` object from fx_export_state OR `state_path` (path to fx_export_state sidecar .json OR raw chunk file). Prefer `chunk_path`/`state_path` for large presets like AD2. Refuses if BYPASS count != FX count; auto-restores original chunk if FX count changes. Verification: `verify_mode` 'auto' (default: if expected_params or state.param_values supplied, `verified` = params_mismatched_count==0 vs GetParamNormalized within param_tolerance; else exact <VST> text), 'params' (requires expected params) or 'chunk_text' (exact `<VST>` block text). Reports `verified`, `state_text_exact` (also mirrored as legacy `state_verified`), `params_compared`, `params_mismatched_count`, `params_verified`, `verification_note` — use param mode/`state` for Ozone/VST3s that recompress their binary state on load (block text differs while all 649 params match). dry_run supported."
    )]
    async fn fx_set_chunk(&self, Parameters(params): Parameters<FxSetChunkParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1)
            || params.fx_index < 0
            || params.item_index.is_some_and(|i| i < 0)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1, fx_index >= 0 and item_index >= 0 required",
            );
        }
        let args = match fx_chunk_bridge_args_with_files(&params) {
            Ok(a) => a,
            Err(e) => return command_error("INVALID_PARAMETER", e),
        };
        self.execute_mutation("fx.set_chunk", args, "fx_set_chunk").await
    }

    #[tool(
        name = "fx_import_state",
        description = "Convenience counterpart to fx_export_state for cross-DAW / cross-track FX state cloning: accepts `state` object from fx_export_state (or fx_get_chunk `data`), `state_path` (sidecar export JSON path from `fx_export_state(output_path=...)` or raw chunk file path — read server-side, no inline chunk tokens), `chunk_path` or raw `chunk` string and writes it into target `track_index`/`fx_index` via fx.set_chunk bridge logic (same safe FXID-preserving splice, FX count invariant rollback, state-block readback verification and single undo point as fx_set_chunk; dry_run supported)."
    )]
    async fn fx_import_state(&self, Parameters(params): Parameters<FxSetChunkParams>) -> String {
        if params.track_index.is_some_and(|t| t < -1)
            || params.fx_index < 0
            || params.item_index.is_some_and(|i| i < 0)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index >= -1, fx_index >= 0 and item_index >= 0 required",
            );
        }
        let args = match fx_chunk_bridge_args_with_files(&params) {
            Ok(a) => a,
            Err(e) => return command_error("INVALID_PARAMETER", e),
        };
        self.execute_mutation("fx.set_chunk", args, "fx_import_state").await
    }

    #[tool(
        description = "Add an FX plugin to an item's take by name and return its verified fx_index and take FX count. item_index is global as in item_get_all."
    )]
    async fn take_fx_add(&self, Parameters(params): Parameters<TakeFxAddParams>) -> String {
        if (params.target.item_index < 0
            && params.target.item_guid.is_none()
            && params.target.guid.is_none())
            || params.target.take_index < -1
            || params.position < -1
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "item_index >= 0, take_index >= -1, position >= -1 required",
            );
        }
        self.execute_mutation(
            "take_fx.add",
            json!({
                "item_index": params.target.item_index, "item_guid": params.target.item_guid.as_ref().or(params.target.guid.as_ref()), "track_index": params.target.track_index,
                "take_index": params.target.take_index, "fx_name": params.fx_name, "position": params.position,
            }),
            "take_fx_add",
        )
        .await
    }

    #[tool(
        description = "Remove one FX from an item's take by fx_index with take FX count readback. item_index is global as in item_get_all."
    )]
    async fn take_fx_remove(&self, Parameters(params): Parameters<TakeFxRemoveParams>) -> String {
        if (params.target.item_index < 0
            && params.target.item_guid.is_none()
            && params.target.guid.is_none())
            || params.target.take_index < -1
            || params.fx_index < 0
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "item_index, take_index (-1 allowed) and fx_index must be >= -1 with fx_index >= 0",
            );
        }
        self.execute_mutation(
            "take_fx.remove",
            json!({
                "item_index": params.target.item_index, "item_guid": params.target.item_guid.as_ref().or(params.target.guid.as_ref()), "track_index": params.target.track_index,
                "take_index": params.target.take_index, "fx_index": params.fx_index,
            }),
            "take_fx_remove",
        )
        .await
    }

    #[tool(
        name = "take_fx_get_list",
        description = r#"List all take FX plugins attached to a specific media item's take (item_index, optional take_index) with index, name, enabled state and parameter count. For track insert FX use fx_get_chain. Read-only."#
    )]
    async fn take_fx_get_list(&self, Parameters(params): Parameters<TakeFxTargetParams>) -> String {
        if params.item_index < 0 || params.take_index < -1 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "item_index >= 0 and take_index >= -1 required",
            );
        }
        self.execute_read_only(
            "take_fx.get_list",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index, "take_index": params.take_index}),
        )
        .await
    }

    #[tool(description = "Enable or disable one take FX plugin with enabled-state readback.")]
    async fn take_fx_set_enabled(
        &self,
        Parameters(params): Parameters<TakeFxSetEnabledParams>,
    ) -> String {
        if (params.target.item_index < 0
            && params.target.item_guid.is_none()
            && params.target.guid.is_none())
            || params.target.take_index < -1
            || params.fx_index < 0
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "item_index >= 0, take_index >= -1 and fx_index >= 0 required",
            );
        }
        self.execute_mutation(
            "take_fx.set_enabled",
            json!({
                "item_index": params.target.item_index, "item_guid": params.target.item_guid.as_ref().or(params.target.guid.as_ref()), "track_index": params.target.track_index,
                "take_index": params.target.take_index, "fx_index": params.fx_index, "enabled": params.enabled,
            }),
            "take_fx_set_enabled",
        )
        .await
    }

    #[tool(
        name = "take_fx_get_params",
        description = r#"Get parameters (names, values, min/max, formatted display, normalized) for one TAKE FX on a media item (item_index + fx_index, optional take_index and param_index). For track insert FX use fx_get_params. Read-only."#
    )]
    async fn take_fx_get_params(
        &self,
        Parameters(params): Parameters<TakeFxGetParamsParams>,
    ) -> String {
        if (params.target.item_index < 0
            && params.target.item_guid.is_none()
            && params.target.guid.is_none())
            || params.target.take_index < -1
            || params.fx_index < 0
            || params.param_index.is_some_and(|p| p < 0)
            || params.max_results.is_some_and(|m| m <= 0)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "item_index/fx_index >= 0, take_index >= -1, param_index >= 0, max_results > 0 required",
            );
        }
        self.execute_read_only(
            "take_fx.get_params",
            json!({
                "item_index": params.target.item_index, "item_guid": params.target.item_guid.as_ref().or(params.target.guid.as_ref()), "track_index": params.target.track_index,
                "take_index": params.target.take_index, "fx_index": params.fx_index,
                "param_index": params.param_index, "max_results": params.max_results,
            }),
        )
        .await
    }

    #[tool(
        name = "take_fx_set_param",
        description = r#"Low-level raw numeric write to one take FX parameter on a media item take (item_index + integer fx_index + integer param_index via raw TakeFX_SetParam, with value/min/max/formatted readback). For parameter names, formatted strings ('-16 dB', 'Bell') or normalized values use fx_set_param (with item_index). For track insert FX use fx_set_param without item_index."#
    )]
    async fn take_fx_set_param(
        &self,
        Parameters(params): Parameters<TakeFxSetParamParams>,
    ) -> String {
        if (params.target.item_index < 0
            && params.target.item_guid.is_none()
            && params.target.guid.is_none())
            || params.target.take_index < -1
            || params.fx_index < 0
            || params.param_index < 0
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "item_index, fx_index and param_index must be >= 0 (take_index >= -1)",
            );
        }
        if !params.value.is_finite() {
            return command_error("VALUE_OUT_OF_RANGE", "value must be a finite number");
        }
        self.execute_mutation(
            "take_fx.set_param",
            json!({
                "item_index": params.target.item_index, "item_guid": params.target.item_guid.as_ref().or(params.target.guid.as_ref()), "track_index": params.target.track_index,
                "take_index": params.target.take_index, "fx_index": params.fx_index,
                "param_index": params.param_index, "value": params.value,
            }),
            "take_fx_set_param",
        )
        .await
    }

    #[tool(
        description = "Make a fixed lane play exclusively on a track in fixed-lane mode (I_FREEMODE=2), with lane range validation."
    )]
    async fn track_select_comp_lane(
        &self,
        Parameters(params): Parameters<TrackCompLaneParams>,
    ) -> String {
        if params.track_index < 0 || params.lane_index < 0 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_index and lane_index must be >= 0",
            );
        }
        self.execute_mutation(
            "track.select_comp_lane",
            json!({"track_index": params.track_index, "lane_index": params.lane_index}),
            "track_select_comp_lane",
        )
        .await
    }

    #[tool(
        description = "Reverse audio items by setting absolute reversed state (reversed=true/false via source section info toggle, default true), toggle=true to flip, or as_new_take=true to create reversed copies as new takes. Target by global item_index, item_indices or track_index."
    )]
    async fn item_reverse(&self, Parameters(params): Parameters<ItemReverseParams>) -> String {
        if params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
            && params.item_indices.is_none()
            && params.track_index.is_none()
        {
            return command_error(
                "INVALID_PARAMETER",
                "Give item_index, item_indices or track_index",
            );
        }
        self.execute_mutation(
            "item.reverse",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "item_indices": params.item_indices,
                "track_index": params.track_index, "reversed": params.reversed,
                "toggle": params.toggle, "as_new_take": params.as_new_take,
            }),
            "item_reverse",
        )
        .await
    }

    #[tool(
        description = "Normalize audio items to peak, true_peak, rms, lufs_i, lufs_m_max or lufs_s_max using REAPER CalculateNormalization on played source ranges (measured before writes, with optional common gain via together=true). Target by global item_index, item_indices or track_index."
    )]
    async fn item_normalize(&self, Parameters(params): Parameters<ItemNormalizeParams>) -> String {
        if params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
            && params.item_indices.is_none()
            && params.track_index.is_none()
        {
            return command_error(
                "INVALID_PARAMETER",
                "Give item_index, item_indices or track_index",
            );
        }
        if !matches!(
            params.target.as_str(),
            "lufs_i" | "rms" | "peak" | "true_peak" | "lufs_m_max" | "lufs_s_max"
        ) {
            return command_error(
                "INVALID_PARAMETER",
                "target must be lufs_i, rms, peak, true_peak, lufs_m_max or lufs_s_max",
            );
        }
        if params.level_db.is_some_and(|v| !v.is_finite()) {
            return command_error("VALUE_OUT_OF_RANGE", "level_db must be finite");
        }
        self.execute_mutation(
            "item.normalize",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "item_indices": params.item_indices,
                "track_index": params.track_index, "target": params.target,
                "level_db": params.level_db, "together": params.together,
            }),
            "item_normalize",
        )
        .await
    }

    #[tool(
        description = "Glue 2 or more media items (targeted by global item_indices array or track_index) into one item with selection preserved and item readback."
    )]
    async fn item_glue(&self, Parameters(params): Parameters<ItemGlueParams>) -> String {
        if params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
            && params.item_indices.is_none()
            && params.track_index.is_none()
        {
            return command_error(
                "INVALID_PARAMETER",
                "Give item_indices or track_index for glue targets",
            );
        }
        self.execute_mutation(
            "item.glue",
            json!({"item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "item_indices": params.item_indices, "track_index": params.track_index}),
            "item_glue",
        )
        .await
    }

    #[tool(
        description = "Clipboard action on items: action 'copy' or 'cut' on currently selected items (fails cleanly when none selected), or 'paste' at edit cursor (or optional position seconds)."
    )]
    async fn item_clipboard(&self, Parameters(params): Parameters<ItemClipboardParams>) -> String {
        if !matches!(params.action.as_str(), "copy" | "cut" | "paste") {
            return command_error("INVALID_PARAMETER", "action must be copy, cut or paste");
        }
        if params.position.is_some_and(|p| !p.is_finite() || p < 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "position must be finite and >= 0");
        }
        self.execute_mutation(
            "item.clipboard",
            json!({"action": params.action, "position": params.position}),
            "item_clipboard",
        )
        .await
    }

    #[tool(
        description = "Find quiet stretches in one audio item (global item_index) or all items on a track (track_index) using REAPER CalculateNormalization peak analysis to sample precision. Read-only."
    )]
    async fn item_find_silence(
        &self,
        Parameters(params): Parameters<ItemFindSilenceParams>,
    ) -> String {
        if params.track_index.is_none()
            && params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
        {
            return command_error("INVALID_PARAMETER", "Give track_index or item_index");
        }
        if params
            .min_length_s
            .is_some_and(|v| !v.is_finite() || v < 0.05)
        {
            return command_error("VALUE_OUT_OF_RANGE", "min_length_s must be >= 0.05");
        }
        if params.threshold_db.is_some_and(|v| !v.is_finite()) {
            return command_error("VALUE_OUT_OF_RANGE", "threshold_db must be finite");
        }
        self.execute_read_only(
            "item.find_silence",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "threshold_db": params.threshold_db, "min_length_s": params.min_length_s,
            }),
        )
        .await
    }

    #[tool(
        description = "Cut quiet stretches out of one item or a track (native CalculateNormalization silence detection) keeping padding_s, applying fade_s and optional ripple (none/track/all) with overlap safety. item_index is global."
    )]
    async fn item_remove_silence(
        &self,
        Parameters(params): Parameters<ItemRemoveSilenceParams>,
    ) -> String {
        if params.track_index.is_none()
            && params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
        {
            return command_error("INVALID_PARAMETER", "Give track_index or item_index");
        }
        if let Some(r) = &params.ripple
            && !matches!(r.as_str(), "none" | "track" | "all")
        {
            return command_error("INVALID_PARAMETER", "ripple must be none, track or all");
        }
        if params.padding_s.is_some_and(|v| !v.is_finite() || v < 0.0)
            || params.fade_s.is_some_and(|v| !v.is_finite() || v < 0.0)
            || params
                .min_length_s
                .is_some_and(|v| !v.is_finite() || v < 0.05)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "padding_s/fade_s >= 0 and min_length_s >= 0.05 required",
            );
        }
        self.execute_mutation(
            "item.remove_silence",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "threshold_db": params.threshold_db, "min_length_s": params.min_length_s,
                "padding_s": params.padding_s, "fade_s": params.fade_s, "ripple": params.ripple,
            }),
            "item_remove_silence",
        )
        .await
    }

    #[tool(
        description = "Add reverse reverb swells into vocal line starts: creates RR Source track with reversed phrases into ReaVerbate, renders stem, builds swell track with volume/lowpass/M-S automation envelopes. Pure Lua + stock plugins, native RMS leveling, cleans up tracks on failure. Native words and handoff arrays."
    )]
    async fn item_add_reverse_reverb(
        &self,
        Parameters(params): Parameters<ItemAddReverseReverbParams>,
    ) -> String {
        if params.track_index < 0 || params.words.is_empty() {
            return command_error(
                "INVALID_PARAMETER",
                "track_index >= 0 and non-empty words array required",
            );
        }
        if params.words.iter().any(|w| !w.is_finite() || *w < 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "words must be finite times >= 0");
        }
        let mut val = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        if let Some(folder) = &params.output_folder {
            let safe = match host::safe_path(folder) {
                Ok(p) => p.to_string_lossy().into_owned(),
                Err(error) => return command_error("INVALID_PATH", error),
            };
            val["output_folder"] = json!(safe);
        }
        self.execute_bridge_with_timeout(
            "item.add_reverse_reverb",
            val,
            Some("MCP: item_add_reverse_reverb".into()),
            Duration::from_secs(600),
        )
        .await
    }

    #[tool(
        description = "Insert a .mid file from disk onto a track using the bridge's own SMF parser (zero modal dialogs): notes/CC/pitch-bend/program changes mapped to project time and tempo, optional position/length objects and overlap protection."
    )]
    async fn item_insert_midi_file(
        &self,
        Parameters(params): Parameters<ItemInsertMidiFileParams>,
    ) -> String {
        if params.track_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= 0");
        }
        let midi_path = match host::safe_path(&params.midi_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(error) => return command_error("INVALID_PATH", error),
        };
        self.execute_mutation(
            "item.insert_midi_file",
            json!({
                "track_index": params.track_index, "midi_path": midi_path,
                "position": params.position, "length": params.length,
                "loop": params.loop_on, "replace_existing_in_range": params.replace_existing_in_range,
            }),
            "item_insert_midi_file",
        )
        .await
    }

    #[tool(
        description = r#"Delete media items overlapping a time range on one track (track_index) or all tracks (all_tracks=true). By default deletes whole overlapping items. Fixed-lane comp safety options: `lanes` (array of 0-based I_FIXEDLANE indices to restrict to), `only_playing` (true = skip muted items and non-playing lanes C_LANEPLAYS not in {1,2} / C_ALLLANESPLAY=0), and `trim_boundary_items: true` (or `mode: "trim_to_range"`) to SplitMediaItem boundary-crossing clips and remove ONLY the part inside the range so lead-in/tail clips outside the range survive. Supports dry_run: true returning rich `items` list (item_index, track_item_index, guid, track_index, position, length, lane_index, take_name, is_boundary, action, kept_intervals) alongside would_remove_count. Live run returns removed_count, trimmed_boundary_count, deleted list and remaining item_count."#
    )]
    async fn item_delete_in_range(
        &self,
        Parameters(params): Parameters<ItemDeleteInRangeParams>,
    ) -> String {
        if !params.all_tracks && params.track_index.is_none() {
            return command_error("INVALID_PARAMETER", "Give track_index or all_tracks=true");
        }
        if params.start_time.is_some_and(|x| !x.is_finite() || x < 0.0) {
            return command_error("VALUE_OUT_OF_RANGE", "start_time must be finite and >= 0");
        }
        if params.mode.as_deref().is_some_and(|m| m != "delete" && m != "trim_to_range") {
            return command_error("INVALID_PARAMETER", "mode must be 'delete' or 'trim_to_range'");
        }
        if params.mode.as_deref() == Some("delete") && params.trim_boundary_items == Some(true) {
            return command_error("INVALID_PARAMETER", "mode='delete' conflicts with trim_boundary_items=true");
        }
        if let Some(lanes) = &params.lanes
            && lanes.iter().any(|l| *l < 0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "lanes must contain 0-based non-negative lane indices");
        }
        for (v, n) in [
            (params.end_time, "end_time"),
            (params.length_seconds, "length_seconds"),
            (params.length_bars, "length_bars"),
        ] {
            if v.is_some_and(|x| !x.is_finite() || x <= 0.0) {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("{n} must be positive and finite"),
                );
            }
        }
        self.execute_mutation(
            "item.delete_in_range",
            json!({
                "track_index": params.track_index, "range": params.range, "position": params.position,
                "end_time": params.end_time, "length_seconds": params.length_seconds,
                "length_bars": params.length_bars, "all_tracks": params.all_tracks,
                "dry_run": params.dry_run, "start_time": params.start_time,
                "lanes": params.lanes, "only_playing": params.only_playing,
                "trim_boundary_items": params.trim_boundary_items, "mode": params.mode,
            }),
            "item_delete_in_range",
        )
        .await
    }

    #[tool(
        description = "Move tracks (in their current order, folders optionally with children via into_folder) to immediately above before_index counted before the move. Native track_indices array and selection restore."
    )]
    async fn track_move(&self, Parameters(params): Parameters<TrackMoveParams>) -> String {
        if params.track_indices.is_empty()
            || params.before_index < 0
            || params.track_indices.iter().any(|&i| i < 0)
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_indices non-empty >= 0 and before_index >= 0 required",
            );
        }
        self.execute_mutation(
            "track.move",
            json!({"track_indices": params.track_indices, "before_index": params.before_index, "into_folder": params.into_folder}),
            "track_move",
        )
        .await
    }

    #[tool(
        description = "Clear peak hold indicators on master and all tracks via Track_GetPeakHoldDB(clear=true). Does not create an undo step."
    )]
    async fn track_clear_peak_indicators(&self) -> String {
        self.execute_mutation(
            "track.clear_peak_indicators",
            json!({}),
            "track_clear_peak_indicators",
        )
        .await
    }

    #[tool(
        description = "Create a click source track covering start..end (defaults to project length) via REAPER's native click source action and verify the CLICK media source. Removes track on failure."
    )]
    async fn track_create_click(&self, Parameters(params): Parameters<TrackClickParams>) -> String {
        if params.start.is_some_and(|s| !s.is_finite() || s < 0.0)
            || params.end.is_some_and(|e| !e.is_finite())
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "start must be finite >= 0 and end finite",
            );
        }
        self.execute_mutation(
            "track.create_click",
            json!({"start": params.start, "end": params.end, "name": params.name}),
            "track_create_click",
        )
        .await
    }

    #[tool(
        description = "Edit a send in one atomic undo step with readback; omitted fields unchanged. Fields: volume_db, pan (-1..1), mute, mode (post-fader/pre-fx/post-fx/pre-receive), phase_inverted, mono, audio src_chan/dest_chan (src_chan 0=stereo 1-2, 1024+n=mono channel n; dest_chan 0=ch1/2, 2=ch3/4 sidechain) and MIDI midi_source_channel/midi_dest_channel (0=all, 1-16=specific, 31=disabled). Supports dry_run. Replaces individual send_set_* tools."
    )]
    async fn send_edit(
        &self,
        Parameters(params): Parameters<crate::consolidated::SendEditParams>,
    ) -> String {
        match crate::consolidated::plan_send_edit(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Read tracks: action=list/get/mixer_state/peak/instruments (track_index for get/peak; -1=master for get/peak). compact=true flat rows; fields/exclude_fields projection supported. Read-only."#
    )]
    async fn track_read(
        &self,
        Parameters(params): Parameters<crate::consolidated::TrackReadParams>,
    ) -> String {
        let is_list = matches!(params.action, crate::consolidated::TrackReadAction::List);
        let compact = params.compact;
        match crate::consolidated::plan_track_read(&params) {
            Ok(plan) => {
                let raw = self.execute_planned(plan).await;
                if !compact {
                    return raw;
                }
                if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
                    && payload.get("success").and_then(Value::as_bool) == Some(true)
                    && let Some(d) = payload.get_mut("data")
                {
                    if is_list {
                        if let Some(arr) = d.get("tracks").and_then(Value::as_array) {
                            let rows: Vec<Value> = arr.iter().map(compact_track_row).collect();
                            if let Some(obj) = d.as_object_mut() {
                                obj.insert("tracks".into(), Value::Array(rows));
                            }
                        }
                    } else {
                        let row = compact_track_row(d);
                        *d = row;
                    }
                    return serde_json::to_string_pretty(&payload).unwrap_or(raw);
                }
                raw
            }
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Set ONE track property in one undo step (replaces track_set_* and track_rename tools): action = volume (volume_db), pan (pan), mute (mute), solo (solo), record_arm (arm), color (r,g,b 0..255), input (input_index), folder (folder_depth), automation_mode (mode 0..6, track_index -1 for master allowed), display (track_indices + show_in_arrange/show_in_mixer/height), phase (invert), width (width), channels (even 2..64), monitor (monitor/device/channel/arm), master_send (enabled), rename (name). For many tracks at once prefer track_batch_configure. Supports dry_run."#
    )]
    async fn track_write(
        &self,
        Parameters(params): Parameters<crate::consolidated::TrackWriteParams>,
    ) -> String {
        match crate::consolidated::plan_track_write(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Read project metadata/state sections in one read-only tool (replaces project_get_overview/change_count/metadata/notes/notes_info/undo_state). section = overview | change_count | metadata | notes | notes_info | undo_state. For file paths, sample rate, BPM and track/item counts use project_get_info."#
    )]
    async fn project_read(
        &self,
        Parameters(params): Parameters<crate::consolidated::ProjectReadParams>,
    ) -> String {
        match crate::consolidated::plan_project_read(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Read current selection in one read-only tool: action = tracks (selected tracks) | items (selected items with full properties, incl. guid) | time (time selection range in start/end/length and time_selection; loop bracket also returned in loop_selection/loop_start/loop_end/loop_length)."#
    )]
    async fn selection_read(
        &self,
        Parameters(params): Parameters<crate::consolidated::SelectionReadParams>,
    ) -> String {
        match crate::consolidated::plan_selection_read(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Change selection in one undo step: action = set_time (start,end seconds) | set_loop (start,end seconds) | select_all_items | deselect_all_items | select_all_tracks | deselect_all_tracks. Supports dry_run."#
    )]
    async fn selection_write(
        &self,
        Parameters(params): Parameters<crate::consolidated::SelectionWriteParams>,
    ) -> String {
        match crate::consolidated::plan_selection_write(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Control transport and tempo state (replaces transport_play/stop/pause/record and transport_set_* tools): action = play | stop | pause | record | set_position (seconds) | set_bpm (bpm) | set_time_signature (numerator,denominator) | set_playrate (rate) | set_metronome (enabled optional; omit to read state; no undo) | set_repeat (enabled optional; omit to read state; no undo). Use transport_get_state to read full state. Supports dry_run where bridge allows."#
    )]
    async fn transport_control(
        &self,
        Parameters(params): Parameters<crate::consolidated::TransportControlParams>,
    ) -> String {
        match crate::consolidated::plan_transport_control(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        description = r#"Edit takes on a media item (replaces item_take_add/crop/delete/explode/rename/set_active/set_pitch/set_playrate): action = add | crop | delete (take_index or -1 active) | explode | rename (name) | set_active (take_index) | set_pitch (semitones -60..60) | set_playrate (rate/pitch_semitones/preserve_pitch). Use item_take_list to read takes first. Supports dry_run."#
    )]
    async fn item_take_edit(
        &self,
        Parameters(params): Parameters<crate::consolidated::ItemTakeEditParams>,
    ) -> String {
        match crate::consolidated::plan_item_take_edit(&params) {
            Ok(plan) => self.execute_planned(plan).await,
            Err(e) => command_error(e.code, e.message),
        }
    }

    #[tool(
        name = "reaper_tool_search",
        description = r#"Find domain tools (or enumerate them deterministically) within the active profile. Pass `query` (keywords/natural language), `prefix` (e.g. "fx_") and/or `read_only` filter; `query` is optional when `prefix` or `read_only` is given (sorted alphabetical listing). Paged via `offset`/`limit` (default 8, max 25): returns exact `total`, `count`, `has_more` and `next_offset`. `include_schema: true` adds full inlined `input_schema` per hit. Exact tool names rank #1; legacy names return their replacement with `replaced_from`. Read-only."#
    )]
    async fn reaper_tool_search(
        &self,
        Parameters(params): Parameters<crate::surface::ToolSearchParams>,
    ) -> String {
        let query = params.query.as_deref().unwrap_or("").trim();
        let prefix = params.prefix.as_deref().map(str::trim).filter(|p| !p.is_empty());
        let read_only_filter = params.read_only;
        if query.is_empty() && prefix.is_none() && read_only_filter.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "query must be a non-empty string unless `prefix` and/or `read_only` filter is supplied",
            );
        }
        let allowed: Vec<Tool> = Self::domain_catalog()
            .into_iter()
            .filter(|t| {
                crate::surface::domain_tool_allowed(
                    &self.surface,
                    &t.name,
                    crate::surface::tool_is_read_only(t),
                )
            })
            .filter(|t| {
                prefix.is_none_or(|p| t.name.starts_with(p))
                    && read_only_filter
                        .is_none_or(|ro| crate::surface::tool_is_read_only(t) == ro)
            })
            .collect();
        let limit = params.limit.unwrap_or(8).clamp(1, 25);
        let offset = params.offset.unwrap_or(0);
        let include_schema = params.include_schema.unwrap_or(false);

        let matched: Vec<(&Tool, Option<&'static str>)> = if query.is_empty() {
            let mut tools_sorted: Vec<&Tool> = allowed.iter().collect();
            tools_sorted.sort_by(|a, b| a.name.cmp(&b.name));
            tools_sorted.into_iter().map(|t| (t, None)).collect()
        } else {
            crate::surface::search_tools_matching(query, &allowed)
                .into_iter()
                .map(|(t, kind)| (t, Some(kind)))
                .collect()
        };
        let mut total = matched.len();
        let mut ordered: Vec<(&Tool, Option<String>)> = matched
            .into_iter()
            .map(|(t, kind)| (t, kind.map(str::to_string)))
            .collect();

        if !query.is_empty()
            && let Some(alias) = crate::legacy_aliases::find_legacy_alias(query)
            && let Some(target) = allowed.iter().find(|t| t.name == alias.new_name)
        {
            ordered.retain(|(t, _)| t.name != target.name);
            ordered.insert(0, (target, Some("legacy_alias".into())));
            total = ordered.len();
        }

        let results: Vec<Value> = ordered
            .iter()
            .skip(offset)
            .take(limit)
            .map(|(t, kind)| {
                let mut summary = crate::surface::compact_tool_summary(t);
                if let Some(obj) = summary.as_object_mut() {
                    if let Some(k) = kind {
                        obj.insert("match_kind".into(), json!(k));
                    }
                    if kind.as_deref() == Some("legacy_alias")
                        && let Some(alias) = crate::legacy_aliases::find_legacy_alias(query)
                    {
                        obj.insert("replaced_from".into(), json!(alias.old_name));
                        obj.insert("note".into(), json!(format!(
                            "Legacy tool '{}' was removed and replaced by '{}'. Its arguments are translated automatically when called via reaper_tool_call (or direct tools/call).",
                            alias.old_name, alias.new_name
                        )));
                    }
                    if include_schema {
                        obj.insert("input_schema".into(), inlined_tool_schema(t));
                    }
                }
                summary
            })
            .collect();
        let count = results.len();
        let end = offset.saturating_add(count);
        let has_more = end < total;
        let next_offset = if has_more { json!(end) } else { Value::Null };
        serde_json::to_string_pretty(&json!({
            "query": if query.is_empty() { Value::Null } else { json!(query) },
            "prefix": prefix,
            "read_only": read_only_filter,
            "count": count,
            "total": total,
            "offset": offset,
            "has_more": has_more,
            "next_offset": next_offset,
            "tools": results,
            "hint": if include_schema {
                "input_schema is inline: call reaper_tool_call(name, arguments) directly (non-read-only tools require describe or dry_run=true/confirm=true, and search does not unlock describe)."
            } else {
                "Call reaper_tool_describe(name) for exact input_schema, then reaper_tool_call(name, arguments). Non-read-only tools require describe or dry_run=true. Or re-run search with include_schema=true."
            },
        }))
        .unwrap_or_else(|e| format!(r#"{{"success":false,"error":"{e}"}}"#))
    }

    #[tool(
        name = "reaper_tool_describe",
        description = r#"Get exact description, inlined input_schema and read_only flag for domain tool name(s) (`name` or `names`, up to 20). Returns {count, tools, not_found, not_allowed}; disallowed tools appear in not_allowed without schemas. `include_result_schema: true` adds `result_schema` per entry. Legacy 1.4.0 names return replacement schema with argument_map. Describing unlocks mutating reaper_tool_call. Read-only."#
    )]
    async fn reaper_tool_describe(
        &self,
        Parameters(params): Parameters<crate::surface::ToolDescribeParams>,
    ) -> String {
        let mut names: Vec<String> = Vec::new();
        if let Some(n) = &params.name {
            names.push(n.trim().to_string());
        }
        if let Some(list) = &params.names {
            for n in list {
                names.push(n.trim().to_string());
            }
        }
        let mut seen = HashSet::new();
        names.retain(|n| !n.is_empty() && seen.insert(n.clone()));
        if names.is_empty() {
            return command_error("INVALID_PARAMETER", "give name or a non-empty names array");
        }
        if names.len() > 20 {
            return command_error(
                "INVALID_PARAMETER",
                "describe at most 20 tool names per call",
            );
        }
        let domain = Self::domain_catalog();
        let meta = Self::meta_catalog();
        let mut tools = Vec::new();
        let mut not_found = Vec::new();
        let mut not_allowed = Vec::new();
        for name in names {
            if let Some(t) = domain.iter().find(|t| t.name == name) {
                if crate::surface::domain_tool_allowed(
                    &self.surface,
                    &name,
                    crate::surface::tool_is_read_only(t),
                ) {
                    if let Ok(mut described) = self.described_tools.lock() {
                        described.insert(name.clone());
                    }
                    let mut entry = json!({
                        "name": t.name,
                        "description": t.description,
                        "read_only": crate::surface::tool_is_read_only(t),
                        "input_schema": inlined_tool_schema(t),
                        "annotations": t.annotations,
                    });
                    if params.include_result_schema.unwrap_or(false) {
                        entry["result_schema"] = result_schema_for_tool(t);
                    }
                    tools.push(entry);
                } else {
                    not_allowed.push(name);
                }
            } else if let Some(t) = meta.iter().find(|t| t.name == name) {
                let mut entry = json!({
                    "name": t.name,
                    "description": t.description,
                    "read_only": crate::surface::tool_is_read_only(t),
                    "input_schema": t.input_schema,
                    "annotations": t.annotations,
                });
                if params.include_result_schema.unwrap_or(false) {
                    entry["result_schema"] = result_schema_for_tool(t);
                }
                tools.push(entry);
            } else if let Some(alias) = crate::legacy_aliases::find_legacy_alias(&name) {
                if let Some(t) = domain.iter().find(|t| t.name == alias.new_name) {
                    if crate::surface::domain_tool_allowed(
                        &self.surface,
                        &t.name,
                        crate::surface::tool_is_read_only(t),
                    ) {
                        if let Ok(mut described) = self.described_tools.lock() {
                            described.insert(t.name.to_string());
                        }
                        let mut entry = json!({
                            "name": t.name,
                            "requested_name": name,
                            "description": t.description,
                            "read_only": crate::surface::tool_is_read_only(t),
                            "input_schema": t.input_schema,
                            "annotations": t.annotations,
                            "replaced_from": alias.old_name,
                            "deprecation_warning": format!("Tool '{}' is a legacy alias of '{}'; describe or call '{}' directly in new code.", alias.old_name, alias.new_name, alias.new_name),
                            "argument_map": crate::legacy_aliases::argument_map_value(alias),
                            "example_arguments": crate::legacy_aliases::example_target_arguments(alias),
                        });
                        if params.include_result_schema.unwrap_or(false) {
                            entry["result_schema"] = result_schema_for_tool(t);
                        }
                        tools.push(entry);
                    } else {
                        not_allowed.push(name);
                    }
                } else {
                    not_found.push(name);
                }
            } else {
                not_found.push(name);
            }
        }
        serde_json::to_string_pretty(&json!({
            "count": tools.len(),
            "tools": tools,
            "not_found": not_found,
            "not_allowed": not_allowed,
            "projection_hint": "All domain tools accept optional fields (dotted allowlist like [\"tracks.name\",\"tracks.volume_db\"]) and exclude_fields (key names removed recursively, or dotted paths) in arguments — also inside reaper_tool_call arguments and each calls[] step.",
        }))
        .unwrap_or_else(|e| format!(r#"{{"success":false,"error":"{e}"}}"#))
    }

    #[tool(
        name = "reaper_tool_call",
        description = r#"Run a domain tool by exact `name` with `arguments` (native JSON object PREFERRED — no double-encoding of nested code/args; JSON string also accepted), or typed multi-tool transaction via `calls: [{name, arguments}, ...]` (omit `name`). `render_project` is a direct compact anchor; `script_run` is a direct compact anchor with `--profile mix`/`mixing`. Single mode: non-read-only targets need prior reaper_tool_describe, `dry_run: true` (in `arguments` or top-level), or `confirm: true`; unreviewed mutations return DESCRIBE_REQUIRED with input_schema and change nothing. dry_run on tools without dry_run in schema returns DRY_RUN_UNSUPPORTED. Arguments pre-checked against input_schema (INVALID_PARAMETER with unknown_fields/valid_properties; full input_schema only with include_schema=true). Respects profile/read_only gates. Legacy names auto-translate with deprecation_warning. Optional `undo_label`. `calls` mode: all steps schema-validated up front (zero steps run on error), one shared undo group (`undo_label`, default "MCP: batch_call"), `atomic: true` (default) rolls back on failure ({success:false, failed_index, rolled_back, error, completed}); `atomic: false` keeps completed steps (`stop_on_error` default true)."#
    )]
    async fn reaper_tool_call(
        &self,
        Parameters(params): Parameters<crate::surface::ToolCallParams>,
    ) -> String {
        let _ = params;
        command_error(
            "INTERNAL_ROUTING",
            "reaper_tool_call is dispatched by ServerHandler::call_tool; call it through the MCP tools/call endpoint",
        )
    }

    #[tool(
        description = r#"Batch create multiple track sends (sends array with source/dest tracks, volume_db, pan and MIDI channels) in one named undo step. All tracks, values and pairs validated before any send is created. Prefer this over repeated send_create or bridge_batch_execute for multi-send setup."#
    )]
    async fn send_batch_create(
        &self,
        Parameters(params): Parameters<RoutingApplyParams>,
    ) -> String {
        if params.sends.is_empty() {
            return command_error("INVALID_PARAMETER", "sends must be a non-empty array");
        }
        for (i, s) in params.sends.iter().enumerate() {
            if s.source_track < 0 || s.dest_track < 0 || s.source_track == s.dest_track {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("sends[{i}]: source/dest track indices >= 0 and must differ"),
                );
            }
            if s.volume_db.is_some_and(|v| !v.is_finite())
                || s.pan.is_some_and(|v| !(-1.0..=1.0).contains(&v))
            {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("sends[{i}]: volume_db finite and pan -1..1 required"),
                );
            }
            if s.midi_source_channel.is_some() != s.midi_dest_channel.is_some() {
                return command_error(
                    "INVALID_PARAMETER",
                    format!("sends[{i}]: give both midi_source_channel and midi_dest_channel"),
                );
            }
            for ch in [s.midi_source_channel, s.midi_dest_channel]
                .into_iter()
                .flatten()
            {
                if !(0..=31).contains(&ch) {
                    return command_error(
                        "VALUE_OUT_OF_RANGE",
                        format!("sends[{i}]: MIDI channels must be 0..31"),
                    );
                }
            }
        }
        self.execute_mutation(
            "routing.apply",
            json!({"sends": params.sends}),
            "routing_apply",
        )
        .await
    }

    #[tool(description = "Edit many existing track sends in ONE named undo step (up to 200 entries). Each entry has track_index (source track >= 0), send_index and any of volume_db, pan, mute, mode (post-fader/pre-fx/post-fx/pre-receive), phase_inverted, mono, src_chan, dest_chan (0=1/2, 2=3/4 sidechain...). All entries and values validated before writing; includes verified readback (channels, volume, mode). Use dest_chan=2 to move a sidechain target pair in batch. Supports dry_run.")]
    async fn send_batch_edit(&self, Parameters(params): Parameters<SendBatchEditParams>) -> String {
        if params.sends.is_empty() || params.sends.len() > 200 {
            return command_error("INVALID_PARAMETER", "sends must contain 1-200 entries");
        }
        for (i, s) in params.sends.iter().enumerate() {
            if s.track_index < 0 || s.send_index < 0 {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("sends[{i}]: track_index and send_index must be >= 0"),
                );
            }
            if s.volume_db.is_some_and(|v| !v.is_finite())
                || s.pan.is_some_and(|v| !(-1.0..=1.0).contains(&v))
            {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("sends[{i}]: volume_db must be finite and pan in -1..1"),
                );
            }
        }
        self.execute_mutation(
            "send.batch_edit",
            json!({"sends": params.sends, "dry_run": params.dry_run}),
            "send_batch_edit",
        )
        .await
    }

    #[tool(description = "Delete many track sends in ONE named undo step (up to 200 distinct {track_index, send_index} targets). All pairs validated before any removal and deleted per track in descending send_index order so indices cannot shift; verified by send-count readback. Supports dry_run.")]
    async fn send_batch_delete(&self, Parameters(params): Parameters<SendBatchDeleteParams>) -> String {
        if params.sends.is_empty() || params.sends.len() > 200 {
            return command_error("INVALID_PARAMETER", "sends must contain 1-200 entries");
        }
        for (i, s) in params.sends.iter().enumerate() {
            if s.track_index < 0 || s.send_index < 0 {
                return command_error(
                    "VALUE_OUT_OF_RANGE",
                    format!("sends[{i}]: track_index and send_index must be >= 0"),
                );
            }
        }
        self.execute_mutation(
            "send.batch_delete",
            json!({"sends": params.sends, "dry_run": params.dry_run}),
            "send_batch_delete",
        )
        .await
    }

    #[tool(
        description = r#"Configure multiple tracks at once (name, volume_db, pan, mute, solo, color RGB/hex, folder_depth, master_send) in one named undo with full track info readback, OR `append: [{name, volume_db, pan, mute}, ...]` to append N new tracks at the end without fillers and get exact `created_track_indices` back in order. All tracks validated before writing unless create_missing=true. Supports dry_run: true (same validation; returns per-track `tracks` list with track_index, will_create, before and planned `after` properties without writing or creating tracks). Live run returns `tracks` with full build_track_info readback. Prefer this over repeated track_write or bridge_batch_execute for multi-track setup."#
    )]
    async fn track_batch_configure(
        &self,
        Parameters(params): Parameters<TracksConfigureParams>,
    ) -> String {
        let args = match build_tracks_configure_args(&params) {
            Ok(a) => a,
            Err(msg) => return command_error("INVALID_PARAMETER", msg),
        };
        self.execute_mutation("tracks.configure", args, "tracks_configure")
            .await
    }

    #[tool(
        description = "Insert a smooth MIDI CC ramp between start_beat and end_beat (two CC events joined by a REAPER curve) with replace support and readback."
    )]
    async fn midi_insert_cc_ramp(
        &self,
        Parameters(params): Parameters<MidiInsertCcRampParams>,
    ) -> String {
        if params.cc < 0
            || params.cc > 127
            || !(0..=127).contains(&params.start_value)
            || !(0..=127).contains(&params.end_value)
        {
            return command_error("VALUE_OUT_OF_RANGE", "cc and values must be in 0..127");
        }
        if !params.start_beat.is_finite()
            || !params.end_beat.is_finite()
            || params.end_beat <= params.start_beat
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "end_beat must be finite and > start_beat",
            );
        }
        self.execute_mutation(
            "midi.insert_cc_ramp",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "cc": params.cc, "start_value": params.start_value, "end_value": params.end_value,
                "start_beat": params.start_beat, "end_beat": params.end_beat,
                "channel": params.channel, "shape": params.shape, "tension": params.tension,
                "replace": params.replace,
            }),
            "midi_insert_cc_ramp",
        )
        .await
    }

    #[tool(
        description = "Insert one pitch bend event (semitones within bend_range) at beat from item start."
    )]
    async fn midi_insert_pitch_bend(
        &self,
        Parameters(params): Parameters<MidiInsertPitchBendParams>,
    ) -> String {
        if !params.semitones.is_finite() || !params.beat.is_finite() || params.beat < 0.0 {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "semitones must be finite and beat >= 0",
            );
        }
        if params
            .bend_range
            .is_some_and(|b| !b.is_finite() || b <= 0.0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "bend_range must be > 0");
        }
        self.execute_mutation(
            "midi.insert_pitch_bend",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "semitones": params.semitones, "beat": params.beat, "bend_range": params.bend_range,
                "channel": params.channel, "shape": params.shape, "replace": params.replace,
            }),
            "midi_insert_pitch_bend",
        )
        .await
    }

    #[tool(
        description = "Insert a pitch bend ramp from start_semitones at start_beat to end_semitones at end_beat (scoop/bend curve)."
    )]
    async fn midi_insert_pitch_bend_ramp(
        &self,
        Parameters(params): Parameters<MidiInsertPitchBendRampParams>,
    ) -> String {
        if params.end_beat <= params.start_beat
            || !params.start_beat.is_finite()
            || !params.end_beat.is_finite()
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "start_beat/end_beat must be finite and end_beat > start_beat",
            );
        }
        self.execute_mutation(
            "midi.insert_pitch_bend_ramp",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "start_semitones": params.start_semitones, "end_semitones": params.end_semitones,
                "start_beat": params.start_beat, "end_beat": params.end_beat, "bend_range": params.bend_range,
                "channel": params.channel, "shape": params.shape, "tension": params.tension,
                "replace": params.replace,
            }),
            "midi_insert_pitch_bend_ramp",
        )
        .await
    }

    #[tool(
        description = "Insert channel aftertouch (pressure 0..127) or poly aftertouch when pitch given, at beat from item start."
    )]
    async fn midi_insert_aftertouch(
        &self,
        Parameters(params): Parameters<MidiInsertAftertouchParams>,
    ) -> String {
        if params.pressure < 0 || params.pressure > 127 {
            return command_error("VALUE_OUT_OF_RANGE", "pressure must be 0..127");
        }
        if params.pitch.is_some_and(|p| !(0..=127).contains(&p)) {
            return command_error("VALUE_OUT_OF_RANGE", "pitch must be 0..127 when given");
        }
        if !params.beat.is_finite() || params.beat < 0.0 {
            return command_error("VALUE_OUT_OF_RANGE", "beat must be >= 0 and finite");
        }
        self.execute_mutation(
            "midi.insert_aftertouch",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "pressure": params.pressure, "beat": params.beat, "pitch": params.pitch,
                "channel": params.channel, "shape": params.shape, "replace": params.replace,
            }),
            "midi_insert_aftertouch",
        )
        .await
    }

    #[tool(
        description = "Batch insert MIDI events (CC, pitch_bend, program_change, aftertouch and notes) in one named undo with full pre-validation. Pass item_index (global) for an existing item or omit item_index and pass track_index + position/length to create a new MIDI item (also creates a new MIDI item when item_index is omitted). Native events array."
    )]
    async fn midi_insert_events_batch(
        &self,
        Parameters(params): Parameters<MidiInsertEventsBatchParams>,
    ) -> String {
        if params.events.is_empty() {
            return command_error("INVALID_PARAMETER", "events must be non-empty");
        }
        if params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
            && params.track_index.is_none()
        {
            return command_error(
                "INVALID_PARAMETER",
                "track_index is required when item_index is omitted",
            );
        }
        self.execute_mutation(
            "midi.insert_events_batch",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "midi_insert_events_batch",
        )
        .await
    }

    #[tool(
        description = "List MIDI CC, pitch bend, program change and aftertouch events of an item (type/cc/channel/beat range filters, named fields). Read-only."
    )]
    async fn midi_get_events(&self, Parameters(params): Parameters<MidiGetEventsParams>) -> String {
        self.execute_read_only(
            "midi.get_events",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "type": params.event_type, "cc": params.cc, "channel": params.channel,
                "start_beat": params.start_beat, "end_beat": params.end_beat,
                "bend_range": params.bend_range, "fields": params.fields,
            }),
        )
        .await
    }

    #[tool(
        description = "Change one MIDI event from midi_get_events by event_index (value, beat, channel, shape, tension) with atomic rollback on failure."
    )]
    async fn midi_set_event(&self, Parameters(params): Parameters<MidiSetEventParams>) -> String {
        if params.event_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "event_index must be >= 0");
        }
        let has_edit = params.value.is_some()
            || params.beat.is_some()
            || params.channel.is_some()
            || params.shape.is_some()
            || params.tension.is_some();
        if !has_edit {
            return command_error("INVALID_PARAMETER", "Give at least one edit field");
        }
        self.execute_mutation(
            "midi.set_event",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "event_index": params.event_index, "value": params.value, "beat": params.beat,
                "channel": params.channel, "shape": params.shape, "tension": params.tension,
                "bend_range": params.bend_range, "replace": params.replace,
            }),
            "midi_set_event",
        )
        .await
    }

    #[tool(
        name = "midi_delete_events",
        description = r#"Delete matching MIDI CC/bend/program/aftertouch events (never notes) by type/cc/channel/beat filter, or delete one event by event_index. To delete MIDI notes use midi_delete_note or midi_delete_all_notes."#
    )]
    async fn midi_delete_events(
        &self,
        Parameters(params): Parameters<MidiDeleteEventsParams>,
    ) -> String {
        if params.event_index.is_some_and(|i| i < 0)
            || params.cc.is_some_and(|c| !(0..=127).contains(&c))
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "event_index >= 0 and cc in 0..127 required",
            );
        }
        self.execute_mutation(
            "midi.delete_events",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "type": params.event_type, "cc": params.cc, "channel": params.channel,
                "start_beat": params.start_beat, "end_beat": params.end_beat,
                "event_index": params.event_index,
            }),
            "midi_delete_events",
        )
        .await
    }
    #[tool(
        description = "Transpose MIDI notes by semitones with filter and out-of-range skip count readback."
    )]
    async fn midi_transpose(&self, Parameters(params): Parameters<MidiTransposeParams>) -> String {
        if params.semitones < -127 || params.semitones > 127 {
            return command_error("VALUE_OUT_OF_RANGE", "semitones must be -127..127");
        }
        self.execute_mutation(
            "midi.transpose",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "semitones": params.semitones,
            }),
            "midi_transpose",
        )
        .await
    }

    #[tool(
        description = "Nudge MIDI notes in time by amount_beats preserving note lengths; clamps before item start and counts out-of-bounds."
    )]
    async fn midi_nudge(&self, Parameters(params): Parameters<MidiNudgeParams>) -> String {
        if !params.amount_beats.is_finite() {
            return command_error("VALUE_OUT_OF_RANGE", "amount_beats must be finite");
        }
        self.execute_mutation(
            "midi.nudge",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "amount_beats": params.amount_beats,
            }),
            "midi_nudge",
        )
        .await
    }

    #[tool(
        description = "Apply a linear velocity ramp across matching notes by onset (chords share velocity), clamped to 1..127."
    )]
    async fn midi_ramp_velocity(
        &self,
        Parameters(params): Parameters<MidiRampVelocityParams>,
    ) -> String {
        if !(0..=127).contains(&params.start_velocity) || !(0..=127).contains(&params.end_velocity)
        {
            return command_error("VALUE_OUT_OF_RANGE", "start/end velocity must be 0..127");
        }
        self.execute_mutation(
            "midi.ramp_velocity",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "start_velocity": params.start_velocity, "end_velocity": params.end_velocity,
            }),
            "midi_ramp_velocity",
        )
        .await
    }

    #[tool(
        description = "Scale MIDI note velocities: multiply by ratio, set to fixed value, or compress toward pivot; results clamp to 1..127."
    )]
    async fn midi_scale_velocity(
        &self,
        Parameters(params): Parameters<MidiScaleVelocityParams>,
    ) -> String {
        self.execute_mutation(
            "midi.scale_velocity",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "mode": params.mode, "ratio": params.ratio, "value": params.value, "pivot": params.pivot,
            }),
            "midi_scale_velocity",
        )
        .await
    }

    #[tool(
        description = "Strum chord groups by staggering onsets over spread_beats (direction up/down) preserving note lengths."
    )]
    async fn midi_strum(&self, Parameters(params): Parameters<MidiStrumParams>) -> String {
        if !params.spread_beats.is_finite() || params.spread_beats < 0.0 {
            return command_error("VALUE_OUT_OF_RANGE", "spread_beats must be >= 0");
        }
        self.execute_mutation(
            "midi.strum",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "spread_beats": params.spread_beats, "direction": params.direction, "chord_window_beats": params.chord_window_beats,
            }),
            "midi_strum",
        )
        .await
    }

    #[tool(
        description = "Snap off-key MIDI notes onto a named or custom scale (root 0..11, direction up/down/nearest), leaving in-scale notes untouched."
    )]
    async fn midi_snap_to_scale(
        &self,
        Parameters(params): Parameters<MidiSnapToScaleParams>,
    ) -> String {
        if !(0..=11).contains(&params.root) {
            return command_error("VALUE_OUT_OF_RANGE", "root pitch class must be 0..11");
        }
        self.execute_mutation(
            "midi.snap_to_scale",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "root": params.root, "mode": params.mode, "direction": params.direction,
            }),
            "midi_snap_to_scale",
        )
        .await
    }

    #[tool(
        description = "Stretch or compress MIDI timing rigidly around pivot_beat by factor (half-time, double-time, etc.)."
    )]
    async fn midi_stretch(&self, Parameters(params): Parameters<MidiStretchParams>) -> String {
        if !params.factor.is_finite() || params.factor <= 0.0 {
            return command_error("VALUE_OUT_OF_RANGE", "factor must be > 0");
        }
        self.execute_mutation(
            "midi.stretch",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "factor": params.factor, "pivot_beat": params.pivot_beat,
            }),
            "midi_stretch",
        )
        .await
    }

    #[tool(
        description = "Close gaps between notes (legato connect) or set fixed note length; starts never move."
    )]
    async fn midi_legato(&self, Parameters(params): Parameters<MidiLegatoParams>) -> String {
        self.execute_mutation(
            "midi.legato",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "mode": params.mode, "voice": params.voice, "max_gap_beats": params.max_gap_beats, "length_beats": params.length_beats,
            }),
            "midi_legato",
        )
        .await
    }

    #[tool(
        description = "Remove or trim overlapping same-pitch/same-channel notes (dedupe identical onsets; chords on other pitches untouched)."
    )]
    async fn midi_remove_overlaps(
        &self,
        Parameters(params): Parameters<MidiRemoveOverlapsParams>,
    ) -> String {
        self.execute_mutation(
            "midi.remove_overlaps",
            json!({
                "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()), "track_index": params.track_index,
                "pitch_low": params.pitch_low, "pitch_high": params.pitch_high, "start_beat": params.start_beat, "end_beat": params.end_beat, "channel": params.channel, "return_notes": params.return_notes,
                "mode": params.mode, "min_length_beats": params.min_length_beats,
            }),
            "midi_remove_overlaps",
        )
        .await
    }

    #[tool(
        description = "Summarize MIDI notes bar by bar on a track (or one global item_index): note counts, pitch sets, low/high notes, average velocity and pitch-set change bars. Read-only."
    )]
    async fn midi_summarize_by_bar(
        &self,
        Parameters(params): Parameters<MidiSummarizeByBarParams>,
    ) -> String {
        if params.track_index.is_none()
            && params.item_index.is_none()
            && params.item_guid.is_none()
            && params.guid.is_none()
        {
            return command_error("INVALID_PARAMETER", "Give track_index or item_index");
        }
        if params
            .drum_names
            .as_deref()
            .is_some_and(|d| !matches!(d, "auto" | "gm" | "none"))
        {
            return command_error("INVALID_PARAMETER", "drum_names must be auto, gm or none");
        }
        self.execute_read_only(
            "midi.summarize_by_bar",
            json!({
                "track_index": params.track_index, "item_index": params.item_index, "item_guid": params.item_guid.as_ref().or(params.guid.as_ref()),
                "start_bar": params.start_bar, "end_bar": params.end_bar,
                "drum_names": params.drum_names,
            }),
        )
        .await
    }

    #[tool(
        description = "Replace CC automation curves in a [start_time, end_time] range with explicit CC points on matching tracks (notes untouched), leaving omitted CC tracks cleared. Native track/cc arrays or tracks='all'."
    )]
    async fn midi_rewrite_cc(&self, Parameters(params): Parameters<MidiRewriteCcParams>) -> String {
        if !params.start_time.is_finite()
            || !params.end_time.is_finite()
            || params.start_time < 0.0
            || params.end_time <= params.start_time
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "start_time >= 0 and end_time > start_time required",
            );
        }
        self.execute_mutation(
            "midi.rewrite_cc",
            json!({"tracks": params.tracks, "start_time": params.start_time, "end_time": params.end_time}),
            "midi_rewrite_cc",
        )
        .await
    }

    #[tool(
        description = "Atomically replace MIDI notes within a beat/second range on a track without wiping unrelated items or regions. Deletes notes starting/overlapping the range on overlapping MIDI items, then inserts the provided notes (offsets relative to range start in notes[].start/duration). Safer alternative to midi_wipe_all for rebuilding a drum section. Supports dry_run and one undo block. Optional `expected_revision_hash` (alias `if_match_revision`) checks the primary target take (the item covering the full range, else first overlapping MIDI item) against a hash from `midi_get_notes.revision_hash`; mismatch returns STALE_MIDI_REVISION before any note deletion. dry_run also returns `target_item_index` and `target_revision_hash`."
    )]
    async fn midi_replace_range(
        &self,
        Parameters(params): Parameters<MidiReplaceRangeParams>,
    ) -> String {
        if params.track_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= 0");
        }
        if !params.start_beats.is_finite()
            || !params.end_beats.is_finite()
            || params.start_beats < 0.0
            || params.end_beats <= params.start_beats
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "Require 0 <= start_beats < end_beats (finite)",
            );
        }
        if let Some(u) = params.time_unit.as_deref()
            && u != "beats"
            && u != "seconds"
        {
            return command_error(
                "INVALID_PARAMETER",
                "time_unit must be 'beats' or 'seconds'",
            );
        }
        if !params.notes.is_array() && !params.notes.is_string() {
            return command_error(
                "INVALID_PARAMETER",
                "notes must be a JSON array (or JSON-encoded array string)",
            );
        }
        self.execute_mutation(
            "midi.replace_range",
            json!({
                "track_index": params.track_index,
                "start_beats": params.start_beats,
                "end_beats": params.end_beats,
                "notes": params.notes,
                "time_unit": params.time_unit.unwrap_or_else(|| "beats".into()),
                "dry_run": params.dry_run,
                "expected_revision_hash": params.expected_revision_hash.as_ref().or(params.if_match_revision.as_ref()),
            }),
            "midi_replace_range",
        )
        .await
    }

    #[tool(
        description = "Inspect the drum MIDI note mapping context for a track's drum VSTi: returns standard GM role->pitch reference (kick=36, snare=38, hat=42, toms, cymbals), instrument FX info and matching drum-related FX parameter hints. Notes: AD2/Kontakt internal note maps live inside plugin state and are not exposed to ReaScript, so GM pitches are the baseline unless remapped. Read-only."
    )]
    async fn instrument_drum_map(
        &self,
        Parameters(params): Parameters<InstrumentDrumMapParams>,
    ) -> String {
        if params.track_index < 0 {
            return command_error("VALUE_OUT_OF_RANGE", "track_index must be >= 0");
        }
        if params.fx_index.is_some_and(|i| i < 0) {
            return command_error("VALUE_OUT_OF_RANGE", "fx_index must be >= 0 when given");
        }
        self.execute_read_only(
            "instrument.drum_map",
            json!({"track_index": params.track_index, "fx_index": params.fx_index}),
        )
        .await
    }

    #[tool(
        description = "Delete MIDI items (active take MIDI only; audio items untouched) on given track_indices or all tracks when omitted. Optional clear_markers=true also clears markers/regions. Full pre-validation and undo."
    )]
    async fn midi_wipe_all(&self, Parameters(params): Parameters<MidiWipeAllParams>) -> String {
        if params.track_indices.as_ref().is_some_and(Vec::is_empty)
            || params
                .track_indices
                .as_ref()
                .is_some_and(|v| v.iter().any(|&i| i < 0))
        {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "track_indices must be non-empty with values >= 0 when provided",
            );
        }
        self.execute_mutation(
            "midi.wipe_all",
            json!({"track_indices": params.track_indices, "clear_markers": params.clear_markers}),
            "midi_wipe_all",
        )
        .await
    }

    #[tool(
        description = "Search REAPER's action list by query words (matches name and _SWS/_RS named IDs) with paging and toggle states. Read-only."
    )]
    async fn action_list(&self, Parameters(params): Parameters<ActionListParams>) -> String {
        if params.limit.is_some_and(|l| !(1..=200).contains(&l))
            || params.offset.is_some_and(|o| o < 0)
        {
            return command_error("VALUE_OUT_OF_RANGE", "limit must be 1..200 and offset >= 0");
        }
        self.execute_read_only(
            "action.list",
            json!({"query": params.query, "section": params.section, "limit": params.limit, "offset": params.offset}),
        )
        .await
    }

    #[tool(
        description = "Run a REAPER action by command_id/action_id, named_id (_RS/_SWS) or action_name. Refuses Quit REAPER, closing all ReaScripts and irreversible file-deleting actions; file-writing actions require allow_disk_write=true. Supports dry_run."
    )]
    async fn action_run(&self, Parameters(params): Parameters<ActionRunParams>) -> String {
        let has_sel = params.command_id.is_some()
            || params.action_id.is_some()
            || params.named_id.is_some()
            || params.action_name.is_some();
        if !has_sel {
            return command_error(
                "INVALID_PARAMETER",
                "Provide command_id/action_id, named_id or action_name",
            );
        }
        if params.command_id.is_some_and(|c| c <= 0) || params.action_id.is_some_and(|c| c <= 0) {
            return command_error(
                "VALUE_OUT_OF_RANGE",
                "command IDs must be positive integers",
            );
        }
        self.execute_bridge(
            "action.run",
            json!({
                "command_id": params.command_id, "action_id": params.action_id,
                "named_id": params.named_id, "action_name": params.action_name,
                "section": params.section, "allow_disk_write": params.allow_disk_write,
                "dry_run": params.dry_run,
            }),
            Some("MCP: action_run".into()),
        )
        .await
    }

    #[tool(
        description = "Zoom arrange view to whole project (mode=project) or time selection (mode=selection, fails cleanly when no selection)."
    )]
    async fn view_zoom(&self, Parameters(params): Parameters<ViewZoomParams>) -> String {
        if !matches!(params.mode.as_str(), "project" | "selection") {
            return command_error("INVALID_PARAMETER", "mode must be project or selection");
        }
        self.execute_bridge(
            "view.zoom",
            json!({"mode": params.mode, "dry_run": params.dry_run}),
            None,
        )
        .await
    }

    #[tool(
        description = r#"Low-level batch of bridge commands in ONE bridge roundtrip and ONE undo block. Names with DOTS are passed straight to bridge handlers; underscore-style names (e.g. `fx_eq_set_band` -> `fx.eq_set_band`, `take_fx_set_param` -> `take_fx.set_param`, `item_batch_apply` -> `item.apply_batch`, `track_batch_configure` -> `tracks.configure`, legacy aliases and `track_write` with action) are auto-resolved in Rust when they map unambiguously to a real bridge handler with the SAME args shape (response `data.command_resolution` lists translated names; unknown/ambiguous names fail with INVALID_PARAMETER before touching REAPER — use `reaper_tool_call(calls=[...])` for domain tools needing argument translation or `reaper_tool_describe` when dot name is non-obvious). Batch executes in ONE bridge roundtrip and ONE undo block labeled MCP: batch_execute (~8x faster than sequential MCP calls for 12+ FX/EQ edits). Validation and failure semantics: Validates command names and argument object structure before execution; on a step failure, default stop_on_error=true stops after that step (by default already-completed earlier steps are NOT rolled back automatically, only grouped in the shared MCP: batch_execute undo block). Pass `atomic: true` to automatically undo/roll back prior completed steps on failure (`rolled_back` and `undone_steps` in response; `atomic` implies stop_on_error=true). Returns success=false, failed_index, rolled_back and an errors array. Supports dry_run. Prefer dedicated MCP tools when one exists (item_batch_apply, marker_batch_apply, track_batch_configure) or typed `reaper_tool_call` `calls` for atomic cross-tool transactions with Rust schema validation."#
    )]
    async fn bridge_batch_execute(
        &self,
        Parameters(params): Parameters<BatchExecuteParams>,
    ) -> String {
        let (val, resolution_log) = match build_bridge_batch_args(&params) {
            Ok(v) => v,
            Err(msg) => return command_error("INVALID_PARAMETER", msg),
        };
        let raw = self
            .execute_bridge_with_timeout(
                "batch.execute",
                val,
                Some("MCP: batch_execute".into()),
                Duration::from_secs(120),
            )
            .await;
        if resolution_log.is_empty() {
            return raw;
        }
        if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
            && let Some(d) = payload.get_mut("data").and_then(Value::as_object_mut)
        {
            d.insert("command_resolution".into(), Value::Array(resolution_log));
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }
        raw
    }

    #[tool(
        description = "Read the agent guide. Pass topic to fetch ONE small section (~2-12 KB) instead of the full ~57 KB guide: overview (compact quick guide: topic index + safety rules + unit conventions), safety, conventions, concepts, tools, adapters, api, config, workflows, troubleshooting, logs, reporting, install. Omit topic only when you need the entire guide. Read-only, served directly from memory."
    )]
    async fn reaper_guide(&self, Parameters(params): Parameters<GuideParams>) -> String {
        let topic_keys = guide::GUIDE_TOPIC_KEYS;
        if let Some(topic) = params.topic.as_deref()
            && !topic.trim().is_empty()
        {
            match guide::guide_for_topic(topic) {
                Some(section) => {
                    return serde_json::to_string_pretty(&json!({
                        "success": true,
                        "format": "markdown",
                        "topic": topic,
                        "available_topics": topic_keys,
                        "guide_markdown": section,
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }
                None => {
                    return serde_json::to_string_pretty(&json!({
                        "success": false,
                        "error": {"code": "UNKNOWN_TOPIC", "message": format!("Unknown reaper_guide topic '{topic}'"), "available_topics": topic_keys},
                        "available_topics": topic_keys,
                    }))
                    .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
                }
            }
        }
        let payload = json!({
            "success": true,
            "format": "markdown",
            "topics": [
                "what_is_reaper", "concepts", "tool_map", "conventions",
                "adapters_lua_eel2", "safety_rules", "reaper_api_catalog",
                "workflows", "troubleshooting"
            ],
            "section_topics": topic_keys,
            "tip": "Call reaper_guide with topic='overview' (or another section topic) to read only a small slice instead of this full guide.",
            "guide_markdown": guide::REAPER_USAGE_GUIDE,
        });
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|_| r#"{"success":false}"#.to_string())
    }

    #[tool(
        description = r#"Read and aggregate the MCP server operation journal (operations.jsonl) directly from disk — works even when REAPER or bridges are hung or offline. Classifies succeeded/failed/unfinished tool calls with error_code, outcome_unknown and diagnosis_hint. Use bridge_get_logs for raw bridge text logs and queue state. Read-only."#
    )]
    async fn bridge_get_operation_log(
        &self,
        Parameters(params): Parameters<GetOperationLogParams>,
    ) -> String {
        let log_path = self.operation_logger.path().to_path_buf();
        let query = OperationLogQuery {
            limit: params.limit.unwrap_or(50).clamp(1, 500),
            offset: params.offset.unwrap_or(0),
            only_errors: params.only_errors,
            tool_filter: params.tool,
            operation_kind: params.operation_kind,
            include_arguments: params.include_arguments,
            include_results: params.include_results,
            since_unix_ms: params.since_unix_ms,
        };
        let result =
            tokio::task::spawn_blocking(move || logs::query_operation_log(&log_path, &query)).await;
        let payload = result.unwrap_or_else(
            |e| json!({"ok": false, "error": format!("log query task failed: {e}")}),
        );
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string())
    }

    #[tool(
        description = r#"Read bridge logs and live bridge file state directly from disk without talking to REAPER (works even when bridges or REAPER are unresponsive): Lua bridge.log tail with optional error-only filter, heartbeat age/alive, pending inbox queue and stuck processing commands. Use bridge_get_operation_log for failed MCP tool call history. Read-only."#
    )]
    async fn bridge_get_logs(&self, Parameters(params): Parameters<GetBridgeLogsParams>) -> String {
        let bridge_root = self.bridge.root().to_path_buf();
        let source = match params.source.as_deref() {
            Some("lua") => "lua",
            Some("eel2") => "eel2",
            _ => "all",
        };
        let tail = params.tail_lines.unwrap_or(80);
        let only_err = params.only_error_lines;
        let result = tokio::task::spawn_blocking(move || {
            logs::read_bridge_diagnostics(&bridge_root, source, tail, only_err)
        })
        .await;
        let payload = result.unwrap_or_else(
            |e| json!({"ok": false, "error": format!("bridge logs task failed: {e}")}),
        );
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string())
    }

    #[tool(
        description = r#"Ensure REAPER bridges are installed, registered for REAPER startup and running with current build. Safe on already-running REAPER: delegates a tiny heartbeat-checking bootstrap script without restarting REAPER or touching project tracks, after a short startup grace window so concurrent __startup.lua starts are not duplicated. Detects stale running bridge builds via heartbeat script hashes; when stale and reload_stale_bridges is false (default), returns restart_required=true with instructions instead of silently claiming everything is fine. Pass reload_stale_bridges=true to cooperatively stop stale bridge loops and reload updated scripts in place (serializes with all other setup/bootstrap calls on the shared cross-process auto_setup.lock, skips auto-setup rate-limit and never launches or restarts REAPER; stale/dead/0-byte lock files are reclaimed automatically). If Lua bridge is dead and reload via spawn fails, bridge_run_script_file can also launch scripts through the surviving bridge. allow_reaper_restart defaults false and full REAPER process restarts are never forced. Render/job-aware guard: skips cleanly with `{ok:false, skipped:true, reason:"render_or_job_in_progress", active_job_ids:[...]}` (success=true, no MCP error) instead of bootstrapping during renders/modals, and never spawns a second reaper.exe when REAPER is already running (`bridge_unreachable_while_reaper_running` if no bridge loop survives to delegate through). Startup background auto-setup can be disabled per server process via `--no-startup-auto-setup` or env `REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1`."#
    )]
    async fn reaper_setup(&self, Parameters(params): Parameters<ReaperSetupParams>) -> String {
        let opts = setup::SetupOptions {
            launch_reaper: params.launch_reaper.unwrap_or(true),
            ensure_autostart: params.ensure_autostart.unwrap_or(true),
            dry_run: params.dry_run,
            reload_stale_bridges: params.reload_stale_bridges.unwrap_or(false),
            allow_reaper_restart: params.allow_reaper_restart.unwrap_or(false),
            ..Default::default()
        };
        let result = tokio::task::spawn_blocking(move || setup::run_auto_setup(&opts)).await;
        let payload = match result {
            Ok(Ok(report)) => {
                let mut v = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
                v["success"] = Value::Bool(report.ok || report.skipped);
                v
            }
            Ok(Err(error)) => json!({"success": false, "error": {"message": error.to_string()}}),
            Err(join_error) => {
                json!({"success": false, "error": {"message": format!("setup task failed: {join_error}")}})
            }
        };
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|_| r#"{"success":false}"#.to_string())
    }

    #[tool(
        name = "reaper_api_list",
        description = r#"List the built-in catalog of verified ReaScript API methods (names, categories, mutating flags, positional input kinds, EEL2 and Lua signatures). Filter by exact method, category, mutating, or case-insensitive search (alias query) over method name/description; unknown argument names are rejected. Use to find a method for reaper_api_call only when no dedicated domain tool exists. Read-only."#
    )]
    async fn reaper_api_list(&self, Parameters(params): Parameters<ReaperApiListParams>) -> String {
        let mut params = params;
        if params.search.is_none() && params.query.is_some() {
            params.search = params.query.clone();
        }
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_read_only("reaper.api_list", args).await
    }

    #[tool(
        name = "reaper_api_call",
        description = r#"Escape hatch: call a single ReaScript API method from the verified catalog by name with positional args matching reaper_api_list `inputs` positions (note `inputs` omits implicit project/out_num/out_string slots — pass values at the compacted `position` indices listed in `inputs`; missing out_num pointer inputs are initialized to 0 and returned in `out`). Use ONLY when no dedicated domain tool covers the operation. Validates all inputs before execution; read-only methods and GetSet* calls with their set/isSet flag false never create undo steps; mutating methods support dry_run. Result shape: {method, ret, out}. Discover methods via reaper_api_list. In compact reaper_tool_call, pure methods with mutating=false (plus GetSet* with set/isSet flag false, GetSetRepeat* val=-1, Track_GetPeakHoldDB with clear=false and MIDIEditorFlagsForTrack with is_set=false) skip the describe-first guard because they are read-only."#
    )]
    async fn reaper_api_call(&self, Parameters(params): Parameters<ReaperApiCallParams>) -> String {
        if params.method.trim().is_empty() {
            return command_error("INVALID_PARAMETER", "method must be a non-empty string");
        }
        if let Some(args) = &params.args
            && !args.is_array()
            && !args.is_string()
            && !args.is_null()
        {
            return command_error(
                "INVALID_PARAMETER",
                "args must be an array or a JSON array string",
            );
        }
        let val = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_mutation("reaper.api_call", val, "reaper_api_call")
            .await
    }

    #[tool(
        description = "Search and list verified global REAPER Preferences keys (reaper.ini config variables, live audio device info and read-only [audioconfig] ini keys) with titles, types, ranges, risk, requires_restart and optional live values. Read-only; global Preferences are NOT covered by project_undo."
    )]
    async fn config_list_keys(
        &self,
        Parameters(params): Parameters<ConfigListKeysParams>,
    ) -> String {
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_read_only("config.list_keys", args).await
    }

    #[tool(
        description = "Read global REAPER Preferences by keys/category/search (or SRM log setting key srm.log.max_result_bytes / category=srm_server, offline). Returns keys[{key,value,found,known,...}], ini_path, audio_status. Read-only."
    )]
    async fn config_get(&self, Parameters(params): Parameters<ConfigGetParams>) -> String {
        if let Some(keys) = &params.keys
            && !keys.is_array()
            && !keys.is_string()
            && !keys.is_null()
        {
            return command_error(
                "INVALID_PARAMETER",
                "keys must be an array of strings or a JSON array string",
            );
        }
        let srm_key = crate::logging::SRM_LOG_MAX_RESULT_KEY;
        if params.category.as_deref() == Some("srm_server") {
            return self.srm_config_get_local_response();
        }
        let key_list: Option<Vec<String>> = params.keys.as_ref().and_then(parse_string_list_value);
        if let Some(list) = &key_list
            && !list.is_empty()
            && list.iter().all(|k| k == srm_key)
        {
            return self.srm_config_get_local_response();
        }
        if let Some(list) = &key_list
            && list.iter().any(|k| k == srm_key)
            && list.iter().any(|k| k != srm_key)
        {
            let non_srm: Vec<String> = list
                .iter()
                .filter(|k| k.as_str() != srm_key)
                .cloned()
                .collect();
            let mut args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
            args["keys"] = json!(non_srm);
            let raw = self.execute_read_only("config.get", args).await;
            if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
                && payload.get("success").and_then(Value::as_bool) == Some(true)
                && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
            {
                let keys_arr = data.entry("keys").or_insert_with(|| json!([]));
                if let Some(arr) = keys_arr.as_array_mut() {
                    arr.push(self.srm_config_row());
                }
                if let Some(n) = data.get("keys").and_then(Value::as_array).map(Vec::len) {
                    data.insert("count".into(), json!(n));
                }
                return serde_json::to_string_pretty(&payload).unwrap_or(raw);
            }
            return raw;
        }
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_read_only("config.get", args).await
    }

    #[tool(
        description = "Change global REAPER Preferences (or SRM setting srm.log.max_result_bytes 1024..10485760 in srm_server_settings.json, live-applied). Validates values/ranges before write; auto-backups snapshots (revert via config_restore backup_id; NOT project_undo). High-risk/raw keys and reinit_audio=true need confirm=true; dry_run=true previews plan. SRM key: dry_run supported, undo_supported=false."
    )]
    async fn config_set(&self, Parameters(params): Parameters<ConfigSetParams>) -> String {
        if let Some(p) = params.persist
            && !(0..=3).contains(&p)
        {
            return command_error("INVALID_PARAMETER", "persist must be integer 0..3");
        }
        if let Some(entries) = &params.entries
            && !entries.is_array()
            && !entries.is_string()
            && !entries.is_null()
        {
            return command_error(
                "INVALID_PARAMETER",
                "entries must be an array of objects or a JSON array string",
            );
        }
        let srm_key = crate::logging::SRM_LOG_MAX_RESULT_KEY;
        let raw_entries: Vec<Value> = if let Some(k) = &params.key {
            vec![json!({"key": k, "value": params.value.clone().unwrap_or(Value::Null)})]
        } else if let Some(ev) = &params.entries {
            parse_entries_value(ev).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut srm_vals: Vec<Value> = Vec::new();
        let mut rest_entries: Vec<Value> = Vec::new();
        for e in &raw_entries {
            if e.get("key").and_then(Value::as_str) == Some(srm_key) {
                srm_vals.push(e.get("value").cloned().unwrap_or(Value::Null));
            } else {
                rest_entries.push(e.clone());
            }
        }
        if !srm_vals.is_empty() {
            let mut parsed_vals: Vec<usize> = Vec::new();
            for v in &srm_vals {
                let n = v
                    .as_u64()
                    .or_else(|| {
                        v.as_f64()
                            .filter(|f| f.is_finite() && f.fract() == 0.0)
                            .map(|f| f as u64)
                    })
                    .and_then(|n| usize::try_from(n).ok());
                match n.filter(|n| (1024..=10_485_760).contains(n)) {
                    Some(valid) => parsed_vals.push(valid),
                    None => {
                        return command_error(
                            "INVALID_PARAMETER",
                            format!(
                                "{srm_key} must be an integer in 1024..10485760 (1 KiB..10 MiB)"
                            ),
                        );
                    }
                }
            }
            let mut applied_rows: Vec<Value> = Vec::new();
            for new_val in parsed_vals {
                let old_val = self.operation_logger.max_result_bytes();
                if params.dry_run != Some(true)
                    && let Err(e) = self.operation_logger.set_max_result_bytes(new_val)
                {
                    return command_error(
                        "SRM_CONFIG_WRITE_FAILED",
                        format!("Failed to persist {srm_key} to disk: {e}"),
                    );
                }
                applied_rows.push(json!({
                    "key": srm_key, "old_value": old_val, "new_value": new_val, "value": new_val,
                    "verified": params.dry_run != Some(true),
                }));
            }
            if rest_entries.is_empty() {
                let dry = params.dry_run == Some(true);
                return serde_json::to_string_pretty(&json!({
                    "success": true,
                    "engine": "rust_disk",
                    "data": {
                        "dry_run": dry,
                        "applied": if dry { 0 } else { applied_rows.len() },
                        "would_apply_count": if dry { json!(applied_rows.len()) } else { Value::Null },
                        "verified": !dry,
                        "undo_supported": false,
                        "entries": applied_rows,
                        "path": crate::logging::srm_settings_file(self.operation_logger.path()).to_string_lossy(),
                        "note": if dry {
                            "Dry run plan only — nothing written. SRM settings are not covered by project_undo or config_restore; revert by setting old_value back."
                        } else {
                            "SRM server setting saved and applied immediately (not covered by project_undo or config_restore; revert by setting old_value back)."
                        },
                    }
                }))
                .unwrap_or_else(|_| r#"{"success":false}"#.to_string());
            }
            let mut args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
            args["entries"] = json!(rest_entries);
            args["key"] = Value::Null;
            args["value"] = Value::Null;
            let raw = self.execute_config_command("config.set", args).await;
            if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert("srm_entries".into(), Value::Array(applied_rows));
                if let Ok(text) = serde_json::to_string_pretty(&payload) {
                    return text;
                }
            }
            return raw;
        }
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_config_command("config.set", args).await
    }

    #[tool(
        description = "Restore global REAPER Preferences keys from a snapshot backup_id created by config.set (or shown by config_backups). Writes a pre-restore safety snapshot first, sets old values back and verifies via readback. High-risk/raw snapshots require confirm=true; dry_run=true previews without writing. Global Preferences are NOT covered by project_undo."
    )]
    async fn config_restore(&self, Parameters(params): Parameters<ConfigRestoreParams>) -> String {
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_config_command("config.restore", args).await
    }

    #[tool(
        description = "List recent global Preferences config snapshots (newest first, up to 50 kept) or fetch one full snapshot by backup_id. Read-only; works without contacting REAPER beyond file reads via bridge."
    )]
    async fn config_backups(&self, Parameters(params): Parameters<ConfigBackupsParams>) -> String {
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        self.execute_config_command("config.backups", args).await
    }

    #[tool(
        description = "Query live capabilities of both Lua and native EEL2 bridge adapters directly on their roots, plus native EEL2 routing count. Read-only."
    )]
    async fn bridge_get_capabilities(&self) -> String {
        let lua_client = BridgeClient::with_root(self.bridge.root().to_path_buf());
        let eel_client = BridgeClient::with_root(self.bridge.eel2_root().to_path_buf());
        let lua_req = lua_client.new_request("bridge.capabilities", json!({}));
        let eel_req = eel_client.new_request("bridge.capabilities", json!({}));
        let (lua_res, eel_res) = tokio::join!(
            lua_client.execute_with_timeout(lua_req, Duration::from_secs(5)),
            eel_client.execute_with_timeout(eel_req, Duration::from_secs(5)),
        );
        let lua_json = match lua_res {
            Ok(resp) if resp.ok => json!({"ok": true, "engine": resp.engine, "data": resp.data}),
            Ok(resp) => json!({"ok": false, "error": resp.error}),
            Err(err) => {
                json!({"ok": false, "error": {"code": "BRIDGE_TRANSPORT_ERROR", "message": err.to_string()}})
            }
        };
        let eel_json = match eel_res {
            Ok(resp) if resp.ok => json!({"ok": true, "engine": resp.engine, "data": resp.data}),
            Ok(resp) => json!({"ok": false, "error": resp.error}),
            Err(err) => {
                json!({"ok": false, "error": {"code": "BRIDGE_TRANSPORT_ERROR", "message": err.to_string()}})
            }
        };
        let status = serde_json::to_value(self.bridge.status().await).unwrap_or_else(|_| json!({}));
        let payload = json!({
            "success": true,
            "active_adapter": status.get("adapter").cloned().unwrap_or(Value::Null),
            "native_eel2_routed_commands": EEL2_NATIVE_COMMANDS.len(),
            "eel2_safety_lua_fallback_commands": crate::bridge::EEL2_SAFETY_LUA_FALLBACK,
            "lua": lua_json,
            "eel2": eel_json,
        });
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|err| format!("{{\"success\":false,\"error\":\"{err}\"}}"))
    }

    #[tool(
        name = "script_run",
        description = r#"Escape hatch: run trusted Lua script source (code) or a .lua file (absolute path, or relative path under REAPER Scripts without '..') synchronously with ReaScript API. NEVER use script_run to start, restart or reload bridge scripts — its sandbox blocks reaper.defer, so a bridge launched or removed here dies and cannot restart (use reaper_setup(reload_stale_bridges=true) or bridge_run_script_file with engine="lua"/"eel2" on the surviving bridge instead). Exposes a whitelisted sandbox environment (reaper proxy blocking defer/atexit/runloop, no raw _G/package/debug.sethook access, no os.exit/os.execute) plus pure json.encode/json.decode. Enforces timeout via instruction hooks on main and script-created coroutines, groups changes into one undo block (on runtime error/timeout partial edits stay in that one named undo block (revert via project_undo or pass atomic_undo=true); failures return structured error codes SCRIPT_FAILED / SCRIPT_TIMEOUT / ACTION_BLOCKED with error.partial_effects (computed from GetProjectStateChangeCount delta), error.warnings, error.blocked_actions, error.output_tail, error.undo_label, error.rolled_back and pre_execution=false — never read script_run failure as a guaranteed no-op). dry_run checks file readability and Lua syntax without running. OUTPUT SHAPE: read data.return_value (FIRST Lua return value; return one value/table — data.return_count shows how many were returned) and data.output (captured print and ShowConsoleMsg), plus data.ran, data.return_count. TABLES IN return_value: contiguous Lua arrays (keys 1..n, no other keys) become real JSON arrays; empty tables {} serialize as JSON objects {} (not []), and mixed tables (numeric + string keys, e.g. {1, 2, count=2}) become string-keyed JSON objects with "1"/"2" keys — return a dense 1-based list with no extra keys when you want a JSON array. Lua multi-return trap: reaper.GetTrackName, TrackFX_GetFXName, GetSetMediaTrackInfo_String return (boolean_ok, string) — always write `local _, name = reaper.GetTrackName(tr)`, never `local name = ...` (which is boolean true). Global `args` and vararg carry `args` input. String literals: standard double-quoted Lua strings pass through verbatim; if an outer client mangles inner double quotes, use Lua long-bracket literals like [[I_FREEZECOUNT]] (no inner double quotes needed). Sandbox uses RAW REAPER Lua bindings (same calling convention as ReaScript Lua): (a) multi-return (boolean_ok, string) getters return boolean first — ALWAYS `local _, name = reaper.TrackFX_GetPreset(tr, fx)`, `local _, name = reaper.GetTrackName(tr)` (never single-var capture which gets boolean true); (b) `TrackFX_GetPinMappings(tr, fx, isoutput, pin)` returns `(low32, high32)` — arg 3 is isoutput, arg 4 is integer pin index (`high32` is a return value, NOT a boolean input); (c) `SetEditCurPos(time, moveview, seekplay)` takes 3 args and NO proj (passing 4 args like `(0, t, ...)` puts fractional `t` in boolean `moveview` and raises "number has no integer representation"; use `SetEditCurPos(t, false, false)` or `SetEditCurPos2(0, t, false, false)`); (d) `reaper.GetTrack(0, idx)` needs explicit proj=0 and `reaper.GetMasterTrack(0)` needs `0` (`GetMasterTrack()` with no args fails). Sandbox enumeration: `pairs(reaper)` is empty on the reaper proxy (functions are exposed via __index only) — probe availability with `reaper.APIExists("Name")`. `PCM_Source_BuildFromFile` is not an exported ReaScript method: for exact-trim items from a file without moving edit cursor clone a chunk with `<SOURCE WAVE` + `FILE` via SetItemStateChunk (strip GUID/IGUID/IID lines, SEL 0, pass chunk via `args` JSON not inline Windows paths, verify GetMediaSourceLength(src) >= D_STARTOFFS + D_LENGTH). Undo: undo_label sets block name; suppress_undo=true skips Undo_BeginBlock/EndBlock for self-restoring diagnostic scripts. DANGER `reaper.InsertMedia(path, 0)` (mode 0): REAPER inserts into its INTERNAL last-touched track (ignores `SetTrackSelected` — verified live items landing on an unrelated frozen track and shifting item indices, plus files copied into project `Media/` with open locks). Sandbox BLOCKS `InsertMedia` with mode%4==0 BEFORE execution by default with `ACTION_BLOCKED` (`partial_effects` reflects any earlier mutations in script; underlying `InsertMedia` never ran) — use domain `item_insert_media(track_index, path, position)` or non-copying `AddMediaItemToTrack(tr)` + `PCM_Source_CreateFromFile` (which also avoids copying files into `Media/`); pass `allow_unsafe_insert_media: true` only to deliberately run legacy mode 0 (then it warns in `data.warnings`). NIL API NAMES: the sandbox blocks ONLY `defer`, `atexit`, `runloop` — any other `reaper.X == nil` is simply not a REAPER API name — on `attempt to call a nil value (field/global ...)` script_run appends a compact fuzzy `Hint: ... Closest API: <name1>, <name2>` line (and `error.hint` / `error.did_you_mean` fields, ≤260 chars) matched against REAPER's exported Lua functions: `DeleteTrackEnvelope` (use `fx_envelope_delete` tool), `DeleteMediaItem`/`DeleteItem` (real Lua API is `DeleteTrackMediaItem(track, item)`, or `item_delete`/`item_delete_in_range` tools), `GetTrackSelected` (use `IsTrackSelected(tr)` or `GetMediaTrackInfo_Value(tr, 'I_SELECTED') ~= 0`), `TrackFX_GetFXIdent` (not an API — use `TrackFX_GetNamedConfigParm(tr, fx, 'fx_ident')` plus `TrackFX_GetFXName`; to find RENAMED FX like custom-named ReaComp/ReaEQ never match hardcoded FX names — match via `fx_get_chain` names, `fx_ident` DLL path or parameter names), `CalculatePeaks` (not an API — use `CalculateNormalization` or `PCM_Source_GetPeaks`). Master track in Lua is `reaper.GetMasterTrack(0)` (`reaper.GetTrack(0, -1)` returns nil; domain tools accept `track_index: -1`). JSON table encoding: Lua table fields with `nil` values are OMITTED by the JSON encoder (client KeyError traps — return defaults like `v or json.null` when a key must exist). Sandbox math includes `math.log10(x)` in addition to `math.log(x, 10)`. `reaper.DeleteTrackEnvelope` is nil in script_run NOT because of sandbox blocking — REAPER's API does not export it at all: use the `fx_envelope_delete` domain tool to remove an FX envelope (`envelope_clear` + `envelope_arm active=false` only clears points/activity). Envelope evaluation: `reaper.Envelope_Evaluate(env, t, 0, 0)` returns `(retval, value, ...)` — take the SECOND return (`local _, v = reaper.Envelope_Evaluate(env, t, 0, 0)`); prefer `fx_envelope_evaluate` domain tool for side-effect-free envelope checks because `TrackFX_GetParam` at stopped transport can return stale play-cursor plugin values. Probe API availability with `reaper.APIExists("Name")` or `type(reaper.Name)` (`pairs(reaper)` is empty). Project-close `Main_OnCommand` actions (`40026`, `40860`) and New Project (`40023`) are explicitly rejected inside `script_run` with error code `ACTION_BLOCKED` (message names `project_close`/`project_new` tool; `error.details.blocked_actions` lists blocked IDs) — if your script catches them via `pcall`, IDs are still reported in `data.blocked_actions` and `data.warnings`. Never silently no-op. Note: the `[40026]=true` table you may see in bridge source is `DISK_WRITE_ACTIONS` for the `action.run` tool (requires `allow_disk_write=true` there), NOT a `script_run` blocklist — project-close actions failed in `script_run` because REAPER cannot run project-tab close synchronously from inside a running ReaScript. For atomic typed multi-tool transactions prefer reaper_tool_call(calls=[...]) which auto-rolls-back on failure with atomic=true. Prefer dedicated tools or reaper_api_call for single calls."#
    )]
    async fn script_run(&self, Parameters(params): Parameters<ScriptRunParams>) -> String {
        let path = params.path.or(params.script_path);
        if params.code.is_some() == path.is_some() {
            return command_error(
                "INVALID_PARAMETER",
                "Provide exactly one of code or path (not both, not neither)",
            );
        }
        if let Some(p) = &path
            && !p.to_lowercase().ends_with(".lua")
        {
            return command_error("INVALID_PARAMETER", "Script path must end with .lua");
        }
        if params
            .timeout_seconds
            .is_some_and(|t| !t.is_finite() || t < 0.1)
        {
            return command_error("VALUE_OUT_OF_RANGE", "timeout_seconds must be >= 0.1");
        }
        self.execute_bridge_with_timeout(
            "script.run",
            json!({
                "code": params.code, "path": path, "args": params.args,
                "timeout_seconds": params.timeout_seconds, "dry_run": params.dry_run,
                "allow_no_timeout": params.allow_no_timeout,
                "undo_label": params.undo_label, "suppress_undo": params.suppress_undo,
                "atomic_undo": params.atomic_undo, "allow_unsafe_insert_media": params.allow_unsafe_insert_media,
            }),
            Some("MCP: script_run".into()),
            Duration::from_secs(650),
        )
        .await
    }

    #[tool(
        name = "bridge_run_script_file",
        description = r#"Run a .lua or .eel script FILE at top level of REAPER (AddRemoveReaScript + Main_OnCommand), OUTSIDE the script_run sandbox (reaper.defer works; scripts must not assume global `args`). Runs via the chosen bridge (`engine`: auto/lua/eel2), so it still works when one bridge is dead — e.g. engine="lua" when only Lua bridge is alive, or engine="eel2" when only EEL2 bridge is alive. Security: run read-only `script_inspect` on the script first and pass its `sha256` as `expected_sha256` — if the file's current SHA-256 differs, execution is refused with SCRIPT_HASH_MISMATCH (expected_sha256/actual_sha256 reported) and zero side effects. To recover a completely stopped bridge script you may pass allow_bridge_script=true deliberately (prefer reaper_setup(reload_stale_bridges=true) for normal stale reloads). NEVER use script_run to start/restart bridges (sandbox blocks defer). Non-persistent by default (persist=false). Returns {ran, command_id, script_path, persist, runner} (or dry_run plan)."#
    )]
    async fn bridge_run_script_file(
        &self,
        Parameters(params): Parameters<BridgeRunScriptFileParams>,
    ) -> String {
        let args = match bridge_script_file_args(&params) {
            Ok(v) => v,
            Err(msg) => return command_error("INVALID_PARAMETER", msg),
        };
        if let Some(expected) = normalize_expected_sha256(params.expected_sha256.as_deref()).ok().flatten() {
            let raw_path = std::path::Path::new(params.script_path.trim());
            let full_path = if raw_path.is_absolute() {
                raw_path.to_path_buf()
            } else {
                crate::bridge::client::reaper_resource_dir().join(raw_path)
            };
            match sha256_file_digest(&full_path) {
                Ok((actual, _)) if actual == expected => {}
                Ok((actual, size_bytes)) => {
                    return serde_json::to_string_pretty(&json!({
                        "success": false,
                        "error": {
                            "code": "SCRIPT_HASH_MISMATCH",
                            "message": format!("Script SHA-256 does not match expected_sha256; refusing to run {}", params.script_path),
                            "retryable": false,
                            "expected_sha256": expected,
                            "actual_sha256": actual,
                            "details": {"expected_sha256": expected, "actual_sha256": actual, "size_bytes": size_bytes, "script_path": full_path.to_string_lossy()},
                        }
                    })).unwrap_or_else(|e| command_error("SCRIPT_HASH_MISMATCH", e.to_string()));
                }
                Err(err) => {
                    return serde_json::to_string_pretty(&json!({
                        "success": false,
                        "error": {
                            "code": "SCRIPT_NOT_FOUND",
                            "message": err,
                            "retryable": false,
                        }
                    })).unwrap_or_else(|e| command_error("SCRIPT_NOT_FOUND", e.to_string()));
                }
            }
        }
        let timeout_s = params.timeout_seconds.unwrap_or(30.0).clamp(0.1, 650.0);
        self.execute_bridge_with_timeout(
            "script.run_top_level",
            args,
            Some("MCP: bridge_run_script_file".into()),
            Duration::from_secs_f64(timeout_s),
        )
        .await
    }

    #[tool(
        name = "script_inspect",
        description = r#"Read a ReaScript file's source and SHA-256 before running it (TOCTOU-safe inspection step). `path` may be absolute or relative to REAPER's Scripts folder (.lua or .eel only; relative paths containing '..' are rejected). Returns {path, requested_path, content, sha256, size_bytes, returned_bytes, truncated, max_bytes} — `sha256` and `size_bytes` are always computed over the FULL file even when `truncated` is true (content cut at UTF-8 boundary at `max_bytes`). Inspect content and ensure `truncated: false` (or raise `max_bytes`) before offering to run an existing script, then pass `sha256` as `expected_sha256` to `bridge_run_script_file` to fail with SCRIPT_HASH_MISMATCH if the file changed. Read-only."#
    )]
    async fn script_inspect(&self, Parameters(params): Parameters<ScriptInspectParams>) -> String {
        if params.path.trim().is_empty() {
            return command_error("INVALID_PARAMETER", "path must be a non-empty string");
        }
        if params.max_bytes.is_some_and(|m| m == 0 || m > 4_194_304) {
            return command_error("VALUE_OUT_OF_RANGE", "max_bytes must be between 1 and 4194304");
        }
        self.execute_read_only(
            "script.inspect",
            json!({"path": params.path, "max_bytes": params.max_bytes}),
        )
        .await
    }

    #[tool(
        name = "project_list_open",
        description = r#"List open REAPER project tabs (not files on disk) with `project_id` (session identifier for project_switch/project_close), 0-based `tab_index`, `name`, `path` (empty if untitled), `is_active` and `is_dirty` (note REAPER `IsProjectDirty` returns 0 when 'undo/prompt to save' is disabled in preferences). Returns {projects: [...], count, active_project_id}. Use before writing to multi-version mixes so edits do not land in the wrong tab. Read-only."#
    )]
    async fn project_list_open(&self) -> String {
        self.execute_read_only("project.list_open", json!({})).await
    }

    #[tool(
        name = "project_switch",
        description = r#"Switch the active REAPER project tab to an ALREADY-OPEN tab by `project_id` (from project_list_open) or `tab_index` (pass exactly one) via SelectProjectInstance, without re-opening from disk. Returns readback of the newly active project {switched, already_active, project: {project_id, tab_index, name, path, is_active, is_dirty}, active_project_id}. Supports dry_run. Track/item/FX tools always act on the active project after switching."#
    )]
    async fn project_switch(&self, Parameters(params): Parameters<ProjectSwitchParams>) -> String {
        if params.project_id.is_some() == params.tab_index.is_some() {
            return command_error("INVALID_PARAMETER", "Pass exactly one of project_id or tab_index");
        }
        if params.project_id.as_deref().is_some_and(|p| p.trim().is_empty()) {
            return command_error("INVALID_PARAMETER", "project_id must be non-empty");
        }
        if params.tab_index.is_some_and(|t| t < 0) {
            return command_error("VALUE_OUT_OF_RANGE", "tab_index must be >= 0");
        }
        self.execute_bridge(
            "project.switch",
            json!({"project_id": params.project_id, "tab_index": params.tab_index, "dry_run": params.dry_run}),
            None,
        )
        .await
    }

    #[tool(
        name = "project_close",
        description = r#"Close an open REAPER project tab by `project_id` (from project_list_open) or `tab_index` (pass exactly one) non-modally. `on_unsaved_changes` mirrors project_open: "save" (save first; untitled saved to a safety .rpp under bridge root), "discard" (discard unsaved changes via non-modal noprompt clean-template load then close), or "cancel" (abort if dirty). Omit on a dirty tab (or "cancel" on dirty) -> returns UNSAVED_CHANGES error WITHOUT closing and without a modal Save dialog. Non-last tabs close synchronously via action 40860 and restore prior active tab focus when it survives. CLOSING THE LAST OPEN TAB: bridge acknowledges FIRST and executes action 40860 on the next bridge defer tick after writing the response (`close_scheduled_deferred: true`) — prevents last-tab teardown from losing the response and causing a 60 s transport timeout; verify the resulting untitled tab via `project_list_open`. Supports dry_run. On any transport timeout, `error.hint` reminds to verify via `project_list_open` before retrying."#
    )]
    async fn project_close(&self, Parameters(params): Parameters<ProjectCloseParams>) -> String {
        if params.project_id.is_some() == params.tab_index.is_some() {
            return command_error("INVALID_PARAMETER", "Pass exactly one of project_id or tab_index");
        }
        if params.project_id.as_deref().is_some_and(|p| p.trim().is_empty()) {
            return command_error("INVALID_PARAMETER", "project_id must be non-empty");
        }
        if params.tab_index.is_some_and(|t| t < 0) {
            return command_error("VALUE_OUT_OF_RANGE", "tab_index must be >= 0");
        }
        if let Err(e) = validate_unsaved_mode(params.on_unsaved_changes.as_deref()) {
            return command_error("INVALID_PARAMETER", e);
        }
        let raw = self.execute_bridge(
            "project.close",
            json!({
                "project_id": params.project_id, "tab_index": params.tab_index,
                "on_unsaved_changes": params.on_unsaved_changes, "dry_run": params.dry_run,
            }),
            None,
        )
        .await;
        if let Ok(mut payload) = serde_json::from_str::<Value>(&raw)
            && payload.get("success").and_then(Value::as_bool) == Some(false)
            && payload["error"]["code"].as_str() == Some("BRIDGE_TRANSPORT_ERROR")
        {
            payload["error"]["hint"] = json!("project_close may have succeeded (especially on last open tab); verify via project_list_open before retrying");
            return serde_json::to_string_pretty(&payload).unwrap_or(raw);
        }
        raw
    }

    #[tool(
        description = "Slice a file-backed audio item into a multi-bar rhythmic chop arrangement with optional transposition to chord tones, stutter slots, pitch layers and seeded per-bar permutation. Native Lua bridge, dry_run supported."
    )]
    async fn chop_pipeline(&self, Parameters(params): Parameters<ChopPipelineParams>) -> String {
        self.execute_mutation(
            "chop.pipeline",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "chop_pipeline",
        )
        .await
    }

    #[tool(
        description = "Arrange existing chop audio items to follow a chord progression by repositioning and/or pitch-adjusting them (layouts: follow, ascending, porter, root)."
    )]
    async fn chop_to_chord_tones(
        &self,
        Parameters(params): Parameters<ChopToChordTonesParams>,
    ) -> String {
        if params.item_indices.is_empty() || params.chord_progression.trim().is_empty() {
            return command_error(
                "INVALID_PARAMETER",
                "item_indices and chord_progression are required",
            );
        }
        self.execute_mutation(
            "chop.to_chord_tones",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "chop_to_chord_tones",
        )
        .await
    }

    #[tool(
        description = "Stack harmonic layer copies of chop audio items at given semitone intervals (default fifth and octave) on new layer tracks."
    )]
    async fn chop_stack(&self, Parameters(params): Parameters<ChopStackParams>) -> String {
        if params.item_indices.is_empty() {
            return command_error("INVALID_PARAMETER", "item_indices must be non-empty");
        }
        self.execute_mutation(
            "chop.stack",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "chop_stack",
        )
        .await
    }

    #[tool(
        description = "Compose MIDI notes and CCs on specified tracks from shorthand strings or structured arrays. Small edits default (<=2 tracks, <=30 notes unless allow_large=true). Tracks written by this tool are tracked in local bridge state."
    )]
    async fn compose_arrangement(
        &self,
        Parameters(params): Parameters<ComposeArrangementParams>,
    ) -> String {
        self.execute_mutation(
            "compose.arrangement",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_arrangement",
        )
        .await
    }

    #[tool(
        description = "Edit or clear notes and CCs inside a time range [start_time, end_time] across all tracks or specified tracks, with optional item trimming."
    )]
    async fn compose_edit_section(
        &self,
        Parameters(params): Parameters<ComposeEditSectionParams>,
    ) -> String {
        if !params.start_time.is_finite()
            || !params.end_time.is_finite()
            || params.end_time <= params.start_time
        {
            return command_error(
                "INVALID_PARAMETER",
                "end_time must be finite and > start_time",
            );
        }
        self.execute_mutation(
            "compose.edit_section",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_edit_section",
        )
        .await
    }

    #[tool(
        description = "Insert voiced chord voicings into a MIDI item on track_index (or existing global item_index). Uses project time mapping."
    )]
    async fn compose_chords(&self, Parameters(params): Parameters<ComposeChordsParams>) -> String {
        if params.chords.trim().is_empty() {
            return command_error("INVALID_PARAMETER", "chords must be non-empty");
        }
        self.execute_mutation(
            "compose.chords",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_chords",
        )
        .await
    }

    #[tool(
        description = "Insert a character-grid drum pattern (lanes like k/s/h/o) into a new MIDI item on track_index or an existing global item_index."
    )]
    async fn compose_drum_pattern(
        &self,
        Parameters(params): Parameters<ComposeDrumPatternParams>,
    ) -> String {
        if params.pattern.trim().is_empty() {
            return command_error("INVALID_PARAMETER", "pattern must be non-empty");
        }
        self.execute_mutation(
            "compose.drum_pattern",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_drum_pattern",
        )
        .await
    }

    #[tool(
        description = "Clear local compose_arrangement track-lock metadata only. Never deletes MIDI items."
    )]
    async fn compose_reset(&self, Parameters(params): Parameters<ComposeResetParams>) -> String {
        self.execute_mutation(
            "compose.reset",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_reset",
        )
        .await
    }

    #[tool(
        description = "Create a 7-track demo arrangement (kick, snare, hats, sub bass, pad, lead, vocal chop) using ReaSynth and 8 bars of MIDI. Use clean_first=false and name_prefix on shared projects."
    )]
    async fn compose_demo_project(
        &self,
        Parameters(params): Parameters<ComposeDemoProjectParams>,
    ) -> String {
        self.execute_mutation(
            "compose.demo_project",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_demo_project",
        )
        .await
    }

    #[tool(
        description = "Batch-load audio loops into tracks matched by name (auto-creating missing tracks) with half/normal/double-time tempo matching via playrate with preserved pitch, project BPM option, per-entry errors and tempo warnings."
    )]
    async fn loop_load(&self, Parameters(params): Parameters<LoopLoadParams>) -> String {
        if params.loops.len() > 100 {
            return command_error("INVALID_PARAMETER", "loops max length is 100");
        }
        self.execute_mutation(
            "loop.load",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "loop_load",
        )
        .await
    }

    #[tool(
        description = "Pure-Rust audio loop library scan: walks a folder for audio files, parses BPM, musical key and role from filenames, applies query/BPM/role/key filters and returns distributions. No REAPER round trip."
    )]
    async fn audio_scan_folder(
        &self,
        Parameters(params): Parameters<AudioScanFolderParams>,
    ) -> String {
        match crate::file_tools::scan_audio_folder(&crate::file_tools::AudioScanQuery {
            path: &params.path,
            recursive: params.recursive.unwrap_or(true),
            max_files: params.max_files.unwrap_or(500),
            query: params.query.as_deref().unwrap_or(""),
            min_bpm: params.min_bpm.unwrap_or(0),
            max_bpm: params.max_bpm.unwrap_or(0),
            role: params.role.as_deref().unwrap_or(""),
            key: params.key.as_deref().unwrap_or(""),
        }) {
            Ok(data) => serde_json::to_string_pretty(
                &json!({"success": true, "engine": "rust", "data": data}),
            )
            .unwrap_or_default(),
            Err(e) => command_error("INVALID_PARAMETER", e),
        }
    }

    #[tool(
        description = "Pure-Rust fast subfolder listing with cheap audio file counts per subfolder and depth limit. No REAPER round trip."
    )]
    async fn audio_list_subfolders(
        &self,
        Parameters(params): Parameters<AudioListSubfoldersParams>,
    ) -> String {
        match crate::file_tools::list_audio_subfolders(&params.path, params.max_depth.unwrap_or(2))
        {
            Ok(data) => serde_json::to_string_pretty(
                &json!({"success": true, "engine": "rust", "data": data}),
            )
            .unwrap_or_default(),
            Err(e) => command_error("INVALID_PARAMETER", e),
        }
    }

    #[tool(
        name = "loop_bpm_from_filenames",
        description = r#"Tally common loop BPM numbers parsed from file names only (does NOT analyze audio content). For real tempo detection from an audio file's signal use audio_detect_bpm_file."#
    )]
    async fn loop_bpm_from_filenames(
        &self,
        Parameters(params): Parameters<AudioDetectBpmParams>,
    ) -> String {
        match crate::file_tools::detect_common_bpm(&params.file_paths) {
            Ok(data) => serde_json::to_string_pretty(
                &json!({"success": true, "engine": "rust", "data": data}),
            )
            .unwrap_or_default(),
            Err(e) => command_error("INVALID_PARAMETER", e),
        }
    }

    #[tool(
        description = "Real audio BPM detection (and key estimate) from an audio file path (WAV/FLAC/MP3/OGG) via native Rust onset-envelope autocorrelation. Decodes directly from disk without touching REAPER tracks."
    )]
    async fn audio_detect_bpm_file(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::DetectAudioBpmParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::detect_bpm_for_file(params).await,
        )
    }

    #[tool(
        description = "Analyze an external audio file (WAV/FLAC/MP3/OGG) directly from disk in native Rust — no track added to the REAPER project. Returns ITU-R LUFS/LRA/true peak, flat_top_ratio, spectrum (1/1, 1/3 or 1/6 octave resolution) with power-weighted centroid and 5 perceptual zones, narrow resonance detector (freq, excess dB, Q), harmonic/pitch analysis (f0, H1..H8 rel levels, HNR), time-windowed L/R correlation drops, musical key and audio BPM."
    )]
    async fn analyze_file(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::AnalyzeFileParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(crate::analysis_tools::analyze_file(params).await)
    }

    #[tool(
        name = "fx_tune_multi",
        description = "Multi-parameter closed-loop tuner: adjust 1..8 FX parameters together to hit a vector of target metrics (weighted) while respecting optional hard constraints (min/max), within a STRICT audio-render budget max_renders (counts baseline + Jacobian probe renders + candidate renders; parameter writes/readbacks cost zero audio renders). Metrics: lufs_i, lufs_s_max, lra, true_peak, peak_db, rms_db, band_db (freq_hz), band_side_mid / band_correlation (band_name from mastering_8: sub, bass, low_mid, mid, upper_mid, presence, brilliance, air). Algorithm: baseline render + finite-difference Jacobian probe per param (step_norm), then damped Levenberg-Marquardt steps projected to [min_norm, max_norm] with penalty-weighted constraint violations; multiple outer rounds while budget remains. At end writes best-found values (restore_best=true default) with host readback verification (or restores initial values when restore_best=false), restores track selection, and reports baseline/best/final scores, target achieved vs target, constraints_satisfied and renders_done. On failure restores initial parameter values. dry_run=true resolves parameters and window and returns budget plan WITHOUT renders or parameter writes."
    )]
    async fn fx_tune_multi(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::FxTuneMultiParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::fx_tune_multi(&self.bridge, params).await,
        )
    }

    #[tool(
        name = "compare_audio_files",
        description = "Offline A/B of rendered audio files in pure native Rust DSP (project read-only, readOnlyHint=true, bridge offline OK for file paths). SINGLE-WINDOW mode (no batch fields): path_a, path_b + optional start_time_a/end_time_a, start_time_b/end_time_b -> LUFS/LRA/micro-crest/crest/PLR/true-peak table, 5 perceptual zones, octave bands with center_hz (delta_db respects normalize='lufs'|'power'|'none', raw_delta_db un-normalized; share_pct/share_delta_pp are raw linear power shares, NOT normalized tilt), stereo_overall, 8 mastering stereo_bands (range_hz given; zone and stereo8 band edges differ), source_window, window_mismatch_warning. BATCH FRAGMENT MODE (any of fragments, from_project_markers=true, window_s, reference='group_median'): decodes PCM once per file, compares sections on strict timeline by default (align_lag=false, never chases LUFS windows like measure_compare_to_reference). Fragments: {name?, group?, start, end, start_a?, end_a?, start_b?, end_b?} or [start, end] (start/end on A/project timeline; B window = [start+offset_b_s, end+offset_b_s] unless overridden). Or from_project_markers=true via read-only marker.get_all on live bridge (regions if any, else point markers with last ending at project length; marker_min_duration_s default 0.5s). Or window_s/hop_s fixed grid over B. Supports different sample rates (native PSD, sr_a/sr_b reported). PER FRAGMENT: pair metrics (octave_bands omitted in compact or include_octave_bands=false; stereo_bands only with include_stereo_bands=true), rms_delta_db (raw B-A), lag_ms & lag_ncc (align_lag=true; >0 = B late), lag_drift_ms (first vs last third drift for clock/SR mismatch), env_corr (dB RMS envelope Pearson over env_window_ms), spec_cos_linear/spec_cos_log (band power cosine and mean-centered dB shape cosine), wave_corr_l/r (caveat: synth LFO/unison/reverb phase lowers it even on identical mixes — never pass/fail on it alone), clipping sample counts (>=0 and >=-0.01 dBFS), dc_offset, lr_correlation/lr_corr_min, mono_loss_db, dropout_seconds (sliding 1s windows, 0.25s hop merged runs {t=offset in fragment, duration_s, a_rms_db, b_rms_db}), clicks_count & click_times_s (sample discontinuities), worst_bands (top 3 |raw_delta_db| among bands within 45 dB of fragment RMS — skips deep leakage bins), pass & flags (invariant pass == flags.is_empty()), severity (0-100), hints. Raw `flags`/`pass` use un-normalized deltas (band_delta on raw_delta_db, rms_delta on raw rms_delta_db) plus dropout/polarity_flip/clock_drift/env_corr/spec_cos/optional thresholds; `pass_tonal`/`flags_tonal` omit raw rms_delta and flag band_delta_norm on normalized delta_db (respecting normalize) — use pass_tonal with normalize='lufs' when loudness change is intentional. hints are non-empty ONLY on pass=false fragments (empty on pass=true). clicks_count==clicks_b_count with clicks_a_count reported (click hint only when clicks_max set or B exceeds 1.25*A+10); limiter hint only when samples>=-0.01dBFS or true_peak>0 dBTP; rms_residual_db/rms_residual_rel_db (B-A overlap residual) and gain_fit residual fields. Band flags and worst_bands share eligibility (within 40 dB of fragment RMS and >=0.05% power share).5, band_raw_delta_db=3.0, env_corr_min=0.85, spec_cos_min=0.98, clock_drift_max_ms=2.0; dropout_ref_min_rms_dbfs=-35, dropout_diff_db=18, dropout_threshold_dbfs optional). TOP-LEVEL summary: fragments_total/passed/flagged, flagged_sections_ranked ({index,name,severity,top_reason} by severity desc), global metrics once + global_lag_ms (computed once via FFT cross-correlation with median sub-window voting over <=40s overlap; also top-level). reference='group_median': path_a optional, compares fragment to group median (group field or name without trailing digits, e.g. ch1/ch2->ch; grid uses group 'grid'). Native-Rust disk outputs (never dirty project, written in BOTH single-window and batch modes): output_plot_path and output_spectrogram_plot_path (A/B spectra/RMS or B-A diff spectrograms). output_report_json_path (batch) saves FULL non-compacted JSON. Single-window mode also honors compact=true (omits octave_bands/stereo_bands) and include_octave_bands/include_stereo_bands. Token-slim diff view: diff_only=true (deltas only in zones + loudness_and_dynamics), band_fields=[...] allowlist per band, metrics=[...] metric allowlist, bands='array' (row arrays + zones_fields). DAW port workflow: render master via render_project (start_time/end_time exact range; track_indices SIP fix #24 built in), then ONE batch compare_audio_files call with normalize='none'."
    )]
    async fn compare_audio_files(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::CompareAudioFilesParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::compare_audio_files_with_bridge(Some(&self.bridge), params)
                .await,
        )
    }

    #[tool(
        description = "Analyze loudness and dynamics (read-only, native Rust DSP, no external processes). Source is either path (WAV/FLAC/MP3/OGG file on disk) OR REAPER track/master/item (isolated render, track_index -1 or omitted = master, optional exclude_track_indices). Returns integrated/short-term/momentary LUFS, LRA, true peak 4x, sample peak, PLR (peak-to-loudness ratio), crest factor and micro-crest (20 ms windows), short-term loudness percentiles P10/P50/P95 and macro range, loudest 3s/10s/30s windows (their start_seconds are relative to the analyzed slice start — use source_window / offset_in_file_seconds / offset_in_project_seconds for absolute file/project position), transient rate, flat-top/clipping runs, per-channel DC offset, compact LUFS timeline and dynamics class."
    )]
    async fn measure_dynamics(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MeasureDynamicsParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::measure_dynamics(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Analyze Mid/Side stereo width, panorama balance, phase and mono compatibility (read-only). Source: path (audio file) or REAPER target (track_index -1/master default, track or item_index, start_time/end_time, exclude_track_indices). Returns Mid/Side levels and Side-to-Mid dB, correlation, L/R balance and pan_index, mono_folddown_loss_db (dB lost when folded to mono, also per frequency band), Mid/Side K-weighted loudness, negative-correlation windows and merged phase-drop segments, per-band side/mid + correlation + mono loss (detects wide/phase-risk sub below 160 Hz, lopsided panning, inverted channels), width/correlation timeline and summary stereo_flags."
    )]
    async fn measure_stereo_width(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MeasureStereoWidthParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::measure_stereo_width(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Analyze spectrum AND dynamics per frequency band (read-only, zero-phase band filtering). Source: path (audio file) or REAPER target (track_index/track/item_index, time range, exclude_track_indices). Bands via preset (mastering_8 default, octave_10, multiband_4, third_octave_31), custom bands [{name, lo_hz, hi_hz}] or crossover_hz array. Each band returns rms_dbfs, peak_dbfs, crest_db, short-term RMS P10/P50/P90 and dyn_range_p90_p10_db (band-specific dynamics), share_pct, octave-normalized level and target_tilt_delta_db vs target curve, resonance excess, stereo side/mid & correlation & mono loss, timeline_db per time bucket and flags. Optional reference_path compares loudness-matched per-band balance against a reference file (reference_delta_db)."
    )]
    async fn measure_spectrum_bands(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MeasureSpectrumBandsParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::measure_spectrum_bands(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Measurement-driven mastering chain with stock FX (ReaEQ -> optional glue ReaComp -> optional JS: Stereo Enhancer -> ReaLimit) on master (track_index -1 default) or a track/bus. Auto mode measures target signal first, derives corrective EQ (HP, sub/bass and mud balance, narrow resonance cuts in 300Hz-9kHz, presence/air balance), limiter ceiling and initial input gain, applies via fx.setup_chain in ONE named undo block (only [MIX]-tagged plugins replaced, user plugins untouched), then measures before/after renders and optionally trims limiter input gain in closed loop to hit target_lufs with LRA protection (max_lra_drop_lu). Supports manual overrides (eq_bands, compressor, glue_comp, stereo_width, limiter_enabled, limiter_input_db), target presets streaming (-14/-1), apple (-16/-1), loud (-9/-0.8), dry_run (full plan without applying anything) and verify (closed-loop trim toggle). For source WAV mastering from disk first analyze via measure_spectrum_bands/measure_dynamics and use eq_bands/manual settings."
    )]
    async fn mastering_apply(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MasteringApplyParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::mastering_apply(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Analyze MIDI harmony and music-theory correctness from project MIDI notes (read-only, no audio render needed). Give item_index, OR track_index/track (all MIDI items on track), OR track_indices (multiple tracks together for cross-track semitone clashes and bass-vs-chord checks). Returns chord timeline (root, quality, bass, slash chords, inversion, Roman numerals relative to key, confidence and alternatives), detected or manually specified key/mode, compact progression strings, out-of-scale notes, and theory issue hints (parallel fifths/octaves, voice crossing, unresolved large leaps/sevenths for single-track scope). Positions are project quarter-note beats matching midi.get_notes start_project_beats."
    )]
    async fn midi_analyze_harmony(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MidiHarmonyParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::midi_analyze_harmony(&self.bridge, params).await,
        )
    }

    #[tool(
        name = "measure_compare_to_reference",
        description = "Compare mix output (master with optional exclude_track_indices, or a track via isolated stem render) against an external reference audio file decoded outside the project. Window priority: explicit mix_start_time/mix_end_time win over seconds (seconds is reported in ignored_arguments, never truncates explicit window). When mix window is explicit and reference window is omitted, a reference window of the same duration closest in LUFS is auto-matched (reference_matched_window). LRA bus-compression advice is suppressed unless both windows are >=30s and similar duration (lra_comparison_meaningful flag + effective_window shown). Returns LUFS delta, crest comparison, 5 perceptual-zone tonal deltas (loudness-compensated) and concrete ReaEQ suggestions."
    )]
    async fn measure_compare_to_reference(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::CompareReferenceParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::compare_to_reference(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Render a log-frequency spectrogram PNG natively in Rust (no Python/matplotlib) from an audio file path (path) or an isolated REAPER track render (track_index). Writes PNG to output_path (or a temp file) and returns its path plus summary metrics."
    )]
    async fn render_spectrogram(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::RenderSpectrogramParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::render_spectrogram(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Unified instrument library and discovery: action=discover scans REAPER plugin cache ini files and preset content roots; action=list/show inspect the named instrument library; action=save saves a track's FX chain as FXChains/instrument-<name>.RfxChain and registers it; action=load splices a saved chain onto an empty track with readback; action=remove removes a user entry."
    )]
    async fn instrument_inventory(
        &self,
        Parameters(params): Parameters<InstrumentInventoryParams>,
    ) -> String {
        let action = params.action.as_deref().unwrap_or("discover");
        if !matches!(
            action,
            "discover" | "list" | "show" | "save" | "load" | "remove"
        ) {
            return command_error(
                "INVALID_PARAMETER",
                "action must be discover, list, show, save, load, or remove",
            );
        }
        let read_only = matches!(action, "discover" | "list" | "show");
        let args = serde_json::to_value(&params).unwrap_or_else(|_| json!({}));
        if read_only {
            self.execute_read_only("instrument.inventory", args).await
        } else {
            self.execute_mutation("instrument.inventory", args, "instrument_inventory")
                .await
        }
    }

    #[tool(
        description = "Insert a deterministic 15-second melodic controller test (CC1 modulation, CC11 expression, sustain CC64, octave range) on the target track. MIDI success does not prove plugin controller response."
    )]
    async fn instrument_insert_audition(
        &self,
        Parameters(params): Parameters<InstrumentInsertAuditionParams>,
    ) -> String {
        if params.target_track_guid.is_none()
            && params.track.is_none()
            && params.track_index.is_none()
        {
            return command_error(
                "INVALID_PARAMETER",
                "target_track_guid, track or track_index is required",
            );
        }
        self.execute_mutation(
            "instrument.insert_audition",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "instrument_insert_audition",
        )
        .await
    }

    #[tool(
        description = "Measure ITU-R BS.1770-4 loudness (integrated LUFS, short-term/momentary max, LRA, sample peak, 4x sinc true peak) on master, a track, or an item range via isolated render. Renders to temporary files deleted immediately after measurement; no project mutation or undo."
    )]
    async fn measure_loudness(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MeasureAudioParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::measure_loudness(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Measure octave-band levels (31.5 Hz to 16 kHz), spectral centroid, tilt, stereo correlation overall and below 150 Hz, side/mid ratio and L/R balance via native Rust FFT on an isolated render. Temporary render files are deleted immediately."
    )]
    async fn measure_spectrum(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MeasureAudioParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::measure_spectrum(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Measure loudness (and optionally spectrum with spectrum=true) for many tracks in one stem render pass (default all tracks with items). Native Rust BS.1770-4 metrics; no leftover render files."
    )]
    async fn measure_tracks(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::MeasureTracksParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::measure_tracks(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Native Rust audio analysis of a track output: integrated LUFS, true peak, LRA, FFT octave spectrum, crest factor, low/mid/high band balance and actionable mix diagnostics. Computed natively in Rust with no external processes."
    )]
    async fn analyze_track(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::AnalyzeTrackParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::analyze_track(&self.bridge, params).await,
        )
    }

    #[tool(
        description = r#"Compare two or more tracks on loudness and octave-band spectrum from one isolated stem render, reporting pairwise band-level dominance gaps (>6 dB) and balance recommendations natively in Rust. For mix vs external reference file use measure_compare_to_reference; for loudness of master/one track use measure_loudness."#
    )]
    async fn measure_compare_tracks(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::CompareTracksParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::compare_tracks(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Profile a saved project's track audio bar-by-bar from its .RPP file and WAV stems natively in Rust (energy flux onsets, decay ratio, band energies, silence, IOI CV, z-score section boundaries and A/B/C segment grouping). Read-only, no REAPER connection needed."
    )]
    async fn analyze_profile_track(
        &self,
        Parameters(params): Parameters<ProfileTrackToolParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(crate::analysis_tools::profile_track(
            &params.project,
            &params.track,
            params.bars,
            params.start_bar,
            params.max_seconds,
        ))
    }

    #[tool(
        description = "Propose a kick drum pattern string ('x'/'.' cells per bar) from transients of a guitar/audio track's WAV in a saved .RPP project. Native Rust onset detector and grid quantizer computed natively. Read-only."
    )]
    async fn drum_riff_grid(&self, Parameters(params): Parameters<RiffGridToolParams>) -> String {
        crate::analysis_tools::to_pretty_result(crate::analysis_tools::riff_grid(
            &params.project,
            &params.track,
            params.bars,
            params.start_bar,
            params.grid,
            params.keep_pct,
            params.offset_steps,
        ))
    }

    #[tool(
        description = "Native drum transcription without Python/torch: isolated track stem render analyzed by spectral-flux onsets, band energies and decay heuristics in Rust. action=transcribe saves a job JSON and returns notes; action=get/status/result loads a saved job; action=insert (or insert=true) writes notes into a drum MIDI item with named undo. Classification is heuristic (kick/snare/hats/toms/crash)."
    )]
    async fn audio_transcribe_drums(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::TranscribeDrumsParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::audio_transcribe_drums(&self.bridge, params).await,
        )
    }

    #[tool(
        name = "measure_verify_change",
        description = "Verify a project change by isolated before/after stem renders and native Rust metric deltas. Executes command_type (bridge command or MCP tool name) on payload with named undo MCP: measure_verify_change. Pass dry_run=true to measure baseline without mutating. Never auto-retries failed mutations."
    )]
    async fn measure_verify_change(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::VerifyChangeParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::verify_change(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Closed-loop FX parameter tuning toward an audio metric target (lufs_i, rms_db, peak_db, true_peak, centroid_hz, short-term max, lra, or band_db with target.freq_hz) using isolated renders, secant/bracket search and native Rust LUFS/FFT, with final FX readback. Sets are recorded under undo label MCP: fx_tune_param. dry_run=true measures baseline and plan without setting parameters."
    )]
    async fn fx_tune_param(
        &self,
        Parameters(params): Parameters<crate::analysis_tools::TuneParamParams>,
    ) -> String {
        crate::analysis_tools::to_pretty_result(
            crate::analysis_tools::fx_tune_param(&self.bridge, params).await,
        )
    }

    #[tool(
        description = "Insert a humanized drum groove from step-grid DSL (27 lanes, . x X o f cells, @tempo/@map/@ppq/@meter/@swing/@timing, sections [name] bars=N feel=..., kick L/R alternation, golden-rule velocity spacing) into a new MIDI item. Also supports workshop comparison via candidates array (read-only ranking) and apply_best. Native Lua engine, dry_run and named undo."
    )]
    async fn drum_insert_groove(
        &self,
        Parameters(params): Parameters<DrumInsertGrooveParams>,
    ) -> String {
        if params.dsl_text.is_some() && params.dsl_path.is_some() {
            return command_error(
                "INVALID_PARAMETER",
                "Provide ONE DSL source: dsl_text or dsl_path, not both",
            );
        }
        self.execute_mutation(
            "drum.insert_groove",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "drum_insert_groove",
        )
        .await
    }

    #[tool(
        description = "Apply dynamics contour (pitch-family velocity bands, metric accents, ghost floor) and unison-locked micro-timing with flam anchoring and golden-rule spacing to an existing drum MIDI take. Global item_index or track selector; dry_run and named undo MCP: drum_humanize_take."
    )]
    async fn drum_humanize_take(
        &self,
        Parameters(params): Parameters<DrumHumanizeTakeParams>,
    ) -> String {
        if params.item_index.is_none() && params.track.is_none() && params.track_index.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "item_index, track or track_index is required",
            );
        }
        self.execute_mutation(
            "drum.humanize_take",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "drum_humanize_take",
        )
        .await
    }

    #[tool(
        name = "compose_riff_insert",
        description = "Insert a guitar, bass or keys part from 16-step riff bars (demo/dropcs presets or bars_text/bars_file over the full token alphabet with ties, slides, chord chart, key scale degrees and optional keyswitch articulation map) or keys chord patterns (pad, block, arp, broken, stabs, strings). Native Lua generator with dry_run, readback and named undo."
    )]
    async fn compose_riff_insert(
        &self,
        Parameters(params): Parameters<RiffInsertParams>,
    ) -> String {
        if params.bars_text.is_some() && params.bars_file.is_some() {
            return command_error(
                "INVALID_PARAMETER",
                "Provide ONE riff source: bars_text or bars_file",
            );
        }
        self.execute_mutation(
            "riff.insert",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "riff_insert",
        )
        .await
    }

    #[tool(
        description = "Compose a 4-piece band jam (guitar L, guitar R, bass, drums) in one call with coherent riff/DSL parts, shared tempo/position, seeds and optional replace. Missing named tracks are created; per-leg results with ok flags and single named undo MCP: compose_band_jam. dry_run plans all four legs."
    )]
    async fn compose_band_jam(
        &self,
        Parameters(params): Parameters<ComposeBandJamParams>,
    ) -> String {
        if params.bars_text.is_some() && params.bars_file.is_some() {
            return command_error("INVALID_PARAMETER", "Provide ONE of bars_text or bars_file");
        }
        if params.dsl_text.is_some() && params.dsl_path.is_some() {
            return command_error("INVALID_PARAMETER", "Provide ONE of dsl_text or dsl_path");
        }
        self.execute_mutation(
            "compose.band_jam",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_band_jam",
        )
        .await
    }

    #[tool(
        description = "Song sheet planner and drafter: action=check validates structure/instruments/lanes/riffs, show renders readable markdown, approve stamps SHA-256 fingerprint (canonical sorted-key JSON), draft writes an approved sheet into a NEW project tab (tracks, regions, drums, guitar/bass riffs, layers, chord parts) and restores original project focus. Supports dry_run and cleanup_tab for verification."
    )]
    async fn compose_song_plan(
        &self,
        Parameters(params): Parameters<ComposeSongPlanParams>,
    ) -> String {
        if !matches!(
            params.action.as_str(),
            "check" | "show" | "approve" | "draft"
        ) {
            return command_error(
                "INVALID_PARAMETER",
                "action must be check, show, approve, or draft",
            );
        }
        if params.sheet.is_none() && params.path.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "sheet (file path or object) or path is required",
            );
        }
        self.execute_mutation(
            "compose.song_plan",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "compose_song_plan",
        )
        .await
    }

    #[tool(
        description = "Capture a local mix recipe JSON (track FX state, parameters, routing, tempo map; media excluded), diff current session against a saved recipe (semantic chunk comparison ignoring UI IDs, parameter tolerance 1e-6), or rebuild it into a new project tab with readback verification. Pure Lua engine."
    )]
    async fn mix_recipe(&self, Parameters(params): Parameters<MixRecipeParams>) -> String {
        if !matches!(params.action.as_str(), "capture" | "diff" | "rebuild") {
            return command_error(
                "INVALID_PARAMETER",
                "action must be capture, diff, or rebuild",
            );
        }
        if params.path.trim().is_empty() {
            return command_error("INVALID_PARAMETER", "path must be non-empty");
        }
        self.execute_mutation(
            "mix.recipe",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "mix_recipe",
        )
        .await
    }

    #[tool(
        name = "mix_apply",
        description = "Automated mix/master/fix engine using 35 built-in style profiles and REAPER stock plugins (ReaEQ, ReaComp, ReaVerbate, ReaLimit, JS Stereo Enhancer) on native Lua ReaScript. mode=mix applies role-matched volume/pan/EQ/comp (and optional MIX: reverb buses and sidechains); mode=master applies HP/glue/shelf/width/limiter chain on master; mode=fix applies corrective EQ. All engine FX tagged [MIX] so clean=true removes only engine FX. dry_run and named undo MCP: mix_apply."
    )]
    async fn mix_apply(&self, Parameters(params): Parameters<MixEngineParams>) -> String {
        if let Some(m) = &params.mode
            && !matches!(m.as_str(), "mix" | "master" | "fix")
        {
            return command_error("INVALID_PARAMETER", "mode must be mix, master, or fix");
        }
        self.execute_mutation(
            "mix.engine",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "mix_engine",
        )
        .await
    }

    #[tool(
        description = "Link a track FX parameter to a MIDI CC (controller 0..127, channel 1..16, scale -1..1, offset -1..1) via REAPER parameter modulation named config parameters with full readback verification and track-chunk rollback on failure. Named undo MCP: fx_link_midi_cc."
    )]
    async fn fx_link_midi_cc(&self, Parameters(params): Parameters<FxLinkMidiCcParams>) -> String {
        if params.controller.is_none() && params.cc.is_none() {
            return command_error(
                "INVALID_PARAMETER",
                "controller (MIDI CC 0..127) is required",
            );
        }
        self.execute_mutation(
            "fx.link_midi_cc",
            serde_json::to_value(&params).unwrap_or_else(|_| json!({})),
            "fx_link_midi_cc",
        )
        .await
    }

    #[tool(
        description = "List available hardware MIDI input devices in REAPER with input indices, names and configurability flags, plus all_devices (63) and virtual_keyboard (62) constants. Read-only."
    )]
    async fn midi_list_inputs(&self) -> String {
        self.execute_read_only("midi.list_inputs", json!({})).await
    }

    #[tool(
        description = r#"Lightweight round-trip liveness check from Rust through the active REAPER bridge and back (bridge.bridge_ping). Does not change the REAPER project. Use bridge_get_status for full health, adapter and version details. Read-only."#
    )]
    async fn bridge_ping(&self) -> String {
        use serde_json::json;

        let request = self.bridge.new_request("bridge.ping", json!({}));
        let payload = match self.bridge.execute(request).await {
            Ok(response) if response.ok => json!({
                "ok": true,
                "id": response.id,
                "protocol_version": response.version,
                "data": response.data,
            }),
            Ok(response) => json!({
                "ok": false,
                "id": response.id,
                "protocol_version": response.version,
                "error": response.error,
            }),
            Err(error) => json!({
                "ok": false,
                "error": {
                    "code": "BRIDGE_TRANSPORT_ERROR",
                    "message": error.to_string(),
                    "retryable": false,
                }
            }),
        };
        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|error| format!(r#"{{"ok":false,"error":"{error}"}}"#))
    }

    #[tool(
        description = r#"Read unified Rust server and bridge health status (adapter, alive flags, heartbeat ages, server/bridge versions, bridge build identity: lua/eel2 build_version, running script_sha256_prefix vs expected hashes, stale_lua_bridge/stale_eel2_bridge flags and bridge_identity, REAPER process count and operation log summary). Top-level project fields (project_name, track_count, item_count, edit_cursor_seconds, etc.) reflect the live heartbeat ONLY when alive=true: when alive=false they are null, snapshot_stale is true, and the last persisted on-disk values are grouped under cached_project. Does not change the REAPER project. Use bridge_ping for a minimal round-trip check. Read-only."#
    )]
    async fn bridge_get_status(&self) -> String {
        let mut status = match serde_json::to_value(self.bridge.status().await) {
            Ok(status) => status,
            Err(error) => {
                return format!(r#"{{"ok":false,"error":"status serialization failed: {error}"}}"#);
            }
        };
        status["operation_log"] = self.operation_logger.describe();
        serde_json::to_string_pretty(&status).unwrap_or_else(|error| {
            format!(r#"{{"ok":false,"error":"status serialization failed: {error}"}}"#)
        })
    }
}

impl ServerHandler for ReaperUnifiedServer {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        use crate::surface as s;

        let domain = Self::domain_catalog();
        let mut request = request;
        let orig_name = request.name.to_string();
        if orig_name != s::META_CALL
            && !s::is_meta_tool(&orig_name)
            && !domain.iter().any(|t| t.name == orig_name)
            && crate::legacy_aliases::find_legacy_alias(&orig_name).is_some()
        {
            let outer = json!({"name": orig_name, "arguments": Value::Object(request.arguments.clone().unwrap_or_default())});
            let mut rewritten = CallToolRequestParams::default();
            rewritten.name = s::META_CALL.into();
            rewritten.arguments = outer.as_object().cloned();
            rewritten.meta = request.meta.clone();
            request = rewritten;
        }
        let raw_tool = request.name.to_string();
        let outer_projection: Option<FieldProjection> =
            if let Some(args_map) = request.arguments.as_mut() {
                if raw_tool == s::META_CALL {
                    let p = extract_projection_from_map_flags(args_map, true, true);
                    if p.is_empty() { None } else { Some(p) }
                } else if !s::is_meta_tool(&raw_tool)
                    && let Some(t) = domain.iter().find(|t| t.name == raw_tool)
                {
                    extract_projection_for_tool(args_map, t)
                } else {
                    None
                }
            } else {
                None
            };
        let raw_args = Value::Object(request.arguments.clone().unwrap_or_default());
        let request_meta = serde_json::to_value(&request.meta)
            .unwrap_or_else(|error| json!({"serialization_error": error.to_string()}));
        let mcp_request_id = serde_json::to_value(&context.id)
            .unwrap_or_else(|error| json!({"serialization_error": error.to_string()}));

        let mut alias_used: Option<(String, String)> = None;
        let mut log_tool = raw_tool.clone();
        let mut log_args = raw_args.clone();
        let mut effective_request = request.clone();
        let mut direct_exec: Option<(String, Value, String)> = None;
        let mut pre_blocked: Option<CallToolResponse> = None;
        let mut inner_projection: Option<FieldProjection> = None;
        let mut batch_plan: Option<TypedBatchPlan> = None;
        let mut single_undo_label: Option<String> = None;

        if raw_tool == s::META_CALL {
            match serde_json::from_value::<s::ToolCallParams>(raw_args.clone()) {
                Err(e) => {
                    pre_blocked = Some(tool_error_json(
                        "INVALID_PARAMETER",
                        &format!(
                            "reaper_tool_call requires string 'name' and optional object 'arguments': {e}"
                        ),
                        None,
                    ));
                }
                Ok(p) if p.calls.is_some() => {
                    log_tool = "reaper_tool_call".to_string();
                    if !p.name.trim().is_empty() {
                        pre_blocked = Some(tool_error_json(
                            "INVALID_PARAMETER",
                            "reaper_tool_call accepts either `name` or `calls`, not both",
                            Some(json!({"pre_validation_failed": true, "executed_steps": 0})),
                        ));
                    } else {
                        match self.prepare_tool_calls_batch(&p) {
                            Ok(plan) => batch_plan = Some(plan),
                            Err(resp) => pre_blocked = Some(*resp),
                        }
                    }
                }
                Ok(p) => {
                    single_undo_label = p
                        .undo_label
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let caller_confirmed = p.confirm.unwrap_or(false);
                    let requested_name = p.name.trim().to_string();
                    let alias = if domain.iter().any(|t| t.name == requested_name) {
                        None
                    } else {
                        crate::legacy_aliases::find_legacy_alias(&requested_name)
                    };
                    let target_name = alias
                        .map(|a| a.new_name.to_string())
                        .unwrap_or_else(|| requested_name.clone());
                    if let Some(a) = alias {
                        alias_used = Some((a.old_name.to_string(), target_name.clone()));
                    }
                    log_tool = if target_name.is_empty() {
                        raw_tool.clone()
                    } else {
                        target_name.clone()
                    };
                    if target_name.is_empty() || s::is_meta_tool(&target_name) {
                        pre_blocked = Some(tool_error_json(
                            "INVALID_PARAMETER",
                            "name must be a non-empty domain tool name (do not nest meta-tools)",
                            None,
                        ));
                    } else if let Some(target) = domain.iter().find(|t| t.name == target_name) {
                        let target_ro = s::tool_is_read_only(target);
                        if !s::domain_tool_allowed(&self.surface, &target_name, target_ro) {
                            let code = if self.surface.read_only && !target_ro {
                                "READ_ONLY_PROFILE"
                            } else {
                                "TOOL_NOT_IN_PROFILE"
                            };
                            pre_blocked = Some(tool_error_json(
                                code,
                                &format!(
                                    "Tool '{target_name}' is not allowed by the active surface configuration. Use reaper_tool_search to find allowed tools."
                                ),
                                Some(
                                    json!({"surface": s::config_json(&self.surface), "read_only": target_ro}),
                                ),
                            ));
                        } else if let Some(a) = alias.filter(|a| !a.auto_execute) {
                            pre_blocked = Some(tool_error_json(
                                "REPLACED_TOOL",
                                &format!(
                                    "Legacy tool '{requested_name}' cannot be auto-executed safely; use its replacement directly."
                                ),
                                Some(json!({
                                    "replaced_from": requested_name,
                                    "replacement": crate::legacy_aliases::replacement_details(a),
                                })),
                            ));
                        } else {
                            match s::parse_arguments_object(p.arguments.as_ref()) {
                                Err(msg) => {
                                    pre_blocked =
                                        Some(tool_error_json("INVALID_PARAMETER", &msg, None));
                                }
                                Ok(caller_map) => {
                                    let mut map = if let Some(a) = alias {
                                        crate::legacy_aliases::translate_alias_args(a, &caller_map)
                                    } else {
                                        caller_map
                                    };
                                    if p.dry_run == Some(true)
                                        && map.get("dry_run").map(Value::is_null).unwrap_or(true)
                                    {
                                        map.insert("dry_run".to_string(), json!(true));
                                    }
                                    inner_projection =
                                        extract_projection_for_tool(&mut map, target);
                                    log_args = Value::Object(map.clone());
                                    let target_supports_dry_run = target
                                        .input_schema
                                        .get("properties")
                                        .and_then(Value::as_object)
                                        .is_some_and(|props| props.contains_key("dry_run"));
                                    let caller_dry_run = map
                                        .get("dry_run")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    let is_dry_run = target_supports_dry_run && caller_dry_run;
                                    let already_described = self
                                        .described_tools
                                        .lock()
                                        .map(|set| set.contains(&target_name))
                                        .unwrap_or(false);
                                    if caller_dry_run && !target_supports_dry_run {
                                        pre_blocked = Some(tool_error_json(
                                            "DRY_RUN_UNSUPPORTED",
                                            &format!(
                                                "Tool '{target_name}' does not declare dry_run support in its input_schema; the dry_run flag would be ignored. Call reaper_tool_describe first to review and execute it explicitly."
                                            ),
                                            Some(json!({
                                                "input_schema": inlined_tool_schema(target),
                                                "read_only": target_ro,
                                            })),
                                        ));
                                    } else if let Some((code, msg)) = alias.and_then(|a| {
                                        crate::legacy_aliases::validate_direct_args(a, &map)
                                    }) {
                                        pre_blocked = Some(tool_error_json(code, &msg, None));
                                    } else if !target_ro
                                        && !already_described
                                        && !is_dry_run
                                        && !caller_confirmed
                                        && !(target_name == "reaper_api_call"
                                            && reaper_api_call_is_read_only(&map))
                                    {
                                        if let Ok(mut set) = self.described_tools.lock() {
                                            set.insert(target_name.clone());
                                        }
                                        let mut extra = json!({
                                            "input_schema": target.input_schema,
                                            "read_only": false,
                                        });
                                        if let Some(a) = alias {
                                            extra["replaced_from"] = json!(a.old_name);
                                        }
                                        pre_blocked = Some(tool_error_json(
                                            "DESCRIBE_REQUIRED",
                                            &format!(
                                                "Tool '{target_name}' modifies REAPER and was not described first. Review input_schema included in this response, then retry reaper_tool_call with the same name and arguments (or pass dry_run: true first)."
                                            ),
                                            Some(extra),
                                        ));
                                    } else if let Some(a) =
                                        alias.filter(|a| a.direct_bridge_command.is_some())
                                    {
                                        direct_exec = Some((
                                            a.direct_bridge_command.unwrap().to_string(),
                                            Value::Object(map),
                                            a.old_name.to_string(),
                                        ));
                                    } else if let Some(blocked) = validate_reaper_tool_call_args(
                                        &target_name,
                                        &map,
                                        target,
                                    ) {
                                        pre_blocked = Some(blocked);
                                    } else {
                                        let mut inner_req = request.clone();
                                        inner_req.name = target_name.into();
                                        map.remove("include_schema");
                                        inner_req.arguments = Some(map);
                                        effective_request = inner_req;
                                    }
                                }
                            }
                        }
                    } else {
                        let names: Vec<&str> = domain.iter().map(|t| t.name.as_ref()).collect();
                        let hints = s::did_you_mean(&requested_name, &names, 3);
                        pre_blocked = Some(tool_error_json(
                            "TOOL_NOT_FOUND",
                            &format!(
                                "Unknown tool '{requested_name}'. Did you mean: {}? Use reaper_tool_search to discover valid tool names.",
                                hints.join(", ")
                            ),
                            Some(json!({"did_you_mean": hints})),
                        ));
                    }
                }
            }
        } else if !s::is_meta_tool(&raw_tool)
            && let Some(target) = domain.iter().find(|t| t.name == raw_tool)
            && !s::domain_tool_allowed(&self.surface, &raw_tool, s::tool_is_read_only(target))
        {
            pre_blocked = Some(tool_error_json(
                if self.surface.read_only {
                    "READ_ONLY_PROFILE"
                } else {
                    "TOOL_NOT_IN_PROFILE"
                },
                &format!("Tool '{raw_tool}' is disabled by the active surface configuration."),
                Some(json!({"surface": s::config_json(&self.surface)})),
            ));
        } else if !s::is_meta_tool(&raw_tool)
            && let Some(target) = domain.iter().find(|t| t.name == raw_tool)
            && let Some(blocked) = validate_reaper_tool_call_args(&raw_tool, raw_args.as_object().expect("raw_args object"), target)
        {
            // Same strict unknown-field validation on direct tools/call as reaper_tool_call.
            pre_blocked = Some(blocked);
        }

        if !s::is_meta_tool(&raw_tool)
            && pre_blocked.is_none()
            && let Some(obj) = effective_request.arguments.as_mut()
        {
            obj.remove("include_schema");
        }
        let project_before = serde_json::to_value(self.bridge.status().await)
            .unwrap_or_else(|error| json!({"serialization_error": error.to_string()}));
        let start = self.operation_logger.begin(
            &log_tool,
            log_args,
            request_meta,
            mcp_request_id,
            project_before,
        );

        let dispatch = std::panic::AssertUnwindSafe(async move {
            if let Some(resp) = pre_blocked {
                Ok(resp)
            } else if let Some(plan) = batch_plan {
                Ok(self.run_tool_calls_batch(plan, context).await)
            } else if let Some((cmd, args, legacy_name)) = direct_exec {
                Ok(CallToolResponse::Complete(CallToolResult::success(vec![
                    ContentBlock::text(self.execute_mutation(&cmd, args, &legacy_name).await),
                ])))
            } else {
                let router = Self::tool_router();
                if let Some(lbl) = single_undo_label {
                    let _batch_lock = self.batch_lock.lock().await;
                    let prev = self.set_undo_label_override(Some(lbl));
                    let res = router
                        .call(ToolCallContext::new(self, effective_request, context))
                        .await;
                    self.set_undo_label_override(prev);
                    res
                } else {
                    router
                        .call(ToolCallContext::new(self, effective_request, context))
                        .await
                }
            }
        });
        let result = match futures::FutureExt::catch_unwind(dispatch).await {
            Ok(res) => res,
            Err(_) => Err(McpError::internal_error(
                format!("Tool handler '{log_tool}' panicked; caught by server guard"),
                Some(json!({"tool": log_tool})),
            )),
        };

        let mut result = result;
        if let Some((old_name, new_name)) = &alias_used
            && let Ok(CallToolResponse::Complete(res)) = result.as_mut()
        {
            let warning = format!(
                "Legacy tool '{old_name}' was replaced by '{new_name}'. Arguments were translated automatically; call '{new_name}' directly in future."
            );
            for block in &mut res.content {
                if let ContentBlock::Text(t) = block
                    && let Ok(mut v) = serde_json::from_str::<Value>(&t.text)
                    && let Some(obj) = v.as_object_mut()
                {
                    obj.insert("deprecation_warning".into(), json!(warning));
                    if !obj.get("meta").is_some_and(|m| m.is_object()) {
                        obj.insert("meta".into(), json!({}));
                    }
                    if let Some(meta) = obj.get_mut("meta").and_then(Value::as_object_mut) {
                        meta.insert("deprecation_warning".into(), json!(warning));
                        meta.insert("replaced_from".into(), json!(old_name));
                        meta.insert("replaced_by".into(), json!(new_name));
                    }
                    if let Ok(serialized) = serde_json::to_string_pretty(&v) {
                        t.text = serialized;
                    }
                }
            }
        }

        if let Ok(CallToolResponse::Complete(res)) = result.as_mut()
            && res.is_error != Some(true)
        {
            let failed_body = res.content.iter().any(|block| {
                if let ContentBlock::Text(t) = block
                    && let Ok(v) = serde_json::from_str::<Value>(&t.text)
                {
                    return response_body_is_failure(&v);
                }
                false
            });
            if failed_body {
                res.is_error = Some(true);
            }
        }

        let projections: Vec<FieldProjection> = [outer_projection, inner_projection]
            .into_iter()
            .flatten()
            .collect();
        if !projections.is_empty()
            && let Ok(CallToolResponse::Complete(res)) = result.as_mut()
            && res.is_error != Some(true)
        {
            for block in &mut res.content {
                if let ContentBlock::Text(t) = block
                    && let Ok(mut v) = serde_json::from_str::<Value>(&t.text)
                    && v.get("success") != Some(&json!(false))
                    && v.get("ok") != Some(&json!(false))
                {
                    for p in &projections {
                        p.apply(&mut v);
                    }
                    if let Ok(serialized) = serde_json::to_string_pretty(&v) {
                        t.text = serialized;
                    }
                }
            }
        }

        let project_after = serde_json::to_value(self.bridge.status().await)
            .unwrap_or_else(|error| json!({"serialization_error": error.to_string()}));
        let outcome = match &result {
            Ok(CallToolResponse::Complete(response)) => serde_json::to_value(response)
                .unwrap_or_else(|error| json!({"serialization_error": error.to_string()})),
            Ok(response) => json!({"response_kind": format!("{response:?}")}),
            Err(error) => serde_json::to_value(error)
                .map(|error| json!({"mcp_error": error}))
                .unwrap_or_else(|error| json!({"serialization_error": error.to_string()})),
        };
        self.operation_logger.finish(start, project_after, outcome);
        result
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult {
            tools: crate::surface::visible_tools(
                &self.surface,
                &Self::domain_catalog(),
                &Self::meta_catalog(),
            ),
            ..Default::default()
        })
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        if crate::surface::is_meta_tool(name) {
            return Self::meta_catalog().into_iter().find(|t| t.name == name);
        }
        Self::domain_catalog().into_iter().find(|t| {
            t.name == name
                && crate::surface::domain_tool_allowed(
                    &self.surface,
                    name,
                    crate::surface::tool_is_read_only(t),
                )
        })
    }

    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        let mut implementation = Implementation::default();
        implementation.name = "stainless-reaper-mcp".into();
        implementation.version = env!("CARGO_PKG_VERSION").into();
        info.server_info = implementation;
        info.instructions = Some(crate::surface::build_instructions(&self.surface));
        info
    }
}

impl ReaperUnifiedServer {
    #[allow(clippy::too_many_arguments)]
    async fn execute_render_via_cli(
        &self,
        kind: &str,
        render_args: Value,
        run_async: bool,
        timeout_secs: f64,
        overwrite: bool,
        fallback: bool,
        slow_ratio: Option<f64>,
        expected_sf_label: Option<String>,
        expected_sf_bits: Option<u32>,
        is_wav_target: bool,
    ) -> String {
        if !timeout_secs.is_finite() || timeout_secs < 1.0 {
            return command_error(
                "INVALID_PARAMETER",
                "cli_timeout_seconds (timeout_seconds) must be a finite number >= 1",
            );
        }
        let timeout_secs = timeout_secs.min(7200.0);
        let bridge_root = self.bridge.lua_root().to_path_buf();
        let job_id = uuid::Uuid::new_v4().simple().to_string();
        let cli_temp_dir = bridge_root.join("cli_render_jobs").join(&job_id);
        if let Err(e) = tokio::fs::create_dir_all(&cli_temp_dir).await {
            return command_error(
                "CLI_RENDER_IO",
                format!(
                    "Cannot create CLI job temp directory {}: {e}",
                    cli_temp_dir.display()
                ),
            );
        }
        let rpp_path = cli_temp_dir.join("snapshot.rpp");
        let prep_raw = self
            .execute_bridge_with_timeout(
                "render.cli_prepare",
                json!({
                    "kind": kind,
                    "rpp_path": rpp_path.to_string_lossy(),
                    "render_args": render_args.clone(),
                }),
                Some("MCP: render_via_cli snapshot (state restored)".into()),
                Duration::from_secs(60),
            )
            .await;

        let d = match serde_json::from_str::<Value>(&prep_raw) {
            Ok(v) if v.get("success").and_then(Value::as_bool) == Some(true) => {
                v.get("data").cloned().unwrap_or(json!({}))
            }
            _ => {
                let _ = tokio::fs::remove_dir_all(&cli_temp_dir).await;
                return prep_raw;
            }
        };
        let targets: Vec<String> = d
            .get("targets")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if targets.is_empty() {
            let _ = tokio::fs::remove_dir_all(&cli_temp_dir).await;
            return command_error(
                "CLI_RENDER_NO_TARGETS",
                "render.cli_prepare returned no target file paths",
            );
        }

        let exe_from_bridge = d
            .get("exe_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from);
        let exe_path = crate::render_cli::resolve_reaper_cli_executable(exe_from_bridge.as_deref());
        let Some(exe_path) = exe_path else {
            let _ = tokio::fs::remove_dir_all(&cli_temp_dir).await;
            return command_error(
                "CLI_RENDER_EXE_NOT_FOUND",
                "Could not locate REAPER executable for out-of-process CLI render (set STAINLESS_REAPER_MCP_REAPER_EXE)",
            );
        };

        let backup_pairs = match crate::render_cli::prepare_existing_target_backups(
            &targets,
            overwrite,
            &cli_temp_dir,
        ) {
            Ok(p) => p,
            Err(msg) => {
                let _ = tokio::fs::remove_dir_all(&cli_temp_dir).await;
                let code = if msg.starts_with("Render target already exists") {
                    "RENDER_TARGET_EXISTS"
                } else {
                    "CLI_RENDER_IO"
                };
                return command_error(code, msg);
            }
        };

        let stderr_log = cli_temp_dir.join("stderr.log");
        let stdout_log = cli_temp_dir.join("stdout.log");
        let open_logs = (|| -> std::io::Result<(std::fs::File, std::fs::File)> {
            let ef = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&stderr_log)?;
            let of = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&stdout_log)?;
            Ok((ef, of))
        })();
        let (err_file, out_file) = match open_logs {
            Ok(f) => f,
            Err(e) => {
                crate::render_cli::restore_backup_pairs(&backup_pairs);
                let _ = tokio::fs::remove_dir_all(&cli_temp_dir).await;
                return command_error(
                    "CLI_RENDER_IO",
                    format!(
                        "Cannot open child log files in {}: {e}",
                        cli_temp_dir.display()
                    ),
                );
            }
        };

        let cfg_file = d
            .get("cfg_file")
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file());
        let cli_args = crate::render_cli::build_reaper_cli_args(cfg_file.as_deref(), &rpp_path);
        let mut cmd = std::process::Command::new(&exe_path);
        cmd.args(&cli_args)
            .current_dir(&cli_temp_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(out_file))
            .stderr(std::process::Stdio::from(err_file))
            .env(
                "REAPER_UNIFIED_BRIDGE_DIR",
                cli_temp_dir.join("child_bridge_root"),
            )
            .env("STAINLESS_REAPER_MCP_AUTO_SETUP", "0");
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let spawn_res = cmd.spawn();
        drop(cmd);
        let child = match spawn_res {
            Ok(c) => c,
            Err(e) => {
                crate::render_cli::restore_backup_pairs(&backup_pairs);
                let _ = tokio::fs::remove_dir_all(&cli_temp_dir).await;
                return command_error(
                    "CLI_RENDER_SPAWN_FAILED",
                    format!("Failed to spawn {} for CLI render: {e}", exe_path.display()),
                );
            }
        };
        let child_pid = child.id();

        let job_path = bridge_root.join("jobs").join(format!("{job_id}.json"));
        let job_file_str = job_path.to_string_lossy().into_owned();
        let cancel_marker_path = bridge_root.join("jobs").join(format!("{job_id}.cancel"));
        let timeout_dur = Duration::from_secs_f64(timeout_secs);

        let mut result_map = serde_json::Map::new();
        for k in [
            "start_time",
            "end_time",
            "format_code",
            "render_format_effective",
            "render_bounds_flag",
            "tail_seconds",
        ] {
            if let Some(v) = d.get(k).filter(|x| !x.is_null()) {
                result_map.insert(k.to_string(), v.clone());
            }
        }
        result_map.insert("render_via_cli".into(), json!(true));
        let req_sf = d
            .get("requested_sample_format")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| expected_sf_label.clone());
        if let Some(sf) = &req_sf {
            result_map.insert("requested_sample_format".into(), json!(sf));
        }
        let audio_s = d
            .get("audio_seconds")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| {
                let s = d.get("start_time").and_then(Value::as_f64).unwrap_or(0.0);
                let e = d.get("end_time").and_then(Value::as_f64).unwrap_or(0.0);
                (e - s).max(0.0)
            });
        let manifest_entries = d
            .get("manifest_entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let manifest_folder = if kind == "render.stems" {
            d.get("folder")
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from)
        } else {
            None
        };
        if kind == "render.stems" {
            let stems_v = d
                .get("stems_base")
                .cloned()
                .unwrap_or_else(|| json!(manifest_entries.clone()));
            result_map.insert("stems".into(), stems_v.clone());
            result_map.insert("files".into(), stems_v);
            if let Some(f) = d.get("folder").cloned() {
                result_map.insert("folder".into(), f);
            }
            result_map.insert("through_master".into(), json!(false));
        } else {
            result_map.insert(
                "files".into(),
                d.get("files_base").cloned().unwrap_or_else(|| json!([])),
            );
            if let Some(o) = d
                .get("output")
                .cloned()
                .or_else(|| targets.first().map(|t| json!(t)))
            {
                result_map.insert("output".into(), o);
            }
        }

        let sup_cfg = crate::render_cli::CliSupervisorConfig {
            job_id: job_id.clone(),
            job_path: job_path.clone(),
            cancel_marker_path: cancel_marker_path.clone(),
            temp_dir: cli_temp_dir.clone(),
            stderr_log_path: stderr_log,
            kind: kind.to_string(),
            targets: targets.clone(),
            result_base: Value::Object(result_map),
            manifest_folder,
            manifest_entries,
            audio_seconds: audio_s,
            timeout: timeout_dur,
            backup_pairs,
        };
        std::thread::spawn(move || {
            crate::render_cli::run_cli_supervisor(child, sup_cfg);
        });

        if run_async {
            return serde_json::to_string_pretty(&json!({
                "success": true,
                "engine": "rust_cli_render",
                "data": {
                    "started": true,
                    "job_id": job_id,
                    "state": "rendering",
                    "action": kind,
                    "render_via_cli": true,
                    "job_file": job_file_str,
                    "status_tool": "track_job_status",
                    "child_pid": child_pid,
                    "timeout_seconds": timeout_secs,
                    "files_planned": targets,
                    "note": "Out-of-process `reaper -renderproject` child render started. Live REAPER main thread is NOT blocked. Poll track_job_status(job_id) — on poll timeout it returns success=true, wait_timed_out=true (keep polling, NEVER start another render for this window). Cancel cleanly with track_job_cancel(job_id).",
                }
            }))
            .unwrap_or_else(|_| r#"{"success":true}"#.to_string());
        }

        let await_deadline =
            std::time::Instant::now() + Duration::from_secs_f64(timeout_secs + 20.0);
        let mut terminal_job: Option<Value> = None;
        while std::time::Instant::now() < await_deadline {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Ok(text) = tokio::fs::read_to_string(&job_path).await
                && let Ok(j) = serde_json::from_str::<Value>(&text)
            {
                let st = j.get("state").and_then(Value::as_str).unwrap_or("");
                if matches!(st, "finished" | "failed") {
                    terminal_job = Some(j);
                    break;
                }
            }
        }

        let enhance = |raw: String| -> String {
            let enh = enhance_render_result_json_with(raw, slow_ratio);
            if is_wav_target
                && let Some(sf) = expected_sf_label.as_deref()
                && let Ok(mut payload) = serde_json::from_str::<Value>(&enh)
                && payload.get("success").and_then(Value::as_bool) == Some(true)
                && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
            {
                apply_format_match_check(data, sf, expected_sf_bits.unwrap_or(0));
                if let Ok(s) = serde_json::to_string_pretty(&payload) {
                    return s;
                }
            }
            enh
        };

        match terminal_job {
            Some(j) if j.get("state").and_then(Value::as_str) == Some("finished") => {
                let res_v = j.get("result").cloned().unwrap_or(json!({}));
                let wrapped = json!({"success": true, "engine": "rust_cli_render", "data": res_v})
                    .to_string();
                let out = enhance(wrapped);
                if let Ok(mut payload) = serde_json::from_str::<Value>(&out)
                    && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
                {
                    data.insert("job_file".into(), json!(job_file_str));
                    return serde_json::to_string_pretty(&payload).unwrap_or(out);
                }
                out
            }
            Some(j) => {
                let cancelled = j.get("cancelled").and_then(Value::as_bool) == Some(true);
                if !cancelled && fallback {
                    let fb_timeout = if kind == "render.project" { 600 } else { 900 };
                    let label = if kind == "render.project" {
                        "MCP: render_project".into()
                    } else {
                        "MCP: render_stems".into()
                    };
                    let fb_raw = self
                        .execute_bridge_with_timeout(
                            kind,
                            render_args,
                            Some(label),
                            Duration::from_secs(fb_timeout),
                        )
                        .await;
                    let out = enhance(fb_raw);
                    if let Ok(mut payload) = serde_json::from_str::<Value>(&out)
                        && payload.get("success").and_then(Value::as_bool) == Some(true)
                        && let Some(data) = payload.get_mut("data").and_then(Value::as_object_mut)
                    {
                        data.insert("cli_render_fallback".into(), json!(true));
                        data.insert(
                            "cli_error".into(),
                            j.get("error").cloned().unwrap_or(Value::Null),
                        );
                        return serde_json::to_string_pretty(&payload).unwrap_or(out);
                    }
                    return out;
                }
                serde_json::to_string_pretty(&json!({
                    "success": false,
                    "engine": "rust_cli_render",
                    "error": {
                        "code": if cancelled { "CLI_RENDER_CANCELLED" } else { "CLI_RENDER_FAILED" },
                        "message": j.get("error").and_then(Value::as_str).unwrap_or("CLI render failed"),
                        "retryable": false,
                        "cancelled": cancelled,
                        "exit_code": j.get("exit_code").cloned().unwrap_or(Value::Null),
                        "stderr_tail": j.get("stderr_tail").cloned().unwrap_or(Value::Null),
                        "job_file": job_file_str,
                    }
                }))
                .unwrap_or_else(|_| r#"{"success":false}"#.to_string())
            }
            None => {
                let _ = crate::render_cli::write_job_json_atomic(
                    &cancel_marker_path,
                    &json!({"cancel_requested_unix_ms": chrono::Utc::now().timestamp_millis(), "reason": "sync await deadline"}),
                );
                serde_json::to_string_pretty(&json!({
                    "success": false,
                    "error": {
                        "code": "CLI_RENDER_SUPERVISOR_TIMEOUT", "retryable": false,
                        "message": "CLI render did not write terminal job file within timeout budget; cancel marker written to stop child. Query track_job_status(job_id) before doing anything else — do NOT start a duplicate render.",
                        "job_file": job_file_str, "job_id": job_id,
                    }
                }))
                .unwrap_or_else(|_| r#"{"success":false}"#.to_string())
            }
        }
    }
}

impl Default for ReaperUnifiedServer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn normalize_fx_batch_outer_success_aligns_envelope_with_data() {
        let failed_raw = serde_json::json!({
            "ok": true, "success": true,
            "data": {
                "success": false, "partial": true, "total": 2, "applied": 1, "failed": 1,
                "errors": [{"entry_index": 1, "message": "readback mismatch"}]
            }
        }).to_string();
        let fixed: Value = serde_json::from_str(&normalize_fx_batch_outer_success(failed_raw)).unwrap();
        assert_eq!(fixed["success"], false);
        assert_eq!(fixed["data"]["success"], false);
        assert_eq!(fixed["error"]["code"], "BATCH_SET_PARAMS_PARTIAL_FAILURE");
        assert_eq!(fixed["error"]["partial"], true);

        let ok_raw = serde_json::json!({
            "ok": true, "success": true,
            "data": {"success": true, "total": 2, "applied": 2, "failed": 0}
        }).to_string();
        let ok_out: Value = serde_json::from_str(&normalize_fx_batch_outer_success(ok_raw)).unwrap();
        assert_eq!(ok_out["success"], true);
        assert!(ok_out.get("error").is_none());

        let skipped_raw = serde_json::json!({
            "ok": true, "success": true,
            "data": {"success": true, "total": 1, "applied": 1, "failed": 0, "results": [{"readback_skipped": true}]}
        }).to_string();
        let skip_out: Value = serde_json::from_str(&normalize_fx_batch_outer_success(skipped_raw)).unwrap();
        assert_eq!(skip_out["success"], true);
    }

    use super::*;

    #[test]
    fn fx_set_param_outer_success_matches_readback_verified_and_schemas_expose_new_fields() {
        let mismatch_raw = json!({
            "success": true, "engine": "lua", "id": "x",
            "data": {"verified": false, "success": false, "error_code": "PARAM_READBACK_MISMATCH",
                     "display_after": "-6.6 dB", "warning": "mismatch", "normalized_after": 0.52}
        })
        .to_string();
        let mapped: Value =
            serde_json::from_str(&normalize_fx_set_param_response(mismatch_raw)).unwrap();
        assert_eq!(mapped["success"], false);
        assert_eq!(mapped["error"]["code"], "PARAM_READBACK_MISMATCH");
        assert_eq!(mapped["data"]["display_after"], "-6.6 dB");

        let ok_raw = json!({"success": true, "data": {"verified": true, "success": true}}).to_string();
        let ok_mapped: Value =
            serde_json::from_str(&normalize_fx_set_param_response(ok_raw)).unwrap();
        assert_eq!(ok_mapped["success"], true);
        assert!(ok_mapped.get("error").is_none());

        let dry_raw = json!({"success": true, "data": {"dry_run": true}}).to_string();
        let dry_mapped: Value =
            serde_json::from_str(&normalize_fx_set_param_response(dry_raw)).unwrap();
        assert_eq!(dry_mapped["success"], true);

        let router = ReaperUnifiedServer::tool_router();
        let gp = router.get("fx_get_params").unwrap();
        for key in ["param_indices", "param", "name_contains", "offset", "min_index", "max_index"] {
            assert!(gp.input_schema["properties"].get(key).is_some(), "missing {key}");
        }
        let guide = router.get("reaper_guide").unwrap();
        assert!(guide.input_schema["properties"].get("topic").is_some());
        assert!(guide.input_schema.get("required").is_none()
            || guide.input_schema["required"] == json!([]));

        assert!(crate::guide::guide_for_topic("safety").unwrap().contains("dry_run"));
        let overview = crate::guide::guide_for_topic("overview").unwrap();
        assert!(overview.len() < crate::guide::REAPER_USAGE_GUIDE.len() / 2);
        assert!(crate::guide::guide_for_topic("does_not_exist").is_none());
    }

    #[tokio::test]
    async fn issue4_tools_registered_read_only_and_job_status_disk_read() {
        let router = ReaperUnifiedServer::tool_router();
        for name in ["compare_audio_files", "fx_tune_multi", "track_job_status"] {
            assert!(router.get(name).is_some(), "missing {name}");
        }
        assert!(crate::logging::is_read_only_tool("compare_audio_files"));
        assert!(crate::logging::is_read_only_tool("track_job_status"));
        assert!(!crate::logging::is_read_only_tool("fx_tune_multi"));

        let domain = ReaperUnifiedServer::domain_catalog();
        let ro = |n: &str| {
            domain
                .iter()
                .find(|t| t.name.as_ref() == n)
                .and_then(|t| t.annotations.as_ref())
                .and_then(|a| a.read_only_hint)
        };
        assert_eq!(ro("compare_audio_files"), Some(true));
        assert_eq!(ro("track_job_status"), Some(true));
        assert_eq!(ro("fx_tune_multi"), Some(false));

        let fsp = router.get("fx_set_param").unwrap();
        for k in ["verify_audio", "revert_if_silent", "verify_seconds", "verify_start_time", "verify_end_time"] {
            assert!(fsp.input_schema["properties"].get(k).is_some(), "fx_set_param missing {k}");
        }
        let tf = router.get("track_freeze").unwrap();
        assert!(tf.input_schema["properties"].get("async").is_some(), "track_freeze must expose 'async' param");
        let tjs = router.get("track_job_status").unwrap();
        assert_eq!(tjs.input_schema["required"], json!(["job_id"]));

        let tmp = tempfile::tempdir().unwrap();
        let jobs_dir = tmp.path().join("jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        let client = BridgeClient::with_root(tmp.path().to_path_buf());
        let server = ReaperUnifiedServer::with_bridge_and_surface_config(
            client,
            crate::surface::SurfaceConfig::default(),
        );

        let bad_id = server
            .track_job_status(Parameters(TrackJobStatusParams {
                job_id: "../escape".into(),
                wait: false,
                timeout_seconds: None,
                close_modal_on_error: false,
                slow_render_ratio: None,
            }))
            .await;
        let v_bad: Value = serde_json::from_str(&bad_id).unwrap();
        assert_eq!(v_bad["error"]["code"], "INVALID_PARAMETER");

        let missing = server
            .track_job_status(Parameters(TrackJobStatusParams {
                job_id: "nope-job".into(),
                wait: false,
                timeout_seconds: None,
                close_modal_on_error: false,
                slow_render_ratio: None,
            }))
            .await;
        let v_miss: Value = serde_json::from_str(&missing).unwrap();
        assert_eq!(v_miss["error"]["code"], "JOB_NOT_FOUND");

        let file_path = tmp.path().join("frozen.wav");
        std::fs::write(&file_path, b"fake wav bytes stable size").unwrap();
        let job_doc = json!({
            "job_id": "good-job-1", "state": "finished", "action": "freeze",
            "freeze_count_before": 0, "freeze_count_after": 1, "verified": true,
            "selection_restored": true, "source_files_after": [file_path.to_string_lossy()],
        });
        std::fs::write(
            jobs_dir.join("good-job-1.json"),
            serde_json::to_vec(&job_doc).unwrap(),
        )
        .unwrap();
        let ok = server
            .track_job_status(Parameters(TrackJobStatusParams {
                job_id: "good-job-1".into(),
                wait: false,
                timeout_seconds: None,
                close_modal_on_error: false,
                slow_render_ratio: None,
            }))
            .await;
        let v_ok: Value = serde_json::from_str(&ok).unwrap();
        assert_eq!(v_ok["success"], true);
        assert_eq!(v_ok["data"]["job_state"], "finished");

        let waited = server
            .track_job_status(Parameters(TrackJobStatusParams {
                job_id: "good-job-1".into(),
                wait: true,
                timeout_seconds: Some(5.0),
                close_modal_on_error: false,
                slow_render_ratio: None,
            }))
            .await;
        let v_wait: Value = serde_json::from_str(&waited).unwrap();
        assert_eq!(v_wait["success"], true, "{v_wait}");
        assert_eq!(v_wait["data"]["file_size_stable"], true);
        assert_eq!(v_wait["data"]["verified_freeze_count"], true);
    }

    #[test]
    fn batch_expansion_tools_registered_with_expected_schemas() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "track_freeze_batch",
            "track_unfreeze_batch",
            "fx_batch_add",
            "fx_batch_set_enabled",
            "fx_batch_set_preset",
            "send_batch_edit",
            "send_batch_delete",
            "tempo_batch_apply",
        ] {
            assert!(router.get(name).is_some(), "missing tool {name}");
        }

        let freeze = router.get("track_freeze").unwrap();
        assert_eq!(freeze.input_schema["required"], json!(["track_index"]));

        for (tool_name, prop, required_first_field) in [
            ("item_batch_apply", "entries", "item_index"),
            ("fx_remove_batch", "entries", "track_index"),
            ("midi_insert_notes_batch", "notes", "pitch"),
        ] {
            let tool = router.get(tool_name).unwrap();
            let schema = &tool.input_schema["properties"][prop];
            let any_of = schema["anyOf"].as_array().unwrap_or_else(|| {
                panic!("{tool_name}.{prop} must expose native-array-or-string anyOf: {schema}")
            });
            assert_eq!(any_of.len(), 2);
            assert_eq!(any_of[0]["type"], "array");
            assert_eq!(any_of[1]["type"], "string");
            assert!(
                any_of[0]["items"]["properties"][required_first_field].is_object(),
                "{tool_name}.{prop} array items schema must expose {required_first_field}: {schema}"
            );
        }

        let batch_apply = router.get("item_batch_apply").unwrap();
        let item_props = &batch_apply.input_schema["properties"]["entries"]["anyOf"][0]["items"]
            ["properties"];
        assert!(item_props.get("move_to_track").is_some());
        assert!(item_props.get("duplicate").is_some());
    }

    #[test]
    fn project_get_structure_registered_without_required_params() {
        let router = ReaperUnifiedServer::tool_router();
        let tool = router.get("project_get_structure").unwrap();
        assert_eq!(tool.name.as_ref(), "project_get_structure");
        assert!(
            tool.input_schema.get("required").is_none()
                || tool.input_schema["required"] == json!([])
        );
        assert_eq!(
            tool.input_schema["properties"]["include_fx_params"]["type"],
            "boolean"
        );
        assert_eq!(
            tool.input_schema["properties"]["include_items"]["type"],
            "boolean"
        );
    }

    #[test]
    fn reaper_api_tools_registered_with_expected_schemas() {
        let router = ReaperUnifiedServer::tool_router();
        let names = router.list_all();
        let total = names.len();
        assert!(total > 230, "expected consolidated tool set, got {total}");

        let call = router.get("reaper_api_call").expect("reaper_api_call tool");
        let req = call.input_schema["required"].as_array().expect("required");
        assert_eq!(req.len(), 1);
        assert_eq!(req[0], "method");
        assert!(call.input_schema["properties"].get("args").is_some());
        assert!(call.input_schema["properties"].get("dry_run").is_some());

        let list = router.get("reaper_api_list").expect("reaper_api_list tool");
        let no_required = match list.input_schema.get("required") {
            None => true,
            Some(v) => v.as_array().map(|a| a.is_empty()).unwrap_or(false),
        };
        assert!(no_required);
        for field in [
            "method", "category", "mutating", "search", "offset", "limit",
        ] {
            assert!(
                list.input_schema["properties"].get(field).is_some(),
                "{field}"
            );
        }
        assert!(router.get("bridge_get_capabilities").is_some());
        assert!(router.get("reaper_guide").is_some());
        assert!(router.get("reaper_setup").is_some());
        let rs = router.get("reaper_setup").unwrap();
        assert!(
            rs.input_schema["properties"]
                .get("reload_stale_bridges")
                .is_some()
        );
        assert!(
            rs.input_schema["properties"]
                .get("allow_reaper_restart")
                .is_some()
        );
        assert!(router.get("bridge_get_operation_log").is_some());
        assert!(router.get("bridge_get_logs").is_some());
        assert_eq!(router.list_all().len(), 271);
        assert_eq!(ReaperUnifiedServer::domain_catalog().len(), 268);
        let brs = router.get("bridge_run_script_file").unwrap();
        for f in ["script_path", "engine", "persist", "allow_bridge_script", "dry_run"] {
            assert!(brs.input_schema["properties"].get(f).is_some(), "missing {f}");
        }
        let base = BridgeRunScriptFileParams {
            script_path: "C:/tmp/probe.lua".into(),
            engine: Some("lua".into()),
            persist: None,
            allow_bridge_script: None,
            dry_run: false,
            timeout_seconds: None,
            expected_sha256: None,
        };
        let a = bridge_script_file_args(&base).unwrap();
        assert_eq!(a["engine"], "lua");
        assert_eq!(a["persist"], false);
        let auto = BridgeRunScriptFileParams {
            engine: None,
            script_path: "C:/tmp/probe.EEL".into(),
            ..base.clone()
        };
        let a_auto = bridge_script_file_args(&auto).unwrap();
        assert!(a_auto.get("engine").is_none());
        for bad in [
            BridgeRunScriptFileParams {
                script_path: "C:/tmp/probe.txt".into(),
                ..base.clone()
            },
            BridgeRunScriptFileParams {
                engine: Some("python".into()),
                ..base.clone()
            },
            BridgeRunScriptFileParams {
                script_path: "C:/tmp/bad\nname.lua".into(),
                ..base.clone()
            },
        ] {
            assert!(bridge_script_file_args(&bad).is_err());
        }
        assert_eq!(ReaperUnifiedServer::meta_catalog().len(), 3);
        assert!(router.get("midi_replace_range").is_some());
        assert!(router.get("instrument_drum_map").is_some());
        for new_tool in [
            "analyze_file",
            "measure_compare_to_reference",
            "render_spectrogram",
            "audio_detect_bpm_file",
            "loop_bpm_from_filenames",
            "midi_analyze_harmony",
            "measure_dynamics",
            "measure_stereo_width",
            "measure_spectrum_bands",
            "mastering_apply",
        ] {
            assert!(router.get(new_tool).is_some(), "missing {new_tool}");
        }
        let eq_tool = router.get("fx_eq_set_band").unwrap();
        for field in ["band_index", "freq_hz", "gain_db", "bw_octaves"] {
            assert!(
                eq_tool.input_schema["properties"].get(field).is_some(),
                "{field}"
            );
        }
        for (tool_name, fields) in [
            (
                "measure_dynamics",
                &["path", "track_index", "timeline_seconds"][..],
            ),
            (
                "measure_spectrum_bands",
                &[
                    "path",
                    "preset",
                    "bands",
                    "crossover_hz",
                    "reference_path",
                    "target_tilt_db_per_oct",
                ][..],
            ),
            (
                "measure_stereo_width",
                &["path", "track_index", "bands", "crossover_hz"][..],
            ),
            (
                "mastering_apply",
                &[
                    "track_index",
                    "target_preset",
                    "target_lufs",
                    "ceiling_dbtp",
                    "eq_bands",
                    "dry_run",
                    "verify",
                ][..],
            ),
        ] {
            let t = router.get(tool_name).unwrap();
            for field in fields {
                assert!(
                    t.input_schema["properties"].get(field).is_some(),
                    "{tool_name} missing schema field {field}"
                );
            }
        }

        for cfg_tool in [
            "config_list_keys",
            "config_get",
            "config_set",
            "config_restore",
            "config_backups",
        ] {
            assert!(router.get(cfg_tool).is_some(), "missing {cfg_tool}");
        }
        let restore_tool = router.get("config_restore").unwrap();
        assert_eq!(restore_tool.input_schema["required"], json!(["backup_id"]));
        let set_tool = router.get("config_set").unwrap();
        for field in [
            "entries",
            "key",
            "value",
            "persist",
            "allow_raw",
            "confirm",
            "reinit_audio",
            "dry_run",
        ] {
            assert!(
                set_tool.input_schema["properties"].get(field).is_some(),
                "{field}"
            );
        }

        let server = ReaperUnifiedServer::default();
        let cfg = server.get_info();
        let instr = cfg.instructions.expect("server instructions for AI agents");
        assert!(instr.contains("REAPER"));
        assert!(instr.contains("reaper_guide"));
        assert!(instr.contains("NEVER blindly retry"));
        assert!(instr.contains("dry_run"));
    }

    #[test]
    fn send_tools_publish_expected_required_fields_and_types() {
        let router = ReaperUnifiedServer::tool_router();
        let expected_required: [(&str, &[&str]); 3] = [
            ("send_create", &["dest_track", "source_track"]),
            ("send_remove", &["send_index", "track_index"]),
            ("send_edit", &["send_index", "track_index"]),
        ];
        for (name, required) in expected_required {
            let tool = router
                .get(name)
                .unwrap_or_else(|| panic!("missing tool {name}"));
            let schema = &tool.input_schema;
            let mut names = schema["required"]
                .as_array()
                .expect("required array")
                .iter()
                .map(|value| value.as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            names.sort();
            let mut expected = required.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            expected.sort();
            assert_eq!(names, expected, "{name} required mismatch");
            assert_eq!(schema["type"], "object");
            assert!(schema.get("additionalProperties").is_none());
        }
        let create = router.get("send_create").unwrap();
        let channel_schema = &create.input_schema["properties"]["midi_source_channel"];
        assert_eq!(channel_schema["default"], Value::Null);
        assert_eq!(
            channel_schema["anyOf"],
            serde_json::json!([{"type": "integer"}, {"type": "null"}])
        );
        let edit = router.get("send_edit").unwrap();
        for field in [
            "volume_db",
            "pan",
            "mute",
            "mode",
            "phase_inverted",
            "mono",
            "src_chan",
            "dest_chan",
            "midi_source_channel",
            "midi_dest_channel",
            "dry_run",
        ] {
            assert!(
                edit.input_schema["properties"].get(field).is_some(),
                "send_edit missing {field}"
            );
        }
        assert_eq!(
            edit.input_schema["properties"]["volume_db"]["type"],
            json!(["number", "null"])
        );
    }

    #[test]
    fn canonical_marker_and_tempo_tools_are_registered() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "marker_get_all",
            "marker_add",
            "marker_add_region",
            "marker_edit",
            "marker_delete",
            "marker_go_to",
            "marker_batch_apply",
            "tempo_list_markers",
            "tempo_add_marker",
            "tempo_edit_marker",
            "tempo_delete_marker",
            "tempo_clear_all",
            "tempo_convert_position",
        ] {
            assert!(router.get(name).is_some(), "missing canonical tool {name}");
        }
        let apply = router.get("marker_batch_apply").unwrap();
        assert_eq!(apply.input_schema["properties"]["entries"]["type"], "array");
        assert_eq!(
            apply.input_schema["required"],
            serde_json::json!(["entries"])
        );
        let convert = router.get("tempo_convert_position").unwrap();
        assert!(
            convert.input_schema.get("required").is_none()
                || convert.input_schema["required"]
                    .as_array()
                    .is_some_and(|a| a.is_empty())
        );
    }

    #[test]
    fn render_canonical_tools_registered_and_export_retired() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "render_project",
            "render_stems",
            "render_region",
            "render_regions",
            "render_item_fx",
            "render_get_metadata",
            "render_set_metadata",
        ] {
            assert!(router.get(name).is_some(), "missing render tool {name}");
        }
        assert!(router.get("project_export_audio").is_none());
        let stems = router.get("render_stems").unwrap();
        let track_indices_ty = &stems.input_schema["properties"]["track_indices"]["type"];
        assert!(
            track_indices_ty == "array"
                || track_indices_ty == &serde_json::json!(["array", "null"]),
            "unexpected track_indices type schema: {track_indices_ty}"
        );
        assert!(check_finite_min(Some(-1.0), "tail_seconds", 0.0).is_err());
        assert!(check_finite_min(Some(f64::NAN), "tail_seconds", 0.0).is_err());
        assert!(check_finite_min(Some(0.0), "tail_seconds", 0.0).is_ok());
    }

    #[test]
    fn envelope_and_automation_canonical_tools_registered() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "envelope_get",
            "envelope_get_points",
            "envelope_evaluate",
            "envelope_add_points",
            "envelope_delete_point",
            "envelope_clear",
            "envelope_arm",
            "track_write",
            "envelope_batch_apply",
        ] {
            assert!(router.get(name).is_some(), "missing tool {name}");
        }
        let ap = router.get("envelope_batch_apply").unwrap();
        assert_eq!(ap.input_schema["properties"]["writes"]["type"], "array");
        assert_eq!(ap.input_schema["required"], serde_json::json!(["writes"]));
    }
}

#[cfg(test)]
mod fx_ext_tests {
    use super::*;

    #[test]
    fn fx_extended_and_take_fx_canonical_tools_registered_with_native_schemas() {
        let router = ReaperUnifiedServer::tool_router();
        let names = [
            "fx_add",
            "fx_find",
            "fx_set_param",
            "fx_copy_to_track",
            "fx_set_oversampling",
            "fx_save_chain",
            "fx_load_chain",
            "fx_list_chains",
            "fx_list_project_file",
            "fx_import_from_project",
            "fx_list_presets",
            "fx_eq_get_bands",
            "fx_eq_set_band",
            "fx_parallel_compression",
            "fx_sidechain_setup",
            "fx_setup_chain",
            "track_create_bus",
            "fx_set_preferences",
            "fx_get_chunk",
            "take_fx_add",
            "take_fx_remove",
            "take_fx_get_list",
            "take_fx_set_enabled",
            "take_fx_get_params",
            "take_fx_set_param",
        ];
        for name in names {
            assert!(router.get(name).is_some(), "missing tool {name}");
        }
        let bus = router.get("track_create_bus").unwrap();
        assert_eq!(
            bus.input_schema["properties"]["source_track_indices"]["type"],
            "array"
        );
        assert_eq!(
            bus.input_schema["required"],
            serde_json::json!(["name", "source_track_indices"])
        );
        let save = router.get("fx_save_chain").unwrap();
        let fx_indices_ty = &save.input_schema["properties"]["fx_indices"]["type"];
        assert!(fx_indices_ty == "array" || fx_indices_ty == &serde_json::json!(["array", "null"]));
        let prefs = router.get("fx_set_preferences").unwrap();
        assert_eq!(
            prefs.input_schema["properties"]["preferences"]["type"],
            "object"
        );
        let chain = router.get("fx_setup_chain").unwrap();
        let tracks_ty = &chain.input_schema["properties"]["tracks"]["type"];
        assert!(tracks_ty == "array" || tracks_ty == &serde_json::json!(["array", "null"]));
        let take_add = router.get("take_fx_add").unwrap();
        assert!(take_add.input_schema["properties"].get("fx_name").is_some());
        assert!(
            take_add.input_schema["properties"]
                .get("item_index")
                .is_some()
        );
    }
}

#[cfg(test)]
mod ir_ext_tests {
    use super::*;

    #[test]
    fn items_and_routing_extended_tools_registered_and_retired_absent() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "item_take_edit",
            "item_take_list",
            "track_select_comp_lane",
            "item_reverse",
            "item_normalize",
            "item_glue",
            "item_clipboard",
            "item_find_silence",
            "item_remove_silence",
            "item_add_reverse_reverb",
            "item_insert_midi_file",
            "item_delete_in_range",
            "track_move",
            "track_write",
            "track_read",
            "track_clear_peak_indicators",
            "track_create_click",
            "send_edit",
            "send_batch_create",
            "track_batch_configure",
        ] {
            assert!(router.get(name).is_some(), "missing tool {name}");
        }
        assert!(router.get("item_take_delete_active").is_none());
        assert!(router.get("project_export_audio").is_none());
        let tm = router.get("track_move").unwrap();
        assert_eq!(
            tm.input_schema["properties"]["track_indices"]["type"],
            "array"
        );
        let ra = router.get("send_batch_create").unwrap();
        assert_eq!(ra.input_schema["properties"]["sends"]["type"], "array");
    }
}

#[cfg(test)]
mod midi_ext_tests {
    use super::*;

    #[test]
    fn midi_extended_tools_registered_and_partial_fields_present() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "midi_insert_cc_ramp",
            "midi_insert_pitch_bend",
            "midi_insert_pitch_bend_ramp",
            "midi_insert_aftertouch",
            "midi_insert_events_batch",
            "midi_get_events",
            "midi_set_event",
            "midi_delete_events",
            "midi_transpose",
            "midi_nudge",
            "midi_ramp_velocity",
            "midi_scale_velocity",
            "midi_strum",
            "midi_snap_to_scale",
            "midi_stretch",
            "midi_legato",
            "midi_remove_overlaps",
            "midi_summarize_by_bar",
            "midi_rewrite_cc",
            "midi_wipe_all",
        ] {
            assert!(router.get(name).is_some(), "missing MIDI tool {name}");
        }
        assert!(router.get("midi_delete_cc").is_none());
        let ins = router.get("midi_insert_note").unwrap();
        assert!(ins.input_schema["properties"].get("time_unit").is_some());
        let batch = router.get("midi_insert_notes_batch").unwrap();
        assert!(batch.input_schema["properties"].get("time_unit").is_some());
        let gn = router.get("midi_get_notes").unwrap();
        assert!(gn.input_schema["properties"].get("selected_only").is_some());
        let eb = router.get("midi_insert_events_batch").unwrap();
        assert_eq!(eb.input_schema["properties"]["events"]["type"], "array");
    }
}

#[cfg(test)]
mod b10_tests {
    use super::*;

    #[test]
    fn block10_and_script_tools_registered_and_toggles_retired() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "action_list",
            "action_run",
            "project_read",
            "view_zoom",
            "transport_control",
            "bridge_batch_execute",
            "script_run",
        ] {
            assert!(router.get(name).is_some(), "missing tool {name}");
        }
        assert!(router.get("transport_toggle_metronome").is_none());
        assert!(router.get("transport_toggle_repeat").is_none());
        let be = router.get("bridge_batch_execute").unwrap();
        let cmds_ty = &be.input_schema["properties"]["commands"]["type"];
        assert!(cmds_ty == "array" || cmds_ty == &serde_json::json!(["array", "null"]));
    }
}

#[cfg(test)]
mod block09_tests {
    use super::*;
    #[test]
    fn block09_tools_registered_with_expected_types() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "chop_pipeline",
            "chop_to_chord_tones",
            "chop_stack",
            "compose_arrangement",
            "compose_edit_section",
            "compose_chords",
            "compose_drum_pattern",
            "compose_reset",
            "compose_demo_project",
            "loop_load",
            "audio_scan_folder",
            "audio_list_subfolders",
            "loop_bpm_from_filenames",
            "instrument_inventory",
            "instrument_insert_audition",
        ] {
            assert!(router.get(name).is_some(), "missing tool {name}");
        }
        let ll = router.get("loop_load").unwrap();
        assert_eq!(ll.input_schema["properties"]["loops"]["type"], "array");
        let ch = router.get("chop_to_chord_tones").unwrap();
        assert_eq!(
            ch.input_schema["properties"]["item_indices"]["type"],
            "array"
        );
        assert_eq!(
            ch.input_schema["required"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0),
            2
        );
    }
}

#[cfg(test)]
mod block11_tests {
    use super::*;
    #[test]
    fn final_19_tools_registered() {
        let router = ReaperUnifiedServer::tool_router();
        let names = [
            "measure_loudness",
            "measure_spectrum",
            "measure_tracks",
            "analyze_track",
            "measure_compare_tracks",
            "analyze_profile_track",
            "drum_riff_grid",
            "drum_insert_groove",
            "drum_humanize_take",
            "compose_riff_insert",
            "compose_band_jam",
            "compose_song_plan",
            "mix_recipe",
            "mix_apply",
            "fx_tune_param",
            "measure_verify_change",
            "fx_link_midi_cc",
            "midi_list_inputs",
            "audio_transcribe_drums",
        ];
        assert_eq!(names.len(), 19);
        for name in names {
            assert!(router.get(name).is_some(), "missing canonical tool {name}");
        }
    }
    #[test]
    fn retired_tool_names_are_not_registered() {
        let server = ReaperUnifiedServer::new();
        let router = ReaperUnifiedServer::tool_router();
        for retired in [
            "get_status",
            "ping",
            "get_bridge_logs",
            "get_operation_log",
            "batch_execute",
            "get_track_instruments",
            "items_apply",
            "markers_apply",
            "tracks_configure",
            "routing_apply",
            "automation_apply",
            "compare_tracks",
            "compare_to_reference",
            "verify_change",
            "sidechain_setup",
            "riff_insert",
            "mix_engine",
            "audio_detect_bpm",
            "track_get_all",
            "track_get_info",
            "track_set_volume",
            "track_set_pan",
            "track_set_mute",
            "track_rename",
            "project_get_overview",
            "selection_get_selected_tracks",
            "selection_select_all_items",
            "transport_play",
            "transport_set_bpm",
            "item_take_delete",
            "send_set_channels",
        ] {
            assert!(
                router.get(retired).is_none(),
                "{retired} must not be listed"
            );
            assert!(
                server.get_tool(retired).is_none(),
                "{retired} must not resolve"
            );
        }
        let listed = router.list_all();
        assert_eq!(listed.len(), 271);
        let mut names: Vec<_> = listed.iter().map(|t| t.name.as_ref().to_string()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), listed.len(), "tool names must be unique");
    }
}

#[cfg(test)]
mod surface_handler_tests {
    use super::*;
    use crate::surface::{ProfileName, SurfaceConfig, ToolSurfaceMode};
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

    struct McpPipe {
        reader: BufReader<ReadHalf<tokio::io::DuplexStream>>,
        writer: WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        dir: tempfile::TempDir,
        handle: tokio::task::JoinHandle<()>,
    }

    impl McpPipe {
        async fn start(cfg: SurfaceConfig) -> Self {
            let (client_stream, server_stream) = tokio::io::duplex(2 * 1024 * 1024);
            let dir = tempfile::tempdir().unwrap();
            let mut server = ReaperUnifiedServer::with_surface_config(cfg);
            server.operation_logger =
                Arc::new(OperationLogger::new(dir.path().join("operations.jsonl")));
            let handle = tokio::spawn(async move {
                let service = server.serve(server_stream).await.expect("server starts");
                let _ = service.waiting().await;
            });
            let (read_half, write_half) = tokio::io::split(client_stream);
            let mut pipe = Self {
                reader: BufReader::new(read_half),
                writer: write_half,
                next_id: 0,
                dir,
                handle,
            };
            let init = pipe
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": {"name": "test-client", "version": "1"}
                    }),
                )
                .await;
            assert!(
                init["serverInfo"]["name"].is_string() || init["server_info"]["name"].is_string(),
                "init result: {init}"
            );
            pipe.notify("notifications/initialized", json!({})).await;
            pipe
        }

        async fn write_line(&mut self, v: Value) {
            let mut line = serde_json::to_string(&v).unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.write_line(json!({"jsonrpc": "2.0", "method": method, "params": params}))
                .await;
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            self.write_line(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await;
            for _ in 0..50 {
                let mut line = String::new();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.reader.read_line(&mut line),
                )
                .await
                .expect("response timed out")
                .expect("read ok");
                assert!(n > 0, "server closed pipe unexpectedly");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "unexpected RPC error: {v}");
                    return v["result"].clone();
                }
            }
            panic!("no matching response for id {id}");
        }

        async fn list_tools(&mut self) -> Vec<Value> {
            self.request("tools/list", json!({})).await["tools"]
                .as_array()
                .unwrap()
                .clone()
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self
                .request("tools/call", json!({"name": name, "arguments": args}))
                .await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            let parsed: Value = serde_json::from_str(text).unwrap_or(json!({"raw": text}));
            (parsed, is_err)
        }

        fn journal(&self) -> Vec<Value> {
            let raw = std::fs::read_to_string(self.dir.path().join("operations.jsonl"))
                .unwrap_or_default();
            raw.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        }
    }

    impl Drop for McpPipe {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    #[test]
    fn fx_commands_get_longer_default_timeout_without_overriding_explicit_timeout() {
        for cmd in ["fx.add", "fx.copy_to_track", "fx.load_chain", "fx.batch_add"] {
            assert_eq!(
                bridge_request_timeout(cmd, None),
                Some(Duration::from_secs(45))
            );
        }
        assert_eq!(bridge_request_timeout("item.get_info", None), None);
        assert_eq!(
            bridge_request_timeout("fx.add", Some(Duration::from_secs(2))),
            Some(Duration::from_secs(2))
        );
    }

    #[tokio::test]
    async fn reaper_tool_call_confirm_and_inlined_schema_and_validation_over_wire() {
        let mut pipe = McpPipe::start(SurfaceConfig::default()).await;

        let (dp, is_err) = pipe
            .call("reaper_tool_describe", json!({"name": "transport_control"}))
            .await;
        assert!(!is_err, "{dp}");
        let schema_str = serde_json::to_string(&dp["tools"][0]["input_schema"]).unwrap();
        assert!(!schema_str.contains("\"$ref\""), "schema still has $ref: {schema_str}");
        let action_enum = dp["tools"][0]["input_schema"]["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum inlined");
        assert!(action_enum.iter().any(|v| v == "set_position"));

        let (guarded, is_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "item_take_edit",
                    "arguments": {"action": "set_pitch", "item_index": 0, "semitones": 200}
                }),
            )
            .await;
        assert!(is_err);
        assert_eq!(guarded["error"]["code"], "DESCRIBE_REQUIRED");

        let (confirmed, is_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "item_take_edit",
                    "confirm": true,
                    "arguments": {"action": "set_pitch", "item_index": 0, "semitones": 200}
                }),
            )
            .await;
        assert!(is_err);
        assert_eq!(confirmed["error"]["code"], "VALUE_OUT_OF_RANGE", "{confirmed}");

        let (tp, is_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "transport_control",
                    "confirm": true,
                    "arguments": {"action": "set_position", "position": 150.6}
                }),
            )
            .await;
        assert!(is_err);
        assert_eq!(tp["error"]["code"], "INVALID_PARAMETER", "{tp}");
        let msg = tp["error"]["message"].as_str().unwrap_or("");
        assert!(msg.contains("seconds"), "{tp}");
        let unknown = tp["error"]["unknown_fields"].as_array().expect("unknown_fields");
        assert!(unknown.iter().any(|v| v == "position"), "{tp}");
        assert!(tp["error"]["valid_properties"].as_array().is_some());
        assert!(tp["error"].get("input_schema").is_none(), "input_schema must be omitted by default on INVALID_PARAMETER: {tp}");
        let (tp2, is_err2) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "transport_control",
                    "confirm": true,
                    "arguments": {"action": "set_position", "position": 150.6, "include_schema": true}
                }),
            )
            .await;
        assert!(is_err2);
        assert_eq!(tp2["error"]["code"], "INVALID_PARAMETER", "{tp2}");
        assert!(tp2["error"]["input_schema"]["properties"]["seconds"].is_object(), "include_schema=true must include input_schema: {tp2}");
    }

    #[tokio::test]
    async fn compact_default_wire_list_and_instructions() {
        let mut pipe = McpPipe::start(SurfaceConfig::default()).await;
        let tools = pipe.list_tools().await;
        assert!(
            tools.len() < 30,
            "compact list should be small, got {}",
            tools.len()
        );
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for must in [
            "project_get_info",
            "track_write",
            "reaper_tool_search",
            "reaper_tool_describe",
            "reaper_tool_call",
        ] {
            assert!(names.contains(&must), "missing {must} in compact list");
        }
        assert!(!names.contains(&"mastering_apply"));

        let mut typed = McpPipe::start(SurfaceConfig {
            profiles: vec![ProfileName::All],
            read_only: false,
            surface: ToolSurfaceMode::Typed,
        })
        .await;
        assert_eq!(typed.list_tools().await.len(), 268);
    }

    #[tokio::test]
    async fn compact_guard_describe_dry_run_and_honest_journal_over_wire() {
        let mut pipe = McpPipe::start(SurfaceConfig::default()).await;

        let (p, is_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "track_write",
                    "arguments": {"action": "mute", "track_index": 0, "mute": true}
                }),
            )
            .await;
        assert!(is_err);
        assert_eq!(p["error"]["code"], "DESCRIBE_REQUIRED");
        assert!(p["error"]["input_schema"]["properties"]["action"].is_object());

        // Give server task a moment to flush operation_finished after response.
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let entries = pipe.journal();
        assert!(
            entries
                .iter()
                .any(|e| e["event"] == "operation_started" && e["tool"] == "track_write")
        );
        assert!(!entries.iter().any(|e| e["tool"] == "reaper_tool_call"));
        assert!(entries.iter().any(|e| e["event"] == "operation_finished"
            && e["tool"] == "track_write"
            && e["success"] == false));

        let (p, _) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "track_write",
                    "arguments": {"action": "channels", "track_index": 0, "channels": 3}
                }),
            )
            .await;
        assert_eq!(p["error"]["code"], "VALUE_OUT_OF_RANGE");

        let (p, _) = pipe.call("reaper_tool_call", json!({
            "name": "item_take_edit",
            "arguments": {"action": "set_pitch", "item_index": 0, "semitones": 200, "dry_run": true}
        })).await;
        assert_eq!(p["error"]["code"], "VALUE_OUT_OF_RANGE");

        let (dp, _) = pipe
            .call("reaper_tool_describe", json!({"name": "send_edit"}))
            .await;
        assert_eq!(dp["count"], 1);
        let (p, _) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "send_edit",
                    "arguments": {"track_index": 0, "send_index": 0}
                }),
            )
            .await;
        assert_eq!(p["error"]["code"], "INVALID_PARAMETER");

        let (p, _) = pipe
            .call(
                "reaper_tool_call",
                json!({"name": "reaper_tool_call", "arguments": {}}),
            )
            .await;
        assert_eq!(p["error"]["code"], "INVALID_PARAMETER");
        let (p, _) = pipe
            .call(
                "reaper_tool_call",
                json!({"name": "does_not_exist_xyz", "arguments": {}}),
            )
            .await;
        assert_eq!(p["error"]["code"], "TOOL_NOT_FOUND");

        let (sp, _) = pipe
            .call(
                "reaper_tool_search",
                json!({"query": "mastering limiter", "limit": 5}),
            )
            .await;
        assert!(
            sp["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "mastering_apply")
        );
    }

    #[tokio::test]
    async fn read_only_and_profiles_block_direct_and_meta_calls_over_wire() {
        let mut ro = McpPipe::start(SurfaceConfig {
            profiles: vec![ProfileName::All],
            read_only: true,
            surface: ToolSurfaceMode::Compact,
        })
        .await;
        let tools = ro.list_tools().await;
        assert!(!tools.iter().any(|t| t["name"] == "track_write"));
        assert!(tools.iter().any(|t| t["name"] == "reaper_tool_call"));
        for t in &tools {
            if t["name"] != "reaper_tool_search"
                && t["name"] != "reaper_tool_describe"
                && t["name"] != "reaper_tool_call"
            {
                assert_eq!(
                    t["annotations"]["readOnlyHint"], true,
                    "{} not read-only",
                    t["name"]
                );
            }
        }

        let (p, _) = ro
            .call(
                "track_write",
                json!({"action": "mute", "track_index": 0, "mute": true}),
            )
            .await;
        assert_eq!(p["error"]["code"], "READ_ONLY_PROFILE");
        let (dp, _) = ro
            .call("reaper_tool_describe", json!({"name": "track_write"}))
            .await;
        assert_eq!(dp["not_allowed"], json!(["track_write"]));
        let (p, _) = ro
            .call(
                "reaper_tool_call",
                json!({
                    "name": "track_write",
                    "arguments": {"action": "mute", "track_index": 0, "mute": true, "dry_run": true}
                }),
            )
            .await;
        assert_eq!(p["error"]["code"], "READ_ONLY_PROFILE");

        let (sp, _) = ro
            .call("reaper_tool_search", json!({"query": "track"}))
            .await;
        for t in sp["tools"].as_array().unwrap() {
            assert_eq!(t["read_only"], true);
        }

        let mut core = McpPipe::start(SurfaceConfig {
            profiles: vec![ProfileName::Core],
            read_only: false,
            surface: ToolSurfaceMode::Typed,
        })
        .await;
        let listed = core.list_tools().await;
        assert!(listed.iter().all(|t| t["name"] != "mastering_apply"));
        assert!(!listed.is_empty());
        let (p, _) = core.call("mastering_apply", json!({})).await;
        assert_eq!(p["error"]["code"], "TOOL_NOT_IN_PROFILE");
    }

    #[tokio::test]
    async fn legacy_aliases_search_describe_call_and_guards_over_wire() {
        let mut pipe = McpPipe::start(SurfaceConfig::default()).await;

        let (sp, _) = pipe
            .call(
                "reaper_tool_search",
                json!({"query": "send_set_volume", "limit": 3}),
            )
            .await;
        assert_eq!(sp["tools"][0]["name"], "send_edit", "{sp}");
        assert_eq!(sp["tools"][0]["replaced_from"], "send_set_volume");
        assert!(sp["tools"][0]["note"].as_str().unwrap_or("").len() > 10);

        let (dp, _) = pipe
            .call("reaper_tool_describe", json!({"name": "track_set_volume"}))
            .await;
        assert_eq!(dp["count"], 1, "{dp}");
        assert_eq!(dp["tools"][0]["name"], "track_write");
        assert_eq!(dp["tools"][0]["replaced_from"], "track_set_volume");
        assert_eq!(
            dp["tools"][0]["argument_map"]["fixed_args"]["action"],
            "volume"
        );
        assert!(dp["tools"][0]["input_schema"]["properties"]["action"].is_object());
        assert_eq!(dp["not_found"], json!([]));
        assert_eq!(dp["not_allowed"], json!([]));

        // Alias for an undescribed mutating target (item_take_edit) still hits DESCRIBE_REQUIRED.
        let (p, is_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "item_take_delete",
                    "arguments": {"item_index": 0, "take_index": 0}
                }),
            )
            .await;
        assert!(is_err);
        assert_eq!(p["error"]["code"], "DESCRIBE_REQUIRED", "{p}");
        assert!(p["error"]["input_schema"]["properties"]["action"].is_object());

        // Describing the alias unlocks its target; translated args reach real planner validation.
        let (dp2, _) = pipe
            .call(
                "reaper_tool_describe",
                json!({"name": "track_set_channels"}),
            )
            .await;
        assert_eq!(dp2["count"], 1);
        let (p2, _) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "name": "track_set_channels",
                    "arguments": {"track_index": 0, "channels": 3}
                }),
            )
            .await;
        assert_eq!(p2["error"]["code"], "VALUE_OUT_OF_RANGE", "{p2}");
        assert!(
            p2["deprecation_warning"]
                .as_str()
                .unwrap_or("")
                .contains("track_write"),
            "{p2}"
        );

        // dry_run=true on alias skips describe guard and still translates args.
        let (p3, _) = pipe.call("reaper_tool_call", json!({
            "name": "send_set_channels",
            "arguments": {"track_index": 0, "send_index": 0, "src_chan": -5, "dry_run": true}
        })).await;
        assert_eq!(p3["error"]["code"], "VALUE_OUT_OF_RANGE", "{p3}");
        assert!(p3["deprecation_warning"].is_string());

        // Unknown non-alias name returns did_you_mean.
        let (p4, _) = pipe
            .call(
                "reaper_tool_call",
                json!({"name": "marker_ad", "arguments": {}}),
            )
            .await;
        assert_eq!(p4["error"]["code"], "TOOL_NOT_FOUND");
        let hints = p4["error"]["did_you_mean"].as_array().unwrap();
        assert!(!hints.is_empty() && hints.len() <= 3);
        assert!(hints.iter().any(|h| h.as_str() == Some("marker_add")));

        // Read-only mode blocks mutating legacy aliases on describe, search and call.
        let mut ro = McpPipe::start(SurfaceConfig {
            profiles: vec![ProfileName::All],
            read_only: true,
            surface: ToolSurfaceMode::Compact,
        })
        .await;
        let (rdp, _) = ro
            .call("reaper_tool_describe", json!({"name": "track_set_volume"}))
            .await;
        assert_eq!(rdp["not_allowed"], json!(["track_set_volume"]));
        let (rp, _) = ro.call("reaper_tool_call", json!({
            "name": "track_set_volume", "arguments": {"track_index": 0, "volume_db": -3, "dry_run": true}
        })).await;
        assert_eq!(rp["error"]["code"], "READ_ONLY_PROFILE");
        let (rsp, _) = ro
            .call("reaper_tool_search", json!({"query": "track_set_volume"}))
            .await;
        assert!(
            rsp["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["name"] != "track_write")
        );

        // Read-only legacy alias works in read-only mode.
        let (rro, _) = ro
            .call("reaper_tool_describe", json!({"name": "track_get_info"}))
            .await;
        assert_eq!(rro["count"], 1, "{rro}");
        assert_eq!(rro["tools"][0]["replaced_from"], "track_get_info");
    }

    #[test]
    fn packages_b_d_param_index_precheck_and_readback_skip_and_chunk_arg() {
        let tool = ReaperUnifiedServer::domain_catalog()
            .into_iter()
            .find(|t| t.name == "fx_set_param")
            .expect("fx_set_param in catalog");
        let m1: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "track_index": 0, "fx_index": 0, "param_index": 111, "normalized_value": 0.7
        }))
        .unwrap();
        assert!(validate_reaper_tool_call_args("fx_set_param", &m1, &tool).is_none(),
            "param_index alias must pass reaper_tool_call pre-check without param");

        // normalize_fx_set_param_response must keep outer success=true when readback skipped.
        let raw_skip = json!({
            "success": true, "engine": "lua", "id": "1",
            "data": {"success": true, "written": true, "verified": false, "readback_verified": false, "readback_skipped": true, "pending_settle": false, "target_norm": 0.42}
        }).to_string();
        let out_skip: Value = serde_json::from_str(&normalize_fx_set_param_response(raw_skip)).unwrap();
        assert_eq!(out_skip["success"], true, "readback_skipped must not be marked failure: {out_skip}");
        assert!(out_skip.get("error").is_none());

        // fx_chunk_bridge_args resolves chunk, chunk_base64 and state.param_values.
        let p_txt: FxSetChunkParams = serde_json::from_value(json!({"track_index": 0, "fx_index": 0, "chunk": "BYPASS 0 0 0"})).unwrap();
        let a_txt = fx_chunk_bridge_args(&p_txt).unwrap();
        assert_eq!(a_txt["chunk"], "BYPASS 0 0 0");
        assert!(a_txt.get("chunk_base64").map(|v| v.is_null()).unwrap_or(true));
        let p_st: FxSetChunkParams = serde_json::from_value(json!({
            "track_index": 0, "fx_index": 0,
            "state": {"chunk_base64": "QlkiU1RT", "param_values": [0.5, 0.25], "chunk_non_utf8": true}
        })).unwrap();
        let a_st = fx_chunk_bridge_args(&p_st).unwrap();
        assert_eq!(a_st["chunk_base64"], "QlkiU1RT");
        assert_eq!(a_st["expected_params"][0], 0.5);
        let p_bad: FxSetChunkParams = serde_json::from_value(json!({"track_index": 0, "fx_index": 0, "verify_mode": "wrong", "chunk": "x"})).unwrap();
        assert!(fx_chunk_bridge_args(&p_bad).is_err());
    }

    #[test]
    fn package_f_enhance_render_json_adds_verified_header_fields() {
        let dir = tempfile::tempdir().unwrap();
        let p32 = dir.path().join("mix_f32.wav");
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&60u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x03\x00\x02\x00");
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&384_000u32.to_le_bytes());
        bytes.extend_from_slice(b"\x08\x00\x20\x00data");
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        std::fs::write(&p32, &bytes).unwrap();
        let raw = json!({"success": true, "data": {"files": [{"file": p32.to_str().unwrap(), "peak_dbfs": -3.0}]}}).to_string();
        let out: Value = serde_json::from_str(&enhance_render_result_json(raw)).unwrap();
        assert_eq!(out["data"]["sample_format"], "float32");
        assert_eq!(out["data"]["bit_depth"], 32);
        assert_eq!(out["data"]["channels"], 2);
        assert_eq!(out["data"]["files"][0]["sample_format"], "float32");
        assert_eq!(out["data"]["bit_depth"], 32);
    }

    #[tokio::test]
    async fn direct_tools_call_unknown_fields_and_fx_set_param_param_validation() {
        // Direct tools/call with unknown field `filter` on fx_list_installed rejected before bridge.
        let mut pipe = McpPipe::start(SurfaceConfig {
            profiles: vec![ProfileName::All],
            read_only: false,
            surface: ToolSurfaceMode::Typed,
        })
        .await;
        let (bad, is_err) = pipe.call("fx_list_installed", json!({"filter": "limiter"})).await;
        assert!(is_err, "{bad}");
        assert_eq!(bad["error"]["code"], "INVALID_PARAMETER", "{bad}");
        assert!(bad["error"]["unknown_fields"].as_array().unwrap().iter().any(|v| v == "filter"));
        assert!(bad["error"].get("input_schema").is_none(), "no schema bloat by default: {bad}");
        drop(pipe);

        // Method-level param/param_index both-absent or both-present check runs before bridge.
        let server = ReaperUnifiedServer::with_surface_config(SurfaceConfig::default());
        let none_p: FxSetParamParams = serde_json::from_value(json!({"track_index": 0, "fx_index": 0, "normalized_value": 0.5})).unwrap();
        let r1: Value = serde_json::from_str(&server.fx_set_param(Parameters(none_p)).await).unwrap();
        assert_eq!(r1["error"]["code"], "INVALID_PARAMETER");
        assert!(r1["error"]["message"].as_str().unwrap().contains("param_index"));

        let both_p: FxSetParamParams = serde_json::from_value(json!({"track_index": 0, "fx_index": 0, "param": 1, "param_index": 1, "normalized_value": 0.5})).unwrap();
        let r2: Value = serde_json::from_str(&server.fx_set_param(Parameters(both_p)).await).unwrap();
        assert_eq!(r2["error"]["code"], "INVALID_PARAMETER");
    }

}

#[cfg(test)]
mod wave1_safety_tests {
    use super::*;
    use crate::surface::SurfaceConfig;
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

    struct TestPipe {
        reader: BufReader<ReadHalf<tokio::io::DuplexStream>>,
        writer: WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        handle: tokio::task::JoinHandle<()>,
    }

    impl TestPipe {
        async fn init(&mut self) {
            let init = self
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": {"name": "wave1-client", "version": "1"}
                    }),
                )
                .await;
            assert!(init["serverInfo"]["version"].is_string(), "{init}");
            self.notify("notifications/initialized", json!({})).await;
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let mut line = serde_json::to_string(
                &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
            loop {
                let mut buf = String::new();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.reader.read_line(&mut buf),
                )
                .await
                .expect("response timed out")
                .unwrap();
                assert!(n > 0, "server closed pipe");
                let v: Value = serde_json::from_str(buf.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "RPC error: {v}");
                    return v["result"].clone();
                }
            }
        }

        async fn notify(&mut self, method: &str, params: Value) {
            let mut line = serde_json::to_string(
                &json!({"jsonrpc": "2.0", "method": method, "params": params}),
            )
            .unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self
                .request("tools/call", json!({"name": name, "arguments": args}))
                .await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            let parsed: Value = serde_json::from_str(text).unwrap_or(json!({"raw": text}));
            (parsed, is_err)
        }
    }

    impl Drop for TestPipe {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    struct FakeBridgeEnv {
        pipe: TestPipe,
        seen: Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>>,
        bridge_task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    async fn start_fake_bridge_env(cfg: SurfaceConfig) -> FakeBridgeEnv {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let bc = crate::bridge::BridgeClient::with_root(root.clone())
            .with_adapter(crate::bridge::BridgeAdapterMode::Lua)
            .with_eel2_fallback(true);
        let mut server = ReaperUnifiedServer::with_bridge_and_surface_config(bc, cfg);
        server.operation_logger =
            Arc::new(OperationLogger::new(root.join("logs/operations.jsonl")));
        let (cs, ss) = tokio::io::duplex(4 * 1024 * 1024);
        let server_task = tokio::spawn(async move {
            let service = server.serve(ss).await.expect("server starts");
            let _ = service.waiting().await;
        });
        let seen: Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>> =
            Arc::new(Mutex::new(Vec::new()));
        let seen_t = seen.clone();
        let root_t = root.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                for inbox in [root_t.join("inbox"), root_t.join("adapters/eel2/inbox")] {
                    if let Ok(rd) = std::fs::read_dir(&inbox) {
                        for ent in rd.filter_map(|e| e.ok()) {
                            let name = ent.file_name().to_string_lossy().to_string();
                            if !name.ends_with(".json") || name.starts_with('.') {
                                continue;
                            }
                            let p = ent.path();
                            let raw = match std::fs::read_to_string(&p) {
                                Ok(r) => r,
                                Err(_) => continue,
                            };
                            let req: crate::bridge::protocol::BridgeRequest =
                                match serde_json::from_str(&raw) {
                                    Ok(r) => r,
                                    Err(_) => continue,
                                };
                            if std::fs::remove_file(&p).is_err() {
                                continue;
                            }
                            seen_t.lock().unwrap().push(req.clone());
                            let outbox = inbox.parent().unwrap().join("outbox");
                            std::fs::create_dir_all(&outbox).unwrap();
                            let resp = crate::bridge::protocol::BridgeResponse {
                                version: 4,
                                id: req.id,
                                ok: true,
                                engine: Some("lua".into()),
                                data: Some(json!({
                                    "echo_command": req.command,
                                    "dry_run": req.dry_run,
                                    "args": req.args,
                                })),
                                error: None,
                            };
                            let out_path = outbox.join(format!("{}.json", req.id));
                            let tmp = outbox.join(format!(".{}.tmp", req.id));
                            std::fs::write(&tmp, serde_json::to_vec(&resp).unwrap()).unwrap();
                            let _ = std::fs::rename(&tmp, &out_path);
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(3)).await;
            }
        });
        let (r, w) = tokio::io::split(cs);
        let mut pipe = TestPipe {
            reader: BufReader::new(r),
            writer: w,
            next_id: 0,
            handle: server_task,
        };
        pipe.init().await;
        FakeBridgeEnv {
            pipe,
            seen,
            bridge_task,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn dry_run_guard_is_schema_aware_and_is_error_consistent() {
        let mut fx = start_fake_bridge_env(SurfaceConfig::default()).await;

        // 1. dry_run=true on item_delete (not in schema) must NOT bypass describe and must NOT touch bridge.
        let (p, is_err) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({"name": "item_delete", "arguments": {"item_index": 0, "dry_run": true}}),
            )
            .await;
        assert!(is_err, "{p}");
        assert_eq!(p["error"]["code"], "DRY_RUN_UNSUPPORTED", "{p}");
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            fx.seen.lock().unwrap().is_empty(),
            "bridge must not receive dry_run-unsupported call"
        );

        // 2. dry_run=true on track_write (supports dry_run) bypasses describe and previews on bridge.
        let (p2, err2) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({"name": "track_write", "arguments": {"action": "volume", "track_index": 0, "volume_db": -6.0, "dry_run": true}}),
            )
            .await;
        assert!(!err2, "{p2}");
        assert_eq!(p2["success"], true, "{p2}");
        {
            let seen = fx.seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].command, "track.set_volume");
            assert!(seen[0].dry_run);
            assert_eq!(
                seen[0].args.get("dry_run").and_then(Value::as_bool),
                Some(true)
            );
        }

        // 3. transport_control play dry_run reaches bridge with dry_run=true.
        let (p3, err3) = fx
            .pipe
            .call("reaper_tool_call", json!({"name": "transport_control", "arguments": {"action": "play", "dry_run": true}}))
            .await;
        assert!(!err3, "{p3}");
        assert_eq!(p3["data"]["echo_command"], "transport.play", "{p3}");
        {
            let seen = fx.seen.lock().unwrap();
            let r = seen
                .iter()
                .find(|r| r.command == "transport.play")
                .expect("transport.play request seen");
            assert!(r.dry_run);
            assert_eq!(r.args.get("dry_run").and_then(Value::as_bool), Some(true));
        }

        // 4. Planner validation failures set MCP isError=true.
        let (p4, err4) = fx
            .pipe
            .call(
                "track_write",
                json!({"action": "channels", "track_index": 0, "channels": 3}),
            )
            .await;
        assert_eq!(p4["error"]["code"], "VALUE_OUT_OF_RANGE");
        assert!(err4, "planner validation failure must set isError=true");

        // 5. track_read action=get with track_index -1 reaches bridge for master.
        let (p5, err5) = fx
            .pipe
            .call("track_read", json!({"action": "get", "track_index": -1}))
            .await;
        assert!(!err5, "{p5}");
        assert_eq!(p5["data"]["echo_command"], "track.get_info", "{p5}");

        fx.bridge_task.abort();
    }

    #[tokio::test]
    async fn legacy_send_alias_uses_original_native_bridge_command_and_undo_label() {
        let mut fx = start_fake_bridge_env(SurfaceConfig::default()).await;
        let _ = fx
            .pipe
            .call("reaper_tool_describe", json!({"name": "send_set_pan"}))
            .await;
        let (p, is_err) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({"name": "send_set_pan", "arguments": {"track_index": 0, "send_index": 0, "pan": 1.5}}),
            )
            .await;
        assert!(!is_err, "{p}");
        assert!(
            p["deprecation_warning"].is_string(),
            "deprecation_warning in body: {p}"
        );
        let seen = fx.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].command, "send.set_pan");
        assert_eq!(seen[0].args["pan"], 1.5);
        assert_eq!(seen[0].undo_label.as_deref(), Some("MCP: send_set_pan"));
        fx.bridge_task.abort();
    }

    fn schema_gen_arg(schema: &Value, root: &Value, depth: usize) -> Value {
        if depth > 12 {
            return json!({});
        }
        if let Some(r) = schema.get("$ref").and_then(Value::as_str)
            && let Some(path) = r.strip_prefix("#/")
        {
            let mut cur = root;
            for seg in path.split('/') {
                cur = &cur[seg];
            }
            return schema_gen_arg(cur, root, depth + 1);
        }
        if let Some(any) = schema.get("anyOf").and_then(Value::as_array)
            && let Some(chosen) = any.iter().find(|s| s.get("type").and_then(Value::as_str) != Some("null")).or_else(|| any.first())
        {
            return schema_gen_arg(chosen, root, depth + 1);
        }
        if let Some(en) = schema.get("enum").and_then(Value::as_array)
            && !en.is_empty()
        {
            let v = en.iter().find(|v| !v.is_null()).unwrap_or(&en[0]);
            return v.clone();
        }
        let t_str = schema.get("type").and_then(|t| {
            if let Some(s) = t.as_str() {
                Some(s.to_string())
            } else if let Some(arr) = t.as_array() {
                arr.iter().filter_map(Value::as_str).find(|&s| s != "null").map(str::to_string)
            } else {
                None
            }
        });
        let ty = t_str.unwrap_or_else(|| {
            if schema.get("properties").is_some() { "object".into() }
            else if schema.get("items").is_some() { "array".into() }
            else { "object".into() }
        });
        match ty.as_str() {
            "object" => {
                let mut map = serde_json::Map::new();
                let props = schema.get("properties").and_then(Value::as_object);
                if let Some(req) = schema.get("required").and_then(Value::as_array) {
                    for r in req.iter().filter_map(Value::as_str) {
                        if let Some(sub) = props.and_then(|p| p.get(r)) {
                            map.insert(r.to_string(), schema_gen_arg(sub, root, depth + 1));
                        }
                    }
                }
                Value::Object(map)
            }
            "array" => {
                let item = schema.get("items").map(|s| schema_gen_arg(s, root, depth + 1)).unwrap_or(json!({}));
                json!([item])
            }
            "integer" => {
                let min = schema.get("minimum").and_then(Value::as_i64).unwrap_or(0).max(0);
                json!(min)
            }
            "number" => {
                let min = schema.get("minimum").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
                json!(min)
            }
            "boolean" => json!(false),
            _ => json!("test"),
        }
    }

    #[tokio::test]
    async fn all_domain_tools_accept_schema_generated_required_args_without_field_validator_rejection() {
        let mut fx = start_fake_bridge_env(SurfaceConfig {
            surface: crate::surface::ToolSurfaceMode::Typed,
            ..Default::default()
        })
        .await;
        let listed = fx.pipe.request("tools/list", json!({})).await;
        let tools_arr = listed["tools"].as_array().unwrap();
        assert!(tools_arr.len() >= 250, "expected full typed tool surface, got {}", tools_arr.len());

        let mut failures = Vec::new();
        let mut called_count = 0usize;
        for t in tools_arr {
            let name = t["name"].as_str().unwrap_or("");
            if name.starts_with("reaper_tool_") {
                continue;
            }
            let schema = &t["inputSchema"];
            let mut args = schema_gen_arg(schema, schema, 0);
            if schema.pointer("/properties/dry_run").is_some()
                && let Some(obj) = args.as_object_mut()
            {
                obj.insert("dry_run".into(), json!(true));
            }
            let (body, _is_err) = fx.pipe.call(name, args.clone()).await;
            let unknown_fields = body
                .pointer("/error/unknown_fields")
                .and_then(Value::as_array)
                .map(Vec::len)
                .or_else(|| body.get("unknown_fields").and_then(Value::as_array).map(Vec::len))
                .unwrap_or(0);
            let missing_required = body
                .pointer("/error/missing_required")
                .and_then(Value::as_array)
                .map(Vec::len)
                .or_else(|| body.get("missing_required").and_then(Value::as_array).map(Vec::len))
                .unwrap_or(0);
            if unknown_fields > 0 || missing_required > 0 {
                failures.push(json!({"tool": name, "args": args, "body": body}));
            }
            called_count += 1;
        }
        assert!(failures.is_empty(), "{} tools rejected their own schema-generated required args: {}", failures.len(), serde_json::to_string_pretty(&Value::Array(failures)).unwrap_or_default());
        assert!(called_count >= 250, "expected to smoke >=250 domain tools, called {called_count}");
        fx.bridge_task.abort();
    }

    #[tokio::test]
    async fn read_only_mode_blocks_every_mutating_tool_via_meta_and_lists_only_read_only() {
        let catalog = ReaperUnifiedServer::domain_catalog();
        let mutating_tools: Vec<&Tool> = catalog.iter().filter(|t| !crate::surface::tool_is_read_only(t)).collect();
        assert!(mutating_tools.len() > 80, "expected many mutating domain tools, got {}", mutating_tools.len());

        let mut fx_ro = start_fake_bridge_env(SurfaceConfig {
            read_only: true,
            surface: crate::surface::ToolSurfaceMode::Compact,
            ..Default::default()
        })
        .await;

        let listed = fx_ro.pipe.request("tools/list", json!({})).await;
        let listed_names: std::collections::HashSet<&str> = listed["tools"].as_array().unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for mt in &mutating_tools {
            let nname: &str = mt.name.as_ref();
            assert!(!listed_names.contains(nname), "mutating tool {} leaked into read_only tools/list", mt.name);
        }

        let mut leaked_bridge = Vec::new();
        let mut not_blocked = Vec::new();
        for mt in &mutating_tools {
            let sv = serde_json::to_value(*mt).unwrap();
            let schema = &sv["inputSchema"];
            let args = schema_gen_arg(schema, schema, 0);
            let before = fx_ro.seen.lock().unwrap().len();
            let (body, _is_err) = fx_ro
                .pipe
                .call("reaper_tool_call", json!({"name": mt.name, "arguments": args}))
                .await;
            let after = fx_ro.seen.lock().unwrap().len();
            if body.get("success").and_then(Value::as_bool) == Some(true) {
                not_blocked.push(mt.name.to_string());
            }
            if after != before {
                leaked_bridge.push(json!({"tool": mt.name, "new_requests": after - before}));
            }
        }
        assert!(not_blocked.is_empty(), "mutating tools succeeded under --read-only: {not_blocked:?}");
        assert!(leaked_bridge.is_empty(), "mutating tools dispatched bridge requests despite --read-only block: {leaked_bridge:?}");
        fx_ro.bridge_task.abort();
    }

    #[tokio::test]
    async fn reaper_api_list_rust_schema_matches_lua_allowed_keys_and_bridge_args_subset() {
        let lua_src = include_str!("../bridge/stainless_reaper_mcp_bridge.lua");
        let start = lua_src.find("local allowed_keys = {").expect("allowed_keys table in Lua bridge");
        let end = lua_src[start..].find('}').unwrap() + start;
        let tbl = &lua_src[start..end];
        let inner = tbl.split_once('{').unwrap().1;
        let lua_keys: std::collections::BTreeSet<String> = inner
            .split(',')
            .filter_map(|part| part.trim().split('=').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(lua_keys.len(), 7, "expected 7 allowed_keys in reaper.api_list, got {lua_keys:?}");

        let tool = ReaperUnifiedServer::domain_catalog()
            .into_iter()
            .find(|t| t.name == "reaper_api_list")
            .expect("reaper_api_list tool");
        let sv = serde_json::to_value(&tool).unwrap();
        let schema_props: std::collections::BTreeSet<String> = sv["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(schema_props, lua_keys, "reaper_api_list schema properties must match Lua allowed_keys exactly");

        let mut fx = start_fake_bridge_env(SurfaceConfig {
            surface: crate::surface::ToolSurfaceMode::Typed,
            ..Default::default()
        })
        .await;
        let args = json!({
            "category": "track", "mutating": false, "method": "GetPlayState",
            "search": "Play", "query": "Play", "offset": 1, "limit": 5
        });
        let (_body, _) = fx.pipe.call("reaper_api_list", args).await;
        let seen = fx.seen.lock().unwrap();
        let req = seen.iter().find(|r| r.command == "reaper.api_list").expect("reaper.api_list bridge request");
        for k in req.args.as_object().unwrap().keys() {
            assert!(lua_keys.contains(k.as_str()), "Rust forwarded arg key '{k}' to reaper.api_list that Lua would reject as unknown");
        }
        assert_eq!(req.args["limit"], json!(5));
        assert_eq!(req.args["method"], json!("GetPlayState"));
        drop(seen);
        fx.bridge_task.abort();
    }
}

#[cfg(test)]
mod issue8_server_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn issue8_reaper_api_call_read_only_classifier() {
        let m = |method: &str, args: Value| -> serde_json::Map<String, Value> {
            let mut map = serde_json::Map::new();
            map.insert("method".into(), json!(method));
            map.insert("args".into(), args);
            map
        };
        assert!(reaper_api_call_is_read_only(&m(
            "GetMediaTrackInfo_Value",
            json!([0, "I_FREEZECOUNT"])
        )));
        assert!(reaper_api_call_is_read_only(&m(
            "GetSet_LoopTimeRange",
            json!([false, true, false])
        )));
        assert!(reaper_api_call_is_read_only(&m(
            "GetSet_LoopTimeRange",
            json!([0, true, false])
        )));
        assert!(!reaper_api_call_is_read_only(&m(
            "GetSet_LoopTimeRange",
            json!([true, true, false])
        )));
        assert!(!reaper_api_call_is_read_only(&m(
            "GetSet_LoopTimeRange",
            json!([])
        )));
        assert!(reaper_api_call_is_read_only(&m(
            "GetSet_LoopTimeRange2",
            json!([false, true, false])
        )));
        assert!(!reaper_api_call_is_read_only(&m(
            "GetSet_LoopTimeRange2",
            json!([true, true, false])
        )));
        assert!(reaper_api_call_is_read_only(&m(
            "GetSetRepeat",
            json!([-1])
        )));
        assert!(!reaper_api_call_is_read_only(&m(
            "GetSetRepeat",
            json!([1])
        )));
        assert!(reaper_api_call_is_read_only(&m(
            "GetSetRepeatEx",
            json!([-1])
        )));
        assert!(!reaper_api_call_is_read_only(&m(
            "AddMediaItemToTrack",
            json!([0])
        )));
        assert!(!reaper_api_call_is_read_only(&m(
            "NonExistentMethod",
            json!([])
        )));
        let mut str_args = m("GetSet_LoopTimeRange", json!("[false, false, false]"));
        assert!(reaper_api_call_is_read_only(&str_args));
        str_args.insert("method".into(), json!("GetMediaTrackInfo_Value"));
        assert!(reaper_api_call_is_read_only(&str_args));
        str_args.insert("args".into(), json!([0, "X"]));
        assert!(reaper_api_call_is_read_only(&str_args));
    }

    #[test]
    fn issue8_api_list_schema_query_and_unknown_field_rejection() {
        let router = ReaperUnifiedServer::tool_router();
        let list = router.get("reaper_api_list").unwrap();
        assert!(list.input_schema["properties"].get("query").is_some());
        assert_eq!(list.input_schema["additionalProperties"], json!(false));

        let ok: Result<ReaperApiListParams, _> =
            serde_json::from_value(json!({"query": "GetMedia"}));
        assert!(ok.is_ok());
        let bad: Result<ReaperApiListParams, _> =
            serde_json::from_value(json!({"queyr": "GetMedia"}));
        assert!(bad.is_err(), "unknown key must be rejected by serde");
    }

    #[test]
    fn issue8_item_and_midi_params_accept_guid_without_item_index() {
        let router = ReaperUnifiedServer::tool_router();
        for name in [
            "item_get_info",
            "item_move",
            "item_set_volume",
            "item_set_mute",
            "item_set_length",
            "item_set_fade",
            "item_split",
            "item_delete",
            "item_select",
            "item_take_list",
            "item_take_edit",
            "midi_get_notes",
            "midi_set_note",
            "midi_insert_note",
            "midi_delete_note",
            "midi_sort",
            "midi_insert_events_batch",
        ] {
            let t = router.get(name).unwrap_or_else(|| panic!("missing {name}"));
            let props = t.input_schema["properties"].as_object().unwrap();
            assert!(props.contains_key("item_guid"), "{name} lacks item_guid");
            assert!(props.contains_key("guid"), "{name} lacks guid");
            let req = t.input_schema.get("required").and_then(Value::as_array);
            let has_req_idx = req.is_some_and(|a| a.iter().any(|v| v == "item_index"));
            assert!(
                !has_req_idx,
                "{name} still requires item_index in schema: {name}"
            );
        }
        assert!(
            router.get("item_create_midi").unwrap().input_schema["properties"]
                .get("lane_index")
                .is_some()
        );
        assert!(
            router.get("midi_insert_events_batch").unwrap().input_schema["properties"]
                .get("lane_index")
                .is_some()
        );
        assert!(
            router.get("track_freeze_batch").unwrap().input_schema["properties"]
                .get("async")
                .is_some()
        );

        let mv: ItemMoveParams =
            serde_json::from_value(json!({"guid": "{ABC}", "new_position": 12.5})).unwrap();
        assert_eq!(mv.item_index, -1);
        assert_eq!(mv.guid.as_deref(), Some("{ABC}"));

        let batch_async: TrackFreezeBatchParams =
            serde_json::from_value(json!({"track_indices": [1, 2], "async": true})).unwrap();
        assert!(batch_async.run_async);
    }

    #[test]
    fn issue8_item_take_edit_plan_forwards_guid() {
        let p: crate::consolidated::ItemTakeEditParams = serde_json::from_value(
            json!({"action": "rename", "item_guid": "GUID-1", "name": "Lead"}),
        )
        .unwrap();
        let plan = crate::consolidated::plan_item_take_edit(&p).unwrap();
        assert_eq!(plan.args["item_guid"], json!("GUID-1"));
    }
}



#[cfg(test)]
mod audit_fix_server_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn audit_reaper_api_call_read_only_extended_flags() {
        let m = |method: &str, args: Value| -> serde_json::Map<String, Value> {
            let mut map = serde_json::Map::new();
            map.insert("method".into(), json!(method));
            map.insert("args".into(), args);
            map
        };
        assert!(reaper_api_call_is_read_only(&m("Master_GetTempo", json!([]))));
        assert!(reaper_api_call_is_read_only(&m("TakeIsMIDI", json!([0]))));
        assert!(reaper_api_call_is_read_only(&m("DB2SLIDER", json!([0.5]))));
        assert!(reaper_api_call_is_read_only(&m("TimeMap2_QNToTime", json!([1.0]))));
        assert!(reaper_api_call_is_read_only(&m("Track_GetPeakHoldDB", json!([0, 0, false]))));
        assert!(reaper_api_call_is_read_only(&m("Track_GetPeakHoldDB", json!([0, 0, 0]))));
        assert!(!reaper_api_call_is_read_only(&m("Track_GetPeakHoldDB", json!([0, 0, true]))));
        assert!(reaper_api_call_is_read_only(&m("MIDIEditorFlagsForTrack", json!([0, false]))));
        assert!(!reaper_api_call_is_read_only(&m("MIDIEditorFlagsForTrack", json!([0, true]))));
        assert!(reaper_api_call_is_read_only(&m("MIDIEditorFlagsForTrack", json!([0, 0]))));
        assert!(reaper_api_call_is_read_only(&m("Track_GetPeakHoldDB", json!([0, 0])))); // clear omitted (nil) != true -> non-mutating, same as Lua api_effective_mutating
    }

    #[test]
    fn audit_relaxed_schemas_and_params() {
        let router = ReaperUnifiedServer::tool_router();
        for name in ["midi_insert_notes_batch", "fx_set_param", "fx_save_chain", "fx_load_chain", "fx_get_chunk"] {
            let t = router.get(name).unwrap();
            let req = t.input_schema.get("required").and_then(Value::as_array);
            assert!(!req.is_some_and(|a| a.iter().any(|v| v == "track_index")), "{name} still requires track_index");
        }
        let icm = router.get("item_create_midi").unwrap();
        assert!(icm.input_schema["properties"].get("start_seconds").is_some());
        let p: ItemCreateMidiParams = serde_json::from_value(json!({"track_index": 2, "start_seconds": 4.0})).unwrap();
        assert_eq!(p.position, None);
        assert_eq!(p.start_seconds, Some(4.0));

        let cc: ComposeChordsParams = serde_json::from_value(json!({"item_guid": "G-1", "chords": "Am"})).unwrap();
        assert_eq!(cc.track_index, None);
        assert_eq!(cc.item_guid.as_deref(), Some("G-1"));
    }
}

#[cfg(test)]
mod issue16_18_dx_tests {
    use super::*;
    fn resolve_local_ref<'a>(schema: &'a Value, root: &'a Value) -> &'a Value {
        if let Some(r) = schema.get("$ref").and_then(Value::as_str)
            && let Some(name) = r.strip_prefix("#/$defs/").or_else(|| r.strip_prefix("#/definitions/"))
            && let Some(def) = root.get("$defs").or_else(|| root.get("definitions")).and_then(|d| d.get(name))
        {
            return def;
        }
        schema
    }

    fn check_props_descriptions(schema: &Value, root: &Value, path: &str, depth: usize, missing: &mut Vec<String>) {
        if depth > 8 {
            return;
        }
        let schema = resolve_local_ref(schema, root);
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (k, v) in props {
                let desc = v.get("description").and_then(Value::as_str).unwrap_or("").trim();
                if desc.is_empty() {
                    missing.push(format!("{path}.{k}"));
                }
                check_props_descriptions(v, root, &format!("{path}.{k}"), depth + 1, missing);
            }
        }
        if let Some(items) = schema.get("items") {
            check_props_descriptions(items, root, &format!("{path}[]"), depth + 1, missing);
        }
        for comb in ["anyOf", "oneOf", "allOf"] {
            if let Some(arr) = schema.get(comb).and_then(Value::as_array) {
                for (i, sub) in arr.iter().enumerate() {
                    check_props_descriptions(sub, root, &format!("{path}.{comb}[{i}]"), depth + 1, missing);
                }
            }
        }
    }

    #[test]
    fn mutating_tool_schema_properties_have_descriptions() {
        let mut domain_or_meta: Vec<Tool> = ReaperUnifiedServer::domain_catalog();
        domain_or_meta.extend(ReaperUnifiedServer::meta_catalog());
        let mut missing = Vec::new();
        for t in &domain_or_meta {
            if crate::surface::tool_is_read_only(t) {
                continue;
            }
            let schema = Value::Object(t.input_schema.as_ref().clone());
            check_props_descriptions(&schema, &schema, t.name.as_ref(), 0, &mut missing);
        }
        if !missing.is_empty() {
            println!("MISSING DESCRIPTIONS ({}):\n{}", missing.len(), missing.join("\n"));
        }
        assert!(missing.is_empty(), "{} mutating schema properties lack description", missing.len());
    }

    #[test]
    fn eel2_and_rust_parity_for_new_bridge_features_present() {
        let eel = include_str!("../bridge/stainless_reaper_mcp_bridge.eel");
        for tok in [
            "function midi_rev_hash_into(take_h, out_slot)",
            "function check_midi_rev_guard(args)",
            "sprintf(out_slot, \"%010.0f%010.0f\", h1, h2);",
            "check_midi_rev_guard(args)",
            "set_err_code(\"STALE_MIDI_REVISION\"",
            "emit_jstr(#rev_exp_b);",
            "arg_num(args, \"start_offset\"",
            "kv_num(\"source_offset\"",
        ] {
            assert!(eel.contains(tok), "EEL2 bridge missing parity token: {tok}");
        }
        // Ensure MIDI revision guard precedes MIDI_SetNote / MIDI_DeleteNote in EEL handlers.
        let s1 = eel.find("function ext1_1089(args)").unwrap();
        let e1 = s1 + eel[s1..].find("function ext2_1089()").unwrap();
        let body1 = &eel[s1..e1];
        assert!(body1.find("check_midi_rev_guard").unwrap() < body1.find("MIDI_SetNote").unwrap());
    }
}

#[cfg(test)]
mod issue16_18_rust_feature_tests {
    use super::*;
    use crate::surface::{SurfaceConfig, ToolDescribeParams, ToolSearchParams};
    use rmcp::ServiceExt;

    #[tokio::test]
    async fn tool_search_pagination_filters_include_schema_and_describe_result_schema() {
        let server = ReaperUnifiedServer::new();
        // Exact match paging with query.
        let page1: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: Some("track".into()),
                    limit: Some(5),
                    offset: Some(0),
                    prefix: None,
                    read_only: None,
                    include_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert_eq!(page1["offset"], 0);
        assert_eq!(page1["count"], 5);
        assert!(page1["total"].as_u64().unwrap() > 5, "{page1}");
        assert_eq!(page1["has_more"], true);
        assert_eq!(page1["next_offset"], 5);
        let page2: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: Some("track".into()),
                    limit: Some(5),
                    offset: Some(5),
                    prefix: None,
                    read_only: None,
                    include_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert_eq!(page1["total"], page2["total"]);
        assert_eq!(page2["offset"], 5);
        let p1_names: Vec<&str> = page1["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        for t in page2["tools"].as_array().unwrap() {
            assert!(!p1_names.contains(&t["name"].as_str().unwrap()), "pages overlap: {t}");
            assert!(t.get("input_schema").is_none(), "include_schema defaults false");
        }

        // Last page has_more=false and next_offset=null.
        let total = page1["total"].as_u64().unwrap() as usize;
        let last_page: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: Some("track".into()),
                    limit: Some(25),
                    offset: Some(total.saturating_sub(3)),
                    prefix: None,
                    read_only: None,
                    include_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert_eq!(last_page["has_more"], false, "{last_page}");
        assert_eq!(last_page["next_offset"], Value::Null);

        // Prefix-only enumeration without query, deterministic alphabetical order, exact total.
        let fx_all: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: None,
                    limit: Some(25),
                    offset: Some(0),
                    prefix: Some("midi_".into()),
                    read_only: None,
                    include_schema: Some(true),
                }))
                .await,
        )
        .unwrap();
        assert_eq!(fx_all["query"], Value::Null);
        assert!(fx_all["total"].as_u64().unwrap() >= 25, "{fx_all}");
        assert_eq!(fx_all["has_more"], true);
        let tools = fx_all["tools"].as_array().unwrap();
        for t in tools {
            assert!(t["name"].as_str().unwrap().starts_with("midi_"));
            assert!(t["input_schema"]["properties"].is_object(), "inline input_schema present: {t}");
            assert!(t["input_schema"]["type"].is_string() || t["input_schema"]["anyOf"].is_array());
        }
        let mut collected = 0usize;
        let mut seen_names = HashSet::new();
        let mut offset = 0usize;
        loop {
            let p: Value = serde_json::from_str(
                &server
                    .reaper_tool_search(Parameters(ToolSearchParams {
                        query: None,
                        limit: Some(25),
                        offset: Some(offset),
                        prefix: Some("midi_".into()),
                        read_only: None,
                        include_schema: None,
                    }))
                    .await,
            )
            .unwrap();
            for t in p["tools"].as_array().unwrap() {
                let n = t["name"].as_str().unwrap().to_string();
                assert!(seen_names.insert(n.clone()), "duplicate {n} across pages");
            }
            collected += p["count"].as_u64().unwrap() as usize;
            offset += p["count"].as_u64().unwrap() as usize;
            if p["has_more"] != json!(true) { break; }
        }
        assert_eq!(collected as u64, fx_all["total"].as_u64().unwrap());

        // read_only filters with query omitted.
        let ro_only: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: None,
                    limit: Some(25),
                    offset: Some(0),
                    prefix: Some("item_".into()),
                    read_only: Some(true),
                    include_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert!(ro_only["tools"].as_array().unwrap().iter().all(|t| t["read_only"] == true));

        let mut_only: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: None,
                    limit: Some(25),
                    offset: Some(0),
                    prefix: Some("item_".into()),
                    read_only: Some(false),
                    include_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert!(mut_only["tools"].as_array().unwrap().iter().all(|t| t["read_only"] == false));

        // New read-only flags on project_list_open and script_inspect in domain_catalog.
        for name in ["project_list_open", "script_inspect"] {
            let t = ReaperUnifiedServer::domain_catalog().into_iter().find(|t| t.name == name).unwrap();
            assert!(crate::surface::tool_is_read_only(&t), "{name} must be read-only");
        }
        for name in ["project_switch", "project_close"] {
            let t = ReaperUnifiedServer::domain_catalog().into_iter().find(|t| t.name == name).unwrap();
            assert!(!crate::surface::tool_is_read_only(&t), "{name} must be mutating");
        }

        // No query and no filters -> INVALID_PARAMETER.
        let err: Value = serde_json::from_str(
            &server
                .reaper_tool_search(Parameters(ToolSearchParams {
                    query: None,
                    limit: None,
                    offset: None,
                    prefix: None,
                    read_only: None,
                    include_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert_eq!(err["success"], false);
        assert_eq!(err["error"]["code"], "INVALID_PARAMETER");

        // Describe include_result_schema flag and default omission.
        let desc_default: Value = serde_json::from_str(
            &server
                .reaper_tool_describe(Parameters(ToolDescribeParams {
                    name: Some("item_batch_apply".into()),
                    names: None,
                    include_result_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert!(desc_default["tools"][0].get("result_schema").is_none());
        let ibs = &desc_default["tools"][0]["input_schema"];
        assert!(ibs.get("$defs").is_none(), "input_schema is inlined");
        let entries_props = &ibs["properties"]["entries"]["anyOf"][0]["items"]["properties"];
        for k in ["item_guid", "start_offset", "lane_index"] {
            assert!(entries_props.get(k).is_some(), "item_batch_apply entries expose {k}");
        }

        let desc_rs: Value = serde_json::from_str(
            &server
                .reaper_tool_describe(Parameters(ToolDescribeParams {
                    name: Some("item_move".into()),
                    names: None,
                    include_result_schema: Some(true),
                }))
                .await,
        )
        .unwrap();
        assert!(desc_rs["tools"][0]["result_schema"].is_object(), "{desc_rs}");
        for p in ["item_index", "new_position", "start_offset"] {
            assert!(desc_rs["tools"][0]["input_schema"]["properties"][p]["description"].as_str().is_some_and(|s| !s.is_empty()));
        }

        // New tools exposed via search include_schema and describe schemas with expected fields.
        let desc_new: Value = serde_json::from_str(
            &server
                .reaper_tool_describe(Parameters(ToolDescribeParams {
                    name: None,
                    names: Some(vec![
                        "script_inspect".into(),
                        "project_list_open".into(),
                        "project_switch".into(),
                        "project_close".into(),
                    ]),
                    include_result_schema: None,
                }))
                .await,
        )
        .unwrap();
        assert_eq!(desc_new["count"], 4, "{desc_new}");
        assert_eq!(desc_new["tools"][0]["input_schema"]["required"], json!(["path"]));

        // Instructions include disambiguation rule and batch calls support.
        let info = server.get_info();
        let instructions = info.instructions.unwrap();
        assert!(instructions.contains("Disambiguation rule"), "{instructions}");
        assert!(instructions.contains("do NOT silently pick the first match"), "{instructions}");
    }

    // Minimal in-process MCP pipe for exercising ServerHandler::call_tool routing.
    struct Pipe {
        reader: tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Pipe {
        async fn init(&mut self) {
            self.request(
                "initialize",
                json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "issue16-18-test", "version": "1"}}),
            )
            .await;
            self.notify("notifications/initialized", json!({})).await;
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
            line.push('\n');
            tokio::io::AsyncWriteExt::write_all(&mut self.writer, line.as_bytes()).await.unwrap();
            tokio::io::AsyncWriteExt::flush(&mut self.writer).await.unwrap();
            loop {
                let mut buf = String::new();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    tokio::io::AsyncBufReadExt::read_line(&mut self.reader, &mut buf),
                )
                .await
                .expect("RPC timeout")
                .unwrap();
                assert!(n > 0, "pipe closed");
                let v: Value = serde_json::from_str(buf.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "{v}");
                    return v["result"].clone();
                }
            }
        }

        async fn notify(&mut self, method: &str, params: Value) {
            let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "method": method, "params": params})).unwrap();
            line.push('\n');
            tokio::io::AsyncWriteExt::write_all(&mut self.writer, line.as_bytes()).await.unwrap();
            tokio::io::AsyncWriteExt::flush(&mut self.writer).await.unwrap();
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self.request("tools/call", json!({"name": name, "arguments": args})).await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            let parsed: Value = serde_json::from_str(text).unwrap_or(json!({"raw": text}));
            (parsed, is_err)
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    struct FakeBridge {
        pipe: Pipe,
        seen: Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>>,
        bridge_task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    async fn start_fake(cfg: SurfaceConfig) -> FakeBridge {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let bc = crate::bridge::BridgeClient::with_root(root.clone())
            .with_adapter(crate::bridge::BridgeAdapterMode::Lua)
            .with_eel2_fallback(true);
        let server = ReaperUnifiedServer::with_bridge_and_surface_config(bc, cfg);
        let (cs, ss) = tokio::io::duplex(8 * 1024 * 1024);
        let server_task = tokio::spawn(async move {
            let service = server.serve(ss).await.expect("server starts");
            let _ = service.waiting().await;
        });
        let seen: Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_t = seen.clone();
        let root_t = root.clone();
        let bridge_task = tokio::spawn(async move {
            loop {
                for inbox in [root_t.join("inbox"), root_t.join("adapters/eel2/inbox")] {
                    if let Ok(rd) = std::fs::read_dir(&inbox) {
                        for ent in rd.filter_map(|e| e.ok()) {
                            let name = ent.file_name().to_string_lossy().to_string();
                            if !name.ends_with(".json") || name.starts_with('.') { continue; }
                            let p = ent.path();
                            let raw = match std::fs::read_to_string(&p) { Ok(r) => r, Err(_) => continue };
                            let req: crate::bridge::protocol::BridgeRequest = match serde_json::from_str(&raw) { Ok(r) => r, Err(_) => continue };
                            if std::fs::remove_file(&p).is_err() { continue; }
                            seen_t.lock().unwrap().push(req.clone());
                            let outbox = inbox.parent().unwrap().join("outbox");
                            std::fs::create_dir_all(&outbox).unwrap();
                            let (ok, data, err) = if req.command == "transaction.begin" {
                                (true, json!({"started": true, "undo_label": req.args["undo_label"]}), None)
                            } else if req.command == "transaction.end" {
                                let committed = req.args["committed"] != json!(false);
                                (true, json!({"ended": true, "committed": committed, "rolled_back": !committed, "undone_steps": if committed { 0 } else { 2 }}), None)
                            } else if req.command == "midi.set_note" && req.args["expected_revision_hash"].is_string() {
                                (false, Value::Null, Some(crate::bridge::protocol::BridgeErrorBody {
                                    code: "STALE_MIDI_REVISION".into(),
                                    message: "stale revision".into(),
                                    retryable: false,
                                    details: Some(json!({"expected_hash": req.args["expected_revision_hash"], "current_hash": "999888777666"})),
                                }))
                            } else if req.command == "item.move" && req.args["new_position"] == json!(13.0) {
                                (false, Value::Null, Some(crate::bridge::protocol::BridgeErrorBody {
                                    code: "SIMULATED_FAIL".into(), message: "simulated step failure".into(), retryable: false, details: None,
                                }))
                            } else {
                                (true, json!({"echo": req.command, "args": req.args, "undo_label": req.undo_label}), None)
                            };
                            let resp = crate::bridge::protocol::BridgeResponse {
                                version: 4, id: req.id, ok, engine: Some("lua".into()),
                                data: if ok { Some(data) } else { None }, error: err,
                            };
                            let out_path = outbox.join(format!("{}.json", req.id));
                            let tmp = outbox.join(format!(".{}.tmp", req.id));
                            std::fs::write(&tmp, serde_json::to_vec(&resp).unwrap()).unwrap();
                            let _ = std::fs::rename(&tmp, &out_path);
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(3)).await;
            }
        });
        let (r, w) = tokio::io::split(cs);
        let mut pipe = Pipe {
            reader: tokio::io::BufReader::new(r),
            writer: w,
            next_id: 0,
            handle: server_task,
        };
        pipe.init().await;
        FakeBridge { pipe, seen, bridge_task, _dir: dir }
    }

    impl Drop for FakeBridge {
        fn drop(&mut self) {
            self.bridge_task.abort();
        }
    }

    fn seen_commands(seen: &Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>>) -> Vec<String> {
        seen.lock().unwrap().iter().map(|r| r.command.clone()).collect()
    }

    #[tokio::test]
    async fn calls_batch_prevalidation_zero_writes_and_describe_unlock() {
        let mut fx = start_fake(SurfaceConfig::default()).await;

        // Two invalid steps (unknown field + bad type) -> INVALID_PARAMETER, zero bridge calls, all errors listed.
        let (p, is_err) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({
                    "calls": [
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 5.0}},
                        {"name": "item_move", "arguments": {"item_index": 1, "bogus_field": true}},
                        {"name": "item_move", "arguments": {"item_index": "not-int", "new_position": "x"}}
                    ],
                    "confirm": true
                }),
            )
            .await;
        assert!(is_err, "{p}");
        assert_eq!(p["success"], false);
        assert_eq!(p["pre_validation_failed"], true, "{p}");
        assert_eq!(p["executed_steps"], 0);
        assert_eq!(p["error"]["code"], "INVALID_PARAMETER");
        assert_eq!(p["errors"].as_array().unwrap().len(), 2, "{p}");
        assert!(seen_commands(&fx.seen).is_empty(), "bridge touched during failed pre-validation");

        // Meta-tool nesting and name+calls conflict.
        let (nest, _) = fx
            .pipe
            .call("reaper_tool_call", json!({"calls": [{"name": "reaper_tool_call", "arguments": {}}], "confirm": true}))
            .await;
        assert_eq!(nest["error"]["code"], "INVALID_PARAMETER");
        let (both, _) = fx
            .pipe
            .call("reaper_tool_call", json!({"name": "item_move", "calls": [{"name": "item_move", "arguments": {"new_position": 1}}], "confirm": true}))
            .await;
        assert_eq!(both["error"]["code"], "INVALID_PARAMETER");
        assert!(seen_commands(&fx.seen).is_empty());

        // Unreviewed mutating calls -> DESCRIBE_REQUIRED with schemas, then immediate retry runs.
        let batch_args = json!({
            "calls": [
                {"name": "item_move", "arguments": {"item_index": 0, "new_position": 5.0}},
                {"name": "item_move", "arguments": {"item_index": 1, "new_position": 9.0}}
            ],
            "undo_label": "MCP: custom-group"
        });
        let (d1, err1) = fx.pipe.call("reaper_tool_call", batch_args.clone()).await;
        assert!(err1, "{d1}");
        assert_eq!(d1["error"]["code"], "DESCRIBE_REQUIRED", "{d1}");
        assert_eq!(d1["pre_validation_failed"], true);
        assert_eq!(d1["error"]["schemas"].as_array().unwrap().len(), 1, "{d1}");
        assert!(seen_commands(&fx.seen).is_empty(), "describe gate must not touch bridge");

        let (run, run_err) = fx.pipe.call("reaper_tool_call", batch_args).await;
        assert!(!run_err && run["success"] == true, "{run}");
        assert_eq!(run["completed_count"], 2);
        assert_eq!(run["undo_label"], "MCP: custom-group");
        let cmds = seen_commands(&fx.seen);
        assert_eq!(cmds.first().map(String::as_str), Some("transaction.begin"), "{cmds:?}");
        assert_eq!(cmds.last().map(String::as_str), Some("transaction.end"), "{cmds:?}");
        // All inner bridge mutations carried shared undo_label override.
        let seen = fx.seen.lock().unwrap();
        for r in seen.iter().filter(|r| r.command == "item.move") {
            assert_eq!(r.undo_label.as_deref(), Some("MCP: custom-group"), "inner undo label override: {r:?}");
        }
        drop(seen);
    }

    #[tokio::test]
    async fn calls_batch_atomic_rollback_atomic_false_and_undo_label_passthrough() {
        let mut fx = start_fake(SurfaceConfig::default()).await;

        // atomic=true default: step 1 fails at new_position=13.0 -> transaction.end committed=false and rolled_back=true.
        let (p, is_err) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({
                    "calls": [
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 3.0}},
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 13.0}},
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 8.0}}
                    ],
                    "confirm": true
                }),
            )
            .await;
        assert!(is_err, "{p}");
        assert_eq!(p["success"], false);
        assert_eq!(p["failed_index"], 1, "{p}");
        assert_eq!(p["rolled_back"], true, "{p}");
        assert_eq!(p["completed_count"], 1);
        assert_eq!(p["error"]["code"], "SIMULATED_FAIL");
        {
            let seen = fx.seen.lock().unwrap();
            let moves: Vec<_> = seen.iter().filter(|r| r.command == "item.move").collect();
            assert_eq!(moves.len(), 2, "step 2 must not run after failure when atomic: {seen:?}");
            assert!(seen.iter().any(|r| r.command == "transaction.end" && r.args["committed"] == json!(false)));
        }

        // atomic=false keeps completed step 0 and commits block.
        fx.seen.lock().unwrap().clear();
        let (p2, _) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({
                    "calls": [
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 3.0}},
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 13.0}}
                    ],
                    "atomic": false,
                    "confirm": true
                }),
            )
            .await;
        assert_eq!(p2["success"], false, "{p2}");
        assert_eq!(p2["rolled_back"], false);
        assert!(fx
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.command == "transaction.end" && r.args["committed"] == json!(true)));

        // Single reaper_tool_call undo_label passthrough overrides bridge request undo_label.
        fx.seen.lock().unwrap().clear();
        let (single, s_err) = fx
            .pipe
            .call(
                "reaper_tool_call",
                json!({"name": "item_move", "arguments": {"item_index": 0, "new_position": 4.0}, "undo_label": "MCP: single-custom", "confirm": true}),
            )
            .await;
        assert!(!s_err, "{single}");
        {
            let seen = fx.seen.lock().unwrap();
            let mv = seen.iter().find(|r| r.command == "item.move").expect("item.move seen");
            assert_eq!(mv.undo_label.as_deref(), Some("MCP: single-custom"), "{mv:?}");
        }

        // bridge_batch_execute atomic: true forwards to batch.execute args.
        let (be, be_err) = fx.pipe.call("bridge_batch_execute", json!({"commands": [{"command": "item.move", "args": {}}], "atomic": true})).await;
        assert!(!be_err, "{be}");
        {
            let seen = fx.seen.lock().unwrap();
            let bre = seen.iter().find(|r| r.command == "batch.execute").expect("batch.execute seen");
            assert_eq!(bre.args["atomic"], true);
        }
    }

    #[tokio::test]
    async fn calls_batch_respects_read_only_and_profile_filters_and_dry_run_bypasses_describe() {
        // Read-only surface rejects mutating step pre-execution.
        let mut ro = start_fake(SurfaceConfig {
            profiles: vec![crate::surface::ProfileName::All],
            read_only: true,
            surface: crate::surface::ToolSurfaceMode::Compact,
        })
        .await;
        let (p, _) = ro
            .pipe
            .call(
                "reaper_tool_call",
                json!({"calls": [{"name": "item_move", "arguments": {"item_index": 0, "new_position": 1.0}}], "confirm": true}),
            )
            .await;
        assert_eq!(p["error"]["code"], "READ_ONLY_PROFILE", "{p}");
        assert!(seen_commands(&ro.seen).is_empty());

        // Dry-run on batch tools works without describe through reaper_tool_call (both arguments.dry_run and top-level dry_run).
        let mut def = start_fake(SurfaceConfig::default()).await;
        for (tool_name, required_arg) in [
            ("item_batch_apply", json!({"entries": [{"item_index": 0}]})),
            ("track_batch_configure", json!({"tracks": [{"track_index": 0}]})),
        ] {
            let mut a = required_arg.as_object().unwrap().clone();
            a.insert("dry_run".into(), json!(true));
            let (p, is_err) = def
                .pipe
                .call("reaper_tool_call", json!({"name": tool_name, "arguments": a, "confirm": false}))
                .await;
            assert!(!is_err && p["success"] == true, "{tool_name} dry_run via arguments failed: {p}");
            let last = def.seen.lock().unwrap().last().cloned().unwrap();
            assert!(last.dry_run, "{tool_name} bridge request dry_run flag");
            assert_eq!(last.args["dry_run"], true);
        }

        // Top-level dry_run shorthand on reaper_tool_call merges into arguments.
        def.seen.lock().unwrap().clear();
        let (p_top, top_err) = def
            .pipe
            .call("reaper_tool_call", json!({"name": "item_batch_apply", "arguments": {"entries": [{"item_index": 0}]}, "dry_run": true}))
            .await;
        assert!(!top_err && p_top["success"] == true, "{p_top}");
        let last = def.seen.lock().unwrap().last().cloned().unwrap();
        assert!(last.dry_run);
        assert_eq!(last.args["dry_run"], true);

        for tname in ["item_batch_apply", "track_batch_configure", "envelope_batch_apply", "marker_batch_apply"] {
            let t = ReaperUnifiedServer::domain_catalog().into_iter().find(|t| t.name == tname).unwrap();
            assert!(t.input_schema["properties"].get("dry_run").is_some(), "{tname} schema declares dry_run");
        }

        // Dry-run on tool without dry_run still returns DRY_RUN_UNSUPPORTED and never touches bridge.
        def.seen.lock().unwrap().clear();
        let (p_uns, _) = def
            .pipe
            .call("reaper_tool_call", json!({"name": "item_move", "arguments": {"item_index": 0, "new_position": 1.0}, "dry_run": true}))
            .await;
        assert_eq!(p_uns["error"]["code"], "DRY_RUN_UNSUPPORTED");
        assert!(def.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn midi_stale_revision_error_exposes_expected_and_current_hash() {
        let mut fx = start_fake(SurfaceConfig::default()).await;
        let (p, is_err) = fx
            .pipe
            .call("midi_set_note", json!({"item_index": 0, "note_index": 0, "pitch": 61, "expected_revision_hash": "111222333444"}))
            .await;
        assert!(is_err, "{p}");
        assert_eq!(p["success"], false);
        assert_eq!(p["error"]["code"], "STALE_MIDI_REVISION");
        assert_eq!(p["error"]["expected_hash"], "111222333444");
        assert_eq!(p["error"]["current_hash"], "999888777666");
        assert_eq!(p["error"]["details"]["current_hash"], "999888777666");
    }

    #[tokio::test]
    async fn bridge_run_script_file_expected_sha256_precheck_blocks_before_bridge() {
        use sha2::{Digest, Sha256};
        let mut fx = start_fake(SurfaceConfig::default()).await;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("probe.lua");
        let bytes = b"print('hello')\n";
        std::fs::write(&script, bytes).unwrap();
        let expected = {
            let mut h = Sha256::new();
            h.update(bytes);
            h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
        };

        // Invalid digest format -> INVALID_PARAMETER before bridge.
        let (bad_fmt, _) = fx
            .pipe
            .call("bridge_run_script_file", json!({"script_path": script.to_string_lossy(), "expected_sha256": "abc"}))
            .await;
        assert_eq!(bad_fmt["success"], false, "{bad_fmt}");
        assert!(fx.seen.lock().unwrap().is_empty(), "invalid sha format must not reach bridge");

        // Wrong digest -> SCRIPT_HASH_MISMATCH before bridge.
        let (mism, is_err) = fx
            .pipe
            .call(
                "bridge_run_script_file",
                json!({"script_path": script.to_string_lossy(), "engine": "eel2", "expected_sha256": "0".repeat(64)}),
            )
            .await;
        assert!(is_err || mism["success"] == false, "{mism}");
        assert_eq!(mism["error"]["code"], "SCRIPT_HASH_MISMATCH", "{mism}");
        assert_eq!(mism["error"]["expected_sha256"], "0".repeat(64));
        assert_eq!(mism["error"]["actual_sha256"], expected);
        assert!(fx.seen.lock().unwrap().is_empty(), "hash mismatch must never reach bridge even with engine=eel2");

        // Correct digest with sha256: prefix and uppercase accepted -> reaches bridge with normalized lowercase.
        let (ok_run, _) = fx
            .pipe
            .call(
                "bridge_run_script_file",
                json!({"script_path": script.to_string_lossy(), "engine": "lua", "expected_sha256": format!("sha256:{}", expected.to_uppercase())}),
            )
            .await;
        assert_eq!(ok_run["success"], true, "{ok_run}");
        let seen = fx.seen.lock().unwrap();
        let r = seen.iter().find(|r| r.command == "script.run_top_level").expect("script.run_top_level sent");
        assert_eq!(r.args["expected_sha256"], expected);
    }
}


#[cfg(test)]
mod issue19_20_rust_tests {
    use super::*;
    use crate::surface::{SurfaceConfig, ToolSurfaceMode};
    use rmcp::ServiceExt;

    struct P {
        reader: tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        handle: tokio::task::JoinHandle<()>,
    }

    impl P {
        async fn init(&mut self) {
            self.req("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "i19-20", "version": "1"}})).await;
            self.notify("notifications/initialized", json!({})).await;
        }

        async fn req(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
            line.push('\n');
            tokio::io::AsyncWriteExt::write_all(&mut self.writer, line.as_bytes()).await.unwrap();
            tokio::io::AsyncWriteExt::flush(&mut self.writer).await.unwrap();
            loop {
                let mut buf = String::new();
                let n = tokio::time::timeout(Duration::from_secs(15), tokio::io::AsyncBufReadExt::read_line(&mut self.reader, &mut buf))
                    .await.expect("rpc timeout").unwrap();
                assert!(n > 0);
                let v: Value = serde_json::from_str(buf.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "{v}");
                    return v["result"].clone();
                }
            }
        }

        async fn notify(&mut self, method: &str, params: Value) {
            let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "method": method, "params": params})).unwrap();
            line.push('\n');
            tokio::io::AsyncWriteExt::write_all(&mut self.writer, line.as_bytes()).await.unwrap();
            tokio::io::AsyncWriteExt::flush(&mut self.writer).await.unwrap();
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self.req("tools/call", json!({"name": name, "arguments": args})).await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            (serde_json::from_str(text).unwrap_or(json!({"raw": text})), is_err)
        }
    }

    impl Drop for P {
        fn drop(&mut self) { self.handle.abort(); }
    }

    #[derive(Default)]
    struct AsyncBridgeState {
        writes: Vec<f64>,
        poll_count: usize,
        never_settle: bool,
    }

    async fn start_async_env(state: Arc<Mutex<AsyncBridgeState>>) -> (P, Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>>, tokio::task::JoinHandle<()>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let bc = crate::bridge::BridgeClient::with_root(root.clone())
            .with_adapter(crate::bridge::BridgeAdapterMode::Lua);
        let server = ReaperUnifiedServer::with_bridge_and_surface_config(
            bc,
            SurfaceConfig { profiles: vec![crate::surface::ProfileName::All], read_only: false, surface: ToolSurfaceMode::Compact },
        );
        let (cs, ss) = tokio::io::duplex(8 * 1024 * 1024);
        let server_task = tokio::spawn(async move {
            let service = server.serve(ss).await.unwrap();
            let _ = service.waiting().await;
        });
        let seen: Arc<Mutex<Vec<crate::bridge::protocol::BridgeRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_t = seen.clone();
        let root_t = root.clone();
        let bt = tokio::spawn(async move {
            // Simulated async plugin: lands on pending norm after 4 polls (or immediately on rewrite poll after >=2).
            let mut plugin_landed_norm = 1.0_f64;
            let mut queued_norm: Option<f64> = None;
            loop {
                if let Ok(rd) = std::fs::read_dir(root_t.join("inbox")) {
                    for ent in rd.filter_map(|e| e.ok()) {
                        let p = ent.path();
                        if p.extension().and_then(|x| x.to_str()) != Some("json") { continue; }
                        let raw = match std::fs::read_to_string(&p) { Ok(r) => r, Err(_) => continue };
                        let req: crate::bridge::protocol::BridgeRequest = match serde_json::from_str(&raw) { Ok(r) => r, Err(_) => continue };
                        if std::fs::remove_file(&p).is_err() { continue; }
                        seen_t.lock().unwrap().push(req.clone());
                        let ok = true;
                        let err_body: Option<crate::bridge::protocol::BridgeErrorBody> = None;
                        let data = match req.command.as_str() {
                            "fx.set_param" => {
                                let nv = req.args["normalized_value"].as_f64().unwrap_or(0.5);
                                state.lock().unwrap().writes.push(nv);
                                if req.args["track_index"] == json!(5) {
                                    state.lock().unwrap().never_settle = true;
                                    queued_norm = None;
                                } else {
                                    queued_norm = Some(nv);
                                }
                                let landed = plugin_landed_norm;
                                json!({
                                    "param_index": 111, "target_norm_value": nv,
                                    "normalized": landed, "normalized_after": landed,
                                    "display": format!("{landed}"), "display_after": format!("{landed}"),
                                    "verified": false, "success": false, "exact": false,
                                    "pending_settle": true, "attempts": 1, "error_code": "PARAM_READBACK_MISMATCH",
                                })
                            }
                            "fx.param_settle_poll" => {
                                let target = req.args["target_norm_value"].as_f64().unwrap_or(0.725);
                                let never = state.lock().unwrap().never_settle;
                                if !never {
                                    state.lock().unwrap().poll_count += 1;
                                    let pc = state.lock().unwrap().poll_count;
                                    if req.args["rewrite_target"] == json!(true) {
                                        let wv = req.args["target_norm_value"].as_f64().unwrap();
                                        state.lock().unwrap().writes.push(wv);
                                    }
                                    if (pc >= 3 || (req.args["rewrite_target"] == json!(true) && pc >= 2))
                                        && let Some(q) = queued_norm
                                    {
                                        plugin_landed_norm = q;
                                    }
                                }
                                let landed = plugin_landed_norm;
                                let exact = (landed - target).abs() <= 1e-4;
                                json!({
                                    "normalized": landed, "normalized_after": landed,
                                    "display": format!("{landed}"), "display_after": format!("{landed}"),
                                    "exact": exact, "verified": exact,
                                })
                            }
                            "fx.eq_set_band" => json!({
                                "success": true, "verified": true, "args_echo": req.args,
                            }),
                            "render.job_start" => json!({
                                "started": true, "job_id": req.args["job_id"], "state": "queued", "kind_echo": req.args["kind"],
                            }),
                            _ => json!({}),
                        };
                        let outbox = root_t.join("outbox");
                        std::fs::create_dir_all(&outbox).unwrap();
                        let resp = crate::bridge::protocol::BridgeResponse {
                            version: 4, id: req.id, ok, engine: Some("lua".into()),
                            data: if ok { Some(data) } else { None }, error: err_body,
                        };
                        let outp = outbox.join(format!("{}.json", req.id));
                        let tmp = outbox.join(format!(".{}.tmp", req.id));
                        std::fs::write(&tmp, serde_json::to_vec(&resp).unwrap()).unwrap();
                        let _ = std::fs::rename(&tmp, &outp);
                    }
                }
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
        });
        let (r, w) = tokio::io::split(cs);
        let mut pipe = P { reader: tokio::io::BufReader::new(r), writer: w, next_id: 0, handle: server_task };
        pipe.init().await;
        (pipe, seen, bt, dir)
    }

    #[tokio::test]
    async fn fx_set_param_async_settles_idempotently_and_reports_timeout_codes() {
        let st = Arc::new(Mutex::new(AsyncBridgeState::default()));
        let (mut pipe, seen, bt, _dir) = start_async_env(st.clone()).await;

        // 1. Async Ozone Threshold style target 0.725 settles during Rust-side polling.
        let (p, is_err) = pipe.call("fx_set_param", json!({"track_index": 0, "fx_index": 1, "param": 111, "normalized_value": 0.725})).await;
        assert!(!is_err && p["success"] == true, "{p}");
        assert_eq!(p["data"]["verified"], true, "{p}");
        assert!(p["data"]["settled_after_ms"].is_number(), "{p}");
        {
            let stg = st.lock().unwrap();
            assert!(!stg.writes.is_empty());
            for w in &stg.writes {
                assert!((w - 0.725).abs() < 1e-9, "non-target (extrapolated) write sent to plugin: {w} (all writes: {:?})", stg.writes);
            }
        }

        // 2. Never-settling plugin -> ASYNC_SETTLE_TIMEOUT with pending_settle, target_norm, last_landed_norm.
        st.lock().unwrap().never_settle = true;
        let (p2, err2) = pipe.call("fx_set_param", json!({
            "track_index": 5, "fx_index": 1, "param": 111, "normalized_value": 0.875, "settle_timeout_ms": 350,
        })).await;
        assert!(err2 && p2["success"] == false, "{p2}");
        assert_eq!(p2["error"]["code"], "ASYNC_SETTLE_TIMEOUT", "{p2}");
        assert_eq!(p2["error"]["pending_settle"], true);
        assert!((p2["error"]["target_norm"].as_f64().unwrap() - 0.875).abs() < 1e-9);
        assert!(p2["error"]["last_landed_norm"].is_number());
        assert!(p2["error"]["message"].as_str().unwrap().contains("never") || p2["error"]["message"].as_str().unwrap().contains("blind"), "{p2}");

        // 3. settle_timeout_ms = 0 opt-out -> PARAM_READBACK_MISMATCH and zero poll bridge calls.
        seen.lock().unwrap().clear();
        st.lock().unwrap().never_settle = true;
        let (p3, _) = pipe.call("fx_set_param", json!({
            "track_index": 5, "fx_index": 1, "param": 111, "normalized_value": 0.5, "settle_timeout_ms": 0,
        })).await;
        assert_eq!(p3["error"]["code"], "PARAM_READBACK_MISMATCH", "{p3}");
        assert!(!seen.lock().unwrap().iter().any(|r| r.command == "fx.param_settle_poll"));

        // 4. Atomic multi-field fx_eq_set_band passes all fields to bridge (no Rust rejection).
        let (eq, eq_err) = pipe.call("fx_eq_set_band", json!({
            "track_index": 0, "band": 1, "freq_hz": 1000.0, "gain_db": -3.0, "bw_octaves": 2.0,
        })).await;
        assert!(!eq_err, "{eq}");
        assert!(seen.lock().unwrap().iter().any(|r| r.command == "fx.eq_set_band" && r.args["gain_db"] == json!(-3.0) && r.args["bw_octaves"] == json!(2.0)));

        // 5. render_project / render_stems with async: true queue via render.job_start with a job_id.
        let out_mix = std::env::temp_dir().join("srm_async_mix_test.wav").to_string_lossy().into_owned();
        let (rp2, rp2_err) = pipe.call("render_project", json!({"output_path": out_mix, "async": true})).await;
        assert!(!rp2_err, "{rp2}");
        let (rs2, rs2_err) = pipe.call("render_stems", json!({"output_folder": std::env::temp_dir().to_string_lossy(), "async": true})).await;
        assert!(!rs2_err, "{rs2}");
        {
            let seen_v = seen.lock().unwrap();
            let job_reqs: Vec<_> = seen_v.iter().filter(|r| r.command == "render.job_start").collect();
            assert_eq!(job_reqs.len(), 2, "expected two queued render jobs");
            assert!(job_reqs.iter().any(|r| r.args["kind"] == "render.project"));
            assert!(job_reqs.iter().any(|r| r.args["kind"] == "render.stems"));
        }

        // 6. track_job_status reads render job JSON from disk and exposes result/files/stems.
        let jobs_dir = _dir.path().join("jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::write(
            jobs_dir.join("render-done-1.json"),
            serde_json::to_vec(&json!({
                "job_id": "render-done-1", "state": "finished", "verified": true, "action": "render.stems",
                "result": {"stems": [{"file": "/tmp/a.wav"}], "files": [{"file": "/tmp/a.wav"}]},
            })).unwrap(),
        )
        .unwrap();
        let (js, js_err) = pipe.call("track_job_status", json!({"job_id": "render-done-1", "wait": true})).await;
        assert!(!js_err && js["success"] == true, "{js}");
        assert_eq!(js["data"]["job_state"], "finished");
        assert_eq!(js["data"]["stems"][0]["file"], "/tmp/a.wav");
        assert_eq!(js["data"]["files"][0]["file"], "/tmp/a.wav");

        bt.abort();
    }

    #[tokio::test]
    async fn fx_envelope_set_points_tool_registered_and_schema_complete() {
        let router = ReaperUnifiedServer::tool_router();
        let t = router.get("fx_envelope_set_points").expect("tool registered");
        for f in ["track_index", "fx_index", "param", "points", "replace_in_range", "create", "dry_run"] {
            assert!(t.input_schema["properties"].get(f).is_some(), "missing {f}");
            assert!(t.input_schema["properties"][f]["description"].as_str().is_some_and(|s| !s.is_empty()), "{f} desc");
        }
        assert_eq!(t.input_schema["required"], json!(["track_index", "fx_index", "param", "points"]));
        assert!(!crate::surface::tool_is_read_only(
            &ReaperUnifiedServer::domain_catalog().into_iter().find(|x| x.name == "fx_envelope_set_points").unwrap()
        ));
    }

    #[test]
    fn schema_descriptions_do_not_mislabel_string_notes_as_midi_arrays() {
        let router = ReaperUnifiedServer::tool_router();
        let psn = router.get("project_set_notes").expect("project_set_notes registered");
        let notes_desc = psn.input_schema["properties"]["notes"]["description"]
            .as_str()
            .unwrap_or("");
        assert!(!notes_desc.contains("pitch"), "project_set_notes.notes must describe text, got: {notes_desc}");
        assert!(notes_desc.contains("Project notes"), "{notes_desc}");

        for tool in ReaperUnifiedServer::domain_catalog() {
            let Some(props) = tool.input_schema["properties"].as_object() else { continue };
            for (fname, prop) in props {
                let desc = prop["description"].as_str().unwrap_or("");
                let is_string = prop.get("type").and_then(serde_json::Value::as_str) == Some("string");
                if is_string {
                    assert!(
                        !desc.contains("note objects with pitch") && !desc.contains("array string of note objects"),
                        "{}.{} is string but has MIDI-array description: {desc}",
                        tool.name, fname
                    );
                }
            }
        }
    }

    #[test]
    fn issue21_tools_registered_annotations_profiles_and_enhanced_peaks() {
        let router = ReaperUnifiedServer::tool_router();
        for name in ["fx_batch_set_params", "fx_envelope_delete", "fx_envelope_evaluate", "render_fx_chain_to_file"] {
            let t = router.get(name).unwrap_or_else(|| panic!("missing tool {name}"));
            for (_, prop) in t.input_schema["properties"].as_object().unwrap() {
                assert!(prop["description"].as_str().is_some_and(|s| !s.is_empty()), "{name} prop missing description: {prop}");
            }
        }
        let cat = ReaperUnifiedServer::domain_catalog();
        let ro_of = |n: &str| {
            crate::surface::tool_is_read_only(cat.iter().find(|t| t.name.as_ref() == n).unwrap())
        };
        assert!(ro_of("fx_envelope_evaluate"), "fx_envelope_evaluate must be read-only");
        assert!(!ro_of("fx_batch_set_params"));
        assert!(!ro_of("fx_envelope_delete"));
        assert!(!ro_of("render_fx_chain_to_file"));

        let fesp = router.get("fx_envelope_set_points").unwrap();
        for f in ["active", "verify_audio", "verify_seconds"] {
            assert!(fesp.input_schema["properties"].get(f).is_some(), "fx_envelope_set_points missing {f}");
        }
        let fsp = router.get("fx_set_param").unwrap();
        assert!(fsp.input_schema["properties"].get("tolerance").is_some());
        let rp = router.get("render_project").unwrap();
        assert!(rp.input_schema["properties"].get("workrender").is_some());

        // Profiles and compact anchors.
        assert_eq!(
            crate::surface::parse_env_values(Some("mixing"), None, None).unwrap().profiles,
            vec![crate::surface::ProfileName::Mixing]
        );
        assert!(crate::surface::profile_matches(crate::surface::ProfileName::Mixing, "script_run", false));
        let cfg = crate::surface::SurfaceConfig::default();
        let vis = crate::surface::visible_tools(&cfg, &cat, &ReaperUnifiedServer::meta_catalog());
        assert!(vis.iter().any(|t| t.name.as_ref() == "render_project"));
        let mix_cfg = crate::surface::SurfaceConfig {
            profiles: vec![crate::surface::ProfileName::Mixing],
            read_only: false,
            surface: crate::surface::ToolSurfaceMode::Compact,
        };
        let mix_vis = crate::surface::visible_tools(&mix_cfg, &cat, &ReaperUnifiedServer::meta_catalog());
        assert!(mix_vis.iter().any(|t| t.name.as_ref() == "script_run"), "script_run must be an anchor in mixing compact profile");
        assert!(mix_vis.iter().any(|t| t.name.as_ref() == "fx_batch_set_params"));

        // Exact Rust PCM peak cross-check on 0 dBFS, -6 dBFS and silent WAV files.
        let dir = tempfile::tempdir().unwrap();
        let write_wav = |name: &str, samples: &[i16]| -> String {
            let p = dir.path().join(name);
            let n = samples.len() as u32;
            let data_bytes = n * 2;
            let mut buf = Vec::with_capacity(44 + data_bytes as usize);
            buf.extend_from_slice(b"RIFF");
            buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            buf.extend_from_slice(b"WAVEfmt ");
            buf.extend_from_slice(&16u32.to_le_bytes());
            buf.extend_from_slice(&1u16.to_le_bytes());
            buf.extend_from_slice(&1u16.to_le_bytes());
            buf.extend_from_slice(&48000u32.to_le_bytes());
            buf.extend_from_slice(&96000u32.to_le_bytes());
            buf.extend_from_slice(&2u16.to_le_bytes());
            buf.extend_from_slice(&16u16.to_le_bytes());
            buf.extend_from_slice(b"data");
            buf.extend_from_slice(&data_bytes.to_le_bytes());
            for &s in samples { buf.extend_from_slice(&s.to_le_bytes()); }
            std::fs::write(&p, buf).unwrap();
            p.to_string_lossy().into_owned()
        };
        let hot = write_wav("hot.wav", &[-32768, 32767, 16384, -16384, 0, 0]);
        let mid = write_wav("mid.wav", &[16384, -16384, 0, 0]);
        let sil = write_wav("sil.wav", &[0, 0, 0, 0]);
        let raw = json!({
            "success": true, "data": {
                "files": [{"file": hot, "silent": true}, {"file": mid, "silent": false}, {"file": sil, "silent": true}],
            }
        }).to_string();
        let out: Value = serde_json::from_str(&enhance_render_result_json(raw)).unwrap();
        assert_eq!(out["data"]["files"][0]["silent"], false, "{out}");
        assert!(out["data"]["files"][0]["peak_dbfs"].as_f64().unwrap().abs() < 0.01, "{out}");
        assert_eq!(out["data"]["silent"], false);
        let mid_db = out["data"]["files"][1]["peak_dbfs"].as_f64().unwrap();
        assert!((mid_db - (-6.02)).abs() < 0.02, "{mid_db}");
        assert_eq!(out["data"]["files"][2]["silent"], true, "{out}");
    }

    #[test]
    fn package_f_base64_wav_header_and_sample_format_mapping() {
        // Calibrated on REAPER 7.86: [101,118,97,119, depth_byte, 0, 1] -> exact known base64 strings
        assert_eq!(encode_base64_std(&[101, 118, 97, 119, 16, 0, 1]), "ZXZhdxAAAQ==");
        assert_eq!(encode_base64_std(&[101, 118, 97, 119, 24, 0, 1]), "ZXZhdxgAAQ==");
        assert_eq!(encode_base64_std(&[101, 118, 97, 119, 32, 0, 1]), "ZXZhdyAAAQ==");

        let (name32f, tail32, bits32) = resolve_wav_sample_format(Some("float32"), None).unwrap().unwrap();
        assert_eq!((name32f.as_str(), tail32, bits32), ("float32", [32, 0, 1], 32));
        assert_eq!(encode_base64_std(&[101, 118, 97, 119, tail32[0], tail32[1], tail32[2]]), "ZXZhdyAAAQ==");
        let (_, tail16, _) = resolve_wav_sample_format(None, Some(16)).unwrap().unwrap();
        assert_eq!(encode_base64_std(&[101, 118, 97, 119, tail16[0], tail16[1], tail16[2]]), "ZXZhdxAAAQ==");
        let (_, tail24, _) = resolve_wav_sample_format(Some("int24"), None).unwrap().unwrap();
        assert_eq!(encode_base64_std(&[101, 118, 97, 119, tail24[0], tail24[1], tail24[2]]), "ZXZhdxgAAQ==");
        assert!(resolve_wav_sample_format(Some("int24"), Some(16)).is_err());
        assert!(resolve_wav_sample_format(Some("int32"), None).is_err());
        assert!(resolve_wav_sample_format(Some("bad"), None).is_err());
        assert!(resolve_wav_sample_format(None, Some(48)).is_err());

        // Build tiny float32 stereo WAV header and verify header reader
        let dir = tempfile::tempdir().unwrap();
        let p32 = dir.path().join("f32.wav");
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&60u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x03\x00\x02\x00");
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&384_000u32.to_le_bytes());
        bytes.extend_from_slice(b"\x08\x00\x20\x00data");
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        std::fs::write(&p32, &bytes).unwrap();
        let (ch, bits, sf) = wav_header_sample_info(p32.to_str().unwrap()).unwrap();
        assert_eq!((ch, bits, sf.as_str()), (2, 32, "float32"));

        // Error details hoist: partial_effects/warnings/hint lifted to error top-level once, details preserved.
        let mut ev = json!({"code": "SCRIPT_FAILED", "message": "x", "details": {
            "partial_effects": true, "warnings": ["w1"], "hint": "Hint: ...", "did_you_mean": ["Foo"]
        }});
        hoist_error_details(&mut ev);
        assert_eq!(ev["partial_effects"], true);
        assert_eq!(ev["warnings"][0], "w1");
        assert_eq!(ev["hint"], "Hint: ...");
        assert_eq!(ev["did_you_mean"][0], "Foo");
        assert_eq!(ev["details"]["partial_effects"], true);
    }
}

#[cfg(test)]
mod issue36_38_and_audit_tests {
    use super::*;
    use crate::surface::{SurfaceConfig, ToolSurfaceMode};

    fn make_server(root: std::path::PathBuf) -> ReaperUnifiedServer {
        let bc = BridgeClient::with_root(root)
            .with_adapter(crate::bridge::BridgeAdapterMode::Lua);
        ReaperUnifiedServer::with_bridge_and_surface_config(
            bc,
            SurfaceConfig {
                profiles: vec![crate::surface::ProfileName::All],
                read_only: false,
                surface: ToolSurfaceMode::Typed,
            },
        )
    }

    fn spawn_bridge_mock<F>(root: std::path::PathBuf, handler: F) -> tokio::task::JoinHandle<()>
    where
        F: Fn(&crate::bridge::protocol::BridgeRequest) -> Value + Send + Sync + 'static,
    {
        tokio::spawn(async move {
            let handler = Arc::new(handler);
            loop {
                if let Ok(rd) = std::fs::read_dir(root.join("inbox")) {
                    for ent in rd.filter_map(|e| e.ok()) {
                        let p = ent.path();
                        if p.extension().and_then(|x| x.to_str()) != Some("json") {
                            continue;
                        }
                        let raw = match std::fs::read_to_string(&p) {
                            Ok(r) => r,
                            Err(_) => continue,
                        };
                        let req: crate::bridge::protocol::BridgeRequest = match serde_json::from_str(&raw) {
                            Ok(r) => r,
                            Err(_) => continue,
                        };
                        if std::fs::remove_file(&p).is_err() {
                            continue;
                        }
                        let data = handler(&req);
                        let outbox = root.join("outbox");
                        std::fs::create_dir_all(&outbox).unwrap();
                        let resp = crate::bridge::protocol::BridgeResponse {
                            version: 4,
                            id: req.id,
                            ok: true,
                            engine: Some("lua".into()),
                            data: Some(data),
                            error: None,
                        };
                        let outp = outbox.join(format!("{}.json", req.id));
                        let tmp = outbox.join(format!(".{}.tmp", req.id));
                        std::fs::write(&tmp, serde_json::to_vec(&resp).unwrap()).unwrap();
                        let _ = std::fs::rename(&tmp, &outp);
                    }
                }
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
        })
    }

    fn write_test_wav(path: &std::path::Path, tag: u16, bits: u16) {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&40u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00");
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&(48_000u32 * u32::from(bits) / 8).to_le_bytes());
        bytes.extend_from_slice(&(bits / 8).to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]);
        std::fs::write(path, bytes).unwrap();
    }

    #[tokio::test]
    async fn fx_set_param_settle_requires_two_stable_reads_and_syncs_fields() {
        let dir = tempfile::tempdir().unwrap();
        let polls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let unstable_only = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let polls_c = polls.clone();
        let unstable_c = unstable_only.clone();
        let mock = spawn_bridge_mock(dir.path().to_path_buf(), move |req| {
            match req.command.as_str() {
                "fx.set_param" => json!({
                    "param_index": 19, "target_norm_value": 0.043,
                    "normalized": 0.49152544, "normalized_after": 0.491525,
                    "landed_normalized": 0.49152544,
                    "display": "0,71", "display_after": "0,71",
                    "raw_param_value": 1.23, "raw_value_after": 0.9,
                    "value": 0.71, "verified": false, "readback_verified": false,
                    "success": false, "exact": false, "pending_settle": true,
                    "attempts": 1, "error_code": "PARAM_READBACK_MISMATCH",
                }),
                "fx.param_settle_poll" => {
                    let n = polls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    let target_ok = |v: f64| json!({
                        "verified": true, "readback_verified": true, "exact": true,
                        "normalized": v, "normalized_after": 0.043, "landed_normalized": v,
                        "display": "0,71", "display_after": "0,71",
                        "raw_param_value": 0.0455, "raw_value_after": 0.0455, "value": 0.71,
                    });
                    if unstable_c.load(std::sync::atomic::Ordering::SeqCst) {
                        return if n % 2 == 1 { target_ok(0.043) } else { json!({"verified": false, "exact": false, "normalized": 0.0, "display": "0,20"}) };
                    }
                    match n {
                        1 => target_ok(0.043),
                        2 => json!({"verified": false, "readback_verified": false, "exact": false, "normalized": 0.0, "normalized_after": 0.0, "landed_normalized": 0.0, "display": "0,20", "display_after": "0,20", "raw_param_value": 0.0, "raw_value_after": 0.0, "value": 0.2}),
                        _ => target_ok(0.043),
                    }
                }
                other => json!({"unknown": other}),
            }
        });
        let server = make_server(dir.path().to_path_buf());

        let p: FxSetParamParams = serde_json::from_value(json!({
            "track_index": 21, "fx_index": 0, "param": 19, "normalized_value": 0.043
        }))
        .unwrap();
        let raw = server.fx_set_param(Parameters(p)).await;
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["success"], true, "{v}");
        assert_eq!(v["data"]["verified"], true, "{v}");
        assert_eq!(v["data"]["readback_verified"], true, "{v}");
        assert_eq!(v["data"]["exact"], true, "{v}");
        assert!(v["data"]["settle_polls"].as_u64().unwrap() >= 3, "{v}");
        assert_eq!(v["data"]["stable_readbacks"], 2, "{v}");
        let ln = v["data"]["landed_normalized"].as_f64().unwrap();
        assert!((ln - 0.043).abs() < 1e-4, "stale landed_normalized: {v}");
        assert_eq!(v["data"]["raw_value_after"], v["data"]["raw_param_value"], "{v}");
        assert_eq!(v["data"]["raw_param_value"], json!(0.0455), "{v}");
        assert_eq!(v["data"]["display_after"], "0,71");
        assert_eq!(v["data"]["value"], json!(0.71));
        mock.abort();

        // Unstable value that alternates ok/bad until timeout must never report verified=true.
        let dir2 = tempfile::tempdir().unwrap();
        let polls2 = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let polls2_c = polls2.clone();
        let mock2 = spawn_bridge_mock(dir2.path().to_path_buf(), move |req| {
            match req.command.as_str() {
                "fx.set_param" => json!({
                    "param_index": 19, "target_norm_value": 0.043,
                    "normalized": 0.0, "verified": false, "readback_verified": false,
                    "success": false, "exact": false, "pending_settle": true, "attempts": 1,
                }),
                "fx.param_settle_poll" => {
                    let n = polls2_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if n % 2 == 1 {
                        json!({"verified": true, "readback_verified": true, "exact": true, "normalized": 0.043, "normalized_after": 0.043})
                    } else {
                        json!({"verified": false, "exact": false, "normalized": 0.0, "normalized_after": 0.0})
                    }
                }
                _ => json!({}),
            }
        });
        let server2 = make_server(dir2.path().to_path_buf());
        let p2: FxSetParamParams = serde_json::from_value(json!({
            "track_index": 21, "fx_index": 0, "param": 19, "normalized_value": 0.043, "settle_timeout_ms": 300
        }))
        .unwrap();
        let raw2 = server2.fx_set_param(Parameters(p2)).await;
        let v2: Value = serde_json::from_str(&raw2).unwrap();
        assert_eq!(v2["success"], false, "{v2}");
        assert_eq!(v2["data"]["verified"], false, "{v2}");
        assert_eq!(v2["data"]["readback_verified"], false, "{v2}");
        assert_eq!(v2["error"]["code"], "ASYNC_SETTLE_TIMEOUT", "{v2}");
        mock2.abort();

        // Invariant in response normalizer: verified=true forces readback_verified=true when readback ran.
        let norm_raw = json!({"success": true, "data": {"verified": true, "readback_verified": false, "readback_skipped": false}}).to_string();
        let norm: Value = serde_json::from_str(&normalize_fx_set_param_response(norm_raw)).unwrap();
        assert_eq!(norm["data"]["readback_verified"], true);
    }

    #[tokio::test]
    async fn render_stems_sample_format_overrides_and_header_verification() {
        let dir = tempfile::tempdir().unwrap();
        let mismatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mismatch_c = mismatch.clone();
        let mock = spawn_bridge_mock(dir.path().to_path_buf(), move |req| {
            match req.command.as_str() {
                "render.stems" => {
                    let folder = req.args["output_folder"].as_str().unwrap();
                    std::fs::create_dir_all(folder).unwrap();
                    let bad = mismatch_c.load(std::sync::atomic::Ordering::SeqCst);
                    let f0 = format!("{folder}/s0.wav");
                    let f1 = format!("{folder}/s1.wav");
                    write_test_wav(std::path::Path::new(&f0), 3, 32);
                    // Second stem deliberately written in int24 on mismatch: top-level file[0] check alone would miss it.
                    if bad { write_test_wav(std::path::Path::new(&f1), 1, 24); } else { write_test_wav(std::path::Path::new(&f1), 3, 32); }
                    let fmt_eff = req.args.get("render_cfg_base64").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| req.args["format_code"].clone());
                    json!({
                        "rendered": true, "folder": folder, "render_format_effective": fmt_eff,
                        "stems": [{"track_index": 0, "file": f0}, {"track_index": 1, "file": f1}],
                        "files": [{"track_index": 0, "file": f0}, {"track_index": 1, "file": f1}],
                    })
                }
                "render.job_start" => json!({"job_id": "j1", "state": "queued", "echo_args": req.args["render_args"]}),
                other => json!({"unknown": other}),
            }
        });
        let server = make_server(dir.path().to_path_buf());

        let out_folder = dir.path().join("good").to_string_lossy().into_owned();
        let p: RenderStemsParams = serde_json::from_value(json!({
            "output_folder": out_folder, "track_indices": [0, 1], "sample_format": "float32"
        }))
        .unwrap();
        let raw = server.render_stems(Parameters(p)).await;
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["success"], true, "{v}");
        assert_eq!(v["data"]["format_matches_requested"], true, "{v}");
        assert_eq!(v["data"]["bit_depth"], 32, "{v}");
        assert_eq!(v["data"]["sample_format"], "float32", "{v}");
        assert_eq!(v["data"]["render_format_effective"], "ZXZhdyAAAQ==", "{v}");
        assert_eq!(v["data"]["files"][1]["sample_format"], "float32", "{v}");

        mismatch.store(true, std::sync::atomic::Ordering::SeqCst);
        let out_bad = dir.path().join("bad").to_string_lossy().into_owned();
        let pb: RenderStemsParams = serde_json::from_value(json!({
            "output_folder": out_bad, "track_indices": [0, 1], "bit_depth": 32
        }))
        .unwrap();
        let rawb = server.render_stems(Parameters(pb)).await;
        let vb: Value = serde_json::from_str(&rawb).unwrap();
        assert_eq!(vb["data"]["format_matches_requested"], false, "{vb}");
        assert!(vb["data"]["format_mismatch_warning"].is_string(), "{vb}");
        assert_eq!(vb["data"]["files"][1]["bit_depth"], 24, "{vb}");
        assert_eq!(vb["data"]["files"][1]["sample_format"], "int24", "{vb}");

        // Mutually exclusive and non-WAV validation errors.
        let bad_combo: RenderStemsParams = serde_json::from_value(json!({
            "output_folder": out_folder, "sample_format": "float32", "render_cfg_base64": "ZXZhdyAAAQ=="
        }))
        .unwrap();
        let rc: Value = serde_json::from_str(&server.render_stems(Parameters(bad_combo)).await).unwrap();
        assert_eq!(rc["error"]["code"], "INVALID_PARAMETER", "{rc}");

        let bad_fmt: RenderStemsParams = serde_json::from_value(json!({
            "output_folder": out_folder, "format": "mp3", "sample_format": "float32"
        }))
        .unwrap();
        let rf: Value = serde_json::from_str(&server.render_stems(Parameters(bad_fmt)).await).unwrap();
        assert_eq!(rf["error"]["code"], "INVALID_PARAMETER", "{rf}");

        let bad_depth: RenderStemsParams = serde_json::from_value(json!({
            "output_folder": out_folder, "bit_depth": 48
        }))
        .unwrap();
        let rd: Value = serde_json::from_str(&server.render_stems(Parameters(bad_depth)).await).unwrap();
        assert_eq!(rd["error"]["code"], "INVALID_PARAMETER", "{rd}");

        // Async render_args carry overrides and format_code stays the 4-char WAV code for Lua dry-run validation.
        let pa: RenderStemsParams = serde_json::from_value(json!({
            "output_folder": out_folder, "bit_depth": 24, "async": true
        }))
        .unwrap();
        let ra: Value = serde_json::from_str(&server.render_stems(Parameters(pa)).await).unwrap();
        assert_eq!(ra["success"], true, "{ra}");
        assert_eq!(ra["data"]["echo_args"]["render_cfg_base64"], "ZXZhdxgAAQ==", "{ra}");
        assert_eq!(ra["data"]["echo_args"]["sample_format"], "int24", "{ra}");
        assert_eq!(ra["data"]["echo_args"]["format_code"], "evaw", "{ra}");
        mock.abort();

        // Async finished jobs enriched via requested_sample_format from Lua result.
        let job_json = json!({
            "job_id": "j-done", "state": "finished", "verified": true, "kind": "render.stems", "action": "render.stems",
            "result": {
                "requested_sample_format": "float32",
                "files": [{"file": format!("{}/g0.wav", dir.path().display())}],
            },
        });
        write_test_wav(&dir.path().join("g0.wav"), 1, 24);
        let jobs_dir = dir.path().join("jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::write(
            jobs_dir.join("j-done.json"),
            serde_json::to_vec(&job_json).unwrap(),
        )
        .unwrap();
        let tjs: Value = serde_json::from_str(
            &server
                .track_job_status(Parameters(TrackJobStatusParams {
                    job_id: "j-done".into(),
                    wait: false,
                    timeout_seconds: None,
                    close_modal_on_error: false,
                    slow_render_ratio: None,
                }))
                .await,
        )
        .unwrap();
        assert_eq!(
            tjs["data"]["result"]["format_matches_requested"], false,
            "{tjs}"
        );
        assert_eq!(tjs["data"]["format_matches_requested"], false, "{tjs}");
    }

    #[tokio::test]
    async fn envelope_evaluate_schema_readonly_validation_and_bridge_call() {
        let router = ReaperUnifiedServer::tool_router();
        let t = router.get("envelope_evaluate").expect("envelope_evaluate registered");
        for f in ["track_index", "envelope_name", "fx_index", "param_index", "times", "time"] {
            assert!(t.input_schema["properties"].get(f).is_some(), "missing {f}");
            assert!(t.input_schema["properties"][f]["description"].as_str().is_some_and(|s| !s.is_empty()), "{f} desc");
        }
        assert!(t.input_schema.get("required").is_none() || t.input_schema["required"] == json!(["track_index"]));
        assert!(crate::logging::is_read_only_tool("envelope_evaluate"));
        let cat = ReaperUnifiedServer::domain_catalog();
        let domain_t = cat.iter().find(|x| x.name.as_ref() == "envelope_evaluate").unwrap();
        assert!(crate::surface::tool_is_read_only(domain_t));

        let dir = tempfile::tempdir().unwrap();
        let mock = spawn_bridge_mock(dir.path().to_path_buf(), move |req| {
            assert_eq!(req.command, "envelope.evaluate");
            json!({
                "envelope_exists": true, "scaling_mode": 1, "envelope_active": true, "count": 1,
                "values": [{"time": 5.0, "value": 0.84139514, "value_db": -1.5}],
                "echo_args": req.args,
            })
        });
        let server = make_server(dir.path().to_path_buf());

        for bad in [
            json!({"track_index": 22}),
            json!({"track_index": 22, "times": []}),
            json!({"track_index": 22, "time": -1.0}),
            json!({"track_index": 22, "times": [0.0, -3.0]}),
            json!({"track_index": 22, "fx_index": 0, "time": 1.0}),
            json!({"track_index": -2, "time": 1.0}),
        ] {
            let p: EnvelopeEvaluateParams = serde_json::from_value(bad.clone()).unwrap();
            let out: Value = serde_json::from_str(&server.envelope_evaluate(Parameters(p)).await).unwrap();
            assert_eq!(out["success"], false, "{bad} should fail: {out}");
        }

        let ok_p: EnvelopeEvaluateParams = serde_json::from_value(json!({
            "track_index": 22, "envelope_name": "Volume", "times": [5.0, 1.5]
        }))
        .unwrap();
        let ok: Value = serde_json::from_str(&server.envelope_evaluate(Parameters(ok_p)).await).unwrap();
        assert_eq!(ok["success"], true, "{ok}");
        assert_eq!(ok["data"]["scaling_mode"], 1);
        assert_eq!(ok["data"]["values"][0]["value"], json!(0.84139514));
        assert_eq!(ok["data"]["echo_args"]["fx_index"], -1);
        assert_eq!(ok["data"]["echo_args"]["param_index"], -1);
        assert_eq!(ok["data"]["echo_args"]["times"], json!([5.0, 1.5]));
        mock.abort();
    }

    #[test]
    fn verified_false_outer_success_normalization_audit() {
        let raw = json!({
            "success": true, "data": {"success": true, "verified": false, "warning": "field readback mismatch"}
        })
        .to_string();
        let out: Value = serde_json::from_str(&normalize_verified_false_outer_success(raw, "PARAM_READBACK_MISMATCH")).unwrap();
        assert_eq!(out["success"], false);
        assert_eq!(out["data"]["success"], false);
        assert_eq!(out["error"]["code"], "PARAM_READBACK_MISMATCH");

        let ok_raw = json!({"success": true, "data": {"success": true, "verified": true}}).to_string();
        let ok_out: Value = serde_json::from_str(&normalize_verified_false_outer_success(ok_raw, "X")).unwrap();
        assert_eq!(ok_out["success"], true);
    }

    #[test]
    fn fx_display_locale_value_parses_comma_and_dot_like_lua() {
        let raw = json!(0);
        for (display, expected) in [
            ("1,50 dB", 1.5),
            ("0,85", 0.85),
            ("0,90", 0.9),
            ("0,71", 0.71),
            ("-1,25 dB", -1.25),
            ("12,00", 12.0),
            ("1.50 dB", 1.5),
            ("−0,71 dB", -0.71),
            ("1,234.56 Hz", 1234.56),
            ("1.234,56 dB", 1234.56),
            // Lua tries [-+]?%d[...]* over the whole string first, so leading-separator inputs match bare digit:
            (",5", 5.0),
            (".5 dB", 5.0),
            ("Gain: +3,25 dB", 3.25),
        ] {
            let v = display_roundtrip_value_rust(display, &raw);
            assert_eq!(v, json!(expected), "display={display} got={v}");
        }
        assert_eq!(display_roundtrip_value_rust("0,90", &json!(7)), json!(0.9));
        assert_eq!(display_roundtrip_value_rust("inf", &raw), json!("inf"));
        assert_eq!(display_roundtrip_value_rust("-inf dB", &raw), json!("-inf dB"));
        assert_eq!(display_roundtrip_value_rust("Off", &raw), json!("Off"));
        assert_eq!(display_roundtrip_value_rust("", &json!(0.42)), json!(0.42));
    }

    #[test]
    fn normalize_fx_display_values_fixes_stale_eel2_output() {
        let mut payload = json!({
            "success": true,
            "engine": "eel2",
            "data": {"params": [
                {"index": 19, "display": "0,90", "value": 0},
                {"index": 12, "display": "1,50 dB", "value": 1},
                {"index": 22, "display": "0,71", "value": 0.71},
            ]}
        });
        normalize_fx_display_values("fx.get_params", &mut payload);
        let ps = payload["data"]["params"].as_array().unwrap();
        assert_eq!(ps[0]["value"], json!(0.9));
        assert_eq!(ps[1]["value"], json!(1.5));
        assert_eq!(ps[2]["value"], json!(0.71));

        let mut inst = json!({"success": true, "data": {"params": [{"display": "0,85", "value": 0}]}});
        normalize_fx_display_values("fx.get_instrument", &mut inst);
        assert_eq!(inst["data"]["params"][0]["value"], json!(0.85));

        let mut other = json!({"success": true, "data": {"params": [{"display": "0,85", "value": 0}]}});
        normalize_fx_display_values("track.get_info", &mut other);
        assert_eq!(other["data"]["params"][0]["value"], json!(0));
    }
}

#[cfg(test)]
mod issue_43_contract_tests {
    use super::*;
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

    struct Pipe {
        reader: BufReader<ReadHalf<tokio::io::DuplexStream>>,
        writer: WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        logger: Arc<OperationLogger>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Pipe {
        async fn start(root: &std::path::Path) -> Self {
            let (client_stream, server_stream) = tokio::io::duplex(4 * 1024 * 1024);
            let client = BridgeClient::with_root(root.to_path_buf());
            let server = ReaperUnifiedServer::with_bridge_and_surface_config(
                client,
                crate::surface::SurfaceConfig::default(),
            );
            let logger = server.operation_logger.clone();
            let handle = tokio::spawn(async move {
                let service = server.serve(server_stream).await.expect("server starts");
                let _ = service.waiting().await;
            });
            let (read_half, write_half) = tokio::io::split(client_stream);
            let mut pipe = Self {
                reader: BufReader::new(read_half),
                writer: write_half,
                next_id: 0,
                logger,
                handle,
            };
            pipe.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "1"}
                }),
            )
            .await;
            pipe.notify("notifications/initialized", json!({})).await;
            pipe
        }

        async fn write_line(&mut self, v: Value) {
            let mut line = serde_json::to_string(&v).unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.write_line(json!({"jsonrpc": "2.0", "method": method, "params": params}))
                .await;
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            self.write_line(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await;
            for _ in 0..100 {
                let mut line = String::new();
                let n =
                    tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut line))
                        .await
                        .expect("response timed out")
                        .expect("read ok");
                assert!(n > 0, "server closed pipe");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "unexpected RPC error: {v}");
                    return v["result"].clone();
                }
            }
            panic!("no response for {id}");
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self
                .request("tools/call", json!({"name": name, "arguments": args}))
                .await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            let parsed: Value = serde_json::from_str(text).unwrap_or(json!({"raw": text}));
            (parsed, is_err)
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    fn write_tone_pcm16(path: &std::path::Path, sr: u32, secs: f64) {
        let n = (sr as f64 * secs) as usize;
        let mut data = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = ((i as f64 * 2.0 * std::f64::consts::PI * 220.0 / sr as f64).sin() * 12000.0)
                as i16;
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn clean_setup_skip_body_is_not_mcp_failure() {
        let skip = json!({"ok": false, "skipped": true, "success": true, "reason": "render_or_job_in_progress"});
        assert!(!response_body_is_failure(&skip));
        assert!(response_body_is_failure(
            &json!({"ok": false, "success": false})
        ));
        assert!(response_body_is_failure(
            &json!({"ok": false, "success": true})
        ));
        assert!(response_body_is_failure(
            &json!({"skipped": true, "success": false})
        ));
        assert!(!response_body_is_failure(
            &json!({"ok": true, "success": true})
        ));
    }

    #[tokio::test]
    async fn track_job_status_wait_timeout_is_success_and_continue_polling_not_hard_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("jobs")).unwrap();
        std::fs::write(
            root.join("jobs/jrun.json"),
            r#"{"job_id":"jrun","state":"rendering","verified":false}"#,
        )
        .unwrap();

        let mut pipe = Pipe::start(root).await;
        let (v, is_err) = pipe
            .call(
                "track_job_status",
                json!({
                    "job_id": "jrun", "wait": true, "timeout_seconds": 1.0
                }),
            )
            .await;
        assert!(!is_err, "wait poll timeout must not be MCP isError: {v}");
        assert_eq!(v["success"], json!(true), "{v}");
        assert_eq!(v["data"]["wait_timed_out"], json!(true), "{v}");
        assert_eq!(v["data"]["job_state"], json!("rendering"), "{v}");
        assert!(
            v["data"]["job_file"]
                .as_str()
                .is_some_and(|s| s.ends_with("jrun.json")),
            "{v}"
        );
        assert!(v["data"]["poll_again_after_ms"].as_u64().is_some(), "{v}");
        let hint = v["data"]["hint"].as_str().unwrap_or("").to_lowercase();
        assert!(
            hint.contains("do not start another render"),
            "missing anti-retry hint: {hint}"
        );
        assert!(v.get("error").is_none() || v["error"].is_null(), "{v}");

        let (nw, nw_err) = pipe
            .call("track_job_status", json!({"job_id": "jrun", "wait": false}))
            .await;
        assert!(!nw_err);
        assert!(
            nw["data"]["job_file"]
                .as_str()
                .is_some_and(|s| s.ends_with("jrun.json")),
            "{nw}"
        );
    }

    #[tokio::test]
    async fn track_job_status_finished_render_hoists_timing_and_slow_render_fields() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("jobs")).unwrap();
        let wav = root.join("Bass.wav");
        write_tone_pcm16(&wav, 44_100, 0.5);
        std::fs::write(root.join("jobs/jdone.json"), serde_json::to_vec(&json!({
            "job_id": "jdone", "state": "finished", "action": "render.stems", "kind": "render.stems", "verified": true,
            "result": {
                "files": [{"track_index": 7, "track_name": "Bass", "file": wav.to_string_lossy()}],
                "render_wall_seconds": 70.87, "render_speed_ratio": 0.028, "audio_seconds": 2.0,
            }
        })).unwrap()).unwrap();

        let mut pipe = Pipe::start(root).await;
        let (v, is_err) = pipe
            .call("track_job_status", json!({"job_id": "jdone", "wait": true}))
            .await;
        assert!(!is_err && v["success"] == json!(true), "{v}");
        assert_eq!(v["data"]["render_wall_seconds"], json!(70.87), "{v}");
        assert_eq!(v["data"]["render_speed_ratio"], json!(0.028), "{v}");
        assert_eq!(v["data"]["audio_seconds"], json!(2.0), "{v}");
        assert_eq!(v["data"]["slow_render"], json!(true), "{v}");
        assert!(
            v["data"]["slow_render_warning"]
                .as_str()
                .is_some_and(|s| s.contains("70.87")),
            "{v}"
        );
        assert!(
            v["data"]["retry_advice"]
                .as_str()
                .is_some_and(|s| s.to_lowercase().contains("do not blind-retry")),
            "{v}"
        );
        assert!(v["data"]["job_file"].as_str().is_some(), "{v}");

        let (nw, _) = pipe
            .call(
                "track_job_status",
                json!({"job_id": "jdone", "wait": false}),
            )
            .await;
        assert_eq!(nw["data"]["render_wall_seconds"], json!(70.87), "{nw}");
        assert_eq!(nw["data"]["slow_render"], json!(true), "{nw}");

        let (custom, c_err) = pipe
            .call(
                "track_job_status",
                json!({
                    "job_id": "jdone", "wait": true, "slow_render_ratio": 100.0
                }),
            )
            .await;
        assert!(!c_err, "{custom}");
        assert_eq!(custom["data"]["slow_render"], json!(false), "{custom}");
        assert!(custom["data"]["slow_render_warning"].is_null(), "{custom}");
    }

    #[tokio::test]
    async fn srm_log_max_result_bytes_exposed_via_config_get_set_and_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut pipe = Pipe::start(root).await;

        assert_eq!(
            pipe.logger.describe()["max_result_bytes"],
            json!(8192),
            "default excerpt limit should be 8 KiB"
        );
        assert_eq!(
            pipe.logger.describe()["max_total_bytes"],
            json!(256 * 1024 * 1024),
            "default total log budget should be 256 MiB"
        );

        let (g, g_err) = pipe
            .call("config_get", json!({"keys": ["srm.log.max_result_bytes"]}))
            .await;
        assert!(!g_err && g["success"] == json!(true), "{g}");
        assert_eq!(g["data"]["keys"][0]["value"], json!(8192), "{g}");

        let (dry, dry_err) = pipe
            .call(
                "config_set",
                json!({"key": "srm.log.max_result_bytes", "value": 99999, "dry_run": true}),
            )
            .await;
        assert!(!dry_err && dry["success"] == json!(true), "{dry}");
        assert_eq!(
            pipe.logger.describe()["max_result_bytes"],
            json!(8192),
            "dry_run must not change limit"
        );

        let (s, s_err) = pipe
            .call(
                "config_set",
                json!({"key": "srm.log.max_result_bytes", "value": 4096}),
            )
            .await;
        assert!(!s_err && s["success"] == json!(true), "{s}");
        assert_eq!(
            pipe.logger.describe()["max_result_bytes"],
            json!(4096),
            "live logger limit updated immediately"
        );

        let (bad, bad_err) = pipe
            .call(
                "config_set",
                json!({"key": "srm.log.max_result_bytes", "value": 100}),
            )
            .await;
        assert!(bad_err && bad["success"] == json!(false), "{bad}");
        assert_eq!(
            pipe.logger.describe()["max_result_bytes"],
            json!(4096),
            "invalid value left limit unchanged"
        );

        let (g2, _) = pipe
            .call("config_get", json!({"keys": ["srm.log.max_result_bytes"]}))
            .await;
        assert_eq!(g2["data"]["keys"][0]["value"], json!(4096), "{g2}");

        // Persistence across fresh logger instances (reads <logs>/srm_server_settings.json).
        let fresh = OperationLogger::new(root.join("logs/operations.jsonl"));
        assert_eq!(
            fresh.describe()["max_result_bytes"],
            json!(4096),
            "persisted max_result_bytes must survive logger restart"
        );
    }
}

#[cfg(test)]
mod issue_42_token_economy_tests {
    use super::*;
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

    struct Pipe {
        reader: BufReader<ReadHalf<tokio::io::DuplexStream>>,
        writer: WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        seen: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
        handle: tokio::task::JoinHandle<()>,
        mock: tokio::task::JoinHandle<()>,
    }

    impl Pipe {
        async fn start(root: &std::path::Path) -> Self {
            std::fs::create_dir_all(root.join("inbox")).unwrap();
            std::fs::create_dir_all(root.join("outbox")).unwrap();
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen_m = seen.clone();
            let mock_root = root.to_path_buf();
            let mock = tokio::spawn(async move {
                loop {
                    if let Ok(rd) = std::fs::read_dir(mock_root.join("inbox")) {
                        for ent in rd.filter_map(|e| e.ok()) {
                            let p = ent.path();
                            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                                continue;
                            }
                            let Ok(raw) = std::fs::read_to_string(&p) else {
                                continue;
                            };
                            let Ok(req) = serde_json::from_str::<
                                crate::bridge::protocol::BridgeRequest,
                            >(&raw) else {
                                continue;
                            };
                            if std::fs::remove_file(&p).is_err() {
                                continue;
                            }
                            seen_m
                                .lock()
                                .unwrap()
                                .push((req.command.clone(), req.args.clone()));
                            let data = mock_response(&req);
                            let resp = crate::bridge::protocol::BridgeResponse {
                                version: 4,
                                id: req.id,
                                ok: true,
                                engine: Some("lua".into()),
                                data: Some(data),
                                error: None,
                            };
                            let outp = mock_root.join("outbox").join(format!("{}.json", req.id));
                            let tmp = mock_root.join("outbox").join(format!(".{}.tmp", req.id));
                            std::fs::write(&tmp, serde_json::to_vec(&resp).unwrap()).unwrap();
                            let _ = std::fs::rename(&tmp, &outp);
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(3)).await;
                }
            });

            let (client_stream, server_stream) = tokio::io::duplex(8 * 1024 * 1024);
            let client = BridgeClient::with_root(root.to_path_buf());
            let server = ReaperUnifiedServer::with_bridge_and_surface_config(
                client,
                crate::surface::SurfaceConfig::default(),
            );
            let handle = tokio::spawn(async move {
                let service = server.serve(server_stream).await.expect("server starts");
                let _ = service.waiting().await;
            });
            let (read_half, write_half) = tokio::io::split(client_stream);
            let mut pipe = Self {
                reader: BufReader::new(read_half),
                writer: write_half,
                next_id: 0,
                seen,
                handle,
                mock,
            };
            pipe.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "1"}
                }),
            )
            .await;
            pipe.notify("notifications/initialized", json!({})).await;
            pipe
        }

        async fn write_line(&mut self, v: Value) {
            let mut line = serde_json::to_string(&v).unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.write_line(json!({"jsonrpc": "2.0", "method": method, "params": params}))
                .await;
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            self.write_line(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await;
            for _ in 0..200 {
                let mut line = String::new();
                let n =
                    tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut line))
                        .await
                        .expect("response timed out")
                        .expect("read ok");
                assert!(n > 0, "server closed pipe");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "unexpected RPC error: {v}");
                    return v["result"].clone();
                }
            }
            panic!("no response for {id}");
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self
                .request("tools/call", json!({"name": name, "arguments": args}))
                .await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            let parsed: Value = serde_json::from_str(text).unwrap_or(json!({"raw": text}));
            (parsed, is_err)
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            self.handle.abort();
            self.mock.abort();
        }
    }

    fn big_chunk() -> String {
        format!(
            "BYPASS 0 0 0\n<VST \"VST3i: Addictive Drums 2 (XLN Audio)\">\n{}\n>",
            "preset_state_bytes ".repeat(5000)
        )
    }

    fn mock_response(req: &crate::bridge::protocol::BridgeRequest) -> Value {
        match req.command.as_str() {
            "fx.get_chunk" => {
                if req.args.get("track_index").and_then(Value::as_i64) == Some(5) {
                    let raw: Vec<u8> = vec![
                        0xB1, 0xC7, 0x80, 0xFE, b'B', b'Y', b'P', b'A', b'S', b'S', 0, 1, 2, 3,
                    ];
                    json!({
                        "fx_index": req.args["fx_index"], "name": "BinaryFX", "param_count": 2,
                        "chunk": String::from_utf8_lossy(&raw), "chunk_base64": encode_base64_std(&raw),
                        "chunk_non_utf8": true, "chunk_byte_length": raw.len(),
                    })
                } else {
                    let c = big_chunk();
                    let mut out = json!({
                        "fx_index": req.args["fx_index"], "name": "VST3i: Addictive Drums 2", "param_count": 2,
                        "chunk": c, "chunk_non_utf8": false, "chunk_byte_length": c.len(),
                    });
                    if req.args.get("include_params").and_then(Value::as_bool) == Some(true) {
                        out["param_values"] = json!([0.1, 0.2, 0.3]);
                    }
                    out
                }
            }
            "fx.set_chunk" => json!({
                "ok": true, "written": true, "verified": true, "fx_index": req.args["fx_index"],
            }),
            "fx.get_params" => json!({
                "fx_name": "VST3i: Addictive Drums 2", "preset": "Init", "enabled": true,
                "param_count": 2391, "total_matched": 2, "matched_params": 2, "total_params": 2391,
                "params_shown": 2, "has_more": false, "next_offset": Value::Null, "offset": 0,
                "params": [
                    {"index": 0, "name": "Kick Solo", "value": "off", "display": "off", "normalized_value": 0, "raw_param_value": 0.0, "param_min": 0.0, "param_max": 1.0},
                    {"index": 1, "name": "Threshold", "value": 8.5, "display": "8.5 dB", "normalized_value": 0.4, "raw_param_value": 1.25, "param_min": -20.0, "param_max": 20.0},
                ]
            }),
            "track.get_all" => json!({
                "track_count": 2,
                "tracks": [
                    {"index": 0, "name": "Drums", "volume": 0.5, "volume_db": -6.02, "pan": 0.0, "mute": false, "solo": false, "folder_depth": 0, "master_send": true, "fx_count": 3, "item_count": 2, "color_r": 255, "color_g": 0, "color_b": 0, "sample_filenames": ["a.wav"], "fixed_lanes": null},
                    {"index": 1, "name": "Bass", "volume": 1.0, "volume_db": 0.0, "pan": 0.1, "mute": true, "solo": false, "folder_depth": 0, "master_send": true, "fx_count": 1, "item_count": 4, "color_r": 0, "color_g": 255, "color_b": 0, "sample_filenames": [], "fixed_lanes": null},
                ]
            }),
            "send.get_all" => {
                let ti = req
                    .args
                    .get("track_index")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                json!({
                    "send_count": 1, "receive_count": 0,
                    "sends": [{
                        "index": 0, "volume": 0.5, "volume_db": -6.02, "pan": -0.2, "mute": false,
                        "dest_track_index": ti + 10, "dest_track_name": format!("Bus {}", ti + 10),
                        "send_mode": {"raw": 0, "name": "post_fader"},
                        "audio": {"source_channel_raw": 2, "destination_channel_raw": 4, "interpreted": "3/4 -> 5/6"},
                    }],
                    "receives": [], "master_send": true, "hardware_outputs": [],
                })
            }
            "item.get_all" => json!({
                "items": [{
                    "index": 0, "guid": "{G1}", "track_index": 1, "position": 1.5, "length": 2.0,
                    "volume": 0.7, "volume_db": -3.0, "name": "Item1", "mute": false, "is_midi": false,
                    "color": 123, "fade_in": 0.01, "fade_out": 0.02, "lane_index": Value::Null, "lane_plays": Value::Null,
                }],
                "total_items": 1, "total_count": 1, "returned": 1, "truncated": false,
            }),
            _ => json!({}),
        }
    }

    fn decode_b64(s: &str) -> Vec<u8> {
        fn val(c: u8) -> u8 {
            match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => 0,
            }
        }
        let bytes: Vec<u8> = s
            .bytes()
            .filter(|b| *b != b'=' && !b.is_ascii_whitespace())
            .collect();
        let mut out = Vec::new();
        for chunk in bytes.chunks(4) {
            if chunk.len() < 2 {
                break;
            }
            let n = ((val(chunk[0]) as u32) << 18)
                | ((val(chunk[1]) as u32) << 12)
                | (chunk.get(2).map(|&c| (val(c) as u32) << 6).unwrap_or(0))
                | (chunk.get(3).map(|&c| val(c) as u32).unwrap_or(0));
            out.push((n >> 16) as u8);
            if chunk.len() > 2 {
                out.push((n >> 8) as u8);
            }
            if chunk.len() > 3 {
                out.push(n as u8);
            }
        }
        out
    }

    fn write_tone_wav(path: &std::path::Path, amp: f64) {
        let sr = 44_100u32;
        let n = (sr as f64 * 2.0) as usize;
        let mut data = Vec::with_capacity(n * 4);
        for i in 0..n {
            let s = ((i as f64 * 2.0 * std::f64::consts::PI * 100.0 / sr as f64).sin()
                * amp
                * 20000.0) as i16;
            data.extend_from_slice(&s.to_le_bytes());
            data.extend_from_slice(&s.to_le_bytes());
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00");
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    #[tokio::test]
    async fn fx_chunk_file_modes_and_summary_only_keep_chunk_out_of_context() {
        let dir = tempfile::tempdir().unwrap();
        let mut pipe = Pipe::start(dir.path()).await;
        let out_file = dir.path().join("ad2_chunk.bin");

        let (g, g_err) = pipe
            .call(
                "fx_get_chunk",
                json!({
                    "track_index": 24, "fx_index": 0, "output_path": out_file.to_string_lossy(),
                }),
            )
            .await;
        assert!(!g_err && g["success"] == json!(true), "{g}");
        assert!(
            g["data"]["chunk"].is_null() && g["data"]["chunk_base64"].is_null(),
            "chunk must not be inline: {g}"
        );
        assert_eq!(
            g["data"]["path"].as_str(),
            Some(out_file.to_string_lossy().as_ref())
        );
        assert!(g["data"]["sha256"].as_str().is_some_and(|s| s.len() == 64));
        assert_eq!(g["data"]["fx_name"], json!("VST3i: Addictive Drums 2"));
        assert_eq!(std::fs::read_to_string(&out_file).unwrap(), big_chunk());
        assert!(
            serde_json::to_vec(&g).unwrap().len() < 1500,
            "disk-mode response must be tiny"
        );

        let bin_file = dir.path().join("bin_chunk.bin");
        let (gb, gb_err) = pipe
            .call(
                "fx_get_chunk",
                json!({
                    "track_index": 5, "fx_index": 0, "output_path": bin_file.to_string_lossy(),
                }),
            )
            .await;
        assert!(!gb_err && gb["success"] == json!(true), "{gb}");
        let expected_raw = vec![
            0xB1, 0xC7, 0x80, 0xFE, b'B', b'Y', b'P', b'A', b'S', b'S', 0, 1, 2, 3,
        ];
        assert_eq!(
            std::fs::read(&bin_file).unwrap(),
            expected_raw,
            "binary file must contain exact raw bytes"
        );

        let (sm, sm_err) = pipe
            .call(
                "fx_get_chunk",
                json!({
                    "track_index": 24, "fx_index": 0, "summary_only": true,
                }),
            )
            .await;
        assert!(!sm_err && sm["success"] == json!(true), "{sm}");
        assert!(
            sm["data"]["chunk"].is_null() && sm["data"]["chunk_base64"].is_null(),
            "{sm}"
        );
        let prev = sm["data"]["preview"].as_str().unwrap_or("");
        assert!(
            prev.contains("BYPASS 0 0 0") && prev.len() <= 1200,
            "preview should be small first lines: len={}",
            prev.len()
        );
        assert!(sm["data"]["sha256"].as_str().is_some_and(|s| s.len() == 64));
        assert!(sm["data"]["bytes"].as_u64().unwrap() > 50_000);

        pipe.seen.lock().unwrap().clear();
        let (set_r, set_err) = pipe
            .call(
                "fx_set_chunk",
                json!({
                    "track_index": 24, "fx_index": 0, "chunk_path": bin_file.to_string_lossy(),
                }),
            )
            .await;
        assert!(!set_err && set_r["success"] == json!(true), "{set_r}");
        {
            let seen = pipe.seen.lock().unwrap();
            let call = seen
                .iter()
                .find(|(c, _)| c == "fx.set_chunk")
                .expect("bridge fx.set_chunk called");
            let b64 = call.1["chunk_base64"]
                .as_str()
                .expect("chunk_base64 sent to bridge");
            assert_eq!(
                decode_b64(b64),
                expected_raw,
                "bridge received exact raw bytes from chunk_path"
            );
        }

        pipe.seen.lock().unwrap().clear();
        let (miss, miss_err) = pipe.call("fx_set_chunk", json!({
            "track_index": 24, "fx_index": 0, "chunk_path": dir.path().join("nope_missing.bin").to_string_lossy(),
        })).await;
        assert!(miss_err && miss["success"] == json!(false), "{miss}");
        assert!(
            !pipe
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|(c, _)| c == "fx.set_chunk"),
            "bridge must not be called on missing chunk_path"
        );

        let exp_file = dir.path().join("ad2_export.bin");
        let (ex, ex_err) = pipe
            .call(
                "fx_export_state",
                json!({
                    "track_index": 24, "fx_index": 0, "output_path": exp_file.to_string_lossy(),
                }),
            )
            .await;
        assert!(!ex_err && ex["success"] == json!(true), "{ex}");
        let state_json_path = ex["data"]["state_json_path"]
            .as_str()
            .expect("state_json_path in fx_export_state data")
            .to_string();
        assert!(
            std::path::Path::new(&state_json_path).is_file(),
            "sidecar state JSON written"
        );
        assert!(ex["data"]["param_values"].is_null() && ex["data"]["chunk"].is_null());

        pipe.seen.lock().unwrap().clear();
        let (imp, imp_err) = pipe
            .call(
                "fx_import_state",
                json!({
                    "track_index": 24, "fx_index": 0, "state_path": state_json_path,
                }),
            )
            .await;
        assert!(!imp_err && imp["success"] == json!(true), "{imp}");
        {
            let seen = pipe.seen.lock().unwrap();
            let call = seen
                .iter()
                .find(|(c, _)| c == "fx.set_chunk")
                .expect("fx.set_chunk called on import");
            assert_eq!(
                call.1["expected_params"],
                json!([0.1, 0.2, 0.3]),
                "param_values from state file forwarded as expected_params"
            );
        }

        let (imp2, imp2_err) = pipe
            .call(
                "fx_import_state",
                json!({
                    "track_index": 5, "fx_index": 0, "state_path": bin_file.to_string_lossy(),
                }),
            )
            .await;
        assert!(!imp2_err && imp2["success"] == json!(true), "{imp2}");
    }

    #[tokio::test]
    async fn universal_fields_and_exclude_fields_projection_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let mut pipe = Pipe::start(dir.path()).await;

        let (v, err) = pipe
            .call(
                "track_read",
                json!({
                    "action": "list", "fields": ["tracks.index", "tracks.name"],
                }),
            )
            .await;
        assert!(!err && v["success"] == json!(true), "{v}");
        assert_eq!(
            v["data"]["tracks"],
            json!([{"index": 0, "name": "Drums"}, {"index": 1, "name": "Bass"}]),
            "{v}"
        );
        assert!(
            v["data"].get("track_count").is_none(),
            "fields allowlist on data excludes other data keys"
        );

        let (mv, m_err) = pipe.call("reaper_tool_call", json!({
            "name": "track_read", "arguments": {"action": "list", "fields": ["tracks.name"]},
        })).await;
        assert!(!m_err && mv["success"] == json!(true), "{mv}");
        assert_eq!(
            mv["data"]["tracks"],
            json!([{"name": "Drums"}, {"name": "Bass"}]),
            "{mv}"
        );

        let (exv, ex_err) = pipe.call("track_read", json!({
            "action": "list", "exclude_fields": ["color_r", "sample_filenames", "fixed_lanes", "color_g", "color_b"],
        })).await;
        assert!(!ex_err && exv["success"] == json!(true), "{exv}");
        let row = &exv["data"]["tracks"][0];
        assert_eq!(row["name"], json!("Drums"));
        assert!(
            row.get("color_r").is_none()
                && row.get("sample_filenames").is_none()
                && row.get("fixed_lanes").is_none(),
            "{row}"
        );
        assert!(row.get("volume_db").is_some());

        let (bv, b_err) = pipe.call("reaper_tool_call", json!({
            "calls": [
                {"name": "track_read", "arguments": {"action": "list", "fields": ["tracks.index"]}},
                {"name": "item_get_all", "arguments": {"fields": ["items.track_index"]}},
            ],
            "confirm": true,
        })).await;
        assert!(!b_err && bv["success"] == json!(true), "{bv}");
        assert_eq!(
            bv["results"][0]["data"]["data"]["tracks"],
            json!([{"index": 0}, {"index": 1}]),
            "{bv}"
        );
        assert_eq!(
            bv["results"][1]["data"]["data"]["items"],
            json!([{"track_index": 1}]),
            "{bv}"
        );

        let (_bad, bad_err) = pipe
            .call("track_read", json!({"action": "list", "fieldz": ["x"]}))
            .await;
        assert!(bad_err, "real typos must still be rejected");
    }

    #[tokio::test]
    async fn compact_presets_and_send_track_indices_batch() {
        let dir = tempfile::tempdir().unwrap();
        let mut pipe = Pipe::start(dir.path()).await;

        let (t, t_err) = pipe
            .call("track_read", json!({"action": "list", "compact": true}))
            .await;
        assert!(!t_err && t["success"] == json!(true), "{t}");
        let tr0 = &t["data"]["tracks"][0];
        assert_eq!(tr0["track_index"], json!(0));
        assert_eq!(tr0["name"], json!("Drums"));
        assert_eq!(tr0["volume_db"], json!(-6.02));
        assert!(
            tr0.get("color_r").is_none()
                && tr0.get("sample_filenames").is_none()
                && tr0.get("volume").is_none()
        );
        assert_eq!(t["data"]["track_count"], json!(2));

        let (s, s_err) = pipe
            .call("send_get_all", json!({"track_index": 4, "compact": true}))
            .await;
        assert!(!s_err && s["success"] == json!(true), "{s}");
        let sr = &s["data"]["sends"][0];
        assert_eq!(sr["src_track"], json!(4));
        assert_eq!(sr["dest_track"], json!(14));
        assert_eq!(sr["send_index"], json!(0));
        assert_eq!(sr["src_chan"], json!(2));
        assert_eq!(sr["dst_chan"], json!(4));
        assert!(sr.get("audio").is_none() && sr.get("send_mode").is_none());

        pipe.seen.lock().unwrap().clear();
        let (b, b_err) = pipe
            .call(
                "send_get_all",
                json!({"track_indices": [1, 4], "compact": true}),
            )
            .await;
        assert!(!b_err && b["success"] == json!(true), "{b}");
        let tracks = b["data"]["tracks"].as_array().expect("data.tracks array");
        assert_eq!(tracks.len(), 2, "{b}");
        assert_eq!(tracks[0]["track_index"], json!(1));
        assert_eq!(tracks[0]["sends"][0]["dest_track"], json!(11));
        assert_eq!(tracks[1]["track_index"], json!(4));
        assert_eq!(tracks[1]["sends"][0]["dest_track"], json!(14));
        assert_eq!(
            pipe.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|(c, _)| c == "send.get_all")
                .count(),
            2
        );

        let (_neither, neither_err) = pipe.call("send_get_all", json!({})).await;
        assert!(
            neither_err,
            "send_get_all without track_index or track_indices must fail"
        );

        let (it, it_err) = pipe.call("item_get_all", json!({"compact": true})).await;
        assert!(!it_err && it["success"] == json!(true), "{it}");
        let ir = &it["data"]["items"][0];
        assert_eq!(ir["item_index"], json!(0));
        assert_eq!(ir["track_index"], json!(1));
        assert_eq!(ir["position"], json!(1.5));
        assert!(
            ir.get("color").is_none()
                && ir.get("fade_in").is_none()
                && ir.get("lane_index").is_none()
        );
    }

    #[tokio::test]
    async fn fx_get_params_compact_rows_and_slim_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut pipe = Pipe::start(dir.path()).await;

        let (c, c_err) = pipe
            .call(
                "fx_get_params",
                json!({
                    "track_index": 24, "fx_index": 0, "name_contains": "Kick", "compact": true,
                }),
            )
            .await;
        assert!(!c_err && c["success"] == json!(true), "{c}");
        assert_eq!(
            c["data"]["fields"],
            json!(["index", "name", "normalized_value"]),
            "{c}"
        );
        assert_eq!(
            c["data"]["rows"],
            json!([[0, "Kick Solo", 0], [1, "Threshold", 0.4]]),
            "{c}"
        );
        assert_eq!(c["data"]["total"], json!(2));
        assert_eq!(c["data"]["returned"], json!(2));
        assert_eq!(c["data"]["offset"], json!(0));
        assert_eq!(c["data"]["param_min"], json!(0));
        assert_eq!(c["data"]["param_max"], json!(1));
        assert!(
            c["data"].get("params").is_none(),
            "compact replaces params array with rows"
        );

        let (d, d_err) = pipe
            .call("fx_get_params", json!({"track_index": 24, "fx_index": 0}))
            .await;
        assert!(!d_err && d["success"] == json!(true), "{d}");
        let p0 = &d["data"]["params"][0];
        assert_eq!(p0["value"], json!("off"));
        assert!(
            p0.get("display").is_none(),
            "display omitted when identical to value: {p0}"
        );
        assert!(
            p0.get("raw_param_value").is_none(),
            "raw_param_value omitted unless raw=true: {p0}"
        );
        let p1 = &d["data"]["params"][1];
        assert_eq!(p1["display"], json!("8.5 dB"), "different display kept");

        let (raw_v, raw_err) = pipe
            .call(
                "fx_get_params",
                json!({"track_index": 24, "fx_index": 0, "raw": true}),
            )
            .await;
        assert!(!raw_err);
        assert!(raw_v["data"]["params"][0].get("raw_param_value").is_some());

        let seen = pipe.seen.lock().unwrap();
        let fx_calls: Vec<_> = seen
            .iter()
            .filter(|(cmd, _)| cmd == "fx.get_params")
            .collect();
        assert_eq!(fx_calls[0].1["name_contains"], json!("Kick"));
        assert!(fx_calls[0].1.get("compact").is_none());
    }

    #[tokio::test]
    async fn compare_audio_files_diff_only_band_fields_metrics_and_bands_array() {
        let dir = tempfile::tempdir().unwrap();
        let mut pipe = Pipe::start(dir.path()).await;
        let a = dir.path().join("a.wav");
        let b = dir.path().join("b.wav");
        write_tone_wav(&a, 0.5);
        write_tone_wav(&b, 0.8);

        let (v, err) = pipe.call("compare_audio_files", json!({
            "path_a": a.to_string_lossy(), "path_b": b.to_string_lossy(), "compact": true, "diff_only": true,
        })).await;
        assert!(!err && v["success"] == json!(true), "{v}");
        let d = &v["data"];
        let z = &d["perceptual_zones"]["sub"];
        assert!(
            z["delta_db"].is_number() && z["raw_delta_db"].is_number(),
            "{z}"
        );
        assert!(
            z.get("a_dbfs").is_none()
                && z.get("a_share_pct").is_none()
                && z.get("range_hz").is_none(),
            "{z}"
        );
        assert!(
            d["loudness_and_dynamics"]["lufs_i"]["delta"].is_number(),
            "{d}"
        );
        assert!(
            d["loudness_and_dynamics"]["lufs_i"].get("a").is_none(),
            "{d}"
        );

        let (arr, arr_err) = pipe.call("compare_audio_files", json!({
            "path_a": a.to_string_lossy(), "path_b": b.to_string_lossy(), "diff_only": true, "bands": "array",
        })).await;
        assert!(!arr_err, "{arr}");
        let ad = &arr["data"];
        assert!(
            ad["perceptual_zones"].is_array(),
            "bands=array turns zones into row arrays: {ad}"
        );
        let fields = ad["zones_fields"]
            .as_array()
            .expect("zones_fields metadata");
        let rows = ad["perceptual_zones"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].as_array().map(Vec::len), Some(fields.len()));
        assert!(ad["perceptual_zones_order"].is_array());

        let (bf, bf_err) = pipe
            .call(
                "compare_audio_files",
                json!({
                    "path_a": a.to_string_lossy(), "path_b": b.to_string_lossy(),
                    "band_fields": ["raw_delta_db"], "metrics": ["lufs_i"],
                }),
            )
            .await;
        assert!(!bf_err, "{bf}");
        let bfd = &bf["data"];
        assert_eq!(bfd["perceptual_zones"]["sub"].as_object().unwrap().len(), 1);
        assert!(bfd["perceptual_zones"]["sub"]["raw_delta_db"].is_number());
        assert_eq!(bfd["loudness_and_dynamics"].as_object().unwrap().len(), 1);
        assert!(
            bfd["loudness_and_dynamics"]["lufs_i"]["a"].is_number(),
            "without diff_only metric pairs keep full a/b/delta"
        );

        let (_bad, bad_err) = pipe.call("compare_audio_files", json!({
            "path_a": a.to_string_lossy(), "path_b": b.to_string_lossy(), "bands": "bogus_shape",
        })).await;
        assert!(bad_err, "invalid bands value must return INVALID_PARAMETER");
    }
}

#[cfg(test)]
mod issue_42_script_hint_hoist_tests {
    use super::*;

    #[test]
    fn hoist_error_details_lifts_reascript_signature_and_argument_hint() {
        let mut v = json!({
            "code": "SCRIPT_FAILED",
            "message": "bad arg",
            "details": {"reascript_signature": "boolean reaper.RemoveTrackSend(MediaTrack tr, integer category, integer sendidx)", "argument_hint": "arg #2 category"}
        });
        hoist_error_details(&mut v);
        assert_eq!(
            v["reascript_signature"],
            json!(
                "boolean reaper.RemoveTrackSend(MediaTrack tr, integer category, integer sendidx)"
            )
        );
        assert_eq!(v["argument_hint"], json!("arg #2 category"));
        assert!(v["details"]["reascript_signature"].is_string());
    }
}

#[cfg(test)]
mod issue_42_dx_helpers_tests {
    use super::*;

    #[test]
    fn tracks_configure_append_args_builder_accepts_append_only_and_rejects_empty() {
        let p: TracksConfigureParams = serde_json::from_value(json!({
            "append": [{"name": "Kick", "volume_db": -3.0}, {"name": "Bass"}]
        }))
        .unwrap();
        let args = build_tracks_configure_args(&p).unwrap();
        assert_eq!(args["append"].as_array().map(Vec::len), Some(2));
        assert_eq!(args["append"][0]["name"], json!("Kick"));
        assert!(args.get("create_missing").is_some());

        let empty: TracksConfigureParams = serde_json::from_value(json!({})).unwrap();
        assert!(
            build_tracks_configure_args(&empty).is_err(),
            "neither tracks nor append must fail"
        );

        let bad_ti: TracksConfigureParams = serde_json::from_value(json!({
            "tracks": [{"track_index": -1, "name": "bad"}]
        }))
        .unwrap();
        assert!(build_tracks_configure_args(&bad_ti).is_err());
    }

    #[test]
    fn bridge_batch_resolves_mcp_underscore_names_and_rejects_unknown_before_bridge() {
        assert_eq!(
            resolve_bridge_batch_command_name("fx_eq_set_band"),
            Some("fx.eq_set_band".to_string())
        );
        assert_eq!(
            resolve_bridge_batch_command_name("track.set_pan"),
            Some("track.set_pan".to_string())
        );
        assert_eq!(
            resolve_bridge_batch_command_name("take_fx_set_param"),
            Some("take_fx.set_param".to_string())
        );
        assert_eq!(
            resolve_bridge_batch_command_name("item_batch_apply"),
            Some("item.apply_batch".to_string())
        );
        assert!(resolve_bridge_batch_command_name("totally_unknown_tool_qqq").is_none());

        let p: BatchExecuteParams = serde_json::from_value(json!({
            "commands": [
                {"command": "fx_eq_set_band", "args": {"track_index": 0, "fx_index": 0, "band": 1, "gain_db": -2.0}},
                {"command": "track.set_pan", "args": {"track_index": 0, "pan": 0.5}},
            ]
        })).unwrap();
        let (val, log) = build_bridge_batch_args(&p).unwrap();
        assert_eq!(val["commands"][0]["command"], json!("fx.eq_set_band"));
        assert_eq!(val["commands"][0]["args"]["gain_db"], json!(-2.0));
        assert_eq!(
            val["commands"][1]["command"],
            json!("track.set_pan"),
            "dot names untouched"
        );
        assert_eq!(
            log.len(),
            1,
            "resolution log only lists translated non-dot names"
        );

        let bad: BatchExecuteParams = serde_json::from_value(json!({
            "commands": [{"command": "not_a_real_bridge_or_tool_name_xyz", "args": {}}]
        }))
        .unwrap();
        assert!(
            build_bridge_batch_args(&bad).is_err(),
            "unknown non-dot name must fail pre-bridge"
        );

        // track_write via consolidated planner works with action=volume.
        let tw: BatchExecuteParams = serde_json::from_value(json!({
            "commands": [{"command": "track_write", "args": {"track_index": 2, "action": "volume", "volume_db": -4.0}}]
        })).unwrap();
        let (tv, _) = build_bridge_batch_args(&tw).unwrap();
        assert_eq!(
            tv["commands"][0]["command"],
            json!("track.set_volume"),
            "track_write volume planner maps to track.set_volume"
        );
    }
}

#[cfg(test)]
mod issue_43_cli_mix_tools_tests {
    use super::*;
    use rmcp::ServiceExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

    struct Pipe {
        reader: BufReader<ReadHalf<tokio::io::DuplexStream>>,
        writer: WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Pipe {
        async fn start_typed(root: &std::path::Path) -> Self {
            let (client_stream, server_stream) = tokio::io::duplex(4 * 1024 * 1024);
            let client = BridgeClient::with_root(root.to_path_buf());
            let cfg = crate::surface::SurfaceConfig {
                surface: crate::surface::ToolSurfaceMode::Typed,
                ..Default::default()
            };
            let server = ReaperUnifiedServer::with_bridge_and_surface_config(client, cfg);
            let handle = tokio::spawn(async move {
                let service = server.serve(server_stream).await.expect("server starts");
                let _ = service.waiting().await;
            });
            let (read_half, write_half) = tokio::io::split(client_stream);
            let mut pipe = Self {
                reader: BufReader::new(read_half),
                writer: write_half,
                next_id: 0,
                handle,
            };
            pipe.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "1"}
                }),
            )
            .await;
            pipe.notify("notifications/initialized", json!({})).await;
            pipe
        }

        async fn write_line(&mut self, v: Value) {
            let mut line = serde_json::to_string(&v).unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.write_line(json!({"jsonrpc": "2.0", "method": method, "params": params}))
                .await;
        }

        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            self.write_line(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            )
            .await;
            for _ in 0..200 {
                let mut line = String::new();
                let n =
                    tokio::time::timeout(Duration::from_secs(30), self.reader.read_line(&mut line))
                        .await
                        .expect("response timed out")
                        .expect("read ok");
                assert!(n > 0, "server closed pipe");
                let v: Value = serde_json::from_str(line.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "unexpected RPC error: {v}");
                    return v["result"].clone();
                }
            }
            panic!("no response for {id}");
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self
                .request("tools/call", json!({"name": name, "arguments": args}))
                .await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            let parsed: Value = serde_json::from_str(text).unwrap_or(json!({"raw": text}));
            (parsed, is_err)
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    #[test]
    fn fake_hang_child_for_cancel_test() {
        if std::env::var("SRM_CANCEL_TEST_HANG").as_deref() != Ok("1") {
            return;
        }
        std::thread::sleep(Duration::from_secs(30));
    }

    fn write_sine_wav(path: &std::path::Path, sr: u32, amp: f32) {
        let n = (sr as f64 * 1.0) as usize;
        let mut data = Vec::with_capacity(n * 8);
        for i in 0..n {
            let v =
                ((i as f64 * 2.0 * std::f64::consts::PI * 440.0 / sr as f64).sin() as f32) * amp;
            data.extend_from_slice(&v.to_le_bytes());
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut w = b"RIFF".to_vec();
        w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x03\x00\x02\x00");
        w.extend_from_slice(&sr.to_le_bytes());
        w.extend_from_slice(&(sr * 8).to_le_bytes());
        w.extend_from_slice(&8u16.to_le_bytes());
        w.extend_from_slice(&32u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data.len() as u32).to_le_bytes());
        w.extend_from_slice(&data);
        std::fs::write(path, w).unwrap();
    }

    #[tokio::test]
    async fn mix_stems_offline_tool_works_offline_over_mcp_and_is_read_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("no_bridge_here");
        std::fs::create_dir_all(&root).unwrap();
        let a = tmp.path().join("a.wav");
        let b = tmp.path().join("b.wav");
        write_sine_wav(&a, 44_100, 0.2);
        write_sine_wav(&b, 44_100, 0.15);
        let out = tmp.path().join("mixed_out.wav");

        let mut pipe = Pipe::start_typed(&root).await;
        let listed = pipe.request("tools/list", json!({})).await;
        let tools = listed["tools"].as_array().unwrap();
        let find = |n: &str| tools.iter().find(|t| t["name"] == json!(n)).cloned();

        let mt = find("mix_stems_offline").expect("mix_stems_offline listed in typed surface");
        assert_eq!(
            mt["annotations"]["readOnlyHint"],
            json!(true),
            "mix_stems_offline is project read-only offline DSP"
        );
        let desc = mt["description"].as_str().unwrap_or("");
        assert!(
            desc.contains("Pre-master-bus sum of cached post-track-FX stems"),
            "description carries boundary_note: {desc}"
        );
        assert!(desc.contains("cached_stem_sum"));

        let ct = find("track_job_cancel").expect("track_job_cancel listed in typed surface");
        assert_eq!(
            ct["annotations"]["readOnlyHint"],
            json!(false),
            "track_job_cancel is mutating"
        );

        for rt in ["render_project", "render_stems"] {
            let t = find(rt).unwrap();
            let props = t["inputSchema"]["properties"].as_object().unwrap();
            assert!(
                props.contains_key("render_via_cli"),
                "{rt} exposes render_via_cli"
            );
            assert!(
                props.contains_key("cli_timeout_seconds"),
                "{rt} exposes cli_timeout_seconds"
            );
        }

        let (v, err) = pipe
            .call(
                "mix_stems_offline",
                json!({
                    "stems": [
                        {"path": a.to_string_lossy(), "track_index": 0, "volume_delta_db": -6.0},
                        {"path": b.to_string_lossy(), "track_index": 1, "pan": -0.5},
                    ],
                    "output_wav": out.to_string_lossy(),
                    "format": "float32",
                }),
            )
            .await;
        assert!(!err && v["success"] == json!(true), "{v}");
        assert_eq!(v["data"]["source"], json!("cached_stem_sum"));
        assert!(out.is_file(), "output WAV written by offline tool");
        assert!(v["data"]["metrics"]["true_peak_dbtp"].is_number(), "{v}");
        assert!(
            v["data"]["boundary_note"]
                .as_str()
                .is_some_and(|s| s.contains("Pre-master-bus sum"))
        );
    }

    #[tokio::test]
    async fn track_job_cancel_handles_missing_terminal_and_kills_live_child_process() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("jobs")).unwrap();
        let mut pipe = Pipe::start_typed(root).await;

        let (missing, miss_err) = pipe
            .call("track_job_cancel", json!({"job_id": "no_such_job_42"}))
            .await;
        assert!(miss_err && missing["success"] == json!(false), "{missing}");
        assert_eq!(missing["error"]["code"], json!("JOB_NOT_FOUND"));

        std::fs::write(
            root.join("jobs/fin1.json"),
            r#"{"job_id":"fin1","state":"finished","verified":true}"#,
        )
        .unwrap();
        let (fin, fin_err) = pipe
            .call("track_job_cancel", json!({"job_id": "fin1"}))
            .await;
        assert!(!fin_err && fin["success"] == json!(true), "{fin}");
        assert_eq!(fin["data"]["already_terminal"], json!(true));

        // Spawn real hanging child and put its PID in a rendering job JSON (no supervisor thread running!).
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "fake_hang_child_for_cancel_test",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SRM_CANCEL_TEST_HANG", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        let pid = child.id();
        std::fs::write(root.join("jobs/running1.json"), serde_json::to_string(&json!({
            "job_id": "running1", "state": "rendering", "child_pid": pid, "verified": false, "kind": "render.project", "action": "render.project",
        })).unwrap()).unwrap();

        let (cv, cerr) = pipe
            .call(
                "track_job_cancel",
                json!({"job_id": "running1", "wait_seconds": 8}),
            )
            .await;
        assert!(!cerr && cv["success"] == json!(true), "{cv}");
        assert_eq!(cv["data"]["cancelled"], json!(true), "{cv}");

        // Child must actually be dead (reaped within 5s).
        let t0 = std::time::Instant::now();
        let mut exited = false;
        while t0.elapsed() < Duration::from_secs(5) {
            if let Ok(Some(_)) = child.try_wait() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            exited,
            "track_job_cancel must actually terminate child PID {pid}"
        );

        let job_after: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("jobs/running1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(job_after["state"], json!("failed"), "{job_after}");
        assert_eq!(job_after["cancelled"], json!(true), "{job_after}");
    }
}
