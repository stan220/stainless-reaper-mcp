use std::collections::HashSet;
use std::sync::Arc;

use rmcp::model::{Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::logging::is_read_only_tool;

pub const META_SEARCH: &str = "reaper_tool_search";
pub const META_DESCRIBE: &str = "reaper_tool_describe";
pub const META_CALL: &str = "reaper_tool_call";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ToolSearchParams {
    /// Keyword/natural-language query. Optional when `prefix` and/or `read_only` is given (sorted filtered listing).
    #[serde(default)]
    pub query: Option<String>,
    /// Max results per page (default 8, max 25).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Results to skip for paging (default 0). Advance via returned `next_offset` while `has_more` is true.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Tool-name prefix filter (e.g. "fx_", "midi_"); narrows hits or lists matches without `query`.
    #[serde(default)]
    pub prefix: Option<String>,
    /// Filter read-only (true) or mutating (false) tools; usable without `query`.
    #[serde(default)]
    pub read_only: Option<bool>,
    /// Include full inlined `input_schema` on each hit (default false: `properties` names only).
    #[serde(default)]
    pub include_schema: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ToolDescribeParams {
    /// One tool name to describe (or use `names` for several).
    #[serde(default)]
    pub name: Option<String>,
    /// Batch of tool names to describe in one call (up to 20).
    #[serde(default)]
    pub names: Option<Vec<String>>,
    /// Also return `result_schema` per tool (declared output_schema or documented envelope schema; default false).
    #[serde(default)]
    pub include_result_schema: Option<bool>,

    /// Token-saving compact describe (default false): per tool returns short_description (<=200 chars), required list and slim `properties` map (type/enum/default/min/max and short description <=80 chars; supports_fields replaces repeated fields/exclude_fields entries) instead of full input_schema. Still unlocks mutating tools.
    #[serde(default)]
    pub compact: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ToolBatchStep {
    /// Exact domain tool name (or legacy alias); meta-tools not allowed.
    pub name: String,
    /// Arguments object matching the tool input_schema (object or JSON object string).
    #[serde(default, alias = "args")]
    pub arguments: Option<Value>,
    /// Dotted paths in step data for compact summary (alias: fields).
    #[serde(default, alias = "fields")]
    pub pick: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ToolCallParams {
    /// Exact domain tool name. Omit when using `calls`.
    #[serde(default)]
    pub name: String,
    /// Arguments matching target input_schema: native JSON object PREFERRED (no double-encoding of nested code/args), or JSON object string. Non-read-only tools need prior describe, dry_run: true, or confirm: true.
    #[serde(default, alias = "args")]
    pub arguments: Option<Value>,
    /// Skip describe-first guard for mutating targets (never bypasses profile/read-only gates).
    #[serde(default)]
    pub confirm: Option<bool>,
    /// Typed batch mode: {name, arguments} steps validated up front and run in one shared undo group. Mutually exclusive with `name`.
    #[serde(default)]
    pub calls: Option<Vec<ToolBatchStep>>,
    /// In `calls` mode (default true): roll back completed steps on failure (`atomic: true`).
    #[serde(default)]
    pub atomic: Option<bool>,
    /// Undo block label override (single call) or shared batch undo label (`calls`, default "MCP: batch_call").
    #[serde(default)]
    pub undo_label: Option<String>,
    /// With `calls` and `atomic: false` (default true): stop after first failed step. `atomic: true` always stops and rolls back.
    #[serde(default)]
    pub stop_on_error: Option<bool>,
    /// Single `name` shorthand: set `arguments.dry_run = true` (enables dry_run preview gate without prior describe).
    #[serde(default)]
    pub dry_run: Option<bool>,
    /// Single or calls: include full results (default true; false = compact summary).
    #[serde(default)]
    pub include_results: Option<bool>,
    /// Single or calls: write full result(s) JSON to file, return results_path + compact view.
    #[serde(default)]
    pub output_results_json_path: Option<String>,
    /// Single or calls: default dotted `pick` paths (in calls per-step `pick` wins).
    #[serde(default, alias = "fields")]
    pub pick: Option<Vec<String>>,
}

pub fn is_meta_tool(name: &str) -> bool {
    matches!(name, META_SEARCH | META_DESCRIBE | META_CALL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolSurfaceMode {
    Compact,
    Typed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileName {
    All,
    Core,
    Midi,
    Mix,
    Mixing,
    Analysis,
}

impl ProfileName {
    fn parse(token: &str) -> Result<Self, String> {
        match token.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "core" => Ok(Self::Core),
            "midi" => Ok(Self::Midi),
            "mix" => Ok(Self::Mix),
            "mixing" => Ok(Self::Mixing),
            "analysis" => Ok(Self::Analysis),
            other => Err(format!(
                "Unknown profile '{other}'. Expected one of: all, core, midi, mix (alias mixing), analysis (comma-separated list allowed)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceConfig {
    pub profiles: Vec<ProfileName>,
    pub read_only: bool,
    pub surface: ToolSurfaceMode,
}

impl Default for SurfaceConfig {
    fn default() -> Self {
        Self {
            profiles: vec![ProfileName::All],
            read_only: false,
            surface: ToolSurfaceMode::Compact,
        }
    }
}

impl SurfaceConfig {
    pub fn from_env() -> Result<Self, String> {
        let profile = std::env::var("REAPER_MCP_PROFILE").ok();
        let read_only = std::env::var("REAPER_MCP_READ_ONLY").ok();
        let surface = std::env::var("REAPER_MCP_SURFACE").ok();
        parse_env_values(profile.as_deref(), read_only.as_deref(), surface.as_deref())
    }
}

fn parse_profiles(raw: &str) -> Result<Vec<ProfileName>, String> {
    if raw.trim().is_empty() {
        return Err("REAPER_MCP_PROFILE/--profile must not be empty".into());
    }
    let mut out = Vec::new();
    for part in raw.split(',') {
        let p = ProfileName::parse(part)?;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    if out.contains(&ProfileName::All) {
        out = vec![ProfileName::All];
    }
    Ok(out)
}

fn parse_bool_flag(raw: &str, name: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!(
            "Invalid {name} value '{raw}': expected true/false (or 1/0)"
        )),
    }
}

fn parse_surface_mode(raw: &str) -> Result<ToolSurfaceMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "compact" => Ok(ToolSurfaceMode::Compact),
        "typed" => Ok(ToolSurfaceMode::Typed),
        _ => Err(format!(
            "Invalid surface '{raw}': expected 'compact' or 'typed'"
        )),
    }
}

pub fn parse_env_values(
    profile: Option<&str>,
    read_only: Option<&str>,
    surface: Option<&str>,
) -> Result<SurfaceConfig, String> {
    let mut cfg = SurfaceConfig::default();
    if let Some(p) = profile {
        cfg.profiles = parse_profiles(p)?;
    }
    if let Some(r) = read_only {
        cfg.read_only = parse_bool_flag(r, "REAPER_MCP_READ_ONLY")?;
    }
    if let Some(s) = surface {
        cfg.surface = parse_surface_mode(s)?;
    }
    Ok(cfg)
}

pub fn apply_cli_args(config: &mut SurfaceConfig, args: &[String]) -> Result<Vec<String>, String> {
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--profile" {
            let v = args
                .get(i + 1)
                .ok_or_else(|| "--profile requires a value (all, core, midi, mix (mixing), analysis or comma-separated list)".to_string())?;
            config.profiles = parse_profiles(v)?;
            i += 2;
        } else if let Some(v) = a.strip_prefix("--profile=") {
            config.profiles = parse_profiles(v)?;
            i += 1;
        } else if a == "--surface" {
            let v = args
                .get(i + 1)
                .ok_or_else(|| "--surface requires 'compact' or 'typed'".to_string())?;
            config.surface = parse_surface_mode(v)?;
            i += 2;
        } else if let Some(v) = a.strip_prefix("--surface=") {
            config.surface = parse_surface_mode(v)?;
            i += 1;
        } else if a == "--read-only" {
            config.read_only = true;
            i += 1;
        } else {
            rest.push(a.clone());
            i += 1;
        }
    }
    Ok(rest)
}

const CORE_TOOLS: &[&str] = &[
    "reaper_guide",
    "reaper_setup",
    "reaper_api_list",
    "reaper_api_call",
    "bridge_get_status",
    "bridge_get_logs",
    "bridge_get_operation_log",
    "project_get_info",
    "project_read",
    "project_save",
    "project_new",
    "project_undo",
    "project_redo",
    "transport_get_state",
    "transport_control",
    "track_read",
    "track_write",
    "track_create",
    "track_delete_batch",
    "track_batch_configure",
    "track_create_bus",
    "send_get_all",
    "send_create",
    "send_remove",
    "send_edit",
    "item_get_all",
    "item_get_info",
    "item_insert_media",
    "item_create_midi",
    "item_move",
    "item_split",
    "item_duplicate",
    "item_delete",
    "item_batch_apply",
    "item_take_list",
    "item_take_edit",
    "fx_get_chain",
    "fx_get_params",
    "fx_set_param",
    "fx_add",
    "fx_remove_batch",
    "fx_eq_set_band",
    "fx_eq_get_bands",
    "midi_get_notes",
    "midi_insert_note",
    "midi_insert_notes_batch",
    "midi_insert_events_batch",
    "midi_set_note",
    "midi_delete_events",
    "midi_quantize",
    "midi_humanize",
    "midi_transpose",
    "marker_get_all",
    "marker_batch_apply",
    "marker_add",
    "tempo_list_markers",
    "tempo_add_marker",
    "envelope_get",
    "envelope_batch_apply",
    "render_project",
    "render_stems",
    "config_get",
    "config_set",
];

const MIDI_BASE: &[&str] = &[
    "reaper_guide",
    "bridge_get_status",
    "project_get_info",
    "project_read",
    "transport_get_state",
    "transport_control",
    "track_read",
    "track_write",
    "track_create",
    "track_batch_configure",
    "item_get_all",
    "item_get_info",
    "item_create_midi",
    "item_insert_media",
    "item_move",
    "item_split",
    "item_duplicate",
    "item_delete",
    "item_batch_apply",
    "item_take_list",
    "item_take_edit",
    "fx_get_chain",
    "fx_get_params",
    "fx_set_param",
    "fx_add",
    "fx_list_installed",
    "loop_load",
    "audio_detect_bpm_file",
    "reaper_api_list",
    "reaper_api_call",
];

const MIX_BASE: &[&str] = &[
    "reaper_guide",
    "bridge_get_status",
    "project_get_info",
    "project_read",
    "transport_get_state",
    "transport_control",
    "track_read",
    "track_write",
    "track_batch_configure",
    "track_create",
    "track_create_bus",
    "item_get_all",
    "item_get_info",
    "item_take_list",
    "config_get",
    "config_set",
    "config_list_keys",
    "reaper_api_call",
    "script_run",
];

const ANALYSIS_EXTRA: &[&str] = &[
    "render_project",
    "render_stems",
    "render_region",
    "render_regions",
];

const COMPACT_ANCHORS: &[&str] = &[
    "project_get_info",
    "project_save",
    "transport_get_state",
    "transport_control",
    "track_read",
    "track_write",
    "track_create",
    "item_get_all",
    "item_insert_media",
    "item_create_midi",
    "fx_get_chain",
    "fx_get_params",
    "fx_set_param",
    "fx_add",
    "midi_get_notes",
    "midi_insert_events_batch",
    "marker_get_all",
    "render_project",
    "reaper_guide",
    "config_get",
    "config_set",
];

pub fn profile_matches(profile: ProfileName, name: &str, is_read_only: bool) -> bool {
    if is_meta_tool(name) {
        return false;
    }
    match profile {
        ProfileName::All => true,
        ProfileName::Core => CORE_TOOLS.contains(&name),
        ProfileName::Midi => {
            MIDI_BASE.contains(&name)
                || name.starts_with("midi_")
                || name.starts_with("drum_")
                || name.starts_with("chop_")
                || name.starts_with("tempo_")
                || name.starts_with("marker_")
        }
        ProfileName::Mix | ProfileName::Mixing => {
            MIX_BASE.contains(&name)
                || name.starts_with("fx_")
                || name.starts_with("take_fx_")
                || name.starts_with("send_")
                || name.starts_with("measure_")
                || name.starts_with("analyze_")
                || name.starts_with("mix_")
                || name.starts_with("envelope_")
                || name.starts_with("render_")
                || name == "mastering_apply"
        }
        ProfileName::Analysis => {
            is_read_only || name.starts_with("analyze_") || ANALYSIS_EXTRA.contains(&name)
        }
    }
}

pub fn domain_tool_allowed(config: &SurfaceConfig, name: &str, is_read_only: bool) -> bool {
    if is_meta_tool(name) {
        return false;
    }
    if config.read_only && !is_read_only {
        return false;
    }
    if config.profiles.contains(&ProfileName::All) {
        return true;
    }
    config
        .profiles
        .iter()
        .any(|p| profile_matches(*p, name, is_read_only))
}

pub fn tool_is_read_only(tool: &Tool) -> bool {
    tool.annotations
        .as_ref()
        .and_then(|a| a.read_only_hint)
        .unwrap_or(false)
}

fn is_idempotent_tool(name: &str) -> bool {
    matches!(
        name,
        "track_write"
            | "send_edit"
            | "track_batch_configure"
            | "selection_write"
            | "config_set"
            | "fx_set_param"
            | "fx_set_preset"
            | "fx_set_oversampling"
            | "fx_set_preferences"
            | "fx_enable"
            | "fx_disable"
            | "envelope_arm"
            | "render_set_metadata"
    ) || name.starts_with("item_set_")
}

fn strip_schema_metadata(node: &mut Value) {
    if let Value::Object(map) = node {
        map.remove("$schema");
        map.remove("title");
        for (k, v) in map.iter_mut() {
            match k.as_str() {
                "properties" | "$defs" | "definitions" | "patternProperties" => {
                    if let Value::Object(entries) = v {
                        for schema in entries.values_mut() {
                            strip_schema_metadata(schema);
                        }
                    }
                }
                "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                    if let Value::Array(items) = v {
                        for schema in items {
                            strip_schema_metadata(schema);
                        }
                    }
                }
                "items"
                | "additionalProperties"
                | "contains"
                | "not"
                | "if"
                | "then"
                | "else"
                | "unevaluatedProperties"
                | "unevaluatedItems"
                | "propertyNames" => {
                    strip_schema_metadata(v);
                }
                _ => {}
            }
        }
    }
}

pub fn enrich_tool(tool: &mut Tool) {
    let name = tool.name.as_ref();
    let is_ro = if is_meta_tool(name) {
        name != META_CALL
    } else {
        is_read_only_tool(name)
    };
    let annotations = if is_ro {
        ToolAnnotations::new().read_only(true).open_world(false)
    } else {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(is_idempotent_tool(name))
            .open_world(false)
    };
    tool.annotations = Some(annotations);
    let map = Arc::make_mut(&mut tool.input_schema);
    let mut root = Value::Object(std::mem::take(map));
    strip_schema_metadata(&mut root);
    if let Value::Object(cleaned) = root {
        *map = cleaned;
    }
}

pub fn enrich_catalog(tools: Vec<Tool>) -> Vec<Tool> {
    tools
        .into_iter()
        .map(|mut t| {
            enrich_tool(&mut t);
            t
        })
        .collect()
}

pub fn visible_tools(config: &SurfaceConfig, domain: &[Tool], meta: &[Tool]) -> Vec<Tool> {
    let allowed_domain: Vec<Tool> = domain
        .iter()
        .filter(|t| domain_tool_allowed(config, &t.name, tool_is_read_only(t)))
        .cloned()
        .collect();
    let mut out = match config.surface {
        ToolSurfaceMode::Typed => allowed_domain,
        ToolSurfaceMode::Compact => {
            let profile_extra_anchors = config.profiles.iter().any(|p| matches!(p, ProfileName::Mix | ProfileName::Mixing));
            let mut anchors: Vec<Tool> = allowed_domain
                .into_iter()
                .filter(|t| {
                    COMPACT_ANCHORS.contains(&t.name.as_ref())
                        || (profile_extra_anchors && matches!(t.name.as_ref(), "script_run" | "fx_batch_set_params"))
                })
                .collect();
            let (native_fields, native_excl) = crate::server::native_projection_keys();
            for a in &mut anchors {
                let aname = a.name.to_string();
                if let Some(props) = std::sync::Arc::make_mut(&mut a.input_schema)
                    .get_mut("properties")
                    .and_then(Value::as_object_mut)
                {
                    if !native_fields.contains(&aname) {
                        props.remove("fields");
                    }
                    if !native_excl.contains(&aname) {
                        props.remove("exclude_fields");
                    }
                    for pv in props.values_mut() {
                        if let Some(pobj) = pv.as_object_mut()
                            && pobj.get("default").is_some_and(Value::is_null)
                        {
                            pobj.remove("default");
                        }
                    }
                }
            }
            anchors.extend(meta.iter().cloned());
            anchors
        }
    };
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Inline local JSON Schema `$ref`s (`#/$defs/...` or `#/definitions/...`) recursively so compact `describe` callers get self-contained schemas.
/// Keeps `$defs` if any `$ref` remains (e.g. recursive cycle).
pub fn inline_local_schema_refs(schema: &Value) -> Value {
    let mut combined = serde_json::Map::new();
    if let Some(Value::Object(m)) = schema.get("definitions") {
        for (k, v) in m {
            combined.insert(k.clone(), v.clone());
        }
    }
    if let Some(Value::Object(m)) = schema.get("$defs") {
        for (k, v) in m {
            combined.insert(k.clone(), v.clone());
        }
    }
    let defs = if combined.is_empty() {
        None
    } else {
        Some(Value::Object(combined))
    };
    let mut visiting = Vec::new();
    let mut out = inline_refs_inner(schema, defs.as_ref(), &mut visiting, 0);
    let no_refs_left = serde_json::to_string(&out)
        .map(|s| !s.contains("\"$ref\""))
        .unwrap_or(false);
    if no_refs_left
        && let Value::Object(map) = &mut out
    {
        map.remove("$defs");
        map.remove("definitions");
    }
    out
}

fn inline_refs_inner(
    node: &Value,
    defs: Option<&Value>,
    visiting: &mut Vec<String>,
    depth: usize,
) -> Value {
    if depth > 24 {
        return node.clone();
    }
    if let Value::Object(map) = node
        && let Some(Value::String(r)) = map.get("$ref")
        && let Some(name) = r
            .strip_prefix("#/$defs/")
            .or_else(|| r.strip_prefix("#/definitions/"))
        && let Some(defs) = defs
        && let Some(target) = defs.get(name)
        && !visiting.iter().any(|v| v == name)
    {
        visiting.push(name.to_string());
        let mut merged = inline_refs_inner(target, Some(defs), visiting, depth + 1);
        visiting.pop();
        if let Value::Object(m) = &mut merged {
            for (k, v) in map {
                if k != "$ref" {
                    m.insert(k.clone(), v.clone());
                }
            }
            return merged;
        }
    }
    match node {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), inline_refs_inner(v, defs, visiting, depth + 1)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| inline_refs_inner(v, defs, visiting, depth + 1))
                .collect(),
        ),
        other => other.clone(),
    }
}

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "to", "and", "or", "for", "of", "in", "on", "with", "please", "me", "my",
    "it", "at", "by", "is", "can", "you", "which", "see", "what", "do", "does",
];

fn stem_token(raw: &str) -> String {
    let mut w = raw.to_ascii_lowercase();
    if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") {
        w.pop();
    }
    if w == "parameter" {
        return "param".to_string();
    }
    w
}

fn split_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(stem_token)
        .collect()
}

fn query_tokens(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in split_words(query) {
        if t.len() < 2 || STOPWORDS.contains(&t.as_str()) || t.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if seen.insert(t.clone()) {
            out.push(t);
        }
    }
    out
}

fn synonyms(token: &str) -> &'static [&'static str] {
    match token {
        "volume" => &["gain", "db"],
        "loudness" => &["lufs", "level"],
        "plugin" | "plugins" | "vst" | "vsti" | "effect" => &["fx"],
        "equalizer" => &["eq"],
        "reaeq" => &["eq"],
        "compressor" => &["comp"],
        "clip" => &["item"],
        "api" => &["reascript"],
        "tempo" => &["bpm"],
        "preference" => &["config"],
        "wav" => &["media", "audio"],
        _ => &[],
    }
}

pub fn short_description(text: &str, max_chars: usize) -> (String, bool) {
    let t = text.trim();
    if t.is_empty() || max_chars == 0 {
        return (String::new(), false);
    }
    let mut cutoff_byte: Option<usize> = None;
    let chars: Vec<(usize, char)> = t.char_indices().collect();
    for (i, (byte_i, ch)) in chars.iter().enumerate() {
        if *byte_i >= t.len() {
            break;
        }
        let char_pos = i + 1;
        if char_pos > max_chars {
            break;
        }
        if (*ch == '.' || *ch == '!' || *ch == '?')
            && (i + 1 == chars.len() || chars[i + 1].1.is_whitespace())
        {
            cutoff_byte = Some(byte_i + ch.len_utf8());
            break;
        }
    }
    let full_count = t.chars().count();
    if let Some(end_b) = cutoff_byte {
        let s = t[..end_b].trim();
        let is_trunc = end_b < t.len();
        return (s.to_string(), is_trunc);
    }
    if full_count <= max_chars {
        return (t.to_string(), false);
    }
    let mut end_byte = t.len();
    for (i, (b, _)) in chars.iter().enumerate() {
        if i >= max_chars {
            end_byte = *b;
            break;
        }
    }
    let mut prefix = t[..end_byte].trim_end().to_string();
    if let Some(sp) = prefix.rfind(char::is_whitespace)
        && sp >= max_chars / 2
    {
        prefix.truncate(sp);
    }
    prefix.push_str("...");
    (prefix, true)
}

pub fn compact_tool_summary(tool: &Tool) -> Value {
    let required: Vec<Value> = tool
        .input_schema
        .get("required")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let properties: Vec<String> = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let full_desc = tool.description.as_deref().unwrap_or("");
    let (short_desc, truncated) = short_description(full_desc, 180);
    let mut out = json!({
        "name": tool.name,
        "description": short_desc,
        "read_only": tool_is_read_only(tool),
        "required": required,
        "properties": properties,
    });
    if truncated && let Some(obj) = out.as_object_mut() {
        obj.insert("description_chars".into(), json!(full_desc.chars().count()));
        obj.insert("description_truncated".into(), json!(true));
    }
    out
}

fn search_tools_ranked<'a>(query: &str, tools: &'a [Tool]) -> Vec<(&'a Tool, &'static str)> {
    let q_trimmed = query.trim().to_lowercase();
    let tokens = query_tokens(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let n_docs = tools.iter().filter(|t| !is_meta_tool(&t.name)).count() as f64;

    // Precompute token sets for name and description once per candidate set.
    type ToolSearchIndex<'a> = (&'a Tool, HashSet<String>, HashSet<String>, HashSet<String>);
    let indexed: Vec<ToolSearchIndex<'_>> = tools
        .iter()
        .filter(|t| !is_meta_tool(&t.name))
        .map(|t| {
            let name_set: HashSet<String> = split_words(&t.name).into_iter().collect();
            let desc_set: HashSet<String> = split_words(t.description.as_deref().unwrap_or(""))
                .into_iter()
                .collect();
            let mut prop_set: HashSet<String> = HashSet::new();
            if let Some(props) = t.input_schema.get("properties").and_then(Value::as_object) {
                for key in props.keys() {
                    for w in split_words(key) {
                        prop_set.insert(w);
                    }
                }
            }
            (t, name_set, desc_set, prop_set)
        })
        .collect();

    let df_for = |term: &str| -> usize {
        indexed
            .iter()
            .filter(|(_, ns, ds, ps)| ns.contains(term) || ds.contains(term) || ps.contains(term))
            .count()
    };
    let idf = |term: &str| -> f64 {
        let df = df_for(term) as f64;
        (1.0 + n_docs / (1.0 + df)).ln()
    };

    let q_norm = q_trimmed.replace('-', "_");
    let mut scored: Vec<(f64, &Tool, &'static str)> = Vec::new();
    for (tool, name_set, desc_set, prop_set) in &indexed {
        let name_lower = tool.name.to_lowercase();
        let mut score: f64 = 0.0;
        let kind: &'static str = if name_lower == q_trimmed {
            score += 20000.0;
            "exact_name"
        } else if !q_trimmed.is_empty() && name_lower.replace('-', "_") == q_norm {
            score += 19000.0;
            "exact_name"
        } else if name_lower.starts_with(&q_trimmed) {
            if q_trimmed.len() >= 4 {
                score += 30.0;
            }
            "name_prefix"
        } else {
            if q_trimmed.len() >= 4 && name_lower.contains(&q_trimmed) {
                score += 30.0;
            }
            "tokens"
        };
        for t in &tokens {
            let w = idf(t);
            if name_set.contains(t.as_str()) {
                score += w * 8.0;
            } else if prop_set.contains(t.as_str()) {
                score += w * 4.5;
            } else if desc_set.contains(t.as_str()) {
                score += w * 2.5;
            } else if name_lower.contains(t.as_str()) {
                score += w * 2.0;
            }
            for syn in synonyms(t.as_str()) {
                let sw = idf(syn);
                if name_set.contains(*syn) {
                    score += sw * 3.0;
                } else if prop_set.contains(*syn) {
                    score += sw * 2.0;
                } else if desc_set.contains(*syn) {
                    score += sw * 1.0;
                }
            }
        }
        if score > 0.0 {
            scored.push((score, tool, kind));
        }
    }
    scored.sort_by(|(sa, a, _), (sb, b, _)| {
        sb.partial_cmp(sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    scored.into_iter().map(|(_, t, kind)| (t, kind)).collect()
}

pub fn search_tools(query: &str, limit: usize, tools: &[Tool]) -> Vec<Value> {
    search_tools_ranked(query, tools)
        .into_iter()
        .take(limit.clamp(1, 25))
        .map(|(t, kind)| {
            let mut summary = compact_tool_summary(t);
            if let Some(obj) = summary.as_object_mut() {
                obj.insert("match_kind".into(), json!(kind));
            }
            summary
        })
        .collect()
}

pub fn search_tools_matching<'a>(
    query: &str,
    tools: &'a [Tool],
) -> Vec<(&'a Tool, &'static str)> {
    search_tools_ranked(query, tools)
}

pub fn parse_arguments_object(arguments: Option<&Value>) -> Result<Map<String, Value>, String> {
    match arguments {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(Value::String(s)) => {
            let parsed: Value = serde_json::from_str(s)
                .map_err(|e| format!("arguments string must be a valid JSON object: {e}"))?;
            parsed
                .as_object()
                .cloned()
                .ok_or_else(|| "arguments JSON string must decode to an object".to_string())
        }
        _ => Err("arguments must be a JSON object (or a JSON object string)".to_string()),
    }
}

pub fn config_json(config: &SurfaceConfig) -> Value {
    let profiles: Vec<&str> = config
        .profiles
        .iter()
        .map(|p| match p {
            ProfileName::All => "all",
            ProfileName::Core => "core",
            ProfileName::Midi => "midi",
            ProfileName::Mix => "mix",
            ProfileName::Mixing => "mixing",
            ProfileName::Analysis => "analysis",
        })
        .collect();
    json!({
        "profiles": profiles,
        "read_only": config.read_only,
        "surface": match config.surface {
            ToolSurfaceMode::Compact => "compact",
            ToolSurfaceMode::Typed => "typed",
        },
    })
}

pub fn build_instructions(config: &SurfaceConfig) -> String {
    let base = crate::guide::MCP_SERVER_INSTRUCTIONS;
    let cfg_json = config_json(config);
    let mut extra = format!(
        "\n\n## Active tool surface for this session\nConfiguration: {cfg_json}. Canonical tools use consolidated action-based names: `track_read`/`track_write`, `project_read`, `selection_read`/`selection_write`, `transport_control`, `item_take_edit`, and extended `send_edit`. Prefer these canonical names. Legacy 1.4.0 names (`track_set_volume`, `track_get_all`, `send_set_volume`, etc.) are NOT listed in `tools/list` but are still accepted as automatic legacy aliases with argument translation and a `deprecation_warning` field.\n"
    );
    match config.surface {
        ToolSurfaceMode::Compact => {
            extra.push_str(
                "Mode is COMPACT: `tools/list` shows 21 core anchor tools plus `reaper_tool_search`, `reaper_tool_describe` and `reaper_tool_call` (all domain tools remain reachable). Compact workflow:\n1. Use the direct anchor tools for common operations when one fits.\n2. For anything else call `reaper_tool_search(query)` by operation meaning — exact tool names always rank #1 (and legacy names return their replacement at #1 with `replaced_from`). `reaper_tool_search` supports `offset`/`total`/`has_more`/`next_offset` paging, `prefix` (e.g. \"fx_\") and `read_only` filters (usable without `query` for deterministic enumeration), and `include_schema: true` for inline `input_schema` per hit.\n3. Batch up to 20 names in `reaper_tool_describe` (`names: [...]`) to get exact `input_schema` before unfamiliar non-anchor tools (`include_result_schema: true` adds `result_schema`).\n4. Call via `reaper_tool_call(name, arguments)` (or direct `tools/call` by canonical name), or pass `calls: [{name, arguments}, ...]` with optional `atomic` (default true) and `undo_label` for one-undo-group typed multi-tool transactions validated up front. Non-read-only target tools must be described once OR given `dry_run: true` on tools whose schema declares `dry_run` (validates and previews without describe; tools without `dry_run` in schema return `DRY_RUN_UNSUPPORTED` without executing). An unreviewed mutation returns `DESCRIBE_REQUIRED` with `input_schema` inline and changes nothing. Optional `undo_label` on a single `reaper_tool_call` overrides its bridge undo label. Undo labels and the operation journal use the real target tool name.\n",
            );
        }
        ToolSurfaceMode::Typed => {
            extra.push_str(
                "Mode is TYPED: `tools/list` contains every tool enabled by the active profiles with full typed `inputSchema`. Call them directly by name. `reaper_tool_search`/`reaper_tool_describe` are also callable if you prefer discovery, and legacy aliases still work.\n",
            );
        }
    }
    if config.read_only {
        extra.push_str(
            "READ-ONLY MODE IS ENFORCED: only read-only tools can be called (directly or via `reaper_tool_call`, including legacy aliases); mutating calls are rejected with `READ_ONLY_PROFILE` before touching REAPER.\n",
        );
    } else {
        extra.push_str("Golden safety rules still apply: read before write, prefer `dry_run: true` when supported, never blindly retry after timeout/outcome_unknown.\n");
    }
    format!("{base}{extra}")
}

pub fn cli_surface_args(base: &SurfaceConfig, current: &SurfaceConfig) -> Vec<String> {
    let mut out = Vec::new();
    if current.profiles != base.profiles {
        let names: Vec<&str> = current
            .profiles
            .iter()
            .map(|p| match p {
                ProfileName::All => "all",
                ProfileName::Core => "core",
                ProfileName::Midi => "midi",
                ProfileName::Mix => "mix",
                ProfileName::Mixing => "mixing",
                ProfileName::Analysis => "analysis",
            })
            .collect();
        out.push("--profile".into());
        out.push(names.join(","));
    }
    if current.surface != base.surface {
        out.push("--surface".into());
        out.push(match current.surface {
            ToolSurfaceMode::Compact => "compact".into(),
            ToolSurfaceMode::Typed => "typed".into(),
        });
    }
    if current.read_only && !base.read_only {
        out.push("--read-only".into());
    }
    out
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur: Vec<usize> = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

pub fn did_you_mean(query: &str, candidates: &[&str], limit: usize) -> Vec<String> {
    if limit == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let q = query.trim().to_ascii_lowercase().replace('-', "_");
    let qc: Vec<char> = q.chars().collect();
    let q_tokens: HashSet<&str> = q.split('_').filter(|t| t.len() > 1).collect();
    let mut scored: Vec<(usize, std::cmp::Reverse<usize>, &str)> = candidates
        .iter()
        .map(|cand| {
            let c = cand.to_ascii_lowercase();
            let cc: Vec<char> = c.chars().collect();
            let dist = levenshtein(&qc, &cc);
            let shared = c
                .split('_')
                .filter(|t| t.len() > 1 && q_tokens.contains(t))
                .count();
            (dist, std::cmp::Reverse(shared), *cand)
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then_with(|| a.2.cmp(b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, name)| name.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inline_local_schema_refs_resolves_nested_refs_and_sibling_overrides() {
        let schema = json!({
            "type": "object",
            "properties": {
                "action": { "$ref": "#/$defs/Action", "description": "override desc" },
                "nested": { "$ref": "#/definitions/Outer" }
            },
            "$defs": {
                "Action": { "type": "string", "enum": ["a", "b"] }
            },
            "definitions": {
                "Outer": {
                    "type": "object",
                    "properties": { "inner": { "$ref": "#/$defs/Inner" } }
                },
                "Inner": { "type": "integer" }
            }
        });
        let out = inline_local_schema_refs(&schema);
        let s = serde_json::to_string(&out).unwrap();
        assert!(!s.contains("\"$ref\""), "{s}");
        assert!(out.get("$defs").is_none() && out.get("definitions").is_none());
        assert_eq!(out["properties"]["action"]["description"], "override desc");
        assert_eq!(out["properties"]["action"]["enum"], json!(["a", "b"]));
        assert_eq!(
            out["properties"]["nested"]["properties"]["inner"]["type"],
            "integer"
        );
    }

    #[test]
    fn inline_local_schema_refs_handles_cycles_without_dropping_defs() {
        let schema = json!({
            "type": "object",
            "properties": { "node": { "$ref": "#/$defs/Node" } },
            "$defs": {
                "Node": {
                    "type": "object",
                    "properties": { "next": { "$ref": "#/$defs/Node" } }
                }
            }
        });
        let out = inline_local_schema_refs(&schema);
        assert!(out.get("$defs").is_some(), "recursive $ref keeps $defs");
    }
}
