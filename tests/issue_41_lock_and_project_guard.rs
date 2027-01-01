use std::{cell::RefCell, fs, path::Path, rc::Rc};

use mlua::{Function, Lua};
use serde_json::{Value, json};
use stainless_reaper_mcp::bridge::protocol::BridgeRequest;

const SCRIPT: &str = include_str!("../bridge/stainless_reaper_mcp_bridge.lua");

fn test_lua(root: &Path, project_file: &str) -> Lua {
    let lua = unsafe {
        Lua::unsafe_new_with(
            mlua::StdLib::ALL_SAFE | mlua::StdLib::DEBUG,
            mlua::LuaOptions::default(),
        )
    };
    let api = lua.create_table().unwrap();
    let clock = Rc::new(RefCell::new(10_000.0_f64));
    let clock_c = Rc::clone(&clock);
    api.set(
        "time_precise",
        lua.create_function(move |_, ()| {
            let mut now = clock_c.borrow_mut();
            *now += 0.05;
            Ok(*now)
        })
        .unwrap(),
    )
    .unwrap();
    let clk = clock.clone();
    lua.globals()
        .set(
            "__advance_clock",
            lua.create_function(move |_, secs: f64| {
                *clk.borrow_mut() += secs;
                Ok(())
            })
            .unwrap(),
        )
        .unwrap();
    lua.globals()
        .set("__project_file", project_file.to_string())
        .unwrap();
    lua.globals().set("__bpm_writes", 0_i64).unwrap();

    api.set(
        "RecursiveCreateDirectory",
        lua.create_function(|_, p: String| {
            Ok(if fs::create_dir_all(&p).is_ok() {
                1_i32
            } else {
                0_i32
            })
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "EnumerateFiles",
        lua.create_function(
            |_, (dir, idx): (String, i32)| -> mlua::Result<Option<String>> {
                if idx < 0 {
                    return Ok(None);
                }
                let mut names: Vec<String> = match fs::read_dir(&dir) {
                    Ok(rd) => rd
                        .filter_map(|e| e.ok())
                        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                        .filter_map(|e| e.file_name().into_string().ok())
                        .collect(),
                    Err(_) => return Ok(None),
                };
                names.sort();
                Ok(names.get(idx as usize).cloned())
            },
        )
        .unwrap(),
    )
    .unwrap();
    api.set(
        "EnumerateSubdirectories",
        lua.create_function(|_, (_d, _i): (String, i32)| Ok(None::<String>))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetResourcePath",
        lua.create_function(|_, ()| Ok("C:/res".to_string()))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetProjectName",
        lua.create_function(|_, _p: i32| Ok("song.rpp".to_string()))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetProjectPath",
        lua.create_function(|_, _b: String| Ok("D:/music".to_string()))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetOS",
        lua.create_function(|_, ()| Ok("Win64".to_string()))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "EnumProjects",
        lua.create_function(|lua, (idx, _buf): (i32, String)| {
            let pf: String = lua.globals().get("__project_file")?;
            Ok((if idx == -1 { 0 } else { idx }, pf))
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "GetSetProjectInfo",
        lua.create_function(|_, (_p, _k, _v, _s): (i32, String, f64, bool)| Ok(48_000.0))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetProjectTimeSignature2",
        lua.create_function(|_, _p: i32| Ok((120.0, 4_i32)))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "CountTracks",
        lua.create_function(|_, _p: i32| Ok(1_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "CountMediaItems",
        lua.create_function(|_, _p: i32| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "CountProjectMarkers",
        lua.create_function(|_, _p: i32| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetProjectLength",
        lua.create_function(|_, _p: i32| Ok(10.0)).unwrap(),
    )
    .unwrap();
    api.set(
        "CountSelectedTracks",
        lua.create_function(|_, _p: i32| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "CountSelectedMediaItems",
        lua.create_function(|_, _p: i32| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetSet_LoopTimeRange",
        lua.create_function(|_, (_s, _l, _a, _b, _au): (bool, bool, f64, f64, bool)| {
            Ok((0.0, 0.0))
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "GetPlayState",
        lua.create_function(|_, ()| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetCursorPosition",
        lua.create_function(|_, ()| Ok(0.0)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetPlayPosition",
        lua.create_function(|_, ()| Ok(0.0)).unwrap(),
    )
    .unwrap();
    api.set(
        "Master_GetPlayRate",
        lua.create_function(|_, _p: i32| Ok(1.0)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetSetRepeat",
        lua.create_function(|_, _s: i32| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetTrack",
        lua.create_function(|_, (_p, index): (i32, i64)| Ok((index == 0).then_some(101_i64)))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetSelectedTrack",
        lua.create_function(|_, _i: i32| Ok(None::<i64>)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetTrackName",
        lua.create_function(|_, _t: i64| Ok((true, "Drums".to_string())))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetMediaTrackInfo_Value",
        lua.create_function(|_, (_t, key): (i64, String)| {
            Ok(match key.as_str() {
                "D_VOL" => 1.0,
                "D_PAN" => 0.0,
                "I_CUSTOMCOLOR" => 0.0,
                "B_MUTE" => 0.0,
                "I_SOLO" => 0.0,
                "I_RECARM" => 0.0,
                "I_NCHAN" => 2.0,
                "I_FOLDERDEPTH" => 0.0,
                "I_RECINPUT" => 0.0,
                "I_FXEN" => 1.0,
                "B_PHASE" => 0.0,
                "I_FREEZECOUNT" => 0.0,
                "I_RECMON" => 0.0,
                "B_MAINSEND" => 1.0,
                "IP_TRACKNUMBER" => 1.0,
                _ => 0.0,
            })
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "IsTrackSelected",
        lua.create_function(|_, _t: i64| Ok(false)).unwrap(),
    )
    .unwrap();
    api.set(
        "TrackFX_GetCount",
        lua.create_function(|_, _t: i64| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "CountTrackMediaItems",
        lua.create_function(|_, _t: i64| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "GetTrackNumSends",
        lua.create_function(|_, (_t, _c): (i64, i32)| Ok(0_i32))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "GetTrackAutomationMode",
        lua.create_function(|_, _t: i64| Ok(0_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "SetCurrentBPM",
        lua.create_function(|lua, (_p, _bpm, _u): (i32, f64, bool)| {
            let n: i64 = lua.globals().get("__bpm_writes").unwrap_or(0);
            lua.globals().set("__bpm_writes", n + 1)?;
            Ok(())
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "GetProjectStateChangeCount",
        lua.create_function(|_, _p: i32| Ok(1_i32)).unwrap(),
    )
    .unwrap();
    api.set(
        "defer",
        lua.create_function(|lua, cb: Function| lua.globals().set("__deferred", cb))
            .unwrap(),
    )
    .unwrap();
    api.set(
        "atexit",
        lua.create_function(|_, _cb: Function| Ok(())).unwrap(),
    )
    .unwrap();
    lua.globals().set("reaper", api).unwrap();

    let os = lua.globals().get::<mlua::Table>("os").unwrap();
    let root_s = root.to_string_lossy().into_owned();
    os.set(
        "getenv",
        lua.create_function(move |_, name: String| {
            Ok((name == "REAPER_UNIFIED_BRIDGE_DIR").then(|| root_s.clone()))
        })
        .unwrap(),
    )
    .unwrap();

    lua.load(SCRIPT)
        .set_name("@stainless_reaper_mcp_bridge.lua")
        .exec()
        .unwrap();
    lua
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn tick(lua: &Lua) {
    let g = lua.globals();
    let deferred: Option<Function> = g.get("__deferred").unwrap();
    let f = deferred.expect("bridge loop should have scheduled a defer callback");
    g.set("__deferred", mlua::Value::Nil).unwrap();
    f.call::<()>(()).unwrap();
}

fn has_deferred(lua: &Lua) -> bool {
    lua.globals()
        .get::<mlua::Value>("__deferred")
        .unwrap()
        .is_function()
}

fn send_raw(lua: &Lua, root: &Path, command: &str, args: Value, extra: Value) -> Value {
    let req = BridgeRequest::new(command, args);
    let id = req.id;
    let mut v = serde_json::to_value(&req).unwrap();
    if let (Some(obj), Value::Object(ex)) = (v.as_object_mut(), extra) {
        for (k, val) in ex {
            obj.insert(k, val);
        }
    }
    fs::write(
        root.join("inbox").join(format!("{id}.json")),
        serde_json::to_vec(&v).unwrap(),
    )
    .unwrap();
    tick(lua);
    let out = root.join("outbox").join(format!("{id}.json"));
    let raw = fs::read_to_string(&out)
        .unwrap_or_else(|e| panic!("missing outbox response for {command} ({e})"));
    fs::remove_file(&out).ok();
    serde_json::from_str(&raw).unwrap()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn lua_survives_fresh_foreign_lock_in_standby_and_reclaims_when_thief_goes_stale() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = test_lua(root, "D:\\music\\song.rpp");
    let initial_lock = read_json(&root.join("bridge.lock"));
    assert_eq!(
        initial_lock["project_file_path"].as_str(),
        Some("D:\\music\\song.rpp")
    );

    // Foreign thief claims lock with a fresh timestamp (like a second REAPER after >30s block).
    fs::write(
        root.join("bridge.lock"),
        serde_json::to_string(
            &json!({"owner": "thief-owner", "alive_at_unix_ms": now_ms(), "project_file_path": ""}),
        )
        .unwrap(),
    )
    .unwrap();

    // While non-owner: foreign lock must NOT be touched, inbox NOT processed, loop MUST survive in slow probe mode.
    let mut req = BridgeRequest::new("transport.set_bpm", json!({"bpm": 140}));
    let id = req.id;
    let mut rv = serde_json::to_value(&req).unwrap();
    req.id = id;
    rv["expected_project_file"] = json!("D:\\music\\song.rpp");
    fs::write(
        root.join("inbox").join(format!("{id}.json")),
        serde_json::to_vec(&rv).unwrap(),
    )
    .unwrap();
    lua.load("__advance_clock(3.0)").exec().unwrap();
    tick(&lua);

    let held = read_json(&root.join("bridge.lock"));
    assert_eq!(
        held["owner"].as_str(),
        Some("thief-owner"),
        "standby bridge must not steal fresh foreign lock"
    );
    assert!(
        !root.join("outbox").join(format!("{id}.json")).exists(),
        "non-owner must not write command responses"
    );
    assert_eq!(
        lua.globals().get::<i64>("__bpm_writes").unwrap(),
        0,
        "non-owner must not execute inbox mutations"
    );
    assert!(
        has_deferred(&lua),
        "bridge must NOT permanently exit defer loop on BRIDGE_LOCK_LOST"
    );

    // Thief process exits without cleaning lock; after LOCK_STALE_MS the real bridge reclaims cleanly.
    fs::write(
        root.join("bridge.lock"),
        serde_json::to_string(&json!({"owner": "thief-owner", "alive_at_unix_ms": now_ms() - 130_000, "project_file_path": ""})).unwrap(),
    )
    .unwrap();
    lua.load("__advance_clock(3.0)").exec().unwrap();
    tick(&lua);

    let reclaimed = read_json(&root.join("bridge.lock"));
    let our_owner: String = initial_lock["owner"].as_str().unwrap().to_string();
    assert_eq!(
        reclaimed["owner"].as_str(),
        Some(our_owner.as_str()),
        "bridge must reclaim stale foreign lock"
    );
    assert!(has_deferred(&lua), "reclaimed bridge keeps its defer loop");
    let log = fs::read_to_string(root.join("bridge.log")).unwrap_or_default();
    assert!(
        log.contains("BRIDGE_LOCK_RECLAIMED"),
        "expected BRIDGE_LOCK_RECLAIMED in bridge.log, got: {log}"
    );

    // After reclaim, normal inbox processing works again (previously queued request handled).
    tick(&lua);
    assert_eq!(
        lua.globals().get::<i64>("__bpm_writes").unwrap(),
        1,
        "queued command executes after lock reclaim"
    );
}

#[test]
fn lua_reclaims_untitled_foreign_lock_quickly_for_saved_project() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = test_lua(root, "D:\\music\\song.rpp");
    // Fresh Untitled lock from a second reaper.exe (explicit empty project_file_path).
    fs::write(
        root.join("bridge.lock"),
        serde_json::to_string(&json!({"owner": "untitled-thief", "alive_at_unix_ms": now_ms() - 8_000, "project_file_path": ""})).unwrap(),
    )
    .unwrap();
    lua.load("__advance_clock(2.5)").exec().unwrap();
    tick(&lua);

    let held = read_json(&root.join("bridge.lock"));
    assert_ne!(
        held["owner"].as_str(),
        Some("untitled-thief"),
        "saved project bridge must reclaim lock from Untitled foreign owner"
    );
    assert_eq!(
        held["project_file_path"].as_str(),
        Some("D:\\music\\song.rpp")
    );
    assert!(has_deferred(&lua));
}

#[test]
fn lua_expected_project_file_mismatch_blocks_side_effects_and_match_executes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = test_lua(root, "D:\\Music\\Song.rpp");

    let bad = send_raw(
        &lua,
        root,
        "transport.set_bpm",
        json!({"bpm": 150}),
        json!({"expected_project_file": "D:\\music\\other_song.rpp"}),
    );
    assert_eq!(bad["ok"], json!(false), "{bad}");
    assert_eq!(bad["error"]["code"], json!("PROJECT_MISMATCH"), "{bad}");
    assert_eq!(
        bad["error"]["details"]["expected"].as_str(),
        Some("D:\\music\\other_song.rpp")
    );
    assert_eq!(
        lua.globals().get::<i64>("__bpm_writes").unwrap(),
        0,
        "mismatched project must not execute handler"
    );

    // Matching path with different case/slashes on Windows must pass and execute.
    let good = send_raw(
        &lua,
        root,
        "transport.set_bpm",
        json!({"bpm": 150}),
        json!({"expected_project_file": "d:/music/song.rpp/"}),
    );
    assert_eq!(good["ok"], json!(true), "{good}");
    assert_eq!(lua.globals().get::<i64>("__bpm_writes").unwrap(), 1);

    // bridge.ping stays reachable for diagnostics even on project mismatch.
    let ping = send_raw(
        &lua,
        root,
        "bridge.ping",
        json!({}),
        json!({"expected_project_file": "D:/other.rpp"}),
    );
    assert_eq!(ping["ok"], json!(true), "{ping}");
}
