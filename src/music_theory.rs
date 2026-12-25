use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const NOTE_NAMES_SHARP: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];
const NOTE_NAMES_FLAT: [&str; 12] = [
    "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B",
];

const MAJ_PROFILE: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MIN_PROFILE: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

const MAJOR_INTERVALS: [u8; 7] = [0, 2, 4, 5, 7, 9, 11];
const MINOR_INTERVALS: [u8; 7] = [0, 2, 3, 5, 7, 8, 10];
const HARMONIC_MINOR_INTERVALS: [u8; 7] = [0, 2, 3, 5, 7, 8, 11];
const MELODIC_MINOR_INTERVALS: [u8; 7] = [0, 2, 3, 5, 7, 9, 11];
const DORIAN_INTERVALS: [u8; 7] = [0, 2, 3, 5, 7, 9, 10];
const PHRYGIAN_INTERVALS: [u8; 7] = [0, 1, 3, 5, 7, 8, 10];
const LYDIAN_INTERVALS: [u8; 7] = [0, 2, 4, 6, 7, 9, 11];
const MIXOLYDIAN_INTERVALS: [u8; 7] = [0, 2, 4, 5, 7, 9, 10];
const LOCRIAN_INTERVALS: [u8; 7] = [0, 1, 3, 5, 6, 8, 10];
const MAJ_PENT_INTERVALS: [u8; 5] = [0, 2, 4, 7, 9];
const MIN_PENT_INTERVALS: [u8; 5] = [0, 3, 5, 7, 10];
const BLUES_INTERVALS: [u8; 6] = [0, 3, 5, 6, 7, 10];
const WHOLE_TONE_INTERVALS: [u8; 6] = [0, 2, 4, 6, 8, 10];
const CHROMATIC_INTERVALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

pub fn mode_intervals(name: &str) -> Option<&'static [u8]> {
    let n = name.trim().to_ascii_lowercase();
    Some(match n.as_str() {
        "major" | "ionian" => &MAJOR_INTERVALS,
        "minor" | "aeolian" | "natural_minor" => &MINOR_INTERVALS,
        "harmonic_minor" => &HARMONIC_MINOR_INTERVALS,
        "melodic_minor" => &MELODIC_MINOR_INTERVALS,
        "dorian" => &DORIAN_INTERVALS,
        "phrygian" => &PHRYGIAN_INTERVALS,
        "lydian" => &LYDIAN_INTERVALS,
        "mixolydian" => &MIXOLYDIAN_INTERVALS,
        "locrian" => &LOCRIAN_INTERVALS,
        "major_pentatonic" => &MAJ_PENT_INTERVALS,
        "minor_pentatonic" => &MIN_PENT_INTERVALS,
        "blues" => &BLUES_INTERVALS,
        "whole_tone" => &WHOLE_TONE_INTERVALS,
        "chromatic" => &CHROMATIC_INTERVALS,
        _ => return None,
    })
}

pub fn canonical_mode_name(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    match n.as_str() {
        "ionian" => "major".into(),
        "aeolian" | "natural_minor" => "minor".into(),
        _ => n,
    }
}

pub fn known_mode_names() -> Vec<&'static str> {
    vec![
        "major",
        "minor",
        "harmonic_minor",
        "melodic_minor",
        "dorian",
        "phrygian",
        "lydian",
        "mixolydian",
        "locrian",
        "major_pentatonic",
        "minor_pentatonic",
        "blues",
        "whole_tone",
        "chromatic",
    ]
}

pub fn parse_root_name(s: &str) -> Option<u8> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(v) = t.parse::<u8>() {
        return (v < 12).then_some(v);
    }
    let mut chars = t.chars();
    let first = chars.next()?.to_ascii_uppercase();
    let base: i32 = match first {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let mut pc = base;
    if let Some(acc) = chars.next() {
        match acc {
            '#' | '♯' => pc += 1,
            'b' | 'B' | '♭' => pc -= 1,
            _ => return None,
        }
        if chars.next().is_some() {
            return None;
        }
    }
    Some(pc.rem_euclid(12) as u8)
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn r4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn pc_name(pc: usize, flats: bool) -> &'static str {
    let idx = pc % 12;
    if flats {
        NOTE_NAMES_FLAT[idx]
    } else {
        NOTE_NAMES_SHARP[idx]
    }
}

fn midi_note_name(pitch: u8, flats: bool) -> String {
    let pc = (pitch % 12) as usize;
    let octave = (pitch as i32) / 12 - 1;
    format!("{}{}", pc_name(pc, flats), octave)
}

fn key_signature_accidentals(tonic_pc: u8, intervals: &[u8]) -> i32 {
    let major_tonic = if intervals.len() == 7 {
        if intervals[2] == 4 {
            tonic_pc
        } else {
            (tonic_pc + 3) % 12
        }
    } else if intervals == &MIN_PENT_INTERVALS || intervals == &BLUES_INTERVALS {
        (tonic_pc + 3) % 12
    } else {
        tonic_pc
    };
    const MAJ_SHARP_COUNT: [(u8, i32); 12] = [
        (0, 0),
        (7, 1),
        (2, 2),
        (9, 3),
        (4, 4),
        (11, 5),
        (6, 6),
        (1, -5),
        (8, -4),
        (3, -3),
        (10, -2),
        (5, -1),
    ];
    MAJ_SHARP_COUNT
        .iter()
        .find(|(pc, _)| *pc == major_tonic)
        .map(|(_, n)| *n)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct NoteEvent {
    pub pitch: u8,
    pub start: f64,
    pub end: f64,
    pub velocity: u8,
    pub track_index: i64,
    pub item_index: i64,
}

#[derive(Debug, Clone)]
pub struct HarmonyOptions {
    pub root: Option<u8>,
    pub mode: Option<String>,
    pub slice_beats: Option<f64>,
    pub max_issues: usize,
    pub max_chords: usize,
}

impl Default for HarmonyOptions {
    fn default() -> Self {
        Self {
            root: None,
            mode: None,
            slice_beats: None,
            max_issues: 100,
            max_chords: 300,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TempoPoint {
    pub time: f64,
    pub bpm: f64,
    pub linear: bool,
    pub time_sig_num: u32,
    pub time_sig_denom: u32,
}

#[derive(Debug, Clone)]
struct TempoSegment {
    t0: f64,
    t1: Option<f64>,
    bpm0: f64,
    bpm1: f64,
    qn0: f64,
    qn1: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct TempoMap {
    segments: Vec<TempoSegment>,
    sigs_qn: Vec<(f64, u32, u32)>,
    measures: Vec<(f64, f64, u32, u32)>,
    default_bpm: f64,
}

impl TempoMap {
    pub fn from_markers(mut points: Vec<TempoPoint>, default_bpm: f64, horizon_qn: f64) -> Self {
        points.retain(|p| p.time.is_finite() && p.bpm.is_finite() && p.bpm > 1.0 && p.time >= 0.0);
        points.sort_by(|a, b| {
            a.time
                .partial_cmp(&b.time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let default_bpm = if default_bpm.is_finite() && default_bpm > 1.0 {
            default_bpm
        } else {
            120.0
        };

        let mut segments: Vec<TempoSegment> = Vec::new();
        let mut cur_time = 0.0f64;
        let mut cur_bpm = points
            .first()
            .filter(|p| p.time == 0.0)
            .map(|p| p.bpm)
            .unwrap_or(default_bpm);
        let mut qn = 0.0f64;

        for p in &points {
            if p.time <= cur_time {
                cur_bpm = p.bpm;
                continue;
            }
            let bpm_end = if p.linear { p.bpm } else { cur_bpm };
            let dt = p.time - cur_time;
            let next_qn = qn + dt * (cur_bpm + bpm_end) * 0.5 / 60.0;
            segments.push(TempoSegment {
                t0: cur_time,
                t1: Some(p.time),
                bpm0: cur_bpm,
                bpm1: bpm_end,
                qn0: qn,
                qn1: Some(next_qn),
            });
            qn = next_qn;
            cur_time = p.time;
            cur_bpm = p.bpm;
        }
        segments.push(TempoSegment {
            t0: cur_time,
            t1: None,
            bpm0: cur_bpm,
            bpm1: cur_bpm,
            qn0: qn,
            qn1: None,
        });

        let mut raw_sigs: Vec<(f64, u32, u32)> = Vec::new();
        for p in &points {
            if p.time_sig_num > 0 && p.time_sig_denom > 0 {
                raw_sigs.push((p.time, p.time_sig_num, p.time_sig_denom));
            }
        }
        if raw_sigs.first().map(|s| s.0 > 0.0).unwrap_or(true) {
            raw_sigs.insert(0, (0.0, 4, 4));
        }
        raw_sigs.dedup_by(|a, b| a.0 == b.0);
        let sigs_qn: Vec<(f64, u32, u32)> = raw_sigs
            .iter()
            .map(|&(t, n, d)| {
                let q = Self::integrate_segments(&segments, t).unwrap_or(0.0);
                (q, n, d)
            })
            .collect();

        let mut measures: Vec<(f64, f64, u32, u32)> = Vec::new();
        let horizon = horizon_qn.max(64.0);
        for i in 0..sigs_qn.len() {
            let q_start = sigs_qn[i].0.max(0.0);
            let q_end = sigs_qn
                .get(i + 1)
                .map(|s| s.0)
                .unwrap_or(horizon)
                .min(horizon.max(q_start + 16.0));
            let (num, den) = (sigs_qn[i].1, sigs_qn[i].2);
            let bar_len = (num as f64 * 4.0 / den as f64).max(0.125);
            let mut pos = q_start;
            while pos < q_end - 1e-9 {
                let end = (pos + bar_len).min(q_end);
                if end - pos > 1e-6 {
                    measures.push((pos, end, num, den));
                }
                pos = end;
            }
        }

        Self {
            segments,
            sigs_qn,
            measures,
            default_bpm,
        }
    }

    fn integrate_segments(segments: &[TempoSegment], sec: f64) -> Option<f64> {
        if sec < 0.0 {
            return None;
        }
        for seg in segments {
            match seg.t1 {
                Some(t1) if sec < t1 => {
                    let dt = sec - seg.t0;
                    let span = t1 - seg.t0;
                    let frac = if span > 0.0 { dt / span } else { 1.0 };
                    let avg_bpm = seg.bpm0 + (seg.bpm1 - seg.bpm0) * frac * 0.5;
                    return Some(seg.qn0 + dt * avg_bpm / 60.0);
                }
                None => {
                    let dt = sec - seg.t0;
                    return Some(seg.qn0 + dt * seg.bpm0 / 60.0);
                }
                _ => continue,
            }
        }
        segments
            .last()
            .map(|last| last.qn0 + (sec - last.t0).max(0.0) * last.bpm1 / 60.0)
    }

    pub fn sec_to_beat(&self, sec: f64) -> f64 {
        if !sec.is_finite() {
            return 0.0;
        }
        if sec < 0.0 {
            return sec * self.default_bpm / 60.0;
        }
        Self::integrate_segments(&self.segments, sec).unwrap_or(0.0)
    }

    pub fn beat_to_sec(&self, beat: f64) -> f64 {
        if !beat.is_finite() || beat <= 0.0 {
            return beat * 60.0 / self.default_bpm;
        }
        for seg in &self.segments {
            let q_end = seg.qn1.unwrap_or(f64::INFINITY);
            if beat >= seg.qn0 && beat < q_end {
                let mut lo = seg.t0;
                let mut hi = match seg.t1 {
                    Some(t1) => t1,
                    None => seg.t0 + (beat - seg.qn0) * 60.0 / seg.bpm0.max(1.0) + 1.0,
                };
                while self.sec_to_beat(hi) < beat {
                    hi = hi * 2.0 + 1.0;
                }
                for _ in 0..48 {
                    let mid = 0.5 * (lo + hi);
                    if self.sec_to_beat(mid) < beat {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                return 0.5 * (lo + hi);
            }
        }
        beat * 60.0 / self.default_bpm
    }

    pub fn bar_info(&self, beat: f64, first_bar_label: i64) -> (i64, f64, u32, u32) {
        if beat < 0.0 || self.measures.is_empty() {
            let (num, den) = self.measures.first().map(|m| (m.2, m.3)).unwrap_or((4, 4));
            return (first_bar_label, 1.0 + beat.max(0.0), num, den);
        }
        let idx = match self
            .measures
            .binary_search_by(|m| m.0.partial_cmp(&beat).unwrap_or(std::cmp::Ordering::Equal))
        {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        if beat >= self.measures.last().map(|m| m.1).unwrap_or(0.0) {
            let last = self.measures.last().unwrap();
            let len = (last.1 - last.0).max(0.125);
            let extra = ((beat - last.0) / len).floor();
            let into = beat - last.0 - extra * len;
            return (
                first_bar_label + (self.measures.len() as i64 - 1) + extra as i64,
                1.0 + into,
                last.2,
                last.3,
            );
        }
        let m = self.measures[idx];
        (
            first_bar_label + idx as i64,
            1.0 + (beat - m.0).max(0.0),
            m.2,
            m.3,
        )
    }

    pub fn time_sig_summary(&self) -> Value {
        let changes: Vec<Value> = self
            .sigs_qn
            .iter()
            .map(|&(q, n, d)| json!({"beat": r4(q), "time_sig": format!("{n}/{d}")}))
            .collect();
        json!(changes)
    }
}

#[derive(Debug, Clone)]
struct ChordTemplate {
    suffix: &'static str,
    quality: &'static str,
    intervals: &'static [u8],
}

const CHORD_TEMPLATES: &[ChordTemplate] = &[
    ChordTemplate {
        suffix: "",
        quality: "maj",
        intervals: &[0, 4, 7],
    },
    ChordTemplate {
        suffix: "m",
        quality: "min",
        intervals: &[0, 3, 7],
    },
    ChordTemplate {
        suffix: "5",
        quality: "5",
        intervals: &[0, 7],
    },
    ChordTemplate {
        suffix: "dim",
        quality: "dim",
        intervals: &[0, 3, 6],
    },
    ChordTemplate {
        suffix: "aug",
        quality: "aug",
        intervals: &[0, 4, 8],
    },
    ChordTemplate {
        suffix: "sus2",
        quality: "sus2",
        intervals: &[0, 2, 7],
    },
    ChordTemplate {
        suffix: "sus4",
        quality: "sus4",
        intervals: &[0, 5, 7],
    },
    ChordTemplate {
        suffix: "6",
        quality: "6",
        intervals: &[0, 4, 7, 9],
    },
    ChordTemplate {
        suffix: "m6",
        quality: "m6",
        intervals: &[0, 3, 7, 9],
    },
    ChordTemplate {
        suffix: "7",
        quality: "7",
        intervals: &[0, 4, 7, 10],
    },
    ChordTemplate {
        suffix: "maj7",
        quality: "maj7",
        intervals: &[0, 4, 7, 11],
    },
    ChordTemplate {
        suffix: "m7",
        quality: "m7",
        intervals: &[0, 3, 7, 10],
    },
    ChordTemplate {
        suffix: "m(maj7)",
        quality: "m(maj7)",
        intervals: &[0, 3, 7, 11],
    },
    ChordTemplate {
        suffix: "dim7",
        quality: "dim7",
        intervals: &[0, 3, 6, 9],
    },
    ChordTemplate {
        suffix: "m7b5",
        quality: "m7b5",
        intervals: &[0, 3, 6, 10],
    },
    ChordTemplate {
        suffix: "add9",
        quality: "add9",
        intervals: &[0, 2, 4, 7],
    },
    ChordTemplate {
        suffix: "madd9",
        quality: "madd9",
        intervals: &[0, 2, 3, 7],
    },
    ChordTemplate {
        suffix: "9",
        quality: "9",
        intervals: &[0, 2, 4, 7, 10],
    },
    ChordTemplate {
        suffix: "maj9",
        quality: "maj9",
        intervals: &[0, 2, 4, 7, 11],
    },
    ChordTemplate {
        suffix: "m9",
        quality: "m9",
        intervals: &[0, 2, 3, 7, 10],
    },
    ChordTemplate {
        suffix: "7sus4",
        quality: "7sus4",
        intervals: &[0, 5, 7, 10],
    },
    ChordTemplate {
        suffix: "7sus2",
        quality: "7sus2",
        intervals: &[0, 2, 7, 10],
    },
    ChordTemplate {
        suffix: "6/9",
        quality: "6/9",
        intervals: &[0, 2, 4, 7, 9],
    },
];

#[derive(Debug, Clone)]
struct ChordCandidate {
    root_pc: u8,
    template_idx: usize,
    score: f64,
}

#[derive(Debug, Clone)]
struct Segment {
    start: f64,
    end: f64,
    weights: [f64; 12],
    total_w: f64,
    bass_pitch: u8,
    pitches: Vec<u8>,
    best: ChordCandidate,
    alternatives: Vec<ChordCandidate>,
    template_pcs: Vec<u8>,
    chord_tones_ratio: f64,
}

fn unique_intervals(intervals: &[u8], root_pc: u8) -> Vec<u8> {
    let mut pcs: Vec<u8> = intervals.iter().map(|iv| (root_pc + iv) % 12).collect();
    pcs.sort_unstable();
    pcs.dedup();
    pcs
}

fn template_pc_set(cand: &ChordCandidate) -> Vec<u8> {
    unique_intervals(CHORD_TEMPLATES[cand.template_idx].intervals, cand.root_pc)
}

fn score_candidate(
    root_pc: u8,
    template_idx: usize,
    w: &[f64; 12],
    total_w: f64,
    bass_pc: u8,
) -> Option<ChordCandidate> {
    let tmpl = &CHORD_TEMPLATES[template_idx];
    let core_eps = total_w * 0.04;
    let ext_eps = total_w * 0.12;
    let fifth_pc = (root_pc + 7) % 12;
    let has_fifth_in_tmpl = tmpl.intervals.contains(&7);
    let has_third = tmpl
        .intervals
        .iter()
        .any(|&iv| iv % 12 == 3 || iv % 12 == 4);

    let mut matched_w = 0.0;
    for &iv in tmpl.intervals {
        let iv_norm = iv % 12;
        let pc = ((root_pc + iv_norm) % 12) as usize;
        let is_fifth = iv_norm == 7 && has_third;
        let is_extension = matches!(iv_norm, 9 | 10 | 11) || (iv_norm == 2 && has_third);
        let threshold = if is_fifth {
            core_eps * 0.5
        } else if is_extension {
            ext_eps
        } else {
            core_eps
        };
        if w[pc] < threshold {
            if is_fifth && has_fifth_in_tmpl {
                continue;
            }
            return None;
        }
        matched_w += w[pc];
    }
    if w[root_pc as usize] < core_eps {
        return None;
    }

    let template_pcs = unique_intervals(tmpl.intervals, root_pc);
    let mut extra_significant = 0usize;
    for pc in 0..12 {
        if w[pc] >= core_eps && !template_pcs.contains(&(pc as u8)) {
            extra_significant += 1;
        }
    }

    let mut score = matched_w / total_w - 0.03 * extra_significant as f64;
    if has_fifth_in_tmpl && w[fifth_pc as usize] < core_eps * 0.5 {
        score -= 0.02;
    }
    if bass_pc == root_pc {
        score += 0.05;
    } else if template_pcs.contains(&bass_pc) {
        score += 0.02;
    }
    score -= (template_idx as f64) * 0.0002;

    Some(ChordCandidate {
        root_pc,
        template_idx,
        score,
    })
}

fn recognize_chord(
    w: &[f64; 12],
    total_w: f64,
    bass_pitch: u8,
) -> (ChordCandidate, Vec<ChordCandidate>) {
    let bass_pc = bass_pitch % 12;
    let mut candidates: Vec<ChordCandidate> = Vec::new();
    for root in 0..12u8 {
        for (idx, _) in CHORD_TEMPLATES.iter().enumerate() {
            if let Some(c) = score_candidate(root, idx, w, total_w, bass_pc) {
                candidates.push(c);
            }
        }
    }
    if candidates.is_empty() {
        let mut fallback_root = bass_pc;
        let mut best_w = -1.0;
        for pc in 0..12 {
            if w[pc] > best_w {
                best_w = w[pc];
                fallback_root = pc as u8;
            }
        }
        candidates.push(ChordCandidate {
            root_pc: fallback_root,
            template_idx: 2,
            score: 0.3,
        });
    }
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let best = candidates[0].clone();
    let alternatives: Vec<ChordCandidate> = candidates
        .iter()
        .skip(1)
        .filter(|c| best.score - c.score <= 0.2)
        .take(2)
        .cloned()
        .collect();
    (best, alternatives)
}

fn chord_display_name(
    root_name: &str,
    quality: &str,
    bass_name: Option<&str>,
    root_pc: u8,
    bass_pc: u8,
) -> String {
    let suffix = CHORD_TEMPLATES
        .iter()
        .find(|t| t.quality == quality)
        .map(|t| t.suffix)
        .unwrap_or("");
    let mut s = format!("{root_name}{suffix}");
    if let Some(bn) = bass_name {
        if bass_pc != root_pc {
            s.push('/');
            s.push_str(bn);
        }
    }
    s
}

fn inversion_number(template_intervals: &[u8], root_pc: u8, bass_pc: u8) -> i64 {
    if bass_pc == root_pc {
        return 0;
    }
    let mut norm: Vec<u8> = template_intervals.iter().map(|iv| iv % 12).collect();
    norm.sort_unstable();
    norm.dedup();
    let rel = (bass_pc as i32 - root_pc as i32).rem_euclid(12) as u8;
    norm.iter()
        .position(|&iv| iv == rel)
        .map(|p| p as i64)
        .unwrap_or(-1)
}

fn uses_lowercase_roman(quality: &str) -> bool {
    matches!(
        quality,
        "min" | "m6" | "m7" | "m(maj7)" | "m7b5" | "madd9" | "m9" | "dim" | "dim7"
    )
}

fn roman_for_chord(
    root_pc: u8,
    quality: &str,
    bass_pc: u8,
    tonic_pc: u8,
    key_ref_intervals: &[u8],
    flats: bool,
) -> String {
    let numerals = ["I", "II", "III", "IV", "V", "VI", "VII"];
    let iv = (root_pc as i32 - tonic_pc as i32).rem_euclid(12) as u8;
    let mut ref_ivs: Vec<u8> = if key_ref_intervals.len() == 7 {
        key_ref_intervals.to_vec()
    } else if key_ref_intervals == &MIN_PENT_INTERVALS || key_ref_intervals == &BLUES_INTERVALS {
        MINOR_INTERVALS.to_vec()
    } else {
        MAJOR_INTERVALS.to_vec()
    };
    ref_ivs.sort_unstable();

    let (prefix, numeral) = if let Some(pos) = ref_ivs.iter().position(|&x| x == iv) {
        ("", numerals[pos.min(6)])
    } else if let Some(pos) = ref_ivs.iter().position(|&x| x == (iv + 1) % 12) {
        ("b", numerals[pos.min(6)])
    } else if let Some(pos) = ref_ivs.iter().position(|&x| x == (iv + 11) % 12) {
        ("#", numerals[pos.min(6)])
    } else {
        ("", "I")
    };
    let core = if uses_lowercase_roman(quality) {
        numeral.to_ascii_lowercase()
    } else {
        numeral.to_string()
    };
    let suffix = match quality {
        "maj" | "min" => "",
        "5" => "5",
        "dim" => "°",
        "aug" => "+",
        "sus2" => "sus2",
        "sus4" => "sus4",
        "6" | "m6" => "6",
        "7" | "m7" => "7",
        "maj7" | "m(maj7)" => "maj7",
        "dim7" => "°7",
        "m7b5" => "ø7",
        "add9" | "madd9" => "add9",
        "9" | "m9" => "9",
        "maj9" => "maj9",
        "7sus4" => "7sus4",
        "7sus2" => "7sus2",
        "6/9" => "6/9",
        _ => "",
    };
    let mut out = format!("{prefix}{core}{suffix}");
    if bass_pc != root_pc {
        out.push('/');
        out.push_str(pc_name(bass_pc as usize, flats));
    }
    out
}

fn pearson12(a: &[f64; 12], b: &[f64; 12]) -> f64 {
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
}

fn mode_profile(intervals: &[u8]) -> [f64; 12] {
    let mut p = [0.15f64; 12];
    for (idx, &iv) in intervals.iter().enumerate() {
        let w = if idx == 0 {
            1.5
        } else if iv == 7 {
            1.2
        } else if iv % 12 == 3 || iv % 12 == 4 {
            1.0
        } else {
            0.8
        };
        p[(iv % 12) as usize] = w;
    }
    p
}

fn key_candidates_krumhansl(hist: &[f64; 12]) -> Vec<(u8, &'static str, f64)> {
    let mut out = Vec::new();
    for tonic in 0..12u8 {
        for (mode, prof) in [("major", &MAJ_PROFILE), ("minor", &MIN_PROFILE)] {
            let mut rot = [0.0f64; 12];
            for i in 0..12 {
                rot[i] = prof[((i + 12 - tonic as usize) % 12) as usize];
            }
            out.push((tonic, mode, pearson12(hist, &rot)));
        }
    }
    out.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn best_root_for_mode(hist: &[f64; 12], intervals: &[u8]) -> (u8, f64, Vec<(u8, f64)>) {
    let prof = mode_profile(intervals);
    let mut matches: Vec<(u8, f64)> = Vec::new();
    for tonic in 0..12u8 {
        let mut rot = [0.0f64; 12];
        for i in 0..12 {
            rot[i] = prof[((i + 12 - tonic as usize) % 12) as usize];
        }
        matches.push((tonic, pearson12(hist, &rot)));
    }
    matches.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    (matches[0].0, matches[0].1, matches)
}

fn best_mode_for_root(hist: &[f64; 12], root_pc: u8) -> (String, f64) {
    const CANDIDATES: &[&str] = &[
        "major",
        "minor",
        "dorian",
        "mixolydian",
        "harmonic_minor",
        "phrygian",
        "lydian",
        "minor_pentatonic",
        "major_pentatonic",
    ];
    let mut best_name = "major";
    let mut best_score = f64::MIN;
    for &name in CANDIDATES {
        let ivs = mode_intervals(name).unwrap_or(&MAJOR_INTERVALS);
        let prof = mode_profile(ivs);
        let mut rot = [0.0f64; 12];
        for i in 0..12 {
            rot[i] = prof[((i + 12 - root_pc as usize) % 12) as usize];
        }
        let c = pearson12(hist, &rot);
        if c > best_score {
            best_score = c;
            best_name = name;
        }
    }
    (best_name.to_string(), best_score)
}

fn build_segments(notes: &[NoteEvent], slice: f64) -> Result<Vec<Segment>, String> {
    if !slice.is_finite() || slice <= 0.0 {
        return Err("slice_beats must be a positive finite number".into());
    }
    if notes.is_empty() {
        return Ok(Vec::new());
    }
    let min_start = notes.iter().map(|n| n.start).fold(f64::INFINITY, f64::min);
    let max_end = notes
        .iter()
        .map(|n| n.end)
        .fold(f64::NEG_INFINITY, f64::max);
    let w0 = (min_start / slice).floor() * slice;
    let span = max_end - w0;
    if !w0.is_finite() || !span.is_finite() || span < 0.0 {
        return Err("Note beat positions must be finite for harmony segmentation".into());
    }
    let n_win_f = (span / slice).ceil();
    let sounding_count = notes.iter().filter(|n| n.end > n.start).count().max(1);
    if n_win_f > 20_000.0 || n_win_f * sounding_count as f64 > 25_000_000.0 {
        return Err(format!(
            "Harmony analysis would need {} slice windows (too many for span/slice_beats); increase slice_beats or narrow the range",
            n_win_f
        ));
    }
    let n_windows = n_win_f.max(0.0) as usize;

    let mut raw: Vec<Segment> = Vec::new();
    for wi in 0..n_windows {
        let s = w0 + (wi as f64) * slice;
        let e = s + slice;
        if !s.is_finite() || !e.is_finite() || e <= s {
            return Err("Non-finite or non-advancing window bounds in harmony segmentation".into());
        }
        let mut w = [0.0f64; 12];
        let mut bass_pitch: Option<u8> = None;
        let mut pitch_set = BTreeSet::new();
        for n in notes {
            if n.end <= n.start {
                continue;
            }
            let overlap = n.end.min(e) - n.start.max(s);
            if overlap <= 0.0 {
                continue;
            }
            w[(n.pitch % 12) as usize] += overlap;
            pitch_set.insert(n.pitch);
            bass_pitch = Some(bass_pitch.map_or(n.pitch, |bp| bp.min(n.pitch)));
        }
        let total_w: f64 = w.iter().sum();
        if total_w <= 1e-9 {
            continue;
        }
        let bp = bass_pitch.unwrap_or(60);
        let (best, alternatives) = recognize_chord(&w, total_w, bp);
        let template_pcs = template_pc_set(&best);
        let matched_w: f64 = template_pcs.iter().map(|&pc| w[pc as usize]).sum();
        raw.push(Segment {
            start: s,
            end: e,
            weights: w,
            total_w,
            bass_pitch: bp,
            pitches: pitch_set.into_iter().collect(),
            best,
            alternatives,
            template_pcs,
            chord_tones_ratio: (matched_w / total_w).min(1.0),
        });
    }

    let mut merged: Vec<Segment> = Vec::new();
    for seg in raw {
        if let Some(last) = merged.last_mut() {
            let same_chord = last.best.root_pc == seg.best.root_pc
                && last.best.template_idx == seg.best.template_idx;
            let same_bass = last.bass_pitch % 12 == seg.bass_pitch % 12;
            if same_chord && same_bass {
                last.end = seg.end;
                for i in 0..12 {
                    last.weights[i] += seg.weights[i];
                }
                last.total_w += seg.total_w;
                last.bass_pitch = last.bass_pitch.min(seg.bass_pitch);
                let mut set: BTreeSet<u8> = last.pitches.iter().copied().collect();
                set.extend(seg.pitches.iter().copied());
                last.pitches = set.into_iter().collect();
                continue;
            }
        }
        merged.push(seg);
    }

    for seg in &mut merged {
        let (best, alternatives) = recognize_chord(&seg.weights, seg.total_w, seg.bass_pitch);
        seg.template_pcs = template_pc_set(&best);
        seg.chord_tones_ratio = (seg
            .template_pcs
            .iter()
            .map(|&pc| seg.weights[pc as usize])
            .sum::<f64>()
            / seg.total_w)
            .min(1.0);
        seg.best = best;
        seg.alternatives = alternatives;
    }

    let mut collapsed: Vec<Segment> = Vec::new();
    for seg in merged {
        if let Some(last) = collapsed.last_mut() {
            let same = last.best.root_pc == seg.best.root_pc
                && last.best.template_idx == seg.best.template_idx
                && last.bass_pitch % 12 == seg.bass_pitch % 12;
            if same {
                last.end = seg.end;
                for i in 0..12 {
                    last.weights[i] += seg.weights[i];
                }
                last.total_w += seg.total_w;
                last.bass_pitch = last.bass_pitch.min(seg.bass_pitch);
                let mut set: BTreeSet<u8> = last.pitches.iter().copied().collect();
                set.extend(seg.pitches.iter().copied());
                last.pitches = set.into_iter().collect();
                continue;
            }
        }
        collapsed.push(seg);
    }
    for seg in &mut collapsed {
        seg.chord_tones_ratio = (seg
            .template_pcs
            .iter()
            .map(|&pc| seg.weights[pc as usize])
            .sum::<f64>()
            / seg.total_w)
            .min(1.0);
    }
    Ok(collapsed)
}

fn chord_pitch_classes_of(chords: &[Segment], at_beat: f64) -> Vec<u8> {
    for c in chords {
        if at_beat >= c.start - 1e-6 && at_beat < c.end - 1e-6 {
            return c.template_pcs.clone();
        }
    }
    Vec::new()
}

fn allocate_voices(notes: &[NoteEvent]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..notes.len()).collect();
    order.sort_by(|&a, &b| {
        notes[a]
            .start
            .partial_cmp(&notes[b].start)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(notes[a].pitch.cmp(&notes[b].pitch))
    });
    let mut voices: Vec<Vec<usize>> = Vec::new();
    let mut last_pitch: Vec<u8> = Vec::new();
    for idx in order {
        let n = &notes[idx];
        let mut best_v: Option<usize> = None;
        let mut best_dist = i32::MAX;
        for v in 0..voices.len() {
            let last_idx = *voices[v].last().unwrap();
            let ln = &notes[last_idx];
            if ln.end <= n.start + 1e-4 {
                let dist = (n.pitch as i32 - last_pitch[v] as i32).abs();
                if dist < best_dist {
                    best_dist = dist;
                    best_v = Some(v);
                }
            }
        }
        match best_v {
            Some(v) => {
                voices[v].push(idx);
                last_pitch[v] = n.pitch;
            }
            None => {
                voices.push(vec![idx]);
                last_pitch.push(n.pitch);
            }
        }
    }
    voices
}

struct IssueCollector {
    counts: BTreeMap<String, usize>,
    items: Vec<Value>,
    max_items: usize,
}

impl IssueCollector {
    fn new(max_items: usize) -> Self {
        Self {
            counts: BTreeMap::new(),
            items: Vec::new(),
            max_items,
        }
    }
    fn push(&mut self, kind: &str, severity: &str, payload: Value) {
        *self.counts.entry(kind.to_string()).or_insert(0) += 1;
        if self.items.len() < self.max_items {
            let mut obj = payload.as_object().cloned().unwrap_or_default();
            obj.insert("type".into(), json!(kind));
            obj.insert("severity".into(), json!(severity));
            self.items.push(Value::Object(obj));
        }
    }
}

pub fn analyze_harmony(
    notes: &[NoteEvent],
    opts: &HarmonyOptions,
    tempo: Option<&TempoMap>,
    first_bar_label: i64,
) -> Result<Value, String> {
    let sounding: Vec<NoteEvent> = notes
        .iter()
        .filter(|n| n.end > n.start + 1e-6 && (0..=127).contains(&n.pitch))
        .cloned()
        .collect();
    if sounding.is_empty() {
        return Err("No sounding MIDI notes in the selected range".into());
    }

    if let Some(mode) = &opts.mode {
        if mode_intervals(mode).is_none() {
            return Err(format!(
                "Unknown mode '{}'. Supported modes: {}",
                mode,
                known_mode_names().join(", ")
            ));
        }
    }

    let mut hist = [0.0f64; 12];
    for n in &sounding {
        let weight = (n.end - n.start) * (0.5 + n.velocity as f64 / 254.0);
        hist[(n.pitch % 12) as usize] += weight;
    }

    let (tonic_pc, key_mode, key_conf, key_alts, source): (
        u8,
        String,
        f64,
        Vec<Value>,
        &'static str,
    ) = match (opts.root, &opts.mode) {
        (Some(r), Some(m)) => (r % 12, canonical_mode_name(m), 1.0, Vec::new(), "manual"),
        (Some(r), None) => {
            let (m, conf) = best_mode_for_root(&hist, r % 12);
            let alts = vec![json!({"mode": m, "confidence": r3(conf)})];
            (r % 12, m, conf, alts, "manual_root_auto_mode")
        }
        (None, Some(m)) => {
            let ivs = mode_intervals(m).unwrap_or(&MAJOR_INTERVALS);
            let (r, conf, all) = best_root_for_mode(&hist, ivs);
            let alts: Vec<Value> = all
                .iter()
                .take(3)
                .map(|&(t, c)| {
                    let fl = key_signature_accidentals(t, ivs) < 0;
                    json!({"key": format!("{} {}", pc_name(t as usize, fl), canonical_mode_name(m)), "confidence": r3(c)})
                })
                .collect();
            (
                r,
                canonical_mode_name(m),
                conf,
                alts,
                "auto_root_manual_mode",
            )
        }
        (None, None) => {
            let cands = key_candidates_krumhansl(&hist);
            let (t, m, c) = cands[0];
            let alts: Vec<Value> = cands
                .iter()
                .take(3)
                .map(|&(rt, md, cf)| {
                    let fl = key_signature_accidentals(rt, mode_intervals(md).unwrap()) < 0;
                    json!({"key": format!("{} {}", pc_name(rt as usize, fl), md), "tonic_pc": rt, "mode": md, "confidence": r3(cf)})
                })
                .collect();
            (t, m.to_string(), c, alts, "auto")
        }
    };

    let scale_intervals: Vec<u8> = opts
        .mode
        .as_deref()
        .and_then(mode_intervals)
        .or_else(|| mode_intervals(&key_mode))
        .unwrap_or(&MAJOR_INTERVALS)
        .to_vec();
    let key_ref_intervals: &[u8] = if scale_intervals.len() == 7 {
        &scale_intervals
    } else if scale_intervals == MIN_PENT_INTERVALS || scale_intervals == BLUES_INTERVALS {
        &MINOR_INTERVALS
    } else {
        &MAJOR_INTERVALS
    };
    let sig_acc = key_signature_accidentals(tonic_pc, key_ref_intervals);
    let flats = sig_acc < 0;
    let tonic_name = pc_name(tonic_pc as usize, flats).to_string();

    let scale_pcs: BTreeSet<u8> = scale_intervals
        .iter()
        .map(|iv| (tonic_pc + iv) % 12)
        .collect();

    let slice = opts.slice_beats.unwrap_or(1.0);
    let mut segments = build_segments(&sounding, slice)?;
    if segments.len() > 1 {
        segments.retain(|s| s.total_w > 0.0);
    }

    let mut chords_json = Vec::new();
    for seg in segments.iter().take(opts.max_chords) {
        let root_name = pc_name(seg.best.root_pc as usize, flats);
        let quality = CHORD_TEMPLATES[seg.best.template_idx].quality;
        let bass_pc = seg.bass_pitch % 12;
        let bass_name = pc_name(bass_pc as usize, flats);
        let chord_name = chord_display_name(
            root_name,
            quality,
            Some(bass_name),
            seg.best.root_pc,
            bass_pc,
        );
        let roman = roman_for_chord(
            seg.best.root_pc,
            quality,
            bass_pc,
            tonic_pc,
            key_ref_intervals,
            flats,
        );
        let (bar, beat_in_bar) = tempo
            .map(|t| {
                let (b, bib, _, _) = t.bar_info(seg.start, first_bar_label);
                (json!(b), json!(r3(bib)))
            })
            .unwrap_or_else(|| (json!(Value::Null), json!(Value::Null)));
        let (start_sec, end_sec) = tempo
            .map(|t| {
                (
                    json!(r3(t.beat_to_sec(seg.start))),
                    json!(r3(t.beat_to_sec(seg.end))),
                )
            })
            .unwrap_or_else(|| (json!(Value::Null), json!(Value::Null)));

        let mut non_chord: Vec<Value> = Vec::new();
        for pc in 0..12 {
            if seg.weights[pc] >= seg.total_w * 0.04 && !seg.template_pcs.contains(&(pc as u8)) {
                non_chord.push(json!({
                    "note": pc_name(pc, flats),
                    "share": r3(seg.weights[pc] / seg.total_w)
                }));
            }
        }
        let mut pitch_names: Vec<String> = seg
            .pitches
            .iter()
            .take(24)
            .map(|&p| midi_note_name(p, flats))
            .collect();
        if seg.pitches.len() > 24 {
            pitch_names.push(format!("… +{} more", seg.pitches.len() - 24));
        }
        let inv = inversion_number(
            CHORD_TEMPLATES[seg.best.template_idx].intervals,
            seg.best.root_pc,
            bass_pc,
        );
        let alts: Vec<Value> = seg
            .alternatives
            .iter()
            .filter(|a| !(a.root_pc == seg.best.root_pc && a.template_idx == seg.best.template_idx))
            .map(|a| {
                let ar = pc_name(a.root_pc as usize, flats);
                let aq = CHORD_TEMPLATES[a.template_idx].suffix;
                let ad = if a.root_pc != seg.best.root_pc {
                    chord_display_name(
                        ar,
                        CHORD_TEMPLATES[a.template_idx].quality,
                        None,
                        a.root_pc,
                        a.root_pc,
                    )
                } else {
                    format!("{ar}{aq}")
                };
                json!({"chord": ad, "score": r3(a.score)})
            })
            .collect();

        let mut entry = json!({
            "start_beat": r4(seg.start),
            "end_beat": r4(seg.end),
            "duration_beats": r4(seg.end - seg.start),
            "start_seconds": start_sec,
            "end_seconds": end_sec,
            "bar": bar,
            "beat_in_bar": beat_in_bar,
            "chord": chord_name,
            "root": root_name,
            "root_pc": seg.best.root_pc,
            "quality": quality,
            "bass": bass_name,
            "inversion": inv,
            "notes": pitch_names,
            "roman": roman,
            "confidence": r3(seg.best.score),
            "chord_tones_ratio": r3(seg.chord_tones_ratio),
        });
        if let Some(obj) = entry.as_object_mut() {
            if !non_chord.is_empty() {
                obj.insert("non_chord_tones".into(), Value::Array(non_chord));
            }
            if !alts.is_empty() {
                obj.insert("alternatives".into(), Value::Array(alts));
            }
        }
        chords_json.push(entry);
    }

    let mut prog_pairs: Vec<(String, usize)> = Vec::new();
    let mut roman_pairs: Vec<(String, usize)> = Vec::new();
    let push_rle = |pairs: &mut Vec<(String, usize)>, label: String| {
        if let Some(last) = pairs.last_mut() {
            if last.0 == label {
                last.1 += 1;
                return;
            }
        }
        pairs.push((label, 1));
    };
    for seg in &segments {
        let root_name = pc_name(seg.best.root_pc as usize, flats);
        let q = CHORD_TEMPLATES[seg.best.template_idx].quality;
        let bass_pc = seg.bass_pitch % 12;
        let full = chord_display_name(
            root_name,
            q,
            Some(pc_name(bass_pc as usize, flats)),
            seg.best.root_pc,
            bass_pc,
        );
        let roman = roman_for_chord(
            seg.best.root_pc,
            q,
            bass_pc,
            tonic_pc,
            key_ref_intervals,
            flats,
        );
        push_rle(&mut prog_pairs, full);
        push_rle(&mut roman_pairs, roman);
    }
    let format_rle = |pairs: &[(String, usize)]| -> String {
        pairs
            .iter()
            .map(|(s, n)| {
                if *n > 1 {
                    format!("{s} x{n}")
                } else {
                    s.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" - ")
    };

    let mut chord_freq: BTreeMap<String, usize> = BTreeMap::new();
    for seg in &segments {
        let q = CHORD_TEMPLATES[seg.best.template_idx].suffix;
        let k = format!("{}{}", pc_name(seg.best.root_pc as usize, flats), q);
        *chord_freq.entry(k).or_insert(0) += 1;
    }
    let mut freq_vec: Vec<(String, usize)> = chord_freq.into_iter().collect();
    freq_vec.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let mut out_of_scale: BTreeMap<u8, (usize, Vec<f64>, Vec<u8>)> = BTreeMap::new();
    for n in &sounding {
        let pc = n.pitch % 12;
        if !scale_pcs.contains(&pc) {
            let entry = out_of_scale
                .entry(pc)
                .or_insert((0, Vec::new(), Vec::new()));
            entry.0 += 1;
            if entry.1.len() < 8 {
                entry.1.push(r4(n.start));
            }
            if !entry.2.contains(&n.pitch) {
                entry.2.push(n.pitch);
            }
        }
    }
    let total_notes = sounding.len();
    let out_of_scale_count: usize = out_of_scale.values().map(|v| v.0).sum();
    let out_of_scale_json: Vec<Value> = out_of_scale
        .iter()
        .map(|(pc, (count, examples, pitches))| {
            let mut pnames: Vec<String> =
                pitches.iter().map(|&p| midi_note_name(p, flats)).collect();
            pnames.sort();
            json!({
                "pitch_class": pc,
                "note": pc_name(*pc as usize, flats),
                "note_count": count,
                "example_start_beats": examples,
                "example_pitches": pnames,
            })
        })
        .collect();

    let mut issues = IssueCollector::new(opts.max_issues);
    let multi_track = sounding
        .iter()
        .map(|n| n.track_index)
        .collect::<BTreeSet<_>>()
        .len()
        > 1;

    for seg in &segments {
        let chord_tones_ratio = seg.chord_tones_ratio;
        if chord_tones_ratio < 0.5 && (seg.end - seg.start) >= slice * 0.5 {
            issues.push(
                "low_chord_tone_ratio",
                "info",
                json!({
                    "at_beat": r4(seg.start),
                    "end_beat": r4(seg.end),
                    "chord": chord_display_name(pc_name(seg.best.root_pc as usize, flats), CHORD_TEMPLATES[seg.best.template_idx].quality, None, seg.best.root_pc, seg.best.root_pc),
                    "chord_tones_ratio": r3(chord_tones_ratio),
                    "note": "Less than half of weighted note duration belongs to the best-matching chord template (common in counterpoint/melody-only passages or cluster voicings)",
                }),
            );
        }
    }

    let track_ids: BTreeSet<i64> = sounding.iter().map(|n| n.track_index).collect();
    let pairwise_skipped = sounding.len() > 8_000;
    let run_voice_leading = !multi_track && track_ids.len() == 1 && !pairwise_skipped;
    let voices = if pairwise_skipped {
        Vec::new()
    } else {
        allocate_voices(&sounding)
    };

    if run_voice_leading {
        for va in 0..voices.len() {
            for vb in (va + 1)..voices.len() {
                let na_list = &voices[va];
                let nb_list = &voices[vb];
                let mean_a: f64 = na_list
                    .iter()
                    .map(|&i| sounding[i].pitch as f64)
                    .sum::<f64>()
                    / na_list.len() as f64;
                let mean_b: f64 = nb_list
                    .iter()
                    .map(|&i| sounding[i].pitch as f64)
                    .sum::<f64>()
                    / nb_list.len() as f64;
                let (upper, lower) = if mean_a >= mean_b {
                    (na_list, nb_list)
                } else {
                    (nb_list, na_list)
                };
                for ai in 0..upper.len().saturating_sub(1) {
                    let a1 = &sounding[upper[ai]];
                    let a2 = &sounding[upper[ai + 1]];
                    let mut b1_idx: Option<usize> = None;
                    for &bi in lower {
                        let b = &sounding[bi];
                        if b.start <= a1.start + 1e-4 && b.end > a1.start + 1e-4 {
                            b1_idx = Some(bi);
                        }
                    }
                    let mut b2_idx: Option<usize> = None;
                    for &bi in lower {
                        let b = &sounding[bi];
                        if b.start <= a2.start + 1e-4 && b.end > a2.start + 1e-4 {
                            b2_idx = Some(bi);
                        }
                    }
                    if let (Some(bi1), Some(bi2)) = (b1_idx, b2_idx) {
                        if bi1 != bi2 {
                            let b1 = &sounding[bi1];
                            let b2 = &sounding[bi2];
                            let o1 = a1.end.min(b1.end) - a1.start.max(b1.start);
                            let o2 = a2.end.min(b2.end) - a2.start.max(b2.start);
                            let dp_u = a2.pitch as i32 - a1.pitch as i32;
                            let dp_l = b2.pitch as i32 - b1.pitch as i32;
                            if o1 >= 0.15
                                && o2 >= 0.15
                                && dp_u != 0
                                && dp_l != 0
                                && (dp_u > 0) == (dp_l > 0)
                            {
                                let i1 = (a1.pitch as i32 - b1.pitch as i32).abs();
                                let i2 = (a2.pitch as i32 - b2.pitch as i32).abs();
                                if i1 % 12 == 7 && i2 % 12 == 7 {
                                    issues.push(
                                        "parallel_fifths",
                                        "warning",
                                        json!({
                                            "at_beat": r4(a2.start),
                                            "voice_upper": [midi_note_name(a1.pitch, flats), midi_note_name(a2.pitch, flats)],
                                            "voice_lower": [midi_note_name(b1.pitch, flats), midi_note_name(b2.pitch, flats)],
                                        }),
                                    );
                                } else if i1 % 12 == 0 && i2 % 12 == 0 {
                                    issues.push(
                                        "parallel_octaves",
                                        "warning",
                                        json!({
                                            "at_beat": r4(a2.start),
                                            "voice_upper": [midi_note_name(a1.pitch, flats), midi_note_name(a2.pitch, flats)],
                                            "voice_lower": [midi_note_name(b1.pitch, flats), midi_note_name(b2.pitch, flats)],
                                        }),
                                    );
                                }
                            }
                        }
                    }
                }
                for &ia in upper {
                    let a = &sounding[ia];
                    for &ib in lower {
                        let b = &sounding[ib];
                        let ov = a.end.min(b.end) - a.start.max(b.start);
                        if ov >= 0.25 && (a.pitch as i32) < (b.pitch as i32) {
                            issues.push(
                                "voice_crossing",
                                "info",
                                json!({
                                    "at_beat": r4(a.start.max(b.start)),
                                    "upper_voice_note": midi_note_name(a.pitch, flats),
                                    "lower_voice_note": midi_note_name(b.pitch, flats),
                                }),
                            );
                        }
                    }
                }
            }
        }
        for v in &voices {
            for pair in v.windows(3) {
                let n1 = &sounding[pair[0]];
                let n2 = &sounding[pair[1]];
                let n3 = &sounding[pair[2]];
                let d1 = n2.pitch as i32 - n1.pitch as i32;
                let d2 = n3.pitch as i32 - n2.pitch as i32;
                if d1.abs() > 12 && n2.start - n1.end <= 0.25 {
                    let resolves = d2.signum() != d1.signum() && d2.abs() <= 2;
                    if !resolves {
                        issues.push(
                            "unresolved_large_leap",
                            "info",
                            json!({
                                "at_beat": r4(n2.start),
                                "leap_semitones": d1,
                                "from": midi_note_name(n1.pitch, flats),
                                "to": midi_note_name(n2.pitch, flats),
                                "next": midi_note_name(n3.pitch, flats),
                            }),
                        );
                    }
                }
            }
        }

        for pair_idx in 0..segments.len().saturating_sub(1) {
            let seg = &segments[pair_idx];
            let next_seg = &segments[pair_idx + 1];
            let q = CHORD_TEMPLATES[seg.best.template_idx].quality;
            let seventh_iv: Option<u8> = match q {
                "7" | "m7" | "m7b5" | "9" | "m9" | "7sus4" | "7sus2" => Some(10),
                "maj7" | "m(maj7)" | "maj9" => Some(11),
                "dim7" => Some(9),
                _ => None,
            };
            if let Some(iv) = seventh_iv {
                let sev_pc = (seg.best.root_pc + iv) % 12;
                for v in &voices {
                    for w in v.windows(2) {
                        let a = &sounding[w[0]];
                        let b = &sounding[w[1]];
                        if a.pitch % 12 == sev_pc
                            && a.end >= seg.end - 0.05
                            && b.start >= seg.end - 0.15
                            && b.start <= seg.end + 0.15
                        {
                            let dp = b.pitch as i32 - a.pitch as i32;
                            if dp != -1 && dp != -2 {
                                issues.push(
                                    "unresolved_seventh",
                                    "info",
                                    json!({
                                        "at_beat": r4(seg.end),
                                        "chord": format!("{}{}", pc_name(seg.best.root_pc as usize, flats), CHORD_TEMPLATES[seg.best.template_idx].suffix),
                                        "next_chord": format!("{}{}", pc_name(next_seg.best.root_pc as usize, flats), CHORD_TEMPLATES[next_seg.best.template_idx].suffix),
                                        "seventh_note": midi_note_name(a.pitch, flats),
                                        "resolved_to": midi_note_name(b.pitch, flats),
                                    }),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if multi_track && !pairwise_skipped {
        let notes_sorted = &sounding;
        for i in 0..notes_sorted.len() {
            for j in (i + 1)..notes_sorted.len() {
                let a = &notes_sorted[i];
                let b = &notes_sorted[j];
                if a.track_index == b.track_index {
                    continue;
                }
                let ov = a.end.min(b.end) - a.start.max(b.start);
                let min_dur = (a.end - a.start).min(b.end - b.start);
                if ov >= 0.25 && ov >= 0.5 * min_dur {
                    let dist = (a.pitch as i32 - b.pitch as i32).abs();
                    if dist % 12 == 1 {
                        let at = a.start.max(b.start);
                        let active = chord_pitch_classes_of(&segments, at);
                        let in_chord =
                            active.contains(&(a.pitch % 12)) && active.contains(&(b.pitch % 12));
                        if !in_chord {
                            issues.push(
                                "cross_track_semitone_clash",
                                "warning",
                                json!({
                                    "at_beat": r4(at),
                                    "overlap_beats": r3(ov),
                                    "track_a": a.track_index,
                                    "pitch_a": midi_note_name(a.pitch, flats),
                                    "track_b": b.track_index,
                                    "pitch_b": midi_note_name(b.pitch, flats),
                                }),
                            );
                        }
                    }
                }
            }
        }

        let mut by_track: BTreeMap<i64, Vec<u8>> = BTreeMap::new();
        for n in &sounding {
            by_track.entry(n.track_index).or_default().push(n.pitch);
        }
        let mut medians: Vec<(i64, f64)> = Vec::new();
        for (ti, pitches) in &mut by_track {
            pitches.sort_unstable();
            let med = pitches[pitches.len() / 2] as f64;
            medians.push((*ti, med));
        }
        medians.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        if let Some(&(bass_ti, _)) = medians.first() {
            for seg in &segments {
                let mut w_acc = [0.0f64; 12];
                for n in &sounding {
                    if n.track_index == bass_ti {
                        continue;
                    }
                    let overlap = n.end.min(seg.end) - n.start.max(seg.start);
                    if overlap > 0.0 {
                        w_acc[(n.pitch % 12) as usize] += overlap;
                    }
                }
                let acc_total: f64 = w_acc.iter().sum();
                if acc_total <= 1e-9 {
                    continue;
                }
                let lowest_acc_pitch = sounding
                    .iter()
                    .filter(|n| {
                        n.track_index != bass_ti
                            && n.end > seg.start + 1e-4
                            && n.start < seg.end - 1e-4
                    })
                    .map(|n| n.pitch)
                    .min()
                    .unwrap_or(60);
                let (acc_best, _) = recognize_chord(&w_acc, acc_total, lowest_acc_pitch);
                let acc_pcs = template_pc_set(&acc_best);
                let mut bass_notes: Vec<&NoteEvent> = sounding
                    .iter()
                    .filter(|n| {
                        n.track_index == bass_ti
                            && n.end > seg.start + 1e-4
                            && n.start < seg.end - 1e-4
                    })
                    .collect();
                bass_notes.sort_by_key(|n| n.pitch);
                if let Some(bn) = bass_notes.first() {
                    let pc = bn.pitch % 12;
                    let ov = bn.end.min(seg.end) - bn.start.max(seg.start);
                    if !acc_pcs.contains(&pc) && ov >= 0.5 * (seg.end - seg.start) {
                        let acc_chord_name = chord_display_name(
                            pc_name(acc_best.root_pc as usize, flats),
                            CHORD_TEMPLATES[acc_best.template_idx].quality,
                            None,
                            acc_best.root_pc,
                            acc_best.root_pc,
                        );
                        issues.push(
                            "bass_non_chord_tone",
                            "info",
                            json!({
                                "at_beat": r4(seg.start),
                                "bass_track": bass_ti,
                                "bass_note": midi_note_name(bn.pitch, flats),
                                "chord": acc_chord_name,
                            }),
                        );
                    }
                }
            }
        }
    }

    let issue_total: usize = issues.counts.values().sum();
    let key_name = format!("{} {}", tonic_name, key_mode);
    let tempo_summary = tempo.map(|t| t.time_sig_summary());
    let join_capped = |v: Vec<String>| -> String {
        if v.len() > 150 {
            format!(
                "{} … (+{} more; see chords_compact/romans_compact)",
                v[..150].join(" - "),
                v.len() - 150
            )
        } else {
            v.join(" - ")
        }
    };
    let chord_list_str: Vec<String> = segments
        .iter()
        .map(|s| {
            chord_display_name(
                pc_name(s.best.root_pc as usize, flats),
                CHORD_TEMPLATES[s.best.template_idx].quality,
                Some(pc_name(s.bass_pitch as usize, flats)),
                s.best.root_pc,
                s.bass_pitch % 12,
            )
        })
        .collect();
    let roman_list_str: Vec<String> = segments
        .iter()
        .map(|s| {
            roman_for_chord(
                s.best.root_pc,
                CHORD_TEMPLATES[s.best.template_idx].quality,
                s.bass_pitch % 12,
                tonic_pc,
                key_ref_intervals,
                flats,
            )
        })
        .collect();

    Ok(json!({
        "note_count": sounding.len(),
        "voice_analysis_truncated": pairwise_skipped,
        "window_beats": {
            "start": r4(sounding.iter().map(|n| n.start).fold(f64::INFINITY, f64::min)),
            "end": r4(sounding.iter().map(|n| n.end).fold(f64::NEG_INFINITY, f64::max)),
        },
        "key": {
            "key": key_name,
            "root": tonic_name,
            "tonic_pc": tonic_pc,
            "mode": key_mode,
            "scale_mode": opts.mode.as_deref().map(canonical_mode_name).unwrap_or_else(|| key_mode.clone()),
            "scale_intervals": scale_intervals,
            "confidence": r3(key_conf),
            "source": source,
            "alternatives": key_alts,
        },
        "progression": {
            "chords": join_capped(chord_list_str),
            "romans": join_capped(roman_list_str),
            "chords_compact": format_rle(&prog_pairs),
            "romans_compact": format_rle(&roman_pairs),
            "chord_segments_total": segments.len(),
            "top_chords": freq_vec.into_iter().take(8).map(|(k, c)| json!({"chord": k, "segments": c})).collect::<Vec<_>>(),
        },
        "chords": chords_json,
        "chords_truncated": segments.len() > opts.max_chords,
        "scale_check": {
            "scale_pitch_classes": scale_intervals.iter().map(|iv| pc_name(((tonic_pc + iv) % 12) as usize, flats)).collect::<Vec<_>>(),
            "out_of_scale_note_count": out_of_scale_count,
            "out_of_scale_fraction": r3(out_of_scale_count as f64 / total_notes.max(1) as f64),
            "out_of_scale": out_of_scale_json,
        },
        "issues": issues.items,
        "issue_counts": issues.counts,
        "issues_total": issue_total,
        "issues_truncated": issue_total > issues.items.len(),
        "scope": {
            "tracks": track_ids.into_iter().collect::<Vec<_>>(),
            "multi_track": multi_track,
            "voice_leading_checked": run_voice_leading,
            "slice_beats": slice,
            "time_signatures": tempo_summary,
        },
        "note": "Positions are project quarter-note beats from project start (matching midi.get_notes start_project_beats). Chords are matched over slice_beats windows with duration-weighted pitch classes and merged across identical adjacent slices. Issues are heuristic theory hints (parallel/voice-crossing checks use pitch-continuity voice separation and run only for a single track/item); non-chord tones and borrowed chords are normal in music.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord_notes(pitches: &[u8], start: f64, dur: f64) -> Vec<NoteEvent> {
        pitches
            .iter()
            .map(|&p| NoteEvent {
                pitch: p,
                start,
                end: start + dur,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            })
            .collect()
    }

    fn opts_c_major() -> HarmonyOptions {
        HarmonyOptions {
            root: Some(0),
            mode: Some("major".into()),
            ..Default::default()
        }
    }

    #[test]
    fn root_and_mode_names_work() {
        assert_eq!(parse_root_name("C"), Some(0));
        assert_eq!(parse_root_name("F#"), Some(6));
        assert_eq!(parse_root_name("Bb"), Some(10));
        assert_eq!(parse_root_name("db"), Some(1));
        assert_eq!(parse_root_name("11"), Some(11));
        assert_eq!(parse_root_name("H"), None);
        assert_eq!(mode_intervals("dorian"), Some(&[0, 2, 3, 5, 7, 9, 10][..]));
        assert_eq!(mode_intervals("ionian"), mode_intervals("major"));
        assert!(known_mode_names().contains(&"minor_pentatonic"));
    }

    #[test]
    fn tempo_map_handles_tempo_and_time_sig_changes_and_ramps() {
        let tm = TempoMap::from_markers(
            vec![
                TempoPoint {
                    time: 0.0,
                    bpm: 120.0,
                    linear: false,
                    time_sig_num: 4,
                    time_sig_denom: 4,
                },
                TempoPoint {
                    time: 2.0,
                    bpm: 60.0,
                    linear: false,
                    time_sig_num: 3,
                    time_sig_denom: 4,
                },
            ],
            120.0,
            100.0,
        );
        assert!((tm.sec_to_beat(1.0) - 2.0).abs() < 1e-9);
        assert!((tm.sec_to_beat(2.0) - 4.0).abs() < 1e-9);
        assert!((tm.sec_to_beat(3.0) - 5.0).abs() < 1e-9);
        assert!((tm.beat_to_sec(5.0) - 3.0).abs() < 1e-9);
        assert_eq!(tm.bar_info(0.0, 1), (1, 1.0, 4, 4));
        assert_eq!(tm.bar_info(4.5, 1), (2, 1.5, 3, 4));
        assert_eq!(tm.bar_info(7.0, 1), (3, 1.0, 3, 4));

        let ramp = TempoMap::from_markers(
            vec![
                TempoPoint {
                    time: 0.0,
                    bpm: 120.0,
                    linear: false,
                    time_sig_num: 4,
                    time_sig_denom: 4,
                },
                TempoPoint {
                    time: 2.0,
                    bpm: 60.0,
                    linear: true,
                    time_sig_num: 4,
                    time_sig_denom: 4,
                },
            ],
            120.0,
            100.0,
        );
        assert!((ramp.sec_to_beat(2.0) - 3.0).abs() < 1e-9);
        let s = ramp.beat_to_sec(ramp.sec_to_beat(1.3));
        assert!((s - 1.3).abs() < 1e-7, "roundtrip mismatch {s}");
    }

    #[test]
    fn detects_am_f_c_g_progression_and_romans_in_a_minor() {
        let mut notes = Vec::new();
        notes.extend(chord_notes(&[45, 52, 57, 60], 0.0, 4.0));
        notes.extend(chord_notes(&[41, 48, 53, 57], 4.0, 4.0));
        notes.extend(chord_notes(&[48, 55, 60, 64], 8.0, 4.0));
        notes.extend(chord_notes(&[43, 50, 55, 59], 12.0, 4.0));
        let opts = HarmonyOptions {
            root: Some(9),
            mode: Some("minor".into()),
            ..Default::default()
        };
        let out = analyze_harmony(&notes, &opts, None, 1).unwrap();
        let chords = out["chords"].as_array().unwrap();
        assert_eq!(chords.len(), 4, "{out}");
        let names: Vec<&str> = chords
            .iter()
            .map(|c| c["chord"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["Am", "F", "C", "G"]);
        assert_eq!(out["progression"]["romans"], "i - VI - III - VII");
        assert_eq!(chords[0]["chord_tones_ratio"], 1.0);
    }

    #[test]
    fn chord_voicings_extensions_and_inversions() {
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (vec![48, 52, 55, 59], "Cmaj7"),
            (vec![50, 53, 57, 60], "Dm7"),
            (vec![43, 47, 50, 53], "G7"),
            (vec![47, 50, 53], "Bdim"),
            (vec![48, 52, 56], "Caug"),
            (vec![48, 50, 55], "Csus2"),
            (vec![48, 53, 55], "Csus4"),
            (vec![48, 52, 55, 57], "C6"),
            (vec![48, 52, 55, 57, 62], "C6/9"),
            (vec![48, 51, 55, 58, 62], "Cm9"),
            (vec![36, 43, 48, 55], "C5"),
        ];
        for (pitches, expected) in cases {
            let notes = chord_notes(&pitches, 0.0, 4.0);
            let mut opts = opts_c_major();
            opts.slice_beats = Some(4.0);
            let out = analyze_harmony(&notes, &opts, None, 1).unwrap();
            assert_eq!(
                out["chords"][0]["chord"], expected,
                "pitches {pitches:?} got {out}"
            );
        }

        let notes = chord_notes(&[43, 48, 52, 55], 0.0, 4.0);
        let out = analyze_harmony(&notes, &opts_c_major(), None, 1).unwrap();
        assert_eq!(out["chords"][0]["chord"], "C/G");
        assert_eq!(out["chords"][0]["roman"], "I/G");
        assert_eq!(out["chords"][0]["inversion"], 2);

        let dim_notes = chord_notes(&[47, 50, 53], 0.0, 4.0);
        let d = analyze_harmony(&dim_notes, &opts_c_major(), None, 1).unwrap();
        assert_eq!(d["chords"][0]["roman"], "vii°");
        let hdim = chord_notes(&[50, 53, 56, 60], 0.0, 4.0);
        let hd = analyze_harmony(&hdim, &opts_c_major(), None, 1).unwrap();
        assert_eq!(hd["chords"][0]["chord"], "Dm7b5");
        assert_eq!(hd["chords"][0]["roman"], "iiø7");
    }

    #[test]
    fn c6_vs_am7_disambiguated_by_bass_with_alternatives() {
        let upper = [52, 55, 57, 60];
        let mut with_a_bass = vec![NoteEvent {
            pitch: 33,
            start: 0.0,
            end: 4.0,
            velocity: 100,
            track_index: 0,
            item_index: 0,
        }];
        for &p in &upper {
            with_a_bass.push(NoteEvent {
                pitch: p,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            });
        }
        let mut opts = opts_c_major();
        opts.slice_beats = Some(4.0);
        let out = analyze_harmony(&with_a_bass, &opts, None, 1).unwrap();
        assert_eq!(out["chords"][0]["chord"], "Am7");
        let alts = out["chords"][0]["alternatives"].as_array().unwrap();
        assert!(alts.iter().any(|a| a["chord"] == "C6"), "{alts:?}");

        let with_c_bass = chord_notes(&[36, 52, 55, 57, 60], 0.0, 4.0);
        let out2 = analyze_harmony(&with_c_bass, &opts, None, 1).unwrap();
        assert_eq!(out2["chords"][0]["chord"], "C6");
    }

    #[test]
    fn modal_and_flat_spelling_respected() {
        let opts = HarmonyOptions {
            root: parse_root_name("Bb"),
            mode: Some("major".into()),
            ..Default::default()
        };
        let bb_chord = chord_notes(&[46, 50, 53, 58], 0.0, 4.0);
        let out = analyze_harmony(&bb_chord, &opts, None, 1).unwrap();
        assert_eq!(out["chords"][0]["chord"], "Bb");
        assert_eq!(out["key"]["key"], "Bb major");

        let dorian_g = chord_notes(&[55, 59, 62], 0.0, 4.0);
        let d_opts = HarmonyOptions {
            root: Some(2),
            mode: Some("dorian".into()),
            ..Default::default()
        };
        let d_out = analyze_harmony(&dorian_g, &d_opts, None, 1).unwrap();
        assert_eq!(d_out["chords"][0]["roman"], "IV");
    }

    #[test]
    fn parallel_fifths_and_octaves_detected_on_two_voices() {
        let mut fifths = Vec::new();
        fifths.extend(chord_notes(&[48, 55], 0.0, 2.0));
        fifths.extend(chord_notes(&[50, 57], 2.0, 2.0));
        let out = analyze_harmony(&fifths, &opts_c_major(), None, 1).unwrap();
        assert_eq!(out["issue_counts"]["parallel_fifths"], 1, "{out}");

        let mut octaves = Vec::new();
        octaves.extend(chord_notes(&[48, 60], 0.0, 2.0));
        octaves.extend(chord_notes(&[50, 62], 2.0, 2.0));
        let o = analyze_harmony(&octaves, &opts_c_major(), None, 1).unwrap();
        assert_eq!(o["issue_counts"]["parallel_octaves"], 1, "{o}");

        let mut no_parallel = Vec::new();
        no_parallel.extend(chord_notes(&[48, 55], 0.0, 2.0));
        no_parallel.extend(chord_notes(&[50, 53], 2.0, 2.0));
        let np = analyze_harmony(&no_parallel, &opts_c_major(), None, 1).unwrap();
        assert!(np["issue_counts"].get("parallel_fifths").is_none(), "{np}");
    }

    #[test]
    fn out_of_scale_and_cross_track_clash_and_bass_mismatch() {
        let mut notes = chord_notes(&[60, 64, 67], 0.0, 4.0);
        notes.push(NoteEvent {
            pitch: 66,
            start: 1.0,
            end: 3.0,
            velocity: 100,
            track_index: 0,
            item_index: 0,
        });
        let out = analyze_harmony(&notes, &opts_c_major(), None, 1).unwrap();
        assert_eq!(out["scale_check"]["out_of_scale_note_count"], 1);
        assert_eq!(out["scale_check"]["out_of_scale"][0]["note"], "F#");

        let multi = vec![
            NoteEvent {
                pitch: 48,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 52,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 55,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 61,
                start: 0.0,
                end: 2.0,
                velocity: 100,
                track_index: 1,
                item_index: 1,
            },
            NoteEvent {
                pitch: 29,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 2,
                item_index: 2,
            },
        ];
        let m = analyze_harmony(&multi, &opts_c_major(), None, 1).unwrap();
        assert_eq!(m["scope"]["multi_track"], true);
        assert_eq!(m["scope"]["voice_leading_checked"], false);
        assert!(
            m["issue_counts"]["cross_track_semitone_clash"]
                .as_u64()
                .unwrap_or(0)
                >= 1,
            "{m}"
        );
        assert!(
            m["issue_counts"]["bass_non_chord_tone"]
                .as_u64()
                .unwrap_or(0)
                >= 1,
            "{m}"
        );
    }

    #[test]
    fn large_leap_resolution_and_unresolved_seventh() {
        let unresolved_leap = vec![
            NoteEvent {
                pitch: 60,
                start: 0.0,
                end: 1.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 74,
                start: 1.0,
                end: 2.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 76,
                start: 2.0,
                end: 3.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
        ];
        let out = analyze_harmony(&unresolved_leap, &opts_c_major(), None, 1).unwrap();
        assert_eq!(out["issue_counts"]["unresolved_large_leap"], 1, "{out}");

        let mut resolving = unresolved_leap.clone();
        resolving[2].pitch = 73;
        let r = analyze_harmony(&resolving, &opts_c_major(), None, 1).unwrap();
        assert!(
            r["issue_counts"].get("unresolved_large_leap").is_none(),
            "{r}"
        );

        let seventh_up = vec![
            NoteEvent {
                pitch: 55,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 59,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 65,
                start: 0.0,
                end: 4.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 53,
                start: 4.0,
                end: 8.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 62,
                start: 4.0,
                end: 8.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
            NoteEvent {
                pitch: 67,
                start: 4.0,
                end: 8.0,
                velocity: 100,
                track_index: 0,
                item_index: 0,
            },
        ];
        let s = analyze_harmony(&seventh_up, &opts_c_major(), None, 1).unwrap();
        assert!(s["issue_counts"].get("unresolved_seventh").is_some(), "{s}");
    }

    #[test]
    fn empty_notes_and_unknown_mode_return_clear_errors() {
        let err = analyze_harmony(&[], &opts_c_major(), None, 1).unwrap_err();
        assert!(err.contains("No sounding MIDI notes"));
        let notes = chord_notes(&[60, 64, 67], 0.0, 4.0);
        let bad = HarmonyOptions {
            mode: Some("klingon".into()),
            ..Default::default()
        };
        assert!(analyze_harmony(&notes, &bad, None, 1).is_err());
    }
}

#[cfg(test)]
mod wave6_harmony_safety_tests {
    use super::*;

    fn note(pitch: u8, start: f64, end: f64, track: i64) -> NoteEvent {
        NoteEvent {
            pitch,
            start,
            end,
            velocity: 100,
            track_index: track,
            item_index: 0,
        }
    }

    #[test]
    fn harmony_rejects_ulpslice_and_extreme_spans_without_hang() {
        let n1 = vec![note(60, 1e16, 1e16 + 0.1, 0)];
        let opts = HarmonyOptions {
            slice_beats: Some(0.03125),
            ..Default::default()
        };
        let t0 = std::time::Instant::now();
        assert!(analyze_harmony(&n1, &opts, None, 1).is_err());
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));

        let huge = vec![note(60, 0.0, 1e9, 0)];
        assert!(analyze_harmony(&huge, &opts, None, 1).is_err());

        let bad_slice = HarmonyOptions {
            slice_beats: Some(f64::NAN),
            ..Default::default()
        };
        assert!(analyze_harmony(&n1, &bad_slice, None, 1).is_err());
    }

    #[test]
    fn dense_overlapping_notes_skip_quadratic_voice_analysis() {
        let mut notes = Vec::new();
        for i in 0..9000u32 {
            notes.push(note(
                (48 + (i % 24)) as u8,
                (i % 100) as f64 * 0.05,
                (i % 100) as f64 * 0.05 + 20.0,
                0,
            ));
        }
        let opts = HarmonyOptions {
            slice_beats: Some(4.0),
            ..Default::default()
        };
        let out = analyze_harmony(&notes, &opts, None, 1).unwrap();
        assert_eq!(out["voice_analysis_truncated"], true, "{out}");
    }
}
