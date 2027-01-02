//! Declarative `plan_execute` pipeline types and pure helpers: `$ref` resolution, `expect` assertions, grouping and response budgeting (#44).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::surface::{self, SurfaceConfig};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PlanStepInput {
    /// Domain tool name (dispatched via tool_router with full Rust logic). Exactly one target key per step: tool, bridge, api, lua or script_path.
    #[serde(default)]
    pub tool: Option<String>,
    /// Dot bridge command name (e.g. "track.rename") run inside greedy server-side batch.execute groups.
    #[serde(default)]
    pub bridge: Option<String>,
    /// ReaScript API method name (e.g. "GetTrackName", "TrackFX_SetParam") run via reaper.api_call (named args map or positional array).
    #[serde(default)]
    pub api: Option<String>,
    /// Inline Lua source run via script.run (`args` passed as global args table). Defaults: suppress_undo=false, atomic_undo=true.
    #[serde(default)]
    pub lua: Option<String>,
    /// Absolute path to .lua script run via script.run (mutually exclusive with lua and other targets).
    #[serde(default)]
    pub script_path: Option<String>,
    /// Step arguments: domain/bridge args object, api named map or positional array, or Lua `args` value. Supports $step.path, $0, $prev and ${...} refs.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    pub args: Option<Value>,
    /// Logical id for later $ref (referenced as $<id>...). Index form $0, $1 also works for every step.
    #[serde(default)]
    pub id: Option<String>,
    /// Post-step assertion(s) run right after step (flushes any pending bridge group): {path, op, value, tol?}, array of them, or path string (truthy shorthand). Ops: eq, ne, gt, gte, lt, lte, abs_diff_lte, truthy, not_null, not_empty, contains, in, len_eq, len_gte. value may be $ref.
    #[serde(default)]
    #[schemars(schema_with = "crate::any_json_schema")]
    pub expect: Option<Value>,
    /// Dotted paths extracted into compact step summary (with forgiving data unwrap so $r.files and $r.data.files both work). Full results are also saved to results_path JSON file.
    #[serde(default)]
    pub pick: Option<Vec<String>>,
    /// Step timeout seconds (> 0): bounds tool/lua step execution; for grouped bridge/api steps bounds outer bridge batch timeout budget.
    #[serde(default)]
    pub timeout_seconds: Option<f64>,
    /// Bridge group atomic rollback flag (default: plan-level atomic or true). Consecutive bridge/api steps with different atomic values form separate groups.
    #[serde(default)]
    pub atomic: Option<bool>,
    /// For lua steps: skip undo block creation (default false).
    #[serde(default)]
    pub suppress_undo: Option<bool>,
    /// For lua steps: roll back partial edits on Lua error/timeout via bridge undo (default true).
    #[serde(default)]
    pub atomic_undo: Option<bool>,
    /// For tool steps: shorthand for args.dry_run = true (validates that target tool supports dry_run). Steps with dry_run true are grouped with read-only tool batches.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PlanExecuteParams {
    /// 1..200 pipeline steps executed sequentially in ONE MCP call with $ref chaining and greedy server-side batch.execute grouping of consecutive bridge/api steps (up to 100 commands per bridge round-trip).
    pub steps: Vec<PlanStepInput>,
    /// "stop" (default) or "continue": on continue, steps whose args reference failed/skipped step ids are skipped with {skipped: true, reason: "dependency_failed"}.
    #[serde(default)]
    pub on_error: Option<String>,
    /// Preflight validation before executing groups (default true): local tool/command/api-name/arg-key/id validation up front + side-effect-free batch.execute dry_run validation of api (reaper.api_call) steps right before each bridge group runs.
    #[serde(default)]
    pub preflight: Option<bool>,
    /// Default bridge group atomic flag (default true; passes explicit atomic and stop_on_error to bridge batch.execute rather than relying on bridge default).
    #[serde(default)]
    pub atomic: Option<bool>,
    /// Shared undo label for bridge groups (default "MCP: plan_execute"). Bridge groups receive request undo_label.
    #[serde(default)]
    pub undo_label: Option<String>,
    /// Absolute path to write full per-step results + timings JSON atomically (default <bridge_root>/logs/plan_execute_results/<job-like-uuid>.json). Written on completion AND on failure.
    #[serde(default)]
    pub output_results_json_path: Option<String>,
    /// Max approximate compact JSON size of returned summary in bytes (default 8192, min 1024, max 65536). Middle success rows omitted with `omitted` count first; failure rows and errors kept first.
    #[serde(default)]
    pub max_response_chars: Option<usize>,
    /// Greedy grouping of consecutive read-only / dry_run tool steps into internal tool batches without bridge undo blocks (default true; false disables). Pass batch_tools: true explicitly to ALSO group mutating tool steps into ONE shared bridge transaction/undo block that rolls back together on tool failure (and on expect failure when rollback_on_error=true).
    #[serde(default)]
    pub batch_tools: Option<bool>,
    /// Greedy grouping of >=2 compatible consecutive lua/script_path steps into ONE batch.execute of script.run commands: 1 bridge round trip and 1 shared undo block (default true). Groups break on $ref, expect on non-last step, atomic/suppress_undo/atomic_undo mismatch. Inner script.run uses suppress_undo=true under atomic group so outer undo block is single.
    #[serde(default)]
    pub batch_scripts: Option<bool>,
    /// Rollback groups and mutating single steps via bridge transaction.begin/transaction.end on step error OR failed expect (default false: expect failures keep previous non-auto-undo behavior). When true, expect failure returns error.code EXPECT_FAILED_ROLLED_BACK with rolled_back=true, undone_steps and rolled_back_count, and rolled-back sibling rows carry rolled_back=true instead of false success.
    #[serde(default)]
    pub rollback_on_error: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepTarget {
    Tool(String),
    Bridge(String),
    Api(String),
    Script { code: Option<String>, path: Option<String> },
}

#[derive(Debug, Clone)]
pub struct PreparedStep {
    pub index: usize,
    pub id: Option<String>,
    pub target: StepTarget,
    pub args: Value,
    pub expect: Option<Value>,
    pub pick: Option<Vec<String>>,
    pub timeout_seconds: Option<f64>,
    pub atomic: bool,
    pub suppress_undo: bool,
    pub atomic_undo: bool,
    pub tool_batchable: bool,
    pub readonly_or_dry: bool,
    pub script_batchable: bool,
}

impl PreparedStep {
    pub fn is_bridge_batchable(&self) -> bool {
        matches!(self.target, StepTarget::Bridge(_) | StepTarget::Api(_))
    }
}

pub const EXPECT_OPS: [&str; 14] = [
    "eq", "ne", "gt", "gte", "lt", "lte", "abs_diff_lte", "truthy", "not_null", "not_empty",
    "contains", "in", "len_eq", "len_gte",
];

fn api_method_names() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut set = HashSet::new();
        if let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(include_str!("api_catalog_meta.json")) {
            for r in rows {
                if let Some(name) = r.get(0).and_then(Value::as_str) {
                    set.insert(name.to_string());
                }
            }
        }
        set
    })
}

pub fn api_method_exists(name: &str) -> bool {
    api_method_names().contains(name)
}

pub fn parse_path_segments(path: &str) -> Vec<String> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '.' {
            if !cur.is_empty() {
                segs.push(std::mem::take(&mut cur));
            }
            i += 1;
        } else if ch == '[' {
            if !cur.is_empty() {
                segs.push(std::mem::take(&mut cur));
            }
            i += 1;
            let mut inner = String::new();
            while i < chars.len() && chars[i] != ']' {
                inner.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            let cleaned = inner.trim().trim_matches('"').trim_matches('\'').to_string();
            if !cleaned.is_empty() {
                segs.push(cleaned);
            }
        } else {
            cur.push(ch);
            i += 1;
        }
    }
    if !cur.is_empty() {
        segs.push(cur);
    }
    segs
}

fn lookup_segments_rec(cur: &Value, segs: &[String]) -> Option<Value> {
    if segs.is_empty() {
        return Some(cur.clone());
    }
    let seg = &segs[0];
    match cur {
        Value::Object(obj) => {
            if let Some(next) = obj.get(seg) {
                return lookup_segments_rec(next, &segs[1..]);
            }
            if seg != "data"
                && let Some(data_obj) = obj.get("data").and_then(Value::as_object)
                && let Some(next) = data_obj.get(seg)
            {
                return lookup_segments_rec(next, &segs[1..]);
            }
            None
        }
        Value::Array(arr) => {
            if let Ok(idx) = seg.parse::<usize>() {
                return arr.get(idx).and_then(|v| lookup_segments_rec(v, &segs[1..]));
            }
            let mapped: Vec<Value> = arr
                .iter()
                .filter_map(|el| lookup_segments_rec(el, segs))
                .collect();
            if mapped.is_empty() { None } else { Some(Value::Array(mapped)) }
        }
        _ => None,
    }
}

pub fn lookup_path(root: &Value, path: &str) -> Option<Value> {
    let mut clean = path;
    if let Some(rest) = clean.strip_prefix('$') {
        clean = rest.strip_prefix('.').unwrap_or(rest);
    }
    let segs = parse_path_segments(clean);
    if segs.is_empty() {
        return Some(root.clone());
    }
    lookup_segments_rec(root, &segs)
}

#[derive(Debug, Clone, PartialEq)]
pub enum RefFailure {
    DependencyFailed(String),
    PathNotFound(String),
}

impl RefFailure {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::DependencyFailed(_) => "dependency_failed",
            Self::PathNotFound(_) => "ref_path_not_found",
        }
    }
    pub fn message(&self) -> String {
        match self {
            Self::DependencyFailed(k) => format!("Referenced step '{k}' failed, was skipped or has not executed yet"),
            Self::PathNotFound(p) => format!("Reference path not found: {p}"),
        }
    }
}

pub struct RefContext<'a> {
    pub step_results: &'a [Option<Value>],
    pub id_to_index: &'a HashMap<String, usize>,
    pub prev_ok_index: Option<usize>,
}

fn root_ref_value(head: &str, ctx: &RefContext) -> Result<Option<Value>, RefFailure> {
    if head == "results" {
        let mut map = Map::new();
        for (idx, val) in ctx.step_results.iter().enumerate() {
            if let Some(v) = val {
                map.insert(idx.to_string(), v.clone());
            }
        }
        for (id, idx) in ctx.id_to_index.iter() {
            if let Some(Some(v)) = ctx.step_results.get(*idx) {
                map.insert(id.clone(), v.clone());
            }
        }
        return Ok(Some(Value::Object(map)));
    }
    let idx = if let Ok(i) = head.parse::<usize>() {
        Some(i)
    } else if head == "prev" {
        ctx.prev_ok_index
    } else {
        ctx.id_to_index.get(head).copied()
    };
    let Some(i) = idx else {
        return Err(RefFailure::DependencyFailed(head.to_string()));
    };
    match ctx.step_results.get(i).and_then(|v| v.as_ref()) {
        Some(v) => Ok(Some(v.clone())),
        None => Err(RefFailure::DependencyFailed(head.to_string())),
    }
}

fn ref_path_to_segs(expr: &str) -> Vec<String> {
    let mut segs = parse_path_segments(expr);
    if !segs.is_empty() {
        let first = segs.remove(0);
        let mut out = Vec::with_capacity(segs.len() + 1);
        out.push(first);
        out.extend(segs);
        return out;
    }
    Vec::new()
}

pub fn resolve_ref_expr(expr: &str, ctx: &RefContext<'_>) -> Result<Value, RefFailure> {
    let segs = ref_path_to_segs(expr);
    if segs.is_empty() {
        return Err(RefFailure::PathNotFound(expr.to_string()));
    }
    let head = &segs[0];
    let root = root_ref_value(head, ctx)?.unwrap_or(Value::Null);
    if segs.len() == 1 {
        if head != "results"
            && let Some(d) = root.get("data")
        {
            return Ok(d.clone());
        }
        return Ok(root);
    }
    lookup_segments_rec(&root, &segs[1..]).ok_or_else(|| RefFailure::PathNotFound(expr.to_string()))
}

fn is_exact_ref_token(s: &str) -> bool {
    s.starts_with('$')
        && s.len() > 1
        && !s.starts_with("${")
        && !s.contains(' ')
        && !s.contains('\n')
        && !s.contains('\t')
}

fn find_dollar_brace_spans(s: &str) -> Vec<(usize, usize, String)> {
    let bytes = s.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i;
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'}' {
                j += 1;
            }
            if j < bytes.len() {
                let inner = s[start + 2..j].to_string();
                spans.push((start, j + 1, inner));
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    spans
}

pub fn resolve_refs(v: &Value, ctx: &RefContext<'_>) -> Result<Value, RefFailure> {
    match v {
        Value::String(s) => {
            if is_exact_ref_token(s) {
                return resolve_ref_expr(&s[1..], ctx);
            }
            let spans = find_dollar_brace_spans(s);
            if spans.is_empty() {
                return Ok(v.clone());
            }
            let mut out = String::new();
            let mut last = 0;
            for (st, en, expr) in spans {
                out.push_str(&s[last..st]);
                let rv = resolve_ref_expr(expr.trim(), ctx)?;
                match rv {
                    Value::String(sv) => out.push_str(&sv),
                    Value::Null => out.push_str("null"),
                    other => out.push_str(&other.to_string()),
                }
                last = en;
            }
            out.push_str(&s[last..]);
            Ok(Value::String(out))
        }
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for el in arr {
                out.push(resolve_refs(el, ctx)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(obj) => {
            let mut out = Map::new();
            for (k, val) in obj {
                out.insert(k.clone(), resolve_refs(val, ctx)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

pub fn collect_ref_roots(v: &Value, out: &mut HashSet<String>) {
    match v {
        Value::String(s) => {
            if is_exact_ref_token(s) {
                let segs = ref_path_to_segs(&s[1..]);
                if let Some(h) = segs.first() {
                    out.insert(h.clone());
                }
            } else {
                for (_, _, expr) in find_dollar_brace_spans(s) {
                    let segs = ref_path_to_segs(expr.trim());
                    if let Some(h) = segs.first() {
                        out.insert(h.clone());
                    }
                }
            }
        }
        Value::Array(arr) => {
            for el in arr {
                collect_ref_roots(el, out);
            }
        }
        Value::Object(obj) => {
            for val in obj.values() {
                collect_ref_roots(val, out);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecGroup {
    BridgeBatch(Vec<usize>),
    ToolBatch(Vec<usize>),
    ScriptBatch(Vec<usize>),
    Single(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupKind {
    Bridge,
    Tool,
    Script,
}

pub fn plan_execution_groups(steps: &[PreparedStep]) -> Vec<ExecGroup> {
    let mut groups = Vec::new();
    let mut pending: Vec<usize> = Vec::new();
    let mut pending_kind: Option<GroupKind> = None;
    let mut pending_atomic = true;
    let mut pending_suppress_undo = false;
    let mut pending_atomic_undo = true;

    let flush = |pending: &mut Vec<usize>, kind: Option<GroupKind>, groups: &mut Vec<ExecGroup>| {
        if pending.is_empty() {
            return;
        }
        let idxs = std::mem::take(pending);
        match kind {
            Some(GroupKind::Bridge) => groups.push(ExecGroup::BridgeBatch(idxs)),
            Some(GroupKind::Tool) if idxs.len() >= 2 => groups.push(ExecGroup::ToolBatch(idxs)),
            Some(GroupKind::Script) if idxs.len() >= 2 => groups.push(ExecGroup::ScriptBatch(idxs)),
            _ => {
                for i in idxs {
                    groups.push(ExecGroup::Single(i));
                }
            }
        }
    };

    let kind_of = |st: &PreparedStep| -> Option<GroupKind> {
        if st.is_bridge_batchable() {
            Some(GroupKind::Bridge)
        } else if matches!(st.target, StepTarget::Tool(_)) && st.tool_batchable {
            Some(GroupKind::Tool)
        } else if matches!(st.target, StepTarget::Script { .. }) && st.script_batchable {
            Some(GroupKind::Script)
        } else {
            None
        }
    };

    for (j, st) in steps.iter().enumerate() {
        let Some(kind) = kind_of(st) else {
            flush(&mut pending, pending_kind, &mut groups);
            pending_kind = None;
            groups.push(ExecGroup::Single(j));
            continue;
        };
        if !pending.is_empty() {
            let last_idx = *pending.last().expect("pending non-empty");
            let last_expect = steps[last_idx].expect.is_some();
            let mut refs = HashSet::new();
            collect_ref_roots(&st.args, &mut refs);
            let intra_ref = refs.iter().any(|r| {
                r == "prev"
                    || r == "results"
                    || pending.iter().any(|k| st_key_matches_step(r, &steps[*k]))
            });
            let atomic_diff = st.atomic != pending_atomic;
            let script_undo_diff = kind == GroupKind::Script
                && (st.suppress_undo != pending_suppress_undo || st.atomic_undo != pending_atomic_undo);
            if pending_kind != Some(kind)
                || last_expect
                || intra_ref
                || atomic_diff
                || script_undo_diff
                || pending.len() >= 100
            {
                flush(&mut pending, pending_kind, &mut groups);
                pending_kind = None;
            }
        }
        if pending.is_empty() {
            pending_kind = Some(kind);
            pending_atomic = st.atomic;
            pending_suppress_undo = st.suppress_undo;
            pending_atomic_undo = st.atomic_undo;
        }
        pending.push(j);
    }
    flush(&mut pending, pending_kind, &mut groups);
    groups
}

fn st_key_matches_step(key: &str, st: &PreparedStep) -> bool {
    if st.index.to_string() == key {
        return true;
    }
    st.id.as_deref() == Some(key)
}

fn scrub_refs_for_validation(v: &Value, schema_prop: Option<&Value>) -> Value {
    if let Value::String(s) = v
        && (is_exact_ref_token(s) || !find_dollar_brace_spans(s).is_empty())
    {
        let ty = schema_prop
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return match ty {
            "integer" | "number" => json!(0),
            "boolean" => json!(true),
            "string" => json!("x"),
            "array" => json!([]),
            "object" => json!({}),
            _ => json!(0),
        };
    }
    match v {
        Value::Array(arr) => {
            let item_s = schema_prop.and_then(|p| p.get("items"));
            Value::Array(arr.iter().map(|el| scrub_refs_for_validation(el, item_s)).collect())
        }
        Value::Object(obj) => {
            let mut m = Map::new();
            for (k, val) in obj {
                let ps = schema_prop
                    .and_then(|p| p.get("properties"))
                    .and_then(|pr| pr.get(k));
                m.insert(k.clone(), scrub_refs_for_validation(val, ps));
            }
            Value::Object(m)
        }
        other => other.clone(),
    }
}

fn validate_expect_spec(expect: &Value, label: &str) -> Result<(), String> {
    let specs: Vec<&Value> = match expect {
        Value::String(s) if !s.trim().is_empty() => return Ok(()),
        Value::String(_) => return Err(format!("{label}: expect string path must be non-empty")),
        Value::Object(_) => vec![expect],
        Value::Array(arr) if !arr.is_empty() => arr.iter().collect(),
        _ => return Err(format!("{label}: expect must be an object, non-empty array of objects or path string")),
    };
    for (i, sp) in specs.iter().enumerate() {
        let Some(obj) = sp.as_object() else {
            return Err(format!("{label}: expect[{i}] must be an object"));
        };
        if obj.get("path").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
            return Err(format!("{label}: expect[{i}].path must be a non-empty string"));
        };
        let op = obj.get("op").and_then(Value::as_str).unwrap_or("truthy");
        if !EXPECT_OPS.contains(&op) {
            return Err(format!("{label}: expect[{i}].op '{op}' unsupported (allowed: {})", EXPECT_OPS.join(", ")));
        }
        if matches!(op, "eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "abs_diff_lte" | "contains" | "in" | "len_eq" | "len_gte")
            && !obj.contains_key("value")
            && !obj.contains_key("expected")
        {
            return Err(format!("{label}: expect[{i}] op '{op}' requires `value` (or `expected`)"));
        }
        if op == "abs_diff_lte"
            && let Some(tol) = obj.get("tol")
            && tol.as_f64().is_none_or(|t| !t.is_finite() || t < 0.0)
        {
            return Err(format!("{label}: expect[{i}].tol must be a finite number >= 0"));
        }
    }
    Ok(())
}

pub fn validate_local_steps(
    params: &PlanExecuteParams,
    domain: &[Tool],
    surface: &SurfaceConfig,
    bridge_handlers: &HashSet<String>,
    mut tool_args_validator: impl FnMut(&str, &Map<String, Value>, &Tool) -> Option<(String, String)>,
) -> Result<Vec<PreparedStep>, Value> {
    let mut errors: Vec<Value> = Vec::new();
    let n = params.steps.len();
    if n == 0 || n > 200 {
        errors.push(json!({"step_index": Value::Null, "code": "INVALID_PARAMETER", "message": "steps must contain 1..200 items"}));
    }
    let on_error = params.on_error.as_deref().unwrap_or("stop");
    if !matches!(on_error, "stop" | "continue") {
        errors.push(json!({"step_index": Value::Null, "code": "INVALID_PARAMETER", "message": format!("on_error must be 'stop' or 'continue', got '{on_error}'")}));
    }
    let mut seen_ids: HashMap<&str, usize> = HashMap::new();
    let mut prepared: Vec<PreparedStep> = Vec::with_capacity(n);
    let default_atomic = params.atomic.unwrap_or(true);
    let readonly_tool_batch = params.batch_tools.unwrap_or(true);
    let mutating_tool_batch = params.batch_tools == Some(true);
    let script_batch_enabled = params.batch_scripts.unwrap_or(true);

    for (idx, st) in params.steps.iter().enumerate() {
        let label = format!("steps[{idx}]");
        let target_count = usize::from(st.tool.is_some())
            + usize::from(st.bridge.is_some())
            + usize::from(st.api.is_some())
            + usize::from(st.lua.is_some())
            + usize::from(st.script_path.is_some());
        if target_count != 1 {
            errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label} must have exactly one of tool, bridge, api, lua, script_path")}));
            continue;
        }
        if let Some(id) = &st.id {
            if id.is_empty() || id.chars().any(|c| matches!(c, '.' | '[' | ']' | '$' | ' ' | '\n' | '\t')) {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.id '{id}' invalid (use letters/digits/_/- without dots, brackets, $ or spaces)")}));
            } else if let Some(prev_idx) = seen_ids.get(id.as_str()) {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("duplicate step id '{id}' (already used on steps[{prev_idx}])")}));
            } else {
                seen_ids.insert(id.as_str(), idx);
            }
        }
        if let Some(t) = st.timeout_seconds
            && (!t.is_finite() || t <= 0.0 || t > 7200.0)
        {
            errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.timeout_seconds must be finite in (0, 7200]")}));
        }
        if let Some(pick) = &st.pick
            && pick.iter().any(|p| p.trim().is_empty())
        {
            errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.pick paths must be non-empty strings")}));
        }
        if let Some(ex) = &st.expect
            && let Err(msg) = validate_expect_spec(ex, &label)
        {
            errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": msg}));
        }

        let mut args_v = st.args.clone().unwrap_or_else(|| json!({}));
        let mut tool_batchable = false;
        let mut readonly_or_dry = false;
        let mut script_batchable = false;
        let target = if let Some(tname) = &st.tool {
            let req = tname.trim().to_string();
            if req.is_empty() || surface::is_meta_tool(&req) {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.tool must be a non-empty domain tool name (meta-tools not allowed)")}));
                continue;
            }
            let alias = if domain.iter().any(|t| t.name == req) {
                None
            } else {
                crate::legacy_aliases::find_legacy_alias(&req)
            };
            let canonical = alias.map(|a| a.new_name.to_string()).unwrap_or_else(|| req.clone());
            let Some(tool) = domain.iter().find(|t| t.name == canonical) else {
                errors.push(json!({"step_index": idx, "code": "TOOL_NOT_FOUND", "message": format!("{label}: unknown domain tool '{req}'")}));
                continue;
            };
            let target_ro = surface::tool_is_read_only(tool);
            if !surface::domain_tool_allowed(surface, &canonical, target_ro) {
                errors.push(json!({"step_index": idx, "code": if surface.read_only { "READ_ONLY_PROFILE" } else { "TOOL_NOT_IN_PROFILE" }, "message": format!("Tool '{canonical}' not allowed by active surface/read-only profile")}));
                continue;
            }
            if st.dry_run == Some(true) {
                let supports_dry = tool.input_schema.get("properties").and_then(Value::as_object).is_some_and(|m| m.contains_key("dry_run"));
                if !supports_dry {
                    errors.push(json!({"step_index": idx, "code": "DRY_RUN_UNSUPPORTED", "message": format!("{label}.dry_run=true but tool '{canonical}' does not declare dry_run support")}));
                    continue;
                }
                if let Some(m) = args_v.as_object_mut() {
                    m.insert("dry_run".to_string(), json!(true));
                }
            }
            readonly_or_dry = target_ro || args_v.get("dry_run").and_then(Value::as_bool) == Some(true);
            tool_batchable = (readonly_or_dry && readonly_tool_batch) || mutating_tool_batch;
            let Some(raw_map) = args_v.as_object() else {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.args for tool step must be a JSON object")}));
                continue;
            };
            let translated = if let Some(a) = alias {
                crate::legacy_aliases::translate_alias_args(a, raw_map)
            } else {
                raw_map.clone()
            };
            let tool_schema_val = Value::Object(tool.input_schema.as_ref().clone());
            let scrubbed = scrub_refs_for_validation(&Value::Object(translated.clone()), Some(&tool_schema_val));
            if let Some(sm) = scrubbed.as_object()
                && let Some((code, message)) = tool_args_validator(&canonical, sm, tool)
            {
                errors.push(json!({"step_index": idx, "code": code, "message": format!("{label} tool '{canonical}' preflight: {message}")}));
                continue;
            }
            StepTarget::Tool(canonical)
        } else if let Some(bcmd) = &st.bridge {
            if !bcmd.contains('.') || bcmd == "batch.execute" {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.bridge must be a dot bridge command name (not batch.execute), got '{bcmd}'")}));
                continue;
            }
            if !bridge_handlers.contains(bcmd.as_str()) {
                errors.push(json!({"step_index": idx, "code": "UNKNOWN_COMMAND", "message": format!("{label}: unknown bridge command '{bcmd}'")}));
                continue;
            }
            if !args_v.is_object() {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.args for bridge step must be a JSON object")}));
                continue;
            }
            StepTarget::Bridge(bcmd.trim().to_string())
        } else if let Some(method) = &st.api {
            if method.trim().is_empty() || !api_method_exists(method.trim()) {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}: unknown ReaScript API method '{}'", method)}));
                continue;
            }
            if !args_v.is_object() && !args_v.is_array() {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.args for api step must be named object map or positional array")}));
                continue;
            }
            StepTarget::Api(method.trim().to_string())
        } else if let Some(code) = &st.lua {
            if code.trim().is_empty() {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.lua code must be non-empty")}));
                continue;
            }
            script_batchable = script_batch_enabled;
            StepTarget::Script { code: Some(code.clone()), path: None }
        } else if let Some(sp) = &st.script_path {
            if sp.trim().is_empty() {
                errors.push(json!({"step_index": idx, "code": "INVALID_PARAMETER", "message": format!("{label}.script_path must be non-empty")}));
                continue;
            }
            script_batchable = script_batch_enabled;
            StepTarget::Script { code: None, path: Some(sp.clone()) }
        } else {
            unreachable!("target_count checked == 1 above");
        };

        prepared.push(PreparedStep {
            index: idx,
            id: st.id.clone(),
            target,
            args: args_v,
            expect: st.expect.clone(),
            pick: st.pick.clone(),
            timeout_seconds: st.timeout_seconds,
            atomic: st.atomic.unwrap_or(default_atomic),
            suppress_undo: st.suppress_undo.unwrap_or(false),
            atomic_undo: st.atomic_undo.unwrap_or(true),
            tool_batchable,
            readonly_or_dry,
            script_batchable,
        });
    }

    if !errors.is_empty() {
        let first_idx = errors[0]["step_index"].as_u64().map(|x| x as usize);
        return Err(json!({
            "success": false,
            "preflight_failed": true,
            "executed_steps": 0,
            "executed_group_steps": 0,
            "failed_index": first_idx,
            "error": {"code": "PLAN_PREFLIGHT_FAILED", "message": format!("{} local preflight error(s) before executing any group", errors.len())},
            "errors": errors,
        }));
    }
    Ok(prepared)
}

fn truthy_val(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Null => false,
    }
}

fn value_len(v: &Value) -> Option<usize> {
    match v {
        Value::String(s) => Some(s.chars().count()),
        Value::Array(a) => Some(a.len()),
        Value::Object(o) => Some(o.len()),
        _ => None,
    }
}

fn num_eq(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if a.is_number() && b.is_number() => (x - y).abs() < 1e-12,
        _ => a == b,
    }
}

fn cap_val(v: &Value, max_chars: usize) -> Value {
    match v {
        Value::String(s) if s.chars().count() > max_chars => {
            Value::String(s.chars().take(max_chars).collect::<String>() + "…")
        }
        other => other.clone(),
    }
}

pub fn evaluate_expect(
    expect: &Value,
    step_body: &Value,
    ctx: &RefContext<'_>,
) -> Result<Vec<Value>, String> {
    let specs: Vec<Value> = match expect {
        Value::String(s) => vec![json!({"path": s, "op": "truthy"})],
        Value::Object(_) => vec![expect.clone()],
        Value::Array(arr) => arr.clone(),
        _ => return Err("expect must be object, array or string".into()),
    };
    let mut failures = Vec::new();
    for sp in specs {
        let Some(obj) = sp.as_object() else {
            return Err("expect item must be an object".into());
        };
        let path = obj.get("path").and_then(Value::as_str).unwrap_or("");
        let op = obj.get("op").and_then(Value::as_str).unwrap_or("truthy");
        let actual_opt = if let Some(rest) = path.strip_prefix('$') {
            resolve_ref_expr(rest, ctx).ok()
        } else {
            lookup_path(step_body, path)
        };
        let actual = actual_opt.clone().unwrap_or(Value::Null);
        let exp_raw = obj.get("value").or_else(|| obj.get("expected")).cloned().unwrap_or(Value::Null);
        let expected = if obj.contains_key("value") || obj.contains_key("expected") {
            resolve_refs(&exp_raw, ctx).map_err(|e| e.message())?
        } else {
            Value::Null
        };
        let tol = obj.get("tol").and_then(Value::as_f64).unwrap_or(0.01);
        let ok = match op {
            "eq" => num_eq(&actual, &expected),
            "ne" => !num_eq(&actual, &expected),
            "gt" => actual.as_f64().zip(expected.as_f64()).is_some_and(|(a, b)| a > b),
            "gte" => actual.as_f64().zip(expected.as_f64()).is_some_and(|(a, b)| a >= b),
            "lt" => actual.as_f64().zip(expected.as_f64()).is_some_and(|(a, b)| a < b),
            "lte" => actual.as_f64().zip(expected.as_f64()).is_some_and(|(a, b)| a <= b),
            "abs_diff_lte" => actual.as_f64().zip(expected.as_f64()).is_some_and(|(a, b)| (a - b).abs() <= tol),
            "truthy" => truthy_val(&actual),
            "not_null" => !actual.is_null(),
            "not_empty" => value_len(&actual).is_some_and(|l| l > 0),
            "contains" => match (&actual, &expected) {
                (Value::String(a), Value::String(b)) => a.contains(b.as_str()),
                (Value::Array(a), b) => a.iter().any(|x| num_eq(x, b)),
                _ => false,
            },
            "in" => match &expected {
                Value::Array(opts) => opts.iter().any(|x| num_eq(&actual, x)),
                _ => false,
            },
            "len_eq" => value_len(&actual).zip(expected.as_f64()).is_some_and(|(l, e)| l as f64 == e),
            "len_gte" => value_len(&actual).zip(expected.as_f64()).is_some_and(|(l, e)| l as f64 >= e),
            other => return Err(format!("unsupported expect op '{other}'")),
        };
        if !ok {
            failures.push(json!({
                "path": path, "op": op,
                "expected": cap_val(&expected, 160),
                "actual": cap_val(&actual, 160),
            }));
        }
    }
    Ok(failures)
}

fn insert_segs_val(cur: &mut Value, segs: &[String], val: Value) {
    if segs.is_empty() {
        *cur = val;
        return;
    }
    let seg = &segs[0];
    if let Ok(idx) = seg.parse::<usize>() {
        if !cur.is_array() {
            *cur = Value::Array(Vec::new());
        }
        if let Some(arr) = cur.as_array_mut() {
            while arr.len() <= idx {
                arr.push(Value::Null);
            }
            insert_segs_val(&mut arr[idx], &segs[1..], val);
        }
    } else {
        if !cur.is_object() {
            *cur = Value::Object(Map::new());
        }
        if let Some(obj) = cur.as_object_mut() {
            let entry = obj.entry(seg.clone()).or_insert(Value::Null);
            insert_segs_val(entry, &segs[1..], val);
        }
    }
}

pub fn pick_summary(step_body: &Value, pick: &[String]) -> Value {
    let mut out = Value::Object(Map::new());
    for p in pick {
        let clean = p.strip_prefix("data.").unwrap_or(p.as_str());
        let segs = parse_path_segments(clean);
        if segs.is_empty() {
            continue;
        }
        let val = lookup_path(step_body, clean).unwrap_or(Value::Null);
        insert_segs_val(&mut out, &segs, val);
    }
    out
}

pub fn tiny_summary(step_body: &Value) -> Value {
    let inner = step_body.get("data").filter(|d| d.is_object()).unwrap_or(step_body);
    if let Some(obj) = inner.as_object() {
        let mut out = Map::new();
        for k in [
            "verified", "ok", "written", "success", "track_index", "fx_index", "ret", "count",
            "total", "lufs_i", "true_peak_dbtp", "rendered", "return_value", "created_track_indices", "output",
        ] {
            if let Some(v) = obj.get(k) {
                if v.is_boolean() || v.is_number() {
                    out.insert(k.to_string(), v.clone());
                } else if let Some(s) = v.as_str()
                    && s.chars().count() <= 90
                {
                    out.insert(k.to_string(), json!(s));
                } else if let Some(a) = v.as_array()
                    && a.len() <= 16
                {
                    out.insert(k.to_string(), v.clone());
                }
            }
            if out.len() >= 4 {
                break;
            }
        }
        if out.is_empty()
            && let Some(r) = obj.get("ret")
        {
            return json!({"ret": r});
        }
        if !out.is_empty() {
            return Value::Object(out);
        }
    }
    if step_body.is_string() || step_body.is_number() || step_body.is_boolean() || step_body.is_null() {
        return cap_val(step_body, 80);
    }
    json!({})
}

pub fn compact_step_row(
    step: &PreparedStep,
    ok: bool,
    body: Option<&Value>,
    error: Option<Value>,
) -> Value {
    let mut row = Map::new();
    row.insert("index".into(), json!(step.index));
    if let Some(id) = &step.id {
        row.insert("id".into(), json!(id));
    }
    row.insert("ok".into(), json!(ok));
    if let Some(b) = body {
        let summary = match &step.pick {
            Some(p) => pick_summary(b, p),
            None => tiny_summary(b),
        };
        row.insert("summary".into(), summary);
    }
    if let Some(mut e) = error {
        if let Some(obj) = e.as_object_mut()
            && let Some(msg) = obj.get("message").and_then(Value::as_str).map(str::to_string)
        {
            obj.insert("message".into(), json!(cap_val(&Value::String(msg), 400).as_str().unwrap_or("").to_string()));
        }
        row.insert("error".into(), e);
    }
    Value::Object(row)
}

pub fn shape_plan_response(mut body: Value, max_chars: usize) -> Value {
    let budget = max_chars.clamp(1024, 65536);
    if serde_json::to_string(&body).map(|s| s.len()).unwrap_or(0) <= budget {
        return body;
    }
    let all_rows = body.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
    let success_rows: Vec<Value> = all_rows.iter().filter(|r| r.get("ok") == Some(&json!(true))).cloned().collect();

    for keep_each_end in [success_rows.len(), 8, 4, 2, 1, 0] {
        let n = success_rows.len();
        let chosen_success: Vec<Value> = if keep_each_end >= n {
            success_rows.clone()
        } else {
            let mut v: Vec<Value> = success_rows.iter().take(keep_each_end).cloned().collect();
            if keep_each_end > 0 {
                v.extend(success_rows.iter().skip(n.saturating_sub(keep_each_end)).cloned());
            }
            v
        };
        let chosen_set: HashSet<u64> = chosen_success
            .iter()
            .filter_map(|r| r.get("index").and_then(Value::as_u64))
            .collect();
        let mut merged: Vec<Value> = Vec::new();
        for r in &all_rows {
            let idx = r.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX);
            if r.get("ok") != Some(&json!(true)) || chosen_set.contains(&idx) {
                merged.push(r.clone());
            }
        }
        body["steps"] = Value::Array(merged);
        body["omitted"] = json!(n.saturating_sub(chosen_success.len()));
        if serde_json::to_string(&body).map(|s| s.len()).unwrap_or(0) <= budget {
            return body;
        }
    }
    if let Some(errs) = body.get_mut("errors").and_then(Value::as_array_mut) {
        for e in errs.iter_mut() {
            if let Some(obj) = e.as_object_mut()
                && let Some(msg) = obj.get("message").and_then(Value::as_str)
            {
                let short: String = msg.chars().take(200).collect();
                obj.insert("message".into(), json!(short));
            }
        }
    }
    body
}

#[derive(Debug, Clone, Serialize)]
pub struct StepFullRecord {
    pub index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub ok: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_failures: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_sample() -> (Vec<Option<Value>>, HashMap<String, usize>) {
        let mut id_to_index = HashMap::new();
        id_to_index.insert("created".to_string(), 0);
        (
            vec![
                Some(json!({"success": true, "data": {"track_index": 5, "name": "Vox", "files": [{"file": "/tmp/a.wav"}], "n": 3}})),
                None,
            ],
            id_to_index,
        )
    }

    fn ctx_sample() -> (Vec<Option<Value>>, HashMap<String, usize>) {
        store_sample()
    }

    #[test]
    fn ref_resolution_exact_native_values_brace_interpolation_and_data_unwrap() {
        let (res, ids) = ctx_sample();
        let ctx = RefContext { step_results: &res, id_to_index: &ids, prev_ok_index: Some(0) };
        let args = json!({
            "ti": "$created.track_index",
            "via_idx": "$0.data.track_index",
            "files": "$created.files[0].file",
            "text": "track ${created.name} has ${0.n} items",
            "plain": 42
        });
        let out = resolve_refs(&args, &ctx).unwrap();
        assert_eq!(out["ti"], json!(5), "exact $ref must substitute native integer, not string: {out}");
        assert_eq!(out["via_idx"], json!(5));
        assert_eq!(out["files"], json!("/tmp/a.wav"));
        assert_eq!(out["text"], json!("track Vox has 3 items"));
        assert_eq!(out["plain"], json!(42));

        let bad = resolve_refs(&json!("$missing.track_index"), &ctx);
        assert!(matches!(bad, Err(RefFailure::DependencyFailed(_))));
        let bad_path = resolve_refs(&json!("$created.nonexistent_deep_key"), &ctx);
        assert!(matches!(bad_path, Err(RefFailure::PathNotFound(_))));
    }

    #[test]
    fn expect_all_ops_and_ref_expected_value_and_shorthand() {
        let (res, ids) = ctx_sample();
        let ctx = RefContext { step_results: &res, id_to_index: &ids, prev_ok_index: Some(0) };
        let body = json!({"success": true, "data": {"verified": true, "count": 4, "name": "Vox Bass", "arr": [1, 2, 3], "val": 1.002}});
        let ex = json!([
            {"path": "verified", "op": "eq", "value": true},
            {"path": "count", "op": "gt", "value": 3},
            {"path": "count", "op": "gte", "value": 4},
            {"path": "count", "op": "lt", "value": 5},
            {"path": "count", "op": "lte", "value": 4},
            {"path": "val", "op": "abs_diff_lte", "value": 1.0, "tol": 0.01},
            {"path": "verified", "op": "truthy"},
            {"path": "name", "op": "not_null"},
            {"path": "arr", "op": "not_empty"},
            {"path": "name", "op": "contains", "value": "Bass"},
            {"path": "count", "op": "in", "value": [3, 4, 5]},
            {"path": "arr", "op": "len_eq", "value": 3},
            {"path": "arr", "op": "len_gte", "value": 2},
            {"path": "count", "op": "ne", "value": 99},
            {"path": "data.count", "op": "eq", "value": "$created.data.track_index", }
        ]);
        // Last check compares count (4) against track_index (5) -> should fail exactly 1 check.
        let fails = evaluate_expect(&ex, &body, &ctx).unwrap();
        assert_eq!(fails.len(), 1, "{fails:?}");
        assert_eq!(fails[0]["path"], json!("data.count"));

        let sh = evaluate_expect(&json!("verified"), &body, &ctx).unwrap();
        assert!(sh.is_empty());
    }

    #[test]
    fn greedy_grouping_breaks_on_intra_refs_expect_atomic_and_100_limit() {
        let mk = |i: usize, kind: &str, args: Value, expect: bool, atomic: Option<bool>| {
            let target = match kind {
                "api" => StepTarget::Api("CountTracks".into()),
                _ => StepTarget::Bridge("track.rename".into()),
            };
            PreparedStep {
                index: i, id: Some(format!("s{i}")), target, args, expect: if expect { Some(json!({"path": "ok", "op": "truthy"})) } else { None },
                pick: None, timeout_seconds: None, atomic: atomic.unwrap_or(true), suppress_undo: false, atomic_undo: true,
                tool_batchable: false, readonly_or_dry: false, script_batchable: false,
            }
        };
        let steps = vec![
            mk(0, "api", json!({}), false, None),
            mk(1, "api", json!({"x": 1}), false, None),
            mk(2, "api", json!({"ti": "$s0.track_index"}), false, None), // depends on s0 inside group -> new group
            mk(3, "api", json!({"a": 1}), true, None),                  // expect -> next breaks group after 3
            mk(4, "bridge", json!({}), false, None),
            mk(5, "bridge", json!({}), false, Some(false)),             // atomic mismatch -> new group
            mk(6, "bridge", json!({}), false, None),
        ];
        let groups = plan_execution_groups(&steps);
        assert_eq!(
            groups,
            vec![
                ExecGroup::BridgeBatch(vec![0, 1]),
                ExecGroup::BridgeBatch(vec![2, 3]),
                ExecGroup::BridgeBatch(vec![4]),
                ExecGroup::BridgeBatch(vec![5]),
                ExecGroup::BridgeBatch(vec![6]),
            ]
        );

        // prev and results refs break non-empty groups too
        let s_prev = vec![
            mk(0, "api", json!({}), false, None),
            mk(1, "api", json!({"v": "$prev.ret"}), false, None),
            mk(2, "api", json!({"v": "$results.s0"}), false, None),
        ];
        let g2 = plan_execution_groups(&s_prev);
        assert_eq!(g2.len(), 3, "{g2:?}");

        // 105 steps -> 100 + 5 chunks
        let big: Vec<PreparedStep> = (0..105).map(|i| mk(i, "api", json!({}), false, None)).collect();
        let gb = plan_execution_groups(&big);
        assert_eq!(gb.len(), 2);
        assert!(matches!(&gb[0], ExecGroup::BridgeBatch(v) if v.len() == 100));
    }

    #[test]
    fn pick_and_tiny_summary_and_budget_keep_failures() {
        let body = json!({"success": true, "data": {"track_index": 2, "verified": true, "files": [{"file": "/tmp/x.wav"}], "nested": {"k": 7}}});
        let p = pick_summary(&body, &["track_index".to_string(), "files[0].file".to_string(), "data.nested.k".to_string()]);
        assert_eq!(p["track_index"], json!(2));
        assert_eq!(p["files"][0]["file"], json!("/tmp/x.wav"));
        assert_eq!(p["nested"]["k"], json!(7));
        let ts = tiny_summary(&body);
        assert_eq!(ts["track_index"], json!(2));

        let rows: Vec<Value> = (0..60).map(|i| json!({"index": i, "ok": i % 10 != 0, "summary": "x".repeat(120)})).collect();
        let body = json!({"success": false, "steps": rows, "errors": [{"message": "e".repeat(500)}]});
        let shaped = shape_plan_response(body, 8192);
        assert!(serde_json::to_string(&shaped).unwrap().len() <= 8192);
        let kept_rows = shaped["steps"].as_array().unwrap();
        assert!(kept_rows.iter().any(|r| r["ok"] == json!(false)), "failure rows kept");
        assert!(shaped["omitted"].as_u64().unwrap_or(0) > 0);
    }


    #[test]
    fn grouping_tool_and_script_batches_and_boundaries() {
        let base = |i: usize, target: StepTarget| PreparedStep {
            index: i, id: None, target, args: json!({}), expect: None, pick: None,
            timeout_seconds: None, atomic: true, suppress_undo: false, atomic_undo: true,
            tool_batchable: false, readonly_or_dry: true, script_batchable: false,
        };
        let mut steps = vec![
            base(0, StepTarget::Tool("project_get_info".into())),
            base(1, StepTarget::Tool("project_get_info".into())),
            base(2, StepTarget::Script { code: Some("return 1".into()), path: None }),
            base(3, StepTarget::Script { code: Some("return 2".into()), path: None }),
            base(4, StepTarget::Script { code: Some("return 3".into()), path: None }),
            base(5, StepTarget::Script { code: Some("return 4".into()), path: None }),
        ];
        steps[0].tool_batchable = true;
        steps[1].tool_batchable = true;
        for s in steps.iter_mut().skip(2) { s.script_batchable = true; }
        let groups = plan_execution_groups(&steps);
        assert_eq!(groups, vec![
            ExecGroup::ToolBatch(vec![0, 1]),
            ExecGroup::ScriptBatch(vec![2, 3, 4, 5]),
        ], "{groups:?}");

        // Intra-group $ref breaks script group; singleton script falls back to Single.
        steps[3].args = json!({"x": "$2.return_value"});
        let g2 = plan_execution_groups(&steps);
        assert_eq!(g2, vec![
            ExecGroup::ToolBatch(vec![0, 1]),
            ExecGroup::Single(2),
            ExecGroup::ScriptBatch(vec![3, 4, 5]),
        ], "{g2:?}");

        // expect on non-last step breaks group; singleton script falls back to Single.
        steps[3].args = json!({});
        steps[2].expect = Some(json!({"path": "return_value"}));
        let g3 = plan_execution_groups(&steps);
        assert_eq!(g3, vec![
            ExecGroup::ToolBatch(vec![0, 1]),
            ExecGroup::Single(2),
            ExecGroup::ScriptBatch(vec![3, 4, 5]),
        ], "{g3:?}");
    }

    #[test]
    fn api_catalog_method_lookup_covers_catalog() {
        assert!(api_method_exists("GetTrack"));
        assert!(api_method_exists("RemoveTrackSend"));
        assert!(!api_method_exists("DefinitelyNotAnApi999"));
    }
}
