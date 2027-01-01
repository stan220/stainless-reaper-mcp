//! Read-only log and bridge-queue diagnostics for AI agents.
//! Reads local files directly: works even when REAPER is hung or bridges are unresponsive.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::bridge::BridgeClient;

const MAX_JOURNAL_TAIL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TEXT_LOG_TAIL_BYTES: u64 = 4 * 1024 * 1024;
const STALE_HEARTBEAT_MS: u64 = 5_000;

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn unix_now_u64() -> u64 {
    unix_now_ms().max(0) as u64
}

fn file_age_ms(path: &Path) -> Option<u64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let mtime_ms = modified.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    Some(unix_now_u64().saturating_sub(mtime_ms))
}

/// Reads at most `max_bytes` from the end of a text file and returns complete lines
/// (drops a partial first line when seeking into the middle of a large file).
pub fn read_tail_lines(path: &Path, max_bytes: u64) -> io::Result<Vec<String>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let (start_offset, to_read) = if len > max_bytes {
        (len - max_bytes, max_bytes)
    } else {
        (0, len)
    };
    let mut partial_first = false;
    if start_offset > 0 {
        let mut prev = [0u8; 1];
        if file.seek(SeekFrom::Start(start_offset - 1)).is_ok()
            && file.read_exact(&mut prev).is_ok()
        {
            partial_first = prev[0] != b'\n';
        } else {
            partial_first = true;
        }
    }
    file.seek(SeekFrom::Start(start_offset))?;
    let mut buf = vec![0u8; to_read as usize];
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match file.read(&mut buf[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    buf.truncate(read_total);
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if partial_first && !lines.is_empty() {
        lines.remove(0);
    }
    Ok(lines
        .into_iter()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.trim().is_empty())
        .collect())
}

#[derive(Debug, Clone)]
pub struct OperationLogQuery {
    pub limit: usize,
    pub offset: usize,
    pub only_errors: bool,
    pub tool_filter: Option<String>,
    pub operation_kind: Option<String>,
    pub include_arguments: bool,
    pub include_results: bool,
    pub since_unix_ms: Option<i64>,
}

impl Default for OperationLogQuery {
    fn default() -> Self {
        Self {
            limit: 50,
            offset: 0,
            only_errors: false,
            tool_filter: None,
            operation_kind: None,
            include_arguments: false,
            include_results: false,
            since_unix_ms: None,
        }
    }
}

struct OpEntry {
    operation_id: String,
    tool: String,
    operation_kind: String,
    mcp_request_id: Value,
    process_id: Option<i64>,
    server_version: Option<String>,
    started_unix_ms: i64,
    started_at: Option<String>,
    finished_unix_ms: Option<i64>,
    duration_ms: Option<f64>,
    status: &'static str, // "succeeded" | "failed" | "unfinished"
    success: Option<bool>,
    error_code: Option<String>,
    error_message: Option<String>,
    result_excerpt: Option<String>,
    outcome_unknown: bool,
    result_truncated: bool,
    arguments: Option<Value>,
    raw_result: Option<Value>,
}

fn extract_payload_from_outcome(outcome: &Value) -> (Option<String>, Option<String>, String) {
    // Returns (error_code, error_message, text_summary)
    if let Some(mcp_err) = outcome.get("mcp_error") {
        let code = mcp_err
            .get("code")
            .map(|c| c.to_string())
            .or_else(|| Some("MCP_ERROR".into()));
        let msg = mcp_err
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| Some(mcp_err.to_string()));
        return (code, msg, mcp_err.to_string());
    }

    let text_opt = outcome
        .get("content")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(text) = text_opt {
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        if let Some(v) = parsed {
            if let Some(err) = v.get("error") {
                if let Some(err_obj) = err.as_object() {
                    let code = err_obj
                        .get("code")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| err_obj.get("code").map(|c| c.to_string()));
                    let msg = err_obj
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if code.is_some() || msg.is_some() {
                        return (code, msg, text.chars().take(600).collect());
                    }
                }
                if let Some(err_s) = err.as_str() {
                    return (
                        None,
                        Some(err_s.to_string()),
                        text.chars().take(600).collect(),
                    );
                }
            }
            if v.get("success") == Some(&Value::Bool(false)) {
                return (
                    Some("TOOL_SUCCESS_FALSE".into()),
                    Some(text.chars().take(600).collect()),
                    text.chars().take(600).collect(),
                );
            }
            return (None, None, text.chars().take(300).collect());
        }
        return (None, None, text.chars().take(600).collect());
    }

    (None, None, outcome.to_string().chars().take(600).collect())
}

fn diagnosis_hint(entry: &OpEntry, age_ms: i64) -> Option<&'static str> {
    if entry.status == "unfinished" {
        if age_ms > 30_000 {
            return Some(
                "Operation started but never produced operation_finished (older than 30s): server was killed/crashed mid-call or command is still hanging inside REAPER. Check bridge_get_logs processing queue and heartbeat age.",
            );
        }
        return Some(
            "Operation currently in-flight or recently started (no operation_finished event yet). Re-check shortly with bridge_get_operation_log.",
        );
    }
    if entry.status != "failed" {
        return None;
    }
    let msg = entry.error_message.as_deref().unwrap_or("");
    if entry.outcome_unknown || msg.contains("outcome unknown: true") {
        return Some(
            "Outcome unknown after timeout: mutation may already have executed in REAPER. NEVER blind-retry — read actual project state (track_read action=list / item_get_all / fx_get_chain / send_get_all) first.",
        );
    }
    let code = entry.error_code.as_deref().unwrap_or("");
    if code == "UNKNOWN_COMMAND" || msg.contains("UNKNOWN_COMMAND") {
        return Some(
            "UNKNOWN_COMMAND: target adapter does not implement this command natively (common in strict EEL2 mode with fallback=false). Enable Lua fallback, switch adapter to lua, or check reaper_setup.",
        );
    }
    if code.contains("INVALID_PARAMETER") || code == "BAD_REQUEST" || code == "BAD_JSON" {
        return Some(
            "Parameter validation error: fix arguments against the tool's inputSchema (check types, required fields and enum values) and test with dry_run where supported.",
        );
    }
    if code.contains("TIMEOUT")
        || msg.to_lowercase().contains("timeout")
        || code == "BRIDGE_TRANSPORT_ERROR"
    {
        return Some(
            "Bridge timeout: REAPER main thread may be blocked by a modal dialog, project/plugin load, or heavy render, OR bridges are not running. Inspect bridge_get_logs (heartbeat age and processing/inbox commands) and bridge_get_status.",
        );
    }
    Some(
        "Command failed: inspect error_code and error_message here, then check bridge health via bridge_get_logs and bridge_get_status.",
    )
}

fn read_journal_lines_across_segments(
    log_path: &Path,
    budget_bytes: u64,
) -> io::Result<Vec<String>> {
    let Some(dir) = log_path.parent() else {
        return read_tail_lines(log_path, budget_bytes);
    };
    let mut archives: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| crate::logging::is_journal_segment_name(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    archives.sort();
    let per_file_budget = (budget_bytes / 4).max(256 * 1024);
    let mut chosen = Vec::new();
    let mut total = 0u64;
    for p in archives.into_iter().rev() {
        let sz = fs::metadata(&p)
            .map(|m| m.len().min(per_file_budget))
            .unwrap_or(0);
        if total + sz > budget_bytes && !chosen.is_empty() {
            break;
        }
        total += sz;
        chosen.push(p);
        if chosen.len() >= 8 {
            break;
        }
    }
    chosen.reverse();
    let mut out = Vec::new();
    for p in chosen {
        out.extend(read_tail_lines(&p, per_file_budget)?);
    }
    out.extend(read_tail_lines(log_path, budget_bytes)?);
    Ok(out)
}

pub fn query_operation_log(log_path: &Path, query: &OperationLogQuery) -> Value {
    let lines = match read_journal_lines_across_segments(log_path, MAX_JOURNAL_TAIL_BYTES) {
        Ok(l) => l,
        Err(e) => {
            return json!({
                "ok": false,
                "error": format!("Could not read operation log {}: {e}", log_path.display()),
                "log_path": log_path.to_string_lossy(),
            });
        }
    };

    let mut entries: Vec<OpEntry> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    let mut server_events: Vec<Value> = Vec::new();
    let mut skipped_bad_lines = 0usize;

    for line in &lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            skipped_bad_lines += 1;
            continue;
        };
        match v.get("event").and_then(Value::as_str) {
            Some("operation_started") => {
                let Some(id) = v.get("operation_id").and_then(Value::as_str) else {
                    continue;
                };
                let id_str = id.to_string();
                let entry = OpEntry {
                    operation_id: id_str.clone(),
                    tool: v
                        .get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    operation_kind: v
                        .get("operation_kind")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string(),
                    mcp_request_id: v.get("mcp_request_id").cloned().unwrap_or(Value::Null),
                    process_id: v.get("process_id").and_then(Value::as_i64),
                    server_version: v
                        .get("server_version")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    started_unix_ms: v.get("unix_time_ms").and_then(Value::as_i64).unwrap_or(0),
                    started_at: v
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    finished_unix_ms: None,
                    duration_ms: None,
                    status: "unfinished",
                    success: None,
                    error_code: None,
                    error_message: None,
                    result_excerpt: None,
                    outcome_unknown: false,
                    result_truncated: false,
                    arguments: v.get("arguments").cloned(),
                    raw_result: None,
                };
                let idx = entries.len();
                entries.push(entry);
                index_by_id.insert(id_str, idx);
            }
            Some("operation_finished") => {
                let id = v.get("operation_id").and_then(Value::as_str).unwrap_or("");
                let success = v.get("success").and_then(Value::as_bool).unwrap_or(false);
                let raw_res = v.get("result").cloned();
                let (code, msg, excerpt) = if let Some(r) = &raw_res {
                    extract_payload_from_outcome(r)
                } else {
                    let ex = v
                        .get("result_excerpt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    (None, None, ex)
                };
                let serialized_outcome =
                    raw_res.as_ref().map(|r| r.to_string()).unwrap_or_else(|| {
                        v.get("result_excerpt")
                            .cloned()
                            .unwrap_or(Value::Null)
                            .to_string()
                    });
                let outcome_unknown = serialized_outcome.contains("outcome unknown: true")
                    || serialized_outcome.contains("outcome_unknown\\\":true");

                if let Some(&idx) = index_by_id.get(id) {
                    let e = &mut entries[idx];
                    e.finished_unix_ms = v.get("unix_time_ms").and_then(Value::as_i64);
                    e.duration_ms = v.get("duration_ms").and_then(Value::as_f64);
                    e.success = Some(success);
                    e.status = if success { "succeeded" } else { "failed" };
                    e.error_code = code;
                    e.error_message = msg;
                    e.result_excerpt = Some(excerpt);
                    e.outcome_unknown = outcome_unknown;
                    e.result_truncated = v
                        .get("result_truncated")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    e.raw_result = raw_res;
                } else {
                    // Start event fell outside the tail window — synthesize entry from finish record.
                    let idx = entries.len();
                    entries.push(OpEntry {
                        operation_id: id.to_string(),
                        tool: v
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        operation_kind: "unknown".into(),
                        mcp_request_id: v.get("mcp_request_id").cloned().unwrap_or(Value::Null),
                        process_id: v.get("process_id").and_then(Value::as_i64),
                        server_version: v
                            .get("server_version")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        started_unix_ms: v
                            .get("started_unix_ms")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        started_at: v
                            .get("started_at")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        finished_unix_ms: v.get("unix_time_ms").and_then(Value::as_i64),
                        duration_ms: v.get("duration_ms").and_then(Value::as_f64),
                        status: if success { "succeeded" } else { "failed" },
                        success: Some(success),
                        error_code: code,
                        error_message: msg,
                        result_excerpt: Some(excerpt),
                        outcome_unknown,
                        result_truncated: v
                            .get("result_truncated")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        arguments: None,
                        raw_result: raw_res,
                    });
                    index_by_id.insert(id.to_string(), idx);
                }
            }
            _ => {
                // server_event entries (server_started, etc.) or future event kinds
                if v.get("event").is_some() {
                    if server_events.len() >= 200 {
                        server_events.remove(0);
                    }
                    server_events.push(json!({
                        "event": v.get("event"),
                        "timestamp": v.get("timestamp"),
                        "unix_time_ms": v.get("unix_time_ms"),
                        "process_id": v.get("process_id"),
                        "details": v.get("details"),
                    }));
                }
            }
        }
    }

    let now_ms = unix_now_ms();
    let mut succ = 0usize;
    let mut fail = 0usize;
    let mut unfin = 0usize;
    let mut stuck_unfin = 0usize;
    for e in &entries {
        match e.status {
            "succeeded" => succ += 1,
            "failed" => fail += 1,
            _ => {
                unfin += 1;
                if now_ms.saturating_sub(e.started_unix_ms) > 30_000 {
                    stuck_unfin += 1;
                }
            }
        }
    }

    let mut filtered: Vec<&OpEntry> = entries
        .iter()
        .filter(|e| {
            if query.only_errors && e.status == "succeeded" {
                return false;
            }
            if let Some(ref tf) = query.tool_filter
                && !e.tool.contains(tf.as_str())
            {
                return false;
            }
            if let Some(ref okind) = query.operation_kind
                && e.operation_kind != okind.as_str()
            {
                return false;
            }
            if let Some(since) = query.since_unix_ms
                && e.started_unix_ms < since
            {
                return false;
            }
            true
        })
        .collect();

    filtered.sort_by_key(|a| std::cmp::Reverse(a.started_unix_ms));
    let matched = filtered.len();
    let limit = query.limit.clamp(1, 500);
    let sliced: Vec<&OpEntry> = filtered
        .into_iter()
        .skip(query.offset)
        .take(limit)
        .collect();

    let items: Vec<Value> = sliced
        .into_iter()
        .map(|e| {
            let age_ms = if e.status == "unfinished" {
                now_ms.saturating_sub(e.started_unix_ms)
            } else {
                0
            };
            let args_preview = e
                .arguments
                .as_ref()
                .map(|a| a.to_string().chars().take(400).collect::<String>());
            let mut obj = json!({
                "operation_id": e.operation_id,
                "tool": e.tool,
                "operation_kind": e.operation_kind,
                "status": e.status,
                "success": e.success,
                "mcp_request_id": e.mcp_request_id,
                "process_id": e.process_id,
                "server_version": e.server_version,
                "started_at": e.started_at,
                "started_unix_ms": e.started_unix_ms,
                "duration_ms": e.duration_ms,
                "unfinished_age_ms": if e.status == "unfinished" { json!(age_ms) } else { Value::Null },
                "outcome_unknown": e.outcome_unknown,
                "error_code": e.error_code,
                "error_message": e.error_message,
                "arguments_preview": if e.status != "succeeded" { args_preview.map(Value::String).unwrap_or(Value::Null) } else { Value::Null },
                "diagnosis_hint": diagnosis_hint(e, age_ms),
            });
            if query.include_arguments {
                obj["arguments"] = e.arguments.clone().unwrap_or(Value::Null);
            }
            if query.include_results {
                obj["result"] = e.raw_result.clone().unwrap_or(Value::Null);
                obj["result_truncated"] = Value::Bool(e.result_truncated);
            } else if e.status == "succeeded" {
                obj["result_summary"] = e.result_excerpt.clone().map(Value::String).unwrap_or(Value::Null);
            }
            obj
        })
        .collect();

    if let Some(dir) = log_path.parent()
        && let Ok(l_lines) = read_tail_lines(&dir.join("server_lifecycle.jsonl"), 512 * 1024)
    {
        for line in l_lines {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("event").is_some()
            {
                if server_events.len() >= 200 {
                    server_events.remove(0);
                }
                server_events.push(json!({
                    "event": v.get("event"),
                    "timestamp": v.get("timestamp"),
                    "unix_time_ms": v.get("unix_time_ms"),
                    "process_id": v.get("process_id"),
                    "details": v.get("details"),
                }));
            }
        }
    }
    server_events.sort_by_key(|v| v.get("unix_time_ms").and_then(Value::as_i64).unwrap_or(0));

    let recent_server_events: Vec<Value> = server_events
        .into_iter()
        .rev()
        .take(10)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    json!({
        "ok": true,
        "log_path": log_path.to_string_lossy(),
        "window_stats": {
            "parsed_lines": lines.len(),
            "skipped_bad_lines": skipped_bad_lines,
            "operations_in_tail": entries.len(),
            "succeeded": succ,
            "failed": fail,
            "unfinished": unfin,
            "unfinished_over_30s": stuck_unfin,
        },
        "matched": matched,
        "returned": items.len(),
        "offset": query.offset,
        "limit": limit,
        "order": "newest_first",
        "note": "Entries are newest-first. The currently executing bridge_get_operation_log call itself appears as 'unfinished' until its response is written. outcome_unknown=true means a mutation may already have executed in REAPER (never blind-retry); outcome_unknown=false on a bridge timeout means the bridge did not confirm starting it, but still verify state before retrying mutations.",
        "filters": {
            "only_errors": query.only_errors,
            "tool_filter": query.tool_filter,
            "operation_kind": query.operation_kind,
            "since_unix_ms": query.since_unix_ms,
        },
        "recent_server_events": recent_server_events,
        "operations": items,
    })
}

fn read_request_brief(path: &Path) -> (Option<String>, Option<String>, Option<bool>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (None, None, None);
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return (None, None, None);
    };
    let cmd = v.get("command").and_then(Value::as_str).map(str::to_string);
    let dry = v.get("dry_run").and_then(Value::as_bool);
    let mut args_str = v
        .get("args")
        .map(|a| a.to_string())
        .unwrap_or_else(|| "{}".into());
    if args_str.len() > 400 {
        let mut end = 400;
        while !args_str.is_char_boundary(end) {
            end -= 1;
        }
        args_str.truncate(end);
    }
    (cmd, Some(args_str), dry)
}

fn inspect_bridge_root(
    label: &str,
    root: &Path,
    tail_lines: usize,
    only_error_lines: bool,
) -> Value {
    let hb_path = root.join("heartbeat.json");
    let hb_raw = fs::read_to_string(&hb_path).ok();
    let hb_val: Option<Value> = hb_raw
        .as_ref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let now_ms = unix_now_u64();
    let hb_age = hb_val
        .as_ref()
        .and_then(|v| v.get("alive_at_unix_ms").and_then(Value::as_u64))
        .map(|t| now_ms.saturating_sub(t));

    let lock_owner = fs::read_to_string(root.join("bridge.lock"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("owner").and_then(Value::as_str).map(str::to_string));

    let mut inbox_pending = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("inbox")) {
        for entry in entries.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let done_marker = PathBuf::from(format!("{}.done", p.display()));
            if done_marker.exists() {
                continue;
            }
            if inbox_pending.len() < 20 {
                let (command, args_preview, _) = read_request_brief(&p);
                inbox_pending.push(json!({
                    "file": p.file_name().map(|s| s.to_string_lossy().into_owned()),
                    "age_ms": file_age_ms(&p),
                    "command": command,
                    "args_preview": args_preview,
                }));
            }
        }
    }

    let mut processing = Vec::new();
    if label == "lua"
        && let Ok(entries) = fs::read_dir(root.join("processing"))
    {
        for entry in entries.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if processing.len() < 20 {
                let (command, args_preview, dry) = read_request_brief(&p);
                let age = file_age_ms(&p);
                processing.push(json!({
                    "file": p.file_name().map(|s| s.to_string_lossy().into_owned()),
                    "age_ms": age,
                    "command": command,
                    "args_preview": args_preview,
                    "dry_run": dry,
                }));
            }
        }
    }

    let outbox_unread = fs::read_dir(root.join("outbox"))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
                .count()
        })
        .unwrap_or(0);

    // Log file tail (Lua writes bridge.log; EEL2 has none — report explicitly)
    let log_path = root.join("bridge.log");
    let log_json = if log_path.exists() {
        match read_tail_lines(&log_path, MAX_TEXT_LOG_TAIL_BYTES) {
            Ok(lines) => {
                let filtered: Vec<&String> = if only_error_lines {
                    lines
                        .iter()
                        .filter(|l| {
                            let low = l.to_lowercase();
                            ["error", "fail", "exception", "panic", "timeout"]
                                .iter()
                                .any(|kw| low.contains(kw))
                        })
                        .collect()
                } else {
                    lines.iter().collect()
                };
                let total_matching = filtered.len();
                let selected: Vec<&String> = filtered
                    .into_iter()
                    .rev()
                    .take(tail_lines)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                json!({
                    "path": log_path.to_string_lossy(),
                    "exists": true,
                    "only_error_lines": only_error_lines,
                    "matching_lines_in_tail": total_matching,
                    "returned_lines": selected.len(),
                    "lines": selected,
                })
            }
            Err(e) => {
                json!({"path": log_path.to_string_lossy(), "exists": true, "read_error": e.to_string()})
            }
        }
    } else {
        json!({
            "path": log_path.to_string_lossy(),
            "exists": false,
            "note": "No text bridge.log for this bridge (normal for EEL2 bridge; inspect operation journal, heartbeat, and queue fields).",
        })
    };

    let hb_alive = hb_age.map(|age| age <= STALE_HEARTBEAT_MS).unwrap_or(false);
    let processing_oldest_ms = processing
        .iter()
        .filter_map(|v| v.get("age_ms").and_then(Value::as_u64))
        .max();
    let suspected_block = if !processing.is_empty() && hb_age.map(|a| a > 4_000).unwrap_or(true) {
        Some(
            "processing/ has command(s) and heartbeat is stale/slow: bridge is likely executing or stuck on these commands (often a modal dialog in REAPER or heavy operation). Inspect command names above.",
        )
    } else {
        None
    };

    json!({
        "bridge": label,
        "root": root.to_string_lossy(),
        "heartbeat": {
            "present": hb_val.is_some(),
            "alive": hb_alive,
            "age_ms": hb_age,
            "project_name": hb_val.as_ref().and_then(|v| v.get("project_name")).cloned(),
            "track_count": hb_val.as_ref().and_then(|v| v.get("track_count")).cloned(),
            "item_count": hb_val.as_ref().and_then(|v| v.get("item_count")).cloned(),
        },
        "lock_owner": lock_owner,
        "queue": {
            "inbox_pending_count": inbox_pending.len(),
            "inbox_pending": inbox_pending,
            "processing_count": processing.len(),
            "processing_commands": processing,
            "outbox_unread_files": outbox_unread,
            "oldest_processing_age_ms": processing_oldest_ms,
            "suspected_blocker_hint": suspected_block,
        },
        "bridge_log": log_json,
    })
}

pub fn read_bridge_diagnostics(
    bridge_root: &Path,
    source: &str,
    tail_lines: usize,
    only_error_lines: bool,
) -> Value {
    let tail = tail_lines.clamp(1, 1000);
    let eel_root = bridge_root.join("adapters").join("eel2");
    let mut bridges = Vec::new();
    match source {
        "lua" => bridges.push(inspect_bridge_root(
            "lua",
            bridge_root,
            tail,
            only_error_lines,
        )),
        "eel2" => bridges.push(inspect_bridge_root(
            "eel2",
            &eel_root,
            tail,
            only_error_lines,
        )),
        _ => {
            bridges.push(inspect_bridge_root(
                "lua",
                bridge_root,
                tail,
                only_error_lines,
            ));
            bridges.push(inspect_bridge_root(
                "eel2",
                &eel_root,
                tail,
                only_error_lines,
            ));
        }
    }

    let last_setup_path = bridge_root.join("logs").join("last_setup_report.json");
    let last_setup = fs::read_to_string(&last_setup_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());

    json!({
        "ok": true,
        "note": "Read directly from local bridge files: works even when REAPER or bridges are unresponsive. Timed-out responses left in outbox are normal and harmless.",
        "bridge_root": bridge_root.to_string_lossy(),
        "source": source,
        "bridges": bridges,
        "last_auto_setup_report": last_setup,
        "last_auto_setup_report_path": last_setup_path.to_string_lossy(),
    })
}

/// Convenience default path helper for callers.
pub fn default_operation_log_path() -> PathBuf {
    BridgeClient::new()
        .root()
        .join("logs")
        .join("operations.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn bounded_tail_drops_partial_first_line() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("tail.txt");
        let lines: Vec<String> = (0..100)
            .map(|i| format!("line-{i:04}-{}", "x".repeat(20)))
            .collect();
        fs::write(&p, lines.join("\n") + "\n").unwrap();
        let tail = read_tail_lines(&p, 300).unwrap();
        assert!(tail.len() >= 5);
        assert!(
            tail.iter().all(|l| l.starts_with("line-")),
            "no partial line retained: {:?}",
            tail.first()
        );
    }

    #[test]
    fn operation_log_pairs_start_finish_and_surfaces_errors_and_unfinished() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("operations.jsonl");
        let lines = [
            r#"{"event":"operation_started","operation_id":"ok-1","tool":"track_get_all","operation_kind":"read_only","unix_time_ms":1000,"timestamp":"t1","arguments":{"a":1}}"#,
            r#"{"event":"operation_finished","operation_id":"ok-1","tool":"track_get_all","success":true,"duration_ms":5.0,"unix_time_ms":1005,"result":{"content":[{"type":"text","text":"{\"success\":true,\"data\":{}}"}]}}"#,
            r#"{"event":"operation_started","operation_id":"bad-1","tool":"track_set_volume","operation_kind":"mutation","unix_time_ms":2000,"arguments":{"track_index":99}}"#,
            r#"{"event":"operation_finished","operation_id":"bad-1","tool":"track_set_volume","success":false,"duration_ms":10.0,"unix_time_ms":2010,"result":{"content":[{"type":"text","text":"{\"success\":false,\"error\":{\"code\":\"INVALID_PARAMETER\",\"message\":\"Track not found\"}}"}]}}"#,
            r#"{"event":"operation_started","operation_id":"to-1","tool":"item_move","operation_kind":"mutation","unix_time_ms":3000,"arguments":{"item_index":0}}"#,
            r#"{"event":"operation_finished","operation_id":"to-1","tool":"item_move","success":false,"duration_ms":20000.0,"unix_time_ms":23000,"result":{"content":[{"type":"text","text":"{\"success\":false,\"error\":{\"code\":\"BRIDGE_TRANSPORT_ERROR\",\"message\":\"timed out; outcome unknown: true\"}}"}]}}"#,
            r#"{"event":"operation_started","operation_id":"hang-1","tool":"render_project","operation_kind":"mutation","unix_time_ms":10,"arguments":{"output_path":"x"}}"#,
            r#"{"event":"server_started","timestamp":"t0","unix_time_ms":500,"details":{"pid":1}}"#,
            "not a json line",
        ];
        fs::write(&path, lines.join("\n") + "\n").unwrap();

        let all = query_operation_log(&path, &OperationLogQuery::default());
        assert_eq!(all["ok"], true);
        assert_eq!(all["window_stats"]["operations_in_tail"], 4);
        assert_eq!(all["window_stats"]["succeeded"], 1);
        assert_eq!(all["window_stats"]["failed"], 2);
        assert_eq!(all["window_stats"]["unfinished"], 1);
        assert_eq!(all["window_stats"]["unfinished_over_30s"], 1);
        assert_eq!(all["window_stats"]["skipped_bad_lines"], 1);
        // newest first
        assert_eq!(all["operations"][0]["tool"], "item_move");
        let render_op = all["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["operation_id"] == "hang-1")
            .unwrap();
        assert_eq!(render_op["status"], "unfinished");

        let errs = query_operation_log(
            &path,
            &OperationLogQuery {
                only_errors: true,
                limit: 20,
                ..Default::default()
            },
        );
        assert_eq!(errs["matched"], 3);
        let arr = errs["operations"].as_array().unwrap();
        let invalid = arr.iter().find(|e| e["operation_id"] == "bad-1").unwrap();
        assert_eq!(invalid["error_code"], "INVALID_PARAMETER");
        assert_eq!(invalid["error_message"], "Track not found");
        assert!(
            invalid["diagnosis_hint"]
                .as_str()
                .unwrap()
                .contains("inputSchema")
        );
        let tout = arr.iter().find(|e| e["operation_id"] == "to-1").unwrap();
        assert_eq!(tout["outcome_unknown"], true);
        assert!(
            tout["diagnosis_hint"]
                .as_str()
                .unwrap()
                .contains("NEVER blind-retry")
        );

        let filtered = query_operation_log(
            &path,
            &OperationLogQuery {
                only_errors: true,
                tool_filter: Some("track_".into()),
                ..Default::default()
            },
        );
        assert_eq!(filtered["matched"], 1);
        assert_eq!(filtered["operations"][0]["operation_id"], "bad-1");
    }

    #[test]
    fn bridge_diagnostics_reads_heartbeat_processing_and_log_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let lua_root = tmp.path().join("lua_root");
        let eel_root = lua_root.join("adapters").join("eel2");
        fs::create_dir_all(lua_root.join("inbox")).unwrap();
        fs::create_dir_all(lua_root.join("processing")).unwrap();
        fs::create_dir_all(lua_root.join("outbox")).unwrap();
        fs::create_dir_all(lua_root.join("logs")).unwrap();
        fs::create_dir_all(eel_root.join("inbox")).unwrap();

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        fs::write(
            lua_root.join("heartbeat.json"),
            format!(
                "{{\"alive_at_unix_ms\":{},\"project_name\":\"P\",\"track_count\":8}}",
                now
            ),
        )
        .unwrap();
        fs::write(lua_root.join("bridge.lock"), r#"{"owner":"test-owner"}"#).unwrap();
        // one queued without .done, one done -> done must be excluded
        fs::write(
            lua_root.join("inbox").join("a.json"),
            r#"{"command":"track_get_all","args":{}}"#,
        )
        .unwrap();
        fs::write(lua_root.join("inbox").join("a.json.done"), b"1").unwrap();
        fs::write(
            lua_root.join("inbox").join("b.json"),
            r#"{"command":"track_set_volume","args":{"volume_db":-6}}"#,
        )
        .unwrap();
        // processing stuck command
        fs::write(
            lua_root.join("processing").join("c.json"),
            r#"{"command":"render_project","dry_run":false,"args":{"output_path":"C:/x.wav"}}"#,
        )
        .unwrap();
        // bridge.log with mix of info and error lines
        let mut log_txt = String::new();
        for i in 0..40 {
            log_txt.push_str(&format!("[t] info line {i}\n"));
        }
        log_txt.push_str("[t] loop error: modal stuck\n");
        fs::write(lua_root.join("bridge.log"), log_txt).unwrap();

        fs::write(
            lua_root.join("logs").join("last_setup_report.json"),
            r#"{"ok":true,"lua_bridge_alive":true}"#,
        )
        .unwrap();

        let d = read_bridge_diagnostics(&lua_root, "lua", 10, false);
        assert_eq!(d["ok"], true);
        let b = &d["bridges"][0];
        assert_eq!(b["heartbeat"]["alive"], true);
        assert_eq!(b["lock_owner"], "test-owner");
        assert_eq!(b["queue"]["inbox_pending_count"], 1);
        assert_eq!(
            b["queue"]["inbox_pending"][0]["command"],
            "track_set_volume"
        );
        assert_eq!(b["queue"]["processing_count"], 1);
        assert_eq!(
            b["queue"]["processing_commands"][0]["command"],
            "render_project"
        );
        assert_eq!(b["bridge_log"]["returned_lines"], 10);
        assert_eq!(d["last_auto_setup_report"]["ok"], true);

        let err_only = read_bridge_diagnostics(&lua_root, "lua", 50, true);
        let lines = err_only["bridges"][0]["bridge_log"]["lines"]
            .as_array()
            .unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].as_str().unwrap().contains("loop error"));
        let _ = Duration::from_secs(1);
    }
}

#[cfg(test)]
mod wave6_logs_tests {
    use super::*;

    #[test]
    fn tail_boundary_keeps_complete_line_when_offset_exactly_after_newline() {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path().join("tail.log");
        fs::write(&p, b"aaa\nbbb\nccc\n").unwrap();
        // File length 12; offset 4 is start of "bbb\n", preceded by '\n' at 3.
        let lines = read_tail_lines(&p, 8).unwrap();
        assert_eq!(
            lines,
            vec!["bbb".to_string(), "ccc".to_string()],
            "{lines:?}"
        );
        let lines2 = read_tail_lines(&p, 7).unwrap();
        assert_eq!(lines2, vec!["ccc".to_string()], "{lines2:?}");
    }

    #[test]
    fn query_correlates_started_in_archive_with_finished_in_active_and_ignores_notes_file() {
        let temp = tempfile::tempdir().unwrap();
        let active = temp.path().join("operations.jsonl");
        let archive = temp.path().join("operations-0000000000001-0000.jsonl");
        let notes = temp.path().join("operations-notes.jsonl");
        fs::write(&archive, "{\"event\":\"operation_started\",\"operation_id\":\"op-1\",\"tool\":\"item_move\",\"operation_kind\":\"mutation\",\"unix_time_ms\":100}\n").unwrap();
        fs::write(&active, "{\"event\":\"operation_finished\",\"operation_id\":\"op-1\",\"success\":true,\"unix_time_ms\":150,\"result\":{\"success\":true}}\n").unwrap();
        fs::write(&notes, "{\"event\":\"operation_started\",\"operation_id\":\"op-bogus\",\"tool\":\"bogus\",\"unix_time_ms\":90}\n").unwrap();

        let q = OperationLogQuery {
            limit: 50,
            offset: 0,
            only_errors: false,
            tool_filter: None,
            operation_kind: None,
            include_arguments: false,
            include_results: false,
            since_unix_ms: None,
        };
        let out = query_operation_log(&active, &q);
        assert_eq!(out["ok"], true, "{out}");
        let ops = out["operations"].as_array().unwrap();
        assert_eq!(ops.len(), 1, "{out}");
        assert_eq!(ops[0]["operation_id"], "op-1", "{out}");
        assert_ne!(ops[0]["status"], "unfinished", "{out}");
    }
}
