//! Post-render loudness/spectral metrics, baseline comparison and mute verification payloads (#46).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::analysis_tools::{self, CompareAudioFilesParams, FragmentInputNamed, FragmentInputSpec};
use crate::audio_dsp;



#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderAnalyzeWindow {
    /// Window start seconds from file start (default 0).
    #[serde(default)]
    pub start_seconds: Option<f64>,
    /// Window end seconds (default file end minus tail).
    #[serde(default)]
    pub end_seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderCompareTarget {
    /// Baseline WAV path on disk.
    pub path: String,
    /// Optional label for comparison entry.
    #[serde(default)]
    pub label: Option<String>,
    /// Baseline window start seconds (default 0).
    #[serde(default)]
    pub start_time_b: Option<f64>,
    /// Baseline window end seconds (> start_time_b).
    #[serde(default)]
    pub end_time_b: Option<f64>,
}

pub fn analyze_window_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "object",
        "properties": {
            "start_seconds": { "type": "number", "description": "Window start seconds from file start (default 0)." },
            "end_seconds": { "type": "number", "description": "Window end seconds (> start_seconds; default end minus tail)." }
        }
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderAnalysisSpec {
    pub analyze: bool,
    pub analyze_window: Option<RenderAnalyzeWindow>,
    pub compare_to: Vec<RenderCompareTarget>,
    pub compare_multiple: bool,
    pub compare_compact: bool,
    pub compare_normalize: String,
    pub metrics_only: bool,
}

impl RenderAnalysisSpec {
    #[allow(clippy::too_many_arguments)]
    pub fn from_inputs(
        analyze: Option<bool>,
        analyze_window: Option<RenderAnalyzeWindow>,
        compare_to: Option<&Value>,
        compare_compact: Option<bool>,
        compare_normalize: Option<&str>,
        metrics_only: Option<bool>,
    ) -> Result<Option<Self>, String> {
        let mut targets: Vec<RenderCompareTarget> = Vec::new();
        let mut compare_multiple = false;
        if let Some(v) = compare_to.filter(|v| !v.is_null()) {
            match v {
                Value::String(s) => {
                    targets.push(RenderCompareTarget {
                        path: s.trim().to_string(),
                        label: None,
                        start_time_b: None,
                        end_time_b: None,
                    });
                }
                Value::Array(arr) => {
                    compare_multiple = true;
                    if arr.is_empty() {
                        return Err("compare_to array must be non-empty when given".into());
                    }
                    for item in arr {
                        match item {
                            Value::String(s) => targets.push(RenderCompareTarget {
                                path: s.trim().to_string(),
                                label: None,
                                start_time_b: None,
                                end_time_b: None,
                            }),
                            Value::Object(_) => {
                                let t: RenderCompareTarget = serde_json::from_value(item.clone())
                                    .map_err(|e| format!("invalid compare_to entry: {e}"))?;
                                targets.push(t);
                            }
                            _ => return Err("compare_to array items must be strings or {path, label?, start_time_b?, end_time_b?} objects".into()),
                        }
                    }
                }
                Value::Object(_) => {
                    let t: RenderCompareTarget = serde_json::from_value(v.clone())
                        .map_err(|e| format!("invalid compare_to object: {e}"))?;
                    targets.push(t);
                }
                _ => return Err("compare_to must be a WAV path string, an array of paths, or {path, label?, start_time_b?, end_time_b?} (or array of them)".into()),
            }
        }

        let compare_normalize = compare_normalize.unwrap_or("none").trim().to_string();
        if !matches!(compare_normalize.as_str(), "none" | "lufs") {
            return Err(format!("compare_normalize must be 'none' or 'lufs', got '{compare_normalize}'"));
        }

        if let Some(w) = &analyze_window {
            for (label, val) in [("start_seconds", w.start_seconds), ("end_seconds", w.end_seconds)] {
                if let Some(x) = val
                    && (!x.is_finite() || x < 0.0)
                {
                    return Err(format!("analyze_window.{label} must be finite and >= 0"));
                }
            }
            if let (Some(s), Some(e)) = (w.start_seconds, w.end_seconds)
                && e <= s
            {
                return Err("analyze_window.end_seconds must be greater than start_seconds".into());
            }
        }

        for t in &mut targets {
            if t.path.is_empty() {
                return Err("compare_to path must be non-empty".into());
            }
            let checked = crate::host::safe_path(&t.path).map_err(|e| format!("compare_to path: {e}"))?;
            t.path = checked.to_string_lossy().into_owned();
            if !std::path::Path::new(&t.path).is_file() {
                return Err(format!("compare_to baseline file not found: {}", t.path));
            }
            for (label, val) in [("start_time_b", t.start_time_b), ("end_time_b", t.end_time_b)] {
                if let Some(x) = val
                    && (!x.is_finite() || x < 0.0)
                {
                    return Err(format!("compare_to.{label} must be finite and >= 0"));
                }
            }
            if let (Some(s), Some(e)) = (t.start_time_b, t.end_time_b)
                && e <= s
            {
                return Err("compare_to.end_time_b must be greater than start_time_b".into());
            }
        }

        let metrics_only = metrics_only.unwrap_or(false);
        let mut do_analyze = analyze.unwrap_or(false);
        if metrics_only && !do_analyze && targets.is_empty() {
            do_analyze = true;
        }
        if !do_analyze && targets.is_empty() && !metrics_only {
            return Ok(None);
        }
        Ok(Some(Self {
            analyze: do_analyze,
            analyze_window,
            compare_to: targets,
            compare_multiple,
            compare_compact: compare_compact.unwrap_or(true),
            compare_normalize,
            metrics_only,
        }))
    }

    pub fn is_active(&self) -> bool {
        self.analyze || !self.compare_to.is_empty() || self.metrics_only
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

pub fn compute_metrics_block(wav: &audio_dsp::WavData, sr: u32, ws: f64, we: f64) -> Value {
    let l = audio_dsp::loudness(&wav.channels, sr);
    let d = crate::mastering_dsp::dynamics_analysis(&wav.channels, sr, None);
    let sp = audio_dsp::spectrum_with_resolution(&wav.channels, sr, "1/3");
    let mut shares = serde_json::Map::new();
    for z in ["sub", "low_mid", "mid", "presence", "air"] {
        let share = sp
            .get("perceptual_zones")
            .and_then(|pz| pz.get(z))
            .and_then(|zv| zv.get("share_pct"))
            .cloned()
            .unwrap_or(json!(0.0));
        shares.insert(z.to_string(), share);
    }
    let over_0 = l.get("samples_over_0dbfs").and_then(Value::as_u64).unwrap_or(0);
    let flat_top = l.get("flat_top_ratio").and_then(Value::as_f64).unwrap_or(0.0);
    let sample_peak_db = l.get("sample_peak_dbfs").and_then(Value::as_f64).unwrap_or(-120.0);
    let duration_s = wav.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr.max(1) as f64;
    json!({
        "lufs_i": l["integrated_lufs"],
        "lufs_s_max": l["short_term_max_lufs"],
        "lra": l["loudness_range_lu"],
        "true_peak_dbtp": l["true_peak_dbtp"],
        "sample_peak_dbfs": l["sample_peak_dbfs"],
        "flat_top_ratio": l["flat_top_ratio"],
        "samples_over_0dbfs": l["samples_over_0dbfs"],
        "crest_factor_db": d["crest_factor_db"],
        "micro_crest_20ms_median_db": d["micro_crest_20ms_median_db"],
        "perceptual_zones_share_pct": Value::Object(shares),
        "duration_s": round3(duration_s),
        "sr": sr,
        "clipping": over_0 > 0 || (sample_peak_db >= -0.01 && flat_top >= 0.2),
        "window": { "start_seconds": round3(ws), "end_seconds": round3(we) },
    })
}

fn analysis_window_bounds_for_file(path: &str, spec: &RenderAnalysisSpec, tail_s: f64) -> Result<(f64, f64), String> {
    let raw = audio_dsp::read_audio_file(path)?;
    let sr = raw.sample_rate.max(1);
    let total = raw.channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let file_dur = total as f64 / sr as f64;
    Ok(analysis_window_bounds(file_dur, spec, tail_s))
}

fn analysis_window_bounds(file_dur: f64, spec: &RenderAnalysisSpec, tail_s: f64) -> (f64, f64) {
    let default_end = if tail_s > 0.0 {
        (file_dur - tail_s).max(0.05).min(file_dur)
    } else {
        file_dur
    };
    let ws = spec
        .analyze_window
        .as_ref()
        .and_then(|w| w.start_seconds)
        .unwrap_or(0.0)
        .max(0.0)
        .min(file_dur);
    let we = spec
        .analyze_window
        .as_ref()
        .and_then(|w| w.end_seconds)
        .unwrap_or(default_end)
        .min(file_dur);
    (ws, we)
}

fn compute_metrics_for_path(path: &str, spec: &RenderAnalysisSpec, tail_s: f64) -> Result<Value, String> {
    let raw = audio_dsp::read_audio_file(path)?;
    let sr = raw.sample_rate.max(1);
    let total = raw.channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let file_dur = total as f64 / sr as f64;
    let (ws, we) = analysis_window_bounds(file_dur, spec, tail_s);
    let trimmed = audio_dsp::trim_wav(&raw, Some(ws), Some(we))?;
    let actual_dur = trimmed.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr as f64;
    Ok(compute_metrics_block(&trimmed, sr, ws, (ws + actual_dur).min(file_dur)))
}

fn zone_short(val: &Value) -> f64 {
    val.as_f64().unwrap_or(0.0)
}

fn slim_comparison_from_fragment(frag: &Value, target: &RenderCompareTarget) -> Value {
    let default_label = std::path::Path::new(&target.path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| target.path.clone());
    let label = target.label.clone().unwrap_or(default_label);
    let lod = &frag["loudness_and_dynamics"];
    let mut zones = serde_json::Map::new();
    for z in ["sub", "low_mid", "mid", "presence", "air"] {
        let zv = &frag["perceptual_zones"][z];
        zones.insert(
            z.to_string(),
            json!({
                "delta_db": zv.get("delta_db").cloned().unwrap_or(Value::Null),
                "raw_delta_db": zv.get("raw_delta_db").cloned().unwrap_or(Value::Null),
                "share_delta_pp": zv.get("share_delta_pp").cloned().unwrap_or(Value::Null),
            }),
        );
    }
    let lod_slim = json!({
        "lufs_i": lod.get("lufs_i").cloned().unwrap_or(Value::Null),
        "true_peak_db": lod.get("true_peak_db").cloned().unwrap_or(Value::Null),
        "micro_crest_db": lod.get("micro_crest_db").cloned().unwrap_or(Value::Null),
        "crest_factor_db": lod.get("crest_factor_db").cloned().unwrap_or(Value::Null),
        "lra": lod.get("lra").cloned().unwrap_or(Value::Null),
    });
    let f = |p: &Value| p.as_f64().unwrap_or(0.0);
    let lufs_delta = frag.get("lufs_delta_db").and_then(Value::as_f64).unwrap_or(0.0);
    let pass_t = frag.get("pass_tonal").and_then(Value::as_bool).unwrap_or(false);
    let pass = frag.get("pass").and_then(Value::as_bool).unwrap_or(false);
    let flags = frag.get("flags").cloned().unwrap_or_else(|| json!([]));
    let flags_str = flags.as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let z = |name: &str| zone_short(frag["perceptual_zones"][name].get("share_delta_pp").unwrap_or(&Value::Null));
    let summary_text = format!(
        "Loudness ({label}): render LUFS-I {:.2} vs baseline {:.2} ({:+.2} LU); true peak {:.2} vs {:.2} dBTP ({:+.2} dB); pass={}.\nDynamics: micro-crest {:.2} vs {:.2} dB ({:+.2} dB), crest {:.1} vs {:.1} dB, LRA {:.1} vs {:.1} LU; pass_tonal={}.\nZone share delta pp: sub {:+.1}, low_mid {:+.1}, mid {:+.1}, presence {:+.1}, air {:+.1}. Flags: {}",
        f(&lod["lufs_i"]["b"]), f(&lod["lufs_i"]["a"]), lufs_delta,
        f(&lod["true_peak_db"]["b"]), f(&lod["true_peak_db"]["a"]), f(&lod["true_peak_db"]["delta"]),
        pass,
        f(&lod["micro_crest_db"]["b"]), f(&lod["micro_crest_db"]["a"]), f(&lod["micro_crest_db"]["delta"]),
        f(&lod["crest_factor_db"]["b"]), f(&lod["crest_factor_db"]["a"]),
        f(&lod["lra"]["b"]), f(&lod["lra"]["a"]), pass_t,
        z("sub"), z("low_mid"), z("mid"), z("presence"), z("air"),
        if flags_str.is_empty() { "none".to_string() } else { flags_str },
    );
    json!({
        "label": label,
        "baseline_path": target.path,
        "lufs_delta_db": frag.get("lufs_delta_db").cloned().unwrap_or(Value::Null),
        "rms_delta_db": frag.get("rms_delta_db").cloned().unwrap_or(Value::Null),
        "loudness_and_dynamics": lod_slim,
        "perceptual_zones": Value::Object(zones),
        "pass": pass,
        "pass_tonal": pass_t,
        "flags": flags,
        "flags_tonal": frag.get("flags_tonal").cloned().unwrap_or_else(|| json!([])),
        "hints": frag.get("hints").cloned().unwrap_or_else(|| json!([])),
        "summary_text": summary_text,
    })
}

fn collect_files_for_comparison(data: &Value, kind: &str) -> Vec<(Option<i64>, Option<String>, String)> {
    let key = if kind == "render.stems" { "stems" } else { "files" };
    let arr = data.get(key).and_then(Value::as_array).or_else(|| data.get("files").and_then(Value::as_array));
    if let Some(arr) = arr {
        let mut out = Vec::new();
        for e in arr {
            if e.get("missing").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(p) = e.get("file").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                out.push((
                    e.get("track_index").and_then(Value::as_i64),
                    e.get("track_name").and_then(Value::as_str).map(str::to_string),
                    p.to_string(),
                ));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    if let Some(o) = data.get("output").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return vec![(None, None, o.to_string())];
    }
    Vec::new()
}

async fn compute_comparisons_for_file(
    rendered_path: &str,
    spec: &RenderAnalysisSpec,
    default_render_window: Option<(f64, f64)>,
) -> (Vec<Value>, Vec<String>) {
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    for t in &spec.compare_to {
        let b_start = t.start_time_b.unwrap_or(0.0);
        let b_end = t.end_time_b;
        let (r_start, r_end) = default_render_window.unwrap_or((0.0, 0.0));
        let mut frag_json = json!({
            "name": t.label.clone().unwrap_or_else(|| "render_vs_baseline".to_string()),
            "start": b_start,
            "end": b_end.unwrap_or(b_start + (r_end - r_start).max(1.0)),
            "start_a": b_start,
            "start_b": r_start,
        });
        if let Some(be) = b_end {
            frag_json["end"] = json!(be);
            frag_json["end_a"] = json!(be);
        }
        if r_end > r_start {
            frag_json["end_b"] = json!(r_end);
        }
        let frag_spec: FragmentInputSpec = match serde_json::from_value::<FragmentInputNamed>(frag_json) {
            Ok(n) => FragmentInputSpec::Named(n),
            Err(e) => {
                warnings.push(format!("compare_to fragment spec error: {e}"));
                continue;
            }
        };
        let mut cp: CompareAudioFilesParams = match serde_json::from_value(json!({
            "path_a": t.path,
            "path_b": rendered_path,
            "normalize": spec.compare_normalize,
            "compact": spec.compare_compact,
            "align_lag": false,
            "resolution": "1/3",
        })) {
            Ok(p) => p,
            Err(e) => {
                warnings.push(format!("compare_to params error: {e}"));
                continue;
            }
        };
        cp.fragments = Some(vec![frag_spec]);
        match analysis_tools::compare_audio_files_with_bridge(None, cp).await {
            Ok(v) => {
                if let Some(arr) = v.get("fragments").and_then(Value::as_array)
                    && let Some(first) = arr.first()
                {
                    items.push(slim_comparison_from_fragment(first, t));
                } else {
                    let w = v.get("warnings").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")).unwrap_or_default();
                    warnings.push(format!("compare_to {} produced no fragment ({w})", t.path));
                }
            }
            Err(e) => {
                warnings.push(format!("compare_to {} failed: {e}", t.path));
            }
        }
    }
    (items, warnings)
}

pub async fn enrich_render_data(mut data: Value, spec: &RenderAnalysisSpec, kind: &str) -> Value {
    let mut warnings: Vec<String> = Vec::new();
    let files_list = collect_files_for_comparison(&data, kind);
    let tail_s = data.get("tail_seconds").and_then(Value::as_f64).unwrap_or(0.0);

    if spec.analyze && !files_list.is_empty() {
        let paths: Vec<String> = files_list.iter().map(|(_, _, p)| p.clone()).collect();
        let spec_c = spec.clone();
        let computed = tokio::task::spawn_blocking(move || {
            paths
                .into_iter()
                .map(|p| compute_metrics_for_path(&p, &spec_c, tail_s))
                .collect::<Vec<_>>()
        })
        .await;

        let mut per_file: Vec<Option<Value>> = Vec::new();
        match computed {
            Ok(res) => {
                for r in res {
                    match r {
                        Ok(m) => per_file.push(Some(m)),
                        Err(e) => {
                            per_file.push(None);
                            warnings.push(format!("post-render analyze failed on file: {e}"));
                        }
                    }
                }
            }
            Err(e) => {
                warnings.push(format!("post-render analyze worker failed: {e}"));
            }
        }

        let attach_to = if kind == "render.stems" { "stems" } else { "files" };
        let mut stem_metrics_arr = Vec::new();
        for (i, m) in per_file.into_iter().enumerate() {
            if let Some(mv) = m {
                if let Some(arr) = data.get_mut(attach_to).and_then(Value::as_array_mut)
                    && let Some(entry) = arr.get_mut(i).and_then(Value::as_object_mut)
                {
                    entry.insert("metrics".into(), mv.clone());
                }
                if attach_to != "files"
                    && let Some(arr) = data.get_mut("files").and_then(Value::as_array_mut)
                    && let Some(entry) = arr.get_mut(i).and_then(Value::as_object_mut)
                {
                    entry.insert("metrics".into(), mv.clone());
                }
                if kind == "render.stems" && files_list.len() > 1 {
                    stem_metrics_arr.push(json!({
                        "track_index": files_list[i].0,
                        "track_name": files_list[i].1,
                        "file": files_list[i].2,
                        "metrics": mv,
                    }));
                }
            }
        }
        if kind != "render.stems" || files_list.len() == 1 {
            let first_m = data
                .get(attach_to)
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|e| e.get("metrics"))
                .cloned();
            if let Some(m) = first_m {
                data["metrics"] = m;
            }
        } else if !stem_metrics_arr.is_empty() {
            data["stem_metrics"] = Value::Array(stem_metrics_arr);
        }
    }

    if !spec.compare_to.is_empty() {
        let window_pair = if kind == "render.project" {
            if let Some((_, _, p)) = files_list.first() {
                analysis_window_bounds_for_file(p, spec, tail_s)
                    .ok()
                    .filter(|(ws, we)| we > ws)
            } else {
                None
            }
        } else {
            None
        };
        if kind != "render.stems" || files_list.len() <= 1 {
            let target_path = files_list
                .first()
                .map(|(_, _, p)| p.clone())
                .or_else(|| data.get("output").and_then(Value::as_str).map(str::to_string));
            if let Some(rp) = target_path {
                let (items, w) = compute_comparisons_for_file(&rp, spec, window_pair).await;
                warnings.extend(w);
                if !items.is_empty() {
                    if spec.compare_multiple {
                        data["comparisons"] = Value::Array(items.clone());
                    }
                    data["comparison"] = items[0].clone();
                }
            }
        } else {
            for (i, (_, _, path)) in files_list.iter().enumerate() {
                let (items, w) = compute_comparisons_for_file(path, spec, None).await;
                warnings.extend(w);
                if !items.is_empty()
                    && let Some(arr) = data.get_mut("stems").and_then(Value::as_array_mut)
                    && let Some(entry) = arr.get_mut(i).and_then(Value::as_object_mut)
                {
                    if spec.compare_multiple {
                        entry.insert("comparisons".into(), Value::Array(items.clone()));
                    }
                    entry.insert("comparison".into(), items[0].clone());
                }
            }
            let first_comp = data.get("stems").and_then(Value::as_array).and_then(|a| a.first())
                .and_then(|e| e.get("comparison")).cloned();
            if let Some(c) = first_comp {
                data["comparison"] = c;
            }
        }
    }

    data["warnings"] = json!(warnings);
    if spec.metrics_only {
        return project_metrics_only(&data, kind);
    }
    data
}

pub fn project_metrics_only(data: &Value, kind: &str) -> Value {
    let files_list = collect_files_for_comparison(data, kind);
    let files_paths: Vec<Value> = files_list.iter().map(|(_, _, p)| json!(p)).collect();
    let mut compact = serde_json::Map::new();
    if let Some(o) = data
        .get("output_path")
        .or_else(|| data.get("output"))
        .cloned()
        .or_else(|| files_list.first().map(|(_, _, p)| json!(p)))
    {
        compact.insert("output_path".into(), o);
    }
    compact.insert("files".into(), Value::Array(files_paths));
    if kind == "render.stems"
        && let Some(stems) = data.get("stems").and_then(Value::as_array)
    {
        let slim_stems: Vec<Value> = stems
            .iter()
            .map(|s| {
                json!({
                    "track_index": s.get("track_index").cloned().unwrap_or(Value::Null),
                    "track_name": s.get("track_name").cloned().unwrap_or(Value::Null),
                    "file": s.get("file").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        compact.insert("stems".into(), Value::Array(slim_stems));
    }
    for k in [
        "render_wall_seconds", "audio_seconds", "render_speed_ratio", "metrics", "stem_metrics",
        "comparison", "comparisons", "mutes_verified", "format_matches_requested", "manifest_path",
        "slow_render", "slow_render_warning", "retry_advice",
    ] {
        if let Some(v) = data.get(k).filter(|v| !v.is_null()) {
            compact.insert(k.to_string(), v.clone());
        }
    }
    let warnings = data.get("warnings").cloned().unwrap_or_else(|| json!([]));
    compact.insert("warnings".into(), warnings);
    Value::Object(compact)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tone_wav(path: &std::path::Path, secs: f64, freq: f64, gain: f64, tail_secs: f64) {
        let sr = 48000u32;
        let n = (sr as f64 * secs) as usize;
        let tn = (sr as f64 * tail_secs) as usize;
        let mut samples = Vec::with_capacity(n + tn);
        for i in 0..n {
            samples.push(((i as f64 * 2.0 * std::f64::consts::PI * freq / sr as f64).sin() * gain) as f32);
        }
        samples.resize(n + tn, 0.0);
        let mut bytes = Vec::new();
        let data_len = samples.len() * 2;
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
        bytes.extend_from_slice(&sr.to_le_bytes());
        bytes.extend_from_slice(&(sr * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data_len as u32).to_le_bytes());
        for s in samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn spec_validation_rejects_missing_baseline_and_bad_normalize_before_render() {
        assert!(RenderAnalysisSpec::from_inputs(Some(true), None, None, None, None, None).unwrap().is_some());
        assert!(RenderAnalysisSpec::from_inputs(None, None, None, None, None, None).unwrap().is_none());
        let dir = tempfile::tempdir().unwrap();
        let missing_p = dir.path().join("does_not_exist_46.wav");
        let err = RenderAnalysisSpec::from_inputs(None, None, Some(&json!(missing_p.to_string_lossy().to_string())), None, None, None).unwrap_err();
        assert!(err.contains("not found"), "{err}");
        let w = dir.path().join("base.wav");
        write_tone_wav(&w, 1.0, 440.0, 0.3, 0.0);
        let err2 = RenderAnalysisSpec::from_inputs(None, None, Some(&json!(w.to_string_lossy())), None, Some("power"), None).unwrap_err();
        assert!(err2.contains("compare_normalize"), "{err2}");
        let spec = RenderAnalysisSpec::from_inputs(None, None, None, None, None, Some(true)).unwrap().unwrap();
        assert!(spec.analyze && spec.metrics_only);
    }

    #[tokio::test]
    async fn metrics_and_compare_to_produce_issue_shape_and_metrics_only_projection() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("render.wav");
        let b = dir.path().join("baseline.wav");
        write_tone_wav(&a, 1.5, 220.0, 0.5, 0.5);
        write_tone_wav(&b, 2.0, 220.0, 0.25, 0.0);

        let compare_to = json!(b.to_string_lossy().to_string());
        let spec = RenderAnalysisSpec::from_inputs(
            Some(true), None, Some(&compare_to), Some(true), Some("none"), Some(true),
        )
        .unwrap()
        .unwrap();
        let data = json!({
            "rendered": true,
            "output": a.to_string_lossy(),
            "files": [{"file": a.to_string_lossy()}],
            "tail_seconds": 0.5,
            "render_wall_seconds": 0.4, "audio_seconds": 2.0,
            "verbose_extra": {"lots": [1, 2, 3, 4, 5]},
        });
        let out = enrich_render_data(data, &spec, "render.project").await;
        assert!(out.get("verbose_extra").is_none(), "metrics_only strips verbose fields: {out}");
        let m = &out["metrics"];
        for k in [
            "lufs_i", "lufs_s_max", "lra", "true_peak_dbtp", "sample_peak_dbfs", "flat_top_ratio",
            "samples_over_0dbfs", "crest_factor_db", "micro_crest_20ms_median_db", "perceptual_zones_share_pct",
            "duration_s", "sr", "clipping",
        ] {
            assert!(!m[k].is_null(), "metrics missing {k}: out={out}");
        }
        assert_eq!(m["clipping"], json!(false));
        assert!(m["duration_s"].as_f64().unwrap() < 1.55, "tail excluded by default: {m}");
        let c = &out["comparison"];
        assert!(c["lufs_delta_db"].as_f64().unwrap() > 4.0, "louder render must have positive lufs_delta_db (render - baseline): {c}");
        assert!(c["pass"].is_boolean() && c["pass_tonal"].is_boolean());
        assert!(c["perceptual_zones"]["sub"]["share_delta_pp"].as_f64().is_some());
        let st = c["summary_text"].as_str().unwrap();
        assert_eq!(st.lines().count(), 3, "3-line summary_text: {st}");
        assert_eq!(out["warnings"], json!([]));

        let raw_m = compute_metrics_for_path(a.to_string_lossy().as_ref(), &RenderAnalysisSpec {
            analyze: true, analyze_window: Some(RenderAnalyzeWindow { start_seconds: Some(0.1), end_seconds: Some(0.6) }),
            compare_to: vec![], compare_multiple: false, compare_compact: true, compare_normalize: "none".into(), metrics_only: false,
        }, 0.0).unwrap();
        assert!((raw_m["duration_s"].as_f64().unwrap() - 0.5).abs() < 0.01, "{raw_m}");
    }
}
