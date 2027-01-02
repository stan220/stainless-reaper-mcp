use std::sync::Arc;

use rmcp::model::Tool;
use serde_json::{Value, json};
use stainless_reaper_mcp::server::ReaperUnifiedServer;
use stainless_reaper_mcp::surface::*;

fn make_tool(name: &str, desc: &str, props: Value, required: Value) -> Tool {
    let mut map = serde_json::Map::new();
    map.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    map.insert("type".into(), json!("object"));
    map.insert("title".into(), json!("FakeParams"));
    map.insert("properties".into(), props);
    if required != Value::Null {
        map.insert("required".into(), required);
    }
    let mut t = Tool::new(name.to_string(), desc.to_string(), Arc::new(map));
    t.annotations = None;
    t
}

#[test]
fn config_env_and_cli_parsing_and_validation() {
    let def = SurfaceConfig::default();
    assert_eq!(def.profiles, vec![ProfileName::All]);
    assert!(!def.read_only);
    assert_eq!(def.surface, ToolSurfaceMode::Compact);

    let c = parse_env_values(Some("core,midi"), Some("true"), Some("typed")).unwrap();
    assert_eq!(c.profiles, vec![ProfileName::Core, ProfileName::Midi]);
    assert!(c.read_only);
    assert_eq!(c.surface, ToolSurfaceMode::Typed);

    let c = parse_env_values(Some("all"), Some("1"), None).unwrap();
    assert!(c.read_only);
    let c = parse_env_values(None, Some("false"), Some("COMPACT")).unwrap();
    assert!(!c.read_only);
    assert_eq!(c.surface, ToolSurfaceMode::Compact);

    assert!(parse_env_values(Some("bogus"), None, None).is_err());
    assert!(parse_env_values(None, Some("maybe"), None).is_err());
    assert!(parse_env_values(None, None, Some("huge")).is_err());
    assert!(parse_env_values(Some(""), None, None).is_err());

    let mut cfg = SurfaceConfig::default();
    let rest = apply_cli_args(
        &mut cfg,
        &[
            "--profile".into(),
            "mix,analysis".into(),
            "--surface=typed".into(),
            "--read-only".into(),
            "extra".into(),
        ],
    )
    .unwrap();
    assert_eq!(rest, vec!["extra".to_string()]);
    assert_eq!(cfg.profiles, vec![ProfileName::Mix, ProfileName::Analysis]);
    assert!(cfg.read_only);
    assert_eq!(cfg.surface, ToolSurfaceMode::Typed);

    let mut cfg2 = SurfaceConfig::default();
    assert!(apply_cli_args(&mut cfg2, &["--profile".into()]).is_err());
    assert!(apply_cli_args(&mut cfg2, &["--surface=weird".into()]).is_err());
}

#[test]
fn enrich_sets_annotations_and_strips_schema_metadata_only() {
    let mut t = make_tool(
        "item_get_info",
        "Get one item. Read-only.",
        json!({"item_index": {"type": "integer", "description": "Global item index", "title": "Item Index"}, "title": {"type": "string", "title": "Title", "description": "Track title"}}),
        json!(["item_index"]),
    );
    enrich_tool(&mut t);
    let ann = t.annotations.as_ref().expect("annotations set");
    assert_eq!(ann.read_only_hint, Some(true));
    assert_eq!(ann.open_world_hint, Some(false));
    assert_eq!(t.input_schema.get("$schema"), None);
    assert_eq!(t.input_schema.get("title"), None);
    let prop = &t.input_schema["properties"]["item_index"];
    assert_eq!(prop["title"], Value::Null);
    assert_eq!(prop["description"], "Global item index");
    assert_eq!(t.input_schema["properties"]["title"]["type"], "string");
    assert_eq!(t.input_schema["properties"]["title"]["title"], Value::Null);

    let mut m = make_tool("item_move", "Move item", json!({}), Value::Null);
    enrich_tool(&mut m);
    assert_eq!(m.annotations.as_ref().unwrap().read_only_hint, Some(false));
    assert_eq!(m.annotations.as_ref().unwrap().destructive_hint, Some(true));
    assert_eq!(m.annotations.as_ref().unwrap().idempotent_hint, Some(false));
}

#[test]
fn read_only_flag_and_profiles_gate_tools_consistently() {
    let cfg = SurfaceConfig {
        profiles: vec![ProfileName::All],
        read_only: true,
        surface: ToolSurfaceMode::Typed,
    };
    assert!(domain_tool_allowed(&cfg, "item_get_info", true));
    assert!(!domain_tool_allowed(&cfg, "item_move", false));
    // Even if a tool lies about annotations, domain profile rules use supplied flag; test core profile:
    let core = SurfaceConfig {
        profiles: vec![ProfileName::Core],
        read_only: false,
        surface: ToolSurfaceMode::Typed,
    };
    assert!(domain_tool_allowed(&core, "project_get_info", true));
    assert!(domain_tool_allowed(&core, "track_write", false));
    assert!(!domain_tool_allowed(&core, "mastering_apply", false));

    let midi = SurfaceConfig {
        profiles: vec![ProfileName::Midi],
        read_only: false,
        surface: ToolSurfaceMode::Typed,
    };
    assert!(domain_tool_allowed(&midi, "midi_quantize", false));
    assert!(domain_tool_allowed(&midi, "item_get_all", true));
    assert!(!domain_tool_allowed(&midi, "mastering_apply", false));

    let mix = SurfaceConfig {
        profiles: vec![ProfileName::Mix],
        read_only: false,
        surface: ToolSurfaceMode::Typed,
    };
    assert!(domain_tool_allowed(&mix, "fx_set_param", false));
    assert!(domain_tool_allowed(&mix, "mastering_apply", false));
    assert!(!domain_tool_allowed(&mix, "midi_insert_note", false));

    let analysis = SurfaceConfig {
        profiles: vec![ProfileName::Analysis],
        read_only: false,
        surface: ToolSurfaceMode::Typed,
    };
    assert!(domain_tool_allowed(&analysis, "measure_dynamics", true));
    assert!(domain_tool_allowed(&analysis, "analyze_file", true));
    assert!(!domain_tool_allowed(&analysis, "track_write", false));

    // Meta tools never match a domain profile.
    for p in [ProfileName::All, ProfileName::Core, ProfileName::Midi] {
        assert!(!profile_matches(p, META_CALL, false));
    }
}

#[test]
fn visible_tools_compact_and_typed_shapes_and_read_only_filtering() {
    let domain = ReaperUnifiedServer::domain_catalog();
    let meta = ReaperUnifiedServer::meta_catalog();
    assert_eq!(
        domain.len(),
        269,
        "expected 269 domain tools, got {}",
        domain.len()
    );
    assert_eq!(meta.len(), 3);

    let typed_all = SurfaceConfig {
        profiles: vec![ProfileName::All],
        read_only: false,
        surface: ToolSurfaceMode::Typed,
    };
    let typed_list = visible_tools(&typed_all, &domain, &meta);
    assert_eq!(typed_list.len(), 269);

    let compact_all = SurfaceConfig::default();
    let compact_list = visible_tools(&compact_all, &domain, &meta);
    let names: Vec<&str> = compact_list.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        names.contains(&META_SEARCH)
            && names.contains(&META_DESCRIBE)
            && names.contains(&META_CALL)
    );
    assert!(
        names.contains(&"project_get_info")
            && names.contains(&"track_write")
            && names.contains(&"fx_set_param")
    );
    assert!(
        !names.contains(&"mastering_apply"),
        "mastering_apply should be discoverable via search, not listed"
    );

    let typed_bytes: usize = typed_list
        .iter()
        .map(|t| serde_json::to_vec(t).unwrap().len())
        .sum();
    let compact_bytes: usize = compact_list
        .iter()
        .map(|t| serde_json::to_vec(t).unwrap().len())
        .sum();
    assert!(
        compact_bytes * 5 < typed_bytes,
        "compact {compact_bytes} must be <20% of typed {typed_bytes}"
    );
    assert!(
        compact_bytes < 45_000,
        "compact list should be < 45 KB, got {compact_bytes}"
    );
    let compact_fsp = compact_list.iter().find(|t| t.name == "fx_set_param").unwrap();
    for prop in ["param", "value", "dry_run"] {
        assert!(
            compact_fsp.input_schema["properties"].get(prop).is_some(),
            "compact anchor fx_set_param keeps property {prop}"
        );
    }

    let ro_compact = SurfaceConfig {
        profiles: vec![ProfileName::All],
        read_only: true,
        surface: ToolSurfaceMode::Compact,
    };
    let ro_list = visible_tools(&ro_compact, &domain, &meta);
    for t in &ro_list {
        if !is_meta_tool(&t.name) {
            assert!(
                tool_is_read_only(t),
                "mutating tool {} leaked into read_only list",
                t.name
            );
        }
    }
    assert!(ro_list.iter().any(|t| t.name == META_CALL));

    // Annotations on real catalog must match read-only expectation for every tool.
    for t in &domain {
        assert!(t.annotations.is_some(), "{} missing annotations", t.name);
        let ro = tool_is_read_only(t);
        if t.name.starts_with("track_set_") || t.name.starts_with("send_set_") {
            panic!("retired tool {} still in domain catalog", t.name);
        }
        if t.name.starts_with("config_set") || t.name.starts_with("script_run") {
            assert!(!ro);
        }
    }
}

#[test]
fn search_finds_expected_tools_for_realistic_queries() {
    let domain = ReaperUnifiedServer::domain_catalog();
    let cases: &[(&str, &str)] = &[
        ("change track volume", "track_write"),
        ("list all tracks in project", "track_read"),
        ("play or stop transport", "transport_control"),
        ("quantize midi notes", "midi_quantize"),
        ("humanize drum midi", "midi_humanize"),
        ("add reverb plugin to track", "fx_add"),
        ("set eq band frequency", "fx_eq_set_band"),
        ("render project to wav", "render_project"),
        ("insert audio file media item", "item_insert_media"),
        ("create midi clip item", "item_create_midi"),
        ("measure loudness lufs true peak", "measure_loudness"),
        ("mastering chain limiter target", "mastering_apply"),
        ("sidechain compression routing", "fx_sidechain_setup"),
        ("global reaper audio buffer setting", "config_set"),
        ("find harmony chords in midi", "midi_analyze_harmony"),
        ("add marker or region", "marker_add"),
        ("call reascript api method", "reaper_api_call"),
        ("send volume and pan", "send_edit"),
        ("take pitch semitones", "item_take_edit"),
        ("get project notes", "project_read"),
    ];
    let mut hits_top5 = 0;
    for (query, expected) in cases {
        let results = search_tools(query, 5, &domain);
        let found: Vec<&str> = results.iter().filter_map(|v| v["name"].as_str()).collect();
        if found.contains(expected) {
            hits_top5 += 1;
        } else {
            eprintln!("MISS top5: '{query}' expected {expected}, got {found:?}");
        }
    }
    assert!(
        hits_top5 >= 18,
        "search recall@5 too low: {hits_top5}/{}",
        cases.len()
    );

    // Profile-filtered search input never returns tools outside the supplied slice.
    let filtered: Vec<Tool> = domain
        .iter()
        .filter(|t| tool_is_read_only(t))
        .cloned()
        .collect();
    for r in search_tools("track", 10, &filtered) {
        let name = r["name"].as_str().unwrap();
        let t = filtered.iter().find(|t| t.name == name).unwrap();
        assert!(tool_is_read_only(t));
    }
}

#[test]
fn parse_arguments_and_summaries() {
    assert_eq!(parse_arguments_object(None).unwrap().len(), 0);
    assert_eq!(
        parse_arguments_object(Some(&json!({"a": 1}))).unwrap()["a"],
        1
    );
    let s = Value::String(r#"{"x":2}"#.into());
    assert_eq!(parse_arguments_object(Some(&s)).unwrap()["x"], 2);
    assert!(parse_arguments_object(Some(&json!([1, 2]))).is_err());
    assert!(parse_arguments_object(Some(&Value::String("not json".into()))).is_err());

    let t = make_tool(
        "demo",
        "Demo desc",
        json!({"x": {"type": "integer"}}),
        json!(["x"]),
    );
    let sum = compact_tool_summary(&t);
    assert_eq!(sum["name"], "demo");
    assert_eq!(sum["description"], "Demo desc");
    assert_eq!(sum["required"], json!(["x"]));
}

#[test]
fn instructions_describe_surface_modes_and_read_only() {
    let c = SurfaceConfig::default();
    let s = build_instructions(&c);
    assert!(s.contains("reaper_tool_search") && s.contains("DESCRIBE_REQUIRED"));
    let ro = build_instructions(&SurfaceConfig {
        profiles: vec![ProfileName::Core],
        read_only: true,
        surface: ToolSurfaceMode::Typed,
    });
    assert!(ro.contains("READ-ONLY MODE IS ENFORCED") && ro.contains("TYPED"));
}

#[test]
fn cli_surface_args_diff_against_base() {
    let base = SurfaceConfig::default();
    assert!(cli_surface_args(&base, &base).is_empty());
    let cur = SurfaceConfig {
        profiles: vec![ProfileName::Core, ProfileName::Mix],
        read_only: true,
        surface: ToolSurfaceMode::Typed,
    };
    assert_eq!(
        cli_surface_args(&base, &cur),
        vec!["--profile", "core,mix", "--surface", "typed", "--read-only"]
    );
}

#[test]
fn no_tool_description_or_schema_contains_mojibake() {
    fn check_value(v: &serde_json::Value, path: &str, bad: &mut Vec<String>) {
        const MARKERS: [&str; 5] = ["вЂ", "Ñ", "РЎ", "â€", "Â"];
        match v {
            serde_json::Value::String(s) => {
                for m in MARKERS {
                    if s.contains(m) {
                        bad.push(format!("{path}: contains {m:?} in {s:.80}"));
                    }
                }
            }
            serde_json::Value::Array(arr) => {
                for (i, x) in arr.iter().enumerate() {
                    check_value(x, &format!("{path}[{i}]"), bad);
                }
            }
            serde_json::Value::Object(map) => {
                for (k, x) in map {
                    check_value(x, &format!("{path}.{k}"), bad);
                }
            }
            _ => {}
        }
    }

    let domain = ReaperUnifiedServer::domain_catalog();
    let meta = ReaperUnifiedServer::meta_catalog();
    let mut configs = vec![
        SurfaceConfig::default(),
        SurfaceConfig {
            profiles: vec![ProfileName::All],
            read_only: false,
            surface: ToolSurfaceMode::Typed,
        },
        SurfaceConfig {
            profiles: vec![ProfileName::All],
            read_only: true,
            surface: ToolSurfaceMode::Compact,
        },
    ];
    configs.push(SurfaceConfig {
        profiles: vec![ProfileName::Core],
        read_only: false,
        surface: ToolSurfaceMode::Compact,
    });

    for cfg in configs {
        let visible = visible_tools(&cfg, &domain, &meta);
        assert!(!visible.is_empty());
        let mut bad = Vec::new();
        for t in &visible {
            check_value(
                &serde_json::Value::String(t.description.clone().unwrap_or_default().into_owned()),
                &format!("{}.description", t.name),
                &mut bad,
            );
            check_value(
                &serde_json::to_value(&t.input_schema).unwrap(),
                &format!("{}.input_schema", t.name),
                &mut bad,
            );
        }
        assert!(bad.is_empty(), "mojibake found: {bad:#?}");
    }
}

#[test]
fn audio_detect_bpm_file_is_classified_read_only() {
    let domain = ReaperUnifiedServer::domain_catalog();
    let t = domain
        .iter()
        .find(|t| t.name == "audio_detect_bpm_file")
        .unwrap();
    assert!(
        stainless_reaper_mcp::surface::tool_is_read_only(t),
        "audio_detect_bpm_file should have readOnlyHint true"
    );
}
