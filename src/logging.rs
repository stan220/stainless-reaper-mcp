use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};

use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

const DEFAULT_MAX_RESULT_BYTES: usize = 65_536;

/// Append-only JSON Lines operation journal. Logging failures are deliberately
/// non-fatal: diagnostics must never change the outcome of a REAPER command.
#[derive(Debug)]
pub struct OperationLogger {
    path: PathBuf,
    write_lock: Mutex<()>,
    max_result_bytes: usize,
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
        Self {
            path,
            write_lock: Mutex::new(()),
            max_result_bytes,
        }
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
            "note": "Arguments and project snapshots are recorded for every tools/call; oversized results are stored as UTF-8 excerpts.",
        })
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
            let _guard = self
                .write_lock
                .lock()
                .map_err(|_| io::Error::other("operation log mutex is poisoned"))?;
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            // A single append write prevents interleaved JSON lines when a
            // development invocation and the configured server overlap.
            file.write_all(&encoded)?;
            file.flush()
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

fn operation_kind(tool: &str) -> &'static str {
    match tool {
        "ping" | "get_status" => "diagnostic",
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
        | "fx_get_instrument"
        | "fx_get_pin_mappings"
        | "fx_list_installed"
        | "get_track_instruments"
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
        | "audio_detect_bpm"
        | "measure_loudness"
        | "measure_spectrum"
        | "measure_tracks"
        | "analyze_track"
        | "compare_tracks"
        | "analyze_profile_track"
        | "drum_riff_grid"
        | "midi_list_inputs"
        | "project_get_undo_state" => "read_only",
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
        | "items_apply"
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
        | "markers_apply"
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
        | "automation_apply"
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
        | "sidechain_setup"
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
        | "routing_apply"
        | "tracks_configure"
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
        | "batch_execute"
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
        | "verify_change"
        | "fx_tune_param"
        | "mix_recipe"
        | "mix_engine"
        | "drum_insert_groove"
        | "drum_humanize_take"
        | "riff_insert"
        | "compose_band_jam"
        | "compose_song_plan"
        | "fx_link_midi_cc"
        | "audio_transcribe_drums"
        | "script_run"
        | "reaper_api_call" => "mutation",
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
        assert_eq!(operation_kind("reaper_api_call"), "mutation");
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
}
