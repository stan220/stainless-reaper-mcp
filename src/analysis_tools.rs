use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::audio_dsp::{self, DrumHit};
use crate::bridge::BridgeClient;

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
    /// Bridge command name (e.g. fx.set_param) or MCP tool name (e.g. track_set_volume) to execute after baseline render.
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
    pub track: Option<String>,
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
    pub start_time: Option<f64>,
    pub end_time: Option<f64>,
    pub seconds: Option<f64>,
    pub dry_run: Option<bool>,
}

pub fn to_pretty_result(res: Result<Value, String>) -> String {
    match res {
        Ok(data) => {
            serde_json::to_string_pretty(&json!({"success": true, "engine": "rust", "data": data}))
                .unwrap_or_else(|e| format!("{{\"success\":false,\"error\":\"{e}\"}}"))
        }
        Err(msg) => serde_json::to_string_pretty(&json!({
            "success": false,
            "error": {"code": "ANALYSIS_FAILED", "message": msg, "retryable": false}
        }))
        .unwrap_or_else(|e| format!("{{\"success\":false,\"error\":\"{e}\"}}")),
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

async fn bridge_call(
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
        .map_err(|e| format!("Bridge transport error on {command}: {e}"))?;
    if resp.ok {
        Ok(resp.data.unwrap_or(Value::Null))
    } else {
        let msg = resp
            .error
            .map(|e| format!("{}: {}", e.code, e.message))
            .unwrap_or_else(|| "unknown bridge error".into());
        Err(format!("{command} failed: {msg}"))
    }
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

async fn all_items(bridge: &BridgeClient, track_index: i64) -> Result<Vec<Value>, String> {
    let d = bridge_call(
        bridge,
        "item.get_all",
        json!({"track_index": track_index, "max_results": 2000}),
        None,
        false,
        30,
    )
    .await?;
    Ok(d.get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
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

async fn compute_window(
    bridge: &BridgeClient,
    track_filter: i64,
    item_index: Option<i64>,
    start: Option<f64>,
    end: Option<f64>,
    max_len: Option<f64>,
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
    let items = all_items(bridge, track_filter).await?;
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
        let e = end.unwrap_or(ie);
        if e <= s {
            return Err("Requested window does not overlap item".into());
        }
        return Ok(Window { start: s, end: e });
    }

    if let (Some(s), Some(e)) = (start, end) {
        let overlaps = spans.iter().any(|&(a, b)| b > s && a < e);
        if !overlaps {
            return Err(format!(
                "No media items overlap requested range [{s}, {e}] on target; refusing render to avoid empty-render dialog"
            ));
        }
        let (ws, we) = match max_len {
            Some(ml) if e - s > ml => (s, s + ml),
            _ => (s, e),
        };
        return Ok(Window { start: ws, end: we });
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

async fn render_master(
    bridge: &BridgeClient,
    s: f64,
    e: f64,
    dir: &TempDirGuard,
) -> Result<WavHolder, String> {
    let out_path = dir.join("master.wav");
    let res = bridge_call(
        bridge,
        "render.project",
        json!({
            "output_path": out_path, "start_time": s, "end_time": e,
            "tail_seconds": 0, "overwrite": true, "format_code": "evaw",
            "skip_postprocessing": true, "delay_seconds": 0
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
        render_master(bridge, win.start, win.end, &dir).await?.0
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
    Ok(out)
}

pub async fn measure_tracks(
    bridge: &BridgeClient,
    p: MeasureTracksParams,
) -> Result<Value, String> {
    let spectrum = p.spectrum.unwrap_or(false);
    let items_all = all_items(bridge, -1).await?;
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
            if v.is_empty() {
                return Err("Project has no tracks with items to measure".into());
            }
            v
        }
    };
    chosen.sort_unstable();

    let win = compute_window(bridge, -1, None, p.start_time, p.end_time, None).await?;
    let mut active = Vec::new();
    let mut silent_entries = Vec::new();
    for &ti in &chosen {
        let has_overlap = items_all.iter().any(|it| {
            it.get("track_index").and_then(Value::as_i64) == Some(ti)
                && item_span(it)
                    .map(|(a, b)| b > win.start && a < win.end)
                    .unwrap_or(false)
        });
        if has_overlap {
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
    let win = compute_window(bridge, ti, None, p.start_time, None, Some(seconds)).await?;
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
    let lufs = l
        .get("integrated_lufs")
        .and_then(Value::as_f64)
        .unwrap_or(-70.0);
    let lra = l
        .get("loudness_range_lu")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let centroid = sp.get("centroid_hz").and_then(Value::as_f64).unwrap_or(0.0);
    let corr = sp.get("correlation").and_then(Value::as_f64).unwrap_or(1.0);
    let sub = band_db_at(&sp, 31.5).max(band_db_at(&sp, 63.0));
    let mid = band_db_at(&sp, 250.0)
        .max(band_db_at(&sp, 500.0))
        .max(band_db_at(&sp, 1000.0));
    let crest = peak_db - rms_db;

    let mut recs: Vec<String> = Vec::new();
    if sub > mid + 6.0 {
        recs.push("Low end dominates the midrange by >6 dB in the loudest octave bands; check sub/bass balance or a high-pass filter.".into());
    }
    if peak_db > -0.5 {
        recs.push(
            "Sample peak is very close to or above 0 dBFS; check headroom before limiting.".into(),
        );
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
        recs.push("Measured loudness, dynamics and spectral balance look unremarkable on standard thresholds; compare with mix target reference.".into());
    }

    Ok(json!({
        "ok": true, "engine": "rust_native_dsp",
        "track_index": ti, "track_name": tname,
        "window": {"start": win.start, "end": win.end, "seconds": win.end - win.start},
        "loudness": l, "spectrum": sp,
        "dynamics": {"crest_factor_db": (crest * 10.0).round() / 10.0, "loudness_range_lu": lra},
        "tonal_indicators": spectrum_summary_extras(&sp),
        "recommendations": recs,
        "note": "Native Rust BS.1770 LUFS and FFT spectrum analysis of an isolated track render (native Rust DSP, no external processes).",
        "centroid_hz": centroid,
    }))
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
    let win = compute_window(bridge, -1, None, None, None, Some(seconds)).await?;
    let active: Vec<i64> = dedup
        .iter()
        .copied()
        .filter(|&ti| {
            // check per-track overlap below with all_items cache
            let _ = ti;
            true
        })
        .collect();

    let items = all_items(bridge, -1).await?;
    let mut render_list = Vec::new();
    for &ti in &active {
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
            "track_index": ti, "command": command, "error": e,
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
        "lufs_i" | "lufs_s_max" | "rms_db" | "peak_db" | "true_peak" | "centroid_hz"
    ) {
        return Err("target.metric must be one of lufs_i, lufs_s_max, rms_db, peak_db, true_peak, centroid_hz".into());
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
        let key = match metric {
            "lufs_i" => "lufs_i",
            "lufs_s_max" => "lufs_s_max",
            "rms_db" => "rms_db",
            "peak_db" => "peak_db",
            "true_peak" => "true_peak",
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
}
