use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
};

use directories::BaseDirs;
use serde_json::{Map, Value, json};

pub const FX_CATEGORIES: [&str; 9] = [
    "eq",
    "compressor",
    "limiter",
    "reverb",
    "deesser",
    "gate",
    "saturator",
    "multiband",
    "stereo",
];

fn config_dir() -> PathBuf {
    if let Some(appdata) = env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("stainless_reaper_mcp");
    }
    let home = BaseDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".stainless_reaper_mcp")
}

/// Match the original MCP preference loader: unreadable or malformed files are
/// ignored, and only recognized categories with non-blank strings survive.
pub fn load_fx_preferences() -> Value {
    let path = config_dir().join("fx_prefs.json");
    let Ok(bytes) = fs::read(path) else {
        return Value::Object(Map::new());
    };
    let Ok(Value::Object(preferences)) = serde_json::from_slice::<Value>(&bytes) else {
        return Value::Object(Map::new());
    };
    let filtered = preferences
        .into_iter()
        .filter(|(category, value)| {
            FX_CATEGORIES.contains(&category.as_str())
                && value
                    .as_str()
                    .is_some_and(|plugin| !plugin.trim().is_empty())
        })
        .collect();
    Value::Object(filtered)
}

pub fn ensure_track_template_dir() -> io::Result<PathBuf> {
    let path = config_dir().join("track_templates");
    fs::create_dir_all(&path)?;
    Ok(path)
}

/// Reject relative paths and system directories, resolving existing junctions
/// or symlinks even when the final output file does not exist yet.
pub fn safe_path(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("Path cannot be empty".into());
    }
    let input = PathBuf::from(path);
    if !input.is_absolute() {
        return Err("Path must be absolute".into());
    }
    let resolved_links = resolve_symlinks(&input)?;
    let normalized = lexical_normalize(&resolved_links);
    let resolved = resolve_existing_ancestor(&normalized);
    if is_blocked_path(&normalized) || is_blocked_path(&resolved) {
        return Err("Access to system directory not allowed".into());
    }
    Ok(resolved)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => output.push(prefix.as_os_str()),
            Component::RootDir => output.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            Component::Normal(part) => output.push(part),
        }
    }
    output
}

fn resolve_symlinks(path: &Path) -> Result<PathBuf, String> {
    let mut cur = path.to_path_buf();
    for _hop in 0..40 {
        let mut rebuilt: Option<PathBuf> = None;
        let comps: Vec<Component> = cur.components().collect();
        let mut prefix = PathBuf::new();
        for (idx, comp) in comps.iter().enumerate() {
            prefix.push(comp.as_os_str());
            if let Ok(md) = fs::symlink_metadata(&prefix)
                && md.file_type().is_symlink()
            {
                let target = fs::read_link(&prefix)
                    .map_err(|e| format!("Cannot read symlink {prefix:?}: {e}"))?;
                let mut base = if target.is_absolute() {
                    target
                } else {
                    prefix.parent().unwrap_or(Path::new("/")).join(target)
                };
                for rem in &comps[idx + 1..] {
                    base.push(rem.as_os_str());
                }
                rebuilt = Some(base);
                break;
            }
        }
        match rebuilt {
            Some(next) => cur = next,
            None => return Ok(cur),
        }
    }
    Err(format!(
        "Symlink resolution exceeded maximum depth for {path:?}"
    ))
}

fn resolve_existing_ancestor(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut suffix: Vec<OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        suffix.push(name.to_os_string());
        if !existing.pop() {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&existing).unwrap_or(existing);
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    strip_windows_verbatim(resolved)
}

#[cfg(target_os = "windows")]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[cfg(not(target_os = "windows"))]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    path
}

#[cfg(target_os = "windows")]
fn is_blocked_path(path: &Path) -> bool {
    let system_drive = env::var("SYSTEMDRIVE").unwrap_or_else(|_| "C:".into());
    let blocked = [
        env::var("SYSTEMROOT").unwrap_or_else(|_| r"C:\Windows".into()),
        Path::new(&system_drive)
            .join("Program Files")
            .to_string_lossy()
            .into_owned(),
        Path::new(&system_drive)
            .join("Program Files (x86)")
            .to_string_lossy()
            .into_owned(),
    ];
    let candidate = comparable_path(path);
    blocked.iter().any(|entry| {
        let root = comparable_path(Path::new(entry));
        candidate == root || candidate.starts_with(&(root + "/"))
    })
}

#[cfg(not(target_os = "windows"))]
fn is_blocked_path(path: &Path) -> bool {
    [
        "/etc", "/bin", "/sbin", "/usr", "/boot", "/proc", "/sys", "/dev", "/System", "/Library",
    ]
    .iter()
    .any(|entry| path == Path::new(entry) || path.starts_with(Path::new(entry)))
}

#[cfg(target_os = "windows")]
fn comparable_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

pub fn safe_template_name(name: &str) -> Result<String, String> {
    let safe = name
        .chars()
        .filter(|character| character.is_alphanumeric() || " -_()".contains(*character))
        .take(120)
        .collect::<String>();
    let safe = safe.trim().to_owned();
    if safe.is_empty() {
        Err("name must contain at least one letter/digit".into())
    } else {
        Ok(safe)
    }
}

pub fn track_template_path(name: &str) -> Result<(PathBuf, String), String> {
    let safe = safe_template_name(name)?;
    let directory = ensure_track_template_dir().map_err(|error| error.to_string())?;
    Ok((directory.join(format!("{safe}.template")), safe))
}

fn decode_array_param(input: &Value, label: &str) -> Result<Vec<Value>, String> {
    let value = match input {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map_err(|_| format!("Invalid {label} JSON"))?,
        other => other.clone(),
    };
    let Value::Array(entries) = value else {
        return Err(format!("{label} must be a non-empty JSON array"));
    };
    Ok(entries)
}

pub fn normalize_items_apply_entries(input: &Value) -> Result<Value, String> {
    let entries = decode_array_param(input, "entries")?;
    if entries.is_empty() {
        return Err("entries must be a non-empty JSON array".into());
    }
    if entries.len() > 200 {
        return Err(format!("Too many entries: {} (max 200)", entries.len()));
    }
    for (index, entry) in entries.iter().enumerate() {
        let context = format!("Entry {index}");
        let Value::Object(object) = entry else {
            return Err(format!("{context} must be an object"));
        };
        let item_index = object
            .get("item_index")
            .ok_or_else(|| format!("{context} missing item_index"))?
            .as_i64()
            .filter(|value| *value >= 0)
            .ok_or_else(|| format!("{context}: item_index must be >= 0"))?;
        let _ = item_index;
        for (key, allow_minus_one, strictly_positive) in [
            ("fade_in", false, false),
            ("fade_out", false, false),
            ("length", false, true),
            ("position", false, false),
        ] {
            let Some(value) = object.get(key).filter(|value| !value.is_null()) else {
                continue;
            };
            let Some(number) = value.as_f64().filter(|number| number.is_finite()) else {
                return Err(format!("{context}: {key} must be a finite number"));
            };
            let valid = if strictly_positive {
                number > 0.0
            } else {
                number >= 0.0 || (allow_minus_one && number == -1.0)
            };
            if !valid {
                let requirement = if strictly_positive { "> 0" } else { ">= 0" };
                return Err(format!("{context}: {key} must be {requirement}"));
            }
        }
        for key in ["move_to_track", "duplicate_track"] {
            if let Some(value) = object.get(key).filter(|value| !value.is_null())
                && value.as_i64().is_none_or(|number| number < 0)
            {
                return Err(format!("{context}: {key} must be an integer >= 0"));
            }
        }
        if object.get("spacing_sec").is_some_and(|value| {
            !value.is_null() && value.as_f64().is_none_or(|n| !n.is_finite() || n < 0.0)
        }) {
            return Err(format!("{context}: spacing_sec must be a finite number >= 0"));
        }
        for key in ["delete", "mute", "duplicate"] {
            if object
                .get(key)
                .is_some_and(|value| !value.is_null() && !value.is_boolean())
            {
                return Err(format!("{context}: {key} must be a boolean"));
            }
        }
        if object.get("volume_db").is_some_and(|value| {
            !value.is_null() && value.as_f64().is_none_or(|number| !number.is_finite())
        }) {
            return Err(format!("{context}: volume_db must be a finite number"));
        }
    }
    let mut ordered = entries;
    ordered.sort_by(|left, right| {
        let left_delete = left.get("delete").and_then(Value::as_bool) == Some(true);
        let right_delete = right.get("delete").and_then(Value::as_bool) == Some(true);
        match (left_delete, right_delete) {
            (false, true) => std::cmp::Ordering::Less,
            (true, false) => std::cmp::Ordering::Greater,
            (true, true) => right["item_index"]
                .as_i64()
                .cmp(&left["item_index"].as_i64()),
            (false, false) => std::cmp::Ordering::Equal,
        }
    });
    Ok(Value::Array(ordered))
}

pub fn normalize_fx_remove_entries(input: &Value) -> Result<Value, String> {
    let entries = decode_array_param(input, "entries")?;
    if entries.is_empty() || entries.len() > 200 {
        return Err(if entries.is_empty() {
            "entries must be a non-empty JSON array".into()
        } else {
            format!("Too many entries: {} (max 200)", entries.len())
        });
    }
    let mut normalized = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let context = format!("Entry {index}");
        let Value::Object(object) = entry else {
            return Err(format!("{context} missing track_index"));
        };
        let has_guid = object.get("track_guid").is_some_and(Value::is_string);
        let has_name = object.get("track_name").is_some_and(Value::is_string);
        if has_guid && object.get("track_guid").and_then(Value::as_str).is_some_and(str::is_empty) {
            return Err(format!("{context}: track_guid must be non-empty"));
        }
        let track_index = if has_guid || has_name {
            if object.get("track_index").is_some_and(|v| !v.is_null()) {
                return Err(format!("{context}: give either track_index or track_guid, not both"));
            }
            None
        } else {
            Some(
                object
                    .get("track_index")
                    .and_then(Value::as_i64)
                    .filter(|value| *value >= -1)
                    .ok_or_else(|| format!("{context}: track_index must be an int >= -1 (or pass track_guid)"))?,
            )
        };
        let put_sel = |obj: &mut serde_json::Map<String, Value>| {
            if let Some(ti) = track_index {
                obj.insert("track_index".into(), json!(ti));
            } else if has_guid {
                obj.insert("track_guid".into(), object.get("track_guid").cloned().unwrap_or(Value::Null));
            } else {
                obj.insert("track_name".into(), object.get("track_name").cloned().unwrap_or(Value::Null));
            }
        };
        let selectors = ["all", "fx_index", "fx_indices"]
            .into_iter()
            .filter(|key| object.contains_key(*key))
            .collect::<Vec<_>>();
        if selectors.len() != 1 {
            return Err(format!(
                "{context} needs exactly one of: all, fx_index, fx_indices"
            ));
        }
        let allow_inst = object
            .get("include_instrument")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut extra = serde_json::Map::new();
        if allow_inst {
            extra.insert("include_instrument".into(), Value::Bool(true));
        }
        match selectors[0] {
            "all" if object.get("all") == Some(&Value::Bool(true)) => {
                let mut obj = serde_json::Map::new();
                put_sel(&mut obj);
                obj.insert("all".into(), json!(true));
                obj.extend(extra);
                normalized.push(Value::Object(obj));
            }
            "all" => return Err(format!("{context}: all must be true")),
            "fx_index" => {
                let fx_index = object
                    .get("fx_index")
                    .and_then(Value::as_i64)
                    .filter(|value| *value >= 0)
                    .ok_or_else(|| format!("{context}: fx_index must be an int >= 0"))?;
                let mut obj = serde_json::Map::new();
                put_sel(&mut obj);
                obj.insert("fx_indices".into(), json!([fx_index]));
                obj.extend(extra);
                normalized.push(Value::Object(obj));
            }
            _ => {
                let values = object
                    .get("fx_indices")
                    .and_then(Value::as_array)
                    .filter(|values| !values.is_empty())
                    .ok_or_else(|| {
                        format!("{context}: fx_indices must be a non-empty array of ints >= 0")
                    })?;
                let mut indices = values
                    .iter()
                    .map(|value| {
                        value.as_i64().filter(|value| *value >= 0).ok_or_else(|| {
                            format!("{context}: fx_indices must be a non-empty array of ints >= 0")
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                indices.sort_unstable_by(|left, right| right.cmp(left));
                indices.dedup();
                let mut obj = serde_json::Map::new();
                put_sel(&mut obj);
                obj.insert("fx_indices".into(), json!(indices));
                obj.extend(extra);
                normalized.push(Value::Object(obj));
            }
        }
    }
    Ok(Value::Array(normalized))
}

pub fn normalize_midi_notes(input: &Value) -> Result<Value, String> {
    let notes = decode_array_param(input, "notes")?;
    if notes.is_empty() {
        return Err("notes must be a non-empty JSON array".into());
    }
    if notes.len() > 10_000 {
        return Err(format!("Too many notes: {} (max 10000)", notes.len()));
    }
    let mut normalized = Vec::with_capacity(notes.len());
    for (index, note) in notes.iter().enumerate() {
        let context = format!("Note {index}");
        let Value::Object(object) = note else {
            return Err(format!("{context} must be an object"));
        };
        let integer = |key: &str, minimum: i64, maximum: i64, default: Option<i64>| {
            let value = match object.get(key) {
                Some(value) => value
                    .as_i64()
                    .filter(|value| *value >= minimum && *value <= maximum)
                    .ok_or_else(|| {
                        format!("{context}: {key} must be an integer {minimum}-{maximum}")
                    }),
                None if default.is_some() => Ok(default.unwrap()),
                None => Err(format!("{context} missing {key}")),
            }?;
            Ok::<i64, String>(value)
        };
        let pitch = integer("pitch", 0, 127, None)?;
        let velocity = integer("velocity", 1, 127, None)?;
        let channel = integer("channel", 0, 15, Some(0))?;
        let time = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .ok_or_else(|| format!("{context}: {key} must be a finite number >= 0"))
        };
        let start = time("start")?;
        let end = time("end")?;
        if end <= start {
            return Err(format!("{context}: end must be greater than start"));
        }
        normalized.push(json!({
            "pitch": pitch,
            "velocity": velocity,
            "channel": channel,
            "start": start,
            "end": end,
        }));
    }
    Ok(Value::Array(normalized))
}

pub fn normalize_track_delete_entries(encoded: &str) -> Result<String, String> {
    let parsed: Value = serde_json::from_str(encoded).map_err(|_| "Invalid entries JSON")?;
    let Value::Array(entries) = parsed else {
        return Err("entries must be a non-empty JSON array".into());
    };
    if entries.is_empty() {
        return Err("entries must be a non-empty JSON array".into());
    }
    if entries.len() > 200 {
        return Err(format!("Too many entries: {} (max 200)", entries.len()));
    }
    let mut normalized = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let context = format!("Entry {index}");
        let Value::Object(object) = entry else {
            return Err(format!("{context} must be an object"));
        };
        let selectors = ["all", "track_index", "track_indices"]
            .into_iter()
            .filter(|key| object.contains_key(*key))
            .collect::<Vec<_>>();
        if selectors.len() != 1 {
            return Err(format!(
                "{context} needs exactly one of: all, track_index, track_indices"
            ));
        }
        match selectors[0] {
            "all" if object.get("all") == Some(&Value::Bool(true)) => {
                normalized.push(json!({"all": true}));
            }
            "all" => return Err(format!("{context}: all must be true")),
            "track_index" => {
                let track_index = deletable_index(object.get("track_index"), &context)?;
                normalized.push(json!({"track_indices": [track_index]}));
            }
            "track_indices" => {
                let Some(values) = object.get("track_indices").and_then(Value::as_array) else {
                    return Err(format!(
                        "{context}: track_indices must be a non-empty array"
                    ));
                };
                if values.is_empty() {
                    return Err(format!(
                        "{context}: track_indices must be a non-empty array"
                    ));
                }
                let mut indices = values
                    .iter()
                    .map(|value| deletable_index(Some(value), &context))
                    .collect::<Result<Vec<_>, _>>()?;
                indices.sort_unstable_by(|left, right| right.cmp(left));
                indices.dedup();
                normalized.push(json!({"track_indices": indices}));
            }
            _ => unreachable!(),
        }
    }
    serde_json::to_string(&normalized).map_err(|error| error.to_string())
}

fn deletable_index(value: Option<&Value>, context: &str) -> Result<i64, String> {
    let Some(index) = value.and_then(Value::as_i64) else {
        return Err(format!("{context}: track index must be an int"));
    };
    if index == -1 {
        return Err(format!("{context}: the master track cannot be deleted"));
    }
    if index < 0 {
        return Err(format!("{context}: track index must be >= 0"));
    }
    Ok(index)
}

pub fn stem_track_indices(encoded: &str) -> Result<Vec<i64>, String> {
    if encoded.is_empty() {
        return Err("track_indices is required when source='stems'".into());
    }
    let parsed: Value = serde_json::from_str(encoded)
        .map_err(|error| format!("track_indices must be JSON array: {error}"))?;
    let Value::Array(values) = parsed else {
        return Err("track_indices must be a non-empty array".into());
    };
    if values.is_empty() {
        return Err("track_indices must be a non-empty array".into());
    }
    values
        .iter()
        .map(|value| {
            value
                .as_i64()
                .filter(|index| *index >= 0)
                .ok_or_else(|| "track_indices must contain non-negative integers".into())
        })
        .collect()
}

pub fn render_format_code(format: &str) -> Result<&'static str, String> {
    match format.to_lowercase().as_str() {
        "wav" => Ok("evaw"),
        "mp3" => Ok("l3pm"),
        "ogg" => Ok("vggo"),
        "flac" => Ok("calf"),
        "aiff" => Ok("ffia"),
        _ => Err("Format must be one of: aiff, flac, mp3, ogg, wav".into()),
    }
}

pub fn resolve_render_output(
    path: &str,
    source: &str,
    pattern: &str,
) -> Result<(String, String), String> {
    if source != "master" && source != "stems" {
        return Err("source must be 'master' or 'stems'".into());
    }
    let safe = safe_path(path)?;
    let directory = safe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let filename = safe
        .file_name()
        .ok_or_else(|| "Output path must include a filename".to_string())?
        .to_string_lossy()
        .into_owned();
    let render_pattern = if source == "stems" {
        if pattern.is_empty() {
            "$track"
        } else {
            pattern
        }
    } else {
        &filename
    };
    Ok((
        directory.to_string_lossy().into_owned(),
        render_pattern.into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_include_every_legacy_filter() {
        assert_eq!(FX_CATEGORIES.len(), 9);
        assert!(FX_CATEGORIES.contains(&"deesser"));
        assert!(FX_CATEGORIES.contains(&"multiband"));
    }

    #[test]
    fn delete_entries_are_strict_normalized_and_deduplicated() {
        let normalized = normalize_track_delete_entries(
            r#"[{"track_indices":[1,4,1,3]},{"track_index":0},{"all":true}]"#,
        )
        .unwrap();
        assert_eq!(
            normalized,
            r#"[{"track_indices":[4,3,1]},{"track_indices":[0]},{"all":true}]"#
        );
        for invalid in [
            "",
            "[]",
            "{}",
            r#"[{"all":false}]"#,
            r#"[{"track_index":-1}]"#,
            r#"[{"track_index":true}]"#,
            r#"[{"track_index":1.5}]"#,
            r#"[{"track_indices":[]}]"#,
        ] {
            assert!(
                normalize_track_delete_entries(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn fx_removal_entries_are_strictly_normalized_and_deduplicated() {
        let raw = json!([{"track_index":2,"fx_index":3},{"track_index":-1,"all":true},{"track_index":2,"fx_indices":[4,0,4]}]);
        let normalized = normalize_fx_remove_entries(&raw).unwrap();
        assert_eq!(normalized[0]["fx_indices"], json!([3]));
        assert_eq!(normalized[1], json!({"track_index": -1, "all": true}));
        assert_eq!(normalized[2]["fx_indices"], json!([4, 0]));
        let from_string = normalize_fx_remove_entries(&json!(raw.to_string())).unwrap();
        assert_eq!(from_string, normalized);
        for invalid in [
            json!("not-json"),
            json!([]),
            json!([{"fx_index":0}]),
            json!([{"track_index":0,"all":true,"fx_index":0}]),
            json!([{"track_index":0,"all":false}]),
            json!([{"track_index":0,"fx_index":0.5}]),
            json!([{"track_index":0,"fx_indices":[]}]),
            json!([{"track_index":-2,"fx_index":0}]),
        ] {
            assert!(normalize_fx_remove_entries(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn midi_note_batches_are_fully_validated_before_serialization() {
        let raw = json!([{"pitch":60,"velocity":100,"start":0,"end":0.5},{"pitch":64,"velocity":90,"start":0.5,"end":1,"channel":2}]);
        let notes = normalize_midi_notes(&raw).unwrap();
        assert_eq!(notes[0]["channel"], 0);
        assert_eq!(notes[1]["pitch"], 64);
        assert_eq!(normalize_midi_notes(&json!(raw.to_string())).unwrap(), notes);
        for invalid in [
            json!(""),
            json!([]),
            json!({}),
            json!([null]),
            json!([{"pitch":60,"velocity":100,"start":0,"end":0}]),
            json!([{"pitch":128,"velocity":100,"start":0,"end":1}]),
            json!([{"pitch":60,"velocity":0,"start":0,"end":1}]),
            json!([{"pitch":60,"velocity":100,"start":-1,"end":1}]),
            json!([{"pitch":60,"velocity":100,"start":0,"end":1,"channel":16}]),
            json!([{"pitch":60.5,"velocity":100,"start":0,"end":1}]),
        ] {
            assert!(normalize_midi_notes(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn item_batch_entries_are_validated_and_deletes_are_ordered_last() {
        let raw = json!([{"item_index":1,"delete":true},{"item_index":0,"volume_db":-3},{"item_index":4,"delete":true},{"item_index":2,"position":1.5,"fade_in":0.1}]);
        let ordered = normalize_items_apply_entries(&raw).unwrap();
        let indices = ordered
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["item_index"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(indices, [0, 2, 4, 1]);
        assert_eq!(ordered[0]["volume_db"], -3.0);
        assert_eq!(ordered[1]["fade_in"], 0.1);
        assert_eq!(
            normalize_items_apply_entries(&json!(raw.to_string())).unwrap(),
            ordered
        );
        for invalid in [
            json!(""),
            json!([]),
            json!({}),
            json!([null]),
            json!([{"volume_db":-3}]),
            json!([{"item_index":-1}]),
            json!([{"item_index":true}]),
            json!([{"item_index":0,"length":0}]),
            json!([{"item_index":0,"position":-1}]),
            json!([{"item_index":0,"fade_out":-1}]),
            json!([{"item_index":0,"mute":"yes"}]),
            json!([{"item_index":0,"move_to_track":-1}]),
            json!([{"item_index":0,"move_to_track":0.5}]),
            json!([{"item_index":0,"duplicate":"yes"}]),
            json!([{"item_index":0,"duplicate_track":-2}]),
            json!([{"item_index":0,"spacing_sec":-0.1}]),
        ] {
            assert!(normalize_items_apply_entries(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn template_names_cannot_escape_the_template_directory() {
        assert_eq!(
            safe_template_name("  Lead: (v2)/..  ").unwrap(),
            "Lead (v2)"
        );
        assert!(safe_template_name("/../").is_err());
    }

    #[test]
    fn export_validation_preserves_format_codes_and_stem_rules() {
        assert_eq!(render_format_code("WAV").unwrap(), "evaw");
        assert_eq!(render_format_code("flac").unwrap(), "calf");
        assert!(render_format_code("exe").is_err());
        assert_eq!(stem_track_indices("[0,2,4]").unwrap(), [0, 2, 4]);
        assert!(stem_track_indices("").is_err());
        assert!(stem_track_indices("[0,-1]").is_err());
        assert!(stem_track_indices("[0,true]").is_err());
    }

    #[test]
    fn paths_are_absolute_normalized_and_system_directories_are_blocked() {
        assert!(safe_path("").is_err());
        assert!(safe_path("relative/project.rpp").is_err());
        let root = std::env::temp_dir();
        let candidate = root.join("child").join("..").join("mix.wav");
        let resolved = safe_path(&candidate.to_string_lossy()).unwrap();
        assert_eq!(resolved.file_name().unwrap(), "mix.wav");
        #[cfg(target_os = "windows")]
        {
            let windows = env::var("SYSTEMROOT").unwrap_or_else(|_| r"C:\Windows".into());
            assert!(safe_path(&Path::new(&windows).join("output.wav").to_string_lossy()).is_err());
        }
    }
}

#[cfg(all(test, unix))]
mod wave6_symlink_tests {
    use super::*;

    #[test]
    fn safe_path_resolves_dangling_symlink_target_before_ancestor_canonicalization() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("dir_a");
        let dir_b = tmp.path().join("dir_b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        let link = dir_a.join("link");
        let target = dir_b.join("target.rpp");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let got = safe_path(link.to_str().unwrap()).unwrap();
        let canon_b = fs::canonicalize(&dir_b).unwrap();
        assert_eq!(
            got,
            canon_b.join("target.rpp"),
            "must resolve into symlink target dir, got {got:?}"
        );

        // Symlink loop must not hang.
        let l1 = dir_a.join("l1");
        let l2 = dir_a.join("l2");
        std::os::unix::fs::symlink(&l2, &l1).unwrap();
        std::os::unix::fs::symlink(&l1, &l2).unwrap();
        assert!(safe_path(l1.to_str().unwrap()).is_err());
    }
}
