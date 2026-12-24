//! Global REAPER Preferences (`config_*`) catalog and MCP error normalization helpers.

use serde_json::{Value, json};

pub const CONFIG_CATALOG_JSON: &str = include_str!("config_catalog.json");

pub const CONFIG_ERROR_CODES: [&str; 5] = [
    "CONFIRM_REQUIRED",
    "KEY_READ_ONLY",
    "INVALID_CONFIG_KEY",
    "BACKUP_NOT_FOUND",
    "INVALID_PARAMETER",
];

pub fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Hash of the exact canonical compact JSON catalog embedded in all three runtimes (Rust, Lua, EEL2).
pub fn catalog_hash() -> String {
    fnv1a64_hex(CONFIG_CATALOG_JSON.trim_end().as_bytes())
}

pub fn catalog_value() -> Value {
    serde_json::from_str(CONFIG_CATALOG_JSON.trim_end())
        .expect("embedded config catalog is valid JSON")
}

/// Normalize bridge error objects for config.* commands into stable MCP error codes.
/// Lua handlers return string errors like "CONFIRM_REQUIRED: ..." which the Lua bridge wraps as
/// COMMAND_FAILED; EEL2 handlers set error.code directly. Both end up with a clean code here.
pub fn normalize_config_error_object(error: &Value) -> Value {
    let raw_code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("COMMAND_FAILED");
    let raw_msg = error.get("message").and_then(Value::as_str).unwrap_or("");

    let mut code = raw_code.to_string();
    let mut message = raw_msg.to_string();

    if !CONFIG_ERROR_CODES.contains(&raw_code) {
        for candidate in CONFIG_ERROR_CODES {
            let prefix = format!("{candidate}:");
            if let Some(rest) = raw_msg.strip_prefix(&prefix) {
                code = candidate.to_string();
                message = rest.trim_start().to_string();
                break;
            }
        }
    } else {
        let prefix = format!("{code}:");
        if let Some(rest) = raw_msg.strip_prefix(&prefix) {
            message = rest.trim_start().to_string();
        }
    }

    if code == "COMMAND_FAILED" && raw_code == "COMMAND_FAILED" {
        // Keep COMMAND_FAILED for non-validation internal errors, unless it is an obvious parameter message.
        for marker in [
            "must be",
            "Unknown category",
            "invalid value",
            "invalid or unsafe",
            "too large",
        ] {
            if message.contains(marker) {
                code = "INVALID_PARAMETER".to_string();
                break;
            }
        }
    }

    let mut out = json!({
        "code": code,
        "message": message,
        "retryable": error.get("retryable").and_then(Value::as_bool).unwrap_or(false),
        "undo_supported": false,
        "restore_tool": "config_restore",
        "hint": "Global Preferences are not covered by project_undo. Use config_restore with backup_id (list them via config_backups) to revert applied config.set changes."
    });
    if let Some(details) = error.get("details") {
        out["details"] = details.clone();
    }
    if code == "CONFIRM_REQUIRED" {
        out["requires_confirm"] = Value::Bool(true);
        out["suggest_dry_run"] = Value::Bool(true);
        out["hint"] = Value::String(
            "Call the same tool with dry_run: true first to get the plan, show it to the user, then retry with confirm: true. Do not retry blindly.".to_string(),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};

    #[test]
    fn fnv1a_known_offset_and_catalog_hash_match_bridges() {
        assert_eq!(fnv1a64_hex(b""), "cbf29ce484222325");
        let h = catalog_hash();
        assert_eq!(h.len(), 16);
        let lua_src = include_str!("../bridge/stainless_reaper_mcp_bridge.lua");
        let eel_src = include_str!("../bridge/stainless_reaper_mcp_bridge.eel");
        assert!(
            lua_src.contains(&h),
            "Lua bridge must embed catalog hash {h}"
        );
        assert!(
            eel_src.contains(&h),
            "EEL2 bridge must embed catalog hash {h}"
        );
    }

    #[test]
    fn config_catalog_is_valid_deduplicated_and_complete() {
        let cat = catalog_value();
        assert_eq!(cat["version"], json!(1));
        assert_eq!(cat["max_entries_per_set"], json!(32));
        assert_eq!(cat["max_backups_kept"], json!(50));

        let expected_cats = [
            "audio_device",
            "buffer_performance",
            "cpu_threads",
            "midi_devices",
            "recording",
            "project_defaults",
            "media",
            "plugins",
            "render",
            "ui",
        ];
        let cats: BTreeSet<String> = cat["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(cats.len(), 10);
        for c in expected_cats {
            assert!(cats.contains(c), "missing category {c}");
        }

        let keys = cat["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 79);
        let mut seen = HashSet::new();
        let mut cat_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        let mut high_writable = 0;
        for e in keys {
            let k = e["key"].as_str().unwrap();
            assert!(seen.insert(k), "duplicate key {k}");
            *cat_counts
                .entry(e["category"].as_str().unwrap())
                .or_default() += 1;

            let risk = e["risk"].as_str().unwrap();
            assert!(matches!(risk, "low" | "medium" | "high"));
            let pmode = e["persist_mode"].as_i64().unwrap();
            assert!((0..=3).contains(&pmode));
            assert!(e["requires_restart"].is_boolean());
            assert!(e["requires_audio_reinit"].is_boolean());
            assert!(e["verified"].as_bool().unwrap());
            let writable = e["writable"].as_bool().unwrap();
            if writable {
                assert!(e["verified"].as_bool().unwrap());
            }
            if writable && risk == "high" {
                high_writable += 1;
            }
            let min = e["min"].as_f64();
            let max = e["max"].as_f64();
            if let (Some(lo), Some(hi)) = (min, max) {
                assert!(lo <= hi, "min > max for {k}");
            }
            if e["value_type"] == "enum" {
                assert!(e["enum_values"].as_array().is_some_and(|a| !a.is_empty()));
            }
            assert!(e["title"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(e["description"].as_str().is_some_and(|s| !s.is_empty()));
        }
        for c in expected_cats {
            assert!(
                cat_counts.get(c).copied().unwrap_or(0) > 0,
                "category {c} has no keys"
            );
        }
        assert!(
            high_writable >= 1,
            "need at least one writable high-risk key for tests"
        );

        let lua_src = include_str!("../bridge/stainless_reaper_mcp_bridge.lua");
        let eel_src = include_str!("../bridge/stainless_reaper_mcp_bridge.eel");
        for e in keys {
            let k = e["key"].as_str().unwrap();
            assert!(
                lua_src.contains(k) && eel_src.contains(k),
                "key {k} missing from bridges"
            );
        }
    }

    #[test]
    fn error_normalization_handles_lua_prefixes_and_eel_codes() {
        let e1 = json!({"code": "COMMAND_FAILED", "message": "CONFIRM_REQUIRED: review plan first", "retryable": false});
        let n1 = normalize_config_error_object(&e1);
        assert_eq!(n1["code"], "CONFIRM_REQUIRED");
        assert_eq!(n1["message"], "review plan first");
        assert_eq!(n1["requires_confirm"], true);
        assert_eq!(n1["suggest_dry_run"], true);
        assert_eq!(n1["undo_supported"], false);

        let e2 = json!({"code": "KEY_READ_ONLY", "message": "KEY_READ_ONLY: audio_device.info.mode is read-only"});
        let n2 = normalize_config_error_object(&e2);
        assert_eq!(n2["code"], "KEY_READ_ONLY");
        assert_eq!(n2["message"], "audio_device.info.mode is read-only");
        assert!(n2.get("requires_confirm").is_none());

        let e3 = json!({"code": "COMMAND_FAILED", "message": "Backup snapshot too large"});
        let n3 = normalize_config_error_object(&e3);
        assert_eq!(n3["code"], "INVALID_PARAMETER");

        let e4 = json!({"code": "BACKUP_NOT_FOUND", "message": "BACKUP_NOT_FOUND: missing"});
        let n4 = normalize_config_error_object(&e4);
        assert_eq!(n4["code"], "BACKUP_NOT_FOUND");
        assert_eq!(n4["message"], "missing");
    }
}
