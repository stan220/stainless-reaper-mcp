//! Pure-Rust offline summing of cached post-track-FX stems (balance/pan/mute/gain-ride iterations without touching REAPER).

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const STEM_MANIFEST_FILE: &str = "stem_manifest.json";
pub const STEM_MANIFEST_KIND: &str = "srm_stem_manifest";

pub const BOUNDARY_NOTE: &str = "Pre-master-bus sum of cached post-track-FX stems; reflects only track fader/pan/mute (and passed gain_automation) changes. FX moves, MIDI/clip edits, track FX parameter changes or master-bus FX changes require a new render_stems/render_project pass. Always run one final live render for delivery/mastering decisions.";

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixStemSpec {
    /// Path to rendered stem audio file (WAV/FLAC etc.) on disk.
    pub path: String,
    /// Track index identity used for matching overrides and gain_automation.
    #[serde(default)]
    pub track_index: Option<i64>,
    /// Gain applied to the stem file in dB (default 0 dB = unchanged file audio).
    #[serde(default)]
    pub volume_db: Option<f64>,
    /// Additional relative gain adjustment in dB added on top of volume_db.
    #[serde(default)]
    pub volume_delta_db: Option<f64>,
    /// Attenuation-only balance/pan position -1..1 (0 = unchanged stereo L/R; -1 mutes R, +1 mutes L via cos taper).
    #[serde(default)]
    pub pan: Option<f64>,
    /// Mute this stem in the sum (default false).
    #[serde(default)]
    pub mute: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixOverrideSpec {
    /// Track index to match in stems / manifest.
    pub track_index: i64,
    /// Absolute fader position in dB: for manifest stems converted to relative gain (volume_db - manifest stem volume_db) so caller need not know pre-fader render gain; for explicit stems acts as file gain dB.
    #[serde(default)]
    pub volume_db: Option<f64>,
    /// Relative gain adjustment in dB added on top of volume_db / base gain.
    #[serde(default)]
    pub volume_delta_db: Option<f64>,
    /// Stereo balance/pan -1..1 override.
    #[serde(default)]
    pub pan: Option<f64>,
    /// Mute override.
    #[serde(default)]
    pub mute: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemGainAutomationSpec {
    /// Track index to modulate.
    pub track_index: i64,
    /// Piecewise-linear gain points [[time_s, gain_db], ...] on the same timeline basis as start_time/end_time. Holds first/last gain outside range.
    pub points: Vec<Vec<f64>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct MixStemsOfflineParams {
    /// Explicit stems list (mutually exclusive with manifest_path / from_render_dir).
    #[serde(default)]
    pub stems: Option<Vec<StemMixStemSpec>>,
    /// Path to stem_manifest.json written by render_stems (or fx CLI stems render).
    #[serde(default)]
    pub manifest_path: Option<String>,
    /// Prior render_stems output folder containing stem_manifest.json (alternative to manifest_path).
    #[serde(default)]
    pub from_render_dir: Option<String>,
    /// Per-track gain/pan/mute overrides matched by track_index.
    #[serde(default)]
    pub overrides: Option<Vec<StemMixOverrideSpec>>,
    /// Per-track piecewise-linear gain automation rides.
    #[serde(default)]
    pub gain_automation: Option<Vec<StemGainAutomationSpec>>,
    /// Window start in seconds on timeline basis (manifest start_time for manifest stems, stem_base_time for explicit stems; default = window start).
    #[serde(default)]
    pub start_time: Option<f64>,
    /// Window end in seconds (> start_time; default = end of longest stem).
    #[serde(default)]
    pub end_time: Option<f64>,
    /// Timeline time corresponding to sample 0 of stem files (default: manifest.start_time for manifest, 0.0 for explicit stems).
    #[serde(default)]
    pub stem_base_time: Option<f64>,
    /// Absolute output WAV file path.
    pub output_wav: String,
    /// Output WAV format: "float32" (default, preserves >0 dBFS peaks), "int24" or "int16".
    #[serde(default)]
    pub format: Option<String>,
    /// Overwrite existing output_wav (default false fails if file exists).
    #[serde(default)]
    pub overwrite: bool,
    /// Include compact LUFS-I / LRA / true-peak / sample-peak / per-zone RMS metrics in response (default true).
    #[serde(default)]
    pub include_metrics: Option<bool>,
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

pub fn pan_stereo_gains(pan: f64) -> (f64, f64) {
    let p = pan.clamp(-1.0, 1.0);
    if p < 0.0 {
        (1.0, (-p * std::f64::consts::FRAC_PI_2).cos())
    } else {
        ((p * std::f64::consts::FRAC_PI_2).cos(), 1.0)
    }
}

pub fn piecewise_gain_db(t: f64, points: &[(f64, f64)]) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    let idx = points.partition_point(|p| p.0 <= t);
    if idx == 0 {
        return points[0].1;
    }
    if idx >= points.len() {
        return points[points.len() - 1].1;
    }
    let (t0, g0) = points[idx - 1];
    let (t1, g1) = points[idx];
    if (t1 - t0).abs() < 1e-12 {
        return g1;
    }
    g0 + (g1 - g0) * ((t - t0) / (t1 - t0))
}

fn sample_at(ch: &[f32], idx_f: f64) -> f32 {
    if idx_f < 0.0 || ch.is_empty() {
        return 0.0;
    }
    let i0 = idx_f.floor() as usize;
    let s0 = ch.get(i0).copied().unwrap_or(0.0);
    let s1 = ch.get(i0 + 1).copied().unwrap_or(s0);
    let frac = (idx_f - i0 as f64) as f32;
    s0 + (s1 - s0) * frac
}

struct ResolvedStem {
    path: String,
    track_index: Option<i64>,
    base_rel_db: f64,
    base_pan: f64,
    base_mute: bool,
    manifest_fader_db: Option<f64>,
}

pub fn write_wav_buffer(
    sr: u32,
    left: &[f32],
    right: &[f32],
    format: &str,
) -> Result<(Vec<u8>, u64), String> {
    if left.len() != right.len() {
        return Err("internal stereo buffer length mismatch".into());
    }
    let n = left.len();
    let nch: u16 = 2;
    let (tag, bits, bytes_per_sample): (u16, u16, usize) = match format {
        "float32" => (3, 32, 4),
        "int24" => (1, 24, 3),
        "int16" => (1, 16, 2),
        other => {
            return Err(format!(
                "format must be 'float32', 'int24' or 'int16', got '{other}'"
            ));
        }
    };
    let block_align: u16 = nch * bytes_per_sample as u16;
    let byte_rate: u32 = sr.saturating_mul(block_align as u32);
    let mut data = Vec::with_capacity(n * block_align as usize);
    let mut clipped: u64 = 0;
    for i in 0..n {
        for v in [left[i], right[i]] {
            match (tag, bits) {
                (3, 32) => data.extend_from_slice(&v.to_le_bytes()),
                (1, 24) => {
                    if v < -1.0 || v > 1.0 {
                        clipped += 1;
                    }
                    let s = (v.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
                    data.push((s & 0xFF) as u8);
                    data.push(((s >> 8) & 0xFF) as u8);
                    data.push(((s >> 16) & 0xFF) as u8);
                }
                _ => {
                    if v < -1.0 || v > 1.0 {
                        clipped += 1;
                    }
                    let s = (v.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
                    data.extend_from_slice(&s.to_le_bytes());
                }
            }
        }
    }
    let has_fact = tag == 3;
    let riff_size = 36u32 + if has_fact { 12 } else { 0 } + data.len() as u32;
    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt \x10\x00\x00\x00");
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&nch.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    if has_fact {
        out.extend_from_slice(b"fact\x04\x00\x00\x00");
        out.extend_from_slice(&(n as u32).to_le_bytes());
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    Ok((out, clipped))
}

pub fn mix_stems_offline(p: &MixStemsOfflineParams) -> Result<Value, String> {
    let format = p
        .format
        .as_deref()
        .unwrap_or("float32")
        .to_ascii_lowercase();
    if !matches!(format.as_str(), "float32" | "int24" | "int16") {
        return Err(format!(
            "format must be 'float32', 'int24' or 'int16', got '{format}'"
        ));
    }
    let out_path = crate::host::safe_path(&p.output_wav).map_err(|e| format!("output_wav: {e}"))?;
    if out_path.exists() && !p.overwrite {
        return Err(format!(
            "Output file already exists: {} (pass overwrite=true to replace it)",
            out_path.display()
        ));
    }

    let explicit_non_empty = p.stems.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
    let has_manifest_input = p
        .manifest_path
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || p.from_render_dir
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if explicit_non_empty && has_manifest_input {
        return Err("Give either stems or manifest_path/from_render_dir, not both".into());
    }
    if p.stems.as_ref().is_some_and(|v| v.is_empty()) && !has_manifest_input {
        return Err("stems array is empty".into());
    }

    let mut stems: Vec<ResolvedStem> = Vec::new();
    let mut manifest_start: Option<f64> = None;
    if let Some(specs) = p.stems.as_ref().filter(|v| !v.is_empty()) {
        if specs.len() > 128 {
            return Err("at most 128 stems allowed per offline mix".into());
        }
        for (i, s) in specs.iter().enumerate() {
            if s.path.trim().is_empty() {
                return Err(format!("stems[{i}].path must be a non-empty file path"));
            }
            for (label, v) in [
                ("volume_db", s.volume_db),
                ("volume_delta_db", s.volume_delta_db),
                ("pan", s.pan),
            ] {
                if v.is_some_and(|x| !x.is_finite()) {
                    return Err(format!("stems[{i}].{label} must be a finite number"));
                }
            }
            stems.push(ResolvedStem {
                path: s.path.clone(),
                track_index: s.track_index,
                base_rel_db: s.volume_db.unwrap_or(0.0) + s.volume_delta_db.unwrap_or(0.0),
                base_pan: s.pan.unwrap_or(0.0),
                base_mute: s.mute.unwrap_or(false),
                manifest_fader_db: None,
            });
        }
    } else {
        let manifest_file = if let Some(mp) = p
            .manifest_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            PathBuf::from(mp)
        } else if let Some(dir) = p
            .from_render_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Path::new(dir).join(STEM_MANIFEST_FILE)
        } else {
            return Err("Provide non-empty `stems` or `manifest_path`/`from_render_dir`".into());
        };
        let manifest_file = crate::host::safe_path(&manifest_file.to_string_lossy())
            .map_err(|e| format!("manifest path: {e}"))?;
        let raw = std::fs::read_to_string(&manifest_file)
            .map_err(|e| format!("Cannot read stem manifest {}: {e}", manifest_file.display()))?;
        let m: Value = serde_json::from_str(&raw).map_err(|e| {
            format!(
                "Stem manifest {} is not valid JSON: {e}",
                manifest_file.display()
            )
        })?;
        let mstart = m.get("start_time").and_then(Value::as_f64).unwrap_or(0.0);
        manifest_start = Some(mstart);
        let entries = m
            .get("stems")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                format!(
                    "Manifest {} has no non-empty `stems` array",
                    manifest_file.display()
                )
            })?;
        if entries.len() > 128 {
            return Err("manifest lists more than 128 stems".into());
        }
        let manifest_dir = manifest_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        for (i, e) in entries.iter().enumerate() {
            let file_s = e
                .get("file")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("manifest stems[{i}] missing 'file' path string"))?;
            let fp = Path::new(file_s);
            let full_path = if fp.is_absolute() {
                fp.to_path_buf()
            } else {
                manifest_dir.join(fp)
            };
            let vol_db = e.get("volume_db").and_then(Value::as_f64);
            stems.push(ResolvedStem {
                path: full_path.to_string_lossy().into_owned(),
                track_index: e.get("track_index").and_then(Value::as_i64),
                base_rel_db: 0.0,
                base_pan: 0.0,
                base_mute: false,
                manifest_fader_db: vol_db,
            });
        }
    }

    let mut rel_db: Vec<f64> = stems.iter().map(|s| s.base_rel_db).collect();
    let mut pan: Vec<f64> = stems.iter().map(|s| s.base_pan).collect();
    let mut mute: Vec<bool> = stems.iter().map(|s| s.base_mute).collect();
    let mut ov_abs: Vec<Option<f64>> = vec![None; stems.len()];
    let mut ov_delta: Vec<f64> = vec![0.0; stems.len()];

    let mut unmatched_overrides = std::collections::BTreeSet::new();
    if let Some(ovs) = &p.overrides {
        for o in ovs {
            for (label, v) in [
                ("volume_db", o.volume_db),
                ("volume_delta_db", o.volume_delta_db),
                ("pan", o.pan),
            ] {
                if v.is_some_and(|x| !x.is_finite()) {
                    return Err(format!(
                        "override {label} for track_index {} must be finite",
                        o.track_index
                    ));
                }
            }
            let mut matched_any = false;
            for (idx, st) in stems.iter().enumerate() {
                if st.track_index == Some(o.track_index) {
                    matched_any = true;
                    if let Some(v) = o.volume_db {
                        let base_fader = st.manifest_fader_db.unwrap_or(0.0);
                        ov_abs[idx] = Some(if st.manifest_fader_db.is_some() {
                            v - base_fader
                        } else {
                            v
                        });
                    }
                    if let Some(d) = o.volume_delta_db {
                        ov_delta[idx] += d;
                    }
                    if let Some(pp) = o.pan {
                        pan[idx] = pp.clamp(-1.0, 1.0);
                    }
                    if let Some(m) = o.mute {
                        mute[idx] = m;
                    }
                }
            }
            if !matched_any {
                unmatched_overrides.insert(o.track_index);
            }
        }
    }
    for idx in 0..stems.len() {
        rel_db[idx] = ov_abs[idx].unwrap_or(rel_db[idx]) + ov_delta[idx];
    }

    // Validate and group gain_automation points by track_index.
    let mut auto_by_track: std::collections::HashMap<i64, Vec<(f64, f64)>> =
        std::collections::HashMap::new();
    if let Some(autos) = &p.gain_automation {
        for a in autos {
            if a.points.is_empty() {
                continue;
            }
            for pt in &a.points {
                if pt.len() != 2 || !pt[0].is_finite() || !pt[1].is_finite() {
                    return Err(format!(
                        "gain_automation points for track {} must be [time_s, gain_db] finite pairs",
                        a.track_index
                    ));
                }
            }
            let entry = auto_by_track.entry(a.track_index).or_default();
            for pt in &a.points {
                entry.push((pt[0], pt[1]));
            }
        }
        for pts in auto_by_track.values_mut() {
            pts.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
        }
    }
    let mut matched_auto_tracks = std::collections::BTreeSet::new();
    for st in &stems {
        if let Some(ti) = st.track_index
            && auto_by_track.contains_key(&ti)
        {
            matched_auto_tracks.insert(ti);
        }
    }
    let unmatched_auto: Vec<i64> = auto_by_track
        .keys()
        .copied()
        .filter(|k| !matched_auto_tracks.contains(k))
        .collect();

    // Load non-muted stems into memory.
    struct LoadedStem {
        ch0: Vec<f32>,
        ch1: Vec<f32>,
        sr: u32,
        track_index: Option<i64>,
        rel_db: f64,
        pan: f64,
        duration_s: f64,
    }
    let mut loaded: Vec<LoadedStem> = Vec::new();
    for (idx, st) in stems.iter().enumerate() {
        if mute[idx] {
            continue;
        }
        let wav = crate::audio_dsp::read_audio_file(&st.path).map_err(|e| {
            format!(
                "Cannot decode stem {} (track_index {:?}): {e}",
                st.path, st.track_index
            )
        })?;
        if wav.channels.is_empty() || wav.sample_rate == 0 {
            return Err(format!(
                "Stem file has no audio channels or invalid sample rate: {}",
                st.path
            ));
        }
        let ch0 = wav.channels[0].clone();
        let ch1 = wav.channels.get(1).cloned().unwrap_or_else(|| ch0.clone());
        let max_len = ch0.len().max(ch1.len());
        let duration_s = max_len as f64 / wav.sample_rate as f64;
        loaded.push(LoadedStem {
            ch0,
            ch1,
            sr: wav.sample_rate,
            track_index: st.track_index,
            rel_db: rel_db[idx],
            pan: pan[idx],
            duration_s,
        });
    }

    let base_time = p.stem_base_time.or(manifest_start).unwrap_or(0.0);
    if !base_time.is_finite() {
        return Err("stem_base_time / manifest start_time must be finite".into());
    }
    let out_sr = loaded.first().map(|s| s.sr).unwrap_or(48_000);
    let win_start = p.start_time.unwrap_or(base_time);
    let win_end = match p.end_time {
        Some(e) => e,
        None => {
            if loaded.is_empty() {
                return Err("All stems are muted and end_time is omitted — pass an explicit start_time/end_time window".into());
            }
            base_time + loaded.iter().map(|s| s.duration_s).fold(0.0, f64::max)
        }
    };
    if !win_start.is_finite() || !win_end.is_finite() || win_end <= win_start {
        return Err(format!(
            "Invalid mix window start_time={win_start} end_time={win_end} (require finite end_time > start_time)"
        ));
    }
    if win_end - win_start > 1800.0 {
        return Err("Offline mix window exceeds 1800 s cap per call".into());
    }
    let out_n = ((win_end - win_start) * out_sr as f64).round() as usize;
    if out_n == 0 || out_n > 30_000_000 {
        return Err(format!(
            "Invalid output frame count {out_n} for window [{win_start}, {win_end}] at {out_sr} Hz"
        ));
    }

    let mut out_l = vec![0.0f32; out_n];
    let mut out_r = vec![0.0f32; out_n];
    let inv_sr = 1.0f64 / out_sr as f64;

    for st in &loaded {
        let (pan_l, pan_r) = pan_stereo_gains(st.pan);
        let gain_lin = 10f64.powf(st.rel_db / 20.0) as f32;
        let base_l = gain_lin * pan_l as f32;
        let base_r = gain_lin * pan_r as f32;
        let pts = st.track_index.and_then(|ti| auto_by_track.get(&ti));
        let sr_f = st.sr as f64;
        for i in 0..out_n {
            let t = win_start + (i as f64) * inv_sr;
            let sf = (t - base_time) * sr_f;
            let l = sample_at(&st.ch0, sf);
            let r = sample_at(&st.ch1, sf);
            let auto_g = match pts {
                Some(ps) if !ps.is_empty() => 10f64.powf(piecewise_gain_db(t, ps) / 20.0) as f32,
                _ => 1.0,
            };
            out_l[i] += l * base_l * auto_g;
            out_r[i] += r * base_r * auto_g;
        }
    }

    let (wav_bytes, clipped_samples) = write_wav_buffer(out_sr, &out_l, &out_r, &format)?;
    let out_sha = sha256_hex_bytes(&wav_bytes);
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create output directory {}: {e}", parent.display()))?;
    }
    std::fs::write(&out_path, &wav_bytes)
        .map_err(|e| format!("Cannot write offline mix WAV {}: {e}", out_path.display()))?;

    let mut applied_rel: Vec<Value> = Vec::new();
    let mut per_stem_summary: Vec<Value> = Vec::new();
    for (idx, st) in stems.iter().enumerate() {
        applied_rel.push(json!({"track_index": st.track_index, "volume_delta_db": (rel_db[idx] * 1000.0).round() / 1000.0, "mute": mute[idx]}));
        per_stem_summary.push(json!({
            "track_index": st.track_index,
            "file": st.path,
            "mute": mute[idx],
            "applied_relative_volume_db": (rel_db[idx] * 1000.0).round() / 1000.0,
            "pan": pan[idx],
        }));
    }

    let mut result = json!({
        "source": "cached_stem_sum",
        "output_wav": out_path.to_string_lossy(),
        "sample_rate": out_sr,
        "channels": 2,
        "format": format,
        "sample_format": format,
        "bit_depth": if format == "float32" { 32 } else if format == "int24" { 24 } else { 16 },
        "start_time": win_start,
        "end_time": win_end,
        "duration_seconds": ((win_end - win_start) * 1000.0).round() / 1000.0,
        "bytes": wav_bytes.len(),
        "sha256": out_sha,
        "clipped_samples": clipped_samples,
        "applied_relative_volume_db": applied_rel,
        "stems": per_stem_summary,
        "boundary_note": BOUNDARY_NOTE,
    });
    if p.include_metrics.unwrap_or(true) {
        let chans = vec![out_l.clone(), out_r.clone()];
        let l = crate::audio_dsp::loudness(&chans, out_sr);
        let sp = crate::audio_dsp::spectrum(&chans, out_sr);
        let mut zone_rms = serde_json::Map::new();
        if let Some(zm) = sp.get("perceptual_zones").and_then(Value::as_object) {
            for (k, zv) in zm {
                zone_rms.insert(k.clone(), zv.get("dbfs").cloned().unwrap_or(Value::Null));
            }
        }
        result["metrics"] = json!({
            "integrated_lufs": l.get("integrated_lufs").cloned().unwrap_or(Value::Null),
            "loudness_range_lu": l.get("loudness_range_lu").cloned().unwrap_or(Value::Null),
            "true_peak_dbtp": l.get("true_peak_dbtp").cloned().unwrap_or(Value::Null),
            "sample_peak_dbfs": l.get("sample_peak_dbfs").cloned().unwrap_or(Value::Null),
            "short_term_max_lufs": l.get("short_term_max_lufs").cloned().unwrap_or(Value::Null),
            "zone_rms_dbfs": Value::Object(zone_rms),
        });
    }
    if !unmatched_overrides.is_empty() || !unmatched_auto.is_empty() {
        let mut warnings = Vec::new();
        if !unmatched_overrides.is_empty() {
            warnings.push(format!(
                "overrides track_index values not found among mixed stems: {:?}",
                unmatched_overrides.iter().collect::<Vec<_>>()
            ));
        }
        if !unmatched_auto.is_empty() {
            warnings.push(format!(
                "gain_automation track_index values not found among mixed stems: {unmatched_auto:?}"
            ));
        }
        result["warnings"] = json!(warnings);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn write_f32_wav(path: &Path, sr: u32, chans: &[Vec<f32>]) {
        let nch = chans.len() as u16;
        let n = chans.iter().map(|c| c.len()).max().unwrap_or(0);
        let mut data = Vec::with_capacity(n * chans.len() * 4);
        for i in 0..n {
            for ch in chans {
                data.extend_from_slice(&ch.get(i).copied().unwrap_or(0.0).to_le_bytes());
            }
        }
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x03\x00");
        b.extend_from_slice(&nch.to_le_bytes());
        b.extend_from_slice(&sr.to_le_bytes());
        b.extend_from_slice(&(sr * nch as u32 * 4).to_le_bytes());
        b.extend_from_slice(&(nch * 4).to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&data);
        std::fs::write(path, b).unwrap();
    }

    // Independent RIFF reader (returns format_tag, bits, channels, sample_rate, interleaved-decoded planar channels).
    fn read_riff(path: &Path) -> (u16, u16, u16, u32, Vec<Vec<f32>>) {
        let d = std::fs::read(path).unwrap();
        assert_eq!(&d[0..4], b"RIFF");
        assert_eq!(&d[8..12], b"WAVE");
        let mut pos = 12usize;
        let (mut tag, mut bits, mut nch, mut sr, mut align) = (0u16, 0u16, 0u16, 0u32, 0u16);
        let mut payload: &[u8] = &[];
        while pos + 8 <= d.len() {
            let cid = &d[pos..pos + 4];
            let sz = u32::from_le_bytes([d[pos + 4], d[pos + 5], d[pos + 6], d[pos + 7]]) as usize;
            let body = &d[pos + 8..(pos + 8 + sz).min(d.len())];
            if cid == b"fmt " {
                tag = u16::from_le_bytes([body[0], body[1]]);
                nch = u16::from_le_bytes([body[2], body[3]]);
                sr = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                align = u16::from_le_bytes([body[12], body[13]]);
                bits = u16::from_le_bytes([body[14], body[15]]);
            } else if cid == b"data" {
                payload = body;
            }
            pos += 8 + sz + (sz & 1);
        }
        let bps = (bits / 8) as usize;
        let frames = if align > 0 {
            payload.len() / align as usize
        } else {
            0
        };
        let mut chans = vec![Vec::with_capacity(frames); nch as usize];
        for f in 0..frames {
            for (c, ch_out) in chans.iter_mut().enumerate().take(nch as usize) {
                let off = f * align as usize + c * bps;
                let v = match (tag, bits) {
                    (3, 32) => f32::from_le_bytes([
                        payload[off],
                        payload[off + 1],
                        payload[off + 2],
                        payload[off + 3],
                    ]),
                    (1, 24) => {
                        let raw = (payload[off] as i32)
                            | ((payload[off + 1] as i32) << 8)
                            | ((payload[off + 2] as i32) << 16);
                        let signed = if raw & 0x80_0000 != 0 {
                            raw | !0xFF_FFFF
                        } else {
                            raw
                        };
                        (signed as f32) / 8_388_608.0
                    }
                    (1, 16) => {
                        let s = i16::from_le_bytes([payload[off], payload[off + 1]]);
                        (s as f32) / 32_768.0
                    }
                    other => panic!("unexpected fmt {other:?}"),
                };
                ch_out.push(v);
            }
        }
        (tag, bits, nch, sr, chans)
    }

    fn sine_freq(freq: f64, amp: f64, secs: f64, sr: u32) -> Vec<f32> {
        (0..(sr as f64 * secs) as usize)
            .map(|i| (amp * (2.0 * PI * freq * i as f64 / sr as f64).sin()) as f32)
            .collect()
    }

    #[test]
    fn pure_sum_gain_pan_mute_matches_sample_level_oracle_and_float_header() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 44_100u32;
        let a = sine_freq(220.0, 0.2, 1.0, sr);
        let b = sine_freq(440.0, 0.3, 1.0, sr);
        let pa = tmp.path().join("kick.wav");
        let pb = tmp.path().join("bass.wav");
        write_f32_wav(&pa, sr, &[a.clone(), a.clone()]);
        write_f32_wav(&pb, sr, &[b.clone(), b.clone()]);
        let out = tmp.path().join("sum_float.wav");

        let p = MixStemsOfflineParams {
            stems: Some(vec![
                StemMixStemSpec {
                    path: pa.to_string_lossy().into_owned(),
                    track_index: Some(0),
                    volume_db: None,
                    volume_delta_db: Some(-6.020599913279624),
                    pan: None,
                    mute: None,
                },
                StemMixStemSpec {
                    path: pb.to_string_lossy().into_owned(),
                    track_index: Some(1),
                    volume_db: Some(6.020599913279624),
                    volume_delta_db: None,
                    pan: None,
                    mute: Some(true),
                },
            ]),
            output_wav: out.to_string_lossy().into_owned(),
            format: Some("float32".into()),
            ..Default::default()
        };
        let data = mix_stems_offline(&p).expect("mix must succeed");
        assert_eq!(data["source"], json!("cached_stem_sum"));
        assert!(
            data["boundary_note"]
                .as_str()
                .unwrap_or("")
                .contains("Pre-master-bus sum")
        );
        assert!(data["applied_relative_volume_db"].is_array(), "{data}");
        assert!(data["metrics"]["integrated_lufs"].is_number(), "{data}");
        assert!(data["metrics"]["true_peak_dbtp"].is_number());
        assert!(data["metrics"]["loudness_range_lu"].is_number());
        assert!(data["metrics"]["zone_rms_dbfs"].is_object());

        let via_symph = crate::audio_dsp::read_audio_file(&out.to_string_lossy())
            .expect("symphonia/audio_dsp reads float32 output WAV");
        assert_eq!(via_symph.sample_rate, sr);
        let (tag, bits, nch, osr, chans) = read_riff(&out);
        assert_eq!((tag, bits, nch, osr), (3, 32, 2, sr));
        assert_eq!(chans[0].len(), sr as usize);
        // Stem 0 gain = 10^(-6.0206/20) = 0.5; stem 1 muted -> expected 0.5 * a.
        for i in (0..a.len()).step_by(97) {
            let expected = a[i] * 0.5f32;
            assert!(
                (chans[0][i] - expected).abs() < 1e-4,
                "sample {i}: got {} expected {expected}",
                chans[0][i]
            );
        }

        // int24 format writes PCM tag 1, 24 bits.
        let out24 = tmp.path().join("sum24.wav");
        let p24 = MixStemsOfflineParams {
            format: Some("int24".into()),
            output_wav: out24.to_string_lossy().into_owned(),
            ..p.clone()
        };
        mix_stems_offline(&p24).unwrap();
        let (tag24, bits24, _, _, chans24) = read_riff(&out24);
        assert_eq!((tag24, bits24), (1, 24));
        assert!((chans24[0][1000] - chans[0][1000]).abs() < 1e-4);
    }

    #[test]
    fn pan_balance_attenuation_law_and_piecewise_automation() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        let a = sine_freq(100.0, 0.4, 2.0, sr);
        let pa = tmp.path().join("a.wav");
        write_f32_wav(&pa, sr, &[a.clone(), a.clone()]);
        let out = tmp.path().join("pan_auto.wav");

        // pan = -1 mutes R channel completely, leaves L at unity; automation 0 dB -> -20 dB linear over 1s.
        let p = MixStemsOfflineParams {
            stems: Some(vec![StemMixStemSpec {
                path: pa.to_string_lossy().into_owned(),
                track_index: Some(7),
                volume_db: None,
                volume_delta_db: None,
                pan: Some(-1.0),
                mute: None,
            }]),
            gain_automation: Some(vec![StemGainAutomationSpec {
                track_index: 7,
                points: vec![vec![0.0, 0.0], vec![1.0, -20.0]],
            }]),
            start_time: Some(0.0),
            end_time: Some(2.0),
            output_wav: out.to_string_lossy().into_owned(),
            include_metrics: Some(false),
            ..Default::default()
        };
        let data = mix_stems_offline(&p).unwrap();
        assert!(
            data.get("metrics").is_none() || data["metrics"].is_null(),
            "include_metrics=false omits metrics"
        );
        let (_, _, _, _, chans) = read_riff(&out);
        for i in (0..a.len()).step_by(53) {
            assert!(
                chans[1][i].abs() < 1e-6,
                "hard-left pan must mute R channel"
            );
            let t = i as f64 / sr as f64;
            let auto_db = if t <= 1.0 { -20.0 * t } else { -20.0 };
            let expected = a[i] as f64 * 10f64.powf(auto_db / 20.0);
            assert!(
                (chans[0][i] as f64 - expected).abs() < 2e-4,
                "at t={t}: got {} expected {expected}",
                chans[0][i]
            );
        }
    }

    #[test]
    fn manifest_mode_relative_fader_override_and_project_window_slicing() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        // 3 seconds of sine; manifest starts at project t=10.0s.
        let a = sine_freq(330.0, 0.5, 3.0, sr);
        let pa = tmp.path().join("stem_ti5.wav");
        write_f32_wav(&pa, sr, &[a.clone(), a.clone()]);
        let manifest = json!({
            "version": 1, "kind": "srm_stem_manifest", "start_time": 10.0, "end_time": 13.0,
            "stems": [{"track_index": 5, "track_name": "Bass", "file": pa.to_string_lossy(), "volume_db": -3.0, "pan": 0.0}],
        });
        let mp = tmp.path().join(STEM_MANIFEST_FILE);
        std::fs::write(&mp, serde_json::to_string(&manifest).unwrap()).unwrap();
        let out = tmp.path().join("mix_from_manifest.wav");

        // Window project 10.5..11.0 (0.5s..1.0s into file), override fader to -9 dB from render -3 dB => -6 dB relative.
        let p = MixStemsOfflineParams {
            from_render_dir: Some(tmp.path().to_string_lossy().into_owned()),
            overrides: Some(vec![StemMixOverrideSpec {
                track_index: 5,
                volume_db: Some(-9.0),
                volume_delta_db: None,
                pan: None,
                mute: None,
            }]),
            start_time: Some(10.5),
            end_time: Some(11.0),
            output_wav: out.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let data = mix_stems_offline(&p).expect("manifest mix succeeds");
        assert_eq!(data["source"], json!("cached_stem_sum"));
        let (_, _, _, _, chans) = read_riff(&out);
        assert_eq!(
            chans[0].len(),
            (0.5 * sr as f64).round() as usize,
            "0.5s window length"
        );
        let gain_rel = 10f64.powf(-6.0 / 20.0);
        for i in (0..chans[0].len()).step_by(37) {
            let src_idx = (0.5 * sr as f64).round() as usize + i;
            let expected = a[src_idx] as f64 * gain_rel;
            assert!(
                (chans[0][i] as f64 - expected).abs() < 2e-3,
                "i={i}: got {} expected {expected}",
                chans[0][i]
            );
        }
    }

    #[test]
    fn validation_rejects_bad_inputs_and_existing_output_without_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 44_100u32;
        let pa = tmp.path().join("one.wav");
        write_f32_wav(&pa, sr, &[vec![0.1; sr as usize], vec![0.1; sr as usize]]);

        let base = MixStemsOfflineParams {
            stems: Some(vec![StemMixStemSpec {
                path: pa.to_string_lossy().into_owned(),
                track_index: Some(0),
                volume_db: None,
                volume_delta_db: None,
                pan: None,
                mute: None,
            }]),
            output_wav: tmp.path().join("out.wav").to_string_lossy().into_owned(),
            ..Default::default()
        };
        mix_stems_offline(&base).unwrap();
        assert!(
            mix_stems_offline(&base).is_err(),
            "second run without overwrite=true must fail"
        );

        let mut p_both = base.clone();
        p_both.manifest_path = Some(tmp.path().join("m.json").to_string_lossy().into_owned());
        assert!(
            mix_stems_offline(&p_both).is_err(),
            "stems and manifest_path both given rejected"
        );

        let mut p_win = base.clone();
        p_win.output_wav = tmp.path().join("w2.wav").to_string_lossy().into_owned();
        p_win.start_time = Some(2.0);
        p_win.end_time = Some(1.0);
        assert!(mix_stems_offline(&p_win).is_err(), "end <= start rejected");

        let mut p_fmt = base.clone();
        p_fmt.format = Some("mp3".into());
        assert!(
            mix_stems_offline(&p_fmt).is_err(),
            "unsupported format rejected"
        );

        let mut p_none = base.clone();
        p_none.stems = None;
        assert!(
            mix_stems_offline(&p_none).is_err(),
            "neither stems nor manifest rejected"
        );
    }
}
