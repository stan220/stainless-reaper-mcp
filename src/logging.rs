use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

const DEFAULT_MAX_RESULT_BYTES: usize = 8_192; // 8 KiB default excerpt cap (was 64 KiB — dumped huge blobs into journal)
const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB per active segment before rotation
const DEFAULT_MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB total across all operations.jsonl segments
const MAX_LOG_ARGUMENTS_BYTES: usize = 8_192;
const CODE_INLINE_MAX_BYTES: usize = 2_048;
const LIFECYCLE_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub const SRM_LOG_MAX_RESULT_KEY: &str = "srm.log.max_result_bytes";

#[derive(Debug)]
struct LoggerState {
    active_len: u64,
    total_bytes: u64,
}

/// Append-only JSON Lines operation journal. Logging failures are deliberately
/// non-fatal: diagnostics must never change the outcome of a REAPER command.
#[derive(Debug)]
pub struct OperationLogger {
    path: PathBuf,
    lifecycle_path: PathBuf,
    settings_path: PathBuf,
    state: Mutex<LoggerState>,
    lifecycle_lock: Mutex<()>,
    max_result_bytes: std::sync::atomic::AtomicUsize,
    max_file_bytes: u64,
    max_total_bytes: u64,
}

#[derive(Debug)]
pub struct OperationStart {
    operation_id: Uuid,
    tool: String,
    mcp_request_id: Value,
    started_at: String,
    started_unix_ms: i64,
    started_instant: Instant,
}

impl OperationLogger {
    pub fn new(path: PathBuf) -> Self {
        let max_result_bytes = std::env::var("REAPER_UNIFIED_LOG_MAX_RESULT_BYTES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| (1024..=10_485_760).contains(value))
            .or_else(|| read_srm_max_result_bytes(&path))
            .unwrap_or(DEFAULT_MAX_RESULT_BYTES);
        let max_file_env = std::env::var("REAPER_UNIFIED_LOG_MAX_FILE_BYTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        let max_total_env = std::env::var("REAPER_UNIFIED_LOG_MAX_TOTAL_BYTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());
        Self::with_limits(path, max_result_bytes, max_file_env, max_total_env)
    }

    pub fn with_limits(
        path: PathBuf,
        max_result_bytes: usize,
        max_file_bytes_opt: Option<u64>,
        max_total_bytes_opt: Option<u64>,
    ) -> Self {
        let max_total_bytes = max_total_bytes_opt
            .unwrap_or(DEFAULT_MAX_TOTAL_BYTES)
            .max(256 * 1024);
        // Invariant: active segment never exceeds max_total/4, so budget is always
        // enforceable by deleting rotated archives without rewriting an active file.
        let max_file_bytes = max_file_bytes_opt
            .unwrap_or(DEFAULT_MAX_FILE_BYTES)
            .max(16 * 1024)
            .min(max_total_bytes / 4);

        let (active_len, total_bytes) = scan_journal_state(&path);
        let lifecycle_path = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("server_lifecycle.jsonl");
        let settings_path = srm_settings_file(&path);
        let logger = Self {
            path,
            lifecycle_path,
            settings_path,
            state: Mutex::new(LoggerState {
                active_len,
                total_bytes,
            }),
            lifecycle_lock: Mutex::new(()),
            max_result_bytes: std::sync::atomic::AtomicUsize::new(max_result_bytes),
            max_file_bytes,
            max_total_bytes,
        };
        // Startup sweep enforces the cap immediately, including pre-existing archives.
        let _ = logger.sweep_total_budget();
        logger
    }

    #[cfg(test)]
    pub fn with_test_limits(path: PathBuf, max_file_bytes: u64, max_total_bytes: u64) -> Self {
        let max_total = max_total_bytes.max(1024);
        let max_file = max_file_bytes.max(256).min(max_total / 4);
        let (active_len, total_bytes) = scan_journal_state(&path);
        let lifecycle_path = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("server_lifecycle.jsonl");
        let settings_path = srm_settings_file(&path);
        let logger = Self {
            path,
            lifecycle_path,
            settings_path,
            state: Mutex::new(LoggerState {
                active_len,
                total_bytes,
            }),
            lifecycle_lock: Mutex::new(()),
            max_result_bytes: std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_RESULT_BYTES),
            max_file_bytes: max_file,
            max_total_bytes: max_total,
        };
        logger.sweep_total_budget().ok();
        logger
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn max_result_bytes(&self) -> usize {
        self.max_result_bytes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_max_result_bytes(&self, value: usize) -> io::Result<()> {
        if !(1024..=10_485_760).contains(&value) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "max_result_bytes must be in 1024..10485760",
            ));
        }
        let mut map = std::fs::read_to_string(&self.settings_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        map.insert("log.max_result_bytes".into(), json!(value));
        if let Some(parent) = self.settings_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self
            .settings_path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        fs::write(&tmp, serde_json::to_vec_pretty(&Value::Object(map))?)?;
        if fs::rename(&tmp, &self.settings_path).is_err() {
            let _ = fs::remove_file(&self.settings_path);
            fs::rename(&tmp, &self.settings_path)?;
        }
        self.max_result_bytes
            .store(value, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    pub fn describe(&self) -> Value {
        json!({
            "path": self.path.to_string_lossy(),
            "lifecycle_path": self.lifecycle_path.to_string_lossy(),
            "settings_path": self.settings_path.to_string_lossy(),
            "format": "jsonl",
            "events": ["operation_started", "operation_finished"],
            "max_result_bytes": self.max_result_bytes(),
            "max_file_bytes": self.max_file_bytes,
            "max_total_bytes": self.max_total_bytes,
            "rotation": "Active operations.jsonl rotates to operations-<timestamp>-<n>.jsonl when exceeding max_file_bytes; oldest rotated segments are deleted to keep all operations*.jsonl files <= max_total_bytes (startup sweep also runs). server_started lifecycle records are written separately to server_lifecycle.jsonl.",
            "note": "Arguments and project snapshots are recorded for every tools/call with field-aware redaction of large chunk/state/code/base64 blobs and large arrays (cap ~8 KiB). Opaque blob results log result_bytes, result_sha256 and result_blob_summary instead of raw result_excerpt; other oversized results log UTF-8 excerpts capped at max_result_bytes (config_get/config_set key srm.log.max_result_bytes or REAPER_UNIFIED_LOG_MAX_RESULT_BYTES).",
        })
    }

    fn sweep_total_budget(&self) -> io::Result<u64> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        let mut archives: Vec<(String, u64)> = Vec::new();
        let mut total = 0u64;
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !is_journal_segment_name(&name) {
                    continue;
                }
                let p = entry.path();
                if p != self.path {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    archives.push((name, len));
                    total += len;
                }
            }
        }
        let active_len = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        total += active_len;
        // Sort archives chronologically by filename (timestamp-prefixed) and delete oldest first.
        archives.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, len) in archives {
            if total <= self.max_total_bytes {
                break;
            }
            let p = dir.join(name);
            if fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(len);
            }
        }
        Ok(total)
    }

    pub fn server_event(&self, event: &str, details: Value) {
        let record = json!({
            "schema_version": 1,
            "event": event,
            "timestamp": timestamp(),
            "unix_time_ms": unix_time_ms(),
            "process_id": std::process::id(),
            "server": "stainless-reaper-mcp",
            "server_version": env!("CARGO_PKG_VERSION"),
            "details": details,
        });
        let res = (|| -> io::Result<()> {
            let mut encoded = serde_json::to_vec(&record)?;
            encoded.push(b'\n');
            let _guard = self
                .lifecycle_lock
                .lock()
                .map_err(|_| io::Error::other("lifecycle log mutex poisoned"))?;
            if let Some(parent) = self.lifecycle_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let cur_len = fs::metadata(&self.lifecycle_path)
                .map(|m| m.len())
                .unwrap_or(0);
            if cur_len > 0 && cur_len.saturating_add(encoded.len() as u64) > LIFECYCLE_MAX_BYTES {
                let rotated = self
                    .lifecycle_path
                    .with_file_name("server_lifecycle.1.jsonl");
                let _ = fs::remove_file(&rotated);
                let _ = fs::rename(&self.lifecycle_path, &rotated);
            }
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.lifecycle_path)?;
            f.write_all(&encoded)?;
            f.flush()?;
            Ok(())
        })();
        if let Err(error) = res {
            tracing::warn!(path = %self.lifecycle_path.display(), %error, "Could not append server lifecycle log");
        }
    }

    pub fn begin(
        &self,
        tool: &str,
        arguments: Value,
        request_meta: Value,
        mcp_request_id: Value,
        project_before: Value,
    ) -> OperationStart {
        let started_at = timestamp();
        let started_unix_ms = unix_time_ms();
        let start = OperationStart {
            operation_id: Uuid::new_v4(),
            tool: tool.to_owned(),
            mcp_request_id: mcp_request_id.clone(),
            started_at: started_at.clone(),
            started_unix_ms,
            started_instant: Instant::now(),
        };
        self.append(json!({
            "schema_version": 1,
            "event": "operation_started",
            "timestamp": started_at,
            "unix_time_ms": started_unix_ms,
            "operation_id": start.operation_id,
            "mcp_request_id": mcp_request_id,
            "process_id": std::process::id(),
            "server": "stainless-reaper-mcp",
            "server_version": env!("CARGO_PKG_VERSION"),
            "tool": tool,
            "operation_kind": operation_kind(tool),
            "arguments": redact_arguments_for_log(&arguments),
            "request_meta": request_meta,
            "project_before": project_before,
        }));
        start
    }

    pub fn finish(&self, start: OperationStart, project_after: Value, outcome: Value) {
        let success = outcome_success(&outcome);
        let duration_ms = start.started_instant.elapsed().as_secs_f64() * 1000.0;
        let encoded = serde_json::to_string(&outcome)
            .unwrap_or_else(|error| format!(r#"{{"result_serialization_error":"{error}"}}"#));
        let result_bytes = encoded.len();
        let result_sha = sha256_hex(encoded.as_bytes());
        let max_result = self.max_result_bytes();
        let blob_summary = if result_bytes > max_result {
            blob_result_summary(&outcome, &start.tool)
        } else {
            None
        };
        let mut event = json!({
            "schema_version": 1,
            "event": "operation_finished",
            "timestamp": timestamp(),
            "unix_time_ms": unix_time_ms(),
            "started_at": start.started_at,
            "started_unix_ms": start.started_unix_ms,
            "duration_ms": duration_ms,
            "operation_id": start.operation_id,
            "mcp_request_id": start.mcp_request_id,
            "process_id": std::process::id(),
            "server": "stainless-reaper-mcp",
            "server_version": env!("CARGO_PKG_VERSION"),
            "tool": start.tool,
            "success": success,
            "project_after": project_after,
            "result_bytes": result_bytes,
            "result_sha256": result_sha,
            "result_truncated": false,
        });
        if result_bytes > max_result {
            event["result_truncated"] = Value::Bool(true);
            if let Some(summary) = blob_summary {
                event["result_blob_summary"] = summary;
            } else {
                let mut end = max_result.min(encoded.len());
                while !encoded.is_char_boundary(end) {
                    end -= 1;
                }
                event["result_excerpt"] = Value::String(encoded[..end].to_owned());
            }
        } else {
            event["result"] = outcome;
        }
        self.append(event);
    }

    fn append(&self, event: Value) {
        let result = (|| -> io::Result<()> {
            let mut encoded = serde_json::to_vec(&event).map_err(io::Error::other)?;
            encoded.push(b'\n');
            let line_bytes = encoded.len() as u64;
            let mut state = self
                .state
                .lock()
                .map_err(|_| io::Error::other("operation log mutex is poisoned"))?;

            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }

            state.active_len = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);

            // Rotate active segment before write if it would exceed max_file_bytes.
            if state.active_len > 0
                && state.active_len.saturating_add(line_bytes) > self.max_file_bytes
                && let Some(dir) = self.path.parent()
            {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                for _attempt in 0u32..100 {
                    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let candidate = dir.join(format!(
                        "operations-{now_ms:013}-{}-{seq:06}.jsonl",
                        std::process::id()
                    ));
                    if !candidate.exists() {
                        match fs::rename(&self.path, &candidate) {
                            Ok(()) => {
                                state.active_len = 0;
                                break;
                            }
                            Err(_) => continue,
                        }
                    }
                }
            }

            // Keep cached counters aligned if other server instances also append to the file.
            let disk_active = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            if disk_active != state.active_len {
                state.active_len = disk_active;
            }

            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            file.write_all(&encoded)?;
            file.flush()?;
            state.active_len = state.active_len.saturating_add(line_bytes);
            state.total_bytes = state.total_bytes.saturating_add(line_bytes);

            if state.total_bytes > self.max_total_bytes {
                let swept_total = self.sweep_total_budget()?;
                state.total_bytes = swept_total;
                state.active_len = fs::metadata(&self.path)
                    .map(|m| m.len())
                    .unwrap_or(state.active_len);
            }
            Ok(())
        })();
        if let Err(error) = result {
            tracing::warn!(
                path = %self.path.display(),
                %error,
                "Could not append REAPER operation log"
            );
        }
    }
}

pub fn srm_settings_file(log_path: &Path) -> PathBuf {
    log_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("srm_server_settings.json")
}

pub fn read_srm_max_result_bytes(log_path: &Path) -> Option<usize> {
    let raw = fs::read_to_string(srm_settings_file(log_path)).ok()?;
    let v = serde_json::from_str::<Value>(&raw).ok()?;
    v.get("log.max_result_bytes")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| (1024..=10_485_760).contains(n))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn omitted_value(s: &str) -> Value {
    json!({
        "omitted_bytes": s.len(),
        "sha256": sha256_hex(s.as_bytes()),
        "preview": s.chars().take(160).collect::<String>(),
    })
}

fn redact_log_inner(value: &Value, key: Option<&str>, depth: usize) -> Value {
    if depth > 24 {
        return json!({"omitted_deep_nesting": true});
    }
    match value {
        Value::String(s) => {
            let k = key.unwrap_or("");
            let opaque_key = matches!(k, "chunk" | "chunk_base64" | "data_base64" | "state");
            let redact = (opaque_key && s.len() > 64)
                || (k == "code" && s.len() > CODE_INLINE_MAX_BYTES)
                || s.len() > 32_768;
            if redact {
                omitted_value(s)
            } else {
                value.clone()
            }
        }
        Value::Array(arr) => {
            let array_key = matches!(
                key,
                Some("notes" | "events" | "commands" | "entries" | "calls")
            );
            if array_key && arr.len() > 32 {
                let preview: Vec<Value> = arr
                    .iter()
                    .take(2)
                    .map(|x| redact_log_inner(x, None, depth + 1))
                    .collect();
                json!({"count": arr.len(), "preview_first": preview})
            } else {
                Value::Array(
                    arr.iter()
                        .map(|x| redact_log_inner(x, None, depth + 1))
                        .collect(),
                )
            }
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_log_inner(v, Some(k.as_str()), depth + 1)))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub(crate) fn redact_arguments_for_log(arguments: &Value) -> Value {
    let redacted = redact_log_inner(arguments, None, 0);
    let encoded = serde_json::to_string(&redacted).unwrap_or_default();
    if encoded.len() <= MAX_LOG_ARGUMENTS_BYTES {
        return redacted;
    }
    let mut prefix: String = encoded.chars().take(6_000).collect();
    loop {
        let candidate = json!({
            "__truncated__": true,
            "redacted_json_bytes": encoded.len(),
            "sha256": sha256_hex(encoded.as_bytes()),
            "preview_json_prefix": prefix,
        });
        let size = serde_json::to_vec(&candidate)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if size <= MAX_LOG_ARGUMENTS_BYTES || prefix.is_empty() {
            return candidate;
        }
        let half = prefix.chars().count() / 2;
        prefix = prefix.chars().take(half).collect();
    }
}

fn blob_result_summary(outcome: &Value, tool: &str) -> Option<Value> {
    let text = outcome
        .get("content")?
        .as_array()?
        .first()?
        .get("text")?
        .as_str()?;
    let inner: Value = serde_json::from_str(text).ok()?;
    let d = inner.get("data");
    let chunk_str = d.and_then(|x| x.get("chunk")).and_then(Value::as_str);
    let b64_str = d
        .and_then(|x| x.get("chunk_base64"))
        .and_then(Value::as_str);
    let has_large_chunk = chunk_str.or(b64_str).is_some_and(|s| s.len() > 4096);
    let blob_tool = matches!(
        tool,
        "fx_get_chunk" | "fx_export_state" | "fx_set_chunk" | "fx_import_state" | "fx_set_state"
    );
    if !blob_tool && !has_large_chunk {
        return None;
    }
    let bytes = d
        .and_then(|x| x.get("chunk_byte_length"))
        .and_then(Value::as_u64)
        .or_else(|| d.and_then(|x| x.get("bytes")).and_then(Value::as_u64))
        .or_else(|| chunk_str.map(|s| s.len() as u64))
        .or_else(|| b64_str.map(|s| s.len() as u64))
        .unwrap_or(0);
    Some(json!({
        "fx_name": d.and_then(|x| x.get("fx_name").or_else(|| x.get("name"))).cloned().unwrap_or(Value::Null),
        "track_index": d.and_then(|x| x.get("track_index")).cloned().unwrap_or(Value::Null),
        "fx_index": d.and_then(|x| x.get("fx_index")).cloned().unwrap_or(Value::Null),
        "bytes": bytes,
        "chunk_sha256": chunk_str.or(b64_str).map(|s| sha256_hex(s.as_bytes())),
        "omitted_raw_chunk_excerpt": true,
    }))
}

pub(crate) fn is_journal_segment_name(name: &str) -> bool {
    let Some(inner) = name
        .strip_prefix("operations-")
        .and_then(|s| s.strip_suffix(".jsonl"))
    else {
        return false;
    };
    !inner.is_empty()
        && inner.chars().all(|c| c.is_ascii_digit() || c == '-')
        && inner.chars().any(|c| c.is_ascii_digit())
}

fn scan_journal_state(active_path: &Path) -> (u64, u64) {
    let active_len = fs::metadata(active_path).map(|m| m.len()).unwrap_or(0);
    let mut total = active_len;
    if let Some(dir) = active_path.parent()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.filter_map(|e| e.ok()) {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if p != active_path && is_journal_segment_name(&name) {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    (active_len, total)
}

pub fn operation_kind(tool: &str) -> &'static str {
    match tool {
        "bridge_ping" | "bridge_get_status" => "diagnostic",
        "action_list"
        | "compare_audio_files"
        | "mix_stems_offline"
        | "analyze_chop_set"
        | "analyze_file"
        | "analyze_profile_track"
        | "analyze_score"
        | "analyze_track"
        | "audio_list_subfolders"
        | "audio_scan_folder"
        | "bridge_get_capabilities"
        | "bridge_get_logs"
        | "bridge_get_operation_log"
        | "config_backups"
        | "config_get"
        | "config_list_keys"
        | "audio_detect_bpm_file"
        | "drum_riff_grid"
        | "envelope_evaluate"
        | "envelope_get"
        | "envelope_get_points"
        | "fx_eq_get_bands"
        | "fx_get_chain"
        | "fx_get_chunk"
        | "fx_export_state"
        | "fx_get_instrument"
        | "fx_get_params"
        | "fx_envelope_evaluate"
        | "fx_get_pin_mappings"
        | "fx_get_preset"
        | "fx_list_chains"
        | "fx_list_installed"
        | "fx_list_presets"
        | "fx_list_project_file"
        | "instrument_drum_map"
        | "item_find_silence"
        | "item_get_all"
        | "item_get_info"
        | "item_take_list"
        | "loop_bpm_from_filenames"
        | "marker_get_all"
        | "measure_compare_to_reference"
        | "measure_compare_tracks"
        | "measure_dynamics"
        | "measure_loudness"
        | "measure_spectrum"
        | "measure_spectrum_bands"
        | "measure_stereo_width"
        | "measure_tracks"
        | "midi_analyze_harmony"
        | "midi_count_events"
        | "midi_get_events"
        | "midi_get_note_names"
        | "midi_get_notes"
        | "midi_list_inputs"
        | "midi_list_programs"
        | "midi_summarize_by_bar"
        | "project_get_info"
        | "project_get_structure"
        | "track_job_status"
        | "project_read"
        | "reaper_api_list"
        | "reaper_guide"
        | "reaper_tool_describe"
        | "reaper_tool_search"
        | "render_get_metadata"
        | "script_list"
        | "script_inspect"
        | "project_list_open"
        | "selection_read"
        | "send_get_all"
        | "send_get_routing_diagram"
        | "take_fx_get_list"
        | "take_fx_get_params"
        | "tempo_convert_position"
        | "tempo_list_markers"
        | "track_read"
        | "track_template_list"
        | "transport_get_state" => "read_only",
        "action_run"
        | "audio_transcribe_drums"
        | "bridge_batch_execute"
        | "chop_pipeline"
        | "chop_stack"
        | "chop_to_chord_tones"
        | "compose_arrangement"
        | "compose_band_jam"
        | "compose_chords"
        | "compose_demo_project"
        | "compose_drum_pattern"
        | "compose_edit_section"
        | "compose_reset"
        | "compose_riff_insert"
        | "compose_song_plan"
        | "config_restore"
        | "config_set"
        | "drum_humanize_take"
        | "drum_insert_groove"
        | "envelope_add_points"
        | "envelope_arm"
        | "envelope_batch_apply"
        | "envelope_clear"
        | "envelope_delete_point"
        | "fx_add"
        | "fx_copy_to_track"
        | "fx_disable"
        | "fx_enable"
        | "fx_eq_set_band"
        | "fx_envelope_delete"
        | "fx_batch_set_params"
        | "fx_find"
        | "fx_import_from_project"
        | "fx_link_midi_cc"
        | "fx_load_chain"
        | "fx_move"
        | "fx_navigate_preset"
        | "fx_parallel_compression"
        | "fx_remove_batch"
        | "fx_rename"
        | "fx_save_chain"
        | "fx_scan_params"
        | "fx_set_oversampling"
        | "fx_set_param"
        | "fx_set_preferences"
        | "fx_set_preset"
        | "fx_setup_chain"
        | "fx_show_ui"
        | "fx_sidechain_setup"
        | "fx_tune_param"
        | "fx_tune_multi"
        | "instrument_insert_audition"
        | "instrument_inventory"
        | "item_add_reverse_reverb"
        | "item_batch_apply"
        | "item_clipboard"
        | "item_create_midi"
        | "item_delete"
        | "item_delete_in_range"
        | "item_duplicate"
        | "item_glue"
        | "item_insert_media"
        | "item_insert_midi_file"
        | "item_move"
        | "item_move_to_track"
        | "item_normalize"
        | "item_remove_silence"
        | "item_reverse"
        | "item_select"
        | "item_set_fade"
        | "item_set_length"
        | "item_set_mute"
        | "item_set_volume"
        | "item_split"
        | "item_split_at_positions"
        | "item_split_at_transients"
        | "item_take_edit"
        | "loop_load"
        | "marker_add"
        | "marker_add_region"
        | "marker_batch_apply"
        | "marker_delete"
        | "marker_edit"
        | "marker_go_to"
        | "measure_verify_change"
        | "midi_delete_all_notes"
        | "midi_delete_events"
        | "midi_delete_note"
        | "midi_humanize"
        | "midi_insert_aftertouch"
        | "midi_insert_cc"
        | "midi_insert_cc_ramp"
        | "midi_insert_events_batch"
        | "midi_insert_note"
        | "midi_insert_notes_batch"
        | "midi_insert_pitch_bend"
        | "midi_insert_pitch_bend_ramp"
        | "midi_insert_program_change"
        | "midi_legato"
        | "midi_nudge"
        | "midi_quantize"
        | "midi_ramp_velocity"
        | "midi_remove_overlaps"
        | "midi_rewrite_cc"
        | "midi_scale_velocity"
        | "midi_select_notes"
        | "midi_set_event"
        | "midi_set_item_extents"
        | "midi_set_note"
        | "midi_snap_to_scale"
        | "midi_sort"
        | "midi_stretch"
        | "midi_strum"
        | "midi_transpose"
        | "midi_wipe_all"
        | "mix_apply"
        | "mix_recipe"
        | "project_backup"
        | "project_new"
        | "project_open"
        | "project_redo"
        | "project_save"
        | "project_save_as"
        | "project_set_grid"
        | "project_set_metadata"
        | "project_set_notes"
        | "project_set_notes_info"
        | "project_set_ripple_mode"
        | "project_undo"
        | "project_undo_group"
        | "reaper_api_call"
        | "reaper_setup"
        | "reaper_tool_call"
        | "render_item_fx"
        | "render_project"
        | "render_region"
        | "render_regions"
        | "render_set_metadata"
        | "render_stems"
        | "script_run"
        | "bridge_run_script_file"
        | "selection_write"
        | "send_batch_create"
        | "send_create"
        | "send_edit"
        | "send_remove"
        | "take_fx_add"
        | "take_fx_remove"
        | "take_fx_set_enabled"
        | "take_fx_set_param"
        | "tempo_add_marker"
        | "tempo_clear_all"
        | "tempo_delete_marker"
        | "tempo_edit_marker"
        | "track_batch_configure"
        | "track_clear_peak_indicators"
        | "track_create"
        | "track_create_bus"
        | "track_create_click"
        | "track_delete_batch"
        | "track_freeze"
        | "track_move"
        | "track_select"
        | "track_select_comp_lane"
        | "track_template_apply"
        | "track_template_delete"
        | "track_template_save"
        | "track_unfreeze"
        | "track_write"
        | "transport_control"
        | "view_zoom"
        | "mastering_apply"
        | "midi_replace_range"
        | "render_spectrogram" => "mutation",
        _ => "mutation",
    }
}

pub fn is_read_only_tool(tool: &str) -> bool {
    matches!(operation_kind(tool), "read_only" | "diagnostic")
}

fn outcome_success(outcome: &Value) -> bool {
    if outcome.get("isError").and_then(Value::as_bool) == Some(true)
        || outcome.get("mcp_error").is_some()
    {
        return false;
    }
    let Some(text) = outcome
        .get("content")
        .and_then(Value::as_array)
        .and_then(|content| content.first())
        .and_then(|content| content.get("text"))
        .and_then(Value::as_str)
    else {
        return true;
    };
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return true;
    };
    let clean_skip = payload.get("skipped").and_then(Value::as_bool) == Some(true)
        && payload.get("success").and_then(Value::as_bool) == Some(true);
    clean_skip
        || (payload.get("success").and_then(Value::as_bool) != Some(false)
            && payload.get("ok").and_then(Value::as_bool) != Some(false))
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn unix_time_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_contains_start_finish_arguments_project_and_result() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("logs").join("operations.jsonl");
        let logger = OperationLogger::new(path.clone());
        let start = logger.begin(
            "track_set_volume",
            json!({"track_index": 1, "volume_db": -6.0}),
            Value::Null,
            json!(42),
            json!({"project_name": "before.rpp", "project_change_count": 10}),
        );
        logger.finish(
            start,
            json!({"project_name": "after.rpp", "project_change_count": 11}),
            json!({"content": [{"type": "text", "text": "{\"success\":true,\"data\":{\"volume_db\":-6}}"}], "isError": false}),
        );
        let raw = std::fs::read_to_string(path).unwrap();
        let lines = raw
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["event"], "operation_started");
        assert_eq!(lines[0]["operation_kind"], "mutation");
        assert_eq!(lines[0]["arguments"]["track_index"], 1);
        assert_eq!(lines[0]["project_before"]["project_name"], "before.rpp");
        assert_eq!(lines[1]["event"], "operation_finished");
        assert_eq!(lines[1]["success"], true);
        assert_eq!(lines[1]["project_after"]["project_change_count"], 11);
        assert_eq!(lines[0]["operation_id"], lines[1]["operation_id"]);
        assert!(lines[1]["duration_ms"].as_f64().unwrap() >= 0.0);
    }

    #[test]
    fn reaper_api_tools_have_expected_operation_kinds() {
        assert_eq!(operation_kind("reaper_api_list"), "read_only");
        assert_eq!(operation_kind("bridge_get_capabilities"), "read_only");
        assert_eq!(operation_kind("reaper_guide"), "read_only");
        assert_eq!(operation_kind("bridge_get_operation_log"), "read_only");
        assert_eq!(operation_kind("bridge_get_logs"), "read_only");
        assert_eq!(operation_kind("reaper_api_call"), "mutation");
        assert_eq!(operation_kind("reaper_setup"), "mutation");
        assert_eq!(operation_kind("config_list_keys"), "read_only");
        assert_eq!(operation_kind("config_get"), "read_only");
        assert_eq!(operation_kind("config_backups"), "read_only");
        assert_eq!(operation_kind("config_set"), "mutation");
        assert_eq!(operation_kind("config_restore"), "mutation");
    }

    #[test]
    fn send_tools_have_expected_operation_kinds() {
        for tool in [
            "send_create",
            "send_remove",
            "send_edit",
            "send_batch_create",
            "track_write",
        ] {
            assert_eq!(operation_kind(tool), "mutation", "{tool}");
        }
        assert_eq!(operation_kind("send_get_all"), "read_only");
        assert_eq!(operation_kind("send_get_routing_diagram"), "read_only");
        assert_eq!(operation_kind("project_get_structure"), "read_only");
        for tool in [
            "track_freeze_batch",
            "track_unfreeze_batch",
            "fx_batch_add",
            "fx_batch_set_enabled",
            "fx_batch_set_preset",
            "send_batch_edit",
            "send_batch_delete",
            "tempo_batch_apply",
        ] {
            assert_eq!(operation_kind(tool), "mutation", "{tool}");
        }
    }

    #[test]
    fn journal_marks_tool_failures_and_truncates_large_results() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operations.jsonl");
        let logger = OperationLogger::new(path.clone());
        let start = logger.begin(
            "project_open",
            json!({"path": "relative.rpp"}),
            Value::Null,
            json!("request-1"),
            json!({}),
        );
        logger.finish(
            start,
            json!({}),
            json!({
                "content": [{"type": "text", "text": "x".repeat(DEFAULT_MAX_RESULT_BYTES + 100)}],
                "isError": true,
            }),
        );
        let raw = std::fs::read_to_string(path).unwrap();
        let finish = raw
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["event"] == "operation_finished")
            .unwrap();
        assert_eq!(finish["success"], false);
        assert_eq!(finish["result_truncated"], true);
        assert!(finish.get("result").is_none());
        assert!(finish["result_excerpt"].as_str().unwrap().len() <= DEFAULT_MAX_RESULT_BYTES);
    }

    fn journal_dir_bytes(dir: &Path) -> (u64, usize) {
        let mut bytes = 0u64;
        let mut count = 0usize;
        for entry in fs::read_dir(dir).unwrap().filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_journal_segment_name(&name) {
                bytes += entry.metadata().unwrap().len();
                count += 1;
            }
        }
        (bytes, count)
    }

    #[test]
    fn rotation_keeps_total_journal_under_cap_and_rotates_oldest() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("logs").join("operations.jsonl");
        // Small limits via internal test helper (bypassing env min clamp): use with_limits_test.
        let logger = OperationLogger::with_test_limits(path.clone(), 400, 2_500);
        for i in 0..120 {
            logger.append(json!({
                "event": "operation_started",
                "operation_id": format!("op-{i}"),
                "tool": "track_set_volume",
                "operation_kind": "mutation",
                "unix_time_ms": i,
                "arguments": {"track_index": 0, "volume_db": -i, "pad": "x".repeat(150)},
            }));
            let (bytes, _) = journal_dir_bytes(path.parent().unwrap());
            assert!(
                bytes <= 2_500,
                "journal total {bytes} exceeded 2500 byte cap at iter {i}"
            );
        }
        let (final_bytes, file_count) = journal_dir_bytes(path.parent().unwrap());
        assert!(file_count > 1, "expected rotated archive files to exist");
        assert!(path.exists(), "active operations.jsonl must still exist");
        assert!(final_bytes <= 2_500);

        // Startup sweep with pre-existing oversized archives also enforces budget immediately.
        for n in 0..8 {
            fs::write(
                temp.path()
                    .join("logs")
                    .join(format!("operations-000000000000{n}-0000.jsonl")),
                vec![b'a'; 900],
            )
            .unwrap();
        }
        let logger2 = OperationLogger::with_test_limits(path.clone(), 400, 2_500);
        let (swept_bytes, _) = journal_dir_bytes(path.parent().unwrap());
        assert!(
            swept_bytes <= 2_500,
            "startup sweep left {swept_bytes} > 2500"
        );
        assert!(path.exists());
        drop(logger2);
    }

    #[test]
    fn default_total_limit_is_256_mib() {
        let temp = tempfile::tempdir().unwrap();
        let logger = OperationLogger::new(temp.path().join("logs/operations.jsonl"));
        assert_eq!(logger.max_total_bytes, 256 * 1024 * 1024);
        assert!(logger.max_file_bytes <= logger.max_total_bytes / 4);
        assert!(logger.describe()["max_total_bytes"] == json!(256 * 1024 * 1024));
    }

    #[test]
    fn blob_results_and_large_arguments_are_redacted_and_lifecycle_separate() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("logs").join("operations.jsonl");
        let logger = OperationLogger::new(path.clone());

        logger.server_event("server_started", json!({"pid": 1234}));
        let huge_b64 = "A".repeat(120_000);
        let big_code = "print('hello')\n".repeat(3000);
        let notes: Vec<Value> = (0..500)
            .map(|i| json!({"pitch": 60 + (i % 12), "velocity": 100, "start": i}))
            .collect();
        let start = logger.begin(
            "fx_set_chunk",
            json!({"track_index": 3, "fx_index": 0, "chunk_base64": huge_b64, "code": big_code, "notes": notes}),
            Value::Null, json!(1), json!({}),
        );
        let chunk_txt = format!("<VST test>\n{}", "Z".repeat(110_000));
        let outcome = json!({
            "content": [{"type": "text", "text": json!({"success": true, "data": {"fx_name": "VST3i: Addictive Drums 2", "track_index": 3, "fx_index": 0, "chunk_byte_length": 110_100, "chunk": chunk_txt}}).to_string()}],
            "isError": false,
        });
        logger.finish(start, json!({}), outcome);

        let raw = fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines.len(),
            2,
            "operations.jsonl must contain ONLY operation_started/finished (server_started separated): {lines:?}"
        );
        assert!(lines.iter().all(|l| matches!(
            l["event"].as_str(),
            Some("operation_started" | "operation_finished")
        )));

        let started = &lines[0];
        assert_eq!(started["arguments"]["track_index"], json!(3));
        assert!(
            started["arguments"]["chunk_base64"].is_object(),
            "chunk_base64 must be redacted to summary object: {}",
            started["arguments"]["chunk_base64"]
                .as_str()
                .map(|s| s.len())
                .unwrap_or(0)
        );
        assert_eq!(
            started["arguments"]["chunk_base64"]["omitted_bytes"],
            json!(120_000)
        );
        assert!(
            started["arguments"]["chunk_base64"]["sha256"]
                .as_str()
                .is_some_and(|s| s.len() == 64)
        );
        assert!(
            started["arguments"]["code"].is_object(),
            "code > 2 KB must be redacted"
        );
        assert_eq!(started["arguments"]["notes"]["count"], json!(500));
        assert_eq!(
            started["arguments"]["notes"]["preview_first"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        assert!(serde_json::to_vec(&started["arguments"]).unwrap().len() <= 8192);

        let fin = &lines[1];
        assert!(
            fin.get("result_excerpt").is_none(),
            "fx chunk result must not dump raw chunk excerpt: len={}",
            fin["result_excerpt"].as_str().map(str::len).unwrap_or(0)
        );
        assert!(fin.get("result").is_none());
        assert!(fin["result_sha256"].as_str().is_some_and(|s| s.len() == 64));
        assert_eq!(fin["result_blob_summary"]["fx_index"], json!(0));
        assert_eq!(fin["result_blob_summary"]["track_index"], json!(3));
        assert!(fin["result_blob_summary"]["bytes"].as_u64().is_some());
        assert!(
            serde_json::to_vec(fin).unwrap().len() < 4096,
            "finish line for 110KB chunk must be tiny"
        );

        // Short code stays readable as plain string.
        let s2 = logger.begin(
            "script_run",
            json!({"code": "return 1"}),
            Value::Null,
            json!(2),
            json!({}),
        );
        logger.finish(
            s2,
            json!({}),
            json!({"content":[{"type":"text","text":"{\"success\":true}"}],"isError":false}),
        );
        let raw2 = fs::read_to_string(&path).unwrap();
        let last_op: Value = serde_json::from_str(raw2.lines().nth(2).unwrap()).unwrap();
        assert_eq!(last_op["arguments"]["code"], json!("return 1"));

        // Lifecycle file exists and query_operation_log still surfaces server_started in recent_server_events.
        let lifecycle = path.parent().unwrap().join("server_lifecycle.jsonl");
        assert!(lifecycle.exists(), "server_lifecycle.jsonl must exist");
        let q = crate::logs::query_operation_log(&path, &crate::logs::OperationLogQuery::default());
        let se = q["recent_server_events"].as_array().unwrap();
        assert!(
            se.iter().any(|e| e["event"] == json!("server_started")),
            "recent_server_events must merge server_lifecycle.jsonl: {se:?}"
        );
    }
}

#[cfg(test)]
mod wave6_journal_tests {
    use super::*;

    #[test]
    fn segment_predicate_never_matches_active_or_unrelated_files_and_sweep_preserves_them() {
        assert!(is_journal_segment_name(
            "operations-0000000000010-0000.jsonl"
        ));
        assert!(!is_journal_segment_name("operations.jsonl"));
        assert!(!is_journal_segment_name("operations-notes.jsonl"));
        assert!(!is_journal_segment_name("operations-notes-1.jsonl"));

        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        let notes = logs.join("operations-notes.jsonl");
        fs::write(&notes, vec![b'x'; 50_000]).unwrap();
        let path = logs.join("operations.jsonl");
        fs::write(&path, vec![b'y'; 20_000]).unwrap();
        let _logger = OperationLogger::with_test_limits(path, 1000, 3000);
        assert!(
            notes.exists(),
            "unrelated operations-notes.jsonl must never be swept"
        );
    }
}
