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

const DEFAULT_MAX_RESULT_BYTES: usize = 65_536;
const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB per active segment before rotation
const DEFAULT_MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB (~1 GB) total across all journal segments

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
    state: Mutex<LoggerState>,
    max_result_bytes: usize,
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
        let logger = Self {
            path,
            state: Mutex::new(LoggerState {
                active_len,
                total_bytes,
            }),
            max_result_bytes,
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
        let logger = Self {
            path,
            state: Mutex::new(LoggerState {
                active_len,
                total_bytes,
            }),
            max_result_bytes: DEFAULT_MAX_RESULT_BYTES,
            max_file_bytes: max_file,
            max_total_bytes: max_total,
        };
        logger.sweep_total_budget().ok();
        logger
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn describe(&self) -> Value {
        json!({
            "path": self.path.to_string_lossy(),
            "format": "jsonl",
            "events": ["operation_started", "operation_finished"],
            "max_result_bytes": self.max_result_bytes,
            "max_file_bytes": self.max_file_bytes,
            "max_total_bytes": self.max_total_bytes,
            "rotation": "Active operations.jsonl rotates to operations-<timestamp>-<n>.jsonl when exceeding max_file_bytes; oldest rotated segments are deleted to keep all operations*.jsonl files <= max_total_bytes (startup sweep also runs).",
            "note": "Arguments and project snapshots are recorded for every tools/call; oversized results are stored as UTF-8 excerpts. Read logs via MCP tools get_operation_log and get_bridge_logs.",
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
        self.append(json!({
            "schema_version": 1,
            "event": event,
            "timestamp": timestamp(),
            "unix_time_ms": unix_time_ms(),
            "process_id": std::process::id(),
            "server": "stainless-reaper-mcp",
            "server_version": env!("CARGO_PKG_VERSION"),
            "details": details,
        }));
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
            "arguments": arguments,
            "request_meta": request_meta,
            "project_before": project_before,
        }));
        start
    }

    pub fn finish(&self, start: OperationStart, project_after: Value, outcome: Value) {
        let success = outcome_success(&outcome);
        let duration_ms = start.started_instant.elapsed().as_secs_f64() * 1000.0;
        let result_bytes = serde_json::to_vec(&outcome)
            .map(|bytes| bytes.len())
            .unwrap_or_default();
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
            "result_truncated": false,
        });
        if result_bytes > self.max_result_bytes {
            let encoded = serde_json::to_string(&outcome)
                .unwrap_or_else(|error| format!(r#"{{"result_serialization_error":"{error}"}}"#));
            let mut end = self.max_result_bytes.min(encoded.len());
            while !encoded.is_char_boundary(end) {
                end -= 1;
            }
            event["result_excerpt"] = Value::String(encoded[..end].to_owned());
            event["result_truncated"] = Value::Bool(true);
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

            // Rotate active segment before write if it would exceed max_file_bytes.
            if state.active_len > 0
                && state.active_len.saturating_add(line_bytes) > self.max_file_bytes
                && let Some(dir) = self.path.parent()
            {
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                for attempt in 0u32..100 {
                    let candidate = dir.join(format!("operations-{now_ms:013}-{attempt:04}.jsonl"));
                    if !candidate.exists() {
                        if fs::rename(&self.path, &candidate).is_ok() {
                            state.active_len = 0;
                        }
                        break;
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

fn is_journal_segment_name(name: &str) -> bool {
    name.starts_with("operations") && name.ends_with(".jsonl")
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

fn operation_kind(tool: &str) -> &'static str {
    match tool {
        "bridge_ping" | "bridge_get_status" => "diagnostic",
        "project_get_info"
        | "project_get_overview"
        | "project_get_change_count"
        | "project_get_notes"
        | "project_get_metadata"
        | "project_get_notes_info"
        | "transport_get_state"
        | "track_get_all"
        | "track_get_info"
        | "track_get_mixer_state"
        | "track_get_peak"
        | "selection_get_selected_tracks"
        | "selection_get_selected_items"
        | "selection_get_time"
        | "item_get_all"
        | "item_get_info"
        | "item_take_list"
        | "marker_get_all"
        | "tempo_list_markers"
        | "tempo_convert_position"
        | "render_get_metadata"
        | "fx_get_chain"
        | "fx_get_params"
        | "fx_get_preset"
        | "reaper_api_list"
        | "bridge_get_capabilities"
        | "reaper_guide"
        | "bridge_get_operation_log"
        | "bridge_get_logs"
        | "fx_get_instrument"
        | "fx_get_pin_mappings"
        | "fx_list_installed"
        | "track_get_instruments"
        | "midi_get_notes"
        | "midi_get_note_names"
        | "midi_count_events"
        | "midi_list_programs"
        | "send_get_all"
        | "send_get_routing_diagram"
        | "envelope_get_points"
        | "envelope_get"
        | "analyze_chop_set"
        | "analyze_score"
        | "script_list"
        | "track_template_list"
        | "fx_list_chains"
        | "fx_list_project_file"
        | "fx_list_presets"
        | "fx_eq_get_bands"
        | "fx_get_chunk"
        | "take_fx_get_list"
        | "take_fx_get_params"
        | "item_find_silence"
        | "midi_get_events"
        | "midi_summarize_by_bar"
        | "action_list"
        | "audio_scan_folder"
        | "audio_list_subfolders"
        | "loop_bpm_from_filenames"
        | "measure_loudness"
        | "measure_spectrum"
        | "measure_tracks"
        | "analyze_track"
        | "measure_compare_tracks"
        | "analyze_profile_track"
        | "drum_riff_grid"
        | "midi_list_inputs"
        | "project_get_undo_state"
        | "config_list_keys"
        | "config_get"
        | "config_backups" => "read_only",
        "project_new"
        | "project_open"
        | "project_save"
        | "project_save_as"
        | "project_backup"
        | "project_undo"
        | "project_redo"
        | "project_undo_group"
        | "project_set_notes"
        | "project_set_metadata"
        | "project_set_notes_info"
        | "project_set_grid"
        | "project_set_ripple_mode"
        | "transport_play"
        | "transport_stop"
        | "transport_pause"
        | "transport_record"
        | "transport_set_position"
        | "transport_set_bpm"
        | "transport_set_time_signature"
        | "transport_set_playrate"
        | "track_create"
        | "track_rename"
        | "track_set_volume"
        | "track_set_pan"
        | "track_set_mute"
        | "track_set_solo"
        | "track_set_record_arm"
        | "track_set_color"
        | "track_select"
        | "track_set_input"
        | "track_set_folder"
        | "track_delete_batch"
        | "track_freeze"
        | "track_unfreeze"
        | "track_template_save"
        | "track_template_apply"
        | "track_template_delete"
        | "item_select"
        | "item_split"
        | "item_split_at_transients"
        | "item_split_at_positions"
        | "item_duplicate"
        | "item_delete"
        | "item_move"
        | "item_move_to_track"
        | "item_set_length"
        | "item_set_volume"
        | "item_set_mute"
        | "item_set_fade"
        | "item_insert_media"
        | "item_create_midi"
        | "item_batch_apply"
        | "item_take_set_active"
        | "item_take_add"
        | "selection_set_time"
        | "selection_set_loop"
        | "selection_select_all_items"
        | "selection_deselect_all_items"
        | "selection_select_all_tracks"
        | "selection_deselect_all_tracks"
        | "midi_insert_note"
        | "midi_insert_notes_batch"
        | "midi_set_note"
        | "midi_delete_note"
        | "midi_select_notes"
        | "midi_delete_all_notes"
        | "midi_insert_program_change"
        | "midi_insert_cc"
        | "midi_sort"
        | "midi_set_item_extents"
        | "midi_quantize"
        | "midi_humanize"
        | "fx_remove_batch"
        | "fx_scan_params"
        | "fx_enable"
        | "fx_disable"
        | "fx_show_ui"
        | "fx_set_preset"
        | "fx_navigate_preset"
        | "fx_move"
        | "fx_rename"
        | "send_create"
        | "send_remove"
        | "send_set_volume"
        | "send_set_pan"
        | "send_set_mute"
        | "send_set_midi_channel"
        | "marker_add"
        | "marker_add_region"
        | "marker_edit"
        | "marker_delete"
        | "marker_go_to"
        | "marker_batch_apply"
        | "tempo_add_marker"
        | "tempo_edit_marker"
        | "tempo_delete_marker"
        | "tempo_clear_all"
        | "render_project"
        | "render_stems"
        | "render_region"
        | "render_regions"
        | "render_item_fx"
        | "render_set_metadata"
        | "envelope_add_points"
        | "envelope_delete_point"
        | "envelope_clear"
        | "envelope_arm"
        | "track_set_automation_mode"
        | "envelope_batch_apply"
        | "fx_add"
        | "fx_find"
        | "fx_set_param"
        | "fx_copy_to_track"
        | "fx_set_oversampling"
        | "fx_save_chain"
        | "fx_load_chain"
        | "fx_import_from_project"
        | "fx_eq_set_band"
        | "fx_parallel_compression"
        | "fx_sidechain_setup"
        | "fx_setup_chain"
        | "track_create_bus"
        | "fx_set_preferences"
        | "take_fx_add"
        | "take_fx_remove"
        | "take_fx_set_enabled"
        | "take_fx_set_param"
        | "item_take_delete"
        | "item_take_rename"
        | "item_take_explode"
        | "item_take_crop"
        | "track_select_comp_lane"
        | "item_take_set_pitch"
        | "item_take_set_playrate"
        | "item_reverse"
        | "item_normalize"
        | "item_glue"
        | "item_clipboard"
        | "item_remove_silence"
        | "item_add_reverse_reverb"
        | "item_insert_midi_file"
        | "item_delete_in_range"
        | "track_move"
        | "track_set_display"
        | "track_set_phase"
        | "track_set_width"
        | "track_set_channels"
        | "track_set_monitor"
        | "track_set_master_send"
        | "track_clear_peak_indicators"
        | "track_create_click"
        | "send_set_channels"
        | "send_edit"
        | "send_batch_create"
        | "track_batch_configure"
        | "midi_insert_cc_ramp"
        | "midi_insert_pitch_bend"
        | "midi_insert_pitch_bend_ramp"
        | "midi_insert_aftertouch"
        | "midi_insert_events_batch"
        | "midi_set_event"
        | "midi_delete_events"
        | "midi_transpose"
        | "midi_nudge"
        | "midi_ramp_velocity"
        | "midi_scale_velocity"
        | "midi_strum"
        | "midi_snap_to_scale"
        | "midi_stretch"
        | "midi_legato"
        | "midi_remove_overlaps"
        | "midi_rewrite_cc"
        | "midi_wipe_all"
        | "action_run"
        | "view_zoom"
        | "transport_set_metronome"
        | "transport_set_repeat"
        | "bridge_batch_execute"
        | "chop_pipeline"
        | "chop_to_chord_tones"
        | "chop_stack"
        | "compose_arrangement"
        | "compose_edit_section"
        | "compose_chords"
        | "compose_drum_pattern"
        | "compose_reset"
        | "compose_demo_project"
        | "loop_load"
        | "instrument_inventory"
        | "instrument_insert_audition"
        | "measure_verify_change"
        | "fx_tune_param"
        | "mix_recipe"
        | "mix_apply"
        | "drum_insert_groove"
        | "drum_humanize_take"
        | "compose_riff_insert"
        | "compose_band_jam"
        | "compose_song_plan"
        | "fx_link_midi_cc"
        | "audio_transcribe_drums"
        | "script_run"
        | "reaper_api_call"
        | "reaper_setup"
        | "config_set"
        | "config_restore" => "mutation",
        _ => "unknown",
    }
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
    payload.get("success").and_then(Value::as_bool) != Some(false)
        && payload.get("ok").and_then(Value::as_bool) != Some(false)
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
            "send_set_volume",
            "send_set_pan",
            "send_set_mute",
            "send_set_midi_channel",
        ] {
            assert_eq!(operation_kind(tool), "mutation", "{tool}");
        }
        assert_eq!(operation_kind("send_get_all"), "read_only");
        assert_eq!(operation_kind("send_get_routing_diagram"), "read_only");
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
    fn default_total_limit_is_one_gib() {
        let temp = tempfile::tempdir().unwrap();
        let logger = OperationLogger::new(temp.path().join("logs/operations.jsonl"));
        assert_eq!(logger.max_total_bytes, 1024 * 1024 * 1024);
        assert!(logger.max_file_bytes <= logger.max_total_bytes / 4);
        assert!(logger.describe()["max_total_bytes"] == json!(1024 * 1024 * 1024));
    }
}
