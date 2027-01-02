//! Pure helpers for `render_fx_chain_to_file` isolated mini-`.rpp` child rendering (`render_via_cli: true`).
//! FX chain RPP blocks are copied verbatim (byte-exact) — no plugin-specific chunk parsing.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value, json};

pub struct MiniTrackSpec {
    pub name: String,
    pub guid: String,
    pub gain_linear: f64,
    pub input_path: String,
    pub soffs_s: f64,
    pub item_len_s: f64,
    pub fxchain: Vec<u8>,
}

pub struct MiniProjectSpec {
    pub out_folder: String,
    pub pattern: String,
    /// `RENDER_STEMS` .rpp integer low source bits: 0 = master mix, 3 = track stems; bit (16<<16) added when pre-delay enabled.
    pub source_bits: u64,
    /// Pre-roll seconds rounded to integer seconds (`RENDER_QDELAY`); 0 omits `RENDER_QDELAY`.
    pub qdelay_s: u64,
    /// Timeline end of render range (slice length + tail; items start at timeline 0).
    pub range_end_s: f64,
    pub sample_rate: u32,
    pub render_cfg_b64: String,
    pub tracks: Vec<MiniTrackSpec>,
}

pub fn rpp_quote(raw: &str) -> Result<String, String> {
    if raw.contains('"') || raw.contains('\n') || raw.contains('\r') || raw.contains('\0') {
        return Err(format!("RPP string value contains forbidden quote/newline/control characters: '{raw}'"));
    }
    Ok(format!("\"{raw}\""))
}

pub fn safe_track_name(label: &str, fallback: &str) -> String {
    let src = if label.trim().is_empty() { fallback } else { label.trim() };
    let mut out: String = src
        .chars()
        .take(64)
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    while out.starts_with('_') || out.starts_with('.') {
        out.remove(0);
    }
    while out.ends_with('_') || out.ends_with('.') {
        out.pop();
    }
    if out.is_empty() {
        out = "fx_variant".to_string();
    }
    out
}

pub fn guid_for_index(i: usize) -> String {
    format!("{{00000000-0000-0000-0000-{i:012X}}}")
}

fn is_line_open(trimmed: &[u8]) -> bool {
    trimmed.starts_with(b"<")
}

fn is_line_close(trimmed: &[u8]) -> bool {
    trimmed == b">"
}

fn matches_block_tag(trimmed: &[u8], tag: &[u8]) -> bool {
    if !trimmed.starts_with(tag) {
        return false;
    }
    let rest = &trimmed[tag.len()..];
    rest.is_empty() || rest[0].is_ascii_whitespace()
}

/// Extract complete `<TAG ... >` block byte range verbatim from RPP bytes using depth-counted line tokens.
pub fn extract_rpp_block_bytes(chunk: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    let mut in_target = false;
    let mut depth = 0i32;
    let mut start_off = 0usize;
    let mut offset = 0usize;
    for line in chunk.split_inclusive(|b| *b == b'\n') {
        let trimmed: &[u8] = {
            let mut s = line;
            while s.first().is_some_and(|b| b.is_ascii_whitespace()) { s = &s[1..]; }
            while s.last().is_some_and(|b| b.is_ascii_whitespace()) { s = &s[..s.len() - 1]; }
            s
        };
        if !in_target {
            if is_line_open(trimmed) && matches_block_tag(trimmed, tag) {
                start_off = offset;
                in_target = true;
                depth = 1;
            }
        } else {
            if is_line_open(trimmed) {
                depth += 1;
            } else if is_line_close(trimmed) {
                depth -= 1;
                if depth == 0 {
                    return Some(chunk[start_off..offset + line.len()].to_vec());
                }
            }
        }
        offset += line.len();
    }
    None
}

pub fn wrap_fx_blocks_into_fxchain(blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + blocks.iter().map(|b| b.len() + 2).sum::<usize>());
    out.extend_from_slice(b"<FXCHAIN\n  SHOW 0\n  LASTSEL 0\n  DOCKED 0\n");
    for b in blocks {
        if b.is_empty() { continue; }
        out.extend_from_slice(b);
        if !out.ends_with(b"\n") { out.push(b'\n'); }
    }
    out.extend_from_slice(b">\n");
    out
}

pub fn extract_fxchain_from_any_rpp(raw: &[u8]) -> Option<Vec<u8>> {
    extract_rpp_block_bytes(raw, b"<FXCHAIN")
        .or_else(|| extract_rpp_block_bytes(raw, b"<MASTERFXCHAIN"))
        .or_else(|| {
            // Raw concatenation of BYPASS/<VST blocks without outer <FXCHAIN>.
            let trimmed: Vec<u8> = raw.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
            if trimmed.starts_with(b"BYPASS") || trimmed.starts_with(b"<VST") || trimmed.starts_with(b"<JS") {
                Some(wrap_fx_blocks_into_fxchain(&[raw.to_vec()]))
            } else {
                None
            }
        })
}

pub fn count_fx_blocks(fxchain: &[u8]) -> usize {
    let mut depth = 0i32;
    let mut count = 0usize;
    for line in fxchain.split(|b| *b == b'\n') {
        let trimmed: &[u8] = {
            let mut s = line;
            while s.first().is_some_and(|b| b.is_ascii_whitespace()) { s = &s[1..]; }
            while s.last().is_some_and(|b| b.is_ascii_whitespace()) { s = &s[..s.len() - 1]; }
            s
        };
        if is_line_open(trimmed) {
            if depth == 0 && matches_block_tag(trimmed, b"<FXCHAIN") {
                depth = 1;
                continue;
            }
            depth += 1;
            continue;
        }
        if is_line_close(trimmed) {
            depth -= 1;
            continue;
        }
        if depth == 1 && (trimmed.starts_with(b"BYPASS ") || trimmed == b"BYPASS") {
            count += 1;
        }
    }
    count
}

pub fn split_fxchain_entries(fxchain: &[u8]) -> Vec<Vec<u8>> {
    let mut entries: Vec<Vec<u8>> = Vec::new();
    let mut cur: Option<Vec<u8>> = None;
    let mut depth = 0i32;
    for line in fxchain.split_inclusive(|b| *b == b'\n') {
        let mut s = line;
        while s.first().is_some_and(|b| b.is_ascii_whitespace()) { s = &s[1..]; }
        while s.last().is_some_and(|b| b.is_ascii_whitespace()) { s = &s[..s.len() - 1]; }
        if depth == 0 {
            if is_line_open(s) && matches_block_tag(s, b"<FXCHAIN") {
                depth = 1;
            }
            continue;
        }
        if depth == 1 && is_line_close(s) {
            if let Some(prev) = cur.take() {
                entries.push(prev);
            }
            break;
        }
        if depth == 1 && (s.starts_with(b"BYPASS ") || s == b"BYPASS") {
            if let Some(prev) = cur.take() {
                entries.push(prev);
            }
            cur = Some(Vec::new());
        }
        if let Some(c) = cur.as_mut() {
            c.extend_from_slice(line);
        }
        if is_line_open(s) {
            depth += 1;
        } else if is_line_close(s) {
            depth -= 1;
        }
    }
    entries
}

pub fn select_fx_indices_in_fxchain(fxchain: &[u8], indices: Option<&[i64]>) -> Result<Vec<u8>, String> {
    let entries = split_fxchain_entries(fxchain);
    let Some(want) = indices else {
        return Ok(fxchain.to_vec());
    };
    let mut chosen: Vec<Vec<u8>> = Vec::with_capacity(want.len());
    for &idx in want {
        if idx < 0 || (idx as usize) >= entries.len() {
            return Err(format!("fx_index {idx} out of range (source FX chain has {} FX)", entries.len()));
        }
        chosen.push(entries[idx as usize].clone());
    }
    Ok(wrap_fx_blocks_into_fxchain(&chosen))
}

pub fn build_mini_fx_project_rpp(spec: &MiniProjectSpec) -> Result<Vec<u8>, String> {
    if spec.tracks.is_empty() {
        return Err("mini project needs at least 1 track".into());
    }
    if spec.range_end_s <= 0.0 || !spec.range_end_s.is_finite() {
        return Err("mini project range_end_s must be finite and > 0".into());
    }
    let out_folder_q = rpp_quote(&spec.out_folder)?;
    let pattern_q = rpp_quote(&spec.pattern)?;
    let cfg_b64 = spec.render_cfg_b64.trim();
    if cfg_b64.is_empty() || !cfg_b64.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=') {
        return Err("render_cfg_b64 must be non-empty base64".into());
    }
    let r_stems = if spec.qdelay_s > 0 {
        spec.source_bits | (16u64 << 16)
    } else {
        spec.source_bits
    };

    let mut out = Vec::with_capacity(4096 + spec.tracks.iter().map(|t| t.fxchain.len() + 1024).sum::<usize>());
    let header = format!(
        "<REAPER_PROJECT 0.1 \"7.86\" 0 0\n  RIPPLE 0 0\n  GRID 3199 8 1 8 1 0 0 0\n  RENDER_FILE {out_folder_q}\n  RENDER_PATTERN {pattern_q}\n  RENDER_FMT 0 2 0\n  RENDER_1X 0\n  RENDER_RANGE 0 0 {:.9} 0 1000\n  RENDER_RESAMPLE 3 0 1\n  RENDER_ADDTOPROJ 0\n",
        spec.range_end_s
    );
    out.extend_from_slice(header.as_bytes());
    if spec.qdelay_s > 0 {
        out.extend_from_slice(format!("  RENDER_QDELAY {}\n", spec.qdelay_s).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "  RENDER_STEMS {r_stems}\n  RENDER_DITHER 0\n  RENDER_TRIM 0.000001 0.000001 0 0\n  SAMPLERATE {} 0 0\n  <RENDER_CFG\n    {cfg_b64}\n  >\n  MASTER_NCH 2 2\n  MASTER_VOLUME 1 0 -1 -1 1\n  MASTER_FX 1\n  MASTER_SEL 0\n",
            spec.sample_rate
        )
        .as_bytes(),
    );

    for (ti, tr) in spec.tracks.iter().enumerate() {
        let name_q = rpp_quote(&tr.name)?;
        let input_q = rpp_quote(&tr.input_path)?;
        let sel_val = if spec.source_bits & 3 == 3 { 1 } else { 0 };
        let t_open = format!(
            "  <TRACK {}\n    NAME {name_q}\n    SEL {sel_val}\n    PEAKCOL 16576\n    BEAT -1\n    AUTOMODE 0\n    VOLPAN {:.9} 0 -1 -1 1\n    MUTESOLO 0 0 0\n    NCHAN 2\n    TRACKID {}\n    MAINSEND 1 0\n",
            tr.guid, tr.gain_linear, tr.guid
        );
        out.extend_from_slice(t_open.as_bytes());
        let fx_block = if tr.fxchain.is_empty() {
            wrap_fx_blocks_into_fxchain(&[])
        } else {
            tr.fxchain.clone()
        };
        out.extend_from_slice(&fx_block);
        if !out.ends_with(b"\n") { out.push(b'\n'); }
        let item_block = format!(
            "    <ITEM\n      POSITION 0\n      SNAPOFFS 0\n      LENGTH {:.9}\n      LOOP 1\n      ALLTAKES 0\n      FADEIN 1 0.01 0 1 0 0 0 1 0 0 1 0 0\n      FADEOUT 1 0.01 0 1 0 0 0 1 0 0 1 0 0\n      MUTE 0 0\n      SEL 0\n      IGUID {}\n      VOLPAN 1 0 1 -1\n      SOFFS {:.9}\n      PLAYRATE 1 1 0 -1 0 0.0025\n      CHANMODE 0\n      <SOURCE WAVE\n        FILE {input_q}\n      >\n    >\n  >\n",
            tr.item_len_s,
            guid_for_index(ti + 1000),
            tr.soffs_s
        );
        out.extend_from_slice(item_block.as_bytes());
    }
    out.extend_from_slice(b">\n");
    Ok(out)
}

fn peak_dbfs_of(chans: &[Vec<f32>]) -> Option<f64> {
    let mut pk = 0.0f32;
    for c in chans {
        for &s in c {
            let a = s.abs();
            if a > pk { pk = a; }
        }
    }
    if pk <= 0.0 { None } else { Some(20.0 * (pk as f64).log10()) }
}

fn zone_rms_map(chans: &[Vec<f32>], sr: u32) -> BTreeMap<String, f64> {
    let sp = crate::audio_dsp::spectrum(chans, sr);
    let mut out = BTreeMap::new();
    if let Some(zm) = sp.get("perceptual_zones").and_then(Value::as_object) {
        for (k, zv) in zm {
            if let Some(db) = zv.get("dbfs").and_then(Value::as_f64) && db.is_finite() {
                out.insert(k.clone(), db);
            }
        }
    }
    out
}

struct LoudnessZones {
    lufs: f64,
    true_peak: f64,
    zones: BTreeMap<String, f64>,
    flat_top: f64,
    peak: f64,
    duration_s: f64,
}

fn loudness_and_zones(path: &str) -> Option<LoudnessZones> {
    let wav = crate::audio_dsp::read_audio_file(path).ok()?;
    if wav.channels.is_empty() || wav.sample_rate == 0 { return None; }
    let l = crate::audio_dsp::loudness(&wav.channels, wav.sample_rate);
    let lufs = l.get("integrated_lufs").and_then(Value::as_f64).unwrap_or(f64::NAN);
    let true_peak = l.get("true_peak_dbtp").and_then(Value::as_f64).unwrap_or(f64::NAN);
    let flat_top = l.get("flat_top_ratio").and_then(Value::as_f64).unwrap_or(0.0);
    let peak = peak_dbfs_of(&wav.channels).unwrap_or(-120.0);
    let zones = zone_rms_map(&wav.channels, wav.sample_rate);
    let duration_s = wav.channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / wav.sample_rate as f64;
    Some(LoudnessZones { lufs, true_peak, zones, flat_top, peak, duration_s })
}

/// Enrich finished mini-project fx chain CLI result `data` in place (idempotent).
/// Adds per-variant `lufs_i`/`true_peak_dbtp`/`flat_top_ratio`/`peak_dbfs`/`lra_lu` and optional `check_baseline` fidelity verdict.
pub fn enrich_fx_chain_cli_result_data(data: &mut Value) {
    if data.get("fx_chain_cli").and_then(Value::as_bool) != Some(true) {
        return;
    }
    if let Some(vars) = data.get_mut("variants").and_then(Value::as_array_mut) {
        for v in vars {
            if v.get("lufs_i").is_some() { continue; }
            let p = v.get("output").or_else(|| v.get("file")).and_then(Value::as_str).map(str::to_string);
            if let Some(p) = p
                && let Some(lz) = loudness_and_zones(&p)
                && let Some(obj) = v.as_object_mut()
            {
                if lz.lufs.is_finite() { obj.insert("lufs_i".into(), json!((lz.lufs * 100.0).round() / 100.0)); }
                if lz.true_peak.is_finite() { obj.insert("true_peak_dbtp".into(), json!((lz.true_peak * 100.0).round() / 100.0)); }
                obj.insert("flat_top_ratio".into(), json!(lz.flat_top));
                obj.insert("peak_dbfs".into(), json!((lz.peak * 100.0).round() / 100.0));
                obj.insert("silent".into(), json!(lz.peak < -80.0));
            }
        }
    }

    if data.get("fidelity_done").and_then(Value::as_bool) == Some(true) {
        return;
    }
    let Some(req) = data.get("fidelity_request").cloned().filter(Value::is_object) else {
        return;
    };
    let Some(baseline_path) = req.get("baseline_wav").and_then(Value::as_str).map(str::to_string) else {
        data["fidelity_done"] = json!(true);
        data["fidelity_verified"] = json!(false);
        data["fidelity_warning"] = json!("fidelity_request had no baseline_wav path — fidelity NOT verified.");
        return;
    };
    let max_lufs = req.get("max_lufs_delta_db").and_then(Value::as_f64).unwrap_or(0.3);
    let max_zone = req.get("max_zone_delta_db").and_then(Value::as_f64).unwrap_or(1.5);
    let check_all = req.get("check_all_variants").and_then(Value::as_bool).unwrap_or(false);

    let mut targets: Vec<String> = Vec::new();
    if let Some(vars) = data.get("variants").and_then(Value::as_array) {
        if check_all {
            for v in vars {
                if let Some(p) = v.get("output").or_else(|| v.get("file")).and_then(Value::as_str) {
                    targets.push(p.to_string());
                }
            }
        } else if let Some(p) = vars.first().and_then(|v| v.get("output").or_else(|| v.get("file"))).and_then(Value::as_str) {
            targets.push(p.to_string());
        }
    }
    if targets.is_empty()
        && let Some(p) = data.get("output").and_then(Value::as_str)
    {
        targets.push(p.to_string());
    }

    data["fidelity_done"] = json!(true);
    let baseline = loudness_and_zones(&baseline_path);
    let Some(b_lz) = baseline else {
        data["fidelity_verified"] = json!(false);
        data["fidelity_warning"] = json!(format!("Baseline WAV '{baseline_path}' could not be decoded for fidelity check — fidelity NOT verified."));
        return;
    };

    let mut details = Vec::new();
    let mut all_ok = !targets.is_empty();
    let mut worst_lufs_abs = 0.0f64;
    let mut worst_zone_abs = 0.0f64;
    for t in &targets {
        match loudness_and_zones(t) {
            Some(r_lz) if r_lz.lufs.is_finite() && b_lz.lufs.is_finite() => {
                let lufs_delta = r_lz.lufs - b_lz.lufs;
                let mut z_deltas = Map::new();
                let mut z_max_abs = 0.0f64;
                for (k, bz) in &b_lz.zones {
                    if let Some(rz) = r_lz.zones.get(k) {
                        let d = rz - bz;
                        if d.abs() > z_max_abs { z_max_abs = d.abs(); }
                        z_deltas.insert(k.clone(), json!((d * 100.0).round() / 100.0));
                    }
                }
                let ok = lufs_delta.abs() <= max_lufs && z_max_abs <= max_zone;
                worst_lufs_abs = worst_lufs_abs.max(lufs_delta.abs());
                worst_zone_abs = worst_zone_abs.max(z_max_abs);
                if !ok { all_ok = false; }
                details.push(json!({
                    "file": t, "pass": ok,
                    "lufs_i": (r_lz.lufs * 100.0).round() / 100.0,
                    "baseline_lufs_i": (b_lz.lufs * 100.0).round() / 100.0,
                    "lufs_delta_db": (lufs_delta * 1000.0).round() / 1000.0,
                    "max_zone_delta_db": (z_max_abs * 1000.0).round() / 1000.0,
                    "zone_deltas_db": Value::Object(z_deltas),
                    "duration_seconds": (r_lz.duration_s * 1000.0).round() / 1000.0,
                    "baseline_duration_seconds": (b_lz.duration_s * 1000.0).round() / 1000.0,
                }));
            }
            _ => {
                all_ok = false;
                details.push(json!({"file": t, "pass": false, "error": "rendered output WAV could not be decoded or has non-finite LUFS"}));
            }
        }
    }
    data["fidelity_verified"] = json!(all_ok);
    data["fidelity"] = json!({
        "baseline_wav": baseline_path,
        "checked_variants_count": targets.len(),
        "max_lufs_delta_db_limit": max_lufs,
        "max_zone_delta_db_limit": max_zone,
        "max_abs_lufs_delta_db": (worst_lufs_abs * 1000.0).round() / 1000.0,
        "max_abs_zone_delta_db": (worst_zone_abs * 1000.0).round() / 1000.0,
        "comparisons": details,
    });
    if all_ok {
        if let Some(obj) = data.as_object_mut() {
            obj.remove("fidelity_warning");
        }
    } else {
        data["fidelity_warning"] = json!(format!(
            "Fidelity check FAILED: rendered pass differs from baseline '{baseline_path}' beyond thresholds (abs LUFS delta limit {max_lufs} dB, max zone RMS delta limit {max_zone} dB; observed max |dLUFS| = {worst_lufs_abs:.3} dB, max |dZone| = {worst_zone_abs:.3} dB). Output WAVs were still written — inspect data.fidelity comparisons before mastering against this pass."
        ));
    }
}

pub fn path_stem_no_ext(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "fx_out".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_fxchain_nested_blocks_and_non_utf8_bytes() {
        let mut chunk = b"<TRACK {G}\n  NCHAN 2\n  <FXCHAIN\n    SHOW 0\n    BYPASS 0 0 0\n    <VST \"VST3: Demo\">\n      abc123\n".to_vec();
        chunk.extend_from_slice(&[0xFF, 0xFE, 0x80]); // non-UTF8 bytes inside block
        chunk.extend_from_slice(b"\n      >\n  >\n  <ITEM\n    <SOURCE WAVE\n      FILE \"x.wav\"\n    >\n  >\n>\n");
        let fx = extract_rpp_block_bytes(&chunk, b"<FXCHAIN").expect("FXCHAIN block extracted");
        assert_eq!(count_fx_blocks(&fx), 1, "exactly 1 BYPASS FX entry counted");
        assert!(fx.windows(3).any(|w| w == [0xFF, 0xFE, 0x80]), "non-UTF8 bytes preserved byte-exact");
        let mini = build_mini_fx_project_rpp(&MiniProjectSpec {
            out_folder: "/tmp/out".into(), pattern: "p1".into(), source_bits: 0, qdelay_s: 0,
            range_end_s: 1.25, sample_rate: 48_000, render_cfg_b64: "ZXZhdyAAAQ==".into(),
            tracks: vec![MiniTrackSpec {
                name: "solo".into(), guid: guid_for_index(0), gain_linear: 0.5,
                input_path: "/tmp/in.wav".into(), soffs_s: 0.25, item_len_s: 1.0, fxchain: fx,
            }],
        }).expect("mini rpp built");
        assert!(mini.windows(3).any(|w| w == [0xFF, 0xFE, 0x80]));
        assert!(extract_rpp_block_bytes(&mini, b"<TRACK").is_some());
        // Balanced block tags in mini project: total openers == total closers.
        let opens = mini.split(|b| *b == b'\n').filter(|l| l.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect::<Vec<_>>().starts_with(b"<")).count();
        let closes = mini.split(|b| *b == b'\n').filter(|l| {
            let t: Vec<u8> = l.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
            t == b">"
        }).count();
        assert_eq!(opens, closes, "RPP block open/close count balanced: {opens} vs {closes}");
    }


    #[test]
    fn select_fx_indices_keeps_requested_entries_and_bypass_flags() {
        let fx = b"<FXCHAIN\n  SHOW 0\n  LASTSEL 0\n  DOCKED 0\n  BYPASS 0 0 0\n  <VST \"A\">\n    aa\n  >\n  BYPASS 1 0 0\n  <VST \"B\">\n    bb\n  >\n  BYPASS 0 0 0\n  <JS \"C\">\n  >\n>\n";
        assert_eq!(split_fxchain_entries(fx).len(), 3);
        let sub = select_fx_indices_in_fxchain(fx, Some(&[2, 1])).unwrap();
        assert_eq!(count_fx_blocks(&sub), 2);
        let txt = String::from_utf8_lossy(&sub);
        assert!(txt.contains("C") && txt.contains("BYPASS 1 0 0") && !txt.contains("\n    aa\n"), "{txt}");
        assert!(select_fx_indices_in_fxchain(fx, Some(&[3])).is_err());
    }

    #[test]
    fn tag_boundary_does_not_match_fxchain2() {
        let c = b"<FXCHAIN2\n  BYPASS 0 0 0\n>\n<FXCHAIN\n  SHOW 0\n>\n";
        let got = extract_rpp_block_bytes(c, b"<FXCHAIN").unwrap();
        assert!(!String::from_utf8_lossy(&got).contains("FXCHAIN2"));
    }

    #[test]
    fn variant_enrichment_computes_metrics_and_fidelity_verdicts() {
        let tmp = tempfile::tempdir().unwrap();
        let wav_path = tmp.path().join("r.wav");
        let base_path = tmp.path().join("b.wav");
        // Generate 1s stereo 440Hz float32 WAV via stem_mix writer helper (internal wav bytes writer is private there, write via audio_dsp or manual RIFF).
        let sr = 48_000u32;
        let n = sr as usize;
        let samples: Vec<f32> = (0..n).map(|i| (0.25 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / sr as f64).sin()) as f32).collect();
        write_float_wav(&wav_path, &samples);
        write_float_wav(&base_path, &samples);

        let mut data = json!({
            "fx_chain_cli": true,
            "output": wav_path.to_string_lossy(),
            "variants": [{"label": "v0", "output": wav_path.to_string_lossy()}],
            "fidelity_request": {"baseline_wav": base_path.to_string_lossy(), "max_lufs_delta_db": 0.3, "max_zone_delta_db": 1.5},
        });
        enrich_fx_chain_cli_result_data(&mut data);
        assert!(data["variants"][0]["lufs_i"].is_number(), "{data}");
        assert_eq!(data["fidelity_verified"], json!(true), "identical WAV must pass fidelity check: {data}");

        // Drifted candidate vs baseline must report fidelity_verified=false and warning.
        let loud_path = tmp.path().join("loud.wav");
        let loud_samples: Vec<f32> = samples.iter().map(|s| s * 2.0).collect();
        write_float_wav(&loud_path, &loud_samples);
        let mut data2 = json!({
            "fx_chain_cli": true,
            "output": loud_path.to_string_lossy(),
            "variants": [{"label": "v0", "output": loud_path.to_string_lossy()}],
            "fidelity_request": {"baseline_wav": base_path.to_string_lossy(), "max_lufs_delta_db": 0.3, "max_zone_delta_db": 1.5},
        });
        enrich_fx_chain_cli_result_data(&mut data2);
        assert_eq!(data2["fidelity_verified"], json!(false), "{data2}");
        assert!(data2["fidelity_warning"].as_str().unwrap_or("").contains("Fidelity check FAILED"));
    }

    fn write_float_wav(path: &std::path::Path, ch: &[f32]) {
        let n = ch.len();
        let mut out = Vec::new();
        let data_len = (n * 8) as u32;
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x03\x00\x02\x00");
        out.extend_from_slice(&48_000u32.to_le_bytes());
        out.extend_from_slice(&(48_000u32 * 8).to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for v in ch {
            out.extend_from_slice(&v.to_le_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(path, out).unwrap();
    }
}
