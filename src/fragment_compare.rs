use std::collections::BTreeMap;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde_json::{Map, Value, json};

use crate::analysis_tools::{
    CompareAudioFilesParams, FragmentInputNamed, FragmentInputSpec, FragmentThresholds, bridge_call,
};
use crate::audio_dsp::{self, WavData};
use crate::bridge::BridgeClient;
use crate::mastering_dsp;

const ZONE_NAMES: [&str; 5] = ["sub", "low_mid", "mid", "presence", "air"];
const STEREO_PROFILE_NOTE: &str = "stereo8 (mastering_8): sub 20-60, bass 60-120, low_mid 120-350, mid 350-1000, upper_mid 1000-2500, presence 2500-5000, brilliance 5000-10000, air 10000-20000 Hz. Different band edges from the 5 perceptual zones — do not merge low_mid/mid/air rows across the two tables.";
const WAVE_CORR_NOTE: &str = "wave_corr_l/wave_corr_r are waveform Pearson correlations on the (optionally lag-aligned) overlap. Free-running synth unison/LFO/reverb phases lower them even for identical mixes — never use wave_corr alone as pass/fail.";
const GROUP_MEDIAN_NOTE: &str = "reference='group_median': a_* fields are the element-wise median across all fragments in the same group (group field, or fragment name with trailing digits/separators stripped, e.g. ch1/ch2 -> ch); b_* fields are the fragment values. Deltas are un-normalized fragment minus group median; lag/lag_drift/wave_corr/dropout reference use group median level/spectrum profiles where applicable.";

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn r4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

#[derive(Clone)]
pub(crate) struct ZoneFeature {
    range_hz: Value,
    dbfs: f64,
    dbfs_exact: f64,
    share_pct: f64,
}

#[derive(Clone)]
pub(crate) struct BandFeature {
    center_hz: f64,
    dbfs: f64,
    dbfs_exact: f64,
}

#[derive(Clone)]
pub(crate) struct StereoBandFeature {
    name: String,
    range_hz: Value,
    side_to_mid_db: f64,
    correlation: f64,
}

#[derive(Clone)]
pub(crate) struct SingleFeatures {
    lufs_i: f64,
    lra: f64,
    micro_crest: f64,
    crest: f64,
    plr: f64,
    true_peak: f64,
    sample_peak: f64,
    rms_db: f64,
    rms_exact_db: f64,
    zones: Vec<ZoneFeature>,
    bands: Vec<BandFeature>,
    sm_db: f64,
    corr: f64,
    stereo_bands: Vec<StereoBandFeature>,
    mono_loss_db: f64,
    lr_corr: f64,
    lr_corr_min: f64,
    dc_offset: f64,
}

fn channel_stats(channels: &[Vec<f32>], sr: u32) -> (f64, f64, f64, f64, f64) {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if n == 0 || channels.is_empty() {
        return (-120.0, 0.0, 1.0, 1.0, 0.0);
    }
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    let mut sum_val = 0.0f64;
    for ch in channels {
        for &v in ch {
            sum_sq += (v as f64) * (v as f64);
            sum_val += v as f64;
            count += 1;
        }
    }
    let ms = sum_sq / count.max(1) as f64;
    let rms_exact_db = 10.0 * ms.max(1e-12).log10();

    let l = channels.first().map(|c| c.as_slice()).unwrap_or(&[]);
    let r = channels.get(1).map(|c| c.as_slice()).unwrap_or(l);
    let m_len = l.len().min(r.len());
    let mut pl = 0.0;
    let mut pr = 0.0;
    let mut pm = 0.0;
    for i in 0..m_len {
        let lv = l[i] as f64;
        let rv = r[i] as f64;
        pl += lv * lv;
        pr += rv * rv;
        let mid = 0.5 * (lv + rv);
        pm += mid * mid;
    }
    let mn = m_len.max(1) as f64;
    let pst = 0.5 * (pl + pr) / mn;
    let pm_mean = pm / mn;
    let mono_loss_db = if pst <= 1e-12 {
        0.0
    } else {
        (10.0 * (pm_mean.max(1e-12) / pst).log10()).max(-60.0)
    };

    let corr_over = |s0: usize, s1: usize| -> f64 {
        if s1 <= s0 || s1 > m_len {
            return 1.0;
        }
        let mut ml = 0.0;
        let mut mr = 0.0;
        let mut n_w = 0usize;
        for i in s0..s1 {
            ml += l[i] as f64;
            mr += r[i] as f64;
            n_w += 1;
        }
        ml /= n_w as f64;
        mr /= n_w as f64;
        let mut cov = 0.0;
        let mut vl = 0.0;
        let mut vr = 0.0;
        for i in s0..s1 {
            let dl = l[i] as f64 - ml;
            let dr = r[i] as f64 - mr;
            cov += dl * dr;
            vl += dl * dl;
            vr += dr * dr;
        }
        if vl <= 1e-16 || vr <= 1e-16 {
            1.0
        } else {
            (cov / (vl * vr).sqrt()).clamp(-1.0, 1.0)
        }
    };
    let lr_corr = corr_over(0, m_len);
    let mut lr_corr_min = 1.0f64;
    let win = ((0.2 * sr_f).round() as usize).max(32);
    let hop = ((0.1 * sr_f).round() as usize).max(16);
    if m_len >= win {
        let mut k = 0usize;
        while k + win <= m_len {
            let mut p_w = 0.0;
            for i in k..k + win {
                p_w += (l[i] as f64).powi(2) + (r[i] as f64).powi(2);
            }
            if p_w / (2 * win) as f64 > 1e-6 {
                lr_corr_min = lr_corr_min.min(corr_over(k, k + win));
            }
            k += hop;
        }
    }
    (
        rms_exact_db,
        mono_loss_db,
        lr_corr,
        lr_corr_min,
        sum_val / count.max(1) as f64,
    )
}

impl SingleFeatures {
    pub(crate) fn from_channels(
        channels: &[Vec<f32>],
        sr: u32,
        resolution: &str,
    ) -> Result<Self, String> {
        let dyn_v = mastering_dsp::dynamics_analysis(channels, sr, None);
        let sp = audio_dsp::spectrum_with_resolution(channels, sr, resolution);
        let bands8 = mastering_dsp::resolve_bands(Some("mastering_8"), None, None, sr)?;
        let st = mastering_dsp::stereo_analysis(channels, sr, &bands8, Some(60.0));

        let mut zones = Vec::new();
        for zname in ZONE_NAMES {
            let z = &sp["perceptual_zones"][zname];
            let dbfs = z["dbfs"].as_f64().unwrap_or(-120.0);
            zones.push(ZoneFeature {
                range_hz: z.get("range_hz").cloned().unwrap_or(json!([20, 20000])),
                dbfs,
                dbfs_exact: z.get("dbfs_exact").and_then(Value::as_f64).unwrap_or(dbfs),
                share_pct: z["share_pct"].as_f64().unwrap_or(0.0),
            });
        }
        let mut bands = Vec::new();
        for b in sp["bands"].as_array().into_iter().flatten() {
            let dbfs = b["dbfs"].as_f64().unwrap_or(-120.0);
            bands.push(BandFeature {
                center_hz: b["center_hz"].as_f64().unwrap_or(0.0),
                dbfs,
                dbfs_exact: b.get("dbfs_exact").and_then(Value::as_f64).unwrap_or(dbfs),
            });
        }
        let mut stereo_bands = Vec::new();
        for b in st["bands"].as_array().into_iter().flatten() {
            stereo_bands.push(StereoBandFeature {
                name: b["name"].as_str().unwrap_or("").to_string(),
                range_hz: b["range_hz"].clone(),
                side_to_mid_db: b["side_to_mid_db"].as_f64().unwrap_or(0.0),
                correlation: b["correlation"].as_f64().unwrap_or(0.0),
            });
        }
        let (rms_exact_db, mono_loss_db, lr_corr, lr_corr_min, dc_offset) =
            channel_stats(channels, sr);
        Ok(Self {
            lufs_i: dyn_v["integrated_lufs"].as_f64().unwrap_or(-70.0),
            lra: dyn_v["loudness_range_lu"].as_f64().unwrap_or(0.0),
            micro_crest: dyn_v["micro_crest_20ms_median_db"].as_f64().unwrap_or(0.0),
            crest: dyn_v["crest_factor_db"].as_f64().unwrap_or(0.0),
            plr: dyn_v["plr_db"].as_f64().unwrap_or(0.0),
            true_peak: dyn_v["true_peak_dbtp"].as_f64().unwrap_or(-120.0),
            sample_peak: dyn_v["sample_peak_dbfs"].as_f64().unwrap_or(-120.0),
            rms_db: sp["rms_dbfs"].as_f64().unwrap_or(-120.0),
            rms_exact_db,
            zones,
            bands,
            sm_db: st["side_to_mid_db"].as_f64().unwrap_or(0.0),
            corr: st["correlation"].as_f64().unwrap_or(0.0),
            stereo_bands,
            mono_loss_db,
            lr_corr,
            lr_corr_min,
            dc_offset,
        })
    }
}

fn median_of(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut v: Vec<f64> = vals.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let m = v.len() / 2;
    if v.len() % 2 == 1 {
        v[m]
    } else {
        0.5 * (v[m - 1] + v[m])
    }
}

fn median_features(items: &[&SingleFeatures]) -> SingleFeatures {
    let first = items[0];
    let col = |f: &dyn Fn(&SingleFeatures) -> f64| {
        median_of(&items.iter().map(|x| f(x)).collect::<Vec<_>>())
    };
    let zones = (0..first.zones.len().min(5))
        .map(|i| ZoneFeature {
            range_hz: first.zones[i].range_hz.clone(),
            dbfs: r1_pub(col(&|s| s.zones[i].dbfs)),
            dbfs_exact: col(&|s| s.zones[i].dbfs_exact),
            share_pct: r2(col(&|s| s.zones[i].share_pct)),
        })
        .collect();
    let nb = items.iter().map(|s| s.bands.len()).min().unwrap_or(0);
    let bands = (0..nb)
        .map(|i| BandFeature {
            center_hz: first.bands[i].center_hz,
            dbfs: r1_pub(col(&|s| s.bands[i].dbfs)),
            dbfs_exact: col(&|s| s.bands[i].dbfs_exact),
        })
        .collect();
    let nsb = items
        .iter()
        .map(|s| s.stereo_bands.len())
        .min()
        .unwrap_or(0);
    let stereo_bands = (0..nsb)
        .map(|i| StereoBandFeature {
            name: first.stereo_bands[i].name.clone(),
            range_hz: first.stereo_bands[i].range_hz.clone(),
            side_to_mid_db: r2(col(&|s| s.stereo_bands[i].side_to_mid_db)),
            correlation: r3(col(&|s| s.stereo_bands[i].correlation)),
        })
        .collect();
    SingleFeatures {
        lufs_i: col(&|s| s.lufs_i),
        lra: col(&|s| s.lra),
        micro_crest: col(&|s| s.micro_crest),
        crest: col(&|s| s.crest),
        plr: col(&|s| s.plr),
        true_peak: col(&|s| s.true_peak),
        sample_peak: col(&|s| s.sample_peak),
        rms_db: col(&|s| s.rms_db),
        rms_exact_db: col(&|s| s.rms_exact_db),
        zones,
        bands,
        sm_db: col(&|s| s.sm_db),
        corr: col(&|s| s.corr),
        stereo_bands,
        mono_loss_db: col(&|s| s.mono_loss_db),
        lr_corr: col(&|s| s.lr_corr),
        lr_corr_min: col(&|s| s.lr_corr_min),
        dc_offset: col(&|s| s.dc_offset),
    }
}

fn r1_pub(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn pair_json_from_features(
    fa: &SingleFeatures,
    fb: &SingleFeatures,
    offset_to_b: f64,
    include_sb: bool,
    include_ob: bool,
) -> Value {
    let norm_delta = |a_db: f64, b_db: f64| -> f64 { r2((b_db - offset_to_b) - a_db) };
    let pair = |a: f64, b: f64| -> Value { json!({"a": a, "b": b, "delta": r2(b - a)}) };
    let metrics_pairs = json!({
        "lufs_i": pair(fa.lufs_i, fb.lufs_i),
        "lra": pair(fa.lra, fb.lra),
        "micro_crest_db": pair(fa.micro_crest, fb.micro_crest),
        "crest_factor_db": pair(fa.crest, fb.crest),
        "plr_db": pair(fa.plr, fb.plr),
        "true_peak_db": pair(fa.true_peak, fb.true_peak),
        "sample_peak_db": pair(fa.sample_peak, fb.sample_peak),
        "rms_db": pair(fa.rms_db, fb.rms_db),
    });

    let mut zones_out = Map::new();
    for (za, zb) in fa.zones.iter().zip(fb.zones.iter()) {
        let zname = {
            let idx = zones_out.len();
            ZONE_NAMES[idx.min(ZONE_NAMES.len() - 1)]
        };
        zones_out.insert(
            zname.to_string(),
            json!({
                "range_hz": za.range_hz,
                "a_dbfs": za.dbfs, "b_dbfs": zb.dbfs,
                "a_norm_db": r2(za.dbfs_exact), "b_norm_db": r2(zb.dbfs_exact - offset_to_b),
                "delta_db": norm_delta(za.dbfs, zb.dbfs),
                "raw_delta_db": r2(zb.dbfs - za.dbfs),
                "a_share_pct": za.share_pct, "b_share_pct": zb.share_pct,
                "share_delta_pp": r2(zb.share_pct - za.share_pct),
            }),
        );
    }

    let mut octave_out = Vec::new();
    if include_ob {
        for b in &fa.bands {
            if let Some(be) = fb
                .bands
                .iter()
                .find(|c| (c.center_hz - b.center_hz).abs() < 1e-3)
            {
                octave_out.push(json!({
                    "center_hz": b.center_hz,
                    "a_dbfs": b.dbfs, "b_dbfs": be.dbfs,
                    "a_norm_db": r2(b.dbfs_exact), "b_norm_db": r2(be.dbfs_exact - offset_to_b),
                    "delta_db": norm_delta(b.dbfs, be.dbfs),
                    "raw_delta_db": r2(be.dbfs - b.dbfs),
                }));
            }
        }
    }

    let mut stereo_bands_out = Vec::new();
    if include_sb {
        for ba in &fa.stereo_bands {
            if let Some(bb) = fb.stereo_bands.iter().find(|x| x.name == ba.name) {
                stereo_bands_out.push(json!({
                    "name": ba.name,
                    "range_hz": ba.range_hz,
                    "a_side_to_mid_db": ba.side_to_mid_db, "b_side_to_mid_db": bb.side_to_mid_db,
                    "side_to_mid_delta_db": r2(bb.side_to_mid_db - ba.side_to_mid_db),
                    "a_correlation": ba.correlation, "b_correlation": bb.correlation,
                    "correlation_delta": r3(bb.correlation - ba.correlation),
                }));
            }
        }
    }

    let mut out = json!({
        "level_offset_applied_to_b_db": r2(-offset_to_b),
        "loudness_and_dynamics": metrics_pairs,
        "perceptual_zones": Value::Object(zones_out),
        "octave_bands": octave_out,
        "stereo_overall": {
            "side_to_mid_db": pair(fa.sm_db, fb.sm_db),
            "correlation": pair(fa.corr, fb.corr),
        },
    });
    if include_sb {
        out["stereo_bands"] = Value::Array(stereo_bands_out);
    }
    out
}

pub(crate) fn pair_metrics(
    wa: &WavData,
    wb: &WavData,
    normalize: &str,
    resolution: &str,
    include_sb: bool,
    include_ob: bool,
) -> Value {
    let fa = SingleFeatures::from_channels(&wa.channels, wa.sample_rate, resolution)
        .unwrap_or_else(|_| empty_features());
    let fb = SingleFeatures::from_channels(&wb.channels, wb.sample_rate, resolution)
        .unwrap_or_else(|_| empty_features());
    let offset_to_b = match normalize {
        "lufs" => fb.lufs_i - fa.lufs_i,
        "power" => fb.rms_db - fa.rms_db,
        _ => 0.0,
    };
    pair_json_from_features(&fa, &fb, offset_to_b, include_sb, include_ob)
}

fn empty_features() -> SingleFeatures {
    SingleFeatures {
        lufs_i: -70.0,
        lra: 0.0,
        micro_crest: 0.0,
        crest: 0.0,
        plr: 0.0,
        true_peak: -120.0,
        sample_peak: -120.0,
        rms_db: -120.0,
        rms_exact_db: -120.0,
        zones: Vec::new(),
        bands: Vec::new(),
        sm_db: 0.0,
        corr: 1.0,
        stereo_bands: Vec::new(),
        mono_loss_db: 0.0,
        lr_corr: 1.0,
        lr_corr_min: 1.0,
        dc_offset: 0.0,
    }
}

struct BandSummary {
    worst_bands: Value,
    max_raw_abs: f64,
    worst_raw: Option<(f64, f64)>,
    max_norm_abs: f64,
    worst_norm: Option<(f64, f64)>,
}

fn band_eligible(hz: f64, level_max_db: f64, share: f64, rel_floor_db: f64) -> bool {
    let _ = hz;
    level_max_db >= rel_floor_db && share >= 0.0005
}

fn compute_band_summary(fa: &SingleFeatures, fb: &SingleFeatures, offset_to_b: f64) -> BandSummary {
    let rel_floor = fa.rms_exact_db.max(fb.rms_exact_db) - 40.0;
    let mut pairs: Vec<(&BandFeature, &BandFeature, f64, f64)> = Vec::new(); // (ba, bb, pow_a, pow_b)
    for b in &fa.bands {
        if let Some(be) = fb
            .bands
            .iter()
            .find(|c| (c.center_hz - b.center_hz).abs() < 1e-3)
        {
            pairs.push((
                b,
                be,
                10f64.powf(b.dbfs_exact / 10.0).max(1e-20),
                10f64.powf(be.dbfs_exact / 10.0).max(1e-20),
            ));
        }
    }
    let sum_pa: f64 = pairs.iter().map(|p| p.2).sum();
    let sum_pb: f64 = pairs.iter().map(|p| p.3).sum();
    let mut rows: Vec<(f64, f64, f64, bool)> = Vec::new(); // hz, raw_d, norm_d, eligible
    for (ba, bb, pa, pb) in &pairs {
        let share_a = if sum_pa > 0.0 { pa / sum_pa } else { 0.0 };
        let share_b = if sum_pb > 0.0 { pb / sum_pb } else { 0.0 };
        let level_max = ba.dbfs.max(bb.dbfs);
        let elig = band_eligible(ba.center_hz, level_max, share_a.max(share_b), rel_floor);
        rows.push((
            ba.center_hz,
            bb.dbfs - ba.dbfs,
            (bb.dbfs_exact - offset_to_b) - ba.dbfs_exact,
            elig,
        ));
    }
    let any_elig = rows.iter().any(|r| r.3);
    let mut elig_rows: Vec<(f64, f64, f64)> = rows
        .iter()
        .filter(|r| !any_elig || r.3)
        .map(|r| (r.0, r.1, r.2))
        .collect();
    elig_rows.sort_by(|a, b| {
        a.1.abs()
            .partial_cmp(&b.1.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
            .reverse()
            .then(a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    let max_raw_abs = elig_rows.first().map(|r| r.1.abs()).unwrap_or(0.0);
    let worst_raw = elig_rows.first().map(|r| (r.0, r2(r.1)));

    let mut norm_sorted = elig_rows.clone();
    norm_sorted.sort_by(|a, b| {
        a.2.abs()
            .partial_cmp(&b.2.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
            .reverse()
            .then(a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    let max_norm_abs = norm_sorted.first().map(|r| r.2.abs()).unwrap_or(0.0);
    let worst_norm = norm_sorted.first().map(|r| (r.0, r2(r.2)));

    let mut raw_sorted = elig_rows.clone();
    raw_sorted.sort_by(|a, b| {
        a.1.abs()
            .partial_cmp(&b.1.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
            .reverse()
            .then(a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    let worst_bands = Value::Array(
        raw_sorted
            .iter()
            .take(3)
            .map(|r| json!({"center_hz": r.0, "raw_delta_db": r2(r.1), "delta_db": r2(r.2)}))
            .collect(),
    );
    BandSummary {
        worst_bands,
        max_raw_abs,
        worst_raw,
        max_norm_abs,
        worst_norm,
    }
}

fn residual_metrics(
    wa: &WavData,
    wb: &WavData,
    a_start: f64,
    b_start: f64,
    dur_s: f64,
) -> Option<(f64, f64, f64, f64)> {
    if dur_s <= 1e-3 {
        return None;
    }
    let n_steps = ((dur_s * 2000.0).round() as usize).clamp(64, 1_000_000);
    let mut ea = 0.0f64;
    let mut eb = 0.0f64;
    let mut eab = 0.0f64;
    let mut ediff = 0.0f64;
    let mut cnt = 0.0f64;
    for i in 0..n_steps {
        let u = i as f64 / n_steps as f64;
        let ta = a_start + u * dur_s;
        let tb = b_start + u * dur_s;
        for ch in 0..2 {
            let av = channel_at(&wa.channels, ch, wa.sample_rate, ta);
            let bv = channel_at(&wb.channels, ch, wb.sample_rate, tb);
            ea += av * av;
            eb += bv * bv;
            eab += av * bv;
            let d = bv - av;
            ediff += d * d;
        }
        cnt += 2.0;
    }
    if cnt <= 0.0 || eb / cnt < 1e-14 {
        return None;
    }
    ea /= cnt;
    eb /= cnt;
    eab /= cnt;
    ediff /= cnt;
    let rms_res = 10.0 * ediff.max(1e-12).log10();
    let b_rms_local = 10.0 * eb.max(1e-12).log10();
    let g = eab / eb.max(1e-20);
    let ediff_fit = (ea - (eab * eab) / eb.max(1e-20)).max(1e-12);
    Some((
        r2(rms_res),
        r2(rms_res - b_rms_local),
        r2(20.0 * g.max(1e-9).log10()),
        r2(10.0 * ediff_fit.log10()),
    ))
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    if n < 2 {
        return 1.0;
    }
    let mut ma = 0.0;
    let mut mb = 0.0;
    for i in 0..n {
        ma += a[i];
        mb += b[i];
    }
    ma /= n as f64;
    mb /= n as f64;
    let mut cov = 0.0;
    let mut va = 0.0;
    let mut vb = 0.0;
    for i in 0..n {
        let da = a[i] - ma;
        let db = b[i] - mb;
        cov += da * db;
        va += da * da;
        vb += db * db;
    }
    if va <= 1e-12 && vb <= 1e-12 {
        return if (ma - mb).abs() < 1e-6 { 1.0 } else { 0.0 };
    }
    if va <= 1e-20 || vb <= 1e-20 {
        return 0.0;
    }
    (cov / (va * vb).sqrt()).clamp(-1.0, 1.0)
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for i in 0..n {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= 1e-30 && nb <= 1e-30 {
        return 1.0;
    }
    if na <= 1e-30 || nb <= 1e-30 {
        return 0.0;
    }
    (dot / (na.sqrt() * nb.sqrt())).clamp(-1.0, 1.0)
}

fn spec_cosines(fa: &SingleFeatures, fb: &SingleFeatures) -> (f64, f64) {
    let mut la = Vec::new();
    let mut lb = Vec::new();
    let mut da = Vec::new();
    let mut db = Vec::new();
    for ba in &fa.bands {
        if let Some(bb) = fb
            .bands
            .iter()
            .find(|c| (c.center_hz - ba.center_hz).abs() < 1e-3)
        {
            la.push(10f64.powf(ba.dbfs_exact / 10.0).max(1e-12));
            lb.push(10f64.powf(bb.dbfs_exact / 10.0).max(1e-12));
            da.push(ba.dbfs_exact);
            db.push(bb.dbfs_exact);
        }
    }
    let ma = if da.is_empty() {
        0.0
    } else {
        da.iter().sum::<f64>() / da.len() as f64
    };
    let mb = if db.is_empty() {
        0.0
    } else {
        db.iter().sum::<f64>() / db.len() as f64
    };
    let ca: Vec<f64> = da.iter().map(|v| v - ma).collect();
    let cb: Vec<f64> = db.iter().map(|v| v - mb).collect();
    (r4(cosine(&la, &lb)), r4(cosine(&ca, &cb)))
}

pub(crate) fn rms_db_of_range(channels: &[Vec<f32>], sr: u32, start_s: f64, end_s: f64) -> f64 {
    let sr_f = sr.max(1) as f64;
    let total = channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / sr_f;
    let s = start_s.max(0.0).min(total);
    let e = end_s.max(s).min(total);
    let i0 = (s * sr_f).floor() as usize;
    let i1 = (e * sr_f).ceil() as usize;
    if i1 <= i0 {
        return -120.0;
    }
    let mut sum = 0.0f64;
    let mut cnt = 0usize;
    for ch in channels {
        let end = i1.min(ch.len());
        for &v in &ch[i0.min(end)..end] {
            sum += (v as f64) * (v as f64);
            cnt += 1;
        }
    }
    if cnt == 0 {
        return -120.0;
    }
    (10.0 * (sum / cnt as f64).max(1e-12).log10()).max(-120.0)
}

fn rms_db_envelope(
    channels: &[Vec<f32>],
    sr: u32,
    start_s: f64,
    end_s: f64,
    win_s: f64,
) -> Vec<f64> {
    let mut out = Vec::new();
    let mut t = start_s.max(0.0);
    while t + win_s <= end_s + 1e-6 {
        out.push(rms_db_of_range(channels, sr, t, t + win_s).max(-90.0));
        t += win_s;
    }
    out
}

fn interp_1d(v: &[f64], m: usize) -> Vec<f64> {
    if v.is_empty() || m == 0 {
        return vec![-90.0; m];
    }
    if v.len() == 1 {
        return vec![v[0]; m];
    }
    (0..m)
        .map(|k| {
            let pos = k as f64 * (v.len() - 1) as f64 / (m - 1).max(1) as f64;
            let i0 = pos.floor() as usize;
            let i1 = (i0 + 1).min(v.len() - 1);
            let u = pos - i0 as f64;
            v[i0] * (1.0 - u) + v[i1] * u
        })
        .collect()
}

fn downsample_mono(channels: &[Vec<f32>], sr: u32, target_sr: u32) -> Vec<f64> {
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if n == 0 {
        return Vec::new();
    }
    let sr_f = sr.max(1) as f64;
    let tsr = target_sr.min(sr.max(1)).max(1000);
    let out_len = ((n as f64 / sr_f) * tsr as f64).floor() as usize;
    let nch = channels.len().max(1) as f64;
    let sample_at = |idx: usize| -> f64 {
        let mut s = 0.0;
        for ch in channels {
            s += ch.get(idx).copied().unwrap_or(0.0) as f64;
        }
        s / nch
    };
    (0..out_len)
        .map(|k| {
            let pos = k as f64 * sr_f / tsr as f64;
            let i0 = pos.floor() as usize;
            let i1 = (i0 + 1).min(n - 1);
            let u = pos - i0 as f64;
            sample_at(i0) * (1.0 - u) + sample_at(i1) * u
        })
        .collect()
}

fn best_lag_ncc(a: &[f64], b: &[f64], sr: u32, max_lag_ms: f64) -> Option<(f64, f64)> {
    let sr_f = sr.max(1) as f64;
    if a.len() < 64 || b.len() < 64 {
        return None;
    }
    let min_ov = (((0.25 * sr_f).round() as usize).min(a.len().min(b.len()) / 4)).max(32);
    if a.len() <= min_ov || b.len() <= min_ov {
        return None;
    }
    let k_max = ((max_lag_ms / 1000.0) * sr_f).round() as usize;
    let k_max = k_max.min(a.len() - min_ov).min(b.len() - min_ov);
    if k_max == 0 {
        return None;
    }
    let n_fft = (a.len() + b.len()).next_power_of_two();
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let ifft = planner.plan_fft_inverse(n_fft);
    let mut fa = vec![Complex::new(0.0, 0.0); n_fft];
    let mut fb = vec![Complex::new(0.0, 0.0); n_fft];
    for (i, &v) in a.iter().enumerate() {
        fa[i] = Complex::new(v, 0.0);
    }
    for (i, &v) in b.iter().enumerate() {
        fb[i] = Complex::new(v, 0.0);
    }
    fft.process(&mut fa);
    fft.process(&mut fb);
    let mut prod: Vec<Complex<f64>> = (0..n_fft).map(|i| fa[i].conj() * fb[i]).collect();
    ifft.process(&mut prod);
    let mut pa = vec![0.0f64; a.len() + 1];
    let mut pb = vec![0.0f64; b.len() + 1];
    for i in 0..a.len() {
        pa[i + 1] = pa[i] + a[i] * a[i];
    }
    for i in 0..b.len() {
        pb[i + 1] = pb[i] + b[i] * b[i];
    }
    let ncc_at = |k: isize| -> Option<f64> {
        if k.unsigned_abs() > k_max {
            return None;
        }
        let ia0 = (-k).max(0) as usize;
        let ia1 = ((b.len() as isize) - k)
            .min(a.len() as isize)
            .max(ia0 as isize) as usize;
        if ia1 <= ia0 || ia1 - ia0 < min_ov {
            return None;
        }
        let ib0 = (ia0 as isize + k) as usize;
        let ib1 = ib0 + (ia1 - ia0);
        if ib1 > b.len() {
            return None;
        }
        let idx = if k >= 0 {
            k as usize
        } else {
            n_fft - k.unsigned_abs()
        };
        let cc = prod[idx].re / n_fft as f64;
        let sa = pa[ia1] - pa[ia0];
        let sb = pb[ib1] - pb[ib0];
        if sa < 1e-12 || sb < 1e-12 {
            return None;
        }
        Some(cc / (sa * sb).sqrt())
    };
    let mut best_k: isize = 0;
    let mut best_v = f64::NEG_INFINITY;
    for k in -(k_max as isize)..=(k_max as isize) {
        if let Some(v) = ncc_at(k)
            && v > best_v
        {
            best_v = v;
            best_k = k;
        }
    }
    if !best_v.is_finite() {
        return None;
    }
    let mut refined = best_k as f64;
    if let (Some(ym), Some(y0), Some(yp)) = (ncc_at(best_k - 1), ncc_at(best_k), ncc_at(best_k + 1))
    {
        let denom = ym - 2.0 * y0 + yp;
        if denom.abs() > 1e-12 {
            let d = (0.5 * (ym - yp) / denom).clamp(-0.5, 0.5);
            refined += d;
        }
    }
    Some((refined * 1000.0 / sr_f, best_v))
}

fn measure_lag_ms(wa: &WavData, wb: &WavData, max_lag_ms: f64) -> Option<(f64, f64)> {
    let da = downsample_mono(&wa.channels, wa.sample_rate, 8000);
    let db = downsample_mono(&wb.channels, wb.sample_rate, 8000);
    best_lag_ncc(&da, &db, 8000, max_lag_ms)
}

fn measure_global_lag_ms(wa: &WavData, wb: &WavData, max_lag_ms: f64) -> Option<(f64, f64)> {
    let dur = wav_dur(wa).min(wav_dur(wb));
    if dur < 0.5 {
        return None;
    }
    let span = dur.min(40.0);
    if span < 4.0 {
        return measure_lag_ms(wa, wb, max_lag_ms);
    }
    let w = (span / 5.0).clamp(2.0, 6.0).min(span);
    let n_slots = 6usize;
    let max_start = (span - w).max(0.0);
    let mut votes: Vec<(f64, f64)> = Vec::new();
    for i in 0..n_slots {
        let u = i as f64 / (n_slots - 1) as f64;
        let s0 = u * max_start;
        let (Ok(wa_s), Ok(wb_s)) = (
            audio_dsp::trim_wav(wa, Some(s0), Some((s0 + w).min(span))),
            audio_dsp::trim_wav(wb, Some(s0), Some((s0 + w).min(span))),
        ) else {
            continue;
        };
        if let Some((l, ncc)) = measure_lag_ms(&wa_s, &wb_s, max_lag_ms)
            && ncc >= 0.35
        {
            votes.push((l, ncc));
        }
    }
    if votes.is_empty() {
        if let (Ok(wa_h), Ok(wb_h)) = (
            audio_dsp::trim_wav(wa, Some(0.0), Some(span)),
            audio_dsp::trim_wav(wb, Some(0.0), Some(span)),
        ) {
            return measure_lag_ms(&wa_h, &wb_h, max_lag_ms);
        }
        return None;
    }
    let med_l = median_of(&votes.iter().map(|v| v.0).collect::<Vec<_>>());
    let med_n = median_of(&votes.iter().map(|v| v.1).collect::<Vec<_>>());
    Some((med_l, med_n))
}

fn measure_lag_drift_ms(wa: &WavData, wb: &WavData, max_lag_ms: f64) -> Option<(f64, f64)> {
    let dur = wav_dur(wa).min(wav_dur(wb));
    if dur < 1.5 {
        return None;
    }
    let da = downsample_mono(&wa.channels, wa.sample_rate, 8000);
    let db = downsample_mono(&wb.channels, wb.sample_rate, 8000);
    let third = da.len().min(db.len()) / 3;
    if third < 4000 {
        return None;
    }
    let search_ms = max_lag_ms.min(200.0);
    let l1 = best_lag_ncc(&da[..third], &db[..third], 8000, search_ms)?;
    let last_a = da.len() - third;
    let last_b = db.len() - third;
    let l2 = best_lag_ncc(&da[last_a..], &db[last_b..], 8000, search_ms)?;
    if l1.1 < 0.3 || l2.1 < 0.3 {
        return None;
    }
    Some((r2(l2.0 - l1.0), r2(0.5 * (l1.1 + l2.1))))
}

fn wav_dur(wav: &WavData) -> f64 {
    wav.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / wav.sample_rate.max(1) as f64
}

fn sample_channel_linear(ch: &[f32], sr: u32, t_sec: f64) -> f64 {
    if ch.is_empty() {
        return 0.0;
    }
    let pos = (t_sec * sr.max(1) as f64).clamp(0.0, (ch.len() - 1) as f64);
    let i0 = pos.floor() as usize;
    let i1 = (i0 + 1).min(ch.len() - 1);
    let u = pos - i0 as f64;
    ch[i0] as f64 * (1.0 - u) + ch[i1] as f64 * u
}

fn channel_at(channels: &[Vec<f32>], ch_idx: usize, sr: u32, t_sec: f64) -> f64 {
    if let Some(ch) = channels.get(ch_idx) {
        sample_channel_linear(ch, sr, t_sec)
    } else {
        channels
            .first()
            .map(|c| sample_channel_linear(c, sr, t_sec))
            .unwrap_or(0.0)
    }
}

fn wave_corr_overlap(
    wa: &WavData,
    wb: &WavData,
    a_start: f64,
    b_start: f64,
    dur_s: f64,
) -> (f64, f64) {
    if dur_s <= 1e-3 {
        return (0.0, 0.0);
    }
    let n_steps = ((dur_s * 2000.0).round() as usize).clamp(64, 1_000_000);
    let mut l_a = Vec::with_capacity(n_steps);
    let mut l_b = Vec::with_capacity(n_steps);
    let mut r_a = Vec::with_capacity(n_steps);
    let mut r_b = Vec::with_capacity(n_steps);
    for i in 0..n_steps {
        let u = i as f64 / n_steps as f64;
        let ta = a_start + u * dur_s;
        let tb = b_start + u * dur_s;
        l_a.push(channel_at(&wa.channels, 0, wa.sample_rate, ta));
        l_b.push(channel_at(&wb.channels, 0, wb.sample_rate, tb));
        if wa.channels.len() >= 2 || wb.channels.len() >= 2 {
            r_a.push(channel_at(&wa.channels, 1, wa.sample_rate, ta));
            r_b.push(channel_at(&wb.channels, 1, wb.sample_rate, tb));
        }
    }
    let cl = pearson(&l_a, &l_b);
    let cr = if r_a.is_empty() {
        cl
    } else {
        pearson(&r_a, &r_b)
    };
    (r3(cl), r3(cr))
}

fn clipping_counts(channels: &[Vec<f32>]) -> (usize, usize) {
    let thresh = 10f64.powf(-0.01 / 20.0);
    let mut ge0 = 0usize;
    let mut ge001 = 0usize;
    for ch in channels {
        for &v in ch {
            let a = (v as f64).abs();
            if a >= 1.0 {
                ge0 += 1;
            }
            if a >= thresh {
                ge001 += 1;
            }
        }
    }
    (ge0, ge001)
}

fn rms_prefix(channels: &[Vec<f32>]) -> Vec<f64> {
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut pref = vec![0.0f64; n + 1];
    for i in 0..n {
        let mut s = 0.0;
        for ch in channels {
            let v = ch.get(i).copied().unwrap_or(0.0) as f64;
            s += v * v;
        }
        pref[i + 1] = pref[i] + s / channels.len().max(1) as f64;
    }
    pref
}

fn pref_rms_db(pref: &[f64], sr: u32, t0: f64, t1: f64) -> f64 {
    let sr_f = sr.max(1) as f64;
    let i0 = (t0 * sr_f).round().max(0.0) as usize;
    let i1 = (t1 * sr_f).round() as usize;
    let i1 = i1
        .min(pref.len().saturating_sub(1))
        .max(i0.min(pref.len().saturating_sub(1)));
    let i0 = i0.min(pref.len().saturating_sub(1));
    if i1 <= i0 {
        return -120.0;
    }
    let ms = (pref[i1] - pref[i0]) / (i1 - i0) as f64;
    (10.0 * ms.max(1e-12).log10()).max(-120.0)
}

fn detect_dropouts(
    wa_opt: Option<&WavData>,
    wb: &WavData,
    group_ref_rms_db: Option<f64>,
    ref_min_rms_db: f64,
    diff_db: f64,
    abs_threshold_db: Option<f64>,
) -> (Vec<Value>, f64) {
    let dur_b = wav_dur(wb);
    let dur_a = wa_opt.map(wav_dur).unwrap_or(dur_b);
    let span = dur_b.min(dur_a);
    if span < 0.25 || dur_b <= 0.0 {
        return (Vec::new(), 0.0);
    }
    let win = if span >= 1.0 { 1.0 } else { span.max(0.25) };
    let hop = if span >= 1.0 { 0.25 } else { win };
    let pref_a = wa_opt.map(|w| rms_prefix(&w.channels));
    let pref_b = rms_prefix(&wb.channels);
    let mut wins: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut t = 0.0f64;
    while t < span - 1e-6 {
        let e = (t + win).min(span);
        if e - t < 0.25 {
            break;
        }
        let a_rms = if let (Some(wa), Some(pref)) = (wa_opt, &pref_a) {
            pref_rms_db(pref, wa.sample_rate, t, e)
        } else {
            group_ref_rms_db.unwrap_or(-70.0)
        };
        let b_rms = pref_rms_db(&pref_b, wb.sample_rate, t, e);
        // For differing sample rates, pref_rms_db uses sample index — recompute A with its own sr.
        let a_rms = if let (Some(wa), Some(pref)) = (wa_opt, &pref_a) {
            let _ = a_rms;
            pref_rms_db(pref, wa.sample_rate, t, e)
        } else {
            a_rms
        };
        let hit = a_rms >= ref_min_rms_db
            && (b_rms <= a_rms - diff_db || abs_threshold_db.is_some_and(|th| b_rms <= th));
        if hit {
            wins.push((t, e, a_rms, b_rms));
        }
        if win >= span {
            break;
        }
        t += hop;
    }
    let mut merged: Vec<(f64, f64, Vec<f64>, Vec<f64>)> = Vec::new();
    for (s, e, a, b) in wins {
        if let Some(last) = merged.last_mut()
            && s <= last.1 + 1e-6
        {
            last.1 = last.1.max(e);
            last.2.push(a);
            last.3.push(b);
        } else {
            merged.push((s, e, vec![a], vec![b]));
        }
    }
    let mut runs: Vec<Value> = Vec::new();
    for (s, e, aa, bb) in merged {
        let ma = aa.iter().sum::<f64>() / aa.len().max(1) as f64;
        let mb = bb.iter().sum::<f64>() / bb.len().max(1) as f64;
        runs.push(json!({
            "t": r2(s),
            "duration_s": r2(e - s),
            "a_rms_db": r2(ma),
            "b_rms_db": r2(mb),
        }));
    }
    let total_s: f64 = runs
        .iter()
        .map(|r| r["duration_s"].as_f64().unwrap_or(0.0))
        .sum();
    (runs, r2(total_s))
}

fn detect_clicks(channels: &[Vec<f32>], sr: u32) -> (usize, Vec<f64>) {
    let mono: Vec<f64> = match channels.len() {
        0 => Vec::new(),
        1 => channels[0].iter().map(|&v| v as f64).collect(),
        _ => {
            let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
            (0..n)
                .map(|i| {
                    channels
                        .iter()
                        .map(|c| c.get(i).copied().unwrap_or(0.0) as f64)
                        .sum::<f64>()
                        / channels.len() as f64
                })
                .collect()
        }
    };
    let n = mono.len();
    if n < 64 {
        return (0, Vec::new());
    }
    let sr_f = sr.max(1) as f64;
    let abs_d = vec![0.0f64; n];
    let mut abs_d = abs_d;
    for i in 1..n {
        abs_d[i] = (mono[i] - mono[i - 1]).abs();
    }
    let blk = ((0.01 * sr_f).round() as usize).max(32);
    let nblocks = n.div_ceil(blk);
    let mut bmed = Vec::with_capacity(nblocks);
    for b in 0..nblocks {
        let s = b * blk + 1;
        let e = ((b + 1) * blk).min(n);
        if e <= s {
            bmed.push(0.0);
            continue;
        }
        let mut v: Vec<f64> = abs_d[s..e].to_vec();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        bmed.push(v[v.len() / 2]);
    }
    let mut local_base = vec![0.0f64; nblocks];
    for (b, slot) in local_base.iter_mut().enumerate().take(nblocks) {
        let s0 = b.saturating_sub(5);
        let e0 = (b + 6).min(nblocks);
        *slot = median_of(&bmed[s0..e0]);
    }
    let mut count = 0usize;
    let mut times = Vec::new();
    let mut i = 1usize;
    let refractory = ((0.003 * sr_f).round() as usize).max(8);
    while i < n {
        let b = i / blk;
        if b < nblocks && abs_d[i] >= 0.08 && abs_d[i] > 8.0 * local_base[b] {
            count += 1;
            if times.len() < 20 {
                times.push(r3(i as f64 / sr_f));
            }
            i += refractory;
        } else {
            i += 1;
        }
    }
    let mut offsets = times;
    offsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    (count, offsets)
}

#[derive(Clone)]
struct ResolvedThresholds {
    rms_delta_db: f64,
    band_raw_delta_db: f64,
    env_corr_min: f64,
    spec_cos_min: f64,
    clock_drift_max_ms: f64,
    min_lr_corr: Option<f64>,
    clicks_max: Option<usize>,
    crest_drop_db: Option<f64>,
}

fn finite_or(v: Option<f64>, def: f64, name: &str) -> Result<f64, String> {
    let x = v.unwrap_or(def);
    if !x.is_finite() {
        return Err(format!("{name} must be finite"));
    }
    Ok(x)
}

impl ResolvedThresholds {
    fn from_input(t: Option<FragmentThresholds>) -> Result<Self, String> {
        let t = t.unwrap_or_default();
        let rms_delta_db = finite_or(t.rms_delta_db, 1.5, "thresholds.rms_delta_db")?;
        let band_raw_delta_db =
            finite_or(t.band_raw_delta_db, 3.0, "thresholds.band_raw_delta_db")?;
        let env_corr_min = finite_or(t.env_corr_min, 0.85, "thresholds.env_corr_min")?;
        let spec_cos_min = finite_or(t.spec_cos_min, 0.98, "thresholds.spec_cos_min")?;
        let clock_drift_max_ms =
            finite_or(t.clock_drift_max_ms, 2.0, "thresholds.clock_drift_max_ms")?;
        if rms_delta_db <= 0.0 || band_raw_delta_db <= 0.0 || clock_drift_max_ms <= 0.0 {
            return Err(
                "thresholds rms_delta_db, band_raw_delta_db and clock_drift_max_ms must be > 0"
                    .into(),
            );
        }
        if !(0.0..=1.0).contains(&env_corr_min) || !(0.0..=1.0).contains(&spec_cos_min) {
            return Err("thresholds env_corr_min and spec_cos_min must be in [0, 1]".into());
        }
        if let Some(v) = t.min_lr_corr
            && (!v.is_finite() || !(-1.0..=1.0).contains(&v))
        {
            return Err("thresholds.min_lr_corr must be finite in [-1, 1]".into());
        }
        if let Some(v) = t.crest_drop_db
            && (!v.is_finite() || v <= 0.0)
        {
            return Err("thresholds.crest_drop_db must be finite > 0".into());
        }
        Ok(Self {
            rms_delta_db,
            band_raw_delta_db,
            env_corr_min,
            spec_cos_min,
            clock_drift_max_ms,
            min_lr_corr: t.min_lr_corr,
            clicks_max: t.clicks_max,
            crest_drop_db: t.crest_drop_db,
        })
    }
}

#[derive(Clone)]
struct FragWindow {
    index: usize,
    name: String,
    group: String,
    a0: f64,
    a1: f64,
    b0: f64,
    b1: f64,
}

fn derive_group(name: &str) -> String {
    let trimmed = name.trim();
    let mut end = trimmed.len();
    let bytes = trimmed.as_bytes();
    while end > 0
        && (bytes[end - 1].is_ascii_digit() || matches!(bytes[end - 1], b'_' | b'-' | b' '))
    {
        end -= 1;
    }
    let g = trimmed[..end].trim_end_matches(['_', '-', ' ']);
    if g.is_empty() {
        trimmed.to_string()
    } else {
        g.to_string()
    }
}

fn fmt_hz(hz: f64) -> String {
    if (hz - hz.round()).abs() < 1e-6 {
        format!("{}", hz.round() as i64)
    } else {
        format!("{hz:.1}")
    }
}

fn r6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

#[derive(Clone, Copy)]
struct FragSignals<'a> {
    pass: bool,
    rms_delta: f64,
    lufs_delta: f64,
    max_band_abs: f64,
    worst_band: Option<(f64, f64)>,
    env_corr: Option<f64>,
    spec_cos_linear: f64,
    dropout: &'a [Value],
    dropout_s: f64,
    clicks_count: usize,
    clicks_a_count: Option<usize>,
    click_times: &'a [f64],
    lag_ms: Option<f64>,
    lag_drift_ms: Option<f64>,
    wave_corr_l: Option<f64>,
    wave_corr_r: Option<f64>,
    lr_corr_min: f64,
    mono_loss_delta_db: f64,
    crest_delta: f64,
    b_clip_near_zero: usize,
    b_true_peak: f64,
}

fn compute_severity(pass: bool, s: &FragSignals, th: &ResolvedThresholds) -> i64 {
    let rms_f = (s.rms_delta.abs() / (th.rms_delta_db * 2.0).max(0.1)).min(1.0);
    let band_f = (s.max_band_abs / (th.band_raw_delta_db * 2.5).max(0.1)).min(1.0);
    let env_f = s
        .env_corr
        .map(|c| ((th.env_corr_min - c) / th.env_corr_min.max(0.05)).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let spec_f =
        ((th.spec_cos_min - s.spec_cos_linear) / th.spec_cos_min.max(0.05)).clamp(0.0, 1.0);
    let drop_f = (s.dropout_s / 2.0).min(1.0);
    let clock_f = s
        .lag_drift_ms
        .map(|d| (d.abs() / (th.clock_drift_max_ms * 3.0).max(0.5)).min(1.0))
        .unwrap_or(0.0);
    let mut sev =
        30.0 * rms_f + 30.0 * band_f + 15.0 * env_f + 10.0 * spec_f + 10.0 * drop_f + 5.0 * clock_f;
    if !pass {
        sev = sev.max(25.0);
    }
    sev.round().clamp(0.0, 100.0) as i64
}

fn build_hints(s: &FragSignals, th: &ResolvedThresholds) -> Vec<String> {
    if s.pass {
        return Vec::new();
    }
    let clicks_b = s.clicks_count;
    let click_excess = s
        .clicks_a_count
        .map(|a| (clicks_b as f64) > 1.25 * (a as f64) + 10.0)
        .unwrap_or(false);
    let click_flag_set = th.clicks_max.is_some_and(|m| clicks_b > m);
    let click_hint_allowed = click_flag_set || click_excess;

    let FragSignals {
        rms_delta,
        lufs_delta,
        max_band_abs,
        worst_band,
        env_corr,
        spec_cos_linear,
        dropout,
        clicks_count: _,
        clicks_a_count,
        click_times,
        lag_ms,
        lag_drift_ms,
        wave_corr_l,
        wave_corr_r,
        lr_corr_min,
        mono_loss_delta_db,
        crest_delta,
        b_clip_near_zero,
        b_true_peak,
        ..
    } = *s;
    let mut hints: Vec<String> = Vec::new();
    if !dropout.is_empty() {
        let d0 = &dropout[0];
        hints.push(format!(
            "B drops out for {}s total (first at +{}s into fragment, a_rms {} dB / b_rms {} dB) -> render glitch, mute automation or routing gap",
            d0["duration_s"], d0["t"], d0["a_rms_db"], d0["b_rms_db"]
        ));
    }
    if wave_corr_l.is_some_and(|c| c < -0.5) && wave_corr_r.is_some_and(|c| c < -0.5) {
        hints.push("B waveform is inverted vs A (negative wave correlation on both channels) -> check polarity/phase flip on tracks or bus".into());
    }
    if lr_corr_min < -0.6 {
        hints.push(format!(
            "B L/R correlation reaches {} (min windowed) -> out-of-polarity or wide-phase content; check mono fold-down",
            r2(lr_corr_min)
        ));
    }
    if lag_drift_ms.is_some_and(|d| d.abs() > th.clock_drift_max_ms) {
        hints.push(format!(
            "Cross-correlation lag drifts by {} ms between first and last third of fragment -> sample clock / sample-rate conversion or tempo mismatch",
            lag_drift_ms.unwrap_or(0.0)
        ));
    }
    if max_band_abs > th.band_raw_delta_db
        && let Some((hz, db)) = worst_band
    {
        hints.push(format!(
            "B is {:+.2} dB (raw) in {} Hz band while overall raw RMS delta is {:+.2} dB -> band buildup/missing instrument around {} Hz (or check pass_tonal/flags_tonal for normalized tonal match)",
            db,
            fmt_hz(hz),
            rms_delta,
            fmt_hz(hz)
        ));
    } else if rms_delta.abs() > th.rms_delta_db {
        hints.push(format!(
            "B overall raw level differs by {:+.2} dB RMS (LUFS-I delta {:+.2} dB); if this level change is intended under normalize, use pass_tonal/flags_tonal",
            rms_delta, lufs_delta
        ));
    }
    if env_corr.is_some_and(|c| c < th.env_corr_min) {
        let lag_note = lag_ms
            .map(|l| format!(" (measured residual lag {:.1} ms)", l))
            .unwrap_or_default();
        hints.push(format!(
            "Short-term RMS envelope correlation {} is below {} -> timing/edit/automation mismatch or missing musical layer in B{}",
            env_corr.unwrap_or(0.0),
            th.env_corr_min,
            lag_note
        ));
    }
    if spec_cos_linear < th.spec_cos_min {
        hints.push(format!(
            "Spectral shape cosine {} < {} -> tonal balance/sound selection differs from reference (inspect worst_bands and perceptual_zones)",
            spec_cos_linear, th.spec_cos_min
        ));
    }
    if click_hint_allowed {
        let side_note = match clicks_a_count {
            Some(a) if a > 0 => format!(
                " (A already has {} in this fragment; excess of {} may be source material or edit/render spikes)",
                a,
                clicks_b.saturating_sub(a)
            ),
            _ => {
                " in B (A count unavailable/low) -> check edit crossfades or render buffer glitches"
                    .to_string()
            }
        };
        hints.push(format!(
            "B discontinuities={} vs A={} at offsets {:?}s{}",
            clicks_b,
            clicks_a_count.map(|a| a as i64).unwrap_or(-1),
            &click_times[..click_times.len().min(3)],
            side_note
        ));
    }
    if mono_loss_delta_db < -2.0 {
        hints.push(format!(
            "Mono fold-down loses an extra {:.2} dB vs reference -> wide Side content cancels in mono (check stereo widener on bass/low-mids)",
            mono_loss_delta_db
        ));
    }
    if crest_delta < -2.0 && th.crest_drop_db.is_some() {
        hints.push(format!(
            "Crest factor drops by {:.2} dB vs reference -> heavier limiting/compression reducing punch in this section",
            crest_delta
        ));
    }
    if b_clip_near_zero > 0 || b_true_peak > 0.0 {
        hints.push(format!(
            "B has {} samples >= -0.01 dBFS and true peak {:.2} dBTP (>0 or near-full-scale) -> check limiter ceiling for clipping/overs",
            b_clip_near_zero, b_true_peak
        ));
    }
    hints.into_iter().take(3).collect()
}

fn envelope_overlap_corr(wa: &WavData, wb: &WavData, lag_s: f64, win_s: f64) -> Option<f64> {
    let u0 = 0.0f64.max(-lag_s);
    let u1 = wav_dur(wa).min(wav_dur(wb) - lag_s);
    if u1 - u0 < win_s * 3.0 {
        return None;
    }
    let nwin = ((u1 - u0) / win_s + 1e-6).floor() as usize;
    if nwin < 3 {
        return None;
    }
    let span = nwin as f64 * win_s;
    let ea = rms_db_envelope(&wa.channels, wa.sample_rate, u0, u0 + span, win_s);
    let eb = rms_db_envelope(
        &wb.channels,
        wb.sample_rate,
        u0 + lag_s,
        u0 + lag_s + span,
        win_s,
    );
    let m = ea.len().min(eb.len());
    if m < 3 {
        return None;
    }
    Some(r4(pearson(&ea[..m], &eb[..m])))
}

fn normalized_env64(wb: &WavData, win_s: f64) -> Vec<f64> {
    let env = rms_db_envelope(
        &wb.channels,
        wb.sample_rate,
        0.0,
        wav_dur(wb),
        win_s.max(0.02),
    );
    interp_1d(&env, 64)
}

enum FragSource {
    Specs(Vec<FragmentInputSpec>),
    Named(Vec<FragmentInputNamed>),
    Grid { window_s: f64, hop_s: f64 },
}

struct BatchConfig {
    path_a: Option<String>,
    path_b: String,
    normalize: String,
    resolution: String,
    reference: String,
    align_lag: bool,
    max_lag_ms: f64,
    env_window_ms: f64,
    marker_min_duration_s: f64,
    dropout_ref_min_rms_dbfs: f64,
    dropout_diff_db: f64,
    dropout_threshold_dbfs: Option<f64>,
    offset_b_s: f64,
    th: ResolvedThresholds,
    compact: bool,
    include_ob: bool,
    include_sb: bool,
    start_time_a: Option<f64>,
    end_time_a: Option<f64>,
    start_time_b: Option<f64>,
    end_time_b: Option<f64>,
    output_plot_path: Option<String>,
    output_spectrogram_plot_path: Option<String>,
    output_report_json_path: Option<String>,
}

pub async fn run(
    bridge: Option<&BridgeClient>,
    p: CompareAudioFilesParams,
) -> Result<Value, String> {
    let normalize = p.normalize.as_deref().unwrap_or("lufs").to_string();
    if !matches!(normalize.as_str(), "lufs" | "power" | "none") {
        return Err("normalize must be one of: lufs, power, none".into());
    }
    let resolution = match p.resolution.as_deref() {
        None | Some("1/3") => "1/3".to_string(),
        Some("1/1") => "1/1".to_string(),
        Some(other) => return Err(format!("resolution must be '1/1' or '1/3', got '{other}'")),
    };
    let reference = p.reference.as_deref().unwrap_or("file").to_string();
    if !matches!(reference.as_str(), "file" | "group_median") {
        return Err("reference must be 'file' or 'group_median'".into());
    }
    for (label, v) in [
        ("start_time_a", p.start_time_a),
        ("end_time_a", p.end_time_a),
        ("start_time_b", p.start_time_b),
        ("end_time_b", p.end_time_b),
        ("offset_b_s", Some(p.offset_b_s.unwrap_or(0.0))),
    ] {
        if let Some(x) = v
            && (!x.is_finite() || (label != "offset_b_s" && x < 0.0))
        {
            return Err(format!(
                "{label} must be a finite number (>= 0 except offset_b_s)"
            ));
        }
    }
    for (s, e, label) in [
        (p.start_time_a, p.end_time_a, "A"),
        (p.start_time_b, p.end_time_b, "B"),
    ] {
        if let (Some(a), Some(b)) = (s, e)
            && b <= a
        {
            return Err(format!("Window end must be greater than start for {label}"));
        }
    }

    let align_lag = p.align_lag.unwrap_or(false);
    let max_lag_ms = finite_or(p.max_lag_ms, 2000.0, "max_lag_ms")?;
    if !(10.0..=10_000.0).contains(&max_lag_ms) {
        return Err("max_lag_ms must be between 10 and 10000".into());
    }
    let env_window_ms = finite_or(p.env_window_ms, 50.0, "env_window_ms")?.clamp(5.0, 1000.0);
    let marker_min_duration_s = finite_or(p.marker_min_duration_s, 0.5, "marker_min_duration_s")?;
    if marker_min_duration_s < 0.0 {
        return Err("marker_min_duration_s must be >= 0".into());
    }
    let dropout_ref_min_rms_dbfs = finite_or(
        p.dropout_ref_min_rms_dbfs,
        -35.0,
        "dropout_ref_min_rms_dbfs",
    )?;
    let dropout_diff_db = finite_or(p.dropout_diff_db, 18.0, "dropout_diff_db")?;
    if dropout_diff_db <= 0.0 {
        return Err("dropout_diff_db must be > 0".into());
    }
    let dropout_threshold_dbfs = p.dropout_threshold_dbfs;
    if let Some(v) = dropout_threshold_dbfs
        && !v.is_finite()
    {
        return Err("dropout_threshold_dbfs must be finite".into());
    }
    let offset_b_s = p.offset_b_s.unwrap_or(0.0);
    let th = ResolvedThresholds::from_input(p.thresholds.clone())?;
    let compact = p.compact.unwrap_or(false);
    let include_ob = p.include_octave_bands.unwrap_or(!compact);
    let include_sb = p.include_stereo_bands.unwrap_or(false);

    let path_b = p.path_b.trim().to_string();
    if path_b.is_empty() || !std::path::Path::new(&path_b).is_file() {
        return Err(format!("Audio file B not found: {}", p.path_b));
    }
    let path_a_opt = {
        let pa = p.path_a.trim().to_string();
        if pa.is_empty() {
            None
        } else if !std::path::Path::new(&pa).is_file() {
            return Err(format!("Audio file A not found: {pa}"));
        } else {
            Some(pa)
        }
    };
    if reference == "file" && path_a_opt.is_none() {
        return Err("path_a is required when reference='file' (omit path_a only with reference='group_median')".into());
    }

    let source = if let Some(specs) = &p.fragments {
        if specs.is_empty() {
            return Err("fragments was provided as an empty array; omit fragments for window_s grid or pass at least one fragment".into());
        }
        for spec in specs {
            match spec {
                FragmentInputSpec::Pair(v) if v.len() != 2 => {
                    return Err("Compact fragment pair must be [start, end] (2 numbers)".into());
                }
                FragmentInputSpec::Pair(v) if v.iter().any(|x| !x.is_finite()) => {
                    return Err("Fragment [start, end] values must be finite".into());
                }
                FragmentInputSpec::Named(n) if !n.start.is_finite() || !n.end.is_finite() => {
                    return Err("Fragment start/end must be finite".into());
                }
                _ => {}
            }
        }
        FragSource::Specs(specs.clone())
    } else if p.from_project_markers.unwrap_or(false) {
        let b = bridge.ok_or(
            "from_project_markers=true requires a connected REAPER bridge (marker.get_all). For offline comparison pass explicit fragments or window_s.",
        )?;
        let m_res = bridge_call(
            b,
            "marker.get_all",
            json!({"max_results": 5000}),
            None,
            false,
            20,
        )
        .await?;
        let pinfo = bridge_call(b, "project.get_info", json!({}), None, false, 20)
            .await
            .unwrap_or_else(|_| json!({}));
        let proj_len = pinfo["length"].as_f64().unwrap_or(0.0);
        let arr = m_res["markers"].as_array().cloned().unwrap_or_default();
        let mut entries: Vec<(bool, f64, Option<f64>, String)> = arr
            .iter()
            .map(|m| {
                let is_r = m["is_region"].as_bool().unwrap_or(false);
                let pos = m["position"]
                    .as_f64()
                    .or_else(|| m["start"].as_f64())
                    .unwrap_or(0.0);
                let rend = m["region_end"].as_f64().or_else(|| m["end"].as_f64());
                let nm = m["name"].as_str().unwrap_or("").to_string();
                (is_r, pos, rend, nm)
            })
            .collect();
        entries.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let has_regions = entries
            .iter()
            .any(|e| e.0 && e.2.is_some_and(|re| re > e.1));
        let mut named: Vec<FragmentInputNamed> = Vec::new();
        if has_regions {
            for (is_r, pos, rend, nm) in &entries {
                if !*is_r {
                    continue;
                }
                if let Some(re) = rend
                    && *re > *pos
                    && re - pos >= marker_min_duration_s
                {
                    named.push(FragmentInputNamed {
                        name: Some(if nm.trim().is_empty() {
                            format!("region_{}", named.len())
                        } else {
                            nm.clone()
                        }),
                        group: None,
                        start: *pos,
                        end: *re,
                        start_a: None,
                        end_a: None,
                        start_b: None,
                        end_b: None,
                    });
                }
            }
        } else {
            let points: Vec<&(bool, f64, Option<f64>, String)> =
                entries.iter().filter(|e| !e.0).collect();
            for (i, (_, pos, _, nm)) in points.iter().enumerate() {
                let end = points
                    .get(i + 1)
                    .map(|n| n.1)
                    .unwrap_or((*pos).max(proj_len))
                    .max(*pos);
                if end - pos >= marker_min_duration_s && end > *pos {
                    named.push(FragmentInputNamed {
                        name: Some(if nm.trim().is_empty() {
                            format!("marker_{i}")
                        } else {
                            nm.clone()
                        }),
                        group: None,
                        start: *pos,
                        end,
                        start_a: None,
                        end_a: None,
                        start_b: None,
                        end_b: None,
                    });
                }
            }
        }
        if named.is_empty() {
            return Err(format!(
                "No project markers/regions produced fragments with duration >= {marker_min_duration_s}s (markers returned: {})",
                entries.len()
            ));
        }
        FragSource::Named(named)
    } else if let Some(ws) = p.window_s {
        if !ws.is_finite() || ws <= 0.0 {
            return Err("window_s must be finite > 0".into());
        }
        let hop = p.hop_s.unwrap_or(ws);
        if !hop.is_finite() || hop <= 0.0 {
            return Err("hop_s must be finite > 0".into());
        }
        FragSource::Grid {
            window_s: ws,
            hop_s: hop,
        }
    } else if reference == "group_median" {
        FragSource::Grid {
            window_s: 5.0,
            hop_s: 5.0,
        }
    } else {
        return Err("Batch mode requires fragments, from_project_markers=true or window_s".into());
    };

    let cfg = BatchConfig {
        path_a: path_a_opt,
        path_b,
        normalize,
        resolution,
        reference,
        align_lag,
        max_lag_ms,
        env_window_ms,
        marker_min_duration_s,
        dropout_ref_min_rms_dbfs,
        dropout_diff_db,
        dropout_threshold_dbfs,
        offset_b_s,
        th,
        compact,
        include_ob,
        include_sb,
        start_time_a: p.start_time_a,
        end_time_a: p.end_time_a,
        start_time_b: p.start_time_b,
        end_time_b: p.end_time_b,
        output_plot_path: p.output_plot_path.filter(|s| !s.trim().is_empty()),
        output_spectrogram_plot_path: p
            .output_spectrogram_plot_path
            .filter(|s| !s.trim().is_empty()),
        output_report_json_path: p.output_report_json_path.filter(|s| !s.trim().is_empty()),
    };
    let _ = cfg.marker_min_duration_s;

    tokio::task::spawn_blocking(move || run_blocking(cfg, source))
        .await
        .map_err(|e| format!("compare_audio_files worker failed: {e}"))?
}

fn build_frag_windows(
    source: FragSource,
    dur_a: Option<f64>,
    dur_b: f64,
    offset_b_s: f64,
) -> Result<(Vec<FragWindow>, Vec<String>, usize), String> {
    let mut frags: Vec<FragWindow> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut skipped = 0usize;

    let mut push_one = |frags: &mut Vec<FragWindow>,
                        skipped: &mut usize,
                        idx: usize,
                        n: FragmentInputNamed|
     -> Result<(), String> {
        if !n.end.is_finite() || !n.start.is_finite() || n.end <= n.start || n.start < 0.0 {
            return Err(format!(
                "Fragment {idx} ({:?}) has invalid start/end: {}..{}",
                n.name, n.start, n.end
            ));
        }
        for (lbl, v) in [
            ("start_a", n.start_a),
            ("end_a", n.end_a),
            ("start_b", n.start_b),
            ("end_b", n.end_b),
        ] {
            if let Some(x) = v
                && (!x.is_finite() || x < 0.0)
            {
                return Err(format!("Fragment {idx} {lbl} must be finite >= 0"));
            }
        }
        let name = n
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("fragment_{idx}"));
        let group = n
            .group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| derive_group(&name));
        let a0_raw = n.start_a.unwrap_or(n.start);
        let a1_raw = n.end_a.unwrap_or(n.end);
        let b0_raw = n.start_b.unwrap_or(n.start + offset_b_s);
        let b1_raw = n.end_b.unwrap_or(n.end + offset_b_s);
        if a1_raw <= a0_raw || b1_raw <= b0_raw {
            return Err(format!(
                "Fragment '{name}' resolved to empty window (A {a0_raw}..{a1_raw}, B {b0_raw}..{b1_raw})"
            ));
        }
        let b0 = b0_raw.max(0.0).min(dur_b);
        let b1 = b1_raw.max(0.0).min(dur_b);
        let (a0, a1) = if let Some(da) = dur_a {
            (a0_raw.max(0.0).min(da), a1_raw.min(da).max(0.0))
        } else {
            (0.0, 0.0)
        };
        if b1 - b0 < 0.02 || (dur_a.is_some() && a1 - a0 < 0.02) {
            *skipped += 1;
            warnings.push(format!(
                "Fragment '{name}' (B {b0_raw:.2}..{b1_raw:.2}s) skipped: outside audio range or shorter than 0.02s after clamping"
            ));
            return Ok(());
        }
        frags.push(FragWindow {
            index: idx,
            name,
            group,
            a0,
            a1,
            b0,
            b1,
        });
        Ok(())
    };

    match source {
        FragSource::Specs(specs) => {
            for (idx, spec) in specs.into_iter().enumerate() {
                let named = match spec {
                    FragmentInputSpec::Named(n) => n,
                    FragmentInputSpec::Pair(v) => FragmentInputNamed {
                        name: None,
                        group: None,
                        start: v[0],
                        end: v[1],
                        start_a: None,
                        end_a: None,
                        start_b: None,
                        end_b: None,
                    },
                };
                push_one(&mut frags, &mut skipped, idx, named)?;
            }
        }
        FragSource::Named(named_list) => {
            for (idx, n) in named_list.into_iter().enumerate() {
                push_one(&mut frags, &mut skipped, idx, n)?;
            }
        }
        FragSource::Grid { .. } => {}
    }
    if frags.is_empty() {
        return Err(format!(
            "All candidate fragments were outside audio range or too short (skipped {skipped})"
        ));
    }
    Ok((frags, warnings, skipped))
}

fn clipping_json(a: Option<(usize, usize)>, b: (usize, usize)) -> Value {
    match a {
        Some((a0, a1)) => json!({
            "a_samples_ge_0dbfs": a0, "b_samples_ge_0dbfs": b.0,
            "a_samples_ge_minus0_01dbfs": a1, "b_samples_ge_minus0_01dbfs": b.1,
        }),
        None => json!({
            "a_samples_ge_0dbfs": Value::Null, "b_samples_ge_0dbfs": b.0,
            "a_samples_ge_minus0_01dbfs": Value::Null, "b_samples_ge_minus0_01dbfs": b.1,
        }),
    }
}

struct FragResult {
    index: usize,
    full: Value,
    compact_entry: Value,
    pass: bool,
    severity: i64,
    name: String,
    top_reason: String,
    plot_frag: crate::ab_plots::PlotFragment,
}

fn run_blocking(cfg: BatchConfig, source: FragSource) -> Result<Value, String> {
    let raw_a: Option<WavData> = match &cfg.path_a {
        Some(pa) if cfg.reference == "file" => Some(audio_dsp::read_audio_file(pa)?),
        _ => None,
    };
    let raw_b = audio_dsp::read_audio_file(&cfg.path_b)?;
    let dur_a_file = raw_a.as_ref().map(wav_dur);
    let dur_b_file = wav_dur(&raw_b);
    let offset_b_s = cfg.offset_b_s;

    let (frags, warnings, skipped) = match &source {
        FragSource::Grid { window_s, hop_s } => {
            let lo = cfg.start_time_b.unwrap_or(0.0).max(0.0).min(dur_b_file);
            let hi = cfg.end_time_b.unwrap_or(dur_b_file).max(lo).min(dur_b_file);
            let mut frags = Vec::new();
            push_grid_offset(
                &mut frags, lo, hi, *window_s, *hop_s, offset_b_s, dur_a_file,
            );
            if frags.is_empty() {
                return Err("window_s grid produced no fragments inside file B".into());
            }
            (frags, Vec::new(), 0)
        }
        _ => {
            // Explicit/markers built with offset relative to A timeline.
            build_frag_windows(source, dur_a_file, dur_b_file, offset_b_s)?
        }
    };

    let th = &cfg.th;
    let env_s = cfg.env_window_ms / 1000.0;
    let norm_for_pair = if cfg.reference == "group_median" {
        "none"
    } else {
        cfg.normalize.as_str()
    };

    let mut b_slices: Vec<WavData> = Vec::with_capacity(frags.len());
    let mut b_feats: Vec<SingleFeatures> = Vec::with_capacity(frags.len());
    let mut a_slices: Vec<WavData> = Vec::new();
    let mut a_feats: Vec<SingleFeatures> = Vec::new();

    for fw in &frags {
        let wb = audio_dsp::trim_wav(&raw_b, Some(fw.b0), Some(fw.b1))?;
        let fb = SingleFeatures::from_channels(&wb.channels, wb.sample_rate, &cfg.resolution)?;
        b_slices.push(wb);
        b_feats.push(fb);
        if let Some(raw_a) = &raw_a {
            let wa = audio_dsp::trim_wav(raw_a, Some(fw.a0), Some(fw.a1))?;
            let fa = SingleFeatures::from_channels(&wa.channels, wa.sample_rate, &cfg.resolution)?;
            a_slices.push(wa);
            a_feats.push(fa);
        }
    }

    let mut group_med: std::collections::HashMap<String, (SingleFeatures, Vec<f64>, usize)> =
        std::collections::HashMap::new();
    if cfg.reference == "group_median" {
        let mut by_group: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, fw) in frags.iter().enumerate() {
            by_group.entry(fw.group.clone()).or_default().push(i);
        }
        for (g, idxs) in by_group {
            let refs: Vec<&SingleFeatures> = idxs.iter().map(|&i| &b_feats[i]).collect();
            let med = median_features(&refs);
            let envs: Vec<Vec<f64>> = idxs
                .iter()
                .map(|&i| normalized_env64(&b_slices[i], env_s))
                .collect();
            let mut med_env = Vec::with_capacity(64);
            for k in 0..64 {
                let col: Vec<f64> = envs.iter().map(|e| e[k]).collect();
                med_env.push(median_of(&col));
            }
            group_med.insert(g, (med, med_env, idxs.len()));
        }
    }

    let mut results: Vec<FragResult> = Vec::with_capacity(frags.len());
    for (i, fw) in frags.iter().enumerate() {
        let wb = &b_slices[i];
        let fb = &b_feats[i];
        let gm_entry = group_med.get(&fw.group);

        let fa_ref: &SingleFeatures = if cfg.reference == "file" {
            &a_feats[i]
        } else {
            &gm_entry.as_ref().expect("group median precomputed").0
        };

        let offset_to_b = if cfg.reference == "file" {
            match norm_for_pair {
                "lufs" => fb.lufs_i - fa_ref.lufs_i,
                "power" => fb.rms_db - fa_ref.rms_db,
                _ => 0.0,
            }
        } else {
            0.0
        };
        let pm_full = pair_json_from_features(fa_ref, fb, offset_to_b, true, true);
        let rms_delta = r2(fb.rms_exact_db - fa_ref.rms_exact_db);
        let lufs_delta = r2(fb.lufs_i - fa_ref.lufs_i);

        let (
            lag_ms,
            lag_ncc,
            env_corr,
            wave_corr_l,
            wave_corr_r,
            lag_drift_ms,
            dropout,
            dropout_s,
            a_clip,
            b_clip,
        );
        if cfg.reference == "file" {
            let wa = &a_slices[i];
            let (l_ms, l_ncc) = if cfg.align_lag {
                match measure_lag_ms(wa, wb, cfg.max_lag_ms) {
                    Some((l, c)) => (Some(r2(l)), Some(r3(c))),
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            lag_ms = l_ms;
            lag_ncc = l_ncc;
            let lag_s = lag_ms.unwrap_or(0.0) / 1000.0;
            env_corr = envelope_overlap_corr(wa, wb, lag_s, env_s);
            let u0 = 0.0f64.max(-lag_s);
            let u1 = wav_dur(wa).min(wav_dur(wb) - lag_s);
            if u1 > u0 {
                let (cl, cr) = wave_corr_overlap(wa, wb, u0, u0 + lag_s, u1 - u0);
                wave_corr_l = Some(cl);
                wave_corr_r = Some(cr);
            } else {
                wave_corr_l = None;
                wave_corr_r = None;
            }
            lag_drift_ms = measure_lag_drift_ms(wa, wb, cfg.max_lag_ms).map(|x| x.0);
            let (dr, ds) = detect_dropouts(
                Some(wa),
                wb,
                None,
                cfg.dropout_ref_min_rms_dbfs,
                cfg.dropout_diff_db,
                cfg.dropout_threshold_dbfs,
            );
            dropout = dr;
            dropout_s = ds;
            a_clip = Some(clipping_counts(&wa.channels));
        } else {
            lag_ms = None;
            lag_ncc = None;
            wave_corr_l = None;
            wave_corr_r = None;
            lag_drift_ms = None;
            let gm = gm_entry.as_ref().unwrap();
            let env_f = normalized_env64(wb, env_s);
            env_corr = Some(r4(pearson(&env_f, &gm.1)));
            let (dr, ds) = detect_dropouts(
                None,
                wb,
                Some(fa_ref.rms_exact_db),
                cfg.dropout_ref_min_rms_dbfs,
                cfg.dropout_diff_db,
                cfg.dropout_threshold_dbfs,
            );
            dropout = dr;
            dropout_s = ds;
            a_clip = None;
        }
        b_clip = clipping_counts(&wb.channels);

        let (spec_cos_l, spec_cos_g) = spec_cosines(fa_ref, fb);
        let bsum = compute_band_summary(fa_ref, fb, offset_to_b);
        let worst_bands = bsum.worst_bands.clone();
        let max_band_abs = bsum.max_raw_abs;
        let worst_band_info = bsum.worst_raw;

        let (clicks_b_count, click_times) = detect_clicks(&wb.channels, wb.sample_rate);
        let clicks_a_count: Option<usize> = if cfg.reference == "file" {
            let wa = &a_slices[i];
            let (ca, _) = detect_clicks(&wa.channels, wa.sample_rate);
            Some(ca)
        } else {
            None
        };
        let clicks_count = clicks_b_count;

        let (res_db, res_rel_db, gain_fit_db, res_after_gain_db) = if let Some(wa) = a_slices.get(i)
        {
            let lag_s = lag_ms.unwrap_or(0.0) / 1000.0;
            let u0 = 0.0f64.max(-lag_s);
            let u1 = wav_dur(wa).min(wav_dur(wb) - lag_s);
            residual_metrics(wa, wb, u0, u0 + lag_s, (u1 - u0).max(0.0))
                .map(|(a, b, c, d)| (Some(a), Some(b), Some(c), Some(d)))
                .unwrap_or((None, None, None, None))
        } else {
            (None, None, None, None)
        };

        let mono_loss_delta = r2(fb.mono_loss_db - fa_ref.mono_loss_db);
        let crest_delta = fb.crest - fa_ref.crest;

        let mut flags: Vec<String> = Vec::new();
        let mut flags_tonal: Vec<String> = Vec::new();
        if !dropout.is_empty() {
            flags.push("dropout".into());
            flags_tonal.push("dropout".into());
        }
        if wave_corr_l.is_some_and(|c| c < -0.5) && wave_corr_r.is_some_and(|c| c < -0.5) {
            flags.push("polarity_flip".into());
            flags_tonal.push("polarity_flip".into());
        }
        if lag_drift_ms.is_some_and(|d| d.abs() > th.clock_drift_max_ms) {
            flags.push("clock_drift".into());
            flags_tonal.push("clock_drift".into());
        }
        if max_band_abs > th.band_raw_delta_db
            && let Some((hz, db)) = worst_band_info
        {
            flags.push(format!("band_delta:{}Hz{:+.1}dB", fmt_hz(hz), db));
        }
        if bsum.max_norm_abs > th.band_raw_delta_db
            && let Some((hz, ndb)) = bsum.worst_norm
        {
            flags_tonal.push(format!("band_delta_norm:{}Hz{:+.1}dB", fmt_hz(hz), ndb));
        }
        if rms_delta.abs() > th.rms_delta_db {
            flags.push("rms_delta".into());
        }
        if env_corr.is_some_and(|c| c < th.env_corr_min) {
            flags.push("env_corr".into());
            flags_tonal.push("env_corr".into());
        }
        if spec_cos_l < th.spec_cos_min {
            flags.push("spec_cos".into());
            flags_tonal.push("spec_cos".into());
        }
        if th.min_lr_corr.is_some_and(|m| fb.lr_corr_min < m) {
            flags.push("phase_issue".into());
            flags_tonal.push("phase_issue".into());
        }
        if th.clicks_max.is_some_and(|m| clicks_count > m) {
            flags.push("clicks".into());
            flags_tonal.push("clicks".into());
        }
        if th.crest_drop_db.is_some_and(|d| crest_delta < -d) {
            flags.push("dynamics_squashed".into());
            flags_tonal.push("dynamics_squashed".into());
        }
        let pass = flags.is_empty();
        let pass_tonal = flags_tonal.is_empty();
        let top_reason = flags.first().cloned().unwrap_or_default();
        let sig = FragSignals {
            pass,
            rms_delta,
            lufs_delta,
            max_band_abs,
            worst_band: worst_band_info,
            env_corr,
            spec_cos_linear: spec_cos_l,
            dropout: &dropout,
            dropout_s,
            clicks_count,
            clicks_a_count,
            click_times: &click_times,
            lag_ms,
            lag_drift_ms,
            wave_corr_l,
            wave_corr_r,
            lr_corr_min: fb.lr_corr_min,
            mono_loss_delta_db: mono_loss_delta,
            crest_delta,
            b_clip_near_zero: b_clip.1,
            b_true_peak: fb.true_peak,
        };
        let severity = compute_severity(pass, &sig, th);
        let hints = build_hints(&sig, th);

        let (rep_start, rep_end, win_a_json) = if cfg.reference == "file" {
            (
                r3(fw.a0),
                r3(fw.a1),
                json!({"start": r3(fw.a0), "end": r3(fw.a1), "duration_s": r3(fw.a1 - fw.a0)}),
            )
        } else {
            (r3(fw.b0), r3(fw.b1), Value::Null)
        };

        let mut full = pm_full;
        if let Some(obj) = full.as_object_mut() {
            obj.insert("ok".into(), json!(true));
            obj.insert("index".into(), json!(fw.index));
            obj.insert("name".into(), json!(fw.name));
            obj.insert("group".into(), json!(fw.group));
            obj.insert("start".into(), json!(rep_start));
            obj.insert("end".into(), json!(rep_end));
            obj.insert("duration_s".into(), json!(r3(rep_end - rep_start)));
            obj.insert("window_a".into(), win_a_json);
            obj.insert(
                "window_b".into(),
                json!({"start": r3(fw.b0), "end": r3(fw.b1), "duration_s": r3(fw.b1 - fw.b0)}),
            );
            obj.insert("rms_delta_db".into(), json!(rms_delta));
            obj.insert("lufs_delta_db".into(), json!(lufs_delta));
            obj.insert("perceptual_zone_note".into(), json!("5 perceptual zones (sub 20-120, low_mid 120-400, mid 400-2000, presence 2000-5000, air 5000-20000 Hz). raw_delta_db is un-normalized; delta_db applies normalize."));
            obj.insert("lag_ms".into(), json!(lag_ms));
            obj.insert("lag_ncc".into(), json!(lag_ncc));
            obj.insert("lag_drift_ms".into(), json!(lag_drift_ms));
            obj.insert("env_corr".into(), json!(env_corr));
            obj.insert("spec_cos_linear".into(), json!(spec_cos_l));
            obj.insert("spec_cos_log".into(), json!(spec_cos_g));
            obj.insert("wave_corr_l".into(), json!(wave_corr_l));
            obj.insert("wave_corr_r".into(), json!(wave_corr_r));
            obj.insert("clipping".into(), clipping_json(a_clip, b_clip));
            obj.insert(
                "dc_offset".into(),
                json!({"a": r6(fa_ref.dc_offset), "b": r6(fb.dc_offset)}),
            );
            obj.insert(
                "lr_correlation".into(),
                json!({"a": r3(fa_ref.lr_corr), "b": r3(fb.lr_corr)}),
            );
            obj.insert(
                "lr_corr_min".into(),
                json!({"a": r3(fa_ref.lr_corr_min), "b": r3(fb.lr_corr_min)}),
            );
            obj.insert("mono_loss_db".into(), json!({"a": r2(fa_ref.mono_loss_db), "b": r2(fb.mono_loss_db), "delta_db": mono_loss_delta}));
            obj.insert("dropout_seconds".into(), Value::Array(dropout.clone()));
            obj.insert("dropout_total_seconds".into(), json!(dropout_s));
            obj.insert("clicks_count".into(), json!(clicks_count));
            obj.insert("clicks_b_count".into(), json!(clicks_b_count));
            obj.insert("clicks_a_count".into(), json!(clicks_a_count));
            obj.insert("click_times_s".into(), json!(click_times));
            obj.insert("rms_residual_db".into(), json!(res_db));
            obj.insert("rms_residual_rel_db".into(), json!(res_rel_db));
            obj.insert("gain_fit_db".into(), json!(gain_fit_db));
            obj.insert(
                "rms_residual_after_gain_db".into(),
                json!(res_after_gain_db),
            );
            obj.insert("worst_bands".into(), worst_bands.clone());
            obj.insert("pass".into(), json!(pass));
            obj.insert("flags".into(), json!(flags));
            obj.insert("pass_tonal".into(), json!(pass_tonal));
            obj.insert("flags_tonal".into(), json!(flags_tonal));
            obj.insert("severity".into(), json!(severity));
            obj.insert("hints".into(), json!(hints));
            if let Some(gm) = gm_entry {
                obj.insert("reference_group_size".into(), json!(gm.2));
            }
            obj.insert("stereo_band_profile".into(), json!(STEREO_PROFILE_NOTE));
        }

        let compact_entry = json!({
            "index": fw.index, "name": fw.name, "start": rep_start, "end": rep_end,
            "duration_s": r3(rep_end - rep_start),
            "rms_delta_db": rms_delta, "lufs_delta_db": lufs_delta,
            "loudness_and_dynamics": full["loudness_and_dynamics"],
            "perceptual_zones": full["perceptual_zones"],
            "worst_bands": worst_bands,
            "env_corr": env_corr, "spec_cos_linear": spec_cos_l, "spec_cos_log": spec_cos_g,
            "lag_ms": lag_ms, "lag_drift_ms": lag_drift_ms,
            "dropout_seconds": dropout, "clicks_count": clicks_count,
            "clicks_a_count": clicks_a_count, "clicks_b_count": clicks_b_count,
            "rms_residual_db": res_db, "rms_residual_rel_db": res_rel_db,
            "pass": pass, "flags": flags,
            "pass_tonal": pass_tonal, "flags_tonal": flags_tonal,
            "severity": severity, "hints": hints,
        });

        let frag_dur = (fw.b1 - fw.b0).max(1e-6);
        let plot_frag = crate::ab_plots::PlotFragment {
            start_frac: 0.0,
            end_frac: 0.0,
            name: fw.name.clone(),
            flagged: !pass,
            clicks_flagged: flags.contains(&"clicks".to_string()),
            rms_delta_db: rms_delta,
            dropout_fracs: dropout
                .iter()
                .map(|d| (d["t"].as_f64().unwrap_or(0.0) / frag_dur).clamp(0.0, 1.0))
                .collect(),
            click_fracs: click_times
                .iter()
                .map(|t| (t / frag_dur).clamp(0.0, 1.0))
                .collect(),
        };

        let mut compact_entry = compact_entry;
        if let Some(obj) = compact_entry.as_object_mut() {
            if cfg.include_ob {
                obj.insert("octave_bands".into(), full["octave_bands"].clone());
            }
            if cfg.include_sb {
                obj.insert("stereo_bands".into(), full["stereo_bands"].clone());
            }
        }
        results.push(FragResult {
            index: fw.index,
            full,
            compact_entry,
            pass,
            severity,
            name: fw.name.clone(),
            top_reason,
            plot_frag,
        });
    }

    // Global window metrics.
    let a_g_start = cfg
        .start_time_a
        .unwrap_or(0.0)
        .max(0.0)
        .min(dur_a_file.unwrap_or(0.0));
    let a_g_end = cfg
        .end_time_a
        .unwrap_or(dur_a_file.unwrap_or(0.0))
        .min(dur_a_file.unwrap_or(0.0));
    let b_g_start = cfg.start_time_b.unwrap_or(0.0).max(0.0).min(dur_b_file);
    let b_g_end = cfg.end_time_b.unwrap_or(dur_b_file).min(dur_b_file);

    let wb_g = audio_dsp::trim_wav(&raw_b, Some(b_g_start), Some(b_g_end))?;
    let fb_g = SingleFeatures::from_channels(&wb_g.channels, wb_g.sample_rate, &cfg.resolution)?;

    let (wa_g_opt, fa_g) = if let Some(raw_a) = &raw_a {
        let a_end_c = a_g_end
            .max(a_g_start + 0.01)
            .min(dur_a_file.unwrap_or(a_g_end));
        let wa_g = audio_dsp::trim_wav(raw_a, Some(a_g_start), Some(a_end_c))?;
        let fa_g =
            SingleFeatures::from_channels(&wa_g.channels, wa_g.sample_rate, &cfg.resolution)?;
        (Some(wa_g), fa_g)
    } else {
        let all_refs: Vec<&SingleFeatures> = b_feats.iter().collect();
        (None, median_features(&all_refs))
    };

    let offset_to_b_g = if cfg.reference == "file" {
        match norm_for_pair {
            "lufs" => fb_g.lufs_i - fa_g.lufs_i,
            "power" => fb_g.rms_db - fa_g.rms_db,
            _ => 0.0,
        }
    } else {
        0.0
    };
    let pm_g = pair_json_from_features(&fa_g, &fb_g, offset_to_b_g, cfg.include_sb, true);
    let mut global_lag_ms = None;
    let mut global_lag_ncc = None;
    if let Some(wa_g) = &wa_g_opt
        && let Some((l, ncc)) = measure_global_lag_ms(wa_g, &wb_g, cfg.max_lag_ms)
    {
        global_lag_ms = Some(r2(l));
        global_lag_ncc = Some(r3(ncc));
    }
    let (g_env_corr, g_wave_l, g_wave_r) = if let Some(wa_g) = &wa_g_opt {
        let lag_s = global_lag_ms.unwrap_or(0.0) / 1000.0;
        let ec = envelope_overlap_corr(wa_g, &wb_g, 0.0, env_s);
        let u0 = 0.0f64.max(-lag_s);
        let u1 = wav_dur(wa_g).min(wav_dur(&wb_g) - lag_s);
        if u1 > u0 {
            let (cl, cr) = wave_corr_overlap(wa_g, &wb_g, u0, u0 + lag_s, u1 - u0);
            (ec, Some(cl), Some(cr))
        } else {
            (ec, None, None)
        }
    } else {
        (None, None, None)
    };
    let (g_spec_l, g_spec_g) = spec_cosines(&fa_g, &fb_g);
    let g_worst_bands = compute_band_summary(&fa_g, &fb_g, offset_to_b_g).worst_bands;
    let g_clip_b = clipping_counts(&wb_g.channels);
    let g_clip_a = wa_g_opt.as_ref().map(|w| clipping_counts(&w.channels));

    let mut global_block = json!({
        "loudness_and_dynamics": pm_g["loudness_and_dynamics"],
        "perceptual_zones": pm_g["perceptual_zones"],
        "stereo_overall": pm_g["stereo_overall"],
        "worst_bands": g_worst_bands,
        "rms_delta_db": r2(fb_g.rms_exact_db - fa_g.rms_exact_db),
        "env_corr": g_env_corr,
        "spec_cos_linear": g_spec_l,
        "spec_cos_log": g_spec_g,
        "wave_corr_l": g_wave_l,
        "wave_corr_r": g_wave_r,
        "global_lag_ms": global_lag_ms,
        "global_lag_ncc": global_lag_ncc,
        "clipping": clipping_json(g_clip_a, g_clip_b),
    });
    if let Some(obj) = global_block.as_object_mut() {
        if cfg.include_sb {
            obj.insert("stereo_bands".into(), pm_g["stereo_bands"].clone());
        }
        if cfg.include_ob || !cfg.compact {
            obj.insert("octave_bands".into(), pm_g["octave_bands"].clone());
        }
    }

    let fragments_passed = results.iter().filter(|r| r.pass).count();
    let fragments_flagged_names: Vec<Value> = results
        .iter()
        .filter(|r| !r.pass)
        .map(|r| json!(r.name))
        .collect();
    let mut ranked: Vec<&FragResult> = results.iter().filter(|r| !r.pass).collect();
    ranked.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.name.cmp(&b.name)));
    let flagged_ranked: Vec<Value> = ranked
        .iter()
        .map(|r| {
            json!({"index": r.index, "name": r.name, "severity": r.severity, "top_reason": r.top_reason})
        })
        .collect();

    let response_fragments: Vec<Value> = if cfg.compact {
        results.iter().map(|r| r.compact_entry.clone()).collect()
    } else {
        results
            .iter()
            .map(|r| {
                let mut v = r.full.clone();
                if let Some(obj) = v.as_object_mut() {
                    if !cfg.include_ob {
                        obj.remove("octave_bands");
                    }
                    if !cfg.include_sb {
                        obj.remove("stereo_bands");
                    }
                }
                v
            })
            .collect()
    };

    let thresholds_used = json!({
        "rms_delta_db": th.rms_delta_db,
        "band_raw_delta_db": th.band_raw_delta_db,
        "env_corr_min": th.env_corr_min,
        "spec_cos_min": th.spec_cos_min,
        "clock_drift_max_ms": th.clock_drift_max_ms,
        "min_lr_corr": th.min_lr_corr,
        "clicks_max": th.clicks_max,
        "crest_drop_db": th.crest_drop_db,
    });

    let mut response = json!({
        "ok": true,
        "engine": "rust_native_dsp",
        "mode": "batch_fragments",
        "reference": cfg.reference,
        "path_a": if cfg.reference == "file" { json!(cfg.path_a) } else { Value::Null },
        "path_b": cfg.path_b,
        "sr_a": raw_a.as_ref().map(|w| w.sample_rate),
        "sr_b": raw_b.sample_rate,
        "normalize": cfg.normalize,
        "resolution": cfg.resolution,
        "align_lag": cfg.align_lag,
        "offset_b_s": offset_b_s,
        "env_window_ms": cfg.env_window_ms,
        "dropout_params": {
            "ref_min_rms_dbfs": cfg.dropout_ref_min_rms_dbfs,
            "diff_db": cfg.dropout_diff_db,
            "abs_threshold_dbfs": cfg.dropout_threshold_dbfs,
        },
        "thresholds_used": thresholds_used,
        "pass_rule": "pass == flags.is_empty() (strict raw-delta pass for port verification). pass_tonal == flags_tonal.is_empty() excludes raw rms_delta and uses NORMALIZED band delta_db (band_delta_norm:<hz>Hz<dB> at band_raw_delta_db threshold, respecting normalize='lufs'|'power'|'none') alongside env_corr, spec_cos, dropout, polarity_flip, clock_drift and optional phase_issue/clicks/dynamics_squashed. Band flags and worst_bands only consider relevant bands within 40 dB of fragment RMS and >=0.05% power share. hints are emitted only on pass=false fragments (empty on pass=true). Raw clicks_count == clicks_b_count (clicks_a_count reported for comparison). rms_residual_db = RMS(B - A) on overlap, rms_residual_rel_db = residual dB minus B RMS dB (negative = quieter than B), gain_fit_db/rms_residual_after_gain_db after best scalar gain fit.",
        "wave_corr_note": WAVE_CORR_NOTE,
        "global_lag_ms": global_lag_ms,
        "summary": {
            "fragments_total": results.len(),
            "fragments_passed": fragments_passed,
            "fragments_flagged": fragments_flagged_names,
            "flagged_sections_ranked": flagged_ranked,
            "global": global_block,
        },
        "fragments": response_fragments,
        "skipped_fragments_count": skipped,
        "warnings": warnings,
    });
    if cfg.reference == "group_median" {
        response["group_median_note"] = json!(GROUP_MEDIAN_NOTE);
    }

    // Plots & full JSON report on disk.
    let a_span_base = a_g_start;
    let a_span_dur = wa_g_opt.as_ref().map(wav_dur).unwrap_or(1.0).max(1e-6);
    let b_span_base = b_g_start;
    let b_span_dur = wav_dur(&wb_g).max(1e-6);

    let plot_frags: Vec<crate::ab_plots::PlotFragment> = results
        .iter()
        .zip(frags.iter())
        .map(|(r, fw)| {
            let mut pf = r.plot_frag.clone();
            let (s_frac, e_frac) = if cfg.reference == "file" {
                (
                    ((fw.a0 - a_span_base) / a_span_dur).clamp(0.0, 1.0),
                    ((fw.a1 - a_span_base) / a_span_dur).clamp(0.0, 1.0),
                )
            } else {
                (
                    ((fw.b0 - b_span_base) / b_span_dur).clamp(0.0, 1.0),
                    ((fw.b1 - b_span_base) / b_span_dur).clamp(0.0, 1.0),
                )
            };
            let span = (e_frac - s_frac).max(0.0);
            pf.start_frac = s_frac;
            pf.end_frac = e_frac;
            pf.dropout_fracs = pf.dropout_fracs.iter().map(|f| s_frac + f * span).collect();
            pf.click_fracs = pf.click_fracs.iter().map(|f| s_frac + f * span).collect();
            pf
        })
        .collect();

    if let Some(op) = &cfg.output_plot_path {
        let info = crate::ab_plots::render_overview_png(
            wa_g_opt.as_ref(),
            &wb_g,
            pm_g["octave_bands"]
                .as_array()
                .map(|v| v.as_slice())
                .unwrap_or(&[]),
            &plot_frags,
            th.rms_delta_db,
            op,
        )?;
        response["output_plot_path"] = json!(op);
        response["overview_plot"] = info;
    }
    if let Some(sp) = &cfg.output_spectrogram_plot_path {
        let info =
            crate::ab_plots::render_spectrograms_png(wa_g_opt.as_ref(), &wb_g, &plot_frags, sp)?;
        response["output_spectrogram_plot_path"] = json!(sp);
        response["spectrogram_plot"] = info;
    }

    if let Some(rp) = &cfg.output_report_json_path {
        let mut full_report = response.clone();
        full_report["fragments"] = Value::Array(results.iter().map(|r| r.full.clone()).collect());
        if let Some(obj) = full_report.as_object_mut() {
            obj.insert("compact_response_saved_full_report_to".into(), json!(rp));
        }
        if let Some(parent) = std::path::Path::new(rp).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create report folder: {e}"))?;
        }
        let bytes = serde_json::to_vec_pretty(&full_report)
            .map_err(|e| format!("Cannot serialize full report: {e}"))?;
        std::fs::write(rp, bytes)
            .map_err(|e| format!("Cannot write full report JSON {rp}: {e}"))?;
        response["output_report_json_path"] = json!(rp);
    }

    Ok(response)
}

fn push_grid_offset(
    frags: &mut Vec<FragWindow>,
    lo: f64,
    hi: f64,
    window_s: f64,
    hop_s: f64,
    offset_b_s: f64,
    dur_a: Option<f64>,
) {
    let mut t = lo.max(0.0);
    let hi = hi.max(t);
    let mut idx = 0usize;
    while t < hi - 1e-6 {
        let e = (t + window_s).min(hi);
        if e - t < (0.2 * window_s).max(0.05) {
            break;
        }
        let b0 = t;
        let b1 = e;
        let a0 = t - offset_b_s;
        let a1 = e - offset_b_s;
        if let Some(da) = dur_a {
            let a0c = a0.max(0.0).min(da);
            let a1c = a1.max(0.0).min(da);
            if a1c - a0c < 0.02 || b1 - b0 < 0.02 {
                t += hop_s;
                continue;
            }
            let name = format!("win_{idx}");
            frags.push(FragWindow {
                index: idx,
                name,
                group: "grid".to_string(),
                a0: a0c,
                a1: a1c,
                b0,
                b1,
            });
        } else {
            let name = format!("win_{idx}");
            frags.push(FragWindow {
                index: idx,
                name,
                group: "grid".to_string(),
                a0: 0.0,
                a1: 0.0,
                b0,
                b1,
            });
        }
        idx += 1;
        t += hop_s;
        if frags.len() > 2000 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis_tools::{
        CompareAudioFilesParams, FragmentInputSpec, compare_audio_files_with_bridge,
    };
    use std::f64::consts::PI;

    fn write_f32_wav(path: &std::path::Path, sr: u32, l: &[f32], r: &[f32]) {
        let n = l.len();
        let mut data = Vec::with_capacity(n * 8);
        for i in 0..n {
            data.extend_from_slice(&l[i].to_le_bytes());
            data.extend_from_slice(&r[i].to_le_bytes());
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x03\x00\x02\x00");
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 8).to_le_bytes());
        wav.extend_from_slice(b"\x08\x00\x20\x00data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    struct Lcg(u64);
    impl Lcg {
        fn next_f64(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (((self.0 >> 11) & ((1u64 << 53) - 1)) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        }
    }

    fn music_like(t: f64, rng: &mut Lcg) -> f64 {
        let env = 0.65 + 0.25 * (2.0 * PI * 2.3 * t).sin() + 0.1 * (2.0 * PI * 0.7 * t).cos();
        let tone = 0.12 * (2.0 * PI * 110.0 * t).sin()
            + 0.09 * (2.0 * PI * 330.0 * t).sin()
            + 0.06 * (2.0 * PI * 1200.0 * t).sin();
        (tone + 0.05 * rng.next_f64()) * env
    }

    #[test]
    fn fft_cross_correlation_finds_positive_delay_of_b() {
        let mut rng = Lcg(42);
        let sr = 8000u32;
        let n = sr as usize * 4;
        let d = (0.08 * sr as f64).round() as usize; // 80 ms
        let base: Vec<f64> = (0..n).map(|_| rng.next_f64()).collect();
        let mut a = vec![0.0f64; n];
        let mut b = vec![0.0f64; n];
        // B is A delayed by d samples: b[j] = a[j - d]
        a[..(n - d)].copy_from_slice(&base[..(n - d)]);
        b[d..].copy_from_slice(&base[..(n - d)]);
        let (lag_ms, ncc) = best_lag_ncc(&a, &b, sr, 500.0).unwrap();
        assert!(
            (lag_ms - 80.0).abs() < 1.0,
            "expected ~+80 ms lag for delayed B, got {lag_ms} (ncc={ncc})"
        );
        assert!(ncc > 0.95, "expected high NCC, got {ncc}");
    }

    #[test]
    fn derive_group_strips_trailing_digits_and_separators() {
        assert_eq!(derive_group("ch1"), "ch");
        assert_eq!(derive_group("chorus_02"), "chorus");
        assert_eq!(derive_group("verse 3"), "verse");
        assert_eq!(derive_group("intro"), "intro");
    }

    fn base_batch_params(pa: &str, pb: &str) -> CompareAudioFilesParams {
        CompareAudioFilesParams {
            path_a: pa.to_string(),
            path_b: pb.to_string(),
            normalize: Some("none".into()),
            resolution: Some("1/3".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn batch_pair_flags_dropouts_bands_compact_and_full_report() {
        let dir = tempfile::tempdir().unwrap();
        let pa = dir.path().join("a.wav");
        let pb = dir.path().join("b.wav");
        let sr = 32_000u32;
        let n = (sr as f64 * 12.0) as usize;
        let mut rng_a = Lcg(7);
        let mut rng_b = Lcg(7);
        let mut la = vec![0.0f32; n];
        let mut ra = vec![0.0f32; n];
        let mut lb = vec![0.0f32; n];
        let mut rb = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let va = music_like(t, &mut rng_a);
            let mut vb = music_like(t, &mut rng_b);
            if (4.0..8.0).contains(&t) {
                vb += 0.22 * (2.0 * PI * 400.0 * t).sin();
            }
            if (9.5..10.6).contains(&t) {
                vb *= 0.0005;
            }
            la[i] = va as f32;
            ra[i] = (va * 0.95) as f32;
            lb[i] = vb as f32;
            rb[i] = (vb * 0.95) as f32;
        }
        write_f32_wav(&pa, sr, &la, &ra);
        write_f32_wav(&pb, sr, &lb, &rb);

        let mut p = base_batch_params(pa.to_str().unwrap(), pb.to_str().unwrap());
        p.fragments = Some(vec![
            FragmentInputSpec::Pair(vec![0.0, 4.0]),
            FragmentInputSpec::Named(crate::analysis_tools::FragmentInputNamed {
                name: Some("ch1".into()),
                group: None,
                start: 4.0,
                end: 8.0,
                start_a: None,
                end_a: None,
                start_b: None,
                end_b: None,
            }),
            FragmentInputSpec::Pair(vec![8.0, 12.0]),
        ]);
        let full_png = dir.path().join("out/plot.png");
        let spec_png = dir.path().join("out/spec.png");
        let report_json = dir.path().join("out/full.json");
        p.output_plot_path = Some(full_png.to_string_lossy().into_owned());
        p.output_spectrogram_plot_path = Some(spec_png.to_string_lossy().into_owned());
        p.output_report_json_path = Some(report_json.to_string_lossy().into_owned());

        let res = compare_audio_files_with_bridge(None, p).await.unwrap();
        assert_eq!(res["mode"], "batch_fragments");
        assert_eq!(res["sr_a"], sr);
        assert_eq!(res["sr_b"], sr);
        let fr = res["fragments"].as_array().unwrap();
        assert_eq!(fr.len(), 3);
        assert_eq!(fr[0]["pass"], true, "clean fragment should pass: {}", fr[0]);
        assert_eq!(fr[0]["flags"].as_array().unwrap().len(), 0);
        assert!(fr[0].get("octave_bands").is_some());
        assert!(fr[0]["stereo_overall"].is_object());
        assert_eq!(
            fr[0].get("stereo_bands"),
            None,
            "stereo_bands off by default per fragment"
        );

        assert_eq!(fr[1]["pass"], false);
        let flags1: Vec<&str> = fr[1]["flags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            flags1.iter().any(|f| f.starts_with("band_delta:")),
            "expected band_delta flag: {flags1:?}"
        );
        assert!(!fr[1]["hints"].as_array().unwrap().is_empty());
        assert_eq!(fr[1]["name"], "ch1");
        assert_eq!(fr[1]["group"], "ch");

        assert_eq!(fr[2]["pass"], false);
        assert!(
            fr[2]["flags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "dropout"),
            "expected dropout flag: {}",
            fr[2]
        );
        let drops = fr[2]["dropout_seconds"].as_array().unwrap();
        assert!(
            !drops.is_empty(),
            "dropout_seconds must be non-empty: {}",
            fr[2]
        );
        assert!(
            drops[0]["t"].as_f64().unwrap() >= 0.75 && drops[0]["t"].as_f64().unwrap() < 2.0,
            "dropout t is offset inside fragment: {drops:?}"
        );

        for f in fr {
            assert_eq!(
                f["pass"].as_bool().unwrap(),
                f["flags"].as_array().unwrap().is_empty()
            );
        }
        let summary = &res["summary"];
        assert_eq!(summary["fragments_total"], 3);
        assert_eq!(summary["fragments_passed"], 1);
        assert_eq!(summary["fragments_flagged"].as_array().unwrap().len(), 2);
        let ranked = summary["flagged_sections_ranked"].as_array().unwrap();
        assert_eq!(ranked.len(), 2);
        assert!(ranked[0]["severity"].as_i64().unwrap() >= ranked[1]["severity"].as_i64().unwrap());
        assert!(ranked[0]["top_reason"].as_str().is_some());
        assert!(
            res["global_lag_ms"].as_f64().unwrap().abs() < 2.0,
            "global lag should be ~0: {}",
            res["global_lag_ms"]
        );

        for png in [&full_png, &spec_png] {
            let bytes = std::fs::read(png).unwrap();
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
            let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            assert_eq!(w, if png == &full_png { 1600 } else { 1580 });
        }

        // Compact response omits octave_bands, while disk report keeps full arrays.
        let mut pc = base_batch_params(pa.to_str().unwrap(), pb.to_str().unwrap());
        pc.fragments = Some(vec![FragmentInputSpec::Pair(vec![0.0, 4.0])]);
        pc.compact = Some(true);
        pc.output_report_json_path = Some(report_json.to_string_lossy().into_owned());
        let rc = compare_audio_files_with_bridge(None, pc).await.unwrap();
        assert!(rc["fragments"][0].get("octave_bands").is_none());
        assert!(rc["fragments"][0].get("loudness_and_dynamics").is_some());
        assert!(rc["fragments"][0].get("perceptual_zones").is_some());
        assert!(rc["fragments"][0].get("worst_bands").is_some());
        let disk_report: Value =
            serde_json::from_slice(&std::fs::read(&report_json).unwrap()).unwrap();
        assert!(
            disk_report["fragments"][0]["octave_bands"]
                .as_array()
                .unwrap()
                .len()
                >= 20
        );
        assert!(
            disk_report["fragments"][0]["stereo_bands"]
                .as_array()
                .unwrap()
                .len()
                == 8
        );
    }

    #[tokio::test]
    async fn batch_lag_alignment_true_finds_b_delay_and_clipping() {
        let dir = tempfile::tempdir().unwrap();
        let pa = dir.path().join("a.wav");
        let pb = dir.path().join("b.wav");
        let sr = 32_000u32;
        let n = (sr as f64 * 8.0) as usize;
        let delay = (0.06 * sr as f64).round() as usize; // 60 ms B delay
        let mut rng = Lcg(99);
        let src: Vec<f32> = (0..n)
            .map(|i| music_like(i as f64 / sr as f64, &mut rng) as f32)
            .collect();
        let mut la = vec![0.0f32; n];
        let mut lb = vec![0.0f32; n];
        for i in 0..n {
            la[i] = src[i];
            lb[i] = if i >= delay { src[i - delay] } else { 0.0 };
        }
        // Push B into hard clipping in second half (float WAV preserves >1.0).
        for v in &mut lb[sr as usize * 5..sr as usize * 6] {
            *v *= 25.0;
        }
        write_f32_wav(&pa, sr, &la, &la);
        write_f32_wav(&pb, sr, &lb, &lb);

        let mut p = base_batch_params(pa.to_str().unwrap(), pb.to_str().unwrap());
        p.align_lag = Some(true);
        p.fragments = Some(vec![
            FragmentInputSpec::Pair(vec![0.0, 4.0]),
            FragmentInputSpec::Pair(vec![4.0, 8.0]),
        ]);
        let res = compare_audio_files_with_bridge(None, p).await.unwrap();
        let fr = res["fragments"].as_array().unwrap();
        let lag0 = fr[0]["lag_ms"].as_f64().unwrap();
        assert!(
            (lag0 - 60.0).abs() < 3.0,
            "expected lag ~60 ms for B delayed by 60 ms, got {lag0}"
        );
        let glag = res["global_lag_ms"].as_f64().unwrap();
        assert!(
            (glag - 60.0).abs() < 3.0,
            "expected global lag ~60 ms, got {glag}"
        );
        assert!(fr[1]["clipping"]["b_samples_ge_0dbfs"].as_u64().unwrap() > 0);
        assert_eq!(fr[1]["clipping"]["a_samples_ge_0dbfs"], 0);
        assert!(fr[0]["wave_corr_l"].as_f64().is_some());
    }

    #[tokio::test]
    async fn group_median_without_path_a_flags_odd_section() {
        let dir = tempfile::tempdir().unwrap();
        let pb = dir.path().join("b.wav");
        let sr = 32_000u32;
        let n = (sr as f64 * 12.0) as usize;
        let mut rng1 = Lcg(123);
        let mut rng2 = Lcg(123);
        let mut rng3 = Lcg(123);
        let mut l = vec![0.0f32; n];
        let mut r = vec![0.0f32; n];
        for i in 0..n {
            let t_local = (i % (sr as usize * 4)) as f64 / sr as f64;
            let sec = i / (sr as usize * 4);
            let v = match sec {
                0 => music_like(t_local, &mut rng1),
                1 => music_like(t_local, &mut rng2),
                _ => {
                    let base = music_like(t_local, &mut rng3);
                    base * 0.35 + 0.25 * (2.0 * PI * 700.0 * t_local).sin()
                }
            };
            l[i] = v as f32;
            r[i] = (v * 0.98) as f32;
        }
        write_f32_wav(&pb, sr, &l, &r);

        let mut p = base_batch_params("", pb.to_str().unwrap());
        p.reference = Some("group_median".into());
        p.fragments = Some(vec![
            FragmentInputSpec::Named(crate::analysis_tools::FragmentInputNamed {
                name: Some("ch1".into()),
                group: None,
                start: 0.0,
                end: 4.0,
                start_a: None,
                end_a: None,
                start_b: None,
                end_b: None,
            }),
            FragmentInputSpec::Named(crate::analysis_tools::FragmentInputNamed {
                name: Some("ch2".into()),
                group: None,
                start: 4.0,
                end: 8.0,
                start_a: None,
                end_a: None,
                start_b: None,
                end_b: None,
            }),
            FragmentInputSpec::Named(crate::analysis_tools::FragmentInputNamed {
                name: Some("ch3".into()),
                group: None,
                start: 8.0,
                end: 12.0,
                start_a: None,
                end_a: None,
                start_b: None,
                end_b: None,
            }),
        ]);
        let res = compare_audio_files_with_bridge(None, p).await.unwrap();
        let fr = res["fragments"].as_array().unwrap();
        assert_eq!(fr.len(), 3);
        for f in fr {
            assert_eq!(f["group"], "ch");
            assert_eq!(f["reference_group_size"], 3);
        }
        assert_eq!(fr[0]["pass"], true, "inlier ch1 should pass: {}", fr[0]);
        assert_eq!(fr[1]["pass"], true, "inlier ch2 should pass: {}", fr[1]);
        assert_eq!(
            fr[2]["pass"], false,
            "odd section ch3 should fail: {}",
            fr[2]
        );
        assert!(res["path_a"].is_null());
    }

    #[tokio::test]
    async fn grid_different_sample_rates_and_window_overrides_work() {
        let dir = tempfile::tempdir().unwrap();
        let pa = dir.path().join("a44.wav");
        let pb = dir.path().join("b48.wav");
        let sr_a = 44_100u32;
        let sr_b = 48_000u32;
        let dur = 10.0;
        let na = (sr_a as f64 * dur) as usize;
        let nb = (sr_b as f64 * dur) as usize;
        let la: Vec<f32> = (0..na)
            .map(|i| (0.2 * (2.0 * PI * 220.0 * i as f64 / sr_a as f64).sin()) as f32)
            .collect();
        let lb: Vec<f32> = (0..nb)
            .map(|i| (0.2 * (2.0 * PI * 220.0 * i as f64 / sr_b as f64).sin()) as f32)
            .collect();
        write_f32_wav(&pa, sr_a, &la, &la);
        write_f32_wav(&pb, sr_b, &lb, &lb);

        let mut pg = base_batch_params(pa.to_str().unwrap(), pb.to_str().unwrap());
        pg.window_s = Some(3.0);
        let rg = compare_audio_files_with_bridge(None, pg).await.unwrap();
        assert_eq!(rg["sr_a"], sr_a);
        assert_eq!(rg["sr_b"], sr_b);
        assert_eq!(rg["fragments"].as_array().unwrap().len(), 4);

        let mut po = base_batch_params(pa.to_str().unwrap(), pb.to_str().unwrap());
        po.fragments = Some(vec![FragmentInputSpec::Named(
            crate::analysis_tools::FragmentInputNamed {
                name: Some("remap".into()),
                group: None,
                start: 4.0,
                end: 7.0,
                start_a: Some(1.0),
                end_a: Some(4.0),
                start_b: None,
                end_b: None,
            },
        )]);
        let ro = compare_audio_files_with_bridge(None, po).await.unwrap();
        let f0 = &ro["fragments"][0];
        assert!((f0["window_a"]["start"].as_f64().unwrap() - 1.0).abs() < 1e-6);
        assert!((f0["window_b"]["start"].as_f64().unwrap() - 4.0).abs() < 1e-6);
    }

    #[test]
    fn batch_param_schema_exposes_new_fields_and_only_path_b_required() {
        let schema = schemars::schema_for!(CompareAudioFilesParams);
        let v = serde_json::to_value(&schema).unwrap();
        let props = v["properties"].as_object().unwrap();
        for k in [
            "fragments",
            "from_project_markers",
            "window_s",
            "align_lag",
            "thresholds",
            "reference",
            "output_plot_path",
            "output_spectrogram_plot_path",
            "output_report_json_path",
            "compact",
            "env_window_ms",
        ] {
            assert!(props.contains_key(k), "schema missing {k}");
        }
        let required: Vec<&str> = v["required"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        assert!(required.contains(&"path_b"));
        assert!(!required.contains(&"path_a"));
    }

    #[tokio::test]
    async fn package_a_self_compare_clean_hints_tonal_flags_and_legacy_compact_plots() {
        let dir = tempfile::tempdir().unwrap();
        let pa = dir.path().join("a.wav");
        let pb = dir.path().join("b_loud.wav");
        let sr = 32_000u32;
        let n = (sr as f64 * 6.0) as usize;
        let mut rng = Lcg(555);
        let mut la = vec![0.0f32; n];
        let mut lb = vec![0.0f32; n];
        let loud = 10f32.powf(4.0 / 20.0);
        for i in 0..n {
            let t = i as f64 / sr as f64;
            // Transient-rich signal so raw click detector sees source-material steps on A itself.
            let env = if (t % 0.5) < 0.01 { 1.8 } else { 0.6 };
            let v = ((0.2 * (2.0 * PI * 150.0 * t).sin() + 0.15 * rng.next_f64()) * env) as f32;
            la[i] = v * 0.08;
            lb[i] = v * 0.08 * loud;
        }
        write_f32_wav(&pa, sr, &la, &la);
        write_f32_wav(&pb, sr, &lb, &lb);

        // 1. Self compare in batch compact mode: hints must be empty, clicks_a == clicks_b, residual tiny.
        let mut ps = base_batch_params(pa.to_str().unwrap(), pa.to_str().unwrap());
        ps.normalize = Some("lufs".into());
        ps.compact = Some(true);
        ps.fragments = Some(vec![FragmentInputSpec::Pair(vec![0.0, 6.0])]);
        let rs = compare_audio_files_with_bridge(None, ps).await.unwrap();
        let f0 = &rs["fragments"][0];
        assert_eq!(f0["pass"], true, "self compare should pass: {f0}");
        assert_eq!(f0["pass_tonal"], true);
        assert_eq!(f0["hints"].as_array().unwrap().len(), 0, "hints must be empty on pass=true: {f0}");
        assert_eq!(f0["clicks_a_count"], f0["clicks_b_count"]);
        assert!(f0["rms_residual_db"].as_f64().unwrap() < -80.0, "residual of identical files should be tiny: {}", f0["rms_residual_db"]);

        // 2. Intentional +4 dB loudness change under normalize='lufs': raw pass=false (rms_delta) but pass_tonal=true.
        let mut pl = base_batch_params(pa.to_str().unwrap(), pb.to_str().unwrap());
        pl.normalize = Some("lufs".into());
        pl.fragments = Some(vec![FragmentInputSpec::Pair(vec![0.0, 6.0])]);
        let rl = compare_audio_files_with_bridge(None, pl).await.unwrap();
        let fl = &rl["fragments"][0];
        assert_eq!(fl["pass"], false, "raw pass still false on +4 dB level difference: {fl}");
        assert!(fl["flags"].as_array().unwrap().iter().any(|f| f == "rms_delta"));
        assert_eq!(fl["pass_tonal"], true, "tonal match should pass after lufs normalize: {} flags_tonal={}", fl["pass_tonal"], fl["flags_tonal"]);
        assert!(fl["hints"].as_array().unwrap().iter().all(|h| !h.as_str().unwrap_or("").contains("clipping/overs")), "no false limiter hint on healthy true peak: {}", fl["hints"]);

        // 3. Legacy single-window compact + PNG paths must actually write PNGs and omit bands.
        let legacy_plot = dir.path().join("legacy_overview.png");
        let legacy_spec = dir.path().join("legacy_spec.png");
        let pleg = CompareAudioFilesParams {
            path_a: pa.to_str().unwrap().to_string(),
            path_b: pb.to_str().unwrap().to_string(),
            compact: Some(true),
            output_plot_path: Some(legacy_plot.to_string_lossy().into_owned()),
            output_spectrogram_plot_path: Some(legacy_spec.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let rleg = compare_audio_files_with_bridge(None, pleg).await.unwrap();
        assert_eq!(rleg["mode"], Value::Null, "legacy mode response preserved");
        assert!(rleg.get("octave_bands").is_none() && rleg.get("stereo_bands").is_none());
        assert!(rleg["loudness_and_dynamics"]["lufs_i"]["delta"].as_f64().unwrap() > 3.5);
        assert_eq!(&std::fs::read(&legacy_plot).unwrap()[0..4], &[0x89, 80, 78, 71]);
        assert_eq!(&std::fs::read(&legacy_spec).unwrap()[0..4], &[0x89, 80, 78, 71]);
    }
}
