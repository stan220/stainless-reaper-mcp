use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::audio_dsp::{self, DrumHit};
use crate::bridge::BridgeClient;
use crate::mastering_dsp;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MeasureAudioParams {
    /// Track index to measure; omit or -1 measures the master output.
    pub track_index: Option<i64>,
    /// Global item index to measure (measures its track's output over the item bounds).
    pub item_index: Option<i64>,
    /// Optional range start in seconds (give together with end_time).
    pub start_time: Option<f64>,
    /// Optional range end in seconds.
    pub end_time: Option<f64>,
    /// Only for master measurement: track indices temporarily muted during the master render (e.g. reference tracks).
    pub exclude_track_indices: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MeasureTracksParams {
    /// Track indices to measure (default: all tracks with items).
    pub track_indices: Option<Vec<i64>>,
    pub start_time: Option<f64>,
    pub end_time: Option<f64>,
    /// Also compute spectrum bands/centroid/stereo fields per track (default false).
    pub spectrum: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AnalyzeTrackParams {
    /// Track name (used when track_index is not given).
    pub track: Option<String>,
    /// Track index selector.
    pub track_index: Option<i64>,
    /// Measurement length in seconds from start (default 10, clamped to 1..60 and to available items).
    pub seconds: Option<f64>,
    /// Optional start offset in seconds (default: start of track items).
    pub start_time: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CompareTracksParams {
    /// Array of track names or track indices (at least 2) to compare.
    #[schemars(schema_with = "crate::any_json_schema")]
    pub tracks: Option<Value>,
    /// Or explicit track indices array.
    pub track_indices: Option<Vec<i64>>,
    /// Capture length per comparison in seconds (default 15, max 45).
    pub seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct VerifyChangeParams {
    /// Track name to measure and pass to the command.
    pub track: Option<String>,
    /// Track index to measure and pass to the command.
    pub track_index: Option<i64>,
    /// Bridge command name (e.g. fx.set_param) or bridge command name (e.g. track.set_volume) to execute after baseline render.
    pub command_type: String,
    /// Arguments object for the command. track_index from selector is injected if absent.
    #[schemars(schema_with = "crate::any_json_schema")]
    pub payload: Value,
    /// Measurement window seconds (default 10, clamped 1..60).
    pub seconds: Option<f64>,
    /// Preview only: measure baseline and validate command reachability without mutating.
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TuneParamParams {
    /// Track selector: zero-based track index (integer >= 0), -1 for master where supported, or track name string.
    pub track: Option<String>,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    pub track_index: Option<i64>,
    /// Substring of FX name to tune (exclusive with fx_index).
    pub fx_name_contains: Option<String>,
    /// FX chain index on track (exclusive with fx_name_contains).
    pub fx_index: Option<i64>,
    /// FX parameter integer index (exclusive with param_name_contains).
    pub param_index: Option<i64>,
    /// FX parameter name substring (exclusive with param_index).
    pub param_name_contains: Option<String>,
    /// Optional parameter index or name alias for param_index/param_name_contains.
    #[schemars(schema_with = "crate::any_json_schema")]
    pub param: Option<Value>,
    /// Target metric spec: {metric: lufs_i|rms_db|peak_db|true_peak|centroid_hz, delta?: number, value?: number, tolerance?: number}.
    #[schemars(schema_with = "crate::any_json_schema")]
    pub target: Value,
    /// Capture window seconds per iteration (default 10, 1..60).
    pub seconds: Option<f64>,
    /// Preview only: baseline measurement and tuning plan without setting the parameter.
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TranscribeDrumsParams {
    /// Action: transcribe (default), get/result/status (read saved job), insert (load saved job and insert into MIDI).
    pub action: Option<String>,
    /// Job ID returned by transcribe (for get/insert; if omitted after transcribe, uses latest or new job).
    pub job_id: Option<String>,
    /// Source track name for audio analysis.
    pub track: Option<String>,
    /// Source track index for audio analysis.
    pub track_index: Option<i64>,
    /// Optional global item index selecting the source item and its track.
    pub item_index: Option<i64>,
    /// Insert transcribed notes into a MIDI item immediately after transcribing (or for action=insert).
    pub insert: Option<bool>,
    /// Destination track name for MIDI insertion (defaults to source track).
    pub target_track: Option<String>,
    /// Destination track index for MIDI insertion.
    pub target_track_index: Option<i64>,
    /// Optional role -> MIDI pitch map overrides (e.g. {"kick":36,"snare":38,"hihat_closed":42}).
    #[schemars(schema_with = "crate::any_json_schema")]
    pub map: Option<Value>,
    /// Onset sensitivity (1.05..5.0, default 1.5; higher = fewer onsets).
    pub sensitivity: Option<f64>,
    /// Start time on the project timeline in seconds (>= 0; range must end after start_time).
    pub start_time: Option<f64>,
    /// Range end position in project timeline seconds (must be greater than start time).
    pub end_time: Option<f64>,
    /// Time value or position in project timeline seconds (>= 0; exact role per tool).
    pub seconds: Option<f64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AnalyzeFileParams {
    /// Path to an audio file (WAV, FLAC, MP3, OGG) on disk. Decoded natively without adding tracks to the REAPER project.
    pub path: String,
    /// Optional analysis start offset in seconds from the beginning of the audio file (file-local, not project timeline; default 0).
    pub start_time: Option<f64>,
    /// Optional analysis end offset in seconds from the beginning of the audio file (file-local, not project timeline; default end of file).
    pub end_time: Option<f64>,
    /// Octave resolution: "1/1" (10 bands, default), "1/3" (31 IEC bands) or "1/6" (~61 bands).
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CompareReferenceParams {
    /// Track to render for the mix side; omit or -1 renders master through the master bus (default -1).
    pub mix_track_index: Option<i64>,
    /// Path to the external reference audio file (decoded natively, never inserted into the project).
    pub reference_path: String,
    /// Reference window start in seconds from the beginning of the reference file. When omitted together with reference_end_time and mix window is explicit, a reference window of the mix window's duration closest in LUFS to the mix is auto-matched (returned as reference_matched_window).
    #[serde(default)]
    pub reference_start_time: Option<f64>,
    /// Reference window end in seconds from the beginning of the reference file (> reference_start_time). Takes precedence by defining an explicit window instead of auto-matching.
    #[serde(default)]
    pub reference_end_time: Option<f64>,
    /// Mix capture window start in project timeline seconds (>= 0). Give together with mix_end_time; explicit mix window takes precedence over seconds and is never truncated by seconds.
    #[serde(default)]
    pub mix_start_time: Option<f64>,
    /// Mix capture window end in project timeline seconds (> mix_start_time). When mix_end_time and seconds are both passed, mix_end_time wins and seconds is reported in ignored_arguments.
    #[serde(default)]
    pub mix_end_time: Option<f64>,
    /// Tracks temporarily excluded from the master render (e.g. reference tracks still present in the session). Only used when mix_track_index is -1/omitted.
    pub exclude_track_indices: Option<Vec<i64>>,
    /// Mix capture length in seconds ONLY when mix_start_time/mix_end_time are omitted (default 60, clamped 5..300). Ignored (reported in ignored_arguments) when explicit mix window is given.
    pub seconds: Option<f64>,
    /// Spectrum resolution for comparison bands: "1/1" (default) or "1/3".
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RenderSpectrogramParams {
    /// Path to an audio file on disk (WAV/FLAC/MP3/OGG). Exclusive with track_index.
    pub path: Option<String>,
    /// Track index on a REAPER track to render isolated for spectrogram. Exclusive with path.
    pub track_index: Option<i64>,
    /// Start time on the project timeline in seconds (>= 0; range must end after start_time).
    pub start_time: Option<f64>,
    /// Range end position in project timeline seconds (must be greater than start time).
    pub end_time: Option<f64>,
    /// Lowest frequency in Hz (default 20).
    pub f_min: Option<f64>,
    /// Highest frequency in Hz (default min(20000, Nyquist)).
    pub f_max: Option<f64>,
    /// Image width in pixels (default 960, 128..4096).
    pub width: Option<i64>,
    /// Image height in pixels (default 480, 128..2048).
    pub height: Option<i64>,
    /// Destination PNG file path. Defaults to a new file in the system temp folder.
    pub output_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DetectAudioBpmParams {
    /// Path to an audio file (WAV, FLAC, MP3, OGG) for true signal-based tempo analysis.
    pub path: String,
    pub start_time: Option<f64>,
    pub end_time: Option<f64>,
}

pub fn to_pretty_result(res: Result<Value, String>) -> String {
    match res {
        Ok(data) => {
            serde_json::to_string_pretty(&json!({"success": true, "engine": "rust", "data": data}))
                .unwrap_or_else(|e| format!("{{\"success\":false,\"error\":\"{e}\"}}"))
        }
        Err(msg) => {
            let parsed = serde_json::from_str::<Value>(&msg).ok();
            let mut err = match parsed {
                Some(Value::Object(map)) if map.get("code").is_some() => Value::Object(map),
                _ => json!({"code": "ANALYSIS_FAILED", "message": msg, "retryable": false}),
            };
            if let Some(obj) = err.as_object_mut() {
                obj.entry("retryable").or_insert(json!(false));
            }
            serde_json::to_string_pretty(&json!({"success": false, "error": err}))
                .unwrap_or_else(|e| format!("{{\"success\":false,\"error\":\"{e}\"}}"))
        }
    }
}

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(tag: &str) -> Result<Self, String> {
        let p = std::env::temp_dir().join(format!(
            "stainless_dsp_{tag}_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&p).map_err(|e| format!("Cannot create temp render dir: {e}"))?;
        Ok(Self(p))
    }
    fn join(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().replace('\\', "/")
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) async fn bridge_call(
    bridge: &BridgeClient,
    command: &str,
    args: Value,
    undo_label: Option<&str>,
    dry_run: bool,
    timeout_secs: u64,
) -> Result<Value, String> {
    let mut req = bridge.new_request(command, args);
    req.dry_run = dry_run;
    req.undo_label = undo_label.map(str::to_owned);
    let resp = bridge
        .execute_with_timeout(req, Duration::from_secs(timeout_secs))
        .await
        .map_err(|e| {
            let outcome_unknown = matches!(
                &e,
                crate::bridge::client::BridgeError::Timeout {
                    outcome_unknown: true,
                    ..
                }
            );
            json!({
                "code": "BRIDGE_TRANSPORT_ERROR",
                "message": format!("Bridge transport error on {command}: {e}"),
                "retryable": false,
                "outcome_unknown": outcome_unknown,
            })
            .to_string()
        })?;
    if resp.ok {
        Ok(resp.data.unwrap_or(Value::Null))
    } else {
        let mut err = resp
            .error
            .and_then(|e| serde_json::to_value(e).ok())
            .unwrap_or_else(
                || json!({"code": "COMMAND_FAILED", "message": "unknown bridge error"}),
            );
        if let Some(obj) = err.as_object_mut() {
            obj.entry("retryable").or_insert(json!(false));
        }
        Err(err.to_string())
    }
}

fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn finite_opt(v: Option<f64>, name: &str) -> Result<(), String> {
    if let Some(x) = v
        && !x.is_finite()
    {
        return Err(format!("{name} must be finite"));
    }
    Ok(())
}

async fn resolve_track(
    bridge: &BridgeClient,
    track: Option<&str>,
    track_index: Option<i64>,
) -> Result<(i64, String), String> {
    if let Some(ti) = track_index {
        if ti < 0 {
            return Err("track_index must be >= 0".into());
        }
        let info = bridge_call(
            bridge,
            "track.get_info",
            json!({"track_index": ti}),
            None,
            false,
            20,
        )
        .await?;
        let name = info
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Ok((ti, name));
    }
    let name = track
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("track or track_index is required")?;
    let all = bridge_call(bridge, "track.get_all", json!({}), None, false, 20).await?;
    let tracks = all
        .get("tracks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let hits: Vec<&Value> = tracks
        .iter()
        .filter(|t| t.get("name").and_then(Value::as_str).unwrap_or("") == name)
        .collect();
    if hits.len() != 1 {
        return Err(format!(
            "Expected exactly 1 track named '{name}', found {}",
            hits.len()
        ));
    }
    let idx = hits[0]
        .get("index")
        .and_then(Value::as_i64)
        .ok_or("track.get_all entry missing index")?;
    Ok((idx, name.to_string()))
}

async fn all_items_with_trunc(
    bridge: &BridgeClient,
    track_index: i64,
) -> Result<(Vec<Value>, bool), String> {
    let d = bridge_call(
        bridge,
        "item.get_all",
        json!({"track_index": track_index, "max_results": 2000}),
        None,
        false,
        30,
    )
    .await?;
    let truncated = d.get("truncated").and_then(Value::as_bool).unwrap_or(false);
    Ok((
        d.get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        truncated,
    ))
}

async fn all_items(bridge: &BridgeClient, track_index: i64) -> Result<Vec<Value>, String> {
    all_items_with_trunc(bridge, track_index)
        .await
        .map(|(items, _)| items)
}

async fn lane_silence_warning_for_track(
    bridge: &BridgeClient,
    track_index: i64,
    start: f64,
    end: f64,
) -> Option<Value> {
    let items_all = all_items(bridge, track_index).await.unwrap_or_default();
    let has_unmuted = items_all.iter().any(|it| {
        it.get("mute").and_then(Value::as_bool) != Some(true)
            && item_span(it)
                .map(|(a, b)| b > start && a < end)
                .unwrap_or(false)
    });
    let track_info = bridge_call(
        bridge,
        "track.get_info",
        json!({"track_index": track_index}),
        None,
        false,
        30,
    )
    .await
    .unwrap_or(Value::Null);
    let ctx = crate::lanes::LaneTrackContext::from_track_info(&track_info);
    crate::lanes::silence_lane_warning(&ctx, &items_all, start, end, has_unmuted)
}

fn item_span(item: &Value) -> Option<(f64, f64)> {
    let p = item.get("position")?.as_f64()?;
    let l = item.get("length")?.as_f64()?;
    if p.is_finite() && l.is_finite() && l > 0.0 {
        Some((p, p + l))
    } else {
        None
    }
}

struct Window {
    start: f64,
    end: f64,
}

fn compute_window_from_slices(items: &[Value]) -> Result<Window, String> {
    let spans: Vec<(f64, f64)> = items.iter().filter_map(item_span).collect();
    let ws = spans.iter().map(|sp| sp.0).fold(f64::INFINITY, f64::min);
    let we = spans.iter().map(|sp| sp.1).fold(0.0f64, f64::max);
    if !ws.is_finite() || !we.is_finite() || we <= ws {
        return Err("No item bounds available for default measurement window".into());
    }
    Ok(Window { start: ws, end: we })
}

fn choose_window_from_items(
    items: &[Value],
    item_index: Option<i64>,
    start: Option<f64>,
    end: Option<f64>,
    max_len: Option<f64>,
    items_truncated: bool,
) -> Result<Window, String> {
    if let Some(ml) = max_len
        && (!ml.is_finite() || ml <= 0.0)
    {
        return Err("max_len/seconds window cap must be positive and finite".into());
    }
    if items_truncated {
        if let (Some(s), Some(e)) = (start, end) {
            let we = match max_len {
                Some(ml) if e - s > ml => s + ml,
                _ => e,
            };
            return Ok(Window { start: s, end: we });
        }
        return Err(
            "Item list hit the 2000-item bridge cap; pass explicit start_time and end_time to bound the measurement window"
                .into(),
        );
    }
    let spans: Vec<(f64, f64)> = items.iter().filter_map(item_span).collect();
    if spans.is_empty() {
        return Err("Target has no media items to render for measurement".into());
    }

    if let Some(gi) = item_index {
        if gi < 0 {
            return Err("item_index must be >= 0".into());
        }
        let it = items
            .iter()
            .find(|it| it.get("index").and_then(Value::as_i64) == Some(gi))
            .ok_or_else(|| format!("Global item_index {gi} not found on target track(s)"))?;
        let (ip, ie) = item_span(it).ok_or("Item has invalid bounds")?;
        let s = start.unwrap_or(ip);
        let mut e = end.unwrap_or(ie);
        if e <= s {
            return Err("Requested window must have end later than start".into());
        }
        if !(e > ip && s < ie) {
            return Err("Requested window does not overlap item".into());
        }
        if let Some(ml) = max_len
            && e - s > ml
        {
            e = s + ml;
        }
        if e <= s {
            return Err("Effective window after max_len cap is empty".into());
        }
        return Ok(Window { start: s, end: e });
    }

    if let (Some(s), Some(e0)) = (start, end) {
        let e = match max_len {
            Some(ml) if e0 - s > ml => s + ml,
            _ => e0,
        };
        let overlaps = spans.iter().any(|&(a, b)| b > s && a < e);
        if !overlaps {
            return Err(format!(
                "No media items overlap requested range [{s}, {e}] on target; refusing render to avoid empty-render dialog"
            ));
        }
        return Ok(Window { start: s, end: e });
    }

    let min_s = spans.iter().map(|sp| sp.0).fold(f64::INFINITY, f64::min);
    let max_e = spans.iter().map(|sp| sp.1).fold(0.0f64, f64::max);
    let (ws, we) = match max_len {
        Some(ml) if max_e - min_s > ml => (min_s, min_s + ml),
        _ => (min_s, max_e),
    };
    if we <= ws {
        return Err("Computed measurement window is empty".into());
    }
    Ok(Window { start: ws, end: we })
}

async fn compute_window(
    bridge: &BridgeClient,
    track_filter: i64,
    item_index: Option<i64>,
    start: Option<f64>,
    end: Option<f64>,
    max_len: Option<f64>,
) -> Result<Window, String> {
    compute_window_inner(bridge, track_filter, item_index, start, end, max_len, false).await
}

/// `allow_no_items`: allow measuring bus/folder/FX-return tracks without direct media items
/// (routed audio via children/receives). Explicit start/end windows do not require item overlap.
async fn compute_window_inner(
    bridge: &BridgeClient,
    track_filter: i64,
    item_index: Option<i64>,
    start: Option<f64>,
    end: Option<f64>,
    max_len: Option<f64>,
    allow_no_items: bool,
) -> Result<Window, String> {
    finite_opt(start, "start_time")?;
    finite_opt(end, "end_time")?;
    if start.is_some() != end.is_some() {
        return Err("Give start_time and end_time together (or neither)".into());
    }
    if let (Some(s), Some(e)) = (start, end)
        && (s < 0.0 || e <= s)
    {
        return Err("end_time must be later than start_time and both >= 0".into());
    }
    if allow_no_items
        && item_index.is_none()
        && let (Some(s), Some(e0)) = (start, end)
    {
        let e = match max_len {
            Some(ml) if e0 - s > ml => s + ml,
            _ => e0,
        };
        if e <= s {
            return Err("Effective window after max_len cap is empty".into());
        }
        return Ok(Window { start: s, end: e });
    }
    let (items, truncated) = all_items_with_trunc(bridge, track_filter).await?;
    if allow_no_items && item_index.is_none() && items.is_empty() {
        let (g_items, g_trunc) = all_items_with_trunc(bridge, -1).await?;
        return choose_window_from_items(&g_items, None, None, None, max_len, g_trunc)
            .map_err(|_| "Bus/return target has no media items of its own and project item span is unavailable; pass explicit start_time and end_time".to_string());
    }
    choose_window_from_items(&items, item_index, start, end, max_len, truncated)
}

async fn render_master(
    bridge: &BridgeClient,
    s: f64,
    e: f64,
    dir: &TempDirGuard,
    exclude: Option<&[i64]>,
) -> Result<WavHolder, String> {
    let out_path = dir.join("master.wav");
    let res = bridge_call(
        bridge,
        "render.project",
        json!({
            "output_path": out_path, "start_time": s, "end_time": e,
            "tail_seconds": 0, "overwrite": true, "format_code": "evaw",
            "skip_postprocessing": true, "delay_seconds": 0,
            "exclude_track_indices": exclude,
        }),
        None,
        false,
        180,
    )
    .await?;
    let path = res
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or(&out_path)
        .to_string();
    let wav = audio_dsp::read_wav(&path)?;
    Ok(WavHolder(wav))
}

async fn render_stems(
    bridge: &BridgeClient,
    track_indices: &[i64],
    s: f64,
    e: f64,
    dir: &TempDirGuard,
    through_master: bool,
) -> Result<Value, String> {
    bridge_call(
        bridge,
        "render.stems",
        json!({
            "output_folder": dir.join(""),
            "track_indices": track_indices,
            "start_time": s, "end_time": e,
            "overwrite": true, "through_master": through_master,
            "skip_postprocessing": true, "format_code": "evaw",
            "name_pattern": "stem_$tracknumber"
        }),
        None,
        false,
        240,
    )
    .await
}

struct WavHolder(audio_dsp::WavData);

pub async fn measure_loudness(
    bridge: &BridgeClient,
    p: MeasureAudioParams,
) -> Result<Value, String> {
    measure_inner(bridge, p, false).await
}

pub async fn measure_spectrum(
    bridge: &BridgeClient,
    p: MeasureAudioParams,
) -> Result<Value, String> {
    let mut out = measure_inner(bridge, p, true).await?;
    if let Some(obj) = out.as_object_mut() {
        for k in [
            "integrated_lufs",
            "short_term_max_lufs",
            "momentary_max_lufs",
            "loudness_range_lu",
            "true_peak_dbtp",
            "samples_over_0dbfs",
        ] {
            obj.remove(k);
        }
    }
    Ok(out)
}

async fn measure_inner(
    bridge: &BridgeClient,
    p: MeasureAudioParams,
    want_spectrum: bool,
) -> Result<Value, String> {
    let dir = TempDirGuard::new("measure")?;
    let (ti, target_label, is_master) = if let Some(gi) = p.item_index {
        let it = bridge_call(
            bridge,
            "item.get_info",
            json!({"item_index": gi}),
            None,
            false,
            20,
        )
        .await?;
        let track_idx = it
            .get("track_index")
            .and_then(Value::as_i64)
            .ok_or("item.get_info did not return track_index")?;
        (track_idx, format!("item {gi}"), false)
    } else {
        let idx = p.track_index.unwrap_or(-1);
        if idx == -1 {
            (-1, "master".to_string(), true)
        } else if idx >= 0 {
            (idx, format!("track {idx}"), false)
        } else {
            return Err("track_index must be >= -1".into());
        }
    };

    let win = compute_window(bridge, ti, p.item_index, p.start_time, p.end_time, None).await?;
    let wav = if is_master {
        render_master(
            bridge,
            win.start,
            win.end,
            &dir,
            p.exclude_track_indices.as_deref(),
        )
        .await?
        .0
    } else {
        let res = render_stems(bridge, &[ti], win.start, win.end, &dir, false).await?;
        let stems = res
            .get("stems")
            .and_then(Value::as_array)
            .ok_or("render.stems returned no stems")?;
        let st = stems
            .iter()
            .find(|s| s.get("track_index").and_then(Value::as_i64) == Some(ti))
            .unwrap_or(&stems[0]);
        let file = st
            .get("file")
            .and_then(Value::as_str)
            .ok_or("Stem entry has no file")?;
        audio_dsp::read_wav(file)?
    };
    let mut out = if want_spectrum {
        let mut s = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
        if let Some(o) = s.as_object_mut() {
            o.insert(
                "sample_peak_dbfs".into(),
                audio_dsp::loudness(&wav.channels, wav.sample_rate)["sample_peak_dbfs"].clone(),
            );
        }
        s
    } else {
        audio_dsp::loudness(&wav.channels, wav.sample_rate)
    };
    if let Some(o) = out.as_object_mut() {
        o.insert("target".into(), json!(target_label));
        o.insert("track_index".into(), json!(if is_master { -1 } else { ti }));
        o.insert("start_time".into(), json!(win.start));
        o.insert("end_time".into(), json!(win.end));
    }
    if !want_spectrum
        && out.get("silent").and_then(Value::as_bool) == Some(true)
        && ti >= 0
        && let Some(extra) = lane_silence_warning_for_track(bridge, ti, win.start, win.end).await
        && let Some(o) = out.as_object_mut()
        && let Some(eo) = extra.as_object()
    {
        for (k, v) in eo {
            o.insert(k.clone(), v.clone());
        }
    }
    Ok(out)
}

pub async fn measure_tracks(
    bridge: &BridgeClient,
    p: MeasureTracksParams,
) -> Result<Value, String> {
    let spectrum = p.spectrum.unwrap_or(false);
    let (mut items_all, global_truncated) = all_items_with_trunc(bridge, -1).await?;
    let mut chosen: Vec<i64> = match &p.track_indices {
        Some(list) => {
            let mut v = Vec::new();
            for &i in list {
                if i < 0 {
                    return Err("track_indices entries must be >= 0".into());
                }
                if !v.contains(&i) {
                    v.push(i);
                }
            }
            if v.is_empty() {
                return Err("track_indices must be non-empty when given".into());
            }
            v
        }
        None => {
            let mut v: Vec<i64> = items_all
                .iter()
                .filter_map(|it| it.get("track_index").and_then(Value::as_i64))
                .collect();
            v.sort_unstable();
            v.dedup();
            if global_truncated {
                return Err("Project exceeds 2000 items; pass track_indices explicitly to measure_tracks so tracks beyond the global item cap are not omitted".into());
            }
            if v.is_empty() {
                return Err("Project has no tracks with items to measure".into());
            }
            v
        }
    };
    chosen.sort_unstable();
    if global_truncated && !chosen.is_empty() {
        let mut combined = Vec::new();
        for &ti in &chosen {
            combined.extend(all_items(bridge, ti).await.unwrap_or_default());
        }
        items_all = combined;
    }

    let win = if global_truncated && p.start_time.is_none() {
        compute_window_from_slices(&items_all)?
    } else {
        compute_window_inner(
            bridge,
            -1,
            None,
            p.start_time,
            p.end_time,
            None,
            p.track_indices.is_some(),
        )
        .await?
    };
    let mut active = Vec::new();
    let mut silent_entries = Vec::new();
    for &ti in &chosen {
        let has_overlap = items_all.iter().any(|it| {
            it.get("track_index").and_then(Value::as_i64) == Some(ti)
                && item_span(it)
                    .map(|(a, b)| b > win.start && a < win.end)
                    .unwrap_or(false)
        });
        if has_overlap || p.track_indices.is_some() {
            active.push(ti);
        } else {
            silent_entries.push(json!({
                "track_index": ti, "name": "", "silent": true,
                "note": "No items on this track in the measurement range."
            }));
        }
    }

    let dir = TempDirGuard::new("mtracks")?;
    let mut out_tracks: Vec<Value> = Vec::new();
    if !active.is_empty() {
        let res = render_stems(bridge, &active, win.start, win.end, &dir, false).await?;
        let stems = res
            .get("stems")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for &ti in &active {
            if let Some(st) = stems
                .iter()
                .find(|s| s.get("track_index").and_then(Value::as_i64) == Some(ti))
            {
                let file = st.get("file").and_then(Value::as_str).unwrap_or("");
                let wav = audio_dsp::read_wav(file)?;
                let mut entry = audio_dsp::loudness(&wav.channels, wav.sample_rate);
                if spectrum {
                    let sp = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
                    if let Some(obj) = entry.as_object_mut() {
                        for k in [
                            "rms_dbfs",
                            "bands",
                            "centroid_hz",
                            "tilt_db_per_octave",
                            "low_correlation",
                            "correlation",
                            "side_to_mid_db",
                            "balance_db",
                        ] {
                            if let Some(v) = sp.get(k) {
                                obj.insert(k.to_string(), v.clone());
                            }
                        }
                    }
                }
                if let Some(o) = entry.as_object_mut() {
                    o.remove("ok");
                    o.remove("method");
                    o.insert("track_index".into(), json!(ti));
                    o.insert(
                        "name".into(),
                        st.get("track_name").cloned().unwrap_or(json!("")),
                    );
                }
                if entry.get("silent").and_then(Value::as_bool) == Some(true)
                    && let Some(extra) =
                        lane_silence_warning_for_track(bridge, ti, win.start, win.end).await
                    && let Some(o) = entry.as_object_mut()
                    && let Some(eo) = extra.as_object()
                {
                    for (k, v) in eo {
                        o.insert(k.clone(), v.clone());
                    }
                }
                out_tracks.push(entry);
            }
        }
    }
    out_tracks.extend(silent_entries);
    out_tracks.sort_by_key(|t| t.get("track_index").and_then(Value::as_i64).unwrap_or(0));
    Ok(json!({
        "ok": true, "tracks": out_tracks, "track_count": out_tracks.len(),
        "start_time": win.start, "end_time": win.end,
    }))
}

fn band_db_at(spec: &Value, hz: f64) -> f64 {
    spec.get("bands")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|b| {
            b.get("hz")
                .and_then(Value::as_f64)
                .map(|h| (h - hz).abs() < 1e-6)
                .unwrap_or(false)
        })
        .and_then(|b| b.get("dbfs").and_then(Value::as_f64))
        .unwrap_or(-120.0)
}

fn spectrum_summary_extras(spec: &Value) -> Value {
    let low = [31.5, 63.0, 125.0, 250.0]
        .iter()
        .map(|&hz| band_db_at(spec, hz))
        .fold(-120.0, f64::max);
    let mid = [500.0, 1000.0, 2000.0, 4000.0]
        .iter()
        .map(|&hz| band_db_at(spec, hz))
        .fold(-120.0, f64::max);
    let air = band_db_at(spec, 8000.0).max(band_db_at(spec, 16000.0));
    json!({
        "low_band_max_dbfs": low,
        "mid_band_max_dbfs": mid,
        "high_band_max_dbfs": air,
    })
}

pub async fn analyze_track(bridge: &BridgeClient, p: AnalyzeTrackParams) -> Result<Value, String> {
    let (ti, tname) = resolve_track(bridge, p.track.as_deref(), p.track_index).await?;
    let seconds = p.seconds.unwrap_or(10.0).clamp(1.0, 60.0);
    let end_time = p.start_time.map(|s| s + seconds);
    let win = compute_window(bridge, ti, None, p.start_time, end_time, Some(seconds)).await?;
    let dir = TempDirGuard::new("analyze")?;
    let res = render_stems(bridge, &[ti], win.start, win.end, &dir, false).await?;
    let stems = res
        .get("stems")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let file = stems
        .iter()
        .find_map(|s| s.get("file").and_then(Value::as_str))
        .ok_or("Stem render returned no file")?;
    let wav = audio_dsp::read_wav(file)?;
    let l = audio_dsp::loudness(&wav.channels, wav.sample_rate);
    let sp = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
    let rms_db = sp.get("rms_dbfs").and_then(Value::as_f64).unwrap_or(-120.0);
    let peak_db = l
        .get("sample_peak_dbfs")
        .and_then(Value::as_f64)
        .unwrap_or(-120.0);
    let lra = l
        .get("loudness_range_lu")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let centroid = sp.get("centroid_hz").and_then(Value::as_f64).unwrap_or(0.0);
    let crest = peak_db - rms_db;
    let harm = audio_dsp::analyze_harmonics(&wav.channels, wav.sample_rate);
    let corr_time = audio_dsp::correlation_over_time(&wav.channels, wav.sample_rate);
    let resonances = audio_dsp::detect_resonances(&wav.channels, wav.sample_rate, 6);
    let zones = sp.get("perceptual_zones").cloned().unwrap_or(json!({}));
    let recs = mix_recommendations(&l, &sp, &resonances, &zones);

    Ok(json!({
        "ok": true, "engine": "rust_native_dsp",
        "track_index": ti, "track_name": tname,
        "window": {"start": win.start, "end": win.end, "seconds": win.end - win.start},
        "loudness": l, "spectrum": sp,
        "perceptual_zones": zones,
        "resonances": resonances,
        "dynamics": {"crest_factor_db": (crest * 10.0).round() / 10.0, "loudness_range_lu": lra},
        "tonal_indicators": tonal_block(&sp, &harm),
        "harmonics": harm,
        "stereo_phase_over_time": corr_time,
        "musical_key": audio_dsp::detect_key(&wav.channels, wav.sample_rate),
        "recommendations": recs,
        "note": "Native Rust BS.1770 LUFS and FFT spectrum analysis of an isolated track render (no external processes). tonal_indicators includes real pitch/harmonic estimates alongside legacy band peaks.",
        "centroid_hz": centroid,
    }))
}

fn tonal_block(sp: &Value, harm: &Value) -> Value {
    let mut tonal = spectrum_summary_extras(sp);
    if let Some(obj) = tonal.as_object_mut()
        && let Some(ho) = harm.as_object()
    {
        for k in [
            "voiced",
            "f0_hz",
            "note",
            "harmonics_rel_db",
            "harmonics_to_noise_db",
        ] {
            if let Some(v) = ho.get(k) {
                obj.insert(k.to_string(), v.clone());
            }
        }
        obj.insert("field_guide".into(), json!(
            "f0_hz, note, harmonics_rel_db (H1..H8 in dB relative to H1) and harmonics_to_noise_db describe pitch & overtones; low/mid/high_band_max_dbfs are legacy peak octave-band levels."
        ));
    }
    tonal
}

fn zone_share(zones: &Value, key: &str) -> f64 {
    zones
        .get(key)
        .and_then(|z| z.get("share_pct"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

fn mix_recommendations(l: &Value, sp: &Value, resonances: &Value, zones: &Value) -> Vec<String> {
    let sub = band_db_at(sp, 31.5).max(band_db_at(sp, 63.0));
    let mid = band_db_at(sp, 250.0)
        .max(band_db_at(sp, 500.0))
        .max(band_db_at(sp, 1000.0));
    let peak_db = l
        .get("sample_peak_dbfs")
        .and_then(Value::as_f64)
        .unwrap_or(-120.0);
    let lufs = l
        .get("integrated_lufs")
        .and_then(Value::as_f64)
        .unwrap_or(-70.0);
    let lra = l
        .get("loudness_range_lu")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let corr = sp.get("correlation").and_then(Value::as_f64).unwrap_or(1.0);
    let low_corr = sp
        .get("low_correlation")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    let flat_top = l
        .get("flat_top_ratio")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let sub_share = zone_share(zones, "sub");
    let low_mid_share = zone_share(zones, "low_mid");
    let mid_share = zone_share(zones, "mid");
    let presence_share = zone_share(zones, "presence");
    let air_share = zone_share(zones, "air");

    let mut recs: Vec<String> = Vec::new();
    if sub > mid + 6.0 || (sub_share > 45.0 && low_mid_share < 15.0) {
        recs.push("Low end dominates the mix balance; check sub/bass level or apply a gentle high-pass filter on non-bass tracks.".into());
    }
    if low_mid_share > mid_share + 8.0 && low_mid_share > 25.0 {
        recs.push(format!(
            "Low-mid mud risk: 120-400 Hz zone holds {:.1}% of energy vs {:.1}% in 400 Hz-2 kHz. Try a wide cut around 200-300 Hz (-2 to -4 dB, ~1-1.5 octaves wide).",
            low_mid_share, mid_share
        ));
    }
    if presence_share > mid_share * 0.8 && presence_share > 22.0 {
        recs.push(format!(
            "Harshness / presence excess: 2-5 kHz zone holds {:.1}% of energy. Check 2.5-5 kHz bite on leads/drums with a narrow cut (-1.5 to -3 dB).",
            presence_share
        ));
    }
    if air_share < 2.0 && mid_share > 20.0 && lufs > -30.0 {
        recs.push(format!(
            "Air band (5-20 kHz) is very quiet ({:.1}% share): if the mix sounds dark, consider a gentle high shelf +1 to +2.5 dB around 8-10 kHz and compare with reference.",
            air_share
        ));
    }
    if low_corr < 0.95 {
        recs.push(format!(
            "Bass mono-safety check: stereo correlation below 150 Hz is {:.2} (< 0.95). Mono-check sub/bass layers and keep low-end below ~120 Hz mono or polarity-aligned.",
            low_corr
        ));
    }
    if let Some(top) = resonances.as_array().and_then(|a| a.first())
        && let (Some(f_hz), Some(ex_db)) = (
            top.get("freq_hz").and_then(Value::as_f64),
            top.get("excess_db").and_then(Value::as_f64),
        )
        && ex_db >= 6.0
    {
        let q = top
            .get("estimated_q")
            .and_then(Value::as_f64)
            .unwrap_or(4.0);
        let bw_oct = (2.0 / std::f64::consts::LN_2)
            * ((1.0 / (2.0 * q)) + ((1.0 / (2.0 * q)).powi(2) + 1.0).sqrt()).ln();
        recs.push(format!(
            "Narrow resonance candidate: {:.0} Hz stands +{:.1} dB above local spectrum median (Q≈{:.1}). Consider a notch/band cut around {:.0} Hz (-{:.1} dB, ~{:.2} octaves BW).",
            f_hz, ex_db, q, f_hz, (ex_db * 0.4).clamp(1.5, 6.0), bw_oct.clamp(0.15, 2.0)
        ));
    }
    if peak_db > -0.5 {
        recs.push(
            "Sample peak is very close to or above 0 dBFS; check headroom before limiting.".into(),
        );
    }
    if flat_top > 0.35 && peak_db < -0.5 {
        recs.push(format!(
            "Waveform peaks look flat-topped ({:.1}% of samples within 0.1 dB of peak at {:.1} dBFS) without exceeding 0 dBFS — typical of a brickwall limiter ceiling or clipping downstream.",
            flat_top * 100.0, peak_db
        ));
    }
    if corr < 0.3 {
        recs.push("Overall stereo correlation is low; check phase or excessive stereo widening on mono-relevant sources.".into());
    }
    if lra > 18.0 {
        recs.push("Loudness range is wide (>18 LU) over this window; consider bus compression if consistent loudness is needed.".into());
    }
    if lufs > -9.0 {
        recs.push("Integrated loudness in this window is very hot (> -9 LUFS).".into());
    }
    if recs.is_empty() {
        recs.push("Loudness, dynamics, stereo phase and 5-zone spectral balance are within standard mix thresholds; for finer EQ targeting compare directly against a reference with compare_to_reference.".into());
    }
    recs
}

fn analyze_wav_all(wav: &audio_dsp::WavData, resolution: &str) -> Value {
    let l = audio_dsp::loudness(&wav.channels, wav.sample_rate);
    let sp = audio_dsp::spectrum_with_resolution(&wav.channels, wav.sample_rate, resolution);
    let harm = audio_dsp::analyze_harmonics(&wav.channels, wav.sample_rate);
    let corr_time = audio_dsp::correlation_over_time(&wav.channels, wav.sample_rate);
    let resonances = audio_dsp::detect_resonances(&wav.channels, wav.sample_rate, 8);
    let zones = sp.get("perceptual_zones").cloned().unwrap_or(json!({}));
    let recs = mix_recommendations(&l, &sp, &resonances, &zones);
    let key = audio_dsp::detect_key(&wav.channels, wav.sample_rate);
    let rms_db = sp.get("rms_dbfs").and_then(Value::as_f64).unwrap_or(-120.0);
    let peak_db = l
        .get("sample_peak_dbfs")
        .and_then(Value::as_f64)
        .unwrap_or(-120.0);
    json!({
        "ok": true, "engine": "rust_native_dsp",
        "loudness": l, "spectrum": sp,
        "perceptual_zones": zones,
        "resonances": resonances,
        "dynamics": {"crest_factor_db": ((peak_db - rms_db) * 10.0).round() / 10.0, "loudness_range_lu": l["loudness_range_lu"]},
        "tonal_indicators": tonal_block(&sp, &harm),
        "harmonics": harm,
        "stereo_phase_over_time": corr_time,
        "musical_key": key,
        "recommendations": recs,
    })
}

fn validate_resolution(res: Option<&str>) -> Result<String, String> {
    let r = res.unwrap_or("1/1");
    if !matches!(r, "1/1" | "1/3" | "1/6") {
        return Err("resolution must be '1/1', '1/3' or '1/6'".into());
    }
    Ok(r.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FragmentInputNamed {
    /// Fragment label (default "fragment_<index>"). Used for group base name in group_median mode.
    #[serde(default)]
    pub name: Option<String>,
    /// Explicit group name for reference="group_median" (default derived by stripping trailing digits/separators from name, e.g. "ch1"/"ch2" -> "ch").
    #[serde(default)]
    pub group: Option<String>,
    /// Fragment start in seconds on the A/project timeline (or B base timeline before offset_b_s).
    pub start: f64,
    /// Fragment end in seconds (must be > start).
    pub end: f64,
    /// Optional override of window start in file A (use with end_a to compare different A timeline positions).
    #[serde(default)]
    pub start_a: Option<f64>,
    /// Optional override of window end in file A.
    #[serde(default)]
    pub end_a: Option<f64>,
    /// Optional override of window start in file B (default start + offset_b_s).
    #[serde(default)]
    pub start_b: Option<f64>,
    /// Optional override of window end in file B (default end + offset_b_s).
    #[serde(default)]
    pub end_b: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum FragmentInputSpec {
    Named(FragmentInputNamed),
    /// Compact [start, end] pair; auto label "fragment_<index>".
    Pair(Vec<f64>),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FragmentThresholds {
    /// Max allowed |raw RMS B-A delta| in dB per fragment (default 1.5).
    #[serde(default)]
    pub rms_delta_db: Option<f64>,
    /// Threshold for band flags (default 3.0): band_delta uses raw_delta_db, flags_tonal uses normalized delta_db (at this same value); only bands within 40 dB of fragment RMS and >=0.05% power share are considered.
    #[serde(default)]
    pub band_raw_delta_db: Option<f64>,
    /// Minimum Pearson correlation of short-term dB RMS envelopes (default 0.85).
    #[serde(default)]
    pub env_corr_min: Option<f64>,
    /// Minimum linear-power cosine similarity of octave-band spectra (default 0.98).
    #[serde(default)]
    pub spec_cos_min: Option<f64>,
    /// Max allowed |lag_drift_ms| (first vs last third cross-correlation lag drift, flags clock_drift; default 2.0 ms, checked when fragment >= 1.5s and signals non-silent).
    #[serde(default)]
    pub clock_drift_max_ms: Option<f64>,
    /// Optional minimum per-fragment B L/R windowed correlation (flags phase_issue when below, e.g. -0.5; default disabled).
    #[serde(default)]
    pub min_lr_corr: Option<f64>,
    /// Optional max allowed sample discontinuities per fragment (flags clicks when exceeded; default disabled, clicks always reported).
    #[serde(default)]
    pub clicks_max: Option<usize>,
    /// Optional max allowed crest-factor drop B-A in dB (flags dynamics_squashed when b - a < -value, e.g. 2.0; default disabled).
    #[serde(default)]
    pub crest_drop_db: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CompareAudioFilesParams {
    /// Path to audio file A (WAV/FLAC/MP3/OGG) on disk. Read directly in Rust without touching REAPER. Optional only when reference="group_median".
    #[serde(default)]
    pub path_a: String,
    /// Path to audio file B (WAV/FLAC/MP3/OGG) on disk.
    pub path_b: String,
    /// Optional window start offset in seconds from the beginning of file A (file-local, default 0).
    #[serde(default)]
    pub start_time_a: Option<f64>,
    /// Optional window end offset in seconds from the beginning of file A (> start_time_a, default EOF).
    #[serde(default)]
    pub end_time_a: Option<f64>,
    /// Optional window start offset in seconds from the beginning of file B (file-local, default 0).
    #[serde(default)]
    pub start_time_b: Option<f64>,
    /// Optional window end offset in seconds from the beginning of file B (> start_time_b, default EOF).
    #[serde(default)]
    pub end_time_b: Option<f64>,
    /// Level normalization applied to tonal deltas (5 zones and octave bands): "lufs" (integrated LUFS matched, default), "power" (broadband RMS dB matched) or "none" (raw dB levels). Loudness/dynamics table always reports un-normalized levels and deltas.
    #[serde(default)]
    pub normalize: Option<String>,
    /// Octave band array resolution: "1/3" (31 bands, default) or "1/1" (10 octave bands). Every entry carries center_hz.
    #[serde(default)]
    pub resolution: Option<String>,
    /// Batch mode: list of fragments {name?, group?, start, end, start_a?, end_a?, start_b?, end_b?} or [start, end] pairs. Returns one combined batch response with per-fragment metrics + summary. Default timeline alignment compares B[start+offset_b_s] with A[start] at the same timeline seconds.
    #[serde(default)]
    pub fragments: Option<Vec<FragmentInputSpec>>,
    /// Batch mode: derive fragments from REAPER project markers/regions via the bridge (marker.get_all, read-only). Uses regions when regions exist, else sorted point markers with final fragment ending at max(last marker pos, project length). Requires live bridge; never dirties project.
    #[serde(default)]
    pub from_project_markers: Option<bool>,
    /// Minimum fragment duration in seconds for from_project_markers fragments (default 0.5; shorter fragments are dropped).
    #[serde(default)]
    pub marker_min_duration_s: Option<f64>,
    /// Batch mode fallback: fixed window length in seconds scanned over the whole file B (or start_time_b..end_time_b) when neither fragments nor from_project_markers are given.
    #[serde(default)]
    pub window_s: Option<f64>,
    /// Hop in seconds for window_s grid (default = window_s, i.e. non-overlapping windows).
    #[serde(default)]
    pub hop_s: Option<f64>,
    /// Compare B against A strictly at timeline positions (default false for lag alignment = strict timeline). When true, measures per-fragment cross-correlation lag_ms (positive = B delayed relative to A window start; matching B time = A time + offset_b_s + lag) and computes env_corr/wave_corr on lag-aligned overlap while band/LUFS deltas stay on unshifted windows.
    #[serde(default)]
    pub align_lag: Option<bool>,
    /// Max absolute lag searched by FFT cross-correlation in milliseconds when align_lag=true (default 2000, 10..10000).
    #[serde(default)]
    pub max_lag_ms: Option<f64>,
    /// Short-term RMS envelope window in milliseconds for env_corr in dB domain (default 50, 5..1000).
    #[serde(default)]
    pub env_window_ms: Option<f64>,
    /// A 1s-window RMS dBFS above which A is considered active for dropout detection (default -35.0).
    #[serde(default)]
    pub dropout_ref_min_rms_dbfs: Option<f64>,
    /// B is flagged as dropout when B RMS drops below A RMS by more than this dB in a 1s window (default 18.0).
    #[serde(default)]
    pub dropout_diff_db: Option<f64>,
    /// Optional absolute B RMS dBFS floor below which B is considered dropped out (when A is active above dropout_ref_min_rms_dbfs), in addition to dropout_diff_db.
    #[serde(default)]
    pub dropout_threshold_dbfs: Option<f64>,
    /// Pass/fail thresholds per fragment (all optional with defaults).
    #[serde(default)]
    pub thresholds: Option<FragmentThresholds>,
    /// Comparison reference: "file" (default, compares B to path_a) or "group_median" (compares each fragment to the median metrics of its group across B alone; path_a optional; detects inconsistent verses/choruses).
    #[serde(default)]
    pub reference: Option<String>,
    /// Global time offset in seconds of B relative to A: fragment [start, end] maps to B [start+offset_b_s, end+offset_b_s] unless fragment overrides start_b/end_b (default 0).
    #[serde(default)]
    pub offset_b_s: Option<f64>,
    /// Include full octave_bands array per fragment (or omit in single-window mode; default true unless compact=true). worst_bands and band flags are computed from all eligible bands (within 40 dB of fragment RMS, >=0.05% power share) regardless of this flag.
    #[serde(default)]
    pub include_octave_bands: Option<bool>,
    /// Include 8 mastering stereo_bands array in each fragment entry (default false for fragments to keep payload compact; stereo_overall is always included in non-compact mode).
    #[serde(default)]
    pub include_stereo_bands: Option<bool>,
    /// Compact output: in batch mode uses compact fragment entries (omits full octave_bands/stereo_bands arrays unless explicitly re-enabled); in single-window mode omits octave_bands/stereo_bands (keeps loudness_and_dynamics, perceptual_zones, stereo_overall). Default false.
    #[serde(default)]
    pub compact: Option<bool>,
    /// Write a native-Rust 3-panel PNG (A/B spectra + band raw_delta bars, short-term RMS curves with dropout/click markers, per-fragment RMS delta bars). Works in BOTH batch mode and single-window mode. Does not dirty REAPER project.
    #[serde(default)]
    pub output_plot_path: Option<String>,
    /// Write a native-Rust 3-row stacked spectrogram PNG (A, B log-frequency on shared color scale, B-A dB diverging difference map with fragment boundaries and flagged-section markers). Works in BOTH batch mode and single-window mode.
    #[serde(default)]
    pub output_spectrogram_plot_path: Option<String>,
    /// Write the FULL (non-compacted) batch JSON report to this path on disk while returning the compact/partial view in the MCP response.
    #[serde(default)]
    pub output_report_json_path: Option<String>,
    /// Diff-only slim view: per-zone bands keep only delta_db/raw_delta_db and loudness_and_dynamics pairs keep only delta (drops a_dbfs/b_dbfs/share_pct/range_hz and a/b values).
    #[serde(default)]
    pub diff_only: Option<bool>,
    /// Explicit allowlist of field keys to keep in each perceptual zone / octave band / stereo band entry (e.g. ["range_hz","raw_delta_db"]).
    #[serde(default)]
    pub band_fields: Option<Vec<String>>,
    /// Allowlist filter for loudness_and_dynamics metric keys (e.g. ["lufs_i","true_peak_db"]) and fragment top-level metric keys.
    #[serde(default)]
    pub metrics: Option<Vec<String>>,
    /// Band layout: "object" (default, maps by band/zone name) or "array" (columnar rows array accompanied by zones_fields and perceptual_zones_order).
    #[serde(default)]
    pub bands: Option<String>,
}

impl CompareAudioFilesParams {
    pub fn is_batch_mode(&self) -> bool {
        self.fragments.is_some()
            || self.from_project_markers.unwrap_or(false)
            || self.window_s.is_some()
            || self.reference.as_deref() == Some("group_median")
    }
}

fn wav_duration_secs(wav: &audio_dsp::WavData) -> f64 {
    wav.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / wav.sample_rate.max(1) as f64
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn build_source_window_for_mastering(meta: &Value, wav: &audio_dsp::WavData) -> Value {
    let dur = wav_duration_secs(wav);
    let start = meta.get("start_time").and_then(Value::as_f64).unwrap_or(0.0);
    if meta.get("source").and_then(Value::as_str) == Some("file") {
        json!({
            "start_seconds_in_file": round2(start),
            "end_seconds_in_file": round2(start + dur),
            "duration_seconds": round2(dur),
            "time_basis": "seconds from beginning of audio file",
        })
    } else {
        let end = meta
            .get("end_time")
            .and_then(Value::as_f64)
            .unwrap_or(start + dur);
        json!({
            "start_seconds_in_project": round2(start),
            "end_seconds_in_project": round2(end),
            "duration_seconds": round2(dur),
            "time_basis": "seconds on REAPER project timeline (isolated render)",
        })
    }
}

fn attach_source_window_and_loudest_offsets(out: &mut Value, meta: &Value, wav: &audio_dsp::WavData) {
    let sw = build_source_window_for_mastering(meta, wav);
    let slice_start = sw
        .get("start_seconds_in_file")
        .or_else(|| sw.get("start_seconds_in_project"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let is_file = meta.get("source").and_then(Value::as_str) == Some("file");
    if let Some(obj) = out.as_object_mut() {
        obj.insert("source_window".into(), sw);
        for key in ["loudest_3s_window", "loudest_10s_window", "loudest_30s_window"] {
            if let Some(w) = obj.get_mut(key).and_then(Value::as_object_mut)
                && w.get("start_seconds").and_then(Value::as_f64).is_some()
            {
                let rel = w.get("start_seconds").and_then(Value::as_f64).unwrap_or(0.0);
                let abs_s = slice_start + rel;
                w.insert("window_start_in_source_seconds".into(), json!(round2(abs_s)));
                if is_file {
                    w.insert("offset_in_file_seconds".into(), json!(round2(abs_s)));
                } else {
                    w.insert("offset_in_project_seconds".into(), json!(round2(abs_s)));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum TuneMultiParamSelector {
    Index(i64),
    Name(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FxTuneMultiParamSpec {
    /// FX chain index on target track (0-based).
    pub fx_index: i64,
    /// Parameter index (integer) or parameter name / substring (string).
    pub param: TuneMultiParamSelector,
    /// Lower bound of normalized parameter search range 0..1 (default 0.0).
    #[serde(default)]
    pub min_norm: Option<f64>,
    /// Upper bound of normalized parameter search range 0..1 (default 1.0).
    #[serde(default)]
    pub max_norm: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FxTuneMultiTargetSpec {
    /// Metric: lufs_i, lufs_s_max, lra, true_peak, peak_db, rms_db, band_db (with freq_hz), band_side_mid or band_correlation (with band_name from mastering_8: sub, bass, low_mid, mid, upper_mid, presence, brilliance, air).
    pub metric: String,
    /// Center frequency hint in Hz for metric="band_db".
    #[serde(default)]
    pub freq_hz: Option<f64>,
    /// Band name for band_side_mid / band_correlation.
    #[serde(default)]
    pub band_name: Option<String>,
    /// Target metric value.
    pub value: f64,
    /// Relative importance weight >= 0 (default 1.0; scales squared error).
    #[serde(default)]
    pub weight: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FxTuneMultiConstraintSpec {
    /// Metric name (same set as targets; band_correlation / min_band_correlation supported with band_name).
    pub metric: String,
    /// Frequency in hertz (Hz, > 0, e.g. 100.0 for low band, 12000.0 for air band).
    #[serde(default)]
    pub freq_hz: Option<f64>,
    /// Equalizer band label or target band name to select (e.g. "low_shelf", "high_mid").
    #[serde(default)]
    pub band_name: Option<String>,
    /// Minimum allowed metric value (give min and/or max).
    #[serde(default)]
    pub min: Option<f64>,
    /// Maximum allowed metric value (e.g. true_peak max -1.0).
    #[serde(default)]
    pub max: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FxTuneMultiParams {
    /// Target track index (0-based) or -1 for master (default -1).
    #[serde(default = "default_master_track_index")]
    pub track_index: i64,
    /// Parameters to tune (1..8 distinct FX+param pairs).
    pub params: Vec<FxTuneMultiParamSpec>,
    /// Metric targets to fit (1..20).
    pub targets: Vec<FxTuneMultiTargetSpec>,
    /// Optional hard constraints (penalized during search and reported per constraint at best point).
    #[serde(default)]
    pub constraints: Option<Vec<FxTuneMultiConstraintSpec>>,
    /// Window start in project seconds (give with end_time, else auto window with `seconds`).
    #[serde(default)]
    pub start_time: Option<f64>,
    /// Window end in project seconds.
    #[serde(default)]
    pub end_time: Option<f64>,
    /// Window length in seconds when start/end omitted (default 10, clamped 1..60).
    #[serde(default)]
    pub seconds: Option<f64>,
    /// Strict maximum number of isolated audio renders including baseline and Jacobian probes (default 16, min 1+params count, max 120). Parameter writes and host readbacks do not consume audio render budget.
    #[serde(default)]
    pub max_renders: Option<i64>,
    /// Normalized probe step size for Jacobian estimation and max per-step bound (default 0.1, range 0.01..0.4).
    #[serde(default)]
    pub step_norm: Option<f64>,
    /// When true (default) writes and host-readback verifies the best found parameter vector at the end; when false restores the original parameter values.
    #[serde(default)]
    pub restore_best: Option<bool>,
    /// Resolve parameters and window and return planned render budget without rendering or writing any parameter.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

fn default_master_track_index() -> i64 {
    -1
}

#[derive(Debug, Clone)]
struct ResolvedMultiParam {
    fx_index: i64,
    param_index: i64,
    name: String,
    initial_norm: f64,
    min_norm: f64,
    max_norm: f64,
}

#[derive(Debug, Clone)]
struct MultiMetricRef {
    metric: String,
    freq_hz: Option<f64>,
    band_name: Option<String>,
}

fn tune_multi_metrics_from_wav(wav: &audio_dsp::WavData) -> Value {
    let l = audio_dsp::loudness(&wav.channels, wav.sample_rate);
    let sp = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
    let bands8 = mastering_dsp::resolve_bands(Some("mastering_8"), None, None, wav.sample_rate)
        .unwrap_or_default();
    let st = mastering_dsp::stereo_analysis(&wav.channels, wav.sample_rate, &bands8, Some(60.0));
    let stereo_bands: Vec<Value> = st["bands"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| {
            json!({
                "name": b["name"], "side_to_mid_db": b["side_to_mid_db"], "correlation": b["correlation"],
            })
        })
        .collect();
    json!({
        "lufs_i": l["integrated_lufs"],
        "lufs_s_max": l["short_term_max_lufs"],
        "lra": l["loudness_range_lu"],
        "true_peak": l["true_peak_dbtp"],
        "peak_db": l["sample_peak_dbfs"],
        "rms_db": sp["rms_dbfs"],
        "bands": sp["bands"],
        "stereo_bands": stereo_bands,
    })
}

fn tune_multi_metric_value(
    metrics: &Value,
    metric: &str,
    freq_hz: Option<f64>,
    band_name: Option<&str>,
) -> Result<f64, String> {
    match metric {
        "lufs_i" | "lufs_s_max" | "lra" | "true_peak" | "peak_db" | "rms_db" => metrics
            .get(metric)
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("Metric {metric} missing from measurement")),
        "band_db" => {
            let target_hz = freq_hz.ok_or("band_db metric requires freq_hz")?;
            metrics
                .get("bands")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .min_by(|a, b| {
                    let fa = a["center_hz"].as_f64().unwrap_or(0.0);
                    let fb = b["center_hz"].as_f64().unwrap_or(0.0);
                    (fa - target_hz)
                        .abs()
                        .partial_cmp(&(fb - target_hz).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .and_then(|b| b["dbfs"].as_f64())
                .ok_or_else(|| format!("No octave band found near {target_hz} Hz"))
        }
        "band_side_mid" | "band_correlation" | "min_band_correlation" => {
            let name = band_name.ok_or_else(|| {
                format!("{metric} metric requires band_name (mastering_8 band name)")
            })?;
            let found = metrics
                .get("stereo_bands")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|b| b["name"].as_str() == Some(name));
            match found {
                Some(b) => {
                    let key = if metric == "band_side_mid" {
                        "side_to_mid_db"
                    } else {
                        "correlation"
                    };
                    b.get(key).and_then(Value::as_f64).ok_or_else(|| {
                        format!("Band '{name}' missing {key} in stereo measurement")
                    })
                }
                None => Err(format!(
                    "Unknown band_name '{name}': use one of sub, bass, low_mid, mid, upper_mid, presence, brilliance, air"
                )),
            }
        }
        other => Err(format!(
            "Unsupported metric '{other}' (use lufs_i, lufs_s_max, lra, true_peak, peak_db, rms_db, band_db, band_side_mid, band_correlation)"
        )),
    }
}

fn multi_measure_vector(
    metrics: &Value,
    target_refs: &[MultiMetricRef],
    constraint_refs: &[MultiMetricRef],
) -> Result<Vec<f64>, String> {
    let mut out = Vec::with_capacity(target_refs.len() + constraint_refs.len());
    for r in target_refs.iter().chain(constraint_refs.iter()) {
        out.push(tune_multi_metric_value(
            metrics,
            &r.metric,
            r.freq_hz,
            r.band_name.as_deref(),
        )?);
    }
    Ok(out)
}

fn multi_residuals(
    y: &[f64],
    target_values: &[f64],
    target_weights: &[f64],
    constraints: &[FxTuneMultiConstraintSpec],
    penalty_w: f64,
) -> Vec<f64> {
    let mut res = Vec::with_capacity(y.len());
    for i in 0..target_values.len() {
        res.push(target_weights[i] * (y[i] - target_values[i]));
    }
    for (k, c) in constraints.iter().enumerate() {
        let val = y[target_values.len() + k];
        let mut violation = 0.0_f64;
        if let Some(lo) = c.min
            && val < lo
        {
            violation = val - lo;
        }
        if let Some(hi) = c.max
            && val > hi
        {
            violation = val - hi;
        }
        res.push(penalty_w * violation);
    }
    res
}

fn multi_score(res: &[f64]) -> f64 {
    res.iter().map(|r| r * r).sum()
}

#[allow(clippy::needless_range_loop)]
fn solve_linear_system(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    if a.len() != n || a.iter().any(|row| row.len() != n) {
        return None;
    }
    for col in 0..n {
        let mut pivot = col;
        for row in (col + 1)..n {
            if a[row][col].abs() > a[pivot][col].abs() {
                pivot = row;
            }
        }
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        let diag = a[col][col];
        for j in col..n {
            a[col][j] /= diag;
        }
        b[col] /= diag;
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            if factor == 0.0 {
                continue;
            }
            for j in col..n {
                a[row][j] -= factor * a[col][j];
            }
            b[row] -= factor * b[col];
        }
    }
    Some(b)
}

fn tune_multi_lm_step(
    jac: &[Vec<f64>],
    residuals: &[f64],
    damping: f64,
    max_dx: f64,
) -> Vec<f64> {
    let m = residuals.len();
    let n = jac.first().map(|r| r.len()).unwrap_or(0);
    if n == 0 || jac.len() != m {
        return vec![0.0; n];
    }
    let mut ata = vec![vec![0.0; n]; n];
    let mut atb = vec![0.0; n];
    for row in 0..m {
        for i in 0..n {
            let ji = jac[row][i];
            atb[i] += ji * residuals[row];
            for k in 0..n {
                ata[i][k] += ji * jac[row][k];
            }
        }
    }
    for i in 0..n {
        ata[i][i] += damping * (1.0 + ata[i][i]);
        atb[i] = -atb[i];
    }
    match solve_linear_system(ata, atb) {
        Some(dx) => dx.into_iter().map(|v| v.clamp(-max_dx, max_dx)).collect(),
        None => vec![0.0; n],
    }
}

async fn write_multi_params(
    bridge: &BridgeClient,
    ti: i64,
    resolved: &[ResolvedMultiParam],
    xs: &[f64],
) -> Result<Vec<Value>, String> {
    let mut out = Vec::with_capacity(resolved.len());
    for (r, &x) in resolved.iter().zip(xs.iter()) {
        let resp = bridge_call(
            bridge,
            "fx.set_param",
            json!({
                "track_index": ti, "fx_index": r.fx_index,
                "param": r.param_index, "normalized_value": x.clamp(0.0, 1.0),
            }),
            Some("MCP: fx_tune_multi"),
            false,
            30,
        )
        .await?;
        out.push(resp);
    }
    Ok(out)
}

async fn eval_multi_render(
    bridge: &BridgeClient,
    ti: i64,
    is_master: bool,
    s: f64,
    e: f64,
    target_refs: &[MultiMetricRef],
    constraint_refs: &[MultiMetricRef],
) -> Result<Vec<f64>, String> {
    let wav = render_target_seconds(bridge, ti, is_master, s, e, None).await?;
    let metrics = tune_multi_metrics_from_wav(&wav);
    multi_measure_vector(&metrics, target_refs, constraint_refs)
}

fn validate_multi_metric_ref(
    metric: &str,
    freq_hz: Option<f64>,
    band_name: Option<&str>,
) -> Result<(), String> {
    match metric {
        "lufs_i" | "lufs_s_max" | "lra" | "true_peak" | "peak_db" | "rms_db" => Ok(()),
        "band_db" => {
            let hz = freq_hz.ok_or("band_db metric requires freq_hz")?;
            if !hz.is_finite() || hz <= 0.0 {
                return Err("band_db freq_hz must be finite and > 0".into());
            }
            Ok(())
        }
        "band_side_mid" | "band_correlation" => {
            let name = band_name.ok_or_else(|| format!("{metric} metric requires band_name"))?;
            let known = ["sub", "bass", "low_mid", "mid", "upper_mid", "presence", "brilliance", "air"];
            if !known.contains(&name) {
                return Err(format!("Unknown band_name '{name}' (expected mastering_8 band name)"));
            }
            Ok(())
        }
        other => Err(format!("Unsupported metric '{other}'")),
    }
}

pub async fn fx_tune_multi(bridge: &BridgeClient, p: FxTuneMultiParams) -> Result<Value, String> {
    let (ti, tname) = resolve_track(bridge, None, Some(p.track_index)).await?;
    if p.params.is_empty() || p.params.len() > 8 {
        return Err("params must contain 1..8 parameter specs".into());
    }
    if p.targets.is_empty() || p.targets.len() > 20 {
        return Err("targets must contain 1..20 target specs".into());
    }
    let constraints = p.constraints.clone().unwrap_or_default();
    if constraints.len() > 16 {
        return Err("constraints must have at most 16 entries".into());
    }
    let max_renders = p.max_renders.unwrap_or(16);
    if !(2..=120).contains(&max_renders) {
        return Err("max_renders must be between 2 and 120".into());
    }
    if (max_renders as usize) < 1 + p.params.len() {
        return Err(format!(
            "max_renders ({max_renders}) must be at least 1 + number of params ({})",
            p.params.len()
        ));
    }
    let step_norm = p.step_norm.unwrap_or(0.1);
    if !step_norm.is_finite() || !(0.01..=0.4).contains(&step_norm) {
        return Err("step_norm must be a finite number in 0.01..0.4".into());
    }
    for (i, t) in p.targets.iter().enumerate() {
        if !t.value.is_finite() {
            return Err(format!("targets[{i}].value must be finite"));
        }
        if let Some(w) = t.weight
            && (!w.is_finite() || w <= 0.0)
        {
            return Err(format!("targets[{i}].weight must be finite and > 0"));
        }
        validate_multi_metric_ref(&t.metric, t.freq_hz, t.band_name.as_deref())
            .map_err(|e| format!("targets[{i}]: {e}"))?;
    }
    for (k, c) in constraints.iter().enumerate() {
        validate_multi_metric_ref(&c.metric, c.freq_hz, c.band_name.as_deref())
            .map_err(|e| format!("constraints[{k}]: {e}"))?;
        if c.min.is_none() && c.max.is_none() {
            return Err(format!("constraints[{k}] needs at least one of min or max"));
        }
        if let (Some(lo), Some(hi)) = (c.min, c.max)
            && lo > hi
        {
            return Err(format!("constraints[{k}] min must be <= max"));
        }
        if let Some(v) = c.min.or(c.max)
            && !v.is_finite()
        {
            return Err(format!("constraints[{k}] bounds must be finite"));
        }
    }

    let fx_chain = bridge_call(
        bridge,
        "fx.get_chain",
        json!({"track_index": ti}),
        None,
        false,
        30,
    )
    .await?;
    let chain_len = fx_chain
        .get("fx_count")
        .and_then(Value::as_i64)
        .or_else(|| fx_chain.get("fx_chain").and_then(Value::as_array).map(|a| a.len() as i64))
        .unwrap_or(0);

    let mut resolved = Vec::with_capacity(p.params.len());
    let mut seen_pairs = std::collections::HashSet::new();
    for (i, spec) in p.params.iter().enumerate() {
        if spec.fx_index < 0 || spec.fx_index >= chain_len {
            return Err(format!("params[{i}]: fx_index {} out of range (track has {chain_len} FX)", spec.fx_index));
        }
        if !seen_pairs.insert((spec.fx_index, format!("{:?}", spec.param))) {
            return Err(format!("params[{i}]: duplicate FX+param target"));
        }
        let lo = spec.min_norm.unwrap_or(0.0);
        let hi = spec.max_norm.unwrap_or(1.0);
        if !(0.0..=1.0).contains(&lo) || !(0.0..=1.0).contains(&hi) || lo > hi {
            return Err(format!("params[{i}]: min_norm/max_norm must satisfy 0 <= min_norm <= max_norm <= 1"));
        }
        let pdata = match &spec.param {
            TuneMultiParamSelector::Index(pi) => {
                if *pi < 0 {
                    return Err(format!("params[{i}]: param index must be >= 0"));
                }
                bridge_call(
                    bridge,
                    "fx.get_params",
                    json!({"track_index": ti, "fx_index": spec.fx_index, "max_results": 10, "param_indices": [*pi]}),
                    None, false, 30,
                )
                .await?
            }
            TuneMultiParamSelector::Name(s) => {
                bridge_call(
                    bridge,
                    "fx.get_params",
                    json!({"track_index": ti, "fx_index": spec.fx_index, "max_results": 2000, "name_contains": s}),
                    None, false, 30,
                )
                .await?
            }
        };
        let plist = pdata.get("params").and_then(Value::as_array).cloned().unwrap_or_default();
        let entry = match &spec.param {
            TuneMultiParamSelector::Index(_) => plist.first(),
            TuneMultiParamSelector::Name(needle) => {
                let needle_l = needle.to_lowercase();
                let matches: Vec<&Value> = plist
                    .iter()
                    .filter(|e| e["name"].as_str().unwrap_or("").to_lowercase().contains(&needle_l))
                    .collect();
                if matches.len() != 1 {
                    return Err(format!(
                        "params[{i}]: param selector '{needle}' matched {} params on fx {} (need exactly 1)",
                        matches.len(), spec.fx_index
                    ));
                }
                matches.into_iter().next()
            }
        }
        .ok_or_else(|| format!("params[{i}]: parameter not found"))?;
        resolved.push(ResolvedMultiParam {
            fx_index: spec.fx_index,
            param_index: entry["index"].as_i64().unwrap_or(0),
            name: entry["name"].as_str().unwrap_or("").to_string(),
            initial_norm: entry["normalized_value"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0),
            min_norm: lo,
            max_norm: hi,
        });
    }

    let seconds = p.seconds.unwrap_or(10.0);
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("seconds must be a finite number > 0".into());
    }
    let win = compute_window(
        bridge,
        ti,
        None,
        p.start_time,
        p.end_time,
        Some(seconds.clamp(1.0, 60.0)),
    )
    .await?;

    let target_refs: Vec<MultiMetricRef> = p
        .targets
        .iter()
        .map(|t| MultiMetricRef {
            metric: t.metric.clone(),
            freq_hz: t.freq_hz,
            band_name: t.band_name.clone(),
        })
        .collect();
    let constraint_refs: Vec<MultiMetricRef> = constraints
        .iter()
        .map(|c| MultiMetricRef {
            metric: c.metric.clone(),
            freq_hz: c.freq_hz,
            band_name: c.band_name.clone(),
        })
        .collect();
    let target_values: Vec<f64> = p.targets.iter().map(|t| t.value).collect();
    let target_weights: Vec<f64> = p
        .targets
        .iter()
        .map(|t| t.weight.unwrap_or(1.0).sqrt().clamp(0.01, 100.0))
        .collect();

    if p.dry_run.unwrap_or(false) {
        let n = resolved.len();
        return Ok(json!({
            "dry_run": true, "status": "DRY_RUN", "track_index": ti, "track_name": tname,
            "window": {"start_seconds": win.start, "end_seconds": win.end},
            "resolved_params": resolved.iter().map(|r| json!({
                "fx_index": r.fx_index, "param_index": r.param_index, "name": r.name,
                "initial_normalized": r.initial_norm, "min_norm": r.min_norm, "max_norm": r.max_norm,
            })).collect::<Vec<_>>(),
            "target_count": p.targets.len(), "constraint_count": constraints.len(),
            "step_norm": step_norm, "max_renders": max_renders,
            "budget_plan": {
                "baseline_renders": 1, "probe_renders_per_jacobian": n,
                "approx_full_lm_rounds_in_budget": if n > 0 { ((max_renders - 1) as usize) / (n + 1) } else { 0 },
            },
            "restore_best": p.restore_best.unwrap_or(true),
            "note": "Dry run: parameters and window resolved; no parameter writes and no audio renders performed.",
        }));
    }

    let tr_all = bridge_call(bridge, "track.get_all", json!({}), None, false, 30)
        .await
        .unwrap_or(Value::Null);
    let selected_before: Vec<i64> = tr_all["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["selected"].as_bool() == Some(true))
        .filter_map(|t| t["index"].as_i64())
        .collect();

    let is_master = ti == -1;
    let n = resolved.len();
    let restore_best = p.restore_best.unwrap_or(true);
    let initial_x: Vec<f64> = resolved.iter().map(|r| r.initial_norm).collect();

    let run_result: Result<Value, String> = async {
        let mut renders_done = 0usize;
        let mut current_x = initial_x.clone();
        let base_y = eval_multi_render(
            bridge, ti, is_master, win.start, win.end, &target_refs, &constraint_refs,
        )
        .await?;
        renders_done += 1;
        let base_res = multi_residuals(
            &base_y, &target_values, &target_weights, &constraints, 50.0,
        );
        let baseline_score = multi_score(&base_res);
        let mut best_x = current_x.clone();
        let mut best_score = baseline_score;
        let mut best_y = base_y.clone();

        let mut damping = 1.0;
        let mut history: Vec<Value> = vec![json!({
            "stage": "baseline", "renders_done": renders_done, "score": round2(baseline_score),
        })];

        let mut current_y = base_y.clone();
        for outer in 0..3 {
            if renders_done + n > max_renders as usize {
                break;
            }
            let round_num = outer + 1;
            write_multi_params(bridge, ti, &resolved, &current_x).await?;
            let mut jac = vec![vec![0.0; n]; target_values.len() + constraint_refs.len()];
            for i in 0..n {
                if renders_done >= max_renders as usize {
                    break;
                }
                let mut probe_x = current_x.clone();
                let dx = if probe_x[i] + step_norm <= resolved[i].max_norm {
                    step_norm
                } else {
                    -(probe_x[i] - resolved[i].min_norm).min(step_norm)
                };
                if dx.abs() < 1e-6 {
                    continue;
                }
                probe_x[i] = (probe_x[i] + dx).clamp(resolved[i].min_norm, resolved[i].max_norm);
                let actual_dx = probe_x[i] - current_x[i];
                if actual_dx.abs() < 1e-6 {
                    continue;
                }
                write_multi_params(bridge, ti, &resolved, &probe_x).await?;
                let probe_y = eval_multi_render(
                    bridge, ti, is_master, win.start, win.end, &target_refs, &constraint_refs,
                )
                .await?;
                renders_done += 1;
                for row in 0..jac.len() {
                    jac[row][i] = (probe_y[row] - current_y[row]) / actual_dx;
                }
            }

            let mut accepted_any = false;
            for _attempt in 0..3 {
                if renders_done >= max_renders as usize {
                    break;
                }
                let cur_res = multi_residuals(
                    &current_y, &target_values, &target_weights, &constraints, 50.0,
                );
                let cur_score = multi_score(&cur_res);
                let dx = tune_multi_lm_step(&jac, &cur_res, damping, (step_norm * 2.0).min(0.5));
                if dx.iter().all(|v| v.abs() < 1e-4) {
                    damping *= 4.0;
                    continue;
                }
                let cand_x: Vec<f64> = current_x
                    .iter()
                    .zip(dx.iter())
                    .enumerate()
                    .map(|(i, (x, d))| (x + d).clamp(resolved[i].min_norm, resolved[i].max_norm))
                    .collect();
                if cand_x == current_x {
                    damping *= 4.0;
                    continue;
                }
                write_multi_params(bridge, ti, &resolved, &cand_x).await?;
                let cand_y = eval_multi_render(
                    bridge, ti, is_master, win.start, win.end, &target_refs, &constraint_refs,
                )
                .await?;
                renders_done += 1;
                let cand_res = multi_residuals(
                    &cand_y, &target_values, &target_weights, &constraints, 50.0,
                );
                let cand_score = multi_score(&cand_res);
                history.push(json!({
                    "round": round_num, "stage": "candidate", "renders_done": renders_done,
                    "score": round2(cand_score), "values": cand_x.iter().map(|v| round2(*v * 1e4) / 1e4).collect::<Vec<_>>(),
                }));
                if cand_score < best_score {
                    best_score = cand_score;
                    best_x = cand_x.clone();
                    best_y = cand_y.clone();
                }
                if cand_score < cur_score {
                    current_x = cand_x;
                    current_y = cand_y;
                    damping = (damping * 0.4).max(1e-3);
                    accepted_any = true;
                    break;
                } else {
                    damping *= 4.0;
                }
            }
            if !accepted_any {
                current_x = best_x.clone();
                current_y = best_y.clone();
            }
        }

        let target_final_x = if restore_best { best_x.clone() } else { initial_x.clone() };
        let write_res = write_multi_params(bridge, ti, &resolved, &target_final_x).await?;
        let final_written = resolved
            .iter()
            .zip(write_res.iter())
            .map(|(r, resp)| {
                json!({
                    "fx_index": r.fx_index, "param_index": r.param_index, "name": r.name,
                    "initial_normalized": r.initial_norm,
                    "final_normalized": resp["normalized_after"],
                    "host_verified": resp["verified"],
                })
            })
            .collect::<Vec<_>>();

        let final_y = if restore_best {
            best_y.clone()
        } else {
            base_y.clone()
        };

        let target_report: Vec<Value> = p
            .targets
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let achieved = final_y.get(i).copied().unwrap_or(0.0);
                let base_v = base_y.get(i).copied().unwrap_or(0.0);
                json!({
                    "metric": t.metric, "freq_hz": t.freq_hz, "band_name": t.band_name,
                    "target_value": t.value, "baseline_value": round2(base_v), "achieved_value": round2(achieved),
                    "residual": round2(achieved - t.value), "abs_error": round2((achieved - t.value).abs()),
                    "weight": t.weight.unwrap_or(1.0),
                })
            })
            .collect();

        let mut constraints_ok = true;
        let constraint_report: Vec<Value> = constraints
            .iter()
            .enumerate()
            .map(|(k, c)| {
                let val = final_y
                    .get(target_values.len() + k)
                    .copied()
                    .unwrap_or(0.0);
                let ok = c.min.map(|lo| val >= lo - 1e-6).unwrap_or(true)
                    && c.max.map(|hi| val <= hi + 1e-6).unwrap_or(true);
                if !ok {
                    constraints_ok = false;
                }
                json!({
                    "metric": c.metric, "freq_hz": c.freq_hz, "band_name": c.band_name,
                    "min": c.min, "max": c.max, "achieved_value": round2(val), "satisfied": ok,
                })
            })
            .collect();

        Ok(json!({
            "success": true, "track_index": ti, "track_name": tname,
            "window": {"start_seconds": win.start, "end_seconds": win.end},
            "params": final_written, "restore_best": restore_best,
            "baseline_score": round2(baseline_score), "best_score": round2(best_score),
            "final_score": round2(multi_score(&multi_residuals(&final_y, &target_values, &target_weights, &constraints, 50.0))),
            "targets_result": target_report,
            "constraints_result": constraint_report, "constraints_satisfied": constraints_ok,
            "renders_done": renders_done, "max_renders": max_renders,
            "history": history,
        }))
    }
    .await;

    let sel_now = bridge_call(bridge, "track.get_all", json!({}), None, false, 20)
        .await
        .unwrap_or(Value::Null);
    let selected_now: Vec<i64> = sel_now["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["selected"].as_bool() == Some(true))
        .filter_map(|t| t["index"].as_i64())
        .collect();
    if selected_now != selected_before {
        let all_tracks: Vec<i64> = sel_now["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["index"].as_i64())
            .collect();
        for idx in all_tracks {
            let want = selected_before.contains(&idx);
            let _ = bridge_call(
                bridge,
                "track.select",
                json!({"track_index": idx, "selected": want, "exclusive": false}),
                None,
                false,
                20,
            )
            .await;
        }
    }

    match run_result {
        Ok(v) => Ok(v),
        Err(e) => {
            let _ = write_multi_params(bridge, ti, &resolved, &initial_x).await;
            Err(format!("fx_tune_multi failed (initial parameter values restore attempted): {e}"))
        }
    }
}

pub(crate) async fn run_fx_param_settle(
    bridge: &BridgeClient,
    mut data: Value,
    mut bridge_args: Value,
    timeout_ms: u64,
) -> Value {
    if data.get("pending_settle").and_then(Value::as_bool) != Some(true)
        || data.get("exact").and_then(Value::as_bool) == Some(true)
    {
        return data;
    }
    let started = std::time::Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    if let Some(obj) = data.as_object_mut() {
        obj.remove("pending_settle");
        obj.remove("error_code");
    }
    if let Some(param_idx) = data.get("param_index").cloned() {
        bridge_args["param"] = param_idx;
    }
    if let Some(tn) = data.get("target_norm_value").cloned() {
        bridge_args["target_norm_value"] = tn;
    }
    if let Some(tr) = data.get("target_raw_value").cloned() {
        bridge_args["target_raw_value"] = tr;
    }

    let mut polls = 0u64;
    let mut rewrites = 0u32;
    let mut next_rewrite_ms = 650.0_f64;
    let mut confirm_norm: Option<f64> = None;
    let stability_tol = data
        .get("tolerance_norm")
        .and_then(Value::as_f64)
        .unwrap_or(2e-3)
        .clamp(1e-5, 0.05);
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let elapsed_ms = now.duration_since(started).as_secs_f64() * 1000.0;
        let do_rewrite = confirm_norm.is_none() && rewrites < 3 && elapsed_ms >= next_rewrite_ms;
        if do_rewrite {
            rewrites += 1;
            next_rewrite_ms += 650.0;
        }
        bridge_args["rewrite_target"] = json!(do_rewrite);

        if let Ok(poll) = bridge_call(
            bridge,
            "fx.param_settle_poll",
            bridge_args.clone(),
            None,
            false,
            10,
        )
        .await
        {
            polls += 1;
            let exact = poll.get("exact").and_then(Value::as_bool) == Some(true);
            let verified = poll.get("verified").and_then(Value::as_bool) == Some(true);
            if exact || verified {
                let poll_norm = poll
                    .get("normalized")
                    .and_then(Value::as_f64)
                    .or_else(|| poll.get("normalized_after").and_then(Value::as_f64));
                let stable_match = match (confirm_norm, poll_norm) {
                    (Some(prev), Some(cur)) => (cur - prev).abs() <= stability_tol,
                    _ => false,
                };
                if stable_match {
                    if let Some(dobj) = data.as_object_mut() {
                        dobj.insert("verified".into(), json!(true));
                        dobj.insert("readback_verified".into(), json!(true));
                        dobj.insert("readback_skipped".into(), json!(false));
                        dobj.insert("success".into(), json!(true));
                        dobj.insert("exact".into(), json!(exact));
                        if poll.get("quantized").and_then(Value::as_bool) == Some(true) {
                            dobj.insert("quantized".into(), json!(true));
                            dobj.insert("coerced".into(), json!(true));
                        } else {
                            dobj.insert("quantized".into(), json!(false));
                            dobj.insert("coerced".into(), json!(false));
                        }
                        dobj.insert("pending_settle".into(), json!(false));
                        dobj.insert("settled_after_ms".into(), json!((elapsed_ms * 10.0).round() / 10.0));
                        dobj.insert("settle_polls".into(), json!(polls));
                        dobj.insert("stable_readbacks".into(), json!(2));
                        dobj.insert("idempotent_rewrites".into(), json!(rewrites));
                        for (dst, src) in [
                            ("normalized_after", "normalized_after"),
                            ("normalized", "normalized"),
                            ("landed_normalized", "normalized"),
                            ("landed_normalized_exact", "normalized"),
                            ("display_after", "display_after"),
                            ("display", "display"),
                            ("value", "value"),
                            ("raw_param_value", "raw_param_value"),
                            ("raw_value_after", "raw_param_value"),
                        ] {
                            if let Some(v) = poll.get(src).cloned() {
                                dobj.insert(dst.to_string(), v);
                            }
                        }
                        if let Some(v) = poll.get("landed_normalized").cloned() {
                            dobj.insert("landed_normalized".into(), v.clone());
                            dobj.insert("landed_normalized_exact".into(), v);
                        }
                        if let Some(v) = poll.get("raw_value_after").cloned() {
                            dobj.insert("raw_value_after".into(), v);
                        }
                        if let Some(w) = dobj.get("warning").and_then(Value::as_str) {
                            let kept: Vec<&str> = w
                                .split("; ")
                                .filter(|part| !part.starts_with("Parameter readback mismatch on immediate readback"))
                                .collect();
                            if kept.is_empty() {
                                dobj.remove("warning");
                            } else {
                                dobj.insert("warning".into(), json!(kept.join("; ")));
                            }
                        }
                    }
                    return data;
                }
                confirm_norm = poll_norm;
                let after_first = std::time::Instant::now();
                if after_first < deadline {
                    let rem_ms = deadline.saturating_duration_since(after_first).as_millis() as u64;
                    tokio::time::sleep(Duration::from_millis(rem_ms.clamp(1, 80))).await;
                }
                continue;
            }
            confirm_norm = None;
            if let Some(n) = poll.get("normalized").and_then(Value::as_f64)
                && let Some(dobj) = data.as_object_mut()
            {
                dobj.insert("last_landed_norm_unrounded".into(), json!(n));
            }
        } else {
            polls += 1;
        }

        let after_poll = std::time::Instant::now();
        if after_poll >= deadline {
            break;
        }
        let rem_ms = deadline.saturating_duration_since(after_poll).as_millis() as u64;
        tokio::time::sleep(Duration::from_millis(rem_ms.clamp(1, 100))).await;
    }

    if let Some(dobj) = data.as_object_mut() {
        dobj.insert("verified".into(), json!(false));
        dobj.insert("readback_verified".into(), json!(false));
        dobj.insert("success".into(), json!(false));
        dobj.insert("pending_settle".into(), json!(true));
        dobj.insert("settle_timeout".into(), json!(true));
        dobj.insert("settle_timeout_ms".into(), json!(timeout_ms));
        dobj.insert("settle_polls".into(), json!(polls));
        dobj.insert("idempotent_rewrites".into(), json!(rewrites));
    }
    data
}

pub struct FxAudioVerifyRequest {
    pub track_index: i64,
    pub fx_index: i64,
    pub args: Value,
    pub item_index: Option<i64>,
    pub verify_start_time: Option<f64>,
    pub verify_end_time: Option<f64>,
    pub verify_seconds: Option<f64>,
    pub revert_if_silent: bool,
}

fn audio_verify_metrics_from_wav(wav: &audio_dsp::WavData) -> Value {
    let l = audio_dsp::loudness(&wav.channels, wav.sample_rate);
    let sp = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
    let bands8 = mastering_dsp::resolve_bands(Some("mastering_8"), None, None, wav.sample_rate)
        .unwrap_or_default();
    let st = mastering_dsp::stereo_analysis(&wav.channels, wav.sample_rate, &bands8, Some(60.0));
    let mut zones = serde_json::Map::new();
    for z in ["sub", "low_mid", "mid", "presence", "air"] {
        let v = sp["perceptual_zones"][z]["dbfs"].as_f64().unwrap_or(-120.0);
        zones.insert(z.to_string(), json!(round2(v)));
    }
    json!({
        "lufs_i": l["integrated_lufs"],
        "lufs_s_max": l["short_term_max_lufs"],
        "rms_db": sp["rms_dbfs"],
        "side_to_mid_db": st["side_to_mid_db"],
        "correlation": st["correlation"],
        "zones_dbfs": Value::Object(zones),
    })
}

fn compute_audio_verify_delta(before: &Value, after: &Value) -> Value {
    let f = |v: &Value| v.as_f64().unwrap_or(0.0);
    let mut zones = serde_json::Map::new();
    let mut max_zone_abs = 0.0_f64;
    for z in ["sub", "low_mid", "mid", "presence", "air"] {
        let d = f(&after["zones_dbfs"][z]) - f(&before["zones_dbfs"][z]);
        max_zone_abs = max_zone_abs.max(d.abs());
        zones.insert(z.to_string(), json!(round2(d)));
    }
    let lufs_delta = f(&after["lufs_i"]) - f(&before["lufs_i"]);
    let rms_delta = f(&after["rms_db"]) - f(&before["rms_db"]);
    let sm_delta = f(&after["side_to_mid_db"]) - f(&before["side_to_mid_db"]);
    json!({
        "lufs_delta": round2(lufs_delta),
        "lufs_s_max_delta": round2(f(&after["lufs_s_max"]) - f(&before["lufs_s_max"])),
        "rms_delta_db": round2(rms_delta),
        "side_to_mid_delta_db": round2(sm_delta),
        "correlation_delta": round2(f(&after["correlation"]) - f(&before["correlation"])),
        "spectral_delta_db": Value::Object(zones),
        "_audible": (lufs_delta.abs() >= 0.05 || rms_delta.abs() >= 0.1 || sm_delta.abs() >= 0.1 || max_zone_abs >= 0.1),
    })
}

fn audio_verify_audible_from_delta(delta: &Value) -> bool {
    delta.get("_audible").and_then(Value::as_bool).unwrap_or(false)
}

async fn render_verify_metrics(
    bridge: &BridgeClient,
    ti_render: i64,
    is_master: bool,
    start: f64,
    end: f64,
) -> Result<Value, String> {
    let wav = render_target_seconds(bridge, ti_render, is_master, start, end, None).await?;
    Ok(audio_verify_metrics_from_wav(&wav))
}

fn fx_audio_revert_args(req_args: &Value, param_idx: i64, norm_before: f64) -> Value {
    let mut a = req_args.clone();
    if let Some(obj) = a.as_object_mut() {
        for k in ["value", "formatted_value", "relative", "normalized_value"] {
            obj.remove(k);
        }
        obj.insert("param".into(), json!(param_idx));
        obj.insert("normalized_value".into(), json!(norm_before));
        obj.insert("raw".into(), json!(false));
        obj.insert("normalized".into(), json!(false));
        obj.remove("dry_run");
    }
    a
}

pub async fn verify_audio_fx_set_param(
    bridge: &BridgeClient,
    req: FxAudioVerifyRequest,
) -> Result<Value, String> {
    if req.verify_start_time.is_some() != req.verify_end_time.is_some() {
        return Err("Give verify_start_time and verify_end_time together (or neither)".into());
    }
    for (label, v) in [
        ("verify_start_time", req.verify_start_time),
        ("verify_end_time", req.verify_end_time),
    ] {
        if let Some(x) = v
            && (!x.is_finite() || x < 0.0)
        {
            return Err(format!("{label} must be a finite number >= 0"));
        }
    }
    if let (Some(s), Some(e)) = (req.verify_start_time, req.verify_end_time)
        && e <= s
    {
        return Err("verify_end_time must be greater than verify_start_time".into());
    }
    let verify_seconds = req.verify_seconds.unwrap_or(8.0);
    if !verify_seconds.is_finite() || verify_seconds <= 0.0 {
        return Err("verify_seconds must be a positive finite number".into());
    }
    let seconds = verify_seconds.clamp(1.0, 60.0);

    let is_dry = req
        .args
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if is_dry {
        let mut dargs = req.args.clone();
        dargs["dry_run"] = json!(true);
        let plan = bridge_call(bridge, "fx.set_param", dargs, None, true, 30).await?;
        let win_preview = compute_window(
            bridge,
            req.track_index,
            req.item_index,
            req.verify_start_time,
            req.verify_end_time,
            Some(seconds),
        )
        .await
        .map(|w| json!({"start_seconds": w.start, "end_seconds": w.end}))
        .unwrap_or(Value::Null);
        return Ok(json!({
            "dry_run": true, "verify_audio": true, "plan": plan,
            "verify_window_preview": win_preview,
            "verify_thresholds": {"lufs_lu": 0.05, "band_db": 0.1, "side_to_mid_db": 0.1, "rms_db": 0.1},
            "revert_if_silent": req.revert_if_silent,
        }));
    }

    let (ti_render, is_master) = if let Some(gi) = req.item_index {
        let it = bridge_call(
            bridge,
            "item.get_info",
            json!({"item_index": gi}),
            None,
            false,
            20,
        )
        .await?;
        let t = it.get("track_index").and_then(Value::as_i64).unwrap_or(0);
        (t, t == -1)
    } else {
        (req.track_index, req.track_index == -1)
    };

    let win = compute_window(
        bridge,
        ti_render,
        None,
        req.verify_start_time,
        req.verify_end_time,
        Some(seconds),
    )
    .await?;

    let plan = bridge_call(bridge, "fx.set_param", req.args.clone(), None, true, 30).await?;
    let norm_before = plan["normalized_before"].as_f64().unwrap_or(0.0);
    let param_idx = plan["param_index"].as_i64().unwrap_or(0);

    let baseline = render_verify_metrics(bridge, ti_render, is_master, win.start, win.end).await?;

    let write_args = req.args.clone();
    let mut write_out = bridge_call(
        bridge,
        "fx.set_param",
        write_args.clone(),
        Some("MCP: fx_set_param"),
        false,
        60,
    )
    .await?;

    if write_out.get("pending_settle").and_then(Value::as_bool) == Some(true) {
        let settle_ms = req
            .args
            .get("settle_timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(2500);
        if settle_ms > 0 {
            write_out = run_fx_param_settle(bridge, write_out, write_args, settle_ms).await;
        } else if let Some(obj) = write_out.as_object_mut() {
            obj.insert("pending_settle".into(), json!(false));
        }
    }

    if write_out.get("verified").and_then(Value::as_bool) == Some(false) {
        if let Some(obj) = write_out.as_object_mut() {
            obj.insert("verify_audio_status".into(), json!("skipped_host_readback_mismatch"));
            obj.insert(
                "verify_window".into(),
                json!({"start_seconds": win.start, "end_seconds": win.end}),
            );
        }
        return Ok(write_out);
    }

    let after_res = render_verify_metrics(bridge, ti_render, is_master, win.start, win.end).await;
    let after = match after_res {
        Ok(a) => a,
        Err(e) => {
            let rargs = fx_audio_revert_args(&req.args, param_idx, norm_before);
            let restored = bridge_call(
                bridge,
                "fx.set_param",
                rargs,
                Some("MCP: fx_set_param"),
                false,
                30,
            )
            .await
            .is_ok();
            return Err(format!(
                "Post-write audio verification render failed: {e}. Parameter restore attempted (success={restored})."
            ));
        }
    };

    let delta = compute_audio_verify_delta(&baseline, &after);
    let audible = audio_verify_audible_from_delta(&delta);
    let mut delta_clean = delta.clone();
    if let Some(obj) = delta_clean.as_object_mut() {
        obj.remove("_audible");
    }

    let mut out = write_out.clone();
    let norm_after = write_out
        .get("normalized_after")
        .and_then(Value::as_f64)
        .unwrap_or(norm_before);
    let mut warn_parts: Vec<String> = Vec::new();
    if let Some(w) = out.get("warning").and_then(Value::as_str) {
        warn_parts.push(w.to_string());
    }
    let mut reverted = false;
    let mut revert_display = Value::Null;
    if !audible {
        warn_parts.push(
            "Parameter value changed, but audio output did not change — module/band may not be active in plugin chain"
                .to_string(),
        );
        if req.revert_if_silent {
            let rargs = fx_audio_revert_args(&req.args, param_idx, norm_before);
            match bridge_call(
                bridge,
                "fx.set_param",
                rargs,
                Some("MCP: fx_set_param"),
                false,
                30,
            )
            .await
            {
                Ok(rr) => {
                    reverted = rr.get("verified").and_then(Value::as_bool) == Some(true);
                    revert_display = rr.get("display_after").cloned().unwrap_or(Value::Null);
                    if !reverted {
                        warn_parts.push("revert_if_silent revert readback did not verify".into());
                    }
                }
                Err(e) => {
                    warn_parts.push(format!("revert_if_silent failed to revert parameter: {e}"));
                }
            }
        }
    }

    if let Some(obj) = out.as_object_mut() {
        obj.insert("audible_effect".into(), json!(audible));
        obj.insert("metric_delta".into(), delta_clean);
        obj.insert("baseline_metrics".into(), baseline);
        obj.insert("after_metrics".into(), after);
        obj.insert("parameter_delta_norm".into(), json!(round2((norm_after - norm_before) * 1e6) / 1e6));
        obj.insert(
            "verify_window".into(),
            json!({
                "start_seconds": win.start, "end_seconds": win.end,
                "duration_seconds": round2(win.end - win.start),
            }),
        );
        obj.insert(
            "verify_thresholds".into(),
            json!({"lufs_lu": 0.05, "band_db": 0.1, "side_to_mid_db": 0.1, "rms_db": 0.1}),
        );
        if !audible || req.revert_if_silent {
            obj.insert("reverted".into(), json!(reverted));
            if !revert_display.is_null() {
                obj.insert("revert_display".into(), revert_display);
            }
        }
        if !warn_parts.is_empty() {
            obj.insert("warning".into(), json!(warn_parts.join("; ")));
        }
    }
    Ok(out)
}

pub async fn compare_audio_files(p: CompareAudioFilesParams) -> Result<Value, String> {
    compare_audio_files_with_bridge(None, p).await
}

fn compare_metric_key_matches(key: &str, want: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let w = want.trim().to_ascii_lowercase();
    if k == w {
        return true;
    }
    match w.as_str() {
        "lufs" => k == "lufs_i",
        "true_peak" | "truepeak" => k.starts_with("true_peak"),
        "sample_peak" => k.starts_with("sample_peak"),
        "crest" => k.starts_with("crest"),
        "micro_crest" => k.starts_with("micro_crest"),
        "rms" | "rms_delta" => k.starts_with("rms"),
        _ => k.starts_with(&(w.clone() + "_")) || w.starts_with(&(k.clone() + "_")),
    }
}

fn compare_band_fields_filter(
    band_obj: &Value,
    band_fields: Option<&Vec<String>>,
    default_diff_keys: &[&str],
    diff_only: bool,
) -> Value {
    let obj = band_obj.as_object();
    let mut out = serde_json::Map::new();
    if let Some(bf) = band_fields {
        for k in bf {
            out.insert(
                k.clone(),
                obj.and_then(|m| m.get(k)).cloned().unwrap_or(Value::Null),
            );
        }
    } else if diff_only {
        for k in default_diff_keys {
            out.insert(
                (*k).to_string(),
                obj.and_then(|m| m.get(*k)).cloned().unwrap_or(Value::Null),
            );
        }
    } else {
        return band_obj.clone();
    }
    Value::Object(out)
}

fn apply_compare_zone_band_block(
    owner: &mut Value,
    band_fields: Option<&Vec<String>>,
    metrics: Option<&Vec<String>>,
    diff_only: bool,
    bands_array: bool,
) {
    const CANON_ZONES: [&str; 5] = ["sub", "low_mid", "mid", "presence", "air"];

    if let Some(zones_val) = owner.get("perceptual_zones").cloned()
        && let Some(zmap) = zones_val.as_object()
    {
        let mut order: Vec<String> = Vec::new();
        for z in CANON_ZONES {
            if zmap.contains_key(z) {
                order.push(z.to_string());
            }
        }
        let mut rest: Vec<String> = zmap
            .keys()
            .filter(|k| !order.contains(k))
            .cloned()
            .collect();
        rest.sort();
        order.extend(rest);

        if bands_array {
            let fields: Vec<String> = band_fields.cloned().unwrap_or_else(|| {
                vec![
                    "range_hz".to_string(),
                    "delta_db".to_string(),
                    "raw_delta_db".to_string(),
                ]
            });
            let rows: Vec<Value> = order
                .iter()
                .map(|name| {
                    let orig = &zmap[name];
                    Value::Array(
                        fields
                            .iter()
                            .map(|f| orig.get(f).cloned().unwrap_or(Value::Null))
                            .collect(),
                    )
                })
                .collect();
            if let Some(obj) = owner.as_object_mut() {
                obj.insert("perceptual_zones".into(), Value::Array(rows));
                obj.insert("zones_fields".into(), json!(fields));
                obj.insert("perceptual_zones_order".into(), json!(order));
            }
        } else if band_fields.is_some() || diff_only {
            let mut out_map = serde_json::Map::new();
            for name in &order {
                let filtered = compare_band_fields_filter(
                    &zmap[name],
                    band_fields,
                    &["delta_db", "raw_delta_db"],
                    diff_only,
                );
                out_map.insert(name.clone(), filtered);
            }
            if let Some(obj) = owner.as_object_mut() {
                obj.insert("perceptual_zones".into(), Value::Object(out_map));
            }
        }
    }

    if let Some(lobj) = owner.get("loudness_and_dynamics").cloned()
        && let Some(lmap) = lobj.as_object()
    {
        let mut out_map = serde_json::Map::new();
        for (k, v) in lmap {
            let keep = metrics
                .map(|ml| ml.iter().any(|w| compare_metric_key_matches(k, w)))
                .unwrap_or(true);
            if !keep {
                continue;
            }
            if diff_only && let Some(vm) = v.as_object() {
                out_map.insert(
                    k.clone(),
                    json!({"delta": vm.get("delta").cloned().unwrap_or(Value::Null)}),
                );
                continue;
            }
            out_map.insert(k.clone(), v.clone());
        }
        if let Some(obj) = owner.as_object_mut() {
            obj.insert("loudness_and_dynamics".into(), Value::Object(out_map));
        }
    }

    if (band_fields.is_some() || diff_only || bands_array)
        && let Some(ob_arr) = owner.get("octave_bands").and_then(Value::as_array).cloned()
    {
        if bands_array {
            let fields: Vec<String> = band_fields.cloned().unwrap_or_else(|| {
                if diff_only {
                    vec!["center_hz".into(), "delta_db".into(), "raw_delta_db".into()]
                } else {
                    vec![
                        "center_hz".into(),
                        "a_dbfs".into(),
                        "b_dbfs".into(),
                        "delta_db".into(),
                        "raw_delta_db".into(),
                    ]
                }
            });
            let rows: Vec<Value> = ob_arr
                .iter()
                .map(|b| {
                    Value::Array(
                        fields
                            .iter()
                            .map(|f| b.get(f).cloned().unwrap_or(Value::Null))
                            .collect(),
                    )
                })
                .collect();
            if let Some(obj) = owner.as_object_mut() {
                obj.insert("octave_bands".into(), Value::Array(rows));
                obj.insert("octave_bands_fields".into(), json!(fields));
            }
        } else {
            let rows: Vec<Value> = ob_arr
                .iter()
                .map(|b| {
                    compare_band_fields_filter(
                        b,
                        band_fields,
                        &["center_hz", "delta_db", "raw_delta_db"],
                        diff_only,
                    )
                })
                .collect();
            if let Some(obj) = owner.as_object_mut() {
                obj.insert("octave_bands".into(), Value::Array(rows));
            }
        }
    }

    if (band_fields.is_some() || diff_only)
        && let Some(sb_arr) = owner.get("stereo_bands").and_then(Value::as_array).cloned()
    {
        let rows: Vec<Value> = sb_arr
            .iter()
            .map(|b| {
                compare_band_fields_filter(
                    b,
                    band_fields,
                    &["name", "side_to_mid_delta_db", "correlation_delta"],
                    diff_only,
                )
            })
            .collect();
        if let Some(obj) = owner.as_object_mut() {
            obj.insert("stereo_bands".into(), Value::Array(rows));
        }
    }
}

fn apply_compare_diff_projection(v: &mut Value, p: &CompareAudioFilesParams) {
    let diff_only = p.diff_only.unwrap_or(false);
    let band_fields = p.band_fields.as_ref().filter(|v| !v.is_empty());
    let metrics = p.metrics.as_ref().filter(|v| !v.is_empty());
    let bands_array = p.bands.as_deref() == Some("array");
    if !diff_only && band_fields.is_none() && metrics.is_none() && !bands_array {
        return;
    }

    if let Some(frags) = v.get_mut("fragments").and_then(Value::as_array_mut) {
        for f in frags.iter_mut() {
            apply_compare_zone_band_block(f, band_fields, metrics, diff_only, bands_array);
            if let Some(ml) = metrics
                && let Some(obj) = f.as_object_mut()
            {
                let drop_keys: Vec<String> = obj
                    .keys()
                    .filter(|k| {
                        let kl = k.to_ascii_lowercase();
                        (kl.ends_with("_db")
                            || kl.ends_with("_dbfs")
                            || kl.ends_with("_lufs")
                            || kl == "rms_delta_db"
                            || kl == "lufs_delta_db")
                            && !kl.starts_with("loudness_and_dynamics")
                            && !ml.iter().any(|w| compare_metric_key_matches(k, w))
                    })
                    .cloned()
                    .collect();
                for k in drop_keys {
                    obj.remove(&k);
                }
            }
        }
        // Top-level batch summary loudness/dynamics untouched except metrics filter if requested.
        if metrics.is_some() {
            apply_compare_zone_band_block(v, band_fields, metrics, diff_only, false);
        }
        return;
    }
    apply_compare_zone_band_block(v, band_fields, metrics, diff_only, bands_array);
}

pub async fn compare_audio_files_with_bridge(
    bridge: Option<&BridgeClient>,
    p: CompareAudioFilesParams,
) -> Result<Value, String> {
    if let Some(b) = p.bands.as_deref()
        && !matches!(b, "object" | "array")
    {
        return Err(json!({
            "code": "INVALID_PARAMETER",
            "message": format!("bands must be 'object' or 'array', got '{b}'"),
            "retryable": false,
        })
        .to_string());
    }
    let mut res = if p.is_batch_mode() {
        crate::fragment_compare::run(bridge, p.clone()).await
    } else {
        compare_audio_files_legacy(p.clone()).await
    };
    if let Ok(v) = res.as_mut() {
        apply_compare_diff_projection(v, &p);
    }
    res
}

async fn compare_audio_files_legacy(p: CompareAudioFilesParams) -> Result<Value, String> {
    let path_a = p.path_a.trim().to_string();
    let path_b = p.path_b.trim().to_string();
    if path_a.is_empty() || !std::path::Path::new(&path_a).is_file() {
        return Err(format!("Audio file A not found: {}", p.path_a));
    }
    if path_b.is_empty() || !std::path::Path::new(&path_b).is_file() {
        return Err(format!("Audio file B not found: {}", p.path_b));
    }
    for (label, s, e) in [
        ("A", p.start_time_a, p.end_time_a),
        ("B", p.start_time_b, p.end_time_b),
    ] {
        for v in [s, e].into_iter().flatten() {
            if !v.is_finite() || v < 0.0 {
                return Err(format!(
                    "Window bounds for {label} must be finite numbers >= 0"
                ));
            }
        }
        if let (Some(a), Some(b)) = (s, e)
            && b <= a
        {
            return Err(format!("Window end must be greater than start for {label}"));
        }
    }
    let normalize = p.normalize.as_deref().unwrap_or("lufs").to_string();
    if !matches!(normalize.as_str(), "lufs" | "power" | "none") {
        return Err("normalize must be one of: lufs, power, none".into());
    }
    let resolution = match p.resolution.as_deref() {
        None | Some("1/3") => "1/3".to_string(),
        Some("1/1") => "1/1".to_string(),
        Some(other) => return Err(format!("resolution must be '1/1' or '1/3', got '{other}'")),
    };

    tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let raw_a = audio_dsp::read_audio_file(&path_a)?;
        let raw_b = audio_dsp::read_audio_file(&path_b)?;
        let raw_dur_a = wav_duration_secs(&raw_a);
        let raw_dur_b = wav_duration_secs(&raw_b);
        let start_a = p.start_time_a.unwrap_or(0.0).min(raw_dur_a);
        let start_b = p.start_time_b.unwrap_or(0.0).min(raw_dur_b);
        let wa = audio_dsp::trim_wav(&raw_a, p.start_time_a, p.end_time_a)?;
        let wb = audio_dsp::trim_wav(&raw_b, p.start_time_b, p.end_time_b)?;
        let dur_a = wav_duration_secs(&wa);
        let dur_b = wav_duration_secs(&wb);

        let pm = crate::fragment_compare::pair_metrics(&wa, &wb, &normalize, &resolution, true, true);
        let window_mismatch = (dur_a - dur_b).abs() > 0.05 * dur_a.max(dur_b).max(1e-6);
        let mut warnings = Vec::new();
        if window_mismatch {
            warnings.push(format!(
                "Compared windows have different durations (A {dur_a:.2}s vs B {dur_b:.2}s); LRA and integrated loudness comparisons can be biased by macro-section differences."
            ));
        }

        let compact = p.compact.unwrap_or(false);
        let include_ob = p.include_octave_bands.unwrap_or(!compact);
        let include_sb = p.include_stereo_bands.unwrap_or(!compact);
        let mut out = json!({
            "ok": true, "engine": "rust_native_dsp",
            "path_a": path_a, "path_b": path_b,
            "normalize": normalize,
            "level_offset_applied_to_b_db": pm["level_offset_applied_to_b_db"],
            "resolution": resolution,
            "source_window": {
                "a": {
                    "start_seconds_in_file": round2(start_a),
                    "end_seconds_in_file": round2(start_a + dur_a),
                    "duration_seconds": round2(dur_a),
                    "file_duration_seconds": round2(raw_dur_a),
                    "time_basis": "seconds from beginning of file A",
                },
                "b": {
                    "start_seconds_in_file": round2(start_b),
                    "end_seconds_in_file": round2(start_b + dur_b),
                    "duration_seconds": round2(dur_b),
                    "file_duration_seconds": round2(raw_dur_b),
                    "time_basis": "seconds from beginning of file B",
                },
            },
            "window_mismatch_warning": window_mismatch,
            "warnings": warnings,
            "loudness_and_dynamics": pm["loudness_and_dynamics"],
            "perceptual_zones": pm["perceptual_zones"],
            "perceptual_zone_note": "5 perceptual zones (sub 20-120, low_mid 120-400, mid 400-2000, presence 2000-5000, air 5000-20000 Hz). For tonal deltas delta_db applies `normalize` level matching and raw_delta_db is un-normalized B-A.",
            "stereo_overall": pm["stereo_overall"],
        });
        if let Some(obj) = out.as_object_mut() {
            if include_ob {
                obj.insert("octave_bands".into(), pm["octave_bands"].clone());
            }
            if include_sb {
                obj.insert("stereo_bands".into(), pm["stereo_bands"].clone());
                obj.insert("stereo_band_profile".into(), json!("stereo8 (mastering_8): sub 20-60, bass 60-120, low_mid 120-350, mid 350-1000, upper_mid 1000-2500, presence 2500-5000, brilliance 5000-10000, air 10000-20000 Hz. Different band edges from the 5 perceptual zones — do not merge low_mid/mid/air rows across the two tables."));
            }
        }
        if p.output_plot_path.is_some() || p.output_spectrogram_plot_path.is_some() {
            let rms_delta = pm["loudness_and_dynamics"]["rms_db"]["delta"]
                .as_f64()
                .unwrap_or(0.0);
            let fr = vec![crate::ab_plots::PlotFragment {
                start_frac: 0.0,
                end_frac: 1.0,
                name: "window".into(),
                flagged: false,
                clicks_flagged: false,
                rms_delta_db: rms_delta,
                dropout_fracs: Vec::new(),
                click_fracs: Vec::new(),
            }];
            if let Some(op) = p.output_plot_path.as_deref().filter(|s| !s.trim().is_empty()) {
                let info = crate::ab_plots::render_overview_png(
                    Some(&wa),
                    &wb,
                    pm["octave_bands"].as_array().map(|v| v.as_slice()).unwrap_or(&[]),
                    &fr,
                    1.5,
                    op,
                )?;
                out["output_plot_path"] = json!(op);
                out["overview_plot"] = info;
            }
            if let Some(sp) = p.output_spectrogram_plot_path.as_deref().filter(|s| !s.trim().is_empty()) {
                let info = crate::ab_plots::render_spectrograms_png(Some(&wa), &wb, &fr, sp)?;
                out["output_spectrogram_plot_path"] = json!(sp);
                out["spectrogram_plot"] = info;
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("compare_audio_files worker failed: {e}"))?
}

pub async fn analyze_file(p: AnalyzeFileParams) -> Result<Value, String> {
    let path = p.path.trim().to_string();
    if path.is_empty() {
        return Err("path must be a non-empty audio file path".into());
    }
    if !std::path::Path::new(&path).is_file() {
        return Err(format!("Audio file not found: {path}"));
    }
    let res = validate_resolution(p.resolution.as_deref())?;

    tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let raw = audio_dsp::read_audio_file(&path)?;
        let wav = audio_dsp::trim_wav(&raw, p.start_time, p.end_time)?;
        let mut out = analyze_wav_all(&wav, &res);
        let bpm = audio_dsp::detect_audio_bpm(&wav);
        if let Some(obj) = out.as_object_mut() {
            obj.insert("path".into(), json!(path));
            obj.insert("sample_rate".into(), json!(wav.sample_rate));
            obj.insert("channels".into(), json!(wav.channels.len()));
            obj.insert("audio_bpm".into(), bpm);
            let dur_s = wav.channels.first().map(|c| c.len()).unwrap_or(0) as f64
                / wav.sample_rate.max(1) as f64;
            let win_start = p.start_time.unwrap_or(0.0);
            obj.insert(
                "window".into(),
                json!({
                    "start": win_start,
                    "end": win_start + dur_s,
                    "seconds": dur_s,
                }),
            );
            obj.insert(
                "source_window".into(),
                json!({
                    "start_seconds_in_file": win_start,
                    "end_seconds_in_file": win_start + dur_s,
                    "duration_seconds": dur_s,
                    "time_basis": "seconds from beginning of audio file",
                }),
            );
            obj.insert("note".into(), json!("Analyzed directly from disk in native Rust (symphonia decode + Rust DSP). No REAPER track was created or touched."));
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("analyze_file worker failed: {e}"))?
}

fn octaves_from_q(q: f64) -> f64 {
    let q = q.max(0.1);
    let u = 1.0 / (2.0 * q);
    (2.0 / std::f64::consts::LN_2) * (u + (u * u + 1.0).sqrt()).ln()
}

pub async fn compare_to_reference(
    bridge: &BridgeClient,
    p: CompareReferenceParams,
) -> Result<Value, String> {
    let ref_path = p.reference_path.trim().to_string();
    if ref_path.is_empty() || !std::path::Path::new(&ref_path).is_file() {
        return Err(format!("Reference audio file not found: {ref_path}"));
    }
    let mix_ti = p.mix_track_index.unwrap_or(-1);
    if mix_ti < -1 {
        return Err("mix_track_index must be >= -1 (-1 = master)".into());
    }
    if let (Some(s), Some(e)) = (p.mix_start_time, p.mix_end_time)
        && (s < 0.0 || e <= s)
    {
        return Err("mix_end_time must be later than mix_start_time and both >= 0".into());
    }
    if p.mix_start_time.is_some() != p.mix_end_time.is_some() {
        return Err("Give mix_start_time and mix_end_time together (or neither)".into());
    }
    let resolution = match p.resolution.as_deref() {
        Some("1/3") => "1/3".to_string(),
        _ => "1/1".to_string(),
    };

    if let Some(sec) = p.seconds
        && (!sec.is_finite() || sec <= 0.0)
    {
        return Err("seconds must be a finite number > 0".into());
    }
    for (label, v) in [
        ("reference_start_time", p.reference_start_time),
        ("reference_end_time", p.reference_end_time),
    ] {
        if let Some(x) = v
            && (!x.is_finite() || x < 0.0)
        {
            return Err(format!("{label} must be a finite number >= 0"));
        }
    }
    if let (Some(rs), Some(re)) = (p.reference_start_time, p.reference_end_time)
        && re <= rs
    {
        return Err("reference_end_time must be later than reference_start_time".into());
    }

    let mix_max_len = if p.mix_start_time.is_some() {
        None
    } else {
        Some(p.seconds.unwrap_or(60.0).clamp(5.0, 300.0))
    };
    let dir = TempDirGuard::new("compare_ref")?;
    let (mix_wav, mix_win, mix_target_label) = if mix_ti == -1 {
        let win = compute_window(
            bridge,
            -1,
            None,
            p.mix_start_time,
            p.mix_end_time,
            mix_max_len,
        )
        .await?;
        let out_path = dir.join("mix_master.wav");
        let mut args = json!({
            "output_path": out_path, "start_time": win.start, "end_time": win.end,
            "tail_seconds": 0, "overwrite": true, "format_code": "evaw",
            "skip_postprocessing": true, "delay_seconds": 0
        });
        if let Some(excl) = &p.exclude_track_indices {
            args["exclude_track_indices"] = json!(excl);
        }
        bridge_call(bridge, "render.project", args, None, false, 300).await?;
        (audio_dsp::read_wav(&out_path)?, win, "master".to_string())
    } else {
        let win = compute_window(
            bridge,
            mix_ti,
            None,
            p.mix_start_time,
            p.mix_end_time,
            mix_max_len,
        )
        .await?;
        let res = render_stems(bridge, &[mix_ti], win.start, win.end, &dir, false).await?;
        let stems = res
            .get("stems")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let file = stems
            .iter()
            .find_map(|s| s.get("file").and_then(Value::as_str))
            .ok_or("Stem render returned no file for mix track")?;
        let wav = audio_dsp::read_wav(file)?;
        (wav, win, format!("track {mix_ti}"))
    };

    let mix_dur_actual = mix_wav.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64
        / mix_wav.sample_rate.max(1) as f64;
    let mix_ti_for_eq = mix_ti;
    let mix_an_owned = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let w = audio_dsp::WavData {
            sample_rate: mix_wav.sample_rate,
            channels: mix_wav.channels,
        };
        Ok(analyze_wav_all(&w, &resolution))
    })
    .await
    .map_err(|e| format!("Mix analysis task failed: {e}"))??;

    let mix_lufs = mix_an_owned["loudness"]["integrated_lufs"].as_f64().unwrap_or(-70.0);
    let mix_window_explicit = p.mix_start_time.is_some();
    let ref_start_arg = p.reference_start_time;
    let ref_end_arg = p.reference_end_time;
    let ref_clone = ref_path.clone();
    let (ref_an, ref_win_start, ref_win_end, ref_dur_actual, ref_total_duration, ref_matched) =
        tokio::task::spawn_blocking(move || -> Result<_, String> {
            let raw = audio_dsp::read_audio_file(&ref_clone)?;
            let sr = raw.sample_rate.max(1) as f64;
            let raw_total = raw.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr;
            if ref_start_arg.is_none() && ref_end_arg.is_none() && mix_window_explicit {
                let w_dur = mix_dur_actual.min(raw_total);
                if w_dur >= 0.1 && w_dur < raw_total - 0.05 {
                    let span = raw_total - w_dur;
                    let coarse_n = 32usize;
                    let coarse_step = span / coarse_n as f64;
                    let lufs_at = |s: f64| -> f64 {
                        audio_dsp::trim_wav(&raw, Some(s), Some(s + w_dur))
                            .ok()
                            .map(|w| {
                                audio_dsp::loudness(&w.channels, w.sample_rate)["integrated_lufs"]
                                    .as_f64()
                                    .unwrap_or(-70.0)
                            })
                            .unwrap_or(-70.0)
                    };
                    let mut best_s = 0.0;
                    let mut best_lufs = f64::INFINITY;
                    for k in 0..=coarse_n {
                        let s = (k as f64 * coarse_step).min(span);
                        let l = lufs_at(s);
                        if (l - mix_lufs).abs() < (best_lufs - mix_lufs).abs() {
                            best_lufs = l;
                            best_s = s;
                        }
                    }
                    for j in 0..=8 {
                        let s = (best_s - coarse_step / 2.0 + coarse_step * (j as f64 / 8.0))
                            .clamp(0.0, span);
                        let l = lufs_at(s);
                        if (l - mix_lufs).abs() < (best_lufs - mix_lufs).abs() {
                            best_lufs = l;
                            best_s = s;
                        }
                    }
                    let w = audio_dsp::trim_wav(&raw, Some(best_s), Some(best_s + w_dur))?;
                    let d = w.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr;
                    return Ok((
                        analyze_wav_all(&w, "1/3"),
                        best_s,
                        best_s + d,
                        d,
                        raw_total,
                        true,
                    ));
                }
            }
            let w = audio_dsp::trim_wav(&raw, ref_start_arg, ref_end_arg)?;
            let d = w.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr;
            let ws = ref_start_arg.unwrap_or(0.0).min(raw_total);
            Ok((
                analyze_wav_all(&w, "1/3"),
                ws,
                (ws + d).min(raw_total),
                d,
                raw_total,
                false,
            ))
        })
        .await
        .map_err(|e| format!("Reference analysis task failed: {e}"))??;

    let ref_lufs = ref_an["loudness"]["integrated_lufs"].as_f64().unwrap_or(-70.0);
    let ref_lra = ref_an["loudness"]["loudness_range_lu"].as_f64().unwrap_or(0.0);
    let mix_lra = mix_an_owned["loudness"]["loudness_range_lu"].as_f64().unwrap_or(0.0);
    let ref_crest = ref_an["dynamics"]["crest_factor_db"].as_f64().unwrap_or(0.0);
    let mix_crest = mix_an_owned["dynamics"]["crest_factor_db"].as_f64().unwrap_or(0.0);
    let lufs_delta = mix_lufs - ref_lufs;
    let suggested_offset = ref_lufs - mix_lufs;

    let zone_meta = [
        ("sub", 60.0, 1.0),
        ("low_mid", 250.0, 1.0),
        ("mid", 1000.0, 1.4),
        ("presence", 3500.0, 1.0),
        ("air", 8000.0, 1.0),
    ];
    let mut zones_cmp = serde_json::Map::new();
    let mut zone_diffs: Vec<(f64, String, f64, f64, f64, f64)> = Vec::new();
    for (name, freq_hz, bw_oct) in zone_meta {
        let rz = &ref_an["perceptual_zones"][name];
        let mz = &mix_an_owned["perceptual_zones"][name];
        let ref_db = rz.get("dbfs").and_then(Value::as_f64).unwrap_or(-120.0);
        let mix_db = mz.get("dbfs").and_then(Value::as_f64).unwrap_or(-120.0);
        let ref_sh = rz.get("share_pct").and_then(Value::as_f64).unwrap_or(0.0);
        let mix_sh = mz.get("share_pct").and_then(Value::as_f64).unwrap_or(0.0);
        let tonal_delta = (mix_db - mix_lufs) - (ref_db - ref_lufs);
        zones_cmp.insert(
            name.to_string(),
            json!({
                "range_hz": rz.get("range_hz"),
                "mix_share_pct": r1(mix_sh), "reference_share_pct": r1(ref_sh),
                "share_delta_pp": r1(mix_sh - ref_sh),
                "tonal_delta_db_vs_ref_loudness": r1(tonal_delta),
            }),
        );
        zone_diffs.push((
            tonal_delta.abs(),
            name.to_string(),
            freq_hz,
            bw_oct,
            tonal_delta,
            mix_sh,
        ));
    }
    zone_diffs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut eq_suggestions: Vec<Value> = Vec::new();
    let mut slot = 0i64;
    for (_, name, freq_hz, bw_oct, delta, _) in zone_diffs {
        if eq_suggestions.len() >= 4 {
            break;
        }
        if delta.abs() < 2.5 {
            continue;
        }
        let gain = (-0.5 * delta).clamp(-6.0, 6.0);
        let gain = (gain * 10.0).round() / 10.0;
        let bw = (bw_oct * 100.0).round() / 100.0;
        let action = if gain < 0.0 {
            "reduce excess"
        } else {
            "add missing"
        };
        let mut calls = vec![
            json!({"track_index": mix_ti_for_eq, "band": slot, "freq_hz": freq_hz}),
            json!({"track_index": mix_ti_for_eq, "band": slot, "gain_db": gain}),
            json!({"track_index": mix_ti_for_eq, "band": slot, "bw_octaves": bw}),
        ];
        for c in &mut calls {
            c["fx_index"] = json!(-1);
        }
        eq_suggestions.push(json!({
            "zone": name,
            "band_position": slot,
            "freq_hz": freq_hz,
            "gain_db": gain,
            "bw_octaves": bw,
            "reason": format!("{action} {name} zone energy: tonal delta vs reference is {:+.1} dB (loudness-compensated)", delta),
            "fx_eq_set_band_calls": calls,
        }));
        slot += 1;
    }
    // Add narrow resonance candidates present in the mix but stronger than in reference.
    if let Some(mres) = mix_an_owned["resonances"].as_array() {
        for r in mres.iter().take(4) {
            if eq_suggestions.len() >= 6 || slot > 5 {
                break;
            }
            let ex = r.get("excess_db").and_then(Value::as_f64).unwrap_or(0.0);
            let f_hz = r.get("freq_hz").and_then(Value::as_f64).unwrap_or(1000.0);
            if ex < 7.0
                || eq_suggestions
                    .iter()
                    .any(|s| (s["freq_hz"].as_f64().unwrap_or(0.0) - f_hz).abs() / f_hz < 0.2)
            {
                continue;
            }
            let q = r.get("estimated_q").and_then(Value::as_f64).unwrap_or(5.0);
            let bw = (octaves_from_q(q)).clamp(0.15, 1.5);
            let bw = (bw * 100.0).round() / 100.0;
            let gain = (-0.45 * ex).clamp(-6.0, -2.0);
            let gain = (gain * 10.0).round() / 10.0;
            let calls = vec![
                json!({"track_index": mix_ti_for_eq, "fx_index": -1, "band": slot, "freq_hz": f_hz}),
                json!({"track_index": mix_ti_for_eq, "fx_index": -1, "band": slot, "gain_db": gain}),
                json!({"track_index": mix_ti_for_eq, "fx_index": -1, "band": slot, "bw_octaves": bw}),
            ];
            eq_suggestions.push(json!({
                "zone": "narrow_resonance",
                "band_position": slot,
                "freq_hz": f_hz,
                "gain_db": gain,
                "bw_octaves": bw,
                "reason": format!("Mix has a narrow resonance at {:.0} Hz (+{:.1} dB above local median, Q≈{:.1}); narrow cut candidate", f_hz, ex, q),
                "fx_eq_set_band_calls": calls,
            }));
            slot += 1;
        }
    }

    let window_duration_mismatch =
        (mix_dur_actual - ref_dur_actual).abs() > (0.05 * mix_dur_actual.max(ref_dur_actual)).max(0.5);
    let lra_comparison_meaningful =
        !window_duration_mismatch && mix_dur_actual >= 30.0 && ref_dur_actual >= 30.0;
    let dynamics_note = if !lra_comparison_meaningful {
        if window_duration_mismatch {
            "LRA comparison is not used for compression advice: mix and reference windows have different durations. Compare crest factor / tonal deltas on matched windows instead (explicit reference_start_time/reference_end_time or auto-matched window when reference window is omitted)."
        } else {
            "LRA comparison is not used for compression advice: window is shorter than 30s (LRA depends on macro-dynamics over long spans). Use crest_delta_db / micro-crest density and perceptual_zones tonal deltas for short-window diagnostics instead."
        }
    } else if mix_crest < ref_crest - 2.0 {
        "Mix crest factor is >2 dB lower than the reference: mix appears more compressed / peak-limited than reference."
    } else if mix_lra < ref_lra - 3.0 {
        "Mix loudness range (LRA) is narrower than the reference over comparable long windows: check bus compression amount if sustained sections sound flattened."
    } else {
        "Dynamics (crest factor and LRA) are broadly comparable to reference over comparable long windows."
    };

    let effective_window = json!({
        "mix": {"start_seconds": r2(mix_win.start), "end_seconds": r2(mix_win.end), "duration_seconds": r2(mix_dur_actual)},
        "reference": {"start_seconds": r2(ref_win_start), "end_seconds": r2(ref_win_end), "duration_seconds": r2(ref_dur_actual)},
        "reference_file_duration_seconds": r2(ref_total_duration),
        "window_duration_mismatch": window_duration_mismatch,
    });
    let mut ignored_arguments: Vec<&str> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    if p.seconds.is_some() && mix_window_explicit {
        ignored_arguments.push("seconds");
        warnings.push("seconds was ignored because explicit mix_start_time/mix_end_time were given (mix_end_time takes precedence).".into());
    }
    if window_duration_mismatch {
        warnings.push(format!(
            "Comparing windows of different durations (mix {:.2}s vs reference {:.2}s): LUFS and especially LRA comparisons can be misleading.",
            mix_dur_actual, ref_dur_actual
        ));
    }

    Ok(json!({
        "ok": true, "engine": "rust_native_dsp",
        "reference_path": ref_path,
        "mix_target": mix_target_label,
        "mix_track_index": mix_ti,
        "mix_window": {"start": mix_win.start, "end": mix_win.end},
        "effective_window": effective_window,
        "source_window": effective_window,
        "reference_matched_window": if ref_matched { json!({"start_seconds": r2(ref_win_start), "end_seconds": r2(ref_win_end)}) } else { Value::Null },
        "window_duration_mismatch": window_duration_mismatch,
        "ignored_arguments": ignored_arguments,
        "warnings": warnings,
        "loudness": {
            "mix_lufs": mix_lufs, "reference_lufs": ref_lufs,
            "delta_lufs_mix_minus_ref": r2(lufs_delta),
            "suggested_master_offset_db": r2(suggested_offset),
        },
        "dynamics_comparison": {
            "mix_lra": mix_lra, "reference_lra": ref_lra, "lra_delta": r1(mix_lra - ref_lra),
            "mix_crest_factor_db": mix_crest, "reference_crest_factor_db": ref_crest,
            "crest_delta_db": r1(mix_crest - ref_crest),
            "lra_comparison_meaningful": lra_comparison_meaningful,
            "note": dynamics_note,
        },
        "perceptual_zones_comparison": Value::Object(zones_cmp),
        "recommendations": {
            "master_gain_offset_db": r2(suggested_offset),
            "reaeq_suggestions_on_master": eq_suggestions,
            "application_note": "Apply gain via master volume (bridge command track.set_volume with track_index -1, or track_batch_configure) and apply each fx_eq_set_band_calls list sequentially with fx_eq_set_band. fx_index=-1 auto-finds ReaEQ on the track (or master track_index -1) and adds a default ReaEQ if none is present.",
        },
        "reference_metrics": ref_an,
        "mix_metrics": mix_an_owned,
    }))
}

pub async fn render_spectrogram(
    bridge: &BridgeClient,
    p: RenderSpectrogramParams,
) -> Result<Value, String> {
    if p.path.is_some() && p.track_index.is_some() {
        return Err("Provide either path or track_index, not both".into());
    }
    let (wav, label) = if let Some(path) = &p.path {
        let path_c = path.clone();
        let s = p.start_time;
        let e = p.end_time;
        let raw = tokio::task::spawn_blocking(move || {
            let w = audio_dsp::read_audio_file(&path_c)?;
            audio_dsp::trim_wav(&w, s, e)
        })
        .await
        .map_err(|e| format!("Audio load worker failed: {e}"))??;
        (raw, format!("file {path}"))
    } else {
        let ti = p.track_index.ok_or("Give either path or track_index")?;
        if ti < 0 {
            return Err("track_index must be >= 0 (or provide path for file analysis)".into());
        }
        let win = compute_window(bridge, ti, None, p.start_time, p.end_time, Some(120.0)).await?;
        let dir = TempDirGuard::new("spec")?;
        let res = render_stems(bridge, &[ti], win.start, win.end, &dir, false).await?;
        let stems = res
            .get("stems")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let file = stems
            .iter()
            .find_map(|s| s.get("file").and_then(Value::as_str))
            .ok_or("Stem render returned no file")?;
        let w = audio_dsp::read_wav(file)?;
        (w, format!("track {ti}"))
    };
    let sr = wav.sample_rate;
    let f_min = p.f_min.unwrap_or(20.0);
    let f_max = p.f_max.unwrap_or(20_000.0).min(sr as f64 / 2.0);
    if !f_min.is_finite() || !f_max.is_finite() || f_min <= 0.0 || f_max <= f_min {
        return Err("Require 0 < f_min < f_max".into());
    }
    let width = p.width.unwrap_or(960).clamp(128, 4096) as usize;
    let height = p.height.unwrap_or(480).clamp(128, 2048) as usize;
    let out_path = match &p.output_path {
        Some(op) if !op.trim().is_empty() => op.clone(),
        _ => std::env::temp_dir()
            .join(format!("spectrogram_{}.png", Uuid::new_v4().simple()))
            .to_string_lossy()
            .replace('\\', "/"),
    };
    if let Some(parent) = std::path::Path::new(&out_path).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create output folder: {e}"))?;
    }
    let info = tokio::task::spawn_blocking(move || {
        audio_dsp::render_spectrogram_png(&wav.channels, sr, f_min, f_max, width, height, &out_path)
    })
    .await
    .map_err(|e| format!("Spectrogram worker failed: {e}"))??;
    let mut out = info;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("source".into(), json!(label));
    }
    Ok(out)
}

pub async fn detect_bpm_for_file(p: DetectAudioBpmParams) -> Result<Value, String> {
    let path = p.path.trim().to_string();
    if path.is_empty() || !std::path::Path::new(&path).is_file() {
        return Err(format!("Audio file not found: {path}"));
    }
    tokio::task::spawn_blocking(move || {
        let raw = audio_dsp::read_audio_file(&path)?;
        let wav = audio_dsp::trim_wav(&raw, p.start_time, p.end_time)?;
        let mut res = audio_dsp::detect_audio_bpm(&wav);
        let key = audio_dsp::detect_key(&wav.channels, wav.sample_rate);
        if let Some(obj) = res.as_object_mut() {
            obj.insert("path".into(), json!(path));
            obj.insert("key".into(), key["key"].clone());
            obj.insert("key_confidence".into(), key["confidence"].clone());
        }
        Ok(res)
    })
    .await
    .map_err(|e| format!("BPM worker failed: {e}"))?
}

pub async fn compare_tracks(
    bridge: &BridgeClient,
    p: CompareTracksParams,
) -> Result<Value, String> {
    let mut indices: Vec<i64> = Vec::new();
    if let Some(v) = &p.track_indices {
        indices.extend_from_slice(v);
    } else if let Some(v) = &p.tracks {
        let arr = v
            .as_array()
            .ok_or("tracks must be an array of track names or indices")?;
        for entry in arr {
            if let Some(i) = entry.as_i64() {
                indices.push(i);
            } else if let Some(name) = entry.as_str() {
                let (ti, _) = resolve_track(bridge, Some(name), None).await?;
                indices.push(ti);
            } else {
                return Err(
                    "tracks entries must be strings (track names) or integers (track indices)"
                        .into(),
                );
            }
        }
    }
    let mut dedup = Vec::new();
    for i in indices {
        if i < 0 {
            return Err("Track indices must be >= 0".into());
        }
        if !dedup.contains(&i) {
            dedup.push(i);
        }
    }
    if dedup.len() < 2 {
        return Err("compare_tracks needs at least two distinct tracks".into());
    }
    let seconds = p.seconds.unwrap_or(15.0).clamp(1.0, 45.0);
    let items = all_items(bridge, -1).await?;
    let target_spans: Vec<(f64, f64)> = items
        .iter()
        .filter(|it| {
            it.get("track_index")
                .and_then(Value::as_i64)
                .is_some_and(|ti| dedup.contains(&ti))
        })
        .filter_map(item_span)
        .collect();
    if target_spans.is_empty() {
        return Err("Selected tracks have no media items to compare".into());
    }
    let ws = target_spans
        .iter()
        .map(|sp| sp.0)
        .fold(f64::INFINITY, f64::min);
    let max_e = target_spans.iter().map(|sp| sp.1).fold(0.0f64, f64::max);
    let we = (ws + seconds).min(max_e);
    let win = Window { start: ws, end: we };
    let mut render_list = Vec::new();
    for &ti in &dedup {
        let has = items.iter().any(|it| {
            it.get("track_index").and_then(Value::as_i64) == Some(ti)
                && item_span(it)
                    .map(|(a, b)| b > win.start && a < win.end)
                    .unwrap_or(false)
        });
        if has {
            render_list.push(ti);
        }
    }
    if render_list.is_empty() {
        return Err("None of the tracks have items overlapping the comparison window".into());
    }

    let dir = TempDirGuard::new("compare")?;
    let res = render_stems(bridge, &render_list, win.start, win.end, &dir, false).await?;
    let stems = res
        .get("stems")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut summaries: Vec<Value> = Vec::new();
    for &ti in &dedup {
        if let Some(st) = stems
            .iter()
            .find(|s| s.get("track_index").and_then(Value::as_i64) == Some(ti))
        {
            let file = st.get("file").and_then(Value::as_str).unwrap_or("");
            let wav = audio_dsp::read_wav(file)?;
            let l = audio_dsp::loudness(&wav.channels, wav.sample_rate);
            let sp = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
            summaries.push(json!({
                "track_index": ti,
                "name": st.get("track_name").cloned().unwrap_or(json!("")),
                "loudness": l, "spectrum": sp,
                "integrated_lufs": l["integrated_lufs"],
                "rms_dbfs": sp["rms_dbfs"],
                "centroid_hz": sp["centroid_hz"],
            }));
        } else {
            summaries.push(json!({
                "track_index": ti, "silent": true,
                "name": "no items in window",
            }));
        }
    }

    let mut pairwise = Vec::new();
    let mut recs: Vec<String> = Vec::new();
    for i in 0..summaries.len() {
        for j in (i + 1)..summaries.len() {
            let a = &summaries[i];
            let b = &summaries[j];
            let la = a.get("integrated_lufs").and_then(Value::as_f64);
            let lb = b.get("integrated_lufs").and_then(Value::as_f64);
            let mut masking_bands = Vec::new();
            for hz in [63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0] {
                let da = band_db_at(a.get("spectrum").unwrap_or(&Value::Null), hz);
                let db = band_db_at(b.get("spectrum").unwrap_or(&Value::Null), hz);
                if (da - db).abs() >= 6.0 {
                    masking_bands.push(json!({
                        "hz": hz,
                        "louder_track_index": if da > db { a["track_index"].clone() } else { b["track_index"].clone() },
                        "delta_db": ((da - db) * 10.0).round() / 10.0,
                    }));
                }
            }
            let lufs_diff = match (la, lb) {
                (Some(x), Some(y)) => json!(((x - y) * 100.0).round() / 100.0),
                _ => Value::Null,
            };
            if masking_bands.len() >= 2 {
                recs.push(format!(
                    "Tracks {} and {} compete strongly in {} octave band(s); consider EQ carving or level/pan separation.",
                    a["track_index"], b["track_index"], masking_bands.len()
                ));
            }
            pairwise.push(json!({
                "track_a": a["track_index"], "track_b": b["track_index"],
                "lufs_delta_a_minus_b": lufs_diff,
                "band_level_advantage_bands": masking_bands,
            }));
        }
    }
    if recs.is_empty() {
        recs.push("No severe octave-band dominance gaps (>6 dB) found between compared tracks in this window.".into());
    }
    Ok(json!({
        "ok": true, "engine": "rust_native_dsp",
        "window": {"start": win.start, "end": win.end},
        "tracks": summaries, "pairwise": pairwise, "recommendations": recs,
        "note": "Spectral level comparison and balance/masking heuristics computed natively in Rust on isolated track stems.",
    }))
}

fn mcp_to_bridge_command(command_type: &str) -> String {
    match command_type {
        "item_batch_apply" => return "item.apply_batch".to_string(),
        "tempo_batch_apply" => return "tempo.apply_batch".to_string(),
        "marker_batch_apply" => return "markers.apply".to_string(),
        "track_batch_configure" => return "tracks.configure".to_string(),
        "envelope_batch_apply" => return "automation.apply".to_string(),
        "send_batch_create" => return "routing.apply".to_string(),
        "fx_sidechain_setup" => return "sidechain.setup".to_string(),
        _ => {}
    }
    if command_type.contains('.') {
        return command_type.to_string();
    }
    if let Some(idx) = command_type.find('_') {
        let prefix = &command_type[..idx];
        let rest = &command_type[idx + 1..];
        if matches!(
            prefix,
            "fx" | "track"
                | "item"
                | "send"
                | "project"
                | "transport"
                | "midi"
                | "marker"
                | "tempo"
                | "envelope"
                | "take"
        ) {
            return format!("{prefix}.{rest}");
        }
    }
    command_type.to_string()
}

fn render_metrics_for_track_file(file: &str) -> Result<Value, String> {
    let wav = audio_dsp::read_wav(file)?;
    let l = audio_dsp::loudness(&wav.channels, wav.sample_rate);
    let sp = audio_dsp::spectrum(&wav.channels, wav.sample_rate);
    Ok(json!({
        "lufs_i": l["integrated_lufs"],
        "lufs_s_max": l["short_term_max_lufs"],
        "lra": l["loudness_range_lu"],
        "peak_db": l["sample_peak_dbfs"],
        "true_peak": l["true_peak_dbtp"],
        "rms_db": sp["rms_dbfs"],
        "centroid_hz": sp["centroid_hz"],
        "tilt_db_per_octave": sp["tilt_db_per_octave"],
        "correlation": sp["correlation"],
        "bands": sp["bands"],
        "silent": l["silent"],
    }))
}

async fn render_one_track_metrics(
    bridge: &BridgeClient,
    ti: i64,
    s: f64,
    e: f64,
    tag: &str,
) -> Result<Value, String> {
    let dir = TempDirGuard::new(tag)?;
    let res = render_stems(bridge, &[ti], s, e, &dir, false).await?;
    let stems = res
        .get("stems")
        .and_then(Value::as_array)
        .ok_or("render.stems returned no stems")?;
    let file = stems
        .iter()
        .find_map(|st| st.get("file").and_then(Value::as_str))
        .ok_or("Stem render produced no file")?;
    render_metrics_for_track_file(file)
}

pub async fn verify_change(bridge: &BridgeClient, p: VerifyChangeParams) -> Result<Value, String> {
    if !p.payload.is_object() {
        return Err("payload must be an object".into());
    }
    if p.command_type.trim().is_empty() {
        return Err("command_type is required".into());
    }
    let (ti, tname) = resolve_track(bridge, p.track.as_deref(), p.track_index).await?;
    let seconds = p.seconds.unwrap_or(10.0).clamp(1.0, 60.0);
    let win = compute_window(bridge, ti, None, None, None, Some(seconds)).await?;
    let before = render_one_track_metrics(bridge, ti, win.start, win.end, "verify_before").await?;
    let command = mcp_to_bridge_command(p.command_type.trim());
    let mut payload = p.payload.clone();
    if let Some(obj) = payload.as_object_mut()
        && !obj.contains_key("track_index")
        && !command.starts_with("project.")
        && !command.starts_with("transport.")
    {
        obj.insert("track_index".into(), json!(ti));
    }

    if p.dry_run.unwrap_or(false) {
        return Ok(json!({
            "ok": true, "status": "DRY_RUN", "dry_run": true,
            "track_index": ti, "track_name": tname, "command": command,
            "payload": payload, "window": {"start": win.start, "end": win.end},
            "baseline": before,
            "note": "Dry run: baseline measured; command was not executed.",
        }));
    }

    let applied = bridge_call(
        bridge,
        &command,
        payload.clone(),
        Some("MCP: verify_change"),
        false,
        120,
    )
    .await;
    let after_res = render_one_track_metrics(bridge, ti, win.start, win.end, "verify_after").await;

    match (applied, after_res) {
        (Ok(cmd_out), Ok(after)) => {
            let keys = [
                "lufs_i",
                "lra",
                "peak_db",
                "true_peak",
                "rms_db",
                "centroid_hz",
                "tilt_db_per_octave",
                "correlation",
            ];
            let mut delta = Map::new();
            for k in keys {
                if let (Some(x), Some(y)) = (before[k].as_f64(), after[k].as_f64()) {
                    delta.insert(
                        format!("{k}_delta"),
                        json!(((y - x) * 1000.0).round() / 1000.0),
                    );
                }
            }
            Ok(json!({
                "ok": true, "status": "VERIFIED",
                "track_index": ti, "track_name": tname,
                "command": command, "command_result": cmd_out,
                "window": {"start": win.start, "end": win.end},
                "before": before, "after": after, "delta": Value::Object(delta),
                "note": "Measured before and after isolated renders compared natively; mutation wrapped in named undo MCP: verify_change.",
            }))
        }
        (Err(e), _) => Ok(json!({
            "ok": false, "status": "UNVERIFIED",
            "track_index": ti, "command": command,
            "error": serde_json::from_str::<Value>(&e).unwrap_or_else(|_| json!(e)),
            "baseline": before,
            "note": "Command returned an error; do NOT blindly retry — read project state first.",
        })),
        (_, Err(me)) => Ok(json!({
            "ok": false, "status": "UNVERIFIED_AFTER",
            "track_index": ti, "command": command, "measure_error": me,
            "baseline": before,
            "note": "Command was applied but after-render failed. Inspect track state; do not auto-retry.",
        })),
    }
}

async fn set_fx_param_norm(
    bridge: &BridgeClient,
    ti: i64,
    fx_index: i64,
    param_idx: i64,
    norm: f64,
) -> Result<Value, String> {
    bridge_call(
        bridge,
        "fx.set_param",
        json!({
            "track_index": ti, "fx_index": fx_index,
            "param": param_idx, "normalized_value": norm.clamp(0.0, 1.0),
        }),
        Some("MCP: fx_tune_param"),
        false,
        30,
    )
    .await
}

pub async fn fx_tune_param(bridge: &BridgeClient, p: TuneParamParams) -> Result<Value, String> {
    let (ti, tname) = resolve_track(bridge, p.track.as_deref(), p.track_index).await?;
    if p.fx_name_contains.is_some() && p.fx_index.is_some() {
        return Err("Provide ONE FX selector: fx_name_contains or fx_index, not both".into());
    }
    let fx_chain = bridge_call(
        bridge,
        "fx.get_chain",
        json!({"track_index": ti}),
        None,
        false,
        20,
    )
    .await?;
    let chain = fx_chain
        .get("fx_chain")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let fx_index: i64 = if let Some(fi) = p.fx_index {
        fi
    } else if let Some(needle) = &p.fx_name_contains {
        let needle_l = needle.to_lowercase();
        let hits: Vec<i64> = chain
            .iter()
            .filter(|e| {
                e.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle_l)
            })
            .filter_map(|e| e.get("index").and_then(Value::as_i64))
            .collect();
        if hits.len() != 1 {
            return Err(format!(
                "fx_name_contains '{needle}' matched {} FX (need exactly 1)",
                hits.len()
            ));
        }
        hits[0]
    } else {
        return Err("fx_name_contains or fx_index is required".into());
    };
    if fx_index < 0 || fx_index as usize >= chain.len() {
        return Err(format!(
            "fx_index {fx_index} out of range (track has {} FX)",
            chain.len()
        ));
    }

    let params_data = bridge_call(
        bridge,
        "fx.get_params",
        json!({"track_index": ti, "fx_index": fx_index, "max_results": 2000}),
        None,
        false,
        20,
    )
    .await?;
    let params = params_data
        .get("params")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut param_sel: Option<Value> = p.param.clone();
    if param_sel.is_none() {
        if let Some(pi) = p.param_index {
            param_sel = Some(json!(pi));
        } else if let Some(ref pn) = p.param_name_contains {
            param_sel = Some(json!(pn));
        }
    }
    let param_sel = param_sel.ok_or("param_index, param_name_contains or param is required")?;
    let param_idx: i64 = if let Some(i) = param_sel.as_i64() {
        i
    } else if let Some(name) = param_sel.as_str() {
        if let Ok(n) = name.parse::<i64>() {
            n
        } else {
            let needle = name.to_lowercase();
            let hits: Vec<i64> = params
                .iter()
                .filter(|p| {
                    p.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                })
                .filter_map(|p| p.get("index").and_then(Value::as_i64))
                .collect();
            if hits.len() != 1 {
                return Err(format!(
                    "Parameter selector '{name}' matched {} params (need exactly 1)",
                    hits.len()
                ));
            }
            hits[0]
        }
    } else {
        return Err("param selector must be integer or string".into());
    };

    let param_entry = params
        .iter()
        .find(|p| p.get("index").and_then(Value::as_i64) == Some(param_idx))
        .ok_or_else(|| format!("param_index {param_idx} not found in fx.get_params readback"))?;
    let param_name = param_entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let original_value = param_entry
        .get("normalized_value")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);

    let target_obj = p.target.as_object().ok_or(
        "target must be an object like {\"metric\":\"lufs_i\",\"delta\":-3,\"tolerance\":0.5}",
    )?;
    let metric = target_obj
        .get("metric")
        .and_then(Value::as_str)
        .unwrap_or("lufs_i");
    if !matches!(
        metric,
        "lufs_i"
            | "lufs_s_max"
            | "rms_db"
            | "peak_db"
            | "true_peak"
            | "centroid_hz"
            | "lra"
            | "band_db"
    ) {
        return Err("target.metric must be one of lufs_i, lufs_s_max, rms_db, peak_db, true_peak, centroid_hz, lra, band_db".into());
    }
    let band_freq = target_obj
        .get("freq_hz")
        .or_else(|| target_obj.get("band_hz"))
        .and_then(Value::as_f64)
        .unwrap_or(250.0);
    if metric == "band_db" && (!band_freq.is_finite() || band_freq <= 0.0) {
        return Err("band_db target requires a positive freq_hz".into());
    }
    let tolerance = target_obj
        .get("tolerance")
        .and_then(Value::as_f64)
        .unwrap_or(0.5)
        .abs()
        .max(1e-6);

    let seconds = p.seconds.unwrap_or(10.0).clamp(1.0, 60.0);
    let win = compute_window(bridge, ti, None, None, None, Some(seconds)).await?;
    let metric_of = |m: &Value| -> f64 {
        if metric == "band_db" {
            return m
                .get("bands")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .min_by(|a, b| {
                    let fa = a.get("hz").and_then(Value::as_f64).unwrap_or(0.0);
                    let fb = b.get("hz").and_then(Value::as_f64).unwrap_or(0.0);
                    (fa - band_freq)
                        .abs()
                        .partial_cmp(&(fb - band_freq).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .and_then(|b| b.get("dbfs"))
                .and_then(Value::as_f64)
                .unwrap_or(-120.0);
        }
        let key = match metric {
            "lufs_i" => "lufs_i",
            "lufs_s_max" => "lufs_s_max",
            "rms_db" => "rms_db",
            "peak_db" => "peak_db",
            "true_peak" => "true_peak",
            "lra" => "lra",
            _ => "centroid_hz",
        };
        m[key].as_f64().unwrap_or(0.0)
    };

    let baseline_metrics =
        render_one_track_metrics(bridge, ti, win.start, win.end, "tune_base").await?;
    let baseline_val = metric_of(&baseline_metrics);
    let target_value = if let Some(v) = target_obj.get("value").and_then(Value::as_f64) {
        v
    } else if let Some(d) = target_obj.get("delta").and_then(Value::as_f64) {
        baseline_val + d
    } else {
        return Err(
            "target needs either 'delta' (relative change) or 'value' (absolute metric target)"
                .into(),
        );
    };

    if p.dry_run.unwrap_or(false) {
        return Ok(json!({
            "ok": true, "dry_run": true, "status": "DRY_RUN",
            "track_index": ti, "track_name": tname, "fx_index": fx_index,
            "param_index": param_idx, "param_name": param_name,
            "original_value": original_value, "baseline": baseline_metrics,
            "target": {"metric": metric, "value": target_value, "tolerance": tolerance},
            "note": "Dry run: baseline measured and parameter resolved; no parameter writes made.",
        }));
    }

    let mut iterations: Vec<Value> = Vec::new();
    let mut best_x = original_value;
    let mut best_err = (baseline_val - target_value).abs();
    let mut history: Vec<(f64, f64)> = vec![(original_value, baseline_val)];

    let initial_step = if (baseline_val - target_value).abs() < 1e-9 {
        0.0
    } else {
        0.1
    };
    if initial_step > 0.0 {
        let probe_x = (original_value + 0.05).min(1.0);
        if probe_x != original_value {
            set_fx_param_norm(bridge, ti, fx_index, param_idx, probe_x).await?;
            let m = render_one_track_metrics(bridge, ti, win.start, win.end, "tune_probe").await?;
            let y = metric_of(&m);
            history.push((probe_x, y));
            let err = (y - target_value).abs();
            iterations.push(json!({"iteration": 1, "normalized_value": probe_x, "measured": y, "abs_error": err}));
            if err < best_err {
                best_err = err;
                best_x = probe_x;
            }
        }
    }

    for it_num in 2..=6 {
        if best_err <= tolerance {
            break;
        }
        // Secant / linear interpolation from the two closest surrounding points, else binary search on bracket.
        let mut sorted_h = history.clone();
        sorted_h.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut next_x: Option<f64> = None;
        for w in sorted_h.windows(2) {
            let (x0, y0) = w[0];
            let (x1, y1) = w[1];
            if (y0 <= target_value && target_value <= y1)
                || (y1 <= target_value && target_value <= y0)
            {
                next_x = if (y1 - y0).abs() > 1e-9 {
                    Some(x0 + (target_value - y0) * (x1 - x0) / (y1 - y0))
                } else {
                    Some(0.5 * (x0 + x1))
                };
                break;
            }
        }
        let nx = match next_x {
            Some(v) => v.clamp(0.0, 1.0),
            None => {
                // Monotonic extrapolation direction from last two samples or expand from best_x.
                let last = sorted_h
                    .last()
                    .copied()
                    .unwrap_or((original_value, baseline_val));
                let step_dir = if target_value > baseline_val {
                    1.0
                } else {
                    -1.0
                };
                let _ = last;
                (best_x + step_dir * 0.25).clamp(0.0, 1.0)
            }
        };
        let nx = (nx * 1_000_000.0).round() / 1_000_000.0;
        if history.iter().any(|&(hx, _)| (hx - nx).abs() < 1e-5) {
            break;
        }
        set_fx_param_norm(bridge, ti, fx_index, param_idx, nx).await?;
        let m = render_one_track_metrics(bridge, ti, win.start, win.end, "tune_iter").await?;
        let y = metric_of(&m);
        let err = (y - target_value).abs();
        iterations.push(
            json!({"iteration": it_num, "normalized_value": nx, "measured": y, "abs_error": err}),
        );
        history.push((nx, y));
        if err < best_err {
            best_err = err;
            best_x = nx;
        }
    }

    // Apply best candidate and verify via FX readback + final render.
    set_fx_param_norm(bridge, ti, fx_index, param_idx, best_x).await?;
    let verify_params = bridge_call(
        bridge,
        "fx.get_params",
        json!({"track_index": ti, "fx_index": fx_index, "max_results": 2000}),
        None,
        false,
        20,
    )
    .await?;
    let final_readback_norm = verify_params
        .get("params")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|p| p.get("index").and_then(Value::as_i64) == Some(param_idx))
        .and_then(|p| {
            p.get("normalized_value")
                .and_then(Value::as_f64)
                .or_else(|| p.get("value").and_then(Value::as_f64))
        });

    let final_metrics =
        render_one_track_metrics(bridge, ti, win.start, win.end, "tune_final").await?;
    let final_val = metric_of(&final_metrics);
    let target_met = (final_val - target_value).abs() <= tolerance;
    Ok(json!({
        "ok": true,
        "status": if target_met { "OK" } else { "TARGET_NOT_REACHED" },
        "track_index": ti, "track_name": tname, "fx_index": fx_index,
        "param_index": param_idx, "param_name": param_name,
        "metric": metric, "target_value": target_value, "tolerance": tolerance,
        "original_value": original_value, "best_planned_normalized": best_x,
        "final_normalized_value": final_readback_norm,
        "baseline": baseline_metrics, "final": final_metrics,
        "final_measured_metric": final_val,
        "target_met": target_met, "iterations": iterations,
        "verified_readback": final_readback_norm.is_some(),
    }))
}

fn bridge_data_root() -> PathBuf {
    if let Ok(p) = std::env::var("REAPER_UNIFIED_BRIDGE_DIR")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p);
    }
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(appdata)
        .join("REAPER")
        .join("Scripts")
        .join("reaper_unified_bridge_data")
}

fn validate_job_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 80
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("job_id must be 1-80 characters of A-Z, a-z, 0-9, - or _".into());
    }
    Ok(())
}

fn map_role_pitch(map_val: &Value, role: &str, default_pitch: i64) -> i64 {
    if let Some(obj) = map_val.as_object() {
        let alias = match role {
            "hihat_closed" => "hat_c",
            "hihat_open" => "hat_o",
            "tom_high" => "tom1",
            "tom_mid" => "tom2",
            "tom_low" => "tom3",
            other => other,
        };
        for k in [role, alias] {
            if let Some(v) = obj.get(k).and_then(Value::as_i64) {
                return v.clamp(0, 127);
            }
        }
    }
    default_pitch
}

async fn insert_hits_into_midi(
    bridge: &BridgeClient,
    target_ti: i64,
    base_pos: f64,
    hits: &[DrumHit],
    map_val: &Value,
    undo_label: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let max_end = hits.iter().map(|h| h.end).fold(0.0f64, f64::max).max(0.25);
    let mut item_index: Option<i64> = None;
    if !dry_run {
        let it = bridge_call(
            bridge,
            "item.create_midi",
            json!({"track_index": target_ti, "position": base_pos, "length": max_end + 0.5}),
            Some(undo_label),
            false,
            30,
        )
        .await?;
        item_index = it
            .get("index")
            .or_else(|| it.get("item_index"))
            .and_then(Value::as_i64);
        if item_index.is_none() {
            return Err("item.create_midi returned no global item index".into());
        }
    }

    let mut notes = Vec::new();
    for h in hits {
        let pitch = map_role_pitch(map_val, &h.role, h.pitch);
        notes.push(json!({
            "pitch": pitch, "velocity": h.velocity, "channel": h.channel,
            "start": base_pos + h.start, "end": base_pos + h.end,
        }));
    }

    if dry_run {
        return Ok(json!({
            "dry_run": true, "target_track_index": target_ti, "position": base_pos,
            "notes_planned": notes.len(), "item_length_planned": max_end + 0.5,
        }));
    }
    let gi = item_index.unwrap_or(-1);
    let ins = bridge_call(
        bridge,
        "midi.insert_notes_batch",
        json!({"item_index": gi, "notes": serde_json::to_string(&notes).unwrap_or_else(|_| "[]".into()), "time_unit": "seconds"}),
        Some(undo_label),
        false,
        60,
    )
    .await?;
    Ok(json!({
        "item_index": gi, "target_track_index": target_ti,
        "notes_inserted": ins.get("inserted_count").cloned().unwrap_or(json!(notes.len())),
        "notes_on_item_readback": ins.get("total_notes").cloned().unwrap_or(Value::Null),
        "position": base_pos, "length": max_end + 0.5,
    }))
}

async fn load_or_recent_job(
    dir: &std::path::Path,
    job_id: Option<&str>,
) -> Result<(String, Value), String> {
    if let Some(id) = job_id {
        validate_job_id(id)?;
        let path = dir.join(format!("{id}.json"));
        let txt = std::fs::read_to_string(&path)
            .map_err(|e| format!("Cannot read transcription job {id}: {e}"))?;
        let v: Value = serde_json::from_str(&txt)
            .map_err(|e| format!("Corrupt transcription job {id}: {e}"))?;
        return Ok((id.to_string(), v));
    }
    let mut latest: Option<(u64, PathBuf)> = None;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if latest.as_ref().map(|(t, _)| mtime > *t).unwrap_or(true) {
                latest = Some((mtime, path));
            }
        }
    }
    let Some((_, path)) = latest else {
        return Err("No saved drum transcription jobs exist; run action='transcribe' first".into());
    };
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let txt = std::fs::read_to_string(&path).map_err(|e| format!("Cannot read job file: {e}"))?;
    let v: Value = serde_json::from_str(&txt).map_err(|e| format!("Bad job JSON: {e}"))?;
    Ok((id, v))
}

pub async fn audio_transcribe_drums(
    bridge: &BridgeClient,
    p: TranscribeDrumsParams,
) -> Result<Value, String> {
    let action = p.action.as_deref().unwrap_or("transcribe");
    let dir = bridge_data_root().join("transcriptions");
    let dry = p.dry_run.unwrap_or(false);

    if matches!(action, "get" | "status" | "result") {
        let (id, job) = load_or_recent_job(&dir, p.job_id.as_deref()).await?;
        return Ok(json!({"ok": true, "action": action, "job_id": id, "job": job}));
    }

    if action == "insert" {
        let (id, job) = load_or_recent_job(&dir, p.job_id.as_deref()).await?;
        let hits: Vec<DrumHit> = job["notes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|n| DrumHit {
                start: n["start"].as_f64().unwrap_or(0.0),
                end: n["end"].as_f64().unwrap_or(0.1),
                pitch: n["pitch"].as_i64().unwrap_or(36),
                velocity: n["velocity"].as_i64().unwrap_or(100),
                channel: n["channel"].as_i64().unwrap_or(9),
                role: n["role"].as_str().unwrap_or("").to_string(),
            })
            .collect();
        let target_ti = if let Some(t) = p.target_track_index {
            t
        } else if let Some(ref tn) = p.target_track {
            resolve_track(bridge, Some(tn), None).await?.0
        } else {
            job["source_track_index"].as_i64().unwrap_or(0)
        };
        if target_ti < 0 {
            return Err("Invalid target track".into());
        }
        let base_pos = job["window_start"].as_f64().unwrap_or(0.0);
        let map_val = p.map.clone().unwrap_or_else(|| job["map"].clone());
        let res = insert_hits_into_midi(
            bridge,
            target_ti,
            base_pos,
            &hits,
            &map_val,
            "MCP: audio_transcribe_drums",
            dry,
        )
        .await?;
        return Ok(json!({
            "ok": true, "action": "insert", "job_id": id, "dry_run": dry, "result": res,
        }));
    }

    if action != "transcribe" {
        return Err("action must be transcribe, get (or status/result), or insert".into());
    }

    // Resolve source item/track window.
    let (src_ti, item_gi) = if let Some(gi) = p.item_index {
        if gi < 0 {
            return Err("item_index must be >= 0".into());
        }
        let it = bridge_call(
            bridge,
            "item.get_info",
            json!({"item_index": gi}),
            None,
            false,
            20,
        )
        .await?;
        (
            it.get("track_index")
                .and_then(Value::as_i64)
                .ok_or("item has no track_index")?,
            Some(gi),
        )
    } else {
        let (ti, _) = resolve_track(bridge, p.track.as_deref(), p.track_index).await?;
        (ti, None)
    };
    let win = compute_window(
        bridge,
        src_ti,
        item_gi,
        p.start_time,
        p.end_time,
        p.seconds.map(|s| s.clamp(0.5, 300.0)),
    )
    .await?;
    let sens = p.sensitivity.unwrap_or(1.5).clamp(1.05, 5.0);
    let tempo = bridge_call(bridge, "project.get_info", json!({}), None, false, 20)
        .await
        .ok()
        .and_then(|v| v.get("bpm").and_then(Value::as_f64))
        .unwrap_or(120.0);

    let render_dir = TempDirGuard::new("transcribe")?;
    let stems_res = render_stems(bridge, &[src_ti], win.start, win.end, &render_dir, false).await?;
    let stems = stems_res
        .get("stems")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let file = stems
        .iter()
        .find_map(|s| s.get("file").and_then(Value::as_str))
        .ok_or("Stem render produced no file for drum transcription")?;
    let wav = audio_dsp::read_wav(file)?;
    let hits = audio_dsp::transcribe_drums(&wav.channels, wav.sample_rate, sens)?;

    let job_id = p
        .job_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("drums-{}", Uuid::new_v4().simple()));
    validate_job_id(&job_id)?;
    let map_val = p.map.clone().unwrap_or_else(|| json!({}));

    let mut notes_json: Vec<Value> = Vec::new();
    for h in &hits {
        notes_json.push(json!({
            "start": (h.start * 10000.0).round() / 10000.0,
            "end": (h.end * 10000.0).round() / 10000.0,
            "pitch": map_role_pitch(&map_val, &h.role, h.pitch),
            "base_pitch": h.pitch,
            "velocity": h.velocity,
            "channel": h.channel,
            "role": h.role,
        }));
    }
    let mut role_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for h in &hits {
        *role_counts.entry(h.role.clone()).or_insert(0) += 1;
    }

    let job = json!({
        "version": 1,
        "job_id": job_id,
        "engine": "rust_native_dsp_onset_band_spectral",
        "created_unix": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "source_track_index": src_ti,
        "window_start": win.start, "window_end": win.end, "tempo": tempo,
        "sensitivity": sens, "map": map_val,
        "notes_count": notes_json.len(), "role_counts": role_counts,
        "notes": notes_json,
        "note": "Native DSP onset + band-spectral heuristic transcription (pure Rust DSP, no external processes). Classification of cymbal/tom variants is heuristic; review on complex mixes.",
    });

    let mut insert_info: Value = Value::Null;
    if p.insert.unwrap_or(false) {
        let target_ti = if let Some(t) = p.target_track_index {
            t
        } else if let Some(ref tn) = p.target_track {
            resolve_track(bridge, Some(tn), None).await?.0
        } else {
            src_ti
        };
        insert_info = insert_hits_into_midi(
            bridge,
            target_ti,
            win.start,
            &hits,
            &map_val,
            "MCP: audio_transcribe_drums",
            dry,
        )
        .await?;
    }

    if !dry {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Cannot create transcriptions dir: {e}"))?;
        let path = dir.join(format!("{job_id}.json"));
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&job).unwrap_or_default())
            .map_err(|e| format!("Cannot write transcription job: {e}"))?;
        std::fs::rename(&tmp, &path)
            .map_err(|e| format!("Cannot finalize transcription job: {e}"))?;
    }

    let mut out = job;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("action".into(), json!("transcribe"));
        obj.insert("dry_run".into(), json!(dry));
        obj.insert("insert_result".into(), insert_info);
    }
    Ok(out)
}

pub fn riff_grid(
    project: &str,
    track: &str,
    bars: Option<i64>,
    start_bar: Option<i64>,
    grid: Option<i64>,
    keep_pct: Option<f64>,
    offset_steps: Option<i64>,
) -> Result<Value, String> {
    audio_dsp::riff_grid(
        project,
        track,
        bars.unwrap_or(4),
        start_bar.unwrap_or(0),
        grid.unwrap_or(16) as usize,
        keep_pct.unwrap_or(100.0),
        offset_steps.unwrap_or(0),
    )
}

pub fn profile_track(
    project: &str,
    track: &str,
    bars: Option<i64>,
    start_bar: Option<i64>,
    max_seconds: Option<f64>,
) -> Result<Value, String> {
    if bars.map(|b| b <= 0).unwrap_or(false) {
        return audio_dsp::profile_track(project, track, None, start_bar.unwrap_or(0), max_seconds);
    }
    audio_dsp::profile_track(project, track, bars, start_bar.unwrap_or(0), max_seconds)
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MidiHarmonyParams {
    /// Track index (0-based): analyze all MIDI items on this track. Exclusive with item_index, track and track_indices.
    pub track_index: Option<i64>,
    /// Track name (exact match): analyze all MIDI items on this track. Exclusive with item_index, track_index and track_indices.
    pub track: Option<String>,
    /// Global MIDI item index to analyze. Exclusive with track_index, track and track_indices.
    pub item_index: Option<i64>,
    /// Multiple track indices (0-based) analyzed together for cross-track clashes and bass-vs-chord checks. Exclusive with item_index, track_index and track.
    pub track_indices: Option<Vec<i64>>,
    /// Window start in project quarter-note beats from project start (same as midi.get_notes start_project_beats). Notes are clipped to [start_beat, end_beat).
    pub start_beat: Option<f64>,
    /// Window end in project quarter-note beats from project start (must be > start_beat).
    pub end_beat: Option<f64>,
    /// Key/scale root: note name ("C", "F#", "Bb") or integer 0..11. Omit to auto-detect; with mode alone auto-detects the root for that mode.
    #[schemars(schema_with = "crate::any_json_schema")]
    pub root: Option<Value>,
    /// Scale/mode name (same names as midi_snap_to_scale): major, minor, harmonic_minor, melodic_minor, dorian, phrygian, lydian, mixolydian, locrian, major_pentatonic, minor_pentatonic, blues, whole_tone, chromatic (aliases ionian, aeolian, natural_minor accepted). Overrides key mode for scale checks and Roman numerals.
    pub mode: Option<String>,
    /// Chord sampling window in quarter-note beats (default 1.0; 0.5 for eighth-note harmonic rhythm, 2.0 for half-note). Adjacent identical chords are merged into one segment.
    pub slice_beats: Option<f64>,
    /// Maximum detailed issue entries to return (default 100, 0..2000); issue_counts always includes totals of all kinds.
    pub max_issues: Option<i64>,
    /// Maximum entries in the chord timeline array (default 300, 1..2000); progression summaries always cover the full window.
    pub max_chords: Option<i64>,
}

pub async fn midi_analyze_harmony(
    bridge: &BridgeClient,
    p: MidiHarmonyParams,
) -> Result<Value, String> {
    use crate::music_theory::{self, HarmonyOptions, NoteEvent, TempoMap, TempoPoint};

    finite_opt(p.start_beat, "start_beat")?;
    finite_opt(p.end_beat, "end_beat")?;
    if let (Some(s), Some(e)) = (p.start_beat, p.end_beat)
        && e <= s
    {
        return Err("end_beat must be > start_beat".into());
    }
    let slice = p.slice_beats.unwrap_or(1.0);
    finite_opt(Some(slice), "slice_beats")?;
    if !(0.03125..=64.0).contains(&slice) {
        return Err("slice_beats must be between 0.03125 and 64 quarter-note beats".into());
    }
    let max_issues = p.max_issues.unwrap_or(100);
    if !(0..=2000).contains(&max_issues) {
        return Err("max_issues must be between 0 and 2000".into());
    }
    let max_chords = p.max_chords.unwrap_or(300);
    if !(1..=2000).contains(&max_chords) {
        return Err("max_chords must be between 1 and 2000".into());
    }

    let root_pc: Option<u8> = match &p.root {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => {
            let v = n
                .as_u64()
                .filter(|v| *v < 12)
                .ok_or("root number must be an integer 0..11")?;
            Some(v as u8)
        }
        Some(Value::String(s)) => Some(music_theory::parse_root_name(s).ok_or_else(|| {
            format!("Invalid root '{s}': use note name like 'C', 'F#', 'Bb' or 0..11")
        })?),
        Some(other) => {
            return Err(format!(
                "root must be a string or integer 0..11, got {other}"
            ));
        }
    };
    if let Some(mode) = p.mode.as_deref()
        && music_theory::mode_intervals(mode).is_none()
    {
        return Err(format!(
            "Unknown mode '{mode}'. Supported modes: {}",
            music_theory::known_mode_names().join(", ")
        ));
    }

    let has_item = p.item_index.is_some();
    let has_track = p.track_index.is_some() || p.track.is_some();
    let has_tracks = p
        .track_indices
        .as_ref()
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if p.track_indices
        .as_ref()
        .map(|v| v.is_empty())
        .unwrap_or(false)
    {
        return Err("track_indices must not be empty when provided".into());
    }
    let selector_count = [has_item, has_track, has_tracks]
        .into_iter()
        .filter(|&b| b)
        .count();
    if selector_count != 1 {
        return Err(
            "Give exactly ONE selector: item_index, OR track_index/track, OR track_indices".into(),
        );
    }

    let mut target_items: Vec<(i64, i64, f64)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut label = String::new();

    if let Some(gi) = p.item_index {
        if gi < 0 {
            return Err("item_index must be >= 0".into());
        }
        let info = bridge_call(
            bridge,
            "item.get_info",
            json!({"item_index": gi}),
            None,
            false,
            20,
        )
        .await?;
        if info.get("is_midi").and_then(Value::as_bool) != Some(true) {
            return Err(format!("Item {gi} is not a MIDI item"));
        }
        if info.get("mute").and_then(Value::as_bool) == Some(true) {
            warnings.push(format!("Item {gi} is muted; notes were still analyzed"));
        }
        let ti = info
            .get("track_index")
            .and_then(Value::as_i64)
            .ok_or("item.get_info missing track_index")?;
        let pos = info.get("position").and_then(Value::as_f64).unwrap_or(0.0);
        target_items.push((gi, ti, pos));
        label = format!("item {gi} (track {ti})");
    } else {
        let track_indices: Vec<i64> = if let Some(list) = &p.track_indices {
            let mut dedup = Vec::new();
            for &ti in list {
                if ti < 0 {
                    return Err("track_indices entries must be >= 0".into());
                }
                if !dedup.contains(&ti) {
                    dedup.push(ti);
                }
            }
            dedup
        } else {
            let (ti, tname) = resolve_track(bridge, p.track.as_deref(), p.track_index).await?;
            label = format!("track {ti} '{tname}'");
            vec![ti]
        };
        if has_tracks {
            label = format!("tracks {track_indices:?}");
        }
        for ti in track_indices {
            let all = bridge_call(
                bridge,
                "item.get_all",
                json!({"track_index": ti, "max_results": 2000}),
                None,
                false,
                30,
            )
            .await?;
            if all.get("truncated").and_then(Value::as_bool) == Some(true) {
                warnings.push(format!(
                    "Track {ti} has more than 2000 items; only first 2000 items were scanned"
                ));
            }
            let items = all
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for it in items {
                let is_midi = it.get("is_midi").and_then(Value::as_bool).unwrap_or(false);
                let is_muted = it.get("mute").and_then(Value::as_bool).unwrap_or(false);
                if !is_midi || is_muted {
                    continue;
                }
                if let Some(gi) = it.get("index").and_then(Value::as_i64) {
                    let pos = it.get("position").and_then(Value::as_f64).unwrap_or(0.0);
                    target_items.push((gi, ti, pos));
                }
            }
        }
        target_items.sort_by_key(|&(gi, _, _)| gi);
    }

    if target_items.is_empty() {
        return Err(format!("No MIDI items found on {label}"));
    }

    let tempo_res = bridge_call(bridge, "tempo.list_markers", json!({}), None, false, 20).await;
    let mut tempo_points = Vec::new();
    let mut default_bpm = 120.0f64;
    match &tempo_res {
        Ok(v) => {
            if let Some(b) = v.get("project_bpm").and_then(Value::as_f64)
                && b.is_finite()
                && b > 1.0
            {
                default_bpm = b;
            }
            if let Some(markers) = v.get("markers").and_then(Value::as_array) {
                for m in markers {
                    let time = m.get("time").and_then(Value::as_f64).unwrap_or(0.0);
                    let bpm = m.get("bpm").and_then(Value::as_f64).unwrap_or(default_bpm);
                    let linear = m.get("linear").and_then(Value::as_bool).unwrap_or(false);
                    let num = m.get("time_sig_num").and_then(Value::as_u64).unwrap_or(4) as u32;
                    let den = m.get("time_sig_denom").and_then(Value::as_u64).unwrap_or(4) as u32;
                    tempo_points.push(TempoPoint {
                        time,
                        bpm,
                        linear,
                        time_sig_num: num,
                        time_sig_denom: den,
                    });
                }
            }
        }
        Err(e) => {
            let detail = match serde_json::from_str::<Value>(e)
                .ok()
                .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
            {
                Some(m) => m,
                None => e.clone(),
            };
            warnings.push(format!(
                "tempo.list_markers unavailable ({detail}); positions computed with fallback constant tempo"
            ));
        }
    }

    let mut raw_events: Vec<NoteEvent> = Vec::new();
    let mut muted_skipped = 0usize;
    let mut raw_read = 0usize;
    let mut max_end_beat = 0.0f64;
    let total_item_count = target_items.len();

    let tempo_hint = TempoMap::from_markers(tempo_points.clone(), default_bpm, 1e6);
    for &(gi, ti, pos_sec) in &target_items {
        let resp = bridge_call(
            bridge,
            "midi.get_notes",
            json!({"item_index": gi, "max_results": 10000}),
            None,
            false,
            30,
        )
        .await?;
        if resp.get("truncated").and_then(Value::as_bool) == Some(true) {
            warnings.push(format!(
                "Item {gi} has more than 10000 matching MIDI notes; notes beyond 10000 were omitted"
            ));
        }
        let notes = match resp.get("notes").and_then(Value::as_array) {
            Some(n) => n,
            None => continue,
        };
        let item_start_qn = tempo_hint.sec_to_beat(pos_sec);
        raw_read += notes.len();
        for n in notes {
            if n.get("muted").and_then(Value::as_bool).unwrap_or(false) {
                muted_skipped += 1;
                continue;
            }
            let pitch = match n.get("pitch").and_then(Value::as_i64) {
                Some(pv) if (0..=127).contains(&pv) => pv as u8,
                _ => continue,
            };
            let velocity = n
                .get("velocity")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .min(127) as u8;
            let start_sec = n.get("start").and_then(Value::as_f64).unwrap_or(0.0);
            let end_sec = n.get("end").and_then(Value::as_f64).unwrap_or(start_sec);

            let mut s_beat = if let Some(sb) = n.get("start_project_beats").and_then(Value::as_f64)
            {
                sb
            } else if let Some(sb_rel) = n.get("start_beats").and_then(Value::as_f64) {
                sb_rel + item_start_qn
            } else {
                tempo_hint.sec_to_beat(start_sec)
            };
            let mut e_beat = if let Some(eb) = n.get("end_project_beats").and_then(Value::as_f64) {
                eb
            } else if let Some(eb_rel) = n.get("end_beats").and_then(Value::as_f64) {
                eb_rel + item_start_qn
            } else {
                tempo_hint.sec_to_beat(end_sec)
            };

            if let Some(w0) = p.start_beat {
                s_beat = s_beat.max(w0);
            }
            if let Some(w1) = p.end_beat {
                e_beat = e_beat.min(w1);
            }
            if e_beat - s_beat <= 1e-6 {
                continue;
            }
            max_end_beat = max_end_beat.max(e_beat);
            raw_events.push(NoteEvent {
                pitch,
                start: s_beat,
                end: e_beat,
                velocity,
                track_index: ti,
                item_index: gi,
            });
        }
        if raw_events.len() > 250_000 {
            return Err(
                "More than 250000 MIDI notes selected; narrow start_beat/end_beat or item selection"
                    .into(),
            );
        }
    }

    if raw_events.is_empty() {
        return Err(format!(
            "No sounding MIDI notes in the selected window on {label}"
        ));
    }

    let tempo_map = TempoMap::from_markers(tempo_points, default_bpm, max_end_beat + 256.0);
    let first_bar_label = bridge_call(
        bridge,
        "tempo.convert_position",
        json!({"seconds": 0.0}),
        None,
        false,
        15,
    )
    .await
    .ok()
    .and_then(|v| v.get("bar").and_then(Value::as_i64))
    .unwrap_or(1);

    let opts = HarmonyOptions {
        root: root_pc,
        mode: p.mode.clone(),
        slice_beats: Some(slice),
        max_issues: max_issues as usize,
        max_chords: max_chords as usize,
    };
    let mut out =
        music_theory::analyze_harmony(&raw_events, &opts, Some(&tempo_map), first_bar_label)?;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("target".into(), json!(label));
        obj.insert("items_read".into(), json!(total_item_count));
        obj.insert(
            "items_with_notes_in_window".into(),
            json!(
                raw_events
                    .iter()
                    .map(|n| n.item_index)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            ),
        );
        obj.insert("raw_notes_read".into(), json!(raw_read));
        obj.insert("muted_notes_skipped".into(), json!(muted_skipped));
        obj.insert(
            "window_filter_beats".into(),
            json!({"start_beat": p.start_beat, "end_beat": p.end_beat}),
        );
        obj.insert("first_bar_label".into(), json!(first_bar_label));
        if !warnings.is_empty() {
            obj.insert("warnings".into(), json!(warnings));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MasteringSourceParams {
    /// Audio file path (WAV/FLAC/MP3/OGG) on disk to analyze without rendering or touching the REAPER project. Exclusive with track_index, track and item_index.
    pub path: Option<String>,
    /// REAPER track index to render (0-based); -1 or omit (with no path/track/item) measures the master output.
    pub track_index: Option<i64>,
    /// Track name to render instead of track_index.
    pub track: Option<String>,
    /// Global item index: renders its track around the item bounds. Exclusive with path and track.
    pub item_index: Option<i64>,
    /// Window start in project seconds (for REAPER renders give together with end_time; for file path can be given alone).
    pub start_time: Option<f64>,
    /// Window end in project seconds (must be > start_time).
    pub end_time: Option<f64>,
    /// Only for master renders: track indices temporarily excluded during measurement render (e.g. reference tracks).
    pub exclude_track_indices: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MeasureDynamicsParams {
    #[serde(flatten)]
    pub source: MasteringSourceParams,
    /// Timeline bucket width in seconds (default 5.0, auto-widened to keep at most 120 buckets).
    pub timeline_seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MeasureStereoWidthParams {
    #[serde(flatten)]
    pub source: MasteringSourceParams,
    /// Band preset for per-band stereo table: mastering_8 (default), octave_10, multiband_4 or third_octave_31. Ignored when bands or crossover_hz is given.
    pub preset: Option<String>,
    /// Custom per-band frequency ranges for stereo analysis.
    pub bands: Option<Vec<mastering_dsp::FrequencyBandParam>>,
    /// Crossover frequencies in Hz to build contiguous bands (e.g. [80, 300, 3000]).
    pub crossover_hz: Option<Vec<f64>>,
    /// Timeline bucket width in seconds (default 5.0, max 60 buckets).
    pub timeline_seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MeasureSpectrumBandsParams {
    #[serde(flatten)]
    pub source: MasteringSourceParams,
    /// Band preset: mastering_8 (default), octave_10, multiband_4, third_octave_31. Exclusive with bands and crossover_hz.
    pub preset: Option<String>,
    /// Custom band definitions [{name?, lo_hz, hi_hz}, ...] (up to 40).
    pub bands: Option<Vec<mastering_dsp::FrequencyBandParam>>,
    /// Crossover frequencies in Hz to build contiguous bands (e.g. [80, 300, 3000] for 4 multiband zones).
    pub crossover_hz: Option<Vec<f64>>,
    /// Target curve slope in dB per octave of octave-normalized band level vs 1 kHz (default 0.0 = pink-noise-like equal energy per octave; -1.5 warmer/darker, +1 brighter). Range -6..6.
    pub target_tilt_db_per_oct: Option<f64>,
    /// Optional reference audio file path on disk (WAV/FLAC/MP3/OGG): adds loudness-matched reference_delta_db per band (overall loudness difference removed) and reference lufs delta.
    pub reference_path: Option<String>,
    /// Optional reference start offset in seconds for trimming reference file before comparison.
    pub reference_start_time: Option<f64>,
    /// Optional reference end offset in seconds.
    pub reference_end_time: Option<f64>,
    /// Include per-band stereo metrics (side_to_mid_db, correlation, balance_db, mono_folddown_loss_db); default true.
    pub include_stereo: Option<bool>,
    /// Timeline bucket width in seconds for bands[].timeline_db (default 5.0, max 60 buckets).
    pub timeline_seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MasteringApplyParams {
    /// Target track index: -1 or omit = master output; >= 0 track/bus index.
    pub track_index: Option<i64>,
    /// Track name target (exclusive with track_index other than -1).
    pub track: Option<String>,
    /// Render window start in seconds (give together with end_time; default = full item span of target).
    pub start_time: Option<f64>,
    /// Render window end in seconds.
    pub end_time: Option<f64>,
    /// For master renders: track indices temporarily excluded during before/after measurement renders (e.g. reference tracks).
    pub exclude_track_indices: Option<Vec<i64>>,
    /// Target loudness preset: streaming (-14 LUFS, -1.0 dBTP, default), apple (-16 LUFS, -1.0 dBTP) or loud (-9 LUFS, -0.8 dBTP). Individual target_lufs / ceiling_dbtp override preset values.
    pub target_preset: Option<String>,
    /// Target integrated LUFS (-36..-3), overrides preset.
    pub target_lufs: Option<f64>,
    /// Limiter ceiling in dBTP (-12..0), overrides preset. Default -1.0.
    pub ceiling_dbtp: Option<f64>,
    /// Auto-EQ target curve tilt in dB/octave of octave-normalized band level (default 0.0 = equal energy per octave; negative warmer, positive brighter).
    pub target_tilt_db_per_oct: Option<f64>,
    /// High-pass frequency in Hz (1..200; 0 disables HP; omit for auto 20 Hz or 25 Hz on DC offset).
    pub hp_freq: Option<f64>,
    /// Force glue ReaComp on (true) or off (false); omit = auto only on extreme peak-to-loudness ratio > 20 dB.
    pub glue_comp: Option<bool>,
    /// Explicit glue compressor settings (uses this compressor even when glue_comp not set).
    pub compressor: Option<mastering_dsp::CompSpec>,
    /// Overall stereo width multiplier (0..2, 1.0 unchanged) via JS: Stereo Enhancer; omit for no enhancer.
    pub stereo_width: Option<f64>,
    /// Set false to omit ReaLimit (default true). Without a limiter loudness trim loop is skipped.
    pub limiter_enabled: Option<bool>,
    /// Manual EQ bands (up to 4 non-HP points per ReaEQ instance, multiple instances chained automatically) overriding auto-EQ.
    pub eq_bands: Option<Vec<mastering_dsp::EqPointParam>>,
    /// Explicit initial ReaLimit input gain in dB; omit for auto estimate from LUFS deficit (clamped to max_boost_db).
    pub limiter_input_db: Option<f64>,
    /// Maximum ReaLimit input gain boost in dB for closed-loop loudness matching (default 10.0, 0..24).
    pub max_boost_db: Option<f64>,
    /// Maximum LRA loss (LU relative to before) allowed while chasing target loudness (default 2.5, 0.5..12).
    pub max_lra_drop_lu: Option<f64>,
    /// Run closed-loop limiter input-gain trim to hit target_lufs (default true). Post-chain before/after metrics are always measured and returned.
    pub verify: Option<bool>,
    /// Maximum gain-trim adjustments after initial apply (default 2, 0..4).
    pub max_iterations: Option<i64>,
    /// Accepted LUFS error from target to stop trimming (default 0.5 LU, 0.2..3).
    pub tolerance_lu: Option<f64>,
    /// Remove previous [MIX] tagged FX on target before applying new chain (default true; never touches non-[MIX] plugins).
    pub clean: Option<bool>,
    /// Return full plan and before metrics without applying any FX (default false). Still renders target to measure it.
    pub dry_run: Option<bool>,
}

fn validate_source_times(s: &MasteringSourceParams) -> Result<(), String> {
    finite_opt(s.start_time, "start_time")?;
    finite_opt(s.end_time, "end_time")?;
    if s.path.is_some() && (s.track_index.is_some() || s.track.is_some() || s.item_index.is_some())
    {
        return Err(
            "Give either path OR a REAPER target (track_index/track/item_index), not both".into(),
        );
    }
    if s.track.is_some() && s.track_index.is_some() {
        return Err("Give either track_index or track, not both".into());
    }
    if s.item_index.is_some() && (s.track_index.is_some() || s.track.is_some()) {
        return Err("Give item_index or track/track_index, not both".into());
    }
    Ok(())
}

async fn render_target_seconds(
    bridge: &BridgeClient,
    ti: i64,
    is_master: bool,
    start: f64,
    end: f64,
    exclude: Option<&[i64]>,
) -> Result<audio_dsp::WavData, String> {
    let dir = TempDirGuard::new("mastering")?;
    if is_master {
        return Ok(render_master(bridge, start, end, &dir, exclude).await?.0);
    }
    let res = render_stems(bridge, &[ti], start, end, &dir, false).await?;
    let stems = res
        .get("stems")
        .and_then(Value::as_array)
        .ok_or("render.stems returned no stems")?;
    let st = stems
        .iter()
        .find(|s| s.get("track_index").and_then(Value::as_i64) == Some(ti))
        .unwrap_or(&stems[0]);
    let file = st
        .get("file")
        .and_then(Value::as_str)
        .ok_or("Stem entry has no file")?;
    audio_dsp::read_wav(file)
}

async fn load_mastering_source(
    bridge: &BridgeClient,
    s: &MasteringSourceParams,
) -> Result<(audio_dsp::WavData, Value), String> {
    validate_source_times(s)?;
    if let Some(raw_path) = s.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        let path = raw_path.to_string();
        if !std::path::Path::new(&path).is_file() {
            return Err(format!("Audio file not found: {path}"));
        }
        let p_start = s.start_time;
        let p_end = s.end_time;
        let wav = tokio::task::spawn_blocking(move || -> Result<audio_dsp::WavData, String> {
            let raw = audio_dsp::read_audio_file(&path)?;
            audio_dsp::trim_wav(&raw, p_start, p_end)
        })
        .await
        .map_err(|e| format!("File decode worker failed: {e}"))??;
        let sr = wav.sample_rate.max(1) as f64;
        let dur = wav.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr;
        return Ok((
            wav,
            json!({
                "source": "file",
                "path": raw_path,
                "duration_seconds": r3(dur),
                "start_time": s.start_time.unwrap_or(0.0),
            }),
        ));
    }

    let (ti, target_label, is_master) = if let Some(gi) = s.item_index {
        if gi < 0 {
            return Err("item_index must be >= 0".into());
        }
        let it = bridge_call(
            bridge,
            "item.get_info",
            json!({"item_index": gi}),
            None,
            false,
            20,
        )
        .await?;
        let track_idx = it
            .get("track_index")
            .and_then(Value::as_i64)
            .ok_or("item.get_info missing track_index")?;
        (track_idx, format!("item {gi} on track {track_idx}"), false)
    } else if s.track.is_some() {
        let (ti, name) = resolve_track(bridge, s.track.as_deref(), None).await?;
        (ti, format!("track {ti} '{name}'"), false)
    } else {
        let idx = s.track_index.unwrap_or(-1);
        if idx == -1 {
            (-1, "master".to_string(), true)
        } else if idx >= 0 {
            (idx, format!("track {idx}"), false)
        } else {
            return Err("track_index must be >= -1".into());
        }
    };
    let win = compute_window_inner(
        bridge,
        ti,
        s.item_index,
        s.start_time,
        s.end_time,
        None,
        true,
    )
    .await?;
    let wav = render_target_seconds(
        bridge,
        ti,
        is_master,
        win.start,
        win.end,
        s.exclude_track_indices.as_deref(),
    )
    .await?;
    Ok((
        wav,
        json!({
            "source": "reaper_render",
            "target": target_label,
            "track_index": if is_master { -1 } else { ti },
            "start_time": win.start,
            "end_time": win.end,
            "duration_seconds": r3(win.end - win.start),
        }),
    ))
}

fn load_reference_wav(
    path: &str,
    start: Option<f64>,
    end: Option<f64>,
) -> Result<audio_dsp::WavData, String> {
    finite_opt(start, "reference_start_time")?;
    finite_opt(end, "reference_end_time")?;
    if !std::path::Path::new(path).is_file() {
        return Err(format!("Reference audio file not found: {path}"));
    }
    let raw = audio_dsp::read_audio_file(path)?;
    audio_dsp::trim_wav(&raw, start, end)
}

fn insert_into_value_obj(v: &mut Value, extra: Value) {
    if let (Some(obj), Some(ex)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in ex {
            obj.insert(k.clone(), val.clone());
        }
    }
}

pub async fn measure_dynamics(
    bridge: &BridgeClient,
    p: MeasureDynamicsParams,
) -> Result<Value, String> {
    let (wav, meta) = load_mastering_source(bridge, &p.source).await?;
    if p.timeline_seconds
        .map(|t| !t.is_finite() || t <= 0.0)
        .unwrap_or(false)
    {
        return Err("timeline_seconds must be a positive finite number".into());
    }
    let mut out =
        mastering_dsp::dynamics_analysis(&wav.channels, wav.sample_rate, p.timeline_seconds);
    insert_into_value_obj(&mut out, meta.clone());
    attach_source_window_and_loudest_offsets(&mut out, &meta, &wav);
    Ok(out)
}

pub async fn measure_stereo_width(
    bridge: &BridgeClient,
    p: MeasureStereoWidthParams,
) -> Result<Value, String> {
    let (wav, meta) = load_mastering_source(bridge, &p.source).await?;
    let bands = mastering_dsp::resolve_bands(
        p.preset.as_deref(),
        p.bands.as_deref(),
        p.crossover_hz.as_deref(),
        wav.sample_rate,
    )?;
    if p.timeline_seconds
        .map(|t| !t.is_finite() || t <= 0.0)
        .unwrap_or(false)
    {
        return Err("timeline_seconds must be a positive finite number".into());
    }
    let mut out =
        mastering_dsp::stereo_analysis(&wav.channels, wav.sample_rate, &bands, p.timeline_seconds);
    insert_into_value_obj(&mut out, meta.clone());
    attach_source_window_and_loudest_offsets(&mut out, &meta, &wav);
    Ok(out)
}

pub async fn measure_spectrum_bands(
    bridge: &BridgeClient,
    p: MeasureSpectrumBandsParams,
) -> Result<Value, String> {
    let (wav, meta) = load_mastering_source(bridge, &p.source).await?;
    let bands = mastering_dsp::resolve_bands(
        p.preset.as_deref(),
        p.bands.as_deref(),
        p.crossover_hz.as_deref(),
        wav.sample_rate,
    )?;
    let tilt = p.target_tilt_db_per_oct.unwrap_or(0.0);
    finite_opt(Some(tilt), "target_tilt_db_per_oct")?;
    if !(-6.0..=6.0).contains(&tilt) {
        return Err("target_tilt_db_per_oct must be between -6 and 6 dB/oct".into());
    }
    if p.timeline_seconds
        .map(|t| !t.is_finite() || t <= 0.0)
        .unwrap_or(false)
    {
        return Err("timeline_seconds must be a positive finite number".into());
    }
    let ref_wav = match p
        .reference_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(rp) => Some(load_reference_wav(
            rp,
            p.reference_start_time,
            p.reference_end_time,
        )?),
        None => None,
    };
    let mut out = mastering_dsp::spectrum_bands_analysis(
        &wav.channels,
        wav.sample_rate,
        &bands,
        tilt,
        ref_wav
            .as_ref()
            .map(|w| (w.channels.as_slice(), w.sample_rate)),
        p.timeline_seconds,
        p.include_stereo.unwrap_or(true),
    );
    let mut m = meta.as_object().cloned().unwrap_or_default();
    m.insert(
        "preset".into(),
        json!(p.preset.as_deref().unwrap_or("mastering_8")),
    );
    m.insert(
        "custom_bands".into(),
        json!(p.bands.is_some() || p.crossover_hz.is_some()),
    );
    if let Some(rp) = &p.reference_path {
        m.insert("reference_path".into(), json!(rp));
    }
    insert_into_value_obj(&mut out, Value::Object(m));
    attach_source_window_and_loudest_offsets(&mut out, &meta, &wav);
    Ok(out)
}

fn master_brief_metrics(
    wav: &audio_dsp::WavData,
    bands: &[mastering_dsp::BandSpec],
    tilt: f64,
) -> Value {
    let dyn_v = mastering_dsp::dynamics_analysis(&wav.channels, wav.sample_rate, Some(5.0));
    let sp_v = mastering_dsp::spectrum_bands_analysis(
        &wav.channels,
        wav.sample_rate,
        bands,
        tilt,
        None,
        Some(5.0),
        true,
    );
    let st_v = mastering_dsp::stereo_analysis(&wav.channels, wav.sample_rate, bands, Some(5.0));

    let mut band_brief = Vec::new();
    if let (Some(sarr), Some(darr)) = (sp_v["bands"].as_array(), st_v["bands"].as_array()) {
        for (i, sb) in sarr.iter().enumerate() {
            let mut o = serde_json::Map::new();
            for k in [
                "name",
                "range_hz",
                "rms_dbfs",
                "share_pct",
                "crest_db",
                "dyn_range_p90_p10_db",
                "target_tilt_delta_db",
            ] {
                if let Some(v) = sb.get(k) {
                    o.insert(k.into(), v.clone());
                }
            }
            if let Some(stb) = darr.get(i) {
                if let Some(v) = stb.get("side_to_mid_db") {
                    o.insert("side_to_mid_db".into(), v.clone());
                }
                if let Some(v) = stb.get("correlation") {
                    o.insert("correlation".into(), v.clone());
                }
            }
            band_brief.push(Value::Object(o));
        }
    }
    json!({
        "integrated_lufs": dyn_v["integrated_lufs"].clone(),
        "true_peak_dbtp": dyn_v["true_peak_dbtp"].clone(),
        "loudness_range_lu": dyn_v["loudness_range_lu"].clone(),
        "plr_db": dyn_v["plr_db"].clone(),
        "crest_factor_db": dyn_v["crest_factor_db"].clone(),
        "short_term_max_lufs": dyn_v["short_term_max_lufs"].clone(),
        "dynamics_class": dyn_v["dynamics_class"].clone(),
        "side_to_mid_db": st_v["side_to_mid_db"].clone(),
        "correlation": st_v["correlation"].clone(),
        "mono_folddown_loss_db": st_v["mono_folddown_loss_db"].clone(),
        "balance_db_l_minus_r": st_v["balance_db_l_minus_r"].clone(),
        "dc_offset_max_percent_fs": dyn_v["dc_offset"]["max_abs_percent_fs"].clone(),
        "bands": band_brief,
    })
}

fn build_measured_summary(
    wav: &audio_dsp::WavData,
    bands: &[mastering_dsp::BandSpec],
    tilt: f64,
) -> mastering_dsp::MeasuredSummary {
    let dyn_v = mastering_dsp::dynamics_analysis(&wav.channels, wav.sample_rate, Some(10.0));
    let sp_v = mastering_dsp::spectrum_bands_analysis(
        &wav.channels,
        wav.sample_rate,
        bands,
        tilt,
        None,
        Some(10.0),
        true,
    );
    let b_brief = sp_v["bands"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|b| mastering_dsp::MeasuredBandBrief {
            name: b["name"].as_str().unwrap_or("").to_string(),
            lo_hz: b["range_hz"][0].as_f64().unwrap_or(20.0),
            hi_hz: b["range_hz"][1].as_f64().unwrap_or(20000.0),
            tilt_delta_db: b["target_tilt_delta_db"].as_f64().unwrap_or(0.0),
        })
        .collect();
    let resonances = audio_dsp::detect_resonances(&wav.channels, wav.sample_rate, 12)
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            (
                r["freq_hz"].as_f64().unwrap_or(0.0),
                r["excess_db"].as_f64().unwrap_or(0.0),
                r["estimated_q"].as_f64().unwrap_or(2.0),
            )
        })
        .collect();
    mastering_dsp::MeasuredSummary {
        integrated_lufs: dyn_v["integrated_lufs"].as_f64().unwrap_or(-14.0),
        true_peak_dbtp: dyn_v["true_peak_dbtp"].as_f64().unwrap_or(-1.0),
        short_term_max_lufs: dyn_v["short_term_max_lufs"].as_f64().unwrap_or(-12.0),
        lra: dyn_v["loudness_range_lu"].as_f64().unwrap_or(8.0),
        dc_offset_percent_fs: dyn_v["dc_offset"]["max_abs_percent_fs"]
            .as_f64()
            .unwrap_or(0.0),
        bands: b_brief,
        resonances,
    }
}

async fn find_limiter_gain_param(
    bridge: &BridgeClient,
    ti: i64,
    fx_index: i64,
) -> Result<Option<Value>, String> {
    let res = bridge_call(
        bridge,
        "fx.get_params",
        json!({"track_index": ti, "fx_index": fx_index, "max_results": 200}),
        None,
        false,
        20,
    )
    .await?;
    let params = res
        .get("params")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut best: Option<(u8, &Value)> = None;
    for p in &params {
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.contains("makeup") || name.contains("wet") || name.contains("dry") {
            continue;
        }
        let score = if name.contains("input") && name.contains("gain") {
            3
        } else if name.trim() == "gain" || name.trim() == "input" {
            2
        } else if name.contains("gain") {
            1
        } else {
            0
        };
        if score > 0 && best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, p));
        }
    }
    Ok(best.map(|(_, p)| p.clone()))
}

async fn set_limiter_gain_db(
    bridge: &BridgeClient,
    ti: i64,
    fx_index: i64,
    param_index: i64,
    gain_db: f64,
) -> Result<(), String> {
    bridge_call(
        bridge,
        "fx.set_param",
        json!({
            "track_index": ti,
            "fx_index": fx_index,
            "param": param_index,
            "formatted_value": format!("{gain_db:.2} dB"),
        }),
        Some("MCP: mastering_apply gain"),
        false,
        30,
    )
    .await?;
    Ok(())
}

pub async fn mastering_apply(
    bridge: &BridgeClient,
    p: MasteringApplyParams,
) -> Result<Value, String> {
    let dry_run = p.dry_run.unwrap_or(false);
    let verify = p.verify.unwrap_or(true);
    let clean = p.clean.unwrap_or(true);
    let limiter_enabled = p.limiter_enabled.unwrap_or(true);
    let max_boost_db = p.max_boost_db.unwrap_or(10.0);
    let max_lra_drop = p.max_lra_drop_lu.unwrap_or(2.5);
    let max_iterations = p.max_iterations.unwrap_or(2);
    let tolerance_lu = p.tolerance_lu.unwrap_or(0.5);
    if !max_boost_db.is_finite() || !(0.0..=24.0).contains(&max_boost_db) {
        return Err("max_boost_db must be between 0 and 24".into());
    }
    if !max_lra_drop.is_finite() || !(0.5..=12.0).contains(&max_lra_drop) {
        return Err("max_lra_drop_lu must be between 0.5 and 12".into());
    }
    if !(0..=4).contains(&max_iterations) {
        return Err("max_iterations must be between 0 and 4".into());
    }
    if !tolerance_lu.is_finite() || !(0.2..=3.0).contains(&tolerance_lu) {
        return Err("tolerance_lu must be between 0.2 and 3.0".into());
    }

    let (preset_target, preset_tp) = match p.target_preset.as_deref().map(str::to_ascii_lowercase) {
        None => (-14.0, -1.0),
        Some(ref s) if s == "streaming" || s == "spotify" || s == "youtube" => (-14.0, -1.0),
        Some(ref s) if s == "apple" || s == "apple_music" => (-16.0, -1.0),
        Some(ref s) if s == "loud" || s == "club" || s == "cd" => (-9.0, -0.8),
        Some(other) => {
            return Err(format!(
                "Unknown target_preset '{other}'. Use streaming (-14/-1), apple (-16/-1), loud (-9/-0.8), or custom target_lufs/ceiling_dbtp"
            ));
        }
    };
    let target_lufs = p.target_lufs.unwrap_or(preset_target);
    let ceiling_dbtp = p.ceiling_dbtp.unwrap_or(preset_tp);
    let tilt = p.target_tilt_db_per_oct.unwrap_or(0.0);

    if p.track.is_some() && p.track_index.is_some_and(|ti| ti != -1) {
        return Err("Give either track_index or track for mastering_apply, not both".into());
    }
    let ti = if let Some(tname) = p.track.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        resolve_track(bridge, Some(tname), None).await?.0
    } else {
        let idx = p.track_index.unwrap_or(-1);
        if idx < -1 {
            return Err("track_index must be >= -1".into());
        }
        idx
    };
    let is_master = ti == -1;
    let target_label = if is_master {
        "master".to_string()
    } else {
        format!("track {ti}")
    };
    let win = compute_window(bridge, ti, None, p.start_time, p.end_time, None).await?;

    let before_wav = render_target_seconds(
        bridge,
        ti,
        is_master,
        win.start,
        win.end,
        p.exclude_track_indices.as_deref(),
    )
    .await?;
    let internal_bands =
        mastering_dsp::resolve_bands(Some("mastering_8"), None, None, before_wav.sample_rate)?;
    let measured = build_measured_summary(&before_wav, &internal_bands, tilt);

    let tune = mastering_dsp::MasteringTune {
        target_lufs,
        ceiling_dbtp,
        hp_freq: p.hp_freq,
        glue_comp: p.glue_comp,
        stereo_width: p.stereo_width,
        limiter_enabled,
        eq_bands: p.eq_bands.clone(),
        compressor: p.compressor.clone(),
        limiter_input_db: p.limiter_input_db,
        max_initial_boost_db: max_boost_db,
    };
    let plan = mastering_dsp::plan_mastering_chain(&tune, Some(&measured))?;
    let before_metrics = master_brief_metrics(&before_wav, &internal_bands, tilt);
    let before_lufs = before_metrics["integrated_lufs"]
        .as_f64()
        .unwrap_or(target_lufs);
    let before_lra = before_metrics["loudness_range_lu"].as_f64().unwrap_or(0.0);
    let mut warnings: Vec<String> = Vec::new();
    if let Some(sp_arr) = before_metrics["bands"].as_array() {
        for b in sp_arr {
            let hi = b["range_hz"][1].as_f64().unwrap_or(0.0);
            let sm = b["side_to_mid_db"].as_f64().unwrap_or(-120.0);
            let cr = b["correlation"].as_f64().unwrap_or(1.0);
            if hi <= 160.0 && (sm > -6.0 || cr < 0.3) {
                warnings.push(format!(
                    "Low band {} shows stereo/phase risk (S/M {:.1} dB, r {:.2}); global JS Stereo Enhancer scales ALL bands. Consider checking mono compatibility before widening or narrowing globally.",
                    b["name"].as_str().unwrap_or(""), sm, cr
                ));
            }
        }
    }

    if dry_run {
        return Ok(json!({
            "ok": true,
            "dry_run": true,
            "track_index": ti,
            "target": target_label,
            "window": {"start": win.start, "end": win.end},
            "target_settings": {"target_lufs": target_lufs, "ceiling_dbtp": ceiling_dbtp, "target_preset": p.target_preset.as_deref().unwrap_or("streaming")},
            "plan": {
                "fx_chain": plan.fx_chain,
                "eq_points": plan.eq_points.iter().map(|e| json!({"freq_hz": e.freq_hz, "gain_db": e.gain_db, "q": e.q, "shape": e.shape})).collect::<Vec<_>>(),
                "hp_freq": plan.hp_freq,
                "compressor_used": plan.compressor_used,
                "stereo_width": plan.stereo_width,
                "limiter_used": plan.limiter_used,
                "planned_limiter_input_db": plan.limiter_input_db,
                "rationale": plan.rationale,
            },
            "before": before_metrics,
            "warnings": warnings,
            "note": "Dry run only: nothing was applied or changed in the project. Chain will run via fx.setup_chain (preset='mastering', one named undo block, tagged [MIX]).",
        }));
    }

    let apply_res = bridge_call(
        bridge,
        "fx.setup_chain",
        json!({
            "preset": "mastering",
            "track_index": ti,
            "true_peak_db": ceiling_dbtp,
            "clean": clean,
            "fx_chain": Value::Array(plan.fx_chain.clone()),
        }),
        Some("MCP: mastering_apply"),
        false,
        180,
    )
    .await?;
    let fx_indices: Vec<i64> = apply_res
        .get("fx_indices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();

    let limiter_pos = plan.fx_chain.iter().rposition(|e| e["name"] == "ReaLimit");
    let limiter_fx_index = limiter_pos.and_then(|pos| fx_indices.get(pos).copied());

    let mut gain_param_info: Option<Value> = None;
    let mut trim_history: Vec<Value> = Vec::new();
    let mut current_input_db = plan.limiter_input_db;
    let mut lra_guard_triggered = false;

    if limiter_enabled {
        if let Some(lfx) = limiter_fx_index {
            match find_limiter_gain_param(bridge, ti, lfx).await? {
                Some(gp) => {
                    let gidx = gp.get("index").and_then(Value::as_i64).unwrap_or(-1);
                    gain_param_info = Some(gp.clone());
                    if gidx >= 0 && plan.limiter_input_db.abs() > 1e-6 {
                        set_limiter_gain_db(bridge, ti, lfx, gidx, plan.limiter_input_db).await?;
                    }
                }
                None => {
                    warnings.push("Could not find input gain parameter on ReaLimit via fx.get_params; initial input gain trim skipped and LUFS loop limited to ceiling-only behavior".into());
                }
            }
        } else {
            warnings.push(
                "ReaLimit index not found in fx.setup_chain result; loudness trim loop skipped"
                    .into(),
            );
        }
    }

    let mut after_wav = render_target_seconds(
        bridge,
        ti,
        is_master,
        win.start,
        win.end,
        p.exclude_track_indices.as_deref(),
    )
    .await?;
    let mut after_metrics = master_brief_metrics(&after_wav, &internal_bands, tilt);
    let mut after_lufs = after_metrics["integrated_lufs"]
        .as_f64()
        .unwrap_or(before_lufs);

    if verify
        && limiter_enabled
        && let (Some(lfx), Some(gp)) = (limiter_fx_index, &gain_param_info)
    {
        let gidx = gp.get("index").and_then(Value::as_i64).unwrap_or(-1);
        if gidx >= 0 {
            for iter_idx in 1..=max_iterations {
                let err = target_lufs - after_lufs;
                if err.abs() <= tolerance_lu {
                    break;
                }
                let after_lra = after_metrics["loudness_range_lu"]
                    .as_f64()
                    .unwrap_or(before_lra);
                if err > 0.0 && (before_lra - after_lra) >= max_lra_drop {
                    lra_guard_triggered = true;
                    warnings.push(format!(
                            "LRA protection triggered: loudness range already dropped from {before_lra:.1} to {after_lra:.1} LU; stopped chasing target loudness before over-limiting"
                        ));
                    break;
                }
                let step = (err * 0.85).clamp(-15.0, 15.0);
                let new_db = (current_input_db + step).clamp(-20.0, max_boost_db);
                if (new_db - current_input_db).abs() < 0.05 {
                    break;
                }
                set_limiter_gain_db(bridge, ti, lfx, gidx, new_db).await?;
                trim_history.push(json!({
                    "iteration": iter_idx,
                    "set_input_gain_db": r2(new_db),
                    "previous_lufs": r2(after_lufs),
                    "error_lu_before_trim": r2(err),
                }));
                current_input_db = new_db;
                after_wav = render_target_seconds(
                    bridge,
                    ti,
                    is_master,
                    win.start,
                    win.end,
                    p.exclude_track_indices.as_deref(),
                )
                .await?;
                after_metrics = master_brief_metrics(&after_wav, &internal_bands, tilt);
                after_lufs = after_metrics["integrated_lufs"]
                    .as_f64()
                    .unwrap_or(after_lufs);
            }
        }
    }

    let after_lra_final = after_metrics["loudness_range_lu"]
        .as_f64()
        .unwrap_or(before_lra);
    let deltas = json!({
        "lufs_db": r2(after_lufs - before_lufs),
        "true_peak_db": r2(after_metrics["true_peak_dbtp"].as_f64().unwrap_or(0.0) - before_metrics["true_peak_dbtp"].as_f64().unwrap_or(0.0)),
        "lra_lu": r2(after_lra_final - before_lra),
        "crest_factor_db": r2(after_metrics["crest_factor_db"].as_f64().unwrap_or(0.0) - before_metrics["crest_factor_db"].as_f64().unwrap_or(0.0)),
        "side_to_mid_db": r2(after_metrics["side_to_mid_db"].as_f64().unwrap_or(0.0) - before_metrics["side_to_mid_db"].as_f64().unwrap_or(0.0)),
        "mono_folddown_loss_db": r2(after_metrics["mono_folddown_loss_db"].as_f64().unwrap_or(0.0) - before_metrics["mono_folddown_loss_db"].as_f64().unwrap_or(0.0)),
    });
    let target_reached = limiter_enabled && (target_lufs - after_lufs).abs() <= tolerance_lu;

    Ok(json!({
        "ok": true,
        "dry_run": false,
        "track_index": ti,
        "target": target_label,
        "window": {"start": win.start, "end": win.end},
        "target_settings": {"target_lufs": target_lufs, "ceiling_dbtp": ceiling_dbtp, "target_preset": p.target_preset.as_deref().unwrap_or("streaming")},
        "applied": {
            "fx_chain": plan.fx_chain,
            "fx_indices": fx_indices,
            "limiter_fx_index": limiter_fx_index,
            "cleared_previous_mix_fx": apply_res.get("cleared").cloned().unwrap_or(json!(0)),
            "rationale": plan.rationale,
        },
        "limiter_gain_param": gain_param_info,
        "final_limiter_input_gain_db": if limiter_enabled { json!(r2(current_input_db)) } else { Value::Null },
        "trim_history": trim_history,
        "lra_guard_triggered": lra_guard_triggered,
        "target_reached": target_reached,
        "before": before_metrics,
        "after": after_metrics,
        "deltas": deltas,
        "warnings": warnings,
        "undo_note": "Chain applied in one named undo block 'MCP: mastering_apply' (plus optional 'MCP: mastering_apply gain' steps only for LUFS trim iterations); only [MIX]-tagged plugins are replaced when clean=true.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_summary_extras_indexes_bands_without_panic() {
        let spec = json!({
            "bands": [
                {"hz": 31.5, "dbfs": -30.0}, {"hz": 63.0, "dbfs": -20.0},
                {"hz": 125.0, "dbfs": -25.0}, {"hz": 250.0, "dbfs": -35.0},
                {"hz": 500.0, "dbfs": -18.0}, {"hz": 1000.0, "dbfs": -19.0},
                {"hz": 2000.0, "dbfs": -40.0}, {"hz": 4000.0, "dbfs": -22.0},
                {"hz": 8000.0, "dbfs": -50.0}, {"hz": 16000.0, "dbfs": -45.0}
            ]
        });
        let out = spectrum_summary_extras(&spec);
        assert_eq!(out["low_band_max_dbfs"], -20.0);
        assert_eq!(out["mid_band_max_dbfs"], -18.0);
        assert_eq!(out["high_band_max_dbfs"], -45.0);
    }

    fn write_pcm16_stereo_wav(path: &std::path::Path, sr: u32, chans: &[Vec<f32>]) {
        let n = chans[0].len();
        let mut data = Vec::with_capacity(n * 4);
        for i in 0..n {
            for ch in chans {
                let v = (ch[i].clamp(-1.0, 1.0) * 32767.0) as i16;
                data.extend_from_slice(&v.to_le_bytes());
            }
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00");
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 4).to_le_bytes());
        wav.extend_from_slice(b"\x04\x00\x10\x00data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    #[tokio::test]
    #[allow(clippy::needless_range_loop)]
    async fn analyze_file_and_spectrogram_png_work_without_project_tracks() {
        let tmp = tempfile::tempdir().unwrap();
        let wav_path = tmp.path().join("ext_ref.wav");
        let sr = 48_000u32;
        let n = sr as usize * 3;
        let mut l = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            l[i] = (0.25 * (2.0 * std::f64::consts::PI * 261.63 * t).sin()
                + 0.25 * (2.0 * std::f64::consts::PI * 329.63 * t).sin()
                + 0.25 * (2.0 * std::f64::consts::PI * 392.0 * t).sin()) as f32;
        }
        write_pcm16_stereo_wav(&wav_path, sr, &[l.clone(), l]);

        let res = analyze_file(AnalyzeFileParams {
            path: wav_path.to_string_lossy().to_string(),
            start_time: Some(0.2),
            end_time: Some(2.2),
            resolution: Some("1/3".into()),
        })
        .await
        .unwrap();
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["spectrum"]["resolution"], "1/3");
        assert_eq!(res["spectrum"]["bands"].as_array().unwrap().len(), 31);
        assert!(
            res["loudness"]["integrated_lufs"].as_f64().unwrap() > -30.0,
            "{res}"
        );
        assert!(res["loudness"]["flat_top_ratio"].is_number());
        assert_eq!(res["perceptual_zones"]["sub"]["range_hz"][0], 20.0);
        assert!(res["harmonics"]["f0_hz"].is_number());
        assert!(res["stereo_phase_over_time"]["min_correlation"].is_number());
        assert!(res["musical_key"]["key"].is_string());
        assert!(!res["recommendations"].as_array().unwrap().is_empty());
        assert!((res["window"]["seconds"].as_f64().unwrap() - 2.0).abs() < 1e-3);

        let png_path = tmp.path().join("out_spec.png");
        let sp = render_spectrogram(
            &BridgeClient::default(),
            RenderSpectrogramParams {
                path: Some(wav_path.to_string_lossy().to_string()),
                track_index: None,
                start_time: None,
                end_time: Some(2.0),
                f_min: Some(20.0),
                f_max: Some(16_000.0),
                width: Some(320),
                height: Some(200),
                output_path: Some(png_path.to_string_lossy().to_string()),
            },
        )
        .await
        .unwrap();
        assert_eq!(sp["width"], 320, "{sp}");
        let bytes = std::fs::read(&png_path).unwrap();
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
    }
}

#[cfg(test)]
mod wave6_window_tests {
    use super::*;

    fn it(idx: i64, pos: f64, len: f64) -> Value {
        json!({"index": idx, "position": pos, "length": len, "mute": false})
    }

    #[test]
    fn choose_window_item_index_max_len_and_overlap_checks() {
        let items = vec![it(5, 10.0, 100.0)];
        let w = choose_window_from_items(&items, Some(5), None, None, Some(30.0), false).unwrap();
        assert!(
            (w.start - 10.0).abs() < 1e-9 && (w.end - 40.0).abs() < 1e-9,
            "item max_len cap must apply: {}..{}",
            w.start,
            w.end
        );

        let bad = choose_window_from_items(&items, Some(5), Some(200.0), Some(210.0), None, false);
        assert!(bad.is_err(), "non-overlapping explicit window must fail");

        // Overlap must be tested against effective range AFTER max_len cap.
        let far_item = vec![it(0, 900.0, 1.0)];
        assert!(
            choose_window_from_items(&far_item, None, Some(0.0), Some(1000.0), Some(120.0), false)
                .is_err()
        );
        assert!(
            choose_window_from_items(&far_item, None, Some(0.0), Some(1000.0), Some(120.0), true)
                .is_ok(),
            "explicit range with truncated list skips false overlap failure"
        );
        assert!(choose_window_from_items(&far_item, None, None, None, Some(120.0), true).is_err());
    }
}

#[cfg(test)]
mod issue4_tests {
    use super::*;

    fn write_stereo_wav(path: &std::path::Path, sr: u32, l: &[f32], r: &[f32]) {
        let n = l.len();
        let mut data = Vec::with_capacity(n * 4);
        for i in 0..n {
            for v in [l[i], r[i]] {
                let s = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
                data.extend_from_slice(&s.to_le_bytes());
            }
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00");
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 4).to_le_bytes());
        wav.extend_from_slice(b"\x04\x00\x10\x00data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    #[tokio::test]
    async fn compare_audio_files_offline_deltas_and_windows() {
        let dir = tempfile::tempdir().unwrap();
        let pa = dir.path().join("a.wav");
        let pb = dir.path().join("b_louder.wav");
        let sr = 48_000u32;
        let n = (sr as f64 * 2.0) as usize;
        let gain = 10f64.powf(3.0 / 20.0) as f32;
        let mut la = vec![0.0f32; n];
        let mut ra = vec![0.0f32; n];
        let mut lb = vec![0.0f32; n];
        let mut rb = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let v = (0.2 * (2.0 * std::f64::consts::PI * 90.0 * t).sin()
                + 0.2 * (2.0 * std::f64::consts::PI * 300.0 * t).sin()
                + 0.15 * (2.0 * std::f64::consts::PI * 1200.0 * t).sin()) as f32;
            la[i] = v;
            ra[i] = v * 0.9;
            lb[i] = v * gain;
            rb[i] = v * gain * 0.9;
        }
        write_stereo_wav(&pa, sr, &la, &ra);
        write_stereo_wav(&pb, sr, &lb, &rb);

        let same = compare_audio_files(CompareAudioFilesParams {
            path_a: pa.to_string_lossy().into_owned(),
            path_b: pa.to_string_lossy().into_owned(),
            start_time_a: None, end_time_a: None, start_time_b: None, end_time_b: None,
            normalize: None, resolution: None,
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(same["window_mismatch_warning"], false);
        assert_eq!(same["loudness_and_dynamics"]["lufs_i"]["delta"], 0.0);
        assert!(same["perceptual_zones"]["low_mid"]["delta_db"].as_f64().unwrap().abs() < 1e-9);
        assert!(same["octave_bands"][0]["center_hz"].as_f64().is_some());

        let louder = compare_audio_files(CompareAudioFilesParams {
            path_a: pa.to_string_lossy().into_owned(),
            path_b: pb.to_string_lossy().into_owned(),
            start_time_a: None, end_time_a: None, start_time_b: None, end_time_b: None,
            normalize: Some("lufs".into()), resolution: Some("1/3".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        let lufs_delta = louder["loudness_and_dynamics"]["lufs_i"]["delta"].as_f64().unwrap();
        assert!((lufs_delta - 3.0).abs() < 0.2, "expected +3 dB lufs delta, got {lufs_delta}");
        let lm = &louder["perceptual_zones"]["low_mid"];
        assert!(lm["delta_db"].as_f64().unwrap().abs() < 0.4, "normalized tonal delta should be ~0: {lm}");
        assert!((lm["raw_delta_db"].as_f64().unwrap() - 3.0).abs() < 0.3, "raw delta should be +3 dB: {lm}");
        assert_eq!(louder["stereo_bands"].as_array().unwrap().len(), 8);
        assert!(louder["stereo_bands"][0].get("range_hz").is_some());

        let win = compare_audio_files(CompareAudioFilesParams {
            path_a: pa.to_string_lossy().into_owned(),
            path_b: pb.to_string_lossy().into_owned(),
            start_time_a: Some(0.2), end_time_a: Some(1.0),
            start_time_b: None, end_time_b: Some(1.5),
            normalize: Some("none".into()), resolution: Some("1/1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(win["window_mismatch_warning"], true);
        assert!((win["source_window"]["a"]["duration_seconds"].as_f64().unwrap() - 0.8).abs() < 0.02);
        assert_eq!(win["octave_bands"][0]["center_hz"].as_f64().unwrap(), 31.5);

        let bad = compare_audio_files(CompareAudioFilesParams {
            path_a: pa.to_string_lossy().into_owned(),
            path_b: pb.to_string_lossy().into_owned(),
            start_time_a: None, end_time_a: None, start_time_b: None, end_time_b: None,
            normalize: Some("bad".into()), resolution: None,
            ..Default::default()
        })
        .await;
        assert!(bad.is_err());
    }

    #[test]
    fn audio_verify_thresholds_and_revert_args_pure() {
        let before = json!({
            "lufs_i": -14.0, "lufs_s_max": -13.0, "rms_db": -20.0,
            "side_to_mid_db": -10.0, "correlation": 0.9,
            "zones_dbfs": {"sub": -20.0, "low_mid": -18.0, "mid": -21.0, "presence": -25.0, "air": -30.0},
        });
        let d0 = compute_audio_verify_delta(&before, &before);
        assert!(!audio_verify_audible_from_delta(&d0));

        let mut tiny = before.clone();
        tiny["lufs_i"] = json!(-14.01);
        tiny["zones_dbfs"]["low_mid"] = json!(-17.95);
        tiny["side_to_mid_db"] = json!(-10.03);
        tiny["rms_db"] = json!(-19.95);
        let dt = compute_audio_verify_delta(&before, &tiny);
        assert!(!audio_verify_audible_from_delta(&dt), "sub-threshold jitter must be silent: {dt}");

        let mut band_only = before.clone();
        band_only["zones_dbfs"]["low_mid"] = json!(-17.7);
        let db = compute_audio_verify_delta(&before, &band_only);
        assert!(audio_verify_audible_from_delta(&db), "band change >=0.1 dB is audible even if lufs unchanged");

        let mut lufs_only = before.clone();
        lufs_only["lufs_i"] = json!(-13.94);
        assert!(audio_verify_audible_from_delta(&compute_audio_verify_delta(&before, &lufs_only)));

        let req = json!({
            "track_index": 2, "fx_index": 1, "item_index": 9, "take_index": 2,
            "param": 5, "value": 0.29, "raw": true,
        });
        let ra = fx_audio_revert_args(&req, 5, 0.42);
        assert_eq!(ra["param"], 5);
        assert_eq!(ra["normalized_value"], 0.42);
        assert_eq!(ra["item_index"], 9);
        assert_eq!(ra["take_index"], 2);
        assert!(ra.get("value").is_none() && ra["raw"] == json!(false));
    }

    #[test]
    fn tune_multi_linear_solver_and_lm_converge() {
        let x = solve_linear_system(vec![vec![2.0, 1.0], vec![1.0, 3.0]], vec![5.0, 6.0]).unwrap();
        assert!((x[0] - 1.8).abs() < 1e-9 && (x[1] - 1.4).abs() < 1e-9);

        let eval = |xv: &[f64]| vec![2.0 * xv[0] + xv[1], xv[0] - xv[1]];
        let target = vec![1.5, -0.2];
        let weights = vec![1.0, 1.0];
        let mut cur = vec![0.0f64, 0.0f64];
        let mut y = eval(&cur);
        for _ in 0..8 {
            let r = multi_residuals(&y, &target, &weights, &[], 50.0);
            let mut jac = vec![vec![0.0; 2]; 2];
            let eps = 1e-4;
            for j in 0..2 {
                let mut xp = cur.clone();
                xp[j] += eps;
                let yp = eval(&xp);
                for i in 0..2 {
                    jac[i][j] = (yp[i] - y[i]) / eps;
                }
            }
            let dx = tune_multi_lm_step(&jac, &r, 0.05, 0.3);
            for j in 0..2 {
                cur[j] = (cur[j] + dx[j]).clamp(0.0, 1.0);
            }
            y = eval(&cur);
        }
        assert!((y[0] - 1.5).abs() < 1e-3 && (y[1] + 0.2).abs() < 1e-3, "LM did not converge: y={y:?}");

        let c = FxTuneMultiConstraintSpec {
            metric: "true_peak".into(), freq_hz: None, band_name: None,
            min: None, max: Some(-1.0),
        };
        let r_ok = multi_residuals(&[1.0, -2.0], &[1.0], &[1.0], std::slice::from_ref(&c), 50.0);
        assert_eq!(r_ok[1], 0.0);
        let r_bad = multi_residuals(&[1.0, -0.5], &[1.0], &[1.0], std::slice::from_ref(&c), 50.0);
        assert!(r_bad[1] > 20.0, "constraint violation must be penalized: {r_bad:?}");

        assert!(validate_multi_metric_ref("band_side_mid", None, Some("low_mid")).is_ok());
        assert!(validate_multi_metric_ref("band_side_mid", None, Some("bogus_band")).is_err());
        assert!(validate_multi_metric_ref("band_db", None, None).is_err());
        let m = json!({"stereo_bands": [{"name": "low_mid", "side_to_mid_db": -12.5, "correlation": 0.8}]});
        assert_eq!(
            tune_multi_metric_value(&m, "band_side_mid", None, Some("low_mid")).unwrap(),
            -12.5
        );
    }

    #[tokio::test]
    async fn measure_dynamics_source_window_and_loudest_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let pa = dir.path().join("dyn4s.wav");
        let sr = 48_000u32;
        let n = (sr as f64 * 4.0) as usize;
        let mut l = vec![0.0f32; n];
        let mut r = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let v = (0.25 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()) as f32;
            l[i] = v;
            r[i] = v * 0.8;
        }
        write_stereo_wav(&pa, sr, &l, &r);
        let bridge = BridgeClient::with_root(dir.path().to_path_buf());

        let out = measure_dynamics(
            &bridge,
            MeasureDynamicsParams {
                source: MasteringSourceParams {
                    path: Some(pa.to_string_lossy().into_owned()),
                    track_index: None, track: None, item_index: None,
                    start_time: Some(0.5), end_time: Some(3.5), exclude_track_indices: None,
                },
                timeline_seconds: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(out["source_window"]["start_seconds_in_file"], 0.5);
        assert_eq!(out["source_window"]["end_seconds_in_file"], 3.5);
        let l3 = &out["loudest_3s_window"];
        assert!(l3["offset_in_file_seconds"].as_f64().unwrap() >= 0.5);

        let short = measure_dynamics(
            &bridge,
            MeasureDynamicsParams {
                source: MasteringSourceParams {
                    path: Some(pa.to_string_lossy().into_owned()),
                    track_index: None, track: None, item_index: None,
                    start_time: Some(0.0), end_time: Some(1.0), exclude_track_indices: None,
                },
                timeline_seconds: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(short["loudest_3s_window"], Value::Null);
        assert!(short["source_window"]["duration_seconds"].as_f64().unwrap() > 0.9);
    }
}


#[cfg(test)]
mod compare_reference_ground_truth_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn write_wav16(path: &std::path::Path, sr: u32, chans: &[Vec<f32>]) {
        let nch = chans.len() as u16;
        let n = chans.iter().map(Vec::len).max().unwrap_or(0);
        let mut data = Vec::with_capacity(n * chans.len() * 2);
        for i in 0..n {
            for ch in chans {
                let v = ch.get(i).copied().unwrap_or(0.0).clamp(-1.0, 1.0);
                data.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
            }
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00");
        wav.extend_from_slice(&nch.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * nch as u32 * 2).to_le_bytes());
        wav.extend_from_slice(&(nch * 2).to_le_bytes());
        wav.extend_from_slice(b"\x10\x00data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    fn sine_stereo(amp: f32, freq: f64, secs: f64, sr: u32) -> Vec<Vec<f32>> {
        let n = (sr as f64 * secs) as usize;
        let l: Vec<f32> = (0..n)
            .map(|i| (amp as f64 * (2.0 * std::f64::consts::PI * freq * i as f64 / sr as f64).sin()) as f32)
            .collect();
        vec![l.clone(), l]
    }

    fn multi_zone_stereo(scale: f32, secs: f64, sr: u32) -> Vec<Vec<f32>> {
        // Real signal energy at all 5 tonal zone centers (sub/low_mid/mid/presence/air) so zone deltas are signal, not leakage floor.
        let tones = [(60.0f64, 0.04f32), (250.0, 0.05), (1000.0, 0.06), (3500.0, 0.05), (8000.0, 0.04)];
        let n = (sr as f64 * secs) as usize;
        let mut l = vec![0.0f32; n];
        for (f, a) in tones {
            for (i, slot) in l.iter_mut().enumerate() {
                *slot += scale * a * (2.0 * std::f64::consts::PI * f * i as f64 / sr as f64).sin() as f32;
            }
        }
        vec![l.clone(), l]
    }

    struct RefMockBridge {
        task: tokio::task::JoinHandle<()>,
        render_args: Arc<Mutex<Vec<Value>>>,
        bridge: BridgeClient,
    }

    fn start_ref_mock(root: &std::path::Path, mix_src_wav: &std::path::Path) -> RefMockBridge {
        let bridge = BridgeClient::with_root(root.to_path_buf())
            .with_adapter(crate::bridge::BridgeAdapterMode::Lua)
            .with_eel2_fallback(false);
        std::fs::create_dir_all(root.join("inbox")).unwrap();
        std::fs::create_dir_all(root.join("outbox")).unwrap();
        let render_args: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let ra_t = render_args.clone();
        let mix_path_str = mix_src_wav.to_string_lossy().into_owned();
        let inboxes = [root.join("inbox"), root.join("adapters/eel2/inbox")];
        for ib in &inboxes {
            std::fs::create_dir_all(ib).unwrap();
        }
        let task = tokio::spawn(async move {
            loop {
                for inbox in &inboxes {
                    if let Ok(rd) = std::fs::read_dir(inbox) {
                        for ent in rd.filter_map(|e| e.ok()) {
                            let p = ent.path();
                            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                                continue;
                            }
                            let Ok(raw) = std::fs::read_to_string(&p) else { continue };
                            let Ok(req) = serde_json::from_str::<crate::bridge::protocol::BridgeRequest>(&raw) else { continue };
                            if std::fs::remove_file(&p).is_err() {
                                continue;
                            }
                            let outbox = inbox.parent().unwrap().join("outbox");
                            std::fs::create_dir_all(&outbox).unwrap();
                            let data = match req.command.as_str() {
                                "item.get_all" => json!({
                                    "items": [{"index": 0, "position": 0.0, "length": 60.0, "start": 0.0, "end": 60.0, "track_index": 0}],
                                    "truncated": false
                                }),
                                "render.project" => {
                                    ra_t.lock().unwrap().push(req.args.clone());
                                    let out_path = req.args.get("output_path").and_then(Value::as_str).unwrap_or("").to_string();
                                    let start = req.args.get("start_time").and_then(Value::as_f64);
                                    let end = req.args.get("end_time").and_then(Value::as_f64);
                                    let src = audio_dsp::read_wav(&mix_path_str).unwrap();
                                    let w = audio_dsp::WavData { sample_rate: src.sample_rate, channels: src.channels };
                                    let trimmed = audio_dsp::trim_wav(&w, start, end).unwrap();
                                    write_wav16(std::path::Path::new(&out_path), trimmed.sample_rate, &trimmed.channels);
                                    json!({"output": out_path, "success": true})
                                }
                                _ => json!({}),
                            };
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
                }
                tokio::time::sleep(std::time::Duration::from_millis(3)).await;
            }
        });
        RefMockBridge { task, render_args, bridge }
    }

    #[tokio::test]
    async fn compare_to_reference_respects_explicit_window_over_seconds_and_gain_truth() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bridge_data");
        let sr = 48_000u32;
        let ref_path = tmp.path().join("ref.wav");
        let mix_src = tmp.path().join("mix_src.wav");
        write_wav16(&ref_path, sr, &multi_zone_stereo(1.0, 12.0, sr));
        let boost = 10f32.powf(6.0 / 20.0);
        write_wav16(&mix_src, sr, &multi_zone_stereo(boost, 12.0, sr));

        let mock = start_ref_mock(&root, &mix_src);
        let p = CompareReferenceParams {
            mix_track_index: None,
            reference_path: ref_path.to_string_lossy().into_owned(),
            reference_start_time: Some(0.0),
            reference_end_time: Some(8.0),
            mix_start_time: Some(1.0),
            mix_end_time: Some(9.0),
            exclude_track_indices: None,
            seconds: Some(5.0),
            resolution: Some("1/3".into()),
        };
        let out = compare_to_reference(&mock.bridge, p).await.unwrap();

        {
            let ra = mock.render_args.lock().unwrap();
            assert_eq!(ra.len(), 1, "expected exactly one render.project call, got {ra:?}");
            let s = ra[0]["start_time"].as_f64().unwrap();
            let e = ra[0]["end_time"].as_f64().unwrap();
            assert!((s - 1.0).abs() < 1e-6 && (e - 9.0).abs() < 1e-6, "explicit window must not be truncated by seconds: start={s} end={e}");
        }
        assert_eq!(out["mix_window"]["start"].as_f64().unwrap(), 1.0);
        assert_eq!(out["mix_window"]["end"].as_f64().unwrap(), 9.0);
        assert!(out["ignored_arguments"].to_string().contains("seconds"), "seconds must be reported in ignored_arguments: {out}");

        let lufs_delta = out["loudness"]["delta_lufs_mix_minus_ref"].as_f64().unwrap();
        let offset = out["loudness"]["suggested_master_offset_db"].as_f64().unwrap();
        assert!((lufs_delta - 6.0).abs() < 0.3, "+6 dB louder mix should give ~+6 LUFS delta, got {lufs_delta}");
        assert!((offset + lufs_delta).abs() < 0.05, "suggested offset should be opposite of delta: delta={lufs_delta} offset={offset}");

        // Pure gain change must NOT be reported as a tonal/EQ mismatch on loudness-matched zones.
        let zones = out["perceptual_zones_comparison"].as_object().unwrap();
        assert_eq!(zones.len(), 5);
        for (name, z) in zones {
            let td = z["tonal_delta_db_vs_ref_loudness"].as_f64().unwrap();
            assert!(td.abs() < 1.5, "pure gain change gave tonal mismatch {td} in zone {name}");
        }

        // Windows <30s must gate LRA-based compression advice (audit P1-2 regression).
        assert_eq!(out["dynamics_comparison"]["lra_comparison_meaningful"], json!(false));
        let note = out["dynamics_comparison"]["note"].as_str().unwrap();
        assert!(note.contains("shorter than 30s"), "unexpected short-window note: {note}");
        assert!(!note.contains("check bus compression"), "short window must not advise checking bus compression: {note}");
        assert_eq!(out["window_duration_mismatch"], json!(false));
        mock.task.abort();
    }

    #[tokio::test]
    async fn compare_to_reference_mismatched_window_durations_gate_lra_compression_advice() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        let ref_path = tmp.path().join("ref.wav");
        let mix_src = tmp.path().join("mix_src.wav");
        write_wav16(&ref_path, sr, &sine_stereo(0.2, 440.0, 12.0, sr));
        write_wav16(&mix_src, sr, &sine_stereo(0.25, 440.0, 12.0, sr));
        let mock = start_ref_mock(&tmp.path().join("bridge_data"), &mix_src);

        let p = CompareReferenceParams {
            mix_track_index: Some(0),
            reference_path: ref_path.to_string_lossy().into_owned(),
            reference_start_time: Some(0.0),
            reference_end_time: Some(4.0),
            mix_start_time: Some(2.0),
            mix_end_time: Some(8.0),
            exclude_track_indices: None,
            seconds: None,
            resolution: Some("1/1".into()),
        };
        // mix_track_index Some(0) would use render.stems path — keep master (-1) for render.project mock.
        let p = CompareReferenceParams { mix_track_index: Some(-1), ..p };
        let out = compare_to_reference(&mock.bridge, p).await.unwrap();
        assert_eq!(out["window_duration_mismatch"], json!(true), "{out}");
        assert_eq!(out["dynamics_comparison"]["lra_comparison_meaningful"], json!(false));
        let note = out["dynamics_comparison"]["note"].as_str().unwrap();
        assert!(note.contains("different durations"), "unexpected note: {note}");
        assert!(!note.contains("check bus compression"), "mismatched windows must not advise bus compression: {note}");
        mock.task.abort();
    }

    #[tokio::test]
    async fn compare_to_reference_auto_matches_reference_window_loudness() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        // 30 s reference: first 15 s quiet (amp 0.03), last 15 s loud (amp 0.2).
        let mut ref_l = sine_stereo(0.03, 440.0, 15.0, sr)[0].clone();
        ref_l.extend(sine_stereo(0.2, 440.0, 15.0, sr)[0].clone());
        let ref_path = tmp.path().join("ref_split.wav");
        write_wav16(&ref_path, sr, &[ref_l.clone(), ref_l]);

        // Mix matches the LOUD reference half (amp 0.2), 6 s window.
        let mix_src = tmp.path().join("mix_src.wav");
        write_wav16(&mix_src, sr, &sine_stereo(0.2, 440.0, 8.0, sr));
        let mock = start_ref_mock(&tmp.path().join("bridge_data"), &mix_src);

        let p = CompareReferenceParams {
            mix_track_index: None,
            reference_path: ref_path.to_string_lossy().into_owned(),
            reference_start_time: None,
            reference_end_time: None,
            mix_start_time: Some(1.0),
            mix_end_time: Some(7.0),
            exclude_track_indices: None,
            seconds: None,
            resolution: Some("1/3".into()),
        };
        let out = compare_to_reference(&mock.bridge, p).await.unwrap();
        let mw = &out["reference_matched_window"];
        assert!(mw.is_object(), "reference_matched_window must be returned for auto-match: {out}");
        let s = mw["start_seconds"].as_f64().unwrap();
        let e = mw["end_seconds"].as_f64().unwrap();
        assert!(s >= 12.0, "auto-matcher should locate loud reference segment near second half, got start={s} (expected >=12s, loud starts at 15s)");
        assert!((e - s - 6.0).abs() < 0.3, "matched window duration should track mix window (~6s): {s}..{e}");
        let lufs_delta = out["loudness"]["delta_lufs_mix_minus_ref"].as_f64().unwrap();
        assert!(lufs_delta.abs() < 2.5, "loudness-matched window should have small LUFS delta, got {lufs_delta}");
        mock.task.abort();
    }

    #[tokio::test]
    async fn compare_audio_files_plot_outputs_produce_valid_png_files() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        let pa = tmp.path().join("a.wav");
        let pb = tmp.path().join("b.wav");
        write_wav16(&pa, sr, &sine_stereo(0.25, 300.0, 2.0, sr));
        write_wav16(&pb, sr, &sine_stereo(0.32, 300.0, 2.0, sr));
        let plot1 = tmp.path().join("plots/overview.png");
        let plot2 = tmp.path().join("plots/spec.png");
        let p = CompareAudioFilesParams {
            path_a: pa.to_string_lossy().into_owned(),
            path_b: pb.to_string_lossy().into_owned(),
            output_plot_path: Some(plot1.to_string_lossy().into_owned()),
            output_spectrogram_plot_path: Some(plot2.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let out = compare_audio_files(p).await.unwrap();
        for path in [plot1, plot2] {
            assert!(path.is_file(), "expected plot file to be written: {path:?}");
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.len() > 10_000, "plot PNG suspiciously small ({} bytes)", bytes.len());
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "plot file not PNG");
        }
        assert!(out.get("output_plot_path").is_some() || out.get("output_spectrogram_plot_path").is_some(), "result must expose plot paths");
    }
}
