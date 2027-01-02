//! Surgical merge-safe editing of iZotope Neutron 5 EQ and Compressor DSP State JSON
//! inside REAPER `<VST>` FX chunk state, verified by readback of chunk JSON (never cached VST getters).

use std::collections::{BTreeSet, HashSet};
use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde_json::{Map, Value, json};

pub const NEUTRON_MAGIC_BYTES: [u8; 4] = [0x83, 0xfb, 0x80, 0x00];
pub const MAX_INFLATED_BYTES: usize = 64 * 1024 * 1024;
const B64_LINE_WIDTH: usize = 128;
const NUM_EPSILON: f64 = 1e-4;

pub const SHAPE_NAMES: [&str; 13] = [
    "Proportional Q",
    "Bell",
    "Band Shelf",
    "Analog Low Shelf",
    "Baxandall Low Shelf",
    "Vintage Low Shelf",
    "Analog High Shelf",
    "Baxandall High Shelf",
    "Vintage High Shelf",
    "Flat Lowpass",
    "Resonant Lowpass",
    "Flat Highpass",
    "Resonant Highpass",
];

pub fn shape_name_for(code: i64) -> Option<&'static str> {
    (0..=12)
        .contains(&code)
        .then(|| SHAPE_NAMES[code as usize])
}

pub fn shape_code_for(v: &Value) -> Result<i64, String> {
    if let Some(i) = v.as_i64() {
        if (0..=12).contains(&i) {
            return Ok(i);
        }
        return Err(format!(
            "shape integer must be 0..12, got {i} (0 Proportional Q, 1 Bell, 4 Baxandall Low Shelf, 7 Baxandall High Shelf, 9 Flat Lowpass, 11 Flat Highpass)"
        ));
    }
    if let Some(n) = v.as_u64() && n <= 12 {
        return Ok(n as i64);
    }
    if let Some(s) = v.as_str() {
        let norm = s
            .trim()
            .to_ascii_lowercase()
            .replace(['_', '-'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if let Ok(num) = norm.parse::<i64>() {
            return shape_code_for(&json!(num));
        }
        for (idx, name) in SHAPE_NAMES.iter().enumerate() {
            if name.to_ascii_lowercase() == norm {
                return Ok(idx as i64);
            }
        }
        let alias = match norm.as_str() {
            "hp" | "high pass" | "highpass" => Some(11),
            "rhp" | "res high pass" | "resonant hp" => Some(12),
            "lp" | "low pass" | "lowpass" => Some(9),
            "rlp" | "res low pass" | "resonant lp" => Some(10),
            "ls" | "low shelf" => Some(4),
            "hs" | "high shelf" => Some(7),
            "bell" | "band" | "peak" => Some(1),
            "bs" | "band shelf" => Some(2),
            "pq" | "proportional q" | "prop q" => Some(0),
            _ => None,
        };
        if let Some(code) = alias {
            return Ok(code);
        }
        return Err(format!(
            "unknown shape '{s}'. Use 0..12 or name (Proportional Q, Bell, Low Shelf, High Shelf, Low Pass, High Pass) or alias (hp, lp, ls, hs, bell)"
        ));
    }
    Err(format!("shape must be integer 0..12 or shape name string, got {v}"))
}

const fn b64_val(b: u8) -> i8 {
    match b {
        b'A'..=b'Z' => (b - b'A') as i8,
        b'a'..=b'z' => (b - b'a') as i8 + 26,
        b'0'..=b'9' => (b - b'0') as i8 + 52,
        b'+' => 62,
        b'/' => 63,
        _ => -1,
    }
}

pub fn encode_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    let mut clean = Vec::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        clean.push(b);
    }
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return Err(format!(
            "base64 length {} is not a multiple of 4",
            clean.len()
        ));
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for (qi, quad) in clean.as_chunks::<4>().0.iter().enumerate() {
        let last_quad = (qi + 1) * 4 == clean.len();
        let pad = quad.iter().filter(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !last_quad) || (pad == 1 && quad[2] == b'=') || (pad == 2 && quad[1] == b'=') {
            return Err(format!("invalid base64 padding in quad {qi}"));
        }
        let a = b64_val(quad[0]);
        let b = b64_val(quad[1]);
        let c = if quad[2] == b'=' { 0 } else { b64_val(quad[2]) };
        let d = if quad[3] == b'=' { 0 } else { b64_val(quad[3]) };
        if a < 0 || b < 0 || c < 0 || d < 0 {
            return Err(format!("invalid base64 character in quad {qi}"));
        }
        let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn is_b64_line(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b64_val(b) >= 0 || b == b'=')
}

#[derive(Debug, Clone)]
struct VstChunkParts {
    lines: Vec<String>,
    first_b64: usize,
    end_b64: usize,
    trailing_newline: bool,
    raw: Vec<u8>,
}

fn extract_vst_parts(chunk: &str) -> Result<VstChunkParts, String> {
    let trailing_newline = chunk.ends_with('\n');
    let mut lines: Vec<String> = chunk.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
    if trailing_newline {
        lines.pop();
    }
    let open_idx = lines
        .iter()
        .position(|l| {
            let t = l.trim_start();
            t.strip_prefix("<VST").is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with(char::is_whitespace)
                    || rest.starts_with('>')
                    || rest.starts_with('"')
            })
        })
        .ok_or_else(|| "FX chunk contains no <VST block opener line".to_string())?;
    let first_b64 = open_idx + 1;
    let mut end_b64 = first_b64;
    while end_b64 < lines.len() {
        let t = lines[end_b64].trim();
        if is_b64_line(t) {
            end_b64 += 1;
        } else {
            break;
        }
    }
    if end_b64 == first_b64 {
        return Err("no base64 lines found directly inside <VST block".into());
    }
    let joined: String = lines[first_b64..end_b64]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join("");
    let raw = decode_base64(&joined)?;
    Ok(VstChunkParts {
        lines,
        first_b64,
        end_b64,
        trailing_newline,
        raw,
    })
}

fn rebuild_chunk(parts: &VstChunkParts, new_raw: &[u8]) -> String {
    let encoded = encode_base64(new_raw);
    let mut out: Vec<String> = Vec::with_capacity(parts.lines.len() + encoded.len() / B64_LINE_WIDTH + 2);
    out.extend(parts.lines[..parts.first_b64].iter().cloned());
    for ch in encoded.as_bytes().chunks(B64_LINE_WIDTH) {
        out.push(String::from_utf8(ch.to_vec()).unwrap_or_default());
    }
    out.extend(parts.lines[parts.end_b64..].iter().cloned());
    let mut s = out.join("\n");
    if parts.trailing_newline {
        s.push('\n');
    }
    s
}

#[derive(Debug, Clone, Copy)]
pub struct IzotopeLayout {
    pub header_off: usize,
    pub pos: usize,
    pub old_zlen: usize,
    pub old_plain_len: usize,
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn write_u32_le(data: &mut [u8], off: usize, v: u32) -> Result<(), String> {
    let dst = data
        .get_mut(off..off + 4)
        .ok_or_else(|| format!("u32 write offset {off} out of bounds"))?;
    dst.copy_from_slice(&v.to_le_bytes());
    Ok(())
}

fn inflate_bounded(zdata: &[u8]) -> Result<(Vec<u8>, usize), String> {
    let mut dec = ZlibDecoder::new(zdata);
    let mut buf = Vec::with_capacity(256 * 1024);
    let mut limited = (&mut dec).take(MAX_INFLATED_BYTES as u64 + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("zlib inflate failed: {e}"))?;
    if buf.len() > MAX_INFLATED_BYTES {
        return Err(format!("inflated DSP State exceeds {} byte cap", MAX_INFLATED_BYTES));
    }
    let consumed = dec.total_in() as usize;
    if consumed == 0 {
        return Err("zlib stream consumed 0 bytes".into());
    }
    Ok((buf, consumed))
}

fn try_layout_at(raw: &[u8], header_off: usize, require_magic: bool) -> Option<(IzotopeLayout, Value)> {
    if require_magic && raw.get(header_off..header_off + 4)? != NEUTRON_MAGIC_BYTES {
        return None;
    }
    let pos = header_off.checked_add(16)?;
    if pos >= raw.len() || raw[pos] != 0x78 {
        return None;
    }
    if pos >= 2 && (u16::from_be_bytes([raw[pos], raw[pos + 1]]) % 31) != 0 {
        return None;
    }
    let plain_len_hdr = read_u32_le(raw, header_off + 12)? as usize;
    let rest_hdr = read_u32_le(raw, header_off + 8)? as usize;
    if plain_len_hdr == 0 || plain_len_hdr > MAX_INFLATED_BYTES || rest_hdr < 4 {
        return None;
    }
    let (plain, zlen) = inflate_bounded(raw.get(pos..)?).ok()?;
    if plain.len() != plain_len_hdr {
        return None;
    }
    if rest_hdr != zlen + 4 {
        return None;
    }
    let doc: Value = serde_json::from_slice(&plain).ok()?;
    doc.get("DSP State")
        .and_then(Value::as_object)
        .is_some()
        .then_some((
            IzotopeLayout {
                header_off,
                pos,
                old_zlen: zlen,
                old_plain_len: plain_len_hdr,
            },
            doc,
        ))
}

pub fn decode_neutron_dsp_raw(raw: &[u8]) -> Result<(IzotopeLayout, Value), String> {
    for m_off in 0..raw.len().saturating_sub(3) {
        if raw[m_off..m_off + 4] == NEUTRON_MAGIC_BYTES
            && let Some(found) = try_layout_at(raw, m_off, true)
        {
            return Ok(found);
        }
    }
    let mut p = 0usize;
    while p + 2 <= raw.len() {
        if raw[p] == 0x78
            && (u16::from_be_bytes([raw[p], raw[p + 1]]) % 31) == 0
            && p >= 16
            && let Some(found) = try_layout_at(raw, p - 16, false)
            && (find_neutron_eq_module_name(&found.1).is_some()
                || find_neutron_comp_module_name(&found.1).is_some())
        {
            return Ok(found);
        }
        p += 1;
    }
    Err("no valid Neutron DSP State (magic 83FB8000 + zlib + DSP State JSON) found inside <VST> chunk".into())
}

fn decode_neutron_strict_parts(chunk: &str) -> Result<(VstChunkParts, IzotopeLayout, Value), String> {
    let parts = extract_vst_parts(chunk)?;
    let (layout, doc) = decode_neutron_dsp_raw(&parts.raw)?;
    if parts.raw.get(layout.header_off..layout.header_off + 4) != Some(&NEUTRON_MAGIC_BYTES) {
        return Err("not a Neutron 5 binary state (iZotope product magic 83 FB 80 00 not at state header)".into());
    }
    Ok((parts, layout, doc))
}

pub fn decode_neutron_chunk(chunk: &str) -> Result<(Value, IzotopeLayout), String> {
    let (_, layout, doc) = decode_neutron_strict_parts(chunk)?;
    Ok((doc, layout))
}

pub fn repack_neutron_raw(
    raw: &[u8],
    layout: &IzotopeLayout,
    doc: &Value,
) -> Result<Vec<u8>, String> {
    let plain_new = serde_json::to_vec(doc).map_err(|e| format!("JSON serialize failed: {e}"))?;
    if plain_new.len() > MAX_INFLATED_BYTES {
        return Err("serialized DSP State JSON too large".into());
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&plain_new)
        .map_err(|e| format!("zlib compress write failed: {e}"))?;
    let new_z = enc
        .finish()
        .map_err(|e| format!("zlib compress finish failed: {e}"))?;
    let new_zlen = new_z.len();
    if new_zlen + 4 > u32::MAX as usize || plain_new.len() > u32::MAX as usize {
        return Err("compressed or plain DSP State exceeds u32 size fields".into());
    }

    let pos = layout.pos;
    let old_zlen = layout.old_zlen;
    let end_old_z = pos
        .checked_add(old_zlen)
        .ok_or_else(|| "zlib span overflow".to_string())?;
    if end_old_z > raw.len() || pos < 16 {
        return Err("layout zlib span out of raw bounds".into());
    }

    let mut out = raw[..pos].to_vec();
    write_u32_le(&mut out, pos - 8, (new_zlen + 4) as u32)?;
    write_u32_le(&mut out, pos - 4, plain_new.len() as u32)?;

    let adjust_span = |off: usize, out: &mut Vec<u8>| -> Result<(), String> {
        if let Some(v) = read_u32_le(raw, off) {
            let delta_base = v as i64 - old_zlen as i64;
            if delta_base.abs() <= 4096 {
                let nv = new_zlen as i64 + delta_base;
                if (0..=u32::MAX as i64).contains(&nv) {
                    write_u32_le(out, off, nv as u32)?;
                }
            }
        }
        Ok(())
    };
    if pos >= 36 {
        adjust_span(pos - 36, &mut out)?;
    }
    if pos >= 24 {
        adjust_span(pos - 24, &mut out)?;
    }
    if pos - 8 != 76
        && let Some(v76) = read_u32_le(raw, 76)
    {
        if v76 as usize == old_zlen {
            write_u32_le(&mut out, 76, new_zlen as u32)?;
        } else if v76 as usize == old_zlen + 4 {
            write_u32_le(&mut out, 76, (new_zlen + 4) as u32)?;
        }
    }

    out.extend_from_slice(&new_z);
    out.extend_from_slice(&raw[end_old_z..]);
    Ok(out)
}

pub fn repack_neutron_chunk(chunk: &str, doc: &Value) -> Result<String, String> {
    let parts = extract_vst_parts(chunk)?;
    let (layout, _) = decode_neutron_dsp_raw(&parts.raw)?;
    let new_raw = repack_neutron_raw(&parts.raw, &layout, doc)?;
    Ok(rebuild_chunk(&parts, &new_raw))
}

fn dsp_elements(doc: &Value) -> Option<&Map<String, Value>> {
    doc.get("DSP State")?
        .get("Value")?
        .get("DSP Elements")?
        .get("Value")?
        .as_object()
}

fn dsp_elements_mut(doc: &mut Value) -> Option<&mut Map<String, Value>> {
    doc.get_mut("DSP State")?
        .get_mut("Value")?
        .get_mut("DSP Elements")?
        .get_mut("Value")?
        .as_object_mut()
}

fn module_params<'a>(doc: &'a Value, module: &str) -> Option<&'a Map<String, Value>> {
    dsp_elements(doc)?.get(module)?.get("Value")?.as_object()
}

fn module_params_mut<'a>(doc: &'a mut Value, module: &str) -> Option<&'a mut Map<String, Value>> {
    dsp_elements_mut(doc)?.get_mut(module)?.get_mut("Value")?.as_object_mut()
}

fn module_has_band_keys(params: &Map<String, Value>) -> bool {
    params.keys().any(|k| {
        k.strip_prefix("Band ")
            .and_then(|r| r.split_once(' '))
            .is_some_and(|(num, field)| {
                !num.is_empty()
                    && num.bytes().all(|b| b.is_ascii_digit())
                    && matches!(field, "Enable" | "Frequency" | "Gain")
            })
    })
}

pub fn find_neutron_eq_module_name(doc: &Value) -> Option<String> {
    let elems = dsp_elements(doc)?;
    for cand in ["Dynamic EQ", "Hybrid Dynamic EQ", "Equalizer"] {
        if let Some(params) = module_params(doc, cand)
            && module_has_band_keys(params)
        {
            return Some(cand.to_string());
        }
    }
    elems.iter().find_map(|(k, _)| {
        module_params(doc, k).and_then(|p| {
            (module_has_band_keys(p) && p.contains_key("Band 1 Shape"))
                .then(|| k.clone())
        })
    })
}

pub fn find_neutron_comp_module_name(doc: &Value) -> Option<String> {
    for cand in ["Dynamics 0", "Dynamics"] {
        if let Some(params) = module_params(doc, cand)
            && params.contains_key("Band 0 Comp Threshold")
        {
            return Some(cand.to_string());
        }
    }
    let elems = dsp_elements(doc)?;
    elems.iter().find_map(|(k, _)| {
        module_params(doc, k)
            .is_some_and(|p| p.contains_key("Band 0 Comp Threshold"))
            .then(|| k.clone())
    })
}

fn is_neutron_chunk_with_doc(doc: &Value) -> bool {
    find_neutron_eq_module_name(doc).is_some() || find_neutron_comp_module_name(doc).is_some()
}

pub fn is_neutron_eq_chunk(chunk: &str) -> bool {
    let Ok((_, _, doc)) = decode_neutron_strict_parts(chunk) else {
        return false;
    };
    find_neutron_eq_module_name(&doc).is_some()
}

pub fn is_neutron_comp_chunk(chunk: &str) -> bool {
    let Ok((_, _, doc)) = decode_neutron_strict_parts(chunk) else {
        return false;
    };
    is_neutron_chunk_with_doc(&doc) && find_neutron_comp_module_name(&doc).is_some()
}

fn leaf_value<'a>(params: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    params.get(key)?.get("Value")
}

fn get_num(params: &Map<String, Value>, key: &str) -> Option<f64> {
    leaf_value(params, key).and_then(Value::as_f64)
}

fn get_bool(params: &Map<String, Value>, key: &str) -> Option<bool> {
    leaf_value(params, key).and_then(Value::as_bool)
}

fn get_int(params: &Map<String, Value>, key: &str) -> Option<i64> {
    let v = leaf_value(params, key)?;
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f.round() as i64))
}

fn band_numbers_sorted(params: &Map<String, Value>) -> Vec<u64> {
    let mut set = BTreeSet::new();
    for k in params.keys() {
        if let Some(rest) = k.strip_prefix("Band ")
            && let Some((num, field)) = rest.split_once(' ')
            && matches!(field, "Enable" | "Frequency" | "Gain")
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = num.parse::<u64>()
            && n >= 1
        {
            set.insert(n);
        }
    }
    set.into_iter().collect()
}

fn read_eq_bands_from_module(params: &Map<String, Value>) -> Vec<Value> {
    let nums = band_numbers_sorted(params);
    nums.iter()
        .enumerate()
        .map(|(idx, n)| {
            let prefix = format!("Band {n}");
            let shape = get_int(params, &format!("{prefix} Shape")).unwrap_or(0);
            let mut row = json!({
                "band": idx,
                "band_index": idx,
                "neutron_band": n,
                "enabled": get_bool(params, &format!("{prefix} Enable")).unwrap_or(false),
                "freq_hz": get_num(params, &format!("{prefix} Frequency")).unwrap_or(0.0),
                "gain_db": get_num(params, &format!("{prefix} Gain")).unwrap_or(0.0),
                "q": get_num(params, &format!("{prefix} Q")).unwrap_or(0.0),
                "shape": shape,
                "shape_name": shape_name_for(shape).unwrap_or("Unknown"),
            });
            if let Some(v) = get_bool(params, &format!("{prefix} Visible")) {
                row["visible"] = json!(v);
            }
            if let Some(v) = get_bool(params, &format!("{prefix} is static (dynamics off)")) {
                row["is_static"] = json!(v);
            }
            row
        })
        .collect()
}

pub fn read_neutron_eq_chunk(chunk: &str) -> Result<Value, String> {
    let (doc, _) = decode_neutron_chunk(chunk)?;
    let module = find_neutron_eq_module_name(&doc)
        .ok_or_else(|| "Neutron DSP State has no Equalizer/Dynamic EQ module with Band N keys".to_string())?;
    let params = module_params(&doc, &module).expect("module resolved above");
    let bands = read_eq_bands_from_module(params);
    let count = bands.len();
    let mut globals = Map::new();
    if let Some(g) = module_param_value(&doc, "Output Gain", "Gain") {
        globals.insert("output_gain_db".into(), g.clone());
    }
    if let Some(g) = module_param_value(&doc, "Input Gain", "Gain") {
        globals.insert("input_gain_db".into(), g.clone());
    }
    if let Some(g) = module_param_value(&doc, "Global", "Global Auto Gain") {
        globals.insert("global_auto_gain".into(), g.clone());
    }
    Ok(json!({
        "plugin_kind": "neutron_5_eq",
        "engine_kind": "rust_neutron_dsp",
        "module_name": module,
        "band_count": count,
        "bands": bands,
        "states": bands,
        "globals": Value::Object(globals),
        "note": "0-based band/band_index maps to Neutron 1-based 'Band {neutron_band}' DSP State keys (neutron_band field shows 1-based N). Read from DSP State JSON via fx_get_chunk, never cached VST getters.",
    }))
}

fn module_param_value<'a>(doc: &'a Value, module: &str, key: &str) -> Option<&'a Value> {
    module_params(doc, module)?.get(key)?.get("Value")
}

fn set_typed_leaf_value(params: &mut Map<String, Value>, key: &str, new_val: Value) -> Result<Value, String> {
    let leaf = params
        .get_mut(key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("parameter '{key}' not found or not a typed {{Type,Value}} leaf in module"))?;
    let ty = leaf.get("Type").and_then(Value::as_str).unwrap_or("").to_string();
    let coerced = match ty.as_str() {
        "Bool" | "Boolean" => {
            if let Some(b) = new_val.as_bool() {
                json!(b)
            } else if let Some(n) = new_val.as_i64() {
                if n == 0 || n == 1 {
                    json!(n == 1)
                } else {
                    return Err(format!("value {n} invalid for Bool parameter '{key}'"));
                }
            } else {
                return Err(format!("expected boolean for Bool parameter '{key}', got {new_val}"));
            }
        }
        "Float" | "Double" | "Number" => {
            let f = new_val
                .as_f64()
                .ok_or_else(|| format!("expected number for {ty} parameter '{key}', got {new_val}"))?;
            if !f.is_finite() {
                return Err(format!("non-finite number for parameter '{key}'"));
            }
            json!(f)
        }
        "Int" | "UInt" | "Integer" | "Int32" | "UInt32" | "Long" => {
            if let Some(i) = new_val.as_i64() {
                json!(i)
            } else if let Some(f) = new_val.as_f64() {
                if !f.is_finite() {
                    return Err(format!("non-finite number for integer parameter '{key}'"));
                }
                json!(f.round() as i64)
            } else {
                return Err(format!("expected integer for {ty} parameter '{key}', got {new_val}"));
            }
        }
        _ => match leaf.get("Value") {
            Some(Value::Bool(_)) => json!(new_val
                .as_bool()
                .ok_or_else(|| format!("expected boolean for '{key}'"))?),
            Some(Value::Number(_)) => {
                if new_val.as_f64().is_none_or(|f| !f.is_finite()) {
                    return Err(format!("expected finite number for '{key}'"));
                }
                new_val.clone()
            }
            _ => new_val.clone(),
        },
    };
    let old = leaf.get("Value").cloned().unwrap_or(Value::Null);
    leaf.insert("Value".to_string(), coerced);
    Ok(old)
}

fn values_equal_eps(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => match (na.as_f64(), nb.as_f64()) {
            (Some(fa), Some(fb)) => (fa - fb).abs() <= NUM_EPSILON,
            _ => na == nb,
        },
        _ => a == b,
    }
}

#[derive(Debug, Clone, Default)]
pub struct EqBandPatch {
    pub band_index: i64,
    pub enabled: Option<bool>,
    pub freq_hz: Option<f64>,
    pub gain_db: Option<f64>,
    pub q: Option<f64>,
    pub shape: Option<i64>,
}

impl EqBandPatch {
    pub fn field_count(&self) -> usize {
        [
            self.enabled.is_some(),
            self.freq_hz.is_some(),
            self.gain_db.is_some(),
            self.q.is_some(),
            self.shape.is_some(),
        ]
        .into_iter()
        .filter(|b| *b)
        .count()
    }
}

pub fn parse_eq_band_patch(v: &Value, default_band_index: Option<i64>) -> Result<EqBandPatch, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| format!("band patch must be an object, got {v}"))?;
    let band_from = |k: &str| obj.get(k).and_then(Value::as_i64);
    let b_band = band_from("band");
    let b_idx = band_from("band_index");
    if b_band.is_some() && b_idx.is_some() && b_band != b_idx {
        return Err("band and band_index disagree in band patch".into());
    }
    let nb = obj.get("neutron_band").and_then(Value::as_i64);
    let explicit = b_band.or(b_idx);
    if let Some(nb_val) = nb {
        if nb_val < 1 {
            return Err("neutron_band must be >= 1 (1-based Neutron band number)".into());
        }
        let zero_based = nb_val - 1;
        if explicit.is_some_and(|b| b != zero_based) {
            return Err(format!(
                "neutron_band {nb_val} implies 0-based band_index {}, conflicting with band {explicit:?}",
                zero_based
            ));
        }
    }
    let band_index = explicit
        .or(nb.map(|n| n - 1))
        .or(default_band_index)
        .ok_or_else(|| "band patch requires band or band_index (0-based) or neutron_band (1-based)".to_string())?;
    if band_index < 0 {
        return Err(format!("band_index must be >= 0 (0-based), got {band_index}"));
    }

    let enabled = match obj.get("enabled") {
        Some(Value::Null) | None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(other) => return Err(format!("enabled must be a boolean, got {other}")),
    };
    let num_field = |k: &str| -> Result<Option<f64>, String> {
        match obj.get(k) {
            Some(Value::Null) | None => Ok(None),
            Some(val) => {
                let f = val
                    .as_f64()
                    .ok_or_else(|| format!("{k} must be a number, got {val}"))?;
                if !f.is_finite() {
                    return Err(format!("{k} must be finite"));
                }
                Ok(Some(f))
            }
        }
    };
    let freq_hz = num_field("freq_hz")?;
    if freq_hz.is_some_and(|f| f <= 0.0) {
        return Err("freq_hz must be > 0 Hz".into());
    }
    let gain_db = num_field("gain_db")?;
    let q = num_field("q")?;
    if q.is_some_and(|v| v <= 0.0) {
        return Err("q must be > 0".into());
    }
    let shape = match obj.get("shape").or_else(|| obj.get("band_type")) {
        Some(Value::Null) | None => None,
        Some(sv) => Some(shape_code_for(sv)?),
    };

    Ok(EqBandPatch {
        band_index,
        enabled,
        freq_hz,
        gain_db,
        q,
        shape,
    })
}

#[derive(Debug, Clone, Default)]
pub struct NeutronEqEdit {
    pub patches: Vec<EqBandPatch>,
    pub reset_others: bool,
    pub output_gain_db: Option<f64>,
    pub input_gain_db: Option<f64>,
    pub global_auto_gain: Option<Value>,
    pub extra_fields: Option<Map<String, Value>>,
}

#[derive(Debug)]
pub struct ChunkEditOutcome {
    pub new_chunk: String,
    pub before_doc: Value,
    pub before_bands: Value,
    pub after_bands: Value,
    pub diff: Vec<Value>,
    pub requested_fields: usize,
    pub expected: Vec<(Vec<String>, Value)>,
    pub allowed_paths: HashSet<Vec<String>>,
    pub module_name: String,
}

fn leaf_path_in_module(module: &str, key: &str) -> Vec<String> {
    [
        "DSP State",
        "Value",
        "DSP Elements",
        "Value",
        module,
        "Value",
        key,
        "Value",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn get_by_path<'a>(mut v: &'a Value, path: &[String]) -> Option<&'a Value> {
    for seg in path {
        v = v.get(seg.as_str())?;
    }
    Some(v)
}

pub fn edit_neutron_eq_chunk(
    chunk: &str,
    edit: &NeutronEqEdit,
    dry_run: bool,
) -> Result<ChunkEditOutcome, String> {
    if edit.patches.is_empty()
        && !edit.reset_others
        && edit.output_gain_db.is_none()
        && edit.input_gain_db.is_none()
        && edit.global_auto_gain.is_none()
        && edit.extra_fields.as_ref().is_none_or(Map::is_empty)
    {
        return Err("no fields to change: provide band/band_index with enabled/freq_hz/gain_db/q/shape, bands[] batch, output_gain_db/input_gain_db/global_auto_gain, reset_others=true or extra_fields".into());
    }

    let (parts, layout, before_doc) = decode_neutron_strict_parts(chunk)?;
    let module_name = find_neutron_eq_module_name(&before_doc)
        .ok_or_else(|| "chunk is Neutron DSP but has no Dynamic EQ / Equalizer band module".to_string())?;
    let before_params = module_params(&before_doc, &module_name).expect("module name resolved");
    let band_nums = band_numbers_sorted(before_params);
    let before_bands = read_eq_bands_from_module(before_params);
    let n_bands = band_nums.len();

    let mut seen_band_idx = HashSet::new();
    for p in &edit.patches {
        if p.band_index < 0 || (p.band_index as usize) >= n_bands {
            return Err(format!(
                "band_index {} out of range: Neutron EQ has {} band slots (0..{})",
                p.band_index,
                n_bands,
                n_bands.saturating_sub(1)
            ));
        }
        if p.field_count() == 0 {
            return Err(format!("band patch for band_index {} has no fields to change (give enabled, freq_hz, gain_db, q or shape)", p.band_index));
        }
        if !seen_band_idx.insert(p.band_index) {
            return Err(format!(
                "duplicate band_index {} in patches — merge patches for the same band into one entry",
                p.band_index
            ));
        }
    }
    for f in [edit.output_gain_db, edit.input_gain_db].into_iter().flatten() {
        if !f.is_finite() {
            return Err("gain override must be finite".into());
        }
    }

    let mut doc = before_doc.clone();
    let mut diff: Vec<Value> = Vec::new();
    let mut requested_fields = 0usize;
    let mut expected: Vec<(Vec<String>, Value)> = Vec::new();
    let mut allowed_paths: HashSet<Vec<String>> = HashSet::new();

    {
        let mv = module_params_mut(&mut doc, &module_name).expect("module exists in cloned doc");
        for p in &edit.patches {
            let n = band_nums[p.band_index as usize];
            let mut apply_one = |field: &str, json_key: String, val: Value| -> Result<(), String> {
                let old = set_typed_leaf_value(mv, &json_key, val.clone())?;
                let new_actual = mv
                    .get(&json_key)
                    .and_then(|l| l.get("Value"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let path = leaf_path_in_module(&module_name, &json_key);
                expected.push((path.clone(), new_actual.clone()));
                allowed_paths.insert(path);
                diff.push(json!({
                    "band": p.band_index,
                    "band_index": p.band_index,
                    "neutron_band": n,
                    "field": field,
                    "key": json_key,
                    "before": old,
                    "after": new_actual,
                }));
                Ok(())
            };
            if let Some(b) = p.enabled {
                apply_one("enabled", format!("Band {n} Enable"), json!(b))?;
                requested_fields += 1;
            }
            if let Some(f) = p.freq_hz {
                apply_one("freq_hz", format!("Band {n} Frequency"), json!(f))?;
                requested_fields += 1;
            }
            if let Some(g) = p.gain_db {
                apply_one("gain_db", format!("Band {n} Gain"), json!(g))?;
                requested_fields += 1;
            }
            if let Some(q) = p.q {
                apply_one("q", format!("Band {n} Q"), json!(q))?;
                requested_fields += 1;
            }
            if let Some(s) = p.shape {
                apply_one("shape", format!("Band {n} Shape"), json!(s))?;
                requested_fields += 1;
            }
            if mv.contains_key(&format!("Band {n} Visible")) {
                allowed_paths.insert(leaf_path_in_module(&module_name, &format!("Band {n} Visible")));
            }
        }

        if edit.reset_others {
            let listed: HashSet<i64> = edit.patches.iter().map(|p| p.band_index).collect();
            for (idx, n) in band_nums.iter().enumerate() {
                if listed.contains(&(idx as i64)) {
                    continue;
                }
                let key = format!("Band {n} Enable");
                if mv.contains_key(&key) {
                    let old = set_typed_leaf_value(mv, &key, json!(false))?;
                    let new_actual = json!(false);
                    let path = leaf_path_in_module(&module_name, &key);
                    expected.push((path.clone(), new_actual.clone()));
                    allowed_paths.insert(path);
                    diff.push(json!({
                        "band": idx,
                        "band_index": idx,
                        "neutron_band": n,
                        "field": "enabled",
                        "reason": "reset_others",
                        "key": key,
                        "before": old,
                        "after": new_actual,
                    }));
                    requested_fields += 1;
                }
            }
        }
    }

    let apply_module_param = |doc: &mut Value, mod_name: &str, param_key: &str, val: Value, field_label: &str, diff: &mut Vec<Value>, expected: &mut Vec<(Vec<String>, Value)>, allowed: &mut HashSet<Vec<String>>| -> Result<(), String> {
        let mp = module_params_mut(doc, mod_name).ok_or_else(|| {
            format!("DSP Elements has no module '{mod_name}' for {field_label}")
        })?;
        if !mp.contains_key(param_key) {
            return Err(format!("module '{mod_name}' has no parameter key '{param_key}' for {field_label}"));
        }
        let old = set_typed_leaf_value(mp, param_key, val)?;
        let new_actual = mp.get(param_key).and_then(|l| l.get("Value")).cloned().unwrap_or(Value::Null);
        let path = leaf_path_in_module(mod_name, param_key);
        expected.push((path.clone(), new_actual.clone()));
        allowed.insert(path);
        diff.push(json!({
            "field": field_label,
            "key": format!("{mod_name}/{param_key}"),
            "before": old,
            "after": new_actual,
        }));
        Ok(())
    };

    if let Some(g) = edit.output_gain_db {
        apply_module_param(&mut doc, "Output Gain", "Gain", json!(g), "output_gain_db", &mut diff, &mut expected, &mut allowed_paths)?;
        requested_fields += 1;
    }
    if let Some(g) = edit.input_gain_db {
        apply_module_param(&mut doc, "Input Gain", "Gain", json!(g), "input_gain_db", &mut diff, &mut expected, &mut allowed_paths)?;
        requested_fields += 1;
    }
    if let Some(ag) = &edit.global_auto_gain {
        apply_module_param(&mut doc, "Global", "Global Auto Gain", ag.clone(), "global_auto_gain", &mut diff, &mut expected, &mut allowed_paths)?;
        requested_fields += 1;
    }

    if let Some(extra) = &edit.extra_fields
        && !extra.is_empty()
    {
        let mv = module_params_mut(&mut doc, &module_name).expect("module exists");
        for (k, v) in extra {
            if v.is_object() || v.is_array() || v.is_null() {
                return Err(format!("extra_fields['{k}'] must be a scalar boolean or number value (typed Value leaf content), got {v}"));
            }
            let old = set_typed_leaf_value(mv, k, v.clone()).map_err(|e| {
                format!("extra_fields '{k}' rejected: {e}. Only exact existing keys of module '{module_name}' Value map can be set")
            })?;
            let new_actual = mv.get(k).and_then(|l| l.get("Value")).cloned().unwrap_or(Value::Null);
            let path = leaf_path_in_module(&module_name, k);
            expected.push((path.clone(), new_actual.clone()));
            allowed_paths.insert(path);
            diff.push(json!({
                "field": k,
                "key": k,
                "extra_field": true,
                "before": old,
                "after": new_actual,
            }));
            requested_fields += 1;
        }
    }

    let after_bands = read_eq_bands_from_module(module_params(&doc, &module_name).expect("module exists"));
    let new_chunk = if dry_run {
        chunk.to_string()
    } else {
        let new_raw = repack_neutron_raw(&parts.raw, &layout, &doc)?;
        rebuild_chunk(&parts, &new_raw)
    };

    Ok(ChunkEditOutcome {
        new_chunk,
        before_doc,
        before_bands: Value::Array(before_bands),
        after_bands: Value::Array(after_bands),
        diff,
        requested_fields,
        expected,
        allowed_paths,
        module_name,
    })
}

pub fn verify_neutron_edit(
    before_doc: &Value,
    after_chunk: &str,
    expected: &[(Vec<String>, Value)],
    allowed_paths: &HashSet<Vec<String>>,
) -> Result<(), String> {
    let (_, _, after_doc) = decode_neutron_strict_parts(after_chunk)
        .map_err(|e| format!("readback chunk failed Neutron DSP decode: {e}"))?;

    let mut problems: Vec<String> = Vec::new();
    for (path, want) in expected {
        match get_by_path(&after_doc, path) {
            Some(got) if values_equal_eps(got, want) => {}
            Some(got) => problems.push(format!(
                "expected value at {} mismatch: got {got}, wanted {want}",
                path.join(".")
            )),
            None => problems.push(format!("expected path {} missing after write", path.join("."))),
        }
        if problems.len() >= 20 {
            return Err(problems.join("; "));
        }
    }

    let b_root = before_doc.get("DSP State").and_then(|d| d.get("Value"));
    let a_root = after_doc.get("DSP State").and_then(|d| d.get("Value"));
    match (b_root, a_root) {
        (Some(b), Some(a)) => {
            let mut base = vec!["DSP State".to_string(), "Value".to_string()];
            collect_unexpected_diffs(b, a, &mut base, allowed_paths, &mut problems);
        }
        _ => problems.push("DSP State.Value missing in before or after document".into()),
    }
    if !problems.is_empty() {
        return Err(format!(
            "Neutron merge verification failed ({} problem(s)): {}",
            problems.len(),
            problems.into_iter().take(20).collect::<Vec<_>>().join("; ")
        ));
    }
    Ok(())
}

fn collect_unexpected_diffs(
    b: &Value,
    a: &Value,
    path: &mut Vec<String>,
    allowed: &HashSet<Vec<String>>,
    out: &mut Vec<String>,
) {
    if out.len() >= 30 {
        return;
    }
    match (b, a) {
        (Value::Object(bm), Value::Object(am)) => {
            for (k, bv) in bm {
                if out.len() >= 30 {
                    return;
                }
                path.push(k.clone());
                if !allowed.contains(path) {
                    match am.get(k) {
                        Some(av) => collect_unexpected_diffs(bv, av, path, allowed, out),
                        None => out.push(format!("key {} disappeared in readback", path.join("."))),
                    }
                }
                path.pop();
            }
            for k in am.keys() {
                if !bm.contains_key(k) {
                    path.push(k.clone());
                    if !allowed.contains(path) {
                        out.push(format!("unexpected new key {} in readback", path.join(".")));
                    }
                    path.pop();
                }
            }
        }
        (Value::Array(ba), Value::Array(aa)) => {
            if ba.len() != aa.len() {
                if !allowed.contains(path) {
                    out.push(format!("array length changed at {}: {} -> {}", path.join("."), ba.len(), aa.len()));
                }
                return;
            }
            for (i, bv) in ba.iter().enumerate() {
                path.push(i.to_string());
                if !allowed.contains(path) {
                    collect_unexpected_diffs(bv, &aa[i], path, allowed, out);
                }
                path.pop();
            }
        }
        _ => {
            if !values_equal_eps(b, a) && !allowed.contains(path) {
                out.push(format!("unrequested change at {}: before={b}, after={a}", path.join(".")));
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NeutronCompEdit {
    pub comp_band: i64,
    pub threshold_db: Option<f64>,
    pub ratio: Option<f64>,
    pub attack_ms: Option<f64>,
    pub release_ms: Option<f64>,
    pub soft_knee: Option<f64>,
    pub makeup_db: Option<f64>,
    pub extra_fields: Option<Map<String, Value>>,
}

pub fn read_neutron_comp_chunk(chunk: &str, comp_band: i64) -> Result<Value, String> {
    let (doc, _) = decode_neutron_chunk(chunk)?;
    if comp_band < 0 {
        return Err("comp_band must be >= 0".into());
    }
    let module = find_neutron_comp_module_name(&doc)
        .ok_or_else(|| "chunk is not a Neutron Compressor DSP State (no 'Band 0 Comp Threshold' in Dynamics module)".to_string())?;
    let params = module_params(&doc, &module).expect("module resolved");
    let mut values = Map::new();
    for (k, v) in params {
        if let Some(val) = v.get("Value")
            && !val.is_object()
            && !val.is_array()
        {
            values.insert(k.clone(), val.clone());
        }
    }
    let prefix = format!("Band {comp_band} Comp");
    let pickup = |suffix: &str| -> Value {
        leaf_value(params, &format!("{prefix} {suffix}"))
            .cloned()
            .unwrap_or(Value::Null)
    };
    Ok(json!({
        "plugin_kind": "neutron_5_comp",
        "engine_kind": "rust_neutron_dsp",
        "module_name": module,
        "comp_band": comp_band,
        "threshold_db": pickup("Threshold"),
        "ratio": pickup("Ratio"),
        "attack_ms": pickup("Attack"),
        "release_ms": pickup("Release"),
        "soft_knee": pickup("Soft Knee"),
        "makeup_db": leaf_value(params, "Global Gain").cloned().unwrap_or(Value::Null),
        "values": Value::Object(values),
        "note": "Reads Neutron Compressor scalar DSP State values from fx_get_chunk JSON (never cached VST getters). Global Gain is makeup gain.",
    }))
}

pub fn edit_neutron_comp_chunk(
    chunk: &str,
    edit: &NeutronCompEdit,
    dry_run: bool,
) -> Result<ChunkEditOutcome, String> {
    if edit.comp_band < 0 {
        return Err("comp_band must be >= 0".into());
    }
    let prefix = format!("Band {} Comp", edit.comp_band);
    let mut named: Vec<(&str, Option<f64>, String)> = vec![
        ("threshold_db", edit.threshold_db, format!("{prefix} Threshold")),
        ("ratio", edit.ratio, format!("{prefix} Ratio")),
        ("attack_ms", edit.attack_ms, format!("{prefix} Attack")),
        ("release_ms", edit.release_ms, format!("{prefix} Release")),
        ("soft_knee", edit.soft_knee, format!("{prefix} Soft Knee")),
        ("makeup_db", edit.makeup_db, "Global Gain".to_string()),
    ];
    for (label, val, _) in &named {
        if let Some(f) = val
            && !f.is_finite()
        {
            return Err(format!("{label} must be finite"));
        }
    }
    if edit.ratio.is_some_and(|r| r <= 0.0) {
        return Err("ratio must be > 0".into());
    }
    if edit.attack_ms.is_some_and(|a| a <= 0.0) || edit.release_ms.is_some_and(|r| r <= 0.0) {
        return Err("attack_ms and release_ms must be > 0".into());
    }

    let has_any = named.iter().any(|(_, v, _)| v.is_some())
        || edit.extra_fields.as_ref().is_some_and(|m| !m.is_empty());
    if !has_any && !dry_run {
        return Err("no compressor fields provided: pass threshold_db, ratio, attack_ms, release_ms, soft_knee, makeup_db or extra_fields (or dry_run: true to preview current values)".into());
    }

    let (parts, layout, before_doc) = decode_neutron_strict_parts(chunk)?;
    let module_name = find_neutron_comp_module_name(&before_doc)
        .ok_or_else(|| "chunk is not a Neutron Compressor DSP State (missing 'Band 0 Comp Threshold')".to_string())?;
    let before_comp = read_neutron_comp_chunk(chunk, edit.comp_band)?;

    let mut doc = before_doc.clone();
    let mut diff: Vec<Value> = Vec::new();
    let mut requested_fields = 0usize;
    let mut expected: Vec<(Vec<String>, Value)> = Vec::new();
    let mut allowed_paths: HashSet<Vec<String>> = HashSet::new();

    {
        let mv = module_params_mut(&mut doc, &module_name).expect("module in cloned doc");
        for (label, val, key) in named.drain(..) {
            let Some(v) = val else { continue };
            if !mv.contains_key(&key) {
                let candidates: Vec<String> = mv
                    .keys()
                    .filter(|k| k.to_ascii_lowercase().contains("comp") || *k == "Global Gain")
                    .take(30)
                    .cloned()
                    .collect();
                return Err(format!(
                    "compressor module '{module_name}' does not contain key '{key}' (for {label}); available keys include: {candidates:?}. Pass exact key via extra_fields."
                ));
            }
            let old = set_typed_leaf_value(mv, &key, json!(v))?;
            let new_actual = mv.get(&key).and_then(|l| l.get("Value")).cloned().unwrap_or(Value::Null);
            let path = leaf_path_in_module(&module_name, &key);
            expected.push((path.clone(), new_actual.clone()));
            allowed_paths.insert(path);
            diff.push(json!({
                "field": label,
                "key": key,
                "comp_band": edit.comp_band,
                "before": old,
                "after": new_actual,
            }));
            requested_fields += 1;
        }
        if let Some(extra) = &edit.extra_fields {
            for (k, v) in extra {
                if v.is_object() || v.is_array() || v.is_null() {
                    return Err(format!("extra_fields['{k}'] must be a scalar boolean or number, got {v}"));
                }
                let old = set_typed_leaf_value(mv, k, v.clone()).map_err(|e| format!("extra_fields '{k}' rejected: {e}"))?;
                let new_actual = mv.get(k).and_then(|l| l.get("Value")).cloned().unwrap_or(Value::Null);
                let path = leaf_path_in_module(&module_name, k);
                expected.push((path.clone(), new_actual.clone()));
                allowed_paths.insert(path);
                diff.push(json!({
                    "field": k,
                    "key": k,
                    "extra_field": true,
                    "before": old,
                    "after": new_actual,
                }));
                requested_fields += 1;
            }
        }
    }

    let new_chunk = if dry_run {
        chunk.to_string()
    } else {
        let new_raw = repack_neutron_raw(&parts.raw, &layout, &doc)?;
        rebuild_chunk(&parts, &new_raw)
    };
    let after_params = module_params(&doc, &module_name).expect("module exists");
    let mut values = Map::new();
    for (k, v) in after_params {
        if let Some(val) = v.get("Value")
            && !val.is_object()
            && !val.is_array()
        {
            values.insert(k.clone(), val.clone());
        }
    }
    let after_bands = json!({
        "module_name": module_name,
        "values": Value::Object(values),
    });

    Ok(ChunkEditOutcome {
        new_chunk,
        before_doc,
        before_bands: before_comp,
        after_bands,
        diff,
        requested_fields,
        expected,
        allowed_paths,
        module_name,
    })
}

#[cfg(test)]
pub(crate) mod test_fixtures {
    pub(crate) fn synth_eq_chunk() -> String {
        let mut doc = super::tests::sample_dsp_doc_pub();
        if let Some(elems) = super::dsp_elements_mut(&mut doc) {
            elems.remove("Dynamics 0");
        }
        super::tests::make_vst_chunk_pub(&doc, super::NEUTRON_MAGIC_BYTES)
    }

    pub(crate) fn synth_comp_chunk() -> String {
        let mut doc = super::tests::sample_dsp_doc_pub();
        if let Some(elems) = super::dsp_elements_mut(&mut doc) {
            elems.remove("Dynamic EQ");
            elems.remove("Hybrid Dynamic EQ");
            elems.remove("Equalizer");
        }
        super::tests::make_vst_chunk_pub(&doc, super::NEUTRON_MAGIC_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(ty: &str, val: Value) -> Value {
        json!({"Type": ty, "Value": val})
    }

    pub(crate) fn sample_dsp_doc_pub() -> Value { sample_dsp_doc() }

    fn sample_dsp_doc() -> Value {
        let mut dyn_eq = Map::new();
        let init = [
            (1u32, false, 20.0, 0.0, 0.7, 1i64),
            (2, false, 120.0, -2.0, 0.9, 1),
            (3, true, 1000.0, 1.0, 1.0, 1),
            (4, true, 4000.0, -0.5, 1.4, 0),
            (5, false, 12000.0, 0.0, 0.8, 7),
        ];
        for (n, en, f, g, q, sh) in init {
            let p = format!("Band {n}");
            dyn_eq.insert(format!("{p} Enable"), typed("Bool", json!(en)));
            dyn_eq.insert(format!("{p} Visible"), typed("Bool", json!(true)));
            dyn_eq.insert(format!("{p} Shape"), typed("UInt", json!(sh)));
            dyn_eq.insert(format!("{p} Frequency"), typed("Float", json!(f)));
            dyn_eq.insert(format!("{p} Gain"), typed("Float", json!(g)));
            dyn_eq.insert(format!("{p} Q"), typed("Float", json!(q)));
            dyn_eq.insert(format!("{p} is static (dynamics off)"), typed("Bool", json!(false)));
        }
        dyn_eq.insert("Aux: Band 1 Gain".into(), typed("Float", json!(99.0)));
        dyn_eq.insert("Band 1 Dyn Threshold".into(), typed("Float", json!(-12.0)));

        json!({
            "Context State": {"window": 1},
            "Major Version": 5,
            "Minor Version": 0,
            "DSP State": {
                "Value": {
                    "DSP Elements": {
                        "Value": {
                            "Dynamic EQ": {"Type": "Element", "Value": dyn_eq},
                            "Dynamics 0": {"Type": "Element", "Value": {
                                "Band 0 Comp Threshold": typed("Float", json!(-18.0)),
                                "Band 0 Comp Ratio": typed("Float", json!(4.0)),
                                "Band 0 Comp Attack": typed("Float", json!(10.0)),
                                "Band 0 Comp Release": typed("Float", json!(80.0)),
                                "Band 0 Comp Soft Knee": typed("Float", json!(6.0)),
                                "Global Gain": typed("Float", json!(1.5)),
                                "Comp Mode": typed("UInt", json!(2)),
                            }},
                            "Output Gain": {"Value": {"Gain": typed("Float", json!(3.25))}},
                            "Input Gain": {"Value": {"Gain": typed("Float", json!(-1.5))}},
                            "Global": {"Value": {"Global Auto Gain": typed("Bool", json!(false))}},
                            "Exciter": {"Value": {"Amount": typed("Float", json!(7.5))}},
                        }
                    }
                }
            }
        })
    }

    pub(crate) fn make_vst_chunk_pub(doc: &Value, magic: [u8; 4]) -> String { make_vst_chunk(doc, magic) }

    fn make_vst_chunk(doc: &Value, magic: [u8; 4]) -> String {
        let plain = serde_json::to_vec_pretty(doc).unwrap();
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(9));
        enc.write_all(&plain).unwrap();
        let z = enc.finish().unwrap();
        let zlen = z.len();
        let plain_len = plain.len();
        let pos = 84usize;
        let mut raw = Vec::with_capacity(pos + zlen + 8);
        for i in 0..pos {
            raw.push(((i * 37 + 11) % 251) as u8);
        }
        // deterministic prefix fields mirroring real REAPER VST wrapper + iZotope 16B header
        let set = |raw: &mut Vec<u8>, off: usize, v: u32| {
            raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        set(&mut raw, 48, (zlen + 32) as u32);
        set(&mut raw, 52, 1);
        set(&mut raw, 56, 65535);
        set(&mut raw, 60, (zlen + 16) as u32);
        set(&mut raw, 64, 1);
        raw[68..72].copy_from_slice(&magic);
        set(&mut raw, 72, 1);
        set(&mut raw, 76, (zlen + 4) as u32);
        set(&mut raw, 80, plain_len as u32);
        raw.extend_from_slice(&z);
        raw.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04]);

        let b64 = encode_base64(&raw);
        let mut lines = vec![
            "    BYPASS 0 0 0".to_string(),
            "      <VST \"VST3: Neutron 5 Equalizer (iZotope)\" \"Neutron 5 Equalizer.vst3\" 0 \"\" 123{GUID}=".to_string(),
        ];
        for ch in b64.as_bytes().chunks(80) {
            lines.push(format!("        {}", String::from_utf8(ch.to_vec()).unwrap()));
        }
        lines.push("        <PARMENV 1 2".to_string());
        lines.push("          dGVzdA==".to_string());
        lines.push("        >".to_string());
        lines.push("      >".to_string());
        lines.push("      FXID {ABCDEF12-3456-7890-ABCD-EF0123456789}".to_string());
        lines.join("\n") + "\n"
    }

    fn synth_neutron_chunk() -> String {
        make_vst_chunk(&sample_dsp_doc(), NEUTRON_MAGIC_BYTES)
    }

    fn raw_of_chunk(chunk: &str) -> Vec<u8> {
        extract_vst_parts(chunk).unwrap().raw
    }

    #[test]
    fn base64_and_shape_table_work() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"M"), "TQ==");
        assert_eq!(encode_base64(b"Ma"), "TWE=");
        assert_eq!(encode_base64(b"Man"), "TWFu");
        assert_eq!(decode_base64("TWFu").unwrap(), b"Man");
        assert_eq!(decode_base64("TQ==").unwrap(), b"M");
        assert!(decode_base64("abc").is_err());
        for len in 0..64 {
            let v: Vec<u8> = (0..len).map(|i| (i * 13) as u8).collect();
            assert_eq!(decode_base64(&encode_base64(&v)).unwrap(), v, "roundtrip len {len}");
        }

        assert_eq!(shape_code_for(&json!("hp")).unwrap(), 11);
        assert_eq!(shape_code_for(&json!("High Pass")).unwrap(), 11);
        assert_eq!(shape_code_for(&json!("lp")).unwrap(), 9);
        assert_eq!(shape_code_for(&json!("ls")).unwrap(), 4);
        assert_eq!(shape_code_for(&json!("hs")).unwrap(), 7);
        assert_eq!(shape_code_for(&json!("bell")).unwrap(), 1);
        assert_eq!(shape_code_for(&json!("Vintage Low Shelf")).unwrap(), 5);
        assert_eq!(shape_code_for(&json!("baxandall_high_shelf")).unwrap(), 7);
        assert_eq!(shape_code_for(&json!(12)).unwrap(), 12);
        assert_eq!(shape_code_for(&json!("0")).unwrap(), 0);
        assert!(shape_code_for(&json!("notch")).is_err());
        assert!(shape_code_for(&json!(13)).is_err());
        assert_eq!(SHAPE_NAMES.len(), 13);
    }

    #[test]
    fn repack_preserves_wrapper_offsets_tail_parmenv_and_header_invariants() {
        let chunk = synth_neutron_chunk();
        let raw0 = raw_of_chunk(&chunk);
        let (layout0, _) = decode_neutron_dsp_raw(&raw0).unwrap();
        assert_eq!(layout0.header_off, 68);
        assert_eq!(layout0.pos, 84);

        let mut doc = sample_dsp_doc();
        if let Some(mp) = module_params_mut(&mut doc, "Dynamic EQ") {
            set_typed_leaf_value(mp, "Band 2 Gain", json!(-5.25)).unwrap();
        }
        let out_chunk = repack_neutron_chunk(&chunk, &doc).unwrap();
        let raw1 = raw_of_chunk(&out_chunk);
        let (layout1, doc1) = decode_neutron_dsp_raw(&raw1).unwrap();

        assert_eq!(layout1.pos, 84, "zlib start offset unchanged");
        assert_eq!(layout1.header_off, 68);
        let zlen1 = layout1.old_zlen;
        assert_eq!(read_u32_le(&raw1, 76), Some((zlen1 + 4) as u32), "pos-8 == zlen+4");
        assert_eq!(read_u32_le(&raw1, 80), Some(layout1.old_plain_len as u32), "pos-4 == plain len");
        assert_eq!(read_u32_le(&raw1, 60), Some((zlen1 + 16) as u32), "pos-24 == zlen+16");
        assert_eq!(read_u32_le(&raw1, 48), Some((zlen1 + 32) as u32), "pos-36 == zlen+32");
        assert_eq!(&raw1[68..72], &NEUTRON_MAGIC_BYTES);
        assert_eq!(&raw1[raw1.len() - 8..], &[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04], "8 trailer bytes preserved verbatim");
        assert_eq!(module_param_value(&doc1, "Output Gain", "Gain"), Some(&json!(3.25)));
        let out_params = module_params(&doc1, "Dynamic EQ").unwrap();
        assert_eq!(get_num(out_params, "Band 2 Gain"), Some(-5.25));

        assert!(out_chunk.contains("    BYPASS 0 0 0\n"));
        assert!(out_chunk.contains("        <PARMENV 1 2\n          dGVzdA==\n        >\n"));
        assert!(out_chunk.ends_with("      >\n      FXID {ABCDEF12-3456-7890-ABCD-EF0123456789}\n"));
        for l in out_chunk.lines() {
            let t = l.trim();
            if is_b64_line(t) && t != "dGVzdA==" {
                assert!(t.len() <= B64_LINE_WIDTH, "base64 line width <= 128: {}", t.len());
            }
        }
    }

    #[test]
    fn two_pass_eq_merge_is_merge_safe_and_dry_run_does_not_touch_chunk() {
        let chunk0 = synth_neutron_chunk();

        let p1_edit = NeutronEqEdit {
            patches: vec![
                parse_eq_band_patch(&json!({"band": 0, "shape": "hp", "freq_hz": 45.0, "enabled": true}), None).unwrap(),
                parse_eq_band_patch(&json!({"band": 1, "shape": "bell", "freq_hz": 260.0, "gain_db": -2.5, "q": 1.2}), None).unwrap(),
                parse_eq_band_patch(&json!({"neutron_band": 4, "shape": "hs", "freq_hz": 8000.0, "gain_db": 1.5}), None).unwrap(),
            ],
            ..Default::default()
        };
        let dry = edit_neutron_eq_chunk(&chunk0, &p1_edit, true).unwrap();
        assert_eq!(dry.new_chunk, chunk0, "dry_run must return original chunk bytes unchanged");
        assert_eq!(dry.requested_fields, 10);

        let pass1 = edit_neutron_eq_chunk(&chunk0, &p1_edit, false).unwrap();
        assert_ne!(pass1.new_chunk, chunk0);
        verify_neutron_edit(&pass1.before_doc, &pass1.new_chunk, &pass1.expected, &pass1.allowed_paths).unwrap();

        let read1 = read_neutron_eq_chunk(&pass1.new_chunk).unwrap();
        let b1 = read1["bands"].as_array().unwrap();
        assert_eq!(b1.len(), 5);
        assert_eq!(b1[0]["enabled"], json!(true));
        assert_eq!(b1[0]["freq_hz"], json!(45.0));
        assert_eq!(b1[0]["shape"], json!(11));
        assert_eq!(b1[1]["freq_hz"], json!(260.0));
        assert_eq!(b1[1]["gain_db"], json!(-2.5));
        assert_eq!(b1[1]["q"], json!(1.2));
        assert_eq!(b1[3]["neutron_band"], json!(4), "band_index 3 maps to Neutron Band 4");
        assert_eq!(b1[3]["freq_hz"], json!(8000.0));
        assert_eq!(b1[3]["gain_db"], json!(1.5));
        assert_eq!(b1[3]["shape"], json!(7));
        assert_eq!(read1["globals"]["output_gain_db"], json!(3.25));
        assert_eq!(read1["globals"]["input_gain_db"], json!(-1.5));
        assert_eq!(read1["globals"]["global_auto_gain"], json!(false));
        assert!(pass1.diff.iter().any(|d| d["band"] == json!(3) && d["neutron_band"] == json!(4)));

        let p2_edit = NeutronEqEdit {
            patches: vec![parse_eq_band_patch(&json!({"band_index": 1, "gain_db": -1.0}), None).unwrap()],
            ..Default::default()
        };
        let pass2 = edit_neutron_eq_chunk(&pass1.new_chunk, &p2_edit, false).unwrap();
        verify_neutron_edit(&pass2.before_doc, &pass2.new_chunk, &pass2.expected, &pass2.allowed_paths).unwrap();
        let read2 = read_neutron_eq_chunk(&pass2.new_chunk).unwrap();
        let b2 = read2["bands"].as_array().unwrap();
        assert_eq!(b2[1]["gain_db"], json!(-1.0));
        assert_eq!(b2[1]["freq_hz"], json!(260.0));
        assert_eq!(b2[1]["q"], json!(1.2));
        assert_eq!(b2[1]["shape"], json!(1));
        // bands 0 and 3 preserved 100% on Enable/Frequency/Gain/Q/Shape after pass 2
        for idx in [0usize, 3] {
            for k in ["enabled", "freq_hz", "gain_db", "q", "shape"] {
                assert_eq!(b2[idx][k], b1[idx][k], "band {idx} field {k} preserved across pass 2");
            }
        }
        assert_eq!(read2["globals"]["output_gain_db"], json!(3.25));
        let extra_untouched = dsp_elements(&decode_neutron_chunk(&pass2.new_chunk).unwrap().0)
            .unwrap().get("Exciter").unwrap()["Value"]["Amount"]["Value"].clone();
        assert_eq!(extra_untouched, json!(7.5));
    }

    #[test]
    fn reset_others_and_global_gains_explicit_only_and_extra_fields() {
        let chunk = synth_neutron_chunk();
        let edit = NeutronEqEdit {
            patches: vec![parse_eq_band_patch(&json!({"band": 2, "gain_db": -3.0}), None).unwrap()],
            reset_others: true,
            output_gain_db: Some(0.5),
            input_gain_db: Some(-0.25),
            global_auto_gain: Some(json!(true)),
            extra_fields: Some(Map::from_iter([("Band 1 Dyn Threshold".to_string(), json!(-20.0))])),
        };
        let out = edit_neutron_eq_chunk(&chunk, &edit, false).unwrap();
        verify_neutron_edit(&out.before_doc, &out.new_chunk, &out.expected, &out.allowed_paths).unwrap();
        let rb = read_neutron_eq_chunk(&out.new_chunk).unwrap();
        for (i, b) in rb["bands"].as_array().unwrap().iter().enumerate() {
            if i == 2 {
                assert_eq!(b["enabled"], json!(true));
                assert_eq!(b["gain_db"], json!(-3.0));
            } else {
                assert_eq!(b["enabled"], json!(false), "reset_others disables unlisted band {i}");
            }
        }
        assert_eq!(rb["globals"]["output_gain_db"], json!(0.5));
        assert_eq!(rb["globals"]["input_gain_db"], json!(-0.25));
        assert_eq!(rb["globals"]["global_auto_gain"], json!(true));
        assert_eq!(rb["bands"][1]["enabled"], json!(false), "Band 1 original enabled=false also remains false");

        let bad_extra = NeutronEqEdit {
            extra_fields: Some(Map::from_iter([("Nonexistent Key 12345".to_string(), json!(1.0))])),
            ..Default::default()
        };
        assert!(edit_neutron_eq_chunk(&chunk, &bad_extra, false).is_err());

        let bad_band = NeutronEqEdit {
            patches: vec![parse_eq_band_patch(&json!({"band": 99, "gain_db": 1.0}), None).unwrap()],
            ..Default::default()
        };
        assert!(edit_neutron_eq_chunk(&chunk, &bad_band, false).is_err());
    }

    #[test]
    fn verify_detects_unlisted_clobber_and_expected_mismatch() {
        let chunk = synth_neutron_chunk();
        let edit = NeutronEqEdit {
            patches: vec![parse_eq_band_patch(&json!({"band": 1, "gain_db": -4.0}), None).unwrap()],
            ..Default::default()
        };
        let out = edit_neutron_eq_chunk(&chunk, &edit, false).unwrap();
        assert!(verify_neutron_edit(&out.before_doc, &out.new_chunk, &out.expected, &out.allowed_paths).is_ok());

        // Simulate plugin clobbering Output Gain on load (classic naive chunk corruption).
        let mut bad_doc = decode_neutron_chunk(&out.new_chunk).unwrap().0;
        module_params_mut(&mut bad_doc, "Output Gain").map(|mp| set_typed_leaf_value(mp, "Gain", json!(0.0)));
        let parts = extract_vst_parts(&out.new_chunk).unwrap();
        let (lay, _) = decode_neutron_dsp_raw(&parts.raw).unwrap();
        let bad_raw = repack_neutron_raw(&parts.raw, &lay, &bad_doc).unwrap();
        let bad_chunk = rebuild_chunk(&parts, &bad_raw);
        let err = verify_neutron_edit(&out.before_doc, &bad_chunk, &out.expected, &out.allowed_paths).unwrap_err();
        assert!(err.contains("Output Gain") || err.contains("unrequested"), "{err}");

        // Simulate edited field not taking effect.
        let mut wrong_doc = decode_neutron_chunk(&out.new_chunk).unwrap().0;
        module_params_mut(&mut wrong_doc, "Dynamic EQ").map(|mp| set_typed_leaf_value(mp, "Band 2 Gain", json!(0.0)));
        let wrong_raw = repack_neutron_raw(&parts.raw, &lay, &wrong_doc).unwrap();
        let wrong_chunk = rebuild_chunk(&parts, &wrong_raw);
        assert!(verify_neutron_edit(&out.before_doc, &wrong_chunk, &out.expected, &out.allowed_paths).is_err());

        // Reject non-Neutron binary chunk before write
        let ozone = make_vst_chunk(&sample_dsp_doc(), [0xde, 0x8a, 0x68, 0x00]);
        assert!(!is_neutron_eq_chunk(&ozone), "Ozone magic must not be treated as Neutron");
        let e_oz = edit_neutron_eq_chunk(&ozone, &edit, false).unwrap_err();
        assert!(e_oz.contains("Neutron") || e_oz.contains("magic"), "{e_oz}");
        let one_edit = NeutronEqEdit {
            patches: vec![parse_eq_band_patch(&json!({"band": 1, "gain_db": -4.0}), None).unwrap()],
            ..Default::default()
        };
        assert!(edit_neutron_eq_chunk(&ozone, &one_edit, false).is_err(), "edit rejects foreign magic before write");
    }

    #[test]
    fn compressor_merge_preserves_unlisted_comp_fields_and_dry_run() {
        let chunk = make_vst_chunk(&sample_dsp_doc(), NEUTRON_MAGIC_BYTES);
        let before = read_neutron_comp_chunk(&chunk, 0).unwrap();
        assert_eq!(before["threshold_db"], json!(-18.0));
        assert_eq!(before["ratio"], json!(4.0));

        let edit = NeutronCompEdit {
            comp_band: 0,
            threshold_db: Some(-26.0),
            ratio: Some(6.0),
            makeup_db: Some(3.0),
            extra_fields: Some(Map::from_iter([("Band 0 Comp Release".to_string(), json!(120.0))])),
            ..Default::default()
        };
        let dry = edit_neutron_comp_chunk(&chunk, &edit, true).unwrap();
        assert_eq!(dry.new_chunk, chunk, "comp dry_run leaves chunk untouched");

        let out = edit_neutron_comp_chunk(&chunk, &edit, false).unwrap();
        verify_neutron_edit(&out.before_doc, &out.new_chunk, &out.expected, &out.allowed_paths).unwrap();
        let after = read_neutron_comp_chunk(&out.new_chunk, 0).unwrap();
        assert_eq!(after["threshold_db"], json!(-26.0));
        assert_eq!(after["ratio"], json!(6.0));
        assert_eq!(after["makeup_db"], json!(3.0));
        assert_eq!(after["release_ms"], json!(120.0));
        assert_eq!(after["attack_ms"], json!(10.0), "unlisted attack untouched");
        assert_eq!(after["soft_knee"], json!(6.0), "unlisted knee untouched");
        assert_eq!(after["values"]["Comp Mode"], json!(2), "unlisted comp mode untouched");
        assert_eq!(read_neutron_eq_chunk(&out.new_chunk).unwrap()["globals"]["output_gain_db"], json!(3.25), "EQ globals untouched by comp edit");

        let bad_key = NeutronCompEdit {
            comp_band: 0,
            extra_fields: Some(Map::from_iter([("No Such Comp Key".to_string(), json!(1.0))])),
            ..Default::default()
        };
        assert!(edit_neutron_comp_chunk(&chunk, &bad_key, false).is_err());
        assert!(edit_neutron_comp_chunk("not a chunk", &edit, false).is_err());
    }
}
