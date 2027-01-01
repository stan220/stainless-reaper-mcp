use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde_json::{Value, json};
use std::f64::consts::{FRAC_1_SQRT_2, PI};

pub struct WavData {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl WavData {
    pub fn mono(&self) -> Vec<f32> {
        let n = self.channels.iter().map(|c| c.len()).max().unwrap_or(0);
        let mut out = vec![0.0f32; n];
        for ch in &self.channels {
            for (i, v) in ch.iter().enumerate() {
                out[i] += v / self.channels.len().max(1) as f32;
            }
        }
        out
    }
}

pub fn read_wav(path: &str) -> Result<WavData, String> {
    let data = std::fs::read(path).map_err(|e| format!("Cannot read WAV {path}: {e}"))?;
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(format!("Not a RIFF/WAVE file: {path}"));
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16)> = None;
    let mut raw: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let cid = &data[pos..pos + 4];
        let sz = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let body_start = pos + 8;
        let body_end = (body_start + sz).min(data.len());
        let body = &data[body_start..body_end];
        if cid == b"fmt " && body.len() >= 16 {
            let tag = u16::from_le_bytes([body[0], body[1]]);
            let nch = u16::from_le_bytes([body[2], body[3]]);
            let sr = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let bits = u16::from_le_bytes([body[14], body[15]]);
            let eff_tag = if tag == 0xFFFE && body.len() >= 26 {
                u16::from_le_bytes([body[24], body[25]])
            } else {
                tag
            };
            fmt = Some((eff_tag, nch, sr, bits));
        } else if cid == b"data" {
            raw = Some(body);
        }
        pos = body_start.saturating_add(sz + (sz & 1));
    }
    let (tag, nch, sr, bits) = fmt.ok_or_else(|| format!("Missing fmt chunk in {path}"))?;
    let raw = raw.ok_or_else(|| format!("Missing data chunk in {path}"))?;
    if nch == 0 || !(1_000..=1_536_000).contains(&sr) {
        return Err(format!(
            "Invalid channel count or unrealistic sample rate ({sr}) in {path}"
        ));
    }
    let nch_us = nch as usize;
    let frame_bytes = (bits as usize / 8) * nch_us;
    if frame_bytes == 0 {
        return Err(format!("Unsupported bits per sample: {bits}"));
    }
    let nframes = raw.len() / frame_bytes;
    let mut channels = vec![vec![0.0f32; nframes]; nch_us];
    #[allow(clippy::needless_range_loop)]
    for f in 0..nframes {
        let base = f * frame_bytes;
        for c in 0..nch_us {
            let p = base + c * (bits as usize / 8);
            let v: f64 = match (tag, bits) {
                (3, 32) => f32::from_le_bytes([raw[p], raw[p + 1], raw[p + 2], raw[p + 3]]) as f64,
                (3, 64) => f64::from_le_bytes([
                    raw[p],
                    raw[p + 1],
                    raw[p + 2],
                    raw[p + 3],
                    raw[p + 4],
                    raw[p + 5],
                    raw[p + 6],
                    raw[p + 7],
                ]),
                (1, 16) => i16::from_le_bytes([raw[p], raw[p + 1]]) as f64 / 32768.0,
                (1, 24) => {
                    let u = ((raw[p] as i32) << 8)
                        | ((raw[p + 1] as i32) << 16)
                        | ((raw[p + 2] as i32) << 24);
                    u as f64 / 2_147_483_648.0
                }
                (1, 32) => {
                    i32::from_le_bytes([raw[p], raw[p + 1], raw[p + 2], raw[p + 3]]) as f64
                        / 2_147_483_648.0
                }
                (1, 8) => (raw[p] as f64 - 128.0) / 128.0,
                _ => return Err(format!("Unsupported WAV format tag={tag} bits={bits}")),
            };
            let vf = if v.is_finite() { v } else { 0.0 };
            channels[c][f] = vf as f32;
        }
    }
    Ok(WavData {
        sample_rate: sr,
        channels,
    })
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Biquad {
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

impl Biquad {
    pub(crate) fn process(&mut self, x: f64) -> f64 {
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

pub(crate) fn k_weighting_filters(sr: f64) -> Vec<Biquad> {
    let k = (PI * 1681.974450955533 / sr).tan();
    let vh = 10f64.powf(3.999843853973347 / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let q = 0.7071752369554196;
    let a0 = 1.0 + k / q + k * k;
    let s1 = Biquad {
        b0: (vh + vb * k / q + k * k) / a0,
        b1: 2.0 * (k * k - vh) / a0,
        b2: (vh - vb * k / q + k * k) / a0,
        a1: 2.0 * (k * k - 1.0) / a0,
        a2: (1.0 - k / q + k * k) / a0,
        ..Default::default()
    };
    let k2 = (PI * 38.13547087602444 / sr).tan();
    let q2 = 0.5003130849633587;
    let a02 = 1.0 + k2 / q2 + k2 * k2;
    let s2 = Biquad {
        b0: 1.0 / a02,
        b1: -2.0 / a02,
        b2: 1.0 / a02,
        a1: 2.0 * (k2 * k2 - 1.0) / a02,
        a2: (1.0 - k2 / q2 + k2 * k2) / a02,
        ..Default::default()
    };
    vec![s1, s2]
}

fn lowpass_filter(sr: f64, freq: f64) -> Biquad {
    let w0 = 2.0 * PI * freq / sr;
    let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
    let cosw = w0.cos();
    let a0 = 1.0 + alpha;
    Biquad {
        b0: ((1.0 - cosw) / 2.0) / a0,
        b1: (1.0 - cosw) / a0,
        b2: ((1.0 - cosw) / 2.0) / a0,
        a1: (-2.0 * cosw) / a0,
        a2: (1.0 - alpha) / a0,
        ..Default::default()
    }
}

fn db10(x: f64) -> f64 {
    if x > 1e-20 { 10.0 * x.log10() } else { -120.0 }
}

fn db20(x: f64) -> f64 {
    if x > 1e-10 { 20.0 * x.log10() } else { -120.0 }
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}
fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = (sorted.len() - 1) as f64 * p;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64)
}

fn window_loudness(filt: &[Vec<f64>], start: usize, len: usize) -> f64 {
    let mut power = 0.0;
    for ch in filt {
        let mut s = 0.0;
        let ch_start = start.min(ch.len());
        let ch_end = (start + len).min(ch.len());
        for &v in &ch[ch_start..ch_end] {
            s += v * v;
        }
        power += s / len as f64;
    }
    -0.691 + 10.0 * power.max(1e-20).log10()
}

pub(crate) fn true_peak_4x(x: &[f32]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    let mut max_v = 0.0f64;
    let n = x.len();
    let sinc = |t: f64| -> f64 {
        if t.abs() < 1e-9 {
            1.0
        } else {
            let pt = PI * t;
            pt.sin() / pt
        }
    };
    for &frac in &[0.25f64, 0.5, 0.75] {
        let mut w = [0.0f64; 32];
        for m in -15i32..=16 {
            let lag = frac - m as f64;
            let u = 0.5 + lag / 32.0;
            let blackman = 0.42 - 0.5 * (2.0 * PI * u).cos() + 0.08 * (4.0 * PI * u).cos();
            w[(m + 15) as usize] = sinc(lag) * blackman;
        }
        for i in 0..n {
            let mut acc = 0.0;
            for m in -15i32..=16 {
                let j = (i as i32 + m).clamp(0, n as i32 - 1) as usize;
                acc += x[j] as f64 * w[(m + 15) as usize];
            }
            let a = acc.abs();
            if a > max_v {
                max_v = a;
            }
        }
    }
    max_v
}

pub fn loudness(channels: &[Vec<f32>], sr: u32) -> Value {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut filt: Vec<Vec<f64>> = Vec::with_capacity(channels.len().max(1));
    for ch in channels {
        let mut filters = k_weighting_filters(sr_f);
        let out: Vec<f64> = ch
            .iter()
            .map(|&v| {
                let mut s = v as f64;
                for f in &mut filters {
                    s = f.process(s);
                }
                s
            })
            .collect();
        filt.push(out);
    }
    if filt.is_empty() {
        filt.push(vec![0.0; n]);
    }

    let mut sample_peak = 0.0f64;
    let mut over_0 = 0usize;
    let mut true_peak = 0.0f64;
    for ch in channels {
        for &v in ch {
            let a = (v as f64).abs();
            if a > sample_peak {
                sample_peak = a;
            }
            if a > 1.0 {
                over_0 += 1;
            }
        }
        let tp = true_peak_4x(ch);
        if tp > true_peak {
            true_peak = tp;
        }
    }
    let true_peak = true_peak.max(sample_peak);

    let block = ((0.4 * sr_f).round() as usize).max(1);
    let hop = ((0.1 * sr_f).round() as usize).max(1);
    let mut m_powers: Vec<f64> = Vec::new();
    if n >= block {
        let mut k = 0usize;
        while k + block <= n {
            let l = window_loudness(&filt, k, block);
            if l > -70.0 {
                m_powers.push(l);
            }
            k += hop;
        }
    } else if n > 0 {
        let l = window_loudness(&filt, 0, n);
        if l > -70.0 {
            m_powers.push(l);
        }
    }
    let momentary_max = m_powers.iter().cloned().fold(f64::NEG_INFINITY, f64::max);

    let integrated = if m_powers.is_empty() {
        -70.0
    } else {
        // Convert block loudness back to mean power for exact gating.
        let mean_abs_power: f64 = m_powers
            .iter()
            .map(|&l| 10f64.powf((l + 0.691) / 10.0))
            .sum::<f64>()
            / m_powers.len() as f64;
        let rel_gate = -0.691 + 10.0 * mean_abs_power.log10() - 10.0;
        let gated: Vec<f64> = m_powers
            .iter()
            .copied()
            .filter(|&l| l >= rel_gate)
            .collect();
        if gated.is_empty() {
            -70.0
        } else {
            let mean_p: f64 = gated
                .iter()
                .map(|&l| 10f64.powf((l + 0.691) / 10.0))
                .sum::<f64>()
                / gated.len() as f64;
            -0.691 + 10.0 * mean_p.log10()
        }
    };

    let st_full = ((3.0 * sr_f).round() as usize).max(1);
    let st_len = st_full.min(n).max(1);
    let mut st_vals: Vec<f64> = Vec::new();
    if n >= st_len && n >= block {
        let mut k = 0usize;
        while k + st_len <= n {
            let l = window_loudness(&filt, k, st_len);
            if l > -70.0 {
                st_vals.push(l);
            }
            k += hop;
        }
    }
    let short_term_max = if st_vals.is_empty() {
        m_powers.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
    } else {
        st_vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
    };
    let lra = if st_vals.len() < 2 {
        0.0
    } else {
        let mean_st_p: f64 = st_vals
            .iter()
            .map(|&l| 10f64.powf((l + 0.691) / 10.0))
            .sum::<f64>()
            / st_vals.len() as f64;
        let rel_st = -0.691 + 10.0 * mean_st_p.log10() - 20.0;
        let mut gated: Vec<f64> = st_vals.into_iter().filter(|&l| l >= rel_st).collect();
        if gated.len() < 2 {
            0.0
        } else {
            gated.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            percentile(&gated, 0.95) - percentile(&gated, 0.10)
        }
    };

    let flat_thresh = sample_peak * 10f64.powf(-0.1 / 20.0);
    let mut flat_samples = 0usize;
    if sample_peak > 1e-5 {
        for ch in channels {
            for &v in ch {
                if (v as f64).abs() >= flat_thresh {
                    flat_samples += 1;
                }
            }
        }
    }
    let total_samples = n * channels.len().max(1);
    let flat_top_ratio = if total_samples > 0 && sample_peak > 1e-5 {
        flat_samples as f64 / total_samples as f64
    } else {
        0.0
    };

    let duration = n as f64 / sr_f;
    let silent = sample_peak < 1e-5 || integrated < -69.0;
    let mut out = json!({
        "ok": true,
        "duration": r3(duration),
        "integrated_lufs": r2(if momentary_max.is_finite() { integrated } else { -70.0 }),
        "short_term_max_lufs": r2(if short_term_max.is_finite() { short_term_max } else { -70.0 }),
        "momentary_max_lufs": r2(if momentary_max.is_finite() { momentary_max } else { -70.0 }),
        "loudness_range_lu": r1(lra),
        "sample_peak_dbfs": r2(db20(sample_peak)),
        "true_peak_dbtp": r2(db20(true_peak)),
        "samples_over_0dbfs": over_0,
        "flat_top_ratio": (flat_top_ratio * 10000.0).round() / 10000.0,
        "flat_top_sample_count": flat_samples,
        "silent": silent,
        "method": "ITU-R BS.1770-4 K-weighted loudness with 4x windowed-sinc true peak in native Rust",
    });
    if silent {
        out["note"] = json!("Target output stayed below the silence floor for the measured range.");
    }
    out
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    if n < 2 {
        return 1.0;
    }
    let ma = a[..n].iter().sum::<f64>() / n as f64;
    let mb = b[..n].iter().sum::<f64>() / n as f64;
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
    if va <= 1e-20 || vb <= 1e-20 {
        return 1.0;
    }
    (cov / (va * vb).sqrt()).clamp(-1.0, 1.0)
}

const OCTAVE_CENTERS: [f64; 10] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

const THIRD_OCTAVE_CENTERS: [f64; 31] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0, 16000.0, 20000.0,
];

pub(crate) fn band_power(psd: &[f64], bin_hz: f64, lo: f64, hi: f64) -> f64 {
    let bins = psd.len();
    let k0 = ((lo / bin_hz).ceil() as usize).max(1);
    let k1 = ((hi / bin_hz).floor() as usize).min(bins.saturating_sub(2));
    if k1 < k0 || k0 >= bins {
        return 0.0;
    }
    let mut sum = 0.0;
    for &p in &psd[k0..=k1] {
        if p.is_finite() && p > 0.0 {
            sum += p;
        }
    }
    sum
}

pub(crate) fn compute_psd(channels: &[Vec<f32>], sr: u32, n_fft: usize, max_frames: usize) -> (Vec<f64>, f64) {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let n_fft = n_fft.max(256);
    let bins = n_fft / 2;
    if n < 256 {
        return (vec![0.0; bins], sr_f / n_fft as f64);
    }
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let win: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n_fft - 1) as f64).cos())
        .collect();
    let wsum2: f64 = win.iter().map(|w| w * w).sum();
    let mut psd = vec![0.0f64; bins];
    let frame_span = n.saturating_sub(n_fft);
    let max_frames = max_frames.max(1);
    let mut frames = 0usize;
    for idx in 0..max_frames {
        let start = if max_frames == 1 || frame_span == 0 {
            0
        } else {
            idx * frame_span / (max_frames - 1)
        };
        let actual_start = start.min(frame_span);
        let mut l_buf = vec![Complex::new(0.0, 0.0); n_fft];
        let mut r_buf = vec![Complex::new(0.0, 0.0); n_fft];
        for j in 0..n_fft {
            let lv = channels
                .first()
                .and_then(|c| c.get(actual_start + j))
                .copied()
                .unwrap_or(0.0) as f64;
            let rv = if channels.len() >= 2 {
                channels[1].get(actual_start + j).copied().unwrap_or(0.0) as f64
            } else {
                lv
            };
            l_buf[j] = Complex::new(lv * win[j], 0.0);
            r_buf[j] = Complex::new(rv * win[j], 0.0);
        }
        fft.process(&mut l_buf);
        fft.process(&mut r_buf);
        for k in 1..bins {
            let pl = l_buf[k].re * l_buf[k].re + l_buf[k].im * l_buf[k].im;
            let pr = r_buf[k].re * r_buf[k].re + r_buf[k].im * r_buf[k].im;
            psd[k] += 2.0 * 0.5 * (pl + pr) / (n_fft as f64 * wsum2);
        }
        frames += 1;
        if frame_span == 0 {
            break;
        }
    }
    if frames > 1 {
        for v in &mut psd {
            *v /= frames as f64;
        }
    }
    (psd, sr_f / n_fft as f64)
}

pub fn spectrum(channels: &[Vec<f32>], sr: u32) -> Value {
    spectrum_with_resolution(channels, sr, "1/1")
}

#[allow(clippy::needless_range_loop)]
pub fn spectrum_with_resolution(channels: &[Vec<f32>], sr: u32, resolution: &str) -> Value {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut sum_l = 0.0f64;
    let mut sum_r = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut sample_peak = 0.0f64;
    let mono_len = if channels.len() >= 2 {
        channels[0].len().min(channels[1].len())
    } else {
        n
    };
    let mut left_f: Vec<f64> = Vec::with_capacity(mono_len);
    let mut right_f: Vec<f64> = Vec::with_capacity(mono_len);
    let mut lp_l = lowpass_filter(sr_f, 150.0);
    let mut lp_r = lowpass_filter(sr_f, 150.0);
    let mut ll: Vec<f64> = Vec::with_capacity(mono_len);
    let mut lr: Vec<f64> = Vec::with_capacity(mono_len);

    for i in 0..n {
        let l = channels
            .first()
            .and_then(|c| c.get(i))
            .copied()
            .unwrap_or(0.0) as f64;
        let r = if channels.len() >= 2 {
            channels[1].get(i).copied().unwrap_or(0.0) as f64
        } else {
            l
        };
        sum_l += l * l;
        sum_r += r * r;
        sum_sq += 0.5 * (l * l + r * r);
        sample_peak = sample_peak.max(l.abs()).max(r.abs());
        if i < mono_len {
            left_f.push(l);
            right_f.push(r);
            ll.push(lp_l.process(l));
            lr.push(lp_r.process(r));
        }
    }

    let silent = sample_peak < 1e-5 || n < 64;
    let corr = pearson(&left_f, &right_f);
    let mut mid_e = 0.0;
    let mut side_e = 0.0;
    for i in 0..mono_len {
        let m = 0.5 * (left_f[i] + right_f[i]);
        let s = 0.5 * (left_f[i] - right_f[i]);
        mid_e += m * m;
        side_e += s * s;
    }
    let side_mid = db10(side_e.max(1e-20) / mid_e.max(1e-20));
    let bal = db10(sum_l.max(1e-20) / sum_r.max(1e-20));
    let low_corr = pearson(&ll, &lr);
    let rms = (sum_sq / n.max(1) as f64).sqrt();

    let mut out = json!({
        "ok": true,
        "duration": r3(n as f64 / sr_f),
        "rms_dbfs": r1(db20(rms)),
        "correlation": r3(corr),
        "low_correlation": r3(low_corr),
        "side_to_mid_db": r1(side_mid),
        "balance_db": r1(bal),
        "silent": silent,
    });
    if silent || n < 256 {
        out["note"] = json!(if n < 256 {
            "The measured range is too short for a spectrum (needs at least 256 samples)."
        } else {
            "The target is silent."
        });
        return out;
    }

    let (psd, bin_hz) = compute_psd(channels, sr, 4096, 96);
    let bins = psd.len();

    let centers: Vec<f64> = match resolution {
        "1/3" => THIRD_OCTAVE_CENTERS.to_vec(),
        "1/6" => {
            let mut v = Vec::new();
            for k in 0..=64 {
                let c = 20.0 * 2f64.powf(k as f64 / 6.0);
                if c > 20_000.0 {
                    break;
                }
                v.push((c * 10.0).round() / 10.0);
            }
            v
        }
        _ => OCTAVE_CENTERS.to_vec(),
    };
    let half_edge = if resolution == "1/3" {
        2f64.powf(1.0 / 6.0)
    } else if resolution == "1/6" {
        2f64.powf(1.0 / 12.0)
    } else {
        2.0f64.sqrt()
    };
    let mut bands = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for &c in &centers {
        let lo = c / half_edge;
        let hi = c * half_edge;
        if lo >= sr_f / 2.0 {
            continue;
        }
        let sum = band_power(&psd, bin_hz, lo, hi);
        let level = db10(sum);
        bands.push(
            json!({ "hz": c, "center_hz": c, "dbfs": r1(level), "dbfs_exact": level, "lo_hz": r1(lo), "hi_hz": r1(hi) }),
        );
        if (63.0..=8000.0).contains(&c) && sum > 1e-20 {
            xs.push((c / 1000.0).log2());
            ys.push(level);
        }
    }

    let mut centroid_num = 0.0;
    let mut centroid_den = 0.0;
    for k in 1..bins {
        let f = k as f64 * bin_hz;
        if f < 20.0 || f > 20_000.0 {
            continue;
        }
        let power = psd[k].max(0.0);
        centroid_num += f * power;
        centroid_den += power;
    }
    let centroid = if centroid_den > 1e-20 {
        centroid_num / centroid_den
    } else {
        0.0
    };

    let zone_defs: [(&str, f64, f64); 5] = [
        ("sub", 20.0, 120.0),
        ("low_mid", 120.0, 400.0),
        ("mid", 400.0, 2000.0),
        ("presence", 2000.0, 5000.0),
        ("air", 5000.0, 20000.0),
    ];
    let total_zone_power = band_power(&psd, bin_hz, 20.0, (20_000.0f64).min(sr_f / 2.0)).max(1e-20);
    let mut zones = serde_json::Map::new();
    for (name, lo, hi) in zone_defs {
        if lo >= sr_f / 2.0 {
            continue;
        }
        let p = band_power(&psd, bin_hz, lo, hi.min(sr_f / 2.0));
        zones.insert(
            name.to_string(),
            json!({
                "range_hz": [lo, hi],
                "dbfs": r1(db10(p)),
                "dbfs_exact": db10(p),
                "share_pct": r1(100.0 * p / total_zone_power),
            }),
        );
    }

    let tilt = if xs.len() >= 2 {
        let mx = xs.iter().sum::<f64>() / xs.len() as f64;
        let my = ys.iter().sum::<f64>() / ys.len() as f64;
        let mut num = 0.0;
        let mut den = 0.0;
        for i in 0..xs.len() {
            num += (xs[i] - mx) * (ys[i] - my);
            den += (xs[i] - mx) * (xs[i] - mx);
        }
        if den > 1e-12 { num / den } else { 0.0 }
    } else {
        0.0
    };

    out["bands"] = json!(bands);
    out["resolution"] = json!(if matches!(resolution, "1/3" | "1/6") {
        resolution
    } else {
        "1/1"
    });
    out["centroid_hz"] = json!((centroid * 10.0).round() / 10.0);
    out["tilt_db_per_octave"] = json!(r1(tilt));
    out["perceptual_zones"] = Value::Object(zones);
    out
}

pub fn hop_energy(samples: &[f32], hop: usize) -> Vec<f64> {
    if hop == 0 {
        return Vec::new();
    }
    let nh = samples.len() / hop;
    (0..nh)
        .map(|k| {
            samples[k * hop..(k + 1) * hop]
                .iter()
                .map(|&v| (v as f64) * (v as f64))
                .sum()
        })
        .collect()
}

pub fn detect_onsets_energy(
    energy: &[f64],
    sr: u32,
    hop: usize,
    sensitivity: f64,
    min_gap_s: f64,
) -> Vec<(f64, f64)> {
    let nh = energy.len();
    if nh == 0 {
        return Vec::new();
    }
    let mut flux = vec![0.0f64; nh];
    flux[0] = energy[0];
    for k in 1..nh {
        flux[k] = (energy[k] - energy[k - 1]).max(0.0);
    }
    let mut pref = vec![0.0f64; nh + 1];
    for k in 0..nh {
        pref[k + 1] = pref[k] + flux[k];
    }
    let mut onsets = Vec::new();
    let mut last = -1e9;
    let win = 16usize;
    for k in 0..nh.saturating_sub(1) {
        let lo = k.saturating_sub(win);
        let hi = (k + win + 1).min(nh);
        let local = (pref[hi] - pref[lo]) / (hi - lo) as f64;
        let t = k as f64 * hop as f64 / sr as f64;
        if flux[k] > local * sensitivity + 1e-12
            && (k == 0 || flux[k] >= flux[k - 1])
            && flux[k] >= flux[k + 1]
            && t - last >= min_gap_s
        {
            onsets.push((t, flux[k]));
            last = t;
        }
    }
    onsets
}

pub fn detect_onsets(
    samples: &[f32],
    sr: u32,
    hop: usize,
    sensitivity: f64,
    min_gap_s: f64,
) -> Vec<(f64, f64)> {
    let e = hop_energy(samples, hop);
    detect_onsets_energy(&e, sr, hop, sensitivity, min_gap_s)
}

fn median(vals: &mut [f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = vals.len();
    if n % 2 == 1 {
        Some(vals[n / 2])
    } else {
        Some(0.5 * (vals[n / 2 - 1] + vals[n / 2]))
    }
}

fn round_n(x: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    (x * p).round() / p
}

fn band_energies_zc(samples: &[f32], sr: u32, hop: usize) -> (Vec<f64>, Vec<f64>, Vec<usize>) {
    let a_lo = (-2.0 * PI * 200.0 / sr as f64).exp();
    let a_hi = (-2.0 * PI * 2000.0 / sr as f64).exp();
    let b_lo = 1.0 - a_lo;
    let b_hi = 1.0 - a_hi;
    let nh = samples.len() / hop;
    let mut lo_e = vec![0.0; nh];
    let mut hi_e = vec![0.0; nh];
    let mut zc = vec![0usize; nh];
    let (mut ylo, mut yhi, mut prev) = (0.0f64, 0.0f64, 0.0f32);
    for k in 0..nh {
        let mut slo = 0.0;
        let mut shi = 0.0;
        let mut c = 0usize;
        for &v in &samples[k * hop..(k + 1) * hop] {
            let vf = v as f64;
            ylo = b_lo * vf + a_lo * ylo;
            yhi = b_hi * vf + a_hi * yhi;
            let h = vf - yhi;
            slo += ylo * ylo;
            shi += h * h;
            if (v > 0.0 && prev <= 0.0) || (v < 0.0 && prev >= 0.0) {
                c += 1;
            }
            prev = v;
        }
        lo_e[k] = slo;
        hi_e[k] = shi;
        zc[k] = c;
    }
    (lo_e, hi_e, zc)
}

fn onset_decay_ratio(
    energy: &[f64],
    onset_hop: usize,
    sr: u32,
    hop: usize,
    next_gap_s: Option<f64>,
) -> Option<f64> {
    let (a0, mut a1): (f64, f64) = (0.010, 0.060);
    let (mut t0, mut t1): (f64, f64) = (0.150, 0.220);
    if let Some(gap) = next_gap_s {
        a1 = a1.min(0.40 * gap);
        t0 = t0.min(0.60 * gap);
        t1 = t1.min(0.90 * gap);
        if a1 <= a0 || t1 <= t0 {
            return None;
        }
    }
    let win_mean = |w0: f64, w1: f64| -> Option<f64> {
        let k0 = onset_hop + (w0 * sr as f64 / hop as f64) as usize;
        let k1 = (k0 + 1).max(onset_hop + (w1 * sr as f64 / hop as f64) as usize);
        if k1 > energy.len() || k0 >= k1 {
            return None;
        }
        Some(energy[k0..k1].iter().sum::<f64>() / (k1 - k0) as f64)
    };
    let att = win_mean(a0, a1)?;
    let tail = win_mean(t0, t1)?;
    if att <= 0.0 { None } else { Some(tail / att) }
}

fn sixteenths_per_bar(num: i64, den: i64) -> usize {
    let n = num as f64 * 16.0 / den.max(1) as f64;
    if n.fract() == 0.0 && n >= 1.0 {
        n as usize
    } else {
        16
    }
}

fn bar_grid(bar_steps: &[(usize, f64)], grid: usize) -> String {
    let mut cells = vec!['.'; grid];
    if bar_steps.is_empty() {
        return cells.iter().collect();
    }
    let mut strengths: Vec<f64> = bar_steps.iter().map(|&(_, s)| s).collect();
    let med = median(&mut strengths).unwrap_or(0.0);
    let cut = if med != 0.0 { 2.0 * med } else { f64::INFINITY };
    for &(idx, s) in bar_steps {
        if idx < grid {
            let mark = if s >= cut { 'X' } else { 'x' };
            if cells[idx] != 'X' {
                cells[idx] = mark;
            }
        }
    }
    cells.iter().collect()
}

const VEC_KEYS: [&str; 7] = [
    "density_hz",
    "ioi_cv",
    "decay_ratio",
    "silence_ratio",
    "rms_db",
    "low_ratio",
    "bright_ratio",
];

fn sigma_floor(k: &str) -> f64 {
    match k {
        "density_hz" => 0.25,
        "ioi_cv" | "decay_ratio" | "silence_ratio" => 0.03,
        "rms_db" => 1.0,
        _ => 0.02,
    }
}

fn row_val(row: &Value, k: &str) -> Option<f64> {
    row.get(k).and_then(|v| v.as_f64())
}

fn bar_vectors(rows: &[Value]) -> Vec<Vec<f64>> {
    let mut stats: Vec<(f64, f64)> = Vec::new();
    for &k in &VEC_KEYS {
        let vals: Vec<f64> = rows.iter().filter_map(|r| row_val(r, k)).collect();
        if vals.is_empty() {
            stats.push((0.0, 1.0));
        } else {
            let m = vals.iter().sum::<f64>() / vals.len() as f64;
            let var = vals.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / vals.len() as f64;
            stats.push((m, var.sqrt().max(sigma_floor(k))));
        }
    }
    rows.iter()
        .map(|r| {
            stats
                .iter()
                .zip(VEC_KEYS.iter())
                .map(|(&(m, s), &k)| (row_val(r, k).unwrap_or(m) - m) / s)
                .collect()
        })
        .collect()
}

fn euclid(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f64>()
        .sqrt()
}

fn cos_sim(a: &[f64], b: &[f64]) -> f64 {
    let na = a.iter().map(|x| x * x).sum::<f64>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f64>().sqrt();
    if na == 0.0 || nb == 0.0 {
        return if na == nb { 1.0 } else { 0.0 };
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum::<f64>() / (na * nb)
}

#[allow(clippy::too_many_arguments)]
pub fn profile_bars(
    samples: &[f32],
    sr: u32,
    tempo: f64,
    bars: usize,
    start_bar: i64,
    origin_hops: i64,
    num: i64,
    den: i64,
) -> Vec<Value> {
    let hop = 512usize;
    let bar_s = 60.0 / tempo * (num as f64) * 4.0 / den as f64;
    let grid = sixteenths_per_bar(num, den);
    let step_s = bar_s / grid as f64;
    let energy = hop_energy(samples, hop);
    let (lo_e, hi_e, zc) = band_energies_zc(samples, sr, hop);
    let onsets = detect_onsets_energy(&energy, sr, hop, 1.6, 0.05);
    let ohops: Vec<i64> = onsets
        .iter()
        .map(|&(t, _)| (t * sr as f64 / hop as f64).round() as i64)
        .collect();
    let next_gap: std::collections::HashMap<i64, f64> = ohops
        .iter()
        .enumerate()
        .map(|(i, &oh)| {
            let g = if i + 1 < ohops.len() {
                Some((ohops[i + 1] - oh) as f64 * hop as f64 / sr as f64)
            } else {
                None
            };
            (oh, g.unwrap_or(-1.0))
        })
        .collect();

    let mut nz: Vec<f64> = energy.iter().copied().filter(|&e| e > 0.0).collect();
    nz.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let loud_ref = if nz.is_empty() {
        0.0
    } else {
        nz[(nz.len() as f64 * 0.95) as usize % nz.len()]
    };
    let silence_thresh = loud_ref * 1e-3;

    let mut per_bar: std::collections::HashMap<i64, Vec<(usize, f64, f64)>> =
        std::collections::HashMap::new();
    for &(t, s) in &onsets {
        let gi = ((t + origin_hops as f64 * hop as f64 / sr as f64) / step_s).round() as i64;
        let b = gi.div_euclid(grid as i64);
        per_bar
            .entry(b)
            .or_default()
            .push(((gi.rem_euclid(grid as i64)) as usize, s, t));
    }

    let mut rows = Vec::new();
    for b in start_bar..start_bar + bars as i64 {
        let t0 = b as f64 * bar_s;
        let t1 = t0 + bar_s;
        let k1 = (t1 * sr as f64 / hop as f64) as i64 - origin_hops;
        let mut k0 = (t0 * sr as f64 / hop as f64) as i64 - origin_hops;
        if k1 <= 0 {
            continue;
        }
        if k0 < 0 {
            k0 = 0;
        }
        if k0 >= energy.len() as i64 || k1 as usize > energy.len() || k1 <= k0 {
            break;
        }
        let seg = &energy[k0 as usize..k1 as usize];
        let empty_entry: [(usize, f64, f64); 0] = [];
        let bar_vec: &[(usize, f64, f64)] = per_bar
            .get(&b)
            .map(|v| v.as_slice())
            .unwrap_or(&empty_entry);
        let mut b_on: Vec<(f64, f64)> = bar_vec.iter().map(|&(_, s, t)| (t, s)).collect();
        b_on.sort_by(|a, c| a.0.partial_cmp(&c.0).unwrap_or(std::cmp::Ordering::Equal));

        let density = b_on.len() as f64 / bar_s;
        let iois: Vec<f64> = b_on.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let ioi_cv = if iois.len() >= 2 {
            let m = iois.iter().sum::<f64>() / iois.len() as f64;
            let var = iois.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / iois.len() as f64;
            if m > 0.0 { Some(var.sqrt() / m) } else { None }
        } else {
            None
        };

        let mut decays: Vec<f64> = Vec::new();
        for &(t, _) in &b_on {
            let oh = (t * sr as f64 / hop as f64).round() as i64;
            let ng = next_gap.get(&oh).copied().filter(|&g| g >= 0.0);
            if let Some(r) = onset_decay_ratio(&energy, oh.max(0) as usize, sr, hop, ng) {
                decays.push(r.min(4.0));
            }
        }
        let decay_ratio = median(&mut decays);

        let mean_e = seg.iter().sum::<f64>() / seg.len() as f64;
        let peak_e = seg.iter().cloned().fold(0.0f64, f64::max);
        let silence_ratio =
            seg.iter().filter(|&&e| e < silence_thresh).count() as f64 / seg.len() as f64;
        let lo: f64 = lo_e[k0 as usize..k1 as usize].iter().sum();
        let hi: f64 = hi_e[k0 as usize..k1 as usize].iter().sum();
        let tot: f64 = seg.iter().sum();
        let low_ratio = if tot > 0.0 { lo / tot } else { 0.0 };
        let bright = if tot > 0.0 { hi / tot } else { 0.0 };
        let zcr = zc[k0 as usize..k1 as usize].iter().sum::<usize>() as f64
            / seg.len() as f64
            / hop as f64
            * sr as f64;
        let steps_grid: Vec<(usize, f64)> = bar_vec.iter().map(|&(gi, s, _)| (gi, s)).collect();

        rows.push(json!({
            "bar": b + 1,
            "n_onsets": b_on.len(),
            "density_hz": round_n(density, 2),
            "ioi_cv": ioi_cv.map(|v| round_n(v, 3)),
            "decay_ratio": decay_ratio.map(|v| round_n(v, 3)),
            "silence_ratio": round_n(silence_ratio, 3),
            "rms_db": round_n(db10(mean_e / hop as f64), 1),
            "crest_db": round_n(db10(if mean_e > 0.0 { peak_e / mean_e } else { 1.0 }), 1),
            "low_ratio": round_n(low_ratio, 3),
            "bright_ratio": round_n(bright, 3),
            "zcr_hz": zcr.round(),
            "grid": bar_grid(&steps_grid, grid),
        }));
    }
    rows
}

pub fn find_boundaries(rows: &[Value], threshold: f64) -> Vec<i64> {
    let vecs = bar_vectors(rows);
    if vecs.len() < 3 {
        return Vec::new();
    }
    let mut dists = vec![0.0f64];
    for i in 1..vecs.len() {
        dists.push(euclid(&vecs[i], &vecs[i - 1]));
    }
    let mut out = Vec::new();
    for i in 1..dists.len() {
        let left = dists[i - 1];
        let right = if i + 1 < dists.len() {
            dists[i + 1]
        } else {
            0.0
        };
        if dists[i] >= threshold && dists[i] >= left && dists[i] >= right {
            out.push(rows[i]["bar"].as_i64().unwrap_or((i + 1) as i64));
        }
    }
    out
}

pub fn segment_and_group(rows: &[Value], bounds: &[i64]) -> Vec<Value> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut segs: Vec<(i64, i64)> = Vec::new();
    let first_bar = rows[0]["bar"].as_i64().unwrap_or(1);
    let mut start = first_bar;
    for r in &rows[1..] {
        let rb = r["bar"].as_i64().unwrap_or(0);
        if bounds.contains(&rb) {
            segs.push((start, rb - 1));
            start = rb;
        }
    }
    let last_bar = rows.last().and_then(|r| r["bar"].as_i64()).unwrap_or(start);
    segs.push((start, last_bar));

    let vecs = bar_vectors(rows);
    let by_bar: std::collections::HashMap<i64, &Vec<f64>> = rows
        .iter()
        .zip(vecs.iter())
        .map(|(r, v)| (r["bar"].as_i64().unwrap_or(0), v))
        .collect();
    let dim = VEC_KEYS.len();
    let mut means: Vec<Vec<f64>> = Vec::new();
    for &(s0, s1) in &segs {
        let mut mv = vec![0.0f64; dim];
        let mut n = 0usize;
        for b in s0..=s1 {
            if let Some(v) = by_bar.get(&b) {
                for k in 0..dim {
                    mv[k] += v[k];
                }
                n += 1;
            }
        }
        if n > 0 {
            for v in &mut mv {
                *v /= n as f64;
            }
        }
        means.push(mv);
    }
    let mut labels: Vec<String> = Vec::new();
    let mut reps: Vec<(String, Vec<f64>)> = Vec::new();
    for mv in &means {
        let mut found: Option<String> = None;
        for (lab, rv) in &reps {
            if cos_sim(mv, rv) >= 0.90 {
                found = Some(lab.clone());
                break;
            }
        }
        let lab = match found {
            Some(l) => l,
            None => {
                let l = ((b'A' + reps.len() as u8) as char).to_string();
                reps.push((l.clone(), mv.clone()));
                l
            }
        };
        labels.push(lab);
    }
    segs.iter()
        .zip(labels.iter())
        .map(|(&(s0, s1), l)| json!({"start_bar": s0, "end_bar": s1, "label": l}))
        .collect()
}

#[derive(Debug, Clone)]
pub struct RppItem {
    pub source: String,
    pub position: f64,
    pub length: Option<f64>,
}

pub struct RppTrackInfo {
    pub tempo: f64,
    pub meter_num: i64,
    pub meter_den: i64,
    pub items: Vec<RppItem>,
}

fn strip_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn parse_rpp_track(text: &str, track_name: &str, rpp_dir: &str) -> RppTrackInfo {
    let mut tempo = 120.0;
    let mut num = 4i64;
    let mut den = 4i64;
    for raw in text.lines() {
        let l = raw.trim();
        if let Some(rest) = l.strip_prefix("TEMPO ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let Some(t) = parts.first().and_then(|s| s.parse::<f64>().ok()) {
                tempo = t;
            }
            if parts.len() >= 3
                && let (Ok(n), Ok(d)) = (parts[1].parse::<i64>(), parts[2].parse::<i64>())
                && n >= 1
                && d >= 1
            {
                num = n;
                den = d;
            }
            break;
        }
    }

    let mut items = Vec::new();
    let mut in_track = false;
    let mut track_depth = 0i32;
    let mut depth = 0i32;
    let mut in_item = false;
    let mut item_pos: Option<f64> = None;
    let mut item_len: Option<f64> = None;
    let mut item_src: Option<String> = None;
    let mut found_track = false;

    let flush_item = |pos: &mut Option<f64>,
                      len: &mut Option<f64>,
                      src: &mut Option<String>,
                      items: &mut Vec<RppItem>| {
        if let (Some(p), Some(file)) = (pos.take(), src.take()) {
            let path = if std::path::Path::new(&file).is_absolute() {
                file
            } else {
                std::path::Path::new(rpp_dir)
                    .join(&file)
                    .to_string_lossy()
                    .to_string()
            };
            items.push(RppItem {
                source: path,
                position: p,
                length: len.take(),
            });
        }
        *len = None;
    };

    for raw in text.lines() {
        let t = raw.trim();
        if !found_track {
            if !in_track {
                if t.starts_with("<TRACK ") || t == "<TRACK" {
                    in_track = true;
                    track_depth = depth + 1;
                    depth += 1;
                } else if t.starts_with('<') && !t.ends_with('>') {
                    depth += 1;
                } else if t == ">" {
                    depth -= 1;
                }
                continue;
            } else {
                if depth == track_depth && t.starts_with("NAME ") {
                    let nm = strip_quotes(t.trim_start_matches("NAME "));
                    if nm.trim() == track_name {
                        found_track = true;
                    } else {
                        in_track = false;
                    }
                }
                if t.starts_with('<') && !t.ends_with('>') {
                    depth += 1;
                } else if t == ">" {
                    depth -= 1;
                    if depth < track_depth {
                        in_track = false;
                    }
                }
                continue;
            }
        }

        if found_track {
            if t.starts_with("<ITEM") {
                in_item = true;
                item_pos = None;
                item_len = None;
                item_src = None;
            } else if in_item {
                if t.starts_with("POSITION ") {
                    item_pos = t
                        .trim_start_matches("POSITION ")
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok());
                } else if t.starts_with("LENGTH ") {
                    item_len = t
                        .trim_start_matches("LENGTH ")
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok());
                } else if t.starts_with("FILE ") {
                    item_src = Some(strip_quotes(t.trim_start_matches("FILE ")));
                }
            }
            if t.starts_with('<') && !t.ends_with('>') {
                depth += 1;
            } else if t == ">" {
                if in_item && depth == track_depth + 1 {
                    flush_item(&mut item_pos, &mut item_len, &mut item_src, &mut items);
                    in_item = false;
                }
                depth -= 1;
                if depth < track_depth {
                    break;
                }
            }
        }
    }

    RppTrackInfo {
        tempo,
        meter_num: num,
        meter_den: den,
        items,
    }
}

pub fn riff_grid(
    rpp_path: &str,
    track_name: &str,
    bars: i64,
    start_bar: i64,
    grid: usize,
    keep_pct: f64,
    offset_steps: i64,
) -> Result<Value, String> {
    if !(1..=128).contains(&bars) {
        return Err("bars must be 1..128".into());
    }
    if start_bar < 0 {
        return Err("start_bar must be >= 0".into());
    }
    if !(1..=64).contains(&grid) {
        return Err("grid must be 1..64".into());
    }
    if !(0.0..=100.0).contains(&keep_pct) {
        return Err("keep_pct must be 0..100".into());
    }
    let text = std::fs::read_to_string(rpp_path)
        .map_err(|e| format!("Cannot read project {rpp_path}: {e}"))?;
    let rpp_dir = std::path::Path::new(rpp_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".into());
    let proj = parse_rpp_track(&text, track_name, &rpp_dir);
    if proj.items.is_empty() {
        return Err(format!(
            "no audio items on track {track_name:?} in {rpp_path}"
        ));
    }
    let it = &proj.items[0];
    let wav = read_wav(&it.source)?;
    let mono = wav.mono();
    let onsets = detect_onsets(&mono, wav.sample_rate, 512, 1.6, 0.05);
    let mut times: Vec<f64> = Vec::new();
    if keep_pct < 100.0 {
        let mut strengths: Vec<f64> = onsets.iter().map(|&(_, s)| s).collect();
        strengths.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((1.0 - keep_pct / 100.0) * strengths.len() as f64) as usize;
        let cutoff = strengths[idx.min(strengths.len().saturating_sub(1))];
        for &(t, s) in &onsets {
            if s >= cutoff {
                times.push(t);
            }
        }
    } else {
        times = onsets.iter().map(|&t| t.0).collect();
    }

    let step_s =
        (60.0 / proj.tempo) * (proj.meter_num as f64 * 4.0 / proj.meter_den as f64) / grid as f64;
    let total = bars as usize * grid;
    let offset = start_bar * grid as i64;
    let mut cells = vec!['.'; total];
    for &t in &times {
        let idx = ((t - it.position) / step_s).round() as i64 - offset + offset_steps;
        if idx >= 0 && (idx as usize) < total {
            cells[idx as usize] = 'x';
        }
    }
    let kick: String = cells.iter().collect();
    let mut pretty = Vec::new();
    for (bi, chunk) in kick.as_bytes().chunks(grid).enumerate() {
        let bar_str = String::from_utf8_lossy(chunk);
        let beats: Vec<String> = bar_str
            .as_bytes()
            .chunks(4)
            .map(|b| String::from_utf8_lossy(b).to_string())
            .collect();
        pretty.push(format!("bar {}: {}", bi + 1, beats.join(" ")));
    }
    let onset_arr: Vec<Value> = onsets
        .iter()
        .map(|&(t, s)| json!([r3(t), round_n(s, 6)]))
        .collect();
    Ok(json!({
        "ok": true,
        "tempo": proj.tempo,
        "meter": format!("{}/{}", proj.meter_num, proj.meter_den),
        "meter_pair": [proj.meter_num, proj.meter_den],
        "source": it.source,
        "sr": wav.sample_rate,
        "onsets_count": onsets.len(),
        "onsets": onset_arr,
        "kept": times.len(),
        "kick": kick,
        "grid": grid,
        "formatted": pretty.join("\n"),
        "item_count": proj.items.len(),
        "warning": if proj.items.len() > 1 {
            Some(format!("Track has {} items; only the first (at {:.2}s) was analyzed.", proj.items.len(), it.position))
        } else {
            None
        },
    }))
}

pub fn profile_track(
    rpp_path: &str,
    track_name: &str,
    bars: Option<i64>,
    start_bar: i64,
    max_seconds: Option<f64>,
) -> Result<Value, String> {
    if start_bar < 0 {
        return Err("start_bar must be >= 0".into());
    }
    if let Some(ms) = max_seconds
        && (!ms.is_finite() || ms <= 0.0)
    {
        return Err("max_seconds must be a positive finite number".into());
    }
    let text = std::fs::read_to_string(rpp_path)
        .map_err(|e| format!("Cannot read project {rpp_path}: {e}"))?;
    let rpp_dir = std::path::Path::new(rpp_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".into());
    let proj = parse_rpp_track(&text, track_name, &rpp_dir);
    if proj.items.is_empty() {
        return Err(format!(
            "no audio items on track {track_name:?} in {rpp_path}"
        ));
    }
    let it = &proj.items[0];
    let bar_s = 60.0 / proj.tempo * proj.meter_num as f64 * 4.0 / proj.meter_den as f64;
    let wav_full = read_wav(&it.source)?;
    let sr = wav_full.sample_rate;
    let mono_full = wav_full.mono();

    let ends: Vec<f64> = [
        bars.map(|b| (start_bar as f64 + b as f64) * bar_s),
        max_seconds.map(|ms| start_bar as f64 * bar_s + ms),
    ]
    .into_iter()
    .flatten()
    .collect();
    let end_s = ends.iter().copied().fold(None, |acc: Option<f64>, v| {
        Some(acc.map(|a| a.min(v)).unwrap_or(v))
    });
    let read_cap_samples = end_s.map(|e| ((e + bar_s) * sr as f64) as usize);
    let len_cap = read_cap_samples
        .unwrap_or(mono_full.len())
        .min(mono_full.len());

    let skip_hops = if start_bar > 1 {
        let cut = ((((start_bar - 1) as f64 * bar_s * sr as f64) as usize) / 512) * 512;
        (cut / 512) as i64
    } else {
        0
    };
    let cut_samples = ((skip_hops as usize) * 512).min(len_cap);
    let window = if cut_samples < len_cap {
        mono_full[cut_samples..len_cap].to_vec()
    } else {
        Vec::new()
    };

    let mut n_bars = bars.unwrap_or_else(|| {
        let avail = skip_hops as f64 * 512.0 / sr as f64 + window.len() as f64 / sr as f64;
        ((avail / bar_s - 0.02).ceil() as i64 - start_bar).max(1)
    });
    if let Some(ms) = max_seconds {
        let cap = (ms / bar_s + 0.02).floor() as i64;
        if cap < 1 {
            return Err(format!(
                "max_seconds {ms} is shorter than one bar ({bar_s:.2}s); raise the cap or drop it"
            ));
        }
        n_bars = n_bars.min(cap);
    }

    let rows = profile_bars(
        &window,
        sr,
        proj.tempo,
        n_bars.max(0) as usize,
        start_bar,
        skip_hops,
        proj.meter_num,
        proj.meter_den,
    );
    let bounds = find_boundaries(&rows, 1.6);
    let segs = segment_and_group(&rows, &bounds);
    let mut lines = vec![format!(
        "tempo {}  sr {}  track {}  bars {}",
        proj.tempo,
        sr,
        track_name,
        rows.len()
    )];
    for r in &rows {
        lines.push(format!(
            "bar {:>3}  hits {:>2}  dens {:>5}  sil {:>5}  grid {}",
            r["bar"].as_i64().unwrap_or(0),
            r["n_onsets"].as_i64().unwrap_or(0),
            r["density_hz"].as_f64().unwrap_or(0.0),
            r["silence_ratio"].as_f64().unwrap_or(0.0),
            r["grid"].as_str().unwrap_or("")
        ));
    }
    Ok(json!({
        "ok": true,
        "tempo": proj.tempo,
        "meter": format!("{}/{}", proj.meter_num, proj.meter_den),
        "sr": sr,
        "source": it.source,
        "track": track_name,
        "item_count": proj.items.len(),
        "bars": rows,
        "boundaries": bounds,
        "segments": segs,
        "table": lines.join("\n"),
    }))
}

#[derive(Debug, Clone)]
pub struct DrumHit {
    pub start: f64,
    pub end: f64,
    pub pitch: i64,
    pub velocity: i64,
    pub channel: i64,
    pub role: String,
}

fn band_power_fft(spec: &[Complex<f64>], sr: u32, n_fft: usize, lo: f64, hi: f64) -> f64 {
    let bin_hz = sr as f64 / n_fft as f64;
    let k0 = (lo / bin_hz).floor().max(1.0) as usize;
    let k1 = ((hi / bin_hz).ceil() as usize).min(spec.len() - 1);
    spec.iter()
        .take(k1 + 1)
        .skip(k0)
        .map(|c| c.norm_sqr())
        .sum()
}

#[allow(clippy::needless_range_loop)]
pub fn transcribe_drums(
    channels: &[Vec<f32>],
    sr: u32,
    sensitivity: f64,
) -> Result<Vec<DrumHit>, String> {
    if sr < 8000 {
        return Err("Sample rate too low for drum transcription".into());
    }
    let data: WavData = WavData {
        sample_rate: sr,
        channels: channels.to_vec(),
    };
    let mono = data.mono();
    let hop = 256usize;
    let energy = hop_energy(&mono, hop);
    let onsets = detect_onsets_energy(&energy, sr, hop, sensitivity.clamp(1.05, 5.0), 0.03);
    if onsets.is_empty() {
        return Ok(Vec::new());
    }
    let max_strength = onsets.iter().map(|&(_, s)| s).fold(1e-12, f64::max);

    let mut planner = FftPlanner::<f64>::new();
    let n_fft = 2048usize;
    let fft = planner.plan_fft_forward(n_fft);
    let win: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n_fft - 1) as f64).cos())
        .collect();

    let hi_energy_at = |center_sec: f64| -> f64 {
        let len = ((0.035 * sr as f64) as usize).max(64);
        let start = (center_sec * sr as f64) as usize;
        if mono.is_empty() || start >= mono.len() {
            return 0.0;
        }
        let mut e = 0.0;
        let mut prev = if start > 0 { mono[start - 1] } else { 0.0 };
        for i in 0..len {
            let idx = start + i;
            if idx >= mono.len() {
                break;
            }
            let v = mono[idx];
            let hp = v - prev;
            e += (hp as f64) * (hp as f64);
            prev = v;
        }
        e / len as f64
    };

    let mut raw: Vec<(f64, f64, i64, String)> = Vec::new(); // (start, vel_raw, pitch, role)
    for &(t, strength) in &onsets {
        let start_sample = (t * sr as f64) as usize;
        let mut buf = vec![Complex::new(0.0, 0.0); n_fft];
        for j in 0..n_fft {
            let idx = start_sample + j;
            if idx < mono.len() {
                buf[j] = Complex::new(mono[idx] as f64 * win[j], 0.0);
            }
        }
        fft.process(&mut buf);
        let sub = band_power_fft(&buf, sr, n_fft, 30.0, 135.0);
        let low_mid = band_power_fft(&buf, sr, n_fft, 135.0, 380.0);
        let body = band_power_fft(&buf, sr, n_fft, 380.0, 1800.0);
        let crack = band_power_fft(&buf, sr, n_fft, 1800.0, 5000.0);
        let highs = band_power_fft(&buf, sr, n_fft, 6000.0, 17_000.0);
        let total = (sub + low_mid + body + crack + highs).max(1e-20);

        let sub_r = sub / total;
        let high_r = (crack + highs) / total;
        let hat_r = highs / total;

        let h_att = hi_energy_at(t + 0.005);
        let h_mid = hi_energy_at(t + 0.07);
        let h_late = hi_energy_at(t + 0.20);
        let tail_ratio = if h_att > 0.0 { h_mid / h_att } else { 0.0 };
        let late_ratio = if h_att > 0.0 { h_late / h_att } else { 0.0 };

        let (pitch, role) = if sub_r > 0.30 && high_r < 0.28 {
            (36, "kick")
        } else if hat_r > 0.30 || (high_r > 0.35 && sub_r < 0.15) {
            if late_ratio > 0.22 && low_mid / total > 0.03 {
                (49, "crash")
            } else if tail_ratio > 0.22 {
                (46, "hihat_open")
            } else {
                (42, "hihat_closed")
            }
        } else if high_r > 0.25 && (crack / total) > 0.12 {
            (38, "snare")
        } else if low_mid / total > 0.28 || body / total > 0.35 {
            // Tonal low-mid body without strong crack: tom by pitch center.
            let bin_hz = sr as f64 / n_fft as f64;
            let k_lo = (90.0 / bin_hz) as usize;
            let k_hi = (400.0 / bin_hz) as usize;
            let mut best_k = k_lo;
            let mut best_p = 0.0;
            for k in k_lo..=k_hi.min(n_fft / 2 - 1) {
                let p = buf[k].norm_sqr();
                if p > best_p {
                    best_p = p;
                    best_k = k;
                }
            }
            let peak_hz = best_k as f64 * bin_hz;
            if peak_hz > 230.0 {
                (48, "tom_high")
            } else if peak_hz > 165.0 {
                (45, "tom_mid")
            } else if peak_hz > 115.0 {
                (43, "tom_low")
            } else {
                (36, "kick")
            }
        } else if high_r > 0.2 {
            (42, "hihat_closed")
        } else {
            (38, "snare")
        };
        raw.push((t, strength, pitch, role.to_string()));
    }

    // Normalize velocities relative to the loudest onset, compress dynamic span to 40..126.
    let mut out: Vec<DrumHit> = Vec::with_capacity(raw.len());
    let mut prev_vel_pitch: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for (t, strength, pitch, role) in &raw {
        let norm = (*strength / max_strength).sqrt().clamp(0.0, 1.0);
        let mut vel = (42.0 + norm * 84.0).round() as i64;
        vel = vel.clamp(30, 126);
        if let Some(&pv) = prev_vel_pitch.get(pitch)
            && (vel - pv).abs() < 2
        {
            let cand = if pv + 2 <= 127 { pv + 2 } else { pv - 2 };
            vel = cand.clamp(1, 127);
        }
        prev_vel_pitch.insert(*pitch, vel);
        let dur = match role.as_str() {
            "kick" | "snare" => 0.12,
            "hihat_closed" => 0.06,
            "hihat_open" => 0.25,
            "crash" => 0.5,
            _ => 0.2,
        };
        out.push(DrumHit {
            start: *t,
            end: *t + dur,
            pitch: *pitch,
            velocity: vel,
            channel: 9,
            role: role.clone(),
        });
    }

    // Merge duplicate same-pitch hits that landed within 12 ms.
    let mut merged: Vec<DrumHit> = Vec::with_capacity(out.len());
    for h in out {
        if let Some(last) = merged.last_mut()
            && last.pitch == h.pitch
            && (h.start - last.start).abs() < 0.012
        {
            last.velocity = last.velocity.max(h.velocity);
            continue;
        }
        merged.push(h);
    }
    Ok(merged)
}

pub fn read_audio_file(path: &str) -> Result<WavData, String> {
    use std::io::Read as _;
    let mut magic = [0u8; 12];
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("Cannot read audio file {path}: {e}"))?;
    let magic_len = match f.read_exact(&mut magic) {
        Ok(()) => 12,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => 0,
        Err(e) => return Err(format!("Cannot read audio file header {path}: {e}")),
    };
    if magic_len == 12 && &magic[0..4] == b"RIFF" && &magic[8..12] == b"WAVE" {
        return read_wav(path);
    }
    decode_with_symphonia(path)
}

fn decode_with_symphonia(path: &str) -> Result<WavData, String> {
    use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
    use symphonia::core::errors::Error as SymphError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path).map_err(|e| format!("Cannot open {path}: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
    {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("Unsupported audio container/codec in {path}: {e}"))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| format!("No supported audio track in {path}"))?;
    let track_id = track.id;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("Unsupported audio codec in {path}: {e}"))?;

    let mut channels: Vec<Vec<f32>> = Vec::new();
    let mut sample_buf: Option<symphonia::core::audio::SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphError::IoError(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphError::ResetRequired) => break,
            Err(e) => return Err(format!("Error reading packets from {path}: {e}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphError::IoError(_)) | Err(SymphError::DecodeError(_)) => continue,
            Err(e) => return Err(format!("Audio decode error in {path}: {e}")),
        };
        let spec = *decoded.spec();
        let nch = spec.channels.count().max(1);
        if sample_rate == 0 || channels.is_empty() {
            sample_rate = spec.rate;
            channels = vec![Vec::new(); nch];
        }
        if channels.len() != nch {
            continue;
        }
        let sb = sample_buf.get_or_insert_with(|| {
            symphonia::core::audio::SampleBuffer::<f32>::new(
                (decoded.capacity() * nch) as u64,
                spec,
            )
        });
        sb.copy_interleaved_ref(decoded);
        let inter = sb.samples();
        let frames = inter.len() / nch;
        for f in 0..frames {
            for c in 0..nch {
                channels[c].push(inter[f * nch + c]);
            }
        }
    }
    if channels.is_empty() || channels[0].is_empty() {
        return Err(format!("Decoded zero samples from {path}"));
    }
    Ok(WavData {
        sample_rate: sample_rate.max(1),
        channels,
    })
}

pub fn trim_wav(wav: &WavData, start: Option<f64>, end: Option<f64>) -> Result<WavData, String> {
    if start.is_none() && end.is_none() {
        return Ok(WavData {
            sample_rate: wav.sample_rate,
            channels: wav.channels.clone(),
        });
    }
    let sr_f = wav.sample_rate.max(1) as f64;
    let total = wav.channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let s = start.unwrap_or(0.0);
    let e = end.unwrap_or(total as f64 / sr_f);
    if !s.is_finite() || !e.is_finite() || s < 0.0 || e <= s {
        return Err(format!("Invalid trim bounds: start={s}, end={e}"));
    }
    let s_idx = ((s * sr_f).round() as usize).min(total);
    let e_idx = ((e * sr_f).round() as usize).min(total);
    if e_idx <= s_idx {
        return Err(format!(
            "Requested range [{s}, {e}] is outside audio length {:.3}s",
            total as f64 / sr_f
        ));
    }
    Ok(WavData {
        sample_rate: wav.sample_rate,
        channels: wav
            .channels
            .iter()
            .map(|ch| {
                let ce = e_idx.min(ch.len());
                let cs = s_idx.min(ce);
                ch[cs..ce].to_vec()
            })
            .collect(),
    })
}

pub fn detect_resonances(channels: &[Vec<f32>], sr: u32, top_n: usize) -> Value {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if n < 512 {
        return json!([]);
    }
    let n_fft = if n >= 8192 { 8192 } else { 4096 };
    let (psd, bin_hz) = compute_psd(channels, sr, n_fft, 128);
    let bins = psd.len();
    let max_hz = (sr_f / 2.0 - 100.0).min(20_000.0);
    let min_hz = 30.0f64.max(bin_hz);
    let mut cands: Vec<(usize, f64, f64)> = Vec::new();
    let k_max = ((max_hz / bin_hz).floor() as usize).min(bins.saturating_sub(2));
    for k in 2..k_max {
        let f = k as f64 * bin_hz;
        if f < min_hz {
            continue;
        }
        let db = db10(psd[k]);
        if db < db10(psd[k - 1]) || db < db10(psd[k + 1]) {
            continue;
        }
        let lo_hz = f / 2f64.powf(0.35);
        let hi_hz = f * 2f64.powf(0.35);
        let b0 = ((lo_hz / bin_hz).ceil() as usize).max(1);
        let b1 = ((hi_hz / bin_hz).floor() as usize).min(bins.saturating_sub(2));
        if b1 <= b0 + 4 {
            continue;
        }
        let mut win_vals: Vec<f64> = (b0..=b1).map(|j| db10(psd[j])).collect();
        win_vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median_db = win_vals[win_vals.len() / 2];
        let excess = db - median_db;
        if excess >= 4.0 {
            cands.push((k, db, excess));
        }
    }
    cands.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    let top_n = top_n.clamp(1, 50);
    let mut picked: Vec<(usize, f64, f64)> = Vec::new();
    for cand in cands {
        let f_c = cand.0 as f64 * bin_hz;
        if picked
            .iter()
            .any(|p| ((p.0 as f64 * bin_hz) - f_c).abs() / f_c < 0.06)
        {
            continue;
        }
        picked.push(cand);
        if picked.len() >= top_n {
            break;
        }
    }
    let mut out = Vec::new();
    for (k, peak_db, excess_db) in picked {
        let f0 = k as f64 * bin_hz;
        let half_prom = (excess_db * 0.5).max(3.0);
        let target_db = peak_db - half_prom;
        let mut left = k;
        while left > 2 && db10(psd[left]) > target_db {
            left -= 1;
        }
        let mut right = k;
        while right < bins - 2 && db10(psd[right]) > target_db {
            right += 1;
        }
        let width_hz = ((right - left).max(1) as f64) * bin_hz;
        let q = (f0 / width_hz).clamp(0.3, 50.0);
        out.push(json!({
            "freq_hz": (f0 * 10.0).round() / 10.0,
            "excess_db": r1(excess_db),
            "estimated_q": (q * 100.0).round() / 100.0,
        }));
    }
    Value::Array(out)
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

fn note_name_for_freq(f0: f64) -> String {
    if f0 <= 0.0 {
        return String::new();
    }
    let midi = (69.0 + 12.0 * (f0 / 440.0).log2()).round() as i32;
    let name = NOTE_NAMES[(midi.rem_euclid(12)) as usize];
    let octave = midi.div_euclid(12) - 1;
    format!("{name}{octave}")
}

pub fn analyze_harmonics(channels: &[Vec<f32>], sr: u32) -> Value {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if n < 512 {
        return json!({"voiced": false, "f0_hz": 0.0, "note": "", "harmonics_rel_db": [], "harmonics_to_noise_db": 0.0});
    }
    let mono: Vec<f32> = (0..n)
        .map(|i| {
            let mut s = 0.0f32;
            let mut cnt = 0usize;
            for ch in channels {
                if let Some(&v) = ch.get(i) {
                    s += v;
                    cnt += 1;
                }
            }
            if cnt > 0 { s / cnt as f32 } else { 0.0 }
        })
        .collect();
    let win_len = 8192usize.min(n);
    let mut best_start = 0usize;
    let mut best_energy = -1.0f64;
    let step = (win_len / 8).max(1);
    let mut s = 0usize;
    while s + win_len <= n {
        let e: f64 = mono[s..s + win_len]
            .iter()
            .map(|&v| (v as f64) * (v as f64))
            .sum();
        if e > best_energy {
            best_energy = e;
            best_start = s;
        }
        s += step;
    }
    if best_energy < 1e-6 {
        return json!({"voiced": false, "f0_hz": 0.0, "note": "", "harmonics_rel_db": [], "harmonics_to_noise_db": 0.0});
    }
    let n_fft = 16384usize;
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let mut buf = vec![Complex::new(0.0, 0.0); n_fft];
    for i in 0..win_len {
        let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / (win_len - 1) as f64).cos();
        buf[i] = Complex::new(mono[best_start + i] as f64 * w, 0.0);
    }
    fft.process(&mut buf);
    let bins = n_fft / 2;
    let mut mag = vec![0.0f64; bins];
    for k in 1..bins {
        mag[k] = buf[k].norm();
    }
    let bin_hz = sr_f / n_fft as f64;
    let hps_at = |b: usize| -> f64 { mag[b] * mag[2 * b] * mag[3 * b] };
    let b_min = ((30.0 / bin_hz).ceil() as usize).max(4);
    let b_max = ((1600.0 / bin_hz).floor() as usize).min(bins / 4 - 2);
    if b_max <= b_min + 1 {
        return json!({"voiced": false, "f0_hz": 0.0, "note": "", "harmonics_rel_db": [], "harmonics_to_noise_db": 0.0});
    }
    let mut best_b = b_min;
    let mut best_hps = -1.0f64;
    for b in b_min..=b_max {
        let h = hps_at(b);
        if h > best_hps {
            best_hps = h;
            best_b = b;
        }
    }
    let refine_b = best_b;
    let b = refine_b.clamp(2, bins - 3);
    let y0 = mag[b];
    let y1 = mag[b - 1];
    let y2 = mag[b + 1];
    let denom = y1 - 2.0 * y0 + y2;
    let delta = if denom.abs() > 1e-12 {
        0.5 * (y1 - y2) / denom
    } else {
        0.0
    };
    let f0 = ((b as f64 + delta.clamp(-0.5, 0.5)) * bin_hz).clamp(25.0, 5000.0);

    let psd: Vec<f64> = mag.iter().map(|m| m * m).collect();
    let mut levels_abs = Vec::new();
    let mut harm_power_sum = 0.0f64;
    for h in 1..=8 {
        let hf = f0 * h as f64;
        if hf >= sr_f / 2.0 - 100.0 {
            levels_abs.push(-120.0f64);
            continue;
        }
        let tol = (hf * 0.03).max(2.5 * bin_hz);
        let p = band_power(&psd, bin_hz, hf - tol, hf + tol);
        harm_power_sum += p;
        levels_abs.push(db10(p));
    }
    let h1_db = levels_abs[0];
    let rel: Vec<f64> = levels_abs
        .iter()
        .map(|&l| r1((l - h1_db).max(-120.0)))
        .collect();
    let mut all_p: Vec<f64> = Vec::new();
    let k_lo = ((30.0 / bin_hz).floor() as usize).max(1);
    let k_hi = ((sr_f / 2.0 - 50.0).min(12_000.0) / bin_hz) as usize;
    for &p in psd.iter().take(k_hi.min(psd.len())).skip(k_lo) {
        if p > 0.0 {
            all_p.push(p);
        }
    }
    all_p.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median_p = if all_p.is_empty() {
        1e-20
    } else {
        all_p[all_p.len() / 2]
    };
    let noise_est = (median_p * all_p.len().max(1) as f64 * 0.15).max(1e-20);
    let hnr = (10.0 * (harm_power_sum.max(1e-20) / noise_est).log10()).clamp(-20.0, 60.0);

    json!({
        "voiced": true,
        "f0_hz": (f0 * 10.0).round() / 10.0,
        "note": note_name_for_freq(f0),
        "harmonics_rel_db": rel,
        "harmonics_abs_db": levels_abs.iter().map(|&v| r1(v)).collect::<Vec<_>>(),
        "harmonics_to_noise_db": r1(hnr),
    })
}

pub fn correlation_over_time(channels: &[Vec<f32>], sr: u32) -> Value {
    if channels.len() < 2 {
        return json!({"min_correlation": 1.0, "negative_segments": [], "windows_below_zero": 0});
    }
    let sr_f = sr.max(1) as f64;
    let n = channels[0].len().min(channels[1].len());
    let win = ((0.2 * sr_f).round() as usize).max(64);
    let hop = ((0.1 * sr_f).round() as usize).max(32);
    let mut min_corr = 1.0f64;
    let mut below_zero = 0usize;
    let mut segs: Vec<Value> = Vec::new();
    let mut cur: Option<(usize, usize, f64)> = None;
    if n >= win {
        let mut k = 0usize;
        while k + win <= n {
            let a: Vec<f64> = channels[0][k..k + win].iter().map(|&v| v as f64).collect();
            let b: Vec<f64> = channels[1][k..k + win].iter().map(|&v| v as f64).collect();
            let corr = pearson(&a, &b);
            if corr < min_corr {
                min_corr = corr;
            }
            let t0 = k as f64 / sr_f;
            let t1 = (k + win) as f64 / sr_f;
            if corr < 0.0 {
                below_zero += 1;
                match cur {
                    Some((s0, _, ref mut mn)) => {
                        *mn = mn.min(corr);
                        cur = Some((s0, k + win, *mn));
                    }
                    None => cur = Some((k, k + win, corr)),
                }
            } else if let Some((s0, _, mn)) = cur.take() {
                segs.push(json!({
                    "start": r3(s0 as f64 / sr_f),
                    "end": r3((k) as f64 / sr_f),
                    "min_correlation": r3(mn),
                }));
            }
            let _ = (t0, t1);
            k += hop;
        }
    }
    if let Some((s0, e0, mn)) = cur.take() {
        segs.push(json!({
            "start": r3(s0 as f64 / sr_f),
            "end": r3(e0 as f64 / sr_f),
            "min_correlation": r3(mn),
        }));
    }
    json!({
        "min_correlation": r3(min_corr),
        "windows_below_zero": below_zero,
        "negative_segments": segs.into_iter().take(50).collect::<Vec<_>>(),
    })
}

pub fn detect_audio_bpm(wav: &WavData) -> Value {
    let sr = wav.sample_rate.max(1);
    let mono = wav.mono();
    if mono.len() < sr as usize {
        return json!({"bpm": Value::Null, "confidence": 0.0, "note": "Audio shorter than 1 second"});
    }
    let hop = 512usize;
    let env_sr = sr as f64 / hop as f64;
    let mut flux: Vec<f64> = Vec::new();
    let nh = mono.len() / hop;
    let mut prev_e = 0.0f64;
    for k in 0..nh {
        let mut e = 0.0f64;
        for &v in &mono[k * hop..(k + 1) * hop] {
            e += (v as f64) * (v as f64);
        }
        e /= hop as f64;
        let le = (e + 1e-9).ln();
        let lprev = (prev_e + 1e-9).ln();
        flux.push((le - lprev).max(0.0));
        prev_e = e;
    }
    if flux.len() < 32 {
        return json!({"bpm": Value::Null, "confidence": 0.0});
    }
    let mean = flux.iter().sum::<f64>() / flux.len() as f64;
    let centered: Vec<f64> = flux.iter().map(|&v| v - mean).collect();
    let total_energy: f64 = centered.iter().map(|v| v * v).sum();
    if total_energy <= 1e-12 {
        return json!({"bpm": Value::Null, "confidence": 0.0, "note": "No rhythmic onsets detected"});
    }
    let min_lag = ((60.0f64 * env_sr) / 200.0).floor() as usize;
    let max_lag = ((60.0f64 * env_sr) / 60.0).ceil() as usize;
    let mut scores = Vec::new();
    for lag in min_lag..=max_lag.min(centered.len() - 1) {
        let mut ac = 0.0f64;
        for i in 0..(centered.len() - lag) {
            ac += centered[i] * centered[i + lag];
        }
        scores.push((lag, ac / total_energy));
    }
    scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut peaks: Vec<(usize, f64)> = Vec::new();
    for (lag, sc) in scores {
        if peaks
            .iter()
            .all(|(l, _)| (*l as f64 - lag as f64).abs() > lag as f64 * 0.03)
        {
            peaks.push((lag, sc));
            if peaks.len() == 4 {
                break;
            }
        }
    }
    peaks.sort_by_key(|(l, _)| *l);
    let candidates: Vec<Value> = peaks
        .iter()
        .map(|(lag, sc)| {
            json!({
                "bpm": r1(60.0 * env_sr / *lag as f64),
                "score": (sc * 1000.0).round() / 1000.0,
            })
        })
        .collect();
    let best_lag = peaks.first().map(|p| p.0).unwrap_or(min_lag);
    let bpm = 60.0 * env_sr / best_lag as f64;
    json!({
        "bpm": r1(bpm),
        "confidence": (peaks.first().map(|p| p.1).unwrap_or(0.0).clamp(0.0, 1.0) * 1000.0).round() / 1000.0,
        "candidates": candidates,
        "method": "native onset-envelope autocorrelation (60-200 BPM)",
    })
}

pub fn detect_key(channels: &[Vec<f32>], sr: u32) -> Value {
    let (psd, bin_hz) = compute_psd(channels, sr, 8192, 64);
    let mut chroma = [0.0f64; 12];
    for (k, &p) in psd.iter().enumerate().skip(1) {
        let f = k as f64 * bin_hz;
        if f < 30.0 || f > 4000.0 || p <= 0.0 {
            continue;
        }
        let midi = (69.0 + 12.0 * (f / 440.0).log2()).round() as i64;
        let pc = midi.rem_euclid(12) as usize;
        chroma[pc] += p;
    }
    let sum: f64 = chroma.iter().sum();
    if sum <= 1e-20 {
        return json!({"key": Value::Null, "confidence": 0.0});
    }
    for c in &mut chroma {
        *c /= sum;
    }
    const MAJ: [f64; 12] = [
        6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
    ];
    const MIN: [f64; 12] = [
        6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
    ];
    let pearson12 = |a: &[f64; 12], b: &[f64; 12]| -> f64 {
        let ma = a.iter().sum::<f64>() / 12.0;
        let mb = b.iter().sum::<f64>() / 12.0;
        let mut num = 0.0;
        let mut va = 0.0;
        let mut vb = 0.0;
        for i in 0..12 {
            let da = a[i] - ma;
            let db = b[i] - mb;
            num += da * db;
            va += da * da;
            vb += db * db;
        }
        if va > 0.0 && vb > 0.0 {
            num / (va * vb).sqrt()
        } else {
            0.0
        }
    };
    let mut matches = Vec::new();
    for tonic in 0..12 {
        let mut rot_maj = [0.0f64; 12];
        let mut rot_min = [0.0f64; 12];
        for i in 0..12 {
            rot_maj[i] = MAJ[(i + 12 - tonic) % 12];
            rot_min[i] = MIN[(i + 12 - tonic) % 12];
        }
        matches.push((tonic, "major", pearson12(&chroma, &rot_maj)));
        matches.push((tonic, "minor", pearson12(&chroma, &rot_min)));
    }
    matches.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    let (tonic, mode, conf) = matches[0];
    let alts: Vec<Value> = matches
        .iter()
        .take(3)
        .map(|(t, m, c)| json!({"key": format!("{} {}", NOTE_NAMES[*t], m), "confidence": r3(*c)}))
        .collect();
    json!({
        "key": format!("{} {}", NOTE_NAMES[tonic], mode),
        "tonic": NOTE_NAMES[tonic],
        "mode": mode,
        "confidence": r3(conf),
        "alternatives": alts,
    })
}

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
        }
    }
    !crc
}

fn zlib_adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let crc = png_crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

pub(crate) fn heat_color(t: f64) -> (u8, u8, u8) {
    let stops = [
        (0.0, (8.0, 6.0, 24.0)),
        (0.25, (55.0, 18.0, 105.0)),
        (0.5, (155.0, 32.0, 92.0)),
        (0.75, (235.0, 105.0, 38.0)),
        (0.9, (252.0, 205.0, 70.0)),
        (1.0, (255.0, 255.0, 225.0)),
    ];
    let tc = t.clamp(0.0, 1.0);
    for i in 0..stops.len() - 1 {
        let (t0, c0) = stops[i];
        let (t1, c1) = stops[i + 1];
        if tc <= t1 {
            let u = (tc - t0) / (t1 - t0);
            return (
                (c0.0 + u * (c1.0 - c0.0)).round() as u8,
                (c0.1 + u * (c1.1 - c0.1)).round() as u8,
                (c0.2 + u * (c1.2 - c0.2)).round() as u8,
            );
        }
    }
    (255, 255, 225)
}

#[allow(clippy::needless_range_loop)]
pub fn render_spectrogram_png(
    channels: &[Vec<f32>],
    sr: u32,
    f_min: f64,
    f_max: f64,
    width: usize,
    height: usize,
    out_path: &str,
) -> Result<Value, String> {
    let sr_f = sr.max(1) as f64;
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if n < 256 {
        return Err(
            "Audio segment is too short to render a spectrogram (need >= 256 samples)".into(),
        );
    }
    let width = width.clamp(128, 4096);
    let height = height.clamp(128, 2048);
    let f_min = f_min.max(5.0).min(sr_f / 2.0 - 50.0);
    let f_max = f_max.min(sr_f / 2.0).max(f_min * 2.0).min(sr_f / 2.0);
    let n_fft = 4096usize;
    let bin_hz = sr_f / n_fft as f64;
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let win: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n_fft - 1) as f64).cos())
        .collect();
    let mut col_db = vec![vec![-120.0f64; height]; width];
    let mut global_max_db = -120.0f64;
    let mono: Vec<f32> = (0..n)
        .map(|i| {
            channels
                .iter()
                .map(|c| c.get(i).copied().unwrap_or(0.0))
                .sum::<f32>()
                / channels.len().max(1) as f32
        })
        .collect();
    let step = if width > 1 {
        n.saturating_sub(n_fft) / (width - 1).max(1)
    } else {
        0
    };
    for x in 0..width {
        let start = (if width > 1 { x * step } else { 0 }).min(n.saturating_sub(n_fft));
        let mut buf = vec![Complex::new(0.0, 0.0); n_fft];
        for j in 0..n_fft {
            let v = mono.get(start + j).copied().unwrap_or(0.0) as f64;
            buf[j] = Complex::new(v * win[j], 0.0);
        }
        fft.process(&mut buf);
        for y in 0..height {
            let frac = 1.0 - y as f64 / (height - 1).max(1) as f64;
            let fc = f_min * (f_max / f_min).powf(frac);
            let lo_hz = fc * 0.97;
            let hi_hz = fc * 1.03;
            let mut e = 0.0;
            let k0 = ((lo_hz / bin_hz).floor() as usize).max(1);
            let k1 = ((hi_hz / bin_hz).ceil() as usize).min(n_fft / 2 - 1);
            for k in k0..=k1.max(k0).min(n_fft / 2 - 1) {
                e += buf[k].norm_sqr();
            }
            let db = db10(e.max(1e-24));
            col_db[x][y] = db;
            if db > global_max_db {
                global_max_db = db;
            }
        }
    }
    let floor_db = global_max_db - 80.0;
    let mut rgb = Vec::with_capacity(height * width * 3);
    for y in 0..height {
        for x in 0..width {
            let v =
                ((col_db[x][y] - floor_db) / (global_max_db - floor_db).max(1.0)).clamp(0.0, 1.0);
            let (r, g, b) = heat_color(v);
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    write_rgb_png(width, height, &rgb, out_path)?;
    let lufs = loudness(channels, sr)["integrated_lufs"].clone();
    Ok(json!({
        "png_path": out_path,
        "width": width,
        "height": height,
        "f_min_hz": r1(f_min),
        "f_max_hz": r1(f_max),
        "duration_seconds": r3(n as f64 / sr_f),
        "sample_rate": sr,
        "max_bin_db": r1(global_max_db),
        "integrated_lufs": lufs,
        "scale": "log frequency (high at top), color normalized to loudest band within -80 dB window",
    }))
}

pub(crate) fn write_rgb_png(
    width: usize,
    height: usize,
    rgb: &[u8],
    out_path: &str,
) -> Result<(), String> {
    if rgb.len() != width.saturating_mul(height).saturating_mul(3) {
        return Err("write_rgb_png: rgb buffer length does not match width*height*3".into());
    }
    let mut raw = Vec::with_capacity(height * (1 + width * 3));
    let stride = width * 3;
    for y in 0..height {
        raw.push(0u8);
        raw.extend_from_slice(&rgb[y * stride..(y + 1) * stride]);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut pos = 0usize;
    while pos < raw.len() {
        let chunk = (raw.len() - pos).min(65_535);
        let last = pos + chunk >= raw.len();
        zlib.push(if last { 1 } else { 0 });
        let len16 = chunk as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + chunk]);
        pos += chunk;
    }
    zlib.extend_from_slice(&zlib_adler32(&raw).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    std::fs::write(out_path, &png).map_err(|e| format!("Cannot write PNG {out_path}: {e}"))
}

#[cfg(test)]
mod extended_dsp_tests {
    use super::*;

    #[test]
    fn centroid_uses_power_weights_for_falling_spectrum() {
        let sr = 48_000u32;
        let n = sr as usize * 2;
        let mut l = vec![0.0f32; n];
        let mut r = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let v = (0.5 * (2.0 * PI * 250.0 * t).sin()
                + 0.3 * (2.0 * PI * 500.0 * t).sin()
                + 0.05 * (2.0 * PI * 4000.0 * t).sin()) as f32;
            l[i] = v;
            r[i] = v;
        }
        let sp = spectrum_with_resolution(&[l, r], sr, "1/3");
        let c = sp["centroid_hz"].as_f64().unwrap();
        assert!(c > 200.0 && c < 600.0, "unexpected centroid {c}");
        assert_eq!(sp["resolution"], "1/3");
        assert!(
            sp["perceptual_zones"]["low_mid"]["share_pct"]
                .as_f64()
                .unwrap()
                > 30.0
        );
    }

    #[test]
    #[allow(clippy::needless_range_loop)]
    fn resonance_and_harmonic_and_key_detectors_find_known_signals() {
        let sr = 44_100u32;
        let n = sr as usize * 2;
        let mut x = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            let harm = (2.0 * PI * 220.0 * t).sin()
                + 0.5 * (2.0 * PI * 440.0 * t).sin()
                + 0.25 * (2.0 * PI * 660.0 * t).sin();
            let narrow = 0.6 * (2.0 * PI * 850.0 * t).sin();
            x[i] = (harm * 0.3 + narrow) as f32;
        }
        let res = detect_resonances(&[x.clone()], sr, 5);
        let arr = res.as_array().unwrap();
        assert!(!arr.is_empty(), "no resonances found");
        let top_f = arr[0]["freq_hz"].as_f64().unwrap();
        assert!(
            (top_f - 850.0).abs() < 40.0,
            "unexpected top resonance {top_f}"
        );

        let h = analyze_harmonics(&[x], sr);
        let f0 = h["f0_hz"].as_f64().unwrap();
        assert!(
            (f0 - 220.0).abs() < 8.0,
            "unexpected f0 {f0} (hps picked 2nd harmonic?) {h}"
        );
    }

    #[test]
    #[allow(clippy::needless_range_loop)]
    fn flat_top_ratio_detects_clamped_waveform_and_bpm_key_work() {
        let sr = 48_000u32;
        let n = sr as usize * 4;
        let mut flat = vec![0.0f32; n];
        for i in 0..n {
            let t = i as f64 / sr as f64;
            flat[i] = (2.0 * (2.0 * PI * 200.0 * t).sin()).clamp(-0.7, 0.7) as f32;
        }
        let l = loudness(&[flat], sr);
        assert!(l["flat_top_ratio"].as_f64().unwrap() > 0.5, "{l}");

        let mut clicks = vec![0.0f32; sr as usize * 6];
        let period = sr as usize / 2;
        for start in (0..clicks.len()).step_by(period) {
            for j in 0..600 {
                if start + j < clicks.len() {
                    let jj = j as f64;
                    let tj = jj / sr as f64;
                    clicks[start + j] =
                        ((1.0 - jj / 600.0) * (2.0 * PI * 1800.0 * tj).sin()) as f32;
                }
            }
        }
        let bpm = detect_audio_bpm(&WavData {
            sample_rate: sr,
            channels: vec![clicks],
        });
        let got = bpm["bpm"].as_f64().unwrap();
        assert!((got - 120.0).abs() < 3.0, "expected ~120 BPM got {bpm}");

        let mut cmaj = vec![0.0f32; sr as usize * 2];
        for i in 0..cmaj.len() {
            let t = i as f64 / sr as f64;
            cmaj[i] = (0.3 * (2.0 * PI * 261.63 * t).sin()
                + 0.3 * (2.0 * PI * 329.63 * t).sin()
                + 0.3 * (2.0 * PI * 392.0 * t).sin()) as f32;
        }
        let key = detect_key(&[cmaj], sr);
        assert_eq!(key["key"].as_str().unwrap(), "C major", "{key}");
    }

    #[test]
    fn symphonia_reads_wav_and_png_writer_writes_valid_signature() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("t.wav");
        let samples_l = vec![0.25f32; 4096];
        let samples_r = vec![-0.25f32; 4096];
        let mut raw = Vec::new();
        for i in 0..samples_l.len() {
            raw.extend_from_slice(&((samples_l[i] * 32767.0) as i16).to_le_bytes());
            raw.extend_from_slice(&((samples_r[i] * 32767.0) as i16).to_le_bytes());
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + raw.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x02\x00");
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.extend_from_slice(b"\x04\x00\x10\x00data");
        wav.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        wav.extend_from_slice(&raw);
        std::fs::write(&p, &wav).unwrap();

        let w = read_audio_file(p.to_str().unwrap()).unwrap();
        assert_eq!(w.sample_rate, 44_100);
        assert_eq!(w.channels.len(), 2);
        let decoded_via_symphonia = decode_with_symphonia(p.to_str().unwrap()).unwrap();
        assert_eq!(decoded_via_symphonia.channels.len(), 2);
        assert_eq!(decoded_via_symphonia.channels[0].len(), 4096);
        let trimmed = trim_wav(&w, Some(0.01), Some(0.02)).unwrap();
        assert_eq!(trimmed.channels[0].len(), 441);
        let out = tmp.path().join("spec.png");
        let info = render_spectrogram_png(
            &w.channels,
            w.sample_rate,
            20.0,
            20_000.0,
            320,
            200,
            out.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(info["width"], 320);
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        assert!(bytes.len() > 1000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_test_wav(path: &std::path::Path, sr: u32, channels: &[Vec<f32>]) {
        let n = channels[0].len();
        let nch = channels.len() as u16;
        let data_bytes = (n * nch as usize * 4) as u32;
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        buf.extend_from_slice(&nch.to_le_bytes());
        buf.extend_from_slice(&sr.to_le_bytes());
        buf.extend_from_slice(&(sr * nch as u32 * 4).to_le_bytes());
        buf.extend_from_slice(&(nch * 4).to_le_bytes());
        buf.extend_from_slice(&32u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..n {
            for ch in channels {
                buf.extend_from_slice(&ch[i].to_le_bytes());
            }
        }
        std::fs::write(path, buf).unwrap();
    }

    #[test]
    fn wav_roundtrip_and_lufs_sine() {
        let tmp = tempdir().unwrap();
        let p = tmp.path().join("sine.wav");
        let sr = 48_000u32;
        let n = sr as usize; // 1 second
        let sine: Vec<f32> = (0..n)
            .map(|i| (2.0 * PI * 1000.0 * i as f64 / sr as f64).sin() as f32)
            .collect();
        write_test_wav(&p, sr, &[sine.clone(), sine.clone()]);
        let w = read_wav(&p.to_string_lossy()).unwrap();
        assert_eq!(w.channels.len(), 2);
        assert_eq!(w.sample_rate, sr);
        let l = loudness(&w.channels, sr);
        // Full-scale (amplitude 1.0) stereo 1 kHz sine after K-weighting (+0.667 dB at 1 kHz): -0.024 LUFS.
        let li = l["integrated_lufs"].as_f64().unwrap();
        assert!((li - (-0.024)).abs() < 0.15, "integrated_lufs={li}");
        assert_eq!(l["silent"], false);
        let sp = spectrum(&w.channels, sr);
        assert!((sp["centroid_hz"].as_f64().unwrap() - 1000.0).abs() < 40.0);
        assert!(sp["bands"].as_array().unwrap().len() >= 8);

        let quiet: Vec<f32> = sine.iter().map(|&v| v * 0.5).collect();
        let l2 = loudness(&[quiet.clone(), quiet], sr);
        let li2 = l2["integrated_lufs"].as_f64().unwrap();
        assert!(
            (li - li2 - 6.0206).abs() < 0.05,
            "6 dB amplitude step should give 6.02 LU delta: {li} vs {li2}"
        );
    }

    #[test]
    fn drum_transcription_on_synthetic_kit() {
        let sr = 44_100u32;
        let dur = 2.0f64;
        let n = (sr as f64 * dur) as usize;
        let mut x = vec![0.0f32; n];
        // Kick at 0.1 (55 Hz exp decay), snare-like noise at 0.5, closed hat at 0.8 (6-10k burst), open hat at 1.2 (ringing highs).
        for i in 0..((0.25 * sr as f64) as usize) {
            let t = i as f64 / sr as f64;
            x[(0.1 * sr as f64) as usize + i] +=
                ((2.0 * PI * 55.0 * t).sin() * (-t * 18.0).exp()) as f32 * 0.9;
        }
        let mut seed = 12345u32;
        let mut rng = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f64 / 16_777_216.0) * 2.0 - 1.0
        };
        for i in 0..((0.2 * sr as f64) as usize) {
            let t = i as f64 / sr as f64;
            let env = (-t * 25.0).exp();
            x[(0.5 * sr as f64) as usize + i] +=
                (0.6 * rng() * env + 0.4 * (2.0 * PI * 210.0 * t).sin() * env) as f32;
        }
        let mut prev = 0.0f64;
        for i in 0..((0.06 * sr as f64) as usize) {
            let t = i as f64 / sr as f64;
            let r = rng();
            let hp = r - prev;
            prev = r;
            x[(0.8 * sr as f64) as usize + i] += (hp * 0.6 * (-t * 70.0).exp()) as f32;
        }
        prev = 0.0;
        for i in 0..((0.4 * sr as f64) as usize) {
            let t = i as f64 / sr as f64;
            let r = rng();
            let hp = r - prev;
            prev = r;
            x[(1.2 * sr as f64) as usize + i] += (hp * 0.5 * (-t * 6.0).exp()) as f32;
        }
        let hits = transcribe_drums(&[x], sr, 1.4).unwrap();
        let pitches: Vec<i64> = hits.iter().map(|h| h.pitch).collect();
        assert!(pitches.contains(&36), "kick 36 expected, got {pitches:?}");
        assert!(
            pitches.contains(&38) || pitches.contains(&42) || pitches.contains(&48),
            "hits found: {pitches:?}"
        );
        assert!(
            hits.len() >= 4,
            "expected at least 4 onsets, got {}",
            hits.len()
        );
    }

    #[test]
    fn rpp_parse_and_profile_and_riff_grid() {
        let tmp = tempdir().unwrap();
        let sr = 48_000u32;
        let mut x = vec![0.0f32; sr as usize * 4];
        for beat in 0..8 {
            let s0 = (beat * sr as usize / 2) + if beat % 2 == 0 { 0 } else { sr as usize / 8 };
            for i in 0..(sr as usize / 8) {
                let t = i as f64 / sr as f64;
                if s0 + i < x.len() {
                    x[s0 + i] = ((2.0 * PI * 100.0 * t).sin() * (-t * 30.0).exp()) as f32;
                }
            }
        }
        let wav_path = tmp.path().join("stem.wav");
        write_test_wav(&wav_path, sr, &[x]);
        let rpp = format!(
            "<REAPER_PROJECT\n  TEMPO 120 4 4\n  <TRACK\n    NAME \"GTR Test\"\n    <ITEM\n      POSITION 0\n      LENGTH 4\n      SOURCE WAVE\n        FILE \"{}\"\n      >\n    >\n  >\n>\n",
            wav_path.to_string_lossy().replace('\\', "/")
        );
        let rpp_path = tmp.path().join("proj.rpp");
        std::fs::write(&rpp_path, rpp).unwrap();
        let g = riff_grid(&rpp_path.to_string_lossy(), "GTR Test", 2, 0, 16, 100.0, 0).unwrap();
        assert_eq!(g["kick"].as_str().unwrap().len(), 32);
        assert_eq!(g["tempo"], 120.0);
        let p = profile_track(&rpp_path.to_string_lossy(), "GTR Test", None, 0, None).unwrap();
        assert!(p["bars"].as_array().unwrap().len() >= 2);
        assert!(!p["segments"].as_array().unwrap().is_empty());
    }
}

#[cfg(test)]
mod wave6_dsp_tests {
    use super::*;

    fn write_float_wav(path: &std::path::Path, sr: u32, samples: &[f32]) {
        let nch = 1u16;
        let bits = 32u16;
        let data_len = (samples.len() * 4) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        bytes.extend_from_slice(&nch.to_le_bytes());
        bytes.extend_from_slice(&sr.to_le_bytes());
        bytes.extend_from_slice(&(sr * 4).to_le_bytes());
        bytes.extend_from_slice(&(nch * (bits / 8)).to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for &s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn tiny_sample_rate_wav_rejected_and_nan_samples_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        let bad_sr = dir.path().join("sr10.wav");
        write_float_wav(&bad_sr, 10, &[0.1, 0.2, 0.3]);
        assert!(read_wav(bad_sr.to_str().unwrap()).is_err());

        let nan_wav = dir.path().join("nan.wav");
        let mut s: Vec<f32> = (0..48000)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * (i as f32 / 48000.0)).sin() * 0.5)
            .collect();
        s[100] = f32::NAN;
        s[500] = f32::INFINITY;
        write_float_wav(&nan_wav, 48000, &s);
        let w = read_wav(nan_wav.to_str().unwrap()).unwrap();
        assert!(w.channels[0].iter().all(|v| v.is_finite()));
        let l = loudness(&w.channels, w.sample_rate);
        assert_eq!(l["silent"], false, "{l}");
        assert!(l["integrated_lufs"].as_f64().unwrap() > -20.0, "{l}");
    }

    #[test]
    fn loud_short_signal_not_silent_and_true_peak_not_below_sample_peak() {
        let sr = 48000u32;
        let short: Vec<f32> = (0..4800)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / sr as f32)).sin() * 0.5)
            .collect();
        let l = loudness(&[short], sr);
        assert_eq!(l["silent"], false, "{l}");
        assert!(l["integrated_lufs"].as_f64().unwrap() > -20.0, "{l}");

        let mut imp = vec![0.0f32; 4800];
        imp[100] = 1.0;
        let li = loudness(&[imp], sr);
        let tp = li["true_peak_dbtp"].as_f64().unwrap();
        let sp = li["sample_peak_dbfs"].as_f64().unwrap();
        assert!(
            tp >= sp - 1e-9,
            "true peak {tp} must be >= sample peak {sp}"
        );
    }

    #[test]
    fn drum_transcribe_click_at_tail_does_not_panic_and_zero_hop_safe() {
        let sr = 48000u32;
        let mut mono = vec![0.0f32; sr as usize];
        for &base in &[sr as usize - 1500, sr as usize - 900] {
            for k in 0..40 {
                mono[base + k] = if k % 2 == 0 { 0.9 } else { -0.9 };
            }
        }
        let res = transcribe_drums(&[mono], sr, 1.2);
        assert!(res.is_ok(), "{res:?}");
        assert!(hop_energy(&[0.5, 0.6], 0).is_empty());

        let uneq = WavData {
            sample_rate: sr,
            channels: vec![vec![0.0; 1000], vec![0.0; 100]],
        };
        let _ = trim_wav(&uneq, Some(0.0), Some(0.05));
    }
}


#[cfg(test)]
mod loudness_lra_ground_truth_tests {
    use super::*;

    fn sine(amp: f64, freq: f64, secs: f64, sr: u32) -> Vec<f32> {
        let n = (sr as f64 * secs) as usize;
        (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * freq * i as f64 / sr as f64).sin()) as f32).collect()
    }

    #[test]
    fn lra_tracks_quiet_loud_blocks_vs_steady_signal() {
        let sr = 48_000u32;
        let steady = sine(0.2, 1_000.0, 40.0, sr);
        let l_steady = loudness(&[steady.clone(), steady], sr);
        let lra_steady = l_steady["loudness_range_lu"].as_f64().unwrap();
        assert!(lra_steady < 2.0, "steady sine should have small LRA, got {lra_steady}");

        // BS.1770/EBU R128 LRA applies a -20 LU relative gate: use verse/chorus contrast ~9.5 dB (above gate).
        let quiet = sine(0.13, 1_000.0, 20.0, sr);
        let loud = sine(0.4, 1_000.0, 20.0, sr);
        let mut mixed = quiet.clone();
        mixed.extend_from_slice(&loud);
        let l_dyn = loudness(&[mixed.clone(), mixed], sr);
        let lra_dyn = l_dyn["loudness_range_lu"].as_f64().unwrap();
        assert!(lra_dyn > 6.0 && lra_dyn < 14.0, "20s blocks ~9.5 dB apart should give LRA ~9-11 LU, got {lra_dyn}");

        // Integrated BS.1770 gate is -10 LU below mean: use <10 dB contrast so both sections pass gate and LUFS sits strictly between.
        let q2 = sine(0.16, 1_000.0, 20.0, sr);
        let l2 = sine(0.35, 1_000.0, 20.0, sr);
        let q_lufs = loudness(&[q2.clone(), q2.clone()], sr)["integrated_lufs"].as_f64().unwrap();
        let loud_lufs = loudness(&[l2.clone(), l2.clone()], sr)["integrated_lufs"].as_f64().unwrap();
        let mut m2 = q2;
        m2.extend(l2);
        let lufs_dyn = loudness(&[m2.clone(), m2], sr)["integrated_lufs"].as_f64().unwrap();
        assert!(q_lufs + 1.0 < lufs_dyn && lufs_dyn < loud_lufs - 1.0, "gated integrated LUFS {lufs_dyn} should sit between {q_lufs} and {loud_lufs}");
    }

    #[test]
    fn float_samples_over_zero_dbfs_and_hard_clipped_flat_top_are_distinguished() {
        let sr = 48_000u32;
        let total = sr as usize * 2;
        let over = sine(1.3, 1_000.0, 2.0, sr);
        let l_over = loudness(&[over], sr);
        let over_cnt = l_over["samples_over_0dbfs"].as_u64().unwrap();
        assert!(over_cnt > (total as u64) / 5 && over_cnt < (total as u64 * 3) / 4, "sine 1.3 should have ~44% samples over 0 dBFS, got {over_cnt}/{total}");
        let peak_db = l_over["sample_peak_dbfs"].as_f64().unwrap();
        assert!((peak_db - 2.28).abs() < 0.05, "sample peak of 1.3 sine should be ~2.28 dBFS, got {peak_db}");
        assert!(l_over["true_peak_dbtp"].as_f64().unwrap() >= peak_db - 0.2, "true peak must not be meaningfully below sample peak");

        let clipped: Vec<f32> = sine(1.5, 1_000.0, 2.0, sr).into_iter().map(|v| v.clamp(-1.0, 1.0)).collect();
        let l_clip = loudness(&[clipped], sr);
        assert_eq!(l_over["silent"], json!(false));
        assert_eq!(l_clip["samples_over_0dbfs"].as_u64().unwrap(), 0, "clamped +-1.0 samples are never strictly > 0 dBFS");
        assert!(l_clip["flat_top_sample_count"].as_u64().unwrap() > 5_000, "hard-clipped sine must report flat-top samples");
        assert!(l_clip["flat_top_ratio"].as_f64().unwrap() > 0.05, "flat_top_ratio must be non-trivial on hard clipping");

        let sil = loudness(&[vec![0.0; 48_000], vec![0.0; 48_000]], sr);
        assert_eq!(sil["silent"], json!(true));
        assert!(sil["integrated_lufs"].as_f64().unwrap() <= -65.0);
    }
}
