use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug)]
pub struct PlanError {
    pub code: &'static str,
    pub message: String,
}

impl PlanError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "INVALID_PARAMETER",
            message: message.into(),
        }
    }
    fn range(message: impl Into<String>) -> Self {
        Self {
            code: "VALUE_OUT_OF_RANGE",
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub struct BridgePlan {
    pub command: &'static str,
    pub args: Value,
    pub undo_label: Option<String>,
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackReadAction {
    List,
    Get,
    MixerState,
    Peak,
    Instruments,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrackReadParams {
    /// list = all tracks; get = one track by track_index; mixer_state = mixer snapshot; peak = peak meters for track_index; instruments = tracks with instrument FX. Read-only.
    pub action: TrackReadAction,
    /// Zero-based track index (or -1 for master on action="get" and "peak"). Required for action="get" and "peak".
    #[serde(default)]
    pub track_index: Option<i64>,
    /// Compact flat rows.
    #[serde(default)]
    pub compact: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackWriteAction {
    Volume,
    Pan,
    Mute,
    Solo,
    RecordArm,
    Color,
    Input,
    Folder,
    AutomationMode,
    Display,
    Phase,
    Width,
    Channels,
    Monitor,
    MasterSend,
    Rename,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrackWriteParams {
    /// Which track property to set. Only the fields for the chosen action are used; provide them all in one call.
    pub action: TrackWriteAction,
    /// Zero-based track index (for "automation_mode" and "width" -1 = master is allowed).
    #[serde(default)]
    pub track_index: Option<i64>,
    /// volume: dB value (0 = unity).
    #[serde(default)]
    pub volume_db: Option<f64>,
    /// pan: -1.0 (left) to 1.0 (right).
    #[serde(default)]
    pub pan: Option<f64>,
    /// mute / solo: boolean state.
    #[serde(default)]
    pub mute: Option<bool>,
    /// Solo state of the track (true = solo, false = unsolo; omit to leave unchanged).
    #[serde(default)]
    pub solo: Option<bool>,
    /// record_arm: arm state; also optional arm flag for monitor.
    #[serde(default)]
    pub arm: Option<bool>,
    /// color: RGB components 0..255.
    #[serde(default)]
    pub r: Option<i64>,
    /// Green color channel integer 0..255 (0 = no green, 255 = full green).
    #[serde(default)]
    pub g: Option<i64>,
    /// Blue color channel integer 0..255 (0 = no blue, 255 = full blue).
    #[serde(default)]
    pub b: Option<i64>,
    /// input: record input index.
    #[serde(default)]
    pub input_index: Option<i64>,
    /// folder: folder nesting depth (-1 last child, 0 normal, 1+ parent folder, 2+ nested).
    #[serde(default)]
    pub folder_depth: Option<i64>,
    /// automation_mode: 0=trim/read, 1=read, 2=touch, 3=write, 4=latch (0..6).
    #[serde(default)]
    pub mode: Option<i64>,
    /// display: track indices (-1 allowed for master), give at least one of show_in_arrange/show_in_mixer/height.
    #[serde(default)]
    pub track_indices: Option<Vec<i64>>,
    /// When true, track is visible in the arrange track panel; false hides it from arrange view.
    #[serde(default)]
    pub show_in_arrange: Option<bool>,
    /// When true, track is visible in the mixer panel; false hides it from mixer view.
    #[serde(default)]
    pub show_in_mixer: Option<bool>,
    /// Track height in arrange view (pixels, integer >= 0).
    #[serde(default)]
    pub height: Option<i64>,
    /// phase: invert polarity.
    #[serde(default)]
    pub invert: Option<bool>,
    /// width: stereo width (0=mono, 1=stereo, 2=200%).
    #[serde(default)]
    pub width: Option<f64>,
    /// channels: even channel count 2..64.
    #[serde(default)]
    pub channels: Option<i64>,
    /// monitor: mode 0=off, 1=normal, 2=not when playing; or give device (0..63) for MIDI input device.
    #[serde(default)]
    pub monitor: Option<i64>,
    /// Input/MIDI device identifier or index (0-based device index or name per tool description).
    #[serde(default)]
    pub device: Option<i64>,
    /// monitor: MIDI input channel 0..16 (0 = all channels).
    #[serde(default)]
    pub channel: Option<i64>,
    /// master_send: enable master/parent send.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// rename: new track name.
    #[serde(default)]
    pub name: Option<String>,
    /// Preview without changing the project (when supported by the bridge).
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectReadSection {
    Overview,
    ChangeCount,
    Metadata,
    Notes,
    NotesInfo,
    UndoState,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProjectReadParams {
    /// overview = counts/regions/selection snapshot; change_count = undo/change counter; metadata = render metadata tags; notes = project notes body; notes_info = title/author fields; undo_state = undo/redo labels. Read-only.
    pub section: ProjectReadSection,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelectionReadAction {
    Tracks,
    Items,
    Time,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SelectionReadParams {
    /// tracks = selected tracks; items = selected items with full properties and guid; time = time selection (start/end/length and time_selection) plus loop_selection range fields. Read-only.
    pub action: SelectionReadAction,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelectionWriteAction {
    SetTime,
    SetLoop,
    SelectAllItems,
    DeselectAllItems,
    SelectAllTracks,
    DeselectAllTracks,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SelectionWriteParams {
    /// Operation to perform on time/loop selection or select-all state.
    pub action: SelectionWriteAction,
    /// Range start in seconds (required for set_time and set_loop).
    #[serde(default)]
    pub start: Option<f64>,
    /// Range end in seconds (required for set_time and set_loop).
    #[serde(default)]
    pub end: Option<f64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransportAction {
    Play,
    Stop,
    Pause,
    Record,
    SetPosition,
    SetBpm,
    SetTimeSignature,
    SetPlayrate,
    SetMetronome,
    SetRepeat,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TransportControlParams {
    /// Transport action: play/stop/pause/record or one of the setters.
    pub action: TransportAction,
    /// set_position: play cursor position in seconds.
    #[serde(default)]
    pub seconds: Option<f64>,
    /// set_bpm: tempo in BPM (> 0).
    #[serde(default)]
    pub bpm: Option<f64>,
    /// set_time_signature: numerator and denominator (both required).
    #[serde(default)]
    pub numerator: Option<i64>,
    /// Time signature denominator (beat unit: 2, 4, 8, 16).
    #[serde(default)]
    pub denominator: Option<i64>,
    /// set_playrate: playback rate factor (e.g. 1.0 = normal).
    #[serde(default)]
    pub rate: Option<f64>,
    /// set_metronome / set_repeat: explicit enabled state; omit to read current state without toggling.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemTakeEditAction {
    Add,
    Crop,
    Delete,
    Explode,
    Rename,
    SetActive,
    SetPitch,
    SetPlayrate,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ItemTakeEditParams {
    /// add/crop/delete/explode/rename/set_active/set_pitch/set_playrate. Use item_take_list to read takes first.
    pub action: ItemTakeEditAction,
    /// Global item index >= 0.
    #[serde(default = "crate::default_missing_item_index")]
    pub item_index: i64,
    /// Stable item GUID (preferred over item_index when supplied). `guid` is also accepted.
    #[serde(default)]
    pub item_guid: Option<String>,
    /// Alias for item_guid.
    #[serde(default)]
    pub guid: Option<String>,
    /// Zero-based take index; omit (or -1 where supported) for active take.
    #[serde(default)]
    pub take_index: Option<i64>,
    /// rename: new take name (required for rename).
    #[serde(default)]
    pub name: Option<String>,
    /// set_pitch: semitones -60..60 (required for set_pitch).
    #[serde(default)]
    pub semitones: Option<f64>,
    /// set_playrate: playrate factor 0.01..100; give at least one of rate, pitch_semitones or preserve_pitch.
    #[serde(default)]
    pub rate: Option<f64>,
    /// Pitch shift in semitones (e.g. -12 = down one octave, 0 = unchanged; fractional values allowed where supported).
    #[serde(default)]
    pub pitch_semitones: Option<f64>,
    /// When true, time-stretch audio without changing musical pitch when playrate changes.
    #[serde(default)]
    pub preserve_pitch: Option<bool>,
    /// When true, preserve item length when shifting pitch/playrate/source offset instead of rescaling duration.
    #[serde(default)]
    pub keep_length: Option<bool>,
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    #[serde(default)]
    pub track_index: Option<i64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

fn req_i64(opt: Option<i64>, field: &str, action: &str) -> Result<i64, PlanError> {
    opt.ok_or_else(|| PlanError::invalid(format!("{field} is required for this action ({action})")))
}

fn req_f64(opt: Option<f64>, field: &str, action: &str) -> Result<f64, PlanError> {
    let v = opt.ok_or_else(|| {
        PlanError::invalid(format!("{field} is required for this action ({action})"))
    })?;
    if !v.is_finite() {
        return Err(PlanError::range(format!("{field} must be a finite number")));
    }
    Ok(v)
}

pub fn plan_track_read(params: &TrackReadParams) -> Result<BridgePlan, PlanError> {
    let (command, args): (&'static str, Value) = match params.action {
        TrackReadAction::List => ("track.get_all", json!({})),
        TrackReadAction::Get => {
            let ti = req_i64(params.track_index, "track_index", "get")?;
            if ti < -1 {
                return Err(PlanError::range("track_index must be >= -1 (-1 = master)"));
            }
            ("track.get_info", json!({"track_index": ti}))
        }
        TrackReadAction::MixerState => ("track.get_mixer_state", json!({})),
        TrackReadAction::Peak => {
            let ti = req_i64(params.track_index, "track_index", "peak")?;
            if ti < -1 {
                return Err(PlanError::range("track_index must be >= -1 (-1 = master)"));
            }
            ("track.get_peak", json!({"track_index": ti}))
        }
        TrackReadAction::Instruments => ("track.get_instruments", json!({})),
    };
    Ok(BridgePlan {
        command,
        args,
        undo_label: None,
        read_only: true,
    })
}

pub fn plan_track_write(params: &TrackWriteParams) -> Result<BridgePlan, PlanError> {
    use TrackWriteAction as A;
    let (command, args, undo): (&'static str, Value, String) = match params.action {
        A::Volume => {
            let ti = req_i64(params.track_index, "track_index", "volume")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let v = req_f64(params.volume_db, "volume_db", "volume")?;
            (
                "track.set_volume",
                json!({"track_index": ti, "volume_db": v}),
                "track_set_volume".into(),
            )
        }
        A::Pan => {
            let ti = req_i64(params.track_index, "track_index", "pan")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let v = req_f64(params.pan, "pan", "pan")?;
            (
                "track.set_pan",
                json!({"track_index": ti, "pan": v}),
                "track_set_pan".into(),
            )
        }
        A::Mute => {
            let ti = req_i64(params.track_index, "track_index", "mute")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let v = params
                .mute
                .ok_or_else(|| PlanError::invalid("mute is required for action=mute"))?;
            (
                "track.set_mute",
                json!({"track_index": ti, "mute": v}),
                "track_set_mute".into(),
            )
        }
        A::Solo => {
            let ti = req_i64(params.track_index, "track_index", "solo")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let v = params
                .solo
                .ok_or_else(|| PlanError::invalid("solo is required for action=solo"))?;
            (
                "track.set_solo",
                json!({"track_index": ti, "solo": v}),
                "track_set_solo".into(),
            )
        }
        A::RecordArm => {
            let ti = req_i64(params.track_index, "track_index", "record_arm")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let v = params
                .arm
                .ok_or_else(|| PlanError::invalid("arm is required for action=record_arm"))?;
            (
                "track.set_record_arm",
                json!({"track_index": ti, "arm": v}),
                "track_set_record_arm".into(),
            )
        }
        A::Color => {
            let ti = req_i64(params.track_index, "track_index", "color")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let r = req_i64(params.r, "r", "color")?;
            let g = req_i64(params.g, "g", "color")?;
            let b = req_i64(params.b, "b", "color")?;
            if ![r, g, b].iter().all(|c| (0..=255).contains(c)) {
                return Err(PlanError::range("r, g and b must be integers 0..255"));
            }
            (
                "track.set_color",
                json!({"track_index": ti, "r": r, "g": g, "b": b}),
                "track_set_color".into(),
            )
        }
        A::Input => {
            let ti = req_i64(params.track_index, "track_index", "input")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let ii = req_i64(params.input_index, "input_index", "input")?;
            (
                "track.set_input",
                json!({"track_index": ti, "input_index": ii}),
                "track_set_input".into(),
            )
        }
        A::Folder => {
            let ti = req_i64(params.track_index, "track_index", "folder")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let fd = req_i64(params.folder_depth, "folder_depth", "folder")?;
            (
                "track.set_folder",
                json!({"track_index": ti, "folder_depth": fd}),
                "track_set_folder".into(),
            )
        }
        A::AutomationMode => {
            let ti = req_i64(params.track_index, "track_index", "automation_mode")?;
            if ti < -1 {
                return Err(PlanError::range("track_index must be >= -1 (-1 = master)"));
            }
            let m = req_i64(params.mode, "mode", "automation_mode")?;
            if !(0..=6).contains(&m) {
                return Err(PlanError::range("mode must be an integer 0-6"));
            }
            (
                "track.set_automation_mode",
                json!({"track_index": ti, "mode": m}),
                "track_set_automation_mode".into(),
            )
        }
        A::Display => {
            let tis = params
                .track_indices
                .as_ref()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    PlanError::invalid("track_indices must be a non-empty array for action=display")
                })?;
            if tis.iter().any(|&i| i < -1) {
                return Err(PlanError::range("track_indices entries must be >= -1"));
            }
            if params.show_in_arrange.is_none()
                && params.show_in_mixer.is_none()
                && params.height.is_none()
            {
                return Err(PlanError::invalid(
                    "Give at least one of show_in_arrange, show_in_mixer or height",
                ));
            }
            if params.height.is_some_and(|h| h < 0) {
                return Err(PlanError::range("height must be >= 0"));
            }
            (
                "track.set_display",
                json!({"track_indices": tis, "show_in_arrange": params.show_in_arrange, "show_in_mixer": params.show_in_mixer, "height": params.height}),
                "track_set_display".into(),
            )
        }
        A::Phase => {
            let ti = req_i64(params.track_index, "track_index", "phase")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let inv = params
                .invert
                .ok_or_else(|| PlanError::invalid("invert is required for action=phase"))?;
            (
                "track.set_phase",
                json!({"track_index": ti, "invert": inv}),
                "track_set_phase".into(),
            )
        }
        A::Width => {
            let ti = req_i64(params.track_index, "track_index", "width")?;
            if ti < -1 {
                return Err(PlanError::range("track_index must be >= -1"));
            }
            let w = req_f64(params.width, "width", "width")?;
            (
                "track.set_width",
                json!({"track_index": ti, "width": w}),
                "track_set_width".into(),
            )
        }
        A::Channels => {
            let ti = req_i64(params.track_index, "track_index", "channels")?;
            let ch = req_i64(params.channels, "channels", "channels")?;
            if ti < 0 || !(2..=64).contains(&ch) || ch % 2 != 0 {
                return Err(PlanError::range(
                    "track_index >= 0 and even channels 2..64 required",
                ));
            }
            (
                "track.set_channels",
                json!({"track_index": ti, "channels": ch}),
                "track_set_channels".into(),
            )
        }
        A::Monitor => {
            let ti = req_i64(params.track_index, "track_index", "monitor")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            if params.monitor.is_none() && params.device.is_none() {
                return Err(PlanError::invalid("Give monitor or device"));
            }
            if params.monitor.is_some_and(|m| !(0..=2).contains(&m)) {
                return Err(PlanError::range("monitor must be 0, 1 or 2"));
            }
            if params.device.is_some_and(|d| !(0..=63).contains(&d)) {
                return Err(PlanError::range("device must be 0..63"));
            }
            if params.channel.is_some_and(|c| !(0..=16).contains(&c)) {
                return Err(PlanError::range("channel must be 0..16"));
            }
            (
                "track.set_monitor",
                json!({"track_index": ti, "monitor": params.monitor, "device": params.device, "channel": params.channel, "arm": params.arm}),
                "track_set_monitor".into(),
            )
        }
        A::MasterSend => {
            let ti = req_i64(params.track_index, "track_index", "master_send")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let en = params
                .enabled
                .ok_or_else(|| PlanError::invalid("enabled is required for action=master_send"))?;
            (
                "track.set_master_send",
                json!({"track_index": ti, "enabled": en}),
                "track_set_master_send".into(),
            )
        }
        A::Rename => {
            let ti = req_i64(params.track_index, "track_index", "rename")?;
            if ti < 0 {
                return Err(PlanError::range("track_index must be >= 0"));
            }
            let name = params
                .name
                .as_ref()
                .ok_or_else(|| PlanError::invalid("name is required for action=rename"))?;
            (
                "track.rename",
                json!({"track_index": ti, "name": name}),
                "track_rename".into(),
            )
        }
    };
    let mut obj = args.as_object().cloned().unwrap_or_default();
    if let Some(d) = params.dry_run {
        obj.insert("dry_run".into(), Value::Bool(d));
    }
    Ok(BridgePlan {
        command,
        args: Value::Object(obj),
        undo_label: Some(format!("MCP: {undo}")),
        read_only: false,
    })
}

pub fn plan_project_read(params: &ProjectReadParams) -> Result<BridgePlan, PlanError> {
    let command = match params.section {
        ProjectReadSection::Overview => "project.get_overview",
        ProjectReadSection::ChangeCount => "project.get_change_count",
        ProjectReadSection::Metadata => "project.get_metadata",
        ProjectReadSection::Notes => "project.get_notes",
        ProjectReadSection::NotesInfo => "project.get_notes_info",
        ProjectReadSection::UndoState => "project.get_undo_state",
    };
    Ok(BridgePlan {
        command,
        args: json!({}),
        undo_label: None,
        read_only: true,
    })
}

pub fn plan_selection_read(params: &SelectionReadParams) -> Result<BridgePlan, PlanError> {
    let command = match params.action {
        SelectionReadAction::Tracks => "selection.get_selected_tracks",
        SelectionReadAction::Items => "selection.get_selected_items",
        SelectionReadAction::Time => "selection.get_time",
    };
    Ok(BridgePlan {
        command,
        args: json!({}),
        undo_label: None,
        read_only: true,
    })
}

pub fn plan_selection_write(params: &SelectionWriteParams) -> Result<BridgePlan, PlanError> {
    use SelectionWriteAction as A;
    let (command, args, undo): (&'static str, Value, String) = match params.action {
        A::SetTime => {
            let s = req_f64(params.start, "start", "set_time")?;
            let e = req_f64(params.end, "end", "set_time")?;
            (
                "selection.set_time",
                json!({"start": s, "end": e}),
                "selection_set_time".into(),
            )
        }
        A::SetLoop => {
            let s = req_f64(params.start, "start", "set_loop")?;
            let e = req_f64(params.end, "end", "set_loop")?;
            (
                "selection.set_loop",
                json!({"start": s, "end": e}),
                "selection_set_loop".into(),
            )
        }
        A::SelectAllItems => (
            "selection.select_all_items",
            json!({}),
            "selection_select_all_items".into(),
        ),
        A::DeselectAllItems => (
            "selection.deselect_all_items",
            json!({}),
            "selection_deselect_all_items".into(),
        ),
        A::SelectAllTracks => (
            "selection.select_all_tracks",
            json!({}),
            "selection_select_all_tracks".into(),
        ),
        A::DeselectAllTracks => (
            "selection.deselect_all_tracks",
            json!({}),
            "selection_deselect_all_tracks".into(),
        ),
    };
    let mut obj = args.as_object().cloned().unwrap_or_default();
    if let Some(d) = params.dry_run {
        obj.insert("dry_run".into(), Value::Bool(d));
    }
    Ok(BridgePlan {
        command,
        args: Value::Object(obj),
        undo_label: Some(format!("MCP: {undo}")),
        read_only: false,
    })
}

pub fn plan_transport_control(params: &TransportControlParams) -> Result<BridgePlan, PlanError> {
    use TransportAction as A;
    match params.action {
        A::Play | A::Stop | A::Pause | A::Record => {
            let (command, undo) = match params.action {
                A::Play => ("transport.play", "MCP: transport_play"),
                A::Stop => ("transport.stop", "MCP: transport_stop"),
                A::Pause => ("transport.pause", "MCP: transport_pause"),
                _ => ("transport.record", "MCP: transport_record"),
            };
            Ok(BridgePlan {
                command,
                args: with_dry_run(json!({}), params.dry_run),
                undo_label: Some(undo.into()),
                read_only: false,
            })
        }
        A::SetMetronome | A::SetRepeat => {
            let command = if matches!(params.action, A::SetMetronome) {
                "transport.set_metronome"
            } else {
                "transport.set_repeat"
            };
            Ok(BridgePlan {
                command,
                args: json!({"enabled": params.enabled, "dry_run": params.dry_run}),
                undo_label: None,
                read_only: false,
            })
        }
        A::SetPosition => {
            let s = params.seconds.ok_or_else(|| {
                PlanError::invalid(
                    "action set_position requires field 'seconds' (number, project time in seconds); unknown key 'position' is not accepted — pass seconds=<seconds>",
                )
            })?;
            if !s.is_finite() {
                return Err(PlanError::range("seconds must be a finite number"));
            }
            Ok(BridgePlan {
                command: "transport.set_position",
                args: with_dry_run(json!({"seconds": s}), params.dry_run),
                undo_label: Some("MCP: transport_set_position".into()),
                read_only: false,
            })
        }
        A::SetBpm => {
            let b = req_f64(params.bpm, "bpm", "set_bpm")?;
            if b <= 0.0 {
                return Err(PlanError::range("bpm must be > 0"));
            }
            Ok(BridgePlan {
                command: "transport.set_bpm",
                args: with_dry_run(json!({"bpm": b}), params.dry_run),
                undo_label: Some("MCP: transport_set_bpm".into()),
                read_only: false,
            })
        }
        A::SetTimeSignature => {
            let n = req_i64(params.numerator, "numerator", "set_time_signature")?;
            let d = req_i64(params.denominator, "denominator", "set_time_signature")?;
            if n < 1 || d < 1 {
                return Err(PlanError::range("numerator and denominator must be >= 1"));
            }
            Ok(BridgePlan {
                command: "transport.set_time_signature",
                args: with_dry_run(json!({"numerator": n, "denominator": d}), params.dry_run),
                undo_label: Some("MCP: transport_set_time_signature".into()),
                read_only: false,
            })
        }
        A::SetPlayrate => {
            let r = req_f64(params.rate, "rate", "set_playrate")?;
            if r <= 0.0 {
                return Err(PlanError::range("rate must be > 0"));
            }
            Ok(BridgePlan {
                command: "transport.set_playrate",
                args: with_dry_run(json!({"rate": r}), params.dry_run),
                undo_label: Some("MCP: transport_set_playrate".into()),
                read_only: false,
            })
        }
    }
}

fn with_dry_run(mut args: Value, dry_run: Option<bool>) -> Value {
    if let (Some(obj), Some(d)) = (args.as_object_mut(), dry_run) {
        obj.insert("dry_run".into(), Value::Bool(d));
    }
    args
}

pub fn plan_item_take_edit(params: &ItemTakeEditParams) -> Result<BridgePlan, PlanError> {
    use ItemTakeEditAction as A;
    if (params.item_index < 0 && params.item_guid.is_none() && params.guid.is_none())
        || params.take_index.is_some_and(|t| t < -1)
    {
        return Err(PlanError::range(
            "item_index >= 0 (or item_guid) and take_index >= -1 required",
        ));
    }
    let ii = params.item_index;
    let (command, args, undo): (&'static str, Value, &str) = match params.action {
        A::Add => ("item.take_add", json!({"item_index": ii}), "item_take_add"),
        A::Crop => (
            "item.take_crop",
            json!({"item_index": ii}),
            "item_take_crop",
        ),
        A::Explode => (
            "item.take_explode",
            json!({"item_index": ii}),
            "item_take_explode",
        ),
        A::Delete => (
            "item.take_delete",
            json!({"item_index": ii, "take_index": params.take_index}),
            "item_take_delete",
        ),
        A::Rename => {
            let name = params
                .name
                .as_ref()
                .ok_or_else(|| PlanError::invalid("name is required for action=rename"))?;
            (
                "item.take_rename",
                json!({"item_index": ii, "name": name, "take_index": params.take_index}),
                "item_take_rename",
            )
        }
        A::SetActive => {
            let ti = params.take_index.ok_or_else(|| {
                PlanError::invalid("take_index is required for action=set_active")
            })?;
            if ti < 0 {
                return Err(PlanError::range("take_index must be >= 0 for set_active"));
            }
            (
                "item.take_set_active",
                json!({"item_index": ii, "take_index": ti}),
                "item_take_set_active",
            )
        }
        A::SetPitch => {
            let s = req_f64(params.semitones, "semitones", "set_pitch")?;
            if !(-60.0..=60.0).contains(&s) {
                return Err(PlanError::range("semitones must be between -60 and 60"));
            }
            (
                "item.take_set_pitch",
                json!({"item_index": ii, "semitones": s, "take_index": params.take_index, "track_index": params.track_index}),
                "item_take_set_pitch",
            )
        }
        A::SetPlayrate => {
            if params.rate.is_none()
                && params.pitch_semitones.is_none()
                && params.preserve_pitch.is_none()
            {
                return Err(PlanError::invalid(
                    "Give at least one of rate, pitch_semitones or preserve_pitch",
                ));
            }
            if params
                .rate
                .is_some_and(|r| !r.is_finite() || !(0.01..=100.0).contains(&r))
            {
                return Err(PlanError::range("rate must be between 0.01 and 100"));
            }
            if params.pitch_semitones.is_some_and(|p| !p.is_finite()) {
                return Err(PlanError::range("pitch_semitones must be finite"));
            }
            (
                "item.take_set_playrate",
                json!({"item_index": ii, "rate": params.rate, "pitch_semitones": params.pitch_semitones, "preserve_pitch": params.preserve_pitch, "keep_length": params.keep_length, "take_index": params.take_index, "track_index": params.track_index}),
                "item_take_set_playrate",
            )
        }
    };
    let mut args = with_dry_run(args, params.dry_run);
    if let Some(g) = params.item_guid.as_ref().or(params.guid.as_ref()) {
        args["item_guid"] = json!(g);
    }
    Ok(BridgePlan {
        command,
        args,
        undo_label: Some(format!("MCP: {undo}")),
        read_only: false,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SendEditParams {
    /// Zero-based track index on the project track list (0 = first track; -1 = master track where tool supports master).
    pub track_index: i64,
    /// Zero-based send slot index on the source track (0 = first send; from send_get_all).
    pub send_index: i64,
    /// Volume/fader gain in decibels (dB) relative to unity: 0.0 dB = unity gain, -6 dB ≈ half amplitude, positive = boost. Omit to keep unchanged in batch entries.
    #[serde(default)]
    pub volume_db: Option<f64>,
    /// Stereo pan position from -1.0 (full left) through 0.0 (center) to 1.0 (full right).
    #[serde(default)]
    pub pan: Option<f64>,
    /// Mute state (true = mute, false = unmute; omit in batch entries to keep unchanged).
    #[serde(default)]
    pub mute: Option<bool>,
    /// "post-fader", "pre-fx", "post-fx" or "pre-receive".
    #[serde(default)]
    pub mode: Option<String>,
    /// When true, invert signal polarity/phase (180 degrees); false = normal polarity.
    #[serde(default)]
    pub phase_inverted: Option<bool>,
    /// When true, render/convert or analyze in mono instead of stereo.
    #[serde(default)]
    pub mono: Option<bool>,
    /// Audio source channels: -1=none, 0=stereo pair 1-2, 2=pair 3-4, 1024+n=mono from channel n.
    #[serde(default)]
    pub src_chan: Option<i64>,
    /// Destination channel pair start: 0=ch1/2, 2=ch3/4 (sidechain), etc.
    #[serde(default)]
    pub dest_chan: Option<i64>,
    /// MIDI source channel 0=all, 1-16=specific, 31=disabled.
    #[serde(default)]
    pub midi_source_channel: Option<i64>,
    /// MIDI destination channel 0=all, 1-16=specific, 31=disabled.
    #[serde(default)]
    pub midi_dest_channel: Option<i64>,
    /// When true, validate inputs and return a planned-changes preview without mutating REAPER project state or creating undo steps.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

pub fn plan_send_edit(params: &SendEditParams) -> Result<BridgePlan, PlanError> {
    if params.track_index < 0 || params.send_index < 0 {
        return Err(PlanError::range("track_index and send_index must be >= 0"));
    }
    if params.volume_db.is_none()
        && params.pan.is_none()
        && params.mute.is_none()
        && params.mode.is_none()
        && params.phase_inverted.is_none()
        && params.mono.is_none()
        && params.src_chan.is_none()
        && params.dest_chan.is_none()
        && params.midi_source_channel.is_none()
        && params.midi_dest_channel.is_none()
    {
        return Err(PlanError::invalid(
            "Give at least one field to edit: volume_db, pan, mute, mode, phase_inverted, mono, src_chan, dest_chan, midi_source_channel or midi_dest_channel",
        ));
    }
    if params.volume_db.is_some_and(|v| !v.is_finite()) {
        return Err(PlanError::range("volume_db must be finite"));
    }
    if params
        .pan
        .is_some_and(|v| !v.is_finite() || !(-1.0..=1.0).contains(&v))
    {
        return Err(PlanError::range("pan must be between -1 and 1"));
    }
    if let Some(m) = &params.mode
        && !matches!(
            m.as_str(),
            "post-fader" | "pre-fx" | "post-fx" | "pre-receive"
        )
    {
        return Err(PlanError::invalid(
            "mode must be post-fader, pre-fx, post-fx or pre-receive",
        ));
    }
    if params.src_chan.is_some_and(|c| !(-1..=1087).contains(&c))
        || params.dest_chan.is_some_and(|c| !(0..=126).contains(&c))
    {
        return Err(PlanError::range(
            "src_chan must be -1..1087 and dest_chan 0..126",
        ));
    }
    if params
        .midi_source_channel
        .is_some_and(|c| !(0..=31).contains(&c))
        || params
            .midi_dest_channel
            .is_some_and(|c| !(0..=31).contains(&c))
    {
        return Err(PlanError::range(
            "midi_source_channel and midi_dest_channel must be 0..31",
        ));
    }
    Ok(BridgePlan {
        command: "send.edit",
        args: json!({
            "track_index": params.track_index, "send_index": params.send_index,
            "volume_db": params.volume_db, "pan": params.pan, "mute": params.mute,
            "mode": params.mode, "phase_inverted": params.phase_inverted, "mono": params.mono,
            "src_chan": params.src_chan, "dest_chan": params.dest_chan,
            "midi_source_channel": params.midi_source_channel, "midi_dest_channel": params.midi_dest_channel,
            "dry_run": params.dry_run,
        }),
        undo_label: Some("MCP: send_edit".into()),
        read_only: false,
    })
}
