use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const AUDIO_EXTS: [&str; 7] = [".wav", ".mp3", ".flac", ".aif", ".aiff", ".ogg", ".m4a"];
const MAX_SCAN_ENTRIES: usize = 50_000;
const MAX_SUBFOLDERS: usize = 2000;

const EXCLUDED_DIR_NAMES: [&str; 9] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".git",
    ".docker",
    ".credentials",
    ".secrets",
];

const EXCLUDED_FILE_NAMES: [&str; 14] = [
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    ".npmrc",
    ".netrc",
    ".pgpass",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "known_hosts",
    "authorized_keys",
    "credentials.json",
    "secrets.json",
];

const ROLE_KEYWORDS: [(&str, &[&str]); 11] = [
    ("kick", &["kick", "bassdrum", "bd ", "bd_", "kik"]),
    (
        "snare",
        &["snare", "snr", "sd ", "sd_", "clap", "rimshot", "rim"],
    ),
    (
        "hat",
        &[
            "hat",
            "hh ",
            "hh_",
            "hi-hat",
            "hihat",
            "ohh",
            "chh",
            "closed hat",
            "open hat",
        ],
    ),
    ("ride", &["ride", "crash", "cymbal"]),
    (
        "perc",
        &["perc", "shaker", "tamb", "conga", "bongo", "cowbell"],
    ),
    (
        "bass",
        &["sub bass", "bass", "sub ", "808", "bassline", "reese"],
    ),
    (
        "pad",
        &[
            "pad", "chord", "chords", "texture", "atmo", "atmos", "drone",
        ],
    ),
    (
        "lead",
        &[
            "lead",
            "melody",
            "mel ",
            "arp ",
            "arpeggio",
            "synth lead",
            "pluck",
        ],
    ),
    (
        "vocal",
        &["vocal", "vox", "voc ", "voc_", "acapella", "chop"],
    ),
    (
        "fx",
        &[
            "riser",
            "downlifter",
            "impact",
            "sweep",
            "whoosh",
            "uplifter",
            "fx",
        ],
    ),
    (
        "drums",
        &[
            "drum loop",
            "drumloop",
            "top loop",
            "beat",
            "full drum",
            "drums",
        ],
    ),
];

pub fn parse_bpm(filename: &str) -> Option<u32> {
    let chars: Vec<char> = filename.chars().collect();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            runs.push((start, i));
        } else {
            i += 1;
        }
    }
    for &(s, e) in &runs {
        let len = e - s;
        if !(2..=3).contains(&len) {
            continue;
        }
        let val: String = chars[s..e].iter().collect();
        let n: u32 = match val.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let mut j = e;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j + 2 < chars.len()
            && chars[j].eq_ignore_ascii_case(&'b')
            && chars[j + 1].eq_ignore_ascii_case(&'p')
            && chars[j + 2].eq_ignore_ascii_case(&'m')
            && (60..=220).contains(&n)
        {
            return Some(n);
        }
    }
    for &(s, e) in &runs {
        let len = e - s;
        if !(2..=3).contains(&len) {
            continue;
        }
        let val: String = chars[s..e].iter().collect();
        if let Ok(n) = val.parse::<u32>()
            && (60..=220).contains(&n)
        {
            return Some(n);
        }
    }
    None
}

fn is_key_sep(c: char) -> bool {
    c == '_' || c == '-' || c == '.' || c.is_whitespace()
}

fn norm_acc(acc: &str) -> String {
    acc.replace('♯', "#").replace('♭', "b")
}

pub fn parse_key(filename: &str) -> Option<String> {
    let stem = match filename.rfind('.') {
        Some(pos) => &filename[..pos],
        None => filename,
    };
    let chars: Vec<char> = stem.chars().collect();
    for i in 0..=chars.len() {
        if i > 0 && !is_key_sep(chars[i - 1]) {
            continue;
        }
        if i >= chars.len() || !matches!(chars[i], 'A'..='G') {
            continue;
        }
        let letter = chars[i];
        let mut j = i + 1;
        let mut acc = String::new();
        if j < chars.len() && matches!(chars[j], '#' | 'b' | '\u{266f}' | '\u{266d}') {
            acc.push(chars[j]);
            j += 1;
        }
        let rest: String = chars[j..].iter().collect();
        for (q_raw, is_maj) in [
            ("min", false),
            ("m", false),
            ("maj", true),
            ("Maj", true),
            ("MAJ", true),
        ] {
            if let Some(tail) = rest.strip_prefix(q_raw)
                && (tail.is_empty() || tail.chars().next().map(is_key_sep).unwrap_or(true))
            {
                let acc_n = norm_acc(&acc);
                let suffix = if is_maj { "maj" } else { "m" };
                return Some(format!("{letter}{acc_n}{suffix}"));
            }
        }
    }
    for i in 0..=chars.len() {
        if i > 0 && !is_key_sep(chars[i - 1]) {
            continue;
        }
        if i >= chars.len() || !matches!(chars[i], 'A'..='G') {
            continue;
        }
        let letter = chars[i];
        let mut j = i + 1;
        let mut acc = String::new();
        if j < chars.len() && matches!(chars[j], '#' | 'b') {
            acc.push(chars[j]);
            j += 1;
        }
        if j >= chars.len() || is_key_sep(chars[j]) {
            return Some(format!("{letter}{}", norm_acc(&acc)));
        }
    }
    None
}

pub fn parse_role(filename: &str) -> Option<&'static str> {
    let lowered: String = filename
        .to_lowercase()
        .chars()
        .map(|c| if c == '_' || c == '-' { ' ' } else { c })
        .collect();
    let name = format!(" {lowered} ");
    for (role, keywords) in ROLE_KEYWORDS {
        for kw in keywords {
            let mut kw_padded = if kw.starts_with(' ') || kw.ends_with(' ') {
                (*kw).to_string()
            } else {
                format!(" {kw} ")
            };
            if kw.ends_with(' ') || kw.ends_with('_') {
                let trimmed: &str = kw.trim_end_matches([' ', '_']);
                kw_padded = format!(" {trimmed}");
            }
            let alt = format!(" {kw}");
            if name.contains(&kw_padded) || name.contains(&alt) {
                return Some(role);
            }
        }
    }
    None
}

fn key_token_parts(s: &str) -> Option<(char, String, String)> {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let letter = chars[0].to_ascii_uppercase();
    if !matches!(letter, 'A'..='G') {
        return None;
    }
    let mut idx = 1;
    let mut acc = String::new();
    if idx < chars.len() && (chars[idx] == '#' || chars[idx] == 'b') {
        acc.push(chars[idx]);
        idx += 1;
    }
    let q: String = chars[idx..].iter().collect::<String>().to_lowercase();
    if !q.is_empty() && q != "m" && q != "min" && q != "maj" {
        return None;
    }
    let qn = if q.is_empty() {
        String::new()
    } else if q == "maj" {
        "maj".to_string()
    } else {
        "min".to_string()
    };
    Some((letter, acc.to_lowercase(), qn))
}

fn matches_key(parsed: Option<&str>, key_filter: &str) -> bool {
    let kf = key_filter.trim();
    if kf.is_empty() {
        return true;
    }
    let Some(pk) = parsed else { return false };
    let (Some((fl, fa, fq)), Some((pl, pa, pq))) =
        (key_token_parts(kf), key_token_parts(pk.trim()))
    else {
        return pk.eq_ignore_ascii_case(kf);
    };
    if fl != pl || fa != pa {
        return false;
    }
    fq.is_empty() || fq == pq
}

fn is_excluded_file(name: &str) -> bool {
    EXCLUDED_FILE_NAMES.contains(&name.to_lowercase().as_str())
}

fn is_excluded_dir(name: &str) -> bool {
    EXCLUDED_DIR_NAMES.contains(&name.to_lowercase().as_str())
}

fn is_audio_file(name: &str) -> bool {
    let lower = name.to_lowercase();
    AUDIO_EXTS.iter().any(|ext| lower.ends_with(ext)) && !is_excluded_file(name)
}

fn safe_folder(path_str: &str) -> Result<PathBuf, String> {
    let p = crate::host::safe_path(path_str)?;
    if !p.exists() {
        return Err(format!("Folder not found: {}", p.display()));
    }
    if !p.is_dir() {
        return Err(format!("Not a directory: {}", p.display()));
    }
    fs::canonicalize(&p).map_err(|e| format!("Cannot resolve folder: {e}"))
}

fn read_dir_sorted(dir: &Path) -> Result<Vec<(PathBuf, bool, bool)>, String> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("Permission or IO error reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Directory entry error: {e}"))?;
        let path = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("file_type error: {e}"))?;
        if ft.is_symlink() {
            continue;
        }
        let is_dir = ft.is_dir();
        let is_file = ft.is_file();
        out.push((path, is_dir, is_file));
    }
    out.sort_by(|a, b| a.0.file_name().cmp(&b.0.file_name()));
    Ok(out)
}

fn wav_duration(path: &Path) -> Option<f64> {
    if !path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("wav"))
        .unwrap_or(false)
    {
        return None;
    }
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 12 {
        return None;
    }
    let mut hdr = [0u8; 12];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12u64;
    let mut byte_rate: Option<u32> = None;
    let mut data_size: Option<u64> = None;
    while pos + 8 <= file_len {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut ch = [0u8; 8];
        file.read_exact(&mut ch).ok()?;
        let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
        pos += 8;
        if &ch[0..4] == b"fmt " && size >= 12 && pos + 12 <= file_len {
            let mut fmt = [0u8; 12];
            file.read_exact(&mut fmt).ok()?;
            byte_rate = Some(u32::from_le_bytes([fmt[8], fmt[9], fmt[10], fmt[11]]));
        } else if &ch[0..4] == b"data" {
            let avail = file_len.saturating_sub(pos);
            data_size = Some(if size == u32::MAX as u64 {
                avail
            } else {
                size.min(avail)
            });
            break;
        }
        pos = pos.saturating_add(size + (size % 2));
    }
    match (byte_rate, data_size) {
        (Some(br), Some(ds)) if br > 0 => Some(ds as f64 / br as f64),
        _ => None,
    }
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

pub struct AudioScanQuery<'a> {
    pub path: &'a str,
    pub recursive: bool,
    pub max_files: i64,
    pub query: &'a str,
    pub min_bpm: i64,
    pub max_bpm: i64,
    pub role: &'a str,
    pub key: &'a str,
}

struct ScanState {
    loops: Vec<Value>,
    truncated: bool,
    scanned: usize,
}

fn scan_matches(
    opts: &AudioScanQuery<'_>,
    query_terms: &[String],
    path_str: &str,
    fname: &str,
) -> bool {
    let bpm = parse_bpm(fname);
    let pkey = parse_key(fname);
    let prole = parse_role(fname);
    let has_filter = !query_terms.is_empty()
        || opts.min_bpm > 0
        || opts.max_bpm > 0
        || !opts.role.is_empty()
        || !opts.key.is_empty();
    if !has_filter {
        return true;
    }
    let lower_path = path_str.to_lowercase();
    for term in query_terms {
        if !lower_path.contains(term) {
            return false;
        }
    }
    if opts.min_bpm > 0 || opts.max_bpm > 0 {
        let Some(b) = bpm else { return false };
        if opts.min_bpm > 0 && (b as i64) < opts.min_bpm {
            return false;
        }
        if opts.max_bpm > 0 && (b as i64) > opts.max_bpm {
            return false;
        }
    }
    if !opts.role.is_empty()
        && !prole
            .map(|r| r.eq_ignore_ascii_case(opts.role))
            .unwrap_or(false)
    {
        return false;
    }
    if !opts.key.is_empty() && !matches_key(pkey.as_deref(), opts.key) {
        return false;
    }
    true
}

fn visit_audio(
    dir: &Path,
    root: &Path,
    depth: usize,
    opts: &AudioScanQuery<'_>,
    query_terms: &[String],
    has_filter: bool,
    state: &mut ScanState,
) -> Result<(), String> {
    if state.truncated || depth > 64 {
        return Ok(());
    }
    for (path, is_dir, is_file) in read_dir_sorted(dir)? {
        if is_dir {
            if opts.recursive {
                let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if is_excluded_dir(fname) {
                    continue;
                }
                if let Ok(canon) = fs::canonicalize(&path)
                    && canon.starts_with(root)
                {
                    visit_audio(&path, root, depth + 1, opts, query_terms, has_filter, state)?;
                }
            }
            continue;
        }
        if !is_file {
            continue;
        }
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !is_audio_file(fname) {
            continue;
        }
        let max_files = opts.max_files as usize;
        if state.loops.len() >= max_files || (has_filter && state.scanned >= MAX_SCAN_ENTRIES) {
            state.truncated = true;
            return Ok(());
        }
        state.scanned += 1;
        if !scan_matches(opts, query_terms, &path.to_string_lossy(), fname) {
            continue;
        }
        let bpm = parse_bpm(fname);
        let pkey = parse_key(fname);
        let prole = parse_role(fname);
        let size_mb = fs::metadata(&path)
            .ok()
            .map(|m| round3(m.len() as f64 / 1_048_576.0))
            .unwrap_or(0.0);
        let dur = wav_duration(&path);
        state.loops.push(json!({
            "path": path.to_string_lossy(),
            "filename": fname,
            "duration_sec": dur.map(round3),
            "size_mb": size_mb,
            "parsed": { "bpm": bpm, "key": pkey, "role": prole },
        }));
    }
    Ok(())
}

pub fn scan_audio_folder(opts: &AudioScanQuery<'_>) -> Result<Value, String> {
    if !(1..=5000).contains(&opts.max_files) {
        return Err("max_files must be 1-5000".into());
    }
    if opts.min_bpm < 0 || opts.max_bpm < 0 {
        return Err("min_bpm/max_bpm must be >= 0".into());
    }
    if opts.min_bpm > 0 && opts.max_bpm > 0 && opts.min_bpm > opts.max_bpm {
        return Err("min_bpm must be <= max_bpm".into());
    }
    let folder = safe_folder(opts.path)?;
    let query_terms: Vec<String> = opts
        .query
        .to_lowercase()
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    let has_filter = !query_terms.is_empty()
        || opts.min_bpm > 0
        || opts.max_bpm > 0
        || !opts.role.is_empty()
        || !opts.key.is_empty();

    let mut state = ScanState {
        loops: Vec::new(),
        truncated: false,
        scanned: 0,
    };
    visit_audio(
        &folder,
        &folder,
        0,
        opts,
        &query_terms,
        has_filter,
        &mut state,
    )?;
    let loops = state.loops;
    let truncated = state.truncated;

    let mut bpm_counts: BTreeMap<i64, usize> = BTreeMap::new();
    let mut key_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut role_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut no_bpm = 0usize;
    let mut no_key = 0usize;
    for l in &loops {
        match l["parsed"]["bpm"].as_i64() {
            Some(b) => *bpm_counts.entry(b).or_insert(0) += 1,
            None => no_bpm += 1,
        }
        match l["parsed"]["key"].as_str() {
            Some(k) => *key_counts.entry(k.to_string()).or_insert(0) += 1,
            None => no_key += 1,
        }
        if let Some(r) = l["parsed"]["role"].as_str() {
            *role_counts.entry(r.to_string()).or_insert(0) += 1;
        }
    }

    let top_n_map = |map: &BTreeMap<String, usize>, n: usize| -> Map<String, Value> {
        let mut v: Vec<_> = map.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let mut out = Map::new();
        for (k, cnt) in v.into_iter().take(n) {
            out.insert(k.clone(), json!(cnt));
        }
        out
    };
    let mut bpm_top_vec: Vec<_> = bpm_counts.iter().collect();
    bpm_top_vec.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let mut bpm_map = Map::new();
    for (k, cnt) in bpm_top_vec.into_iter().take(5) {
        bpm_map.insert(k.to_string(), json!(cnt));
    }

    let summary = json!({
        "bpm_distribution": bpm_map,
        "key_distribution": top_n_map(&key_counts, 5),
        "role_distribution": top_n_map(&role_counts, usize::MAX),
        "files_without_parsed_bpm": no_bpm,
        "files_without_parsed_key": no_key,
    });

    let folder_str = folder.to_string_lossy().to_string();
    let hint = if loops.is_empty() && has_filter {
        format!(
            "No files under {folder_str} matched the given query/min_bpm/max_bpm/role/key. Try list_audio_subfolders or loosen the filter."
        )
    } else if loops.is_empty() {
        format!("No audio files found under {folder_str}. Check the path or try recursive=true.")
    } else if let Some((top_bpm, top_cnt)) = bpm_map
        .iter()
        .next()
        .and_then(|(k, v)| k.parse::<i64>().ok().map(|n| (n, v.as_i64().unwrap_or(0))))
    {
        let top_key = key_counts
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        format!(
            "Found {} loops. Dominant tempo {top_bpm} BPM ({top_cnt} files), dominant key {top_key}. Pick loops in that cluster, then set project BPM and loop_load.",
            loops.len()
        )
    } else {
        format!(
            "Found {} loops but no BPM found in any filename. Set project BPM manually or pass source_bpm.",
            loops.len()
        )
    };

    Ok(json!({
        "folder": folder_str,
        "total_files": loops.len(),
        "truncated": truncated,
        "summary": summary,
        "loops": loops,
        "hint": hint,
    }))
}

pub fn list_audio_subfolders(path: &str, max_depth: i64) -> Result<Value, String> {
    if max_depth < 1 {
        return Err("max_depth must be >= 1".into());
    }
    let folder = safe_folder(path)?;
    let mut subfolders: Vec<Value> = Vec::new();
    let mut truncated = false;

    fn walk(
        dir: &Path,
        root: &Path,
        depth: usize,
        max_depth: usize,
        subfolders: &mut Vec<Value>,
        truncated: &mut bool,
    ) -> Result<(), String> {
        if *truncated {
            return Ok(());
        }
        let entries = read_dir_sorted(dir)?;
        let mut subdirs: Vec<(PathBuf, usize)> = Vec::new();
        for (path, is_dir, _is_file) in entries {
            if is_dir {
                let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if is_excluded_dir(fname) {
                    continue;
                }
                if let Ok(canon) = fs::canonicalize(&path)
                    && canon.starts_with(root)
                {
                    subdirs.push((path, depth + 1));
                }
            }
        }
        for (sub, sub_depth) in subdirs {
            if subfolders.len() >= MAX_SUBFOLDERS {
                *truncated = true;
                break;
            }
            let sub_entries = read_dir_sorted(&sub)?;
            let audio_count = sub_entries
                .iter()
                .filter(|(p, d, f)| {
                    *f && !*d && is_audio_file(p.file_name().and_then(|s| s.to_str()).unwrap_or(""))
                })
                .count();
            let rel = sub
                .strip_prefix(root)
                .unwrap_or(&sub)
                .to_string_lossy()
                .replace('\\', "/");
            subfolders.push(json!({
                "path": sub.to_string_lossy(),
                "relative_path": rel,
                "audio_file_count": audio_count,
            }));
            if sub_depth < max_depth {
                walk(&sub, root, sub_depth, max_depth, subfolders, truncated)?;
            }
        }
        Ok(())
    }

    walk(
        &folder,
        &folder,
        0,
        max_depth as usize,
        &mut subfolders,
        &mut truncated,
    )?;
    subfolders.sort_by(|a, b| {
        a["relative_path"]
            .as_str()
            .cmp(&b["relative_path"].as_str())
    });

    let hint = if subfolders.is_empty() {
        format!(
            "No subfolders under {} — it's flat. Just call audio_scan_folder on it directly.",
            folder.display()
        )
    } else {
        let biggest = subfolders
            .iter()
            .max_by_key(|s| s["audio_file_count"].as_i64().unwrap_or(0))
            .cloned()
            .unwrap_or_else(|| json!({}));
        format!(
            "Found {} subfolder(s). Largest: '{}' ({} audio files). Point audio_scan_folder's path at the matching subfolder.",
            subfolders.len(),
            biggest["relative_path"].as_str().unwrap_or(""),
            biggest["audio_file_count"].as_i64().unwrap_or(0)
        )
    };

    Ok(json!({
        "folder": folder.to_string_lossy(),
        "max_depth": max_depth,
        "subfolder_count": subfolders.len(),
        "truncated": truncated,
        "subfolders": subfolders,
        "hint": hint,
    }))
}

pub fn detect_common_bpm(paths: &[String]) -> Result<Value, String> {
    if paths.len() > 1000 {
        return Err("file_paths max length is 1000".into());
    }
    let mut votes: BTreeMap<i64, usize> = BTreeMap::new();
    let mut sample_size = 0usize;
    for p in paths {
        let name = Path::new(p)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(p.as_str());
        if let Some(b) = parse_bpm(name) {
            *votes.entry(b as i64).or_insert(0) += 1;
            sample_size += 1;
        }
    }
    if sample_size == 0 {
        return Ok(json!({
            "detected_bpm": Value::Null,
            "bpm_votes": {},
            "sample_size": 0,
            "total_input": paths.len(),
            "confidence": 0.0,
            "hint": "No BPM found in any filename. Set project BPM manually via transport_control (action='set_bpm'), then load the loops.",
        }));
    }
    let mut ranked: Vec<_> = votes.iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let mut bpm_votes = Map::new();
    for (k, cnt) in &ranked {
        bpm_votes.insert(k.to_string(), json!(cnt));
    }
    let top_bpm = *ranked[0].0;
    let top_count = *ranked[0].1;
    Ok(json!({
        "detected_bpm": top_bpm,
        "bpm_votes": bpm_votes,
        "sample_size": sample_size,
        "total_input": paths.len(),
        "confidence": round3(top_count as f64 / sample_size as f64),
        "hint": format!("Set project to {top_bpm} BPM — {top_count}/{sample_size} files agree."),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_bpm_key_role() {
        assert_eq!(parse_bpm("Kick_140BPM_Am_01.wav"), Some(140));
        assert_eq!(parse_bpm("Kick 128 bpm loop.wav"), Some(128));
        assert_eq!(parse_bpm("Deep Sub Bass 128 F#m Loop.wav"), Some(128));
        assert_eq!(parse_bpm("OneShot.wav"), None);
        assert_eq!(parse_bpm("v2_1234.wav"), None);
        assert_eq!(parse_key("Kick_140BPM_Am_01.wav"), Some("Am".into()));
        assert_eq!(
            parse_key("Deep Sub Bass 128 F#m Loop.wav"),
            Some("F#m".into())
        );
        assert_eq!(parse_key("Sub_Bass_D_130.wav"), Some("D".into()));
        assert_eq!(parse_key("Bbm_pad.wav"), Some("Bbm".into()));
        assert_eq!(parse_role("Kick_140BPM_Am_01.wav"), Some("kick"));
        assert_eq!(parse_role("Deep Sub Bass 128.wav"), Some("bass"));
        assert_eq!(parse_role("HiHat_Closed.wav"), Some("hat"));
        assert!(matches_key(Some("Dm"), "D"));
        assert!(!matches_key(Some("Dmaj"), "Dm"));
        assert!(!matches_key(Some("D#m"), "D"));
    }

    #[test]
    fn scan_and_subfolders_and_votes() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let kicks = root.join("Kicks");
        let bass = root.join("Bass").join("Deep");
        fs::create_dir_all(&kicks).unwrap();
        fs::create_dir_all(&bass).unwrap();
        fs::write(kicks.join("Kick_140bpm_Am.wav"), b"not a wav").unwrap();
        fs::write(kicks.join("Snare_140bpm.wav"), b"x").unwrap();
        fs::write(bass.join("Bass_128bpm_Fm.wav"), b"y").unwrap();
        let root_s = root.to_string_lossy().to_string();

        let base = AudioScanQuery {
            path: &root_s,
            recursive: true,
            max_files: 500,
            query: "",
            min_bpm: 0,
            max_bpm: 0,
            role: "",
            key: "",
        };
        let all = scan_audio_folder(&base).unwrap();
        assert_eq!(all["total_files"].as_i64().unwrap(), 3);

        let only_kick = scan_audio_folder(&AudioScanQuery {
            role: "kick",
            ..base
        })
        .unwrap();
        assert_eq!(only_kick["total_files"].as_i64().unwrap(), 1);

        let by_bpm = scan_audio_folder(&AudioScanQuery {
            min_bpm: 135,
            ..base
        })
        .unwrap();
        assert_eq!(by_bpm["total_files"].as_i64().unwrap(), 2);

        let sub = list_audio_subfolders(&root_s, 1).unwrap();
        assert_eq!(sub["subfolder_count"].as_i64().unwrap(), 2);

        let paths = vec![
            "A_140bpm.wav".to_string(),
            "B_140bpm.wav".to_string(),
            "C_128bpm.wav".to_string(),
        ];
        let bpm = detect_common_bpm(&paths).unwrap();
        assert_eq!(bpm["detected_bpm"].as_i64().unwrap(), 140);
        assert_eq!(bpm["confidence"].as_f64().unwrap(), 0.667);
    }
}

#[cfg(test)]
mod wave6_wav_duration_tests {
    use super::*;

    #[test]
    fn wav_duration_clamps_header_data_size_to_actual_remaining_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path().join("trunc.wav");
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&1000u32.to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&48000u32.to_le_bytes());
        b.extend_from_slice(&96000u32.to_le_bytes()); // byte_rate = 2 bytes per sample at 48k
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&100_000_000u32.to_le_bytes()); // bogus huge header data size
        b.extend_from_slice(&vec![0u8; 9600]); // actual 9600 bytes = 0.1s at 96000 B/s
        fs::write(&p, b).unwrap();
        let d = wav_duration(&p).unwrap();
        assert!(
            (d - 0.1).abs() < 1e-6,
            "expected 0.1s clamped duration, got {d}"
        );
    }
}
