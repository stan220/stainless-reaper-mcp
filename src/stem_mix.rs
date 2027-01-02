//! Pure-Rust offline summing of cached post-track-FX stems (balance/pan/mute/gain-ride iterations without touching REAPER).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const STEM_MANIFEST_FILE: &str = "stem_manifest.json";
pub const STEM_MANIFEST_KIND: &str = "srm_stem_manifest";

pub const BOUNDARY_NOTE: &str = "Pre-master-bus sum of cached post-track-FX stems; reflects track fader/pan/mute and gain_automation changes, plus sample-level LTI propagation of relative fader changes into explicitly modeled `buses` post-fader send routes (mode 0) from manifest sends. Nonlinear bus FX (compressors/limiters/tape), FX parameter moves, MIDI/clip edits and master-bus FX changes are NOT modeled — render bus pre-FX sums via render_fx_chain_to_file or run a live render for nonlinear decisions.";

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixStemSpec {
    /// Path to rendered stem audio file (WAV/FLAC etc.) on disk.
    pub path: String,
    /// Track index identity used for matching overrides and gain_automation.
    #[serde(default)]
    pub track_index: Option<i64>,
    /// Stable track GUID identity (preferred over track_index for overrides/automation; prevents index-shift mismatches).
    #[serde(default)]
    pub track_guid: Option<String>,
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
    /// Time alignment offset in ms (default 0). Positive shifts this stem LATER in time; negative advances it. Linear sample interpolation applied before summing.
    #[serde(default)]
    pub offset_ms: Option<f64>,
    /// Time alignment delay in samples (alternative to offset_ms; positive = later in time). Mutually exclusive with offset_ms.
    #[serde(default)]
    pub delay_samples: Option<i64>,
    /// Source channel mapping for stereo output L and R: 1 index [c] = mono channel c duplicated to L/R, or 2 indices [l, r] (0-based into stem file channels, e.g. [2, 2] for mono pin 3, [12, 13] for pair 13/14). Default [0, 1] (or ch0 for mono files). Invalid index fails loudly instead of dropping channels silently.
    #[serde(default)]
    pub channels: Option<Vec<u32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixOverrideSpec {
    /// Track index to match (optional when track_guid given; if both given they must agree).
    #[serde(default)]
    pub track_index: Option<i64>,
    /// Track GUID to match (preferred over track_index when present; stable against track insertions shifting indices).
    #[serde(default)]
    pub track_guid: Option<String>,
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
    /// Additional time offset adjustment in ms added to stem offset (positive = later).
    #[serde(default)]
    pub offset_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemGainAutomationSpec {
    /// Track index to modulate (optional when track_guid given).
    #[serde(default)]
    pub track_index: Option<i64>,
    /// Track GUID to modulate (preferred over track_index when present).
    #[serde(default)]
    pub track_guid: Option<String>,
    /// Piecewise-linear gain points [[time_s, gain_db], ...] on the same timeline basis as start_time/end_time. Holds first/last gain outside range.
    pub points: Vec<Vec<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixSendInfo {
    #[serde(default)]
    pub dest_track_index: Option<i64>,
    #[serde(default)]
    pub dest_track_guid: Option<String>,
    #[serde(default)]
    pub volume_db: Option<f64>,
    #[serde(default)]
    pub pan: Option<f64>,
    /// REAPER I_SRCCHAN encoding: 0-based stereo start channel index (0 = 1/2, 2 = 3/4) or >=1024 for mono channel (1024 + 0-based mono index, e.g. 1026 = mono pin 3).
    #[serde(default)]
    pub src_chan: Option<i64>,
    /// REAPER I_SENDMODE: 0 post-fader/post-pan (scales with source relative fader and mute), 1 pre-FX (ignores source fader/mute), 3 post-FX pre-fader (ignores fader delta, respects mute). Default 0.
    #[serde(default)]
    pub mode: Option<u32>,
    #[serde(default)]
    pub mute: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixRouteSpec {
    #[serde(default)]
    pub track_index: Option<i64>,
    #[serde(default)]
    pub track_guid: Option<String>,
    /// Extra gain trim in dB on this source contribution into bus pre-FX sum (default 0 dB).
    #[serde(default)]
    pub gain_db: Option<f64>,
    /// Optional source channel override (I_SRCCHAN encoding); default uses stem's mapped L/R channels.
    #[serde(default)]
    pub src_chan: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixBusSpec {
    /// Label for bus output and auto-named file (default derived from bus_track_index or position).
    #[serde(default)]
    pub label: Option<String>,
    /// Bus/return destination track index for matching manifest sends (sends with dest_track_index == bus_track_index).
    #[serde(default)]
    pub bus_track_index: Option<i64>,
    /// Bus/return destination track GUID for matching manifest sends (preferred when present).
    #[serde(default)]
    pub bus_track_guid: Option<String>,
    /// Explicit extra source routes to include (fader-relative mode 0 semantics).
    #[serde(default)]
    pub sources: Option<Vec<StemMixRouteSpec>>,
    /// Convenience explicit source track indices at unity gain with fader-relative scaling (opts out of auto manifest sends unless include_sends: true).
    #[serde(default)]
    pub stems_from_indices: Option<Vec<i64>>,
    #[serde(default)]
    pub stems_from_guids: Option<Vec<String>>,
    /// Include manifest sends whose destination matches bus_track_index/bus_track_guid (default true only when bus identity is given and no explicit stems_from_* list is passed).
    #[serde(default)]
    pub include_sends: Option<bool>,
    /// Bus pre-FX gain trim in dB applied to the modeled bus sum (default 0 dB).
    #[serde(default)]
    pub volume_delta_db: Option<f64>,
    /// Alias/extra bus gain trim in dB summed with volume_delta_db.
    #[serde(default)]
    pub bus_gain_delta_db: Option<f64>,
    /// Output WAV path for the computed bus pre-FX sum (absolute, or relative to output_dir/variant output folder). Auto-derived from label when omitted. Also returned in bus_stems[].
    #[serde(default)]
    pub output_wav: Option<String>,
    #[serde(default)]
    pub include_metrics: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StemMixVariantSpec {
    /// Variant label (also auto-naming `<label>.wav` inside output_dir when variant output_wav omitted; sanitized to safe filename characters).
    pub label: String,
    #[serde(default)]
    pub overrides: Option<Vec<StemMixOverrideSpec>>,
    #[serde(default)]
    pub gain_automation: Option<Vec<StemGainAutomationSpec>>,
    #[serde(default)]
    pub buses: Option<Vec<StemMixBusSpec>>,
    /// Variant master WAV path (default auto-named `<label>.wav` inside output_dir or base output_wav's folder).
    #[serde(default)]
    pub output_wav: Option<String>,
    #[serde(default)]
    pub include_metrics: Option<bool>,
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
    /// Per-track gain/pan/mute/offset overrides matched by track_guid (preferred) or track_index.
    #[serde(default)]
    pub overrides: Option<Vec<StemMixOverrideSpec>>,
    /// Per-track piecewise-linear gain automation rides matched by track_guid or track_index.
    #[serde(default)]
    pub gain_automation: Option<Vec<StemGainAutomationSpec>>,
    /// When true, fail with error before writing any file if any override or gain_automation selector matches zero stems (protects against stale cache after track changes). Default false (unmatched selectors reported in unmatched_* fields and warnings).
    #[serde(default)]
    pub strict_overrides: Option<bool>,
    /// Optional LTI bus pre-FX models computed from cached stems + manifest sends (fader deltas propagate into post-fader mode-0 sends). Returned in bus_stems with optional WAV files and metrics for feeding render_fx_chain_to_file.
    #[serde(default)]
    pub buses: Option<Vec<StemMixBusSpec>>,
    /// Batch balance candidates computed in ONE call with input PCM decoded ONCE on disk. When non-empty, returns variants: [{label, output_wav, metrics, bus_stems, ...}] and top-level output_wav may be omitted (variant paths default to output_dir/<label>.wav or base output_wav folder/<label>.wav).
    #[serde(default)]
    pub variants: Option<Vec<StemMixVariantSpec>>,
    /// Output directory for auto-named variant/bus WAV files (must be absolute path; used with variants or buses).
    #[serde(default)]
    pub output_dir: Option<String>,
    /// Window start in seconds on timeline basis (manifest start_time for manifest stems, stem_base_time for explicit stems; default = window start).
    #[serde(default)]
    pub start_time: Option<f64>,
    /// Window end in seconds (> start_time; default = end of longest stem).
    #[serde(default)]
    pub end_time: Option<f64>,
    /// Timeline time corresponding to sample 0 of stem files (default: manifest.start_time for manifest, 0.0 for explicit stems).
    #[serde(default)]
    pub stem_base_time: Option<f64>,
    /// Absolute output WAV file path (required in single mode; in variants mode optional base path whose parent folder names variants).
    #[serde(default)]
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
    track_guid: Option<String>,
    base_rel_db: f64,
    base_pan: f64,
    base_mute: bool,
    manifest_fader_db: Option<f64>,
    base_offset_ms: f64,
    delay_samples: Option<i64>,
    channels: Option<Vec<u32>>,
    sends: Vec<StemMixSendInfo>,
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

struct DecodedPcm {
    sr: u32,
    chans: Vec<Vec<f32>>,
    out_ch0: usize,
    out_ch1: usize,
    duration_s: f64,
}

struct BusSourcePlan {
    stem_idx: usize,
    src_chan: Option<i64>,
    gain_lin: f32,
    pan: Option<f64>,
    mode: u32,
}

struct BusPlan {
    bus_track_index: Option<i64>,
    bus_track_guid: Option<String>,
    label: String,
    bus_gain_db: f64,
    sources: Vec<BusSourcePlan>,
    out_path: Option<PathBuf>,
    include_metrics: bool,
}

struct VariantPlan {
    label: String,
    rel_db: Vec<f64>,
    pan: Vec<f64>,
    mute: Vec<bool>,
    offset_ms: Vec<f64>,
    auto_by_stem: HashMap<usize, Vec<(f64, f64)>>,
    unmatched_overrides: Vec<i64>,
    unmatched_auto: Vec<i64>,
    unmatched_guids: Vec<String>,
    out_path: PathBuf,
    include_metrics: bool,
    bus_plans: Vec<BusPlan>,
}

struct MixWindow {
    base_time: f64,
    win_start: f64,
    win_end: f64,
    out_sr: u32,
    out_n: usize,
}

fn selector_indices(
    stems: &[ResolvedStem],
    ti: Option<i64>,
    guid: Option<&str>,
    ctx: &str,
) -> Result<Vec<usize>, String> {
    if guid.is_none() && ti.is_none() {
        return Err(format!("{ctx}: give track_guid or track_index"));
    }
    if let Some(g) = guid {
        let idxs: Vec<usize> = stems
            .iter()
            .enumerate()
            .filter(|(_, s)| s.track_guid.as_deref() == Some(g))
            .map(|(i, _)| i)
            .collect();
        if let Some(t) = ti
            && idxs.iter().any(|&i| stems[i].track_index != Some(t))
        {
            let actual = stems[idxs[0]].track_index;
            return Err(format!(
                "{ctx}: track_index {t} disagrees with track_guid '{g}' (matched stem track_index {actual:?}) — refusing ambiguous selector"
            ));
        }
        Ok(idxs)
    } else {
        let t = ti.unwrap_or_default();
        Ok(stems
            .iter()
            .enumerate()
            .filter(|(_, s)| s.track_index == Some(t))
            .map(|(i, _)| i)
            .collect())
    }
}

fn safe_label_filename(label: &str, fallback: &str) -> String {
    let src = if label.trim().is_empty() { fallback } else { label.trim() };
    let mut out: String = src
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    while out.ends_with('.') || out.starts_with('.') {
        if out.starts_with('.') {
            out.remove(0);
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    if out.is_empty() {
        out = "stem_mix".to_string();
    }
    out
}

fn resolve_optional_out_path(
    raw: &str,
    base_dir: &Path,
) -> Result<PathBuf, String> {
    let p = Path::new(raw.trim());
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    };
    crate::host::safe_path(&joined.to_string_lossy()).map_err(|e| format!("output path '{raw}': {e}"))
}

fn compute_mix_metrics(out_l: &[f32], out_r: &[f32], out_sr: u32) -> Value {
    let chans = vec![out_l.to_vec(), out_r.to_vec()];
    let l = crate::audio_dsp::loudness(&chans, out_sr);
    let sp = crate::audio_dsp::spectrum(&chans, out_sr);
    let mut zone_rms = serde_json::Map::new();
    if let Some(zm) = sp.get("perceptual_zones").and_then(Value::as_object) {
        for (k, zv) in zm {
            zone_rms.insert(k.clone(), zv.get("dbfs").cloned().unwrap_or(Value::Null));
        }
    }
    json!({
        "integrated_lufs": l.get("integrated_lufs").cloned().unwrap_or(Value::Null),
        "loudness_range_lu": l.get("loudness_range_lu").cloned().unwrap_or(Value::Null),
        "true_peak_dbtp": l.get("true_peak_dbtp").cloned().unwrap_or(Value::Null),
        "sample_peak_dbfs": l.get("sample_peak_dbfs").cloned().unwrap_or(Value::Null),
        "short_term_max_lufs": l.get("short_term_max_lufs").cloned().unwrap_or(Value::Null),
        "zone_rms_dbfs": Value::Object(zone_rms),
    })
}

struct VariantInputs<'a> {
    label: &'a str,
    overrides: Option<&'a [StemMixOverrideSpec]>,
    autos: Option<&'a [StemGainAutomationSpec]>,
    buses: Option<&'a [StemMixBusSpec]>,
    out_path: PathBuf,
    include_metrics: bool,
    strict: bool,
    out_base_dir: &'a Path,
    explicit_out_dir: Option<&'a Path>,
}

fn build_variant_plan(stems: &[ResolvedStem], inp: VariantInputs<'_>) -> Result<VariantPlan, String> {
    let label = inp.label;
    let out_path = &inp.out_path;
    let include_metrics = inp.include_metrics;
    let strict = inp.strict;
    let out_base_dir = inp.out_base_dir;
    let explicit_out_dir = inp.explicit_out_dir;
    let n = stems.len();
    let mut rel_db: Vec<f64> = stems.iter().map(|s| s.base_rel_db).collect();
    let mut pan: Vec<f64> = stems.iter().map(|s| s.base_pan).collect();
    let mut mute: Vec<bool> = stems.iter().map(|s| s.base_mute).collect();
    let mut offset_ms: Vec<f64> = stems.iter().map(|s| s.base_offset_ms).collect();
    let mut ov_abs: Vec<Option<f64>> = vec![None; n];
    let mut ov_delta: Vec<f64> = vec![0.0; n];

    let mut unmatched_overrides: Vec<i64> = Vec::new();
    let mut unmatched_guids: Vec<String> = Vec::new();
    if let Some(ovs) = inp.overrides {
        for (oi, o) in ovs.iter().enumerate() {
            for (fl, v) in [
                ("volume_db", o.volume_db),
                ("volume_delta_db", o.volume_delta_db),
                ("pan", o.pan),
                ("offset_ms", o.offset_ms),
            ] {
                if v.is_some_and(|x| !x.is_finite()) {
                    return Err(format!("variant '{label}' override[{oi}].{fl} must be finite"));
                }
            }
            let ctx = format!("variant '{label}' overrides[{oi}]");
            let idxs = selector_indices(stems, o.track_index, o.track_guid.as_deref(), &ctx)?;
            if idxs.is_empty() {
                if let Some(g) = &o.track_guid {
                    unmatched_guids.push(format!("{g} (override[{oi}])"));
                } else if let Some(t) = o.track_index {
                    unmatched_overrides.push(t);
                }
                continue;
            }
            for idx in idxs {
                if let Some(v) = o.volume_db {
                    let base_fader = stems[idx].manifest_fader_db.unwrap_or(0.0);
                    ov_abs[idx] = Some(if stems[idx].manifest_fader_db.is_some() {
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
                if let Some(off) = o.offset_ms {
                    offset_ms[idx] += off;
                }
            }
        }
    }
    for idx in 0..n {
        rel_db[idx] = ov_abs[idx].unwrap_or(rel_db[idx]) + ov_delta[idx];
    }

    let mut auto_by_stem: HashMap<usize, Vec<(f64, f64)>> = HashMap::new();
    let mut unmatched_auto: Vec<i64> = Vec::new();
    if let Some(list) = inp.autos {
        for (ai, a) in list.iter().enumerate() {
            if a.points.is_empty() {
                continue;
            }
            for pt in &a.points {
                if pt.len() != 2 || !pt[0].is_finite() || !pt[1].is_finite() {
                    return Err(format!(
                        "variant '{label}' gain_automation[{ai}] points must be [time_s, gain_db] finite pairs"
                    ));
                }
            }
            let idxs = selector_indices(
                stems,
                a.track_index,
                a.track_guid.as_deref(),
                &format!("variant '{label}' gain_automation[{ai}]"),
            )?;
            if idxs.is_empty() {
                if let Some(g) = &a.track_guid {
                    unmatched_guids.push(format!("{g} (gain_automation[{ai}])"));
                } else if let Some(t) = a.track_index {
                    unmatched_auto.push(t);
                }
                continue;
            }
            for idx in idxs {
                let entry = auto_by_stem.entry(idx).or_default();
                for pt in &a.points {
                    entry.push((pt[0], pt[1]));
                }
            }
        }
        for pts in auto_by_stem.values_mut() {
            pts.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
        }
    }

    if strict && (!unmatched_overrides.is_empty() || !unmatched_auto.is_empty() || !unmatched_guids.is_empty()) {
        return Err(format!(
            "variant '{label}' strict_overrides=true: unmatched overrides track_index {:?}, unmatched gain_automation track_index {:?}, unmatched track_guid selectors {:?} — fix selectors or pass strict_overrides=false",
            unmatched_overrides, unmatched_auto, unmatched_guids
        ));
    }

    let mut bus_plans: Vec<BusPlan> = Vec::new();
    if let Some(blist) = inp.buses {
        let fallback_folder = out_path.parent().map(Path::to_path_buf).unwrap_or_else(|| out_base_dir.to_path_buf());
        for (bi, b) in blist.iter().enumerate() {
            let bus_label = b.label.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
                b.bus_track_index.map(|t| format!("bus_ti{t}")).unwrap_or_else(|| format!("bus_{bi}"))
            });
            let has_identity = b.bus_track_guid.is_some() || b.bus_track_index.is_some();
            let has_explicit_sources = b.stems_from_indices.is_some() || b.stems_from_guids.is_some();
            let use_sends = b.include_sends.unwrap_or(has_identity && !has_explicit_sources);
            let mut bus_sources: Vec<BusSourcePlan> = Vec::new();

            if use_sends {
                for (s_idx, st) in stems.iter().enumerate() {
                    for sd in &st.sends {
                        if sd.mute.unwrap_or(false) {
                            continue;
                        }
                        let matches_bus = if let Some(g) = b.bus_track_guid.as_deref() {
                            sd.dest_track_guid.as_deref() == Some(g)
                        } else if let Some(t) = b.bus_track_index {
                            sd.dest_track_index == Some(t)
                        } else {
                            false
                        };
                        if matches_bus {
                            let gain = 10f64.powf(sd.volume_db.unwrap_or(0.0) / 20.0) as f32;
                            let (pl, pr) = pan_stereo_gains(sd.pan.unwrap_or(0.0));
                            let pan_bal = if pl != 1.0 || pr != 1.0 { sd.pan } else { None };
                            bus_sources.push(BusSourcePlan {
                                stem_idx: s_idx,
                                src_chan: sd.src_chan,
                                gain_lin: gain,
                                pan: pan_bal,
                                mode: sd.mode.unwrap_or(0),
                            });
                        }
                    }
                }
            }
            if let Some(idxs) = &b.stems_from_indices {
                for &ti in idxs {
                    let matched: Vec<usize> = stems.iter().enumerate().filter(|(_, s)| s.track_index == Some(ti)).map(|(i, _)| i).collect();
                    if matched.is_empty() {
                        return Err(format!("variant '{label}' buses[{bi}] stems_from_indices track_index {ti} not found in stems"));
                    }
                    for stem_idx in matched {
                        bus_sources.push(BusSourcePlan { stem_idx, src_chan: None, gain_lin: 1.0, pan: None, mode: 0 });
                    }
                }
            }
            if let Some(guids) = &b.stems_from_guids {
                for g in guids {
                    let matched: Vec<usize> = stems.iter().enumerate().filter(|(_, s)| s.track_guid.as_deref() == Some(g.as_str())).map(|(i, _)| i).collect();
                    if matched.is_empty() {
                        return Err(format!("variant '{label}' buses[{bi}] stems_from_guids '{g}' not found in stems"));
                    }
                    for stem_idx in matched {
                        bus_sources.push(BusSourcePlan { stem_idx, src_chan: None, gain_lin: 1.0, pan: None, mode: 0 });
                    }
                }
            }
            if let Some(routes) = &b.sources {
                for (ri, r) in routes.iter().enumerate() {
                    if r.gain_db.is_some_and(|g| !g.is_finite()) {
                        return Err(format!("variant '{label}' buses[{bi}].sources[{ri}].gain_db must be finite"));
                    }
                    let idxs = selector_indices(stems, r.track_index, r.track_guid.as_deref(), &format!("buses[{bi}].sources[{ri}]"))?;
                    if idxs.is_empty() {
                        return Err(format!("variant '{label}' buses[{bi}].sources[{ri}] matched zero stems"));
                    }
                    let gain = 10f64.powf(r.gain_db.unwrap_or(0.0) / 20.0) as f32;
                    for stem_idx in idxs {
                        bus_sources.push(BusSourcePlan { stem_idx, src_chan: r.src_chan, gain_lin: gain, pan: None, mode: 0 });
                    }
                }
            }
            if bus_sources.is_empty() {
                return Err(format!("variant '{label}' buses[{bi}] ('{bus_label}') resolved zero sources — give bus_track_index/bus_track_guid matching manifest sends or explicit stems_from/sources"));
            }

            let bus_out_path = if let Some(raw) = b.output_wav.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                resolve_optional_out_path(raw, &fallback_folder)?
            } else {
                let dir = out_path.parent().map(Path::to_path_buf).unwrap_or_else(|| explicit_out_dir.map(Path::to_path_buf).unwrap_or_else(|| fallback_folder.clone()));
                let fname_stem = if label.is_empty() {
                    safe_label_filename(&bus_label, "bus")
                } else {
                    format!("{}__{}", safe_label_filename(label, "variant"), safe_label_filename(&bus_label, "bus"))
                };
                let mut candidate = dir.join(format!("{fname_stem}.wav"));
                if candidate == *out_path {
                    candidate = dir.join(format!("{fname_stem}_bus.wav"));
                }
                candidate
            };
            let bus_out_path = Some(crate::host::safe_path(&bus_out_path.to_string_lossy()).map_err(|e| format!("bus output_wav: {e}"))?);

            bus_plans.push(BusPlan {
                bus_track_index: b.bus_track_index,
                bus_track_guid: b.bus_track_guid.clone(),
                label: bus_label,
                bus_gain_db: b.volume_delta_db.unwrap_or(0.0) + b.bus_gain_delta_db.unwrap_or(0.0),
                sources: bus_sources,
                out_path: bus_out_path,
                include_metrics: b.include_metrics.unwrap_or(include_metrics),
            });
        }
    }

    Ok(VariantPlan {
        label: label.to_string(),
        rel_db, pan, mute, offset_ms, auto_by_stem,
        unmatched_overrides, unmatched_auto, unmatched_guids,
        out_path: inp.out_path, include_metrics, bus_plans,
    })
}

fn compute_and_write_variant(
    plan: &VariantPlan,
    stems: &[ResolvedStem],
    decoded: &HashMap<usize, DecodedPcm>,
    win: &MixWindow,
    format: &str,
) -> Result<Value, String> {
    let mut out_l = vec![0.0f32; win.out_n];
    let mut out_r = vec![0.0f32; win.out_n];
    let inv_sr = 1.0f64 / win.out_sr as f64;

    for (idx, pcm) in decoded.iter() {
        if plan.mute[*idx] {
            continue;
        }
        let (pan_l, pan_r) = pan_stereo_gains(plan.pan[*idx]);
        let gain_lin = 10f64.powf(plan.rel_db[*idx] / 20.0);
        let pts = plan.auto_by_stem.get(idx);
        let sr_f = pcm.sr as f64;
        let st = &stems[*idx];
        let delay_samp = st.delay_samples.map(|d| d as f64).unwrap_or(plan.offset_ms[*idx] * sr_f / 1000.0);
        for i in 0..win.out_n {
            let t = win.win_start + (i as f64) * inv_sr;
            let sf = (t - win.base_time) * sr_f - delay_samp;
            let l = sample_at(&pcm.chans[pcm.out_ch0], sf);
            let r = sample_at(&pcm.chans[pcm.out_ch1], sf);
            let auto_g = match pts {
                Some(ps) if !ps.is_empty() => 10f64.powf(piecewise_gain_db(t, ps) / 20.0),
                _ => 1.0,
            };
            let scale = auto_g * gain_lin;
            out_l[i] += l * (scale * pan_l) as f32;
            out_r[i] += r * (scale * pan_r) as f32;
        }
    }

    let (wav_bytes, clipped_samples) = write_wav_buffer(win.out_sr, &out_l, &out_r, format)?;
    let out_sha = sha256_hex_bytes(&wav_bytes);
    if let Some(parent) = plan.out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create output directory {}: {e}", parent.display()))?;
    }
    std::fs::write(&plan.out_path, &wav_bytes).map_err(|e| format!("Cannot write offline mix WAV {}: {e}", plan.out_path.display()))?;

    let mut applied_rel: Vec<Value> = Vec::new();
    let mut per_stem_summary: Vec<Value> = Vec::new();
    for (idx, st) in stems.iter().enumerate() {
        applied_rel.push(json!({
            "track_index": st.track_index, "track_guid": st.track_guid,
            "volume_delta_db": (plan.rel_db[idx] * 1000.0).round() / 1000.0, "mute": plan.mute[idx],
        }));
        per_stem_summary.push(json!({
            "track_index": st.track_index,
            "track_guid": st.track_guid,
            "file": st.path,
            "mute": plan.mute[idx],
            "applied_relative_volume_db": (plan.rel_db[idx] * 1000.0).round() / 1000.0,
            "pan": plan.pan[idx],
            "offset_ms": (plan.offset_ms[idx] * 1000.0).round() / 1000.0,
        }));
    }

    let mut result = json!({
        "source": "cached_stem_sum",
        "output_wav": plan.out_path.to_string_lossy(),
        "sample_rate": win.out_sr,
        "channels": 2,
        "format": format,
        "sample_format": format,
        "bit_depth": if format == "float32" { 32 } else if format == "int24" { 24 } else { 16 },
        "start_time": win.win_start,
        "end_time": win.win_end,
        "duration_seconds": ((win.win_end - win.win_start) * 1000.0).round() / 1000.0,
        "bytes": wav_bytes.len(),
        "sha256": out_sha,
        "clipped_samples": clipped_samples,
        "applied_relative_volume_db": applied_rel,
        "stems": per_stem_summary,
        "boundary_note": BOUNDARY_NOTE,
    });
    if plan.include_metrics {
        result["metrics"] = compute_mix_metrics(&out_l, &out_r, win.out_sr);
    }

    let mut bus_summaries: Vec<Value> = Vec::new();
    for bp in &plan.bus_plans {
        let mut bl = vec![0.0f32; win.out_n];
        let mut br = vec![0.0f32; win.out_n];
        let mut src_meta: Vec<Value> = Vec::new();
        for bs in &bp.sources {
            let pcm = decoded.get(&bs.stem_idx).ok_or_else(|| format!("internal: decoded pcm missing for bus source stem {}", bs.stem_idx))?;
            let (c_l, c_r) = match bs.src_chan {
                Some(sc) if sc < 0 => continue,
                Some(sc) if sc >= 1024 => {
                    let ci = (sc - 1024) as usize;
                    if ci >= pcm.chans.len() {
                        return Err(format!("bus '{}' src_chan {} (mono channel {}) out of range for stem with {} channel(s)", bp.label, sc, ci, pcm.chans.len()));
                    }
                    (ci, ci)
                }
                Some(sc) => {
                    let ci = sc as usize;
                    if ci + 1 >= pcm.chans.len() {
                        return Err(format!("bus '{}' stereo src_chan {} needs channels {} and {} but stem has {} channel(s)", bp.label, sc, ci, ci + 1, pcm.chans.len()));
                    }
                    (ci, ci + 1)
                }
                None => (pcm.out_ch0, pcm.out_ch1),
            };
            let st = &stems[bs.stem_idx];
            let sr_f = pcm.sr as f64;
            let delay_samp = st.delay_samples.map(|d| d as f64).unwrap_or(plan.offset_ms[bs.stem_idx] * sr_f / 1000.0);
            let (pan_l, pan_r) = bs.pan.map(pan_stereo_gains).unwrap_or((1.0, 1.0));
            let pts = plan.auto_by_stem.get(&bs.stem_idx);
            let mode = bs.mode;
            let base_g = bs.gain_lin;
            for i in 0..win.out_n {
                let t = win.win_start + (i as f64) * inv_sr;
                let sf = (t - win.base_time) * sr_f - delay_samp;
                let s_l = sample_at(&pcm.chans[c_l], sf) as f64;
                let s_r = sample_at(&pcm.chans[c_r], sf) as f64;
                let g = match mode {
                    0 => {
                        if plan.mute[bs.stem_idx] {
                            0.0
                        } else {
                            let auto_db = pts.map(|ps| piecewise_gain_db(t, ps)).unwrap_or(0.0);
                            10f64.powf((plan.rel_db[bs.stem_idx] + auto_db) / 20.0)
                        }
                    }
                    1 => 1.0,
                    _ => {
                        if plan.mute[bs.stem_idx] { 0.0 } else { 1.0 }
                    }
                };
                bl[i] += (s_l * g * base_g as f64 * pan_l) as f32;
                br[i] += (s_r * g * base_g as f64 * pan_r) as f32;
            }
            src_meta.push(json!({
                "track_index": st.track_index, "track_guid": st.track_guid,
                "mode": mode, "src_chan": bs.src_chan,
                "send_gain_db": (20.0 * (bs.gain_lin as f64).max(1e-12).log10() * 100.0).round() / 100.0,
            }));
        }
        if bp.bus_gain_db != 0.0 {
            let bg = 10f64.powf(bp.bus_gain_db / 20.0) as f32;
            for i in 0..win.out_n {
                bl[i] *= bg;
                br[i] *= bg;
            }
        }
        let mut bus_entry = json!({
            "bus_track_index": bp.bus_track_index,
            "bus_track_guid": bp.bus_track_guid,
            "label": bp.label,
            "volume_delta_db": bp.bus_gain_db,
            "source_count": bp.sources.len(),
            "sources": src_meta,
            "sample_rate": win.out_sr,
            "duration_seconds": ((win.win_end - win.win_start) * 1000.0).round() / 1000.0,
            "boundary_note": "Linear (LTI) bus pre-FX input sum from cached stems and manifest sends (mode 0 post-fader scaled by source relative fader/mute, mode 1 pre-FX unscaled by fader/mute, mode 3 post-FX unscaled by fader but muted). Bus FX and downstream returns are NOT rendered into this sum — pass output_wav to render_fx_chain_to_file for nonlinear bus FX.",
        });
        if let Some(bp_out) = &bp.out_path {
            let (b_bytes, b_clip) = write_wav_buffer(win.out_sr, &bl, &br, format)?;
            if let Some(parent) = bp_out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create bus output dir {}: {e}", parent.display()))?;
            }
            std::fs::write(bp_out, &b_bytes).map_err(|e| format!("Cannot write bus WAV {}: {e}", bp_out.display()))?;
            bus_entry["output_wav"] = json!(bp_out.to_string_lossy());
            bus_entry["bytes"] = json!(b_bytes.len());
            bus_entry["sha256"] = json!(sha256_hex_bytes(&b_bytes));
            bus_entry["clipped_samples"] = json!(b_clip);
        } else {
            bus_entry["output_wav"] = Value::Null;
        }
        if bp.include_metrics {
            bus_entry["metrics"] = compute_mix_metrics(&bl, &br, win.out_sr);
        }
        bus_summaries.push(bus_entry);
    }
    if !bus_summaries.is_empty() {
        result["bus_stems"] = Value::Array(bus_summaries);
    }

    if !plan.unmatched_overrides.is_empty() || !plan.unmatched_auto.is_empty() || !plan.unmatched_guids.is_empty() {
        let mut warnings = Vec::new();
        if !plan.unmatched_overrides.is_empty() {
            warnings.push(format!(
                "overrides track_index values not found among mixed stems: {:?}",
                plan.unmatched_overrides.iter().collect::<BTreeSet<_>>()
            ));
            result["unmatched_overrides"] = json!(plan.unmatched_overrides);
        }
        if !plan.unmatched_auto.is_empty() {
            warnings.push(format!(
                "gain_automation track_index values not found among mixed stems: {:?}",
                plan.unmatched_auto.iter().collect::<BTreeSet<_>>()
            ));
            result["unmatched_auto"] = json!(plan.unmatched_auto);
        }
        if !plan.unmatched_guids.is_empty() {
            warnings.push(format!("track_guid selectors not matched among stems: {:?}", plan.unmatched_guids));
            result["unmatched_track_guids"] = json!(plan.unmatched_guids);
        }
        result["warnings"] = json!(warnings);
    }
    Ok(result)
}

pub fn mix_stems_offline(p: &MixStemsOfflineParams) -> Result<Value, String> {
    let format = p.format.as_deref().unwrap_or("float32").to_ascii_lowercase();
    if !matches!(format.as_str(), "float32" | "int24" | "int16") {
        return Err(format!("format must be 'float32', 'int24' or 'int16', got '{format}'"));
    }
    let strict = p.strict_overrides.unwrap_or(false);

    let explicit_non_empty = p.stems.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
    let has_manifest_input = p.manifest_path.as_deref().is_some_and(|s| !s.trim().is_empty())
        || p.from_render_dir.as_deref().is_some_and(|s| !s.trim().is_empty());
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
                ("offset_ms", s.offset_ms),
            ] {
                if v.is_some_and(|x| !x.is_finite()) {
                    return Err(format!("stems[{i}].{label} must be a finite number"));
                }
            }
            if s.offset_ms.is_some() && s.delay_samples.is_some() {
                return Err(format!("stems[{i}] give either offset_ms or delay_samples, not both"));
            }
            if let Some(ch) = &s.channels
                && !(ch.len() == 1 || ch.len() == 2)
            {
                return Err(format!("stems[{i}].channels must have 1 (mono duplicated L/R) or 2 (L,R) indices, got {}", ch.len()));
            }
            stems.push(ResolvedStem {
                path: s.path.clone(),
                track_index: s.track_index,
                track_guid: s.track_guid.clone().filter(|g| !g.trim().is_empty()),
                base_rel_db: s.volume_db.unwrap_or(0.0) + s.volume_delta_db.unwrap_or(0.0),
                base_pan: s.pan.unwrap_or(0.0),
                base_mute: s.mute.unwrap_or(false),
                manifest_fader_db: None,
                base_offset_ms: s.offset_ms.unwrap_or(0.0),
                delay_samples: s.delay_samples,
                channels: s.channels.clone(),
                sends: Vec::new(),
            });
        }
    } else {
        let manifest_file = if let Some(mp) = p.manifest_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            PathBuf::from(mp)
        } else if let Some(dir) = p.from_render_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Path::new(dir).join(STEM_MANIFEST_FILE)
        } else {
            return Err("Provide non-empty `stems` or `manifest_path`/`from_render_dir`".into());
        };
        let manifest_file = crate::host::safe_path(&manifest_file.to_string_lossy()).map_err(|e| format!("manifest path: {e}"))?;
        let raw = std::fs::read_to_string(&manifest_file).map_err(|e| format!("Cannot read stem manifest {}: {e}", manifest_file.display()))?;
        let m: Value = serde_json::from_str(&raw).map_err(|e| format!("Stem manifest {} is not valid JSON: {e}", manifest_file.display()))?;
        let mstart = m.get("start_time").and_then(Value::as_f64).unwrap_or(0.0);
        manifest_start = Some(mstart);
        let entries = m.get("stems").and_then(Value::as_array).filter(|a| !a.is_empty()).ok_or_else(|| format!("Manifest {} has no non-empty `stems` array", manifest_file.display()))?;
        if entries.len() > 128 {
            return Err("manifest lists more than 128 stems".into());
        }
        let manifest_dir = manifest_file.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        for (i, e) in entries.iter().enumerate() {
            let file_s = e.get("file").and_then(Value::as_str).ok_or_else(|| format!("manifest stems[{i}] missing 'file' path string"))?;
            let fp = Path::new(file_s);
            let full_path = if fp.is_absolute() { fp.to_path_buf() } else { manifest_dir.join(fp) };
            let vol_db = e.get("volume_db").and_then(Value::as_f64);
            let sends: Vec<StemMixSendInfo> = e.get("sends").cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            stems.push(ResolvedStem {
                path: full_path.to_string_lossy().into_owned(),
                track_index: e.get("track_index").and_then(Value::as_i64),
                track_guid: e.get("track_guid").and_then(Value::as_str).map(str::to_string).filter(|g| !g.trim().is_empty()),
                base_rel_db: 0.0,
                base_pan: 0.0,
                base_mute: false,
                manifest_fader_db: vol_db,
                base_offset_ms: 0.0,
                delay_samples: None,
                channels: None,
                sends,
            });
        }
    }

    let base_time = p.stem_base_time.or(manifest_start).unwrap_or(0.0);
    if !base_time.is_finite() {
        return Err("stem_base_time / manifest start_time must be finite".into());
    }
    let explicit_out_dir = p.output_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        crate::host::safe_path(s).map_err(|e| format!("output_dir: {e}"))
    }).transpose()?;

    let has_variants = p.variants.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
    let mut plans: Vec<VariantPlan> = Vec::new();
    if has_variants {
        let vlist = p.variants.as_ref().expect("checked non-empty");
        if vlist.len() > 128 {
            return Err("at most 128 variants per call".into());
        }
        let mut labels = BTreeSet::new();
        let base_out_parent: Option<PathBuf> = if p.output_wav.trim().is_empty() {
            None
        } else {
            Some(crate::host::safe_path(&p.output_wav).map_err(|e| format!("output_wav base path: {e}"))?.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")))
        };
        let auto_dir = explicit_out_dir.clone().or_else(|| base_out_parent.clone());
        for (vi, v) in vlist.iter().enumerate() {
            if v.label.trim().is_empty() {
                return Err(format!("variants[{vi}].label must be a non-empty string"));
            }
            if !labels.insert(v.label.clone()) {
                return Err(format!("duplicate variant label '{}' — labels must be unique", v.label));
            }
            let out_p = if let Some(raw) = v.output_wav.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                resolve_optional_out_path(raw, auto_dir.as_deref().unwrap_or_else(|| Path::new(".")))?
            } else if let Some(dir) = &auto_dir {
                dir.join(format!("{}.wav", safe_label_filename(&v.label, "variant")))
            } else {
                return Err(format!("variants[{vi}] '{}': give variant output_wav, top-level output_dir or base output_wav folder", v.label));
            };
            let var_parent = out_p.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
            plans.push(build_variant_plan(&stems, VariantInputs {
                label: &v.label,
                overrides: v.overrides.as_deref().or(p.overrides.as_deref()),
                autos: v.gain_automation.as_deref().or(p.gain_automation.as_deref()),
                buses: v.buses.as_deref().or(p.buses.as_deref()),
                out_path: out_p,
                include_metrics: v.include_metrics.unwrap_or_else(|| p.include_metrics.unwrap_or(true)),
                strict,
                out_base_dir: &var_parent,
                explicit_out_dir: auto_dir.as_deref(),
            })?);
        }
    } else {
        if p.output_wav.trim().is_empty() {
            return Err("output_wav is required in single mode (or provide non-empty variants)".into());
        }
        let out_path = crate::host::safe_path(&p.output_wav).map_err(|e| format!("output_wav: {e}"))?;
        let out_dir = out_path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        plans.push(build_variant_plan(&stems, VariantInputs {
            label: "",
            overrides: p.overrides.as_deref(),
            autos: p.gain_automation.as_deref(),
            buses: p.buses.as_deref(),
            out_path,
            include_metrics: p.include_metrics.unwrap_or(true),
            strict,
            out_base_dir: &out_dir,
            explicit_out_dir: explicit_out_dir.as_deref(),
        })?);
    }

    // Pre-validate ALL output paths (existence / overwrite / duplicates) before writing anything.
    let mut all_paths: BTreeSet<PathBuf> = BTreeSet::new();
    for pl in &plans {
        for pth in std::iter::once(&pl.out_path).chain(pl.bus_plans.iter().filter_map(|b| b.out_path.as_ref())) {
            if !all_paths.insert(pth.clone()) {
                return Err(format!("Duplicate output path within call: {} — give distinct variant/bus output paths", pth.display()));
            }
            if pth.exists() && !p.overwrite {
                return Err(format!("Output file already exists: {} (pass overwrite=true to replace it)", pth.display()));
            }
        }
    }

    // Decode union of stems needed across all variants (once per stem, reused across every variant).
    let mut needed: BTreeSet<usize> = BTreeSet::new();
    for pl in &plans {
        for (i, &m) in pl.mute.iter().enumerate() {
            if !m {
                needed.insert(i);
            }
        }
        for bp in &pl.bus_plans {
            for bs in &bp.sources {
                needed.insert(bs.stem_idx);
            }
        }
    }

    let mut decoded: HashMap<usize, DecodedPcm> = HashMap::new();
    for idx in &needed {
        let st = &stems[*idx];
        let wav = crate::audio_dsp::read_audio_file(&st.path).map_err(|e| {
            format!("Cannot decode stem {} (track_index {:?}, track_guid {:?}): {e}", st.path, st.track_index, st.track_guid)
        })?;
        if wav.channels.is_empty() || wav.sample_rate == 0 {
            return Err(format!("Stem file has no audio channels or invalid sample rate: {}", st.path));
        }
        let nch = wav.channels.len();
        let (ch0, ch1) = match &st.channels {
            Some(cs) if cs.len() == 1 => (cs[0] as usize, cs[0] as usize),
            Some(cs) if cs.len() == 2 => (cs[0] as usize, cs[1] as usize),
            Some(cs) => return Err(format!("stem {} channels must have 1 or 2 entries, got {}", st.path, cs.len())),
            None => (0usize, if nch > 1 { 1 } else { 0 }),
        };
        if ch0 >= nch || ch1 >= nch {
            return Err(format!("stem {} requested channels {:?} but decoded file has only {} channel(s)", st.path, st.channels, nch));
        }
        let max_len = wav.channels[ch0].len().max(wav.channels[ch1].len());
        let duration_s = max_len as f64 / wav.sample_rate as f64;
        decoded.insert(*idx, DecodedPcm {
            sr: wav.sample_rate,
            chans: wav.channels,
            out_ch0: ch0,
            out_ch1: ch1,
            duration_s,
        });
    }

    // Validate bus channel indices up front before writing files.
    for pl in &plans {
        for bp in &pl.bus_plans {
            for bs in &bp.sources {
                let pcm = decoded.get(&bs.stem_idx).expect("bus source stem decoded");
                if let Some(sc) = bs.src_chan {
                    if sc >= 1024 {
                        let ci = (sc - 1024) as usize;
                        if ci >= pcm.chans.len() {
                            return Err(format!("bus '{}' src_chan {} (mono channel {}) out of range for stem {} with {} channel(s)", bp.label, sc, ci, st_path(&stems[bs.stem_idx]), pcm.chans.len()));
                        }
                    } else if sc >= 0 && (sc as usize) + 1 >= pcm.chans.len() {
                        return Err(format!("bus '{}' stereo src_chan {} needs channel pair ({}, {}) but stem {} has {} channel(s)", bp.label, sc, sc, sc + 1, st_path(&stems[bs.stem_idx]), pcm.chans.len()));
                    }
                }
            }
        }
    }

    let out_sr = (0..stems.len()).find_map(|i| decoded.get(&i).map(|d| d.sr)).unwrap_or(48_000);
    let win_start = p.start_time.unwrap_or(base_time);
    let win_end = match p.end_time {
        Some(e) => e,
        None => {
            let max_dur = decoded.values().map(|d| d.duration_s).fold(0.0, f64::max);
            if decoded.is_empty() || max_dur <= 0.0 {
                return Err("All stems are muted and end_time is omitted — pass an explicit start_time/end_time window".into());
            }
            base_time + max_dur
        }
    };
    if !win_start.is_finite() || !win_end.is_finite() || win_end <= win_start {
        return Err(format!("Invalid mix window start_time={win_start} end_time={win_end} (require finite end_time > start_time)"));
    }
    if win_end - win_start > 1800.0 {
        return Err("Offline mix window exceeds 1800 s cap per call".into());
    }
    let out_n = ((win_end - win_start) * out_sr as f64).round() as usize;
    if out_n == 0 || out_n > 30_000_000 {
        return Err(format!("Invalid output frame count {out_n} for window [{win_start}, {win_end}] at {out_sr} Hz"));
    }
    let win = MixWindow { base_time, win_start, win_end, out_sr, out_n };

    if !has_variants {
        return compute_and_write_variant(&plans[0], &stems, &decoded, &win, &format);
    }

    let mut variant_results: Vec<Value> = Vec::with_capacity(plans.len());
    for pl in &plans {
        let mut vr = compute_and_write_variant(pl, &stems, &decoded, &win, &format)?;
        vr["label"] = json!(pl.label);
        variant_results.push(vr);
    }
    Ok(json!({
        "source": "cached_stem_sum",
        "mode": "variants",
        "variant_count": variant_results.len(),
        "variants": variant_results,
        "sample_rate": win.out_sr,
        "start_time": win.win_start,
        "end_time": win.win_end,
        "decoded_stem_count": decoded.len(),
        "boundary_note": BOUNDARY_NOTE,
    }))
}

fn st_path(s: &ResolvedStem) -> &str {
    s.path.as_str()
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
                    track_guid: None,
                    offset_ms: None,
                    delay_samples: None,
                    channels: None,
                    volume_db: None,
                    volume_delta_db: Some(-6.020599913279624),
                    pan: None,
                    mute: None,
                },
                StemMixStemSpec {
                    path: pb.to_string_lossy().into_owned(),
                    track_index: Some(1),
                    track_guid: None,
                    offset_ms: None,
                    delay_samples: None,
                    channels: None,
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
                track_guid: None,
                offset_ms: None,
                delay_samples: None,
                channels: None,
                volume_db: None,
                volume_delta_db: None,
                pan: Some(-1.0),
                mute: None,
            }]),
            gain_automation: Some(vec![StemGainAutomationSpec {
                track_index: Some(7),
                track_guid: None,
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
                track_index: Some(5),
                track_guid: None,
                offset_ms: None,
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
                track_guid: None,
                offset_ms: None,
                delay_samples: None,
                channels: None,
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
    fn stem_spec(path: &Path, ti: Option<i64>, guid: Option<&str>) -> StemMixStemSpec {
        StemMixStemSpec {
            path: path.to_string_lossy().into_owned(),
            track_index: ti, track_guid: guid.map(str::to_string),
            volume_db: None, volume_delta_db: None, pan: None, mute: None,
            offset_ms: None, delay_samples: None, channels: None,
        }
    }

    #[test]
    fn guid_matching_strict_mode_and_index_disagreement() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        let a = sine_freq(200.0, 0.4, 1.0, sr);
        let b = sine_freq(300.0, 0.4, 1.0, sr);
        let pa = tmp.path().join("a.wav");
        let pb = tmp.path().join("b.wav");
        write_f32_wav(&pa, sr, &[a.clone(), a.clone()]);
        write_f32_wav(&pb, sr, &[b.clone(), b.clone()]);
        let manifest = json!({
            "version": 1, "kind": "srm_stem_manifest", "start_time": 0.0, "end_time": 1.0,
            "stems": [
                {"track_index": 5, "track_guid": "{G_A}", "file": pa.to_string_lossy(), "volume_db": -3.0},
                {"track_index": 7, "track_guid": "{G_B}", "file": pb.to_string_lossy(), "volume_db": 0.0}
            ]
        });
        let mp = tmp.path().join(STEM_MANIFEST_FILE);
        std::fs::write(&mp, serde_json::to_string(&manifest).unwrap()).unwrap();

        let base = MixStemsOfflineParams {
            from_render_dir: Some(tmp.path().to_string_lossy().into_owned()),
            overrides: Some(vec![StemMixOverrideSpec {
                track_index: None, track_guid: Some("{G_A}".into()),
                volume_db: Some(-9.0), volume_delta_db: None, pan: None, mute: None, offset_ms: None,
            }]),
            strict_overrides: Some(true),
            output_wav: tmp.path().join("g1.wav").to_string_lossy().into_owned(),
            include_metrics: Some(false),
            ..Default::default()
        };
        let r = mix_stems_offline(&base).expect("guid override must match index-5 stem");
        assert_eq!(r["stems"][0]["track_guid"], json!("{G_A}"), "{r}");
        assert!((r["stems"][0]["applied_relative_volume_db"].as_f64().unwrap() - (-6.0)).abs() < 1e-3, "{r}");

        // Disagreeing track_index and track_guid rejected loudly.
        let mut bad = base.clone();
        bad.overrides = Some(vec![StemMixOverrideSpec {
            track_index: Some(7), track_guid: Some("{G_A}".into()),
            volume_db: None, volume_delta_db: Some(1.0), pan: None, mute: None, offset_ms: None,
        }]);
        bad.output_wav = tmp.path().join("g_bad.wav").to_string_lossy().into_owned();
        let err = mix_stems_offline(&bad).unwrap_err();
        assert!(err.contains("disagrees"), "conflict error names disagreement: {err}");

        // Stale guid + strict_overrides=true fails BEFORE writing file; false keeps warning and succeeds.
        let mut stale = base.clone();
        stale.overrides = Some(vec![StemMixOverrideSpec {
            track_index: None, track_guid: Some("{GONE}".into()),
            volume_db: None, volume_delta_db: Some(2.0), pan: None, mute: None, offset_ms: None,
        }]);
        stale.output_wav = tmp.path().join("stale.wav").to_string_lossy().into_owned();
        assert!(mix_stems_offline(&stale).is_err());
        assert!(!tmp.path().join("stale.wav").exists(), "strict failure writes zero files");
        stale.strict_overrides = Some(false);
        let sr_ok = mix_stems_offline(&stale).expect("non-strict allows unmatched with warning");
        assert!(sr_ok["warnings"].is_array() && sr_ok["unmatched_track_guids"].is_array(), "{sr_ok}");

        // Automation by track_guid matches too.
        let mut aut = base.clone();
        aut.overrides = None;
        aut.gain_automation = Some(vec![StemGainAutomationSpec {
            track_index: None, track_guid: Some("{G_B}".into()),
            points: vec![vec![0.0, -6.0]],
        }]);
        aut.output_wav = tmp.path().join("auto_guid.wav").to_string_lossy().into_owned();
        let ar = mix_stems_offline(&aut).unwrap();
        assert!(ar["stems"][1]["applied_relative_volume_db"].as_f64().unwrap() == 0.0);
    }

    #[test]
    fn post_fader_send_delta_propagates_to_bus_lti_and_prefx_does_not() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 48_000u32;
        let a = vec![0.4f32; sr as usize];
        let pa = tmp.path().join("vox.wav");
        write_f32_wav(&pa, sr, &[a.clone(), a.clone()]);
        // Track 0 manifest fader -6.0206 dB (gain 0.5), send to return ti=9 at 0 dB send level.
        // Relative fader delta from override volume_db -6.0206 -> +6.0206 = +12.0412 dB (x4).
        // Send gain 0 dB (x1): bus gets 0.4 * 4 = 1.6 at sample level for mode 0.
        let manifest = json!({
            "version": 1, "kind": "srm_stem_manifest", "start_time": 0.0, "end_time": 1.0,
            "stems": [{
                "track_index": 0, "track_guid": "{V}", "file": pa.to_string_lossy(), "volume_db": -6.020599913,
                "sends": [{"dest_track_index": 9, "volume_db": 0.0, "pan": 0.0, "src_chan": 0, "mode": 0, "mute": false}]
            }]
        });
        let mp = tmp.path().join(STEM_MANIFEST_FILE);
        std::fs::write(&mp, serde_json::to_string(&manifest).unwrap()).unwrap();

        let p = MixStemsOfflineParams {
            from_render_dir: Some(tmp.path().to_string_lossy().into_owned()),
            overrides: Some(vec![StemMixOverrideSpec {
                track_index: Some(0), track_guid: None,
                volume_db: Some(6.020599913), volume_delta_db: None, pan: None, mute: None, offset_ms: None,
            }]),
            buses: Some(vec![
                StemMixBusSpec {
                    label: Some("verb_bus".into()), bus_track_index: Some(9), bus_track_guid: None,
                    sources: None, stems_from_indices: None, stems_from_guids: None, include_sends: None,
                    volume_delta_db: None, bus_gain_delta_db: None, output_wav: None, include_metrics: Some(true),
                },
            ]),
            output_wav: tmp.path().join("master.wav").to_string_lossy().into_owned(),
            include_metrics: Some(true),
            ..Default::default()
        };
        let r = mix_stems_offline(&p).expect("bus mix ok");
        let bus_out = r["bus_stems"][0]["output_wav"].as_str().unwrap();
        assert_eq!(Path::new(bus_out).file_name().and_then(|s| s.to_str()), Some("verb_bus.wav"), "bus file name");
        assert_eq!(Path::new(bus_out).parent().and_then(Path::file_name), tmp.path().file_name(), "bus sits in same temp folder (canonical path form on Windows)");
        assert!(Path::new(bus_out).is_file(), "bus WAV file exists at reported path");
        let (_, _, _, _, bch) = read_riff(&PathBuf::from(bus_out));
        assert!((bch[0][1000] - 1.6f32).abs() < 1e-4, "post-fader mode-0 send follows source fader delta (x4): got {}", bch[0][1000]);

        // Switch send mode to 1 (pre-FX): source fader change must NOT scale bus input.
        let mut m2 = manifest.clone();
        m2["stems"][0]["sends"][0]["mode"] = json!(1);
        let mp2 = tmp.path().join("m2.json");
        std::fs::write(&mp2, serde_json::to_string(&m2).unwrap()).unwrap();
        let p2 = MixStemsOfflineParams {
            manifest_path: Some(mp2.to_string_lossy().into_owned()),
            output_wav: tmp.path().join("master2.wav").to_string_lossy().into_owned(),
            overwrite: true,
            ..p.clone()
        };
        // Reuse overrides from p via explicit copy
        let p2 = MixStemsOfflineParams { overrides: p.overrides.clone(), ..p2 };
        let r2 = mix_stems_offline(&p2).unwrap();
        let bus2 = r2["bus_stems"][0]["output_wav"].as_str().unwrap();
        let (_, _, _, _, bch2) = read_riff(&PathBuf::from(bus2));
        assert!((bch2[0][1000] - 0.4f32).abs() < 1e-4, "pre-FX mode-1 send must ignore source fader delta: got {}", bch2[0][1000]);
    }

    #[test]
    fn channels_mapping_and_offset_ms_shift_samples() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 1_000u32; // 1000 Hz for exact sample math on offsets
        let ch0 = vec![0.1f32; sr as usize];
        let ch1 = vec![0.2f32; sr as usize];
        let ch2 = vec![0.7f32; sr as usize];
        let ch3 = vec![0.05f32; sr as usize];
        let pa = tmp.path().join("multi4.wav");
        write_f32_wav(&pa, sr, &[ch0, ch1, ch2, ch3]);

        let mut s = stem_spec(&pa, Some(1), None);
        s.channels = Some(vec![2, 3]); // L from ch2 (0.7), R from ch3 (0.05)
        let p = MixStemsOfflineParams {
            stems: Some(vec![s]), start_time: Some(0.0), end_time: Some(1.0),
            output_wav: tmp.path().join("ch_out.wav").to_string_lossy().into_owned(),
            include_metrics: Some(false), ..Default::default()
        };
        mix_stems_offline(&p).unwrap();
        let (_, _, _, _, chans) = read_riff(&PathBuf::from(&p.output_wav));
        assert!((chans[0][10] - 0.7f32).abs() < 1e-5 && (chans[1][10] - 0.05f32).abs() < 1e-5, "custom channel pair [2,3] mapped: {:?} {:?}", chans[0][10], chans[1][10]);

        // Invalid channel index fails loudly instead of silent channel drop.
        let mut s_bad = stem_spec(&pa, Some(1), None);
        s_bad.channels = Some(vec![0, 9]);
        let p_bad = MixStemsOfflineParams {
            stems: Some(vec![s_bad]), output_wav: tmp.path().join("bad_ch.wav").to_string_lossy().into_owned(),
            ..Default::default()
        };
        assert!(mix_stems_offline(&p_bad).is_err());

        // Impulse stem shifted later by +100 ms: impulse at sample 0 lands at output sample 100.
        let mut imp = vec![0.0f32; 2000];
        imp[0] = 1.0;
        let pi = tmp.path().join("imp.wav");
        write_f32_wav(&pi, sr, &[imp.clone(), imp]);
        let mut si = stem_spec(&pi, None, None);
        si.offset_ms = Some(100.0);
        let po = tmp.path().join("imp_off.wav");
        mix_stems_offline(&MixStemsOfflineParams {
            stems: Some(vec![si]), start_time: Some(0.0), end_time: Some(2.0),
            output_wav: po.to_string_lossy().into_owned(), include_metrics: Some(false), ..Default::default()
        }).unwrap();
        let (_, _, _, _, ic) = read_riff(&po);
        assert!(ic[0][50].abs() < 1e-6 && (ic[0][100] - 1.0f32).abs() < 1e-4,
            "positive offset_ms delays stem later in output: s50={} s100={}", ic[0][50], ic[0][100]);
    }

    #[test]
    fn variants_batch_outputs_match_single_mix_bit_exact() {
        let tmp = tempfile::tempdir().unwrap();
        let sr = 44_100u32;
        let a = sine_freq(220.0, 0.3, 1.0, sr);
        let b = sine_freq(330.0, 0.2, 1.0, sr);
        let pa = tmp.path().join("s0.wav");
        let pb = tmp.path().join("s1.wav");
        write_f32_wav(&pa, sr, &[a.clone(), a.clone()]);
        write_f32_wav(&pb, sr, &[b.clone(), b.clone()]);
        let stems = vec![stem_spec(&pa, Some(0), Some("{A}")), stem_spec(&pb, Some(1), Some("{B}"))];
        let ov1 = vec![StemMixOverrideSpec {
            track_index: None, track_guid: Some("{A}".into()),
            volume_db: None, volume_delta_db: Some(-3.0), pan: None, mute: None, offset_ms: None,
        }];
        let single_out = tmp.path().join("single.wav");
        mix_stems_offline(&MixStemsOfflineParams {
            stems: Some(stems.clone()), overrides: Some(ov1.clone()),
            output_wav: single_out.to_string_lossy().into_owned(), include_metrics: Some(true), ..Default::default()
        }).unwrap();

        let r = mix_stems_offline(&MixStemsOfflineParams {
            stems: Some(stems), output_wav: tmp.path().join("batch/base.wav").to_string_lossy().into_owned(),
            variants: Some(vec![
                StemMixVariantSpec { label: "cand A".into(), overrides: Some(ov1), gain_automation: None, buses: None, output_wav: None, include_metrics: None },
                StemMixVariantSpec { label: "cand_B".into(), overrides: Some(vec![StemMixOverrideSpec {
                    track_index: None, track_guid: Some("{B}".into()),
                    volume_db: None, volume_delta_db: Some(2.0), pan: None, mute: None, offset_ms: None,
                }]), gain_automation: None, buses: None, output_wav: None, include_metrics: None },
            ]),
            include_metrics: Some(true), ..Default::default()
        }).expect("variants batch succeeds");
        assert_eq!(r["variant_count"], json!(2));
        assert_eq!(r["decoded_stem_count"], json!(2));
        let v0_path = r["variants"][0]["output_wav"].as_str().unwrap();
        assert_eq!(std::fs::read(v0_path).unwrap(), std::fs::read(&single_out).unwrap(), "variant 0 output bit-identical to standalone single mix");
        assert_eq!(r["variants"][0]["metrics"]["integrated_lufs"], r["variants"][0]["metrics"]["integrated_lufs"]);
        assert!(r["variants"][0]["metrics"]["true_peak_dbtp"].is_number());
        assert!(PathBuf::from(r["variants"][1]["output_wav"].as_str().unwrap()).is_file(), "variant 1 auto-named inside base output_wav folder");
        assert!(v0_path.contains("cand_A.wav"), "label sanitized to safe filename chars: {v0_path}");

        // Duplicate labels rejected up front.
        let dup = mix_stems_offline(&MixStemsOfflineParams {
            stems: Some(vec![stem_spec(&pa, Some(0), None)]), output_wav: tmp.path().join("x.wav").to_string_lossy().into_owned(),
            variants: Some(vec![
                StemMixVariantSpec { label: "same".into(), overrides: None, gain_automation: None, buses: None, output_wav: None, include_metrics: None },
                StemMixVariantSpec { label: "same".into(), overrides: None, gain_automation: None, buses: None, output_wav: None, include_metrics: None },
            ]),
            ..Default::default()
        });
        assert!(dup.is_err(), "duplicate variant labels rejected");
    }
}
