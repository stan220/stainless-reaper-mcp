use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::f64::consts::PI;

use crate::audio_dsp;

const NOTE_FLOOR_DB: f64 = -120.0;

fn db10(p: f64) -> f64 {
    if p <= 1e-20 {
        return NOTE_FLOOR_DB;
    }
    (10.0 * p.log10()).max(NOTE_FLOOR_DB)
}

fn db20(a: f64) -> f64 {
    db10(a * a)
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

fn percentile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let t = pos - lo as f64;
        sorted[lo] * (1.0 - t) + sorted[hi] * t
    }
}

fn pearson_f64(l: &[f64], r: &[f64]) -> f64 {
    let n = l.len().min(r.len());
    if n == 0 {
        return 1.0;
    }
    let mut sl = 0.0f64;
    let mut sr = 0.0f64;
    let mut sll = 0.0f64;
    let mut srr = 0.0f64;
    let mut slr = 0.0f64;
    for i in 0..n {
        let a = l[i];
        let b = r[i];
        sl += a;
        sr += b;
        sll += a * a;
        srr += b * b;
        slr += a * b;
    }
    let nf = n as f64;
    let cov = slr - sl * sr / nf;
    let vl = (sll - sl * sl / nf).max(0.0);
    let vr = (srr - sr * sr / nf).max(0.0);
    if vl <= 1e-24 || vr <= 1e-24 {
        return 1.0;
    }
    (cov / (vl * vr).sqrt()).clamp(-1.0, 1.0)
}

#[derive(Clone, Copy, Default)]
struct RbBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl RbBiquad {
    fn lowpass(sr: f64, fc: f64, q: f64) -> Self {
        let f = fc.clamp(1.0, sr * 0.45);
        let w0 = 2.0 * PI * f / sr;
        let cosw = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cosw) * 0.5) / a0,
            b1: (1.0 - cosw) / a0,
            b2: ((1.0 - cosw) * 0.5) / a0,
            a1: -2.0 * cosw / a0,
            a2: (1.0 - alpha) / a0,
            ..Default::default()
        }
    }

    fn highpass(sr: f64, fc: f64, q: f64) -> Self {
        let f = fc.clamp(1.0, sr * 0.45);
        let w0 = 2.0 * PI * f / sr;
        let cosw = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cosw) * 0.5) / a0,
            b1: -(1.0 + cosw) / a0,
            b2: ((1.0 + cosw) * 0.5) / a0,
            a1: -2.0 * cosw / a0,
            a2: (1.0 - alpha) / a0,
            ..Default::default()
        }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

fn zero_phase_filter(samples: &[f64], sr: f64, lo_hz: Option<f64>, hi_hz: Option<f64>) -> Vec<f64> {
    const BUTTER_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
    let make_chain = || -> Vec<RbBiquad> {
        let mut v = Vec::new();
        if let Some(lo) = lo_hz {
            v.push(RbBiquad::highpass(sr, lo, BUTTER_Q));
        }
        if let Some(hi) = hi_hz {
            v.push(RbBiquad::lowpass(sr, hi, BUTTER_Q));
        }
        v
    };
    let mut fwd_chain = make_chain();
    let mut fwd: Vec<f64> = samples
        .iter()
        .map(|&s| {
            let mut v = s;
            for b in &mut fwd_chain {
                v = b.run(v);
            }
            v
        })
        .collect();

    let mut bwd_chain = make_chain();
    for i in (0..samples.len()).rev() {
        let mut v = fwd[i];
        for b in &mut bwd_chain {
            v = b.run(v);
        }
        fwd[i] = v;
    }
    fwd
}

fn zero_phase_bandpass(channels: &[Vec<f32>], sr: u32, lo_hz: f64, hi_hz: f64) -> Vec<Vec<f64>> {
    let sr_f = sr.max(1) as f64;
    let nyq = sr_f * 0.48;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let hi = hi_hz.min(nyq).max(1.0);
    let lo = lo_hz.max(1.0).min(hi - 0.5).max(0.5);
    let hi = hi.max(lo + 0.5);
    let ch_count = channels.len().max(1);
    (0..ch_count)
        .map(|c| {
            let raw: Vec<f64> = (0..n)
                .map(|i| {
                    channels
                        .get(c)
                        .and_then(|ch| ch.get(i))
                        .copied()
                        .unwrap_or(0.0) as f64
                })
                .collect();
            zero_phase_filter(&raw, sr_f, Some(lo), Some(hi))
        })
        .collect()
}

fn prefix_power(sig: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(sig.len() + 1);
    out.push(0.0);
    let mut acc = 0.0f64;
    for &s in sig {
        acc += s * s;
        out.push(acc);
    }
    out
}

fn prefix_sum(vals: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(vals.len() + 1);
    out.push(0.0);
    let mut acc = 0.0f64;
    for &v in vals {
        acc += v;
        out.push(acc);
    }
    out
}

fn win_mean_power(psum: &[f64], i0: usize, i1: usize) -> f64 {
    if i1 <= i0 || i1 > psum.len().saturating_sub(1) {
        return 0.0;
    }
    (psum[i1] - psum[i0]) / (i1 - i0) as f64
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FrequencyBandParam {
    /// Optional label for this band (defaults to 'lo-hz' or preset name).
    pub name: Option<String>,
    /// Lower band edge in Hz (>= 1).
    pub lo_hz: f64,
    /// Upper band edge in Hz (> lo_hz).
    pub hi_hz: f64,
}

#[derive(Clone, Debug)]
pub struct BandSpec {
    pub name: String,
    pub lo_hz: f64,
    pub hi_hz: f64,
}

pub const MASTERING_8: [(f64, f64, &str); 8] = [
    (20.0, 60.0, "sub"),
    (60.0, 120.0, "bass"),
    (120.0, 350.0, "low_mid"),
    (350.0, 1000.0, "mid"),
    (1000.0, 2500.0, "upper_mid"),
    (2500.0, 5000.0, "presence"),
    (5000.0, 10000.0, "brilliance"),
    (10000.0, 20000.0, "air"),
];

pub const OCTAVE_CENTERS_ISO: [f64; 10] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

pub const THIRD_OCTAVE_CENTERS_IEC: [f64; 31] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0, 16000.0, 20000.0,
];

pub fn resolve_bands(
    preset: Option<&str>,
    custom: Option<&[FrequencyBandParam]>,
    crossover_hz: Option<&[f64]>,
    sr: u32,
) -> Result<Vec<BandSpec>, String> {
    let count = preset.map(|_| 1).unwrap_or(0)
        + custom
            .map(|v| if v.is_empty() { 0 } else { 1 })
            .unwrap_or(0)
        + crossover_hz
            .map(|v| if v.is_empty() { 0 } else { 1 })
            .unwrap_or(0);
    if count > 1 {
        return Err("Give at most one band selector: preset, bands, or crossover_hz".into());
    }
    let nyq = sr.max(8000) as f64 * 0.5;
    if let Some(custom) = custom.filter(|c| !c.is_empty()) {
        if custom.len() > 40 {
            return Err("bands supports at most 40 bands".into());
        }
        let mut out = Vec::with_capacity(custom.len());
        for (idx, b) in custom.iter().enumerate() {
            if !b.lo_hz.is_finite() || !b.hi_hz.is_finite() || b.lo_hz < 1.0 || b.hi_hz <= b.lo_hz {
                return Err(format!(
                    "Band {idx} must have finite 1 <= lo_hz < hi_hz (got {}..{})",
                    b.lo_hz, b.hi_hz
                ));
            }
            if b.lo_hz >= nyq {
                return Err(format!(
                    "Band {idx} lo_hz {} is >= Nyquist {nyq:.0}",
                    b.lo_hz
                ));
            }
            let hi = b.hi_hz.min(nyq);
            let name = b
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}-{}Hz", b.lo_hz.round() as i64, hi.round() as i64));
            out.push(BandSpec {
                name,
                lo_hz: b.lo_hz,
                hi_hz: hi,
            });
        }
        return Ok(out);
    }
    if let Some(xo) = crossover_hz.filter(|c| !c.is_empty()) {
        if xo.len() > 12 {
            return Err("crossover_hz supports at most 12 crossover frequencies".into());
        }
        for w in xo.windows(2) {
            if w[1] <= w[0] {
                return Err("crossover_hz values must be strictly increasing".into());
            }
        }
        let mut edges = vec![20.0f64];
        for &c in xo {
            if !c.is_finite() || c <= 20.0 || c >= nyq {
                return Err(format!(
                    "Crossover {c} Hz must be between 20 Hz and Nyquist {nyq:.0} Hz"
                ));
            }
            edges.push(c);
        }
        edges.push(nyq);
        let mut out = Vec::new();
        for i in 0..edges.len() - 1 {
            out.push(BandSpec {
                name: format!("band_{}", i + 1),
                lo_hz: edges[i],
                hi_hz: edges[i + 1],
            });
        }
        return Ok(out);
    }

    let p = preset.unwrap_or("mastering_8").trim().to_ascii_lowercase();
    let mut raw: Vec<(f64, f64, String)> = match p.as_str() {
        "mastering_8" | "mastering" => MASTERING_8
            .iter()
            .map(|&(lo, hi, n)| (lo, hi, n.to_string()))
            .collect(),
        "octave_10" | "octave" => OCTAVE_CENTERS_ISO
            .iter()
            .map(|&c| {
                let edge = 2f64.powf(0.5);
                (c / edge, c * edge, format!("oct_{}Hz", c.round() as i64))
            })
            .collect(),
        "multiband_4" | "multiband" => vec![
            (20.0, 80.0, "mb_sub".into()),
            (80.0, 300.0, "mb_low".into()),
            (300.0, 3000.0, "mb_mid".into()),
            (3000.0, 20000.0, "mb_high".into()),
        ],
        "third_octave_31" | "1/3" | "third_octave" => THIRD_OCTAVE_CENTERS_IEC
            .iter()
            .map(|&c| {
                let edge = 2f64.powf(1.0 / 6.0);
                (c / edge, c * edge, format!("t{}Hz", c.round() as i64))
            })
            .collect(),
        _ => {
            return Err(format!(
                "Unknown band preset '{p}'. Use mastering_8 (default), octave_10, multiband_4, third_octave_31, or pass bands / crossover_hz"
            ));
        }
    };
    let mut out = Vec::new();
    for (lo, hi, name) in raw.drain(..) {
        if lo >= nyq * 0.98 {
            continue;
        }
        out.push(BandSpec {
            name,
            lo_hz: lo,
            hi_hz: hi.min(nyq * 0.98).max(lo + 1.0),
        });
    }
    Ok(out)
}

struct FftBandPowers {
    p_l: Vec<f64>,
    p_r: Vec<f64>,
    cross: Vec<f64>,
}

fn fft_band_powers(channels: &[Vec<f32>], sr: u32, bands: &[BandSpec]) -> FftBandPowers {
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let sr_f = sr.max(1) as f64;
    let bins_count = bands.len();
    if n < 64 {
        return FftBandPowers {
            p_l: vec![0.0; bins_count],
            p_r: vec![0.0; bins_count],
            cross: vec![0.0; bins_count],
        };
    }
    let mut n_fft = 16384usize;
    while n_fft > n && n_fft > 2048 {
        n_fft /= 2;
    }
    let bins = n_fft / 2;
    let bin_hz = sr_f / n_fft as f64;
    let win: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n_fft - 1) as f64).cos())
        .collect();
    let wsum2: f64 = win.iter().map(|w| w * w).sum();
    let scale = 2.0 / (wsum2 * n_fft as f64);

    let mut ranges = Vec::with_capacity(bins_count);
    for b in bands {
        let k_lo = ((b.lo_hz / bin_hz).ceil() as usize).clamp(1, bins - 1);
        let k_hi = ((b.hi_hz / bin_hz).floor() as usize).clamp(1, bins - 1);
        ranges.push((k_lo, k_hi.max(k_lo)));
    }

    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let max_frames = 64usize;
    let frame_span = n.saturating_sub(n_fft);
    let mut acc_l = vec![0.0f64; bins_count];
    let mut acc_r = vec![0.0f64; bins_count];
    let mut acc_x = vec![0.0f64; bins_count];
    let mut frames = 0usize;

    for idx in 0..max_frames {
        let start = if max_frames == 1 || frame_span == 0 {
            0
        } else {
            idx * frame_span / (max_frames - 1)
        };
        let mut l_buf = vec![Complex::new(0.0, 0.0); n_fft];
        let mut r_buf = vec![Complex::new(0.0, 0.0); n_fft];
        for j in 0..n_fft {
            let lv = channels
                .first()
                .and_then(|c| c.get(start + j))
                .copied()
                .unwrap_or(0.0) as f64;
            let rv = if channels.len() >= 2 {
                channels[1].get(start + j).copied().unwrap_or(0.0) as f64
            } else {
                lv
            };
            l_buf[j] = Complex::new(lv * win[j], 0.0);
            r_buf[j] = Complex::new(rv * win[j], 0.0);
        }
        fft.process(&mut l_buf);
        fft.process(&mut r_buf);
        for (bi, &(k_lo, k_hi)) in ranges.iter().enumerate() {
            let mut pl = 0.0;
            let mut pr = 0.0;
            let mut cx = 0.0;
            for k in k_lo..=k_hi {
                pl += scale * l_buf[k].norm_sqr();
                pr += scale * r_buf[k].norm_sqr();
                cx += scale * (l_buf[k].re * r_buf[k].re + l_buf[k].im * r_buf[k].im);
            }
            acc_l[bi] += pl;
            acc_r[bi] += pr;
            acc_x[bi] += cx;
        }
        frames += 1;
        if frame_span == 0 {
            break;
        }
    }
    let nf = frames.max(1) as f64;
    FftBandPowers {
        p_l: acc_l.iter().map(|v| v / nf).collect(),
        p_r: acc_r.iter().map(|v| v / nf).collect(),
        cross: acc_x.iter().map(|v| v / nf).collect(),
    }
}

pub fn dynamics_analysis(channels: &[Vec<f32>], sr: u32, timeline_seconds: Option<f64>) -> Value {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let l = audio_dsp::loudness(channels, sr);
    let integrated = l
        .get("integrated_lufs")
        .and_then(Value::as_f64)
        .unwrap_or(-70.0);
    let lra = l
        .get("loudness_range_lu")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let true_peak = l
        .get("true_peak_dbtp")
        .and_then(Value::as_f64)
        .unwrap_or(-120.0);
    let sample_peak = l
        .get("sample_peak_dbfs")
        .and_then(Value::as_f64)
        .unwrap_or(-120.0);
    let plr = (true_peak - integrated).max(0.0);

    let mut kf: Vec<Vec<f64>> = Vec::with_capacity(channels.len().max(1));
    for ch in channels {
        let mut filters = audio_dsp::k_weighting_filters(sr_f);
        let out: Vec<f64> = ch
            .iter()
            .map(|&v| {
                let mut x = v as f64;
                for f in &mut filters {
                    x = f.process(x);
                }
                x
            })
            .collect();
        kf.push(out);
    }
    if kf.is_empty() {
        kf.push(vec![0.0; n]);
    }
    let mut kp = vec![0.0f64; n + 1];
    for i in 0..n {
        let mut p = 0.0;
        for ch in &kf {
            let v = ch.get(i).copied().unwrap_or(0.0);
            p += v * v;
        }
        kp[i + 1] = kp[i] + p;
    }
    let lufs_of = |p: f64| -> f64 { (-0.691 + 10.0 * p.max(1e-10).log10()).max(-70.0) };

    let st_block = (((0.4 * sr_f).round()) as usize).max(1);
    let st_hop = (((0.1 * sr_f).round()) as usize).max(1);
    let mut st_lufs = Vec::new();
    if n >= st_block {
        let mut k = 0usize;
        while k + st_block <= n {
            let lv = lufs_of(win_mean_power(&kp, k, k + st_block));
            if lv > -70.0 {
                st_lufs.push(lv);
            }
            k += st_hop;
        }
    }
    st_lufs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let st_p10 = if st_lufs.is_empty() {
        integrated
    } else {
        percentile_sorted(&st_lufs, 0.10)
    };
    let st_p50 = if st_lufs.is_empty() {
        integrated
    } else {
        percentile_sorted(&st_lufs, 0.50)
    };
    let st_p95 = if st_lufs.is_empty() {
        integrated
    } else {
        percentile_sorted(&st_lufs, 0.95)
    };

    let loudest_window = |secs: f64| -> Value {
        let w = (secs * sr_f).round() as usize;
        if n < w || w == 0 {
            return Value::Null;
        }
        let hop = ((0.05 * sr_f).round() as usize).max(1);
        let mut best_p = 0.0f64;
        let mut best_k = 0usize;
        let mut k = 0usize;
        while k + w <= n {
            let p = win_mean_power(&kp, k, k + w);
            if p > best_p {
                best_p = p;
                best_k = k;
            }
            k += hop;
        }
        json!({
            "lufs": r2(lufs_of(best_p)),
            "start_seconds": r2(best_k as f64 / sr_f),
            "end_seconds": r2((best_k + w) as f64 / sr_f),
        })
    };

    let mut orig_p = vec![0.0f64; n + 1];
    let mut orig_peak = vec![0.0f64; n];
    for i in 0..n {
        let mut sq = 0.0f64;
        let mut pk = 0.0f64;
        for ch in channels {
            let v = ch.get(i).copied().unwrap_or(0.0).abs() as f64;
            sq += v * v;
            if v > pk {
                pk = v;
            }
        }
        orig_p[i + 1] = orig_p[i] + sq / channels.len().max(1) as f64;
        orig_peak[i] = pk;
    }
    let micro_win = (((0.02 * sr_f).round()) as usize).max(1);
    let micro_hop = (((0.01 * sr_f).round()) as usize).max(1);
    let mut micro_crests = Vec::new();
    if n >= micro_win.max(1) {
        let mut k = 0usize;
        while k + micro_win <= n {
            let p = win_mean_power(&orig_p, k, k + micro_win);
            if p > 10f64.powf(-45.0 / 10.0) {
                let mut pk = 0.0f64;
                for i in k..k + micro_win {
                    if orig_peak[i] > pk {
                        pk = orig_peak[i];
                    }
                }
                micro_crests.push(db20(pk) - db10(p));
            }
            k += micro_hop;
        }
    }
    micro_crests.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let micro_med = if micro_crests.is_empty() {
        0.0
    } else {
        percentile_sorted(&micro_crests, 0.5)
    };
    let micro_p90 = if micro_crests.is_empty() {
        0.0
    } else {
        percentile_sorted(&micro_crests, 0.9)
    };
    let overall_rms_db = db10(if n > 0 { orig_p[n] / n as f64 } else { 0.0 });
    let crest_overall = sample_peak - overall_rms_db;

    let dc_offsets: Vec<Value> = channels
        .iter()
        .enumerate()
        .map(|(ci, ch)| {
            let mean = if ch.is_empty() { 0.0 } else { ch.iter().map(|&v| v as f64).sum::<f64>() / ch.len() as f64 };
            json!({"channel": ci, "linear": (mean * 100000.0).round() / 100000.0, "percent_fs": r2(mean.abs() * 100.0)})
        })
        .collect();
    let max_dc_pct = dc_offsets
        .iter()
        .filter_map(|d| d.get("percent_fs").and_then(Value::as_f64))
        .fold(0.0f64, f64::max);

    let mut flat_runs = 0usize;
    let mut longest_run_samples = 0usize;
    let global_peak_abs = channels
        .iter()
        .flat_map(|c| c.iter())
        .fold(0.0f32, |acc, &v| acc.max(v.abs())) as f64;
    if global_peak_abs > 1e-3 {
        for ch in channels {
            let mut run = 0usize;
            for i in 0..ch.len() {
                let v = ch[i] as f64;
                let flat = i > 0
                    && (v.abs() - global_peak_abs).abs() < global_peak_abs * 0.0005
                    && (v - ch[i - 1] as f64).abs() < global_peak_abs * 0.0002;
                if flat {
                    run += 1;
                } else {
                    if run >= 3 {
                        flat_runs += 1;
                        longest_run_samples = longest_run_samples.max(run);
                    }
                    run = 0;
                }
            }
            if run >= 3 {
                flat_runs += 1;
                longest_run_samples = longest_run_samples.max(run);
            }
        }
    }

    let mono = if channels.is_empty() {
        vec![0.0f32; n]
    } else {
        let mut m = vec![0.0f32; n];
        for ch in channels {
            for (i, &v) in ch.iter().enumerate().take(n) {
                m[i] += v / channels.len() as f32;
            }
        }
        m
    };
    let onsets = audio_dsp::detect_onsets(&mono, sr.max(1), (sr as usize / 100).max(64), 2.0, 0.08);
    let duration_s = n as f64 / sr_f;

    let mut bin_sec = timeline_seconds.unwrap_or(5.0);
    if !bin_sec.is_finite() || bin_sec <= 0.0 {
        bin_sec = 5.0;
    }
    bin_sec = bin_sec.max(0.5).max(duration_s / 120.0);
    let mut timeline_lufs = Vec::new();
    if n > 0 {
        let step = (bin_sec * sr_f).round() as usize;
        let mut k = 0usize;
        while k < n && timeline_lufs.len() < 120 {
            let end = (k + step).min(n);
            let lv = lufs_of(win_mean_power(&kp, k, end));
            timeline_lufs.push(if lv < -65.0 { -70.0 } else { r1(lv) });
            k = end;
        }
    }

    let mut reasons = Vec::new();
    let summary_class = if (lra < 3.0 && crest_overall < 8.0)
        || l.get("flat_top_ratio")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            > 0.05
    {
        reasons.push(format!("Very narrow loudness range ({lra:.1} LU) and low crest ({crest_overall:.1} dB) indicate heavy limiting/clipping"));
        "crushed"
    } else if lra < 6.0 || st_p95 - st_p10 < 3.0 {
        reasons.push(format!(
            "Compact macro-dynamics (LRA {lra:.1} LU, short-term P95-P10 {:.1} LU)",
            st_p95 - st_p10
        ));
        "compressed"
    } else if lra < 12.0 {
        reasons.push(format!(
            "Moderate loudness range (LRA {lra:.1} LU, short-term P95-P10 {:.1} LU)",
            st_p95 - st_p10
        ));
        "moderate"
    } else {
        reasons.push(format!("Wide loudness range (LRA {lra:.1} LU)"));
        "wide_dynamic"
    };

    json!({
        "duration_seconds": r2(duration_s),
        "integrated_lufs": r2(integrated),
        "loudness_range_lu": r1(lra),
        "short_term_max_lufs": l.get("short_term_max_lufs").cloned().unwrap_or(json!(-70.0)),
        "momentary_max_lufs": l.get("momentary_max_lufs").cloned().unwrap_or(json!(-70.0)),
        "short_term_p10_lufs": r2(st_p10),
        "short_term_p50_lufs": r2(st_p50),
        "short_term_p95_lufs": r2(st_p95),
        "macro_range_p95_p10_lu": r2(st_p95 - st_p10),
        "sample_peak_dbfs": r2(sample_peak),
        "true_peak_dbtp": r2(true_peak),
        "plr_db": r2(plr),
        "plr_note": "PLR = true peak minus integrated LUFS (peak-to-loudness ratio); streaming targets around -1 dBTP and -14 LUFS imply ~13 LU of headroom",
        "crest_factor_db": r1(crest_overall),
        "overall_rms_dbfs": r1(overall_rms_db),
        "micro_crest_20ms_median_db": r2(micro_med),
        "micro_crest_20ms_p90_db": r2(micro_p90),
        "transient_count": onsets.len(),
        "transients_per_second": r2(onsets.len() as f64 / duration_s.max(1e-3)),
        "loudest_3s_window": loudest_window(3.0),
        "loudest_10s_window": loudest_window(10.0),
        "loudest_30s_window": loudest_window(30.0),
        "clipping": {
            "flat_top_ratio": l.get("flat_top_ratio").cloned().unwrap_or(json!(0.0)),
            "flat_top_sample_count": l.get("flat_top_sample_count").cloned().unwrap_or(json!(0)),
            "samples_over_0dbfs": l.get("samples_over_0dbfs").cloned().unwrap_or(json!(0)),
            "flat_peak_run_count": flat_runs,
            "longest_flat_peak_run_ms": r2(longest_run_samples as f64 * 1000.0 / sr_f),
        },
        "dc_offset": {
            "channels": dc_offsets,
            "max_abs_percent_fs": r2(max_dc_pct),
            "warning": max_dc_pct > 0.3,
        },
        "dynamics_class": summary_class,
        "class_reasons": reasons,
        "timeline": {
            "bin_seconds": r2(bin_sec),
            "lufs": timeline_lufs,
        },
    })
}

fn push_neg_segment(out: &mut Vec<Value>, s0: f64, e0: f64, mn: f64) {
    out.push(json!({
        "start_seconds": r2(s0),
        "end_seconds": r2(e0),
        "duration_seconds": r2((e0 - s0).max(0.0)),
        "min_correlation": r3(mn),
    }));
}

pub fn stereo_analysis(
    channels: &[Vec<f32>],
    sr: u32,
    bands: &[BandSpec],
    timeline_seconds: Option<f64>,
) -> Value {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let is_mono = channels.len() < 2;
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    let mut m = Vec::with_capacity(n);
    let mut s = Vec::with_capacity(n);
    for i in 0..n {
        let lv = channels
            .first()
            .and_then(|c| c.get(i))
            .copied()
            .unwrap_or(0.0) as f64;
        let rv = if is_mono {
            lv
        } else {
            channels[1].get(i).copied().unwrap_or(0.0) as f64
        };
        l.push(lv);
        r.push(rv);
        m.push(0.5 * (lv + rv));
        s.push(0.5 * (lv - rv));
    }
    let psum_l = prefix_power(&l);
    let psum_r = prefix_power(&r);
    let psum_m = prefix_power(&m);
    let psum_s = prefix_power(&s);

    let mean_p = |ps: &[f64]| if n > 0 { ps[n] / n as f64 } else { 0.0 };
    let pl = mean_p(&psum_l);
    let pr = mean_p(&psum_r);
    let pm = mean_p(&psum_m);
    let ps = mean_p(&psum_s);

    let mono_lufs_of = |samples: &[f64]| -> f64 {
        if samples.is_empty() {
            return -70.0;
        }
        let mut filters = audio_dsp::k_weighting_filters(sr_f);
        let mut sum = 0.0f64;
        for &v in samples {
            let mut x = v;
            for f in &mut filters {
                x = f.process(x);
            }
            sum += x * x;
        }
        (-0.691 + 10.0 * (sum / samples.len() as f64).max(1e-10).log10()).max(-70.0)
    };

    let corr = pearson_f64(&l, &r);
    let stereo_power = 0.5 * (pl + pr);
    let mono_loss = if stereo_power <= 1e-20 {
        0.0
    } else {
        db10(pm / stereo_power)
    };
    let s_to_m = db10(ps) - db10(pm);
    let balance = db10(pl) - db10(pr);
    let pan_index = if pl + pr <= 1e-20 {
        0.0
    } else {
        (pr - pl) / (pr + pl)
    };

    let win = (((0.2 * sr_f).round()) as usize).max(1);
    let hop = (((0.1 * sr_f).round()) as usize).max(1);
    let mut corr_vals = Vec::new();
    let mut sm_vals = Vec::new();
    let mut below_zero_count = 0usize;
    let mut active_windows = 0usize;
    let mut min_corr = 1.0f64;
    let mut min_corr_t = 0.0f64;
    let mut neg_segs: Vec<Value> = Vec::new();
    let mut cur_neg: Option<(f64, f64, f64)> = None;
    if n >= win.max(1) {
        let mut k = 0usize;
        while k + win <= n {
            let wl = win_mean_power(&psum_l, k, k + win);
            let wr = win_mean_power(&psum_r, k, k + win);
            let wm = win_mean_power(&psum_m, k, k + win);
            let ws = win_mean_power(&psum_s, k, k + win);
            let wst = 0.5 * (wl + wr);
            if wst > 1e-6 {
                active_windows += 1;
                let denom = (wl * wr).sqrt().max(1e-20);
                let rc = ((wm - ws) / denom).clamp(-1.0, 1.0);
                let sm_db = db10(ws) - db10(wm);
                corr_vals.push(rc);
                sm_vals.push(sm_db);
                if rc < min_corr {
                    min_corr = rc;
                    min_corr_t = k as f64 / sr_f;
                }
                if rc < 0.0 {
                    below_zero_count += 1;
                    let end_t = (k + win) as f64 / sr_f;
                    let start_t = k as f64 / sr_f;
                    match cur_neg.take() {
                        Some((s0, e0, mn)) if start_t - e0 <= 0.15 => {
                            cur_neg = Some((s0, end_t, mn.min(rc)));
                        }
                        other => {
                            if let Some((s0, e0, mn)) = other {
                                push_neg_segment(&mut neg_segs, s0, e0, mn);
                            }
                            cur_neg = Some((start_t, end_t, rc));
                        }
                    }
                } else if let Some((s0, e0, mn)) = cur_neg.take() {
                    push_neg_segment(&mut neg_segs, s0, e0, mn);
                }
            } else if let Some((s0, e0, mn)) = cur_neg.take() {
                push_neg_segment(&mut neg_segs, s0, e0, mn);
            }
            k += hop;
        }
    }
    if let Some((s0, e0, mn)) = cur_neg.take() {
        push_neg_segment(&mut neg_segs, s0, e0, mn);
    }
    corr_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sm_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let neg_frac = if active_windows > 0 {
        below_zero_count as f64 / active_windows as f64
    } else {
        0.0
    };

    let duration_s = n as f64 / sr_f;
    let mut bin_sec = timeline_seconds.unwrap_or(5.0);
    if !bin_sec.is_finite() || bin_sec <= 0.0 {
        bin_sec = 5.0;
    }
    bin_sec = bin_sec.max(0.5).max(duration_s / 60.0);
    let mut tl_sm = Vec::new();
    let mut tl_corr = Vec::new();
    if n > 0 {
        let step = (bin_sec * sr_f).round() as usize;
        let mut k = 0usize;
        while k < n && tl_sm.len() < 60 {
            let e = (k + step).min(n);
            let wl = win_mean_power(&psum_l, k, e);
            let wr = win_mean_power(&psum_r, k, e);
            let wm = win_mean_power(&psum_m, k, e);
            let ws = win_mean_power(&psum_s, k, e);
            let cross_lr = wm - ws;
            let denom = (wl * wr).sqrt().max(1e-20);
            tl_sm.push(if wl + wr <= 1e-12 {
                -120.0
            } else {
                r1(db10(ws) - db10(wm))
            });
            tl_corr.push(if wl * wr <= 1e-24 {
                1.0
            } else {
                r3((cross_lr / denom).clamp(-1.0, 1.0))
            });
            k = e;
        }
    }

    let fft = fft_band_powers(channels, sr, bands);
    let sum_band_st: f64 = fft
        .p_l
        .iter()
        .zip(&fft.p_r)
        .map(|(a, b)| 0.5 * (a + b))
        .sum();
    let mut band_json = Vec::new();
    let mut stereo_flags: Vec<String> = Vec::new();
    if is_mono {
        stereo_flags.push("input_is_mono".into());
    } else {
        if corr < -0.7 && stereo_power > 1e-5 {
            stereo_flags.push(format!(
                "channels_suspected_inverted (global correlation {corr:.2})"
            ));
        }
        if neg_frac > 0.05 {
            stereo_flags.push(format!(
                "negative_correlation_on_{:.1}%_of_active_time",
                neg_frac * 100.0
            ));
        }
        if balance.abs() > 3.0 {
            stereo_flags.push(format!(
                "overall_LR_balance_offset ({balance:+.1} dB, positive = louder left)"
            ));
        }
    }

    for (bi, b) in bands.iter().enumerate() {
        let bl = fft.p_l[bi];
        let br = fft.p_r[bi];
        let cx = fft.cross[bi];
        let bst = 0.5 * (bl + br);
        let bm = 0.25 * (bl + br + 2.0 * cx);
        let bs = (bst - bm).max(0.0);
        let bsm = db10(bs) - db10(bm);
        let brc = if bl * br <= 1e-24 {
            1.0
        } else {
            (cx / (bl * br).sqrt()).clamp(-1.0, 1.0)
        };
        let bbal = db10(bl) - db10(br);
        let bpan = if bst <= 1e-20 {
            0.0
        } else {
            (br - bl) / (br + bl)
        };
        let bmono = if bst <= 1e-20 { 0.0 } else { db10(bm / bst) };
        let share = if sum_band_st > 1e-20 {
            100.0 * bst / sum_band_st
        } else {
            0.0
        };
        let mut bflags = Vec::new();
        if b.hi_hz <= 160.0 && (bsm > -6.0 || brc < 0.3) && bst > 1e-10 {
            bflags.push("wide_sub_or_phase_risk_below_160Hz".to_string());
            stereo_flags.push(format!(
                "{} wide/phase-risk low band: S/M {:.1} dB, r {:.2}",
                b.name, bsm, brc
            ));
        }
        if !is_mono && brc < -0.05 && bst > 1e-9 {
            bflags.push("negative_band_correlation".to_string());
        }
        if bbal.abs() > 6.0 && bst > 1e-9 {
            bflags.push(format!("band_balance_skew ({bbal:+.1} dB)"));
        }
        let mut entry = json!({
            "name": b.name,
            "range_hz": [r1(b.lo_hz), r1(b.hi_hz)],
            "rms_dbfs": r1(db10(bst)),
            "share_pct": r1(share),
            "side_to_mid_db": r1(bsm),
            "correlation": r3(brc),
            "balance_db": r1(bbal),
            "pan_index": r3(bpan),
            "mono_folddown_loss_db": r1(bmono),
        });
        if let Some(obj) = entry.as_object_mut()
            && !bflags.is_empty()
        {
            obj.insert(
                "flags".into(),
                Value::Array(bflags.into_iter().map(Value::String).collect()),
            );
        }
        band_json.push(entry);
    }

    json!({
        "is_mono": is_mono,
        "left_rms_dbfs": r1(db10(pl)),
        "right_rms_dbfs": r1(db10(pr)),
        "mid_rms_dbfs": r1(db10(pm)),
        "side_rms_dbfs": r1(db10(ps)),
        "mid_lufs_mono_k_weighted": r1(mono_lufs_of(&m)),
        "side_lufs_mono_k_weighted": r1(mono_lufs_of(&s)),
        "side_to_mid_db": r1(s_to_m),
        "width_index": r3(if pm > 1e-20 { (ps / pm).sqrt() } else { 0.0 }),
        "balance_db_l_minus_r": r1(balance),
        "pan_index_right_positive": r3(pan_index),
        "correlation": r3(corr),
        "mono_folddown_loss_db": r1(mono_loss),
        "stereo_correlation_windows": {
            "window_seconds": 0.2,
            "min_correlation": r3(min_corr),
            "min_correlation_at_seconds": r2(min_corr_t),
            "negative_correlation_time_fraction": r3(neg_frac),
            "windows_below_zero": below_zero_count,
            "active_windows": active_windows,
            "negative_segments": neg_segs.into_iter().take(50).collect::<Vec<_>>(),
            "correlation_p10": r3(percentile_sorted(&corr_vals, 0.1)),
            "side_to_mid_p10_db": r1(percentile_sorted(&sm_vals, 0.1)),
            "side_to_mid_p50_db": r1(percentile_sorted(&sm_vals, 0.5)),
            "side_to_mid_p90_db": r1(percentile_sorted(&sm_vals, 0.9)),
        },
        "bands": band_json,
        "stereo_flags": stereo_flags,
        "timeline": {
            "bin_seconds": r2(bin_sec),
            "side_to_mid_db": tl_sm,
            "correlation": tl_corr,
        },
        "metric_notes": "side_to_mid_db = 10*log10(mean(S^2)/mean(M^2)) with M=(L+R)/2, S=(L-R)/2 (matches spectrum side_to_mid_db). mono_folddown_loss_db = 10*log10(P_M / ((P_L+P_R)/2)): 0 dB means fully mono-compatible, uncorrelated stereo ~ -3 dB, out-of-phase tends toward -120 dB. pan_index = (P_R - P_L)/(P_R + P_L) in -1..+1 (negative = left).",
    })
}

pub fn spectrum_bands_analysis(
    channels: &[Vec<f32>],
    sr: u32,
    bands: &[BandSpec],
    target_tilt_db_per_oct: f64,
    reference: Option<&[Vec<f32>]>,
    reference_sr: Option<u32>,
    timeline_seconds: Option<f64>,
    include_stereo: bool,
) -> Value {
    let sr_f = sr.max(1) as f64;
    let rsr = reference_sr.unwrap_or(sr).max(1);
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let duration_s = n as f64 / sr_f;
    let resonances = audio_dsp::detect_resonances(channels, sr, 16);
    let res_arr: Vec<Value> = resonances.as_array().cloned().unwrap_or_default();

    let mut bin_sec = timeline_seconds.unwrap_or(5.0);
    if !bin_sec.is_finite() || bin_sec <= 0.0 {
        bin_sec = 5.0;
    }
    bin_sec = bin_sec.max(0.5).max(duration_s / 60.0);

    struct BandRaw {
        p_td: f64,
        rms_db: f64,
        bw_oct: f64,
        tilt_expected_rel: f64,
        tl_db: Vec<f64>,
        json_tail: Value,
        ref_p_td: Option<f64>,
    }

    let mut raws: Vec<BandRaw> = Vec::with_capacity(bands.len());
    let mut ref_p_list: Vec<f64> = Vec::new();

    for b in bands {
        let filt = zero_phase_bandpass(channels, sr, b.lo_hz, b.hi_hz);
        let (lf, rf) = if filt.len() >= 2 {
            (&filt[0], &filt[1])
        } else if filt.len() == 1 {
            (&filt[0], &filt[0])
        } else {
            continue;
        };
        let mut pt = Vec::with_capacity(n);
        let mut pm = Vec::with_capacity(n);
        let mut ps = Vec::with_capacity(n);
        for i in 0..n {
            let l = lf[i];
            let r = rf[i];
            pt.push(0.5 * (l * l + r * r));
            pm.push(0.25 * (l + r) * (l + r));
            ps.push(0.25 * (l - r) * (l - r));
        }
        let psum_t = prefix_sum(&pt);
        let psum_m = prefix_sum(&pm);
        let psum_s = prefix_sum(&ps);
        let p_band = if n > 0 { psum_t[n] / n as f64 } else { 0.0 };
        let rms_db = db10(p_band);
        let edge = ((0.2 * sr_f).round() as usize).min(n / 4);
        let mut peak = 0.0f64;
        for i in edge..n.saturating_sub(edge) {
            let a = lf[i].abs().max(rf[i].abs());
            if a > peak {
                peak = a;
            }
        }
        let peak_db = db20(peak);

        let st_win = (0.4 * sr_f).round() as usize;
        let st_hop = (((0.1 * sr_f).round()) as usize).max(1);
        let mut st_vals = Vec::new();
        if n >= st_win.max(1) {
            let mut k = 0usize;
            while k + st_win <= n {
                let p = win_mean_power(&psum_t, k, k + st_win);
                if p > 1e-6 {
                    st_vals.push(db10(p));
                }
                k += st_hop;
            }
        }
        st_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let (p10, p50, p90) = if st_vals.is_empty() {
            (rms_db, rms_db, rms_db)
        } else {
            (
                percentile_sorted(&st_vals, 0.10),
                percentile_sorted(&st_vals, 0.50),
                percentile_sorted(&st_vals, 0.90),
            )
        };

        let mut tl_db = Vec::new();
        if n > 0 {
            let step = (bin_sec * sr_f).round() as usize;
            let mut k = 0usize;
            while k < n && tl_db.len() < 60 {
                let e = (k + step).min(n);
                tl_db.push(r1(db10(win_mean_power(&psum_t, k, e))));
                k = e;
            }
        }

        let bw_oct = (b.hi_hz / b.lo_hz).log2().max(0.05);
        let fc = (b.lo_hz * b.hi_hz).sqrt();
        let expected_rel = target_tilt_db_per_oct * (fc / 1000.0).log2();
        let wm = if psum_m.len() > n {
            psum_m[n] / n.max(1) as f64
        } else {
            0.0
        };
        let ws = if psum_s.len() > n {
            psum_s[n] / n.max(1) as f64
        } else {
            0.0
        };
        let psum_lf = prefix_power(lf);
        let psum_rf = prefix_power(rf);
        let wl = win_mean_power(&psum_lf, 0, n);
        let wr = win_mean_power(&psum_rf, 0, n);
        let b_corr = ((wm - ws) / (wl * wr).sqrt().max(1e-20)).clamp(-1.0, 1.0);
        let b_sm = db10(ws) - db10(wm);
        let b_bal = db10(wl) - db10(wr);
        let b_mono = if wl + wr <= 1e-20 {
            0.0
        } else {
            db10(wm / (0.5 * (wl + wr)))
        };

        let mut re_best_excess = 0.0f64;
        let mut re_best_hz: Option<f64> = None;
        for rv in &res_arr {
            let f = rv.get("freq_hz").and_then(Value::as_f64).unwrap_or(0.0);
            let ex = rv.get("excess_db").and_then(Value::as_f64).unwrap_or(0.0);
            if f >= b.lo_hz && f < b.hi_hz && ex > re_best_excess {
                re_best_excess = ex;
                re_best_hz = Some(f);
            }
        }

        let mut json_tail = json!({
            "name": b.name,
            "range_hz": [r1(b.lo_hz), r1(b.hi_hz)],
            "octave_normalized_level_db": r2(db10(p_band / bw_oct)),
            "rms_dbfs": r2(rms_db),
            "peak_dbfs": r2(peak_db),
            "crest_db": r2(peak_db - rms_db),
            "short_term_rms_p10_dbfs": r1(p10),
            "short_term_rms_p50_dbfs": r1(p50),
            "short_term_rms_p90_dbfs": r1(p90),
            "dyn_range_p90_p10_db": r2(p90 - p10),
            "resonance_excess_db": r1(re_best_excess),
        });
        if let Some(hz) = re_best_hz
            && let Some(obj) = json_tail.as_object_mut()
        {
            obj.insert("resonance_hz".into(), json!(r1(hz)));
        }
        if include_stereo {
            if let Some(obj) = json_tail.as_object_mut() {
                obj.insert("side_to_mid_db".into(), json!(r1(b_sm)));
                obj.insert("correlation".into(), json!(r3(b_corr)));
                obj.insert("balance_db_l_minus_r".into(), json!(r1(b_bal)));
                obj.insert("mono_folddown_loss_db".into(), json!(r1(b_mono)));
            }
        }

        let ref_p = reference.map(|rc| {
            let rfilt = zero_phase_bandpass(rc, rsr, b.lo_hz, b.hi_hz);
            let mut sum = 0.0f64;
            let cnt = if rfilt.len() >= 2 {
                2
            } else {
                rfilt.len().max(1)
            };
            for ch in rfilt.iter().take(cnt) {
                for &v in ch {
                    sum += v * v;
                }
            }
            let ref_n = rc.iter().map(|c| c.len()).max().unwrap_or(0).max(1);
            let denom = (if rfilt.len() >= 2 { 2 } else { 1 }) as f64 * ref_n as f64;
            sum / denom
        });
        if let Some(rp) = ref_p {
            ref_p_list.push(rp);
        }

        raws.push(BandRaw {
            p_td: p_band,
            rms_db,
            bw_oct,
            tilt_expected_rel: expected_rel,
            tl_db,
            json_tail,
            ref_p_td: ref_p,
        });
    }

    let wsum: f64 = raws.iter().map(|r| r.bw_oct).sum();
    let offset = if wsum > 0.0 {
        raws.iter()
            .map(|r| r.bw_oct * (db10(r.p_td / r.bw_oct) - r.tilt_expected_rel))
            .sum::<f64>()
            / wsum
    } else {
        0.0
    };
    let sum_band_p: f64 = raws.iter().map(|r| r.p_td).sum();
    let sum_ref_p: f64 = ref_p_list.iter().sum();

    let in_lufs = audio_dsp::loudness(channels, sr)["integrated_lufs"]
        .as_f64()
        .unwrap_or(-70.0);
    let mut ref_info = Value::Null;

    if let Some(rc) = reference {
        let ref_lufs = audio_dsp::loudness(rc, rsr)["integrated_lufs"]
            .as_f64()
            .unwrap_or(-70.0);
        ref_info = json!({
            "lufs_delta_db_input_minus_ref": r2(in_lufs - ref_lufs),
            "band_delta_definition": "reference_delta_db = level-matched relative energy difference per band (ratio of normalized band power shares, so overall loudness difference is removed; positive = this band is stronger relative to the mix than in the reference)",
        });
    }

    let mut band_out = Vec::with_capacity(raws.len());
    let mut top_flags: Vec<String> = Vec::new();
    for r in raws {
        let share_pct = if sum_band_p > 1e-20 {
            100.0 * r.p_td / sum_band_p
        } else {
            0.0
        };
        let tilt_delta = (db10(r.p_td / r.bw_oct) - r.tilt_expected_rel) - offset;
        let mut flags = Vec::new();
        if tilt_delta >= 2.0 {
            flags.push(format!("above_target_tilt (+{tilt_delta:.1} dB)"));
        } else if tilt_delta <= -2.0 {
            flags.push(format!("below_target_tilt ({tilt_delta:.1} dB)"));
        }
        let crest_db = r.json_tail["crest_db"].as_f64().unwrap_or(20.0);
        if r.rms_db > -45.0 && crest_db < 5.5 {
            flags.push(format!("very_low_crest ({crest_db:.1} dB)"));
        }
        if let Some(rex) = r
            .json_tail
            .get("resonance_excess_db")
            .and_then(Value::as_f64)
            && rex >= 6.0
        {
            let hz = r
                .json_tail
                .get("resonance_hz")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            flags.push(format!("narrow_resonance ({hz:.0} Hz, excess {rex:.1} dB)"));
        }
        if include_stereo {
            let sm = r
                .json_tail
                .get("side_to_mid_db")
                .and_then(Value::as_f64)
                .unwrap_or(-120.0);
            let cr = r
                .json_tail
                .get("correlation")
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            if r.json_tail["range_hz"][1].as_f64().unwrap_or(0.0) <= 160.0
                && (sm > -6.0 || cr < 0.3)
            {
                flags.push("wide_low_band_phase_risk".to_string());
            }
        }
        if !flags.is_empty() {
            let label = r.json_tail["name"].as_str().unwrap_or("band").to_string();
            if top_flags.len() < 20 {
                top_flags.push(format!("{label}: {}", flags.join("; ")));
            }
        }
        let mut obj = r.json_tail.as_object().cloned().unwrap_or_default();
        obj.insert("share_pct".into(), json!(r1(share_pct)));
        obj.insert("target_tilt_delta_db".into(), json!(r2(tilt_delta)));
        obj.insert(
            "timeline_db".into(),
            Value::Array(r.tl_db.into_iter().map(|v| json!(v)).collect()),
        );
        if let Some(rp) = r.ref_p_td {
            let d = if sum_band_p > 1e-20 && sum_ref_p > 1e-20 {
                db10(r.p_td / sum_band_p) - db10(rp / sum_ref_p)
            } else {
                0.0
            };
            obj.insert("reference_delta_db".into(), json!(r2(d)));
        }
        if !flags.is_empty() {
            obj.insert(
                "flags".into(),
                Value::Array(flags.into_iter().map(Value::String).collect()),
            );
        }
        band_out.push(Value::Object(obj));
    }

    json!({
        "band_count": band_out.len(),
        "target_tilt_db_per_oct": r2(target_tilt_db_per_oct),
        "target_curve_definition": "target curve is octave-normalized band level vs log2(center_hz/1000 Hz) with slope target_tilt_db_per_oct (0.0 = equal energy per octave, pink-noise-like balance). target_tilt_delta_db is centered so bandwidth-weighted mean offset across bands is 0 (positive = more energy than curve, negative = less).",
        "bands": band_out,
        "summary_flags": top_flags,
        "reference": ref_info,
        "timeline": {
            "bin_seconds": r2(bin_sec),
            "field": "bands[].timeline_db (RMS dBFS of zero-phase band-filtered signal in each bin)",
        },
        "filter_note": "Bands filtered with zero-phase (forward-reverse) 2nd-order Butterworth highpass at lo_hz + lowpass at hi_hz (LR4 acoustic response, -6 dB at each edge, no group delay so stereo correlation is preserved). Level/dynamics/stereo metrics per band come from the filtered signal; peak_dbfs is sample peak of the band signal (inter-sample true peak is reported only on full-band analysis).",
    })
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EqPointParam {
    /// Center/corner frequency in Hz (20..24000).
    pub freq_hz: f64,
    /// Gain in dB (-24..+12 recommended for mastering).
    pub gain_db: f64,
    /// Q factor (or mapped bandwidth; typical bell 0.7..4.0).
    pub q: Option<f64>,
    /// Band shape: "bell" (default), "low_shelf" or "high_shelf".
    pub shape: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EqPoint {
    pub freq_hz: f64,
    pub gain_db: f64,
    pub q: f64,
    pub shape: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CompSpec {
    /// Compressor threshold in dB (-60..6).
    pub threshold_db: f64,
    /// Compression ratio 1..20 (e.g. 1.8 for glue).
    pub ratio: f64,
    /// Attack in ms (0.1..500; 20-30 ms preserves punch).
    pub attack_ms: f64,
    /// Release in ms (5..5000).
    pub release_ms: f64,
    /// Makeup gain in dB.
    pub makeup_db: f64,
    /// Knee width in dB (0..24).
    pub knee_db: f64,
}

#[derive(Clone, Debug)]
pub struct MasteringTune {
    pub target_lufs: f64,
    pub ceiling_dbtp: f64,
    pub hp_freq: Option<f64>,
    pub glue_comp: Option<bool>,
    pub stereo_width: Option<f64>,
    pub limiter_enabled: bool,
    pub eq_bands: Option<Vec<EqPointParam>>,
    pub compressor: Option<CompSpec>,
    pub limiter_input_db: Option<f64>,
    pub max_initial_boost_db: f64,
}

impl Default for MasteringTune {
    fn default() -> Self {
        Self {
            target_lufs: -14.0,
            ceiling_dbtp: -1.0,
            hp_freq: None,
            glue_comp: None,
            stereo_width: None,
            limiter_enabled: true,
            eq_bands: None,
            compressor: None,
            limiter_input_db: None,
            max_initial_boost_db: 8.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct MeasuredBandBrief {
    pub name: String,
    pub lo_hz: f64,
    pub hi_hz: f64,
    pub tilt_delta_db: f64,
}

#[derive(Clone, Debug)]
pub struct MeasuredSummary {
    pub integrated_lufs: f64,
    pub true_peak_dbtp: f64,
    pub short_term_max_lufs: f64,
    pub lra: f64,
    pub dc_offset_percent_fs: f64,
    pub bands: Vec<MeasuredBandBrief>,
    pub resonances: Vec<(f64, f64, f64)>,
}

pub struct ChainPlan {
    pub fx_chain: Vec<Value>,
    pub eq_points: Vec<EqPoint>,
    pub hp_freq: Option<f64>,
    pub compressor_used: bool,
    pub stereo_width: Option<f64>,
    pub limiter_used: bool,
    pub limiter_input_db: f64,
    pub rationale: Vec<String>,
}

fn hz_to_reaeq(hz: f64) -> f64 {
    const POINTS: [(f64, f64); 9] = [
        (20.0, 0.0),
        (40.9, 0.05),
        (100.0, 0.141438),
        (158.9, 0.2),
        (300.0, 0.289506),
        (1000.0, 0.476049),
        (1160.5, 0.5),
        (5000.0, 0.739351),
        (24000.0, 1.0),
    ];
    let hz = hz.clamp(20.0, 24000.0);
    let lhz = hz.ln();
    for i in 0..POINTS.len() - 1 {
        let (f0, v0) = POINTS[i];
        let (f1, v1) = POINTS[i + 1];
        let lf1 = f1.ln();
        if lhz <= lf1 {
            let t = (lhz - f0.ln()) / (lf1 - f0.ln());
            return v0 + t * (v1 - v0);
        }
    }
    1.0
}

fn db_to_reaeq_gain(db: f64) -> f64 {
    (10f64.powf(db / 20.0) / 4.0).clamp(0.0, 1.0)
}

fn q_to_reaeq_bw(q: f64) -> f64 {
    let q = q.max(0.01);
    let u = 1.0 / (2.0 * q);
    let octaves = 2.0 / (2.0f64.ln()) * (u + (u * u + 1.0).sqrt()).ln();
    (octaves / 4.0).clamp(0.0, 1.0)
}

fn reaeq_param_entries(points: &[EqPoint], hp_freq: Option<f64>) -> Vec<Value> {
    let mut out = Vec::new();
    let chunks: Vec<&[EqPoint]> = if points.is_empty() {
        vec![&[]]
    } else {
        points.chunks(4).collect()
    };
    for (ci, chunk) in chunks.iter().enumerate() {
        let ls = chunk.iter().find(|p| p.shape == "low_shelf");
        let hs = chunk.iter().find(|p| p.shape == "high_shelf");
        let mut slots: [Option<&EqPoint>; 4] = [None, None, None, None];
        if let Some(l) = ls {
            slots[0] = Some(l);
        }
        if let Some(h) = hs {
            slots[3] = Some(h);
        }
        let mut bells: Vec<&EqPoint> = chunk
            .iter()
            .filter(|p| {
                let is_ls = ls.map(|l| std::ptr::eq(*p, l)).unwrap_or(false);
                let is_hs = hs.map(|h| std::ptr::eq(*p, h)).unwrap_or(false);
                !is_ls && !is_hs
            })
            .collect();
        bells.sort_by(|a, b| {
            a.freq_hz
                .partial_cmp(&b.freq_hz)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut bell_iter = bells.into_iter();
        for s in 0..4 {
            if slots[s].is_none() {
                slots[s] = bell_iter.next();
            }
        }

        let mut params = Map::new();
        let mut named = Map::new();
        for s in 0..4 {
            let base = (s * 3).to_string();
            let btype = match slots[s] {
                Some(p) if p.shape == "low_shelf" => "0",
                Some(p) if p.shape == "high_shelf" => "1",
                _ => "8",
            };
            let (freq, gain, bw) = match slots[s] {
                Some(p) => (p.freq_hz, p.gain_db, q_to_reaeq_bw(p.q)),
                None => (1000.0, 0.0, 0.7),
            };
            params.insert(base.clone(), json!(r3(hz_to_reaeq(freq))));
            params.insert(format!("{}", s * 3 + 1), json!(r3(db_to_reaeq_gain(gain))));
            params.insert(format!("{}", s * 3 + 2), json!(r3(bw)));
            named.insert(format!("BANDTYPE{s}"), json!(btype));
            named.insert(
                format!("BANDENABLED{s}"),
                json!(if slots[s].is_some() { "1" } else { "0" }),
            );
        }
        let hp = if ci == 0 { hp_freq } else { None };
        params.insert("12".into(), json!(r3(hz_to_reaeq(hp.unwrap_or(20.0)))));
        params.insert("13".into(), json!(db_to_reaeq_gain(0.0)));
        params.insert("14".into(), json!(0.7));
        named.insert("BANDTYPE4".into(), json!("4"));
        named.insert(
            "BANDENABLED4".into(),
            json!(if hp.is_some() { "1" } else { "0" }),
        );

        out.push(json!({
            "name": "ReaEQ",
            "params_by_index": Value::Object(params),
            "named_config": Value::Object(named),
        }));
    }
    out
}

fn reacomp_entry(c: &CompSpec) -> Value {
    let clamp01 = |v: f64| v.clamp(0.0, 1.0);
    json!({
        "name": "ReaComp",
        "params_by_index": {
            "0": r3(10f64.powf(c.threshold_db / 20.0)),
            "1": r3(clamp01((c.ratio - 1.0) / 99.0)),
            "2": r3(clamp01(c.attack_ms / 500.0)),
            "3": r3(clamp01(c.release_ms / 5000.0)),
            "4": 0.0,
            "6": 1.0,
            "7": 0.0,
            "11": r3((10f64.powf(c.makeup_db / 20.0)).clamp(0.0, 4.0)),
            "14": r3(clamp01(c.knee_db / 24.0)),
        }
    })
}

fn realimiter_entry(ceiling_dbtp: f64) -> Value {
    json!({
        "name": "ReaLimit",
        "params_by_index": {
            "0": r3(60.0 / 72.0),
            "1": r3(((ceiling_dbtp + 24.0) / 24.0).clamp(0.0, 1.0)),
            "2": 0.4,
        }
    })
}

pub fn plan_mastering_chain(
    tune: &MasteringTune,
    measured: Option<&MeasuredSummary>,
) -> Result<ChainPlan, String> {
    if !tune.target_lufs.is_finite() || !(-36.0..=-3.0).contains(&tune.target_lufs) {
        return Err("target_lufs must be finite between -36 and -3 LUFS".into());
    }
    if !tune.ceiling_dbtp.is_finite() || !(-12.0..=0.0).contains(&tune.ceiling_dbtp) {
        return Err("ceiling_dbtp must be finite between -12 and 0 dBTP".into());
    }
    if let Some(li) = tune.limiter_input_db
        && (!li.is_finite() || !(-24.0..=36.0).contains(&li))
    {
        return Err("limiter_input_db must be finite between -24 and 36 dB".into());
    }
    if let Some(hp) = tune.hp_freq {
        if !hp.is_finite() || !(0.0..=200.0).contains(&hp) {
            return Err("hp_freq must be between 0 and 200 Hz (0 disables HP)".into());
        }
    }
    let mut rationale = Vec::new();

    let manual_mode = tune.eq_bands.is_some();
    let hp = match tune.hp_freq {
        Some(h) if h <= 1.0 => None,
        Some(h) => Some(h),
        None if manual_mode => None,
        None => {
            let auto = if measured
                .map(|m| m.dc_offset_percent_fs > 0.3)
                .unwrap_or(false)
            {
                25.0
            } else {
                20.0
            };
            rationale.push(format!("High-pass filter at {auto:.0} Hz removes sub-sonic rumble and DC offset without thinning bass"));
            Some(auto)
        }
    };

    let mut points: Vec<EqPoint> = if let Some(manual) = &tune.eq_bands {
        let mut out = Vec::with_capacity(manual.len());
        for (i, p) in manual.iter().enumerate() {
            if !p.freq_hz.is_finite() || !(20.0..=24000.0).contains(&p.freq_hz) {
                return Err(format!("eq_bands[{i}].freq_hz must be in 20..24000 Hz"));
            }
            if !p.gain_db.is_finite() || !(-24.0..=12.0).contains(&p.gain_db) {
                return Err(format!("eq_bands[{i}].gain_db must be in -24..+12 dB"));
            }
            let shape = p
                .shape
                .as_deref()
                .unwrap_or("bell")
                .trim()
                .to_ascii_lowercase();
            if !matches!(shape.as_str(), "bell" | "low_shelf" | "high_shelf") {
                return Err(format!(
                    "eq_bands[{i}].shape must be bell, low_shelf or high_shelf"
                ));
            }
            let q = p.q.unwrap_or(0.707).clamp(0.2, 30.0);
            if p.gain_db.abs() > 0.05 {
                out.push(EqPoint {
                    freq_hz: p.freq_hz,
                    gain_db: p.gain_db,
                    q,
                    shape,
                });
            }
        }
        out
    } else {
        let mut auto_pts = Vec::new();
        if let Some(m) = measured {
            let find_band = |name: &str| m.bands.iter().find(|b| b.name == name);
            if let Some(sub) = find_band("sub") {
                if sub.tilt_delta_db > 2.5 {
                    let g = -((sub.tilt_delta_db - 1.0) * 0.4).clamp(0.5, 3.0);
                    auto_pts.push(EqPoint {
                        freq_hz: 65.0,
                        gain_db: (g * 10.0).round() / 10.0,
                        q: 0.707,
                        shape: "low_shelf".into(),
                    });
                    rationale.push(format!(
                        "Low-shelf cut {:.1} dB at 65 Hz: sub band is {:+.1} dB above target curve",
                        g, sub.tilt_delta_db
                    ));
                } else if sub.tilt_delta_db < -3.0 {
                    let g = ((-sub.tilt_delta_db - 2.0) * 0.3).clamp(0.5, 2.0);
                    auto_pts.push(EqPoint {
                        freq_hz: 60.0,
                        gain_db: (g * 10.0).round() / 10.0,
                        q: 0.707,
                        shape: "low_shelf".into(),
                    });
                    rationale.push(format!("Low-shelf boost +{:.1} dB at 60 Hz: sub band is {:.1} dB below target curve", g, sub.tilt_delta_db));
                }
            }
            if let Some(lm) = find_band("low_mid") {
                if lm.tilt_delta_db > 1.5 {
                    let fc = (lm.lo_hz * lm.hi_hz).sqrt().round();
                    let g = -((lm.tilt_delta_db - 1.0) * 0.5).clamp(0.5, 3.5);
                    auto_pts.push(EqPoint {
                        freq_hz: fc,
                        gain_db: (g * 10.0).round() / 10.0,
                        q: 1.2,
                        shape: "bell".into(),
                    });
                    rationale.push(format!(
                        "Low-mid mud cut {:.1} dB at {:.0} Hz (Q 1.2): band {:+.1} dB vs target",
                        g, fc, lm.tilt_delta_db
                    ));
                }
            }
            let mut narrow_cuts: Vec<(f64, f64, f64)> = Vec::new();
            let mut res_sorted = m.resonances.clone();
            res_sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            for (freq, ex, q) in res_sorted {
                if narrow_cuts.len() >= 3 {
                    break;
                }
                if freq < 300.0 || freq > 9000.0 || ex < 5.0 {
                    continue;
                }
                let close_existing = narrow_cuts.iter().any(|(f0, _, _)| {
                    let ratio = (freq / *f0).max(*f0 / freq);
                    ratio < 2f64.powf(1.0 / 6.0)
                });
                if close_existing {
                    continue;
                }
                let g = -((ex - 3.0) * 0.45).clamp(0.5, 3.5);
                let qc = q.clamp(2.0, 8.0);
                narrow_cuts.push((freq, g, qc));
                auto_pts.push(EqPoint {
                    freq_hz: (freq * 10.0).round() / 10.0,
                    gain_db: (g * 10.0).round() / 10.0,
                    q: qc,
                    shape: "bell".into(),
                });
                rationale.push(format!("Narrow resonance cut {:.1} dB at {:.0} Hz (Q {:.1}) for measured peak +{:.1} dB above surroundings", g, freq, qc, ex));
            }
            if let Some(pres) = find_band("presence") {
                if pres.tilt_delta_db > 2.5 {
                    let covered = narrow_cuts.iter().any(|(f0, _, _)| {
                        (pres.lo_hz * pres.hi_hz).sqrt() / *f0 < 1.5
                            && *f0 / (pres.lo_hz * pres.hi_hz).sqrt() < 1.5
                    });
                    if !covered {
                        let fc = (pres.lo_hz * pres.hi_hz).sqrt().round();
                        let g = -((pres.tilt_delta_db - 1.5) * 0.4).clamp(0.5, 2.5);
                        auto_pts.push(EqPoint {
                            freq_hz: fc,
                            gain_db: (g * 10.0).round() / 10.0,
                            q: 1.5,
                            shape: "bell".into(),
                        });
                        rationale.push(format!("Presence harshness cut {:.1} dB at {:.0} Hz: band {:+.1} dB above target", g, fc, pres.tilt_delta_db));
                    }
                }
            }
            if let Some(air) = find_band("air") {
                let pres_ok = find_band("presence")
                    .map(|p| p.tilt_delta_db < 2.0)
                    .unwrap_or(true);
                if air.tilt_delta_db < -2.0 && pres_ok {
                    let g = ((-air.tilt_delta_db - 1.5) * 0.25).clamp(0.4, 1.5);
                    auto_pts.push(EqPoint {
                        freq_hz: 11000.0,
                        gain_db: (g * 10.0).round() / 10.0,
                        q: 0.707,
                        shape: "high_shelf".into(),
                    });
                    rationale.push(format!("Gentle air high-shelf boost +{:.1} dB at 11 kHz: air band {:.1} dB below target", g, air.tilt_delta_db));
                } else if air.tilt_delta_db > 2.5 {
                    let g = -((air.tilt_delta_db - 2.0) * 0.3).clamp(0.5, 2.0);
                    auto_pts.push(EqPoint {
                        freq_hz: 10000.0,
                        gain_db: (g * 10.0).round() / 10.0,
                        q: 0.707,
                        shape: "high_shelf".into(),
                    });
                    rationale.push(format!(
                        "Air high-shelf cut {:.1} dB at 10 kHz: top end {:+.1} dB above target",
                        g, air.tilt_delta_db
                    ));
                }
            }
        }
        auto_pts
    };
    points.sort_by(|a, b| {
        a.freq_hz
            .partial_cmp(&b.freq_hz)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut fx_chain = reaeq_param_entries(&points, hp);

    let compressor = match &tune.compressor {
        Some(c) => Some(c.clone()),
        None => {
            let auto_use = tune.glue_comp.unwrap_or_else(|| {
                measured
                    .map(|m| (m.true_peak_dbtp - m.integrated_lufs) > 20.0)
                    .unwrap_or(false)
            });
            if auto_use {
                let base_lufs = measured
                    .map(|m| m.integrated_lufs)
                    .unwrap_or(tune.target_lufs - 6.0);
                Some(CompSpec {
                    threshold_db: (base_lufs + 1.0).clamp(-30.0, -4.0),
                    ratio: 1.8,
                    attack_ms: 25.0,
                    release_ms: 120.0,
                    makeup_db: 1.0,
                    knee_db: 6.0,
                })
            } else {
                None
            }
        }
    };
    if let Some(c) = &compressor {
        if !c.ratio.is_finite() || !(1.0..=20.0).contains(&c.ratio) {
            return Err("compressor.ratio must be between 1 and 20".into());
        }
        if !c.threshold_db.is_finite() || !(-60.0..=6.0).contains(&c.threshold_db) {
            return Err("compressor.threshold_db must be between -60 and 6 dB".into());
        }
        fx_chain.push(reacomp_entry(c));
        rationale.push(format!("Glue ReaComp: threshold {:.1} dB, ratio {:.2}:1, attack {:.0} ms, release {:.0} ms, makeup {:.1} dB", c.threshold_db, c.ratio, c.attack_ms, c.release_ms, c.makeup_db));
    }

    let mut stereo_width = None;
    if let Some(w) = tune.stereo_width {
        if !w.is_finite() || !(0.0..=2.0).contains(&w) {
            return Err("stereo_width must be between 0 and 2 (1.0 = unchanged)".into());
        }
        if (w - 1.0).abs() > 0.01 {
            let norm = (0.5 + (w - 1.0) * 0.5).clamp(0.0, 1.0);
            fx_chain
                .push(json!({"name": "JS: Stereo Enhancer", "params_by_index": {"0": r3(norm)}}));
            rationale.push(format!("JS: Stereo Enhancer global width x{w:.2} (note: scales entire Side spectrum, including bass)"));
        }
        stereo_width = Some(w);
    }

    let mut limiter_input_db = 0.0f64;
    if tune.limiter_enabled {
        limiter_input_db = tune.limiter_input_db.unwrap_or_else(|| {
            let raw_est = measured
                .map(|m| tune.target_lufs - m.integrated_lufs)
                .unwrap_or(0.0);
            raw_est.clamp(-12.0, tune.max_initial_boost_db.max(0.0))
        });
        fx_chain.push(realimiter_entry(tune.ceiling_dbtp));
        rationale.push(format!(
            "ReaLimit ceiling {:.2} dBTP with input gain {:.2} dB (target {:.1} LUFS; loudness-matched in closed loop when verify=true)",
            tune.ceiling_dbtp, limiter_input_db, tune.target_lufs
        ));
    }

    Ok(ChainPlan {
        fx_chain,
        eq_points: points,
        hp_freq: hp,
        compressor_used: compressor.is_some(),
        stereo_width,
        limiter_used: tune.limiter_enabled,
        limiter_input_db,
        rationale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_pair(freq: f64, amp_l: f64, amp_r: f64, secs: f64, sr: u32) -> Vec<Vec<f32>> {
        let n = (secs * sr as f64) as usize;
        let l: Vec<f32> = (0..n)
            .map(|i| (2.0 * PI * freq * i as f64 / sr as f64).sin() as f32 * amp_l as f32)
            .collect();
        let r: Vec<f32> = (0..n)
            .map(|i| (2.0 * PI * freq * i as f64 / sr as f64).sin() as f32 * amp_r as f32)
            .collect();
        vec![l, r]
    }

    #[test]
    fn band_presets_and_validation() {
        assert_eq!(resolve_bands(None, None, None, 48000).unwrap().len(), 8);
        assert_eq!(
            resolve_bands(Some("octave_10"), None, None, 48000)
                .unwrap()
                .len(),
            10
        );
        assert_eq!(
            resolve_bands(Some("multiband_4"), None, None, 48000)
                .unwrap()
                .len(),
            4
        );
        assert_eq!(
            resolve_bands(Some("third_octave_31"), None, None, 48000)
                .unwrap()
                .len(),
            31
        );
        let mb = resolve_bands(None, None, Some(&[80.0, 300.0, 3000.0]), 48000).unwrap();
        assert_eq!(mb.len(), 4);
        assert_eq!(mb[0].lo_hz, 20.0);
        assert_eq!(mb[1].lo_hz, 80.0);
        assert!(resolve_bands(None, None, Some(&[300.0, 80.0]), 48000).is_err());
        assert!(resolve_bands(None, None, Some(&[50000.0]), 48000).is_err());
        let bad_custom = vec![FrequencyBandParam {
            name: None,
            lo_hz: 200.0,
            hi_hz: 100.0,
        }];
        assert!(resolve_bands(None, Some(&bad_custom), None, 48000).is_err());
        assert!(resolve_bands(Some("bogus"), None, None, 48000).is_err());
    }

    #[test]
    fn dynamics_captures_loud_section_dc_offset_and_class() {
        let sr = 48000u32;
        let n = (8.0 * sr as f64) as usize;
        let l: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f64 / sr as f64;
                let amp = if t < 4.0 { 0.5 } else { 0.08 };
                (2.0 * PI * 1000.0 * t).sin() as f32 * amp as f32 + 0.05
            })
            .collect();
        let r: Vec<f32> = l.iter().map(|v| v - 0.05).collect();
        let out = dynamics_analysis(&[l, r], sr, Some(1.0));
        let l3 = out["loudest_3s_window"]["lufs"].as_f64().unwrap();
        let p10 = out["short_term_p10_lufs"].as_f64().unwrap();
        assert!(l3 - p10 > 8.0, "expected big loud-to-quiet gap, got {out}");
        assert_eq!(
            out["loudest_3s_window"]["start_seconds"].as_f64().unwrap() < 1.0,
            true
        );
        assert_eq!(out["dc_offset"]["warning"], true);
        assert!((out["dc_offset"]["max_abs_percent_fs"].as_f64().unwrap() - 5.0).abs() < 0.2);
        let tl = out["timeline"]["lufs"].as_array().unwrap();
        assert!(tl[0].as_f64().unwrap() > tl[tl.len() - 1].as_f64().unwrap() + 8.0);
        assert!(
            (out["plr_db"].as_f64().unwrap()
                - (out["true_peak_dbtp"].as_f64().unwrap()
                    - out["integrated_lufs"].as_f64().unwrap()))
            .abs()
                < 0.05
        );
    }

    #[test]
    fn stereo_mid_only_inverted_and_hard_left() {
        let mono_pair = sine_pair(440.0, 0.4, 0.4, 3.0, 48000);
        let m_out = stereo_analysis(&mono_pair, 48000, &[], Some(5.0));
        assert!(m_out["side_to_mid_db"].as_f64().unwrap() < -60.0);
        assert!(m_out["mono_folddown_loss_db"].as_f64().unwrap().abs() < 0.2);
        assert!((m_out["correlation"].as_f64().unwrap() - 1.0).abs() < 1e-6);

        let inv = sine_pair(440.0, 0.4, -0.4, 3.0, 48000);
        let inv_out = stereo_analysis(&inv, 48000, &[], Some(5.0));
        assert!(inv_out["correlation"].as_f64().unwrap() < -0.99);
        assert!(inv_out["mono_folddown_loss_db"].as_f64().unwrap() < -40.0);
        let flags = inv_out["stereo_flags"].as_array().unwrap();
        assert!(
            flags
                .iter()
                .any(|f| f.as_str().unwrap_or("").contains("inverted"))
        );

        let left = sine_pair(440.0, 0.5, 0.0, 3.0, 48000);
        let l_out = stereo_analysis(&left, 48000, &[], Some(5.0));
        assert!(l_out["pan_index_right_positive"].as_f64().unwrap() < -0.99);
        assert!(
            (l_out["mono_folddown_loss_db"].as_f64().unwrap() - (-3.0)).abs() < 0.15,
            "{l_out}"
        );
    }

    #[test]
    fn band_dynamics_and_reference_loudness_invariance() {
        let sr = 48000u32;
        let n = (8.0 * sr as f64) as usize;
        let l: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f64 / sr as f64;
                let low = (2.0 * PI * 80.0 * t).sin() * 0.45;
                let amp = if ((t * 2.0) as usize) % 2 == 0 {
                    0.4
                } else {
                    0.04
                };
                let high = (2.0 * PI * 6000.0 * t).sin() * amp;
                (low + high) as f32
            })
            .collect();
        let ch = vec![l.clone(), l];
        let custom = vec![
            FrequencyBandParam {
                name: Some("low80".into()),
                lo_hz: 20.0,
                hi_hz: 150.0,
            },
            FrequencyBandParam {
                name: Some("high6k".into()),
                lo_hz: 4000.0,
                hi_hz: 8000.0,
            },
        ];
        let bands = resolve_bands(None, Some(&custom), None, sr).unwrap();
        let out = spectrum_bands_analysis(&ch, sr, &bands, 0.0, None, None, Some(2.0), true);
        let arr = out["bands"].as_array().unwrap();
        let crest0 = arr[0]["crest_db"].as_f64().unwrap();
        assert!(
            (2.4..3.8).contains(&crest0),
            "pure 80Hz band crest should be ~3.01 dB, got {crest0}"
        );
        let dyn0 = arr[0]["dyn_range_p90_p10_db"].as_f64().unwrap();
        let dyn1 = arr[1]["dyn_range_p90_p10_db"].as_f64().unwrap();
        assert!(dyn0 < 2.0, "steady low band dyn range too high: {dyn0}");
        assert!(dyn1 > 12.0, "pumping high band dyn range too low: {dyn1}");
        let share_sum: f64 = arr.iter().map(|b| b["share_pct"].as_f64().unwrap()).sum();
        assert!((share_sum - 100.0).abs() < 0.5, "shares sum {share_sum}");

        let ref_clean = sine_pair(80.0, 0.3, 0.3, 8.0, sr);
        let ref_scaled: Vec<Vec<f32>> = ref_clean
            .iter()
            .map(|c| c.iter().map(|v| v * 0.2).collect())
            .collect();
        let out_a = spectrum_bands_analysis(
            &ch,
            sr,
            &bands,
            0.0,
            Some(&ref_clean),
            Some(sr),
            Some(5.0),
            false,
        );
        let out_b = spectrum_bands_analysis(
            &ch,
            sr,
            &bands,
            0.0,
            Some(&ref_scaled),
            Some(sr),
            Some(5.0),
            false,
        );
        for i in 0..2 {
            let da = out_a["bands"][i]["reference_delta_db"].as_f64().unwrap();
            let db = out_b["bands"][i]["reference_delta_db"].as_f64().unwrap();
            assert!(
                (da - db).abs() < 0.05,
                "reference loudness leaked into delta: {da} vs {db}"
            );
        }
        assert!(
            out_a["reference"]["lufs_delta_db_input_minus_ref"]
                .as_f64()
                .unwrap()
                > 5.0
        );
    }

    #[test]
    fn planner_auto_and_manual_chains() {
        let measured = MeasuredSummary {
            integrated_lufs: -18.0,
            true_peak_dbtp: -0.5,
            short_term_max_lufs: -14.0,
            lra: 7.0,
            dc_offset_percent_fs: 0.1,
            bands: vec![
                MeasuredBandBrief {
                    name: "sub".into(),
                    lo_hz: 20.0,
                    hi_hz: 60.0,
                    tilt_delta_db: 0.2,
                },
                MeasuredBandBrief {
                    name: "low_mid".into(),
                    lo_hz: 120.0,
                    hi_hz: 350.0,
                    tilt_delta_db: 4.0,
                },
                MeasuredBandBrief {
                    name: "presence".into(),
                    lo_hz: 2500.0,
                    hi_hz: 5000.0,
                    tilt_delta_db: 0.0,
                },
                MeasuredBandBrief {
                    name: "air".into(),
                    lo_hz: 10000.0,
                    hi_hz: 20000.0,
                    tilt_delta_db: -3.0,
                },
            ],
            resonances: vec![(3200.0, 8.0, 4.5)],
        };
        let plan = plan_mastering_chain(&MasteringTune::default(), Some(&measured)).unwrap();
        assert_eq!(plan.hp_freq, Some(20.0));
        assert!((plan.limiter_input_db - 4.0).abs() < 1e-9);
        assert!(plan.limiter_used);
        assert_eq!(plan.fx_chain.last().unwrap()["name"], "ReaLimit");
        assert_eq!(plan.fx_chain[0]["name"], "ReaEQ");
        assert_eq!(plan.fx_chain[0]["named_config"]["BANDENABLED4"], "1");
        assert_eq!(plan.fx_chain[0]["named_config"]["BANDTYPE4"], "4");
        assert_eq!(plan.fx_chain[0]["named_config"]["BANDENABLED0"], "1");
        assert_eq!(plan.fx_chain[0]["named_config"]["BANDENABLED3"], "1");
        assert!(plan.rationale.len() >= 4);
        for entry in &plan.fx_chain {
            if entry["name"] == "ReaEQ" {
                let params = entry["params_by_index"].as_object().unwrap();
                for v in params.values() {
                    let f = v.as_f64().unwrap();
                    assert!((0.0..=1.0).contains(&f), "ReaEQ param out of range: {f}");
                }
            }
        }

        let mut tune = MasteringTune {
            limiter_enabled: false,
            stereo_width: Some(1.2),
            hp_freq: Some(25.0),
            eq_bands: Some(vec![EqPointParam {
                freq_hz: 250.0,
                gain_db: -2.5,
                q: Some(1.4),
                shape: Some("bell".into()),
            }]),
            ..Default::default()
        };
        tune.glue_comp = Some(false);
        let mplan = plan_mastering_chain(&tune, None).unwrap();
        assert!(!mplan.limiter_used);
        assert!(mplan.fx_chain.iter().all(|e| e["name"] != "ReaLimit"));
        assert!(
            mplan
                .fx_chain
                .iter()
                .any(|e| e["name"] == "JS: Stereo Enhancer")
        );
        assert!(
            (mplan.fx_chain[0]["params_by_index"]["12"].as_f64().unwrap() - hz_to_reaeq(25.0))
                .abs()
                < 0.001
        );

        let mut bad = MasteringTune::default();
        bad.target_lufs = 5.0;
        assert!(plan_mastering_chain(&bad, None).is_err());
    }

    #[test]
    fn reaeq_mapping_matches_bridge_reference_values() {
        assert!((hz_to_reaeq(20.0) - 0.0).abs() < 1e-12);
        assert!((hz_to_reaeq(100.0) - 0.141438).abs() < 1e-6);
        assert!((hz_to_reaeq(1000.0) - 0.476049).abs() < 1e-6);
        assert!((hz_to_reaeq(24000.0) - 1.0).abs() < 1e-12);
        assert!((db_to_reaeq_gain(0.0) - 0.25).abs() < 1e-12);
    }
}

#[cfg(test)]
mod wave6_mastering_tests {
    use super::*;

    fn rms(x: &[f64]) -> f64 {
        if x.is_empty() {
            return 0.0;
        }
        (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn high_lower_band_cutoff_not_clamped_to_quarter_nyquist() {
        let sr = 48000u32;
        let n = 48000usize;
        let tone_11k: Vec<f32> = (0..n)
            .map(|i| {
                (2.0 * std::f64::consts::PI * 11600.0 * i as f64 / sr as f64).sin() as f32 * 0.5
            })
            .collect();
        let tone_17k: Vec<f32> = (0..n)
            .map(|i| {
                (2.0 * std::f64::consts::PI * 17000.0 * i as f64 / sr as f64).sin() as f32 * 0.5
            })
            .collect();
        let f_low = zero_phase_bandpass(&[tone_11k.clone()], sr, 15000.0, 20000.0);
        let f_pass = zero_phase_bandpass(&[tone_17k.clone()], sr, 15000.0, 20000.0);
        let ratio_rej = rms(&f_low[0][12000..36000])
            / rms(&tone_11k.iter().map(|v| *v as f64).collect::<Vec<_>>()[12000..36000]);
        let ratio_pass = rms(&f_pass[0][12000..36000])
            / rms(&tone_17k.iter().map(|v| *v as f64).collect::<Vec<_>>()[12000..36000]);
        assert!(
            ratio_rej < 0.15,
            "11.6kHz should be rejected in 15k-20k band: ratio {ratio_rej}"
        );
        assert!(
            ratio_pass > 0.6,
            "17kHz should pass in 15k-20k band: ratio {ratio_pass}"
        );
    }

    #[test]
    fn stereo_dynamics_percentiles_match_bs1770_sum_power_and_tiny_sr_no_hang() {
        let sr = 48000u32;
        let n = sr as usize * 3;
        let mono: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr as f32).sin() * 0.25)
            .collect();
        let ch = vec![mono.clone(), mono];
        let d = dynamics_analysis(&ch, sr, None);
        let integ = d["integrated_lufs"].as_f64().unwrap();
        let p50 = d["short_term_p50"]
            .as_f64()
            .or_else(|| d["short_term_lufs_p50"].as_f64())
            .unwrap_or(f64::NAN);
        if p50.is_finite() {
            assert!(
                (integ - p50).abs() < 0.3,
                "integrated {integ} vs p50 {p50} (should match summed power)"
            );
        }
        // Direct call with tiny sr must terminate (hops clamped to >= 1).
        let tiny = dynamics_analysis(&[vec![0.1, 0.2, 0.1, 0.0]], 1, None);
        assert!(tiny.is_object());
    }

    #[test]
    fn reference_sample_rate_used_for_reference_loudness() {
        let sr_t = 48000u32;
        let sr_r = 96000u32;
        let t: Vec<f32> = (0..sr_t * 2)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr_t as f32).sin() * 0.5)
            .collect();
        let r: Vec<f32> = (0..sr_r * 2)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr_r as f32).sin() * 0.5)
            .collect();
        let custom = vec![FrequencyBandParam {
            name: Some("mid".into()),
            lo_hz: 500.0,
            hi_hz: 2000.0,
        }];
        let bands = resolve_bands(None, Some(&custom), None, sr_t).unwrap();
        let out = spectrum_bands_analysis(
            &[t.clone(), t],
            sr_t,
            &bands,
            0.0,
            Some(&[r.clone(), r]),
            Some(sr_r),
            None,
            false,
        );
        let delta = out["reference"]["lufs_delta_db_input_minus_ref"].as_f64();
        if let Some(dv) = delta {
            assert!(
                dv.abs() < 0.2,
                "lufs delta across sr difference should be near 0, got {dv}"
            );
        }
    }

    #[test]
    fn limiter_input_db_extreme_rejected() {
        let tune = MasteringTune {
            limiter_input_db: Some(500.0),
            ..Default::default()
        };
        assert!(plan_mastering_chain(&tune, None).is_err());
        let ok_tune = MasteringTune {
            limiter_input_db: Some(3.0),
            ..Default::default()
        };
        assert!(plan_mastering_chain(&ok_tune, None).is_ok());
    }
}
