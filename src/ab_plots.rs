use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde_json::{Value, json};

use crate::audio_dsp::{self, WavData};
use std::f64::consts::PI;

#[derive(Debug, Clone)]
pub struct PlotFragment {
    pub start_frac: f64,
    pub end_frac: f64,
    pub name: String,
    pub flagged: bool,
    pub clicks_flagged: bool,
    pub rms_delta_db: f64,
    pub dropout_fracs: Vec<f64>,
    pub click_fracs: Vec<f64>,
}

type Rgb = (u8, u8, u8);

const BG: Rgb = (16, 18, 24);
const PANEL: Rgb = (23, 26, 34);
const GRID: Rgb = (52, 58, 72);
const AXIS: Rgb = (110, 118, 134);
const TEXT: Rgb = (222, 226, 234);
const MUTED: Rgb = (150, 158, 174);
const COL_A: Rgb = (80, 175, 255);
const COL_B: Rgb = (255, 166, 62);
const RED: Rgb = (236, 78, 78);
const GREEN: Rgb = (92, 200, 124);
const YELLOW: Rgb = (238, 212, 82);

struct Canvas {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize, bg: Rgb) -> Self {
        let mut rgb = vec![0u8; w * h * 3];
        for px in rgb.as_chunks_mut::<3>().0 {
            px[0] = bg.0;
            px[1] = bg.1;
            px[2] = bg.2;
        }
        Self { w, h, rgb }
    }

    fn put(&mut self, x: isize, y: isize, c: Rgb) {
        if x < 0 || y < 0 || x >= self.w as isize || y >= self.h as isize {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 3;
        self.rgb[i] = c.0;
        self.rgb[i + 1] = c.1;
        self.rgb[i + 2] = c.2;
    }

    fn fill_rect(&mut self, x: isize, y: isize, w: usize, h: usize, c: Rgb) {
        for yy in y.max(0)..(y + h as isize).min(self.h as isize) {
            for xx in x.max(0)..(x + w as isize).min(self.w as isize) {
                self.put(xx, yy, c);
            }
        }
    }

    fn rect_outline(&mut self, x: isize, y: isize, w: usize, h: usize, c: Rgb) {
        let x1 = x + w as isize - 1;
        let y1 = y + h as isize - 1;
        self.line(x, y, x1, y, c, 1);
        self.line(x, y1, x1, y1, c, 1);
        self.line(x, y, x, y1, c, 1);
        self.line(x1, y, x1, y1, c, 1);
    }

    fn line(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, c: Rgb, thick: usize) {
        let (dx, sx) = ((x1 - x0).abs(), if x0 < x1 { 1 } else { -1 });
        let (dy, sy) = (-(y1 - y0).abs(), if y0 < y1 { 1 } else { -1 });
        let mut err = dx + dy;
        let (mut x, mut y) = (x0, y0);
        let half = (thick / 2) as isize;
        loop {
            for oy in -half..=half {
                for ox in -half..=half {
                    self.put(x + ox, y + oy, c);
                }
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn dashed_vline(&mut self, x: isize, y0: isize, y1: isize, c: Rgb) {
        let mut y = y0;
        while y < y1 {
            let e = (y + 5).min(y1);
            self.line(x, y, x, e, c, 1);
            y += 9;
        }
    }

    fn text<X: TryInto<isize>, Y: TryInto<isize>>(
        &mut self,
        x: X,
        y: Y,
        s: &str,
        c: Rgb,
        scale: usize,
    ) {
        let mut cx: isize = x.try_into().ok().unwrap_or(0);
        let y: isize = y.try_into().ok().unwrap_or(0);
        for ch in s.chars() {
            let glyph = glyph_for(ch.to_ascii_uppercase());
            for (col, bits) in glyph.iter().enumerate() {
                for row in 0..7usize {
                    if (bits >> row) & 1 == 1 {
                        self.fill_rect(
                            cx + (col * scale) as isize,
                            y + (row * scale) as isize,
                            scale,
                            scale,
                            c,
                        );
                    }
                }
            }
            cx += (6 * scale) as isize;
            if cx > self.w as isize - 6 {
                break;
            }
        }
    }

    fn text_clipped<X: TryInto<isize>, Y: TryInto<isize>>(
        &mut self,
        x: X,
        y: Y,
        s: &str,
        c: Rgb,
        scale: usize,
        max_w: usize,
    ) {
        let max_chars = (max_w / (6 * scale)).max(1);
        let mut t: String = s.chars().take(max_chars).collect();
        if s.chars().count() > max_chars && max_chars >= 2 {
            t.pop();
            t.push('.');
        }
        self.text(x, y, &t, c, scale);
    }

    fn save(&self, out_path: &str) -> Result<(), String> {
        if let Some(parent) = std::path::Path::new(out_path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create PNG output folder: {e}"))?;
        }
        audio_dsp::write_rgb_png(self.w, self.h, &self.rgb, out_path)
    }
}

fn glyph_for(c: char) -> [u8; 5] {
    match c {
        '0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        '1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        '2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
        '4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
        '7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
        'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        'B' => [0x7F, 0x49, 0x49, 0x49, 0x36],
        'C' => [0x3E, 0x41, 0x41, 0x41, 0x22],
        'D' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
        'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        'F' => [0x7F, 0x09, 0x09, 0x09, 0x01],
        'G' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
        'H' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
        'I' => [0x00, 0x41, 0x7F, 0x41, 0x00],
        'J' => [0x20, 0x40, 0x41, 0x3F, 0x01],
        'K' => [0x7F, 0x08, 0x14, 0x22, 0x41],
        'L' => [0x7F, 0x40, 0x40, 0x40, 0x40],
        'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        'O' => [0x3E, 0x41, 0x41, 0x41, 0x3E],
        'P' => [0x7F, 0x09, 0x09, 0x09, 0x06],
        'Q' => [0x3E, 0x41, 0x51, 0x21, 0x5E],
        'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'T' => [0x01, 0x01, 0x7F, 0x01, 0x01],
        'U' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
        'V' => [0x1F, 0x20, 0x40, 0x20, 0x1F],
        'W' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
        'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
        'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        '+' => [0x08, 0x08, 0x3E, 0x08, 0x08],
        '-' => [0x08, 0x08, 0x08, 0x08, 0x08],
        '.' => [0x00, 0x00, 0x60, 0x60, 0x00],
        ',' => [0x00, 0x50, 0x20, 0x00, 0x00],
        ':' => [0x00, 0x36, 0x36, 0x00, 0x00],
        '/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        '%' => [0x63, 0x13, 0x08, 0x64, 0x63],
        '(' => [0x00, 0x1C, 0x22, 0x41, 0x00],
        ')' => [0x00, 0x41, 0x22, 0x1C, 0x00],
        '_' => [0x40, 0x40, 0x40, 0x40, 0x40],
        '=' => [0x14, 0x14, 0x14, 0x14, 0x14],
        '<' => [0x08, 0x14, 0x22, 0x41, 0x00],
        '>' => [0x00, 0x41, 0x22, 0x14, 0x08],
        '#' => [0x14, 0x7F, 0x14, 0x7F, 0x14],
        _ => [0; 5],
    }
}

fn db10(x: f64) -> f64 {
    10.0 * x.max(1e-20).log10()
}

fn mono_vec(channels: &[Vec<f32>]) -> Vec<f64> {
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    (0..n)
        .map(|i| {
            channels
                .iter()
                .map(|c| c.get(i).copied().unwrap_or(0.0) as f64)
                .sum::<f64>()
                / channels.len().max(1) as f64
        })
        .collect()
}

fn spectrum_curve(
    channels: &[Vec<f32>],
    sr: u32,
    f_min: f64,
    f_max: f64,
    n_pts: usize,
) -> Vec<f64> {
    let (psd, bin_hz) = audio_dsp::compute_psd(channels, sr, 4096, 64);
    (0..n_pts)
        .map(|i| {
            let f = f_min * (f_max / f_min).powf(i as f64 / (n_pts - 1) as f64);
            let e = audio_dsp::band_power(&psd, bin_hz, f * 0.96, f * 1.04);
            db10(e)
        })
        .collect()
}

fn rms_curve(channels: &[Vec<f32>], sr: u32, win_s: f64, hop_s: f64) -> Vec<f64> {
    let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let dur = n as f64 / sr.max(1) as f64;
    if dur < win_s * 0.5 || dur <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut t = 0.0f64;
    while t + win_s <= dur + 1e-6 {
        out.push(crate::fragment_compare::rms_db_of_range(
            channels,
            sr,
            t,
            t + win_s,
        ));
        t += hop_s;
    }
    out
}

#[derive(Clone, Copy)]
struct LineArea {
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    vmin: f64,
    vmax: f64,
}

fn draw_polyline_y(cv: &mut Canvas, vals: &[f64], area: LineArea, color: Rgb, thick: usize) {
    let (x0, x1, y0, y1, vmin, vmax) = (area.x0, area.x1, area.y0, area.y1, area.vmin, area.vmax);
    if vals.len() < 2 || x1 <= x0 {
        return;
    }
    let span = (vmax - vmin).max(1e-6);
    let py = |v: f64| -> isize {
        let u = ((v - vmin) / span).clamp(0.0, 1.0);
        (y1 as f64 - u * (y1 - y0) as f64).round() as isize
    };
    for i in 1..vals.len() {
        let xa = x0 as f64 + (i - 1) as f64 * (x1 - x0) as f64 / (vals.len() - 1) as f64;
        let xb = x0 as f64 + i as f64 * (x1 - x0) as f64 / (vals.len() - 1) as f64;
        cv.line(
            xa.round() as isize,
            py(vals[i - 1]),
            xb.round() as isize,
            py(vals[i]),
            color,
            thick,
        );
    }
}

fn place_fragment_labels(
    cv: &mut Canvas,
    fragments: &[PlotFragment],
    left: usize,
    pw: usize,
    row_ys: [isize; 3],
    max_w_cap: usize,
) {
    let mut order: Vec<usize> = (0..fragments.len()).collect();
    order.sort_by(|a, b| {
        fragments[*a]
            .start_frac
            .partial_cmp(&fragments[*b].start_frac)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let xs_list: Vec<isize> = order
        .iter()
        .map(|&i| {
            (left as f64 + fragments[i].start_frac.clamp(0.0, 1.0) * pw as f64).round() as isize
        })
        .collect();
    let mut row_right = [isize::MIN; 3];
    for (pos, &idx) in order.iter().enumerate() {
        let fr = &fragments[idx];
        let xs = xs_list[pos];
        let next_xs = xs_list
            .get(pos + 1)
            .copied()
            .unwrap_or(xs + max_w_cap as isize);
        let chosen = (0..3).find(|&r| xs >= row_right[r]);
        let Some(r) = chosen else {
            continue;
        };
        let max_chars = (((next_xs - xs - 4).max(12)) as usize / 6)
            .min(max_w_cap / 6)
            .max(2);
        let shown: String = fr.name.chars().take(max_chars).collect();
        let used_w = (shown.chars().count() * 6) as isize;
        cv.text_clipped(
            xs + 1,
            row_ys[r],
            &fr.name,
            if fr.flagged { RED } else { TEXT },
            1,
            max_chars * 6,
        );
        row_right[r] = xs + used_w + 8;
    }
}

pub fn render_overview_png(
    wa: Option<&WavData>,
    wb: &WavData,
    global_octave_bands: &[Value],
    fragments: &[PlotFragment],
    rms_threshold_db: f64,
    out_path: &str,
) -> Result<Value, String> {
    let w = 1600usize;
    let h = 1196usize;
    let left = 100usize;
    let right = 40usize;
    let pw = w - left - right;
    let mut cv = Canvas::new(w, h, BG);

    cv.text(
        24,
        14,
        "AB FRAGMENT REPORT  (BLUE=A REF, ORANGE=B RENDER, RED=FLAGGED)",
        TEXT,
        2,
    );
    cv.text(24, 38, "BLUE: A REFERENCE   ORANGE: B RENDER", MUTED, 1);

    // Top timeline strip with fragment boundaries and names (x axis in seconds across compared window).
    let strip_y = 62usize;
    let strip_h = 94usize;
    cv.fill_rect(left as isize, strip_y as isize, pw, strip_h, PANEL);
    cv.rect_outline(left as isize, strip_y as isize, pw, strip_h, GRID);
    cv.text(8, strip_y + 8, "TIME", TEXT, 1);
    let total_dur_s = (wb.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64
        / wb.sample_rate.max(1) as f64)
        .max(0.1);
    for i in 0..=5 {
        let u = i as f64 / 5.0;
        let xx = left as isize + (u * pw as f64).round() as isize;
        let sec_lbl = format!("{}S", (u * total_dur_s).round() as i64);
        cv.text(
            xx - (sec_lbl.len() as isize * 3),
            strip_y as isize + 76,
            &sec_lbl,
            MUTED,
            1,
        );
    }

    let px_of_frac =
        |frac: f64| -> isize { (left as f64 + frac.clamp(0.0, 1.0) * pw as f64).round() as isize };
    for fr in fragments {
        let xs = px_of_frac(fr.start_frac);
        let xe = px_of_frac(fr.end_frac);
        cv.dashed_vline(
            xs,
            strip_y as isize,
            (strip_y + strip_h) as isize,
            if fr.flagged { RED } else { GRID },
        );
        if fr.flagged {
            cv.fill_rect(
                xs + 1,
                (strip_y + 1) as isize,
                ((xe - xs).max(3)) as usize,
                4,
                RED,
            );
        }
    }
    place_fragment_labels(
        &mut cv,
        fragments,
        left,
        pw,
        [
            strip_y as isize + 7,
            strip_y as isize + 23,
            strip_y as isize + 39,
        ],
        150,
    );

    // Panel 1: log-frequency average spectra A and B + band raw_delta_db bar sub-row.
    let p1_y = 172usize;
    let p1_h = 320usize;
    cv.fill_rect(left as isize, p1_y as isize, pw, p1_h, PANEL);
    cv.rect_outline(left as isize, p1_y as isize, pw, p1_h, GRID);
    cv.text(8, p1_y + 6, "SPEC", TEXT, 1);
    cv.text(8, p1_y + 18, "DBFS", MUTED, 1);

    let spec_plot_y = p1_y + 28;
    let spec_plot_h = 192usize;
    let f_min = 30.0f64;
    let f_max = 20_000.0f64;
    let n_pts = 160usize;
    let spec_a = wa.map(|w| spectrum_curve(&w.channels, w.sample_rate, f_min, f_max, n_pts));
    let spec_b = spectrum_curve(&wb.channels, wb.sample_rate, f_min, f_max, n_pts);
    let mut all_db: Vec<f64> = spec_b.clone();
    if let Some(sa) = &spec_a {
        all_db.extend_from_slice(sa);
    }
    let vmax_db = all_db.iter().cloned().fold(-60.0f64, f64::max).ceil();
    let vmin_db = (vmax_db - 60.0)
        .max(all_db.iter().cloned().fold(0.0f64, f64::min).floor() - 6.0)
        .min(vmax_db - 20.0);

    for i in 0..6 {
        let yy = spec_plot_y + i * (spec_plot_h / 5);
        cv.line(
            left as isize,
            yy as isize,
            (left + pw) as isize,
            yy as isize,
            GRID,
            1,
        );
        let db_lbl = format!(
            "{}DB",
            (vmax_db - i as f64 * (vmax_db - vmin_db) / 5.0).round() as i64
        );
        let lw = (db_lbl.len() as isize * 6) as usize;
        cv.text((left - 8) as isize - lw as isize, yy - 4, &db_lbl, MUTED, 1);
    }
    let freq_ticks = [
        30.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0,
    ];
    for f in freq_ticks {
        let u = (f / f_min).ln() / (f_max / f_min).ln();
        let xx = (left as f64 + u * pw as f64).round() as isize;
        cv.line(
            xx,
            spec_plot_y as isize,
            xx,
            (spec_plot_y + spec_plot_h) as isize,
            GRID,
            1,
        );
        let lbl = if f >= 1000.0 {
            format!("{}K", (f / 1000.0).round() as i64)
        } else {
            format!("{}", f.round() as i64)
        };
        cv.text(
            xx - 8,
            (spec_plot_y + spec_plot_h + 4) as isize,
            &lbl,
            MUTED,
            1,
        );
    }
    let spec_area = LineArea {
        x0: left,
        x1: left + pw,
        y0: spec_plot_y,
        y1: spec_plot_y + spec_plot_h,
        vmin: vmin_db,
        vmax: vmax_db,
    };
    if let Some(sa) = &spec_a {
        draw_polyline_y(&mut cv, sa, spec_area, COL_A, 2);
    }
    draw_polyline_y(&mut cv, &spec_b, spec_area, COL_B, 2);

    // Band raw_delta_db bars along same log-frequency axis at bottom of panel 1.
    let bars_y0 = spec_plot_y + spec_plot_h + 24;
    let bars_h = p1_h - (bars_y0 - p1_y) - 8;
    let zero_y = (bars_y0 + bars_h / 2) as isize;
    cv.line(left as isize, zero_y, (left + pw) as isize, zero_y, AXIS, 1);
    let max_band_abs = global_octave_bands
        .iter()
        .map(|b| b["raw_delta_db"].as_f64().unwrap_or(0.0).abs())
        .fold(6.0f64, f64::max)
        .min(30.0);
    cv.text(8, bars_y0 + 2, "B-A DB", MUTED, 1);
    for b in global_octave_bands {
        let hz = b["center_hz"].as_f64().unwrap_or(0.0);
        let d = b["raw_delta_db"].as_f64().unwrap_or(0.0);
        if hz < f_min || hz > f_max {
            continue;
        }
        let u = (hz / f_min).ln() / (f_max / f_min).ln();
        let xx = (left as f64 + u * pw as f64).round() as isize;
        let bh = (d.abs() / max_band_abs * (bars_h as f64 * 0.46)).round() as isize;
        let col = if d.abs() > 3.0 { RED } else { GREEN };
        if d >= 0.0 {
            cv.fill_rect(xx - 4, zero_y - bh, 8, bh.max(1) as usize, col);
        } else {
            cv.fill_rect(xx - 4, zero_y, 8, bh.max(1) as usize, col);
        }
    }

    // Panel 2: short-term RMS curves (0.5s window, 0.25s hop) in dBFS + dropout/click markers.
    let p2_y = 504usize;
    let p2_h = 320usize;
    cv.fill_rect(left as isize, p2_y as isize, pw, p2_h, PANEL);
    cv.rect_outline(left as isize, p2_y as isize, pw, p2_h, GRID);
    cv.text(8, p2_y + 6, "RMS", TEXT, 1);
    cv.text(8, p2_y + 18, "DBFS", MUTED, 1);
    let rms_plot_y = p2_y + 28;
    let rms_plot_h = p2_h - 58;
    let c_a = wa
        .map(|w| rms_curve(&w.channels, w.sample_rate, 0.5, 0.25))
        .unwrap_or_default();
    let c_b = rms_curve(&wb.channels, wb.sample_rate, 0.5, 0.25);
    let mut rms_min = -60.0f64;
    let mut rms_max = -10.0f64;
    for v in c_a.iter().chain(c_b.iter()) {
        rms_min = rms_min.min(*v);
        rms_max = rms_max.max(*v);
    }
    rms_min = rms_min.floor() - 3.0;
    rms_max = rms_max.ceil() + 3.0;
    for i in 0..5 {
        let yy = rms_plot_y + i * (rms_plot_h / 4);
        cv.line(
            left as isize,
            yy as isize,
            (left + pw) as isize,
            yy as isize,
            GRID,
            1,
        );
        let lbl = format!(
            "{}DB",
            (rms_max - i as f64 * (rms_max - rms_min) / 4.0).round() as i64
        );
        let lw = (lbl.len() as isize * 6) as usize;
        cv.text((left - 8) as isize - lw as isize, yy - 4, &lbl, MUTED, 1);
    }
    for i in 0..=5 {
        let u = i as f64 / 5.0;
        let xx = left as isize + (u * pw as f64).round() as isize;
        let sec_lbl = format!("{}S", (u * total_dur_s).round() as i64);
        cv.text(
            xx - (sec_lbl.len() as isize * 3),
            (rms_plot_y + rms_plot_h + 6) as isize,
            &sec_lbl,
            MUTED,
            1,
        );
    }
    let rms_area = LineArea {
        x0: left,
        x1: left + pw,
        y0: rms_plot_y,
        y1: rms_plot_y + rms_plot_h,
        vmin: rms_min,
        vmax: rms_max,
    };
    draw_polyline_y(&mut cv, &c_a, rms_area, COL_A, 2);
    draw_polyline_y(&mut cv, &c_b, rms_area, COL_B, 2);

    for fr in fragments {
        let xs = px_of_frac(fr.start_frac);
        cv.dashed_vline(
            xs,
            rms_plot_y as isize,
            (rms_plot_y + rms_plot_h) as isize,
            if fr.flagged { RED } else { GRID },
        );
        for &df in &fr.dropout_fracs {
            let xm = (left as f64 + df.clamp(0.0, 1.0) * pw as f64).round() as isize;
            cv.line(
                xm,
                (rms_plot_y + rms_plot_h) as isize,
                xm,
                (rms_plot_y + rms_plot_h - 16) as isize,
                RED,
                3,
            );
        }
        for &cf in &fr.click_fracs {
            let xm = (left as f64 + cf.clamp(0.0, 1.0) * pw as f64).round() as isize;
            let cc = if fr.clicks_flagged {
                YELLOW
            } else {
                (125, 150, 190)
            };
            cv.line(
                xm,
                rms_plot_y as isize,
                xm,
                (rms_plot_y + 10) as isize,
                cc,
                2,
            );
        }
    }
    cv.text(
        (left + 12) as isize,
        (rms_plot_y + 4) as isize,
        "RED BOTTOM=DROPOUT  GREY TOP=CLICKS (YELLOW IF FLAGGED)",
        MUTED,
        1,
    );

    // Panel 3: per-fragment rms_delta_db bars positioned on timeline + value labels.
    let p3_y = 836usize;
    let p3_h = 340usize;
    cv.fill_rect(left as isize, p3_y as isize, pw, p3_h, PANEL);
    cv.rect_outline(left as isize, p3_y as isize, pw, p3_h, GRID);
    cv.text(8, p3_y + 6, "RMS", TEXT, 1);
    cv.text(8, p3_y + 18, "DELTA", MUTED, 1);
    let d_plot_y = p3_y + 28;
    let d_plot_h = 224usize;
    let max_abs_rms = fragments
        .iter()
        .map(|f| f.rms_delta_db.abs())
        .fold(rms_threshold_db * 2.0, f64::max)
        .max(3.0);
    let zero = (d_plot_y as f64 + d_plot_h as f64 / 2.0).round() as isize;
    cv.line(left as isize, zero, (left + pw) as isize, zero, AXIS, 1);
    for frac in [0.25, 0.75] {
        let yy = (d_plot_y as f64 + frac * d_plot_h as f64).round() as isize;
        cv.line(left as isize, yy, (left + pw) as isize, yy, GRID, 1);
    }
    cv.text(14, zero - 4, "0DB", MUTED, 1);
    cv.text(
        4,
        d_plot_y + 2,
        format!("+{}", (max_abs_rms).round() as i64).as_str(),
        MUTED,
        1,
    );
    cv.text(
        8,
        d_plot_y + d_plot_h - 10,
        format!("-{}", (max_abs_rms).round() as i64).as_str(),
        MUTED,
        1,
    );

    for fr in fragments.iter() {
        let xs = px_of_frac(fr.start_frac);
        let xe = px_of_frac(fr.end_frac);
        let cx = (xs + xe) / 2;
        let bw = ((xe - xs - 6).clamp(6, 90)) as usize;
        let bh = (fr.rms_delta_db.abs() / max_abs_rms * (d_plot_h as f64 * 0.44)).round() as isize;
        let over = fr.rms_delta_db.abs() > rms_threshold_db;
        let col = if fr.flagged || over { RED } else { GREEN };
        if fr.rms_delta_db >= 0.0 {
            cv.fill_rect(
                cx - (bw as isize / 2),
                zero - bh,
                bw,
                bh.max(2) as usize,
                col,
            );
        } else {
            cv.fill_rect(cx - (bw as isize / 2), zero, bw, bh.max(2) as usize, col);
        }
        let lbl = format!("{:+.1}", fr.rms_delta_db);
        let ly = if fr.rms_delta_db >= 0.0 {
            zero - bh - 14
        } else {
            zero + bh + 4
        };
        cv.text(
            cx - (lbl.len() as isize * 3),
            ly.clamp(d_plot_y as isize, (d_plot_y + d_plot_h - 10) as isize),
            &lbl,
            if over { RED } else { TEXT },
            1,
        );
    }
    place_fragment_labels(
        &mut cv,
        fragments,
        left,
        pw,
        [
            (d_plot_y + d_plot_h + 12) as isize,
            (d_plot_y + d_plot_h + 30) as isize,
            (d_plot_y + d_plot_h + 48) as isize,
        ],
        150,
    );

    cv.save(out_path)?;
    Ok(json!({
        "png_path": out_path,
        "width": w,
        "height": h,
        "panels": ["log-frequency A/B average spectra + per-band raw_delta_db bars", "short-term RMS dBFS A/B curves with dropout/click ticks", "per-fragment rms_delta_db bars with value labels and flag highlighting"],
    }))
}

#[allow(clippy::needless_range_loop)]
fn heat_spectrogram(
    channels: &[Vec<f32>],
    sr: u32,
    width: usize,
    height: usize,
    f_min: f64,
    f_max: f64,
) -> Vec<Vec<f64>> {
    let sr_f = sr.max(1) as f64;
    let mono = mono_vec(channels);
    let n = mono.len();
    let n_fft = 4096usize;
    let mut mat = vec![vec![-120.0f64; height]; width];
    if n < 256 {
        return mat;
    }
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(n_fft);
    let win: Vec<f64> = (0..n_fft)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n_fft - 1) as f64).cos())
        .collect();
    let bin_hz = sr_f / n_fft as f64;
    let frame_span = n.saturating_sub(n_fft);
    let step = if width > 1 {
        frame_span / (width - 1).max(1)
    } else {
        0
    };
    for x in 0..width {
        let start = (if width > 1 { x * step } else { 0 }).min(frame_span);
        let mut buf = vec![Complex::new(0.0, 0.0); n_fft];
        for j in 0..n_fft {
            let v = mono.get(start + j).copied().unwrap_or(0.0);
            buf[j] = Complex::new(v * win[j], 0.0);
        }
        fft.process(&mut buf);
        for y in 0..height {
            let frac = 1.0 - y as f64 / (height - 1).max(1) as f64;
            let fc = f_min * (f_max / f_min).powf(frac);
            let k0 = ((fc * 0.97 / bin_hz).floor() as usize).max(1);
            let k1 = ((fc * 1.03 / bin_hz).ceil() as usize)
                .min(n_fft / 2 - 1)
                .max(k0);
            let mut e = 0.0;
            for k in k0..=k1 {
                e += buf[k].norm_sqr();
            }
            mat[x][y] = db10(e);
        }
    }
    mat
}

fn diverging_color(diff_db: f64, lim_db: f64) -> Rgb {
    let t = (diff_db / lim_db.max(1.0)).clamp(-1.0, 1.0);
    let lerp = |a: f64, b: f64, u: f64| (a + (b - a) * u).round() as u8;
    if t < 0.0 {
        let u = -t;
        (
            lerp(242.0, 32.0, u),
            lerp(242.0, 92.0, u),
            lerp(246.0, 224.0, u),
        )
    } else {
        let u = t;
        (
            lerp(242.0, 224.0, u),
            lerp(242.0, 42.0, u),
            lerp(246.0, 42.0, u),
        )
    }
}

pub fn render_spectrograms_png(
    wa: Option<&WavData>,
    wb: &WavData,
    fragments: &[PlotFragment],
    out_path: &str,
) -> Result<Value, String> {
    let width = 1400usize;
    let row_h = 250usize;
    let gap = 28usize;
    let top_header = 78usize;
    let pad_l = 156usize;
    let pad_r = 24usize;
    let w = width + pad_l + pad_r;
    let h = top_header + 3 * row_h + 2 * gap + 34;
    let f_min = 30.0f64;
    let max_nyq = if let Some(a) = wa {
        (a.sample_rate.min(wb.sample_rate) as f64 / 2.0 - 100.0).min(20_000.0)
    } else {
        (wb.sample_rate as f64 / 2.0 - 100.0).min(20_000.0)
    };
    let f_max = max_nyq.max(1000.0);

    let mat_b = heat_spectrogram(&wb.channels, wb.sample_rate, width, row_h, f_min, f_max);
    let mat_a = wa
        .map(|a| heat_spectrogram(&a.channels, a.sample_rate, width, row_h, f_min, f_max))
        .unwrap_or_else(|| mat_b.clone());

    let mut max_db = -120.0f64;
    for row in mat_a.iter().chain(mat_b.iter()) {
        for &v in row {
            if v > max_db {
                max_db = v;
            }
        }
    }
    let floor_db = max_db - 80.0;

    let mut diffs: Vec<f64> = Vec::with_capacity(width * row_h / 4);
    for x in (0..width).step_by(2) {
        for y in (0..row_h).step_by(2) {
            let a = mat_a[x][y].max(floor_db);
            let b = mat_b[x][y].max(floor_db);
            diffs.push((b - a).abs());
        }
    }
    diffs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p90 = diffs
        .get((diffs.len() as f64 * 0.90) as usize)
        .copied()
        .unwrap_or(8.0);
    let lim_db = p90.clamp(6.0, 24.0).round();

    let mut cv = Canvas::new(w, h, BG);
    cv.text(
        16,
        8,
        "SPECTROGRAMS: A (ROW1) / B (ROW2) / B-A DIFF (ROW3)",
        TEXT,
        2,
    );
    cv.text(
        16,
        32,
        "LOG FREQ 30HZ-20KHZ   BLUE=B QUIETER  RED=B LOUDER   RED BARS ABOVE = FAILED FRAGMENTS",
        MUTED,
        1,
    );

    for r in 0..3 {
        let y0 = top_header + r * (row_h + gap);
        let label = match r {
            0 if wa.is_some() => "A REF".to_string(),
            0 => "B (NO A FILE)".to_string(),
            1 => "B RENDER".to_string(),
            _ => format!("B-A DB (+/-{lim_db} DB)"),
        };
        cv.text(8, y0 + 6, &label, TEXT, 1);
        for y in 0..row_h {
            for x in 0..width {
                let c = if r == 0 {
                    let v =
                        ((mat_a[x][y] - floor_db) / (max_db - floor_db).max(1.0)).clamp(0.0, 1.0);
                    audio_dsp::heat_color(v)
                } else if r == 1 {
                    let v =
                        ((mat_b[x][y] - floor_db) / (max_db - floor_db).max(1.0)).clamp(0.0, 1.0);
                    audio_dsp::heat_color(v)
                } else {
                    let a = mat_a[x][y].max(floor_db);
                    let b = mat_b[x][y].max(floor_db);
                    diverging_color(b - a, lim_db)
                };
                cv.put(pad_l as isize + x as isize, y0 as isize + y as isize, c);
            }
        }
        cv.rect_outline(pad_l as isize, y0 as isize, width, row_h, GRID);
        cv.text(pad_l as isize + 6, y0 as isize + 4, "20KHZ", MUTED, 1);
        cv.text(
            pad_l as isize + 6,
            y0 as isize + row_h as isize - 12,
            "30HZ",
            MUTED,
            1,
        );
        for fr in fragments {
            let xs = pad_l as isize
                + (fr.start_frac.clamp(0.0, 1.0) * (width - 1) as f64).round() as isize;
            let xe = pad_l as isize
                + (fr.end_frac.clamp(0.0, 1.0) * (width - 1) as f64).round() as isize;
            let bcol = if r == 2 {
                (150, 90, 90)
            } else {
                (235, 235, 245)
            };
            cv.line(xs, y0 as isize, xs, (y0 + row_h - 1) as isize, bcol, 1);
            if r == 0 {
                let bw = (xe - xs).max(3) as usize;
                let col = if fr.flagged { RED } else { (90, 190, 120) };
                cv.fill_rect(xs, y0 as isize - 12, bw, 10, col);
                cv.text_clipped(
                    xs + 1,
                    y0 as isize - 26,
                    &fr.name,
                    if fr.flagged { RED } else { TEXT },
                    1,
                    (xe - xs).max(24) as usize,
                );
            }
        }
    }
    cv.text(
        pad_l as isize,
        (top_header + 3 * row_h + 2 * gap + 10) as isize,
        "X AXIS: COMPARED TIMELINE SPAN (VERTICAL LINES = FRAGMENT BOUNDARIES)",
        MUTED,
        1,
    );

    cv.save(out_path)?;
    Ok(json!({
        "png_path": out_path,
        "width": w,
        "height": h,
        "diff_scale_db": format!("+/-{lim_db:.0} dB (blue = B quieter than A, red = B louder than A; 80 dB shared floor below loudest bin)"),
        "diff_limit_db": lim_db,
    }))
}
