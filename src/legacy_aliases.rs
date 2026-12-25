use serde_json::{Map, Value, json};

#[derive(Debug, Clone)]
pub struct LegacyAlias {
    pub old_name: &'static str,
    pub new_name: &'static str,
    pub fixed_args: &'static [(&'static str, &'static str)],
    pub forwarded_args: &'static [&'static str],
    pub auto_execute: bool,
    pub example_arguments: &'static str,
    pub direct_bridge_command: Option<&'static str>,
}

const fn auto(
    old_name: &'static str,
    new_name: &'static str,
    fixed_args: &'static [(&'static str, &'static str)],
    forwarded_args: &'static [&'static str],
    example_arguments: &'static str,
) -> LegacyAlias {
    LegacyAlias {
        old_name,
        new_name,
        fixed_args,
        forwarded_args,
        auto_execute: true,
        example_arguments,
        direct_bridge_command: None,
    }
}

const fn native_bridge(
    old_name: &'static str,
    forwarded_args: &'static [&'static str],
    example_arguments: &'static str,
    command: &'static str,
) -> LegacyAlias {
    LegacyAlias {
        old_name,
        new_name: "send_edit",
        fixed_args: &[],
        forwarded_args,
        auto_execute: true,
        example_arguments,
        direct_bridge_command: Some(command),
    }
}

pub static LEGACY_ALIASES: &[LegacyAlias] = &[
    auto(
        "track_get_all",
        "track_read",
        &[("action", "list")],
        &[],
        r#"{}"#,
    ),
    auto(
        "track_get_info",
        "track_read",
        &[("action", "get")],
        &["track_index"],
        r#"{"track_index": 0}"#,
    ),
    auto(
        "track_get_mixer_state",
        "track_read",
        &[("action", "mixer_state")],
        &[],
        r#"{}"#,
    ),
    auto(
        "track_get_peak",
        "track_read",
        &[("action", "peak")],
        &["track_index"],
        r#"{"track_index": 0}"#,
    ),
    auto(
        "track_get_instruments",
        "track_read",
        &[("action", "instruments")],
        &[],
        r#"{}"#,
    ),
    auto(
        "track_set_volume",
        "track_write",
        &[("action", "volume")],
        &["track_index", "volume_db"],
        r#"{"track_index": 0, "volume_db": -6.0}"#,
    ),
    auto(
        "track_set_pan",
        "track_write",
        &[("action", "pan")],
        &["track_index", "pan"],
        r#"{"track_index": 0, "pan": 0.25}"#,
    ),
    auto(
        "track_set_mute",
        "track_write",
        &[("action", "mute")],
        &["track_index", "mute"],
        r#"{"track_index": 0, "mute": true}"#,
    ),
    auto(
        "track_set_solo",
        "track_write",
        &[("action", "solo")],
        &["track_index", "solo"],
        r#"{"track_index": 0, "solo": true}"#,
    ),
    auto(
        "track_set_record_arm",
        "track_write",
        &[("action", "record_arm")],
        &["track_index", "arm"],
        r#"{"track_index": 0, "arm": true}"#,
    ),
    auto(
        "track_set_color",
        "track_write",
        &[("action", "color")],
        &["track_index", "r", "g", "b"],
        r#"{"track_index": 0, "r": 10, "g": 20, "b": 30}"#,
    ),
    auto(
        "track_set_input",
        "track_write",
        &[("action", "input")],
        &["track_index", "input_index"],
        r#"{"track_index": 0, "input_index": 0}"#,
    ),
    auto(
        "track_set_folder",
        "track_write",
        &[("action", "folder")],
        &["track_index", "folder_depth"],
        r#"{"track_index": 0, "folder_depth": 1}"#,
    ),
    auto(
        "track_set_automation_mode",
        "track_write",
        &[("action", "automation_mode")],
        &["track_index", "mode"],
        r#"{"track_index": 0, "mode": 1}"#,
    ),
    auto(
        "track_set_display",
        "track_write",
        &[("action", "display")],
        &[
            "track_indices",
            "show_in_arrange",
            "show_in_mixer",
            "height",
        ],
        r#"{"track_indices": [0], "height": 64}"#,
    ),
    auto(
        "track_set_phase",
        "track_write",
        &[("action", "phase")],
        &["track_index", "invert"],
        r#"{"track_index": 0, "invert": true}"#,
    ),
    auto(
        "track_set_width",
        "track_write",
        &[("action", "width")],
        &["track_index", "width"],
        r#"{"track_index": 0, "width": 1.0}"#,
    ),
    auto(
        "track_set_channels",
        "track_write",
        &[("action", "channels")],
        &["track_index", "channels"],
        r#"{"track_index": 0, "channels": 8}"#,
    ),
    auto(
        "track_set_monitor",
        "track_write",
        &[("action", "monitor")],
        &["track_index", "monitor", "device", "channel", "arm"],
        r#"{"track_index": 0, "monitor": 1}"#,
    ),
    auto(
        "track_set_master_send",
        "track_write",
        &[("action", "master_send")],
        &["track_index", "enabled"],
        r#"{"track_index": 0, "enabled": false}"#,
    ),
    auto(
        "track_rename",
        "track_write",
        &[("action", "rename")],
        &["track_index", "name"],
        r#"{"track_index": 0, "name": "Vocals"}"#,
    ),
    auto(
        "project_get_overview",
        "project_read",
        &[("section", "overview")],
        &[],
        r#"{}"#,
    ),
    auto(
        "project_get_change_count",
        "project_read",
        &[("section", "change_count")],
        &[],
        r#"{}"#,
    ),
    auto(
        "project_get_metadata",
        "project_read",
        &[("section", "metadata")],
        &[],
        r#"{}"#,
    ),
    auto(
        "project_get_notes",
        "project_read",
        &[("section", "notes")],
        &[],
        r#"{}"#,
    ),
    auto(
        "project_get_notes_info",
        "project_read",
        &[("section", "notes_info")],
        &[],
        r#"{}"#,
    ),
    auto(
        "project_get_undo_state",
        "project_read",
        &[("section", "undo_state")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_get_selected_tracks",
        "selection_read",
        &[("action", "tracks")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_get_selected_items",
        "selection_read",
        &[("action", "items")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_get_time",
        "selection_read",
        &[("action", "time")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_set_time",
        "selection_write",
        &[("action", "set_time")],
        &["start", "end"],
        r#"{"start": 0.0, "end": 8.0}"#,
    ),
    auto(
        "selection_set_loop",
        "selection_write",
        &[("action", "set_loop")],
        &["start", "end"],
        r#"{"start": 0.0, "end": 8.0}"#,
    ),
    auto(
        "selection_select_all_items",
        "selection_write",
        &[("action", "select_all_items")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_deselect_all_items",
        "selection_write",
        &[("action", "deselect_all_items")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_select_all_tracks",
        "selection_write",
        &[("action", "select_all_tracks")],
        &[],
        r#"{}"#,
    ),
    auto(
        "selection_deselect_all_tracks",
        "selection_write",
        &[("action", "deselect_all_tracks")],
        &[],
        r#"{}"#,
    ),
    auto(
        "transport_play",
        "transport_control",
        &[("action", "play")],
        &[],
        r#"{}"#,
    ),
    auto(
        "transport_stop",
        "transport_control",
        &[("action", "stop")],
        &[],
        r#"{}"#,
    ),
    auto(
        "transport_pause",
        "transport_control",
        &[("action", "pause")],
        &[],
        r#"{}"#,
    ),
    auto(
        "transport_record",
        "transport_control",
        &[("action", "record")],
        &[],
        r#"{}"#,
    ),
    auto(
        "transport_set_position",
        "transport_control",
        &[("action", "set_position")],
        &["seconds"],
        r#"{"seconds": 12.5}"#,
    ),
    auto(
        "transport_set_bpm",
        "transport_control",
        &[("action", "set_bpm")],
        &["bpm"],
        r#"{"bpm": 128.0}"#,
    ),
    auto(
        "transport_set_time_signature",
        "transport_control",
        &[("action", "set_time_signature")],
        &["numerator", "denominator"],
        r#"{"numerator": 6, "denominator": 8}"#,
    ),
    auto(
        "transport_set_playrate",
        "transport_control",
        &[("action", "set_playrate")],
        &["rate"],
        r#"{"rate": 1.25}"#,
    ),
    auto(
        "transport_set_metronome",
        "transport_control",
        &[("action", "set_metronome")],
        &["enabled"],
        r#"{"enabled": true}"#,
    ),
    auto(
        "transport_set_repeat",
        "transport_control",
        &[("action", "set_repeat")],
        &["enabled"],
        r#"{"enabled": true}"#,
    ),
    auto(
        "item_take_add",
        "item_take_edit",
        &[("action", "add")],
        &["item_index"],
        r#"{"item_index": 0}"#,
    ),
    auto(
        "item_take_crop",
        "item_take_edit",
        &[("action", "crop")],
        &["item_index"],
        r#"{"item_index": 0}"#,
    ),
    auto(
        "item_take_delete",
        "item_take_edit",
        &[("action", "delete")],
        &["item_index", "take_index"],
        r#"{"item_index": 0, "take_index": 0}"#,
    ),
    auto(
        "item_take_explode",
        "item_take_edit",
        &[("action", "explode")],
        &["item_index"],
        r#"{"item_index": 0}"#,
    ),
    auto(
        "item_take_rename",
        "item_take_edit",
        &[("action", "rename")],
        &["item_index", "name", "take_index"],
        r#"{"item_index": 0, "name": "Alt take"}"#,
    ),
    auto(
        "item_take_set_active",
        "item_take_edit",
        &[("action", "set_active")],
        &["item_index", "take_index"],
        r#"{"item_index": 0, "take_index": 1}"#,
    ),
    auto(
        "item_take_set_pitch",
        "item_take_edit",
        &[("action", "set_pitch")],
        &["item_index", "semitones", "take_index", "track_index"],
        r#"{"item_index": 0, "semitones": -2.0}"#,
    ),
    auto(
        "item_take_set_playrate",
        "item_take_edit",
        &[("action", "set_playrate")],
        &[
            "item_index",
            "rate",
            "pitch_semitones",
            "preserve_pitch",
            "keep_length",
            "take_index",
            "track_index",
        ],
        r#"{"item_index": 0, "rate": 1.1, "keep_length": false}"#,
    ),
    native_bridge(
        "send_set_volume",
        &["track_index", "send_index", "volume_db"],
        r#"{"track_index": 0, "send_index": 0, "volume_db": -9.0}"#,
        "send.set_volume",
    ),
    native_bridge(
        "send_set_pan",
        &["track_index", "send_index", "pan"],
        r#"{"track_index": 0, "send_index": 0, "pan": 0.5}"#,
        "send.set_pan",
    ),
    native_bridge(
        "send_set_mute",
        &["track_index", "send_index", "mute"],
        r#"{"track_index": 0, "send_index": 0, "mute": true}"#,
        "send.set_mute",
    ),
    native_bridge(
        "send_set_channels",
        &["track_index", "send_index", "src_chan", "dest_chan"],
        r#"{"track_index": 0, "send_index": 0, "src_chan": 0, "dest_chan": 2}"#,
        "send.set_channels",
    ),
    native_bridge(
        "send_set_midi_channel",
        &[
            "track_index",
            "send_index",
            "midi_source_channel",
            "midi_dest_channel",
        ],
        r#"{"track_index": 0, "send_index": 0, "midi_source_channel": 0, "midi_dest_channel": 1}"#,
        "send.set_midi_channel",
    ),
];

pub fn all_legacy_aliases() -> &'static [LegacyAlias] {
    LEGACY_ALIASES
}

pub fn find_legacy_alias(name: &str) -> Option<&'static LegacyAlias> {
    let trimmed = name.trim();
    if let Some(a) = LEGACY_ALIASES.iter().find(|a| a.old_name == trimmed) {
        return Some(a);
    }
    let norm = trimmed.to_ascii_lowercase().replace('-', "_");
    LEGACY_ALIASES.iter().find(|a| a.old_name == norm)
}

fn fixed_args_map(alias: &LegacyAlias) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in alias.fixed_args {
        m.insert((*k).to_string(), Value::String((*v).to_string()));
    }
    m
}

pub fn translate_alias_args(
    alias: &LegacyAlias,
    caller_args: &Map<String, Value>,
) -> Map<String, Value> {
    let mut out = fixed_args_map(alias);
    for field in alias.forwarded_args {
        if let Some(v) = caller_args.get(*field)
            && !v.is_null()
        {
            out.insert((*field).to_string(), v.clone());
        }
    }
    if let Some(d) = caller_args.get("dry_run")
        && !d.is_null()
    {
        out.insert("dry_run".into(), d.clone());
    }
    out
}

pub fn argument_map_value(alias: &LegacyAlias) -> Value {
    let execution = match alias.direct_bridge_command {
        Some(cmd) => format!(
            "Executes native bridge command '{cmd}' directly (preserves original range/clamp semantics and undo label), while describe/dry_run/schema checks use '{}'.",
            alias.new_name
        ),
        None => format!(
            "Executes replacement tool '{}' after injecting fixed_args and copying forwarded_args.",
            alias.new_name
        ),
    };
    json!({
        "fixed_args": Value::Object(fixed_args_map(alias)),
        "forwarded_args": alias.forwarded_args,
        "auto_execute": alias.auto_execute,
        "direct_bridge_command": alias.direct_bridge_command,
        "execution": execution,
        "note": format!(
            "Server injects fixed_args (e.g. action/section) and copies matching forwarded_args from your legacy arguments. You pass legacy field names to reaper_tool_call; for calling '{}' directly use the translated schema fields.",
            alias.new_name
        ),
    })
}

fn is_int_in(v: &Value, min: i64, max: i64) -> bool {
    v.as_i64().is_some_and(|n| n >= min && n <= max)
}

fn finite_num(v: &Value) -> bool {
    v.as_f64().is_some_and(f64::is_finite)
}

pub fn validate_direct_args(
    alias: &LegacyAlias,
    map: &Map<String, Value>,
) -> Option<(&'static str, String)> {
    let cmd = alias.direct_bridge_command?;
    if !map
        .get("track_index")
        .is_some_and(|v| is_int_in(v, 0, i64::MAX))
    {
        return Some((
            "VALUE_OUT_OF_RANGE",
            "track_index must be an integer >= 0".into(),
        ));
    }
    if !map
        .get("send_index")
        .is_some_and(|v| is_int_in(v, 0, i64::MAX))
    {
        return Some((
            "VALUE_OUT_OF_RANGE",
            "send_index must be an integer >= 0".into(),
        ));
    }
    match cmd {
        "send.set_volume" => {
            if !map.get("volume_db").is_some_and(finite_num) {
                return Some((
                    "VALUE_OUT_OF_RANGE",
                    "volume_db must be a finite number".into(),
                ));
            }
        }
        "send.set_pan" => {
            if !map.get("pan").is_some_and(finite_num) {
                return Some(("VALUE_OUT_OF_RANGE", "pan must be a finite number".into()));
            }
        }
        "send.set_mute" => {
            if !map.get("mute").is_some_and(Value::is_boolean) {
                return Some(("INVALID_PARAMETER", "mute must be a boolean".into()));
            }
        }
        "send.set_channels" => {
            let src = map.get("src_chan").filter(|v| !v.is_null());
            let dst = map.get("dest_chan").filter(|v| !v.is_null());
            if src.is_none() && dst.is_none() {
                return Some(("INVALID_PARAMETER", "Give src_chan and/or dest_chan".into()));
            }
            if src.is_some_and(|v| !is_int_in(v, -1, 1087)) {
                return Some((
                    "VALUE_OUT_OF_RANGE",
                    "src_chan must be an integer in -1..1087 (-1 default, 0/2 stereo pair, 1024+n mono)".into(),
                ));
            }
            if dst.is_some_and(|v| !is_int_in(v, 0, 126)) {
                return Some((
                    "VALUE_OUT_OF_RANGE",
                    "dest_chan must be an integer channel pair start in 0..126".into(),
                ));
            }
        }
        "send.set_midi_channel" => {
            if !map
                .get("midi_source_channel")
                .is_some_and(|v| is_int_in(v, 0, 31))
                || !map
                    .get("midi_dest_channel")
                    .is_some_and(|v| is_int_in(v, 0, 31))
            {
                return Some((
                    "VALUE_OUT_OF_RANGE",
                    "midi_source_channel and midi_dest_channel must be integers in 0..31".into(),
                ));
            }
        }
        _ => {}
    }
    None
}

pub fn example_target_arguments(alias: &LegacyAlias) -> Value {
    let caller: Map<String, Value> = serde_json::from_str::<Value>(alias.example_arguments)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    Value::Object(translate_alias_args(alias, &caller))
}

pub fn replacement_details(alias: &LegacyAlias) -> Value {
    json!({
        "name": alias.new_name,
        "fixed_args": Value::Object(fixed_args_map(alias)),
        "argument_map": argument_map_value(alias),
        "example_arguments": example_target_arguments(alias),
    })
}
