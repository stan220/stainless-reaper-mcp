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
    if nch == 0 || sr == 0 {
        return Err(format!("Invalid channel count or sample rate in {path}"));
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
            channels[c][f] = v as f32;
        }
    }
    Ok(WavData {
        sample_rate: sr,
        channels,
    })
}

#[derive(Clone, Copy, Default)]
struct Biquad {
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
    fn process(&mut self, x: f64) -> f64 {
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

fn k_weighting_filters(sr: f64) -> Vec<Biquad> {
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
        for &v in &ch[start..start + len] {
            s += v * v;
        }
        power += s / len as f64;
    }
    -0.691 + 10.0 * power.max(1e-20).log10()
}

fn true_peak_4x(x: &[f32]) -> f64 {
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
    let short_term_max = st_vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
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

#[allow(clippy::needless_range_loop)]
pub fn spectrum(channels: &[Vec<f32>], sr: u32) -> Value {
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

    let n_fft = 4096usize;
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

    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let win: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n_fft - 1) as f64).cos())
        .collect();
    let wsum2: f64 = win.iter().map(|w| w * w).sum();
    let bins = n_fft / 2;
    let mut psd = vec![0.0f64; bins];
    let max_frames = 64usize;
    let step = ((n - n_fft).max(1) / max_frames).max(1);
    let mut frames = 0usize;
    let mut start = 0usize;
    while start + n_fft <= n && frames < max_frames {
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
        for k in 1..bins {
            let pl = l_buf[k].re * l_buf[k].re + l_buf[k].im * l_buf[k].im;
            let pr = r_buf[k].re * r_buf[k].re + r_buf[k].im * r_buf[k].im;
            let p = 2.0 * 0.5 * (pl + pr) / (n_fft as f64 * wsum2);
            psd[k] += p;
        }
        frames += 1;
        start += step;
    }
    if frames > 1 {
        for v in &mut psd {
            *v /= frames as f64;
        }
    }

    let bin_hz = sr_f / n_fft as f64;
    let mut bands = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for &c in &OCTAVE_CENTERS {
        let lo = c / 2.0f64.sqrt();
        let hi = c * 2.0f64.sqrt();
        if lo >= sr_f / 2.0 {
            continue;
        }
        let k0 = ((lo / bin_hz).ceil() as usize).max(1);
        let k1 = ((hi / bin_hz).floor() as usize).min(bins - 2);
        let mut sum = 0.0;
        for k in k0..=k1.max(k0) {
            if k < bins && (k as f64 * bin_hz) < hi {
                sum += psd[k];
            }
        }
        let level = db10(sum);
        bands.push(json!({ "hz": c, "center_hz": c, "dbfs": r1(level) }));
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
        let mag = psd[k].max(0.0).sqrt();
        centroid_num += f * mag;
        centroid_den += mag;
    }
    let centroid = if centroid_den > 1e-20 {
        centroid_num / centroid_den
    } else {
        0.0
    };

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
    out["centroid_hz"] = json!((centroid * 10.0).round() / 10.0);
    out["tilt_db_per_octave"] = json!(r1(tilt));
    out
}

pub fn hop_energy(samples: &[f32], hop: usize) -> Vec<f64> {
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
