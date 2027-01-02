use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use uuid::Uuid;

use super::protocol::{BridgeRequest, BridgeResponse, PROTOCOL_VERSION};

const HEARTBEAT_FILE: &str = "heartbeat.json";
const HEARTBEAT_STALE_MS: u64 = 5_000;

/// Bridge commands executed natively by bridge/stainless_reaper_mcp_bridge.eel.
/// Bridge commands routed to the EEL2 adapter by default (`103` commands).
/// `EEL2_SAFETY_LUA_FALLBACK` commands run on Lua by default; in strict EEL2 mode they
/// return `EEL2_UNSAFE_HANDLER` unless `STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2=1` is set.
pub const EEL2_NATIVE_COMMANDS: &[&str] = &[
    "bridge.ping",
    "project.get_info",
    "project.get_change_count",
    "transport.get_state",
    "marker.get_all",
    "tempo.list_markers",
    "transport.set_position",
    "transport.set_bpm",
    "marker.add",
    "marker.delete",
    "bridge.capabilities",
    "track.get_all",
    "track.set_volume",
    "track.get_info",
    "track.get_peak",
    "track.get_state_chunk",
    "track.rename",
    "track.set_pan",
    "track.set_mute",
    "track.set_solo",
    "track.set_record_arm",
    "track.set_color",
    "track.select",
    "track.set_input",
    "track.set_master_send",
    "track.set_phase",
    "track.set_channels",
    "track.set_width",
    "track.set_automation_mode",
    "track.set_folder",
    "track.clear_peak_indicators",
    "selection.get_selected_tracks",
    "selection.get_selected_items",
    "selection.select_all_tracks",
    "selection.deselect_all_tracks",
    "selection.select_all_items",
    "selection.deselect_all_items",
    "selection.get_time",
    "selection.set_time",
    "selection.set_loop",
    "transport.play",
    "transport.pause",
    "transport.stop",
    "transport.record",
    "transport.set_playrate",
    "transport.set_time_signature",
    "project.get_notes",
    "item.get_all",
    "item.get_info",
    "item.set_volume",
    "item.set_mute",
    "item.set_fade",
    "item.set_length",
    "item.move",
    "item.delete",
    "item.select",
    "item.take_list",
    "item.take_set_active",
    "send.get_all",
    "send.remove",
    "send.set_volume",
    "send.set_mute",
    "send.set_pan",
    "send.set_midi_channel",
    "send.set_channels",
    "fx.get_chain",
    "fx.get_params",
    "fx.get_preset",
    "fx.get_instrument",
    "fx.enable",
    "fx.disable",
    "fx.show_ui",
    "fx.navigate_preset",
    "fx.move",
    "fx.rename",
    "midi.get_notes",
    "midi.count_events",
    "midi.get_note_names",
    "midi.list_inputs",
    "midi.insert_note",
    "midi.insert_cc",
    "midi.set_note",
    "midi.delete_note",
    "midi.select_notes",
    "midi.delete_all_notes",
    "midi.sort",
    "midi.insert_program_change",
    "marker.go_to",
    "view.zoom",
    "item.split",
    "item.move_to_track",
    "track.get_instruments",
    "take_fx.get_list",
    "take_fx.get_params",
    "take_fx.add",
    "take_fx.remove",
    "take_fx.set_enabled",
    "take_fx.set_param",
    "reaper.api_list",
    "reaper.api_call",
    "config.list_keys",
    "config.backups",
    "script.run_top_level",
];

/// Commands implemented in EEL2 but routed to Lua in default Eel2 mode to avoid
/// verified EEL2 bugs (take target ignores, arg_* error clobbering, missing undo,
/// wrong parameter scale/range handling, fake meter readbacks, config validation).
pub const EEL2_SAFETY_LUA_FALLBACK: &[&str] = &[
    "item.take_set_pitch",
    "item.take_set_playrate",
    "item.take_rename",
    "marker.add_region",
    "send.create",
    "project.undo",
    "project.redo",
    "transport.set_metronome",
    "transport.set_repeat",
    "fx.add",
    "fx.copy_to_track",
    "fx.set_param",
    "tempo.delete_marker",
    "track.set_monitor",
    "config.set",
    "config.restore",
    "track.create",
    "item.create_midi",
    "fx.set_preset",
    "fx.find",
    "fx.set_oversampling",
    "track.get_mixer_state",
    "midi.insert_notes_batch",
    "project.get_undo_state",
    "config.get",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeAdapterMode {
    Eel2,
    Lua,
}

impl BridgeAdapterMode {
    fn from_env() -> Self {
        match std::env::var("STAINLESS_REAPER_MCP_BRIDGE_ADAPTER") {
            Ok(value) if value.eq_ignore_ascii_case("lua") => Self::Lua,
            _ => Self::Eel2,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Eel2 => "eel2",
            Self::Lua => "lua",
        }
    }
}

fn eel2_fallback_from_env() -> bool {
    match std::env::var("STAINLESS_REAPER_MCP_EEL2_FALLBACK") {
        Ok(value) => !value.eq_ignore_ascii_case("false") && value != "0",
        Err(_) => true,
    }
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("bridge I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid bridge response: {0}")]
    Json(#[from] serde_json::Error),
    #[error("bridge response ID mismatch: expected {expected}, received {received}")]
    ResponseIdMismatch { expected: Uuid, received: Uuid },
    #[error("unsupported bridge protocol {received}; expected {expected}")]
    ProtocolMismatch { expected: u16, received: u16 },
    #[error("bridge command {id} timed out; outcome unknown: {outcome_unknown}")]
    Timeout { id: Uuid, outcome_unknown: bool },
    #[error("bridge response file is corrupt / invalid UTF-8 JSON (removed from outbox): {detail}")]
    InvalidResponseFile { detail: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct CachedProjectSnapshot {
    pub project_name: Option<String>,
    pub project_file_path: Option<String>,
    pub project_path: Option<String>,
    pub project_change_count: Option<u64>,
    pub track_count: Option<u64>,
    pub item_count: Option<u64>,
    pub play_state: Option<i64>,
    pub edit_cursor_seconds: Option<f64>,
    pub project_length_seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BridgeStatus {
    pub server: String,
    pub server_version: String,
    pub protocol_version: u16,
    pub adapter: String,
    pub bridge_root: String,
    pub lua_bridge_root: String,
    pub root_exists: bool,
    pub heartbeat_present: bool,
    pub alive: bool,
    pub lua_adapter_alive: Option<bool>,
    pub eel2_adapter_alive: Option<bool>,
    pub reaper_pids: Vec<u32>,
    pub reaper_process_count: usize,
    pub heartbeat_age_ms: Option<u64>,
    pub bridge_version: Option<String>,
    pub lua_bridge_build_version: Option<String>,
    pub lua_script_sha256_prefix: Option<String>,
    pub eel2_bridge_build_version: Option<String>,
    pub eel2_script_sha256_prefix: Option<String>,
    pub expected_lua_sha256_prefix: String,
    pub expected_eel2_sha256_prefix: String,
    pub stale_lua_bridge: bool,
    pub stale_eel2_bridge: bool,
    pub lua_bridge_identity: String,
    pub eel2_bridge_identity: String,
    pub bridge_identity: String,
    pub bridge_protocol_version: Option<u16>,
    pub snapshot_stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_project: Option<CachedProjectSnapshot>,
    pub project_name: Option<String>,
    pub project_file_path: Option<String>,
    pub project_path: Option<String>,
    pub project_change_count: Option<u64>,
    pub track_count: Option<u64>,
    pub item_count: Option<u64>,
    pub play_state: Option<i64>,
    pub edit_cursor_seconds: Option<f64>,
    pub project_length_seconds: Option<f64>,
    pub heartbeat_error: Option<String>,
    pub suspected_main_thread_stall: bool,
    pub lock_owner: Option<String>,
    pub lock_project_file_path: Option<String>,
    pub lock_alive_age_ms: Option<u64>,
    pub stall_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Heartbeat {
    alive_at_unix_ms: u64,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    bridge_version: Option<String>,
    #[serde(default)]
    build_version: Option<String>,
    #[serde(default)]
    script_sha256_prefix: Option<String>,
    #[serde(default)]
    protocol_version: Option<u16>,
    #[serde(default)]
    project_name: Option<String>,
    #[serde(default)]
    project_file_path: Option<String>,
    #[serde(default)]
    project_path: Option<String>,
    #[serde(default)]
    project_change_count: Option<u64>,
    #[serde(default)]
    track_count: Option<u64>,
    #[serde(default)]
    item_count: Option<u64>,
    #[serde(default)]
    play_state: Option<i64>,
    #[serde(default)]
    edit_cursor_seconds: Option<f64>,
    #[serde(default)]
    project_length_seconds: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct BridgeClient {
    root: PathBuf,
    eel2_root: PathBuf,
    adapter: BridgeAdapterMode,
    eel2_fallback: bool,
    request_timeout: Duration,
}

impl Default for BridgeClient {
    fn default() -> Self {
        Self::new()
    }
}

fn apply_bridge_build_identity(
    status: &mut BridgeStatus,
    lua_hb: Option<&Heartbeat>,
    lua_alive: bool,
    eel_hb: Option<&Heartbeat>,
    eel_alive: bool,
) {
    use crate::bridge_identity::{
        classify_bridge, expected_eel2_sha256_prefix, expected_lua_sha256_prefix,
    };

    let expected_lua = expected_lua_sha256_prefix();
    let expected_eel = expected_eel2_sha256_prefix();
    let (lua_identity, lua_stale) = classify_bridge(
        lua_hb.and_then(|h| h.script_sha256_prefix.as_deref()),
        expected_lua,
        lua_alive,
    );
    let (eel_identity, eel_stale) = classify_bridge(
        eel_hb.and_then(|h| h.script_sha256_prefix.as_deref()),
        expected_eel,
        eel_alive,
    );

    status.lua_bridge_build_version = lua_hb.and_then(|h| h.build_version.clone());
    status.lua_script_sha256_prefix = lua_hb.and_then(|h| h.script_sha256_prefix.clone());
    status.eel2_bridge_build_version = eel_hb.and_then(|h| h.build_version.clone());
    status.eel2_script_sha256_prefix = eel_hb.and_then(|h| h.script_sha256_prefix.clone());
    status.expected_lua_sha256_prefix = expected_lua.to_string();
    status.expected_eel2_sha256_prefix = expected_eel.to_string();
    status.stale_lua_bridge = lua_stale;
    status.stale_eel2_bridge = eel_stale;
    status.lua_bridge_identity = lua_identity.to_string();
    status.eel2_bridge_identity = eel_identity.to_string();
    status.bridge_identity = if lua_stale || eel_stale {
        "stale".to_string()
    } else if lua_alive || eel_alive {
        "matched".to_string()
    } else {
        "not_running".to_string()
    };
}

fn args_have_track_selector(args: &Value) -> bool {
    let Some(obj) = args.as_object() else { return false };
    for k in [
        "track_guid",
        "track_name",
        "track_guids",
        "source_track_guid",
        "dest_track_guid",
        "source_track_name",
        "dest_track_name",
    ] {
        if obj.get(k).is_some_and(|v| !v.is_null()) {
            return true;
        }
    }
    for k in ["tracks", "entries", "sends", "writes", "targets"] {
        if let Some(arr) = obj.get(k).and_then(Value::as_array)
            && arr.iter().any(|e| {
                e.get("track_guid").is_some_and(|v| !v.is_null())
                    || e.get("track_name").is_some_and(|v| !v.is_null())
                    || e.get("source_track_guid").is_some_and(|v| !v.is_null())
                    || e.get("dest_track_guid").is_some_and(|v| !v.is_null())
            })
        {
            return true;
        }
    }
    false
}

impl BridgeClient {
    pub fn new() -> Self {
        let root = default_bridge_root();
        let eel2_root = root.join("adapters").join("eel2");
        Self {
            root,
            eel2_root,
            adapter: BridgeAdapterMode::from_env(),
            eel2_fallback: eel2_fallback_from_env(),
            request_timeout: Duration::from_secs(5),
        }
    }

    pub fn with_root(root: PathBuf) -> Self {
        let eel2_root = root.join("adapters").join("eel2");
        Self {
            root,
            eel2_root,
            adapter: BridgeAdapterMode::Lua,
            eel2_fallback: true,
            request_timeout: Duration::from_secs(5),
        }
    }

    pub fn with_adapter(mut self, adapter: BridgeAdapterMode) -> Self {
        self.adapter = adapter;
        self
    }

    pub fn with_eel2_fallback(mut self, fallback: bool) -> Self {
        self.eel2_fallback = fallback;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn eel2_root(&self) -> &Path {
        &self.eel2_root
    }

    pub fn lua_root(&self) -> &Path {
        &self.root
    }

    pub fn active_root(&self) -> &Path {
        match self.adapter {
            BridgeAdapterMode::Eel2 => &self.eel2_root,
            BridgeAdapterMode::Lua => &self.root,
        }
    }

    fn route_root(&self, command: &str) -> &Path {
        match self.adapter {
            BridgeAdapterMode::Lua => &self.root,
            BridgeAdapterMode::Eel2 => {
                if EEL2_NATIVE_COMMANDS.contains(&command) || !self.eel2_fallback {
                    &self.eel2_root
                } else {
                    &self.root
                }
            }
        }
    }

    fn route_root_for(&self, command: &str, args: &Value) -> &Path {
        if command == "reaper.api_call" && args.get("args").is_some_and(Value::is_object) {
            return &self.root;
        }
        if args_have_track_selector(args) {
            return &self.root;
        }
        if let Some(engine) = args.get("engine").and_then(Value::as_str) {
            if engine.eq_ignore_ascii_case("lua") {
                return &self.root;
            }
            if engine.eq_ignore_ascii_case("eel2") {
                return &self.eel2_root;
            }
        }
        self.route_root(command)
    }

    pub async fn status(&self) -> BridgeStatus {
        let active_root = self.active_root().to_path_buf();
        let heartbeat_path = active_root.join(HEARTBEAT_FILE);
        let mut heartbeat_raw = tokio::fs::read_to_string(&heartbeat_path).await;
        let mut parsed: Option<Heartbeat> = None;
        let mut last_parse_error: Option<String> = None;
        for attempt in 0..3 {
            if let Ok(raw) = &heartbeat_raw {
                match serde_json::from_str::<Heartbeat>(raw) {
                    Ok(hb) => {
                        parsed = Some(hb);
                        break;
                    }
                    Err(error) => {
                        last_parse_error = Some(error.to_string());
                        if attempt < 2 {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                            heartbeat_raw = tokio::fs::read_to_string(&heartbeat_path).await;
                        }
                    }
                }
            } else {
                break;
            }
        }
        let read_hb_full = |path: std::path::PathBuf| async move {
            match tokio::fs::read_to_string(path).await {
                Ok(raw) => match serde_json::from_str::<Heartbeat>(&raw) {
                    Ok(hb) => {
                        let alive = unix_time_ms().saturating_sub(hb.alive_at_unix_ms)
                            <= HEARTBEAT_STALE_MS;
                        (Some(hb), alive)
                    }
                    Err(_) => (None, false),
                },
                Err(_) => (None, false),
            }
        };
        let (lua_hb, lua_alive) = read_hb_full(self.root.join(HEARTBEAT_FILE)).await;
        let (eel_hb, eel_alive) = read_hb_full(self.eel2_root.join(HEARTBEAT_FILE)).await;
        let lua_adapter_alive = Some(lua_alive);
        let eel2_adapter_alive = Some(eel_alive);
        let reaper_pids = crate::win32::process_ids_for_reaper();
        let reaper_process_count = reaper_pids.len();

        let now_ms = unix_time_ms();
        let mut status = BridgeStatus {
            server: "stainless-reaper-mcp".into(),
            server_version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
            adapter: self.adapter.as_str().into(),
            bridge_root: active_root.to_string_lossy().into_owned(),
            lua_bridge_root: self.root.to_string_lossy().into_owned(),
            root_exists: tokio::fs::try_exists(&active_root).await.unwrap_or(false),
            heartbeat_present: heartbeat_raw.is_ok(),
            alive: false,
            lua_adapter_alive,
            eel2_adapter_alive,
            reaper_pids,
            reaper_process_count,
            heartbeat_age_ms: None,
            bridge_version: None,
            bridge_protocol_version: None,
            lua_bridge_build_version: None,
            lua_script_sha256_prefix: None,
            eel2_bridge_build_version: None,
            eel2_script_sha256_prefix: None,
            expected_lua_sha256_prefix: String::new(),
            expected_eel2_sha256_prefix: String::new(),
            stale_lua_bridge: false,
            stale_eel2_bridge: false,
            lua_bridge_identity: String::new(),
            eel2_bridge_identity: String::new(),
            bridge_identity: String::new(),
            project_name: None,
            project_file_path: None,
            project_path: None,
            project_change_count: None,
            track_count: None,
            item_count: None,
            play_state: None,
            edit_cursor_seconds: None,
            project_length_seconds: None,
            snapshot_stale: true,
            cached_project: None,
            heartbeat_error: None,
            suspected_main_thread_stall: false,
            lock_owner: None,
            lock_project_file_path: None,
            lock_alive_age_ms: None,
            stall_hint: None,
        };

        let mut hb_owner: Option<String> = None;
        match heartbeat_raw {
            Ok(_) => match parsed {
                Some(heartbeat) => {
                    hb_owner = heartbeat.owner.clone();
                    let age = now_ms.saturating_sub(heartbeat.alive_at_unix_ms);
                    status.alive = age <= HEARTBEAT_STALE_MS;
                    status.heartbeat_age_ms = Some(age);
                    status.bridge_version = heartbeat.bridge_version;
                    status.bridge_protocol_version = heartbeat.protocol_version;
                    status.project_name = heartbeat.project_name;
                    status.project_file_path = heartbeat.project_file_path;
                    status.project_path = heartbeat.project_path;
                    status.project_change_count = heartbeat.project_change_count;
                    status.track_count = heartbeat.track_count;
                    status.item_count = heartbeat.item_count;
                    status.play_state = heartbeat.play_state;
                    status.edit_cursor_seconds = heartbeat.edit_cursor_seconds;
                    status.project_length_seconds = heartbeat.project_length_seconds;
                }
                None => {
                    status.heartbeat_error =
                        last_parse_error.or_else(|| Some("Invalid heartbeat JSON".into()));
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let script = match self.adapter {
                    BridgeAdapterMode::Eel2 => "stainless_reaper_mcp_bridge.eel",
                    BridgeAdapterMode::Lua => "stainless_reaper_mcp_bridge.lua",
                };
                status.heartbeat_error = Some(format!(
                    "Bridge heartbeat was not found. Start REAPER and run {script}."
                ));
            }
            Err(error) => status.heartbeat_error = Some(error.to_string()),
        }
        status.snapshot_stale = !status.alive;
        if status.snapshot_stale {
            let has_project_snapshot = status.project_name.is_some()
                || status.project_file_path.is_some()
                || status.project_path.is_some()
                || status.project_change_count.is_some()
                || status.track_count.is_some()
                || status.item_count.is_some()
                || status.play_state.is_some()
                || status.edit_cursor_seconds.is_some()
                || status.project_length_seconds.is_some();
            if has_project_snapshot {
                status.cached_project = Some(CachedProjectSnapshot {
                    project_name: status.project_name.take(),
                    project_file_path: status.project_file_path.take(),
                    project_path: status.project_path.take(),
                    project_change_count: status.project_change_count.take(),
                    track_count: status.track_count.take(),
                    item_count: status.item_count.take(),
                    play_state: status.play_state.take(),
                    edit_cursor_seconds: status.edit_cursor_seconds.take(),
                    project_length_seconds: status.project_length_seconds.take(),
                });
            }
        }
        apply_bridge_build_identity(
            &mut status,
            lua_hb.as_ref(),
            lua_alive,
            eel_hb.as_ref(),
            eel_alive,
        );
        let lock_val: Option<serde_json::Value> =
            match tokio::fs::read_to_string(active_root.join("bridge.lock")).await {
                Ok(raw) => serde_json::from_str(&raw).ok(),
                Err(_) => None,
            };
        let lock_owner = lock_val
            .as_ref()
            .and_then(|v| v.get("owner"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        status.lock_owner = lock_owner.clone();
        status.lock_project_file_path = lock_val
            .as_ref()
            .and_then(|v| v.get("project_file_path"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let lock_ts = lock_val
            .as_ref()
            .and_then(|v| v.get("alive_at_unix_ms"))
            .and_then(Value::as_u64);
        status.lock_alive_age_ms = lock_ts.map(|ts| now_ms.saturating_sub(ts));
        status.suspected_main_thread_stall = compute_main_thread_stall(
            now_ms,
            status.alive,
            hb_owner.as_deref(),
            lock_ts,
            lock_owner.as_deref(),
        );
        if status.suspected_main_thread_stall {
            status.stall_hint = Some(
                "Bridge loop frozen on REAPER main thread (main-thread stall suspected: heartbeat and bridge.lock timestamps stopped together, lock still owned by same bridge instance within 120s grace). Do NOT run reaper_setup and do NOT launch another REAPER — poll track_job_status / check modal state and wait for heartbeat recovery, then re-check bridge_get_status.".into(),
            );
        }
        status
    }

    pub async fn execute(&self, request: BridgeRequest) -> Result<BridgeResponse, BridgeError> {
        self.execute_with_timeout(request, self.request_timeout)
            .await
    }

    pub async fn execute_with_timeout(
        &self,
        request: BridgeRequest,
        request_timeout: Duration,
    ) -> Result<BridgeResponse, BridgeError> {
        if request.version != PROTOCOL_VERSION {
            return Err(BridgeError::ProtocolMismatch {
                expected: PROTOCOL_VERSION,
                received: request.version,
            });
        }
        if self.adapter == BridgeAdapterMode::Eel2
            && !self.eel2_fallback
            && EEL2_SAFETY_LUA_FALLBACK.contains(&request.command.as_str())
            && !unsafe_eel2_override_enabled()
        {
            return Ok(BridgeResponse {
                version: PROTOCOL_VERSION,
                id: request.id,
                ok: false,
                engine: Some("eel2".into()),
                data: None,
                error: Some(super::protocol::BridgeErrorBody {
                    code: "EEL2_UNSAFE_HANDLER".into(),
                    message: format!(
                        "Native EEL2 handler for '{}' is known-unsafe and disabled in strict EEL2 mode; use Lua fallback (set STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2=1 to override)",
                        request.command
                    ),
                    retryable: false,
                    details: None,
                }),
            });
        }

        let initial_root = self
            .route_root_for(&request.command, &request.args)
            .to_path_buf();
        let first = self
            .execute_on_root(&request, &initial_root, request_timeout)
            .await;
        // Safe failover: only when EEL2 provably never claimed/executed the request.
        if self.adapter == BridgeAdapterMode::Eel2
            && self.eel2_fallback
            && initial_root == self.eel2_root
            && matches!(
                &first,
                Err(BridgeError::Timeout {
                    outcome_unknown: false,
                    ..
                })
            )
        {
            return self
                .execute_on_root(&request, &self.root, request_timeout)
                .await;
        }
        first
    }

    async fn execute_on_root(
        &self,
        request: &BridgeRequest,
        target_root: &Path,
        request_timeout: Duration,
    ) -> Result<BridgeResponse, BridgeError> {
        let target_root = target_root.to_path_buf();
        let mut bound_request;
        let request = if request.expected_project_file.is_none()
            && !matches!(
                request.command.as_str(),
                "bridge.ping" | "bridge.capabilities"
            ) {
            bound_request = request.clone();
            bound_request.expected_project_file = read_expected_project_file(&target_root).await;
            &bound_request
        } else {
            request
        };
        let inbox = target_root.join("inbox");
        let outbox = target_root.join("outbox");
        tokio::fs::create_dir_all(&inbox).await?;
        tokio::fs::create_dir_all(&outbox).await?;

        let request_path = inbox.join(format!("{}.json", request.id));
        let done_marker_path = inbox.join(format!("{}.json.done", request.id));
        let claim_marker_path = inbox.join(format!("{}.json.claim", request.id));
        let cancel_marker_path = inbox.join(format!("{}.json.cancel", request.id));
        let is_eel2_target = target_root == self.eel2_root;
        {
            static JANITOR_TICK: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(0);
            if JANITOR_TICK
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .is_multiple_of(4)
            {
                if is_eel2_target {
                    janitor_eel2_inbox_markers(&inbox, Duration::from_secs(30)).await;
                }
                janitor_outbox_responses(&outbox, Duration::from_secs(60)).await;
            }
        }
        let temporary_path = inbox.join(format!(".{}.{}.tmp", request.id, std::process::id()));
        let bytes = serde_json::to_vec(request)?;
        tokio::fs::write(&temporary_path, bytes).await?;
        tokio::fs::rename(&temporary_path, &request_path).await?;

        let response_path = outbox.join(format!("{}.json", request.id));
        let deadline = tokio::time::Instant::now() + request_timeout;
        let mut invalid_since: Option<tokio::time::Instant> = None;
        let mut invalid_size: usize = 0;
        loop {
            match tokio::fs::read(&response_path).await {
                Ok(bytes) => {
                    if let Ok(response) = serde_json::from_slice::<BridgeResponse>(&bytes) {
                        if response.id != request.id {
                            if is_eel2_target {
                                let _ = tokio::fs::write(&cancel_marker_path, b"1").await;
                            }
                            cleanup_completed_markers(&inbox, request.id, &response_path).await;
                            return Err(BridgeError::ResponseIdMismatch {
                                expected: request.id,
                                received: response.id,
                            });
                        }
                        if response.version != PROTOCOL_VERSION {
                            let received = response.version;
                            if is_eel2_target {
                                let _ = tokio::fs::write(&cancel_marker_path, b"1").await;
                            }
                            cleanup_completed_markers(&inbox, request.id, &response_path).await;
                            return Err(BridgeError::ProtocolMismatch {
                                expected: PROTOCOL_VERSION,
                                received,
                            });
                        }
                        cleanup_completed_markers(&inbox, request.id, &response_path).await;
                        return Ok(response);
                    }
                    // Mid-write without rename may be incomplete briefly; only fail fast when the
                    // invalid file content size stays unchanged for 250 ms (stable corrupt output).
                    // Remove corrupt file so it never accumulates in outbox or causes blind 5s retries.
                    let now = tokio::time::Instant::now();
                    let corrupt_stable = match invalid_since {
                        Some(prev) if bytes.len() == invalid_size => {
                            now.duration_since(prev).as_millis() >= 250
                        }
                        _ => false,
                    };
                    if corrupt_stable {
                        let len_now = bytes.len();
                        let _ = tokio::fs::remove_file(&response_path).await;
                        return Err(BridgeError::InvalidResponseFile {
                            detail: format!(
                                "request {} outbox response ({} bytes) failed UTF-8/JSON parse unchanged for 250ms; removed file (check Lua non-UTF-8 strings or bridge write errors)",
                                request.id, len_now
                            ),
                        });
                    }
                    if invalid_since.is_none() || bytes.len() != invalid_size {
                        invalid_since = Some(now);
                        invalid_size = bytes.len();
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    invalid_since = None;
                }
                // Transient sharing/permission errors on Windows must not abort polling early.
                Err(_) => {}
            }
            if tokio::time::Instant::now() >= deadline {
                // Last-chance read in case response file appeared near deadline.
                if let Ok(last_bytes) = tokio::fs::read(&response_path).await
                    && let Ok(response) = serde_json::from_slice::<BridgeResponse>(&last_bytes)
                    && response.id == request.id
                    && response.version == PROTOCOL_VERSION
                {
                    cleanup_completed_markers(&inbox, request.id, &response_path).await;
                    return Ok(response);
                }
                if is_eel2_target {
                    // Dekker-style handshake with EEL2 bridge:
                    // Rust writes .cancel BEFORE checking .claim; bridge writes .claim BEFORE checking .cancel.
                    // .cancel is left on disk for the janitor so a late tick can never miss it.
                    let cancel_written = tokio::fs::write(&cancel_marker_path, b"1").await.is_ok();
                    let mut json_gone = false;
                    for attempt in 0..5 {
                        match tokio::fs::remove_file(&request_path).await {
                            Ok(()) => {
                                json_gone = true;
                                break;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                json_gone = true;
                                break;
                            }
                            Err(_) => {
                                if attempt < 4 {
                                    tokio::time::sleep(Duration::from_millis(15)).await;
                                }
                            }
                        }
                    }
                    let claim_seen = tokio::fs::try_exists(&claim_marker_path)
                        .await
                        .unwrap_or(true);
                    let done_exists = tokio::fs::try_exists(&done_marker_path)
                        .await
                        .unwrap_or(true);
                    if json_gone && !claim_seen {
                        let _ = tokio::fs::remove_file(&done_marker_path).await;
                        let _ = tokio::fs::remove_file(&claim_marker_path).await;
                    }
                    let outcome_unknown =
                        !cancel_written || !json_gone || claim_seen || done_exists;
                    return Err(BridgeError::Timeout {
                        id: request.id,
                        outcome_unknown,
                    });
                }
                // Lua bridge moves inbox/<id>.json into processing/ when it claims it.
                // Already-gone inbox file => claimed by bridge (outcome unknown); only a file
                // still in inbox that we delete ourselves was provably never claimed.
                let outcome_unknown = match remove_json_strict(&request_path).await {
                    StrictRemoveResult::Removed => false,
                    StrictRemoveResult::NotFound | StrictRemoveResult::Failed => true,
                };
                let _ = tokio::fs::remove_file(&done_marker_path).await;
                return Err(BridgeError::Timeout {
                    id: request.id,
                    outcome_unknown,
                });
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[allow(dead_code)]
    pub fn new_request(&self, command: impl Into<String>, args: Value) -> BridgeRequest {
        BridgeRequest::new(command, args)
    }
}

fn compute_main_thread_stall(
    now_ms: u64,
    alive: bool,
    hb_owner: Option<&str>,
    lock_ts_ms: Option<u64>,
    lock_owner: Option<&str>,
) -> bool {
    if alive {
        return false;
    }
    let (Some(ts), Some(lo)) = (lock_ts_ms, lock_owner) else {
        return false;
    };
    if lo.trim().is_empty() {
        return false;
    }
    if let Some(ho) = hb_owner.filter(|s| !s.trim().is_empty())
        && ho != lo
    {
        return false;
    }
    let age = now_ms.saturating_sub(ts);
    age > HEARTBEAT_STALE_MS && age < 120_000
}

async fn read_expected_project_file(target_root: &Path) -> Option<String> {
    for attempt in 0..2 {
        for file_name in [HEARTBEAT_FILE, "bridge.lock"] {
            if let Ok(raw) = tokio::fs::read_to_string(target_root.join(file_name)).await
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
                && let Some(p) = v.get("project_file_path").and_then(Value::as_str)
                // Intentionally skip empty project_file_path: an unsaved user project legitimately has "",
                // and forcing expected_project_file="" would trigger false PROJECT_MISMATCH on every command
                // in an unsaved project. Lock owner/path diagnostics are exposed in bridge_get_status
                // (lock_owner, lock_project_file_path) instead.
                && !p.trim().is_empty()
            {
                return Some(p.to_string());
            }
        }
        if attempt == 0 {
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }
    None
}

fn unsafe_eel2_override_enabled() -> bool {
    match std::env::var("STAINLESS_REAPER_MCP_ALLOW_UNSAFE_EEL2") {
        Ok(v) => v == "1" || v.eq_ignore_ascii_case("true"),
        Err(_) => false,
    }
}

enum StrictRemoveResult {
    Removed,
    NotFound,
    Failed,
}

async fn remove_json_strict(request_path: &Path) -> StrictRemoveResult {
    for attempt in 0..3 {
        match tokio::fs::remove_file(request_path).await {
            Ok(()) => return StrictRemoveResult::Removed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return StrictRemoveResult::NotFound;
            }
            Err(_) => {
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        }
    }
    StrictRemoveResult::Failed
}

async fn remove_json_with_retry(request_path: &Path) -> bool {
    for attempt in 0..3 {
        match tokio::fs::remove_file(request_path).await {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => {
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        }
    }
    false
}

async fn finalize_after_json_removal(
    inbox: &Path,
    id: Uuid,
    response_path: &Path,
    json_gone: bool,
) {
    if json_gone {
        let _ = tokio::fs::remove_file(inbox.join(format!("{id}.json.done"))).await;
        let _ = tokio::fs::remove_file(inbox.join(format!("{id}.json.claim"))).await;
    } else {
        // Never strip markers from a still-present executable .json after success:
        // leave .done/.claim and write .cancel tombstone so bridge skips it and janitor cleans later.
        let _ = tokio::fs::write(inbox.join(format!("{id}.json.cancel")), b"1").await;
    }
    let _ = tokio::fs::remove_file(response_path).await;
}

async fn cleanup_completed_markers(inbox: &Path, id: Uuid, response_path: &Path) {
    // Remove request first; only clear .done/.claim when removal succeeded or .json is gone.
    let json_gone = remove_json_with_retry(&inbox.join(format!("{id}.json"))).await;
    finalize_after_json_removal(inbox, id, response_path, json_gone).await;
}

async fn janitor_outbox_responses(outbox: &Path, min_age: Duration) {
    if let Ok(mut rd) = tokio::fs::read_dir(outbox).await {
        let now = std::time::SystemTime::now();
        let mut scanned = 0usize;
        while let Ok(Some(entry)) = rd.next_entry().await {
            scanned += 1;
            if scanned > 1000 {
                break;
            }
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if let Ok(modified) = meta.modified()
                && let Ok(age) = now.duration_since(modified)
                && age >= min_age
            {
                let _ = tokio::fs::remove_file(&path).await;
            }
        }
    }
}

async fn janitor_eel2_inbox_markers(inbox: &Path, min_age: Duration) {
    let mut bases: Vec<String> = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(inbox).await {
        let mut scanned = 0usize;
        while let Ok(Some(entry)) = rd.next_entry().await {
            scanned += 1;
            if scanned > 1000 {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if name.ends_with(".json") {
                let base = name.clone();
                if !bases.iter().any(|b| b == &base) {
                    bases.push(base);
                }
            } else {
                for suffix in [".done", ".claim", ".cancel"] {
                    if let Some(base) = name.strip_suffix(suffix)
                        && base.ends_with(".json")
                        && !bases.iter().any(|b| b == base)
                    {
                        bases.push(base.to_string());
                    }
                }
            }
        }
    }
    for base_name in bases {
        let req_path = inbox.join(&base_name);
        let done = inbox.join(format!("{base_name}.done"));
        let claim = inbox.join(format!("{base_name}.claim"));
        let cancel = inbox.join(format!("{base_name}.cancel"));
        if tokio::fs::try_exists(&req_path).await.unwrap_or(true) {
            let cancel_old = tokio::fs::metadata(&cancel)
                .await
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .map(|age| age >= min_age)
                .unwrap_or(false);
            if cancel_old {
                // Aged .cancel already disarms bridge before stage1: sweep .json and markers once gone.
                if remove_json_with_retry(&req_path).await {
                    for p in [&done, &claim, &cancel] {
                        let _ = tokio::fs::remove_file(p).await;
                    }
                }
                continue;
            }
            // Unmarked orphan .json (e.g. from a crashed client) older than min_age: disarm first, then delete.
            let has_done_or_claim = tokio::fs::try_exists(&done).await.unwrap_or(false)
                || tokio::fs::try_exists(&claim).await.unwrap_or(false);
            let req_old = tokio::fs::metadata(&req_path)
                .await
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .map(|age| age >= min_age)
                .unwrap_or(false);
            if !has_done_or_claim
                && req_old
                && tokio::fs::write(&cancel, b"1").await.is_ok()
                && remove_json_with_retry(&req_path).await
            {
                for p in [&done, &claim, &cancel] {
                    let _ = tokio::fs::remove_file(p).await;
                }
            }
            continue;
        }
        let paths = [&done, &claim, &cancel];
        let mut old_enough = true;
        let mut any_found = false;
        for p in paths {
            if let Ok(meta) = tokio::fs::metadata(p).await {
                any_found = true;
                let fresh = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|age| age < min_age)
                    .unwrap_or(false);
                if fresh {
                    old_enough = false;
                }
            }
        }
        if any_found && old_enough {
            for p in paths {
                let _ = tokio::fs::remove_file(p).await;
            }
        }
    }
}

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn default_bridge_root() -> PathBuf {
    if let Some(path) = std::env::var_os("REAPER_UNIFIED_BRIDGE_DIR") {
        return PathBuf::from(path);
    }
    reaper_resource_dir()
        .join("Scripts")
        .join("reaper_unified_bridge_data")
}

pub(crate) fn reaper_resource_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("REAPER");
        }
    }

    let home = BaseDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .unwrap_or_default();
    #[cfg(target_os = "windows")]
    {
        home.join("AppData").join("Roaming").join("REAPER")
    }
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join("REAPER")
    }
    #[cfg(target_os = "linux")]
    {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("REAPER");
        let legacy = home.join(".reaper");
        if !config.exists() && legacy.exists() {
            legacy
        } else {
            config
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        home.join("REAPER")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn eel2_native_commands_match_bridge_dispatch_table() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        let mut seen = std::collections::HashSet::new();
        for name in EEL2_NATIVE_COMMANDS {
            assert!(seen.insert(*name), "duplicate native command {name}");
            assert!(
                eel.contains(&format!("strcmp(cmd, \"{name}\") == 0")),
                "EEL2 bridge lacks native dispatch for {name}"
            );
        }
        assert!(EEL2_NATIVE_COMMANDS.contains(&"reaper.api_call"));
        assert!(EEL2_NATIVE_COMMANDS.contains(&"reaper.api_list"));
        assert!(!EEL2_NATIVE_COMMANDS.contains(&"project.set_notes"));
        let lua_src = include_str!("../../bridge/stainless_reaper_mcp_bridge.lua");
        assert_eq!(EEL2_SAFETY_LUA_FALLBACK.len(), 25);
        for name in EEL2_SAFETY_LUA_FALLBACK {
            assert!(
                !EEL2_NATIVE_COMMANDS.contains(name),
                "{name} must route to Lua by default"
            );
            assert!(
                lua_src.contains(&format!("handlers[\"{name}\"]")),
                "Lua adapter must implement fallback command {name}"
            );
        }
        let r = client_for_route_test();
        assert_eq!(
            r.route_root("fx.set_param"),
            r.root(),
            "fx.set_param routes to Lua root in default Eel2 mode"
        );
        assert_eq!(r.route_root("item.take_set_pitch"), r.root());
        assert_eq!(r.route_root("bridge.ping"), r.eel2_root());
        let strict = r.with_eel2_fallback(false);
        assert_eq!(strict.route_root("fx.set_param"), strict.eel2_root());
    }

    fn client_for_route_test() -> BridgeClient {
        BridgeClient::with_root(PathBuf::from("target/tmp/test-lua-root"))
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(true)
    }

    #[test]
    fn track_guid_selector_args_route_to_lua_root_for_eel2_native_commands() {
        let client = BridgeClient::with_root(std::path::PathBuf::from("/tmp/srm-route-test")).with_adapter(BridgeAdapterMode::Eel2);
        let guid_args = json!({"track_guid": "{ABC-123}", "volume_db": -3.0});
        assert_eq!(client.route_root_for("track.set_volume", &guid_args), client.lua_root());
        assert_eq!(client.route_root_for("fx.set_param", &json!({"track_guid": "{X}", "fx_index": 0, "param": 1, "value": 0.5})), client.lua_root());
        let nested = json!({"entries": [{"track_guid": "{G}", "fx_index": 0}]});
        assert_eq!(client.route_root_for("fx.batch_set_params", &nested), client.lua_root());
        assert_eq!(
            client.route_root_for("reaper.api_call", &json!({"method": "GetTrackName", "args": {"track_index": 1}})),
            client.lua_root(),
            "named args map for reaper.api_call must route to Lua (api_normalize_args_map lives in Lua)"
        );
        assert_eq!(
            client.route_root_for("reaper.api_call", &json!({"method": "GetTrackName", "args": [1]})),
            client.route_root("reaper.api_call"),
            "positional reaper.api_call args keep default routing"
        );
        let plain = json!({"track_index": 3, "volume_db": -3.0});
        assert_eq!(
            client.route_root_for("track.set_volume", &plain),
            client.route_root("track.set_volume"),
            "numeric track_index args keep normal adapter routing"
        );
        assert_ne!(client.route_root("track.set_volume"), client.lua_root(), "test expects EEL2 default routing for track.set_volume");
    }

    #[test]
    fn eel2_native_commands_route_to_eel2_root() {
        let root = PathBuf::from("target/tmp/test-lua-root");
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(true);
        for cmd in EEL2_NATIVE_COMMANDS {
            assert_eq!(client.route_root(cmd), client.eel2_root(), "{cmd}");
        }
        assert_eq!(client.route_root("project.set_notes"), root.as_path());
        assert_eq!(
            client.route_root_for("script.run_top_level", &serde_json::json!({})),
            client.eel2_root()
        );
        assert_eq!(
            client.route_root_for(
                "script.run_top_level",
                &serde_json::json!({"engine": "lua"})
            ),
            client.root()
        );
        assert_eq!(
            client.route_root_for(
                "bridge.ping",
                &serde_json::json!({"engine": "eel2"})
            ),
            client.eel2_root()
        );
        assert_eq!(
            client.route_root_for(
                "project.set_notes",
                &serde_json::json!({"engine": "eel2"})
            ),
            client.eel2_root()
        );
        let strict = client.with_eel2_fallback(false);
        assert_eq!(strict.route_root("project.set_notes"), strict.eel2_root());
    }

    #[tokio::test]
    async fn status_moves_stale_project_snapshot_out_of_top_level_fields() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::fs::create_dir_all(&root).await.unwrap();
        let hb = json!({
            "alive_at_unix_ms": unix_time_ms() - 3_672_050,
            "bridge_version": "1.4.6",
            "project_name": "old-project.rpp",
            "track_count": 30,
            "item_count": 120,
            "play_state": 0,
            "edit_cursor_seconds": 42.5,
            "project_length_seconds": 240.0
        });
        tokio::fs::write(
            root.join(HEARTBEAT_FILE),
            serde_json::to_vec(&hb).unwrap(),
        )
        .await
        .unwrap();

        let client = BridgeClient::with_root(root);
        let status = client.status().await;
        assert!(!status.alive);
        assert!(status.snapshot_stale);
        assert!(status.heartbeat_age_ms.unwrap_or(0) >= 3_672_050);
        assert_eq!(status.track_count, None);
        assert_eq!(status.item_count, None);
        assert_eq!(status.edit_cursor_seconds, None);
        assert_eq!(status.project_name, None);
        assert_eq!(status.project_length_seconds, None);
        let cached = status.cached_project.as_ref().expect("cached_project");
        assert_eq!(cached.track_count, Some(30));
        assert_eq!(cached.item_count, Some(120));
        assert_eq!(cached.project_name.as_deref(), Some("old-project.rpp"));
        assert_eq!(cached.edit_cursor_seconds, Some(42.5));

        let v = serde_json::to_value(&status).unwrap();
        assert!(v["track_count"].is_null() && v["project_name"].is_null());
        assert_eq!(v["snapshot_stale"], true);
        assert_eq!(v["cached_project"]["track_count"], 30);
    }

    #[tokio::test]
    async fn status_fresh_heartbeat_keeps_live_project_fields_and_no_cache() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::fs::create_dir_all(&root).await.unwrap();
        let hb = json!({
            "alive_at_unix_ms": unix_time_ms(),
            "project_name": "live.rpp",
            "track_count": 8,
            "edit_cursor_seconds": 12.0
        });
        tokio::fs::write(
            root.join(HEARTBEAT_FILE),
            serde_json::to_vec(&hb).unwrap(),
        )
        .await
        .unwrap();

        let client = BridgeClient::with_root(root);
        let status = client.status().await;
        assert!(status.alive);
        assert!(!status.snapshot_stale);
        assert_eq!(status.track_count, Some(8));
        assert_eq!(status.project_name.as_deref(), Some("live.rpp"));
        assert!(status.cached_project.is_none());
        let v = serde_json::to_value(&status).unwrap();
        assert!(v.get("cached_project").is_none());
        assert_eq!(v["track_count"], 8);
    }

    #[tokio::test]
    async fn status_reports_missing_bridge_without_panicking() {
        let temp = tempfile::tempdir().unwrap();
        let client = BridgeClient::with_root(temp.path().join("missing"));
        let status = client.status().await;
        assert!(!status.alive);
        assert!(!status.heartbeat_present);
        assert!(status.heartbeat_error.is_some());
    }

    async fn spawn_one_shot_responder(
        root: PathBuf,
        response_engine: &'static str,
        ok: bool,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let inbox = root.join("inbox");
            loop {
                if let Ok(mut entries) = tokio::fs::read_dir(&inbox).await {
                    while let Ok(Some(entry)) = entries.next_entry().await {
                        let path = entry.path();
                        if path.extension().and_then(|value| value.to_str()) != Some("json") {
                            continue;
                        }
                        let Ok(raw) = tokio::fs::read_to_string(&path).await else {
                            continue;
                        };
                        let Ok(request) = serde_json::from_str::<BridgeRequest>(&raw) else {
                            continue;
                        };
                        let response = BridgeResponse {
                            version: PROTOCOL_VERSION,
                            id: request.id,
                            ok,
                            engine: Some(response_engine.into()),
                            data: ok.then(|| json!({"pong": true})),
                            error: (!ok).then(|| super::super::protocol::BridgeErrorBody {
                                code: "UNKNOWN_COMMAND".into(),
                                message: "not native".into(),
                                retryable: false,
                                details: None,
                            }),
                        };
                        tokio::fs::write(
                            root.join("inbox").join(format!("{}.json.done", request.id)),
                            "1",
                        )
                        .await
                        .unwrap();
                        let outbox = root.join("outbox");
                        tokio::fs::create_dir_all(&outbox).await.unwrap();
                        tokio::fs::write(
                            outbox.join(format!("{}.json", request.id)),
                            serde_json::to_vec(&response).unwrap(),
                        )
                        .await
                        .unwrap();
                        return;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
    }

    #[tokio::test]
    async fn execute_correlates_response_by_uuid() {
        let temp = tempfile::tempdir().unwrap();
        let client = BridgeClient::with_root(temp.path().to_path_buf());
        let root = temp.path().to_path_buf();
        let responder = spawn_one_shot_responder(root, "lua", true).await;
        let response = client
            .execute(BridgeRequest::new("bridge.ping", json!({})))
            .await
            .unwrap();
        assert!(response.ok);
        assert_eq!(response.engine.as_deref(), Some("lua"));
        assert_eq!(response.data, Some(json!({"pong": true})));
        responder.await.unwrap();
    }

    #[tokio::test]
    async fn adapter_routing_sends_eel2_native_to_eel2_and_fallback_to_lua() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(true);
        assert_eq!(client.active_root(), root.join("adapters").join("eel2"));

        let eel_responder =
            spawn_one_shot_responder(root.join("adapters/eel2"), "eel2", true).await;
        let lua_responder = spawn_one_shot_responder(root.clone(), "lua", true).await;

        let r1 = client
            .execute(BridgeRequest::new("bridge.ping", json!({})))
            .await
            .unwrap();
        assert_eq!(r1.engine.as_deref(), Some("eel2"));
        let r2 = client
            .execute(BridgeRequest::new("project.set_notes", json!({})))
            .await
            .unwrap();
        assert_eq!(r2.engine.as_deref(), Some("lua"));

        eel_responder.await.unwrap();
        lua_responder.await.unwrap();
        let mut eel_inbox = tokio::fs::read_dir(root.join("adapters/eel2/inbox"))
            .await
            .unwrap();
        assert!(
            eel_inbox.next_entry().await.unwrap().is_none(),
            "EEL2 inbox not cleaned"
        );
        let mut lua_inbox = tokio::fs::read_dir(root.join("inbox")).await.unwrap();
        assert!(
            lua_inbox.next_entry().await.unwrap().is_none(),
            "Lua inbox not cleaned"
        );
    }

    #[tokio::test]
    async fn strict_eel2_mode_routes_non_native_to_eel2_error_not_lua() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(false);
        let strict_responder =
            spawn_one_shot_responder(root.join("adapters/eel2"), "eel2", false).await;
        let response = client
            .execute(BridgeRequest::new("project.set_notes", json!({})))
            .await
            .unwrap();
        assert!(!response.ok);
        assert_eq!(response.engine.as_deref(), Some("eel2"));
        strict_responder.await.unwrap();
    }

    #[tokio::test]
    async fn lua_timeout_outcome_unknown_depends_on_inbox_claim() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = super::BridgeClient::with_root(root.clone());

        let unclaimed = BridgeRequest::new("fx.add", json!({}));
        let unclaimed_id = unclaimed.id;
        let err = client
            .execute_on_root(&unclaimed, &root, Duration::from_millis(150))
            .await
            .expect_err("unclaimed lua request must time out");
        assert!(
            matches!(
                err,
                BridgeError::Timeout {
                    outcome_unknown: false,
                    ..
                }
            ),
            "still-in-inbox request removed by us must have outcome_unknown=false: {err:?}"
        );
        assert!(!root.join(format!("inbox/{unclaimed_id}.json")).exists());

        let claimed = BridgeRequest::new("fx.add", json!({}));
        let claimed_id = claimed.id;
        let sim_root = root.clone();
        let sim = tokio::spawn(async move {
            let inbox = sim_root.join("inbox");
            let processing = sim_root.join("processing");
            tokio::fs::create_dir_all(&processing).await.unwrap();
            loop {
                let src = inbox.join(format!("{claimed_id}.json"));
                let dst = processing.join(format!("{claimed_id}.json"));
                if tokio::fs::try_exists(&src).await.unwrap_or(false)
                    && tokio::fs::rename(&src, &dst).await.is_ok()
                {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let err2 = client
            .execute_on_root(&claimed, &root, Duration::from_millis(250))
            .await
            .expect_err("claimed slow lua request must time out");
        assert!(
            matches!(
                err2,
                BridgeError::Timeout {
                    outcome_unknown: true,
                    ..
                }
            ),
            "bridge-claimed inbox file must have outcome_unknown=true: {err2:?}"
        );
        assert!(sim.await.unwrap(), "simulated bridge claimed request");
        assert!(root.join(format!("processing/{claimed_id}.json")).exists());
    }

    #[tokio::test]
    async fn remove_json_strict_distinguishes_missing_from_removed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("req.json");
        assert!(matches!(
            remove_json_strict(&path).await,
            StrictRemoveResult::NotFound
        ));
        tokio::fs::write(&path, b"{}").await.unwrap();
        assert!(matches!(
            remove_json_strict(&path).await,
            StrictRemoveResult::Removed
        ));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn eel2_timeout_disarms_unclaimed_request_and_janitor_cleans_old_markers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(true);
        let req = BridgeRequest::new("bridge.ping", json!({}));
        let id = req.id;
        let err = client
            .execute_with_timeout(req, Duration::from_millis(120))
            .await
            .expect_err("no responder -> timeout");
        assert!(
            matches!(
                err,
                BridgeError::Timeout {
                    outcome_unknown: false,
                    ..
                }
            ),
            "unclaimed timeout must have outcome_unknown=false: {err:?}"
        );
        let inbox = root.join("adapters/eel2/inbox");
        assert!(!inbox.join(format!("{id}.json")).exists());
        assert!(inbox.join(format!("{id}.json.cancel")).exists());

        janitor_eel2_inbox_markers(&inbox, Duration::from_secs(30)).await;
        assert!(
            inbox.join(format!("{id}.json.cancel")).exists(),
            "fresh cancel marker kept for in-flight bridge checks"
        );
        janitor_eel2_inbox_markers(&inbox, Duration::ZERO).await;
        assert!(!inbox.join(format!("{id}.json.cancel")).exists());
    }

    #[tokio::test]
    async fn janitor_removes_orphan_json_with_aged_cancel_marker() {
        let temp = tempfile::tempdir().unwrap();
        let inbox = temp.path().join("inbox");
        tokio::fs::create_dir_all(&inbox).await.unwrap();
        let id = uuid::Uuid::new_v4();
        let base = format!("{id}.json");
        tokio::fs::write(inbox.join(&base), b"{}").await.unwrap();
        tokio::fs::write(inbox.join(format!("{base}.cancel")), b"1")
            .await
            .unwrap();
        janitor_eel2_inbox_markers(&inbox, Duration::from_secs(30)).await;
        assert!(
            inbox.join(&base).exists(),
            "fresh cancel must not sweep .json early"
        );
        janitor_eel2_inbox_markers(&inbox, Duration::ZERO).await;
        assert!(
            !inbox.join(&base).exists(),
            "aged cancel must clean orphan .json"
        );
        assert!(!inbox.join(format!("{base}.cancel")).exists());
    }

    #[tokio::test]
    async fn eel2_timeout_after_bridge_claim_is_outcome_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(true);
        let eel_root = root.join("adapters/eel2");
        let sim_root = eel_root.clone();
        let sim = tokio::spawn(async move {
            let inbox = sim_root.join("inbox");
            tokio::fs::create_dir_all(&inbox).await.unwrap();
            loop {
                if let Ok(mut rd) = tokio::fs::read_dir(&inbox).await {
                    while let Ok(Some(entry)) = rd.next_entry().await {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.ends_with(".json") {
                            let cancel = inbox.join(format!("{name}.cancel"));
                            let claim = inbox.join(format!("{name}.claim"));
                            // Bridge writes .claim first, then checks .cancel.
                            tokio::fs::write(&claim, b"1").await.unwrap();
                            if !tokio::fs::try_exists(&cancel).await.unwrap() {
                                // Simulate long-running handler: never finishes before client timeout.
                                tokio::time::sleep(Duration::from_millis(500)).await;
                            }
                            return true;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let err = client
            .execute_with_timeout(
                BridgeRequest::new("bridge.ping", json!({})),
                Duration::from_millis(200),
            )
            .await
            .expect_err("claimed but slow bridge -> timeout");
        assert!(
            matches!(
                err,
                BridgeError::Timeout {
                    outcome_unknown: true,
                    ..
                }
            ),
            "claimed timeout must be outcome_unknown=true: {err:?}"
        );
        let inbox = eel_root.join("inbox");
        let entries: Vec<String> = std::fs::read_dir(&inbox)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.file_name().to_string_lossy().into_owned()))
            .collect();
        assert!(entries.iter().all(|n| !n.ends_with(".json")), "{entries:?}");
        assert!(
            entries.iter().any(|n| n.ends_with(".json.cancel")),
            "{entries:?}"
        );
        assert!(sim.await.unwrap(), "bridge claimed before cancel check");
    }

    #[test]
    fn eel2_api_metadata_flags_match_pure_methods_and_guards_present() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        for name in [
            "TimeMap_GetMeasureInfo",
            "TimeMap_GetTimeSigAtTime",
            "TimeMap_GetDividedBpmAtTime",
            "TimeMap_GetMetronomePattern",
            "resolve_fn",
            "resolve_fn2",
            "stringToGuid",
        ] {
            let needle = format!("\\\"name\\\":\\\"{name}\\\"");
            let mut found = false;
            for line in eel.lines() {
                if line.contains(&needle) && line.contains("emit_lit") {
                    assert!(
                        line.contains("\\\"mutating\\\":false"),
                        "{name} literal still mutating"
                    );
                    found = true;
                }
            }
            assert!(found, "EEL2 api_list literal for {name} not found");
        }
        for mid in [454u32, 455, 456, 457, 566, 567, 569] {
            assert!(
                !eel.contains(&format!("(mid == {mid}) ? ( r = 1 );")),
                "mid {mid} still in api_is_mutating"
            );
        }
        assert!(eel.contains("api_getset_should_undo(g_api_mid, g_api_arr)"));
        assert!(eel.contains(r#"arg_int(args, "take_index", 0, -1, 1000);"#));
        assert!(eel.contains("function api_arg_is_true(arr, pos)"));
    }

    #[test]
    fn eel2_item_set_fade_rejects_fractional_negative_like_lua() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        let i = eel.find("function ext1_1050(").unwrap();
        let sub = &eel[i..i + 2500];
        assert!(
            sub.contains("(f1 == -1 || (f1 >= 0 && f1 <= 60))"),
            "EEL2 fade_in must accept only -1 or 0..60"
        );
        assert!(
            sub.contains("(f2 == -1 || (f2 >= 0 && f2 <= 60))"),
            "EEL2 fade_out must accept only -1 or 0..60"
        );
        let lua = include_str!("../../bridge/stainless_reaper_mcp_bridge.lua");
        assert!(
            lua.contains("value ~= -1 and (value < 0 or value > 60)"),
            "Lua item.set_fade contract reference"
        );
    }

    #[tokio::test]
    async fn cleanup_preserves_tombstones_when_json_removal_fails_so_no_reexecution() {
        let temp = tempfile::tempdir().unwrap();
        let inbox = temp.path().join("inbox");
        tokio::fs::create_dir_all(&inbox).await.unwrap();
        let id = uuid::Uuid::new_v4();
        tokio::fs::write(inbox.join(format!("{id}.json")), b"{}")
            .await
            .unwrap();
        tokio::fs::write(inbox.join(format!("{id}.json.done")), b"1")
            .await
            .unwrap();
        tokio::fs::write(inbox.join(format!("{id}.json.claim")), b"1")
            .await
            .unwrap();
        let resp = temp.path().join("outbox.json");
        tokio::fs::write(&resp, b"{}").await.unwrap();

        finalize_after_json_removal(&inbox, id, &resp, false).await;
        assert!(inbox.join(format!("{id}.json")).exists());
        assert!(
            inbox.join(format!("{id}.json.cancel")).exists(),
            "cancel written when .json removal failed"
        );
        assert!(
            inbox.join(format!("{id}.json.done")).exists(),
            "done kept while .json exists"
        );
        assert!(
            inbox.join(format!("{id}.json.claim")).exists(),
            "claim kept while .json exists"
        );
        assert!(!resp.exists(), "response file removed after caller got it");

        finalize_after_json_removal(&inbox, id, &resp, true).await;
        assert!(!inbox.join(format!("{id}.json.done")).exists());
        assert!(!inbox.join(format!("{id}.json.claim")).exists());
        assert!(
            inbox.join(format!("{id}.json.cancel")).exists(),
            "cancel never deleted by cleanup"
        );
    }

    #[tokio::test]
    async fn janitor_collects_unmarked_orphan_json_only_after_age() {
        let temp = tempfile::tempdir().unwrap();
        let inbox = temp.path().join("inbox");
        tokio::fs::create_dir_all(&inbox).await.unwrap();
        let id = uuid::Uuid::new_v4();
        let base = format!("{id}.json");
        tokio::fs::write(inbox.join(&base), b"{}").await.unwrap();
        janitor_eel2_inbox_markers(&inbox, Duration::from_secs(30)).await;
        assert!(
            inbox.join(&base).exists(),
            "fresh unmarked .json not deleted"
        );
        janitor_eel2_inbox_markers(&inbox, Duration::ZERO).await;
        assert!(
            !inbox.join(&base).exists(),
            "aged unmarked orphan .json swept"
        );
        assert!(
            !inbox.join(format!("{base}.cancel")).exists(),
            "swept cancel removed once .json gone"
        );
    }

    #[tokio::test]
    async fn strict_eel2_mode_rejects_safety_fallback_command_with_explicit_error() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(false);
        let resp = client
            .execute(BridgeRequest::new("fx.set_param", json!({})))
            .await
            .unwrap();
        assert!(!resp.ok);
        let err = resp.error.unwrap();
        assert_eq!(err.code, "EEL2_UNSAFE_HANDLER", "{err:?}");
        let eel_inbox = root.join("adapters/eel2/inbox");
        assert!(
            !eel_inbox.exists()
                || std::fs::read_dir(&eel_inbox).unwrap().all(|e| !e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".json")),
            "unsafe strict request must not be queued to EEL2"
        );
    }

    #[tokio::test]
    async fn dead_eel2_unclaimed_timeout_fails_over_to_live_lua_when_fallback_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone())
            .with_adapter(BridgeAdapterMode::Eel2)
            .with_eel2_fallback(true);
        let lua_responder = spawn_one_shot_responder(root.clone(), "lua", true).await;
        let resp = client
            .execute_with_timeout(
                BridgeRequest::new("bridge.ping", json!({})),
                Duration::from_millis(120),
            )
            .await
            .expect("unclaimed EEL2 timeout fails over to live Lua");
        assert!(resp.ok);
        assert_eq!(resp.engine.as_deref(), Some("lua"));
        lua_responder.await.unwrap();
        let eel_inbox = root.join("adapters/eel2/inbox");
        let names: Vec<String> = std::fs::read_dir(&eel_inbox)
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.file_name().to_string_lossy().into_owned()))
            .collect();
        assert!(
            names.iter().all(|n| !n.ends_with(".json")),
            "EEL2 inbox .json removed before failover: {names:?}"
        );
    }

    #[test]
    fn adapter_mode_and_lists_are_consistent() {
        let mode = BridgeAdapterMode::Eel2;
        assert_eq!(mode.as_str(), "eel2");
        assert_eq!(EEL2_NATIVE_COMMANDS.len(), 103);
    }
}

#[cfg(test)]
mod bridge_identity_status_tests {
    use super::*;

    #[test]
    fn compute_main_thread_stall_criteria() {
        let now = 10_000_000u64;
        let stale_ts = now - 35_000;
        assert!(compute_main_thread_stall(now, false, Some("o1"), Some(stale_ts), Some("o1")));
        assert!(!compute_main_thread_stall(now, true, Some("o1"), Some(stale_ts), Some("o1")), "alive bridge is not stalled");
        assert!(!compute_main_thread_stall(now, false, Some("o1"), Some(stale_ts), Some("o2")), "different lock owner means lock was reclaimed, not same-owner freeze");
        assert!(!compute_main_thread_stall(now, false, Some("o1"), Some(now - 500_000), Some("o1")), "lock older than 120s grace is stale orphan, not active stall signal");
        assert!(!compute_main_thread_stall(now, false, Some("o1"), Some(now - 2_000), Some("o1")), "fresh lock timestamp (<5s) is not stalled");
        assert!(!compute_main_thread_stall(now, false, None, None, Some("o1")), "missing lock timestamp cannot signal stall");
    }

    #[tokio::test]
    async fn status_reports_lock_owner_path_and_main_thread_stall_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bridge_root");
        std::fs::create_dir_all(&root).unwrap();
        let client = BridgeClient::with_root(root.clone()).with_adapter(BridgeAdapterMode::Lua);
        let now = unix_time_ms();
        let stale = now - 35_000;
        std::fs::write(
            root.join("heartbeat.json"),
            serde_json::to_string(&serde_json::json!({
                "alive_at_unix_ms": stale, "owner": "lua_owner_1", "project_file_path": "/p/a.rpp"
            })).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("bridge.lock"),
            serde_json::to_string(&serde_json::json!({
                "owner": "lua_owner_1", "alive_at_unix_ms": stale, "project_file_path": ""
            })).unwrap(),
        )
        .unwrap();

        let st = client.status().await;
        assert!(!st.alive, "{st:?}");
        assert_eq!(st.lock_owner.as_deref(), Some("lua_owner_1"), "{st:?}");
        assert_eq!(st.lock_project_file_path.as_deref(), Some(""), "Untitled lock project_file_path exposed as empty string for diagnostics: {st:?}");
        assert!(st.lock_alive_age_ms.is_some_and(|a| a >= 35_000), "{st:?}");
        assert!(st.suspected_main_thread_stall, "{st:?}");
        let hint = st.stall_hint.as_deref().unwrap_or("");
        assert!(hint.contains("do NOT run reaper_setup") || hint.contains("Do NOT run reaper_setup"), "{hint}");
        assert!(hint.contains("track_job_status"), "{hint}");

        let fresh = unix_time_ms();
        std::fs::write(
            root.join("heartbeat.json"),
            serde_json::to_string(&serde_json::json!({
                "alive_at_unix_ms": fresh, "owner": "lua_owner_1"
            })).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("bridge.lock"),
            serde_json::to_string(&serde_json::json!({
                "owner": "lua_owner_1", "alive_at_unix_ms": fresh, "project_file_path": "/p/a.rpp"
            })).unwrap(),
        )
        .unwrap();
        let st2 = client.status().await;
        assert!(st2.alive && !st2.suspected_main_thread_stall, "{st2:?}");
        assert!(st2.stall_hint.is_none(), "{st2:?}");
    }

    fn hb(sha: Option<&str>, build_version: Option<&str>) -> Heartbeat {
        let mut v = serde_json::json!({"alive_at_unix_ms": unix_time_ms()});
        if let Some(s) = sha {
            v["script_sha256_prefix"] = serde_json::json!(s);
        }
        if let Some(b) = build_version {
            v["build_version"] = serde_json::json!(b);
        }
        serde_json::from_value(v).unwrap()
    }

    #[tokio::test]
    async fn status_reports_expected_hashes_and_stale_flags_per_adapter() {
        let client = BridgeClient::new();
        let mut status = client.status().await;
        let exp_lua = expected_lua_for_test();
        let exp_eel = expected_eel_for_test();
        let l = hb(Some(&exp_lua), Some("1.4.2"));
        let e = hb(Some(&exp_eel), Some("1.4.2"));
        apply_bridge_build_identity(&mut status, Some(&l), true, Some(&e), true);
        assert!(!status.stale_lua_bridge && !status.stale_eel2_bridge);
        assert_eq!(status.bridge_identity, "matched");
        assert_eq!(status.lua_bridge_build_version.as_deref(), Some("1.4.2"));
        assert_eq!(status.expected_lua_sha256_prefix, exp_lua);

        // Legacy running Lua bridge without sha field is reported as legacy_unversioned and stale, EEL2 stays matched.
        let legacy_l = hb(None, None);
        apply_bridge_build_identity(&mut status, Some(&legacy_l), true, Some(&e), true);
        assert!(status.stale_lua_bridge);
        assert!(!status.stale_eel2_bridge);
        assert_eq!(status.lua_bridge_identity, "legacy_unversioned");
        assert_eq!(status.lua_bridge_build_version, None);
        assert_eq!(status.bridge_identity, "stale");

        // Dead bridge is not marked stale.
        apply_bridge_build_identity(&mut status, Some(&legacy_l), false, Some(&e), true);
        assert!(!status.stale_lua_bridge);
        assert_eq!(status.lua_bridge_identity, "not_running");
        assert_eq!(status.bridge_identity, "matched");
    }

    fn expected_lua_for_test() -> String {
        crate::bridge_identity::expected_lua_sha256_prefix().to_string()
    }
    fn expected_eel_for_test() -> String {
        crate::bridge_identity::expected_eel2_sha256_prefix().to_string()
    }
}

#[cfg(test)]
mod issue8_eel2_tests {
    #[test]
    fn issue8_eel2_selection_guid_api_list_fixes_present() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        let s = eel.find("function ext2_1030()").unwrap();
        let sub = &eel[s..s + 1200];
        assert!(
            sub.contains("kv_num(\"start\", z_v)"),
            "EEL2 start must be out-param z_v: {sub}"
        );
        assert!(
            !sub.contains("st_t = GetSet_LoopTimeRange"),
            "EEL2 must not use GetSet_LoopTimeRange return value"
        );
        assert!(sub.contains("loop_selection"));

        assert!(eel.contains("function item_guid_eel("));
        assert!(eel.contains("function norm_guid_eel("));
        assert!(eel.contains("item_guid_eel(it, #it_guid_out); kv_str(\"guid\", #it_guid_out);"));
        assert!(eel.contains("kv_int(\"total_count\", cand_c)"));
        assert!(eel.contains("function contains_ci("));
        assert!(eel.contains("contains_ci(\"GetSet_LoopTimeRange\", #ap_qsearch)"));
        assert!(eel.contains("arg_str(args, \"query\", 0, 0, #ap_qsearch)"));
    }
}

#[cfg(test)]
mod audit_eel_fix_tests {
    fn eel_paren_balance(body: &str) -> i32 {
        let mut bal = 0i32;
        let mut in_str = false;
        let mut in_comment = false;
        let mut esc = false;
        let chars: Vec<char> = body.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let next = if i + 1 < chars.len() { chars[i + 1] } else { '\0' };
            if in_comment {
                if c == '\n' { in_comment = false; }
                i += 1;
                continue;
            }
            if in_str {
                if esc { esc = false; i += 1; continue; }
                if c == char::from(92) { esc = true; i += 1; continue; }
                if c == '"' { in_str = false; }
                i += 1;
                continue;
            }
            if c == '/' && next == '/' { in_comment = true; i += 2; continue; }
            if c == '"' { in_str = true; }
            if c == '(' { bal += 1; }
            if c == ')' { bal -= 1; }
            i += 1;
        }
        bal
    }

    #[test]
    fn audit_eel_fx_get_params_and_midi_notes_parity() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        let lua = include_str!("../../bridge/stainless_reaper_mcp_bridge.lua");

        let s1 = eel.find("function ext1_1069(args)").unwrap();
        let sub1 = &eel[s1..s1 + 6000];
        for k in ["param_indices", "name_contains", "offset", "min_index", "max_index"] {
            assert!(sub1.contains(&format!("\"{k}\"")), "ext1_1069 missing {k}");
        }
        assert!(eel.contains("emit_fx_params_filtered_obj(g_tr_res, g_fx_res, g_mr_params);"));

        let ef = eel.find("function emit_param_value_fields(").unwrap();
        let sub_ef = &eel[ef..ef + 1500];
        for tok in ["emit_display_value_roundtrip", "raw_param_value", "param_min", "param_max", "TrackFX_GetParam(tr, fx, p, pmin, pmax)"] {
            assert!(sub_ef.contains(tok), "emit_param_value_fields missing {tok}");
        }

        let m2 = eel.find("function ext2_1082()").unwrap();
        let sub_m2 = &eel[m2..m2 + 3000];
        for tok in ["start_project_beats", "end_project_beats", "round6_eel", "proj_qn0"] {
            assert!(sub_m2.contains(tok), "ext2_1082 missing {tok}");
        }

        let gs = eel.find("function api_getset_should_undo(").unwrap();
        let sub_gs = &eel[gs..gs + 1200];
        assert!(sub_gs.contains("mid == 256"));
        assert!(sub_gs.contains("mid == 518"));

        assert_eq!(eel_paren_balance(eel), 0, "whole EEL2 paren balance mismatch");

        // mutating=true counts must match across Lua catalog, EEL2 api_is_mutating and Rust meta JSON.
        let lua_mut_count = lua.lines()
            .filter(|l| l.starts_with("{[\"name\"] = ") && l.contains("[\"mutating\"] = true"))
            .count();
        let am_start = eel.find("function api_is_mutating(").unwrap();
        let am_end = am_start + 20 + eel[am_start + 20..].find("\nfunction ").unwrap();
        let eel_mut_count = eel[am_start..am_end].matches("? ( r = 1 );").count();
        let meta_rows: Vec<(String, bool, i64, i64)> = serde_json::from_str(include_str!("../api_catalog_meta.json")).unwrap();
        let meta_mut_count = meta_rows.iter().filter(|r| r.1).count();
        assert_eq!(lua_mut_count, 275, "unexpected Lua mutating=true count");
        assert_eq!(eel_mut_count, lua_mut_count, "EEL2 vs Lua mutating count mismatch");
        assert_eq!(meta_mut_count, lua_mut_count, "meta json vs Lua mutating count mismatch");
    }

    #[tokio::test]
    async fn corrupt_non_utf8_outbox_response_removed_and_fails_fast() {
        use std::time::Duration;
        use serde_json::json;
        use super::{BridgeClient, BridgeError, BridgeRequest};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let client = BridgeClient::with_root(root.clone());
        let req = BridgeRequest::new("fx.get_chunk", json!({"track_index": 0, "fx_index": 0}));
        let req_id = req.id;
        let sim_root = root.clone();
        let sim = tokio::spawn(async move {
            let inbox_file = sim_root.join("inbox").join(format!("{req_id}.json"));
            let proc_dir = sim_root.join("processing");
            tokio::fs::create_dir_all(&proc_dir).await.unwrap();
            loop {
                let dst = proc_dir.join(format!("{req_id}.json"));
                if tokio::fs::rename(&inbox_file, &dst).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let outbox_dir = sim_root.join("outbox");
            tokio::fs::create_dir_all(&outbox_dir).await.unwrap();
            let mut bad_json = b"{\"version\":4,\"id\":\"".to_vec();
            bad_json.extend_from_slice(req_id.to_string().as_bytes());
            bad_json.extend_from_slice(b"\",\"ok\":true,\"data\":\"");
            bad_json.push(0xb1); // raw non-UTF-8 byte like binary PRESETNAME
            bad_json.extend_from_slice(b"\"}");
            tokio::fs::write(outbox_dir.join(format!("{req_id}.json")), &bad_json).await.unwrap();
        });

        let started = std::time::Instant::now();
        let err = client
            .execute_on_root(&req, &root, Duration::from_secs(5))
            .await
            .expect_err("corrupt non-UTF-8 response must error, not silently time out");
        let elapsed = started.elapsed();
        sim.await.unwrap();
        assert!(elapsed < Duration::from_secs(2), "must fail fast instead of 5s timeout, took {elapsed:?}: {err:?}");
        assert!(matches!(err, BridgeError::InvalidResponseFile { .. }), "expected InvalidResponseFile, got {err:?}");
        assert!(!root.join("outbox").join(format!("{req_id}.json")).exists(), "corrupt response file must be removed from outbox");
    }
    #[test]
    fn audit_eel_emit_jstr_handles_non_utf8_bytes() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        assert!(eel.contains("function is_valid_utf8_eel(s)"));
        assert!(eel.contains("u8ok = is_valid_utf8_eel(s);"));
        assert!(eel.contains("(u8ok == 0 && c >= 128) ? ("));
        assert!(eel.contains("kv_bool(\"chunk_non_utf8\", is_valid_utf8_eel(#chunk_buf) ? 0 : 1);"));
        assert_eq!(eel_paren_balance(eel), 0, "whole EEL2 paren balance mismatch");
    }

    #[test]
    fn eel2_preset_index_and_marker_region_end_parity_fixes() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        assert!(eel.contains("pi = TrackFX_GetPresetIndex(tr, fx, tp);"));
        assert!(!eel.contains("TrackFX_GetPresetIndex(tr, fx, pi, tp);"));
        assert_eq!(
            eel.matches("pi_p = TrackFX_GetPresetIndex(g_tr_res, g_fx_res, tp_p);").count(),
            2,
            "both fx.set_preset and fx.navigate_preset EEL2 handlers must capture preset index return"
        );
        assert!(!eel.contains("TrackFX_GetPresetIndex(g_tr_res, g_fx_res, pi_p, tp_p);"));
        let m = eel.find("function emit_marker_info_idx(").unwrap();
        let sub = &eel[m..m + 500];
        let init_pos = sub.find("rend = 0;").expect("region_end local must be zeroed for point markers");
        let enum_pos = sub.find("EnumProjectMarkers3(").unwrap();
        assert!(init_pos < enum_pos, "rend = 0 initialization must precede EnumProjectMarkers3");
        assert_eq!(eel_paren_balance(eel), 0, "whole EEL2 paren balance mismatch");
    }

    #[test]
    fn eel2_display_parser_accepts_decimal_comma() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        let s = eel.find("function emit_display_value_roundtrip(").unwrap();
        let e = eel[s + 30..].find("\nfunction ").map(|o| s + 30 + o).unwrap_or(eel.len());
        let sub = &eel[s..e];
        assert!(sub.contains("ch2 == 44 || ch2 == 46"), "EEL2 display parser must accept comma token chars");
        assert!(sub.contains("lc > ld"), "EEL2 display parser must pick rightmost decimal separator");
        assert!(sub.contains("? 44 : 46"), "EEL2 display parser must support comma decimal separator");
        assert_eq!(eel_paren_balance(eel), 0, "whole EEL2 paren balance mismatch");
    }

    #[test]
    fn eel2_lock_ownership_grace_and_transient_read_tolerance() {
        let eel = include_str!("../../bridge/stainless_reaper_mcp_bridge.eel");
        let s = eel.find("function eel2_other_owner_fresh(").unwrap();
        let e = eel[s + 30..]
            .find("\nfunction ")
            .map(|o| s + 30 + o)
            .unwrap_or(eel.len());
        assert!(
            eel[s..e].contains("age < 120000"),
            "EEL2 lock ownership grace must be 120s for >30s render blocks"
        );
        assert!(eel.contains("function eel2_self_lock_state()"));
        let l = eel.find("function eel2_main_loop()").unwrap();
        let le = eel[l + 25..]
            .find("\nfunction ")
            .map(|o| l + 25 + o)
            .unwrap_or(eel.len());
        let loop_src = &eel[l..le];
        assert!(
            loop_src.contains("eel2_self_lock_state()"),
            "EEL2 loop must check lock ownership every stop tick"
        );
        assert!(
            loop_src.contains("now - lock_bad_since >= 10.0"),
            "EEL2 loop must tolerate transient unreadable lock reads"
        );
        assert!(
            loop_src.contains("eel2_standby_t"),
            "EEL2 loop must track standby foreign-owner observation instead of dying on first sight"
        );
        let ls = eel.find("function write_lock_eel()").unwrap();
        let le2 = eel[ls + 25..]
            .find("\nfunction ")
            .map(|o| ls + 25 + o)
            .unwrap_or(eel.len());
        assert!(
            eel[ls..le2].contains("project_file_path"),
            "EEL2 bridge.lock must record project_file_path"
        );
        assert!(
            eel.contains("PROJECT_MISMATCH") && eel.contains("expected_project_file"),
            "EEL2 must guard expected_project_file"
        );
        assert_eq!(
            eel_paren_balance(eel),
            0,
            "whole EEL2 paren balance mismatch"
        );
    }

    #[tokio::test]
    async fn bridge_client_attaches_expected_project_file_from_target_heartbeat() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::fs::create_dir_all(root.join("inbox")).await.unwrap();
        tokio::fs::create_dir_all(root.join("outbox"))
            .await
            .unwrap();
        tokio::fs::write(
            root.join("heartbeat.json"),
            r#"{"alive_at_unix_ms":9999999999999,"project_file_path":"D:/music/song.rpp"}"#,
        )
        .await
        .unwrap();

        let client = super::BridgeClient::with_root(root.clone());
        let req = crate::bridge::BridgeRequest::new(
            "track.set_volume",
            serde_json::json!({"track_index": 0, "volume_db": -3.0}),
        );
        let id = req.id;
        let root_sim = root.clone();
        let sim = tokio::spawn(async move {
            let path = root_sim.join("inbox").join(format!("{id}.json"));
            for _ in 0..100 {
                if let Ok(raw) = tokio::fs::read_to_string(&path).await {
                    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
                    let resp = serde_json::json!({
                        "version": 4, "id": id, "ok": true, "engine": "lua", "data": {"got_expected": v["expected_project_file"]}
                    });
                    tokio::fs::write(
                        root_sim.join("outbox").join(format!("{id}.json")),
                        serde_json::to_vec(&resp).unwrap(),
                    )
                    .await
                    .unwrap();
                    return v;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("bridge request not written");
        });
        let resp = client.execute(req).await.unwrap();
        assert!(resp.ok);
        let seen = sim.await.unwrap();
        assert_eq!(
            seen["expected_project_file"],
            serde_json::json!("D:/music/song.rpp"),
            "BridgeClient must attach expected_project_file to envelope: {seen}"
        );
        assert_eq!(
            resp.data.unwrap()["got_expected"],
            serde_json::json!("D:/music/song.rpp")
        );

        // bridge.ping and Untitled heartbeat stay unbound so diagnostics can reach any bridge owner.
        let ping = crate::bridge::BridgeRequest::new("bridge.ping", serde_json::json!({}));
        let pid = ping.id;
        let root_sim2 = root.clone();
        let sim2 = tokio::spawn(async move {
            let path = root_sim2.join("inbox").join(format!("{pid}.json"));
            for _ in 0..100 {
                if let Ok(raw) = tokio::fs::read_to_string(&path).await {
                    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
                    let resp = serde_json::json!({"version": 4, "id": pid, "ok": true, "engine": "lua", "data": {}});
                    tokio::fs::write(
                        root_sim2.join("outbox").join(format!("{pid}.json")),
                        serde_json::to_vec(&resp).unwrap(),
                    )
                    .await
                    .unwrap();
                    return v;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("ping not written");
        });
        let _ = client.execute(ping).await.unwrap();
        let pv = sim2.await.unwrap();
        assert!(
            pv.get("expected_project_file").is_none(),
            "bridge.ping must not be pinned to expected project: {pv}"
        );
    }

    #[tokio::test]
    async fn outbox_janitor_removes_only_stale_json_responses() {
        use std::time::{Duration, SystemTime};
        let temp = tempfile::tempdir().unwrap();
        let stale = temp.path().join("stale.json");
        let fresh = temp.path().join("fresh.json");
        let tmp_leftover = temp.path().join("stale.json.tmp");
        let marker = temp.path().join("stale.json.done");
        for p in [&stale, &fresh, &tmp_leftover, &marker] {
            std::fs::write(p, b"{}").unwrap();
        }
        let old_time = SystemTime::now() - Duration::from_secs(180);
        for p in [&stale, &tmp_leftover, &marker] {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(old_time)).unwrap();
        }
        super::janitor_outbox_responses(temp.path(), Duration::from_secs(60)).await;
        assert!(!stale.exists(), "stale outbox response must be removed");
        assert!(fresh.exists(), "fresh outbox response must be kept");
        assert!(tmp_leftover.exists(), "non-.json files must be left alone");
        assert!(marker.exists(), "marker files must be left alone");
    }

}
