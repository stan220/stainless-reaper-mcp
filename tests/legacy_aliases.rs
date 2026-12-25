use serde_json::Value;
use stainless_reaper_mcp::consolidated::{
    ItemTakeEditParams, ProjectReadParams, SelectionReadParams, SelectionWriteParams,
    SendEditParams, TrackReadParams, TrackWriteParams, TransportControlParams, plan_item_take_edit,
    plan_project_read, plan_selection_read, plan_selection_write, plan_send_edit, plan_track_read,
    plan_track_write, plan_transport_control,
};
use stainless_reaper_mcp::legacy_aliases::*;
use stainless_reaper_mcp::server::ReaperUnifiedServer;
use stainless_reaper_mcp::surface::{
    ProfileName, SurfaceConfig, ToolSurfaceMode, did_you_mean, search_tools,
};

fn plan_check(target: &str, args: Value) -> Result<(), String> {
    match target {
        "track_read" => plan_track_read(
            &serde_json::from_value::<TrackReadParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "track_write" => plan_track_write(
            &serde_json::from_value::<TrackWriteParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "project_read" => plan_project_read(
            &serde_json::from_value::<ProjectReadParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "selection_read" => plan_selection_read(
            &serde_json::from_value::<SelectionReadParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "selection_write" => plan_selection_write(
            &serde_json::from_value::<SelectionWriteParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "transport_control" => plan_transport_control(
            &serde_json::from_value::<TransportControlParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "item_take_edit" => plan_item_take_edit(
            &serde_json::from_value::<ItemTakeEditParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        "send_edit" => plan_send_edit(
            &serde_json::from_value::<SendEditParams>(args).map_err(|e| e.to_string())?,
        )
        .map(|_| ())
        .map_err(|e| e.message),
        other => Err(format!("unexpected target {other}")),
    }
}

#[test]
fn all_59_removed_1_4_0_tools_have_valid_aliases_and_planned_examples() {
    let domain = ReaperUnifiedServer::domain_catalog();
    let domain_names: Vec<&str> = domain.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(all_legacy_aliases().len(), 59);
    let mut seen_old = std::collections::HashSet::new();

    for a in all_legacy_aliases() {
        assert!(
            seen_old.insert(a.old_name),
            "duplicate alias {}",
            a.old_name
        );
        assert!(
            !domain_names.contains(&a.old_name),
            "alias {} collides with real tool",
            a.old_name
        );
        assert!(
            domain_names.contains(&a.new_name),
            "alias target {} missing",
            a.new_name
        );
        assert!(
            a.auto_execute,
            "expected auto-executable 1:1 alias for {}",
            a.old_name
        );
        assert_eq!(find_legacy_alias(a.old_name).unwrap().old_name, a.old_name);

        let caller_args: Value = serde_json::from_str(a.example_arguments).unwrap();
        let caller_map = caller_args.as_object().unwrap().clone();
        let translated = translate_alias_args(a, &caller_map);
        let translated_val = Value::Object(translated.clone());

        // Fixed args must be applied; forwarded fields present in example must be preserved.
        for (k, v) in a.fixed_args {
            assert_eq!(translated.get(*k).and_then(Value::as_str), Some(*v));
        }
        plan_check(a.new_name, translated_val).unwrap_or_else(|e| {
            panic!(
                "translated example for {} -> {} failed planner validation: {e}",
                a.old_name, a.new_name
            )
        });

        // fixed action must appear in target input_schema enum.
        let target_tool = domain.iter().find(|t| t.name == a.new_name).unwrap();
        if let Some(act) = translated.get("action").and_then(Value::as_str) {
            let prop = &target_tool.input_schema["properties"]["action"];
            let enum_schema = if let Some(r) = prop["$ref"].as_str() {
                let def_name = r.rsplit('/').next().unwrap();
                &target_tool.input_schema["$defs"][def_name]
            } else {
                prop
            };
            let variants: Vec<&str> = enum_schema["enum"]
                .as_array()
                .expect("action enum in schema")
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert!(
                variants.contains(&act),
                "{} action {} not in schema enum {variants:?}",
                a.old_name,
                act
            );
        }

        let am = argument_map_value(a);
        assert!(am.get("fixed_args").is_some() && am.get("forwarded_args").is_some());
        let details = replacement_details(a);
        for key in ["name", "fixed_args", "argument_map", "example_arguments"] {
            assert!(
                details.get(key).is_some(),
                "replacement_details missing {key}"
            );
        }
        assert_eq!(details["name"], a.new_name);
    }
}

#[test]
fn did_you_mean_suggests_closest_names() {
    let domain = ReaperUnifiedServer::domain_catalog();
    let names: Vec<&str> = domain.iter().map(|t| t.name.as_ref()).collect();
    let hints = did_you_mean("marker_ad", &names, 3);
    assert_eq!(
        hints.first().map(String::as_str),
        Some("marker_add"),
        "{hints:?}"
    );
    assert!(hints.len() <= 3);
    let hints2 = did_you_mean("fx_eq_set_ban", &names, 3);
    assert_eq!(
        hints2.first().map(String::as_str),
        Some("fx_eq_set_band"),
        "{hints2:?}"
    );
}

#[test]
fn every_typed_tool_name_ranks_first_for_exact_query() {
    let domain = ReaperUnifiedServer::domain_catalog();
    assert_eq!(domain.len(), 239);
    for t in &domain {
        let results = search_tools(&t.name, 5, &domain);
        assert!(!results.is_empty(), "no results for {}", t.name);
        assert_eq!(
            results[0]["name"].as_str(),
            Some(t.name.as_ref()),
            "exact name {} not rank 1: {results:?}",
            t.name
        );
        assert_eq!(
            results[0]["match_kind"].as_str(),
            Some("exact_name"),
            "missing match_kind for {}",
            t.name
        );
    }
    // Normalized dash/underscore lookup ranks #1 below literal exact.
    let dash = search_tools("send-edit", 5, &domain);
    assert_eq!(dash[0]["name"].as_str(), Some("send_edit"));
}

#[test]
fn legacy_aliases_are_filtered_in_read_only_profile() {
    // Pure profile filtering of target applies regardless of alias entry point.
    let cfg = SurfaceConfig {
        profiles: vec![ProfileName::All],
        read_only: true,
        surface: ToolSurfaceMode::Compact,
    };
    assert!(stainless_reaper_mcp::surface::domain_tool_allowed(
        &cfg,
        "track_read",
        true
    ));
    assert!(!stainless_reaper_mcp::surface::domain_tool_allowed(
        &cfg,
        "track_write",
        false
    ));
}
