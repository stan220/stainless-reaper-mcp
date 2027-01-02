use std::{
    cell::RefCell,
    fs,
    path::Path,
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use mlua::{Function, Lua};
use serde_json::{Value, json};
use stainless_reaper_mcp::bridge::{BridgeClient, protocol::BridgeRequest};
use uuid::Uuid;

const SCRIPT: &str = include_str!("../bridge/stainless_reaper_mcp_bridge.lua");
type SharedLog = Rc<RefCell<Vec<String>>>;

fn mock_lua(root: &Path) -> mlua::Result<Lua> {
    let lua = unsafe {
        Lua::unsafe_new_with(
            mlua::StdLib::ALL_SAFE | mlua::StdLib::DEBUG,
            mlua::LuaOptions::default(),
        )
    };
    let api = lua.create_table()?;
    let clock = Rc::new(RefCell::new(0.0_f64));
    let clock_for_callback = Rc::clone(&clock);
    api.set(
        "time_precise",
        lua.create_function(move |_, ()| {
            let mut now = clock_for_callback.borrow_mut();
            *now += 0.1;
            Ok(*now)
        })?,
    )?;
    api.set(
        "RecursiveCreateDirectory",
        lua.create_function(|_, path: String| {
            fs::create_dir_all(path).map_err(mlua::Error::external)?;
            Ok(1_u32)
        })?,
    )?;
    api.set(
        "EnumerateFiles",
        lua.create_function(|_, (dir, index): (String, i32)| {
            if index < 0 {
                return Ok(None);
            }
            let mut names = fs::read_dir(dir)
                .map_err(mlua::Error::external)?
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect::<Vec<_>>();
            names.sort();
            Ok(names.get(index as usize).cloned())
        })?,
    )?;
    api.set(
        "EnumerateSubdirectories",
        lua.create_function(|_, (dir, index): (String, i32)| {
            if index < 0 {
                return Ok(None);
            }
            let mut names = fs::read_dir(dir)
                .map_err(mlua::Error::external)?
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect::<Vec<_>>();
            names.sort();
            Ok(names.get(index as usize).cloned())
        })?,
    )?;
    api.set(
        "GetProjectName",
        lua.create_function(|_, _project: i32| Ok("offline-test.rpp".to_string()))?,
    )?;
    api.set(
        "GetProjectStateChangeCount",
        lua.create_function(|_, _project: i32| Ok(7_u32))?,
    )?;
    api.set(
        "GetProjectPath",
        lua.create_function(|_, _buffer: String| Ok(r"C:\offline-media".to_string()))?,
    )?;
    api.set(
        "EnumProjects",
        lua.create_function(|_, (_index, _buffer): (i32, String)| Ok((0_i32, "")))?,
    )?;
    api.set(
        "GetSetProjectInfo",
        lua.create_function(
            |_, (_project, key, _value, _set): (i32, String, f64, bool)| {
                assert_eq!(key, "PROJECT_SRATE");
                Ok(48_000.0)
            },
        )?,
    )?;
    api.set(
        "GetProjectTimeSignature2",
        lua.create_function(|_, _project: i32| Ok((120.0, 4_i32)))?,
    )?;
    api.set(
        "CountTracks",
        lua.create_function(|_, _project: i32| Ok(1_i32))?,
    )?;
    api.set(
        "CountMediaItems",
        lua.create_function(|_, _project: i32| Ok(0_i32))?,
    )?;
    api.set(
        "CountProjectMarkers",
        lua.create_function(|_, _project: i32| Ok(0_i32))?,
    )?;
    api.set(
        "GetProjectLength",
        lua.create_function(|_, _project: i32| Ok(0.0))?,
    )?;
    api.set(
        "CountSelectedTracks",
        lua.create_function(|_, _project: i32| Ok(1_i32))?,
    )?;
    api.set(
        "CountSelectedMediaItems",
        lua.create_function(|_, _project: i32| Ok(0_i32))?,
    )?;
    api.set(
        "GetSet_LoopTimeRange",
        lua.create_function(
            |_, (_set, _loop, _start, _end, _autoscroll): (bool, bool, f64, f64, bool)| {
                Ok((1.0, 3.0))
            },
        )?,
    )?;
    api.set("GetPlayState", lua.create_function(|_, ()| Ok(0_i32))?)?;
    api.set("GetCursorPosition", lua.create_function(|_, ()| Ok(12.5))?)?;
    api.set("GetPlayPosition", lua.create_function(|_, ()| Ok(12.5))?)?;
    api.set(
        "Master_GetPlayRate",
        lua.create_function(|_, _project: i32| Ok(1.0))?,
    )?;
    api.set(
        "GetSetRepeat",
        lua.create_function(|_, _set: i32| Ok(0_i32))?,
    )?;
    api.set(
        "GetTrack",
        lua.create_function(
            |_, (_project, index): (i32, i64)| Ok((index == 0).then_some(101_i64)),
        )?,
    )?;
    api.set(
        "GetSelectedTrack",
        lua.create_function(
            |_, (_project, index): (i32, i64)| Ok((index == 0).then_some(101_i64)),
        )?,
    )?;
    api.set(
        "GetTrackName",
        lua.create_function(|_, _track: i64| Ok((true, "Drums")))?,
    )?;
    api.set(
        "GetMediaTrackInfo_Value",
        lua.create_function(|_, (_track, key): (i64, String)| {
            let value = match key.as_str() {
                "D_VOL" => 0.5,
                "D_PAN" => -0.25,
                "I_CUSTOMCOLOR" => 0.0,
                "B_MUTE" => 0.0,
                "I_SOLO" => 0.0,
                "I_RECARM" => 1.0,
                "I_NCHAN" => 2.0,
                "I_FOLDERDEPTH" => 0.0,
                "I_RECINPUT" => 0.0,
                "I_FXEN" => 1.0,
                "B_PHASE" => 0.0,
                "I_FREEZECOUNT" => 0.0,
                "I_RECMON" => 0.0,
                "B_MAINSEND" => 1.0,
                "IP_TRACKNUMBER" => 1.0,
                _ => {
                    return Err(mlua::Error::external(format!(
                        "unexpected track property: {key}"
                    )));
                }
            };
            Ok(value)
        })?,
    )?;
    api.set(
        "IsTrackSelected",
        lua.create_function(|_, _track: i64| Ok(true))?,
    )?;
    api.set(
        "TrackFX_GetCount",
        lua.create_function(|_, _track: i64| Ok(0_i32))?,
    )?;
    api.set(
        "CountTrackMediaItems",
        lua.create_function(|_, _track: i64| Ok(0_i32))?,
    )?;
    api.set(
        "GetTrackNumSends",
        lua.create_function(|_, (_track, _category): (i64, i32)| Ok(0_i32))?,
    )?;
    api.set(
        "GetTrackAutomationMode",
        lua.create_function(|_, _track: i64| Ok(0_i32))?,
    )?;
    api.set(
        "defer",
        lua.create_function(|lua, callback: Function| {
            lua.globals().set("__unified_test_deferred", callback)
        })?,
    )?;
    api.set(
        "atexit",
        lua.create_function(|_, _callback: Function| Ok(()))?,
    )?;
    lua.globals().set("reaper", api)?;

    let os = lua.globals().get::<mlua::Table>("os")?;
    let root = root.to_string_lossy().into_owned();
    os.set(
        "getenv",
        lua.create_function(move |_, name: String| {
            Ok((name == "REAPER_UNIFIED_BRIDGE_DIR").then(|| root.clone()))
        })?,
    )?;
    Ok(lua)
}

#[test]
fn bridge_kill_switch_env_and_marker_skip_startup_without_disk_writes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    {
        let lua = mock_lua(root).unwrap();
        lua.load(
            r#"
            local orig_getenv = os.getenv
            os.getenv = function(k)
              if k == "STAINLESS_REAPER_MCP_DISABLE_BRIDGE" then return "1" end
              return orig_getenv(k)
            end
            __test_defer_calls = 0
            __test_atexit_calls = 0
            local orig_defer, orig_atexit = reaper.defer, reaper.atexit
            reaper.defer = function(f) __test_defer_calls = __test_defer_calls + 1; return orig_defer(f) end
            reaper.atexit = function(f) __test_atexit_calls = __test_atexit_calls + 1; return orig_atexit(f) end
            "#,
        )
        .exec()
        .unwrap();
        lua.load(SCRIPT).exec().unwrap();
        let g = lua.globals();
        assert_eq!(g.get::<i64>("__test_defer_calls").unwrap(), 0, "disabled bridge must not register defer");
        assert_eq!(g.get::<i64>("__test_atexit_calls").unwrap(), 0, "disabled bridge must not register atexit");
        assert!(g.get::<mlua::Value>("__unified_test_deferred").unwrap().is_nil(), "no deferred loop scheduled");
    }
    assert!(!root.join("bridge.lock").exists(), "no bridge.lock written when disabled by env");
    assert!(!root.join("heartbeat.json").exists(), "no heartbeat.json written when disabled by env");
    assert!(!root.join("inbox").exists(), "no inbox dir created when disabled by env");

    let temp2 = tempfile::tempdir().unwrap();
    let root2 = temp2.path();
    let res2 = root2.join("resource");
    fs::create_dir_all(&res2).unwrap();
    fs::write(res2.join(".stainless_disable_bridge"), b"marker").unwrap();
    {
        let lua = mock_lua(root2).unwrap();
        let res_str = res2.to_string_lossy().into_owned();
        let rp_fn = lua.create_function(move |_, ()| Ok(res_str.clone())).unwrap();
        lua.globals().get::<mlua::Table>("reaper").unwrap().set("GetResourcePath", rp_fn).unwrap();
        lua.load(SCRIPT).exec().unwrap();
        assert!(lua.globals().get::<mlua::Value>("__unified_test_deferred").unwrap().is_nil(), "marker file disables defer loop");
    }
    assert!(!root2.join("bridge.lock").exists(), "no bridge.lock written when marker present");
    assert!(!root2.join("heartbeat.json").exists(), "no heartbeat written when marker present");
}

fn start_lua(root: &Path) -> mlua::Result<Lua> {
    let lua = mock_lua(root)?;
    lua.load(SCRIPT)
        .set_name("@stainless_reaper_mcp_bridge.lua")
        .exec()?;
    Ok(lua)
}

fn detailed_lua(root: &Path) -> mlua::Result<Lua> {
    let lua = mock_lua(root)?;
    let api = lua.globals().get::<mlua::Table>("reaper")?;
    let resource_path = root.join("resource").to_string_lossy().into_owned();
    api.set(
        "GetResourcePath",
        lua.create_function(move |_, ()| Ok(resource_path.clone()))?,
    )?;
    api.set(
        "GetSetProjectNotes",
        lua.create_function(|_, (_project, set, _notes): (i32, bool, String)| {
            assert!(!set);
            Ok("Project notes body")
        })?,
    )?;
    api.set(
        "GetSetProjectInfo_String",
        lua.create_function(
            |_, (_project, key, _value, set): (i32, String, String, bool)| {
                assert!(!set);
                Ok((
                    true,
                    match key.as_str() {
                        "RENDER_METADATA" => "ID3:TIT2;VORBIS:ARTIST;UNKNOWN:X",
                        "PROJECT_TITLE" => "Test song",
                        "PROJECT_AUTHOR" => "Test composer",
                        _ => "",
                    },
                ))
            },
        )?,
    )?;
    api.set(
        "Track_GetPeakInfo",
        lua.create_function(|_, (_track, channel): (i64, i64)| {
            Ok(if channel == 0 { 0.5 } else { 0.25 })
        })?,
    )?;
    api.set(
        "EnumInstalledFX",
        lua.create_function(|_, index: i64| {
            let names = [
                "VST3: FabFilter Pro-Q 3",
                "VST3: FabFilter Pro-C 2",
                "VST3: Valhalla VintageVerb",
                "VST3: ReaLimit",
                "VST3: StudioRack",
                "VST3: ReaEQ",
            ];
            Ok(match names.get(index as usize) {
                Some(name) => (true, (*name).to_string(), format!("id-{index}")),
                None => (false, String::new(), String::new()),
            })
        })?,
    )?;
    api.set(
        "CountMediaItems",
        lua.create_function(|_, _: i32| Ok(1_i64))?,
    )?;
    api.set(
        "CountTrackMediaItems",
        lua.create_function(|_, _: i64| Ok(1_i64))?,
    )?;
    api.set(
        "GetMediaItem",
        lua.create_function(
            |_, (_project, index): (i32, i64)| Ok((index == 0).then_some(201_i64)),
        )?,
    )?;
    api.set(
        "GetTrackMediaItem",
        lua.create_function(|_, (_track, index): (i64, i64)| Ok((index == 0).then_some(201_i64)))?,
    )?;
    api.set(
        "GetActiveTake",
        lua.create_function(|_, _: i64| Ok(301_i64))?,
    )?;
    api.set("CountTakes", lua.create_function(|_, _: i64| Ok(1_i64))?)?;
    api.set(
        "GetTake",
        lua.create_function(|_, (_item, index): (i64, i64)| Ok((index == 0).then_some(301_i64)))?,
    )?;
    api.set("TakeIsMIDI", lua.create_function(|_, _: i64| Ok(false))?)?;
    api.set(
        "GetTakeName",
        lua.create_function(|_, _: i64| Ok("Verse take".to_string()))?,
    )?;
    api.set(
        "GetSetMediaItemTakeInfo_String",
        lua.create_function(
            |_, (_take, _key, _value, _set): (i64, String, String, bool)| Ok((true, "Verse take")),
        )?,
    )?;
    api.set(
        "GetMediaItemTakeInfo_Value",
        lua.create_function(|_, (_take, key): (i64, String)| {
            Ok(match key.as_str() {
                "D_PITCH" => -1.0,
                "D_PLAYRATE" => 1.25,
                _ => 0.0,
            })
        })?,
    )?;
    api.set(
        "GetMediaItemInfo_Value",
        lua.create_function(|_, (_item, key): (i64, String)| {
            Ok(match key.as_str() {
                "D_POSITION" => 2.0,
                "D_LENGTH" => 4.0,
                "D_VOL" => 0.5,
                "B_MUTE" => 0.0,
                "D_FADEINLEN" => 0.1,
                "D_FADEOUTLEN" => 0.2,
                "I_CUSTOMCOLOR" => 0.0,
                _ => 0.0,
            })
        })?,
    )?;
    api.set(
        "IsMediaItemSelected",
        lua.create_function(|_, _: i64| Ok(true))?,
    )?;
    api.set(
        "GetMediaItemTrack",
        lua.create_function(|_, _: i64| Ok(101_i64))?,
    )?;
    api.set(
        "CountSelectedMediaItems",
        lua.create_function(|_, _: i32| Ok(2_i64))?,
    )?;
    api.set(
        "GetSelectedMediaItem",
        lua.create_function(|_, (_project, index): (i32, i64)| {
            Ok(match index {
                0 => Some(201_i64),
                1 => Some(202_i64),
                _ => None,
            })
        })?,
    )?;
    api.set(
        "GetMediaItemTake_Source",
        lua.create_function(|_, _: i64| Ok(401_i64))?,
    )?;
    api.set(
        "GetMediaSourceParent",
        lua.create_function(|_, _: i64| Ok(None::<i64>))?,
    )?;
    api.set(
        "GetMediaSourceFileName",
        lua.create_function(|_, (_source, _buffer): (i64, String)| {
            Ok(r"C:\samples\Verse_120bpm.wav")
        })?,
    )?;
    api.set(
        "CountProjectMarkers",
        lua.create_function(|_, _: i32| Ok(2_i64))?,
    )?;
    api.set(
        "EnumProjectMarkers3",
        lua.create_function(|_, (_project, index): (i32, i64)| {
            Ok(match index {
                0 => (true, false, 1.0, 0.0, "Intro", 1_i64, 0_i64),
                1 => (true, true, 2.0, 6.0, "Verse", 2_i64, 0_i64),
                _ => (false, false, 0.0, 0.0, "", 0_i64, 0_i64),
            })
        })?,
    )?;
    api.set(
        "CountTempoTimeSigMarkers",
        lua.create_function(|_, _: i32| Ok(1_i64))?,
    )?;
    api.set(
        "FindTempoTimeSigMarker",
        lua.create_function(|_, (_project, _position): (i32, f64)| Ok(0_i64))?,
    )?;
    api.set(
        "GetTempoTimeSigMarker",
        lua.create_function(|_, (_project, _index): (i32, i64)| {
            Ok((true, 0.0, 0_i64, 0.0, 120.0, 4_i64, 4_i64, false))
        })?,
    )?;
    api.set(
        "TrackFX_GetCount",
        lua.create_function(|_, _: i64| Ok(1_i64))?,
    )?;
    api.set(
        "TrackFX_GetInstrument",
        lua.create_function(|_, _: i64| Ok(0_i64))?,
    )?;
    api.set(
        "TrackFX_GetEnabled",
        lua.create_function(|_, _: i64| Ok(true))?,
    )?;
    api.set(
        "TrackFX_GetNumParams",
        lua.create_function(|_, _: i64| Ok(3_i64))?,
    )?;
    api.set(
        "TrackFX_GetFXName",
        lua.create_function(|_, (_track, _fx, _buffer): (i64, i64, String)| {
            Ok((true, "VST3: Test EQ"))
        })?,
    )?;
    api.set(
        "TrackFX_GetPreset",
        lua.create_function(|_, (_track, _fx, _buffer): (i64, i64, String)| Ok((true, "Default")))?,
    )?;
    api.set(
        "TrackFX_GetPresetIndex",
        lua.create_function(|_, (_track, _fx): (i64, i64)| Ok((0_i64, 2_i64)))?,
    )?;
    api.set(
        "TrackFX_GetParamName",
        lua.create_function(
            |_, (_track, _fx, param, _buffer): (i64, i64, i64, String)| {
                Ok((
                    true,
                    match param {
                        0 => "Gain",
                        1 => "MIDI CC 1",
                        _ => "-",
                    },
                ))
            },
        )?,
    )?;
    api.set(
        "TrackFX_GetParam",
        lua.create_function(|_, (_track, _fx, param): (i64, i64, i64)| {
            Ok(if param == 0 { 0.5 } else { 0.0 })
        })?,
    )?;
    api.set(
        "TrackFX_FormatParamValue",
        lua.create_function(
            |_, (_track, _fx, _param, _value, _buffer): (i64, i64, i64, f64, String)| {
                Ok((true, "-6 dB"))
            },
        )?,
    )?;
    api.set(
        "TrackFX_GetPinMappings",
        lua.create_function(|_, (_track, _fx, _output, pin): (i64, i64, i64, i64)| {
            Ok(match pin {
                0 => (Some(3_i64), Some(0_i64)),
                1 => (Some(0_i64), Some(0_i64)),
                _ => (None, None),
            })
        })?,
    )?;
    api.set(
        "GetMasterTrack",
        lua.create_function(|_, _: i32| Ok(102_i64))?,
    )?;

    api.set("CountTracks", lua.create_function(|_, _: i32| Ok(2_i64))?)?;
    api.set(
        "GetTrack",
        lua.create_function(|_, (_project, index): (i32, i64)| {
            Ok(match index {
                0 => Some(101_i64),
                1 => Some(102_i64),
                _ => None,
            })
        })?,
    )?;
    api.set(
        "GetTrackName",
        lua.create_function(|_, track: i64| {
            Ok((true, if track == 101 { "Drums" } else { "Aux" }))
        })?,
    )?;
    api.set(
        "GetMediaTrackInfo_Value",
        lua.create_function(|_, (track, key): (i64, String)| {
            Ok(match key.as_str() {
                "D_VOL" => 0.5,
                "D_PAN" => -0.25,
                "I_CUSTOMCOLOR" => 0.0,
                "B_MUTE" => 0.0,
                "I_SOLO" => 0.0,
                "I_RECARM" => 1.0,
                "I_NCHAN" => 2.0,
                "I_FOLDERDEPTH" => 0.0,
                "I_RECINPUT" => 0.0,
                "I_FXEN" => 1.0,
                "B_PHASE" => 0.0,
                "IP_TRACKNUMBER" => {
                    if track == 101 {
                        1.0
                    } else {
                        2.0
                    }
                }
                _ => 0.0,
            })
        })?,
    )?;
    api.set(
        "CountMediaItems",
        lua.create_function(|_, _: i32| Ok(2_i64))?,
    )?;
    api.set(
        "CountTrackMediaItems",
        lua.create_function(|_, track: i64| Ok(if track == 101 { 2_i64 } else { 0_i64 }))?,
    )?;
    api.set(
        "GetMediaItem",
        lua.create_function(|_, (_project, index): (i32, i64)| {
            Ok(match index {
                0 => Some(201_i64),
                1 => Some(202_i64),
                _ => None,
            })
        })?,
    )?;
    api.set(
        "GetTrackMediaItem",
        lua.create_function(|_, (track, index): (i64, i64)| {
            Ok(if track == 101 {
                match index {
                    0 => Some(201_i64),
                    1 => Some(202_i64),
                    _ => None,
                }
            } else {
                None
            })
        })?,
    )?;
    api.set(
        "GetActiveTake",
        lua.create_function(|_, item: i64| Ok(if item == 201 { 301_i64 } else { 302_i64 }))?,
    )?;
    api.set(
        "GetTake",
        lua.create_function(|_, (item, index): (i64, i64)| {
            Ok(if index == 0 {
                Some(if item == 201 { 301_i64 } else { 302_i64 })
            } else {
                None
            })
        })?,
    )?;
    api.set(
        "TakeIsMIDI",
        lua.create_function(|_, take: i64| Ok(take == 302))?,
    )?;
    api.set(
        "TrackFX_GetCount",
        lua.create_function(|_, track: i64| Ok(if track == 101 { 1_i64 } else { 0_i64 }))?,
    )?;
    api.set(
        "TrackFX_GetInstrument",
        lua.create_function(|_, track: i64| Ok(if track == 101 { 0_i64 } else { -1_i64 }))?,
    )?;
    api.set(
        "GetTrackNumSends",
        lua.create_function(|_, (track, category): (i64, i64)| {
            Ok(match (track, category) {
                (101, 0) | (102, -1) => 1_i64,
                _ => 0_i64,
            })
        })?,
    )?;
    api.set(
        "GetTrackSendInfo_Value",
        lua.create_function(
            |_, (_track, category, _index, key): (i64, i64, i64, String)| {
                Ok(match (category, key.as_str()) {
                    (0, "P_DESTTRACK") => 102.0,
                    (-1, "P_SRCTRACK") => 101.0,
                    (_, "D_VOL") => 0.5,
                    (0, "D_PAN") => -0.25,
                    (-1, "D_PAN") => 0.25,
                    (_, "B_MUTE") => 0.0,
                    (0, "I_MIDIFLAGS") => 0.0,
                    (0, "I_SENDMODE") => 1.0,
                    (0, "I_SRCCHAN") => 2.0,
                    (0, "I_DSTCHAN") => 0.0,
                    _ => 0.0,
                })
            },
        )?,
    )?;
    api.set(
        "MIDI_CountEvts",
        lua.create_function(|_, _: i64| Ok((true, 2_i64, 3_i64, 1_i64)))?,
    )?;
    api.set(
        "MIDI_GetNote",
        lua.create_function(|_, (_take, index): (i64, i64)| {
            Ok(if index == 0 {
                (true, true, false, 0.0, 960.0, 0_i64, 60_i64, 100_i64)
            } else {
                (true, false, true, 1920.0, 2880.0, 1_i64, 64_i64, 90_i64)
            })
        })?,
    )?;
    api.set(
        "MIDI_GetProjTimeFromPPQPos",
        lua.create_function(|_, (_take, ppq): (i64, f64)| Ok(1.0 + ppq / 960.0))?,
    )?;
    api.set(
        "HasTrackMIDIPrograms",
        lua.create_function(|_, track: i64| {
            Ok(if track == 0 {
                Some("VST3: Test EQ")
            } else {
                None
            })
        })?,
    )?;
    api.set(
        "EnumTrackMIDIProgramNames",
        lua.create_function(|_, (_track, program, _buffer): (i64, i64, String)| {
            Ok(match program {
                0 => (true, "Init"),
                1 => (true, "Lead"),
                _ => (false, ""),
            })
        })?,
    )?;
    api.set(
        "GetTrackEnvelopeByName",
        lua.create_function(|_, (_track, name): (i64, String)| {
            Ok(match name.as_str() {
                "Volume" => Some(501_i64),
                "Pan" => Some(502_i64),
                _ => None,
            })
        })?,
    )?;
    api.set(
        "GetFXEnvelope",
        lua.create_function(|_, (_track, _fx, _param, _create): (i64, i64, i64, bool)| {
            Ok(Some(503_i64))
        })?,
    )?;
    api.set(
        "CountEnvelopePoints",
        lua.create_function(|_, _: i64| Ok(2_i64))?,
    )?;
    api.set(
        "GetEnvelopePoint",
        lua.create_function(|_, (_envelope, index): (i64, i64)| {
            Ok(if index == 0 {
                (true, 0.0, 358.0, 0_i64, 0.0, false)
            } else {
                (true, 2.0, 716.0, 1_i64, 0.1, true)
            })
        })?,
    )?;
    api.set(
        "GetEnvelopeScalingMode",
        lua.create_function(|_, _: i64| Ok(1_i64))?,
    )?;
    api.set(
        "ScaleFromEnvelopeMode",
        lua.create_function(|_, (_mode, value): (i64, f64)| Ok(value / 716.0))?,
    )?;
    lua.load(SCRIPT)
        .set_name("@stainless_reaper_mcp_bridge.lua")
        .exec()?;
    Ok(lua)
}

fn mutation_lua(root: &Path) -> mlua::Result<(Lua, SharedLog, SharedLog)> {
    let lua = mock_lua(root)?;
    let undo_log = Rc::new(RefCell::new(Vec::new()));
    let command_log = Rc::new(RefCell::new(Vec::new()));
    let undo_callback = Rc::clone(&undo_log);
    lua.globals().set(
        "__test_undo",
        lua.create_function(move |_, label: String| {
            undo_callback.borrow_mut().push(label);
            Ok(())
        })?,
    )?;
    let command_callback = Rc::clone(&command_log);
    lua.globals().set(
        "__test_command",
        lua.create_function(move |_, label: String| {
            command_callback.borrow_mut().push(label);
            Ok(())
        })?,
    )?;
    lua.load(
        r#"
        local state = {
          tracks = {
            { id = 101, name = "Drums", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
              I_SOLO = 0.0, I_RECARM = 0.0, I_CUSTOMCOLOR = 0.0, I_NCHAN = 2.0,
              I_FOLDERDEPTH = 0.0, I_RECINPUT = 0.0, I_FXEN = 1.0, B_PHASE = 0.0,
              selected = true },
            { id = 102, name = "Bass", D_VOL = 0.8, D_PAN = 0.1, B_MUTE = 0.0,
              I_SOLO = 0.0, I_RECARM = 0.0, I_CUSTOMCOLOR = 0.0, I_NCHAN = 2.0,
              I_FOLDERDEPTH = 0.0, I_RECINPUT = 0.0, I_FXEN = 1.0, B_PHASE = 0.0,
              selected = false },
          },
          notes = "", title = "", author = "", metadata = {}, metadata_order = {},
          grid = 0.25, ripple = 0, play_state = 0, cursor = 0.0, bpm = 120.0,
          numerator = 4, denominator = 4, repeat_on = 0, metronome = 0,
          playrate = 1.0, history = {}, redo = {},
        }
        __test_state = state

        local function track_by_id(id)
          for index, track in ipairs(state.tracks) do
            if track.id == id then return track, index - 1 end
          end
        end

        reaper.CountTracks = function(_) return #state.tracks end
        reaper.CountSelectedTracks = function()
          local count = 0
          for _, track in ipairs(state.tracks) do
            if track.selected then count = count + 1 end
          end
          return count
        end
        reaper.GetTrack = function(_, index)
          local track = state.tracks[index + 1]
          return track and track.id or nil
        end
        reaper.GetTrackName = function(id)
          local track = track_by_id(id)
          return track ~= nil, track and track.name or ""
        end
        reaper.GetMediaTrackInfo_Value = function(id, key)
          local track = assert(track_by_id(id))
          if key == "IP_TRACKNUMBER" then
            local _, index = track_by_id(id)
            return index + 1
          end
          return track[key]
        end
        reaper.SetMediaTrackInfo_Value = function(id, key, value)
          local track = assert(track_by_id(id))
          track[key] = value
          __test_command("track:" .. id .. ":" .. key .. ":" .. tostring(value))
        end
        reaper.GetSetMediaTrackInfo_String = function(id, key, value, set)
          local track = assert(track_by_id(id))
          assert(key == "P_NAME")
          if set then
            track.name = value
            __test_command("name:" .. id .. ":" .. value)
          end
          return true, track.name
        end
        reaper.IsTrackSelected = function(id)
          local track = assert(track_by_id(id))
          return track.selected
        end
        reaper.SetTrackSelected = function(id, selected)
          local track = assert(track_by_id(id))
          track.selected = selected
          __test_command("select:" .. id .. ":" .. tostring(selected))
        end
        reaper.SetOnlyTrackSelected = function(id)
          for _, track in ipairs(state.tracks) do track.selected = track.id == id end
          __test_command("select_only:" .. id)
        end
        reaper.InsertTrackAtIndex = function(index, _)
          table.insert(state.tracks, index + 1, {
            id = 1000 + index, name = "Track " .. (index + 1), D_VOL = 1.0,
            D_PAN = 0.0, B_MUTE = 0.0, I_SOLO = 0.0, I_RECARM = 0.0,
            I_CUSTOMCOLOR = 0.0, I_NCHAN = 2.0, I_FOLDERDEPTH = 0.0,
            I_RECINPUT = 0.0, I_FXEN = 1.0, B_PHASE = 0.0, selected = false,
          })
          __test_command("insert:" .. index)
        end
        reaper.DeleteTrack = function(id)
          for index, track in ipairs(state.tracks) do
            if track.id == id then
              table.remove(state.tracks, index)
              __test_command("delete:" .. id)
              return
            end
          end
          error("unknown track " .. id)
        end
        reaper.GetTrackStateChunk = function(id)
          local track = assert(track_by_id(id))
          return true, track.chunk or ("<TRACK\nTRACKID {original-" .. id .. "}\nNAME " .. track.name .. "\n>")
        end
        reaper.SetTrackStateChunk = function(id, chunk)
          local track = assert(track_by_id(id))
          track.chunk = chunk
          __test_command("chunk:" .. id .. ":" .. chunk)
          return true
        end
        reaper.genGuid = function()
          state.guid_counter = (state.guid_counter or 0) + 1
          return "{new-guid-" .. state.guid_counter .. "}"
        end
        reaper.ColorToNative = function(r, g, b) return r + g * 256 + b * 65536 end
        reaper.ColorFromNative = function(color)
          color = color & 0xffffff
          return color & 255, (color >> 8) & 255, (color >> 16) & 255
        end

        reaper.GetSetProjectNotes = function(_, set, notes)
          if set then
            state.notes = notes
            __test_command("notes:" .. notes)
          end
          return state.notes
        end
        reaper.GetSetProjectInfo_String = function(_, key, value, set)
          if set then
            __test_command("project:" .. key .. ":" .. value)
            if key == "RENDER_METADATA" then
              local tag = value:match("^([^|]+)|")
              if not state.metadata[tag] then
                state.metadata_order[#state.metadata_order + 1] = tag
              end
              state.metadata[tag] = value:match("^[^|]+|(.*)$") or ""
            elseif key == "PROJECT_TITLE" then
              state.title = value
            elseif key == "PROJECT_AUTHOR" then
              state.author = value
            elseif key == "RENDER_FILE" then
              state.render_file = value
            elseif key == "RENDER_PATTERN" then
              state.render_pattern = value
            elseif key == "RENDER_FORMAT" then
              state.render_format = value
            end
          end
          if key == "RENDER_METADATA" then
            return true, table.concat(state.metadata_order, ";")
          elseif key == "PROJECT_TITLE" then
            return true, state.title
          elseif key == "PROJECT_AUTHOR" then
            return true, state.author
          elseif key == "RENDER_FILE" then
            return true, state.render_file or ""
          elseif key == "RENDER_PATTERN" then
            return true, state.render_pattern or ""
          elseif key == "RENDER_FORMAT" then
            return true, state.render_format or ""
          end
          return true, ""
        end
        reaper.GetSetProjectInfo = function(_, key, value, set)
          if key == "PROJECT_SRATE" then return 48000 end
          assert(key == "RENDER_SETTINGS")
          if set then
            state.render_settings = value
            __test_command("render_settings:" .. value)
          end
          return state.render_settings or 0
        end
        reaper.SetProjectGrid = function(_, division)
          state.grid = division
          __test_command("grid:" .. division)
        end
        reaper.GetSetProjectGrid = function() return true, state.grid end

        reaper.GetPlayState = function() return state.play_state end
        reaper.GetCursorPosition = function() return state.cursor end
        reaper.GetPlayPosition = function() return state.cursor end
        reaper.GetProjectTimeSignature2 = function() return state.bpm, state.numerator end
        reaper.FindTempoTimeSigMarker = function() return 0 end
        reaper.GetTempoTimeSigMarker = function()
          return true, 0.0, 0, 0.0, state.bpm, state.numerator, state.denominator, false
        end
        reaper.Master_GetTempo = function() return state.bpm end
        reaper.Master_GetPlayRate = function() return state.playrate end
        reaper.GetSetRepeat = function(set)
          if set >= 0 then state.repeat_on = set end
          return state.repeat_on
        end
        reaper.GetToggleCommandState = function(command)
          assert(command == 40364)
          return state.metronome
        end
        reaper.SetEditCurPos = function(seconds)
          state.cursor = seconds
          __test_command("cursor:" .. seconds)
        end
        reaper.SetCurrentBPM = function(_, bpm)
          state.bpm = bpm
          __test_command("bpm:" .. bpm)
        end
        reaper.SetTempoTimeSigMarker = function(_, _, _, _, _, bpm, numerator, denominator)
          state.bpm, state.numerator, state.denominator = bpm, numerator, denominator
          __test_command("signature:" .. numerator .. "/" .. denominator)
        end
        reaper.CSurf_OnPlayRateChange = function(rate)
          state.playrate = rate
          __test_command("playrate:" .. rate)
        end
        reaper.UpdateArrange = function() __test_command("update_arrange") end
        reaper.UpdateTimeline = function() __test_command("update_timeline") end

        reaper.Undo_CanUndo2 = function() return state.history[#state.history] or "" end
        reaper.Undo_CanRedo2 = function() return state.redo[#state.redo] or "" end
        reaper.Undo_OnStateChangeEx2 = function(_, label)
          __test_undo(label)
          state.history[#state.history + 1] = label
          state.redo = {}
        end
        reaper.Undo_OnStateChange2 = function(_, label)
          __test_undo("items:" .. label)
          state.history[#state.history + 1] = "items:" .. label
          state.redo = {}
        end
        reaper.Undo_BeginBlock = function() end
        reaper.Undo_EndBlock = function(label)
          __test_undo(label)
          state.history[#state.history + 1] = label
          state.redo = {}
        end
        state.dirty = 0
        reaper.IsProjectDirty = function() return state.dirty or 0 end
        reaper.EnumProjects = function(idx)
          if idx == -1 then return 0, _G.__test_project_path or "" end
          return 0, ""
        end
        local function write_fake_rpp(path)
          local f = io.open(path, "w")
          if f then f:write("<REAPER_PROJECT 0.1>\n>\n"); f:close(); return true end
          return false
        end
        reaper.Main_openProject = function(path)
          local clean = tostring(path):gsub("^noprompt:", "")
          _G.__test_project_path = clean
          state.dirty = 0
          __test_command("open:" .. path)
        end
        reaper.Main_SaveProject = function()
          local _, cur = reaper.EnumProjects(-1, "")
          __test_command("save:" .. tostring(cur))
          if cur and cur ~= "" then write_fake_rpp(cur) end
          state.dirty = 0
        end
        reaper.Main_SaveProjectEx = function(_, path, options)
          __test_command("save_ex:" .. options .. ":" .. path)
          if write_fake_rpp(path) then
            state.dirty = 0
            if options == 8 then _G.__test_project_path = path end
          end
        end
        reaper.Main_OnCommand = function(command)
          __test_command("action:" .. command)
          if command == 1007 then state.play_state = 1
          elseif command == 1016 then state.play_state = 0
          elseif command == 1008 then state.play_state = state.play_state ~ 2
          elseif command == 1013 then state.play_state = 5
          elseif command == 1068 then state.repeat_on = 1 - state.repeat_on
          elseif command == 40364 then state.metronome = 1 - state.metronome
          elseif command == 40309 then state.ripple = 0
          elseif command == 40310 then state.ripple = 1
          elseif command == 40311 then state.ripple = 2
          elseif command == 40026 then
            local _, cur = reaper.EnumProjects(-1, "")
            if cur and cur ~= "" then
              local f = io.open(cur, "w"); if f then f:write("<REAPER_PROJECT 0.1>\n"); f:close() end
            end
            state.dirty = 0
          elseif command == 40023 or command == 41223
              or command == 41644 or command == 42230 then
            -- Native action: its observable command is sufficient here.
          elseif command == 40029 then
            local label = table.remove(state.history)
            if label then state.redo[#state.redo + 1] = label end
          elseif command == 40030 then
            local label = table.remove(state.redo)
            if label then state.history[#state.history + 1] = label end
          else error("unexpected action " .. command) end
        end
        "#,
    )
    .exec()?;
    lua.load(SCRIPT)
        .set_name("@stainless_reaper_mcp_bridge.lua")
        .exec()?;
    Ok((lua, undo_log, command_log))
}

fn item_mutation_lua(root: &Path) -> mlua::Result<(Lua, SharedLog, SharedLog)> {
    let (lua, undo_log, command_log) = mutation_lua(root)?;
    lua.load(
        r#"
        local state = __test_state
        state.time_start, state.time_end = 0.0, 0.0
        state.loop_start, state.loop_end = 0.0, 0.0
        state.next_item_id, state.next_take_id = 500, 700
        state.items = {
          {
            id = 201, track_id = 101, D_POSITION = 1.0, D_LENGTH = 4.0,
            D_VOL = 1.0, B_MUTE = 0.0, D_FADEINLEN = 0.0, D_FADEOUTLEN = 0.0,
            I_CUSTOMCOLOR = 0.0, selected = false,
            takes = {{ id = 301, name = "Source", is_midi = false, active = true,
              D_PITCH = 0.0, D_PLAYRATE = 1.0, source = 401 }},
          },
        }

        local function item_by_id(id)
          for _, item in ipairs(state.items) do if item.id == id then return item end end
        end
        local function track_index(track_id)
          for index, track in ipairs(state.tracks) do
            if track.id == track_id then return index - 1 end
          end
          return math.huge
        end
        local function sort_items()
          table.sort(state.items, function(left, right)
            local left_track, right_track = track_index(left.track_id), track_index(right.track_id)
            if left_track == right_track then
              if left.D_POSITION == right.D_POSITION then return left.id < right.id end
              return left.D_POSITION < right.D_POSITION
            end
            return left_track < right_track
          end)
        end
        local function take_by_id(id)
          for _, item in ipairs(state.items) do
            for index, take in ipairs(item.takes) do
              if take.id == id then return item, take, index end
            end
          end
        end
        local function active_take(item)
          for _, take in ipairs(item.takes) do if take.active then return take end end
        end
        local function new_item(track_id, position, length, is_midi)
          state.next_item_id = state.next_item_id + 1
          state.next_take_id = state.next_take_id + 1
          local item = {
            id = state.next_item_id, track_id = track_id, D_POSITION = position,
            D_LENGTH = length, D_VOL = 1.0, B_MUTE = 0.0, D_FADEINLEN = 0.0,
            D_FADEOUTLEN = 0.0, I_CUSTOMCOLOR = 0.0, selected = false, takes = {},
          }
          item.takes[1] = { id = state.next_take_id, name = is_midi and "MIDI" or "Take",
            is_midi = is_midi, active = true, D_PITCH = 0.0, D_PLAYRATE = 1.0,
            source = is_midi and nil or 401 }
          state.items[#state.items + 1] = item
          sort_items()
          return item
        end

        reaper.CountMediaItems = function(_) sort_items() return #state.items end
        reaper.GetMediaItem = function(_, index) sort_items()
          local item = state.items[index + 1] return item and item.id or nil end
        reaper.CountSelectedMediaItems = function()
          local count = 0
          for _, item in ipairs(state.items) do if item.selected then count = count + 1 end end
          return count
        end
        reaper.GetSelectedMediaItem = function(_, index)
          local found = 0
          for _, item in ipairs(state.items) do
            if item.selected then
              if found == index then return item.id end
              found = found + 1
            end
          end
        end
        reaper.GetMediaItemTrack = function(id) return assert(item_by_id(id)).track_id end
        reaper.IsMediaItemSelected = function(id) return assert(item_by_id(id)).selected end
        reaper.SetMediaItemSelected = function(id, selected)
          assert(item_by_id(id)).selected = selected
          __test_command("item_select:" .. id .. ":" .. tostring(selected))
        end
        reaper.SelectAllMediaItems = function(_, selected)
          for _, item in ipairs(state.items) do item.selected = selected end
          __test_command("select_all_items:" .. tostring(selected))
        end
        reaper.GetMediaItemInfo_Value = function(id, key) return assert(item_by_id(id))[key] end
        reaper.SetMediaItemInfo_Value = function(id, key, value)
          assert(item_by_id(id))[key] = value
          sort_items()
          __test_command("item:" .. id .. ":" .. key .. ":" .. tostring(value))
        end
        reaper.CountTrackMediaItems = function(track_id)
          local count = 0
          for _, item in ipairs(state.items) do if item.track_id == track_id then count = count + 1 end end
          return count
        end
        reaper.GetTrackMediaItem = function(track_id, index)
          sort_items()
          local found = 0
          for _, item in ipairs(state.items) do
            if item.track_id == track_id then
              if found == index then return item.id end
              found = found + 1
            end
          end
        end
        reaper.GetActiveTake = function(id)
          local take = active_take(assert(item_by_id(id))) return take and take.id or nil
        end
        reaper.CountTakes = function(id) return #assert(item_by_id(id)).takes end
        reaper.GetTake = function(id, index)
          local take = assert(item_by_id(id)).takes[index + 1] return take and take.id or nil
        end
        reaper.TakeIsMIDI = function(id) local _, take = take_by_id(id) return take.is_midi end
        reaper.GetTakeName = function(id) local _, take = take_by_id(id) return take.name end
        reaper.GetSetMediaItemTakeInfo_String = function(id, key, value, set)
          local _, take = take_by_id(id) assert(key == "P_NAME")
          if set then take.name = value __test_command("take_name:" .. value) end
          return true, take.name
        end
        reaper.GetMediaItemTakeInfo_Value = function(id, key)
          local _, take = take_by_id(id) return take[key] or 0.0
        end
        reaper.SetMediaItemTake_Source = function(id, source)
          local _, take = take_by_id(id) take.source = source
          __test_command("take_source:" .. id .. ":" .. source)
        end
        reaper.GetMediaItemTake_Source = function(id) local _, take = take_by_id(id) return take.source end
        reaper.GetMediaSourceParent = function(_) return nil end
        reaper.GetMediaSourceFileName = function(_, _) return [[C:\fixtures\source.wav]] end
        reaper.SetActiveTake = function(id)
          local item, selected = take_by_id(id)
          for _, take in ipairs(item.takes) do take.active = take == selected end
          __test_command("active_take:" .. id)
        end
        reaper.AddTakeToMediaItem = function(id)
          local item = assert(item_by_id(id))
          state.next_take_id = state.next_take_id + 1
          for _, take in ipairs(item.takes) do take.active = false end
          local take = { id = state.next_take_id, name = "Empty", is_midi = false,
            active = true, D_PITCH = 0.0, D_PLAYRATE = 1.0 }
          item.takes[#item.takes + 1] = take
          __test_command("add_take:" .. id .. ":" .. take.id)
          return take.id
        end
        reaper.DeleteTrackMediaItem = function(_, id)
          for index, item in ipairs(state.items) do
            if item.id == id then table.remove(state.items, index)
              __test_command("delete_item:" .. id) return end
          end
          error("unknown item " .. id)
        end
        reaper.MoveMediaItemToTrack = function(id, track_id)
          assert(item_by_id(id)).track_id = track_id sort_items()
          __test_command("move_item_track:" .. id .. ":" .. track_id)
        end
        reaper.SplitMediaItem = function(id, position)
          local item = assert(item_by_id(id))
          if position <= item.D_POSITION or position >= item.D_POSITION + item.D_LENGTH then return nil end
          state.next_item_id = state.next_item_id + 1
          local right = {
            id = state.next_item_id, track_id = item.track_id, D_POSITION = position,
            D_LENGTH = item.D_POSITION + item.D_LENGTH - position, D_VOL = item.D_VOL,
            B_MUTE = item.B_MUTE, D_FADEINLEN = 0.0, D_FADEOUTLEN = item.D_FADEOUTLEN,
            I_CUSTOMCOLOR = item.I_CUSTOMCOLOR, selected = false, takes = item.takes,
          }
          item.D_LENGTH = position - item.D_POSITION
          state.items[#state.items + 1] = right sort_items()
          __test_command("split:" .. id .. ":" .. position)
          return right.id
        end
        reaper.AddMediaItemToTrack = function(track_id)
          local item = new_item(track_id, 0.0, 4.0, false)
          item.takes = {}
          __test_command("add_item:" .. item.id)
          return item.id
        end
        reaper.GetItemStateChunk = function(id)
          local item = assert(item_by_id(id))
          return true, item.chunk or "<ITEM\nGUID {original-guid}\nIGUID {original-take}\nPOOLEDEVTS {original-pool}\n>"
        end
        reaper.SetItemStateChunk = function(id, chunk)
          assert(item_by_id(id)).chunk = chunk __test_command("item_chunk:" .. id .. ":" .. chunk) return true
        end
        reaper.CreateNewMIDIItemInProj = function(track_id, position, finish)
          local item = new_item(track_id, position, finish - position, true)
          __test_command("create_midi:" .. item.id) return item.id
        end
        reaper.PCM_Source_CreateFromFile = function(path)
          __test_command("open_source:" .. path) return 901
        end
        reaper.GetMediaSourceLength = function(_) return 2.5, false end
        reaper.PCM_Source_Destroy = function(_) __test_command("destroy_source") end
        reaper.TimeMap2_timeToQN = function(_, time) return time * 2 end
        reaper.TimeMap2_QNToTime = function(_, qn) return qn / 2 end
        reaper.PreventUIRefresh = function(_) end
        reaper.GetSet_LoopTimeRange = function(set, loop, start_time, end_time)
          if loop then
            if set then state.loop_start, state.loop_end = start_time, end_time
              __test_command("loop:" .. start_time .. ":" .. end_time) end
            return state.loop_start, state.loop_end
          end
          if set then state.time_start, state.time_end = start_time, end_time
            __test_command("time:" .. start_time .. ":" .. end_time) end
          return state.time_start, state.time_end
        end

        local previous_action = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(command, ...)
          if command == 40129 then
            for _, item in ipairs(state.items) do
              if item.selected then
                for index, take in ipairs(item.takes) do
                  if take.active then table.remove(item.takes, index) break end
                end
                if item.takes[1] then item.takes[1].active = true end
              end
            end
            __test_command("action:" .. command)
          elseif command == 40296 or command == 40297 then
            for _, track in ipairs(state.tracks) do track.selected = command == 40296 end
            __test_command("action:" .. command)
          elseif command == 40375 then
            if state.cursor < 2.0 then state.cursor = 2.0
            elseif state.cursor < 3.5 then state.cursor = 3.5
            else state.cursor = 5.0 end
            __test_command("action:" .. command)
          else
            previous_action(command, ...)
          end
        end
        "#,
    )
    .exec()?;
    Ok((lua, undo_log, command_log))
}

fn tick(lua: &Lua) -> mlua::Result<()> {
    lua.globals()
        .get::<Function>("__unified_test_deferred")?
        .call::<()>(())
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn call_lua_with_options(
    lua: &Lua,
    root: &Path,
    command: &str,
    args: Value,
    dry_run: bool,
    undo_label: Option<&str>,
) -> Value {
    let mut request = BridgeRequest::new(command, args);
    request.dry_run = dry_run;
    request.undo_label = undo_label.map(str::to_owned);
    fs::write(
        root.join("inbox").join(format!("{}.json", request.id)),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    tick(lua).unwrap();
    read_json(&root.join("outbox").join(format!("{}.json", request.id)))
}

fn call_lua(lua: &Lua, root: &Path, command: &str, args: Value) -> Value {
    call_lua_with_options(lua, root, command, args, false, None)
}

fn dry_run_lua(lua: &Lua, root: &Path, command: &str, args: Value, undo_label: &str) -> Value {
    call_lua_with_options(lua, root, command, args, true, Some(undo_label))
}

#[test]
fn lua_read_only_handlers_cover_project_transport_and_track_details() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();

    let info = call_lua(&lua, temp.path(), "project.get_info", json!({}));
    assert_eq!(info["ok"], true);
    assert_eq!(info["data"]["name"], "offline-test.rpp");
    assert_eq!(info["data"]["path"], r"C:\offline-media");
    assert_eq!(info["data"]["file_path"], "");
    assert_eq!(info["data"]["sample_rate"], 48_000);
    assert_eq!(info["data"]["bpm"], 120.0);
    assert_eq!(info["data"]["track_count"], 1);

    let overview = call_lua(&lua, temp.path(), "project.get_overview", json!({}));
    assert_eq!(overview["data"]["name"], "offline-test.rpp");
    assert_eq!(overview["data"]["change_count"], 7);
    assert_eq!(overview["data"]["regions"], json!([]));
    assert_eq!(
        overview["data"]["selection"]["selected_track_indices"],
        json!([0])
    );
    assert_eq!(
        overview["data"]["selection"]["selected_item_indices"],
        json!([])
    );
    assert_eq!(
        overview["data"]["selection"]["time_selection"],
        json!({"start": 1.0, "end": 3.0, "length": 2.0})
    );

    let transport = call_lua(&lua, temp.path(), "transport.get_state", json!({}));
    assert_eq!(
        transport["data"],
        json!({
            "play_state": 0,
            "playing": false,
            "paused": false,
            "recording": false,
            "position": 12.5,
            "cursor_position": 12.5,
            "play_position": 12.5,
            "bpm": 120.0,
            "time_sig_num": 4,
            "time_sig_den": 4,
            "repeating": false,
            "playrate": 1.0,
            "project_length": 0.0,
        })
    );

    let all = call_lua(&lua, temp.path(), "track.get_all", json!({}));
    assert_eq!(all["data"]["track_count"], 1);
    let track = &all["data"]["tracks"][0];
    assert_eq!(track["index"], 0);
    assert_eq!(track["name"], "Drums");
    assert_eq!(track["volume"], 0.5);
    assert_eq!(track["pan"], -0.25);
    assert_eq!(track["armed"], true);
    assert_eq!(track["selected"], true);
    assert_eq!(track["channel_count"], 2);
    assert_eq!(track["sample_filenames"], json!([]));
    assert_eq!(track["send_count"], 0);
    assert_eq!(track["receive_count"], 0);

    let detail = call_lua(
        &lua,
        temp.path(),
        "track.get_info",
        json!({"track_index": 0}),
    );
    assert_eq!(detail["data"]["name"], "Drums");
    assert_eq!(detail["data"]["fx_chain"], json!([]));
    let selected = call_lua(
        &lua,
        temp.path(),
        "selection.get_selected_tracks",
        json!({}),
    );
    assert_eq!(selected["data"]["selected_count"], 1);
    assert_eq!(selected["data"]["tracks"][0]["name"], "Drums");
    let changes = call_lua(&lua, temp.path(), "project.get_change_count", json!({}));
    assert_eq!(changes["data"], json!({"change_count": 7}));

    let missing = call_lua(
        &lua,
        temp.path(),
        "track.get_info",
        json!({"track_index": 9}),
    );
    assert_eq!(missing["ok"], false);
    assert!(
        missing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Track not found (index 9)")
    );
}

#[test]
fn lua_read_only_handlers_cover_items_markers_and_fx() {
    let temp = tempfile::tempdir().unwrap();
    let lua = detailed_lua(temp.path()).unwrap();

    let items = call_lua(&lua, temp.path(), "item.get_all", json!({}));
    assert_eq!(items["ok"], true);
    assert_eq!(items["data"]["total_items"], 2);
    assert_eq!(items["data"]["returned"], 2);
    assert_eq!(items["data"]["truncated"], false);
    let item = &items["data"]["items"][0];
    assert_eq!(item["index"], 0);
    assert_eq!(item["track_index"], 0);
    assert_eq!(item["position"], 2.0);
    assert_eq!(item["length"], 4.0);
    assert_eq!(item["name"], "Verse take");
    assert_eq!(item["source_file"], r"C:\samples\Verse_120bpm.wav");
    assert_eq!(item["source_filename"], "Verse_120bpm.wav");
    assert_eq!(item["selected"], true);
    assert_eq!(item["pitch"], -1.0);
    assert_eq!(item["playrate"], 1.25);
    assert_eq!(item["fade_in"], 0.1);
    assert_eq!(item["fade_out"], 0.2);

    let detail = call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 0}));
    assert_eq!(&detail["data"], item);
    let takes = call_lua(
        &lua,
        temp.path(),
        "item.take_list",
        json!({"item_index": 0}),
    );
    assert_eq!(takes["data"]["count"], 1);
    assert_eq!(takes["data"]["takes"][0]["name"], "Verse take");
    assert_eq!(takes["data"]["takes"][0]["is_active"], true);
    assert_eq!(takes["data"]["takes"][0]["is_midi"], false);

    let markers = call_lua(&lua, temp.path(), "marker.get_all", json!({}));
    assert_eq!(markers["data"]["count"], 2);
    assert_eq!(markers["data"]["returned"], 2);
    assert_eq!(markers["data"]["truncated"], false);
    assert_eq!(markers["data"]["markers"][0]["name"], "Intro");
    assert_eq!(markers["data"]["markers"][1]["is_region"], true);
    assert_eq!(markers["data"]["markers"][1]["position"], 2.0);
    assert_eq!(markers["data"]["markers"][1]["region_end"], 6.0);
    let capped = call_lua(
        &lua,
        temp.path(),
        "marker.get_all",
        json!({"max_results": 1}),
    );
    assert_eq!(capped["data"]["returned"], 1);
    assert_eq!(capped["data"]["truncated"], true);

    let tempo = call_lua(&lua, temp.path(), "tempo.list_markers", json!({}));
    assert_eq!(tempo["data"]["count"], 1);
    assert_eq!(tempo["data"]["markers"][0]["bpm"], 120.0);
    assert_eq!(tempo["data"]["markers"][0]["time_sig_num"], 4);
    assert_eq!(tempo["data"]["markers"][0]["time_sig_denom"], 4);

    let chain = call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index": 0}));
    assert_eq!(chain["data"]["fx_count"], 1);
    assert_eq!(chain["data"]["instrument_index"], 0);
    assert_eq!(chain["data"]["fx_chain"][0]["name"], "VST3: Test EQ");
    assert_eq!(chain["data"]["fx_chain"][0]["preset"], "Default");
    let master = call_lua(
        &lua,
        temp.path(),
        "fx.get_chain",
        json!({"track_index": -1}),
    );
    assert_eq!(master["ok"], true);

    let params = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0}),
    );
    assert_eq!(params["data"]["param_count"], 3);
    assert_eq!(params["data"]["params_shown"], 1);
    assert_eq!(params["data"]["params_skipped"], 2);
    assert_eq!(params["data"]["params"][0]["name"], "Gain");
    assert_eq!(params["data"]["params"][0]["display"], "-6 dB");

    let preset = call_lua(
        &lua,
        temp.path(),
        "fx.get_preset",
        json!({"track_index": 0, "fx_index": 0}),
    );
    assert_eq!(preset["data"]["preset"], "Default");
    assert_eq!(preset["data"]["preset_index"], 0);
    assert_eq!(preset["data"]["total_presets"], 2);
    let instrument = call_lua(
        &lua,
        temp.path(),
        "fx.get_instrument",
        json!({"track_index": 0}),
    );
    assert_eq!(instrument["data"]["instrument_index"], 0);
    assert_eq!(instrument["data"]["params"].as_array().unwrap().len(), 1);

    let pins = call_lua(
        &lua,
        temp.path(),
        "fx.get_pin_mappings",
        json!({"track_index": 0, "fx_index": 0}),
    );
    assert_eq!(pins["data"]["track_index"], 0);
    assert_eq!(pins["data"]["inputs"][0]["track_channels"], json!([1, 2]));
    assert_eq!(pins["data"]["inputs"][0]["low32_raw"], 3);
    assert_eq!(pins["data"]["outputs"][0]["high32_raw"], 0);

    let instruments = call_lua(&lua, temp.path(), "track.get_instruments", json!({}));
    assert_eq!(instruments["data"]["track_count"], 2);
    assert_eq!(
        instruments["data"]["tracks"][0]["instrument"],
        "VST3: Test EQ"
    );
    assert_eq!(instruments["data"]["tracks"][0]["item_count"], 2);

    let missing_item = call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 9}));
    assert_eq!(missing_item["ok"], false);
    assert_eq!(missing_item["error"]["message"], "Item not found");
    let bad_limit = call_lua(&lua, temp.path(), "item.get_all", json!({"max_results": 0}));
    assert_eq!(bad_limit["ok"], false);
    let missing_fx = call_lua(
        &lua,
        temp.path(),
        "fx.get_preset",
        json!({"track_index": 0, "fx_index": 9}),
    );
    assert_eq!(missing_fx["ok"], false);
    assert_eq!(
        missing_fx["error"]["message"],
        "fx_index 9 out of range (chain has 1)"
    );
}

#[test]
fn lua_read_only_handlers_cover_midi_routing_and_envelopes() {
    let temp = tempfile::tempdir().unwrap();
    let lua = detailed_lua(temp.path()).unwrap();

    let sends = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}));
    assert_eq!(sends["ok"], true);
    assert_eq!(sends["data"]["send_count"], 1);
    assert_eq!(sends["data"]["receive_count"], 0);
    let send = &sends["data"]["sends"][0];
    assert_eq!(send["dest_track_index"], 1);
    assert_eq!(send["dest_track_name"], "Aux");
    assert_eq!(send["volume"], 0.5);
    assert_eq!(send["pan"], -0.25);
    assert_eq!(send["midi_source_channel"], 0);
    assert_eq!(send["midi_dest_channel"], 0);
    assert_eq!(send["midi_enabled"], true);
    assert_eq!(send["send_mode"]["name"], "pre_fader_post_fx");
    assert_eq!(send["audio"]["source_channel_raw"], 2);
    assert_eq!(send["audio"]["interpreted"], "3/4 -> 1/2");

    let routing = call_lua(&lua, temp.path(), "send.get_routing_diagram", json!({}));
    assert_eq!(routing["data"]["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(
        routing["data"]["tracks"][0]["sends"][0]["dest_track_index"],
        1
    );
    assert_eq!(
        routing["data"]["tracks"][1]["receives"][0]["source_track_index"],
        0
    );
    assert_eq!(
        routing["data"]["tracks"][1]["receives"][0]["source_track_name"],
        "Drums"
    );

    let notes = call_lua(
        &lua,
        temp.path(),
        "midi.get_notes",
        json!({"item_index": 1}),
    );
    assert_eq!(notes["ok"], true);
    assert_eq!(notes["data"]["note_count"], 2);
    assert_eq!(notes["data"]["notes_returned"], 2);
    assert_eq!(notes["data"]["truncated"], false);
    assert_eq!(notes["data"]["notes"][0]["pitch"], 60);
    assert_eq!(notes["data"]["notes"][0]["velocity"], 100);
    assert_eq!(notes["data"]["notes"][0]["start"], 1.0);
    assert_eq!(notes["data"]["notes"][0]["end"], 2.0);
    assert_eq!(notes["data"]["notes"][0]["duration"], 1.0);
    assert_eq!(notes["data"]["notes"][0]["selected"], true);
    assert_eq!(notes["data"]["notes"][1]["pitch"], 64);
    assert_eq!(notes["data"]["notes"][1]["channel"], 1);
    assert_eq!(notes["data"]["notes"][1]["muted"], true);
    let capped = call_lua(
        &lua,
        temp.path(),
        "midi.get_notes",
        json!({"item_index": 1, "max_results": 1}),
    );
    assert_eq!(capped["data"]["notes_returned"], 1);
    assert_eq!(capped["data"]["truncated"], true);

    let events = call_lua(
        &lua,
        temp.path(),
        "midi.count_events",
        json!({"item_index": 1}),
    );
    assert_eq!(
        events["data"],
        json!({"notes": 2, "ccs": 3, "text_sysex": 1})
    );
    let names = call_lua(&lua, temp.path(), "midi.get_note_names", json!({}));
    assert_eq!(names["data"]["reference"]["C4"], 60);
    assert_eq!(names["data"]["sharps"]["C#4"], 61);
    let programs = call_lua(
        &lua,
        temp.path(),
        "midi.list_programs",
        json!({"track_index": 0}),
    );
    assert_eq!(programs["data"]["supplier"], "VST3: Test EQ");
    assert_eq!(programs["data"]["count"], 2);
    assert_eq!(programs["data"]["programs"][1]["name"], "Lead");
    let no_programs = call_lua(
        &lua,
        temp.path(),
        "midi.list_programs",
        json!({"track_index": 1}),
    );
    assert_eq!(no_programs["data"]["count"], 0);
    assert_eq!(no_programs["data"]["supplier"], Value::Null);

    let envelope_args = json!({
        "track_index": 0,
        "envelope_name": "Volume",
        "fx_index": -1,
        "param_index": -1,
        "max_results": 2000,
    });
    let envelope = call_lua(&lua, temp.path(), "envelope.get_points", envelope_args);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["data"]["total_points"], 2);
    assert_eq!(envelope["data"]["returned"], 2);
    assert_eq!(envelope["data"]["points"][0]["value"], 0.5);
    assert_eq!(envelope["data"]["points"][1]["value"], 1.0);
    assert_eq!(envelope["data"]["points"][1]["shape"], 1);
    assert_eq!(envelope["data"]["points"][1]["selected"], true);
    let pan = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({
            "track_index": 0,
            "envelope_name": "Pan",
            "fx_index": -1,
            "param_index": -1,
            "max_results": 1,
        }),
    );
    assert_eq!(pan["data"]["points"][0]["value"], -0.5);
    assert_eq!(pan["data"]["returned"], 1);
    assert_eq!(pan["data"]["truncated"], true);
    let fx_envelope = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({
            "track_index": 0,
            "envelope_name": "Volume",
            "fx_index": 0,
            "param_index": 0,
            "max_results": 2000,
        }),
    );
    assert_eq!(fx_envelope["ok"], true);
    assert_eq!(fx_envelope["data"]["points"][0]["value"], 0.5);

    let audio_item = call_lua(
        &lua,
        temp.path(),
        "midi.get_notes",
        json!({"item_index": 0}),
    );
    assert_eq!(audio_item["ok"], false);
    assert_eq!(audio_item["error"]["message"], "Item is not a MIDI item");
    let missing_envelope = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({
            "track_index": 0,
            "envelope_name": "Mute",
            "fx_index": -1,
            "param_index": -1,
            "max_results": 2000,
        }),
    );
    assert_eq!(missing_envelope["ok"], true, "{missing_envelope}");
    assert_eq!(missing_envelope["data"]["envelope_exists"], false);
    assert_eq!(missing_envelope["data"]["count"], 0);
    assert_eq!(missing_envelope["data"]["points"], json!([]));
}

#[test]
fn lua_read_only_handlers_cover_project_metadata_selection_and_mixer() {
    let temp = tempfile::tempdir().unwrap();
    let scripts = temp.path().join("resource/Scripts/nested");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(
        temp.path().join("resource/Scripts/main.lua"),
        "-- @description Main utility\n",
    )
    .unwrap();
    fs::write(scripts.join("about.eel"), "// @about About utility\n").unwrap();
    fs::write(scripts.join("ignored.txt"), "not a ReaScript").unwrap();

    let templates = temp.path().join("templates");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("Beta.template"), "beta").unwrap();
    fs::write(templates.join("Alpha.template"), "alpha").unwrap();
    fs::write(templates.join("ignored.txt"), "ignored").unwrap();

    let lua = detailed_lua(temp.path()).unwrap();
    let notes = call_lua(&lua, temp.path(), "project.get_notes", json!({}));
    assert_eq!(notes["data"], json!({"notes": "Project notes body"}));
    let metadata = call_lua(&lua, temp.path(), "project.get_metadata", json!({}));
    assert_eq!(metadata["data"]["raw"], "ID3:TIT2;VORBIS:ARTIST;UNKNOWN:X");
    assert_eq!(
        metadata["data"]["tags_present"],
        json!(["ID3:TIT2", "VORBIS:ARTIST", "UNKNOWN:X"])
    );
    assert_eq!(
        metadata["data"]["fields_set"],
        json!({"title": true, "author": true})
    );
    let notes_info = call_lua(&lua, temp.path(), "project.get_notes_info", json!({}));
    assert_eq!(
        notes_info["data"],
        json!({"title": "Test song", "author": "Test composer"})
    );
    let api = lua.globals().get::<mlua::Table>("reaper").unwrap();
    api.set(
        "GetSetProjectInfo_String",
        lua.create_function(
            |_, (_project, key, _value, _set): (i32, String, String, bool)| {
                Ok((
                    true,
                    match key.as_str() {
                        "PROJECT_TITLE" => "Test song",
                        "PROJECT_AUTHOR" => "Test composer",
                        _ => "",
                    },
                ))
            },
        )
        .unwrap(),
    )
    .unwrap();
    let empty_metadata = call_lua(&lua, temp.path(), "project.get_metadata", json!({}));
    assert_eq!(empty_metadata["data"]["fields_set"], json!([]));

    let time = call_lua(&lua, temp.path(), "selection.get_time", json!({}));
    assert_eq!(time["data"]["start"], 1.0);
    assert_eq!(time["data"]["end"], 3.0);
    assert_eq!(time["data"]["length"], 2.0);
    assert_eq!(
        time["data"]["time_selection"],
        json!({"start": 1.0, "end": 3.0, "length": 2.0})
    );
    assert_eq!(time["data"]["loop_selection"]["length"], 2.0);
    let selected = call_lua(&lua, temp.path(), "selection.get_selected_items", json!({}));
    assert_eq!(selected["data"]["selected_count"], 2);
    assert_eq!(selected["data"]["items"][0]["index"], 0);
    assert_eq!(selected["data"]["items"][1]["index"], 1);

    let mixer = call_lua(&lua, temp.path(), "track.get_mixer_state", json!({}));
    assert_eq!(mixer["data"]["track_count"], 2, "{mixer}");
    assert_eq!(mixer["data"]["tracks"][0]["i"], 0);
    assert!(
        (mixer["data"]["tracks"][0]["vol_db"].as_f64().unwrap() + 6.020599913279624).abs() < 1e-12
    );
    assert_eq!(mixer["data"]["tracks"][0]["fx_bypassed"], false);
    let peak = call_lua(
        &lua,
        temp.path(),
        "track.get_peak",
        json!({"track_index": 0}),
    );
    assert_eq!(peak["data"]["peak_l_linear"], 0.5);
    assert_eq!(peak["data"]["peak_r_linear"], 0.25);
    assert!((peak["data"]["peak_l_db"].as_f64().unwrap() + 6.020599913279624).abs() < 1e-12);
    assert_eq!(peak["data"]["peak_max_db"], peak["data"]["peak_l_db"]);

    let scripts = call_lua(&lua, temp.path(), "script.list", json!({}));
    assert_eq!(scripts["data"]["success"], true);
    assert_eq!(scripts["data"]["count"], 2);
    assert_eq!(scripts["data"]["scripts"][0]["path"], "main.lua");
    assert_eq!(scripts["data"]["scripts"][0]["description"], "Main utility");
    assert_eq!(scripts["data"]["scripts"][1]["path"], "nested/about.eel");
    assert_eq!(
        scripts["data"]["scripts"][1]["description"],
        "About utility"
    );
    let filtered = call_lua(
        &lua,
        temp.path(),
        "script.list",
        json!({"filter": "NESTED"}),
    );
    assert_eq!(filtered["data"]["count"], 1);
    assert_eq!(filtered["data"]["scripts"][0]["path"], "nested/about.eel");

    let templates = call_lua(
        &lua,
        temp.path(),
        "track.template_list",
        json!({"path": templates.to_string_lossy()}),
    );
    assert_eq!(templates["data"]["count"], 2);
    assert_eq!(templates["data"]["templates"], json!(["Alpha", "Beta"]));
    assert_eq!(
        templates["data"]["path"].as_str(),
        temp.path().join("templates").to_str()
    );
}

#[test]
fn lua_read_only_handlers_cover_composite_analysis_and_fx_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let lua = detailed_lua(temp.path()).unwrap();
    let api = lua.globals().get::<mlua::Table>("reaper").unwrap();
    api.set(
        "GetMediaItem",
        lua.create_function(|_, (_project, index): (i32, i64)| {
            Ok((0..=3).contains(&index).then_some(201 + index))
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "GetMediaItemInfo_Value",
        lua.create_function(|_, (item, key): (i64, String)| {
            let offset = item - 201;
            Ok(match key.as_str() {
                "D_POSITION" => [3.0, 1.0, 2.0, 4.0][offset as usize],
                "D_LENGTH" => [0.1, 0.2, 0.5, 1.2][offset as usize],
                "D_VOL" => 1.0,
                _ => 0.0,
            })
        })
        .unwrap(),
    )
    .unwrap();

    let chops = call_lua(
        &lua,
        temp.path(),
        "analysis.chop_set",
        json!({"item_indices": "[3,0,2,1,9]"}),
    );
    assert_eq!(chops["ok"], true);
    assert_eq!(chops["data"]["total_chops"], 4);
    assert_eq!(
        chops["data"]["by_class"],
        json!({"hit": 1, "staccato": 1, "syllable": 1, "sustain": 1})
    );
    assert_eq!(chops["data"]["average_duration_sec"], 0.5);
    assert_eq!(chops["data"]["total_span_sec"], 4.2);
    assert_eq!(
        chops["data"]["chops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|chop| chop["item_index"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 2, 0, 3]
    );
    assert_eq!(chops["data"]["errors"][0]["item_index"], 9);
    assert_eq!(
        chops["data"]["errors"][0]["error"],
        "[COMMAND_FAILED (2000)] Item not found"
    );
    assert!(
        chops["data"]["hint"]
            .as_str()
            .unwrap()
            .starts_with("4 chops, 1 hit / 1 staccato / 1 syllable / 1 sustain.")
    );
    let invalid = call_lua(
        &lua,
        temp.path(),
        "analysis.chop_set",
        json!({"item_indices": "[]"}),
    );
    assert_eq!(invalid["ok"], false);
    assert_eq!(
        invalid["error"]["message"],
        "item_indices length must be 1-200"
    );

    api.set(
        "GetMediaItem",
        lua.create_function(|_, (_project, index): (i32, i64)| {
            Ok(match index {
                0 => Some(201_i64),
                1 => Some(202_i64),
                _ => None,
            })
        })
        .unwrap(),
    )
    .unwrap();
    api.set(
        "GetMediaItemInfo_Value",
        lua.create_function(|_, (_item, key): (i64, String)| {
            Ok(match key.as_str() {
                "D_POSITION" => 2.0,
                "D_LENGTH" => 4.0,
                "D_VOL" => 0.5,
                _ => 0.0,
            })
        })
        .unwrap(),
    )
    .unwrap();
    let score = call_lua(&lua, temp.path(), "analysis.score", json!({}));
    assert_eq!(score["ok"], true);
    assert_eq!(score["data"]["success"], true);
    assert_eq!(score["data"]["tracks_analyzed"], 1);
    assert_eq!(
        score["data"]["analysis_range"],
        json!({"start": 0.0, "end": 6.0})
    );
    let track = &score["data"]["tracks"][0];
    assert_eq!(track["note_count"], 2);
    assert_eq!(track["pitch_range"], json!([60, 64]));
    assert_eq!(track["avg_pitch"], 62);
    assert_eq!(track["vel_range"], json!([90, 100]));
    assert_eq!(track["avg_vel"], 95);
    assert_eq!(track["avg_dur"], 1.0);
    assert_eq!(track["time_span"], 3.0);
    let empty = call_lua(
        &lua,
        temp.path(),
        "analysis.score",
        json!({"tracks": "[1]", "start_time": 0.0, "end_time": -1.0}),
    );
    assert_eq!(empty["data"]["tracks_analyzed"], 0);
    assert_eq!(empty["data"]["tracks"], json!([]));

    let preferences = json!({"eq": "VST3: ReaEQ", "reverb": "Missing"});
    let inventory = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "", "full_list": false, "user_overrides": preferences}),
    );
    assert_eq!(inventory["ok"], true);
    assert_eq!(inventory["data"].get("all_installed"), None);
    assert_eq!(inventory["data"]["installed_fx_count"], 6);
    assert_eq!(inventory["data"]["best_eq"], "VST3: ReaEQ");
    assert_eq!(
        inventory["data"]["best_compressor"],
        "VST3: FabFilter Pro-C 2"
    );
    assert_eq!(
        inventory["data"]["best_reverb"],
        "VST3: Valhalla VintageVerb"
    );
    assert_eq!(inventory["data"]["best_limiter"], "VST3: ReaLimit");
    assert_eq!(inventory["data"]["best_deesser"], Value::Null);
    assert_eq!(
        inventory["data"]["racks_detected"],
        json!(["VST3: StudioRack"])
    );
    assert_eq!(inventory["data"]["suite"], "fabfilter");
    assert_eq!(inventory["data"]["user_overrides"], preferences);
    let category = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": " EQ ", "full_list": false, "user_overrides": preferences}),
    );
    assert_eq!(category["data"]["category"], "eq");
    assert_eq!(category["data"]["best"], "VST3: ReaEQ");
    assert_eq!(
        category["data"]["available"],
        json!(["VST3: FabFilter Pro-Q 3", "VST3: ReaEQ"])
    );
    assert_eq!(category["data"]["user_override"], "VST3: ReaEQ");
    let missing_override = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "gate", "full_list": false, "user_overrides": {}}),
    );
    assert_eq!(missing_override["data"]["best"], Value::Null);
    assert_eq!(missing_override["data"]["user_override"], Value::Null);
    assert_eq!(missing_override["data"]["available"], json!([]));
    let unknown = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "unknown", "full_list": false, "user_overrides": {}}),
    );
    assert_eq!(unknown["ok"], false);
    assert!(
        unknown["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown category 'unknown'")
    );

    let api = lua.globals().get::<mlua::Table>("reaper").unwrap();
    api.set(
        "EnumInstalledFX",
        lua.create_function(|_, index: i64| {
            Ok(if index < 151 {
                (true, format!("Plugin {index:03}"), format!("id-{index}"))
            } else {
                (false, String::new(), String::new())
            })
        })
        .unwrap(),
    )
    .unwrap();
    let default_compact = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "", "full_list": false, "user_overrides": {}}),
    );
    assert!(default_compact["data"].get("all_installed").is_none());
    assert_eq!(default_compact["data"]["installed_fx_count"], 151);
    let capped = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "", "include_all_installed": true, "full_list": false, "user_overrides": {}}),
    );
    assert_eq!(
        capped["data"]["all_installed"].as_array().unwrap().len(),
        150
    );
    assert_eq!(capped["data"]["all_installed_truncated"], true);
    assert_eq!(capped["data"]["all_installed_total"], 151);
    assert_eq!(capped["data"]["user_overrides"], json!({}));
    let full = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "", "full_list": true, "user_overrides": {}}),
    );
    assert_eq!(full["data"]["all_installed"].as_array().unwrap().len(), 151);
    assert_eq!(full["data"].get("all_installed_truncated"), None);
}

#[test]
fn lua_rejects_a_fractional_track_index() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    let response = call_lua(
        &lua,
        temp.path(),
        "track.get_info",
        json!({"track_index": 0.5}),
    );
    assert_eq!(response["ok"], false);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("non-negative integer")
    );
}

#[test]
fn lua_writes_heartbeat_and_executes_ping() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    let heartbeat = read_json(&temp.path().join("heartbeat.json"));
    assert_eq!(heartbeat["protocol_version"], 4);
    assert_eq!(heartbeat["bridge_version"], "0.1.0");
    assert_eq!(heartbeat["project_name"], "offline-test.rpp");
    assert_eq!(heartbeat["project_file_path"], "");
    assert_eq!(heartbeat["project_path"], r"C:\offline-media");
    assert_eq!(heartbeat["project_change_count"], 7);
    assert_eq!(heartbeat["track_count"], 1);
    assert_eq!(heartbeat["item_count"], 0);
    assert_eq!(heartbeat["play_state"], 0);
    assert_eq!(heartbeat["edit_cursor_seconds"], 12.5);
    assert_eq!(heartbeat["project_length_seconds"], 0.0);

    let request = BridgeRequest::new("bridge.ping", json!({}));
    fs::write(
        temp.path()
            .join("inbox")
            .join(format!("{}.json", request.id)),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    tick(&lua).unwrap();

    let response = read_json(
        &temp
            .path()
            .join("outbox")
            .join(format!("{}.json", request.id)),
    );
    assert_eq!(response["ok"], true);
    assert_eq!(response["id"], request.id.to_string());
    assert_eq!(response["data"], json!({"pong": true, "source": "lua"}));
    assert!(
        !temp
            .path()
            .join("processing")
            .join(format!("{}.json", request.id))
            .exists()
    );
}

#[test]
fn lua_rejects_unknown_commands_and_a_second_instance() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    let request = BridgeRequest::new("not.implemented", json!({}));
    fs::write(
        temp.path()
            .join("inbox")
            .join(format!("{}.json", request.id)),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    tick(&lua).unwrap();
    let response = read_json(
        &temp
            .path()
            .join("outbox")
            .join(format!("{}.json", request.id)),
    );
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "UNKNOWN_COMMAND");

    let lock_before = fs::read_to_string(temp.path().join("bridge.lock")).unwrap();
    let lua2 = start_lua(temp.path()).expect("second bridge must exit quietly without error dialog");
    assert!(
        lua2.globals()
            .get::<Option<Function>>("__unified_test_deferred")
            .unwrap()
            .is_none(),
        "second instance must not register a defer loop"
    );
    let lock_after = fs::read_to_string(temp.path().join("bridge.lock")).unwrap();
    assert_eq!(lock_before, lock_after, "second instance must not overwrite live lock");
}

#[tokio::test]
async fn rust_request_crosses_the_real_lua_bridge_and_returns() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let lua_thread = thread::spawn(move || -> Result<(), String> {
        let lua = start_lua(&root).map_err(|error| error.to_string())?;
        ready_tx.send(()).map_err(|error| error.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let has_request = fs::read_dir(root.join("inbox"))
                .map_err(|error| error.to_string())?
                .filter_map(|entry| entry.ok())
                .any(|entry| {
                    entry
                        .path()
                        .extension()
                        .is_some_and(|value| value == "json")
                });
            if has_request {
                tick(&lua).map_err(|error| error.to_string())?;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("Lua did not receive the Rust request".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    });
    ready_rx.recv().unwrap();

    let client = BridgeClient::with_root(temp.path().to_path_buf());
    let response = client
        .execute(BridgeRequest::new("bridge.ping", json!({})))
        .await
        .unwrap();
    assert!(response.ok);
    assert_eq!(response.data, Some(json!({"pong": true, "source": "lua"})));
    lua_thread.join().unwrap().unwrap();
    assert!(
        !temp
            .path()
            .join("outbox")
            .join(format!("{}.json", response.id))
            .exists()
    );
}

#[test]
fn lua_replies_with_a_structured_error_for_bad_json() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    let id = Uuid::new_v4();
    fs::write(temp.path().join("inbox").join(format!("{id}.json")), b"{").unwrap();
    tick(&lua).unwrap();
    let response = read_json(&temp.path().join("outbox").join(format!("{id}.json")));
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["code"], "BAD_JSON");
    assert_eq!(response["error"]["retryable"], false);
}

#[test]
fn all_mutating_handlers_dry_run_without_writing_or_creating_undo() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    let template_path = temp.path().join("Lead.template");
    let template_text = template_path.to_string_lossy().into_owned();
    fs::write(
        &template_path,
        "<TRACK\nTRACKID {original-template}\nNAME Lead\n>",
    )
    .unwrap();
    let requests = [
        ("project.new", json!({})),
        ("project.open", json!({"path": "C:\\test.rpp"})),
        ("project.save", json!({})),
        ("project.save_as", json!({"path": "C:\\test.rpp"})),
        ("project.backup", json!({"path": "C:\\test-backup.rpp"})),
        (
            "project.export_audio",
            json!({
                "render_dir": "C:\\mixes", "render_pattern": "mix.wav",
                "format_code": "evaw", "source": "master", "track_indices": [],
            }),
        ),
        (
            "track.delete_batch",
            json!({"entries": r#"[{"track_indices":[0,1]}]"#}),
        ),
        ("track.freeze", json!({"track_index": 0})),
        ("track.unfreeze", json!({"track_index": 0})),
        (
            "track.template_save",
            json!({"track_index": 0, "name": "Lead", "path": template_text.clone()}),
        ),
        (
            "track.template_apply",
            json!({"track_index": 0, "name": "Lead", "path": template_text.clone()}),
        ),
        (
            "track.template_delete",
            json!({"name": "Lead", "path": template_text.clone()}),
        ),
        ("project.undo", json!({"steps": 2})),
        ("project.redo", json!({"steps": 2})),
        ("project.undo_group", json!({})),
        ("project.set_notes", json!({"notes": "draft"})),
        ("project.set_metadata", json!({"title": "Song"})),
        ("project.set_notes_info", json!({"title": "Song"})),
        ("project.set_grid", json!({"grid_division": 0.5})),
        ("project.set_ripple_mode", json!({"mode": 2})),
        ("transport.play", json!({})),
        ("transport.stop", json!({})),
        ("transport.pause", json!({})),
        ("transport.record", json!({})),
        ("transport.set_position", json!({"seconds": 4.0})),
        ("transport.set_bpm", json!({"bpm": 128.0})),
        (
            "transport.set_time_signature",
            json!({"numerator": 3, "denominator": 8}),
        ),
        ("transport.toggle_repeat", json!({})),
        ("transport.toggle_metronome", json!({})),
        ("transport.set_playrate", json!({"rate": 1.5})),
        ("track.create", json!({"index": -1, "name": "Lead"})),
        ("track.rename", json!({"track_index": 0, "name": "Lead"})),
        (
            "track.set_volume",
            json!({"track_index": 0, "volume_db": -6.0}),
        ),
        ("track.set_pan", json!({"track_index": 0, "pan": -0.5})),
        ("track.set_mute", json!({"track_index": 0, "mute": true})),
        ("track.set_solo", json!({"track_index": 0, "solo": true})),
        (
            "track.set_record_arm",
            json!({"track_index": 0, "arm": true}),
        ),
        (
            "track.set_color",
            json!({"track_index": 0, "r": 10, "g": 20, "b": 30}),
        ),
        (
            "track.select",
            json!({"track_index": 0, "selected": true, "exclusive": true}),
        ),
        (
            "track.set_input",
            json!({"track_index": 0, "input_index": -1}),
        ),
        (
            "track.set_folder",
            json!({"track_index": 0, "folder_depth": 1}),
        ),
    ];
    for (command, args) in requests {
        let response = dry_run_lua(&lua, temp.path(), command, args, "MCP: dry-run-test");
        assert_eq!(response["ok"], true, "{command}: {response}");
        assert_eq!(response["data"]["dry_run"], true);
        assert_eq!(response["data"]["command"], command);
        assert_eq!(response["data"]["undo_label"], "MCP: dry-run-test");
    }
    assert!(undo_log.borrow().is_empty());
    assert!(command_log.borrow().is_empty());
    assert_eq!(
        call_lua(&lua, temp.path(), "project.get_notes", json!({}))["data"]["notes"],
        ""
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "track.get_all", json!({}))["data"]["track_count"],
        2
    );
}

#[test]
fn lua_project_mutations_read_back_and_follow_undo_policy() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();

    let notes = call_lua(
        &lua,
        temp.path(),
        "project.set_notes",
        json!({"notes": "Project notes v2"}),
    );
    assert_eq!(notes["ok"], true);
    assert_eq!(notes["data"]["notes"], "Project notes v2");
    assert!(undo_log.borrow().is_empty());

    let metadata = call_lua(
        &lua,
        temp.path(),
        "project.set_metadata",
        json!({"title": "Song", "author": "Composer", "album": ""}),
    );
    assert_eq!(metadata["ok"], true);
    assert_eq!(metadata["data"]["written"]["title"], "Song");
    assert_eq!(metadata["data"]["written"]["author"], "Composer");
    assert!(
        metadata["data"]["tags_present_after"]
            .as_str()
            .unwrap()
            .contains("ID3:TIT2")
    );

    let notes_info = call_lua(
        &lua,
        temp.path(),
        "project.set_notes_info",
        json!({"title": "Notes title", "author": "Notes author"}),
    );
    assert_eq!(notes_info["ok"], true);
    assert_eq!(
        notes_info["data"]["notes_info"],
        json!({"title": "Notes title", "author": "Notes author"})
    );

    let grid = call_lua(
        &lua,
        temp.path(),
        "project.set_grid",
        json!({"grid_division": 0.5}),
    );
    assert_eq!(grid["data"], json!({"grid_division": 0.5}));
    let ripple = call_lua(
        &lua,
        temp.path(),
        "project.set_ripple_mode",
        json!({"mode": 2}),
    );
    assert_eq!(ripple["data"], json!({"success": true, "mode": 2}));
    assert_eq!(
        undo_log.borrow().as_slice(),
        ["MCP: project_set_metadata", "MCP: project_set_notes_info"]
    );
}

#[test]
fn lua_file_operations_export_and_freeze_avoid_extra_undo_steps() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();

    let root_str = temp.path().to_string_lossy().replace('\\', "/");
    let opened_path = format!("{root_str}/opened.rpp");
    let saved_path = format!("{root_str}/saved.rpp");
    let backup_path = format!("{root_str}/backup.rpp");
    fs::write(&opened_path, "<REAPER_PROJECT 0.1>\n>\n").unwrap();
    for (command, args) in [
        ("project.new", json!({})),
        ("project.open", json!({"path": opened_path})),
        ("project.save", json!({})),
        ("project.save_as", json!({"path": saved_path})),
        ("project.backup", json!({"path": backup_path})),
    ] {
        let response = call_lua(&lua, temp.path(), command, args);
        assert_eq!(response["ok"], true, "{command}: {response}");
    }
    let export = call_lua(
        &lua,
        temp.path(),
        "project.export_audio",
        json!({
            "render_dir": "C:\\mixes", "render_pattern": "mix.wav",
            "format_code": "evaw", "source": "master", "track_indices": [],
        }),
    );
    assert_eq!(export["ok"], true);
    assert_eq!(export["data"]["rendered"], true);
    assert_eq!(export["data"]["readback"]["render_file"], "C:\\mixes");
    assert_eq!(export["data"]["readback"]["render_pattern"], "mix.wav");
    assert_eq!(export["data"]["readback"]["render_format"], "evaw");

    let stems = call_lua(
        &lua,
        temp.path(),
        "project.export_audio",
        json!({
            "render_dir": "C:\\mixes", "render_pattern": "$track",
            "format_code": "calf", "source": "stems", "track_indices": [1, 0, 1],
        }),
    );
    assert_eq!(stems["ok"], true);
    assert_eq!(stems["data"]["selected_track_count"], 2);
    assert_eq!(stems["data"]["sent"]["render_settings"], 3);

    lua.load(
        r#"
        local state = __test_state
        local one_item = { id = 8101, track_id = 101, D_POSITION = 1.0, D_LENGTH = 2.0, B_MUTE = 0.0 }
        reaper.CountTrackMediaItems = function(tr) return tr == 101 and 1 or 0 end
        reaper.GetTrackMediaItem = function(tr, ii) return (tr == 101 and ii == 0) and 8101 or nil end
        reaper.GetMediaItemInfo_Value = function(_, key) return one_item[key] or 0.0 end
        reaper.GetActiveTake = function(id) return 9101 end
        local prev_mc = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(command, ...)
          if command == 41223 or command == 41644 then
            for _, tr in ipairs(state.tracks) do
              if tr.selected then
                tr.I_FREEZECOUNT = math.max(0, (tr.I_FREEZECOUNT or 0) + (command == 41223 and 1 or -1))
              end
            end
          end
          prev_mc(command, ...)
        end
        "#,
    )
    .exec()
    .unwrap();
    let refused = call_lua(&lua, temp.path(), "track.freeze", json!({"track_index": 0}));
    assert_eq!(refused["ok"], false, "missing allow_disk_write must refuse freeze");
    for (command, args) in [
        (
            "track.freeze",
            json!({"track_index": 0, "allow_disk_write": true}),
        ),
        ("track.unfreeze", json!({"track_index": 0})),
    ] {
        let response = call_lua(&lua, temp.path(), command, args);
        assert_eq!(response["ok"], true, "{command}: {response}");
    }
    assert!(undo_log.borrow().is_empty());
    let commands = command_log.borrow();
    assert!(commands.iter().any(|entry| entry == "action:40023"));
    assert!(
        commands
            .iter()
            .any(|entry| entry == &format!("open:{opened_path}"))
    );
    assert!(
        commands
            .iter()
            .any(|entry| entry == &format!("save_ex:8:{saved_path}"))
    );
    assert!(
        commands
            .iter()
            .any(|entry| entry == &format!("save_ex:0:{backup_path}"))
    );
    assert!(commands.iter().any(|entry| entry == "action:42230"));
    assert!(commands.iter().any(|entry| entry == "action:41223"));
    assert!(commands.iter().any(|entry| entry == "action:41644"));
}

#[test]
fn lua_project_open_avoids_unsaved_changes_modal_dialogs() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    let next_path = temp
        .path()
        .join("next.rpp")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(&next_path, "<REAPER_PROJECT 0.1>\n>\n").unwrap();
    lua.load("__test_state.dirty = 1; _G.__test_project_path = ''")
        .exec()
        .unwrap();

    let no_flag = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": next_path}),
    );
    assert_eq!(no_flag["ok"], false, "{no_flag}");
    assert!(
        no_flag["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("UNSAVED_CHANGES"),
        "{no_flag}"
    );

    let cancel = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": next_path, "on_unsaved_changes": "cancel"}),
    );
    assert_eq!(cancel["ok"], false, "{cancel}");
    assert!(
        !command_log.borrow().iter().any(|c| c.starts_with("open:")),
        "blocked project.open must not call Main_openProject"
    );

    let discard = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": next_path, "on_unsaved_changes": "discard"}),
    );
    assert_eq!(discard["ok"], true, "{discard}");
    assert!(
        command_log
            .borrow()
            .iter()
            .any(|c| c == &format!("open:noprompt:{next_path}")),
        "discard must use Main_openProject noprompt:"
    );

    lua.load("__test_state.dirty = 1; _G.__test_project_path = ''")
        .exec()
        .unwrap();
    let save = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": next_path, "on_unsaved_changes": "save"}),
    );
    assert_eq!(save["ok"], true, "{save}");
    assert!(
        command_log
            .borrow()
            .iter()
            .any(|c| c.starts_with("save_ex:8:")),
        "save on untitled project must write a safety copy without dialog"
    );

    let bad_mode = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": next_path, "on_unsaved_changes": "bogus"}),
    );
    assert_eq!(bad_mode["ok"], false);
}

#[test]
fn lua_track_delete_batch_resolves_original_indices_and_records_one_undo_step() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    let response = call_lua_with_options(
        &lua,
        temp.path(),
        "track.delete_batch",
        json!({"entries": r#"[{"track_index":0},{"track_indices":[1,0]}]"#}),
        false,
        Some("MCP: track_delete_batch"),
    );
    assert_eq!(response["ok"], true);
    assert_eq!(response["data"]["deleted"], 2);
    assert_eq!(response["data"]["remaining_tracks"], 0);
    assert_eq!(
        response["data"]["deleted_tracks"],
        json!([
            {"track_index": 0, "name": "Drums"},
            {"track_index": 1, "name": "Bass"},
        ])
    );
    assert_eq!(undo_log.borrow().as_slice(), ["MCP: track_delete_batch"]);
}

#[test]
fn lua_track_templates_round_trip_reguid_and_delete() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    let path = temp.path().join("Lead.template");
    let path_text = path.to_string_lossy().into_owned();
    let saved = call_lua(
        &lua,
        temp.path(),
        "track.template_save",
        json!({"track_index": 0, "name": "Lead", "path": path_text}),
    );
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["data"]["name"], "Lead");
    assert!(path.exists());
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("TRACKID {original-101}")
    );

    let applied = call_lua_with_options(
        &lua,
        temp.path(),
        "track.template_apply",
        json!({"track_index": 1, "name": "Lead", "path": path.to_string_lossy()}),
        false,
        Some("MCP: track_template_apply"),
    );
    assert_eq!(applied["ok"], true);
    let state = lua.globals().get::<mlua::Table>("__test_state").unwrap();
    let tracks = state.get::<mlua::Table>("tracks").unwrap();
    let bass = tracks.get::<mlua::Table>(2).unwrap();
    let chunk = bass.get::<String>("chunk").unwrap();
    assert!(chunk.contains("TRACKID {new-guid-1}"), "{chunk}");
    assert!(!chunk.contains("original-101"));
    assert_eq!(
        undo_log.borrow().as_slice(),
        [
            "items:MCP: track_template_apply",
            "MCP: track_template_apply"
        ]
    );

    let deleted = call_lua(
        &lua,
        temp.path(),
        "track.template_delete",
        json!({"name": "Lead", "path": path.to_string_lossy()}),
    );
    assert_eq!(deleted["ok"], true);
    assert_eq!(deleted["data"]["deleted"], "Lead");
    assert!(!path.exists());
}

#[test]
fn lua_transport_mutations_change_state_and_only_tempo_commands_create_undo() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();

    let play = call_lua(&lua, temp.path(), "transport.play", json!({}));
    assert_eq!(play["data"]["playing"], true);
    let pause = call_lua(&lua, temp.path(), "transport.pause", json!({}));
    assert_eq!(pause["data"]["paused"], true);
    let stop = call_lua(&lua, temp.path(), "transport.stop", json!({}));
    assert_eq!(stop["data"]["play_state"], 0);
    let record = call_lua(&lua, temp.path(), "transport.record", json!({}));
    assert_eq!(record["data"]["recording"], true);
    call_lua(&lua, temp.path(), "transport.stop", json!({}));

    let position = call_lua(
        &lua,
        temp.path(),
        "transport.set_position",
        json!({"seconds": 7.25}),
    );
    assert_eq!(position["data"]["position"], 7.25);
    let bpm = call_lua(
        &lua,
        temp.path(),
        "transport.set_bpm",
        json!({"bpm": 128.0}),
    );
    assert_eq!(bpm["data"]["bpm"], 128.0);
    let signature = call_lua(
        &lua,
        temp.path(),
        "transport.set_time_signature",
        json!({"numerator": 3, "denominator": 8}),
    );
    assert_eq!(signature["data"]["time_sig_num"], 3);
    assert_eq!(signature["data"]["time_sig_den"], 8);
    assert_eq!(signature["data"]["bpm"], 128.0);
    let repeat = call_lua(&lua, temp.path(), "transport.toggle_repeat", json!({}));
    assert_eq!(repeat["data"]["repeating"], true);
    let metronome = call_lua(&lua, temp.path(), "transport.toggle_metronome", json!({}));
    assert_eq!(metronome["data"]["metronome_enabled"], true);
    let playrate = call_lua(
        &lua,
        temp.path(),
        "transport.set_playrate",
        json!({"rate": 1.5}),
    );
    assert_eq!(playrate["data"]["playrate"], 1.5);
    assert_eq!(
        undo_log.borrow().as_slice(),
        [
            "MCP: transport_set_bpm",
            "MCP: transport_set_time_signature"
        ]
    );
}

#[test]
fn lua_track_mutations_create_rename_read_back_and_create_named_undo_steps() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();

    let created = call_lua_with_options(
        &lua,
        temp.path(),
        "track.create",
        json!({"index": -1, "name": "Lead"}),
        false,
        Some("MCP: track_create Lead"),
    );
    assert_eq!(created["ok"], true);
    assert_eq!(created["data"]["index"], 2);
    assert_eq!(created["data"]["name"], "Lead");
    let renamed = call_lua(
        &lua,
        temp.path(),
        "track.rename",
        json!({"track_index": 2, "name": "Vox"}),
    );
    assert_eq!(renamed["data"]["name"], "Vox");

    let volume = call_lua(
        &lua,
        temp.path(),
        "track.set_volume",
        json!({"track_index": 2, "volume_db": -6.0}),
    );
    assert!((volume["data"]["volume_db"].as_f64().unwrap() + 6.0).abs() < 1e-9);
    let pan = call_lua(
        &lua,
        temp.path(),
        "track.set_pan",
        json!({"track_index": 2, "pan": -0.5}),
    );
    assert_eq!(pan["data"]["pan"], -0.5);
    let mute = call_lua(
        &lua,
        temp.path(),
        "track.set_mute",
        json!({"track_index": 2, "mute": true}),
    );
    assert_eq!(mute["data"]["mute"], true);
    let solo = call_lua(
        &lua,
        temp.path(),
        "track.set_solo",
        json!({"track_index": 2, "solo": true}),
    );
    assert_eq!(solo["data"]["solo"], true);
    let arm = call_lua(
        &lua,
        temp.path(),
        "track.set_record_arm",
        json!({"track_index": 2, "arm": true}),
    );
    assert_eq!(arm["data"]["armed"], true);
    let color = call_lua(
        &lua,
        temp.path(),
        "track.set_color",
        json!({"track_index": 2, "r": 10, "g": 20, "b": 30}),
    );
    assert_eq!(color["data"]["color_r"], 10);
    assert_eq!(color["data"]["color_g"], 20);
    assert_eq!(color["data"]["color_b"], 30);
    let selected = call_lua(
        &lua,
        temp.path(),
        "track.select",
        json!({"track_index": 2, "selected": true, "exclusive": true}),
    );
    assert_eq!(selected["data"]["selected"], true);
    let input = call_lua(
        &lua,
        temp.path(),
        "track.set_input",
        json!({"track_index": 2, "input_index": -1}),
    );
    assert_eq!(input["data"]["input_index"], 6112);
    let folder = call_lua(
        &lua,
        temp.path(),
        "track.set_folder",
        json!({"track_index": 2, "folder_depth": 1}),
    );
    assert_eq!(folder["data"]["folder_depth"], 1);

    assert_eq!(undo_log.borrow().len(), 10);
    assert_eq!(undo_log.borrow()[0], "MCP: track_create Lead");
    assert_eq!(undo_log.borrow()[1], "MCP: track_rename");
    assert_eq!(undo_log.borrow()[8], "MCP: track_set_input");
    assert_eq!(undo_log.borrow()[9], "MCP: track_set_folder");
}

#[test]
fn lua_undo_redo_and_group_walk_the_expected_history_without_new_undo_points() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    let state = lua.globals().get::<mlua::Table>("__test_state").unwrap();
    state
        .set(
            "history",
            lua.create_sequence_from(["first", "second"]).unwrap(),
        )
        .unwrap();
    let undone = call_lua(&lua, temp.path(), "project.undo", json!({"steps": 2}));
    assert_eq!(undone["data"]["undone"], "second");
    assert_eq!(undone["data"]["undone_steps"], json!(["second", "first"]));
    assert_eq!(undone["data"]["steps_undone"], 2);
    assert_eq!(undone["data"]["next_redo"], "first");
    let redone = call_lua(&lua, temp.path(), "project.redo", json!({"steps": 1}));
    assert_eq!(redone["data"]["redone"], "first");
    assert_eq!(redone["data"]["next_undo"], "first");
    assert_eq!(redone["data"]["next_redo"], "second");

    state
        .set(
            "history",
            lua.create_sequence_from([
                "other",
                "MCP: engine_mix#7 > fx_add",
                "MCP: engine_mix#7 > track_rename",
            ])
            .unwrap(),
        )
        .unwrap();
    state
        .set(
            "redo",
            lua.create_sequence_from(Vec::<String>::new()).unwrap(),
        )
        .unwrap();
    let group = call_lua(&lua, temp.path(), "project.undo_group", json!({}));
    assert_eq!(group["ok"], true);
    assert_eq!(group["data"]["group"], "engine_mix");
    assert_eq!(group["data"]["steps_undone"], 2);
    assert_eq!(group["data"]["next_undo"], "other");
    assert!(undo_log.borrow().is_empty());

    let invalid_group = call_lua(&lua, temp.path(), "project.undo_group", json!({}));
    assert_eq!(invalid_group["ok"], false);
    assert!(
        invalid_group["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Use project_undo instead")
    );
}

#[test]
fn lua_item_and_selection_dry_runs_have_no_project_or_selection_side_effects() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = item_mutation_lua(temp.path()).unwrap();
    let requests = [
        (
            "item.select",
            json!({"item_index": 0, "selected": true, "exclusive": true}),
        ),
        ("item.split", json!({"item_index": 0, "position": 2.0})),
        (
            "item.split_at_positions",
            json!({"item_index": 0, "positions": "[2,3]"}),
        ),
        ("item.split_at_transients", json!({"item_index": 0})),
        (
            "item.duplicate",
            json!({"item_index": 0, "count": 2, "spacing_sec": 0.5}),
        ),
        ("item.delete", json!({"item_index": 0})),
        ("item.move", json!({"item_index": 0, "new_position": 0.5})),
        (
            "item.move_to_track",
            json!({"item_index": 0, "dest_track_index": 1}),
        ),
        ("item.set_length", json!({"item_index": 0, "length": 3.0})),
        (
            "item.set_volume",
            json!({"item_index": 0, "volume_db": -6.0}),
        ),
        ("item.set_mute", json!({"item_index": 0, "mute": true})),
        (
            "item.set_fade",
            json!({"item_index": 0, "fade_in": 0.1, "fade_out": 0.2}),
        ),
        (
            "item.insert_media",
            json!({"track_index": 0, "path": "C:\\fixture.wav", "position": 6.0}),
        ),
        (
            "item.create_midi",
            json!({"track_index": 0, "position": 6.0, "length": 2.0}),
        ),
        (
            "item.apply_batch",
            json!({"entries": r#"[{"item_index":0,"volume_db":-3},{"item_index":0,"delete":true}]"#}),
        ),
        (
            "item.take_set_active",
            json!({"item_index": 0, "take_index": 0}),
        ),
        ("item.take_add", json!({"item_index": 0})),
        ("item.take_delete_active", json!({"item_index": 0})),
        ("selection.set_time", json!({"start": 1.0, "end": 2.0})),
        ("selection.set_loop", json!({"start": 1.0, "end": 2.0})),
        ("selection.select_all_items", json!({})),
        ("selection.deselect_all_items", json!({})),
        ("selection.select_all_tracks", json!({})),
        ("selection.deselect_all_tracks", json!({})),
    ];
    for (command, args) in requests {
        let response = dry_run_lua(&lua, temp.path(), command, args, "MCP: item-dry-run");
        assert_eq!(response["ok"], true, "{command}: {response}");
        assert_eq!(response["data"]["dry_run"], true, "{command}: {response}");
        assert_eq!(response["data"]["command"], command);
    }
    assert!(undo_log.borrow().is_empty());
    assert!(command_log.borrow().is_empty());
    let unchanged = call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 0}));
    assert_eq!(unchanged["data"]["position"], 1.0);
    assert_eq!(unchanged["data"]["length"], 4.0);
    assert_eq!(unchanged["data"]["selected"], false);
}

#[test]
fn lua_item_mutations_preserve_identity_order_and_native_readback() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = item_mutation_lua(temp.path()).unwrap();

    let length = call_lua_with_options(
        &lua,
        temp.path(),
        "item.set_length",
        json!({"item_index": 0, "length": 3.0}),
        false,
        Some("MCP: item_set_length"),
    );
    assert_eq!(length["data"]["length"], 3.0);
    let volume = call_lua(
        &lua,
        temp.path(),
        "item.set_volume",
        json!({"item_index": 0, "volume_db": -6.0}),
    );
    assert_eq!(volume["ok"], true, "{volume}");
    assert!((volume["data"]["volume_db"].as_f64().unwrap() + 6.0).abs() < 0.01);
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "item.set_mute",
            json!({"item_index": 0, "mute": true})
        )["data"]["mute"],
        true
    );
    let fades = call_lua(
        &lua,
        temp.path(),
        "item.set_fade",
        json!({"item_index": 0, "fade_in": 0.1, "fade_out": 0.2}),
    );
    assert_eq!(fades["data"]["fade_in"], 0.1);
    assert_eq!(fades["data"]["fade_out"], 0.2);

    let split = call_lua(
        &lua,
        temp.path(),
        "item.split_at_positions",
        json!({"item_index": 0, "positions": "[2.0,3.0,99.0]"}),
    );
    assert_eq!(split["ok"], true, "{split}");
    assert_eq!(split["data"]["splits_made"], 2);
    assert_eq!(split["data"]["chops_total"], 3);
    let first_chop = split["data"]["chops"][0]["item_index"].as_i64().unwrap();
    let duplicated = call_lua(
        &lua,
        temp.path(),
        "item.duplicate",
        json!({"item_index": first_chop, "count": 2, "spacing_sec": 0.25}),
    );
    assert_eq!(duplicated["ok"], true, "{duplicated}");
    assert_eq!(duplicated["data"]["copies_created"], 2);
    let clones = duplicated["data"]["clones"].as_array().unwrap();
    let identities: Vec<i64> = clones
        .iter()
        .map(|clone| clone["item_index"].as_i64().unwrap())
        .collect();
    assert_ne!(identities[0], identities[1]);
    let chunks_are_independent = lua
        .load(
            r#"
        local chunks = {}
        for _, item in ipairs(__test_state.items) do
          if item.chunk then
            if chunks[item.chunk] then return false end
            chunks[item.chunk] = true
            if not item.chunk:find("{new%-guid%-", 1, false) then return false end
          end
        end
        return true
        "#,
        )
        .eval::<bool>()
        .unwrap();
    assert!(chunks_are_independent);

    let entries = json!([
        {"item_index": first_chop, "position": 0.75, "volume_db": -3.0},
        {"item_index": identities[1], "delete": true},
        {"item_index": identities[0], "delete": true},
    ])
    .to_string();
    let applied = call_lua_with_options(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({"entries": entries}),
        false,
        Some("MCP: items_apply"),
    );
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["data"]["applied"], 3);
    assert_eq!(applied["data"]["errors"].as_array().unwrap().len(), 0);
    let remaining = call_lua(
        &lua,
        temp.path(),
        "item.get_all",
        json!({"track_index": -1, "max_results": 20}),
    );
    assert_eq!(remaining["data"]["total_items"], 3);
    assert_eq!(remaining["data"]["items"][0]["position"], 0.75);
    let deleted = call_lua(&lua, temp.path(), "item.delete", json!({"item_index": 0}));
    assert_eq!(deleted["data"]["remaining_items"], 2);

    let created = call_lua(
        &lua,
        temp.path(),
        "item.create_midi",
        json!({"track_index": 0, "position": 8.0, "length": 2.0}),
    );
    assert_eq!(created["data"]["is_midi"], true);
    let inserted = call_lua(
        &lua,
        temp.path(),
        "item.insert_media",
        json!({"track_index": 1, "path": "C:\\fixture.wav", "position": 10.0}),
    );
    assert_eq!(inserted["ok"], true, "{inserted}");
    assert_eq!(inserted["data"]["length"], 2.5);
    let moved = call_lua(
        &lua,
        temp.path(),
        "item.move",
        json!({"item_index": inserted["data"]["index"], "new_position": 9.0}),
    );
    assert_eq!(moved["data"]["position"], 9.0);
    let moved_track = call_lua(
        &lua,
        temp.path(),
        "item.move_to_track",
        json!({"item_index": moved["data"]["index"], "dest_track_index": 0}),
    );
    assert_eq!(moved_track["data"]["track_index"], 0);

    let take_item = created["data"]["index"].as_i64().unwrap();
    let added = call_lua(
        &lua,
        temp.path(),
        "item.take_add",
        json!({"item_index": take_item}),
    );
    assert_eq!(added["data"]["new_take_index"], 1);
    let active = call_lua(
        &lua,
        temp.path(),
        "item.take_set_active",
        json!({"item_index": take_item, "take_index": 0}),
    );
    assert_eq!(active["data"]["active_take"], 0);
    let take_deleted = call_lua(
        &lua,
        temp.path(),
        "item.take_delete_active",
        json!({"item_index": take_item}),
    );
    assert_eq!(take_deleted["data"]["remaining_takes"], 1);

    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "selection.set_time",
            json!({"start": 1.0, "end": 2.5})
        )["data"]["length"],
        1.5
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "selection.set_loop",
            json!({"start": 2.0, "end": 4.0})
        )["data"]["loop_end"],
        4.0
    );
    assert!(call_lua(&lua, temp.path(), "selection.select_all_items", json!({}))["data"]["selected_count"].as_i64().unwrap() >= 1);
    assert_eq!(
        call_lua(&lua, temp.path(), "selection.deselect_all_items", json!({}))["data"]["selected_count"],
        0
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "selection.select_all_tracks", json!({}))["data"]["selected_count"],
        2
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "selection.deselect_all_tracks",
            json!({})
        )["data"]["selected_count"],
        0
    );
    let restored = call_lua(
        &lua,
        temp.path(),
        "internal.restore_selection",
        json!({"time_start": 0.0, "time_end": 0.0, "loop_start": 0.0, "loop_end": 0.0, "cursor": 0.0}),
    );
    assert_eq!(restored["ok"], true);
    assert_eq!(restored["data"]["time_start"], 0.0);
    assert_eq!(restored["data"]["time_end"], 0.0);
    assert_eq!(restored["data"]["loop_end"], 0.0);
    assert_eq!(restored["data"]["cursor"], 0.0);
    let invalid_restore = call_lua(
        &lua,
        temp.path(),
        "internal.restore_selection",
        json!({"time_start": 2.0, "time_end": 1.0, "loop_start": 0.0, "loop_end": 0.0, "cursor": 0.0}),
    );
    assert_eq!(invalid_restore["ok"], false);
    let selected = call_lua(
        &lua,
        temp.path(),
        "item.select",
        json!({"item_index": 0, "selected": true, "exclusive": true}),
    );
    assert_eq!(selected["data"]["selected"], true);
    assert!(
        undo_log
            .borrow()
            .iter()
            .any(|label| label == "MCP: items_apply")
    );
    assert!(
        undo_log
            .borrow()
            .iter()
            .any(|label| label == "MCP: item_set_length")
    );
}

#[test]
fn lua_midi_mutations_validate_dry_run_and_read_back_notes_and_cc() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.midi_item = { id = 501, D_POSITION = 0.0, D_LENGTH = 4.0, D_VOL = 1.0,
          B_MUTE = 0.0, D_FADEINLEN = 0.0, D_FADEOUTLEN = 0.0, I_CUSTOMCOLOR = 0.0,
          selected = false }
        state.midi_notes = {{ selected = false, muted = false, start_ppq = 110.0,
          end_ppq = 480.0, channel = 0, pitch = 60, velocity = 100 }}
        state.midi_ccs = {{ selected = false, muted = false, ppq = 0.0,
          chanmsg = 0xB0, channel = 0, msg2 = 1, msg3 = 20 }}
        reaper.GetMediaItem = function(_, index)
          return index == 0 and state.midi_item.id or nil
        end
        reaper.GetActiveTake = function(item) return item == 501 and 777 or nil end
        reaper.TakeIsMIDI = function(take) return take == 777 end
        reaper.GetTakeName = function(_) return "MIDI fixture" end
        reaper.GetMediaItemTakeInfo_Value = function(_, key)
          if key == "D_PITCH" then return 0.0 end
          if key == "D_PLAYRATE" then return 1.0 end
          return 0.0
        end
        reaper.GetMediaItemTrack = function(item) return item == 501 and 101 or nil end
        reaper.GetMediaItemInfo_Value = function(item, key)
          assert(item == 501)
          return state.midi_item[key]
        end
        reaper.IsMediaItemSelected = function(item)
          assert(item == 501)
          return state.midi_item.selected
        end
        reaper.MIDI_GetPPQPosFromProjTime = function(_, seconds) return seconds * 960 end
        reaper.MIDI_GetProjTimeFromPPQPos = function(_, ppq) return ppq / 960 end
        reaper.MIDI_CountEvts = function(_) return 0, #state.midi_notes, #state.midi_ccs, 0 end
        reaper.MIDI_GetNote = function(_, index)
          local note = state.midi_notes[index + 1]
          if not note then return false end
          return true, note.selected, note.muted, note.start_ppq, note.end_ppq,
            note.channel, note.pitch, note.velocity
        end
        reaper.MIDI_InsertNote = function(_, selected, muted, start_ppq, end_ppq, channel, pitch, velocity)
          state.midi_notes[#state.midi_notes + 1] = { selected = selected, muted = muted,
            start_ppq = start_ppq, end_ppq = end_ppq, channel = channel, pitch = pitch, velocity = velocity }
          __test_command("midi_insert_note")
          return true
        end
        reaper.MIDI_SetNote = function(_, index, selected, muted, start_ppq, end_ppq, channel, pitch, velocity)
          local note = state.midi_notes[index + 1]
          if not note then return false end
          note.selected, note.muted, note.start_ppq, note.end_ppq = selected, muted, start_ppq, end_ppq
          note.channel, note.pitch, note.velocity = channel, pitch, velocity
          __test_command("midi_set_note")
          return true
        end
        reaper.MIDI_DeleteNote = function(_, index)
          if not state.midi_notes[index + 1] then return false end
          table.remove(state.midi_notes, index + 1)
          __test_command("midi_delete_note")
          return true
        end
        reaper.MIDI_DisableSort = function(_) __test_command("midi_disable_sort") end
        reaper.MIDI_Sort = function(_)
          table.sort(state.midi_notes, function(a, b) return a.start_ppq < b.start_ppq end)
          table.sort(state.midi_ccs, function(a, b) return a.ppq < b.ppq end)
          __test_command("midi_sort")
        end
        reaper.MIDI_SelectAll = function(_, selected)
          for _, note in ipairs(state.midi_notes) do note.selected = selected end
          __test_command("midi_select_all")
        end
        reaper.MIDI_InsertCC = function(_, selected, muted, ppq, chanmsg, channel, msg2, msg3)
          state.midi_ccs[#state.midi_ccs + 1] = { selected = selected, muted = muted,
            ppq = ppq, chanmsg = chanmsg, channel = channel, msg2 = msg2, msg3 = msg3 }
          __test_command("midi_insert_cc")
          return true
        end
        reaper.MIDI_GetCC = function(_, index)
          local cc = state.midi_ccs[index + 1]
          if not cc then return false end
          return true, cc.selected, cc.muted, cc.ppq, cc.chanmsg, cc.channel, cc.msg2, cc.msg3
        end
        reaper.MIDI_DeleteCC = function(_, index)
          if not state.midi_ccs[index + 1] then return false end
          table.remove(state.midi_ccs, index + 1)
          __test_command("midi_delete_cc")
          return true
        end
        reaper.MIDI_SetItemExtents = function(item, start_qn, end_qn)
          assert(item == 501)
          state.midi_item.D_POSITION = start_qn * 0.5
          state.midi_item.D_LENGTH = (end_qn - start_qn) * 0.5
          __test_command("midi_extents")
        end
        "#,
    )
    .exec()
    .unwrap();

    let requests = [
        (
            "midi.insert_note",
            json!({"item_index":0,"channel":1,"pitch":62,"velocity":90,"start_position":0.25,"end_position":0.5}),
        ),
        (
            "midi.insert_notes_batch",
            json!({"track_index":0,"item_index":0,"notes":r#"[{"pitch":64,"velocity":80,"start":0.5,"end":0.75}]"#}),
        ),
        (
            "midi.set_note",
            json!({"item_index":0,"note_index":0,"pitch":65,"velocity":95,"start_position":0.1,"end_position":0.6,"channel":2}),
        ),
        ("midi.delete_note", json!({"item_index":0,"note_index":0})),
        (
            "midi.select_notes",
            json!({"item_index":0,"select_all":true}),
        ),
        ("midi.delete_all_notes", json!({"item_index":0})),
        (
            "midi.insert_program_change",
            json!({"track_index":0,"item_index":0,"channel":0,"program":5,"position":0,"bank_msb":1,"bank_lsb":2}),
        ),
        (
            "midi.insert_cc",
            json!({"track_index":0,"item_index":0,"channel":0,"cc_number":7,"cc_value":100,"position":0.25}),
        ),
        ("midi.delete_cc", json!({"item_index":0,"cc_index":0})),
        ("midi.sort", json!({"item_index":0})),
        (
            "midi.set_item_extents",
            json!({"item_index":0,"start_qn":0,"end_qn":4}),
        ),
        (
            "midi.quantize",
            json!({"item_index":0,"grid_seconds":0.25,"strength":1.0}),
        ),
        (
            "midi.humanize",
            json!({"item_index":0,"timing_ms":10.0,"velocity_amount":5}),
        ),
    ];
    let before_notes = call_lua(
        &lua,
        temp.path(),
        "midi.get_notes",
        json!({"item_index":0,"max_results":100}),
    );
    let before_ccs = call_lua(
        &lua,
        temp.path(),
        "midi.count_events",
        json!({"item_index":0}),
    );
    let commands_before = command_log.borrow().len();
    let undo_before = undo_log.borrow().len();
    for (command, args) in &requests {
        let response = dry_run_lua(
            &lua,
            temp.path(),
            command,
            args.clone(),
            "MCP: midi-dry-run",
        );
        assert_eq!(response["ok"], true, "{command}: {response}");
        assert_eq!(response["data"]["dry_run"], true);
    }
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.get_notes",
            json!({"item_index":0,"max_results":100})
        )["data"],
        before_notes["data"]
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.count_events",
            json!({"item_index":0})
        )["data"],
        before_ccs["data"]
    );
    assert_eq!(command_log.borrow().len(), commands_before);
    assert_eq!(undo_log.borrow().len(), undo_before);

    let inserted = call_lua(&lua, temp.path(), "midi.insert_note", requests[0].1.clone());
    assert_eq!(inserted["data"]["total_notes"], 2);
    let batch = call_lua(
        &lua,
        temp.path(),
        "midi.insert_notes_batch",
        json!({"track_index":0,"item_index":0,"notes":r#"[{"pitch":64,"velocity":80,"start":0.5,"end":0.75},{"pitch":67,"velocity":85,"start":0.75,"end":1.0,"channel":1}]"#}),
    );
    assert_eq!(batch["data"]["inserted_count"], 2);
    assert_eq!(batch["data"]["total_notes"], 4);
    assert_eq!(
        call_lua(&lua, temp.path(), "midi.set_note", requests[2].1.clone())["data"]["pitch"],
        65
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.select_notes",
            requests[4].1.clone()
        )["data"]["selected_all"],
        true
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "midi.delete_note", requests[3].1.clone())["data"]["remaining_notes"],
        3
    );
    let program = call_lua(
        &lua,
        temp.path(),
        "midi.insert_program_change",
        requests[6].1.clone(),
    );
    assert_eq!(program["data"]["total_ccs"], 4);
    assert_eq!(
        call_lua(&lua, temp.path(), "midi.insert_cc", requests[7].1.clone())["data"]["total_ccs"],
        5
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "midi.delete_cc", requests[8].1.clone())["data"]["remaining_ccs"],
        4
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "midi.sort", requests[9].1.clone())["data"]["sorted"],
        true
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.set_item_extents",
            requests[10].1.clone()
        )["data"]["length"],
        2.0
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "midi.quantize", requests[11].1.clone())["data"]["notes_quantized"],
        3
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.humanize",
            json!({"item_index":0,"timing_ms":0.0,"velocity_amount":0})
        )["data"]["notes_humanized"],
        3
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.delete_all_notes",
            requests[5].1.clone()
        )["data"]["deleted_count"],
        3
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.count_events",
            json!({"item_index":0})
        )["data"]["notes"],
        0
    );

    let invalid_batch = call_lua(
        &lua,
        temp.path(),
        "midi.insert_notes_batch",
        json!({"track_index":0,"item_index":0,"notes":r#"[{"pitch":60,"velocity":100,"start":0,"end":1},{"pitch":128,"velocity":100,"start":1,"end":2}]"#}),
    );
    assert_eq!(invalid_batch["ok"], false);
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.count_events",
            json!({"item_index":0})
        )["data"]["notes"],
        0
    );
    for label in [
        "MCP: midi_insert_note",
        "MCP: midi_insert_notes_batch",
        "MCP: midi_set_note",
        "MCP: midi_delete_note",
        "MCP: midi_select_notes",
        "MCP: midi_delete_all_notes",
        "MCP: midi_insert_program_change",
        "MCP: midi_insert_cc",
        "MCP: midi_delete_cc",
        "MCP: midi_sort",
        "MCP: midi_set_item_extents",
        "MCP: midi_quantize",
        "MCP: midi_humanize",
    ] {
        assert!(
            undo_log.borrow().iter().any(|entry| entry == label),
            "missing undo {label}"
        );
    }
}

#[test]
fn lua_fx_mutations_restore_scans_cache_results_and_read_back_changes() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.fx = {
          { name = "VST3: Test EQ", enabled = true, presets = {"Default", "Bright"}, preset_index = 1,
            params = {{name="Gain", value=0.25, step=0}, {name="Shape", value=0.0, step=2},
              {name="MIDI CC 1", value=0.0, step=0}} },
          { name = "VST3: Test Comp", enabled = true, presets = {"Default"}, preset_index = 1,
            params = {{name="Amount", value=0.5, step=0}} },
          { name = "VST3: Test Verb", enabled = false, presets = {"Default"}, preset_index = 1,
            params = {{name="Mix", value=0.2, step=0}} },
        }
        reaper.TrackFX_GetCount = function(track) return track == 101 and #state.fx or 0 end
        reaper.TrackFX_GetInstrument = function(track) return track == 101 and 0 or -1 end
        reaper.TrackFX_GetFXName = function(_, index)
          local fx = state.fx[index + 1]
          if not fx then return false, "" end
          return true, fx.renamed or fx.name
        end
        reaper.TrackFX_GetEnabled = function(_, index) return state.fx[index + 1].enabled end
        reaper.TrackFX_SetEnabled = function(_, index, enabled)
          state.fx[index + 1].enabled = enabled
          __test_command("fx_enabled")
        end
        reaper.TrackFX_GetNumParams = function(_, index) return #state.fx[index + 1].params end
        reaper.TrackFX_GetParamName = function(_, fx_index, param_index)
          local param = state.fx[fx_index + 1].params[param_index + 1]
          return true, param.name
        end
        reaper.TrackFX_GetParam = function(_, fx_index, param_index)
          return state.fx[fx_index + 1].params[param_index + 1].value
        end
        reaper.TrackFX_SetParam = function(_, fx_index, param_index, value)
          state.fx[fx_index + 1].params[param_index + 1].value = value
          __test_command("fx_set_param")
        end
        reaper.TrackFX_GetParameterStepCount = function(_, fx_index, param_index)
          return state.fx[fx_index + 1].params[param_index + 1].step
        end
        reaper.TrackFX_FormatParamValue = function(_, fx_index, param_index, value)
          local param = state.fx[fx_index + 1].params[param_index + 1]
          local text
          if param.name == "Shape" then
            text = ({"Bell", "Shelf", "Cut"})[math.floor(value * 2 + 0.5) + 1]
          else
            text = string.format("%.3f %%", value * 100)
          end
          return true, text
        end
        reaper.TrackFX_GetPreset = function(_, index)
          local fx = state.fx[index + 1]
          return true, fx.presets[fx.preset_index]
        end
        reaper.TrackFX_GetPresetIndex = function(_, index)
          local fx = state.fx[index + 1]
          return fx.preset_index - 1, #fx.presets
        end
        reaper.TrackFX_SetPreset = function(_, index, requested)
          local fx = state.fx[index + 1]
          for preset_index, name in ipairs(fx.presets) do
            if name == requested then
              fx.preset_index = preset_index
              __test_command("fx_set_preset")
              return true
            end
          end
          return false
        end
        reaper.TrackFX_NavigatePresets = function(_, index, direction)
          local fx = state.fx[index + 1]
          fx.preset_index = ((fx.preset_index - 1 + direction) % #fx.presets) + 1
          __test_command("fx_navigate_preset")
        end
        reaper.TrackFX_Show = function(_, index, mode)
          state.shown_fx, state.shown_mode = index, mode
          __test_command("fx_show_ui")
        end
        reaper.TrackFX_CopyToTrack = function(_, source, _dest_track, destination, move)
          assert(move)
          local fx = table.remove(state.fx, source + 1)
          table.insert(state.fx, destination + 1, fx)
          __test_command("fx_move")
        end
        reaper.TrackFX_SetNamedConfigParm = function(_, index, key, value)
          assert(key == "renamed_name")
          state.fx[index + 1].renamed = value
          __test_command("fx_rename")
          return true
        end
        reaper.TrackFX_Delete = function(_, index)
          if not state.fx[index + 1] then return false end
          table.remove(state.fx, index + 1)
          __test_command("fx_delete")
          return true
        end
        "#,
    )
    .exec()
    .unwrap();
    let requests = [
        (
            "fx.remove_batch",
            json!({"entries":r#"[{"track_index":0,"fx_indices":[0,2]},{"track_index":0,"fx_index":0}]"#}),
        ),
        (
            "fx.scan_params",
            json!({"track_index":0,"fx_index":0,"max_params":200}),
        ),
        ("fx.enable", json!({"track_index":0,"fx_index":0})),
        ("fx.disable", json!({"track_index":0,"fx_index":0})),
        ("fx.show_ui", json!({"track_index":0,"fx_index":0})),
        (
            "fx.set_preset",
            json!({"track_index":0,"fx_index":0,"preset_name":"Bright","include_params":true}),
        ),
        (
            "fx.navigate_preset",
            json!({"track_index":0,"fx_index":0,"direction":-1}),
        ),
        (
            "fx.move",
            json!({"track_index":0,"fx_index":0,"new_index":2}),
        ),
        (
            "fx.rename",
            json!({"track_index":0,"fx_index":0,"new_name":"Fixture EQ"}),
        ),
    ];
    let before_chain = call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":0}));
    let before_params = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index":0,"fx_index":0,"max_results":20}),
    );
    let commands_before = command_log.borrow().len();
    let undo_before = undo_log.borrow().len();
    for (command, args) in &requests {
        let response = dry_run_lua(&lua, temp.path(), command, args.clone(), "MCP: fx-dry-run");
        assert_eq!(response["ok"], true, "{command}: {response}");
        assert_eq!(response["data"]["dry_run"], true);
    }
    assert_eq!(
        call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":0}))["data"],
        before_chain["data"]
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "fx.get_params",
            json!({"track_index":0,"fx_index":0,"max_results":20})
        )["data"],
        before_params["data"]
    );
    assert_eq!(command_log.borrow().len(), commands_before);
    assert_eq!(undo_log.borrow().len(), undo_before);
    assert!(!temp.path().join("plugin_maps").exists());

    let original_undo = undo_log.borrow().len();
    let scanned = call_lua(&lua, temp.path(), "fx.scan_params", requests[1].1.clone());
    assert_eq!(scanned["ok"], true, "{scanned}");
    assert_eq!(scanned["data"]["from_cache"], false);
    assert_eq!(scanned["data"]["params"][0]["inferred_curve"], "linear");
    assert_eq!(scanned["data"]["params"][1]["inferred_curve"], "stepped");
    assert_eq!(undo_log.borrow().len(), original_undo);
    assert!(temp.path().join("plugin_maps/vst3_test_eq.json").is_file());
    let writes_before_cached_scan = command_log.borrow().len();
    let cached = call_lua(&lua, temp.path(), "fx.scan_params", requests[1].1.clone());
    assert_eq!(cached["data"]["from_cache"], true);
    assert_eq!(cached["data"]["params"], scanned["data"]["params"]);
    assert_eq!(command_log.borrow().len(), writes_before_cached_scan);
    assert_eq!(undo_log.borrow().len(), original_undo);

    assert_eq!(
        call_lua(&lua, temp.path(), "fx.disable", requests[3].1.clone())["data"]["fx_chain"][0]["enabled"],
        false
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "fx.enable", requests[2].1.clone())["data"]["fx_chain"][0]["enabled"],
        true
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "fx.show_ui", requests[4].1.clone())["ok"],
        true
    );
    let preset = call_lua(&lua, temp.path(), "fx.set_preset", requests[5].1.clone());
    assert_eq!(preset["data"]["preset"], "Bright", "{preset}");
    assert!(preset["data"]["params"]["params"].is_array());
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "fx.navigate_preset",
            requests[6].1.clone()
        )["data"]["preset"],
        "Default"
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "fx.move", requests[7].1.clone())["data"]["fx_chain"][2]["name"],
        "VST3: Test EQ"
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "fx.rename",
            json!({"track_index":0,"fx_index":2,"new_name":"Fixture EQ"})
        )["data"]["new_name"],
        "Fixture EQ"
    );
    // Track 0 (id 101) has its instrument at FX slot 0; all=true protects it and reports skipped instrument + removed names.
    let removed = call_lua(
        &lua,
        temp.path(),
        "fx.remove_batch",
        json!({"entries": r#"[{"track_index":0,"all":true}]"#}),
    );
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(removed["data"]["removed"], 2, "{removed}");
    assert_eq!(removed["data"]["instrument_protected"], true, "{removed}");
    assert_eq!(
        removed["data"]["skipped_instruments"][0]["fx_index"], 0,
        "{removed}"
    );
    assert_eq!(removed["data"]["tracks"][0]["fx_count"], 1);
    assert_eq!(
        call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":0}))["data"]["fx_chain"]
            [0]["name"],
        removed["data"]["skipped_instruments"][0]["name"]
    );
    assert_eq!(
        removed["data"]["removed_names"].as_array().map(|a| a.len()),
        Some(2),
        "{removed}"
    );

    let removed_inst = call_lua(
        &lua,
        temp.path(),
        "fx.remove_batch",
        json!({"entries": r#"[{"track_index":0,"all":true}]"#,"include_instrument":true}),
    );
    assert_eq!(removed_inst["ok"], true, "{removed_inst}");
    assert_eq!(removed_inst["data"]["removed"], 1, "{removed_inst}");
    assert_eq!(removed_inst["data"]["tracks"][0]["fx_count"], 0);

    let failed_direction = call_lua(
        &lua,
        temp.path(),
        "fx.navigate_preset",
        json!({"track_index":0,"fx_index":0,"direction":0}),
    );
    assert_eq!(failed_direction["ok"], false);
    for label in [
        "MCP: fx_enable",
        "MCP: fx_disable",
        "MCP: fx_set_preset",
        "MCP: fx_navigate_preset",
        "MCP: fx_move",
        "MCP: fx_rename",
        "MCP: fx_remove_batch",
    ] {
        assert!(
            undo_log.borrow().iter().any(|entry| entry == label),
            "missing undo {label}"
        );
    }
    assert!(
        !undo_log
            .borrow()
            .iter()
            .any(|entry| entry == "MCP: fx_scan_params")
    );
    assert!(
        !undo_log
            .borrow()
            .iter()
            .any(|entry| entry == "MCP: fx_show_ui")
    );
}

#[test]
fn lua_failed_mutations_do_not_write_or_create_empty_undo_steps() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    let invalid = [
        ("project.open", json!({"path": ""})),
        (
            "project.export_audio",
            json!({"render_dir": "C:\\mixes", "render_pattern": "mix.wav"}),
        ),
        (
            "project.export_audio",
            json!({
                "render_dir": "C:\\mixes", "render_pattern": "$track",
                "format_code": "evaw", "source": "stems", "track_indices": [],
            }),
        ),
        ("track.delete_batch", json!({"entries": "not-json"})),
        ("track.freeze", json!({"track_index": 9})),
        (
            "track.template_apply",
            json!({"track_index": 0, "name": "Missing", "path": "C:\\missing.template"}),
        ),
        ("project.undo", json!({"steps": 0})),
        ("project.redo", json!({"steps": 101})),
        (
            "project.set_notes",
            json!({"notes": "x".repeat(100 * 1024 + 1)}),
        ),
        ("project.set_metadata", json!({})),
        ("project.set_grid", json!({"grid_division": 0.0})),
        ("project.set_ripple_mode", json!({"mode": 3})),
        ("transport.set_position", json!({"seconds": -1.0})),
        ("transport.set_bpm", json!({"bpm": 19.0})),
        (
            "transport.set_time_signature",
            json!({"numerator": 3, "denominator": 5}),
        ),
        ("transport.set_playrate", json!({"rate": 4.5})),
        ("track.rename", json!({"track_index": 0, "name": ""})),
        ("track.set_pan", json!({"track_index": 0, "pan": 2.0})),
        (
            "track.set_color",
            json!({"track_index": 0, "r": 256, "g": 0, "b": 0}),
        ),
        (
            "track.set_input",
            json!({"track_index": 0, "input_index": -2}),
        ),
        (
            "track.set_volume",
            json!({"track_index": 9, "volume_db": -6.0}),
        ),
    ];
    for (command, args) in invalid {
        let response = call_lua(&lua, temp.path(), command, args);
        assert_eq!(response["ok"], false, "{command}: {response}");
    }
    assert!(undo_log.borrow().is_empty());
    assert!(command_log.borrow().is_empty());
}

#[test]
fn lua_send_mutations_validate_dry_run_clamp_and_read_back() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.tracks[3] = {
          id = 103, name = "Synth", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
          I_SOLO = 0.0, I_RECARM = 0.0, I_CUSTOMCOLOR = 0.0, I_NCHAN = 2.0,
          I_FOLDERDEPTH = 0.0, I_RECINPUT = 0.0, I_FXEN = 1.0, B_PHASE = 0.0,
          selected = false,
        }
        state.sends = { [101] = {}, [102] = {}, [103] = {} }

        local function receives_for(track_id)
          local result = {}
          for src_id, sends in pairs(state.sends) do
            for _, send in ipairs(sends) do
              if send.dest == track_id then
                result[#result + 1] = { src = src_id, send = send }
              end
            end
          end
          table.sort(result, function(a, b) return a.src < b.src end)
          return result
        end

        reaper.GetTrackNumSends = function(track_id, category)
          if category == 0 then return #(state.sends[track_id] or {}) end
          return #receives_for(track_id)
        end
        reaper.GetTrackSendInfo_Value = function(track_id, category, index, key)
          local send
          if category == 0 then
            send = (state.sends[track_id] or {})[index + 1]
          else
            local rec = receives_for(track_id)[index + 1]
            if rec then
              if key == "P_SRCTRACK" then return rec.src end
              send = rec.send
            end
          end
          if not send then return 0 end
          if key == "P_DESTTRACK" then return send.dest end
          return send[key] or 0
        end
        reaper.SetTrackSendInfo_Value = function(track_id, category, index, key, value)
          assert(category == 0)
          local send = assert(state.sends[track_id] and state.sends[track_id][index + 1], "missing send")
          send[key] = value
          __test_command("send_set:" .. track_id .. ":" .. index .. ":" .. key)
        end
        reaper.CreateTrackSend = function(src_id, dst_id)
          if src_id == dst_id then return -1 end
          local sends = state.sends[src_id]
          sends[#sends + 1] = {
            dest = dst_id, D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0, I_MIDIFLAGS = 0,
            I_SENDMODE = 0, I_SRCCHAN = 0, I_DSTCHAN = 0,
          }
          __test_command("send_create")
          return #sends - 1
        end
        reaper.RemoveTrackSend = function(track_id, category, index)
          assert(category == 0)
          table.remove(state.sends[track_id], index + 1)
          __test_command("send_remove")
        end
        "#,
    )
    .exec()
    .unwrap();

    let created = call_lua(
        &lua,
        temp.path(),
        "send.create",
        json!({"source_track": 0, "dest_track": 1}),
    );
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(created["data"]["index"], 0);
    assert_eq!(created["data"]["source_track_index"], 0);
    assert_eq!(created["data"]["source_track_name"], "Drums");
    assert_eq!(created["data"]["dest_track_index"], 1);
    assert_eq!(created["data"]["total_sends"], 1);

    let before_sends = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}));
    let before_dest_sends = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 1}));
    let before_diagram = call_lua(&lua, temp.path(), "send.get_routing_diagram", json!({}));
    let commands_before = command_log.borrow().len();
    let undo_before = undo_log.borrow().len();
    let dry_requests = [
        (
            "send.create",
            json!({"source_track":0,"dest_track":2,"midi_source_channel":3,"midi_dest_channel":5}),
        ),
        ("send.remove", json!({"track_index":0,"send_index":0})),
        (
            "send.set_volume",
            json!({"track_index":0,"send_index":0,"volume_db":-6.0}),
        ),
        (
            "send.set_pan",
            json!({"track_index":0,"send_index":0,"pan":0.5}),
        ),
        (
            "send.set_mute",
            json!({"track_index":0,"send_index":0,"mute":true}),
        ),
        (
            "send.set_midi_channel",
            json!({"track_index":0,"send_index":0,"midi_source_channel":31,"midi_dest_channel":31}),
        ),
    ];
    for (command, args) in dry_requests {
        let response = dry_run_lua(&lua, temp.path(), command, args, "MCP: send-dry-run");
        assert_eq!(response["ok"], true, "{command}: {response}");
        assert_eq!(response["data"]["dry_run"], true, "{command}");
    }
    assert_eq!(
        call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}))["data"],
        before_sends["data"]
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 1}))["data"],
        before_dest_sends["data"]
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "send.get_routing_diagram", json!({}))["data"],
        before_diagram["data"]
    );
    assert_eq!(command_log.borrow().len(), commands_before);
    assert_eq!(undo_log.borrow().len(), undo_before);

    let to_track2 = call_lua(
        &lua,
        temp.path(),
        "send.create",
        json!({"source_track":0,"dest_track":2}),
    );
    assert_eq!(to_track2["data"]["index"], 1);
    assert_eq!(to_track2["data"]["dest_track_index"], 2);
    assert_eq!(to_track2["data"]["total_sends"], 2);

    let midi_send = call_lua(
        &lua,
        temp.path(),
        "send.create",
        json!({"source_track":0,"dest_track":2,"midi_source_channel":3,"midi_dest_channel":5}),
    );
    assert_eq!(midi_send["ok"], true, "{midi_send}");
    assert_eq!(midi_send["data"]["index"], 2);
    assert_eq!(midi_send["data"]["midi_source_channel"], 3);
    assert_eq!(midi_send["data"]["midi_dest_channel"], 5);
    assert_eq!(midi_send["data"]["midi_enabled"], true);
    assert_eq!(midi_send["data"]["total_sends"], 3);

    let midi_muted = call_lua(
        &lua,
        temp.path(),
        "send.set_mute",
        json!({"track_index":0,"send_index":2,"mute":true}),
    );
    assert_eq!(midi_muted["data"]["mute"], true);
    assert_eq!(midi_muted["data"]["midi_enabled"], true);

    let volume = call_lua(
        &lua,
        temp.path(),
        "send.set_volume",
        json!({"track_index":0,"send_index":0,"volume_db":-6.0}),
    );
    assert_eq!(volume["ok"], true, "{volume}");
    let volume_db = volume["data"]["volume_db"].as_f64().unwrap();
    assert!(
        (volume_db + 6.0).abs() < 1e-6,
        "unexpected volume readback: {volume_db}"
    );
    let readback = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}));
    assert_eq!(readback["data"]["sends"][0], volume["data"]);

    let pan_high = call_lua(
        &lua,
        temp.path(),
        "send.set_pan",
        json!({"track_index":0,"send_index":0,"pan":2.5}),
    );
    assert_eq!(pan_high["data"]["pan"], 1.0);
    let pan_low = call_lua(
        &lua,
        temp.path(),
        "send.set_pan",
        json!({"track_index":0,"send_index":0,"pan":-4.0}),
    );
    assert_eq!(pan_low["data"]["pan"], -1.0);
    let pan_mid = call_lua(
        &lua,
        temp.path(),
        "send.set_pan",
        json!({"track_index":0,"send_index":0,"pan":0.25}),
    );
    assert_eq!(pan_mid["data"]["pan"], 0.25);

    for (src_ch, dst_ch, enabled) in [
        (0, 0, true),
        (5, 12, true),
        (16, 1, true),
        (31, 31, false),
        (7, 0, true),
        (31, 4, false),
        (8, 31, true),
    ] {
        let response = call_lua(
            &lua,
            temp.path(),
            "send.set_midi_channel",
            json!({"track_index":0,"send_index":0,"midi_source_channel":src_ch,"midi_dest_channel":dst_ch}),
        );
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(response["data"]["midi_source_channel"], src_ch);
        assert_eq!(response["data"]["midi_dest_channel"], dst_ch);
        assert_eq!(response["data"]["midi_enabled"], enabled);
    }

    let before_invalid_sends =
        call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}));
    let undo_before_invalid = undo_log.borrow().len();
    let commands_before_invalid = command_log.borrow().len();
    let invalid = [
        ("send.create", json!({"source_track":-1,"dest_track":1})),
        ("send.create", json!({"source_track":0.5,"dest_track":1})),
        ("send.create", json!({"source_track":99,"dest_track":1})),
        ("send.create", json!({"source_track":0,"dest_track":99})),
        (
            "send.create",
            json!({"source_track":0,"dest_track":1,"midi_source_channel":3}),
        ),
        (
            "send.create",
            json!({"source_track":0,"dest_track":1,"midi_dest_channel":4}),
        ),
        (
            "send.create",
            json!({"source_track":0,"dest_track":1,"midi_source_channel":32,"midi_dest_channel":0}),
        ),
        (
            "send.create",
            json!({"source_track":0,"dest_track":1,"midi_source_channel":-1,"midi_dest_channel":0}),
        ),
        (
            "send.create",
            json!({"source_track":0,"dest_track":1,"midi_source_channel":1.5,"midi_dest_channel":0}),
        ),
        (
            "send.create",
            json!({"source_track":0,"dest_track":1,"midi_source_channel":"1","midi_dest_channel":0}),
        ),
        (
            "send.create",
            json!({"source_track":0,"midi_source_channel":0,"midi_dest_channel":0}),
        ),
        ("send.remove", json!({"track_index":-1,"send_index":0})),
        ("send.remove", json!({"track_index":99,"send_index":0})),
        ("send.remove", json!({"track_index":0,"send_index":3})),
        ("send.remove", json!({"track_index":0,"send_index":-1})),
        ("send.remove", json!({"track_index":0,"send_index":0.5})),
        ("send.remove", json!({"track_index":0})),
        (
            "send.set_volume",
            json!({"track_index":0,"send_index":0,"volume_db":"loud"}),
        ),
        (
            "send.set_volume",
            json!({"track_index":0,"send_index":99,"volume_db":0}),
        ),
        ("send.set_volume", json!({"track_index":0,"send_index":0})),
        (
            "send.set_pan",
            json!({"track_index":0,"send_index":0,"pan":"left"}),
        ),
        (
            "send.set_pan",
            json!({"track_index":0,"send_index":99,"pan":0.2}),
        ),
        (
            "send.set_mute",
            json!({"track_index":0,"send_index":0,"mute":1}),
        ),
        (
            "send.set_mute",
            json!({"track_index":0,"send_index":99,"mute":true}),
        ),
        (
            "send.set_midi_channel",
            json!({"track_index":0,"send_index":0,"midi_source_channel":32,"midi_dest_channel":0}),
        ),
        (
            "send.set_midi_channel",
            json!({"track_index":0,"send_index":0,"midi_source_channel":0,"midi_dest_channel":-1}),
        ),
        (
            "send.set_midi_channel",
            json!({"track_index":0,"send_index":0,"midi_source_channel":1.5,"midi_dest_channel":0}),
        ),
        (
            "send.set_midi_channel",
            json!({"track_index":0,"send_index":99,"midi_source_channel":0,"midi_dest_channel":0}),
        ),
    ];
    for (index, (command, args)) in invalid.into_iter().enumerate() {
        let response = call_lua(&lua, temp.path(), command, args);
        assert_eq!(
            response["ok"], false,
            "{command} #{index} should fail: {response}"
        );
    }
    assert_eq!(
        call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}))["data"],
        before_invalid_sends["data"]
    );
    assert_eq!(undo_log.borrow().len(), undo_before_invalid);
    assert_eq!(command_log.borrow().len(), commands_before_invalid);

    call_lua(
        &lua,
        temp.path(),
        "send.set_volume",
        json!({"track_index":0,"send_index":0,"volume_db":-3.0}),
    );
    call_lua(
        &lua,
        temp.path(),
        "send.set_volume",
        json!({"track_index":0,"send_index":2,"volume_db":-12.0}),
    );
    call_lua(
        &lua,
        temp.path(),
        "send.set_mute",
        json!({"track_index":0,"send_index":2,"mute":false}),
    );
    call_lua(
        &lua,
        temp.path(),
        "send.set_midi_channel",
        json!({"track_index":0,"send_index":2,"midi_source_channel":9,"midi_dest_channel":2}),
    );
    let removed = call_lua(
        &lua,
        temp.path(),
        "send.remove",
        json!({"track_index":0,"send_index":1}),
    );
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(
        removed["data"],
        json!({"removed_index":1,"remaining_sends":2})
    );
    let after_remove = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 0}));
    assert_eq!(after_remove["data"]["send_count"], 2);
    assert_eq!(after_remove["data"]["sends"][0]["dest_track_index"], 1);
    assert!(
        (after_remove["data"]["sends"][0]["volume_db"]
            .as_f64()
            .unwrap()
            + 3.0)
            .abs()
            < 1e-6
    );
    assert_eq!(after_remove["data"]["sends"][1]["dest_track_index"], 2);
    assert!(
        (after_remove["data"]["sends"][1]["volume_db"]
            .as_f64()
            .unwrap()
            + 12.0)
            .abs()
            < 1e-6
    );
    assert_eq!(after_remove["data"]["sends"][1]["mute"], false);
    assert_eq!(after_remove["data"]["sends"][1]["midi_source_channel"], 9);
    assert_eq!(after_remove["data"]["sends"][1]["midi_dest_channel"], 2);
    let receives_of_2 = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index": 2}));
    assert_eq!(receives_of_2["data"]["receive_count"], 1);

    for label in [
        "MCP: send_create",
        "MCP: send_remove",
        "MCP: send_set_volume",
        "MCP: send_set_pan",
        "MCP: send_set_mute",
        "MCP: send_set_midi_channel",
    ] {
        assert!(
            undo_log.borrow().iter().any(|entry| entry == label),
            "missing undo {label}"
        );
    }
}

#[test]
fn lua_marker_region_and_tempo_mutations_validate_dry_run_and_read_back() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        reaper.GetMasterTrack = function(_) return 102 end
        state.markers_list = {}
        state.next_marker_number = 1
        state.tempo_markers = {
          { time = 0.0, measure = 0, beat = 0.0, bpm = 120.0, n = 4, d = 4, lin = false },
        }

        local function sorted_marker_refs()
          local copy = {}
          for i, m in ipairs(state.markers_list) do copy[i] = m end
          table.sort(copy, function(a, b)
            if a.pos ~= b.pos then return a.pos < b.pos end
            return a.num < b.num
          end)
          return copy
        end

        reaper.CountProjectMarkers = function(_) return #state.markers_list end
        reaper.EnumProjectMarkers3 = function(_, index)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false, false, 0, 0, "", 0, 0 end
          return true, m.is_region, m.pos, m.rgnend, m.name, m.num, m.color
        end
        reaper.AddProjectMarker2 = function(_, isrgn, pos, rgnend, name, _, color)
          local num = state.next_marker_number
          state.next_marker_number = num + 1
          table.insert(state.markers_list, { is_region = isrgn, pos = pos, rgnend = rgnend, name = name, num = num, color = color })
          __test_command("marker_add")
          return num
        end
        reaper.SetProjectMarkerByIndex2 = function(_, index, isrgn, pos, rgnend, num, name, color)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false end
          m.is_region, m.pos, m.rgnend, m.num, m.name, m.color = isrgn, pos, rgnend, num, name, color
          __test_command("marker_edit")
          return true
        end
        reaper.DeleteProjectMarkerByIndex = function(_, index)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false end
          for i, item in ipairs(state.markers_list) do
            if item == m then table.remove(state.markers_list, i) break end
          end
          __test_command("marker_delete")
          return true
        end

        reaper.CountTempoTimeSigMarkers = function(_) return #state.tempo_markers end
        reaper.GetTempoTimeSigMarker = function(_, index)
          local m = state.tempo_markers[index + 1]
          if not m then return false, 0, 0, 0, 0, 0, 0, false end
          return true, m.time, m.measure or 0, m.beat or 0.0, m.bpm, m.n, m.d, m.lin
        end
        reaper.SetTempoTimeSigMarker = function(_, ptidx, timepos, measurepos, beatpos, bpm, n, d, lin)
          if ptidx == -1 then
            local t = timepos >= 0 and timepos or (measurepos * 8.0 + (beatpos or 0) * 2.0)
            local measure = measurepos >= 0 and measurepos or math.floor(t / 8.0)
            table.insert(state.tempo_markers, { time = t, measure = measure, beat = 0.0, bpm = bpm, n = n, d = d, lin = lin })
            table.sort(state.tempo_markers, function(a, b) return a.time < b.time end)
          else
            local m = state.tempo_markers[ptidx + 1]
            if not m then return false end
            m.time = timepos >= 0 and timepos or m.time
            m.bpm, m.n, m.d, m.lin = bpm, n, d, lin
          end
          if bpm and bpm > 0 then
            state.bpm = bpm
            for _, item in ipairs(state.test_audio_items) do
              if item.pos >= timepos - 1e-6 then
                item.pos = item.pos + 1.0
                item.len = item.len * 1.25
                item.rates[0] = item.rates[0] * 1.25
              end
            end
            for _, item in ipairs(state.test_midi_items) do
              if item.pos >= timepos - 1e-6 then item.pos = item.pos + 2.0 end
            end
          end
          __test_command("tempo_set")
          return true
        end
        reaper.DeleteTempoTimeSigMarker = function(_, index)
          if not state.tempo_markers[index + 1] then return false end
          if index == 0 and #state.tempo_markers > 1 then
            __test_command("tempo_delete_noop0")
            return true
          end
          table.remove(state.tempo_markers, index + 1)
          __test_command("tempo_delete")
          return true
        end
        reaper.TimeMap2_beatsToTime = function(_, beats, measure)
          return (measure or 0) * 8.0 + beats * 2.0
        end
        reaper.TimeMap2_timeToBeats = function(_, t)
          local total_beats = t / 2.0
          local m = math.floor(total_beats / 4)
          return total_beats - m * 4, m
        end
        reaper.TimeMap_GetTimeSigAtTime = function(_, t)
          local bpm = 120.0
          for _, m in ipairs(state.tempo_markers) do
            if m.time <= t and m.bpm > 0 then bpm = m.bpm end
          end
          return 4, 4, bpm
        end

        state.item_handles = {}
        local function add_mock_item(track_id, pos, len, midi)
          local h = {}
          local rec = { handle = h, track_id = track_id, pos = pos, len = len, rates = { [0] = 1.0 }, midi = midi }
          state.item_handles[#state.item_handles + 1] = { handle = h, rec = rec }
          if midi then
            state.test_midi_items = state.test_midi_items or {}
            table.insert(state.test_midi_items, rec)
          else
            state.test_audio_items = state.test_audio_items or {}
            table.insert(state.test_audio_items, rec)
          end
        end
        state.test_audio_items, state.test_midi_items = {}, {}
        add_mock_item(101, 20.0, 4.0, false)
        add_mock_item(101, 24.0, 4.0, true)

        reaper.CountTrackMediaItems = function(id) return id == 101 and 2 or 0 end
        reaper.GetTrackMediaItem = function(id, ii)
          if id ~= 101 then return nil end
          return state.item_handles[ii + 1].handle
        end
        local function rec_of(it)
          for _, entry in ipairs(state.item_handles) do
            if entry.handle == it then return entry.rec end
          end
        end
        reaper.GetActiveTake = function(it) return it end
        reaper.CountTakes = function(_) return 1 end
        reaper.GetTake = function(it, k) return k == 0 and it or nil end
        reaper.GetMediaItemInfo_Value = function(it, key)
          local r = rec_of(it)
          return key == "D_POSITION" and r.pos or r.len
        end
        reaper.SetMediaItemInfo_Value = function(it, key, value)
          local r = rec_of(it)
          if key == "D_POSITION" then r.pos = value else r.len = value end
        end
        reaper.GetMediaItemTakeInfo_Value = function(it, _) return rec_of(it).rates[0] end
        reaper.SetMediaItemTakeInfo_Value = function(it, _, value) rec_of(it).rates[0] = value end
        reaper.TakeIsMIDI = function(it) return rec_of(it).midi end
        reaper.GetCursorPosition = function() return state.cursor end
        reaper.SetEditCurPos = function(sec) state.cursor = sec end
        "#,
    )
    .exec()
    .unwrap();

    let master = call_lua(
        &lua,
        temp.path(),
        "track.get_info",
        json!({"track_index": -1}),
    );
    assert_eq!(master["ok"], true, "master track.get_info: {master}");
    assert_eq!(master["data"]["index"], -1);
    assert!(master["data"].get("master_send").is_some());

    let first = call_lua(
        &lua,
        temp.path(),
        "marker.add",
        json!({"position": 16.0, "name": "M1", "color": 42}),
    );
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["index"], 0);
    assert_eq!(first["data"]["number"], 1);
    assert_eq!(first["data"]["name"], "M1");

    let before_markers = call_lua(&lua, temp.path(), "marker.get_all", json!({}));
    let commands_before = command_log.borrow().len();
    let undo_before = undo_log.borrow().len();
    let dry_marker_calls = [
        ("marker.add", json!({"bar": 1, "name": "Dry"})),
        (
            "marker.add_region",
            json!({"start": 4.0, "end": 8.0, "name": "DryRegion"}),
        ),
        ("marker.edit", json!({"marker_index": 0, "name": "DryEdit"})),
        ("marker.delete", json!({"marker_index": 0})),
        ("marker.go_to", json!({"marker_index": 0})),
        (
            "markers.apply",
            json!({"entries": [
                {"action": "add", "position": 20.0, "name": "BatchAdd"},
                {"action": "edit", "marker_index": 0, "name": "BatchEdit"},
                {"action": "delete", "marker_index": 0}
            ]}),
        ),
    ];
    // The last batch entry above edits and deletes the same target, which must fail even on dry-run.
    for (command, args) in &dry_marker_calls[..5] {
        let response = dry_run_lua(&lua, temp.path(), command, args.clone(), "MCP: dry-marker");
        assert_eq!(response["ok"], true, "{command}: {response}");
        assert_eq!(response["data"]["dry_run"], true);
    }
    let valid_dry_batch = dry_run_lua(
        &lua,
        temp.path(),
        "markers.apply",
        json!({"entries": [
            {"action": "add", "position": 20.0, "name": "BatchAdd"},
            {"action": "edit", "marker_index": 0, "name": "BatchEdit"},
            {"action": "delete", "marker_index": 0}
        ]}),
        "MCP: dry-marker",
    );
    assert_eq!(
        valid_dry_batch["ok"], false,
        "same target edit+delete in one batch must be rejected"
    );
    let non_overlapping_batch = dry_run_lua(
        &lua,
        temp.path(),
        "markers.apply",
        json!({"entries": [
            {"action": "add", "position": 20.0, "name": "BatchAdd"}
        ]}),
        "MCP: dry-marker",
    );
    assert_eq!(non_overlapping_batch["ok"], true, "{non_overlapping_batch}");
    assert_eq!(
        call_lua(&lua, temp.path(), "marker.get_all", json!({}))["data"],
        before_markers["data"]
    );
    assert_eq!(command_log.borrow().len(), commands_before);
    assert_eq!(undo_log.borrow().len(), undo_before);

    // Bar-based marker at bar 1 (0s) sorts before position 16 -> M1 moves to enumeration index 1.
    let bar_marker = call_lua(
        &lua,
        temp.path(),
        "marker.add",
        json!({"bar": 1, "name": "Start"}),
    );
    assert_eq!(bar_marker["data"]["position"], 0.0, "{bar_marker}");
    assert_eq!(bar_marker["data"]["index"], 0);
    let sorted = call_lua(&lua, temp.path(), "marker.get_all", json!({}));
    assert_eq!(sorted["data"]["markers"][1]["name"], "M1");
    assert_eq!(sorted["data"]["markers"][1]["index"], 1);

    let region = call_lua(
        &lua,
        temp.path(),
        "marker.add_region",
        json!({"start_bar": 2, "end_bar": 4, "name": "Verse"}),
    );
    assert_eq!(region["ok"], true, "{region}");
    assert_eq!(region["data"]["is_region"], true);
    assert_eq!(region["data"]["start"], 8.0);
    assert_eq!(region["data"]["end"], 32.0);

    let region_edit = call_lua(
        &lua,
        temp.path(),
        "marker.edit",
        json!({"marker_number": region["data"]["number"], "name": "Chorus", "end": 36.0}),
    );
    assert_eq!(region_edit["ok"], true, "{region_edit}");
    assert_eq!(region_edit["data"]["name"], "Chorus");
    assert_eq!(region_edit["data"]["end"], 36.0);

    let wrong_kind = call_lua(
        &lua,
        temp.path(),
        "marker.delete",
        json!({"marker_index": 0, "is_region": true}),
    );
    assert_eq!(
        wrong_kind["ok"], false,
        "is_region guard must block deleting marker as region"
    );

    let go = call_lua(
        &lua,
        temp.path(),
        "marker.go_to",
        json!({"marker_number": region["data"]["number"]}),
    );
    assert_eq!(go["ok"], true, "{go}");
    assert_eq!(go["data"]["cursor_position"], 8.0);

    let m1_number = sorted["data"]["markers"][1]["number"].clone();
    let batch = call_lua(
        &lua,
        temp.path(),
        "markers.apply",
        json!({"entries": [
            {"action": "delete", "marker_index": 0},
            {"action": "edit", "marker_number": m1_number, "position": 40.0},
            {"action": "add", "is_region": true, "start": 1.0, "end": 3.0, "name": "BatchRegion"}
        ]}),
    );
    assert_eq!(batch["ok"], true, "{batch}");
    assert_eq!(batch["data"]["applied"], 3);
    assert_eq!(batch["data"]["count"], 3);
    assert_eq!(
        call_lua(&lua, temp.path(), "marker.get_all", json!({}))["data"]["count"],
        3
    );

    let before_bad_markers = call_lua(&lua, temp.path(), "marker.get_all", json!({}));
    let undo_before_bad = undo_log.borrow().len();
    let bad_marker_calls = [
        ("marker.add", json!({"position": -1})),
        ("marker.add", json!({"position": 1.0, "bar": 1})),
        ("marker.add", json!({"color": "red"})),
        ("marker.add", json!({"bar": -2})),
        ("marker.add_region", json!({"start": 5.0, "end": 5.0})),
        ("marker.add_region", json!({"start_bar": 4, "end_bar": 2})),
        ("marker.edit", json!({"marker_index": 0})),
        ("marker.edit", json!({"marker_index": 999, "name": "x"})),
        ("marker.delete", json!({"marker_index": 999})),
        ("marker.go_to", json!({})),
        ("markers.apply", json!({"entries": []})),
        (
            "markers.apply",
            json!({"entries": [
                {"action": "add", "position": 50.0, "name": "WouldBeValid"},
                {"action": "add", "position": -5.0}
            ]}),
        ),
    ];
    for (command, args) in bad_marker_calls {
        let response = call_lua(&lua, temp.path(), command, args);
        assert_eq!(response["ok"], false, "{command} should fail: {response}");
    }
    assert_eq!(
        call_lua(&lua, temp.path(), "marker.get_all", json!({}))["data"],
        before_bad_markers["data"],
        "failed batch or invalid markers mutated state"
    );
    assert_eq!(undo_log.borrow().len(), undo_before_bad);

    // Tempo markers.
    let conv_s = call_lua(
        &lua,
        temp.path(),
        "tempo.convert_position",
        json!({"seconds": 10.0}),
    );
    assert_eq!(conv_s["ok"], true, "{conv_s}");
    assert_eq!(conv_s["data"]["bar"], 2);
    assert_eq!(conv_s["data"]["beat"], 2.0);
    let conv_b = call_lua(
        &lua,
        temp.path(),
        "tempo.convert_position",
        json!({"bar": 3, "beat": 2}),
    );
    assert_eq!(conv_b["data"]["seconds"], 18.0, "{conv_b}");

    let t1 = call_lua(
        &lua,
        temp.path(),
        "tempo.add_marker",
        json!({"bar": 3, "bpm": 140}),
    );
    assert_eq!(t1["ok"], true, "{t1}");
    assert_eq!(t1["data"]["replaced_existing"], false);
    let t1_idx = t1["data"]["marker_index"].as_i64().unwrap();
    let t2 = call_lua(
        &lua,
        temp.path(),
        "tempo.add_marker",
        json!({"position": 16.0, "bpm": 150}),
    );
    assert_eq!(t2["data"]["replaced_existing"], true);
    assert_eq!(t2["data"]["count"], 2);

    let ramp = call_lua(
        &lua,
        temp.path(),
        "tempo.add_marker",
        json!({"bar": 4, "ramp_to_bpm": 160, "ramp_to_bar": 6}),
    );
    assert_eq!(ramp["ok"], true, "{ramp}");
    assert!(ramp["data"]["ramp_end_index"].is_number());
    let ramp_start_idx = ramp["data"]["marker_index"].as_i64().unwrap();
    let ramp_list = call_lua(&lua, temp.path(), "tempo.list_markers", json!({}));
    assert_eq!(
        ramp_list["data"]["markers"][ramp_start_idx as usize]["linear"],
        true
    );

    let before_edit_audio_pos: f64 = lua
        .load("return __test_state.test_audio_items[1].pos")
        .eval()
        .unwrap();
    let edited = call_lua(
        &lua,
        temp.path(),
        "tempo.edit_marker",
        json!({"marker_index": t1_idx, "bpm": 135, "keep_audio_in_place": true}),
    );
    assert_eq!(edited["ok"], true, "{edited}");
    assert_eq!(
        edited["data"]["kept_in_place"], 1,
        "audio item must be restored while MIDI moves: {edited}"
    );
    assert!(
        edited["data"]["moved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["midi"] == true)
    );
    let after_edit_audio_pos: f64 = lua
        .load("return __test_state.test_audio_items[1].pos")
        .eval()
        .unwrap();
    assert_eq!(
        after_edit_audio_pos, before_edit_audio_pos,
        "keep_audio_in_place failed"
    );

    let tempo_dry_count_before =
        call_lua(&lua, temp.path(), "tempo.list_markers", json!({}))["data"]["count"]
            .as_u64()
            .unwrap();
    let undo_before_tempo_dry = undo_log.borrow().len();
    for (command, args) in [
        ("tempo.add_marker", json!({"position": 48.0, "bpm": 90})),
        ("tempo.edit_marker", json!({"marker_index": 0, "bpm": 100})),
        ("tempo.delete_marker", json!({"marker_index": 1})),
    ] {
        let r = dry_run_lua(&lua, temp.path(), command, args, "MCP: dry-tempo");
        assert_eq!(r["ok"], true, "{command}: {r}");
    }
    let tempo_clear_dry = dry_run_lua(
        &lua,
        temp.path(),
        "tempo.clear_all",
        json!({}),
        "MCP: dry-tempo",
    );
    assert_eq!(tempo_clear_dry["ok"], true, "{tempo_clear_dry}");
    assert_eq!(
        call_lua(&lua, temp.path(), "tempo.list_markers", json!({}))["data"]["count"]
            .as_u64()
            .unwrap(),
        tempo_dry_count_before
    );
    assert_eq!(undo_log.borrow().len(), undo_before_tempo_dry);

    let bad_tempo = [
        ("tempo.add_marker", json!({"position": 8.0, "bpm": 0})),
        ("tempo.add_marker", json!({"position": 8.0, "bpm": 1000})),
        (
            "tempo.add_marker",
            json!({"position": 8.0, "time_sig_num": 4}),
        ),
        (
            "tempo.add_marker",
            json!({"position": 8.0, "time_sig_num": 4, "time_sig_denom": 3}),
        ),
        (
            "tempo.add_marker",
            json!({"position": 8.0, "ramp_to_bpm": 120}),
        ),
        ("tempo.add_marker", json!({"position": -4.0, "bpm": 120})),
        (
            "tempo.add_marker",
            json!({"position": 8.0, "bpm": 120, "bar": 2}),
        ),
        (
            "tempo.add_marker",
            json!({"bar": 6, "ramp_to_bpm": 160, "ramp_to_bar": 2}),
        ),
        (
            "tempo.edit_marker",
            json!({"marker_index": 999, "bpm": 130}),
        ),
        ("tempo.edit_marker", json!({"marker_index": 0})),
        ("tempo.delete_marker", json!({"marker_index": 999})),
    ];
    for (command, args) in bad_tempo {
        let r = call_lua(&lua, temp.path(), command, args);
        assert_eq!(r["ok"], false, "{command} should fail: {r}");
    }

    let tempo_count_before_del =
        call_lua(&lua, temp.path(), "tempo.list_markers", json!({}))["data"]["count"]
            .as_u64()
            .unwrap();
    let undo_before_protected = undo_log.borrow().len();
    let protected_idx0 = call_lua(
        &lua,
        temp.path(),
        "tempo.delete_marker",
        json!({"marker_index": 0}),
    );
    assert_eq!(
        protected_idx0["ok"], false,
        "protected index 0 must fail cleanly"
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "tempo.list_markers", json!({}))["data"]["count"]
            .as_u64()
            .unwrap(),
        tempo_count_before_del
    );
    assert_eq!(
        undo_log.borrow().len(),
        undo_before_protected,
        "protected no-op must not create undo step"
    );

    let highest_idx = tempo_count_before_del - 1;
    let deleted_tempo = call_lua(
        &lua,
        temp.path(),
        "tempo.delete_marker",
        json!({"marker_index": highest_idx}),
    );
    assert_eq!(deleted_tempo["ok"], true, "{deleted_tempo}");
    assert_eq!(
        deleted_tempo["data"]["remaining"].as_u64().unwrap(),
        tempo_count_before_del - 1
    );
    let cleared = call_lua(&lua, temp.path(), "tempo.clear_all", json!({}));
    assert_eq!(cleared["ok"], true, "{cleared}");
    assert_eq!(cleared["data"]["remaining"], 0);
    assert_eq!(
        call_lua(&lua, temp.path(), "tempo.list_markers", json!({}))["data"]["count"],
        0
    );

    let single_delete = call_lua(
        &lua,
        temp.path(),
        "marker.delete",
        json!({"marker_index": 0}),
    );
    assert_eq!(single_delete["ok"], true, "{single_delete}");

    // REAPER numbers markers and regions in separate namespaces: collisions need is_region.
    lua.load(
        "local st = __test_state; table.insert(st.markers_list, { is_region = false, pos = 500, rgnend = 0, name = 'ColM', num = 777, color = 0 }); table.insert(st.markers_list, { is_region = true, pos = 600, rgnend = 610, name = 'ColR', num = 777, color = 0 })",
    )
    .exec()
    .unwrap();
    let ambiguous = call_lua(
        &lua,
        temp.path(),
        "marker.delete",
        json!({"marker_number": 777}),
    );
    assert_eq!(
        ambiguous["ok"], false,
        "colliding marker_number without is_region must fail"
    );
    let del_region_only = call_lua(
        &lua,
        temp.path(),
        "marker.delete",
        json!({"marker_number": 777, "is_region": true}),
    );
    assert_eq!(del_region_only["ok"], true, "{del_region_only}");
    let left_after = call_lua(&lua, temp.path(), "marker.get_all", json!({}));
    let col_entries = left_after["data"]["markers"].as_array().unwrap();
    assert_eq!(col_entries.iter().filter(|m| m["number"] == 777).count(), 1);
    assert!(col_entries.iter().any(|m| m["name"] == "ColM"));
    let cleanup_col = call_lua(
        &lua,
        temp.path(),
        "marker.delete",
        json!({"marker_number": 777, "is_region": false}),
    );
    assert_eq!(cleanup_col["ok"], true);

    for label in [
        "MCP: marker_add",
        "MCP: marker_add_region",
        "MCP: marker_edit",
        "MCP: marker_delete",
        "MCP: markers_apply",
        "MCP: tempo_add_marker",
        "MCP: tempo_edit_marker",
        "MCP: tempo_delete_marker",
        "MCP: tempo_clear_all",
    ] {
        assert!(
            undo_log.borrow().iter().any(|entry| entry == label),
            "missing undo {label}"
        );
    }
}

#[test]
fn lua_render_handlers_dry_run_restore_settings_and_read_back_outputs() {
    let temp = tempfile::tempdir().unwrap();
    let root_str = temp.path().to_string_lossy().replace('\\', "/");
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.rcfg_num = {
          RENDER_SETTINGS = 0, RENDER_BOUNDSFLAG = 1, RENDER_STARTPOS = 0.0, RENDER_ENDPOS = 10.0,
          RENDER_ADDTOPROJ = 0, RENDER_NORMALIZE = 0, RENDER_DELAY = 0.0, PROJECT_SRATE = 48000,
          RENDER_NORMALIZE_TARGET = 0.5,
        }
        state.rcfg_str = { RENDER_FILE = "orig_dir", RENDER_PATTERN = "orig_pat", RENDER_FORMAT = "evaw" }
        state.meta_store = {}
        state.peak_db = -9.0
        state.last_bounds = nil
        state.rendered_paths = {}

        reaper.GetSetProjectInfo = function(_, key, value, set)
          if set then
            state.rcfg_num[key] = value
            __test_command("rcfg_num:" .. key)
          end
          return state.rcfg_num[key] or 0
        end
        local function resolve_targets()
          local dir = state.rcfg_str.RENDER_FILE or ""
          local pat = state.rcfg_str.RENDER_PATTERN or ""
          local fmt = state.rcfg_str.RENDER_FORMAT or "evaw"
          local ext = fmt == "evaw" and "wav" or (fmt == "calf" and "flac" or "wav")
          local settings = math.floor(state.rcfg_num.RENDER_SETTINGS or 0)
          local src = settings % 4
          local list = {}
          local function add_path(p)
            list[#list + 1] = p
          end
          if src == 3 or src == 0 and (settings & 128) ~= 0 then
            -- handled by selected-track branch below via src==3 only
          end
          if src == 3 and not pat:find("%$track") and not pat:find("%$tracknumber") then
            add_path(dir .. "/" .. pat .. "." .. ext)
          elseif src == 3 or (settings & 128) ~= 0 then
            for i = 0, #state.tracks - 1 do
              local t = state.tracks[i + 1]
              if t.selected then
                local name = t.name:gsub("[^%w%-_]", "_")
                local p_name = pat:gsub("%$tracknumber", tostring(i + 1)):gsub("%$track", function() return name end)
                add_path(dir .. "/" .. p_name .. "." .. ext)
              end
            end
            if #list == 0 then add_path(dir .. "/" .. pat .. "." .. ext) end
          else
            add_path(dir .. "/" .. pat .. "." .. ext)
          end
          return list
        end
        reaper.GetSetProjectInfo_String = function(_, key, value, set)
          if key == "RENDER_TARGETS" then
            return true, table.concat(resolve_targets(), ";")
          end
          if key == "RENDER_METADATA" then
            if set then
              local tag, val = tostring(value):match("^([^|]+)|(.*)$")
              if tag then state.meta_store[tag] = val end
              return true
            end
            return true, state.meta_store[value] or ""
          end
          if set then
            state.rcfg_str[key] = value
            __test_command("rcfg_str:" .. key)
            return true
          end
          return true, state.rcfg_str[key] or ""
        end
        reaper.Main_OnCommand = function(cmd, _)
          if cmd == 42230 then
            __test_command("render_exec")
            state.last_bounds = { state.rcfg_num.RENDER_STARTPOS, state.rcfg_num.RENDER_ENDPOS, state.rcfg_num.RENDER_BOUNDSFLAG }
            for _, p in ipairs(resolve_targets()) do
              local f = io.open(p, "wb")
              if f then
                f:write("RENDERED-AUDIO-BYTES")
                f:close()
                state.rendered_paths[#state.rendered_paths + 1] = p
              end
            end
          elseif cmd == 41999 or cmd == 40209 then
            __test_command("render_item_fx_cmd:" .. cmd)
            for _, entry in ipairs(state.items_sel) do
              entry.takes = (entry.takes or 1) + 1
            end
          end
        end
        reaper.PCM_Source_CreateFromFile = function(path)
          local f = io.open(path, "rb")
          if not f then return nil end
          f:close()
          return { path = path }
        end
        reaper.CalculateNormalization = function(_, _, target_db, _, _)
          if target_db == 0 then return 10 ^ (-state.peak_db / 20) end
          return 10 ^ (-state.peak_db / 20) / 10
        end
        reaper.PCM_Source_Destroy = function() end
        reaper.GetMediaSourceFileName = function() return nil end
        reaper.GetMediaSourceLength = function() return 2.0 end
        reaper.UpdateArrange = function() end

        state.marks = {
          { isr = true, pos = 10.0, rend = 14.0, name = "IntroSec", num = 11 },
          { isr = true, pos = 20.0, rend = 26.0, name = "MainSec", num = 12 },
        }
        reaper.CountProjectMarkers = function(_) return #state.marks end
        reaper.EnumProjectMarkers3 = function(_, idx)
          local m = state.marks[idx + 1]
          if not m then return false, false, 0, 0, "", 0, 0 end
          return true, m.isr, m.pos, m.rend, m.name, m.num, 0
        end

        state.it_list = {
          { pos = 10.0, len = 4.0, takes = 1, track_id = 101 },
          { pos = 20.0, len = 4.0, takes = 1, track_id = 101 },
          { pos = 30.0, len = 4.0, takes = 1, track_id = 102 },
        }
        state.track_items_map = { [101] = { state.it_list[1], state.it_list[2] }, [102] = { state.it_list[3] } }
        state.items_sel = {}
        reaper.CountMediaItems = function(_) return #state.it_list end
        reaper.GetMediaItem = function(_, idx) return state.it_list[idx + 1] end
        reaper.CountTrackMediaItems = function(id) return #(state.track_items_map[id] or {}) end
        reaper.GetTrackMediaItem = function(id, ii)
          local t = state.track_items_map[id]
          return t and t[ii + 1] or nil
        end
        reaper.GetMediaItemTrack = function(it) return it.track_id end
        reaper.GetActiveTake = function(it) return it end
        reaper.TakeIsMIDI = function() return false end
        reaper.GetTake = function(it, k) return k == 0 and it or nil end
        reaper.CountTakes = function(it) return it.takes or 1 end
        reaper.GetMediaItemInfo_Value = function(it, k) return k == "D_POSITION" and it.pos or it.len end
        reaper.GetMediaItemTakeInfo_Value = function(it, k) return k == "IP_TAKENUMBER" and 0 or 1 end
        reaper.GetSetMediaItemTakeInfo_String = function(_, _, _, _) return true, "Take 1" end
        reaper.SelectAllMediaItems = function(_, sel)
          state.items_sel = {}
          if sel then for _, it in ipairs(state.it_list) do state.items_sel[#state.items_sel + 1] = it end end
        end
        reaper.SetMediaItemSelected = function(it, sel)
          for i, x in ipairs(state.items_sel) do
            if x == it and not sel then table.remove(state.items_sel, i) break end
          end
          if sel then state.items_sel[#state.items_sel + 1] = it end
        end
        reaper.GetSelectedMediaItem = function(_, i)
          local entry = state.items_sel[i + 1]
          return entry
        end
        reaper.CountSelectedMediaItems = function() return #state.items_sel end
        reaper.SetEditCurPos = function(sec) state.cursor = sec end
        reaper.ValidatePtr2 = function() return true end
        "#,
    )
    .exec()
    .unwrap();

    // Default mock markers via custom EnumProjectMarkers3: region indices 0 and 1.
    let region0_index = 0_u64;

    // Dry-run all six render handlers that take dry_run.
    let before_cfg_num: std::collections::BTreeMap<String, f64> = lua
        .load("local t = {}; for k, v in pairs(__test_state.rcfg_num) do t[k] = v end; return t")
        .eval()
        .unwrap();
    let before_tracks_sel: (bool, bool) = lua
        .load("return __test_state.tracks[1].selected, __test_state.tracks[2].selected")
        .eval()
        .unwrap();
    let commands_before = command_log.borrow().len();
    let undo_before = undo_log.borrow().len();

    let out_mix = format!("{root_str}/mix.wav");
    let out_stems = format!("{root_str}/stems_dry");
    let out_regs = format!("{root_str}/regions_dry");
    let dry_calls = [
        (
            "render.project",
            json!({"output_path": out_mix, "start_time": 1.0, "end_time": 5.0}),
        ),
        (
            "render.stems",
            json!({"output_folder": out_stems, "track_indices": [0, 1]}),
        ),
        (
            "render.region",
            json!({"region_index": region0_index, "output_path": format!("{root_str}/r_dry.wav")}),
        ),
        (
            "render.regions",
            json!({"output_folder": out_regs, "region_indices": [0, 1]}),
        ),
        ("render.item_fx", json!({"item_indices": [0, 2]})),
        ("render.set_metadata", json!({"title": "Dry Title"})),
    ];
    for (command, args) in &dry_calls {
        let r = dry_run_lua(&lua, temp.path(), command, args.clone(), "MCP: render-dry");
        assert_eq!(r["ok"], true, "{command} dry-run failed: {r}");
        assert_eq!(r["data"]["dry_run"], true, "{command} missing dry_run flag");
    }
    let after_cfg_num: std::collections::BTreeMap<String, f64> = lua
        .load("local t = {}; for k, v in pairs(__test_state.rcfg_num) do t[k] = v end; return t")
        .eval()
        .unwrap();
    assert_eq!(
        after_cfg_num, before_cfg_num,
        "dry-run mutated render config"
    );
    let after_dry_sel: (bool, bool) = lua
        .load("return __test_state.tracks[1].selected, __test_state.tracks[2].selected")
        .eval()
        .unwrap();
    assert_eq!(
        after_dry_sel, before_tracks_sel,
        "dry-run changed track selection"
    );
    assert_eq!(
        command_log.borrow().len(),
        commands_before,
        "dry-run called render/config write APIs"
    );
    assert_eq!(
        undo_log.borrow().len(),
        undo_before,
        "dry-run created undo steps"
    );

    // Real master render + overwrite refusal + settings restore.
    let mix = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({"output_path": out_mix, "start_time": 1.0, "end_time": 5.0, "tail_seconds": 0.5}),
    );
    assert_eq!(mix["ok"], true, "{mix}");
    assert_eq!(mix["data"]["rendered"], true);
    assert!((mix["data"]["files"][0]["peak_dbfs"].as_f64().unwrap() - (-9.0)).abs() < 0.05);
    assert_eq!(mix["data"]["silent"], false);
    let mix_bounds: (f64, f64, f64) = lua
        .load("local b = __test_state.last_bounds; return b[1], b[2], b[3]")
        .eval()
        .unwrap();
    assert!((mix_bounds.0 - 1.0).abs() < 1e-6);
    assert!((mix_bounds.1 - 5.5).abs() < 1e-6);
    assert!(fs::metadata(&out_mix).unwrap().len() > 0);
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "render.project",
            json!({"output_path": out_mix, "overwrite": false})
        )["ok"],
        false,
        "existing file without overwrite must fail"
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "render.project",
            json!({"output_path": out_mix, "overwrite": true})
        )["ok"],
        true,
        "overwrite=true failed"
    );
    assert!(render_cfg_restored(&lua));

    // Reference track exclusion during master render + mute restoration + time_selection bounds.
    lua.load(
        r#"
        local state = __test_state
        reaper.GetSet_LoopTimeRange2 = function() return 2.0, 9.0 end
        local orig_main_cmd = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, flg)
          if cmd == 42230 then
            local snap = {}
            for i = 0, #state.tracks - 1 do
              local tr = reaper.GetTrack(0, i)
              snap[i + 1] = reaper.GetMediaTrackInfo_Value(tr, "B_MUTE")
            end
            state.mutes_during_render = snap
          end
          return orig_main_cmd(cmd, flg)
        end
        for i = 0, #state.tracks - 1 do
          reaper.SetMediaTrackInfo_Value(reaper.GetTrack(0, i), "B_MUTE", 0)
        end
        reaper.SetMediaTrackInfo_Value(reaper.GetTrack(0, 0), "B_MUTE", 1)
        "#,
    )
    .exec()
    .unwrap();
    let out_excl = format!("{root_str}/mix_no_ref.wav");
    let excl_res = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({
            "output_path": out_excl,
            "start_time": 0.0, "end_time": 4.0, "overwrite": true,
            "exclude_track_indices": [1]
        }),
    );
    assert_eq!(excl_res["ok"], true, "{excl_res}");
    let excl_snap: Vec<f64> = lua
        .load("return __test_state.mutes_during_render")
        .eval()
        .unwrap();
    let m1 = lua
        .load("local m = reaper.GetMediaTrackInfo_Value; return m(reaper.GetTrack(0, 0), 'B_MUTE'), m(reaper.GetTrack(0, 1), 'B_MUTE')")
        .eval::<(f64, f64)>()
        .unwrap();
    assert!(
        excl_snap[1] > 0.5,
        "excluded track 1 should be muted during render: {excl_snap:?}"
    );
    assert!(
        excl_snap[0] > 0.5,
        "track 0 was user-muted and NOT excluded: must NOT be unmuted during render: {excl_snap:?}"
    );
    assert_eq!(
        m1.0, 1.0,
        "track 0 original mute state should be restored: {m1:?}"
    );
    assert_eq!(
        m1.1, 0.0,
        "track 1 original mute state should be restored: {m1:?}"
    );

    let ts_res = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({
            "output_path": format!("{root_str}/mix_ts.wav"),
            "render_bounds": "time_selection", "overwrite": true,
            "track_indices": [0]
        }),
    );
    assert_eq!(ts_res["ok"], true, "{ts_res}");
    let ts_bounds: (f64, f64) = lua
        .load("local b = __test_state.last_bounds; return b[1], b[2]")
        .eval()
        .unwrap();
    assert!(
        (ts_bounds.0 - 2.0).abs() < 1e-6 && (ts_bounds.1 - 9.0).abs() < 1e-6,
        "{ts_bounds:?}"
    );

    // Stems render: explicit two tracks and pattern mismatch validation.
    let stems_out = format!("{root_str}/stems_real");
    let stems = call_lua(
        &lua,
        temp.path(),
        "render.stems",
        json!({"output_folder": stems_out, "track_indices": [0, 1]}),
    );
    assert_eq!(stems["ok"], true, "{stems}");
    assert_eq!(stems["data"]["stems"].as_array().unwrap().len(), 2);
    assert_eq!(stems["data"]["stems"][0]["track_index"], 0);
    assert_eq!(stems["data"]["stems"][1]["track_index"], 1);
    let bad_pat = call_lua(
        &lua,
        temp.path(),
        "render.stems",
        json!({"output_folder": format!("{root_str}/stems_bad"), "track_indices": [0, 1], "name_pattern": "fixed_without_track"}),
    );
    assert_eq!(
        bad_pat["ok"], false,
        "pattern without $track for 2 tracks must fail pre-render: {bad_pat}"
    );
    assert!(render_cfg_restored(&lua));
    let after_sel: (bool, bool) = lua
        .load("return __test_state.tracks[1].selected, __test_state.tracks[2].selected")
        .eval()
        .unwrap();
    assert_eq!(after_sel, (true, false));

    // Region single and batch renders.
    let r_single = call_lua(
        &lua,
        temp.path(),
        "render.region",
        json!({"region_index": 1, "output_path": format!("{root_str}/region1.wav"), "tail_seconds": 1.0}),
    );
    assert_eq!(r_single["ok"], true, "{r_single}");
    assert_eq!(r_single["data"]["region"]["name"], "MainSec");
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "render.region",
            json!({"region_index": 999, "output_path": format!("{root_str}/x.wav")})
        )["ok"],
        false
    );
    let r_batch = call_lua(
        &lua,
        temp.path(),
        "render.regions",
        json!({"output_folder": format!("{root_str}/regions_real"), "region_indices": [0, 1]}),
    );
    assert_eq!(r_batch["ok"], true, "{r_batch}");
    assert_eq!(r_batch["data"]["files"].as_array().unwrap().len(), 2);
    assert_eq!(r_batch["data"]["files"][0]["region_index"], 0);
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "render.regions",
            json!({"output_folder": out_regs, "region_indices": [0, 0]})
        )["ok"],
        false,
        "duplicate region_indices must fail"
    );

    // render.item_fx global indices, takes increase, selection restored, undo recorded.
    let undo_before_ifx = undo_log.borrow().len();
    let ifx = call_lua(
        &lua,
        temp.path(),
        "render.item_fx",
        json!({"item_indices": [0, 2]}),
    );
    assert_eq!(ifx["ok"], true, "{ifx}");
    assert_eq!(ifx["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(ifx["data"]["items"][0]["take_count"], 2);
    assert_eq!(ifx["data"]["items"][1]["item_index"], 2);
    let takes: Vec<u64> = lua.load("return {__test_state.it_list[1].takes, __test_state.it_list[2].takes, __test_state.it_list[3].takes}").eval().unwrap();
    assert_eq!(takes, vec![2, 1, 2]);
    assert!(undo_log.borrow().len() > undo_before_ifx);
    assert!(undo_log.borrow().iter().any(|l| l == "MCP: render_item_fx"));
    let bad_ifx = call_lua(
        &lua,
        temp.path(),
        "render.item_fx",
        json!({"item_indices": [0, 0]}),
    );
    assert_eq!(bad_ifx["ok"], false);

    // Metadata get/set/clear and empty error.
    let meta0 = call_lua(&lua, temp.path(), "render.get_metadata", json!({}));
    assert_eq!(meta0["ok"], true);
    let meta1 = call_lua(
        &lua,
        temp.path(),
        "render.set_metadata",
        json!({"title": "Song", "artist": "Me"}),
    );
    assert_eq!(meta1["ok"], true, "{meta1}");
    assert_eq!(meta1["data"]["metadata"]["title"], "Song");
    assert_eq!(meta1["data"]["embed_metadata"], true);
    let meta_clear = call_lua(
        &lua,
        temp.path(),
        "render.set_metadata",
        json!({"title": ""}),
    );
    assert_eq!(meta_clear["data"]["metadata"]["title"], Value::Null);
    let undo_before_empty_meta = undo_log.borrow().len();
    assert_eq!(
        call_lua(&lua, temp.path(), "render.set_metadata", json!({}))["ok"],
        false
    );
    assert_eq!(undo_log.borrow().len(), undo_before_empty_meta);

    // Overwrite=true must not destroy pre-existing target when render fails: previous bytes restored.
    let keep_path = format!("{root_str}/keep_existing.wav");
    fs::write(&keep_path, b"ORIGINAL-CONTENT-BEFORE-RENDER").unwrap();
    lua.load(
        r#"
        local orig = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, flg)
          if cmd == 42230 and __test_state.force_render_fail then
            error("simulated render engine crash")
          end
          return orig(cmd, flg)
        end
        __test_state.force_render_fail = true
        "#,
    )
    .exec()
    .unwrap();
    let failed_over = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({"output_path": keep_path, "start_time": 0.0, "end_time": 2.0, "overwrite": true}),
    );
    assert_eq!(failed_over["ok"], false, "{failed_over}");
    assert_eq!(
        fs::read_to_string(&keep_path).unwrap(),
        "ORIGINAL-CONTENT-BEFORE-RENDER",
        "failed overwrite must restore previous target file"
    );
    lua.load("__test_state.force_render_fail = false")
        .exec()
        .unwrap();
    // Also rollback when render 'succeeds' but produces no output file.
    lua.load(
        r#"
        reaper.Main_OnCommand = function(cmd, flg)
          if cmd == 42230 then return end
          __test_command("noop_action:" .. tostring(cmd))
        end
        "#,
    )
    .exec()
    .unwrap();
    let silent_fail_over = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({"output_path": keep_path, "start_time": 0.0, "end_time": 2.0, "overwrite": true}),
    );
    assert_eq!(silent_fail_over["ok"], false, "{silent_fail_over}");
    assert_eq!(
        fs::read_to_string(&keep_path).unwrap(),
        "ORIGINAL-CONTENT-BEFORE-RENDER"
    );
}

fn render_cfg_restored(lua: &Lua) -> bool {
    let vals: (f64, f64) = lua
        .load(
            "return __test_state.rcfg_num.RENDER_BOUNDSFLAG, __test_state.rcfg_num.RENDER_STARTPOS",
        )
        .eval()
        .unwrap();
    let file: String = lua
        .load("return __test_state.rcfg_str.RENDER_FILE")
        .eval()
        .unwrap();
    vals.0 == 1.0 && vals.1 == 0.0 && file == "orig_dir"
}

#[test]
fn lua_envelope_and_automation_handlers_validate_dry_run_and_transaction_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.envs_by_key = {}
        state.envs_by_id = {}
        state.env_next_id = 1
        state.auto_modes = {}
        state.fail_insert_at = nil

        local function make_env(key, name, chunk, seed_points)
          local id = state.env_next_id
          state.env_next_id = id + 1
          local rec = { id = id, key = key, name = name, points = {}, chunk = chunk }
          state.envs_by_id[id] = rec
          state.envs_by_key[key] = id
          for _, p in ipairs(seed_points or {}) do
            rec.points[#rec.points + 1] = { time = p[1], value = p[2], shape = p[3] or 0, tension = 0, selected = false }
          end
          table.sort(rec.points, function(a, b) return a.time < b.time end)
          return id
        end
        state.make_env = make_env

        make_env("T:101:Volume", "Volume", "<ENV>\nACT 1\nVIS 1\nARM 0\n>", { {1.0, 0.4}, {3.0, 0.8} })

        local ENV_ACTION_TO_NAME = {
          [40406] = "Volume", [40407] = "Pan", [40867] = "Mute",
          [40408] = "Volume (Pre-FX)", [40409] = "Pan (Pre-FX)", [41870] = "Width", [41869] = "Width (Pre-FX)",
        }

        reaper.TrackFX_GetCount = function(id) return id == 101 and 1 or 0 end
        reaper.TrackFX_GetNumParams = function(_, fx) return 16 end
        reaper.GetFXEnvelope = function(track, fx, param, create)
          local key = "F:" .. track .. ":" .. fx .. ":" .. param
          local id = state.envs_by_key[key]
          if not id and create then
            id = make_env(key, "Param Env", "<ENV>\nACT 0\nVIS 0\nARM 0\n>", { {0.0, 0.5} })
          end
          return id
        end
        reaper.GetTrackEnvelopeByName = function(track, name)
          return state.envs_by_key["T:" .. track .. ":" .. name]
        end
        reaper.CountEnvelopePoints = function(h) return #(state.envs_by_id[h].points) end
        reaper.CountEnvelopePointsEx = function(h, _) return #(state.envs_by_id[h].points) end
        reaper.GetEnvelopePoint = function(h, i)
          local p = state.envs_by_id[h].points[i + 1]
          if not p then return false, 0, 0, 0, 0, false end
          return true, p.time, p.value, p.shape, p.tension, p.selected
        end
        reaper.GetEnvelopePointEx = function(h, _, i) return reaper.GetEnvelopePoint(h, i) end
        reaper.InsertEnvelopePointEx = function(h, _, t, v, shape, tension, selected)
          if state.fail_insert_at and math.abs(t - state.fail_insert_at) < 1e-6 then
            return false
          end
          local pts = state.envs_by_id[h].points
          pts[#pts + 1] = { time = t, value = v, shape = shape or 0, tension = tension or 0, selected = selected and true or false }
          __test_command("env_insert")
          return true
        end
        reaper.InsertEnvelopePoint = function(h, t, v, shape, tension, selected)
          return reaper.InsertEnvelopePointEx(h, -1, t, v, shape, tension, selected)
        end
        reaper.DeleteEnvelopePointEx = function(h, _, idx)
          local pts = state.envs_by_id[h].points
          if not pts[idx + 1] then return false end
          table.remove(pts, idx + 1)
          __test_command("env_delete")
          return true
        end
        reaper.DeleteEnvelopePointRange = function(h, t0, t1)
          local pts = state.envs_by_id[h].points
          for i = #pts, 1, -1 do
            if pts[i].time >= t0 and pts[i].time <= t1 then table.remove(pts, i) end
          end
          return true
        end
        reaper.Envelope_SortPoints = function(h)
          local pts = state.envs_by_id[h].points
          table.sort(pts, function(a, b) return a.time < b.time end)
          return true
        end
        reaper.GetEnvelopeName = function(h) return true, state.envs_by_id[h].name end
        reaper.GetEnvelopeScalingMode = function() return 0 end
        reaper.ScaleToEnvelopeMode = function(_, v) return v end
        reaper.ScaleFromEnvelopeMode = function(_, v) return v end
        reaper.GetEnvelopeStateChunk = function(h) return true, state.envs_by_id[h].chunk end
        reaper.SetEnvelopeStateChunk = function(h, chunk)
          state.envs_by_id[h].chunk = chunk
          __test_command("env_chunk_set")
          return true
        end
        reaper.GetEnvelopeInfo_Value = function(h, key)
          local ch = state.envs_by_id[h].chunk
          if key == "B_ACTIVE" then return ch:match("ACT (%d)") == "1" and 1 or 0 end
          if key == "B_VISIBLE" then return ch:match("VIS (%d)") == "1" and 1 or 0 end
          if key == "B_ARM" then return ch:match("ARM (%d)") == "1" and 1 or 0 end
          return key == "I_TCPH" and 60 or 0
        end
        reaper.SetTrackAutomationMode = function(tr, mode)
          state.auto_modes[tr] = mode
          __test_command("auto_mode")
        end
        reaper.GetTrackAutomationMode = function(tr) return state.auto_modes[tr] or 0 end
        reaper.TrackList_AdjustWindows = function() end

        local old_main = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, flag)
          local env_name = ENV_ACTION_TO_NAME[cmd]
          if env_name then
            local sel_id = 101
            for _, tr in ipairs(state.tracks) do if tr.selected then sel_id = tr.id end end
            make_env("T:" .. sel_id .. ":" .. env_name, env_name, "<ENV>\nACT 1\nVIS 1\nARM 0\n>", { {0.0, 1.0} })
            __test_command("env_create_action")
            return
          end
          if old_main then return old_main(cmd, flag) end
        end
        reaper.SetOnlyTrackSelected = function(tr_id)
          for _, tr in ipairs(state.tracks) do tr.selected = (tr.id == tr_id) end
        end
        reaper.CountSelectedTracks = function() local n = 0 for _, tr in ipairs(state.tracks) do if tr.selected then n = n + 1 end end return n end
        reaper.GetSelectedTrack = function(_, i)
          local k = 0
          for _, tr in ipairs(state.tracks) do
            if tr.selected then k = k + 1; if k == i + 1 then return tr.id end end
          end
        end
        "#,
    )
    .exec()
    .unwrap();

    // Read-only envelope.get does not create missing envelopes.
    let vol_get = call_lua(
        &lua,
        temp.path(),
        "envelope.get",
        json!({"track_index": 0, "envelope_name": "Volume"}),
    );
    assert_eq!(vol_get["data"]["exists"], true);
    assert_eq!(vol_get["data"]["point_count"], 2);
    let mute_get = call_lua(
        &lua,
        temp.path(),
        "envelope.get",
        json!({"track_index": 0, "envelope_name": "Mute"}),
    );
    assert_eq!(mute_get["data"]["exists"], false);

    let commands_before = command_log.borrow().len();
    let undo_before = undo_log.borrow().len();
    let _vol_pts_before = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({"track_index": 0, "envelope_name": "Volume"}),
    );

    let dry_specs = [
        (
            "envelope.add_points",
            json!({"track_index": 0, "envelope_name": "Volume", "points": [{"time": 5.0, "value": 0.7}]}),
        ),
        (
            "envelope.delete_point",
            json!({"track_index": 0, "envelope_name": "Volume", "point_index": 0}),
        ),
        (
            "envelope.clear",
            json!({"track_index": 0, "envelope_name": "Volume"}),
        ),
        (
            "envelope.arm",
            json!({"track_index": 0, "envelope_name": "Volume", "arm": true}),
        ),
        (
            "track.set_automation_mode",
            json!({"track_index": 0, "mode": 3}),
        ),
        (
            "automation.apply",
            json!({"writes": [{"track_index": 0, "fx_index": 0, "param_index": 1, "points": [{"time": 2.0, "value": 0.5}]}]}),
        ),
    ];
    for (cmd, args) in &dry_specs {
        let r = dry_run_lua(&lua, temp.path(), cmd, args.clone(), "MCP: env-dry");
        assert_eq!(r["ok"], true, "{cmd} dry-run failed: {r}");
        assert_eq!(r["data"]["dry_run"], true, "{cmd} missing dry_run flag");
    }
    assert_eq!(
        command_log.borrow().len(),
        commands_before,
        "dry-run performed writes"
    );
    assert_eq!(
        undo_log.borrow().len(),
        undo_before,
        "dry-run created undo steps"
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "envelope.get",
            json!({"track_index": 0, "envelope_name": "Mute"})
        )["data"]["exists"],
        false,
        "dry-run add_points created missing envelope"
    );

    // Real add_points on track Volume and new FX param envelope (seed cleared).
    let add_v = call_lua(
        &lua,
        temp.path(),
        "envelope.add_points",
        json!({"track_index": 0, "envelope_name": "Volume", "points": [{"time": 7.0, "value": 0.2}, {"time": 5.0, "value": 0.6, "shape": 2}]}),
    );
    assert_eq!(add_v["ok"], true, "{add_v}");
    assert_eq!(add_v["data"]["points_added"], 2);
    assert_eq!(add_v["data"]["total_points"], 4);
    assert_eq!(add_v["data"]["points"][2]["time"], 5.0);

    let add_fx = call_lua(
        &lua,
        temp.path(),
        "envelope.add_points",
        json!({"track_index": 0, "fx_index": 0, "param_index": 2, "points": [{"time": 1.0, "value": 0.25}, {"time": 4.0, "value": 0.75}]}),
    );
    assert_eq!(add_fx["ok"], true, "{add_fx}");
    assert_eq!(add_fx["data"]["created"], true);
    assert_eq!(
        add_fx["data"]["total_points"], 2,
        "FX seed point at t=0 must be cleared on create"
    );

    // Invalid add_points never creates envelope or undo.
    let undo_before_bad = undo_log.borrow().len();
    for bad_args in [
        json!({"track_index": 0, "envelope_name": "Mute", "points": [{"time": 1.0, "value": 0.5}, {"time": 1.0, "value": 0.8}]}),
        json!({"track_index": 0, "envelope_name": "Mute", "points": [{"time": -1.0, "value": 0.5}]}),
        json!({"track_index": 0, "fx_index": 99, "param_index": 0, "points": [{"time": 1.0, "value": 0.5}]}),
    ] {
        assert_eq!(
            call_lua(&lua, temp.path(), "envelope.add_points", bad_args)["ok"],
            false
        );
    }
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "envelope.get",
            json!({"track_index": 0, "envelope_name": "Mute"})
        )["data"]["exists"],
        false,
        "failed validation created envelope"
    );
    assert_eq!(undo_log.borrow().len(), undo_before_bad);

    // delete_point and clear (range + full).
    let del = call_lua(
        &lua,
        temp.path(),
        "envelope.delete_point",
        json!({"track_index": 0, "envelope_name": "Volume", "point_index": 0}),
    );
    assert_eq!(del["data"]["remaining_points"], 3);
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "envelope.delete_point",
            json!({"track_index": 0, "envelope_name": "Volume", "point_index": 99})
        )["ok"],
        false
    );
    let clr_range = call_lua(
        &lua,
        temp.path(),
        "envelope.clear",
        json!({"track_index": 0, "envelope_name": "Volume", "start_time": 4.0, "end_time": 8.0}),
    );
    assert_eq!(clr_range["data"]["cleared_points"], 2, "{clr_range}");
    assert_eq!(clr_range["data"]["remaining_points"], 1);

    // arm sets ARM via chunk rewrite (ARM line added if missing).
    let arm_res = call_lua(
        &lua,
        temp.path(),
        "envelope.arm",
        json!({"track_index": 0, "fx_index": 0, "param_index": 2, "arm": true, "visible": true}),
    );
    assert_eq!(arm_res["ok"], true, "{arm_res}");
    assert_eq!(arm_res["data"]["envelope"]["armed"], true);
    assert_eq!(arm_res["data"]["envelope"]["visible"], true);

    // track.set_automation_mode.
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "track.set_automation_mode",
            json!({"track_index": 0, "mode": 3})
        )["data"]["mode"],
        3
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "track.set_automation_mode",
            json!({"track_index": 0, "mode": 9})
        )["ok"],
        false
    );

    // automation.apply atomic success across 2 envelopes in one undo.
    let _undo_before_tx = undo_log.borrow().len();
    let tx_ok = call_lua(
        &lua,
        temp.path(),
        "automation.apply",
        json!({"writes": [
            {"track_index": 0, "fx_index": 0, "param_index": 3, "points": [{"time": 0.5, "value": 0.1}, {"time": 2.5, "value": 0.9}], "ranges": [{"start_time": 0.0, "end_time": 3.0}]},
            {"track_index": 0, "fx_index": 0, "param_index": 4, "points": [{"time": 1.0, "value": 0.2}]}
        ]}),
    );
    assert_eq!(tx_ok["ok"], true, "{tx_ok}");
    assert_eq!(tx_ok["data"]["applied"], 2);
    let tx_undo_count: usize = undo_log
        .borrow()
        .iter()
        .filter(|l| l.as_str() == "MCP: automation_apply")
        .count();
    assert_eq!(
        tx_undo_count, 1,
        "transaction must record exactly one named undo"
    );

    // Duplicate target and out-of-range point rejected before write.
    let dup_tx = call_lua(
        &lua,
        temp.path(),
        "automation.apply",
        json!({"writes": [
            {"track_index": 0, "fx_index": 0, "param_index": 5, "points": [{"time": 1.0, "value": 0.2}]},
            {"track_index": 0, "fx_index": 0, "param_index": 5, "points": [{"time": 2.0, "value": 0.3}]}
        ]}),
    );
    assert_eq!(dup_tx["ok"], false);
    let outside_tx = call_lua(
        &lua,
        temp.path(),
        "automation.apply",
        json!({"writes": [
            {"track_index": 0, "fx_index": 0, "param_index": 5, "points": [{"time": 9.0, "value": 0.2}], "ranges": [{"start_time": 0.0, "end_time": 2.0}]}
        ]}),
    );
    assert_eq!(outside_tx["ok"], false);

    // Forced failure on second envelope write rolls back first envelope to preimage with NO new undo.
    let before_rb_a = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({"track_index": 0, "fx_index": 0, "param_index": 3}),
    )["data"]["points"]
        .clone();
    let before_rb_b = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({"track_index": 0, "fx_index": 0, "param_index": 4}),
    )["data"]["points"]
        .clone();
    let undo_before_rb = undo_log.borrow().len();
    lua.load("__test_state.fail_insert_at = 4.0")
        .exec()
        .unwrap();
    let rb = call_lua(
        &lua,
        temp.path(),
        "automation.apply",
        json!({"writes": [
            {"track_index": 0, "fx_index": 0, "param_index": 3, "points": [{"time": 1.5, "value": 0.33}]},
            {"track_index": 0, "fx_index": 0, "param_index": 4, "points": [{"time": 4.0, "value": 0.44}]}
        ]}),
    );
    assert_eq!(rb["ok"], false, "expected forced insert failure: {rb}");
    assert_eq!(
        undo_log.borrow().len(),
        undo_before_rb,
        "rolled-back transaction must not create undo"
    );
    lua.load("__test_state.fail_insert_at = nil")
        .exec()
        .unwrap();
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "envelope.get_points",
            json!({"track_index": 0, "fx_index": 0, "param_index": 3})
        )["data"]["points"],
        before_rb_a,
        "rollback failed to restore first envelope"
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "envelope.get_points",
            json!({"track_index": 0, "fx_index": 0, "param_index": 4})
        )["data"]["points"],
        before_rb_b,
        "rollback failed to restore second envelope"
    );

    for label in [
        "MCP: envelope_add_points",
        "MCP: envelope_delete_point",
        "MCP: envelope_clear",
        "MCP: envelope_arm",
        "MCP: track_set_automation_mode",
        "MCP: automation_apply",
    ] {
        assert!(
            undo_log.borrow().iter().any(|entry| entry == label),
            "missing undo {label}"
        );
    }
}

#[test]
fn lua_fx_extended_and_take_fx_handlers_validate_dry_run_and_readback() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, command_log) = mutation_lua(temp.path()).unwrap();
    let resource = temp.path().join("resource");
    let resource_str = resource.to_string_lossy().into_owned().replace('\\', "/");
    lua.load(
        r#"
        local res_path = "__RES_PATH__"
        reaper.GetResourcePath = function() return res_path end
        reaper.PreventUIRefresh = reaper.PreventUIRefresh or function() end
        reaper.UpdateArrange = reaper.PreventUIRefresh
        reaper.ColorToNative = function(r, g, b) return r * 65536 + g * 256 + b end
        reaper.GetMasterTrack = function() return 999 end

        local state = __test_state
        local master_track = { id = 999, name = "Master", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
          I_NCHAN = 2, B_MAINSEND = 0, I_SOLO = 0, I_FXEN = 1, fx = {}, sends = {} }
        state.fx_by_id = {}
        for i, t in ipairs(state.tracks) do
          state.fx_by_id[t.id] = {}
          t.sends = {}
          t.B_MAINSEND = 1
        end
        state.fx_by_id[999] = {}
        state.sends_by_id = {}
        for _, t in ipairs(state.tracks) do state.sends_by_id[t.id] = t.sends end
        state.sends_by_id[999] = master_track.sends

        local function info_wrap(key, orig)
          return function(id, ...)
            local rec = (id == 999) and master_track or nil
            if rec then
              if key == "IP_TRACKNUMBER" then return 0 end
              return rec[key] or 0
            end
            return orig(id, ...)
          end
        end
        local orig_info = reaper.GetMediaTrackInfo_Value
        local orig_set_info = reaper.SetMediaTrackInfo_Value
        local orig_track_name = reaper.GetTrackName
        local orig_set_name = reaper.GetSetMediaTrackInfo_String
        reaper.GetMediaTrackInfo_Value = function(id, key)
          if id == 999 then return info_wrap(key, orig_info)(999) end
          return orig_info(id, key)
        end
        reaper.SetMediaTrackInfo_Value = function(id, key, value)
          if id == 999 then master_track[key] = value return end
          return orig_set_info(id, key, value)
        end
        reaper.GetTrackName = function(id, _)
          if id == 999 then return true, "Master" end
          return orig_track_name(id)
        end
        reaper.GetSetMediaTrackInfo_String = function(id, key, val, set)
          if id == 999 then return true, "Master" end
          return orig_set_name(id, key, val, set)
        end

        local orig_insert = reaper.InsertTrackAtIndex
        reaper.InsertTrackAtIndex = function(index, sel)
          orig_insert(index, sel)
          local tr = reaper.GetTrack(0, index)
          state.fx_by_id[tr] = {}
          state.sends_by_id[tr] = {}
        end
        local orig_delete_track = reaper.DeleteTrack
        reaper.DeleteTrack = function(id)
          orig_delete_track(id)
          state.fx_by_id[id] = nil
          state.sends_by_id[id] = nil
        end

        local function make_eq_fx()
          local bands = {}
          for b = 0, 4 do
            local bt = ({[0]="0", "8", "8", "1", "4"})[b] or "8"
            bands[b] = { type_code = bt, enabled = b < 4, freq_norm = 0.25, gain_norm = 0.5, bw_norm = 0.3, bandidx = (b == 0 and 0 or (b - 1)) }
          end
          return {
            name = "ReaEQ", is_eq = true, enabled = true, preset = "", preset_index = 0,
            params = { [0]=0.25, [1]=0.5, [2]=0.3, [3]=0.25, [4]=0.5, [5]=0.3,
                       [6]=0.25, [7]=0.5, [8]=0.3, [9]=0.25, [10]=0.5, [11]=0.3,
                       [12]=0.1, [13]=0.5, [14]=0.5 },
            param_names = { [0]="Band 1 Freq", [1]="Band 1 Gain", [2]="Band 1 BW" },
            nc = { BANDTYPE0 = "0", BANDENABLED0 = "1", BANDTYPE1 = "8", BANDENABLED1 = "1",
                   BANDTYPE2 = "8", BANDENABLED2 = "1", BANDTYPE3 = "1", BANDENABLED3 = "1",
                   BANDTYPE4 = "4", BANDENABLED4 = "0" },
            bands = bands, presets = {"Default", "Bright"}, preset_num = 1,
          }
        end

        local function make_plugin_fx(name)
          if name:find("ReaEQ") then return make_eq_fx() end
          return {
            name = name, enabled = true, preset = "", preset_index = 0,
            params = { [0]=0.5, [1]=0.3, [2]=0.5 },
            param_names = { [0]="Threshold", [1]="Shape", [2]="Mix" },
            step_kind = { [0]="cont", [1]="enum", [2]="toggle" },
            nc = {}, presets = {"Factory"}, preset_num = 1,
          }
        end
        make_plugin_fx("ReaComp")
        state.fx_by_id[101][1] = make_plugin_fx("ReaComp")
        state.fx_by_id[101][2] = make_plugin_fx("ReaLimit")
        state.fx_by_id[102][1] = make_plugin_fx("ReaEQ")

        local function fx_list(owner, kind)
          if kind == "take" then return state.take_fx end
          return state.fx_by_id[owner] or {}
        end
        local function fx_entry(owner, idx, kind)
          return fx_list(owner, kind)[idx + 1]
        end

        local function fx_api(prefix, kind)
          reaper[prefix .. "GetCount"] = function(owner) return #fx_list(owner, kind) end
          reaper[prefix .. "GetNumParams"] = function(owner, fx)
            local c = 0
            for _ in pairs(fx_entry(owner, fx, kind).params) do c = c + 1 end
            return c
          end
          reaper[prefix .. "GetParamName"] = function(owner, fx, p)
            local f = fx_entry(owner, fx, kind)
            return true, f.param_names[p] or ("Param " .. p)
          end
          reaper[prefix .. "GetFXName"] = function(owner, fx)
            local f = fx_entry(owner, fx, kind)
            return f ~= nil, f and (f.renamed or f.name) or ""
          end
          reaper[prefix .. "GetEnabled"] = function(owner, fx) return fx_entry(owner, fx, kind).enabled end
          reaper[prefix .. "SetEnabled"] = function(owner, fx, en) fx_entry(owner, fx, kind).enabled = en end
          reaper[prefix .. "GetParam"] = function(owner, fx, p) return fx_entry(owner, fx, kind).params[p] or 0, 0, 1 end
          reaper[prefix .. "SetParam"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            f.params[p] = v
            __test_command(prefix .. "_set_param")
            return true
          end
          reaper[prefix .. "GetParamNormalized"] = function(owner, fx, p) return fx_entry(owner, fx, kind).params[p] or 0 end
          reaper[prefix .. "SetParamNormalized"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            f.params[p] = v
            __test_command(prefix .. "_set_norm")
            return true
          end
          reaper[prefix .. "FormatParamValueNormalized"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            if f.is_eq then
              local pt = p % 3
              local vc = math.max(0, math.min(1, v))
              if pt == 0 then return true, string.format("%.1f Hz", 20 * (1200 ^ vc)) end
              if pt == 1 then
                local max_amp = 10 ^ (12 / 20)
                local amp = vc <= 0.5 and (2 * vc) or (1 + (vc - 0.5) * 2 * (max_amp - 1))
                if amp <= 1e-6 then return true, "-inf dB" end
                return true, string.format("%.2f dB", 20 * math.log(amp, 10))
              end
              return true, string.format("%.2f oct", vc * 4)
            end
            if f.step_kind and f.step_kind[p] == "enum" then
              return true, ({"Off", "Low", "High"})[math.floor(v * 2 + 0.5) + 1]
            end
            if f.step_kind and f.step_kind[p] == "toggle" then
              return true, v >= 0.5 and "On" or "Off"
            end
            return true, string.format("%.2f dB", v * 60 - 60)
          end
          reaper[prefix .. "FormatParamValue"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            if f.is_eq then
              return reaper[prefix .. "FormatParamValueNormalized"](owner, fx, p, v)
            end
            return true, string.format("%.2f", v)
          end
          reaper[prefix .. "GetParameterStepSizes"] = function(owner, fx, p)
            local f = fx_entry(owner, fx, kind)
            local k = f.step_kind and f.step_kind[p]
            if k == "toggle" then return true, 1, 1, 1, true end
            if k == "enum" then return true, 0.5, 0.5, 0.5, false end
            return true, 0, 0, 0, false
          end
          reaper[prefix .. "GetInstrument"] = function() return -1 end
          reaper[prefix .. "SetPresetByIndex"] = function(owner, fx, idx) return true end
          reaper[prefix .. "GetPresetIndex"] = function(owner, fx)
            local f = fx_entry(owner, fx, kind)
            return (f.preset_num or 1) - 1, #(f.presets or {})
          end
          reaper[prefix .. "GetPreset"] = function(owner, fx)
            local f = fx_entry(owner, fx, kind)
            return true, (f.presets or { "Factory" })[f.preset_num or 1] or ""
          end
          reaper[prefix .. "SetPreset"] = function(owner, fx, name)
            local f = fx_entry(owner, fx, kind)
            for i, n in ipairs(f.presets or {}) do
              if n == name then f.preset_num = i return true end
            end
            return false
          end
          reaper[prefix .. "GetParameterStepCount"] = function(owner, fx, p) return 0 end
          reaper[prefix .. "GetParameterStepSizes2"] = reaper[prefix .. "GetParameterStepSizes"]
        end
        fx_api("TrackFX_", "track")
        fx_api("TakeFX_", "take")

        reaper.TrackFX_SetPresetByIndex = function(owner, fx, idx)
          local f = fx_entry(owner, fx, "track")
          if idx == -2 then f.factory_reset = true return true end
          if f.presets and f.presets[idx + 1] then
            f.preset_num = idx + 1
            __test_command("TrackFX_preset_step")
            return true
          end
          return false
        end

        reaper.TrackFX_AddByName = function(track, name, recfx, instantiate)
          if instantiate == 0 then
            for i, f in ipairs(fx_list(track, "track")) do
              if f.name:find(name:gsub("%%", ""), 1, true) or f.name:find(name, 1, true) then return i - 1 end
            end
            return -1
          end
          local list = fx_list(track, "track")
          local count = #list
          local pos = (instantiate <= -1000) and (-1000 - instantiate) or count
          if pos > count then pos = count end
          local created
          if name:lower():match("%.rfxchain$") then
            created = { make_plugin_fx("ChainPartA"), make_plugin_fx("ChainPartB") }
          else
            created = { make_plugin_fx(name) }
          end
          for i = #created, 1, -1 do
            table.insert(list, pos + 1, created[i])
          end
          __test_command("fx_add:" .. name)
          return pos
        end

        reaper.TakeFX_AddByName = function(take, name, instantiate)
          local list = state.take_fx
          local count = #list
          local pos = (instantiate <= -1000) and (-1000 - instantiate) or count
          if pos > count then pos = count end
          table.insert(list, pos + 1, make_plugin_fx(name))
          __test_command("take_fx_add")
          return pos
        end

        reaper.TrackFX_Delete = function(track, fx)
          local list = fx_list(track, "track")
          if not list[fx + 1] then return false end
          table.remove(list, fx + 1)
          __test_command("fx_delete")
          return true
        end
        reaper.TakeFX_Delete = function(_, fx)
          if not state.take_fx[fx + 1] then return false end
          table.remove(state.take_fx, fx + 1)
          __test_command("take_fx_delete")
          return true
        end
        reaper.TrackFX_CopyToTrack = function(src, fx, dst, dest_fx, is_move)
          local s = fx_list(src, "track")
          local entry = table.remove(s, fx + 1)
          table.insert(fx_list(dst, "track"), dest_fx + 1, entry)
          __test_command(is_move and "fx_move_x" or "fx_copy_x")
        end
        reaper.TrackFX_Show = function() return true end
        reaper.TrackFX_GetParameterStepCount = function() return 0 end

        reaper.TrackFX_GetNamedConfigParm = function(owner, fx, key)
          local f = fx_entry(owner, fx, "track")
          if not f then return false, "" end
          if key == "instance_oversample_shift" then return true, tostring(f.oversample or 0) end
          if f.nc and f.nc[key] ~= nil then return true, f.nc[key] end
          return false, ""
        end
        reaper.TrackFX_SetNamedConfigParm = function(owner, fx, key, value)
          local f = fx_entry(owner, fx, "track")
          if not f then return false end
          if key == "instance_oversample_shift" then f.oversample = tonumber(value) or 0
          elseif key == "renamed_name" then f.renamed = value
          else
            f.nc = f.nc or {}
            f.nc[key] = tostring(value)
            local bnum = tonumber(key:match("^BANDTYPE(%d+)$"))
            if bnum and f.bands and f.bands[bnum] then f.bands[bnum].type_code = tostring(value) end
            local ennum = tonumber(key:match("^BANDENABLED(%d+)$"))
            if ennum and f.bands and f.bands[ennum] then f.bands[ennum].enabled = tostring(value) == "1" end
          end
          return true
        end
        reaper.TrackFX_GetEQ = function(track, instantiate)
          for i, f in ipairs(fx_list(track, "track")) do
            if f.is_eq then return i - 1 end
          end
          if instantiate then return reaper.TrackFX_AddByName(track, "ReaEQ", false, -1) end
          return -1
        end
        reaper.TrackFX_GetEQParam = function(track, fx, p)
          local f = fx_entry(track, fx, "track")
          if not f or not f.is_eq then return false, 0, 0, 0, 0 end
          local bnum = math.floor(p / 3)
          local b = f.bands[bnum] or f.bands[0]
          local pt = p % 3
          local bt = tonumber(b.type_code) or 8
          local normval = (pt == 0 and b.freq_norm) or (pt == 1 and b.gain_norm) or b.bw_norm
          return true, (p == 0 and bnum == 0 and 1 or 2), b.bandidx, pt, normval
        end
        reaper.TrackFX_SetEQParam = function(track, fx, bandtype, bandidx, paramtype, val, isnorm)
          local f = fx_entry(track, fx, "track")
          local norm = val
          if not isnorm then
            if paramtype == 0 then
              norm = math.log(math.max(20, math.min(24000, val)) / 20) / math.log(1200)
            elseif paramtype == 1 then
              local amp = 10 ^ (val / 20)
              local max_amp = 10 ^ (12 / 20)
              norm = amp <= 1 and (amp / 2) or (0.5 + (amp - 1) / (2 * (max_amp - 1)))
            else
              norm = val / 4
            end
          end
          for b = 0, 4 do
            local bb = f.bands[b]
            local bt_cur = (b == 0 and 1 or 2)
            if bb and bb.bandidx == bandidx and (bandtype == -1 or bt_cur == bandtype) then
              if paramtype == 0 then bb.freq_norm = norm elseif paramtype == 1 then bb.gain_norm = norm else bb.bw_norm = norm end
              f.params[b * 3 + paramtype] = norm
              break
            end
          end
          f.last_eq_set = { bandtype = bandtype, bandidx = bandidx, paramtype = paramtype, val = val, isnorm = isnorm }
          __test_command("eq_set_param")
          return true
        end
        reaper.TrackFX_SetEQBandEnabled = function(track, fx, bt, bi, enabled)
          local f = fx_entry(track, fx, "track")
          for b = 0, 4 do if f.bands[b].bandidx == bi then f.bands[b].enabled = enabled end end
          __test_command("eq_band_enabled")
          return true
        end
        reaper.TrackFX_GetEQBandEnabled = function(track, fx, bt, bi)
          return fx_entry(track, fx, "track").bands[bi].enabled
        end
        reaper.TrackFX_SetPinMappings = function(track, fx, io, pin, low, high)
          __test_command("pin_map:" .. fx .. ":" .. pin .. ":" .. low)
          return true
        end
        reaper.TrackFX_GetFXName = function(track, fx)
          local f = fx_entry(track, fx, "track")
          return f ~= nil, f and (f.renamed or f.name) or ""
        end

        -- Sends / routing mocks
        reaper.CreateTrackSend = function(src, dst)
          local list = state.sends_by_id[src] or {}
          state.sends_by_id[src] = list
          list[#list + 1] = { dst = dst, D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0, I_SRCCHAN = 0, I_DSTCHAN = 0 }
          __test_command("create_send")
          return #list - 1
        end
        reaper.GetTrackNumSends = function(track, cat)
          if cat == 1 then return 0 end
          return #(state.sends_by_id[track] or {})
        end
        reaper.GetTrackSendInfo_Value = function(track, cat, idx, key)
          local s = (state.sends_by_id[track] or {})[idx + 1]
          if not s then return 0 end
          if key == "P_DESTTRACK" then return s.dst end
          return s[key] or 0
        end
        reaper.SetTrackSendInfo_Value = function(track, cat, idx, key, val)
          local s = state.sends_by_id[track][idx + 1]
          if type(val) == "boolean" then val = val and 1 or 0 end
          s[key] = val
          __test_command("set_send:" .. key)
          return true
        end

        -- Take resolution for take_fx_*
        state.take_fx = {}
        reaper.GetMediaItem = function(_, idx) return idx == 0 and 201 or nil end
        reaper.GetMediaItemTrack = function(item) return 101 end
        reaper.GetActiveTake = function(item) return 301 end
        reaper.GetTake = function(item, idx) return idx == 0 and 301 or nil end
        reaper.GetMediaItemTakeInfo_Value = function(take, key) return key == "IP_TAKENUMBER" and 0 or 0 end
        reaper.GetMediaItemInfo_Value = function(item, key) return 101 end
        reaper.TakeFX_SetParam = function(take, fx, p, val)
          local f = state.take_fx[fx + 1]
          if not f then return false end
          f.params[p] = val
          __test_command("take_fx_set_param")
          return true
        end
        reaper.TakeFX_SetEnabled = function(take, fx, en)
          state.take_fx[fx + 1].enabled = en
          __test_command("take_fx_set_enabled")
        end

        -- State chunk with FX blocks for save/get_chunk and staging track import
        local function make_chunk_for(id, tag)
          local list = state.fx_by_id[id] or {}
          if #list == 0 then return "<TRACK\nNAME " .. id .. "\n>" end
          local parts = { "<TRACK", tag, "SHOW 0" }
          for i, f in ipairs(list) do
            parts[#parts + 1] = "BYPASS 0 0 0\n<" .. f.name .. "\nPRESET " .. (f.preset or "") .. "\nWAK 0 0\n>\n"
          end
          parts[#parts + 1] = ">\n>"
          return table.concat(parts, "\n")
        end
        reaper.GetTrackStateChunk = function(id, _, _)
          return true, make_chunk_for(id, "<FXCHAIN")
        end
        reaper.SetTrackStateChunk = function(id, chunk, _)
          state.fx_by_id[id] = state.fx_by_id[id] or {}
          local count = 0
          for line in (chunk .. "\n"):gmatch("(.-)\n") do
            if line:match("^BYPASS") then count = count + 1 end
          end
          local list = {}
          for i = 1, count do list[i] = make_plugin_fx("ImportedFX" .. i) end
          state.fx_by_id[id] = list
          __test_command("set_chunk")
          return true
        end
        reaper.GetItemStateChunk = function(item, _, _)
          local parts = { "<ITEM", "<TAKEFX" }
          for i, f in ipairs(state.take_fx) do
            parts[#parts + 1] = "BYPASS 0 0 0\n<" .. f.name .. "\nWAK 0 0\n>\n"
          end
          parts[#parts + 1] = ">\n>"
          return true, table.concat(parts, "\n")
        end
        "#
        .replace("__RES_PATH__", &resource_str),
    )
    .exec()
    .unwrap();

    let mut dry_targets = vec![
        ("fx.add", json!({"track_index":0,"fx_name":"ReaVerbate"})),
        (
            "fx.set_param",
            json!({"track_index":0,"fx_index":0,"param":"Threshold","normalized_value":0.8}),
        ),
        (
            "fx.copy_to_track",
            json!({"src_track_index":0,"fx_index":0,"dest_track_index":1}),
        ),
        (
            "fx.set_oversampling",
            json!({"track_index":0,"fx_index":1,"level":2}),
        ),
        ("fx.save_chain", json!({"track_index":0,"name":"DryChain"})),
        (
            "fx.load_chain",
            json!({"track_index":0,"name":"MissingDryChain"}),
        ),
        (
            "fx.eq_set_band",
            json!({"track_index":1,"band":1,"paramtype":1,"value":3.0}),
        ),
        ("fx.parallel_compression", json!({"source_tracks":[0,1]})),
        (
            "sidechain.setup",
            json!({"mode":"full","source_track":0,"target_track":1}),
        ),
        (
            "track.create_bus",
            json!({"name":"DryBus","source_track_indices":[0,1]}),
        ),
        (
            "fx.setup_chain",
            json!({"preset":"drum_bus","source_tracks":[0,1]}),
        ),
        ("take_fx.add", json!({"item_index":0,"fx_name":"ReaEQ"})),
    ];
    for (cmd, args) in dry_targets.drain(..) {
        let undo_before = undo_log.borrow().len();
        let before_count = call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":0}));
        if cmd == "fx.load_chain" {
            // Missing chain must fail cleanly without undo even in dry-run.
            let res = dry_run_lua(&lua, temp.path(), cmd, args, &format!("MCP: {cmd}"));
            assert_eq!(res["ok"], false, "{cmd} should reject missing chain: {res}");
            assert_eq!(
                undo_log.borrow().len(),
                undo_before,
                "{cmd} dry-run created undo"
            );
            continue;
        }
        let res = dry_run_lua(&lua, temp.path(), cmd, args, &format!("MCP: {cmd}"));
        assert_eq!(res["ok"], true, "{cmd} dry-run failed: {res}");
        assert_eq!(res["data"]["dry_run"], true, "{cmd} missing dry_run flag");
        assert_eq!(
            undo_log.borrow().len(),
            undo_before,
            "{cmd} dry-run created undo"
        );
        let after_count = call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":0}));
        assert_eq!(
            after_count["data"]["fx_count"], before_count["data"]["fx_count"],
            "{cmd} dry-run changed FX count"
        );
    }
    // Partial set_preferences dry-run via non-undo command check: run dry_run explicitly.
    let sp_dry = dry_run_lua(
        &lua,
        temp.path(),
        "fx.set_preferences",
        json!({"preferences":{"eq":"ReaEQ"}}),
        "MCP: fx_set_preferences",
    );
    assert_eq!(sp_dry["data"]["dry_run"], true, "{sp_dry}");
    assert!(
        !temp.path().join("fx_prefs.json").exists(),
        "dry-run wrote fx_prefs.json"
    );

    // 1. fx.add + fx.find
    let added = call_lua(
        &lua,
        temp.path(),
        "fx.add",
        json!({"track_index":0,"fx_name":"ReaVerbate"}),
    );
    assert_eq!(added["ok"], true, "{added}");
    assert_eq!(added["data"]["fx_index"], 2, "{added}");
    let found0 = call_lua(
        &lua,
        temp.path(),
        "fx.find",
        json!({"track_index":1,"fx_name":"ReaEQ"}),
    );
    assert_eq!(found0["data"]["found"], true);
    assert_eq!(found0["data"]["fx_index"], 0);

    // 2. fx.set_param formatted_value, normalized_value, relative + validation failures
    let sp = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({
            "track_index":0, "fx_index":0, "param":"Threshold", "formatted_value":"-30 dB"
        }),
    );
    assert_eq!(sp["ok"], true, "{sp}");
    assert_eq!(sp["data"]["exact"], true, "{sp}");
    let sp_norm = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({
            "track_index":0, "fx_index":0, "param":0, "normalized_value":0.75
        }),
    );
    assert_eq!(sp_norm["data"]["normalized"], 0.75);
    let sp_rel = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({
            "track_index":0, "fx_index":0, "param":0, "relative":-0.25
        }),
    );
    assert!(
        (sp_rel["data"]["normalized"].as_f64().unwrap() - 0.5).abs() < 1e-4,
        "{sp_rel}"
    );
    let before_err_undo = undo_log.borrow().len();
    let bad_param = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({
            "track_index":0, "fx_index":0, "param":"NoSuchParamXYZ", "normalized_value":0.5
        }),
    );
    assert_eq!(bad_param["ok"], false);
    let out_of_range = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({
            "track_index":0, "fx_index":0, "param":0, "normalized_value":1.5
        }),
    );
    assert_eq!(out_of_range["ok"], false);
    assert_eq!(
        undo_log.borrow().len(),
        before_err_undo,
        "failed fx.set_param created undo"
    );

    // 3. fx.copy_to_track and oversampling
    let copied = call_lua(
        &lua,
        temp.path(),
        "fx.copy_to_track",
        json!({
            "src_track_index":0, "fx_index":0, "dest_track_index":1, "position":0
        }),
    );
    assert_eq!(copied["ok"], true, "{copied}");
    assert_eq!(copied["data"]["dest_fx_count"], 2);
    let os = call_lua(
        &lua,
        temp.path(),
        "fx.set_oversampling",
        json!({
            "track_index":0, "fx_index":1, "level":3
        }),
    );
    assert_eq!(os["data"]["oversampling"], 3, "{os}");

    // 4. Presets list restores state
    let before_preset = lua
        .load("return __test_state.fx_by_id[101][1].preset_num")
        .eval::<i64>()
        .unwrap();
    let presets = call_lua(
        &lua,
        temp.path(),
        "fx.list_presets",
        json!({
            "track_index":0, "fx_index":0
        }),
    );
    assert_eq!(presets["ok"], true, "{presets}");
    let after_preset = lua
        .load("return __test_state.fx_by_id[101][1].preset_num")
        .eval::<i64>()
        .unwrap();
    assert_eq!(
        before_preset, after_preset,
        "fx.list_presets did not restore preset"
    );

    // 5. Save chain, list chains, load chain, get chunk
    let saved = call_lua(
        &lua,
        temp.path(),
        "fx.save_chain",
        json!({
            "track_index":0, "name":"MyFixtureChain"
        }),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    let dup_save = call_lua(
        &lua,
        temp.path(),
        "fx.save_chain",
        json!({
            "track_index":0, "name":"MyFixtureChain"
        }),
    );
    assert_eq!(dup_save["ok"], false, "overwrite=false should fail");
    let listed_chains = call_lua(
        &lua,
        temp.path(),
        "fx.list_chains",
        json!({"name_contains":"fixture"}),
    );
    assert_eq!(listed_chains["data"]["count"], 1, "{listed_chains}");
    assert_eq!(listed_chains["data"]["chains"][0]["loadable"], true);
    let before_load_fx =
        call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":1}))["data"]["fx_count"]
            .as_u64()
            .unwrap();
    let loaded = call_lua(
        &lua,
        temp.path(),
        "fx.load_chain",
        json!({
            "track_index":1, "name":"MyFixtureChain"
        }),
    );
    assert_eq!(loaded["ok"], true, "{loaded}");
    let after_load_fx =
        call_lua(&lua, temp.path(), "fx.get_chain", json!({"track_index":1}))["data"]["fx_count"]
            .as_u64()
            .unwrap();
    assert_eq!(
        after_load_fx,
        before_load_fx + 2,
        "chain load should add 2 FX in mock"
    );
    let chunk = call_lua(
        &lua,
        temp.path(),
        "fx.get_chunk",
        json!({"track_index":0,"fx_index":0}),
    );
    assert_eq!(chunk["ok"], true, "{chunk}");
    assert!(chunk["data"]["chunk"].as_str().unwrap().contains("BYPASS"));

    // 6. RPP file parse and import on staging track without leftover tracks
    let rpp_path = temp.path().join("fixture.RPP");
    let rpp_text = "<REAPER_PROJECT
  <TRACK
    NAME \"SourceA\"
    <FXCHAIN
      SHOW 0
      BYPASS 0 0 0
      <VST \"VST: FixtureVerb\" loki.dll 0 \"\"
        bG9raQ==
      >
      WAK 0 0
    >
  >
>
";
    fs::write(&rpp_path, rpp_text).unwrap();
    let rpp_list = call_lua(
        &lua,
        temp.path(),
        "fx.list_project_file",
        json!({
            "rpp_path": rpp_path.to_string_lossy()
        }),
    );
    assert_eq!(rpp_list["ok"], true, "{rpp_list}");
    assert_eq!(rpp_list["data"]["track_count"], 1);
    assert_eq!(
        rpp_list["data"]["tracks"][0]["fx"][0]["name"], "VST: FixtureVerb",
        "{rpp_list}"
    );
    let tracks_before_import = lua
        .load("return #__test_state.tracks")
        .eval::<usize>()
        .unwrap();
    let imp_undo_before = undo_log.borrow().len();
    let imp_dry = dry_run_lua(
        &lua,
        temp.path(),
        "fx.import_from_project",
        json!({
            "rpp_path": rpp_path.to_string_lossy(), "src_track_index":0, "fx_index":0, "dest_track_index":1
        }),
        "MCP: fx_import_from_project",
    );
    assert_eq!(imp_dry["data"]["dry_run"], true, "{imp_dry}");
    assert_eq!(imp_dry["data"]["import_count"], 1);
    assert_eq!(undo_log.borrow().len(), imp_undo_before);
    let imported = call_lua(
        &lua,
        temp.path(),
        "fx.import_from_project",
        json!({
            "rpp_path": rpp_path.to_string_lossy(), "src_track_index":0, "fx_index":0, "dest_track_index":1
        }),
    );
    assert_eq!(imported["ok"], true, "{imported}");
    assert_eq!(imported["data"]["import_count"], 1);
    let tracks_after_import = lua
        .load("return #__test_state.tracks")
        .eval::<usize>()
        .unwrap();
    assert_eq!(
        tracks_before_import, tracks_after_import,
        "staging track leaked"
    );

    // 7. ReaEQ band get/set
    let eq_bands = call_lua(
        &lua,
        temp.path(),
        "fx.eq_get_bands",
        json!({"track_index":1}),
    );
    assert_eq!(eq_bands["ok"], true, "{eq_bands}");
    assert!(eq_bands["data"]["param_count"].as_i64().unwrap() >= 15);
    let eq_set = call_lua(
        &lua,
        temp.path(),
        "fx.eq_set_band",
        json!({
            "track_index":1, "band":1, "paramtype":1, "value":6.0, "enabled":false, "band_type":"High Pass"
        }),
    );
    assert_eq!(eq_set["ok"], true, "{eq_set}");
    let matched = &eq_set["data"]["updated"];
    assert!(!matched.as_array().unwrap().is_empty(), "{eq_set}");
    assert_eq!(matched[0]["enabled"], false, "{eq_set}");

    // Repro from v0.1.1 field report: bandtype=2 bandidx=0 freq 450 Hz and BW 1.2 octaves must not clamp to norm 1.0.
    let eq_freq = call_lua(
        &lua,
        temp.path(),
        "fx.eq_set_band",
        json!({"track_index":1,"bandtype":2,"bandidx":0,"paramtype":0,"value":450}),
    );
    assert_eq!(eq_freq["ok"], true, "{eq_freq}");
    assert_eq!(eq_freq["data"]["verified"], true, "{eq_freq}");
    let freq_after = eq_freq["data"]["display_after"].as_str().unwrap_or("");
    let freq_hz_shown: f64 = freq_after
        .trim_end_matches(" Hz")
        .parse()
        .unwrap_or_else(|e| panic!("unexpected freq display {freq_after}: {e}"));
    assert!((freq_hz_shown - 450.0).abs() < 1.0, "{eq_freq}");

    let eq_bw = call_lua(
        &lua,
        temp.path(),
        "fx.eq_set_band",
        json!({"track_index":1,"band_index":1,"bw_octaves":1.2}),
    );
    assert_eq!(eq_bw["ok"], true, "{eq_bw}");
    assert_eq!(eq_bw["data"]["verified"], true, "{eq_bw}");
    let bw_after = eq_bw["data"]["display_after"].as_str().unwrap_or("");
    let bw_shown: f64 = bw_after
        .trim_end_matches(" oct")
        .parse()
        .unwrap_or_else(|e| panic!("unexpected bw display {bw_after}: {e}"));
    assert!((bw_shown - 1.2).abs() < 0.01, "{eq_bw}");

    let eq_gain = call_lua(
        &lua,
        temp.path(),
        "fx.eq_set_band",
        json!({"track_index":1,"band":1,"gain_db":-2.0}),
    );
    assert_eq!(eq_gain["ok"], true, "{eq_gain}");
    assert_eq!(eq_gain["data"]["verified"], true, "{eq_gain}");

    // fx.set_param physical-unit value, formatted_value, raw and unicode minus / -inf display parsing.
    let found_eq_late = call_lua(
        &lua,
        temp.path(),
        "fx.find",
        json!({"track_index":1,"fx_name":"ReaEQ"}),
    );
    let eq_fx_idx = found_eq_late["data"]["fx_index"].as_i64().unwrap_or(1);
    let sp_hz = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index":1,"fx_index":eq_fx_idx,"param":3,"value":35.0}),
    );
    assert_eq!(sp_hz["ok"], true, "{sp_hz}");
    assert_eq!(sp_hz["data"]["success"], true, "{sp_hz}");
    assert_eq!(sp_hz["data"]["verified"], true, "{sp_hz}");
    assert!(
        sp_hz["data"]["display_after"]
            .as_str()
            .unwrap_or("")
            .contains("35.0 Hz"),
        "{sp_hz}"
    );

    let sp_uni_minus = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index":1,"fx_index":eq_fx_idx,"param":4,"formatted_value":"\u{2212}6.0 dB"}),
    );
    assert_eq!(sp_uni_minus["ok"], true, "{sp_uni_minus}");
    assert_eq!(sp_uni_minus["data"]["verified"], true, "{sp_uni_minus}");
    assert!(
        sp_uni_minus["data"]["display_after"]
            .as_str()
            .unwrap_or("")
            .contains("-6"),
        "{sp_uni_minus}"
    );

    let sp_neg_inf = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index":1,"fx_index":eq_fx_idx,"param":4,"formatted_value":"-inf dB"}),
    );
    assert_eq!(sp_neg_inf["ok"], true, "{sp_neg_inf}");
    assert_eq!(sp_neg_inf["data"]["verified"], true, "{sp_neg_inf}");
    assert_eq!(
        sp_neg_inf["data"]["display_after"], "-inf dB",
        "{sp_neg_inf}"
    );

    let sp_raw = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index":0,"fx_index":0,"param":0,"value":0.32,"raw":true}),
    );
    assert_eq!(sp_raw["ok"], true, "{sp_raw}");
    assert_eq!(sp_raw["data"]["verified"], true, "{sp_raw}");

    // 8. Parallel compression, sidechain setup, bus creation, setup_chain recipe
    let par = call_lua(
        &lua,
        temp.path(),
        "fx.parallel_compression",
        json!({
            "source_tracks":[0,1], "bus_name":"TestParallelBus"
        }),
    );
    assert_eq!(par["ok"], true, "{par}");
    assert_eq!(par["data"]["sources_routed"], 2);
    let sc = call_lua(
        &lua,
        temp.path(),
        "sidechain.setup",
        json!({
            "mode":"full", "source_track":0, "target_track":1, "amount":0.6
        }),
    );
    assert_eq!(sc["ok"], true, "{sc}");
    assert_eq!(sc["data"]["target_channels"], 4);
    let sc_det = call_lua(
        &lua,
        temp.path(),
        "sidechain.setup",
        json!({
            "mode":"reacomp_detector", "target_track":0, "fx_index":0, "use_sidechain":false
        }),
    );
    assert_eq!(sc_det["ok"], true, "{sc_det}");
    assert_eq!(sc_det["data"]["detector_value"], 0.0);

    // Drum bus recipe needs fx.get_chain / TrackFX_SetEnabled etc.
    let db = call_lua(
        &lua,
        temp.path(),
        "fx.setup_chain",
        json!({
            "preset":"drum_bus", "source_tracks":[0,1]
        }),
    );
    assert_eq!(db["ok"], true, "{db}");
    let generic = call_lua(
        &lua,
        temp.path(),
        "fx.setup_chain",
        json!({
            "tracks":[{"track_index":0,"fx_chain":[{"name":"ReaComp","add_mode":"find_or_add","params":{"Threshold":0.4}}]}]
        }),
    );
    assert_eq!(generic["ok"], true, "{generic}");

    let bus = call_lua(
        &lua,
        temp.path(),
        "track.create_bus",
        json!({
            "name":"FixtureBus", "source_track_indices":[0,1], "keep_direct":false
        }),
    );
    assert_eq!(bus["ok"], true, "{bus}");
    assert_eq!(bus["data"]["sends"].as_array().unwrap().len(), 2);

    // 9. FX preferences file persistence
    let prefs = call_lua(
        &lua,
        temp.path(),
        "fx.set_preferences",
        json!({
            "preferences":{"eq":"ReaEQ","compressor":"ReaComp","unknown_cat":"X"}
        }),
    );
    assert_eq!(prefs["ok"], true, "{prefs}");
    assert!(temp.path().join("fx_prefs.json").exists());

    // 10. Take FX six tools lifecycle
    let tadd = call_lua(
        &lua,
        temp.path(),
        "take_fx.add",
        json!({
            "item_index":0, "fx_name":"ReaEQ"
        }),
    );
    assert_eq!(tadd["ok"], true, "{tadd}");
    assert_eq!(tadd["data"]["fx_index"], 0);
    let tlist = call_lua(
        &lua,
        temp.path(),
        "take_fx.get_list",
        json!({"item_index":0}),
    );
    assert_eq!(tlist["data"]["count"], 1, "{tlist}");
    assert_eq!(tlist["data"]["fx"][0]["enabled"], true);
    let tparams = call_lua(
        &lua,
        temp.path(),
        "take_fx.get_params",
        json!({"item_index":0,"fx_index":0}),
    );
    assert_eq!(tparams["ok"], true, "{tparams}");
    assert!(tparams["data"]["param_count"].as_i64().unwrap() > 0);
    let tsetp = call_lua(
        &lua,
        temp.path(),
        "take_fx.set_param",
        json!({
            "item_index":0,"fx_index":0,"param_index":0,"value":0.42
        }),
    );
    assert_eq!(tsetp["ok"], true, "{tsetp}");
    assert!((tsetp["data"]["value"].as_f64().unwrap() - 0.42).abs() < 1e-9);
    let tdis = call_lua(
        &lua,
        temp.path(),
        "take_fx.set_enabled",
        json!({
            "item_index":0,"fx_index":0,"enabled":false
        }),
    );
    assert_eq!(tdis["data"]["enabled"], false);
    let undo_before_tdry = undo_log.borrow().len();
    let tdry = dry_run_lua(
        &lua,
        temp.path(),
        "take_fx.remove",
        json!({"item_index":0,"fx_index":0}),
        "MCP: take_fx_remove",
    );
    assert_eq!(tdry["data"]["dry_run"], true);
    assert_eq!(undo_log.borrow().len(), undo_before_tdry);
    let trem = call_lua(
        &lua,
        temp.path(),
        "take_fx.remove",
        json!({"item_index":0,"fx_index":0}),
    );
    assert_eq!(trem["ok"], true, "{trem}");
    assert_eq!(trem["data"]["remaining"], 0);

    for label in [
        "MCP: fx_add",
        "MCP: fx_set_param",
        "MCP: fx_copy_to_track",
        "MCP: fx_set_oversampling",
        "MCP: fx_save_chain",
        "MCP: fx_load_chain",
        "MCP: fx_import_from_project",
        "MCP: fx_eq_set_band",
        "MCP: fx_parallel_compression",
        "MCP: sidechain_setup",
        "MCP: fx_setup_chain",
        "MCP: track_create_bus",
        "MCP: fx_set_preferences",
        "MCP: take_fx_add",
        "MCP: take_fx_set_param",
        "MCP: take_fx_set_enabled",
        "MCP: take_fx_remove",
    ] {
        let expected_undo = match label {
            "MCP: fx_save_chain" | "MCP: fx_set_preferences" => continue,
            _ => label,
        };
        assert!(
            undo_log.borrow().iter().any(|entry| entry == expected_undo),
            "missing named undo label {expected_undo}"
        );
    }
    let _ = command_log;
}

#[test]
fn lua_items_and_routing_extended_handlers_validate_dry_run_and_readback() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    let wav_path = temp.path().join("source.wav");
    fs::write(&wav_path, b"RIFFfakefixturewavbytes").unwrap();
    let wav_str = wav_path.to_string_lossy().into_owned().replace('\\', "/");

    lua.load(
        r#"
        local wav = "__WAV_PATH__"
        local state = __test_state
        local valid_ptr = {}
        local function mark_valid() end

        state.items = {
          { id = 201, track = 101, pos = 0.0, len = 4.0, vol = 1.0, fades = { 0.01, 0.01 }, loop = 0,
            selected = false, valid = true,
            takes = { { name = "T1", src = { file = wav, len = 8.0, source_type = "WAVE" }, pitch = 0, rate = 1, ppitch = 0, vol = 1.0, offs = 0, reversed = false } }, active = 1 },
          { id = 202, track = 101, pos = 5.0, len = 3.0, vol = 1.0, fades = { 0.01, 0.01 }, loop = 0,
            selected = false, valid = true,
            takes = { { name = "T1", src = { file = wav, len = 8.0, source_type = "WAVE" }, pitch = 0, rate = 1, ppitch = 0, vol = 1.0, offs = 0, reversed = false } }, active = 1 },
          { id = 203, track = 102, pos = 1.0, len = 4.0, vol = 1.0, fades = { 0.01, 0.01 }, loop = 0,
            selected = false, valid = true,
            takes = { { name = "M1", src = { file = wav, len = 8.0, source_type = "WAVE" }, pitch = 0, rate = 1, ppitch = 0, vol = 1.0, offs = 0, reversed = false } }, active = 1 },
        }
        for _, t in ipairs(state.tracks) do
          t.I_FREEMODE = 0
          t.I_NUMFIXEDLANES = 0
          t.I_HEIGHTOVERRIDE = 0
          t.B_SHOWINTCP = 1
          t.B_SHOWINMIXER = 1
          t.D_WIDTH = 1.0
          t.I_RECMON = 0
          state.sends = state.sends or {}
        end
        local master_sel = false
        local orig_is_trk_sel = reaper.IsTrackSelected

        local function item_by_id(id) for _, it in ipairs(state.items) do if it.id == id and it.valid then return it end end end
        local function track_by_id2(id)
          for i, t in ipairs(state.tracks) do if t.id == id then return t, i - 1 end end
        end
        local function active_tk(it) return it.takes[it.active] end
        local function take_info_for_id(id)
          for _, it in ipairs(state.items) do
            for ti, tk in ipairs(it.takes) do
              local tkey = it.id * 100 + ti
              if tkey == id then return it, tk, ti - 1 end
            end
          end
        end

        -- Use structured take references (tables) as MediaItem_Take pointers!
        local function all_takes()
          local out = {}
          for _, it in ipairs(state.items) do
            if it.valid then for ti, tk in ipairs(it.takes) do out[#out + 1] = { it = it, tk = tk, ti = ti } end end
          end
          return out
        end

        reaper.CountMediaItems = function() local n = 0 for _, it in ipairs(state.items) do if it.valid then n = n + 1 end end return n end
        reaper.GetMediaItem = function(_, idx)
          local seen = 0
          for _, it in ipairs(state.items) do
            if it.valid then
              if seen == idx then return it end
              seen = seen + 1
            end
          end
          return nil
        end
        reaper.CountTrackMediaItems = function(tr_id)
          local n = 0
          for _, it in ipairs(state.items) do if it.valid and it.track == tr_id then n = n + 1 end end
          return n
        end
        reaper.GetTrackMediaItem = function(tr_id, idx)
          local n = 0
          for _, it in ipairs(state.items) do
            if it.valid and it.track == tr_id then
              if n == idx then return it end
              n = n + 1
            end
          end
          return nil
        end
        reaper.GetMediaItemTrack = function(it) return it.track end
        reaper.GetMediaItem_Track = function(it) return it.track end
        reaper.GetMediaItemInfo_Value = function(it, key)
          if key == "D_POSITION" then return it.pos
          elseif key == "D_LENGTH" then return it.len
          elseif key == "D_VOL" then return it.vol
          elseif key == "B_LOOPSRC" then return it.loop
          elseif key == "IP_ITEMNUMBER" then return 0
          elseif key == "D_FADEINLEN" then return it.fades[1]
          elseif key == "D_FADEOUTLEN" then return it.fades[2]
          end
          return 0
        end
        reaper.SetMediaItemInfo_Value = function(it, key, val)
          if key == "D_POSITION" then it.pos = val
          elseif key == "D_LENGTH" then it.len = val
          elseif key == "D_VOL" then it.vol = val
          elseif key == "B_LOOPSRC" then it.loop = val
          elseif key == "D_FADEINLEN" then it.fades[1] = val
          elseif key == "D_FADEOUTLEN" then it.fades[2] = val end
        end
        reaper.UpdateItemInProject = function() end
        reaper.ValidatePtr2 = function(_, p, kind) return true end

        reaper.CountTakes = function(it) return #it.takes end
        reaper.GetTake = function(it, idx) return it.takes[idx + 1] end
        reaper.GetMediaItemTake = function(it, idx) return it.takes[idx + 1] end
        reaper.GetActiveTake = function(it) return it.takes[it.active] end
        reaper.SetActiveTake = function(tk)
          for _, it in ipairs(state.items) do
            for i, t in ipairs(it.takes) do if t == tk then it.active = i end end
          end
        end
        reaper.AddTakeToMediaItem = function(it)
          local tk = { name = "Take" .. (#it.takes + 1), src = { file = wav, len = 8.0, source_type = "WAVE" }, pitch = 0, rate = 1, ppitch = 0, vol = 1.0, offs = 0, reversed = false }
          it.takes[#it.takes + 1] = tk
          if it.active == 0 then it.active = 1 end
          return tk
        end
        reaper.GetTakeName = function(tk) return tk.name end
        reaper.GetSetMediaItemTakeInfo_String = function(tk, key, val, set) if set then tk.name = val end return true, tk.name end
        reaper.GetMediaItemTakeInfo_Value = function(tk, key)
          if key == "IP_TAKENUMBER" then
            for _, it in ipairs(state.items) do for i, t in ipairs(it.takes) do if t == tk then return i - 1 end end end
            return 0
          elseif key == "D_PITCH" then return tk.pitch
          elseif key == "D_PLAYRATE" then return tk.rate
          elseif key == "B_PPITCH" then return tk.ppitch
          elseif key == "D_STARTOFFS" then return tk.offs
          elseif key == "D_VOL" then return tk.vol end
          return 0
        end
        reaper.SetMediaItemTakeInfo_Value = function(tk, key, val)
          if key == "D_PITCH" then tk.pitch = val
          elseif key == "D_PLAYRATE" then tk.rate = val
          elseif key == "B_PPITCH" then tk.ppitch = val
          elseif key == "D_STARTOFFS" then tk.offs = val
          elseif key == "D_VOL" then tk.vol = val end
        end
        reaper.TakeIsMIDI = function(tk) return tk.is_midi == true end
        reaper.GetMediaItemTake_Source = function(tk) return tk.src end
        reaper.SetMediaItemTake_Source = function(tk, src) tk.src = src end
        reaper.GetMediaSourceLength = function(src) return src.len or 8.0 end
        reaper.GetMediaSourceSampleRate = function() return 48000 end
        reaper.GetMediaSourceType = function(src) return src.source_type or "WAVE" end
        reaper.GetMediaSourceFileName = function(src) return src.file or "" end
        reaper.GetMediaSourceParent = function() return nil end
        reaper.PCM_Source_CreateFromFile = function(f) return { file = f, len = 8.0, source_type = "WAVE" } end
        reaper.PCM_Source_GetSectionInfo = function(src) return true, src.len or 8.0, 0, src.reversed or false end
        -- Silent window [0, 2.0) in source time; loud elsewhere.
        reaper.CalculateNormalization = function(src, mode, target, s, e)
          local peak = ((s or 0) >= 0 and (e or 0) <= 2.0) and 0.0001 or 0.5
          local target_amp = 10 ^ ((target or 0) / 20)
          return target_amp / peak
        end
        reaper.AddMediaItemToTrack = function(tr_id)
          local it = { id = 300 + #state.items * 7 + math.floor(reaper.time_precise() * 10), track = tr_id, pos = 0, len = 2, vol = 1,
            fades = {0, 0}, loop = 0, selected = false, valid = true, takes = {}, active = 1 }
          it.takes[1] = { name = "New", src = { file = wav, len = 8.0, source_type = "WAVE" }, pitch = 0, rate = 1, ppitch = 0, vol = 1, offs = 0, reversed = false }
          state.items[#state.items + 1] = it
          return it
        end
        reaper.SplitMediaItem = function(it, at)
          local right_len = it.len - (at - it.pos)
          local right = { id = it.id + 9000 + math.floor(at * 100), track = it.track, pos = at, len = right_len,
            vol = it.vol, fades = {0.01, 0.01}, loop = it.loop, selected = false, valid = true, takes = {}, active = 1 }
          for i, t in ipairs(it.takes) do
            right.takes[i] = { name = t.name, src = t.src, pitch = t.pitch, rate = t.rate, ppitch = t.ppitch, vol = t.vol, offs = t.offs + (at - it.pos), reversed = t.reversed }
          end
          it.len = it.len - right_len
          state.items[#state.items + 1] = right
          return right
        end
        reaper.DeleteTrackMediaItem = function(tr_id, it)
          for i, x in ipairs(state.items) do if x == it then table.remove(state.items, i) it.valid = false return true end end
          return false
        end

        reaper.CountSelectedMediaItems = function()
          local n = 0 for _, it in ipairs(state.items) do if it.valid and it.selected then n = n + 1 end end return n
        end
        reaper.GetSelectedMediaItem = function(_, idx)
          local n = 0
          for _, it in ipairs(state.items) do
            if it.valid and it.selected then if n == idx then return it end n = n + 1 end
          end
          return nil
        end
        reaper.SetMediaItemSelected = function(it, sel) if it then it.selected = sel end end
        reaper.SelectAllMediaItems = function(_, sel) for _, it in ipairs(state.items) do it.selected = sel end end
        reaper.IsMediaItemSelected = function(it) return it.selected end
        reaper.GetCursorPosition = function() return state.cursor or 0 end
        reaper.SetEditCurPos = function(pos) state.cursor = pos end
        reaper.SetProjectMarker3 = function() end
        reaper.SetProjectMarker = function() end
        reaper.EnumProjectMarkers = function(i) if i == 0 then return 0 end return nil end

        reaper.TimeMap2_timeToBeats = function(_, t) return t * 2, math.floor(t / 2) end
        reaper.TimeMap2_beatsToTime = function(_, tpos, measures_in) return tpos * 0.5 end
        reaper.TimeMap_timeToQN_abs = function(_, t) return t * 2 end
        reaper.TimeMap2_QNToTime = function(_, qn) return qn * 0.5 end
        reaper.MIDI_GetPPQPosFromProjTime = function(_, t) return t * 960 end
        state.midi_notes_inserted = 0
        state.midi_evts_inserted = 0
        reaper.CreateNewMIDIItemInProj = function(tr_id, pos, endp)
          local it = reaper.AddMediaItemToTrack(tr_id)
          it.pos = pos
          it.len = endp - pos
          it.takes[1].is_midi = true
          it.takes[1].notes = 0
          return it
        end
        reaper.MIDI_InsertNote = function(take, sel, mute, s, e, ch, pitch, vel)
          take.notes = (take.notes or 0) + 1
          state.midi_notes_inserted = state.midi_notes_inserted + 1
          return true
        end
        reaper.MIDI_InsertEvt = function() state.midi_evts_inserted = state.midi_evts_inserted + 1 return true end
        reaper.MIDI_Sort = function() end
        reaper.MIDI_CountEvts = function(take) return 0, take.notes or 0, 0 end

        reaper.GetMasterTrack = reaper.GetMasterTrack or function() return 999 end
        reaper.Track_GetPeakHoldDB = function(_, ch, clear) return clear and 0 or -12.5 end
        reaper.GetMediaTrackInfo_Value = (function(orig)
          return function(id, key)
            if id == 999 then return 0 end
            local t = track_by_id2(id)
            if not t then return 0 end
            local v = t[key]
            if v ~= nil then return v end
            if key == "D_WIDTH" then return 1.0 end
            if key == "I_HEIGHTOVERRIDE" then return 0 end
            return orig(id, key)
          end
        end)(reaper.GetMediaTrackInfo_Value)
        reaper.SetMediaTrackInfo_Value = (function(orig)
          return function(id, key, val)
            if id == 999 then return end
            local t = track_by_id2(id)
            if t then t[key] = val end
            orig(id, key, val)
          end
        end)(reaper.SetMediaTrackInfo_Value)
        local send_store = { [101] = {}, [102] = {}, [999] = {} }
        reaper.CreateTrackSend = function(src, dst)
          local list = send_store[src]
          if not list then list = {} send_store[src] = list end
          list[#list + 1] = { dst = dst, D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0, I_SRCCHAN = 0, I_DSTCHAN = 0,
            I_MIDIFLAGS = 0, I_SENDMODE = 0, B_PHASE = 0, B_MONO = 0 }
          return #list - 1
        end
        reaper.GetTrackNumSends = function(track, cat) if cat == 0 then return #(send_store[track] or {}) end return 0 end
        reaper.GetTrackSendInfo_Value = function(track, cat, idx, key)
          local s = send_store[track] and send_store[track][idx + 1]
          if not s then return 0 end
          if key == "P_DESTTRACK" then return s.dst end
          return s[key] or 0
        end
        reaper.SetTrackSendInfo_Value = function(track, cat, idx, key, val)
          local s = send_store[track] and send_store[track][idx + 1]
          if not s then return false end
          if type(val) == "boolean" then val = val and 1 or 0 end
          s[key] = val
          return true
        end
        local orig_set_trk_sel = reaper.SetTrackSelected
        reaper.SetTrackSelected = function(id, sel)
          if id == 999 then master_sel = sel return end
          return orig_set_trk_sel(id, sel)
        end
        reaper.IsTrackSelected = function(id) if id == 999 then return master_sel end return orig_is_trk_sel(id) end
        reaper.GetMasterTrackVisibility = function() return 3 end
        reaper.SetMasterTrackVisibility = function() end
        reaper.TrackList_AdjustWindows = function() end
        reaper.UpdateArrange = function() end
        reaper.PreventUIRefresh = function() end
        reaper.TrackFX_SetParam = function() return true end
        reaper.TrackFX_SetParamNormalized = function() return true end

        reaper.ReorderSelectedTracks = function(before, _)
          local sel = {}
          for i = #state.tracks, 1, -1 do
            if state.tracks[i].selected then table.insert(sel, 1, table.remove(state.tracks, i)) end
          end
          for i, t in ipairs(sel) do table.insert(state.tracks, before + i, t) end
          return true
        end

        reaper.GetMIDIInputName = function(dev, _) if dev == 3 then return false, "" end return true, "MIDI Port " .. dev end

        -- Main_OnCommand simulation for item/take/click/clipboard actions
        state.clipboard = {}
        local function selected_items()
          local s = {}
          for _, it in ipairs(state.items) do if it.valid and it.selected then s[#s + 1] = it end end
          return s
        end
        local function copy_item_struct(src, new_pos)
          local n = { id = math.floor(reaper.time_precise() * 100000) % 100000 + 50000, track = src.track,
            pos = new_pos or src.pos, len = src.len, vol = src.vol, fades = {0.01, 0.01}, loop = src.loop,
            selected = true, valid = true, takes = {}, active = 1 }
          for i, tk in ipairs(src.takes) do
            n.takes[i] = { name = tk.name, src = tk.src, pitch = tk.pitch, rate = tk.rate, ppitch = tk.ppitch, vol = tk.vol, offs = tk.offs, reversed = tk.reversed }
          end
          n.active = math.min(src.active, #n.takes)
          state.items[#state.items + 1] = n
          return n
        end

        reaper.Main_OnCommand = function(cmd, _)
          if cmd == 40129 then
            for _, it in ipairs(selected_items()) do
              if #it.takes > 0 then table.remove(it.takes, it.active) it.active = math.max(1, math.min(it.active, #it.takes)) end
            end
          elseif cmd == 40642 then
            local sel = selected_items()
            for _, it in ipairs(sel) do
              local orig_takes = it.takes
              if #orig_takes >= 2 then
                it.takes = { orig_takes[1] } it.active = 1
                for k = 2, #orig_takes do
                  local copy = copy_item_struct(it, it.pos)
                  copy.takes = { orig_takes[k] }
                end
              end
            end
          elseif cmd == 40131 then
            for _, it in ipairs(selected_items()) do
              if #it.takes > 1 then
                local keep = it.takes[it.active]
                it.takes = { keep } it.active = 1
              end
            end
          elseif cmd == 40270 then
            for _, it in ipairs(selected_items()) do
              local tk = it.takes[it.active]
              local rev = { name = tk.name .. " rev", src = tk.src, pitch = tk.pitch, rate = tk.rate, ppitch = tk.ppitch, vol = tk.vol, offs = tk.offs, reversed = true }
              it.takes[#it.takes + 1] = rev
              it.active = #it.takes
            end
          elseif cmd == 41051 then
            for _, it in ipairs(selected_items()) do
              local tk = it.takes[it.active]
              if tk then
                tk.reversed = not tk.reversed
                if tk.src then tk.src.reversed = tk.reversed end
              end
            end
          elseif cmd == 40362 then
            local sel = selected_items()
            table.sort(sel, function(a, b) return a.pos < b.pos end)
            if #sel >= 1 then
              local minp, maxe = sel[1].pos, sel[1].pos + sel[1].len
              for _, it in ipairs(sel) do minp = math.min(minp, it.pos) maxe = math.max(maxe, it.pos + it.len) end
              local first = sel[1]
              for k = #sel, 2, -1 do
                local other = sel[k]
                other.valid = false
                other.selected = false
              end
              first.pos = minp first.len = maxe - minp
              reaper.SelectAllMediaItems(0, false)
              first.selected = true
            end
          elseif cmd == 40057 then
            state.clipboard = selected_items()
          elseif cmd == 40059 then
            state.clipboard = selected_items()
            for _, it in ipairs(state.clipboard) do it.valid = false end
            reaper.SelectAllMediaItems(0, false)
          elseif cmd == 40058 then
            local cur = state.cursor or 0
            local base = #state.clipboard > 0 and state.clipboard[1].pos or 0
            for _, src in ipairs(state.clipboard) do
              local copy = copy_item_struct(src, cur + (src.pos - base))
              copy.selected = true
            end
          elseif cmd == 40013 then
            -- Insert click source on first selected track
            for _, t in ipairs(state.tracks) do
              if t.selected then
                local it = { id = 777, track = t.id, pos = state.cursor or 0, len = 4, vol = 1, fades = {0, 0}, loop = 0,
                  selected = true, valid = true, takes = { { name = "Click", src = { len = 0, source_type = "CLICK" }, pitch = 0, rate = 1, ppitch = 0, vol = 1, offs = 0, reversed = false } }, active = 1 }
                state.items[#state.items + 1] = it
              end
            end
          end
        end
        "#
        .replace("__WAV_PATH__", &wav_str),
    )
    .exec()
    .unwrap();

    // Also set fixed-lane mode on track 1 for comp lane tests, and MIDI item flag test safety.
    lua.load("local t = __test_state.tracks[2]; t.I_FREEMODE = 2; t.I_NUMFIXEDLANES = 4")
        .exec()
        .unwrap();

    let t0 = 0; // track index 0 (Drums)
    let t1 = 1; // track index 1 (Bass)
    // Global item indices: item 201 -> 0, item 202 -> 1, item 203 -> 2 (track 1).

    // Dry-run side-effect checks for representative mutations.
    let dry_cases = [
        ("item.take_delete", json!({"item_index":0})),
        ("item.take_rename", json!({"item_index":0,"name":"DryName"})),
        (
            "track.select_comp_lane",
            json!({"track_index":t1,"lane_index":1}),
        ),
        (
            "item.take_set_pitch",
            json!({"item_index":0,"semitones":2.5}),
        ),
        (
            "item.take_set_playrate",
            json!({"item_index":0,"rate":1.25}),
        ),
        ("item.reverse", json!({"item_index":0})),
        (
            "item.normalize",
            json!({"item_index":0,"target":"peak","level_db":-1.0}),
        ),
        (
            "item.remove_silence",
            json!({"track_index":t0,"threshold_db":-40.0,"min_length_s":0.2}),
        ),
        ("track.move", json!({"track_indices":[0],"before_index":2})),
        (
            "track.set_display",
            json!({"track_indices":[t0],"height":80}),
        ),
        ("track.set_phase", json!({"track_index":t0,"invert":true})),
        ("track.set_width", json!({"track_index":t0,"width":1.5})),
        ("track.set_channels", json!({"track_index":t0,"channels":4})),
        (
            "track.set_master_send",
            json!({"track_index":t0,"enabled":false}),
        ),
        (
            "track.create_click",
            json!({"start":0.0,"end":4.0,"name":"ClickDry"}),
        ),
    ];
    for (cmd, args) in dry_cases {
        let undo_before = undo_log.borrow().len();
        let res = dry_run_lua(&lua, temp.path(), cmd, args, "MCP: dry");
        assert_eq!(res["ok"], true, "{cmd} dry-run failed: {res}");
        assert_eq!(res["data"]["dry_run"], true, "{cmd} missing dry_run flag");
        assert_eq!(
            undo_log.borrow().len(),
            undo_before,
            "{cmd} dry-run created undo"
        );
    }

    // 1. item_take_delete with specific take_index & active (item_take_delete canonical replacement).
    call_lua(&lua, temp.path(), "item.take_add", json!({"item_index":0}));
    let td = call_lua(
        &lua,
        temp.path(),
        "item.take_delete",
        json!({"item_index":0,"take_index":1}),
    );
    assert_eq!(td["ok"], true, "{td}");
    assert_eq!(td["data"]["remaining_takes"], 1);
    assert!(router_has_undo(&undo_log, "MCP: item_take_delete"));

    // 2. item_take_rename & item_take_set_pitch & item_take_set_playrate
    let tr = call_lua(
        &lua,
        temp.path(),
        "item.take_rename",
        json!({"item_index":0,"name":"LeadVox"}),
    );
    assert_eq!(tr["data"]["name"], "LeadVox");
    let tp = call_lua(
        &lua,
        temp.path(),
        "item.take_set_pitch",
        json!({"item_index":0,"semitones":-3.5}),
    );
    assert!((tp["data"]["pitch_semitones"].as_f64().unwrap() + 3.5).abs() < 1e-6);
    let pr = call_lua(
        &lua,
        temp.path(),
        "item.take_set_playrate",
        json!({"item_index":0,"rate":2.0}),
    );
    assert_eq!(pr["ok"], true, "{pr}");
    assert!(pr["data"]["length"].as_f64().unwrap() < 4.0, "{pr}");

    // 3. item_take_crop & item_take_explode (make 2 takes on item 1, crop back to 1)
    call_lua(&lua, temp.path(), "item.take_add", json!({"item_index":1}));
    let exp = call_lua(
        &lua,
        temp.path(),
        "item.take_explode",
        json!({"item_index":1}),
    );
    assert_eq!(exp["ok"], true, "{exp}");
    // Use known global index from item_get_all
    let all = call_lua(&lua, temp.path(), "item.get_all", json!({}));
    let items_arr = all["data"]["items"].as_array().unwrap().clone();
    let mut crop_target = None;
    for it in &items_arr {
        let pos = it["position"]
            .as_f64()
            .unwrap_or(it["pos"].as_f64().unwrap_or(0.0));
        if pos >= 4.9 {
            let gi = it["index"]
                .as_i64()
                .or_else(|| it["item_index"].as_i64())
                .unwrap();
            crop_target = Some(gi);
            break;
        }
    }
    let crop_target = crop_target.unwrap();
    let _ = items_arr;
    call_lua(
        &lua,
        temp.path(),
        "item.take_add",
        json!({"item_index":crop_target}),
    );
    let cr = call_lua(
        &lua,
        temp.path(),
        "item.take_crop",
        json!({"item_index":crop_target}),
    );
    assert_eq!(cr["ok"], true, "{cr}");
    assert_eq!(cr["data"]["remaining_takes"], 1);

    // 4. track_select_comp_lane validation and success
    let bad_lane = call_lua(
        &lua,
        temp.path(),
        "track.select_comp_lane",
        json!({"track_index":t1,"lane_index":9}),
    );
    assert_eq!(bad_lane["ok"], false);
    let ok_lane = call_lua(
        &lua,
        temp.path(),
        "track.select_comp_lane",
        json!({"track_index":t1,"lane_index":2}),
    );
    assert_eq!(ok_lane["ok"], true, "{ok_lane}");
    assert_eq!(ok_lane["data"]["selected_lane"], 2);

    // 5. item_reverse (toggle_state), item_normalize, item_glue
    let rev = call_lua(
        &lua,
        temp.path(),
        "item.reverse",
        json!({"item_index":0,"reversed":true}),
    );
    assert_eq!(rev["ok"], true, "{rev}");
    assert_eq!(rev["data"]["items"][0]["reversed"], true);
    let norm = call_lua(
        &lua,
        temp.path(),
        "item.normalize",
        json!({"item_index":0,"target":"peak","level_db":-3.0}),
    );
    assert_eq!(norm["ok"], true, "{norm}");
    assert!(norm["data"]["applied"] == true);

    // 6. item_find_silence & item_remove_silence on source with silent window [0, 2.0]
    let sil = call_lua(
        &lua,
        temp.path(),
        "item.find_silence",
        json!({"item_index":0,"threshold_db":-40,"min_length_s":0.2}),
    );
    assert_eq!(sil["ok"], true, "{sil}");
    assert!(sil["data"]["silence_count"].as_i64().unwrap() >= 1, "{sil}");
    let rsil = call_lua(
        &lua,
        temp.path(),
        "item.remove_silence",
        json!({
            "item_index":0,"threshold_db":-40,"min_length_s":0.2,"padding_s":0.05,"fade_s":0.01,"ripple":"none"
        }),
    );
    assert_eq!(rsil["ok"], true, "{rsil}");

    // 7. item_clipboard copy/paste and item_delete_in_range
    lua.load("reaper.SelectAllMediaItems(0, false); local it = __test_state.items[2]; it.selected = true").exec().unwrap();
    let cp = call_lua(
        &lua,
        temp.path(),
        "item.clipboard",
        json!({"action":"copy"}),
    );
    assert_eq!(cp["ok"], true, "{cp}");
    let cnt_before_paste = lua
        .load("return reaper.CountMediaItems(0)")
        .eval::<i64>()
        .unwrap();
    let paste = call_lua(
        &lua,
        temp.path(),
        "item.clipboard",
        json!({"action":"paste","position":20.0}),
    );
    assert_eq!(paste["ok"], true, "{paste}");
    let cnt_after_paste = lua
        .load("return reaper.CountMediaItems(0)")
        .eval::<i64>()
        .unwrap();
    assert!(
        cnt_after_paste > cnt_before_paste,
        "paste did not add items"
    );
    let dinr = call_lua(
        &lua,
        temp.path(),
        "item.delete_in_range",
        json!({
            "track_index":t1,"end_time":30.0,"length_seconds":20.0,"range":{"type":"time","seconds":20.0}
        }),
    );
    assert_eq!(dinr["ok"], true, "{dinr}");
    assert!(
        dinr["data"]["removed_count"].as_i64().unwrap() >= 1,
        "{dinr}"
    );

    // 8. item_insert_midi_file via pure Lua SMF parser (1 note from tick 0 to 480 at division 480)
    let mid_path = temp.path().join("fixture.mid");
    let mut mid: Vec<u8> = Vec::new();
    mid.extend_from_slice(b"MThd");
    mid.extend_from_slice(&6u32.to_be_bytes());
    mid.extend_from_slice(&0u16.to_be_bytes());
    mid.extend_from_slice(&1u16.to_be_bytes());
    mid.extend_from_slice(&480u16.to_be_bytes());
    let mut trk: Vec<u8> = Vec::new();
    trk.extend_from_slice(&[
        0x00, 0x90, 0x3C, 0x64, 0x83, 0x60, 0x80, 0x3C, 0x00, 0x00, 0xFF, 0x2F, 0x00,
    ]);
    mid.extend_from_slice(b"MTrk");
    mid.extend_from_slice(&(trk.len() as u32).to_be_bytes());
    mid.extend_from_slice(&trk);
    fs::write(&mid_path, &mid).unwrap();
    let imf = call_lua(
        &lua,
        temp.path(),
        "item.insert_midi_file",
        json!({
            "track_index":t0, "midi_path": mid_path.to_string_lossy(), "position":{"type":"time","seconds":12.0}, "length":1.0, "loop":false
        }),
    );
    assert_eq!(imf["ok"], true, "{imf}");
    assert_eq!(imf["data"]["note_count"], 1, "{imf}");
    assert!(
        (imf["data"]["start"].as_f64().unwrap() - 12.0).abs() < 1e-6,
        "{imf}"
    );

    // 9. Track & routing handlers: move, display, phase, width, channels, monitor, master_send, clear peaks, click, send channels/edit, routing_apply, tracks_configure
    let mv = call_lua(
        &lua,
        temp.path(),
        "track.move",
        json!({"track_indices":[0,1],"before_index":0}),
    );
    assert_eq!(mv["ok"], true, "{mv}");
    let disp = call_lua(
        &lua,
        temp.path(),
        "track.set_display",
        json!({"track_indices":[0],"show_in_mixer":false,"height":70}),
    );
    assert_eq!(disp["ok"], true, "{disp}");
    assert_eq!(disp["data"]["tracks"][0]["show_in_mixer"], false, "{disp}");
    let ph = call_lua(
        &lua,
        temp.path(),
        "track.set_phase",
        json!({"track_index":0,"invert":true}),
    );
    assert_eq!(ph["data"]["phase_invert"], true);
    let wd = call_lua(
        &lua,
        temp.path(),
        "track.set_width",
        json!({"track_index":0,"width":3.5}),
    );
    assert_eq!(wd["data"]["width"], 2.0, "width legacy clamp failed");
    let ch = call_lua(
        &lua,
        temp.path(),
        "track.set_channels",
        json!({"track_index":0,"channels":6}),
    );
    assert_eq!(ch["data"]["channels"], 6);
    let mon = call_lua(
        &lua,
        temp.path(),
        "track.set_monitor",
        json!({"track_index":0,"monitor":1,"device":63,"channel":0,"arm":true}),
    );
    assert_eq!(mon["ok"], true, "{mon}");
    assert_eq!(mon["data"]["monitor"], 1);
    let ms = call_lua(
        &lua,
        temp.path(),
        "track.set_master_send",
        json!({"track_index":0,"enabled":false}),
    );
    assert_eq!(ms["data"]["master_send"], false);
    let pkc = call_lua(&lua, temp.path(), "track.clear_peak_indicators", json!({}));
    assert_eq!(pkc["data"]["cleared"], true);
    let clk = call_lua(
        &lua,
        temp.path(),
        "track.create_click",
        json!({"start":0.0,"end":8.0,"name":"ClickTrackTest"}),
    );
    assert_eq!(clk["ok"], true, "{clk}");
    assert_eq!(clk["data"]["name"], "ClickTrackTest");

    // Sends setup on track index 0 -> 1 via send.create
    let sc = call_lua(
        &lua,
        temp.path(),
        "send.create",
        json!({"source_track":0,"dest_track":1}),
    );
    assert_eq!(sc["ok"], true, "{sc}");
    let sch = call_lua(
        &lua,
        temp.path(),
        "send.set_channels",
        json!({"track_index":0,"send_index":0,"dest_chan":2,"src_chan":0}),
    );
    assert_eq!(sch["ok"], true, "{sch}");
    assert_eq!(sch["data"]["dest_channels"], 2, "{sch}");
    let sed = call_lua(
        &lua,
        temp.path(),
        "send.edit",
        json!({
            "track_index":0,"send_index":0,"volume_db":-6.0,"pan":-0.5,"mute":true,"mode":"pre-fx","phase_inverted":true,"mono":true
        }),
    );
    assert_eq!(sed["ok"], true, "{sed}");
    assert_eq!(sed["data"]["mode"], "pre-fx", "{sed}");
    assert_eq!(sed["data"]["mono"], true, "{sed}");
    assert_eq!(sed["data"]["phase_inverted"], true, "{sed}");

    // Extended send.edit: audio channels + MIDI channels + volume atomically in one undo step.
    let sed2 = call_lua(
        &lua,
        temp.path(),
        "send.edit",
        json!({
            "track_index":0,"send_index":0,"volume_db":-3.0,
            "src_chan":1025,"dest_chan":4,"midi_source_channel":2,"midi_dest_channel":10
        }),
    );
    assert_eq!(sed2["ok"], true, "{sed2}");
    assert_eq!(sed2["data"]["src_channels"], 1025, "{sed2}");
    assert_eq!(sed2["data"]["dest_channels"], 4, "{sed2}");
    assert_eq!(sed2["data"]["midi_source_channel"], 2, "{sed2}");
    assert_eq!(sed2["data"]["midi_dest_channel"], 10, "{sed2}");
    let sed_dry = dry_run_lua(
        &lua,
        temp.path(),
        "send.edit",
        json!({
            "track_index":0,"send_index":0,"volume_db":-12.0,"src_chan":1026
        }),
        "MCP: send_edit",
    );
    assert_eq!(sed_dry["ok"], true, "{sed_dry}");
    assert_eq!(sed_dry["data"]["dry_run"], true, "{sed_dry}");
    assert_eq!(sed_dry["data"]["fields"]["I_SRCCHAN"], 1026, "{sed_dry}");
    let sed_after_dry = call_lua(&lua, temp.path(), "send.get_all", json!({"track_index":0}));
    assert_eq!(
        sed_after_dry["data"]["sends"][0]["volume_db"]
            .as_f64()
            .unwrap()
            .round(),
        -3.0
    );
    assert_eq!(
        sed_after_dry["data"]["sends"][0]["audio"]["source_channel_raw"],
        1025
    );
    let sed_bad_midi = call_lua(
        &lua,
        temp.path(),
        "send.edit",
        json!({"track_index":0,"send_index":0,"midi_dest_channel":32}),
    );
    assert_eq!(sed_bad_midi["ok"], false, "{sed_bad_midi}");

    let ra = call_lua(
        &lua,
        temp.path(),
        "routing.apply",
        json!({
            "sends":[{"source_track":1,"dest_track":0,"volume_db":-9.0,"pan":0.25}]
        }),
    );
    assert_eq!(ra["ok"], true, "{ra}");
    assert_eq!(ra["data"]["sends_created"], 1);

    let tc = call_lua(
        &lua,
        temp.path(),
        "tracks.configure",
        json!({
            "tracks":[{"track_index":0,"name":"Configured0","volume_db":-4.0,"pan":0.2,"mute":false,"master_send":true,"color":"#204060"}]
        }),
    );
    assert_eq!(tc["ok"], true, "{tc}");
    assert_eq!(tc["data"]["tracks"][0]["name"], "Configured0");

    for label in [
        "MCP: item_take_delete",
        "MCP: item_take_rename",
        "MCP: item_take_explode",
        "MCP: item_take_crop",
        "MCP: track_select_comp_lane",
        "MCP: item_take_set_pitch",
        "MCP: item_take_set_playrate",
        "MCP: item_reverse",
        "MCP: item_normalize",
        "MCP: item_clipboard",
        "MCP: item_remove_silence",
        "MCP: item_insert_midi_file",
        "MCP: item_delete_in_range",
        "MCP: track_move",
        "MCP: track_set_display",
        "MCP: track_set_phase",
        "MCP: track_set_width",
        "MCP: track_set_channels",
        "MCP: track_set_monitor",
        "MCP: track_set_master_send",
        "MCP: track_create_click",
        "MCP: send_set_channels",
        "MCP: send_edit",
        "MCP: routing_apply",
        "MCP: tracks_configure",
    ] {
        assert!(
            router_has_undo(&undo_log, label),
            "missing undo label {label}"
        );
    }
}

fn router_has_undo(undo_log: &Rc<RefCell<Vec<String>>>, label: &str) -> bool {
    undo_log.borrow().iter().any(|entry| entry == label)
}

#[test]
fn lua_midi_extended_handlers_validate_dry_run_atomicity_and_transforms() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _cmd_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.midi_notes = {
          { sel = false, mut = false, sppq = 1920, eppq = 2400, chan = 0, pitch = 60, vel = 80 },
          { sel = false, mut = false, sppq = 1920, eppq = 2880, chan = 0, pitch = 64, vel = 90 },
          { sel = true,  mut = false, sppq = 2880, eppq = 3840, chan = 0, pitch = 61, vel = 70 },
          { sel = false, mut = false, sppq = 3840, eppq = 4320, chan = 0, pitch = 62, vel = 100 },
        }
        state.midi_cc = {
          { sel = false, mut = false, ppq = 3840, status = 0xB0, chan = 0, m2 = 1, m3 = 40, shape = 0, tension = 0 },
          { sel = false, mut = false, ppq = 4800, status = 0xB0, chan = 0, m2 = 1, m3 = 70, shape = 0, tension = 0 },
        }
        state.sort_disabled = false

        local function sort_cc()
          if state.sort_disabled then return end
          table.sort(state.midi_cc, function(a, b)
            if a.ppq ~= b.ppq then return a.ppq < b.ppq end
            return a.m2 < b.m2
          end)
        end
        local function sort_notes()
          if state.sort_disabled then return end
          table.sort(state.midi_notes, function(a, b) return a.sppq < b.sppq end)
        end

        reaper.GetMediaItem = function(_, idx) return idx == 0 and 201 or nil end
        reaper.GetTrackMediaItem = function(tr, idx) return (tr == 101 and idx == 0) and 201 or nil end
        reaper.CountTrackMediaItems = function(tr) return tr == 101 and 1 or 0 end
        reaper.CountMediaItems = function() return 1 end
        reaper.GetMediaItemTrack = function(it) return 101 end
        reaper.GetActiveTake = function(it) return 301 end
        reaper.TakeIsMIDI = function(tk) return true end
        reaper.GetMediaItemInfo_Value = function(it, key)
          if key == "D_POSITION" then return 2.0 elseif key == "D_LENGTH" then return 4.0 end
          return 0
        end
        reaper.GetMediaItemTake_Item = function(tk) return 201 end
        reaper.MIDI_GetPPQPosFromProjTime = function(take, t) return (t - 2.0) * 1920 + 3840 end
        reaper.MIDI_GetProjTimeFromPPQPos = function(take, ppq) return (ppq - 3840) / 1920 + 2.0 end
        reaper.MIDI_GetPPQPosFromProjQN = function(take, qn) return qn * 960 + 3840 end
        reaper.MIDI_GetProjQNFromPPQPos = function(take, ppq) return (ppq - 3840) / 960 end
        reaper.TimeMap_timeToQN_abs = function(_, t) return (t - 2.0) * 2 end
        reaper.TimeMap2_QNToTime = function(_, qn) return qn * 0.5 + 2.0 end
        reaper.TimeMap2_timeToBeats = function(_, t) return t * 2, math.floor(t * 2 / 4) end
        reaper.CountProjectMarkers = function() return 0 end

        reaper.MIDI_CountEvts = function(take) return 0, #state.midi_notes, #state.midi_cc, 0 end
        reaper.MIDI_GetNote = function(take, i)
          local n = state.midi_notes[i + 1]
          if not n then return false end
          return true, n.sel, n.mut, n.sppq, n.eppq, n.chan, n.pitch, n.vel
        end
        reaper.MIDI_InsertNote = function(take, sel, mut, s, e, ch, p, v)
          if state.fail_note_insert then return false end
          state.midi_notes[#state.midi_notes + 1] = { sel = sel, mut = mut, sppq = s, eppq = e, chan = ch, pitch = p, vel = v }
          sort_notes()
          return true
        end
        reaper.MIDI_SetNote = function(take, i, sel, mut, s, e, ch, p, v)
          local n = state.midi_notes[i + 1]
          if not n then return false end
          if sel ~= nil then n.sel = sel end
          if mut ~= nil then n.mut = mut end
          if s ~= nil then n.sppq = s end
          if e ~= nil then n.eppq = e end
          if ch ~= nil then n.chan = ch end
          if p ~= nil then n.pitch = p end
          if v ~= nil then n.vel = v end
          sort_notes()
          return true
        end
        reaper.MIDI_DeleteNote = function(take, i)
          if not state.midi_notes[i + 1] then return false end
          table.remove(state.midi_notes, i + 1)
          return true
        end

        reaper.MIDI_GetCC = function(take, i)
          local e = state.midi_cc[i + 1]
          if not e then return false end
          return true, e.sel, e.mut, e.ppq, e.status, e.chan, e.m2, e.m3
        end
        reaper.MIDI_InsertCC = function(take, sel, mut, ppq, status, ch, m2, m3)
          if state.fail_cc_insert then return false end
          state.midi_cc[#state.midi_cc + 1] = { sel = sel, mut = mut, ppq = ppq, status = status, chan = ch, m2 = m2, m3 = m3, shape = 0, tension = 0 }
          sort_cc()
          return true
        end
        reaper.MIDI_DeleteCC = function(take, i)
          if not state.midi_cc[i + 1] then return false end
          table.remove(state.midi_cc, i + 1)
          return true
        end
        reaper.MIDI_SetCC = function(take, i, sel, mut, ppq, status, ch, m2, m3)
          local e = state.midi_cc[i + 1]
          if not e then return false end
          if sel ~= nil then e.sel = sel end
          if mut ~= nil then e.mut = mut end
          if ppq ~= nil then e.ppq = ppq end
          if status ~= nil then e.status = status end
          if ch ~= nil then e.chan = ch end
          if m2 ~= nil then e.m2 = m2 end
          if m3 ~= nil then e.m3 = m3 end
          sort_cc()
          return true
        end
        reaper.MIDI_SetCCShape = function(take, i, shape, tension)
          local e = state.midi_cc[i + 1]
          if e then e.shape = shape e.tension = tension end
          return true
        end
        reaper.MIDI_GetCCShape = function(take, i)
          local e = state.midi_cc[i + 1]
          return true, e and e.shape or 0, e and e.tension or 0
        end
        reaper.MIDI_DisableSort = function() state.sort_disabled = true end
        reaper.MIDI_Sort = function() state.sort_disabled = false sort_cc() sort_notes() end

        local function deep_copy_cc(list)
          local out = {}
          for i, e in ipairs(list) do
            local c = {}
            for k, v in pairs(e) do c[k] = v end
            out[i] = c
          end
          return out
        end
        reaper.MIDI_GetAllEvts = function(take, _)
          state.saved_cc_snapshot = deep_copy_cc(state.midi_cc)
          return true, "SNAP"
        end
        reaper.MIDI_SetAllEvts = function(take, _)
          state.midi_cc = deep_copy_cc(state.saved_cc_snapshot or {})
          sort_cc()
          return true
        end

        reaper.CreateNewMIDIItemInProj = function(tr, start_s, end_s)
          local it = { id = 999, pos = start_s, len = end_s - start_s, selected = true }
          state.midi_notes = {}
          state.midi_cc = {}
          reaper.GetActiveTake = function() return 888 end
          return it
        end
        reaper.GetMediaItemInfo_Value = (function(orig)
          return function(it, key)
            if it == 999 then
              if key == "D_POSITION" then return state.new_item_pos or 0 end
            end
            return orig(it, key)
          end
        end)(reaper.GetMediaItemInfo_Value)
        reaper.CreateNewMIDIItemInProj = function(tr, start_s, end_s)
          local it = 999
          state.new_item_pos = start_s
          state.new_item_len = end_s - start_s
          state.midi_notes = {}
          state.midi_cc = {}
          reaper.GetMediaItemInfo_Value = function(item, key)
            if item == 999 then
              if key == "D_POSITION" then return state.new_item_pos end
              if key == "D_LENGTH" then return state.new_item_len end
            end
            if key == "D_POSITION" then return 2.0 elseif key == "D_LENGTH" then return 4.0 end
            return 0
          end
          reaper.GetActiveTake = function() return 777 end
          reaper.GetMediaItemTake_Item = function() return 999 end
          reaper.GetMediaItemTrack = function(it_id) return tr end
          reaper.DeleteTrackMediaItem = function() return true end
          return 999
        end
        reaper.UpdateItemInProject = function() end
        reaper.UpdateArrange = function() end
        reaper.GetTrackMIDINoteNameEx = function() return "" end
        reaper.DeleteProjectMarkerByIndex = function() return true end
        "#,
    )
    .exec()
    .unwrap();

    // Helper to reload fresh MIDI fixture state on track item 201.
    let reset_fixture = |lua: &Lua| {
        lua.load("state_fixture_reset()").exec().ok();
    };
    let _ = reset_fixture;

    // Seed initial notes/CCs via Lua helper stored as global.
    lua.load(
        r#"
        function __seed_midi()
          local st = __test_state
          st.midi_notes = {
            { sel = false, mut = false, sppq = 1920, eppq = 2400, chan = 0, pitch = 60, vel = 80 },
            { sel = false, mut = false, sppq = 1920, eppq = 2880, chan = 0, pitch = 64, vel = 90 },
            { sel = true,  mut = false, sppq = 2880, eppq = 3840, chan = 0, pitch = 61, vel = 70 },
            { sel = false, mut = false, sppq = 3840, eppq = 4320, chan = 0, pitch = 62, vel = 100 },
          }
          st.midi_cc = {
            { sel = false, mut = false, ppq = 3840, status = 0xB0, chan = 0, m2 = 1, m3 = 40, shape = 0, tension = 0 },
            { sel = false, mut = false, ppq = 4800, status = 0xB0, chan = 0, m2 = 1, m3 = 70, shape = 0, tension = 0 },
          }
          st.sort_disabled = false
          st.fail_cc_insert = false
          st.fail_note_insert = false
          reaper.GetActiveTake = function() return 301 end
          reaper.GetMediaItemInfo_Value = function(it, key)
            if key == "D_POSITION" then return 2.0 elseif key == "D_LENGTH" then return 4.0 end
            return 0
          end
          reaper.GetMediaItemTake_Item = function() return 201 end
          reaper.GetMediaItemTrack = function() return 101 end
        end
        __seed_midi()
        "#,
    )
    .exec()
    .unwrap();

    // 1. Dry-run side-effect free across new mutating handlers.
    let dry = [
        (
            "midi.insert_cc_ramp",
            json!({"item_index":0,"cc":1,"start_value":10,"end_value":100,"start_beat":0,"end_beat":2}),
        ),
        (
            "midi.insert_pitch_bend",
            json!({"item_index":0,"semitones":1.0,"beat":0}),
        ),
        (
            "midi.insert_pitch_bend_ramp",
            json!({"item_index":0,"start_semitones":-1.0,"end_semitones":1.0,"start_beat":0,"end_beat":2}),
        ),
        (
            "midi.insert_aftertouch",
            json!({"item_index":0,"pressure":60,"beat":1}),
        ),
        (
            "midi.insert_events_batch",
            json!({"item_index":0,"events":[{"type":"cc","beat":0,"cc":7,"value":100}]}),
        ),
        (
            "midi.set_event",
            json!({"item_index":0,"event_index":0,"value":50}),
        ),
        (
            "midi.delete_events",
            json!({"item_index":0,"type":"cc","cc":1}),
        ),
        ("midi.transpose", json!({"item_index":0,"semitones":5})),
        ("midi.nudge", json!({"item_index":0,"amount_beats":0.25})),
        (
            "midi.ramp_velocity",
            json!({"item_index":0,"start_velocity":20,"end_velocity":120}),
        ),
        (
            "midi.scale_velocity",
            json!({"item_index":0,"mode":"multiply","ratio":1.5}),
        ),
        ("midi.strum", json!({"item_index":0,"spread_beats":0.2})),
        (
            "midi.snap_to_scale",
            json!({"item_index":0,"root":0,"mode":"major"}),
        ),
        ("midi.stretch", json!({"item_index":0,"factor":2.0})),
        ("midi.legato", json!({"item_index":0})),
        ("midi.remove_overlaps", json!({"item_index":0})),
        (
            "midi.rewrite_cc",
            json!({"tracks":[{"track_index":0,"ccs":[{"cc_number":1,"cc_value":90,"position":2.5}]}],"start_time":2.0,"end_time":4.0}),
        ),
        ("midi.wipe_all", json!({"track_indices":[0]})),
    ];
    for (cmd, args) in dry {
        let ub = undo_log.borrow().len();
        let res = dry_run_lua(&lua, temp.path(), cmd, args, "MCP: dry");
        assert_eq!(res["ok"], true, "{cmd} dry-run failed: {res}");
        assert_eq!(res["data"]["dry_run"], true);
        assert_eq!(undo_log.borrow().len(), ub, "{cmd} dry-run created undo");
    }

    // CC ramp insert, get_events, set_event, delete_events.
    let cr = call_lua(
        &lua,
        temp.path(),
        "midi.insert_cc_ramp",
        json!({
            "item_index":0,"cc":1,"start_value":10,"end_value":110,"start_beat":0,"end_beat":4
        }),
    );
    assert_eq!(cr["ok"], true, "{cr}");
    assert_eq!(cr["data"]["events_added"], 2, "{cr}");
    let ge = call_lua(
        &lua,
        temp.path(),
        "midi.get_events",
        json!({"item_index":0,"type":"cc","cc":1}),
    );
    assert_eq!(ge["ok"], true, "{ge}");
    let evs = ge["data"]["events"].as_array().unwrap();
    assert_eq!(evs.len(), 2, "{ge}");
    assert_eq!(evs[0]["value"], 10);
    assert_eq!(evs[1]["value"], 110);
    assert_eq!(evs[0]["shape"], "linear");
    let first_idx = ge["data"]["events"][0]["index"].as_i64().unwrap();
    let se = call_lua(
        &lua,
        temp.path(),
        "midi.set_event",
        json!({
            "item_index":0,"event_index":first_idx,"value":77,"shape":"linear"
        }),
    );
    assert_eq!(se["ok"], true, "{se}");
    assert_eq!(se["data"]["event"]["value"], 77);
    let de = call_lua(
        &lua,
        temp.path(),
        "midi.delete_events",
        json!({
            "item_index":0,"type":"cc","cc":1,"start_beat":0,"end_beat":2
        }),
    );
    assert_eq!(de["ok"], true, "{de}");
    assert!(de["data"]["events_deleted"].as_i64().unwrap() >= 1);

    // Atomic rollback when CC insert fails mid-batch: state must be unchanged and no undo recorded.
    let before_cc_count: i64 = lua.load("return #__test_state.midi_cc").eval().unwrap();
    lua.load("__test_state.fail_cc_insert = true")
        .exec()
        .unwrap();
    let ub_fail = undo_log.borrow().len();
    let bad_batch = call_lua(
        &lua,
        temp.path(),
        "midi.insert_events_batch",
        json!({
            "item_index":0,"events":[{"type":"cc","beat":5,"cc":2,"value":50},{"type":"cc","beat":6,"cc":3,"value":60}]
        }),
    );
    assert_eq!(bad_batch["ok"], false, "{bad_batch}");
    let after_cc_count: i64 = lua.load("return #__test_state.midi_cc").eval().unwrap();
    lua.load("__test_state.fail_cc_insert = false")
        .exec()
        .unwrap();
    assert_eq!(
        before_cc_count, after_cc_count,
        "failed batch did not roll back CC list"
    );
    assert_eq!(
        undo_log.borrow().len(),
        ub_fail,
        "failed batch recorded undo"
    );

    // Batch into NEW item on track with notes + CCs (batch MIDI events style).
    lua.load("__seed_midi()").exec().unwrap();
    let nb = call_lua(
        &lua,
        temp.path(),
        "midi.insert_events_batch",
        json!({
            "track_index":0, "time_unit":"beats", "start_beats":0, "length_beats":4,
            "events":[
                {"type":"note","beat":0,"duration":1.0,"pitch":60,"velocity":100},
                {"type":"note","beat":1,"duration":1.0,"pitch":64,"velocity":90},
                {"type":"cc","beat":0,"cc":64,"value":127}
            ]
        }),
    );
    assert_eq!(nb["ok"], true, "{nb}");
    assert_eq!(nb["data"]["notes_inserted"], 2, "{nb}");
    assert_eq!(nb["data"]["note_count"], 2, "{nb}");
    assert_eq!(nb["data"]["cc_count"], 1, "{nb}");

    // Unpaired / invalid event type rejected before any write (creating=false dry-run via real call with existing item).
    lua.load("__seed_midi()").exec().unwrap();
    let bad_ev = call_lua(
        &lua,
        temp.path(),
        "midi.insert_events_batch",
        json!({
            "item_index":0, "events":[{"type":"bogus_type","beat":0}]
        }),
    );
    assert_eq!(bad_ev["ok"], false);

    // Pitch bend, pitch bend ramp, aftertouch insert and get via filter types.
    lua.load("__seed_midi()").exec().unwrap();
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.insert_pitch_bend",
            json!({"item_index":0,"semitones":1.0,"beat":0})
        )["data"]["events_added"],
        1
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.insert_pitch_bend_ramp",
            json!({
                "item_index":0,"start_semitones":-1.0,"end_semitones":1.0,"start_beat":0,"end_beat":1
            })
        )["data"]["events_added"],
        2
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "midi.insert_aftertouch",
            json!({
                "item_index":0,"pressure":50,"pitch":60,"beat":0
            })
        )["data"]["events_added"],
        1
    );
    let bend_ge = call_lua(
        &lua,
        temp.path(),
        "midi.get_events",
        json!({"item_index":0,"type":"pitch_bend"}),
    );
    assert!(
        bend_ge["data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["type"] == "pitch_bend")
    );
    // Delete by event_index (absorbs midi_delete_cc).
    let idx0 = call_lua(
        &lua,
        temp.path(),
        "midi.get_events",
        json!({"item_index":0,"type":"cc"}),
    )["data"]["events"][0]["index"]
        .as_i64()
        .unwrap();
    let del_idx = call_lua(
        &lua,
        temp.path(),
        "midi.delete_events",
        json!({"item_index":0,"event_index":idx0}),
    );
    assert_eq!(del_idx["ok"], true, "{del_idx}");
    assert_eq!(del_idx["data"]["events_deleted"], 1);

    // Note transforms on seeded notes: transpose, nudge, ramp, scale, strum, snap, stretch, legato, remove_overlaps.
    lua.load("__seed_midi()").exec().unwrap();
    let tr = call_lua(
        &lua,
        temp.path(),
        "midi.transpose",
        json!({"item_index":0,"semitones":12}),
    );
    assert_eq!(tr["ok"], true, "{tr}");
    assert!(tr["data"]["notes_changed"].as_i64().unwrap() >= 1);
    let ng = call_lua(
        &lua,
        temp.path(),
        "midi.nudge",
        json!({"item_index":0,"amount_beats":0.5}),
    );
    assert_eq!(ng["ok"], true, "{ng}");
    let rv = call_lua(
        &lua,
        temp.path(),
        "midi.ramp_velocity",
        json!({"item_index":0,"start_velocity":40,"end_velocity":120}),
    );
    assert_eq!(rv["ok"], true, "{rv}");
    let sv = call_lua(
        &lua,
        temp.path(),
        "midi.scale_velocity",
        json!({"item_index":0,"mode":"multiply","ratio":2.0}),
    );
    assert_eq!(sv["ok"], true, "{sv}");
    let st = call_lua(
        &lua,
        temp.path(),
        "midi.strum",
        json!({"item_index":0,"spread_beats":0.3}),
    );
    assert_eq!(st["ok"], true, "{st}");
    let sn = call_lua(
        &lua,
        temp.path(),
        "midi.snap_to_scale",
        json!({"item_index":0,"root":0,"mode":"major"}),
    );
    assert_eq!(sn["ok"], true, "{sn}");
    let sk = call_lua(
        &lua,
        temp.path(),
        "midi.stretch",
        json!({"item_index":0,"factor":0.5}),
    );
    assert_eq!(sk["ok"], true, "{sk}");
    let lg = call_lua(
        &lua,
        temp.path(),
        "midi.legato",
        json!({"item_index":0,"mode":"connect"}),
    );
    assert_eq!(lg["ok"], true, "{lg}");
    let ro = call_lua(
        &lua,
        temp.path(),
        "midi.remove_overlaps",
        json!({"item_index":0,"mode":"trim"}),
    );
    assert_eq!(ro["ok"], true, "{ro}");
    assert!(ro["data"]["note_count"].as_i64().unwrap() >= 1);

    // summarize_by_bar read-only.
    let sb = call_lua(
        &lua,
        temp.path(),
        "midi.summarize_by_bar",
        json!({"track_index":0}),
    );
    assert_eq!(sb["ok"], true, "{sb}");
    assert!(sb["data"]["bars"].as_array().is_some());

    // rewrite_cc and wipe_all.
    lua.load("__seed_midi()").exec().unwrap();
    let rw = call_lua(
        &lua,
        temp.path(),
        "midi.rewrite_cc",
        json!({
            "tracks":[{"track_index":0,"ccs":[{"cc_number":11,"cc_value":80,"position":2.5},{"cc_number":11,"cc_value":120,"position":3.0}]}],
            "start_time":2.0,"end_time":5.0
        }),
    );
    assert_eq!(rw["ok"], true, "{rw}");
    assert_eq!(rw["data"]["ccs_inserted"], 2, "{rw}");
    assert!(rw["data"]["ccs_deleted"].as_i64().unwrap() >= 1);

    // selected_only partial on midi.get_notes.
    lua.load("__test_state.midi_notes[1].sel = false __test_state.midi_notes[3].sel = true")
        .exec()
        .unwrap();
    let sel_notes = call_lua(
        &lua,
        temp.path(),
        "midi.get_notes",
        json!({"item_index":0,"selected_only":true}),
    );
    assert_eq!(sel_notes["ok"], true, "{sel_notes}");
    assert_eq!(sel_notes["data"]["notes_returned"], 1, "{sel_notes}");

    // time_unit beats partial on midi.insert_note and midi.insert_notes_batch.
    lua.load("__seed_midi()").exec().unwrap();
    let bi = call_lua(
        &lua,
        temp.path(),
        "midi.insert_note",
        json!({
            "item_index":0,"channel":0,"pitch":67,"velocity":90,"start_position":1.0,"end_position":2.0,"time_unit":"beats"
        }),
    );
    assert_eq!(bi["ok"], true, "{bi}");
    assert!(
        close_f64(bi["data"]["inserted"]["start"].as_f64().unwrap(), 2.5),
        "{bi}"
    );
    let bb = call_lua(
        &lua,
        temp.path(),
        "midi.insert_notes_batch",
        json!({
            "track_index":0,"item_index":0,"notes":"[{\"pitch\":70,\"velocity\":80,\"start\":0.5,\"end\":1.5}]","time_unit":"beats"
        }),
    );
    assert_eq!(bb["ok"], true, "{bb}");

    // midi.get_notes returns item-relative beats and project beats for round-trip.
    let notes_b = call_lua(
        &lua,
        temp.path(),
        "midi.get_notes",
        json!({"item_index":0,"max_results":100}),
    );
    assert_eq!(notes_b["ok"], true, "{notes_b}");
    for n in notes_b["data"]["notes"].as_array().unwrap() {
        let st = n["start"].as_f64().unwrap();
        let sb = n["start_beats"].as_f64().expect("start_beats missing");
        let db = n["duration_beats"]
            .as_f64()
            .expect("duration_beats missing");
        assert!(close_f64(sb, (st - 2.0) * 2.0), "start_beats mismatch: {n}");
        assert!(db > 0.0, "duration_beats must be positive: {n}");
        assert!(n["start_project_beats"].is_number(), "{n}");
    }

    // Atomic midi_replace_range in beats preserves the MIDI item and replaces only notes in range.
    let before_outside: usize = lua
        .load("local c=0 for _,n in ipairs(__test_state.midi_notes) do local t=(n.sppq-3840)/1920+2.0 if t < 1.999 or t >= 2.999 then c=c+1 end end return c")
        .eval()
        .unwrap();
    let rr_dry = dry_run_lua(
        &lua,
        temp.path(),
        "midi.replace_range",
        json!({"track_index":0,"start_beats":4.0,"end_beats":6.0,"notes":[{"pitch":60,"velocity":100,"start":0.0,"duration":0.5}]}),
        "MCP: midi_replace_range",
    );
    assert_eq!(rr_dry["ok"], true, "{rr_dry}");
    assert_eq!(rr_dry["data"]["create_item"], false, "{rr_dry}");
    let rr = call_lua(
        &lua,
        temp.path(),
        "midi.replace_range",
        json!({
            "track_index":0, "start_beats":4.0, "end_beats":6.0, "time_unit":"beats",
            "notes":[
                {"pitch":60,"velocity":100,"start":0.0,"duration":0.5},
                {"pitch":64,"velocity":90,"start":0.5,"duration":0.5}
            ]
        }),
    );
    assert_eq!(rr["ok"], true, "{rr}");
    assert_eq!(rr["data"]["inserted_notes"], 2, "{rr}");
    assert_eq!(rr["data"]["created_item"], false, "{rr}");
    let after_outside: usize = lua
        .load("local c=0 for _,n in ipairs(__test_state.midi_notes) do local t=(n.sppq-3840)/1920+2.0 if t < 1.999 or t >= 2.999 then c=c+1 end end return c")
        .eval()
        .unwrap();
    assert_eq!(
        before_outside, after_outside,
        "notes outside range must be preserved"
    );
    let new_note_times: Vec<f64> = lua
        .load("local t={} for _,n in ipairs(__test_state.midi_notes) do if n.pitch==60 or n.pitch==64 then t[#t+1]=(n.sppq-3840)/1920+2.0 end end table.sort(t) return t")
        .eval()
        .unwrap();
    assert!(
        new_note_times.contains(&2.0) && new_note_times.iter().any(|v| (v - 2.25).abs() < 1e-6),
        "{new_note_times:?}"
    );

    let drum_map = call_lua(
        &lua,
        temp.path(),
        "instrument.drum_map",
        json!({"track_index":0}),
    );
    assert_eq!(drum_map["ok"], true, "{drum_map}");
    assert_eq!(drum_map["data"]["gm_role_pitches"]["kick"], 36);

    // wipe_all deletes only MIDI items on selected tracks and validates bad track indices.
    let wa_bad = call_lua(
        &lua,
        temp.path(),
        "midi.wipe_all",
        json!({"track_indices":[999]}),
    );
    assert_eq!(wa_bad["ok"], false);
    let wa = call_lua(
        &lua,
        temp.path(),
        "midi.wipe_all",
        json!({"track_indices":[0]}),
    );
    assert_eq!(wa["ok"], true, "{wa}");
    assert_eq!(wa["data"]["items_deleted"], 1, "{wa}");

    for label in [
        "MCP: midi_insert_cc_ramp",
        "MCP: midi_insert_pitch_bend",
        "MCP: midi_insert_pitch_bend_ramp",
        "MCP: midi_insert_aftertouch",
        "MCP: midi_insert_events_batch",
        "MCP: midi_set_event",
        "MCP: midi_delete_events",
        "MCP: midi_transpose",
        "MCP: midi_nudge",
        "MCP: midi_ramp_velocity",
        "MCP: midi_scale_velocity",
        "MCP: midi_strum",
        "MCP: midi_snap_to_scale",
        "MCP: midi_stretch",
        "MCP: midi_legato",
        "MCP: midi_remove_overlaps",
        "MCP: midi_rewrite_cc",
        "MCP: midi_wipe_all",
    ] {
        assert!(
            router_has_undo(&undo_log, label),
            "missing undo label {label}"
        );
    }
}

fn close_f64(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn lua_block10_and_script_handlers_validate_dry_run_and_safety() {
    let temp = tempfile::tempdir().unwrap();
    let res_dir = temp.path().join("resource");
    let scripts_dir = res_dir.join("Scripts");
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::write(scripts_dir.join("fixture_ret.lua"), "return 7 + 1").unwrap();
    let (lua, _undo_log, _cmd) = mutation_lua(temp.path()).unwrap();
    let res_str = res_dir.to_string_lossy().into_owned().replace('\\', "/");

    lua.load(
        r#"
        local st = __test_state
        reaper.GetResourcePath = function() return "__RES_DIR__" end
        st.action_names = {
          [40364] = "Options: Toggle metronome",
          [999001] = "Custom: Fixture Action",
          [40004] = "File: Quit REAPER",
          [41898] = "ReaScript: Close all running ReaScripts",
          [42230] = "File: Render project, using the most recent render settings, auto-close render dialog",
          [40295] = "View: Zoom out project",
          [40031] = "View: Zoom to time selection",
        }
        reaper.kbd_getTextFromCmd = function(cmd, _) return st.action_names[cmd] or "" end
        reaper.kbd_enumerateActions = function(sec, i)
          if sec ~= 0 then return 0 end
          local keys = {}
          for k in pairs(st.action_names) do keys[#keys + 1] = k end
          table.sort(keys)
          local k = keys[i + 1]
          return k, k and st.action_names[k] or nil
        end
        reaper.ReverseNamedCommandLookup = function(cmd) if cmd == 999001 then return "RS_fixture" end return nil end
        reaper.NamedCommandLookup = function(named) if named == "_RS_fixture" then return 999001 end return 0 end
        reaper.GetToggleCommandStateEx = function(sec, cmd)
          if cmd == 40364 then return st.metronome_on and 1 or 0 end
          return -1
        end
        reaper.GetToggleCommandState = function(cmd) if cmd == 40364 then return st.metronome_on and 1 or 0 end return 0 end
        st.metronome_on = false
        st.repeat_on = 0
        st.ran_cmds = {}
        st.undo_blocks = 0
        local orig_cmd = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, flags)
          st.ran_cmds[#st.ran_cmds + 1] = cmd
          if cmd == 41745 then st.metronome_on = true
          elseif cmd == 41746 then st.metronome_on = false
          elseif cmd == 40364 then st.metronome_on = not st.metronome_on
          end
          if orig_cmd then pcall(orig_cmd, cmd, flags) end
          return nil
        end
        reaper.GetSetRepeat = function(v)
          if v ~= nil and v >= 0 then st.repeat_on = v end
          return st.repeat_on
        end
        reaper.GetSet_LoopTimeRange = function(_, _, _, _, _)
          if st.time_sel_on then return 1.0, 3.0 end
          return 0.0, 0.0
        end
        reaper.GetSet_ArrangeView2 = function() return 0.0, 10.0 end
        reaper.Undo_CanUndo2 = function() return "MCP: test_action" end
        reaper.Undo_CanRedo2 = function() return "" end
        reaper.Undo_GetNumEntries = function() return 3 end
        reaper.Undo_GetCurEntry = function() return 3 end
        reaper.Undo_GetEntryDesc = function(_, idx) return "undo_" .. tostring(idx) end
        reaper.Undo_BeginBlock = function() st.undo_blocks = st.undo_blocks + 1 end
        reaper.Undo_EndBlock = function() end
        reaper.MIDIEditor_GetActive = function() return nil end
        reaper.GetProjectStateChangeCount = function() return 42 end
        "#.replace("__RES_DIR__", &res_str),
    )
    .exec()
    .unwrap();

    // action_list
    let al = call_lua(
        &lua,
        temp.path(),
        "action.list",
        json!({"query":"fixture action"}),
    );
    assert_eq!(al["ok"], true, "{al}");
    assert_eq!(al["data"]["total_matches"], 1, "{al}");
    assert_eq!(al["data"]["actions"][0]["command_id"], 999001);

    // action_run by id, named_id, display name; refusals and dry_run.
    let r1 = call_lua(
        &lua,
        temp.path(),
        "action.run",
        json!({"command_id":999001}),
    );
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["data"]["command_id"], 999001);
    let r2 = call_lua(
        &lua,
        temp.path(),
        "action.run",
        json!({"named_id":"_RS_fixture"}),
    );
    assert_eq!(r2["data"]["command_id"], 999001, "{r2}");
    let r3 = call_lua(
        &lua,
        temp.path(),
        "action.run",
        json!({"action_name":"Custom: Fixture Action"}),
    );
    assert_eq!(r3["data"]["command_id"], 999001, "{r3}");

    assert_eq!(
        call_lua(&lua, temp.path(), "action.run", json!({"command_id":40004}))["ok"],
        false
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "action.run", json!({"command_id":41898}))["ok"],
        false
    );
    assert_eq!(
        call_lua(&lua, temp.path(), "action.run", json!({"command_id":42230}))["ok"],
        false
    );
    let ran_before = lua
        .load("return #__test_state.ran_cmds")
        .eval::<usize>()
        .unwrap();
    let adry = dry_run_lua(
        &lua,
        temp.path(),
        "action.run",
        json!({"command_id":42230,"allow_disk_write":true}),
        "MCP: action_run",
    );
    assert_eq!(adry["data"]["dry_run"], true, "{adry}");
    let ran_after = lua
        .load("return #__test_state.ran_cmds")
        .eval::<usize>()
        .unwrap();
    assert_eq!(ran_before, ran_after, "dry_run executed action");

    // Undo state and view zoom.
    let us = call_lua(&lua, temp.path(), "project.get_undo_state", json!({}));
    assert_eq!(us["ok"], true, "{us}");
    assert_eq!(us["data"]["can_undo"], true);
    assert_eq!(us["data"]["num_entries"], 3);
    let vz_bad = call_lua(&lua, temp.path(), "view.zoom", json!({"mode":"selection"}));
    assert_eq!(vz_bad["ok"], false, "zoom to empty selection should fail");
    let vz = call_lua(&lua, temp.path(), "view.zoom", json!({"mode":"project"}));
    assert_eq!(vz["ok"], true, "{vz}");
    assert_eq!(vz["data"]["view_end"], 10.0);

    // Metronome and repeat explicit setters.
    let m1 = call_lua(
        &lua,
        temp.path(),
        "transport.set_metronome",
        json!({"enabled":true}),
    );
    assert_eq!(m1["data"]["enabled"], true, "{m1}");
    let m0 = call_lua(
        &lua,
        temp.path(),
        "transport.set_metronome",
        json!({"enabled":false}),
    );
    assert_eq!(m0["data"]["enabled"], false);
    let mdry = dry_run_lua(
        &lua,
        temp.path(),
        "transport.set_metronome",
        json!({"enabled":true}),
        "MCP: x",
    );
    assert_eq!(mdry["data"]["dry_run"], true);
    assert_eq!(
        call_lua(&lua, temp.path(), "transport.set_metronome", json!({}))["data"]["enabled"],
        false
    );
    let rp1 = call_lua(
        &lua,
        temp.path(),
        "transport.set_repeat",
        json!({"enabled":true}),
    );
    assert_eq!(rp1["data"]["repeat_enabled"], true, "{rp1}");
    let rp0 = call_lua(
        &lua,
        temp.path(),
        "transport.set_repeat",
        json!({"enabled":false}),
    );
    assert_eq!(rp0["data"]["repeat_enabled"], false);

    // Batch execution: two track.set_phase steps as one block; invalid command rejected before any execution.
    lua.load("__test_state.tracks[1].B_PHASE = 0; __test_state.tracks[2].B_PHASE = 0")
        .exec()
        .unwrap();
    let be = call_lua(
        &lua,
        temp.path(),
        "batch.execute",
        json!({
            "commands":[
                {"command":"track.set_phase","args":{"track_index":0,"invert":true}},
                {"command":"track.set_phase","args":{"track_index":1,"invert":true}}
            ]
        }),
    );
    assert_eq!(be["ok"], true, "{be}");
    assert_eq!(be["data"]["success"], true, "{be}");
    assert_eq!(be["data"]["completed"], 2);
    assert_eq!(
        lua.load("return __test_state.undo_blocks")
            .eval::<i64>()
            .unwrap(),
        1,
        "batch did not use one undo block"
    );
    assert_eq!(
        lua.load("return __test_state.tracks[1].B_PHASE")
            .eval::<i64>()
            .unwrap(),
        1
    );

    let be_bad = call_lua(
        &lua,
        temp.path(),
        "batch.execute",
        json!({
            "commands":[
                {"command":"track.set_phase","args":{"track_index":0,"invert":false}},
                {"command":"no.such.handler","args":{}}
            ]
        }),
    );
    assert_eq!(be_bad["ok"], false);
    assert_eq!(
        lua.load("return __test_state.tracks[1].B_PHASE")
            .eval::<i64>()
            .unwrap(),
        1,
        "invalid batch step 2 ran step 1 first"
    );

    // Batch single raw command form and dry-run via bridge request dry_run flag.
    let single = dry_run_lua(
        &lua,
        temp.path(),
        "batch.execute",
        json!({
            "command":"track.set_phase","args":{"track_index":0,"invert":false},"dry_run":true
        }),
        "MCP: batch_execute",
    );
    assert_eq!(single["data"]["dry_run"], true, "{single}");
    assert_eq!(
        lua.load("return __test_state.tracks[1].B_PHASE")
            .eval::<i64>()
            .unwrap(),
        1
    );

    // Script run: inline code with print capture and return value, file path, blocked defer, timeout/syntax errors.
    let s1 = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code":"print('hello from lua', args.x); return { doubled = args.x * 2 }",
            "args":{"x":21}
        }),
    );
    assert_eq!(s1["ok"], true, "{s1}");
    assert_eq!(s1["data"]["return_value"]["doubled"], 42, "{s1}");
    assert!(
        s1["data"]["output"]
            .as_str()
            .unwrap()
            .contains("hello from lua"),
        "{s1}"
    );

    let s_file = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"path":"fixture_ret.lua"}),
    );
    assert_eq!(s_file["ok"], true, "{s_file}");
    assert_eq!(s_file["data"]["return_value"], 8, "{s_file}");

    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "script.run",
            json!({"code":"reaper.defer(function() end)"})
        )["ok"],
        false
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "script.run",
            json!({"code":"not valid lua ("})
        )["ok"],
        false
    );
    assert_eq!(
        call_lua(
            &lua,
            temp.path(),
            "script.run",
            json!({"path":"../outside.lua"})
        )["ok"],
        false
    );
    let sdry = dry_run_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code":"__test_state.should_not_run = true"}),
        "MCP: script_run",
    );
    assert_eq!(sdry["data"]["dry_run"], true);
    let ran_flag = lua
        .load("return __test_state.should_not_run == true")
        .eval::<bool>()
        .unwrap();
    assert!(!ran_flag, "script dry_run executed code");

    lua.load(
        r#"
        __test_state.top_level_added = {}
        __test_state.top_level_ran = {}
        reaper.AddRemoveReaScript = function(add, sec, path, persist)
          __test_state.top_level_added[#__test_state.top_level_added + 1] = { add = add, sec = sec, path = path, persist = persist }
          return 4242
        end
        reaper.Main_OnCommand = function(cmd, flag)
          __test_state.top_level_ran[#__test_state.top_level_ran + 1] = cmd
        end
        "#,
    )
    .exec()
    .unwrap();
    let script_path = temp.path().join("top_level_fixture.lua");
    fs::write(&script_path, "return 1\n").unwrap();
    let sp_str = script_path.to_string_lossy().replace('\\', "/");

    let guard_err = call_lua(
        &lua,
        temp.path(),
        "script.run_top_level",
        json!({"script_path": "C:/x/stainless_reaper_mcp_bridge.lua"}),
    );
    assert_eq!(guard_err["ok"], false, "{guard_err}");
    assert_eq!(guard_err["error"]["code"], "BRIDGE_SCRIPT_GUARD", "{guard_err}");

    let bad_ext = call_lua(
        &lua,
        temp.path(),
        "script.run_top_level",
        json!({"script_path": "C:/x/evil.txt"}),
    );
    assert_eq!(bad_ext["ok"], false);

    let sdry_top = dry_run_lua(
        &lua,
        temp.path(),
        "script.run_top_level",
        json!({"script_path": sp_str}),
        "MCP: bridge_run_script_file",
    );
    assert_eq!(sdry_top["ok"], true, "{sdry_top}");
    assert_eq!(sdry_top["data"]["dry_run"], true);
    let added_count: usize = lua.load("return #__test_state.top_level_added").eval().unwrap();
    assert_eq!(added_count, 0, "dry_run must not call AddRemoveReaScript");

    let ok_top = call_lua(
        &lua,
        temp.path(),
        "script.run_top_level",
        json!({"script_path": sp_str}),
    );
    assert_eq!(ok_top["ok"], true, "{ok_top}");
    assert_eq!(ok_top["data"]["ran"], true, "{ok_top}");
    assert_eq!(ok_top["data"]["command_id"], 4242, "{ok_top}");
    let first_cmd: i64 = lua.load("return __test_state.top_level_ran[1]").eval().unwrap();
    assert_eq!(first_cmd, 4242);
}

fn comp_test_lua(root: &Path) -> (Lua, SharedLog) {
    let (lua, undo_log, _) = mutation_lua(root).unwrap();
    lua.load(r#"
      local tracks = {
        { name = "Drums", D_VOL = 1, B_MUTE = 0, fx = {}, guid = "{GUID-T0}" },
        { name = "Bass", D_VOL = 0.8, B_MUTE = 0, fx = {}, guid = "{GUID-T1}" },
      }
      local items = {}
      local notes_by_take = {}
      local ccs_by_take = {}
      __test_notes_by_take = notes_by_take
      __test_ccs_by_take = ccs_by_take
      local tempo = 120.0
      local wav_path = rawget(_G, "__test_root_path") or "fixture.wav"
      reaper.GetResourcePath = function() return (root_dir or "res") end
      __test_comp_items = items
      __test_comp_tracks = tracks

      local function live_items()
        local out = {}
        for _, it in ipairs(items) do if not it.deleted then out[#out + 1] = it end end
        return out
      end
      local function track_index_of(tr)
        for i, t in ipairs(tracks) do if t == tr then return i - 1 end end
        return -1
      end
      local function add_item(tr, pos, len, is_midi, file)
        local it = { track = tr, pos = pos, len = len, deleted = false }
        local tk = { is_midi = is_midi, pitch = 0, rate = 1, ppitch = 0, offs = 0,
          src = is_midi and nil or { file = file or wav_path, len = 8.0 } }
        it.take = tk
        notes_by_take[tk] = {}
        ccs_by_take[tk] = {}
        items[#items + 1] = it
        return it
      end
      __test_add_item = add_item
      __test_wav_path = wav_path

      reaper.CountTracks = function() return #tracks end
      reaper.GetTrack = function(_, i) return tracks[i + 1] end
      reaper.InsertTrackAtIndex = function(i, _) table.insert(tracks, i + 1, { name = "New " .. i, D_VOL = 1, B_MUTE = 0, fx = {}, guid = "{GUID-N" .. i .. "}" }) end
      reaper.DeleteTrack = function(tr)
        for i, t in ipairs(tracks) do
          if t == tr then
            for _, it in ipairs(items) do if it.track == tr then it.deleted = true end end
            table.remove(tracks, i)
            return true
          end
        end
        return false
      end
      reaper.GetTrackName = function(tr) return tr ~= nil, tr and tr.name or "" end
      reaper.GetSetMediaTrackInfo_String = function(tr, k, v, set) if set then tr.name = v end return true, tr.name end
      reaper.GetMediaTrackInfo_Value = function(tr, k)
        if tr == 999 then return k == "IP_TRACKNUMBER" and 0 or 0 end
        if k == "IP_TRACKNUMBER" then return track_index_of(tr) + 1 end
        return tr[k] or 0
      end
      reaper.SetMediaTrackInfo_Value = function(tr, k, v) if tr ~= 999 then tr[k] = v end end
      reaper.GetMasterTrack = function() return 999 end
      reaper.GetTrackGUID = function(tr) return tr.guid end
      reaper.Master_GetTempo = function() return tempo end
      reaper.SetCurrentBPM = function(_, bpm, _) tempo = bpm end
      reaper.UpdateArrange = function() end
      reaper.UpdateItemInProject = function() end
      reaper.time_precise = function() return 12345.678 end
      reaper.RecursiveCreateDirectory = function(d) return __test_mkdir(d) end

      reaper.GetTrackStateChunk = function(tr)
        local parts = { "<TRACK", "NAME " .. tr.name, "<FXCHAIN" }
        for i, fn in ipairs(tr.fx) do
          parts[#parts + 1] = "BYPASS 0 0 0"
          parts[#parts + 1] = "VST " .. fn
        end
        parts[#parts + 1] = ">"
        parts[#parts + 1] = ">"
        return true, table.concat(parts, "\n") .. "\n"
      end
      reaper.TrackFX_GetCount = function(tr) return #tr.fx end
      reaper.TrackFX_GetFXName = function(tr, i) return true, tr.fx[i + 1] or ("FX" .. i) end
      reaper.TrackFX_AddByName = function(tr, name)
        tr.fx[#tr.fx + 1] = name
        return #tr.fx - 1
      end

      reaper.CountMediaItems = function() return #live_items() end
      reaper.GetMediaItem = function(_, gi) return live_items()[gi + 1] end
      reaper.CountTrackMediaItems = function(tr)
        local n = 0
        for _, it in ipairs(items) do if not it.deleted and it.track == tr then n = n + 1 end end
        return n
      end
      reaper.GetTrackMediaItem = function(tr, idx)
        local n = 0
        for _, it in ipairs(items) do
          if not it.deleted and it.track == tr then if n == idx then return it end n = n + 1 end
        end
        return nil
      end
      reaper.GetMediaItemTrack = function(it) return it.track end
      reaper.GetMediaItemInfo_Value = function(it, k)
        if k == "D_POSITION" then return it.pos end
        if k == "D_LENGTH" then return it.len end
        return 0
      end
      reaper.SetMediaItemInfo_Value = function(it, k, v)
        if k == "D_POSITION" then it.pos = v elseif k == "D_LENGTH" then it.len = v end
      end
      reaper.AddMediaItemToTrack = function(tr) return add_item(tr, 0, 2, false, wav_path) end
      reaper.AddTakeToMediaItem = function(it) return it.take end
      reaper.CreateNewMIDIItemInProj = function(tr, pos, endp) return add_item(tr, pos, endp - pos, true) end
      reaper.DeleteTrackMediaItem = function(tr, it) it.deleted = true return true end
      reaper.GetActiveTake = function(it) return it.take end
      reaper.TakeIsMIDI = function(tk) return tk.is_midi == true end
      reaper.GetMediaItemTake_Source = function(tk) return tk.src end
      reaper.SetMediaItemTake_Source = function(tk, s) tk.src = s end
      reaper.GetMediaSourceLength = function(s) return s.len or 8.0, false end
      reaper.GetMediaSourceFileName = function(s) return s and s.file or "" end
      reaper.GetMediaSourceParent = function() return nil end
      reaper.PCM_Source_CreateFromFile = function(path)
        if path:find("missing_pcm", 1, true) then return nil end
        return { file = path, len = 8.0 }
      end
      reaper.GetMediaItemTakeInfo_Value = function(tk, k)
        if k == "D_PITCH" then return tk.pitch end
        if k == "D_PLAYRATE" then return tk.rate end
        if k == "B_PPITCH" then return tk.ppitch end
        if k == "D_STARTOFFS" then return tk.offs end
        return 0
      end
      reaper.SetMediaItemTakeInfo_Value = function(tk, k, v)
        if k == "D_PITCH" then tk.pitch = v
        elseif k == "D_PLAYRATE" then tk.rate = v
        elseif k == "B_PPITCH" then tk.ppitch = v
        elseif k == "D_STARTOFFS" then tk.offs = v end
      end

      reaper.MIDI_GetPPQPosFromProjTime = function(_, t) return t * 960 end
      reaper.MIDI_GetProjTimeFromPPQPos = function(_, p) return p / 960 end
      reaper.MIDI_DisableSort = function() end
      reaper.MIDI_Sort = function(tk)
        table.sort(notes_by_take[tk], function(a, b) return a.s < b.s end)
      end
      reaper.MIDI_InsertNote = function(tk, _, _, s, e, ch, pitch, vel)
        notes_by_take[tk][#notes_by_take[tk] + 1] = { s = s, e = e, ch = ch, pitch = pitch, vel = vel }
        return true
      end
      reaper.MIDI_InsertCC = function(tk, _, _, ppq, chanmsg, ch, m2, m3)
        ccs_by_take[tk][#ccs_by_take[tk] + 1] = { ppq = ppq, chanmsg = chanmsg, ch = ch, m2 = m2, m3 = m3 }
        return true
      end
      reaper.MIDI_CountEvts = function(tk) return 0, #notes_by_take[tk], #ccs_by_take[tk], 0 end
      reaper.MIDI_GetNote = function(tk, i)
        local n = notes_by_take[tk][i + 1]
        if not n then return false end
        return true, false, false, n.s, n.e, n.ch, n.pitch, n.vel
      end
      reaper.MIDI_GetCC = function(tk, i)
        local c = ccs_by_take[tk][i + 1]
        if not c then return false end
        return true, false, false, c.ppq, c.chanmsg, c.ch, c.m2, c.m3
      end
      reaper.MIDI_DeleteNote = function(tk, i) table.remove(notes_by_take[tk], i + 1) return true end
      reaper.MIDI_SetNote = function(tk, i, sel, mut, st, en, ch, pitch, vel)
        local n = notes_by_take[tk][i + 1]
        if not n then return false end
        n.s, n.e, n.ch, n.pitch, n.vel = st, en, ch, pitch, vel
        return true
      end
      reaper.TimeMap_timeToQN_abs = function(_, t) return t * 2 end
      reaper.TimeMap2_QNToTime = function(_, qn) return qn * 0.5 end
      reaper.MIDI_DeleteCC = function(tk, i) table.remove(ccs_by_take[tk], i + 1) return true end

      local prev_enum_files = reaper.EnumerateFiles
      local prev_enum_subs = reaper.EnumerateSubdirectories
      reaper.EnumerateFiles = function(dir, i)
        local custom = __test_files and __test_files[dir]
        if custom then return custom[i + 1] end
        return prev_enum_files(dir, i)
      end
      reaper.EnumerateSubdirectories = function(dir, i)
        local custom = __test_subdirs and __test_subdirs[dir]
        if custom then return custom[i + 1] end
        if prev_enum_subs then return prev_enum_subs(dir, i) end
        return nil
      end
      reaper.GetHomePath = function() return root_dir or "." end
    "#).exec().unwrap();
    lua.globals()
        .set("__test_root_str", root.to_string_lossy().replace('\\', "/"))
        .unwrap();
    lua.globals()
        .set(
            "__test_mkdir",
            lua.create_function(|_, dir: String| {
                Ok(std::fs::create_dir_all(&dir).map(|_| true).unwrap_or(false))
            })
            .unwrap(),
        )
        .unwrap();
    lua.load(
        r#"
        local r = __test_root_str
        __test_wav_path_file = r .. "/fixture_loop_120bpm_Am.wav"
        local f = io.open(__test_wav_path_file, "wb")
        f:write("RIFF0000WAVE")
        f:close()
        root_dir = r
        reaper.GetResourcePath = function() return r end
        __test_add_item(__test_comp_tracks[1], 0, 8, false, __test_wav_path_file)
        "#,
    )
    .exec()
    .unwrap();
    (lua, undo_log)
}

#[test]
fn lua_compose_chords_drums_arrangement_edit_and_reset() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo) = comp_test_lua(temp.path());
    let root = temp.path();

    // dry-run compose.drum_pattern leaves notes and undo untouched
    let dry_drum = dry_run_lua(
        &lua,
        root,
        "compose.drum_pattern",
        json!({"track_index": 1, "pattern": "k...s...k...s...", "bar_count": 2}),
        "MCP: compose_drum_pattern",
    );
    assert_eq!(dry_drum["ok"], true, "{dry_drum}");
    assert_eq!(dry_drum["data"]["dry_run"], true);
    assert!(dry_drum["data"]["notes_planned"].as_i64().unwrap() > 0);

    let drum = call_lua(
        &lua,
        root,
        "compose.drum_pattern",
        json!({"track_index": 1, "pattern": "k...s...h...h...", "bar_count": 2, "steps_per_bar": 16}),
    );
    assert_eq!(drum["ok"], true, "{drum}");
    assert_eq!(drum["data"]["notes_inserted"], 8);
    assert_eq!(drum["data"]["item_created"], true);
    assert_eq!(drum["data"]["notes_on_item"], 8);

    // Verify via edit_section dry-run then real deletion in [0, 2) seconds
    let edit_dry = dry_run_lua(
        &lua,
        root,
        "compose.edit_section",
        json!({"start_time": 0, "end_time": 1.0, "tracks": "all"}),
        "MCP: compose_edit_section",
    );
    assert_eq!(edit_dry["ok"], true, "{edit_dry}");
    assert_eq!(edit_dry["data"]["mode"], "all");

    let edit = call_lua(
        &lua,
        root,
        "compose.edit_section",
        json!({"start_time": 0, "end_time": 1.0, "tracks": [{"track_index": 1}], "trim_item": true}),
    );
    assert_eq!(edit["ok"], true, "{edit}");
    assert!(edit["data"]["notes_deleted"].as_i64().unwrap() > 0);

    // compose.chords into existing global item
    let item_gi = drum["data"]["item_index"].as_i64().unwrap();
    let ch = call_lua(
        &lua,
        root,
        "compose.chords",
        json!({"track_index": 1, "item_index": item_gi, "chords": "Am, F, C, G", "base_octave": 4, "chord_duration_qn": 4}),
    );
    assert_eq!(ch["ok"], true, "{ch}");
    assert_eq!(ch["data"]["chords_count"], 4);
    assert_eq!(ch["data"]["item_created"], false);

    // shorthand compose.arrangement (shorthand parser + state lock + clear_existing guard)
    let arr = call_lua(
        &lua,
        root,
        "compose.arrangement",
        json!({"tracks": "1|C4:0.5:100 D4:0.5:100 r:1 E4:0.5:110|mf 0-2", "position": 0}),
    );
    // shorthand format is TRACK|NOTES|CCs — CC tag "mf 0-2" is not colon-separated so use clean CC syntax:
    assert_eq!(arr["ok"], false);
    let arr_ok = call_lua(
        &lua,
        root,
        "compose.arrangement",
        json!({"tracks": "1|C4:0.5:100 D4:0.5:100 r:1 E4:0.5:110|mf:0-2"}),
    );
    assert_eq!(arr_ok["ok"], true, "{arr_ok}");
    let locked = call_lua(
        &lua,
        root,
        "compose.arrangement",
        json!({"tracks": "1|C4:0.5:100"}),
    );
    assert_eq!(
        locked["ok"], false,
        "composed track must be locked without clear_existing"
    );
    assert!(
        locked["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("clear_existing")
    );

    // compose.demo_project dry-run does not create tracks
    let n_tracks_before: i64 = lua.load("return #__test_comp_tracks").eval().unwrap();
    let demo_dry = dry_run_lua(
        &lua,
        root,
        "compose.demo_project",
        json!({"clean_first": false, "bpm": 128}),
        "MCP: compose_demo_project",
    );
    assert_eq!(demo_dry["ok"], true);
    let n_tracks_after_dry: i64 = lua.load("return #__test_comp_tracks").eval().unwrap();
    assert_eq!(n_tracks_before, n_tracks_after_dry);

    let demo = call_lua(
        &lua,
        root,
        "compose.demo_project",
        json!({"clean_first": false, "bpm": 128, "name_prefix": "T_"}),
    );
    assert_eq!(demo["ok"], true, "{demo}");
    assert_eq!(demo["data"]["tracks_created"], 7);
    assert_eq!(demo["data"]["bpm"], 128.0);

    let reset_dry = dry_run_lua(&lua, root, "compose.reset", json!({}), "MCP: compose_reset");
    assert_eq!(reset_dry["ok"], true);
    let reset = call_lua(&lua, root, "compose.reset", json!({}));
    assert_eq!(reset["ok"], true);
    assert_eq!(reset["data"]["midi_deleted"], 0);
    let arr_after_reset = call_lua(
        &lua,
        root,
        "compose.arrangement",
        json!({"tracks": "1|C4:0.5:100"}),
    );
    assert_eq!(
        arr_after_reset["ok"], true,
        "compose_reset unlocks tracks without deleting MIDI: {arr_after_reset}"
    );
}

#[test]
fn lua_chop_pipeline_stack_and_chord_tones() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo) = comp_test_lua(temp.path());
    let root = temp.path();

    let source_gi: i64 = lua.load("return 0").eval().unwrap();

    let dry = dry_run_lua(
        &lua,
        root,
        "chop.pipeline",
        json!({"item_index": source_gi, "bars": 2, "chord_progression": "Am F C G", "mode": "melody", "mute_original": true}),
        "MCP: chop_pipeline",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["would_create_tracks"], 3);

    let pipe = call_lua(
        &lua,
        root,
        "chop.pipeline",
        json!({"item_index": source_gi, "style": "chillstep", "bars": 2, "chord_progression": "Am F", "mode": "melody", "mute_original": true, "seed": 42}),
    );
    assert_eq!(pipe["ok"], true, "{pipe}");
    assert!(pipe["data"]["placements_made"].as_i64().unwrap() > 0);
    assert_eq!(pipe["data"]["source_vocal_muted"], true);

    // Collect created placement item indices
    let placed: Vec<i64> = serde_json::from_value(
        pipe["data"]["placements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["item_index"].clone())
            .collect(),
    )
    .unwrap();
    let take_indices = placed.iter().take(4).copied().collect::<Vec<_>>();

    let tones = call_lua(
        &lua,
        root,
        "chop.to_chord_tones",
        json!({"item_indices": take_indices, "chord_progression": "Cm G", "layout": "follow"}),
    );
    assert_eq!(tones["ok"], true, "{tones}");

    let stack_dry = dry_run_lua(
        &lua,
        root,
        "chop.stack",
        json!({"item_indices": take_indices, "intervals_semitones": [12, 7]}),
        "MCP: chop_stack",
    );
    assert_eq!(stack_dry["ok"], true);
    let stack = call_lua(
        &lua,
        root,
        "chop.stack",
        json!({"item_indices": take_indices, "intervals_semitones": [12]}),
    );
    assert_eq!(stack["ok"], true, "{stack}");
    assert!(stack["data"]["layers_created"].as_i64().unwrap() >= 1);

    // invalid source item fails without undo or extra items
    let bad = call_lua(&lua, root, "chop.pipeline", json!({"item_index": 99999}));
    assert_eq!(bad["ok"], false);
}

#[test]
fn lua_loop_load_and_instrument_library_and_audition() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let root_str = root.to_string_lossy().replace('\\', "/");
    let (lua, _undo) = comp_test_lua(root);
    // Place fixture WAV paths inside root string for io.open existence checks
    let w1 = format!("{root_str}/Kick_120bpm_Am.wav");
    let w2 = format!("{root_str}/Loop_NoBPM.wav");
    for w in [&w1, &w2] {
        let f = std::fs::File::create(w).unwrap();
        drop(f);
    }

    let dry = dry_run_lua(
        &lua,
        root,
        "loop.load",
        json!({"loops": [{"track_name": "Loop Kick", "file_path": w1, "source_bpm": 60}, {"track_name": "Loop One", "file_path": w2}], "project_bpm": 120}),
        "MCP: loop_load",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["dry_run"], true);
    assert_eq!(dry["data"]["planned_loads"], 2);
    let tc: i64 = lua.load("return #__test_comp_tracks").eval().unwrap();
    assert_eq!(tc, 2);

    let res = call_lua(
        &lua,
        root,
        "loop.load",
        json!({"loops": [
            {"track_name": "Loop Kick", "file_path": w1, "source_bpm": 100},
            {"track_name": "Loop Kick", "file_path": w1, "position_sec": 4.0},
            {"track_name": "Loop One", "file_path": format!("{root_str}/missing.wav")},
            {"track_name": "Bad", "file_path": w1, "source_bpm": 999}
        ], "project_bpm": 120}),
    );
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["data"]["loops_loaded"], 2);
    assert_eq!(res["data"]["tracks_created"].as_array().unwrap().len(), 1);
    assert_eq!(res["data"]["errors"].as_array().unwrap().len(), 2);
    let details = res["data"]["details"].as_array().unwrap();
    assert!((details[0]["playrate"].as_f64().unwrap() - 1.2).abs() < 1e-6);
    assert_eq!(details[0]["tempo_skipped"].as_str().unwrap_or(""), "");
    assert!((details[1]["playrate"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    assert_eq!(
        details[1]["tempo_skipped"].as_str().unwrap(),
        "already in time"
    );

    // instrument.inventory: list/show catalog, save chain on track 0 (has FX from mock? set fx first)
    lua.load(
        r#"
      __test_comp_tracks[1].fx = { "ReaSynth (Cockos)" }
      __test_comp_tracks[2].fx = {}
    "#,
    )
    .exec()
    .unwrap();

    let list = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "list"}),
    );
    assert_eq!(list["ok"], true, "{list}");
    assert!(list["data"].as_array().unwrap().len() >= 8);
    let show = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "show", "name": "argent-l"}),
    );
    assert_eq!(show["ok"], true);
    assert_eq!(show["data"]["source"], "catalog");

    let save_dry = dry_run_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "save", "name": "test-synth", "role": "synth", "track_index": 0}),
        "MCP: instrument_inventory",
    );
    assert_eq!(save_dry["ok"], true, "{save_dry}");

    let save = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "save", "name": "test-synth", "role": "synth", "track_index": 0, "maps": {"guitar": "gm"}, "tags": ["lead"]}),
    );
    assert_eq!(save["ok"], true, "{save}");
    assert_eq!(save["data"]["chain"], "instrument-test-synth");
    let chain_file = root.join("FXChains/instrument-test-synth.RfxChain");
    assert!(chain_file.exists());

    // overwrite guard
    let dup = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "save", "name": "test-synth", "role": "synth", "track_index": 0}),
    );
    assert_eq!(dup["ok"], false);

    // load onto empty track 1
    let load_dry = dry_run_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "load", "name": "test-synth", "track_index": 1}),
        "MCP: instrument_inventory",
    );
    assert_eq!(load_dry["ok"], true, "{load_dry}");
    let load = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "load", "name": "test-synth", "track_index": 1}),
    );
    assert_eq!(load["ok"], true, "{load}");
    assert_eq!(load["data"]["fx_count_after"], 1);

    // load onto non-empty track 0 refused
    let refuse = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "load", "name": "test-synth", "track_index": 0}),
    );
    assert_eq!(refuse["ok"], false);

    // discover with custom cache fixture
    let cache_dir = root.join("fxcache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(
        cache_dir.join("reaper-vstplugins64.ini"),
        "some=line\nvsti=Serum 2 (Xfer Records)!!!VSTi\nfx=VST: ReaEQ (Cockos)\n",
    )
    .unwrap();
    let preset_dir = root.join("presets");
    std::fs::create_dir_all(&preset_dir).unwrap();
    std::fs::write(preset_dir.join("my-lead.serumpreset"), b"preset").unwrap();

    let disc = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "discover", "query": "serum", "resource_dir": cache_dir.to_string_lossy(), "content_roots": [preset_dir.to_string_lossy()]}),
    );
    assert_eq!(disc["ok"], true, "{disc}");
    assert_eq!(disc["data"]["plugins"].as_array().unwrap().len(), 1);
    assert_eq!(disc["data"]["plugins"][0]["instrument_flag"], true);
    assert_eq!(disc["data"]["content"].as_array().unwrap().len(), 1);

    let rem = call_lua(
        &lua,
        root,
        "instrument.inventory",
        json!({"action": "remove", "name": "test-synth"}),
    );
    assert_eq!(rem["ok"], true, "{rem}");
    // chain file intentionally left for loadable cleanup? Remove it now for tidy test
    let _ = std::fs::remove_file(&chain_file);

    // Audition insert on track 1 via guid and pitch bounds
    let pitch_bad = call_lua(
        &lua,
        root,
        "instrument.insert_audition",
        json!({"track_index": 1, "pitch": 130}),
    );
    assert_eq!(pitch_bad["ok"], false);
    let aud_dry = dry_run_lua(
        &lua,
        root,
        "instrument.insert_audition",
        json!({"target_track_guid": "{GUID-T1}", "pitch": 72}),
        "MCP: instrument_insert_audition",
    );
    assert_eq!(aud_dry["ok"], true, "{aud_dry}");
    assert_eq!(aud_dry["data"]["events_planned"], 15);
    let aud = call_lua(
        &lua,
        root,
        "instrument.insert_audition",
        json!({"target_track_guid": "{GUID-T1}", "pitch": 72}),
    );
    assert_eq!(aud["ok"], true, "{aud}");
    assert_eq!(aud["data"]["notes_inserted"], 6);
    assert_eq!(aud["data"]["ccs_inserted"], 9);
    assert_eq!(aud["data"]["notes_on_item"], 6);
}

#[test]
fn lua_block11_drums_riffs_and_humanize() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log) = comp_test_lua(temp.path());
    let root = temp.path();

    // Drum DSL groove dry-run has zero side effects and no undo.
    let dsl = "@tempo 120\n@map GM Standard\n@seed 42\n[verse] bars=2 feel=mf\ngrid 16\nkick | x.xxx.x.x.xxx.x. |\nsnare | ....X...o...X..f |\nhat_c | x.x.x.x.x.x.x.x. |\n";
    let items_before: i64 = lua.load("local n=0 for _, it in ipairs(__test_comp_items) do if not it.deleted then n=n+1 end end return n").eval().unwrap();
    let dry = dry_run_lua(
        &lua,
        root,
        "drum.insert_groove",
        json!({"dsl_text": dsl, "track_index": 0, "position": 10.0}),
        "MCP: drum_insert_groove",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["dry_run"], true);
    assert!(dry["data"]["events_planned"].as_i64().unwrap() >= 40);
    let items_after_dry: i64 = lua.load("local n=0 for _, it in ipairs(__test_comp_items) do if not it.deleted then n=n+1 end end return n").eval().unwrap();
    assert_eq!(items_before, items_after_dry);
    assert!(undo_log.borrow().is_empty());

    let ins = call_lua(
        &lua,
        root,
        "drum.insert_groove",
        json!({"dsl_text": dsl, "track_index": 0, "position": 10.0}),
    );
    assert_eq!(ins["ok"], true, "{ins}");
    assert!(ins["data"]["notes_on_item"].as_i64().unwrap() >= 40);
    assert_eq!(ins["data"]["notes_on_item"], ins["data"]["notes_inserted"]);
    assert!(
        undo_log
            .borrow()
            .iter()
            .any(|l| l == "MCP: drum_insert_groove")
    );

    // Golden rule: adjacent same-pitch velocities separated by >= 2 (kick gap >= 3 in band 96..114).
    let golden_ok: bool = lua
        .load(
            r#"
        local target
        for _, it in ipairs(__test_comp_items) do
          if not it.deleted and it.pos == 10 and it.len > 2 then target = it end
        end
        if not target then return false end
        local notes = __test_notes_by_take[target.take]
        local by_pitch = {}
        for _, n in ipairs(notes) do
          by_pitch[n.pitch] = by_pitch[n.pitch] or {}
          local arr = by_pitch[n.pitch]
          arr[#arr + 1] = n
        end
        for pitch, arr in pairs(by_pitch) do
          table.sort(arr, function(a, b) return a.s < b.s end)
          for i = 2, #arr do
            if math.abs(arr[i].vel - arr[i-1].vel) < 2 then return false end
          end
        end
        return true
        "#,
        )
        .eval()
        .unwrap();
    assert!(golden_ok, "golden-rule velocity spacing violated");

    // Workshop candidates comparison is read-only and picks best overlap candidate.
    let cmp_before = undo_log.borrow().len();
    let cmp = call_lua(
        &lua,
        root,
        "drum.insert_groove",
        json!({
            "dsl_text": dsl,
            "candidates": [
                "invalid dsl without tempo",
                dsl,
                "@tempo 140\n[s] bars=1 feel=p\ngrid 16\nhat_c | ................ |\n"
            ]
        }),
    );
    assert_eq!(cmp["ok"], true, "{cmp}");
    assert_eq!(cmp["data"]["mode"], "compare");
    assert_eq!(cmp["data"]["best_index"], 1);
    assert_eq!(cmp["data"]["candidates"].as_array().unwrap().len(), 3);
    assert_eq!(undo_log.borrow().len(), cmp_before);

    // Validation failures do not create items or undo.
    let bad = call_lua(
        &lua,
        root,
        "drum.insert_groove",
        json!({"dsl_text": "@tempo 120\n[a] bars=1 feel=mf\ngrid 16\nkick | xq |", "track_index": 0}),
    );
    assert_eq!(bad["ok"], false);
    let bad2 = call_lua(
        &lua,
        root,
        "drum.insert_groove",
        json!({"dsl_text": dsl, "dsl_path": "x.dsl", "track_index": 0}),
    );
    assert_eq!(bad2["ok"], false);

    // Seed notes and humanize take.
    lua.load(r#"
      local it = __test_add_item(__test_comp_tracks[2], 30, 4, true)
      local tk = it.take
      for i = 0, 15 do
        local p = (i % 4 == 0) and 36 or 38
        local v = (i % 2 == 0) and 100 or 48
        local s = (30 + i * 0.25) * 960
        __test_notes_by_take[tk][#(__test_notes_by_take[tk]) + 1] = { s = s, e = s + 90, ch = 9, pitch = p, vel = v }
      end
      __test_hum_item = it
    "#).exec().unwrap();
    let hum_gi: i64 = lua.load("for i = 0, 100 do if reaper.GetMediaItem(0, i) == __test_hum_item then return i end end return -1").eval().unwrap();
    let vel_sum_before: i64 = lua.load("local s=0 for _,n in ipairs(__test_notes_by_take[__test_hum_item.take]) do s=s+n.vel end return s").eval().unwrap();
    let hum_dry = dry_run_lua(
        &lua,
        root,
        "drum.humanize_take",
        json!({"item_index": hum_gi, "amount": 60}),
        "MCP: drum_humanize_take",
    );
    assert_eq!(hum_dry["ok"], true, "{hum_dry}");
    assert_eq!(hum_dry["data"]["notes_total"], 16);
    let vel_sum_after_dry: i64 = lua.load("local s=0 for _,n in ipairs(__test_notes_by_take[__test_hum_item.take]) do s=s+n.vel end return s").eval().unwrap();
    assert_eq!(vel_sum_before, vel_sum_after_dry);

    let hum = call_lua(
        &lua,
        root,
        "drum.humanize_take",
        json!({"item_index": hum_gi, "amount": 80, "seed": 7}),
    );
    assert_eq!(hum["ok"], true, "{hum}");
    assert_eq!(hum["data"]["notes_on_item"], 16);
    let hum_vel_ok: bool = lua.load("for _,n in ipairs(__test_notes_by_take[__test_hum_item.take]) do if n.vel < 1 or n.vel > 127 then return false end end return true").eval().unwrap();
    assert!(hum_vel_ok);

    // Deterministic pocket lane_offsets_ms on fresh clean notes (amount=0 disables random jitter).
    let fresh_setup = lua
        .load(
            r#"
          local it = __test_add_item(__test_comp_tracks[2], 40, 4, true)
          __test_pocket_it = it
          local tk = it.take
          __test_notes_by_take[tk] = {
            { s = 38400, e = 38480, ch = 9, pitch = 36, vel = 100 },
            { s = 38880, e = 38960, ch = 9, pitch = 38, vel = 100 },
          }
          for i = 0, 200 do if reaper.GetMediaItem(0, i) == it then return i end end
          return -1
        "#,
        )
        .eval::<i64>()
        .unwrap();
    let fp = call_lua(
        &lua,
        root,
        "drum.humanize_take",
        json!({"item_index": fresh_setup, "amount": 0, "lane_offsets_ms": {"kick": 10.0, "snare": -10.0}}),
    );
    assert_eq!(fp["ok"], true, "{fp}");
    let shifts_ms: (f64, f64) = lua
        .load(
            r#"
          local tk = __test_pocket_it.take
          local arr = __test_notes_by_take[tk]
          local ks, ss
          for _, n in ipairs(arr) do
            if n.pitch == 36 then ks = reaper.MIDI_GetProjTimeFromPPQPos(tk, n.s) end
            if n.pitch == 38 then ss = reaper.MIDI_GetProjTimeFromPPQPos(tk, n.s) end
          end
          local ok0 = reaper.MIDI_GetProjTimeFromPPQPos(tk, 38400)
          local os0 = reaper.MIDI_GetProjTimeFromPPQPos(tk, 38880)
          return (ks - ok0) * 1000, (ss - os0) * 1000
        "#,
        )
        .eval()
        .unwrap();
    assert!(
        (shifts_ms.0 - 10.0).abs() < 0.2,
        "kick should shift +10ms: {shifts_ms:?}"
    );
    assert!(
        (shifts_ms.1 + 10.0).abs() < 0.2,
        "snare should shift -10ms: {shifts_ms:?}"
    );
    let bad_lane = call_lua(
        &lua,
        root,
        "drum.humanize_take",
        json!({"item_index": hum_gi, "amount": 0, "lane_offsets_ms": {"not_a_drum_lane": 5.0}}),
    );
    assert_eq!(
        bad_lane["ok"], false,
        "unknown lane should fail cleanly: {bad_lane}"
    );

    // Riff insert: demo guitar preset, bass key interpretation, keys arp, and validation failure.
    let r_gtr = call_lua(
        &lua,
        root,
        "riff.insert",
        json!({"track_index": 0, "part": "guitar", "riff": "demo", "position": 0.0}),
    );
    assert_eq!(r_gtr["ok"], true, "{r_gtr}");
    assert!(r_gtr["data"]["notes_on_item"].as_i64().unwrap() > 60);

    let r_bass = call_lua(
        &lua,
        root,
        "riff.insert",
        json!({"track_index": 1, "part": "bass", "bars_text": "x...m...5...h...", "key": "A minor", "position": 0.0}),
    );
    assert_eq!(r_bass["ok"], true, "{r_bass}");
    assert!(r_bass["data"]["notes_inserted"].as_i64().unwrap() >= 4);

    let r_keys = call_lua(
        &lua,
        root,
        "riff.insert",
        json!({"track_index": 1, "part": "keys", "chords": "Am | F | C | G", "pattern": "arp", "bars": 4, "position": 12.0}),
    );
    assert_eq!(r_keys["ok"], true, "{r_keys}");
    assert!(r_keys["data"]["notes_inserted"].as_i64().unwrap() >= 30);

    let r_ks = call_lua(
        &lua,
        root,
        "riff.insert",
        json!({
            "track_index": 1, "part": "guitar", "bars_text": "o...x...o...x...", "position": 30.0,
            "articulation_map": {"let_ring": 24, "mute": 20}
        }),
    );
    assert_eq!(r_ks["ok"], true, "{r_ks}");
    assert!(r_ks["data"]["notes_inserted"].as_i64().unwrap() > 4);

    let before_bad_ri = undo_log.borrow().len();
    let bad_ri = call_lua(
        &lua,
        root,
        "riff.insert",
        json!({"track_index": 0, "bars_text": "x..."}),
    );
    assert_eq!(bad_ri["ok"], false);
    assert_eq!(undo_log.borrow().len(), before_bad_ri);

    // Band jam dry-run on new track names creates nothing, then real creates 4 tracks with 4 items.
    let tc_before: i64 = lua.load("return #__test_comp_tracks").eval().unwrap();
    let jam_dry = dry_run_lua(
        &lua,
        root,
        "compose.band_jam",
        json!({
            "guitar_l": "Jam_L", "guitar_r": "Jam_R", "bass": "Jam_B", "drums": "Jam_D"
        }),
        "MCP: compose_band_jam",
    );
    assert_eq!(jam_dry["ok"], true, "{jam_dry}");
    let tc_after_dry: i64 = lua.load("return #__test_comp_tracks").eval().unwrap();
    assert_eq!(tc_before, tc_after_dry);

    let jam = call_lua(
        &lua,
        root,
        "compose.band_jam",
        json!({
            "guitar_l": "Jam_L", "guitar_r": "Jam_R", "bass": "Jam_B", "drums": "Jam_D", "position": 60.0
        }),
    );
    assert_eq!(jam["ok"], true, "{jam}");
    assert_eq!(jam["data"]["tracks_created_count"], 4);
    let legs = jam["data"]["legs"].as_array().unwrap();
    assert_eq!(legs.len(), 4);
    for leg in legs {
        assert_eq!(leg["ok"], true, "leg failed: {leg}");
        assert!(
            leg["notes_on_item"].as_i64().unwrap() > 0,
            "leg empty: {leg}"
        );
    }
}

fn block11_multi_lua(root: &Path) -> Lua {
    let (lua, _, _) = mutation_lua(root).unwrap();
    lua.globals()
        .set(
            "__test_mkdir_b11",
            lua.create_function(|_, dir: String| {
                Ok(std::fs::create_dir_all(&dir).map(|_| true).unwrap_or(false))
            })
            .unwrap(),
        )
        .unwrap();
    lua.load(r#"
      local function mk_fx_list() return {} end
      local function mk_track(name)
        return { name = name, D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0, items = {}, fx = {}, fx_cfg = {}, fx_params = {}, chunk_override = nil }
      end
      local t0 = mk_track("T0")
      t0.fx = { "VST: Test Comp (Acme)" }
      t0.fx_params = { [0] = { 0.4, 0.6 } }
      local master0 = mk_track("MASTER")
      master0.fx = { "VST: User Fav (User)" }
      master0.fx_params = { [0] = { 0.5 } }

      local P0 = { tracks = { t0 }, master = master0, bpm = 120, num = 4, den = 4, markers = {}, name = "Original.rpp" }
      __test_b11_projs = { [101] = P0 }
      __test_b11_cur = 101
      __test_b11_seq = 200
      __test_b11_orig = 101

      local function P(p)
        if p == nil or p == 0 then p = __test_b11_cur end
        return assert(__test_b11_projs[p], "unknown project handle " .. tostring(p))
      end
      __test_b11_P = P

      local function ensure_fx_entry(tr, fxidx)
        tr.fx_params[fxidx] = tr.fx_params[fxidx] or { 0.3, 0.5, 0.7 }
        tr.fx_cfg[fxidx] = tr.fx_cfg[fxidx] or {}
      end
      local __chunk_snapshots = {}
      local function default_chunk_for(tr)
        local lines = { "<TRACK", "NAME " .. (tr.name or "") }
        if #tr.fx > 0 then
          lines[#lines + 1] = "<FXCHAIN"
          for i, fname in ipairs(tr.fx) do
            lines[#lines + 1] = "BYPASS 0 0 0"
            lines[#lines + 1] = "VST " .. fname
          end
          lines[#lines + 1] = ">"
        end
        lines[#lines + 1] = ">"
        return table.concat(lines, "\n") .. "\n"
      end

      reaper.CountTracks = function(p) return #P(p).tracks end
      reaper.GetTrack = function(p, i) return P(p).tracks[i + 1] end
      reaper.GetMasterTrack = function(p) return P(p).master end
      reaper.InsertTrackAtIndex = function(p, idx, _) table.insert(P(p).tracks, idx + 1, mk_track("Track " .. (idx + 1))) end
      reaper.DeleteTrack = function(tr)
        for _, pdata in pairs(__test_b11_projs) do
          for i, t in ipairs(pdata.tracks) do
            if t == tr then table.remove(pdata.tracks, i) return true end
          end
        end
        return false
      end
      reaper.GetTrackName = function(tr) return tr ~= nil, tr and tr.name or "" end
      reaper.GetSetMediaTrackInfo_String = function(tr, k, v, set) if set then tr.name = v end return true, tr.name end
      reaper.GetMediaTrackInfo_Value = function(tr, k)
        if k == "IP_TRACKNUMBER" then
          for _, pdata in pairs(__test_b11_projs) do
            for i, t in ipairs(pdata.tracks) do if t == tr then return i end end
          end
          return 0
        end
        return tr[k] or 0
      end
      reaper.SetMediaTrackInfo_Value = function(tr, k, v) tr[k] = v end
      reaper.TrackList_AdjustWindows = function() end
      reaper.UpdateArrange = function() end

      reaper.GetTrackStateChunk = function(tr)
        local ch = tr.chunk_override or default_chunk_for(tr)
        local fxp = {}
        for fi, vals in pairs(tr.fx_params) do fxp[fi] = { table.unpack(vals) } end
        __chunk_snapshots[ch] = { fx = { table.unpack(tr.fx) }, params = fxp, fx_cfg = tr.fx_cfg }
        return true, ch
      end
      reaper.SetTrackStateChunk = function(tr, chunk)
        tr.chunk_override = chunk
        local snap = __chunk_snapshots[chunk]
        if snap then
          tr.fx = { table.unpack(snap.fx) }
          local fxp = {}
          for fi, vals in pairs(snap.params) do fxp[fi] = { table.unpack(vals) } end
          tr.fx_params = fxp
        end
        return true
      end
      reaper.GetItemStateChunk = function() return true, "" end
      reaper.GetTrackStateChunk2 = reaper.GetTrackStateChunk

      reaper.TrackFX_GetCount = function(tr) return #tr.fx end
      reaper.TrackFX_GetRecCount = function() return 0 end
      reaper.TrackFX_GetFXName = function(tr, i) return true, tr.fx[i + 1] or ("FX" .. i) end
      reaper.TrackFX_AddByName = function(tr, name, _, instantiate)
        if instantiate == 0 then
          for i, fn in ipairs(tr.fx) do if fn == name or fn:find(name, 1, true) then return i - 1 end end
          return -1
        end
        tr.fx[#tr.fx + 1] = name
        ensure_fx_entry(tr, #tr.fx - 1)
        return #tr.fx - 1
      end
      reaper.TrackFX_Delete = function(tr, i) table.remove(tr.fx, i + 1) return true end
      reaper.TrackFX_SetParam = function(tr, fx, p, v)
        ensure_fx_entry(tr, fx)
        tr.fx_params[fx][p + 1] = v
      end
      reaper.TrackFX_GetParam = function(tr, fx, p)
        ensure_fx_entry(tr, fx)
        return tr.fx_params[fx][p + 1] or 0
      end
      reaper.TrackFX_GetParamNormalized = function(tr, fx, p) ensure_fx_entry(tr, fx); return ((tr.fx_params[fx][p + 1] or 0.5) + 50) / 100 end
      reaper.TrackFX_SetParamNormalized = function(tr, fx, p, v)
        ensure_fx_entry(tr, fx)
        tr.fx_params[fx][p + 1] = v * 100 - 50
        return true
      end
      reaper.TrackFX_GetNumParams = function(tr, fx) local t = tr.fx_params[fx] or {0.5,0.5,0.5,0.5} return math.max(16, #t) end
      reaper.TrackFX_GetParamName = function(_, _, p) return true, "Param " .. p end
      reaper.TrackFX_FormatParamValue = function(_, _, _, v) return true, string.format("%.3f", v) end
      reaper.TrackFX_FormatParamValueNormalized = function(_, _, _, v) return true, string.format("%.3f", v * 100 - 50) end
      reaper.TrackFX_GetEnabled = function() return true end
      reaper.TrackFX_SetEnabled = function() return true end
      reaper.TrackFX_GetOffline = function() return false end
      reaper.TrackFX_SetPreset = function() return true end

      reaper.TrackFX_SetNamedConfigParm = function(tr, fx, key, val)
        ensure_fx_entry(tr, fx)
        if __test_b11_fail_cfg == true and key:find("plink.midi_msg2", 1, true) then return false end
        if key == "BANDTYPE4" or key == "BANDENABLED4" then
          tr.fx_cfg[fx] = tr.fx_cfg[fx] or {}
          tr.fx_cfg[fx][key] = val
          return true
        end
        tr.fx_cfg[fx][key] = val
        return true
      end
      reaper.TrackFX_GetNamedConfigParm = function(tr, fx, key)
        local cfg = tr.fx_cfg[fx] and tr.fx_cfg[fx][key]
        if cfg == nil then return false, "" end
        return true, tostring(cfg)
      end
      -- Snapshot also restores fx_cfg for rollback test:
      local orig_get_chunk = reaper.GetTrackStateChunk
      reaper.GetTrackStateChunk = function(tr)
        local ok, ch = orig_get_chunk(tr)
        if __chunk_snapshots[ch] then
          local cfgcopy = {}
          for fi, m in pairs(tr.fx_cfg) do local mm = {} for k, v in pairs(m) do mm[k] = v end cfgcopy[fi] = mm end
          __chunk_snapshots[ch].full_cfg = cfgcopy
        end
        return ok, ch
      end
      local orig_set_chunk = reaper.SetTrackStateChunk
      reaper.SetTrackStateChunk = function(tr, chunk, f)
        if __chunk_snapshots[chunk] and __chunk_snapshots[chunk].full_cfg then
          local copy = {}
          for fi, m in pairs(__chunk_snapshots[chunk].full_cfg) do local mm = {} for k, v in pairs(m) do mm[k] = v end copy[fi] = mm end
          tr.fx_cfg = copy
        end
        return orig_set_chunk(tr, chunk, f)
      end

      reaper.CountTrackEnvelopes = function() return 0 end
      reaper.CountAutomationItems = function() return 0 end
      reaper.GetEnvelopeName = function() return true, "Vol" end
      reaper.CountEnvelopePoints = function() return 0 end

      reaper.CountTempoTimeSigMarkers = function(p) return P(p).tempo_count or 0 end
      reaper.GetTempoTimeSigMarker = function(p, i)
        local pd = P(p)
        if (pd.tempo_count or 0) == 0 then return false end
        return true, 0, 1, 0, pd.bpm, pd.num, pd.den, false
      end
      reaper.SetTempoTimeSigMarker = function(p, _, _, _, _, bpm, n, d, _)
        local pd = P(p)
        if bpm then pd.bpm = bpm end
        if n then pd.num = n end
        if d then pd.den = d end
        pd.tempo_count = 1
        return true
      end
      reaper.TimeMap_GetTimeSigAtTime = function(p) local pd = P(p); return pd.num, pd.den, pd.bpm end
      reaper.SetCurrentBPM = function(p, bpm) P(p).bpm = bpm end
      reaper.GetSetProjectInfo = function(p, key, val, set)
        local pd = P(p)
        pd.info = pd.info or {}
        if set then pd.info[key] = val end
        return pd.info[key] or (key == "PROJECT_SRATE" and 48000 or 0)
      end

      reaper.GetPlayState = function() return 0 end
      reaper.GetProjectName = function(p) return P(p).name end
      reaper.EnumProjects = function(i)
        if i == -1 then return __test_b11_cur, "" end
        return nil, ""
      end
      reaper.SelectProjectInstance = function(p) __test_b11_cur = p end
      reaper.Main_OnCommand = function(cmd)
        if cmd == 41929 then
          __test_b11_seq = __test_b11_seq + 1
          local np = __test_b11_seq
          __test_b11_projs[np] = { tracks = {}, master = mk_track("MASTER"), bpm = 120, num = 4, den = 4, markers = {}, name = "Untitled-new" }
          __test_b11_cur = np
        end
      end
      reaper.Undo_BeginBlock2 = function() end
      reaper.Undo_EndBlock2 = function(_, label) __test_undo(label) end

      reaper.AddProjectMarker2 = function(p, isrgn, s, e, name)
        local pd = P(p)
        pd.markers[#pd.markers + 1] = { isrgn = isrgn, s = s, e = e, name = name }
        return #pd.markers
      end
      reaper.CountProjectMarkers = function(p) return #P(p).markers end
      reaper.DeleteProjectMarkerByIndex = function(p, idx) table.remove(P(p).markers, idx + 1) return true end
      reaper.EnumProjectMarkers3 = function(p, i)
        local m = P(p).markers[i + 1]
        if not m then return false end
        return true, m.isrgn, m.s, m.e, m.name, i + 1
      end

      local function mk_item_for(tr, pos, len, is_midi)
        local take = { is_midi = is_midi, notes = {}, ccs = {} }
        local it = { track = tr, pos = pos, len = len, take = take }
        tr.items[#tr.items + 1] = it
        return it
      end
      __test_b11_mk_item = mk_item_for
      reaper.CreateNewMIDIItemInProj = function(tr, pos, endp) return mk_item_for(tr, pos, endp - pos, true) end
      reaper.GetActiveTake = function(it) return it.take end
      reaper.TakeIsMIDI = function(tk) return tk.is_midi == true end
      reaper.GetMediaItemTrack = function(it) return it.track end
      reaper.GetMediaItemInfo_Value = function(it, k) if k == "D_POSITION" then return it.pos elseif k == "D_LENGTH" then return it.len end return 0 end
      reaper.SetMediaItemInfo_Value = function(it, k, v) if k == "D_POSITION" then it.pos = v elseif k == "D_LENGTH" then it.len = v end end
      reaper.UpdateItemInProject = function() end
      reaper.CountTrackMediaItems = function(tr) return #tr.items end
      reaper.GetTrackMediaItem = function(tr, i) return tr.items[i + 1] end
      reaper.DeleteTrackMediaItem = function(tr, it)
        for i, x in ipairs(tr.items) do if x == it then table.remove(tr.items, i) return true end end
        return false
      end
      reaper.CountMediaItems = function(p)
        local n = 0
        for _, tr in ipairs(P(p).tracks) do n = n + #tr.items end
        return n
      end
      reaper.GetMediaItem = function(p, idx)
        local all = {}
        for _, tr in ipairs(P(p).tracks) do for _, it in ipairs(tr.items) do all[#all + 1] = it end end
        return all[idx + 1]
      end

      reaper.MIDI_DisableSort = function() end
      reaper.MIDI_Sort = function(tk) table.sort(tk.notes, function(a, b) return a.s < b.s end) end
      reaper.MIDI_InsertNote = function(tk, _, _, s, e, ch, p, v)
        tk.notes[#tk.notes + 1] = { s = s, e = e, ch = ch, pitch = p, vel = v }
        return true
      end
      reaper.MIDI_CountEvts = function(tk) return 0, #tk.notes, #tk.ccs, 0 end
      reaper.MIDI_GetNote = function(tk, i)
        local n = tk.notes[i + 1]
        if not n then return false end
        return true, false, false, n.s, n.e, n.ch, n.pitch, n.vel
      end
      reaper.MIDI_SetNote = function(tk, i, _, _, s, e, ch, p, v)
        local n = tk.notes[i + 1]
        if not n then return false end
        n.s, n.e, n.ch, n.pitch, n.vel = s, e, ch, p, v
        return true
      end
      reaper.MIDI_GetPPQPosFromProjTime = function(_, t) return t * 960 end
      reaper.MIDI_GetProjTimeFromPPQPos = function(_, ppq) return ppq / 960 end
      reaper.TimeMap_timeToQN_abs = function(p, t) local pd = P(p); return t * (pd.bpm / 60.0) end
      reaper.TimeMap2_QNToTime = function(p, qn) local pd = P(p); return qn * (60.0 / pd.bpm) end
      reaper.GetCursorPosition = function() return 0 end
      reaper.GetSelectedTrack = function() return nil end

      reaper.GetNumMIDIInputs = function() return 2 end
      reaper.GetMIDIInputName = function(i) if i == 0 then return true, "USB Keyboard 1" end return true, "Virtual Port" end

      reaper.RecursiveCreateDirectory = function(d) return __test_mkdir_b11(d) end
      reaper.CreateTrackSend = function(src, dst)
        src.sends = src.sends or {}
        src.sends[#src.sends + 1] = { dst = dst, vol = 1 }
        return #src.sends - 1
      end
      reaper.SetTrackSendInfo_Value = function(tr, _, idx, _, val)
        if tr.sends and tr.sends[idx + 1] then tr.sends[idx + 1].vol = val end
        return true
      end
    "#).exec().unwrap();
    lua.globals()
        .set("root_b11_dir", root.to_string_lossy().replace('\\', "/"))
        .unwrap();
    lua
}

#[test]
fn lua_block11_mix_recipe_engine_links_and_song_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = block11_multi_lua(root);

    // fx.link_midi_cc: real apply + readback + dry-run + failure rollback.
    let link_dry = dry_run_lua(
        &lua,
        root,
        "fx.link_midi_cc",
        json!({"track_index": 0, "fx_index": 0, "param_index": 1, "controller": 74}),
        "MCP: fx_link_midi_cc",
    );
    assert_eq!(link_dry["ok"], true, "{link_dry}");
    let no_cfg_yet: bool = lua.load("local t = __test_b11_P(101).tracks[1]; return t.fx_cfg[0] == nil or t.fx_cfg[0]['plink.active'] == nil").eval().unwrap();
    assert!(no_cfg_yet);

    let link = call_lua(
        &lua,
        root,
        "fx.link_midi_cc",
        json!({"track_index": 0, "fx_index": 0, "param_index": 1, "controller": 74, "channel": 2, "scale": 0.5, "offset": -0.25}),
    );
    assert_eq!(link["ok"], true, "{link}");
    assert_eq!(link["data"]["verified"], true);
    assert_eq!(link["data"]["controller"], 74);

    lua.load("__test_b11_fail_cfg = true").exec().unwrap();
    let failed_link = call_lua(
        &lua,
        root,
        "fx.link_midi_cc",
        json!({"track_index": 0, "fx_index": 0, "param_index": 3, "controller": 10}),
    );
    assert_eq!(failed_link["ok"], false, "expected link failure injection");
    let after_cfg: i64 = lua.load("local m = {} for k,v in pairs(__test_b11_P(101).tracks[1].fx_cfg[3] or {}) do m[k]=v end local n=0 for _ in pairs(m) do n=n+1 end return n").eval().unwrap();
    assert_eq!(
        after_cfg, 0,
        "rollback failed to clear partially written param 3 config"
    );
    lua.load("__test_b11_fail_cfg = false").exec().unwrap();

    // midi.list_inputs
    let inputs = call_lua(&lua, root, "midi.list_inputs", json!({}));
    assert_eq!(inputs["ok"], true);
    assert_eq!(inputs["data"]["count"], 2);
    assert_eq!(inputs["data"]["virtual_keyboard"], 62);

    // mix.recipe capture -> diff matches -> param change -> diff mismatch -> rebuild dry-run and real.
    let recipe_path = root
        .join("mix_recipe_test.json")
        .to_string_lossy()
        .replace('\\', "/");
    let cap = call_lua(
        &lua,
        root,
        "mix.recipe",
        json!({"action": "capture", "path": recipe_path}),
    );
    assert_eq!(cap["ok"], true, "{cap}");
    assert!(std::path::Path::new(&recipe_path).exists());
    let recipe_json: Value =
        serde_json::from_str(&fs::read_to_string(&recipe_path).unwrap()).unwrap();
    assert_eq!(recipe_json["source_project"], "Original.rpp", "{recipe_json}");
    let sha = cap["data"]["sha256"].as_str().unwrap_or("");
    assert_eq!(sha.len(), 64);
    let cap_dup = call_lua(
        &lua,
        root,
        "mix.recipe",
        json!({"action": "capture", "path": recipe_path}),
    );
    assert_eq!(
        cap_dup["ok"], false,
        "capture must refuse overwriting existing file"
    );

    let d_same = call_lua(
        &lua,
        root,
        "mix.recipe",
        json!({"action": "diff", "path": recipe_path}),
    );
    assert_eq!(d_same["ok"], true, "{d_same}");
    assert_eq!(
        d_same["data"]["matches"], true,
        "fresh diff should match: {d_same}"
    );

    lua.load("__test_b11_P(101).tracks[1].fx_params[0][1] = 0.91")
        .exec()
        .unwrap();
    let d_param = call_lua(
        &lua,
        root,
        "mix.recipe",
        json!({"action": "diff", "path": recipe_path}),
    );
    assert_eq!(d_param["ok"], true, "{d_param}");
    assert_eq!(d_param["data"]["matches"], false);
    assert_eq!(d_param["data"]["settings_match"], false);

    let rb_dry = dry_run_lua(
        &lua,
        root,
        "mix.recipe",
        json!({"action": "rebuild", "path": recipe_path}),
        "MCP: mix_recipe",
    );
    assert_eq!(rb_dry["ok"], true, "{rb_dry}");
    assert_eq!(rb_dry["data"]["dry_run"], true);

    // Reset modified param back before rebuild comparison and check rebuild verified + source restored.
    let rb = call_lua(
        &lua,
        root,
        "mix.recipe",
        json!({"action": "rebuild", "path": recipe_path}),
    );
    assert_eq!(rb["ok"], true, "{rb}");
    assert_eq!(rb["data"]["source_restored"], true);
    assert_eq!(rb["data"]["media_items"], 0);
    assert!(lua.load("return __test_b11_cur").eval::<i64>().unwrap() == 101);
    // There should be a new project tab (202) with tracks; clean it in mock for tidiness.
    let new_tab_tracks: i64 = lua.load("for k, pd in pairs(__test_b11_projs) do if k ~= 101 then return #pd.tracks end end return -1").eval().unwrap();
    assert!(new_tab_tracks >= 1);

    // mix.engine: dry-run on master, real master with user FX preserved and idempotent clean, mix role matching, fix mode.
    let mtr_fx_before: i64 = lua
        .load("return #__test_b11_P(101).master.fx")
        .eval()
        .unwrap();
    let me_master_dry = dry_run_lua(
        &lua,
        root,
        "mix.engine",
        json!({"mode": "master", "style": "modern_pop"}),
        "MCP: mix_engine",
    );
    assert_eq!(me_master_dry["ok"], true, "{me_master_dry}");
    assert!(me_master_dry["data"]["master_fx_planned"].as_i64().unwrap() >= 3);
    let mtr_fx_after_dry: i64 = lua
        .load("return #__test_b11_P(101).master.fx")
        .eval()
        .unwrap();
    assert_eq!(mtr_fx_before, mtr_fx_after_dry);

    let me1 = call_lua(
        &lua,
        root,
        "mix.engine",
        json!({"mode": "master", "style": "modern_pop", "clean": true}),
    );
    assert_eq!(me1["ok"], true, "{me1}");
    let user_fx_kept: bool = lua.load("for _, fn in ipairs(__test_b11_P(101).master.fx) do if fn:find('User Fav', 1, true) then return true end end return false").eval().unwrap();
    assert!(
        user_fx_kept,
        "user master FX was removed by mix_engine clean"
    );
    let fx_after_1: i64 = lua
        .load("return #__test_b11_P(101).master.fx")
        .eval()
        .unwrap();
    let me2 = call_lua(
        &lua,
        root,
        "mix.engine",
        json!({"mode": "master", "style": "modern_pop", "clean": true}),
    );
    assert_eq!(me2["ok"], true, "{me2}");
    let fx_after_2: i64 = lua
        .load("return #__test_b11_P(101).master.fx")
        .eval()
        .unwrap();
    assert_eq!(
        fx_after_1, fx_after_2,
        "second mix_engine clean run should not stack duplicate MIX FX"
    );

    // Track named "Kick" and "Lead Vocal" so mix role matching finds them.
    lua.load(r#"
      local pd = __test_b11_P(101)
      local ktr = { name = "Kick", D_VOL = 1, D_PAN = 0, items = { {} }, fx = {}, fx_cfg = {}, fx_params = {} }
      local vtr = { name = "Lead Vocal", D_VOL = 1, D_PAN = 0, items = { {} }, fx = {}, fx_cfg = {}, fx_params = {} }
      pd.tracks[#pd.tracks + 1] = ktr
      pd.tracks[#pd.tracks + 1] = vtr
      __test_ktr, __test_vtr = ktr, vtr
    "#).exec().unwrap();
    let me_mix = call_lua(
        &lua,
        root,
        "mix.engine",
        json!({"mode": "mix", "style": "alt_rock", "clean": true}),
    );
    assert_eq!(me_mix["ok"], true, "{me_mix}");
    assert!(me_mix["data"]["tracks_processed"].as_i64().unwrap() >= 2);

    // compose.song_plan: check -> approve (exact Python-compatible SHA256) -> tamper reject -> re-approve -> draft with cleanup_tab.
    let sheet_json = json!({
        "title": "Тест Song 🎸",
        "tempo": 120,
        "meter": "4/4",
        "key": "E minor",
        "parts": {
            "drums": "monarch-drums", "guitar_l": "argent-l", "bass": "nolly-bass",
            "layers": {"pad_lead": "argent-r"}
        },
        "sections": [
            {
                "name": "intro", "bars": 2, "energy": 2, "feel": "mf", "chords": "Em | C",
                "drums": {"grid": 16, "lanes": {"kick": "x...x...x...x...", "snare": "....x.......x..."}},
                "riff": ["x...x...x...x..."],
                "layers": {"pad_lead": [{"time": 0, "duration": 1.5, "pitch": 64, "velocity": 90}]}
            },
            {
                "name": "chorus", "bars": 2, "energy": 4, "feel": "f", "chords": "C | G",
                "riff": ["X...X...X...X..."]
            }
        ]
    });
    let sheet_path = root.join("song_sheet.json");
    std::fs::write(&sheet_path, serde_json::to_vec_pretty(&sheet_json).unwrap()).unwrap();
    let sp_str = sheet_path.to_string_lossy().replace('\\', "/");

    let chk = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({"action": "check", "sheet": sp_str}),
    );
    assert_eq!(chk["ok"], true, "{chk}");
    assert_eq!(chk["data"]["ok"], true, "sheet check failed: {chk}");

    let show = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({"action": "show", "sheet": sp_str}),
    );
    assert_eq!(show["ok"], true);
    assert!(
        show["data"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("Тест Song")
    );

    // Draft before approval refused without opening any new tab.
    let proj_count_before = lua
        .load("local n=0 for _ in pairs(__test_b11_projs) do n=n+1 end return n")
        .eval::<i64>()
        .unwrap();
    let draft_unapproved = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({"action": "draft", "sheet": sp_str}),
    );
    assert_eq!(draft_unapproved["ok"], false);
    let proj_count_after = lua
        .load("local n=0 for _ in pairs(__test_b11_projs) do n=n+1 end return n")
        .eval::<i64>()
        .unwrap();
    assert_eq!(proj_count_before, proj_count_after);

    let appr = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({"action": "approve", "sheet": sp_str}),
    );
    assert_eq!(appr["ok"], true, "{appr}");
    assert_eq!(
        appr["data"]["hash"].as_str().unwrap_or(""),
        "c750212568c769c6701bd9e9e6c38c7099307c06a92b3ff238ef589640f75130",
        "Lua fingerprint must match Python hashlib sha256(json.dumps(body, sort_keys=True))"
    );

    // Tamper sheet tempo on disk -> fingerprint invalidates draft.
    let mut tampered: Value = serde_json::from_slice(&std::fs::read(&sheet_path).unwrap()).unwrap();
    tampered["tempo"] = json!(121);
    std::fs::write(&sheet_path, serde_json::to_vec_pretty(&tampered).unwrap()).unwrap();
    let draft_tampered = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({"action": "draft", "sheet": sp_str, "cleanup_tab": true}),
    );
    assert_eq!(draft_tampered["ok"], false, "tampered sheet must not draft");

    // Restore tempo to 120 (content hash matches approval again) and draft with cleanup_tab.
    tampered["tempo"] = json!(120);
    std::fs::write(&sheet_path, serde_json::to_vec_pretty(&tampered).unwrap()).unwrap();
    let draft = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({
            "action": "draft", "sheet": sp_str, "track_prefix": "DraftTest_", "cleanup_tab": true, "seed": 101
        }),
    );
    assert_eq!(draft["ok"], true, "{draft}");
    assert_eq!(draft["data"]["source_restored"], true);
    assert_eq!(draft["data"]["target_tab_cleaned"], true);
    assert_eq!(draft["data"]["target_tab_tracks_after"], 0);
    assert_eq!(draft["data"]["target_tab_items_after"], 0);
    assert!(
        draft["data"]["draft_total_notes"].as_i64().unwrap() >= 40,
        "draft produced notes: {draft}"
    );
    assert!(lua.load("return __test_b11_cur").eval::<i64>().unwrap() == 101);

    // Also real draft WITHOUT cleanup_tab leaves a populated new project tab and original untouched.
    let draft_keep = call_lua(
        &lua,
        root,
        "compose.song_plan",
        json!({
            "action": "draft", "sheet": sp_str, "track_prefix": "KeepDraft_", "seed": 77
        }),
    );
    assert_eq!(draft_keep["ok"], true, "{draft_keep}");
    assert!(draft_keep["data"]["draft_track_count"].as_i64().unwrap() >= 4);
    assert!(lua.load("return __test_b11_cur").eval::<i64>().unwrap() == 101);
}

#[test]
fn lua_api_catalog_list_and_call_work_natively() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __api_test_vol = 1.0
        __api_test_undo = 0
        __api_test_undo_label = ""
        reaper.CountTracks = function(proj) return 3 end
        reaper.GetTrack = function(proj, idx)
            if idx >= 0 and idx < 3 then return 1000 + idx end
            return nil
        end
        reaper.GetMasterTrack = function(proj) return 99 end
        reaper.GetMediaTrackInfo_Value = function(tr, key)
            if key == "D_VOL" then return __api_test_vol end
            if key == "IP_TRACKNUMBER" then return tr - 1000 + 1 end
            return 0
        end
        reaper.SetMediaTrackInfo_Value = function(tr, key, val)
            if key == "D_VOL" then __api_test_vol = val; return true end
            return false
        end
        reaper.Undo_OnStateChangeEx2 = function(proj, label, a, b)
            __api_test_undo = __api_test_undo + 1
            __api_test_undo_label = label
            return true
        end
        reaper.UpdateArrange = function() end
        "#,
    )
    .exec()
    .unwrap();

    let root = temp.path();
    let list = call_lua(&lua, root, "reaper.api_list", json!({"limit": 10}));
    assert_eq!(list["ok"], true, "{list}");
    let total = list["data"]["total"].as_i64().unwrap();
    assert!(total >= 500, "catalog total {total}");

    let one = call_lua(
        &lua,
        root,
        "reaper.api_list",
        json!({"method": "SetMediaTrackInfo_Value"}),
    );
    assert_eq!(one["data"]["matched"], 1);
    assert_eq!(one["data"]["methods"][0]["name"], "SetMediaTrackInfo_Value");

    let ct = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "CountTracks", "args": [0]}),
    );
    assert_eq!(ct["ok"], true, "{ct}");
    assert_eq!(ct["engine"], "lua");
    assert_eq!(ct["data"]["ret"], 3);
    assert_eq!(
        lua.globals().get::<i64>("__api_test_undo").unwrap(),
        0,
        "read-only call must not create undo"
    );

    let dry = dry_run_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "SetMediaTrackInfo_Value", "args": [0, "D_VOL", 0.75]}),
        "MCP: reaper_api_call",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["dry_run"], true);
    assert_eq!(lua.globals().get::<f64>("__api_test_vol").unwrap(), 1.0);
    assert_eq!(lua.globals().get::<i64>("__api_test_undo").unwrap(), 0);

    let real = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "SetMediaTrackInfo_Value", "args": [0, "D_VOL", 0.75]}),
    );
    assert_eq!(real["ok"], true, "{real}");
    assert_eq!(lua.globals().get::<f64>("__api_test_vol").unwrap(), 0.75);
    assert_eq!(lua.globals().get::<i64>("__api_test_undo").unwrap(), 1);
    assert_eq!(
        lua.globals()
            .get::<String>("__api_test_undo_label")
            .unwrap(),
        "MCP: reaper_api_call"
    );

    for bad in [
        json!({"method": "SetMediaTrackInfo_Value", "args": [999, "D_VOL", 0.2]}),
        json!({"method": "SetMediaTrackInfo_Value", "args": [0, "D_VOL", "nope"]}),
        json!({"method": "DoesNotExistMethod123", "args": []}),
        json!({"method": "CountTracks", "args": {}}),
    ] {
        let r = call_lua(&lua, root, "reaper.api_call", bad);
        assert_eq!(r["ok"], false, "should reject: {r}");
    }
    assert_eq!(lua.globals().get::<f64>("__api_test_vol").unwrap(), 0.75);
    assert_eq!(lua.globals().get::<i64>("__api_test_undo").unwrap(), 1);
}

fn config_test_lua(root: &Path) -> mlua::Result<Lua> {
    let lua = mock_lua(root)?;
    let ini_path = root.join("test_reaper.ini");
    fs::write(
        &ini_path,
        "[reaper]\nworkthreads=12\n[audioconfig]\nasio_srate=48000\nasio_driver_name=\"MockDrv\"\n",
    )
    .map_err(mlua::Error::external)?;
    let api = lua.globals().get::<mlua::Table>("reaper")?;
    let ini_str = ini_path.to_string_lossy().into_owned();
    api.set(
        "get_ini_file",
        lua.create_function(move |_, ()| Ok(ini_str.clone()))?,
    )?;
    lua.load(
        r#"
        __cfg_mem = {
          workthreads = "12", deftrackrecinput = "100", loopback_size = "2",
          audiocloseinactive = "0", promptendrec = "1", numrecent = "10", projtsdenom = "4"
        }
        __cfg_set_calls = 0
        __cfg_persists = {}
        __undo_calls = 0
        __audio_init_calls = 0
        reaper.get_config_var_string = function(k)
          local v = __cfg_mem[k]
          if v == nil then return false, "" end
          return true, v
        end
        reaper.set_config_var_string = function(k, v, p)
          __cfg_set_calls = __cfg_set_calls + 1
          __cfg_persists[#__cfg_persists + 1] = p
          __cfg_mem[k] = tostring(v)
          return 1
        end
        reaper.GetAudioDeviceInfo = function(attr)
          local m = { MODE = "ASIO", BSIZE = "256", SRATE = "48000", BPS = "32", IDENT_IN = "in0", IDENT_OUT = "out0" }
          local v = m[attr]
          if v == nil then return false, "" end
          return true, v
        end
        reaper.Audio_Init = function() __audio_init_calls = __audio_init_calls + 1 end
        reaper.Undo_OnStateChangeEx2 = function() __undo_calls = __undo_calls + 1 end
        reaper.Undo_OnStateChange2 = function() __undo_calls = __undo_calls + 1 end
        reaper.Undo_BeginBlock = function() __undo_calls = __undo_calls + 1 end
        reaper.Undo_EndBlock = function() __undo_calls = __undo_calls + 1 end
        "#,
    )
    .exec()?;
    lua.load(SCRIPT)
        .set_name("@stainless_reaper_mcp_bridge.lua")
        .exec()?;
    Ok(lua)
}

fn cfg_mem_val(lua: &Lua, key: &str) -> Option<String> {
    lua.globals()
        .get::<mlua::Table>("__cfg_mem")
        .ok()?
        .get::<Option<String>>(key)
        .ok()
        .flatten()
}

fn count_named_files(dir: &Path, pred: impl Fn(&str) -> bool) -> usize {
    fs::read_dir(dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                .filter(|e| pred(&e.file_name().to_string_lossy()))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn config_lua_read_and_dry_run_have_no_side_effects() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = config_test_lua(root).unwrap();

    let lk = call_lua(
        &lua,
        root,
        "config.list_keys",
        json!({"search": "workthreads"}),
    );
    assert_eq!(lk["ok"], true, "{lk}");
    assert!(lk["data"]["matched"].as_u64().unwrap() >= 1);
    assert_eq!(lk["data"]["keys"][0]["key"], "workthreads");
    assert_eq!(lk["data"]["keys"][0]["value"], "12");

    let g1 = call_lua(
        &lua,
        root,
        "config.get",
        json!({"keys": ["workthreads", "audio_device.info.sample_rate", "ini.audioconfig.asio_srate", "unknown_raw_k"]}),
    );
    assert_eq!(g1["ok"], true, "{g1}");
    let keys = g1["data"]["keys"].as_array().unwrap();
    assert_eq!(keys[0]["value"], "12");
    assert_eq!(keys[1]["value"], "48000");
    assert_eq!(keys[2]["value"], "48000");
    assert_eq!(keys[3]["known"], false);

    let g2 = call_lua(
        &lua,
        root,
        "config.get",
        json!({"keys": "[\"workthreads\"]"}),
    );
    assert_eq!(g2["ok"], true, "{g2}");
    assert_eq!(g2["data"]["count"], 1);

    let dry1 = call_lua_with_options(
        &lua,
        root,
        "config.set",
        json!({"key": "workthreads", "value": 24, "persist": 0}),
        true,
        Some("MCP: config_set"),
    );
    assert_eq!(dry1["ok"], true, "{dry1}");
    assert_eq!(dry1["data"]["dry_run"], true);
    assert_eq!(dry1["data"]["entries"][0]["old_value"], "12");
    assert_eq!(dry1["data"]["entries"][0]["new_value"], "24");
    assert_eq!(dry1["data"]["undo_supported"], false);

    let dry2 = call_lua_with_options(
        &lua,
        root,
        "config.set",
        json!({"key": "loopback_size", "value": 6, "persist": 0}),
        true,
        None,
    );
    assert_eq!(dry2["ok"], true, "{dry2}");
    assert_eq!(dry2["data"]["confirm_required"], true);

    assert_eq!(lua.globals().get::<i64>("__cfg_set_calls").unwrap(), 0);
    assert_eq!(lua.globals().get::<i64>("__undo_calls").unwrap(), 0);
    assert_eq!(cfg_mem_val(&lua, "workthreads").as_deref(), Some("12"));
    assert_eq!(cfg_mem_val(&lua, "loopback_size").as_deref(), Some("2"));
    assert_eq!(
        count_named_files(&root.join("backups/config"), |n| n.ends_with(".json")),
        0
    );
}

#[test]
fn config_lua_set_confirm_gates_and_restore_without_project_undo() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = config_test_lua(root).unwrap();

    let denied = call_lua(
        &lua,
        root,
        "config.set",
        json!({"key": "loopback_size", "value": 6, "persist": 0}),
    );
    assert_eq!(denied["ok"], false, "{denied}");
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("CONFIRM_REQUIRED:")
    );
    assert_eq!(cfg_mem_val(&lua, "loopback_size").as_deref(), Some("2"));
    assert_eq!(lua.globals().get::<i64>("__cfg_set_calls").unwrap(), 0);

    let s1 = call_lua(
        &lua,
        root,
        "config.set",
        json!({"key": "loopback_size", "value": 6, "persist": 0, "confirm": true}),
    );
    assert_eq!(s1["ok"], true, "{s1}");
    assert_eq!(s1["data"]["undo_supported"], false);
    assert_eq!(s1["data"]["restore_tool"], "config_restore");
    // loopback_size has requires_audio_reinit=true so applied_live must NOT be claimed true.
    assert_eq!(s1["data"]["applied_live"], false);
    assert_eq!(s1["data"]["results"][0]["readback"], "6");
    assert_eq!(s1["data"]["results"][0]["verified"], true);
    let bid1 = s1["data"]["backup_id"].as_str().unwrap().to_string();
    assert!(
        root.join("backups/config")
            .join(format!("{bid1}.json"))
            .exists()
    );

    let s2 = call_lua(
        &lua,
        root,
        "config.set",
        json!({"entries": [{"key": "workthreads", "value": 24, "persist": 0}]}),
    );
    assert_eq!(s2["ok"], true, "{s2}");
    assert_eq!(s2["data"]["applied_live"], true);
    let bid2 = s2["data"]["backup_id"].as_str().unwrap().to_string();
    assert_ne!(bid1, bid2);
    assert_eq!(
        count_named_files(&root.join("backups/config/ini"), |n| n.ends_with(".ini")),
        1,
        "one full ini backup per bridge session"
    );

    let g_changed = call_lua(&lua, root, "config.get", json!({"keys": ["workthreads"]}));
    assert_eq!(
        g_changed["data"]["keys"][0]["changed_since_last_snapshot"],
        true
    );

    let r1_guard = call_lua(&lua, root, "config.restore", json!({"backup_id": bid1}));
    assert_eq!(r1_guard["ok"], false, "{r1_guard}");
    assert!(
        r1_guard["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("CONFIRM_REQUIRED:")
    );
    assert_eq!(cfg_mem_val(&lua, "loopback_size").as_deref(), Some("6"));
    let r1 = call_lua(
        &lua,
        root,
        "config.restore",
        json!({"backup_id": bid1, "confirm": true}),
    );
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["data"]["undo_supported"], false);
    assert_eq!(r1["data"]["restored"], 1);
    assert_eq!(cfg_mem_val(&lua, "loopback_size").as_deref(), Some("2"));

    let r2 = call_lua_with_options(
        &lua,
        root,
        "config.restore",
        json!({"backup_id": bid2}),
        true,
        None,
    );
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["data"]["dry_run"], true);
    assert_eq!(r2["data"]["entries"][0]["restore_to"], "12");
    assert_eq!(cfg_mem_val(&lua, "workthreads").as_deref(), Some("24"));

    let r2_real = call_lua(&lua, root, "config.restore", json!({"backup_id": bid2}));
    assert_eq!(r2_real["ok"], true, "{r2_real}");
    assert_eq!(cfg_mem_val(&lua, "workthreads").as_deref(), Some("12"));

    let bks = call_lua(&lua, root, "config.backups", json!({"limit": 10}));
    assert_eq!(bks["ok"], true, "{bks}");
    assert!(bks["data"]["total_stored"].as_u64().unwrap() >= 4);
    let b_one = call_lua(&lua, root, "config.backups", json!({"backup_id": bid1}));
    assert_eq!(b_one["ok"], true, "{b_one}");
    assert_eq!(b_one["data"]["backup"]["backup_id"], json!(bid1));
    assert_eq!(lua.globals().get::<i64>("__undo_calls").unwrap(), 0);

    let bad_bid = call_lua(
        &lua,
        root,
        "config.restore",
        json!({"backup_id": "../../evil"}),
    );
    assert_eq!(bad_bid["ok"], false);
    assert!(
        bad_bid["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("BACKUP_NOT_FOUND:")
    );
}

#[test]
fn config_lua_validation_raw_readonly_enum_and_audio_init_guards() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = config_test_lua(root).unwrap();

    let cases = [
        (
            json!({"key": "audio_device.info.sample_rate", "value": 44100}),
            "KEY_READ_ONLY:",
        ),
        (
            json!({"key": "not_in_catalog_xyz", "value": "5"}),
            "INVALID_CONFIG_KEY:",
        ),
        (
            json!({"key": "workthreads", "value": 99999, "persist": 0}),
            "INVALID_PARAMETER:",
        ),
        (
            json!({"key": "projtsdenom", "value": 7, "persist": 0}),
            "INVALID_PARAMETER:",
        ),
        (
            json!({"key": "workthreads", "value": 20, "persist": 9}),
            "INVALID_PARAMETER:",
        ),
        (
            json!({"entries": [
                {"key": "workthreads", "value": 24},
                {"key": "workthreads", "value": 25}
            ]}),
            "INVALID_PARAMETER:",
        ),
        (
            json!({"key": "workthreads", "value": 24, "reinit_audio": true, "persist": 0}),
            "CONFIRM_REQUIRED:",
        ),
    ];
    for (args, prefix) in cases {
        let r = call_lua(&lua, root, "config.set", args);
        assert_eq!(r["ok"], false, "expected rejection: {r}");
        assert!(
            r["error"]["message"].as_str().unwrap().starts_with(prefix),
            "expected {prefix} in {r}"
        );
    }
    assert_eq!(lua.globals().get::<i64>("__cfg_set_calls").unwrap(), 0);
    assert_eq!(lua.globals().get::<i64>("__audio_init_calls").unwrap(), 0);

    let raw_ok = call_lua(
        &lua,
        root,
        "config.set",
        json!({"key": "custom_raw_cfg", "value": "hello", "allow_raw": true, "confirm": true, "persist": 3}),
    );
    assert_eq!(raw_ok["ok"], true, "{raw_ok}");
    assert_eq!(
        cfg_mem_val(&lua, "custom_raw_cfg").as_deref(),
        Some("hello")
    );

    let enum_ok = call_lua(
        &lua,
        root,
        "config.set",
        json!({"key": "projtsdenom", "value": 8, "persist": 0}),
    );
    assert_eq!(enum_ok["ok"], true, "{enum_ok}");
    assert_eq!(cfg_mem_val(&lua, "projtsdenom").as_deref(), Some("8"));

    let ai_ok = call_lua(
        &lua,
        root,
        "config.set",
        json!({"key": "workthreads", "value": 24, "reinit_audio": true, "confirm": true, "persist": 0}),
    );
    assert_eq!(ai_ok["ok"], true, "{ai_ok}");
    assert_eq!(lua.globals().get::<i64>("__audio_init_calls").unwrap(), 1);
    assert_eq!(lua.globals().get::<i64>("__undo_calls").unwrap(), 0);
}

#[test]
fn config_lua_snapshots_rotate_at_fifty() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = config_test_lua(root).unwrap();

    for i in 0..55 {
        let v = if i % 2 == 0 { 21 } else { 22 };
        let r = call_lua(
            &lua,
            root,
            "config.set",
            json!({"key": "workthreads", "value": v, "persist": 0}),
        );
        assert_eq!(r["ok"], true, "iteration {i}: {r}");
    }
    let dir = root.join("backups/config");
    let json_snaps = count_named_files(&dir, |n| n.starts_with("cfg-") && n.ends_with(".json"));
    assert_eq!(json_snaps, 50, "expected exactly 50 snapshot json files");
    let bk = call_lua(&lua, root, "config.backups", json!({"limit": 50}));
    assert_eq!(bk["ok"], true);
    assert_eq!(bk["data"]["total_stored"], 50);
    assert_eq!(bk["data"]["count"], 50);
    assert_eq!(lua.globals().get::<i64>("__undo_calls").unwrap(), 0);
}

#[tokio::test]
async fn midi_analyze_harmony_crosses_real_lua_bridge_end_to_end() {
    use stainless_reaper_mcp::analysis_tools::{MidiHarmonyParams, midi_analyze_harmony};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let done = Arc::new(AtomicBool::new(false));
    let done_thread = Arc::clone(&done);
    let bridge_root = root.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);

    let lua_thread = thread::spawn(move || -> Result<(), String> {
        let lua = start_lua(&bridge_root).map_err(|e| e.to_string())?;
        lua.load(
            r#"
            local item_notes = {
              [301] = {},
              [302] = {
                {sppq = 0, eppq = 2 * 960, mut = false, chan = 0, pitch = 61, vel = 100},
              },
            }
            local chords = {
              {0, {45, 52, 57, 60}},
              {4, {41, 48, 53, 57}},
              {8, {48, 55, 60, 64}},
              {12, {43, 50, 55, 59}},
            }
            for _, c in ipairs(chords) do
              local beat0 = c[1]
              for _, p in ipairs(c[2]) do
                item_notes[301][#item_notes[301] + 1] = {
                  sppq = beat0 * 960, eppq = (beat0 + 4) * 960,
                  mut = false, chan = 0, pitch = p, vel = 100,
                }
              end
            end
            local item_for_take = {[301] = 201, [302] = 202}
            local track_for_item = {[201] = 101, [202] = 102}

            reaper.Master_GetTempo = function() return 120.0 end
            reaper.CountTracks = function() return 2 end
            reaper.GetTrack = function(_, i) if i == 0 then return 101 elseif i == 1 then return 102 end return nil end
            reaper.CountMediaItems = function() return 2 end
            reaper.GetMediaItem = function(_, idx) if idx == 0 then return 201 elseif idx == 1 then return 202 end return nil end
            reaper.CountTrackMediaItems = function(tr) return (tr == 101 or tr == 102) and 1 or 0 end
            reaper.GetTrackMediaItem = function(tr, i)
              if i ~= 0 then return nil end
              if tr == 101 then return 201 elseif tr == 102 then return 202 end
              return nil
            end
            reaper.GetMediaItemTrack = function(it) return track_for_item[it] end
            reaper.GetMediaTrackInfo_Value = function(tr, k)
              if k == "IP_TRACKNUMBER" then return tr == 101 and 1 or 2 end
              return 0
            end
            reaper.GetActiveTake = function(it) return it == 201 and 301 or 302 end
            reaper.GetTakeName = function(tk) return tk == 301 and "chords" or "melody" end
            reaper.TakeIsMIDI = function() return true end
            reaper.GetMediaItemTakeInfo_Value = function(_, k) if k == "D_PLAYRATE" then return 1.0 end return 0 end
            reaper.GetMediaItemInfo_Value = function(it, k)
              if k == "D_POSITION" then return 0.0 end
              if k == "D_LENGTH" then return it == 201 and 8.0 or 1.0 end
              if k == "D_VOL" then return 1.0 end
              return 0
            end
            reaper.IsMediaItemSelected = function() return false end
            reaper.MIDI_CountEvts = function(tk) return 0, #item_notes[tk], 0, 0 end
            reaper.MIDI_GetNote = function(tk, i)
              local n = item_notes[tk][i + 1]
              if not n then return false end
              return true, false, n.mut, n.sppq, n.eppq, n.chan, n.pitch, n.vel
            end
            reaper.MIDI_GetProjTimeFromPPQPos = function(_, ppq) return ppq / 1920.0 end
            reaper.TimeMap_timeToQN_abs = function(_, t) return t * 2.0 end
            reaper.TimeMap2_timeToBeats = function(_, t) return t * 2.0, math.floor(t * 2.0 / 4.0) end
            reaper.TimeMap_GetTimeSigAtTime = function() return 4, 4, 120.0 end
            reaper.CountTempoTimeSigMarkers = function() return 0 end
            "#,
        )
        .exec()
        .map_err(|e| e.to_string())?;
        ready_tx.send(()).map_err(|e| e.to_string())?;

        let deadline = Instant::now() + Duration::from_secs(20);
        while !done_thread.load(Ordering::Relaxed) {
            if Instant::now() >= deadline {
                return Err("Bridge loop timed out waiting for requests to finish".into());
            }
            let has_request = fs::read_dir(bridge_root.join("inbox"))
                .map_err(|e| e.to_string())?
                .filter_map(|entry| entry.ok())
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "json"));
            if has_request {
                tick(&lua).map_err(|e| e.to_string())?;
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(())
    });

    ready_rx.recv().unwrap();
    let client = BridgeClient::with_root(root);

    let single = midi_analyze_harmony(
        &client,
        MidiHarmonyParams {
            item_index: Some(0),
            track_index: None,
            track: None,
            track_indices: None,
            start_beat: None,
            end_beat: None,
            root: Some(json!("A")),
            mode: Some("minor".into()),
            slice_beats: None,
            max_issues: None,
            max_chords: None,
        },
    )
    .await
    .expect("single item harmony analysis should succeed");
    assert_eq!(single["items_read"], 1);
    assert_eq!(single["scope"]["multi_track"], false);
    assert_eq!(single["scope"]["voice_leading_checked"], true);
    assert_eq!(single["progression"]["romans"], "i - VI - III - VII");
    let chords = single["chords"].as_array().unwrap();
    assert_eq!(chords.len(), 4, "{single}");
    assert_eq!(chords[0]["chord"], "Am");
    assert_eq!(chords[0]["start_seconds"], 0.0);
    assert_eq!(chords[0]["end_seconds"], 2.0);
    assert_eq!(chords[0]["bar"], 1);
    assert_eq!(chords[1]["chord"], "F");
    assert_eq!(chords[1]["bar"], 2);

    let multi = midi_analyze_harmony(
        &client,
        MidiHarmonyParams {
            item_index: None,
            track_index: None,
            track: None,
            track_indices: Some(vec![0, 1]),
            start_beat: None,
            end_beat: None,
            root: Some(json!(9)),
            mode: Some("minor".into()),
            slice_beats: None,
            max_issues: None,
            max_chords: None,
        },
    )
    .await
    .expect("multi-track harmony analysis should succeed");
    assert_eq!(multi["items_read"], 2);
    assert_eq!(multi["scope"]["multi_track"], true);
    assert_eq!(multi["scope"]["voice_leading_checked"], false);
    assert!(
        multi["issue_counts"]["cross_track_semitone_clash"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "{multi}"
    );

    let bad = midi_analyze_harmony(
        &client,
        MidiHarmonyParams {
            item_index: Some(0),
            track_index: Some(0),
            track: None,
            track_indices: None,
            start_beat: None,
            end_beat: None,
            root: None,
            mode: None,
            slice_beats: None,
            max_issues: None,
            max_chords: None,
        },
    )
    .await;
    assert!(bad.is_err());

    done.store(true, Ordering::Relaxed);
    lua_thread.join().unwrap().unwrap();
}

fn write_test_wav16(path: &std::path::Path, sr: u32, l: &[f32], r: &[f32]) {
    let n = l.len().min(r.len());
    let data_bytes = n * 4;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for i in 0..n {
        out.extend_from_slice(&((l[i].clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        out.extend_from_slice(&((r[i].clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    fs::write(path, out).unwrap();
}

#[tokio::test]
async fn mastering_measurement_tools_work_on_wav_files_and_reference() {
    use stainless_reaper_mcp::analysis_tools::{
        MasteringApplyParams, MasteringSourceParams, MeasureDynamicsParams,
        MeasureSpectrumBandsParams, MeasureStereoWidthParams, mastering_apply, measure_dynamics,
        measure_spectrum_bands, measure_stereo_width,
    };

    let temp = tempfile::tempdir().unwrap();
    let sr = 48000u32;
    let n = (6.0 * sr as f64) as usize;
    let l: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f64 / sr as f64;
            let env = 0.15 + 0.85 * (-14.0 * (t % 0.5)).exp();
            (env * (0.55 * (2.0 * std::f64::consts::PI * 80.0 * t).sin()
                + 0.18 * (2.0 * std::f64::consts::PI * 3000.0 * t).sin())) as f32
        })
        .collect();
    let r: Vec<f32> = (0..n)
        .map(|i| {
            let t = i as f64 / sr as f64;
            let env = 0.15 + 0.85 * (-14.0 * (t % 0.5)).exp();
            (env * (0.55 * (2.0 * std::f64::consts::PI * 80.0 * t).sin()
                + 0.12 * (2.0 * std::f64::consts::PI * 3000.0 * t).sin())) as f32
        })
        .collect();
    let mix_path = temp.path().join("master_mix.wav");
    let ref_path = temp.path().join("reference_quieter.wav");
    write_test_wav16(&mix_path, sr, &l, &r);
    let rl: Vec<f32> = l.iter().map(|v| v * 0.5).collect();
    let rr: Vec<f32> = r.iter().map(|v| v * 0.5).collect();
    write_test_wav16(&ref_path, sr, &rl, &rr);

    let client = BridgeClient::default();
    let src = |path: Option<String>| MasteringSourceParams {
        path,
        track_index: None,
        track: None,
        item_index: None,
        start_time: None,
        end_time: None,
        exclude_track_indices: None,
    };

    let dyn_out = measure_dynamics(
        &client,
        MeasureDynamicsParams {
            source: src(Some(mix_path.to_string_lossy().into_owned())),
            timeline_seconds: Some(1.5),
        },
    )
    .await
    .expect("measure_dynamics on WAV path");
    assert_eq!(dyn_out["source"], "file");
    assert!(dyn_out["integrated_lufs"].as_f64().unwrap() > -30.0);
    assert!(dyn_out["plr_db"].as_f64().unwrap() > 5.0);
    assert!(dyn_out["timeline"]["lufs"].as_array().unwrap().len() >= 3);

    let st_out = measure_stereo_width(
        &client,
        MeasureStereoWidthParams {
            source: src(Some(mix_path.to_string_lossy().into_owned())),
            preset: None,
            bands: None,
            crossover_hz: Some(vec![100.0, 1000.0]),
            timeline_seconds: Some(2.0),
        },
    )
    .await
    .expect("measure_stereo_width on WAV path");
    assert_eq!(st_out["is_mono"], false);
    assert_eq!(st_out["bands"].as_array().unwrap().len(), 3);
    assert!(st_out["side_to_mid_db"].as_f64().is_some());

    let sp_out = measure_spectrum_bands(
        &client,
        MeasureSpectrumBandsParams {
            source: src(Some(mix_path.to_string_lossy().into_owned())),
            preset: Some("multiband_4".into()),
            bands: None,
            crossover_hz: None,
            target_tilt_db_per_oct: Some(0.0),
            reference_path: Some(ref_path.to_string_lossy().into_owned()),
            reference_start_time: None,
            reference_end_time: None,
            include_stereo: Some(true),
            timeline_seconds: Some(2.0),
        },
    )
    .await
    .expect("measure_spectrum_bands on WAV path");
    let bands = sp_out["bands"].as_array().unwrap();
    assert_eq!(bands.len(), 4);
    let share_sum: f64 = bands.iter().map(|b| b["share_pct"].as_f64().unwrap()).sum();
    assert!((share_sum - 100.0).abs() < 0.5);
    for b in bands {
        assert!(b["crest_db"].as_f64().is_some());
        assert!(b["dyn_range_p90_p10_db"].as_f64().is_some());
        assert!(b["reference_delta_db"].as_f64().is_some());
    }
    let lufs_delta = sp_out["reference"]["lufs_delta_db_input_minus_ref"]
        .as_f64()
        .unwrap();
    assert!(
        (lufs_delta - 6.0).abs() < 0.6,
        "2x amplitude should give ~+6 LU delta, got {lufs_delta}"
    );

    let both_sources = measure_dynamics(
        &client,
        MeasureDynamicsParams {
            source: MasteringSourceParams {
                path: Some(mix_path.to_string_lossy().into_owned()),
                track_index: Some(0),
                track: None,
                item_index: None,
                start_time: None,
                end_time: None,
                exclude_track_indices: None,
            },
            timeline_seconds: None,
        },
    )
    .await;
    assert!(both_sources.is_err());

    let bad_preset = mastering_apply(
        &client,
        MasteringApplyParams {
            track_index: None,
            track: None,
            start_time: None,
            end_time: None,
            exclude_track_indices: None,
            target_preset: Some("unknown_target".into()),
            target_lufs: None,
            ceiling_dbtp: None,
            target_tilt_db_per_oct: None,
            hp_freq: None,
            glue_comp: None,
            compressor: None,
            stereo_width: None,
            limiter_enabled: None,
            eq_bands: None,
            limiter_input_db: None,
            max_boost_db: None,
            max_lra_drop_lu: None,
            verify: None,
            max_iterations: None,
            tolerance_lu: None,
            clean: None,
            dry_run: None,
        },
    )
    .await;
    assert!(bad_preset.is_err());
}

#[test]
fn mastering_planned_chain_applies_and_replaces_via_real_lua_fx_setup_chain() {
    use stainless_reaper_mcp::mastering_dsp::{MasteringTune, plan_mastering_chain};

    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local store = {}
        _G.__master_fx_store = store
        local function bucket(tr)
          if not store[tr] then store[tr] = {} end
          return store[tr]
        end
        local function make_fx(name)
          local nparams = 16
          local names = {}
          if name:find("ReaEQ") then
            nparams = 15
            names = { "Band 1 Freq", "Band 1 Gain", "Band 1 BW" }
          elseif name:find("ReaComp") then
            names = { "Threshold", "Ratio", "Attack", "Release" }
          elseif name:find("Stereo Enhancer") then
            nparams = 2
            names = { "Width", "Mode" }
          else
            names = { "Ceiling", "Limit", "Mix", "Input gain" }
          end
          for i = 0, 15 do names[i] = names[i] or ("Param " .. i) end
          local vals, norms = {}, {}
          for i = 0, nparams - 1 do vals[i] = 0.0; norms[i] = 0.5 end
          return { name = name, nparams = nparams, names = names, vals = vals, norms = norms,
                   enabled = true, nc = {} }
        end

        reaper.GetMasterTrack = function() return 999 end
        reaper.UpdateArrange = function() end
        reaper.TrackFX_GetCount = function(tr) return #bucket(tr) end
        reaper.TrackFX_GetNumParams = function(tr, fx) return bucket(tr)[fx + 1].nparams end
        reaper.TrackFX_GetFXName = function(tr, fx) local f = bucket(tr)[fx + 1] return true, (f.renamed or f.name) end
        reaper.TrackFX_GetParamName = function(tr, fx, p) local f = bucket(tr)[fx + 1] return true, (f.names[p] or ("P" .. p)) end
        reaper.TrackFX_GetParam = function(tr, fx, p) return bucket(tr)[fx + 1].vals[p] or 0.0 end
        reaper.TrackFX_GetParamNormalized = function(tr, fx, p) return bucket(tr)[fx + 1].norms[p] or 0.5 end
        reaper.TrackFX_SetParam = function(tr, fx, p, v)
          local f = bucket(tr)[fx + 1]
          f.vals[p] = v
          f.norms[p] = math.max(0, math.min(1, (v + 100.0) / 1100.0))
          return true
        end
        reaper.TrackFX_SetParamNormalized = function(tr, fx, p, v)
          local f = bucket(tr)[fx + 1]
          f.norms[p] = v
          f.vals[p] = v * 1100.0 - 100.0
          return true
        end
        reaper.TrackFX_FormatParamValue = function(_, _, _, v) return true, string.format("%.4f", v) end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, v) return true, string.format("%.3f dB", v * 1100.0 - 100.0) end
        reaper.TrackFX_GetEnabled = function(tr, fx) return bucket(tr)[fx + 1].enabled end
        reaper.TrackFX_SetEnabled = function(tr, fx, en) bucket(tr)[fx + 1].enabled = en == true return true end
        reaper.TrackFX_SetNamedConfigParm = function(tr, fx, k, v)
          local f = bucket(tr)[fx + 1]
          if k == "renamed_name" then f.renamed = tostring(v) else f.nc[k] = tostring(v) end
          return true
        end
        reaper.TrackFX_GetNamedConfigParm = function(tr, fx, k)
          local v = bucket(tr)[fx + 1].nc[k]
          if v == nil then return false, "" end
          return true, v
        end
        reaper.TrackFX_AddByName = function(tr, name, _, instantiate)
          local list = bucket(tr)
          local f = make_fx(name)
          if instantiate == 0 then
            for i, ex in ipairs(list) do if ex.name == name then return i - 1 end end
            return -1
          end
          local pos = (instantiate and instantiate <= -1000) and (-1000 - instantiate) or (#list + 1)
          table.insert(list, math.max(1, math.min(#list + 1, pos)), f)
          return pos - 1
        end
        reaper.TrackFX_Delete = function(tr, fx)
          local list = bucket(tr)
          if not list[fx + 1] then return false end
          table.remove(list, fx + 1)
          return true
        end
        reaper.TrackFX_GetPreset = function() return "", 0 end
        reaper.TrackFX_GetPresetByIndex = function() return false end
        reaper.TrackFX_SetPreset = function() return true end

        local ul = bucket(999)
        local user = make_fx("UserComp")
        table.insert(ul, user)
        _G.__fx_names_for_master = function()
          local out = {}
          for i, f in ipairs(bucket(999)) do out[#out + 1] = (f.renamed or f.name) end
          return table.concat(out, ",")
        end
        _G.__fx_gain_val = function(fx, p)
          return bucket(999)[fx + 1].vals[p]
        end
        "#,
    )
    .exec()
    .unwrap();

    let measured = stainless_reaper_mcp::mastering_dsp::MeasuredSummary {
        integrated_lufs: -18.0,
        true_peak_dbtp: -0.5,
        short_term_max_lufs: -14.0,
        lra: 7.0,
        dc_offset_percent_fs: 0.0,
        bands: vec![stainless_reaper_mcp::mastering_dsp::MeasuredBandBrief {
            name: "low_mid".into(),
            lo_hz: 120.0,
            hi_hz: 350.0,
            tilt_delta_db: 4.0,
        }],
        resonances: vec![(3200.0, 7.5, 4.0)],
    };
    let tune = MasteringTune {
        glue_comp: Some(true),
        stereo_width: Some(1.15),
        limiter_input_db: Some(3.5),
        ..Default::default()
    };
    let plan = plan_mastering_chain(&tune, Some(&measured)).unwrap();
    assert!(plan.fx_chain.len() >= 4);

    let r1 = call_lua(
        &lua,
        temp.path(),
        "fx.setup_chain",
        json!({
            "preset": "mastering",
            "track_index": -1,
            "clean": true,
            "true_peak_db": -1.0,
            "fx_chain": plan.fx_chain.clone(),
        }),
    );
    assert_eq!(r1["ok"], true, "first fx.setup_chain failed: {r1}");
    let fx_indices = r1["data"]["fx_indices"].as_array().unwrap();
    assert_eq!(fx_indices.len(), plan.fx_chain.len());
    let fx_added = r1["data"]["fx_added"].as_array().unwrap();
    for (ei, fa) in fx_added.iter().enumerate() {
        let ps = fa["params_set"].as_array().unwrap();
        assert!(!ps.is_empty(), "entry {ei} applied no params: {fa}");
        for item in ps {
            assert!(
                item.get("error").is_none(),
                "entry {ei} param error: {item}"
            );
        }
    }

    let names_fn: mlua::Function = lua
        .globals()
        .get::<mlua::Function>("__fx_names_for_master")
        .unwrap();
    let names1: String = names_fn.call(()).unwrap();
    assert!(names1.contains("UserComp"), "user plugin missing: {names1}");
    assert!(
        names1.contains("[MIX] ReaEQ"),
        "MIX tag missing on EQ: {names1}"
    );
    assert!(names1.contains("ReaLimit"), "limiter missing: {names1}");

    let count_first = fx_indices.len();
    let r2 = call_lua(
        &lua,
        temp.path(),
        "fx.setup_chain",
        json!({
            "preset": "mastering",
            "track_index": -1,
            "clean": true,
            "true_peak_db": -1.0,
            "fx_chain": plan.fx_chain.clone(),
        }),
    );
    assert_eq!(r2["ok"], true, "second fx.setup_chain failed: {r2}");
    let names2: String = names_fn.call(()).unwrap();
    let mix_tags = names2.matches("[MIX] ").count();
    assert_eq!(
        mix_tags, count_first,
        "clean=true must replace old [MIX] FX instead of stacking: {names2}"
    );
    assert!(names2.contains("UserComp"));

    let lfx2: i64 = r2["data"]["fx_indices"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_i64()
        .unwrap();
    let set_res = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({
            "track_index": -1,
            "fx_index": lfx2,
            "param": 3,
            "formatted_value": "2.50 dB",
        }),
    );
    assert_eq!(
        set_res["ok"], true,
        "fx.set_param formatted_value failed: {set_res}"
    );
    let gain_fn: mlua::Function = lua
        .globals()
        .get::<mlua::Function>("__fx_gain_val")
        .unwrap();
    let raw_after: f64 = gain_fn.call((lfx2, 3)).unwrap();
    assert!(
        (raw_after - 2.5).abs() < 0.15,
        "expected limiter gain ~2.5 dB, got {raw_after}"
    );
}

#[test]
fn lua_stamped_heartbeat_reports_build_identity_and_stop_flag_exits_loop_cleanly() {
    use stainless_reaper_mcp::bridge_identity::{expected_lua_sha256_prefix, stamped_lua_bridge};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = mock_lua(root).unwrap();
    lua.load(stamped_lua_bridge())
        .set_name("@stainless_reaper_mcp_bridge_stamped.lua")
        .exec()
        .unwrap();

    let hb = read_json(&root.join("heartbeat.json"));
    assert_eq!(hb["bridge_version"], "0.1.0");
    assert_eq!(hb["build_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        hb["script_sha256_prefix"],
        serde_json::json!(expected_lua_sha256_prefix()),
        "running bridge must report stamped script hash in heartbeat"
    );

    // Cooperative stop.flag handshake: bridge consumes flag, removes lock and does NOT reschedule defer.
    let deferred: Function = lua.globals().get("__unified_test_deferred").unwrap();
    lua.globals()
        .set("__unified_test_deferred", mlua::Value::Nil)
        .unwrap();
    fs::write(root.join("stop.flag"), b"stop\n").unwrap();
    deferred.call::<()>(()).unwrap();

    assert!(
        !root.join("stop.flag").exists(),
        "bridge removed stop.flag on exit"
    );
    assert!(
        !root.join("bridge.lock").exists(),
        "bridge removed lock on exit"
    );
    assert!(
        lua.globals()
            .get::<mlua::Value>("__unified_test_deferred")
            .unwrap()
            .is_nil(),
        "stopped bridge loop must not schedule another defer tick"
    );
}

#[test]
fn lua_stop_flag_owner_scoped_and_non_owner_never_consumes_it() {
    use stainless_reaper_mcp::bridge_identity::stamped_lua_bridge;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = mock_lua(root).unwrap();
    // A stop.flag already on disk must NOT be deleted by bridge script startup.
    fs::write(root.join("stop.flag"), b"stop:old-gone-owner:preexisting\n").unwrap();
    lua.load(stamped_lua_bridge())
        .set_name("@stainless_reaper_mcp_bridge_stamped.lua")
        .exec()
        .unwrap();
    assert!(
        root.join("stop.flag").exists(),
        "bridge startup must not disarm an existing stop.flag"
    );

    // A leftover stop.flag targeted at a different owner must NOT be consumed by this live lock owner.
    fs::write(root.join("stop.flag"), b"stop:some-other-owner:123\n").unwrap();
    lua.load("for i = 1, 20 do reaper.time_precise() end").exec().unwrap();
    let deferred: Function = lua.globals().get("__unified_test_deferred").unwrap();
    lua.globals().set("__unified_test_deferred", mlua::Value::Nil).unwrap();
    deferred.call::<()>(()).unwrap();
    assert!(
        root.join("stop.flag").exists(),
        "bridge must not consume another owner's stop.flag"
    );
    assert!(
        !lua.globals().get::<mlua::Value>("__unified_test_deferred").unwrap().is_nil(),
        "lock owner must keep running when stop.flag targets another owner"
    );

    // Our own owner-scoped token stops this loop and cleans lock + flag.
    let lock_raw = fs::read_to_string(root.join("bridge.lock")).unwrap();
    let lock_v: Value = serde_json::from_str(&lock_raw).unwrap();
    let our_owner = lock_v["owner"].as_str().unwrap().to_string();
    fs::write(root.join("stop.flag"), format!("stop:{our_owner}:uuid-1\n")).unwrap();
    lua.load("for i = 1, 20 do reaper.time_precise() end").exec().unwrap();
    let deferred: Function = lua.globals().get("__unified_test_deferred").unwrap();
    lua.globals().set("__unified_test_deferred", mlua::Value::Nil).unwrap();
    deferred.call::<()>(()).unwrap();
    assert!(!root.join("stop.flag").exists(), "own stop.flag consumed on exit");
    assert!(!root.join("bridge.lock").exists(), "own bridge.lock removed on exit");
    assert!(lua.globals().get::<mlua::Value>("__unified_test_deferred").unwrap().is_nil());
}

#[test]
fn lua_stale_foreign_lock_reclaimed_without_consuming_foreign_stop_flag() {
    use stainless_reaper_mcp::bridge_identity::stamped_lua_bridge;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = mock_lua(root).unwrap();
    lua.load(stamped_lua_bridge())
        .set_name("@stainless_reaper_mcp_bridge_stamped.lua")
        .exec()
        .unwrap();

    // Stale foreign lock (age way past grace) must be reclaimed by this live bridge rather than killing its loop.
    fs::write(
        root.join("bridge.lock"),
        b"{\"owner\":\"other-gone-owner\",\"alive_at_unix_ms\":1}\n",
    )
    .unwrap();
    fs::write(root.join("stop.flag"), b"stop:third-owner:777\n").unwrap();
    lua.load("for i = 1, 20 do reaper.time_precise() end")
        .exec()
        .unwrap();
    let deferred: Function = lua.globals().get("__unified_test_deferred").unwrap();
    lua.globals()
        .set("__unified_test_deferred", mlua::Value::Nil)
        .unwrap();
    deferred.call::<()>(()).unwrap();
    assert!(
        root.join("stop.flag").exists(),
        "stop.flag for third owner must never be consumed"
    );
    assert!(
        root.join("bridge.lock").exists(),
        "bridge.lock exists after reclaim"
    );
    let held: Value =
        serde_json::from_str(&fs::read_to_string(root.join("bridge.lock")).unwrap()).unwrap();
    assert_ne!(
        held["owner"],
        json!("other-gone-owner"),
        "stale foreign lock replaced by live owner"
    );
    assert!(
        lua.globals()
            .get::<mlua::Value>("__unified_test_deferred")
            .unwrap()
            .is_function(),
        "bridge loop must survive"
    );
}

#[test]
fn lua_fixed_lanes_official_api_fields_and_master_peak() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = start_lua(root).unwrap();

    lua.load(
        r#"
        reaper.CountTracks = function() return 2 end
        reaper.GetMasterTrack = function() return 102 end
        reaper.Track_GetPeakInfo = function(_, ch) if ch == 0 then return 0.5 else return 0.25 end end
        reaper.GetTrack = function(_, index)
          if index == 0 then return 101 elseif index == 1 then return 103 else return nil end
        end
        reaper.CountMediaItems = function() return 2 end
        reaper.GetMediaItem = function(_, i) return i == 0 and 201 or (i == 1 and 202 or nil) end
        reaper.CountTrackMediaItems = function(t) return t == 101 and 2 or 0 end
        reaper.GetTrackMediaItem = function(t, i)
          if t == 101 and i == 0 then return 201 elseif t == 101 and i == 1 then return 202 end
          return nil
        end
        reaper.GetActiveTake = function() return nil end
        reaper.IsMediaItemSelected = function() return false end
        reaper.GetMediaItemTrack = function(it) return it == 202 and 101 or 101 end
        local orig_mii = reaper.GetMediaItemInfo_Value
        reaper.GetMediaItemInfo_Value = function(item, key)
          if key == "D_POSITION" then return item == 201 and 1.0 or 6.0 end
          if key == "D_LENGTH" then return 2.0 end
          if key == "B_MUTE" then return 0 end
          if key == "I_FIXEDLANE" then return item == 201 and 3 or 0 end
          if key == "C_LANEPLAYS" then return item == 201 and 1 or 0 end
          if orig_mii then return orig_mii(item, key) end
          return 0
        end
        local orig_tiv = reaper.GetMediaTrackInfo_Value
        reaper.GetMediaTrackInfo_Value = function(track, key)
          if key == "I_FREEMODE" then return track == 101 and 2 or 0 end
          if key == "I_NUMFIXEDLANES" then return 4 end
          if key == "C_ALLLANESPLAY" then return 2 end
          if key == "IP_TRACKNUMBER" then return track == 101 and 1 or 2 end
          local cp = key:match("^C_LANEPLAYS:(%d+)$")
          if cp then return tonumber(cp) == 3 and 1 or 0 end
          if orig_tiv then return orig_tiv(track, key) end
          return 0
        end
        reaper.GetTrackStateChunk = function(track)
          return true, "TRACK 0\nITEMLANES 4\nLANESOLO 8\n"
        end
        "#,
    )
    .exec()
    .unwrap();

    // Item lane_index comes from official I_FIXEDLANE (0-based) on I_FREEMODE=2 track.
    let info = call_lua(&lua, root, "item.get_info", json!({"item_index": 0}));
    assert_eq!(info["ok"], true, "{info}");
    assert_eq!(info["data"]["lane_index"], 3, "{info}");
    assert_eq!(info["data"]["lane_plays"], 1, "{info}");

    // item.get_all items carry lane_index from builders (no extra item.get_lane_info round trip).
    let all = call_lua(&lua, root, "item.get_all", json!({"track_index": 0}));
    assert_eq!(all["ok"], true, "{all}");
    assert_eq!(all["data"]["items"][0]["lane_index"], 3);
    assert_eq!(all["data"]["items"][1]["lane_index"], 0);

    // Non-fixed-lane track items have lane_index = null.
    lua.load("reaper.GetMediaItem = function(_, i) return 203 end; reaper.GetMediaItemTrack = function() return 103 end")
        .exec()
        .unwrap();
    let non_free = call_lua(&lua, root, "item.get_info", json!({"item_index": 0}));
    assert!(non_free["data"]["lane_index"].is_null(), "{non_free}");
    lua.load("reaper.GetMediaItem = function(_, i) return i == 0 and 201 or (i == 1 and 202 or nil) end; reaper.GetMediaItemTrack = function(it) return it == 201 and 101 or 101 end")
        .exec()
        .unwrap();

    // track.get_info fixed_lanes summary from official C_ALLLANESPLAY / C_LANEPLAYS:N + LANESOLO metadata.
    let ti = call_lua(&lua, root, "track.get_info", json!({"track_index": 0}));
    assert_eq!(ti["ok"], true, "{ti}");
    assert_eq!(ti["data"]["freemode"], 2, "{ti}");
    assert_eq!(ti["data"]["fixed_lanes"]["lanes_total"], 4);
    assert_eq!(ti["data"]["fixed_lanes"]["all_lanes_play"], 2);
    assert_eq!(ti["data"]["fixed_lanes"]["lane_plays"], json!([0, 0, 0, 1]));
    assert_eq!(
        ti["data"]["fixed_lanes"]["item_count_by_lane"],
        json!([1, 0, 0, 1])
    );
    assert_eq!(ti["data"]["fixed_lanes"]["lanesolo_raw"], 8);
    assert_eq!(ti["data"]["fixed_lanes"]["soloed_lane_indices"], json!([3]));

    // Master track peak meter via track_index = -1 must succeed and report track_index -1.
    let pk = call_lua(&lua, root, "track.get_peak", json!({"track_index": -1}));
    assert_eq!(pk["ok"], true, "{pk}");
    assert_eq!(pk["data"]["track_index"], -1);
    assert_eq!(pk["data"]["peak_l_linear"], 0.5);
    assert!(pk["data"]["peak_l_db"].as_f64().unwrap() < 0.0);

    let pk_bad = call_lua(&lua, root, "track.get_peak", json!({"track_index": -2}));
    assert_eq!(pk_bad["ok"], false, "{pk_bad}");
}

#[test]
fn lua_loop_standby_on_fresh_foreign_lock_preserves_it_then_recovers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = mock_lua(root).unwrap();
    lua.load(include_str!("../bridge/stainless_reaper_mcp_bridge.lua"))
        .set_name("@stainless_reaper_mcp_bridge.lua")
        .exec()
        .unwrap();

    let our_owner: String = read_json(&root.join("bridge.lock"))["owner"]
        .as_str()
        .unwrap()
        .to_string();
    lua.load(r#"reaper.EnumProjects = function(i, b) return 0, "D:/music/our_project.rpp" end"#)
        .exec()
        .unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let fresh_foreign = format!(
        "{{\"owner\":\"foreign-owner\",\"alive_at_unix_ms\":{},\"project_file_path\":\"D:/other/other_project.rpp\"}}",
        now_ms
    );
    fs::write(root.join("bridge.lock"), &fresh_foreign).unwrap();
    let deferred: Function = lua.globals().get("__unified_test_deferred").unwrap();
    lua.globals()
        .set("__unified_test_deferred", mlua::Value::Nil)
        .unwrap();
    deferred.call::<()>(()).unwrap();

    assert_eq!(
        fs::read_to_string(root.join("bridge.lock")).unwrap(),
        fresh_foreign,
        "fresh non-Untitled foreign lock must not be stolen or modified in standby"
    );
    assert!(
        lua.globals()
            .get::<mlua::Value>("__unified_test_deferred")
            .unwrap()
            .is_function(),
        "loop losing lock ownership must stay alive in standby probe mode"
    );

    // Foreign owner goes stale -> this bridge reclaims lock and resumes normal operation.
    fs::write(
        root.join("bridge.lock"),
        format!(
            "{{\"owner\":\"foreign-owner\",\"alive_at_unix_ms\":{},\"project_file_path\":\"D:/other/other_project.rpp\"}}",
            now_ms - 130_000
        ),
    )
    .unwrap();
    lua.load("for i = 1, 40 do reaper.time_precise() end")
        .exec()
        .unwrap();
    tick(&lua).unwrap();
    let held = read_json(&root.join("bridge.lock"));
    assert_eq!(
        held["owner"],
        json!(our_owner),
        "bridge reclaimed lock after foreign owner went stale"
    );
}

#[test]
fn wave3_script_run_sandbox_dry_run_and_undo_helpers() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();

    let r = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "return { no_sethook = (debug.sethook == nil), locked_mt = (getmetatable(_G) == false), g_is_env = (_G.reaper == reaper) }"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["return_value"]["no_sethook"], true, "{r}");
    assert_eq!(r["data"]["return_value"]["locked_mt"], true, "{r}");
    assert_eq!(r["data"]["return_value"]["g_is_env"], true, "{r}");

    let via_g = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "_G.reaper.defer(function() end)"}),
    );
    assert_eq!(via_g["ok"], false, "{via_g}");

    let bad_dry = dry_run_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "not valid lua ("}),
        "MCP: script_run",
    );
    assert_eq!(
        bad_dry["ok"], false,
        "dry_run must validate syntax: {bad_dry}"
    );

    let good_dry = dry_run_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "__test_state.sr_ran = true"}),
        "MCP: script_run",
    );
    assert_eq!(good_dry["ok"], true, "{good_dry}");
    assert_eq!(good_dry["data"]["syntax_ok"], true);
    assert!(
        lua.load("return __test_state.sr_ran == nil")
            .eval::<bool>()
            .unwrap()
    );

    let timeout = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "while true do end", "timeout_seconds": 0.1}),
    );
    assert_eq!(timeout["ok"], false, "{timeout}");
    assert!(
        timeout["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("SCRIPT_TIMEOUT"),
        "{timeout}"
    );
}

#[test]
fn wave3_batches_validate_all_before_write_and_support_table_entries() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = item_mutation_lua(temp.path()).unwrap();
    let before_items = call_lua(
        &lua,
        temp.path(),
        "item.get_all",
        json!({"track_index": -1}),
    )["data"]["total_items"]
        .as_i64()
        .unwrap();

    // Table entries (not JSON string) with one bad entry abort whole batch.
    let pos_before_batch =
        call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 0}))["data"]["position"]
            .clone();
    let bad = call_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({"entries": [
            {"item_index": 0, "position": 0.5},
            {"item_index": 1, "length": -2.0}
        ]}),
    );
    assert_eq!(bad["ok"], false, "{bad}");
    assert_eq!(bad["error"]["code"], "BATCH_VALIDATION_FAILED", "{bad}");
    assert_eq!(bad["error"]["details"]["applied"], 0, "{bad}");
    assert_eq!(bad["error"]["details"]["success"], false);
    let pos_after = call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 0}));
    assert_eq!(
        pos_after["data"]["position"], pos_before_batch,
        "valid entry must not be applied when batch rejected"
    );

    // allow_partial=true applies valid entry and reports success=false.
    let partial = call_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({"allow_partial": true, "entries": [
            {"item_index": 0, "position": 0.5},
            {"item_index": 1, "length": -2.0}
        ]}),
    );
    assert_eq!(partial["ok"], true, "{partial}");
    assert_eq!(partial["data"]["success"], true, "{partial}");
    assert_eq!(partial["data"]["partial"], true, "{partial}");
    assert_eq!(partial["data"]["applied"], 1);
    assert_eq!(partial["data"]["errors"].as_array().unwrap().len(), 1);

    // Dry-run surfaces the exact same BATCH_VALIDATION_FAILED error as live runs (no writes).
    let dry_bad = dry_run_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({"entries": [{"item_index": 0, "volume_db": "loud"}]}),
        "MCP: items_apply",
    );
    assert_eq!(dry_bad["ok"], false, "{dry_bad}");
    assert_eq!(dry_bad["error"]["code"], "BATCH_VALIDATION_FAILED", "{dry_bad}");
    assert_eq!(dry_bad["error"]["details"]["dry_run"], true, "{dry_bad}");
    assert_eq!(dry_bad["error"]["details"]["success"], false, "{dry_bad}");

    // track.delete_batch: table entries + fail-all on invalid index.
    let tracks_root = temp.path().join("tracks_bridge");
    fs::create_dir_all(&tracks_root).unwrap();
    let (tlua, tu, _tc) = mutation_lua(&tracks_root).unwrap();
    let undo_n = tu.borrow().len();
    let tbad = call_lua(
        &tlua,
        &tracks_root,
        "track.delete_batch",
        json!({"entries": [{"track_index": 0}, {"track_index": 999}]}),
    );
    assert_eq!(tbad["ok"], false, "{tbad}");
    assert_eq!(tbad["error"]["code"], "BATCH_VALIDATION_FAILED", "{tbad}");
    assert_eq!(
        tu.borrow().len(),
        undo_n,
        "no delete or undo on rejected batch"
    );
    let remaining = call_lua(&tlua, &tracks_root, "track.get_all", json!({}));
    assert_eq!(remaining["data"]["track_count"], 2);

    let tpartial = call_lua(
        &tlua,
        &tracks_root,
        "track.delete_batch",
        json!({"allow_partial": true, "entries": [{"track_index": 0}, {"track_index": 999}]}),
    );
    assert_eq!(tpartial["ok"], true, "{tpartial}");
    assert_eq!(tpartial["data"]["partial"], true);
    assert_eq!(tpartial["data"]["deleted"], 1);
    assert!(before_items > 0);
}

#[test]
fn wave3_project_open_and_save_verify_files_and_readback() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, commands) = mutation_lua(temp.path()).unwrap();

    let missing = temp
        .path()
        .join("does_not_exist.rpp")
        .to_string_lossy()
        .into_owned();
    let r1 = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": missing, "on_unsaved_changes": "discard"}),
    );
    assert_eq!(r1["ok"], false, "{r1}");
    assert!(!commands.borrow().iter().any(|c| c.starts_with("open:")));

    // Untitled project.save refuses modal Save As.
    let r2 = call_lua(&lua, temp.path(), "project.save", json!({}));
    assert_eq!(r2["ok"], false, "{r2}");
    assert!(
        r2["error"]["message"]
            .as_str()
            .unwrap()
            .contains("project_save_as"),
        "{r2}"
    );

    // Simulate failed save where dirty state remains set.
    let proj = temp
        .path()
        .join("dirty.rpp")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(&proj, "<REAPER_PROJECT 0.1>\n>\n").unwrap();
    lua.load(format!("os.remove('{proj}'); _G.__test_project_path = '{}'; __test_state.dirty = 1; reaper.Main_SaveProject = function() end", proj)).exec().unwrap();
    let r3 = call_lua(&lua, temp.path(), "project.save", json!({}));
    assert_eq!(r3["ok"], false, "{r3}");

    // Open where Main_openProject silently fails to switch project path -> error, not fake success.
    fs::write(&proj, "<REAPER_PROJECT 0.1>\n>\n").unwrap();
    lua.load("_G.__test_project_path = '/tmp/some_other_project.rpp'; reaper.Main_openProject = function() end; __test_state.dirty = 0").exec().unwrap();
    let r4 = call_lua(&lua, temp.path(), "project.open", json!({"path": proj}));
    assert_eq!(r4["ok"], false, "{r4}");
    assert!(
        r4["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did not switch"),
        "{r4}"
    );
}

#[test]
fn lua_item_info_and_take_crop_return_real_take_name() {
    let temp = tempfile::tempdir().unwrap();
    let lua = detailed_lua(temp.path()).unwrap();

    let info = call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 0}));
    assert_eq!(info["ok"], true, "{info}");
    assert_eq!(
        info["data"]["name"], "Verse take",
        "item.get_info must return GetTakeName string, got: {info}"
    );

    let all = call_lua(&lua, temp.path(), "item.get_all", json!({}));
    assert_eq!(all["ok"], true, "{all}");
    assert_eq!(all["data"]["items"][0]["name"], "Verse take");

    let crop = dry_run_lua(
        &lua,
        temp.path(),
        "item.take_crop",
        json!({"item_index": 0}),
        "MCP: item_take_crop",
    );
    assert_eq!(crop["ok"], true, "{crop}");
    assert_eq!(crop["data"]["kept_take"], "Verse take", "{crop}");
}

#[test]
fn lua_track_set_monitor_rejects_unavailable_or_empty_midi_device() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo, _commands) = mutation_lua(temp.path()).unwrap();

    lua.load(
        r#"
        reaper.GetMIDIInputName = function(dev)
          if dev == 9 then return true, "" end
          if dev == 10 then return false, "" end
          return true, "Port " .. dev
        end
        "#,
    )
    .exec()
    .unwrap();

    for bad_device in [9, 10] {
        let r = call_lua(
            &lua,
            temp.path(),
            "track.set_monitor",
            json!({"track_index": 0, "device": bad_device, "monitor": 1}),
        );
        assert_eq!(
            r["ok"], false,
            "device {bad_device} must be rejected: {r}"
        );
        assert!(
            r["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("MIDI input device"),
            "expected MIDI input validation error for device {bad_device}, got: {r}"
        );
    }

    let ok = call_lua(
        &lua,
        temp.path(),
        "track.set_monitor",
        json!({"track_index": 0, "device": 0, "monitor": 1}),
    );
    assert_eq!(ok["ok"], true, "{ok}");
}

#[test]
fn lua_project_lifecycle_handlers_return_real_project_name() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo, _commands) = mutation_lua(temp.path()).unwrap();

    lua.load(
        r#"
        reaper.GetProjectName = function(proj)
          assert(proj == 0, 'expected current project handle 0')
          local p = _G.__test_project_path or ''
          local base = p:match('[^/\\]+$') or p
          if base == '' then return 'Untitled' end
          return base
        end
        "#,
    )
    .exec()
    .unwrap();

    let song = temp
        .path()
        .join("MySong.rpp")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(&song, "<REAPER_PROJECT 0.1>\n>\n").unwrap();
    lua.globals().set("__test_project_path", song).unwrap();

    let info = call_lua(&lua, temp.path(), "project.get_info", json!({}));
    assert_eq!(info["ok"], true, "{info}");
    assert_eq!(info["data"]["name"], "MySong.rpp");

    let overview = call_lua(&lua, temp.path(), "project.get_overview", json!({}));
    assert_eq!(overview["data"]["name"], "MySong.rpp");

    let saved = call_lua(&lua, temp.path(), "project.save", json!({}));
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(saved["data"]["name"], "MySong.rpp");

    let save_as_path = temp
        .path()
        .join("SavedAs.rpp")
        .to_string_lossy()
        .replace('\\', "/");
    let saved_as = call_lua(
        &lua,
        temp.path(),
        "project.save_as",
        json!({"path": save_as_path}),
    );
    assert_eq!(saved_as["ok"], true, "{saved_as}");
    assert_eq!(saved_as["data"]["name"], "SavedAs.rpp");

    let opened_path = temp
        .path()
        .join("Opened.rpp")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(&opened_path, "<REAPER_PROJECT 0.1>\n>\n").unwrap();
    let opened = call_lua(
        &lua,
        temp.path(),
        "project.open",
        json!({"path": opened_path}),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    assert_eq!(opened["data"]["name"], "Opened.rpp");

    lua.load("__test_state.dirty = 1").exec().unwrap();
    let new_discard = call_lua(
        &lua,
        temp.path(),
        "project.new",
        json!({"on_unsaved_changes": "discard"}),
    );
    assert_eq!(new_discard["ok"], true, "{new_discard}");
    assert_eq!(
        new_discard["data"]["name"],
        "mcp_empty_project_template.rpp"
    );
    assert_eq!(new_discard["data"]["opened_clean_template"], true);

    lua.load(
        r#"
        __test_state.dirty = 0
        reaper.Main_OnCommand = function(cmd)
          if cmd == 40023 then _G.__test_project_path = "" end
        end
        "#,
    )
    .exec()
    .unwrap();
    let new_default = call_lua(&lua, temp.path(), "project.new", json!({}));
    assert_eq!(new_default["ok"], true, "{new_default}");
    assert_eq!(new_default["data"]["name"], "Untitled");
}

#[test]
fn wave3_fx_scan_uses_normalized_params_verifies_restore_and_scopes_cache() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, commands) = mutation_lua(temp.path()).unwrap();
    lua.load(r#"
        __norm = { [0] = 0.77, [1] = 0.25 }
        __norm_fail = false
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetFXName = function() return true, __fx_name or "VST3: Norm Test" end
        reaper.TrackFX_GetNumParams = function() return 2 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, "P" .. p end
        reaper.TrackFX_GetParam = function(_, _, p) return 200 + __norm[p] * 19800 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return __norm[p] end
        reaper.TrackFX_SetParamNormalized = function(_, _, p, v)
          if not (__norm_fail and math.abs(v - 0.77) < 1e-9) then __norm[p] = v end
          __test_command("norm_set")
        end
        reaper.TrackFX_SetParam = function() __test_command("raw_set") end
        reaper.TrackFX_GetParameterStepCount = function() return 0 end
        reaper.TrackFX_FormatParamValue = function(_, _, _, v) return true, string.format("%.1f Hz", v) end
    "#).exec().unwrap();

    let s1 = call_lua(
        &lua,
        temp.path(),
        "fx.scan_params",
        json!({"track_index": 0, "fx_index": 0, "max_params": 2}),
    );
    assert_eq!(s1["ok"], true, "{s1}");
    assert_eq!(s1["data"]["from_cache"], false);
    assert_eq!(s1["data"]["params"][0]["inferred_curve"], "linear", "{s1}");
    assert_eq!(s1["data"]["params"].as_array().unwrap().len(), 2);
    let n0 = lua.load("return __norm[0]").eval::<f64>().unwrap();
    assert!(
        (n0 - 0.77).abs() < 1e-9,
        "original normalized param restored: {n0}"
    );
    let raw_sets = commands
        .borrow()
        .iter()
        .filter(|c| c.as_str() == "raw_set")
        .count();
    assert_eq!(
        raw_sets, 0,
        "scan must not use unscaled TrackFX_SetParam when normalized API exists"
    );

    // Cache limit mismatch: max_params=1 must NOT return cached max_params=2 result.
    let s_small = call_lua(
        &lua,
        temp.path(),
        "fx.scan_params",
        json!({"track_index": 0, "fx_index": 0, "max_params": 1}),
    );
    assert_eq!(s_small["data"]["from_cache"], false, "{s_small}");
    assert_eq!(s_small["data"]["params"].as_array().unwrap().len(), 1);
    let s_cached2 = call_lua(
        &lua,
        temp.path(),
        "fx.scan_params",
        json!({"track_index": 0, "fx_index": 0, "max_params": 2}),
    );
    assert_eq!(s_cached2["data"]["from_cache"], true, "{s_cached2}");

    // Restore failure is surfaced as an error and not silently cached as OK.
    lua.load("__norm_fail = true; __norm[1] = 0.33; __fx_name = 'VST3: Norm Fail'")
        .exec()
        .unwrap();
    let s_fail = call_lua(
        &lua,
        temp.path(),
        "fx.scan_params",
        json!({"track_index": 0, "fx_index": 0, "max_params": 2}),
    );
    assert_eq!(s_fail["ok"], false, "{s_fail}");
    assert!(
        s_fail["error"]["message"]
            .as_str()
            .unwrap()
            .contains("restore"),
        "{s_fail}"
    );
}

#[test]
fn wave3_config_set_and_restore_report_verification_failures_honestly() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lua = config_test_lua(root).unwrap();

    // set_config_var_string returns 1 but does not change value -> must fail with CONFIG_VERIFY_FAILED + backup_id.
    lua.load("reaper.set_config_var_string = function() return 1 end")
        .exec()
        .unwrap();
    let r = call_lua(
        &lua,
        root,
        "config.set",
        json!({"key": "workthreads", "value": 24}),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"]["code"], "CONFIG_VERIFY_FAILED", "{r}");
    assert!(r["error"]["message"].is_string());
    let bid = r["error"]["details"]["backup_id"]
        .as_str()
        .expect("backup_id in details")
        .to_string();

    // Restore working setter for restore checks.
    lua.load(
        "reaper.set_config_var_string = function(k, v, p) __cfg_mem[k] = tostring(v); return 1 end",
    )
    .exec()
    .unwrap();

    // Tamper snapshot old value outside catalog min/max -> pre-write INVALID_RESTORE_VALUE.
    let snap_path = root.join("backups/config").join(format!("{bid}.json"));
    let mut snap: Value = serde_json::from_str(&fs::read_to_string(&snap_path).unwrap()).unwrap();
    snap["items"][0]["old_value"] = json!("999999");
    fs::write(&snap_path, serde_json::to_string_pretty(&snap).unwrap()).unwrap();
    let bad_val = call_lua(&lua, root, "config.restore", json!({"backup_id": bid}));
    assert_eq!(bad_val["ok"], false, "{bad_val}");
    assert!(
        bad_val["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("INVALID_RESTORE_VALUE:"),
        "{bad_val}"
    );

    // Originally absent raw key (old_found=false) is skipped rather than overwriting with "".
    snap["items"][0]["old_value"] = json!("");
    snap["items"][0]["old_found"] = json!(false);
    fs::write(&snap_path, serde_json::to_string_pretty(&snap).unwrap()).unwrap();
    lua.load("__cfg_mem.workthreads = '33'").exec().unwrap();
    let skipped = call_lua(&lua, root, "config.restore", json!({"backup_id": bid}));
    assert_eq!(skipped["ok"], true, "{skipped}");
    assert_eq!(skipped["data"]["skipped_originally_absent"], 1, "{skipped}");
    assert_eq!(cfg_mem_val(&lua, "workthreads").as_deref(), Some("33"));
}

#[test]
fn wave5_api_call_out_num_getset_undo_and_pure_flags_and_relative_open() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (lua, _u, _c) = mutation_lua(root).unwrap();

    lua.load(
        r#"
        __gs_undo = 0
        __gs_last = nil
        reaper.Undo_OnStateChangeEx2 = function() __gs_undo = __gs_undo + 1 end
        reaper.UpdateArrange = function() end
        reaper.GetSet_LoopTimeRange = function(isSet, isLoop, s, e, allowSeek)
          __gs_last = { isSet, isLoop, s, e, allowSeek }
          return 11, 22
        end
        reaper.TimeMap_GetDividedBpmAtTime = function(t) return 128.5 end
    "#,
    )
    .exec()
    .unwrap();

    // Query mode set=false must NOT create undo; out_num args are 0 (numbers, never nil).
    let q = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "GetSet_LoopTimeRange", "args": [false, false, true]}),
    );
    assert_eq!(q["ok"], true, "{q}");
    assert_eq!(q["data"]["out"]["start"], 11, "{q}");
    assert_eq!(q["data"]["out"]["end"], 22, "{q}");
    assert_eq!(
        lua.globals().get::<i64>("__gs_undo").unwrap(),
        0,
        "set=false GetSet must not create undo"
    );
    let captured: Vec<f64> = lua
        .load("local t = __gs_last; return {t[1], t[2], t[3], t[4], t[5]}")
        .eval()
        .unwrap();
    assert_eq!(
        captured,
        vec![0.0, 0.0, 0.0, 0.0, 1.0],
        "allowautoseek mapped to native slot 5, out_num slots 3,4 zero-filled"
    );

    // Set mode set=true records undo and passes allowautoseek slot properly.
    let s = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "GetSet_LoopTimeRange", "args": [true, false, false]}),
    );
    assert_eq!(s["ok"], true, "{s}");
    assert_eq!(
        lua.globals().get::<i64>("__gs_undo").unwrap(),
        1,
        "set=true GetSet records one undo"
    );

    // dry_run of GetSet with set=false reports mutating=false.
    let dq = dry_run_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "GetSet_LoopTimeRange", "args": [false, false, true]}),
        "MCP: reaper_api_call",
    );
    assert_eq!(dq["data"]["mutating"], false, "{dq}");

    let pure = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "TimeMap_GetDividedBpmAtTime", "args": [1.0]}),
    );
    assert_eq!(pure["ok"], true, "{pure}");
    assert_eq!(pure["data"]["ret"], 128.5);
    assert_eq!(
        lua.globals().get::<i64>("__gs_undo").unwrap(),
        1,
        "pure getter still zero undo"
    );

    for name in [
        "TimeMap_GetMeasureInfo",
        "TimeMap_GetTimeSigAtTime",
        "TimeMap_GetDividedBpmAtTime",
        "TimeMap_GetMetronomePattern",
        "resolve_fn",
        "resolve_fn2",
        "stringToGuid",
    ] {
        let m = call_lua(&lua, root, "reaper.api_list", json!({"method": name}));
        assert_eq!(
            m["data"]["methods"][0]["mutating"], false,
            "{name} should have mutating=false: {m}"
        );
    }

    // Relative project.open path rejected (absolute required, matching host::safe_path and MCP schema).
    lua.load("reaper.Main_openProject = function(p) _G.__rel_open_called = (p ~= nil) end; _G.__rel_open_called = false")
        .exec()
        .unwrap();
    let ro = call_lua(
        &lua,
        root,
        "project.open",
        json!({"path": "relative_song.rpp"}),
    );
    assert_eq!(ro["ok"], false, "relative path must be rejected: {ro}");
    assert!(
        ro["error"]["message"]
            .as_str()
            .unwrap()
            .contains("absolute"),
        "{ro}"
    );
    assert!(!lua.globals().get::<bool>("_G.__rel_open_called").unwrap());

    // GetSetRepeat(-1) is documented query -> no undo; GetSetRepeat(1) is mutation -> undo.
    lua.load(
        r#"
        reaper.GetSetRepeat = function(v) return v == -1 and 1 or v end
    "#,
    )
    .exec()
    .unwrap();
    let q_rep = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "GetSetRepeat", "args": [-1]}),
    );
    assert_eq!(q_rep["ok"], true, "{q_rep}");
    let m_rep = call_lua(
        &lua,
        root,
        "reaper.api_call",
        json!({"method": "GetSetRepeat", "args": [1]}),
    );
    assert_eq!(m_rep["ok"], true, "{m_rep}");
    assert_eq!(
        lua.globals().get::<i64>("__gs_undo").unwrap(),
        2,
        "GetSetRepeat(-1) no undo, GetSetRepeat(1) one undo"
    );
}

#[test]
fn peer_script_run_cannot_swallow_timeout_escape_debug_or_hang_coroutine() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();

    let swallow = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "pcall(function() while true do end end); return 42", "timeout_seconds": 0.15}),
    );
    assert_eq!(
        swallow["ok"], false,
        "inner pcall must not turn timeout into ok success: {swallow}"
    );
    assert!(
        swallow["error"]["message"]
            .as_str()
            .unwrap()
            .contains("SCRIPT_TIMEOUT"),
        "{swallow}"
    );

    let co_loop = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "coroutine.wrap(function() while true do end end)()", "timeout_seconds": 0.15}),
    );
    assert_eq!(
        co_loop["ok"], false,
        "coroutine loop must be interrupted by hook: {co_loop}"
    );
    assert!(
        co_loop["error"]["message"]
            .as_str()
            .unwrap()
            .contains("SCRIPT_TIMEOUT"),
        "{co_loop}"
    );

    let esc = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "return { req_dbg = (pcall(require, 'debug')), has_exit = (os.exit ~= nil), has_exec = (os.execute ~= nil), raw_g = (rawget(_G, 'package') ~= nil) }"}),
    );
    assert_eq!(esc["ok"], true, "{esc}");
    assert_eq!(esc["data"]["return_value"]["req_dbg"], false, "{esc}");
    assert_eq!(esc["data"]["return_value"]["has_exit"], false, "{esc}");
    assert_eq!(esc["data"]["return_value"]["has_exec"], false, "{esc}");
    assert_eq!(esc["data"]["return_value"]["raw_g"], false, "{esc}");
}

#[test]
fn wave6_midi_set_note_optional_fields_and_batch_dry_run_total() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (lua, _u, _c) = mutation_lua(root).unwrap();
    lua.load(r#"
        local st = { notes = { { selected = false, muted = false, start_ppq = 960, end_ppq = 1920, channel = 0, pitch = 60, velocity = 90 } } }
        _G.__midi_st = st
        reaper.GetMediaItem = function(_, i) return i == 0 and 501 or nil end
        reaper.GetActiveTake = function() return 777 end
        reaper.TakeIsMIDI = function(t) return t == 777 end
        reaper.GetMediaItemTrack = function() return 101 end
        reaper.MIDI_GetNote = function(_, idx)
          local n = st.notes[idx + 1]
          if not n then return false end
          return true, n.selected, n.muted, n.start_ppq, n.end_ppq, n.channel, n.pitch, n.velocity
        end
        reaper.MIDI_SetNote = function(_, idx, sel, mut, s, e, ch, p, v)
          local n = st.notes[idx + 1]
          n.selected, n.muted, n.start_ppq, n.end_ppq, n.channel, n.pitch, n.velocity = sel, mut, s, e, ch, p, v
          return true
        end
        reaper.MIDI_GetPPQPosFromProjTime = function(_, sec) return sec * 960 end
        reaper.MIDI_GetProjTimeFromPPQPos = function(_, ppq) return ppq / 960 end
        reaper.MIDI_CountEvts = function() return 0, #st.notes, 0, 0 end
        reaper.MIDI_InsertNote = function() return true end
        reaper.MIDI_DisableSort = function() end
        reaper.MIDI_Sort = function() end
    "#).exec().unwrap();

    // Omitted pitch/velocity/channel/start/end (only note_index + new velocity) must keep other fields.
    let r = call_lua(
        &lua,
        root,
        "midi.set_note",
        json!({"item_index": 0, "note_index": 0, "velocity": 110}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["pitch"], 60, "{r}");
    assert_eq!(r["data"]["velocity"], 110, "{r}");
    assert_eq!(r["data"]["start"], 1.0, "{r}");

    // Dry-run total_notes should equal post-insert total (1 existing + 2 new = 3).
    let d = dry_run_lua(
        &lua,
        root,
        "midi.insert_notes_batch",
        json!({"item_index": 0, "notes": [{"pitch": 64, "velocity": 80, "start": 2.0, "end": 2.5}, {"pitch": 67, "velocity": 80, "start": 3.0, "end": 3.5}]}),
        "MCP: midi_insert_notes_batch",
    );
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["data"]["inserted_count"], 2);
    assert_eq!(d["data"]["total_notes"], 3, "{d}");
}

#[test]
fn peer_item1_inner_pcall_swallow_then_bare_loop_times_out_not_hangs() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();
    let r = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "pcall(function() while true do end end); while true do end", "timeout_seconds": 0.15}),
    );
    assert_eq!(
        r["ok"], false,
        "hook must keep raising past first swallowed timeout: {r}"
    );
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("SCRIPT_TIMEOUT"),
        "{r}"
    );
    // Bridge remains responsive immediately after timeout.
    let p = call_lua(&lua, temp.path(), "bridge.ping", json!({}));
    assert_eq!(p["ok"], true, "{p}");
}

fn marker_tempo_test_lua(root: &Path) -> (Lua, SharedLog, SharedLog) {
    let (lua, undo_log, command_log) = mutation_lua(root).unwrap();
    lua.load(
        r#"
        local state = __test_state
        reaper.GetMasterTrack = function(_) return 102 end
        state.markers_list = {}
        state.next_marker_number = 1
        state.tempo_markers = {
          { time = 0.0, measure = 0, beat = 0.0, bpm = 120.0, n = 4, d = 4, lin = false },
        }

        local function sorted_marker_refs()
          local copy = {}
          for i, m in ipairs(state.markers_list) do copy[i] = m end
          table.sort(copy, function(a, b)
            if a.pos ~= b.pos then return a.pos < b.pos end
            return a.num < b.num
          end)
          return copy
        end

        reaper.CountProjectMarkers = function(_) return #state.markers_list end
        reaper.EnumProjectMarkers3 = function(_, index)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false, false, 0, 0, "", 0, 0 end
          return true, m.is_region, m.pos, m.rgnend, m.name, m.num, m.color
        end
        reaper.AddProjectMarker2 = function(_, isrgn, pos, rgnend, name, _, color)
          local num = state.next_marker_number
          state.next_marker_number = num + 1
          table.insert(state.markers_list, { is_region = isrgn, pos = pos, rgnend = rgnend, name = name, num = num, color = color })
          __test_command("marker_add")
          return num
        end
        reaper.SetProjectMarkerByIndex2 = function(_, index, isrgn, pos, rgnend, num, name, color)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false end
          m.is_region, m.pos, m.rgnend, m.num, m.name, m.color = isrgn, pos, rgnend, num, name, color
          __test_command("marker_edit")
          return true
        end
        reaper.DeleteProjectMarkerByIndex = function(_, index)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false end
          for i, item in ipairs(state.markers_list) do
            if item == m then table.remove(state.markers_list, i) break end
          end
          __test_command("marker_delete")
          return true
        end

        reaper.CountTempoTimeSigMarkers = function(_) return #state.tempo_markers end
        reaper.GetTempoTimeSigMarker = function(_, index)
          local m = state.tempo_markers[index + 1]
          if not m then return false, 0, 0, 0, 0, 0, 0, false end
          return true, m.time, m.measure or 0, m.beat or 0.0, m.bpm, m.n, m.d, m.lin
        end
        reaper.SetTempoTimeSigMarker = function(_, ptidx, timepos, measurepos, beatpos, bpm, n, d, lin)
          if ptidx == -1 then
            local t = timepos >= 0 and timepos or (measurepos * 8.0 + (beatpos or 0) * 2.0)
            local measure = measurepos >= 0 and measurepos or math.floor(t / 8.0)
            table.insert(state.tempo_markers, { time = t, measure = measure, beat = 0.0, bpm = bpm, n = n, d = d, lin = lin })
            table.sort(state.tempo_markers, function(a, b) return a.time < b.time end)
          else
            local m = state.tempo_markers[ptidx + 1]
            if not m then return false end
            m.time = timepos >= 0 and timepos or m.time
            m.bpm, m.n, m.d, m.lin = bpm, n, d, lin
          end
          if bpm and bpm > 0 then
            state.bpm = bpm
            for _, item in ipairs(state.test_audio_items) do
              if item.pos >= timepos - 1e-6 then
                item.pos = item.pos + 1.0
                item.len = item.len * 1.25
                item.rates[0] = item.rates[0] * 1.25
              end
            end
            for _, item in ipairs(state.test_midi_items) do
              if item.pos >= timepos - 1e-6 then item.pos = item.pos + 2.0 end
            end
          end
          __test_command("tempo_set")
          return true
        end
        reaper.DeleteTempoTimeSigMarker = function(_, index)
          if not state.tempo_markers[index + 1] then return false end
          if index == 0 and #state.tempo_markers > 1 then
            __test_command("tempo_delete_noop0")
            return true
          end
          table.remove(state.tempo_markers, index + 1)
          __test_command("tempo_delete")
          return true
        end
        reaper.TimeMap2_beatsToTime = function(_, beats, measure)
          return (measure or 0) * 8.0 + beats * 2.0
        end
        reaper.TimeMap2_timeToBeats = function(_, t)
          local total_beats = t / 2.0
          local m = math.floor(total_beats / 4)
          return total_beats - m * 4, m
        end
        reaper.TimeMap_GetTimeSigAtTime = function(_, t)
          local bpm = 120.0
          for _, m in ipairs(state.tempo_markers) do
            if m.time <= t and m.bpm > 0 then bpm = m.bpm end
          end
          return 4, 4, bpm
        end

        state.item_handles = {}
        local function add_mock_item(track_id, pos, len, midi)
          local h = {}
          local rec = { handle = h, track_id = track_id, pos = pos, len = len, rates = { [0] = 1.0 }, midi = midi }
          state.item_handles[#state.item_handles + 1] = { handle = h, rec = rec }
          if midi then
            state.test_midi_items = state.test_midi_items or {}
            table.insert(state.test_midi_items, rec)
          else
            state.test_audio_items = state.test_audio_items or {}
            table.insert(state.test_audio_items, rec)
          end
        end
        state.test_audio_items, state.test_midi_items = {}, {}
        add_mock_item(101, 20.0, 4.0, false)
        add_mock_item(101, 24.0, 4.0, true)

        reaper.CountTrackMediaItems = function(id) return id == 101 and 2 or 0 end
        reaper.GetTrackMediaItem = function(id, ii)
          if id ~= 101 then return nil end
          return state.item_handles[ii + 1].handle
        end
        local function rec_of(it)
          for _, entry in ipairs(state.item_handles) do
            if entry.handle == it then return entry.rec end
          end
        end
        reaper.GetActiveTake = function(it) return it end
        reaper.CountTakes = function(_) return 1 end
        reaper.GetTake = function(it, k) return k == 0 and it or nil end
        reaper.GetMediaItemInfo_Value = function(it, key)
          local r = rec_of(it)
          return key == "D_POSITION" and r.pos or r.len
        end
        reaper.SetMediaItemInfo_Value = function(it, key, value)
          local r = rec_of(it)
          if key == "D_POSITION" then r.pos = value else r.len = value end
        end
        reaper.GetMediaItemTakeInfo_Value = function(it, _) return rec_of(it).rates[0] end
        reaper.SetMediaItemTakeInfo_Value = function(it, _, value) rec_of(it).rates[0] = value end
        reaper.TakeIsMIDI = function(it) return rec_of(it).midi end
        reaper.GetCursorPosition = function() return state.cursor end
        reaper.SetEditCurPos = function(sec) state.cursor = sec end
        "#,
    )
    .exec()
    .unwrap();
    (lua, undo_log, command_log)
}

#[test]
fn lua_project_get_structure_reports_folders_groups_fx_and_sidechains() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local T = {
          [100] = { id = 100, idx = 0, name = "Drums", fd = 1, nchan = 4, vol = 0.8, pan = 0.0, color = 0,
                    items = {} },
          [101] = { id = 101, idx = 1, name = "Kick", fd = 0, nchan = 2, vol = 1.0, pan = -0.1, color = 0,
                    items = { { id = 5001, take_id = 6001, name = "Kick 01", pos = 2.0, len = 1.0 } } },
          [102] = { id = 102, idx = 2, name = "Perc", fd = 1, nchan = 2, vol = 0.9, pan = 0.0, color = 0,
                    items = {} },
          [103] = { id = 103, idx = 3, name = "Shaker", fd = -2, nchan = 2, vol = 0.7, pan = 0.2, color = 0,
                    items = {} },
          [104] = { id = 104, idx = 4, name = "Bass", fd = 0, nchan = 2, vol = 1.0, pan = 0.0, color = 0,
                    items = {} },
          [105] = { id = 105, idx = 5, name = "Bass Bus", fd = 0, nchan = 4, vol = 1.0, pan = 0.0, color = 0,
                    items = {} },
          [900] = { id = 900, idx = -1, name = "Master", fd = 0, nchan = 2, vol = 1.0, pan = 0.0, color = 0,
                    items = {} },
        }
        local order = { 100, 101, 102, 103, 104, 105 }
        local item_lookup = { [5001] = T[101].items[1] }
        local take_lookup = { [6001] = T[101].items[1] }

        local fx_defs = {
          [105] = {
            { name = "VST3: ReaComp (Cockos)", preset = "sc pump", params = 12,
              pins = { [0] = 1, [1] = 2, [2] = 0, [3] = 0 }, det = 2 / 1084 },
            { name = "VST3: External Comp", preset = "", params = 5,
              pins = { [0] = 1, [1] = 2, [2] = 4, [3] = 8 }, det = 0.0 },
          },
          [900] = {
            { name = "VST3: ReaLimit (Cockos)", preset = "master", params = 6,
              pins = { [0] = 1, [1] = 2 }, det = 0.0 },
          },
        }

        local sends = {
          [101] = {
            { dst = 105, src_chan = 0, dst_chan = 2, vol = 10 ^ (-6 / 20), mute = 0, mode = 0, midiflags = 2047 },
            { dst = 104, src_chan = 0, dst_chan = 0, vol = 0.5, mute = 0, mode = 1, midiflags = 2047 },
          },
          [103] = {
            { dst = 105, src_chan = 0, dst_chan = 1026, vol = 0.25, mute = 1, mode = 3, midiflags = -1 },
          },
        }
        local receives = {
          [105] = {
            { src = 101, src_chan = 0, dst_chan = 2, vol = 10 ^ (-6 / 20), mute = 0, mode = 0, midiflags = 2047 },
            { src = 103, src_chan = 0, dst_chan = 1026, vol = 0.25, mute = 1, mode = 3, midiflags = -1 },
          },
        }

        reaper.CountTracks = function(_) return #order end
        reaper.GetTrack = function(_, i) return order[i + 1] end
        reaper.GetMasterTrack = function(_) return 900 end
        reaper.GetTrackName = function(id) return true, assert(T[id]).name end
        reaper.GetTrackGUID = function(id) return "{GUID-" .. tostring(id) .. "}" end
        reaper.IsTrackSelected = function(id) return id == 101 end
        reaper.GetProjectName = function(_, _, _) return true, "structure-test.rpp" end
        reaper.GetProjectPath = function(_) return "C:\\music" end
        reaper.EnumProjects = function(_, _, _) return 0, "C:\\music\\structure-test.rpp" end
        reaper.GetProjectTimeSignature2 = function(_) return 128.0, 4 end
        reaper.TimeMap_GetTimeSigAtTime = function(_, _) return 3, 4, 128.0 end
        reaper.GetProjectLength = function(_) return 240.5 end
        reaper.GetCursorPosition = function() return 12.0 end
        reaper.CountMediaItems = function(_) return 1 end
        reaper.CountProjectMarkers = function(_) return 2 end
        reaper.EnumProjectMarkers3 = function(_, i)
          if i == 0 then return true, true, 0.0, 30.0, "Verse", 1 end
          return true, false, 15.0, 0.0, "Drop", 2
        end
        reaper.CountTrackMediaItems = function(id) return #T[id].items end
        reaper.GetTrackMediaItem = function(id, ii)
          local it = T[id].items[ii + 1]
          return it and it.id or nil
        end
        reaper.GetActiveTake = function(item) return item_lookup[item].take_id end
        reaper.GetMediaItemInfo_Value = function(item, key)
          local it = item_lookup[item]
          if key == "D_POSITION" then return it.pos end
          if key == "D_LENGTH" then return it.len end
          return 0.0
        end
        reaper.GetTakeName = function(take) return true, take_lookup[take].name end
        reaper.TakeIsMIDI = function(_) return false end
        reaper.GetMediaTrackInfo_Value = function(id, key)
          local t = assert(T[id])
          if key == "IP_TRACKNUMBER" then return t.idx + 1 end
          if key == "D_VOL" then return t.vol end
          if key == "D_PAN" then return t.pan end
          if key == "I_NCHAN" then return t.nchan end
          if key == "I_FOLDERDEPTH" then return t.fd end
          if key == "I_CUSTOMCOLOR" then return t.color end
          if key == "B_MAINSEND" then return 1 end
          return 0.0
        end
        reaper.GetTrackNumSends = function(id, cat)
          if cat == 0 then return #(sends[id] or {}) end
          if cat == -1 then return #(receives[id] or {}) end
          if cat == 1 then return 1 end
          return 0
        end
        reaper.GetTrackSendInfo_Value = function(id, cat, idx, key)
          local s
          if cat == 0 then s = sends[id][idx + 1]
          elseif cat == -1 then s = receives[id][idx + 1] end
          if cat == 1 then
            if key == "I_DSTCHAN" then return 0 end
            if key == "I_SRCCHAN" then return 0 end
            if key == "D_VOL" then return 1.0 end
            return 0.0
          end
          if key == "P_DESTTRACK" then return s.dst and T[s.dst].id or nil end
          if key == "P_SRCTRACK" then return s.src and T[s.src].id or nil end
          if key == "D_VOL" then return s.vol end
          if key == "D_PAN" then return 0.0 end
          if key == "B_MUTE" then return s.mute end
          if key == "I_SENDMODE" then return s.mode end
          if key == "I_SRCCHAN" then return s.src_chan end
          if key == "I_DSTCHAN" then return s.dst_chan end
          if key == "I_MIDIFLAGS" then return s.midiflags end
          return 0.0
        end
        reaper.TrackFX_GetCount = function(id) return #(fx_defs[id] or {}) end
        reaper.TrackFX_GetInstrument = function(_) return -1 end
        reaper.TrackFX_GetFXName = function(id, fi) return true, fx_defs[id][fi + 1].name end
        reaper.TrackFX_GetPreset = function(id, fi) return true, fx_defs[id][fi + 1].preset end
        reaper.TrackFX_GetEnabled = function(_, _) return true end
        reaper.TrackFX_GetNumParams = function(id, fi) return fx_defs[id][fi + 1].params end
        reaper.TrackFX_GetIOSize = function(id, fi)
          local f = fx_defs[id][fi + 1]
          local n = 0
          for p in pairs(f.pins) do if p + 1 > n then n = p + 1 end end
          return 2, n, 2
        end
        reaper.TrackFX_GetPinMappings = function(id, fi, isout, pin)
          if isout == 1 then return pin == 0 and 1 or (pin == 1 and 2 or 0), 0 end
          return fx_defs[id][fi + 1].pins[pin] or 0, 0
        end
        reaper.TrackFX_GetParam = function(id, fi, pi)
          if pi == 8 then return fx_defs[id][fi + 1].det, 0, 1 end
          return 0.25, 0, 1
        end
        reaper.TrackFX_GetParamName = function(_, _, pi, _) return true, "param_" .. pi end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(&lua, temp.path(), "project.get_structure", json!({}));
    assert_eq!(r["ok"], true, "{r}");
    let d = &r["data"];

    assert_eq!(d["project"]["name"], "structure-test.rpp");
    assert_eq!(d["project"]["file_path"], r"C:\music\structure-test.rpp");
    assert_eq!(d["project"]["track_count"], 6);
    assert_eq!(d["project"]["bpm"], 128.0);
    assert_eq!(d["project"]["time_sig_num"], 4);
    assert_eq!(d["project"]["time_sig_denom"], 4);
    assert_eq!(d["project"]["region_count"], 1);
    assert_eq!(d["project"]["point_marker_count"], 1);
    assert_eq!(d["project"]["regions"][0]["name"], "Verse");

    assert_eq!(d["root_track_indices"], json!([0, 4, 5]));
    let tracks = d["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 6);
    assert_eq!(tracks[0]["is_folder"], true);
    assert_eq!(tracks[0]["parent_index"], -1);
    assert_eq!(tracks[0]["children"], json!([1, 2]));
    assert_eq!(tracks[1]["parent_index"], 0);
    assert_eq!(tracks[1]["level"], 1);
    assert_eq!(tracks[1]["guid"], "{GUID-101}");
    assert_eq!(tracks[2]["parent_index"], 0);
    assert_eq!(tracks[2]["is_folder"], true);
    assert_eq!(tracks[2]["children"], json!([3]));
    assert_eq!(tracks[3]["parent_index"], 2);
    assert_eq!(tracks[3]["level"], 2);
    assert_eq!(tracks[3]["folder_depth"], -2);
    assert_eq!(tracks[4]["parent_index"], -1);
    assert_eq!(tracks[5]["channel_count"], 4);
    assert!(tracks[1].get("items").is_none());
    assert!(tracks[5]["fx_chain"][0].get("params").is_none());

    assert_eq!(d["group_count"], 2);
    let g0 = &d["groups"][0];
    assert_eq!(g0["track_index"], 0);
    assert_eq!(g0["level"], 0);
    assert_eq!(g0["parent_group"], -1);
    assert_eq!(g0["child_groups"], json!([1]));
    assert_eq!(g0["member_track_indices"], json!([1, 2, 3]));
    assert_eq!(g0["track_indices"], json!([0, 1, 2, 3]));
    let g1 = &d["groups"][1];
    assert_eq!(g1["track_index"], 2);
    assert_eq!(g1["level"], 1);
    assert_eq!(g1["parent_group"], 0);
    assert_eq!(g1["member_track_indices"], json!([3]));
    assert_eq!(g1["track_indices"], json!([2, 3]));

    assert_eq!(d["routing"]["send_count"], 3);
    assert_eq!(d["sidechain_count"], 2);
    let sc0 = &d["sidechains"][0];
    assert_eq!(sc0["source_track_index"], 1);
    assert_eq!(sc0["dest_track_index"], 5);
    assert_eq!(sc0["src_channels"], "1/2");
    assert_eq!(sc0["dst_channels"], "3/4");
    assert_eq!(sc0["dst_channel_numbers"], json!([3, 4]));
    assert_eq!(sc0["is_sidechain"], true);
    assert_eq!(sc0["mute"], false);
    assert_eq!(sc0["midi_enabled"], false);
    let vdb0 = sc0["volume_db"].as_f64().unwrap();
    assert!((vdb0 - -6.0).abs() < 1e-6, "{vdb0}");
    let cons0 = sc0["consuming_fx"].as_array().unwrap();
    assert_eq!(cons0.len(), 2);
    assert_eq!(cons0[0]["fx_index"], 0);
    assert_eq!(cons0[0]["reacomp_aux_detector"], true);
    assert_eq!(cons0[0]["matched_pins"], json!([]));
    assert_eq!(cons0[1]["fx_index"], 1);
    assert_eq!(cons0[1]["matched_pins"], json!([2, 3]));

    let sc1 = &d["sidechains"][1];
    assert_eq!(sc1["source_track_index"], 3);
    assert_eq!(sc1["dst_chan"], 1026);
    assert_eq!(sc1["dst_mono"], true);
    assert_eq!(sc1["dst_channels"], "3");
    assert_eq!(sc1["mute"], true);
    let cons1 = sc1["consuming_fx"].as_array().unwrap();
    assert_eq!(cons1.len(), 2);
    assert_eq!(cons1[1]["matched_pins"], json!([2]));

    assert_eq!(tracks[1]["sends"][0]["is_sidechain"], true);
    assert_eq!(tracks[1]["sends"][1]["is_sidechain"], false);
    assert_eq!(tracks[5]["receives"][0]["source_track_index"], 1);
    assert_eq!(tracks[5]["receives"][1]["source_track_index"], 3);
    assert_eq!(tracks[5]["fx_chain"][1]["has_sidechain_input"], true);

    assert_eq!(d["master"]["fx_count"], 1);
    assert_eq!(d["master"]["fx_names"][0], "VST3: ReaLimit (Cockos)");
    assert_eq!(d["effects"]["total_instances"], 3);
    assert_eq!(d["effects"]["unique_count"], 3);

    let sc_fx = d["sidechain_fx"].as_array().unwrap();
    assert_eq!(sc_fx.len(), 2);

    let r2 = call_lua(
        &lua,
        temp.path(),
        "project.get_structure",
        json!({"include_fx_params": true, "include_items": true}),
    );
    assert_eq!(r2["ok"], true, "{r2}");
    let d2 = &r2["data"];
    assert_eq!(d2["tracks"][1]["items"][0]["name"], "Kick 01");
    assert_eq!(d2["tracks"][5]["fx_chain"][0]["params"][8]["index"], 8);
    let p8 = d2["tracks"][5]["fx_chain"][0]["params"][8]["value"]
        .as_f64()
        .unwrap();
    assert!((p8 - 2.0 / 1084.0).abs() < 1e-9, "{p8}");
}

#[test]
fn lua_track_freeze_batch_and_hardened_freeze_behaviors() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        reaper.InsertTrackAtIndex(2, true)
        reaper.InsertTrackAtIndex(3, true)
        local titems = {
          { id = 8001, track_id = 101, D_POSITION = 1.0, D_LENGTH = 2.0, B_MUTE = 0.0 },
          { id = 8002, track_id = 1002, D_POSITION = 1.0, D_LENGTH = 2.0, B_MUTE = 0.0 },
          { id = 8003, track_id = 1003, D_POSITION = 1.0, D_LENGTH = 2.0, B_MUTE = 0.0 },
        }
        reaper.CountTrackMediaItems = function(tr)
          local n = 0
          for _, it in ipairs(titems) do if it.track_id == tr then n = n + 1 end end
          return n
        end
        reaper.GetTrackMediaItem = function(tr, ii)
          local n = 0
          for _, it in ipairs(titems) do
            if it.track_id == tr then
              if n == ii then return it.id end
              n = n + 1
            end
          end
          return nil
        end
        reaper.GetMediaItemInfo_Value = function(id, key)
          for _, it in ipairs(titems) do
            if it.id == id then return it[key] or 0.0 end
          end
          return 0.0
        end
        reaper.GetActiveTake = function(id) return id + 10000 end
        for _, tr in ipairs(state.tracks) do tr.selected = (tr.id == 1002) end

        reaper.GetSelectedTrack = function(_, i)
          local n = 0
          for _, tr in ipairs(state.tracks) do
            if tr.selected then
              if n == i then return tr.id end
              n = n + 1
            end
          end
          return nil
        end

        local actions = { freeze = 0, unfreeze = 0 }
        __test_freeze_actions = actions
        local prev_fallback = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, ...)
          if cmd == 41223 then
            actions.freeze = actions.freeze + 1
            for _, tr in ipairs(state.tracks) do
              if tr.selected and tr.id ~= 1003 then
                tr.I_FREEZECOUNT = (tr.I_FREEZECOUNT or 0) + 1
              end
            end
          elseif cmd == 41644 then
            actions.unfreeze = actions.unfreeze + 1
            for _, tr in ipairs(state.tracks) do
              if tr.selected then
                tr.I_FREEZECOUNT = math.max(0, (tr.I_FREEZECOUNT or 0) - 1)
              end
            end
          else
            prev_fallback(cmd, ...)
          end
        end
        "#,
    )
    .exec()
    .unwrap();

    let selected_indices = |lua: &Lua| -> Vec<i64> {
        lua.load(
            "local out = {} for i, tr in ipairs(__test_state.tracks) do if tr.selected then out[#out+1] = i - 1 end end return out",
        )
        .eval::<Vec<i64>>()
        .unwrap()
    };

    let dry = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch",
        json!({"track_indices": [0, 1, 2, 3], "dry_run": true}),
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["would_freeze"], 3);
    assert_eq!(dry["data"]["skip_count"], 1);
    assert_eq!(selected_indices(&lua), vec![2]);

    let no_flag = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch",
        json!({"track_indices": [0, 1, 2]}),
    );
    assert_eq!(no_flag["ok"], false, "{no_flag}");

    let good = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch",
        json!({"track_indices": [2, 0, 1], "allow_disk_write": true}),
    );
    assert_eq!(good["ok"], true, "{good}");
    assert_eq!(good["data"]["succeeded"], 2);
    assert_eq!(good["data"]["skipped"], 1);
    assert_eq!(good["data"]["failed"], 0);
    assert_eq!(good["data"]["success"], true);
    let fcount_before_idem: i64 = lua
        .load("return __test_freeze_actions.freeze")
        .eval()
        .unwrap();
    let idem = call_lua(
        &lua,
        temp.path(),
        "track.freeze",
        json!({"track_index": 0, "allow_disk_write": true}),
    );
    assert_eq!(idem["ok"], true, "{idem}");
    assert_eq!(idem["data"]["already_frozen"], true);
    assert_eq!(idem["data"]["freeze_count_after"], 1);
    assert_eq!(idem["data"]["freeze_count_before"], 1);
    let fcount_after_idem: i64 = lua
        .load("return __test_freeze_actions.freeze")
        .eval()
        .unwrap();
    assert_eq!(fcount_after_idem, fcount_before_idem, "repeat freeze must not stack");
    let rows = good["data"]["results"].as_array().unwrap();
    assert_eq!(rows[0]["track_index"], 0);
    assert_eq!(rows[1]["track_index"], 1);
    assert_eq!(rows[1]["skipped"], true);
    assert_eq!(rows[2]["track_index"], 2);
    assert_eq!(selected_indices(&lua), vec![2]);

    let empty_single = call_lua(
        &lua,
        temp.path(),
        "track.freeze",
        json!({"track_index": 1, "allow_disk_write": true}),
    );
    assert_eq!(empty_single["ok"], false);
    assert!(empty_single["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no renderable items"));

    let noop_single = call_lua(
        &lua,
        temp.path(),
        "track.freeze",
        json!({"track_index": 3, "allow_disk_write": true}),
    );
    assert_eq!(noop_single["ok"], false);
    assert!(noop_single["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not confirmed"));
    assert_eq!(selected_indices(&lua), vec![2]);

    let cont = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch",
        json!({"track_indices": [3, 2], "allow_disk_write": true, "continue_on_error": true}),
    );
    assert_eq!(cont["data"]["succeeded"], 1);
    assert_eq!(cont["data"]["failed"], 1);
    assert_eq!(cont["data"]["aborted"], false);
    assert_eq!(selected_indices(&lua), vec![2]);

    lua.load("local tr = __test_state.tracks[3] tr.I_FREEZECOUNT = 0")
        .exec()
        .unwrap();
    let fcount_before: i64 = lua
        .load("return __test_freeze_actions.freeze")
        .eval()
        .unwrap();
    let stop = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch",
        json!({"track_indices": [3, 2], "allow_disk_write": true, "continue_on_error": false}),
    );
    assert_eq!(stop["data"]["aborted"], true);
    assert_eq!(stop["data"]["succeeded"], 0);
    assert_eq!(stop["data"]["failed"], 1);
    assert_eq!(stop["data"]["attempted"], 1);
    let fcount_after: i64 = lua
        .load("return __test_freeze_actions.freeze")
        .eval()
        .unwrap();
    assert_eq!(fcount_after, fcount_before + 1, "stop_on_error must not run next track");

    for bad in [
        json!({"track_indices": [0, 99], "allow_disk_write": true}),
        json!({"track_indices": [0, 0], "allow_disk_write": true}),
        json!({"track_indices": [-1], "allow_disk_write": true}),
    ] {
        let r = call_lua(&lua, temp.path(), "track.freeze_batch", bad);
        assert_eq!(r["ok"], false, "{r}");
    }

    let unf = call_lua(
        &lua,
        temp.path(),
        "track.unfreeze_batch",
        json!({"track_indices": [2, 0]}),
    );
    assert_eq!(unf["ok"], true, "{unf}");
    assert_eq!(unf["data"]["succeeded"], 2);
    assert_eq!(selected_indices(&lua), vec![2]);
    let unf_dry = call_lua(
        &lua,
        temp.path(),
        "track.unfreeze_batch",
        json!({"track_indices": [0, 1], "dry_run": true}),
    );
    assert_eq!(unf_dry["data"]["dry_run"], true);

    lua.load("local t = __test_state.tracks[3] t.I_FREEZECOUNT = 3")
        .exec()
        .unwrap();
    let stack_unf = call_lua(
        &lua,
        temp.path(),
        "track.unfreeze",
        json!({"track_index": 2}),
    );
    assert_eq!(stack_unf["ok"], true, "{stack_unf}");
    assert_eq!(stack_unf["data"]["freeze_count_before"], 3);
    assert_eq!(stack_unf["data"]["freeze_count_after"], 0);
    assert_eq!(stack_unf["data"]["unfreeze_steps"], 3);
    let again_unf = call_lua(
        &lua,
        temp.path(),
        "track.unfreeze",
        json!({"track_index": 2}),
    );
    assert_eq!(again_unf["data"]["already_unfrozen"], true);
    assert_eq!(again_unf["data"]["unfreeze_steps"], 0);
}

#[test]
fn lua_fx_and_send_batch_handlers_validate_first_and_read_back() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local fx_state = {
          [101] = {
            { name = "VST3: ReaEQ (Cockos)", enabled = true, preset = "Init" },
            { name = "VST3: ReaComp (Cockos)", enabled = true, preset = "Init" },
          },
          [102] = {
            { name = "VST3: ReaEQ (Cockos)", enabled = true, preset = "Init" },
          },
        }
        __test_fx_state = fx_state
        local function fxat(tr, fi) return assert(fx_state[tr])[fi + 1] end
        reaper.TrackFX_GetCount = function(tr) return #(fx_state[tr] or {}) end
        reaper.TrackFX_GetInstrument = function(_) return -1 end
        reaper.TrackFX_GetFXName = function(tr, fi) local f = fxat(tr, fi) return true, f.name end
        reaper.TrackFX_GetEnabled = function(tr, fi) return fxat(tr, fi).enabled end
        reaper.TrackFX_SetEnabled = function(tr, fi, en) fxat(tr, fi).enabled = en end
        reaper.TrackFX_AddByName = function(tr, name, _, _)
          local list = fx_state[tr]
          if not list then return -1 end
          list[#list + 1] = { name = name, enabled = true, preset = "Init" }
          return #list - 1
        end
        reaper.TrackFX_Delete = function(tr, fi)
          local list = assert(fx_state[tr])
          if not list[fi + 1] then return false end
          table.remove(list, fi + 1)
          return true
        end
        reaper.TrackFX_SetPreset = function(tr, fi, preset)
          if preset == "BAD" then return false end
          fxat(tr, fi).preset = preset
          return true
        end
        reaper.TrackFX_GetPreset = function(tr, fi) return true, fxat(tr, fi).preset or "Init" end
        reaper.TrackFX_GetPresetIndex = function() return 0, 5 end
        reaper.TrackFX_GetNumParams = function() return 0 end

        local function mk_send(dest, vol, dch)
          return {
            dest_id = dest, ["D_VOL"] = vol, ["D_PAN"] = 0.0, ["B_MUTE"] = 0, ["I_SENDMODE"] = 0,
            ["I_SRCCHAN"] = 0, ["I_DSTCHAN"] = dch or 0, ["I_MIDIFLAGS"] = 2047, ["B_PHASE"] = 0, ["B_MONO"] = 0,
          }
        end
        local sends_list = {
          [101] = { mk_send(102, 0.5, 0), mk_send(102, 0.25, 0), mk_send(102, 0.125, 0) },
          [102] = { mk_send(101, 0.8, 0) },
        }
        __test_sends_list = sends_list
        local old_num_sends = reaper.GetTrackNumSends
        reaper.GetTrackNumSends = function(tr, cat)
          if cat == 0 then return #(sends_list[tr] or {}) end
          return old_num_sends(tr, cat)
        end
        local old_send_val = reaper.GetTrackSendInfo_Value
        reaper.GetTrackSendInfo_Value = function(tr, cat, si, key)
          if cat == 0 then
            local s = sends_list[tr][si + 1]
            if key == "P_DESTTRACK" then return s.dest_id end
            return s[key] or 0.0
          end
          return old_send_val(tr, cat, si, key)
        end
        reaper.SetTrackSendInfo_Value = function(tr, cat, si, key, val)
          assert(cat == 0)
          sends_list[tr][si + 1][key] = val
        end
        reaper.RemoveTrackSend = function(tr, cat, si)
          assert(cat == 0)
          table.remove(sends_list[tr], si + 1)
        end
        "#,
    )
    .exec()
    .unwrap();

    let undo_before = undo_log.borrow().len();
    let added = call_lua(
        &lua,
        temp.path(),
        "fx.batch_add",
        json!({
            "track_indices": [0, 1],
            "fx_names": ["VST3: ReaVerbate (Cockos)", "VST3: ReaDelay (Cockos)"],
            "preset_name": "Wide",
        }),
    );
    assert_eq!(added["ok"], true, "{added}");
    assert_eq!(added["data"]["added_total"], 4);
    assert_eq!(added["data"]["results"][0]["added"][0]["fx_index"], 2);
    assert_eq!(added["data"]["results"][1]["added"][0]["fx_index"], 1);
    assert_eq!(
        undo_log.borrow().len(),
        undo_before + 1,
        "fx.batch_add must be one undo point"
    );

    let bad_add = call_lua(
        &lua,
        temp.path(),
        "fx.batch_add",
        json!({"track_indices": [0, 99], "fx_name": "ReaComp"}),
    );
    assert_eq!(bad_add["ok"], false);
    let cnt0: i64 = lua
        .load("return #__test_fx_state[101]")
        .eval()
        .unwrap();
    assert_eq!(cnt0, 4, "invalid track in fx.batch_add must not add FX to track 0");

    let by_name = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_enabled",
        json!({"track_indices": [0, 1], "fx_name": "ReaEQ", "enabled": false}),
    );
    assert_eq!(by_name["ok"], true, "{by_name}");
    assert_eq!(by_name["data"]["count"], 2);
    assert_eq!(by_name["data"]["results"][0]["verified"], true);
    assert_eq!(by_name["data"]["results"][0]["fx_index"], 0);

    lua.load("__test_fx_state[101][2].enabled = false").exec().unwrap();
    let bad_targets = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_enabled",
        json!({"targets": [{"track_index": 0, "fx_index": 1}, {"track_index": 1, "fx_index": 99}], "enabled": true}),
    );
    assert_eq!(bad_targets["ok"], false);
    let still_disabled: bool = lua
        .load("return __test_fx_state[101][2].enabled == false")
        .eval()
        .unwrap();
    assert!(still_disabled, "fx.batch_set_enabled must validate all targets before writing");

    let presets = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_preset",
        json!({"track_indices": [0, 1], "fx_index": 0, "preset_name": "Vocal"}),
    );
    assert_eq!(presets["ok"], true, "{presets}");
    assert_eq!(presets["data"]["succeeded"], 2);

    let bad_preset = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_preset",
        json!({"track_indices": [0, 1], "fx_index": 0, "preset_name": "BAD"}),
    );
    assert_eq!(bad_preset["ok"], true, "{bad_preset}");
    assert_eq!(bad_preset["data"]["success"], false);
    assert_eq!(bad_preset["data"]["failed"], 2);

    let rm_native = call_lua(
        &lua,
        temp.path(),
        "fx.remove_batch",
        json!({"entries": [{"track_index": 0, "fx_index": 3}]}),
    );
    assert_eq!(rm_native["ok"], true, "{rm_native}");
    assert_eq!(rm_native["data"]["removed"], 1);

    let edited = call_lua(
        &lua,
        temp.path(),
        "send.batch_edit",
        json!({
            "sends": [
                {"track_index": 0, "send_index": 0, "volume_db": -12.0, "dest_chan": 2},
                {"track_index": 0, "send_index": 2, "mute": true, "pan": 0.5}
            ]
        }),
    );
    assert_eq!(edited["ok"], true, "{edited}");
    assert_eq!(edited["data"]["count"], 2);
    assert_eq!(edited["data"]["sends"][0]["dest_channels"], 2);
    assert_eq!(edited["data"]["sends"][0]["verified"], true);
    assert_eq!(edited["data"]["sends"][1]["mute"], true);
    let v0 = edited["data"]["sends"][0]["volume_db"].as_f64().unwrap();
    assert!((v0 - -12.0).abs() < 1e-6, "{v0}");

    let vol_before: f64 = lua
        .load("return __test_sends_list[101][1]['D_VOL']")
        .eval()
        .unwrap();
    let bad_edit = call_lua(
        &lua,
        temp.path(),
        "send.batch_edit",
        json!({"sends": [{"track_index": 0, "send_index": 0, "volume_db": -3.0}, {"track_index": 0, "send_index": 99, "mute": true}]}),
    );
    assert_eq!(bad_edit["ok"], false);
    let vol_after: f64 = lua
        .load("return __test_sends_list[101][1]['D_VOL']")
        .eval()
        .unwrap();
    assert!((vol_before - vol_after).abs() < 1e-12, "send.batch_edit must not write on invalid batch");

    let deleted = call_lua(
        &lua,
        temp.path(),
        "send.batch_delete",
        json!({"sends": [{"track_index": 0, "send_index": 0}, {"track_index": 0, "send_index": 2}]}),
    );
    assert_eq!(deleted["ok"], true, "{deleted}");
    assert_eq!(deleted["data"]["removed"], 2);
    assert_eq!(deleted["data"]["confirmed"], true);
    let remaining_vol: f64 = lua
        .load("return __test_sends_list[101][1]['D_VOL']")
        .eval()
        .unwrap();
    assert!((remaining_vol - 0.25).abs() < 1e-12, "middle send must survive descending deletes");

    let dup_del = call_lua(
        &lua,
        temp.path(),
        "send.batch_delete",
        json!({"sends": [{"track_index": 0, "send_index": 0}, {"track_index": 0, "send_index": 0}]}),
    );
    assert_eq!(dup_del["ok"], false);
}

#[test]
fn lua_item_apply_batch_native_move_duplicate_delete_and_string_compat() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local titems = {
          { id = 7001, track_id = 101, D_POSITION = 1.0, D_LENGTH = 2.0, B_MUTE = 0.0, D_VOL = 1.0 },
          { id = 7002, track_id = 101, D_POSITION = 4.0, D_LENGTH = 2.0, B_MUTE = 0.0, D_VOL = 1.0 },
          { id = 7003, track_id = 101, D_POSITION = 8.0, D_LENGTH = 2.0, B_MUTE = 0.0, D_VOL = 1.0 },
        }
        __test_titems = titems
        local function find_it(id)
          for _, it in ipairs(titems) do if it.id == id then return it end end
          return nil
        end
        reaper.CountTrackMediaItems = function(tr)
          local n = 0
          for _, it in ipairs(titems) do if it.track_id == tr then n = n + 1 end end
          return n
        end
        reaper.GetTrackMediaItem = function(tr, ii)
          local n = 0
          for _, it in ipairs(titems) do
            if it.track_id == tr then
              if n == ii then return it.id end
              n = n + 1
            end
          end
          return nil
        end
        reaper.CountMediaItems = function() return #titems end
        reaper.GetMediaItem = function(_, idx) return titems[idx + 1] and titems[idx + 1].id or nil end
        reaper.GetMediaItemTrack = function(id) return find_it(id).track_id end
        reaper.GetMediaItemInfo_Value = function(id, key) return find_it(id)[key] end
        reaper.SetMediaItemInfo_Value = function(id, key, val) find_it(id)[key] = val end
        reaper.DeleteTrackMediaItem = function(_, id)
          for i, it in ipairs(titems) do
            if it.id == id then table.remove(titems, i) return end
          end
        end
        reaper.MoveMediaItemToTrack = function(item_id, dest_tr)
          find_it(item_id).track_id = dest_tr
          return true
        end
        reaper.GetItemStateChunk = function(_) return true, "<ITEM\n>" end
        __test_next_clone = 900
        reaper.AddMediaItemToTrack = function(track_id)
          __test_next_clone = __test_next_clone + 1
          local id = __test_next_clone
          titems[#titems + 1] = { id = id, track_id = track_id, D_POSITION = 0.0, D_LENGTH = 1.0, B_MUTE = 0.0, D_VOL = 1.0 }
          return id
        end
        reaper.SetItemStateChunk = function() return true end
        "#,
    )
    .exec()
    .unwrap();

    let undo_before = undo_log.borrow().len();
    let r = call_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({
            "entries": [
                {"item_index": 0, "move_to_track": 1, "position": 5.0},
                {"item_index": 1, "duplicate": true, "duplicate_track": 1, "spacing_sec": 2.0},
                {"item_index": 2, "delete": true}
            ]
        }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["errors"], json!([]));
    assert_eq!(r["data"]["moved"], 1);
    assert_eq!(r["data"]["duplicated"], 1);
    assert_eq!(r["data"]["clones"][0]["track_index"], 1);
    assert_eq!(r["data"]["clones"][0]["position"], 6.0);
    assert_eq!(undo_log.borrow().len(), undo_before + 1);

    let c0: i64 = lua
        .load("return reaper.CountTrackMediaItems(101)")
        .eval()
        .unwrap();
    let c1: i64 = lua
        .load("return reaper.CountTrackMediaItems(102)")
        .eval()
        .unwrap();
    assert_eq!(c0, 1);
    assert_eq!(c1, 2);

    let legacy = call_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({"entries": r#"[{"item_index":0,"volume_db":-6}]"#}),
    );
    assert_eq!(legacy["ok"], true, "{legacy}");
    assert_eq!(legacy["data"]["applied"], 1);
}

#[test]
fn lua_tempo_batch_apply_validates_and_applies_in_block() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _command_log) = marker_tempo_test_lua(temp.path());

    let dry = call_lua(
        &lua,
        temp.path(),
        "tempo.apply_batch",
        json!({"markers": [{"position": 4.0, "bpm": 90}, {"position": 8.0, "bpm": 110, "time_sig_num": 3, "time_sig_denom": 4}], "dry_run": true}),
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["count"], 2);
    assert_eq!(
        lua.load("return #__test_state.tempo_markers").eval::<i64>().unwrap(),
        1
    );

    let dup_time = call_lua(
        &lua,
        temp.path(),
        "tempo.apply_batch",
        json!({"markers": [{"position": 4.0, "bpm": 90}, {"position": 4.0, "bpm": 100}]}),
    );
    assert_eq!(dup_time["ok"], false);

    let bad_second = call_lua(
        &lua,
        temp.path(),
        "tempo.apply_batch",
        json!({"markers": [{"position": 4.0, "bpm": 90}, {"position": -5, "bpm": 100}]}),
    );
    assert_eq!(bad_second["ok"], false);
    assert_eq!(
        lua.load("return #__test_state.tempo_markers").eval::<i64>().unwrap(),
        1,
        "tempo.apply_batch must not write anything when pre-validation fails"
    );

    let applied = call_lua(
        &lua,
        temp.path(),
        "tempo.apply_batch",
        json!({"markers": [{"position": 4.0, "bpm": 90}, {"position": 8.0, "bpm": 110, "time_sig_num": 3, "time_sig_denom": 4}]}),
    );
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["data"]["succeeded"], 2);
    assert_eq!(applied["data"]["failed"], 0);
    assert_eq!(
        lua.load("return #__test_state.tempo_markers").eval::<i64>().unwrap(),
        3
    );
    assert!(undo_log
        .borrow()
        .iter()
        .any(|l| l == "MCP: tempo_batch_apply"));
}

#[test]
fn lua_fx_value_roundtrip_mismatch_and_param_filters_and_script_json() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local store = {
          [0] = {
            p = { [0] = 0.29, [1] = 0.2, [2] = 0.5, [3] = 0.1, [4] = 0.7 },
            names = { [0] = "Gain", [1] = "MIDI CC: Volume", [2] = "Mix", [3] = "Output", [4] = "Threshold" },
          },
          [1] = {
            p = { [0] = 0.5 },
            names = { [0] = "Gain" },
          },
        }
        __test_pstore = store
        reaper.TrackFX_GetCount = function(_) return 2 end
        reaper.TrackFX_GetNumParams = function(_, fx) return fx == 0 and 5 or 1 end
        reaper.TrackFX_GetFXName = function(_, fx) return true, fx == 0 and "VST: Limiter" or "VST: Stubborn" end
        reaper.TrackFX_GetPreset = function() return true, "" end
        reaper.TrackFX_GetEnabled = function() return true end
        reaper.TrackFX_GetParamName = function(_, fx, pi) return true, store[fx].names[pi] end
        reaper.TrackFX_GetParam = function(_, fx, pi) return store[fx].p[pi] or 0.0, 0.0, 1.0 end
        reaper.TrackFX_GetParamNormalized = function(_, fx, pi) return store[fx].p[pi] or 0.0 end
        reaper.TrackFX_SetParam = function(_, fx, pi, v)
          if fx == 1 then return true end
          store[fx].p[pi] = v
          return true
        end
        reaper.TrackFX_SetParamNormalized = function(_, fx, pi, v)
          if fx == 1 then return true end
          store[fx].p[pi] = v
          return true
        end
        reaper.TrackFX_FormatParamValue = function(_, _, _, v) return true, string.format("%+.2f dB", v * 30.0) end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, _, v) return true, string.format("%+.2f dB", v * 30.0) end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        "#,
    )
    .exec()
    .unwrap();

    let got = call_lua(&lua, temp.path(), "fx.get_params", json!({"track_index": 0, "fx_index": 0}));
    assert_eq!(got["ok"], true, "{got}");
    let p0 = &got["data"]["params"][0];
    assert_eq!(p0["name"], "Gain");
    let v_round = p0["value"].as_f64().unwrap();
    assert!((v_round - 8.7).abs() < 1e-6, "value must be display units, got {v_round}");
    let norm0 = p0["normalized_value"].as_f64().unwrap();
    assert!((norm0 - 0.29).abs() < 1e-9);
    let raw0 = p0["raw_param_value"].as_f64().unwrap();
    assert!((raw0 - 0.29).abs() < 1e-9);
    assert_eq!(p0["param_min"], 0.0);
    assert_eq!(p0["param_max"], 1.0);

    // 1. Round-trip display-unit value back into fx_set_param.value: display unchanged.
    let rt1 = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 0, "param": 0, "value": p0["value"]}),
    );
    assert_eq!(rt1["ok"], true, "{rt1}");
    assert_eq!(rt1["data"]["verified"], true, "{rt1}");
    assert_eq!(rt1["data"]["success"], true);
    assert_eq!(rt1["data"]["display_after"], "+8.70 dB");
    let rv_after = rt1["data"]["value"].as_f64().unwrap();
    assert!((rv_after - 8.7).abs() < 1e-6);
    assert!(rt1["data"].get("warning").is_none());

    // 2. Round-trip normalized_value and raw_param_value (raw=true).
    let rt2 = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 0, "param": 0, "normalized_value": norm0}),
    );
    assert_eq!(rt2["data"]["display_after"], "+8.70 dB");
    let rt3 = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 0, "param": 0, "value": raw0, "raw": true}),
    );
    assert_eq!(rt3["data"]["display_after"], "+8.70 dB");

    // 3. Bare value 0.29 on a +8.7 dB gain param warns about display units vs normalized.
    let bare = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 0, "param": 0, "value": 0.29}),
    );
    assert_eq!(bare["data"]["verified"], true);
    assert!(bare["data"]["warning"].as_str().unwrap().contains("display units"));

    // Restore for filter checks unaffected.
    // 4. P1-3: plugin ignores writes -> verified=false AND data.success=false, bounded attempts.
    let stubborn = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 1, "param": 0, "value": 8.7}),
    );
    assert_eq!(stubborn["ok"], true, "{stubborn}");
    assert_eq!(stubborn["data"]["verified"], false);
    assert_eq!(stubborn["data"]["success"], false);
    assert_eq!(stubborn["data"]["exact"], false);
    assert_eq!(stubborn["data"]["error_code"], "PARAM_READBACK_MISMATCH");
    let attempts = stubborn["data"]["attempts"].as_i64().unwrap();
    assert!((1..=4).contains(&attempts), "{attempts}");

    // 5. P2-1 filters on fx.get_params.
    let by_idx = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0, "param_indices": [3, 0]}),
    );
    assert_eq!(by_idx["ok"], true, "{by_idx}");
    assert_eq!(by_idx["data"]["params"].as_array().unwrap().len(), 2);
    assert_eq!(by_idx["data"]["params"][0]["index"], 0);
    assert_eq!(by_idx["data"]["params"][1]["index"], 3);

    let by_name = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0, "name_contains": "output"}),
    );
    assert_eq!(by_name["data"]["params_shown"], 1);
    assert_eq!(by_name["data"]["params"][0]["index"], 3);

    let window = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0, "min_index": 2, "max_index": 4, "offset": 1}),
    );
    assert_eq!(window["data"]["params_shown"], 2);
    assert_eq!(window["data"]["params"][0]["index"], 3);
    assert_eq!(window["data"]["params"][1]["index"], 4);

    let bad_idx = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0, "param_indices": [99]}),
    );
    assert_eq!(bad_idx["ok"], false);

    // 6. script.run JSON module, real array serialization and return_count.
    let s = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({"code": "local arr = {1, 2, 3}; return { arr = arr, dict = { k = 1 }, dec = json.decode('[10,20]'), raw_type = type(json), enc = json.encode({ a = 2 }) }"}),
    );
    assert_eq!(s["ok"], true, "{s}");
    let rv = &s["data"]["return_value"];
    assert_eq!(rv["arr"], json!([1, 2, 3]));
    assert_eq!(rv["dict"], json!({"k": 1}));
    assert_eq!(rv["dec"], json!([10, 20]));
    assert_eq!(rv["raw_type"], "table");

    let multi = call_lua(&lua, temp.path(), "script.run", json!({"code": "return 11, 22"}));
    assert_eq!(multi["data"]["return_value"], 11);
    assert_eq!(multi["data"]["return_count"], 2);
}

#[test]
fn lua_track_freeze_start_queues_deferred_job_and_writes_status_file() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo_log, _command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        local tr = state.tracks[1]
        local tr_id = tr.id
        tr.I_FREEZECOUNT = 0
        tr.selected = false
        local item = { id = 91001, track_id = tr_id, D_POSITION = 0.0, D_LENGTH = 2.0, B_MUTE = 0.0 }
        reaper.CountTrackMediaItems = function(t) return t == tr_id and 1 or 0 end
        reaper.GetTrackMediaItem = function(t, ii) return (t == tr_id and ii == 0) and item.id or nil end
        reaper.GetMediaItemInfo_Value = function(_, k) return item[k] or 0.0 end
        reaper.GetActiveTake = function(_) return 7701 end
        reaper.TakeIsMIDI = function(_) return false end
        local old_defer = reaper.defer
        reaper.defer = function(f)
          if __capture_job_defer then
            __capture_job_defer = false
            __captured_job_fn = f
            return 1
          end
          return old_defer(f)
        end
        reaper.Main_OnCommand = function(cmd, _)
          if cmd == 41223 then
            for _, t in ipairs(state.tracks) do
              if t.selected then t.I_FREEZECOUNT = (t.I_FREEZECOUNT or 0) + 1 end
            end
          end
        end
        reaper.SetTrackSelected = function(id, sel)
          for _, t in ipairs(state.tracks) do if t.id == id then t.selected = sel end end
        end
        reaper.SetOnlyTrackSelected = function(id)
          for _, t in ipairs(state.tracks) do t.selected = (t.id == id) end
        end
        reaper.GetSelectedTrack = function(_, i)
          local n = 0
          for _, t in ipairs(state.tracks) do
            if t.selected then
              if n == i then return t.id end
              n = n + 1
            end
          end
          return nil
        end
        "#,
    )
    .exec()
    .unwrap();

    // Track 102 (index 1) selected initially to verify selection snapshot/restore.
    lua.load("__test_state.tracks[2].selected = true; __test_state.tracks[1].selected = false")
        .exec()
        .unwrap();

    let bad_id = call_lua(
        &lua,
        temp.path(),
        "track.freeze_start",
        json!({"job_id": "../bad", "track_index": 0, "allow_disk_write": true}),
    );
    assert_eq!(bad_id["ok"], false);

    let no_disk = call_lua(
        &lua,
        temp.path(),
        "track.freeze_start",
        json!({"job_id": "job-nodisk", "track_index": 0}),
    );
    assert_eq!(no_disk["ok"], false);
    assert!(!temp.path().join("jobs/job-nodisk.json").exists());

    lua.load("__capture_job_defer = true; __captured_job_fn = nil")
        .exec()
        .unwrap();
    let start = call_lua(
        &lua,
        temp.path(),
        "track.freeze_start",
        json!({"job_id": "job-async-1", "track_index": 0, "allow_disk_write": true}),
    );
    assert_eq!(start["ok"], true, "{start}");
    assert_eq!(start["data"]["started"], true);
    assert_eq!(start["data"]["state"], "queued");
    let fc_mid: i64 = lua
        .load("return __test_state.tracks[1].I_FREEZECOUNT")
        .eval()
        .unwrap();
    assert_eq!(fc_mid, 0, "job action must not run synchronously inside freeze_start");

    // Bridge loop still responds while job is queued.
    let ping = call_lua(&lua, temp.path(), "bridge.ping", json!({}));
    assert_eq!(ping["ok"], true);

    let job_path = temp.path().join("jobs/job-async-1.json");
    assert!(job_path.exists());
    lua.load("assert(type(__captured_job_fn) == 'function'); __captured_job_fn()")
        .exec()
        .unwrap();
    let job_val: Value =
        serde_json::from_str(&std::fs::read_to_string(&job_path).unwrap()).unwrap();
    assert_eq!(job_val["state"], "finished", "{job_val}");
    assert_eq!(job_val["verified"], true);
    assert_eq!(job_val["freeze_count_after"], 1);
    assert_eq!(job_val["selection_restored"], true);
    assert_eq!(job_val["selected_track_indices_after"], json!([1]));

    // Repeat freeze on already frozen track is instant-finished without deferring.
    lua.load("__capture_job_defer = false; __captured_job_fn = nil")
        .exec()
        .unwrap();
    let again = call_lua(
        &lua,
        temp.path(),
        "track.freeze_start",
        json!({"job_id": "job-async-2", "track_index": 0, "allow_disk_write": true}),
    );
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(again["data"]["state"], "finished");
    assert_eq!(again["data"]["already_done"], true);
}

#[test]
fn issue8_item_guid_resolution_and_item_get_all_totals() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local ig = {
          { id = 501, guid = "AAAAAAAA-1111-1111-1111-111111111111", D_POSITION = 10.0, D_LENGTH = 2.0, D_VOL = 1.0, B_MUTE = 0, D_FADEINLEN = 0, D_FADEOUTLEN = 0, I_CUSTOMCOLOR = 0 },
          { id = 502, guid = "BBBBBBBB-2222-2222-2222-222222222222", D_POSITION = 20.0, D_LENGTH = 2.0, D_VOL = 1.0, B_MUTE = 0, D_FADEINLEN = 0, D_FADEOUTLEN = 0, I_CUSTOMCOLOR = 0 },
          { id = 503, guid = "CCCCCCCC-3333-3333-3333-333333333333", D_POSITION = 30.0, D_LENGTH = 2.0, D_VOL = 1.0, B_MUTE = 0, D_FADEINLEN = 0, D_FADEOUTLEN = 0, I_CUSTOMCOLOR = 0 },
        }
        __ig = ig
        local function sort_ig() table.sort(ig, function(a, b) return a.D_POSITION < b.D_POSITION end) end
        local function find_ig(id) for _, it in ipairs(ig) do if it.id == id then return it end end end
        reaper.CountMediaItems = function() sort_ig(); return #ig end
        reaper.GetMediaItem = function(_, i) sort_ig(); local it = ig[i + 1]; return it and it.id or nil end
        reaper.GetItemStateChunk = function(id)
          local it = find_ig(id)
          return true, "<ITEM\n  IGUID {" .. (it and it.guid or "") .. "}\n>"
        end
        reaper.GetMediaItemInfo_Value = function(id, k) local it = find_ig(id); return it and it[k] or 0 end
        reaper.SetMediaItemInfo_Value = function(id, k, v) local it = find_ig(id); it[k] = v; sort_ig() end
        reaper.GetMediaItemTrack = function(_) return 101 end
        reaper.GetActiveTake = function(id) return id * 10 end
        reaper.GetTakeName = function(_) return "take" end
        reaper.GetMediaItemTakeInfo_Value = function() return 0 end
        reaper.TakeIsMIDI = function(_) return true end
        reaper.IsMediaItemSelected = function(_) return false end
        "#,
    )
    .exec()
    .unwrap();

    let g1 = "AAAAAAAA-1111-1111-1111-111111111111";
    let g2 = "BBBBBBBB-2222-2222-2222-222222222222";

    let list = call_lua(&lua, temp.path(), "item.get_all", json!({"max_results": 2}));
    assert_eq!(list["ok"], true, "{list}");
    assert_eq!(list["data"]["returned"], 2);
    assert_eq!(list["data"]["total_count"], 3);
    assert_eq!(list["data"]["total_items"], 3);
    assert_eq!(list["data"]["truncated"], true);
    assert_eq!(list["data"]["items"][0]["guid"], g1);

    let mv = call_lua(
        &lua,
        temp.path(),
        "item.move",
        json!({"item_index": 0, "new_position": 40.0}),
    );
    assert_eq!(mv["ok"], true, "{mv}");
    assert_eq!(mv["data"]["guid"], g1);
    assert_eq!(
        mv["data"]["index"], 2,
        "moved item global index should change: {mv}"
    );

    let mut_cmd = call_lua(
        &lua,
        temp.path(),
        "item.set_mute",
        json!({
            "item_index": 0, "item_guid": g1, "mute": true
        }),
    );
    assert_eq!(mut_cmd["ok"], true, "{mut_cmd}");
    assert_eq!(mut_cmd["data"]["guid"], g1);
    assert_eq!(mut_cmd["data"]["mute"], true);
    let mutes: (i64, i64) = lua.load("local f; for _, it in ipairs(__ig) do if it.guid == 'BBBBBBBB-2222-2222-2222-222222222222' then f = it.B_MUTE end end; return __ig[3].B_MUTE, f").eval().unwrap();
    assert_eq!(
        mutes.0, 1,
        "G1 (now index 2) muted via guid, not stale index 0"
    );
    assert_eq!(mutes.1, 0, "item at stale index 0 untouched");

    let by_alias = call_lua(
        &lua,
        temp.path(),
        "item.get_info",
        json!({"guid": "{bbbbbbbb-2222-2222-2222-222222222222}"}),
    );
    assert_eq!(by_alias["ok"], true, "{by_alias}");
    assert_eq!(by_alias["data"]["guid"], g2);
    assert_eq!(by_alias["data"]["index"], 0);

    let bad_guid = call_lua(
        &lua,
        temp.path(),
        "item.get_info",
        json!({"item_guid": "missing-guid"}),
    );
    assert_eq!(bad_guid["ok"], false);
    assert!(
        bad_guid["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Item not found for item_guid")
    );
}

#[test]
fn issue8_midi_insert_events_batch_beats_position_and_lane() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        local t = state.tracks[1]
        t.I_FREEMODE = 2
        t.I_NUMFIXEDLANES = 4
        local items = {}
        local next_id = 1000
        local function sort_items() table.sort(items, function(a, b) return a.pos < b.pos end) end
        local function find_it(id) for _, it in ipairs(items) do if it.id == id then return it end end end
        __mi = items
        reaper.CountMediaItems = function() sort_items(); return #items end
        reaper.GetMediaItem = function(_, i) sort_items(); local it = items[i + 1]; return it and it.id or nil end
        reaper.GetItemStateChunk = function(id) local it = find_it(id); return true, "<ITEM\n  IGUID {" .. it.guid .. "}\n>" end
        reaper.GetMediaItemTrack = function(_) return t.id end
        reaper.GetActiveTake = function(id) return id + 50 end
        reaper.TakeIsMIDI = function(_) return true end
        reaper.GetTakeName = function(_) return "MIDI" end
        reaper.GetMediaItemTakeInfo_Value = function() return 0 end
        reaper.IsMediaItemSelected = function() return false end
        reaper.GetMediaItemInfo_Value = function(id, k) local it = find_it(id); return (it and it[k]) or 0 end
        reaper.SetMediaItemInfo_Value = function(id, k, v) local it = find_it(id); it[k] = v; sort_items() end
        reaper.CreateNewMIDIItemInProj = function(_, pos, fin)
          next_id = next_id + 1
          local it = { id = next_id, guid = string.format("EEEEEEEE-0000-0000-0000-%012d", next_id), D_POSITION = pos, D_LENGTH = fin - pos, pos = pos, D_VOL = 1.0, B_MUTE = 0, D_FADEINLEN = 0, D_FADEOUTLEN = 0, I_CUSTOMCOLOR = 0, I_FIXEDLANE = 2 }
          items[#items + 1] = it
          sort_items()
          return it.id
        end
        reaper.TimeMap2_QNToTime = function(_, qn) return qn * (60.0 / 130.0) end
        reaper.TimeMap_timeToQN_abs = function(_, s) return s * (130.0 / 60.0) end
        reaper.MIDI_GetPPQPosFromProjQN = function(_, qn) return qn * 960 end
        reaper.MIDI_GetPPQPosFromProjTime = function(_, s) return s * (130.0 / 60.0) * 960 end
        reaper.MIDI_GetProjQNFromPPQPos = function(_, p) return p / 960 end
        reaper.GetMediaItemTake_Item = function(tk) return tk - 50 end
        reaper.MIDI_DisableSort = function() end
        reaper.MIDI_Sort = function() end
        reaper.ValidatePtr2 = function() return true end
        __notes = {}
        reaper.MIDI_InsertNote = function(tk, sel, mut, s, e, ch, p, v)
          __notes[#__notes + 1] = { tk = tk, s = s, e = e, ch = ch, p = p, v = v }
          return true
        end
        reaper.MIDI_CountEvts = function() return 0, #__notes, 0, 0 end
        "#,
    )
    .exec()
    .unwrap();

    let pos = 125.538461538462;
    let res = call_lua(
        &lua,
        temp.path(),
        "midi.insert_events_batch",
        json!({
            "track_index": 0, "position": pos, "length_beats": 32, "time_unit": "beats",
            "lane_index": 0,
            "events": [{"type": "note", "beat": 0, "pitch": 65, "velocity": 126, "duration": 0.42, "channel": 0}]
        }),
    );
    assert_eq!(res["ok"], true, "{res}");
    let d = &res["data"];
    assert_eq!(d["created_item"], true);
    assert!(
        (d["item_position"].as_f64().unwrap() - pos).abs() < 1e-9,
        "item_position={d}"
    );
    assert!((d["start"].as_f64().unwrap() - pos).abs() < 1e-9);
    assert!(
        (d["length"].as_f64().unwrap() - 32.0 * 60.0 / 130.0).abs() < 1e-9,
        "length={d}"
    );
    assert_eq!(d["lane_index"], 0);
    assert_eq!(d["notes_inserted"], 1);
    let guid_str = d["guid"].as_str().unwrap();
    assert!(
        guid_str.starts_with("EEEEEEEE-"),
        "expected item guid in response: {d}"
    );

    // start_beats / start_bar still work and lane out of range fails without creating item.
    let before_n: i64 = lua.load("return #__mi").eval().unwrap();
    let bad_lane = call_lua(
        &lua,
        temp.path(),
        "midi.insert_events_batch",
        json!({
            "track_index": 0, "start_beats": 8, "length_beats": 4, "time_unit": "beats",
            "lane_index": 99,
            "events": [{"type": "note", "beat": 0, "pitch": 60, "velocity": 100, "duration": 1, "channel": 0}]
        }),
    );
    assert_eq!(bad_lane["ok"], false);
    assert!(
        bad_lane["error"]["message"]
            .as_str()
            .unwrap()
            .contains("out of range")
    );
    let after_n: i64 = lua.load("return #__mi").eval().unwrap();
    assert_eq!(
        before_n, after_n,
        "failed lane validation must not create item"
    );

    let icm = call_lua(
        &lua,
        temp.path(),
        "item.create_midi",
        json!({"track_index": 0, "position": 30.0, "length": 4.0, "lane_index": 3}),
    );
    assert_eq!(icm["ok"], true, "{icm}");
    assert_eq!(icm["data"]["lane_index"], 3);
    assert_eq!(icm["data"]["item_position"], 30.0);

    let icm_wrong_track = call_lua(
        &lua,
        temp.path(),
        "item.create_midi",
        json!({"track_index": 1, "lane_index": 0}),
    );
    assert_eq!(icm_wrong_track["ok"], false);
    assert!(
        icm_wrong_track["error"]["message"]
            .as_str()
            .unwrap()
            .contains("I_FREEMODE=2")
    );
}

#[test]
fn issue8_reaper_api_list_query_case_insensitive_and_unknown_keys() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();

    let by_query = call_lua(
        &lua,
        temp.path(),
        "reaper.api_list",
        json!({"query": "GETMEDIATRACKINFO_VALUE"}),
    );
    assert_eq!(by_query["ok"], true, "{by_query}");
    assert!(by_query["data"]["matched"].as_i64().unwrap() >= 1);
    assert_eq!(
        by_query["data"]["methods"][0]["name"],
        "GetMediaTrackInfo_Value"
    );

    let freeze = call_lua(
        &lua,
        temp.path(),
        "reaper.api_list",
        json!({"query": "Freeze", "limit": 50}),
    );
    assert_eq!(freeze["ok"], true, "{freeze}");
    assert_eq!(
        freeze["data"]["matched"], 0,
        "query filter ignored or wrong: {freeze}"
    );
    assert_eq!(freeze["data"]["count"], 0);

    let track_q = call_lua(
        &lua,
        temp.path(),
        "reaper.api_list",
        json!({"query": "GetMediaTrackInfo", "limit": 50}),
    );
    assert!(
        track_q["data"]["matched"].as_i64().unwrap() >= 1,
        "{track_q}"
    );
    for m in track_q["data"]["methods"].as_array().unwrap() {
        let nm = m["name"].as_str().unwrap_or("").to_lowercase();
        assert!(nm.contains("getmediatrackinfo"), "non-matching method: {m}");
    }

    let bad_key = call_lua(
        &lua,
        temp.path(),
        "reaper.api_list",
        json!({"queyr": "Freeze"}),
    );
    assert_eq!(bad_key["ok"], false, "{bad_key}");
    assert!(
        bad_key["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown parameter")
    );
}

#[test]
fn issue8_script_run_quotes_and_error_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"reaper.GetMediaTrackInfo_Value = function(id, key)
          assert(type(key) == "string", "bad argument #2 to 'GetMediaTrackInfo_Value' (string expected, got nil)")
          if key == "I_FREEZECOUNT" then return 3 end
          return 0
        end"#,
    )
    .exec()
    .unwrap();

    let ok_res = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "for i = 0, 0 do\n  local tr = reaper.GetTrack(0, i)\n  local fc = reaper.GetMediaTrackInfo_Value(tr, \"I_FREEZECOUNT\")\n  return fc\nend"
        }),
    );
    assert_eq!(ok_res["ok"], true, "{ok_res}");
    assert_eq!(ok_res["data"]["return_value"], 3);

    let err_res = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "local x = 1\nlocal y = 2\nlocal z = 3\nerror('custom-boom-xyz', 0)"
        }),
    );
    assert_eq!(err_res["ok"], false);
    let msg = err_res["error"]["message"].as_str().unwrap();
    assert_eq!(
        msg.matches("custom-boom-xyz").count(),
        1,
        "error text duplicated: {msg}"
    );
    assert!(msg.contains("stack traceback:"), "{msg}");

    let hint_res = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "local a = 1\nlocal b = 2\nlocal c = 3\nreaper.GetMediaTrackInfo_Value(1, nil)"
        }),
    );
    let hmsg = hint_res["error"]["message"].as_str().unwrap_or("");
    assert!(
        hmsg.contains("long-bracket"),
        "expected quote hint in error: {hmsg}"
    );
}

#[test]
fn issue8_track_freeze_batch_async_and_dry_warnings() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        reaper.InsertTrackAtIndex(2, true)
        local trs = state.tracks
        trs[1].I_FREEZECOUNT = 0; trs[1].I_FOLDERDEPTH = 1; trs[1].I_SOLO = 1
        trs[2].I_FREEZECOUNT = 0; trs[2].I_FOLDERDEPTH = -1; trs[2].I_SOLO = 0
        trs[3].I_FREEZECOUNT = 1; trs[3].I_FOLDERDEPTH = 0; trs[3].I_SOLO = 0
        local titems = {}
        for i, tr in ipairs(trs) do
          titems[#titems + 1] = { id = 9000 + i, track_id = tr.id, D_LENGTH = 2.0, B_MUTE = 0.0 }
        end
        reaper.CountTrackMediaItems = function(tr)
          local n = 0
          for _, it in ipairs(titems) do if it.track_id == tr then n = n + 1 end end
          return n
        end
        reaper.GetTrackMediaItem = function(tr, ii)
          local n = 0
          for _, it in ipairs(titems) do
            if it.track_id == tr then if n == ii then return it.id end; n = n + 1 end
          end
          return nil
        end
        reaper.GetMediaItemInfo_Value = function(id, k)
          for _, it in ipairs(titems) do if it.id == id then return it[k] or 0.0 end end
          return 0.0
        end
        reaper.GetTrackNumSends = function(tr, cat) return tr == trs[2].id and 2 or 0 end
        reaper.GetActiveTake = function(id) return id + 10000 end
        reaper.TakeIsMIDI = function() return false end
        reaper.GetTrackName = function(id) local n = "t" for _, t in ipairs(trs) do if t.id == id then n = t.name or "trk" end end; return true, n end
        reaper.GetSelectedTrack = function(_, i)
          local n = 0
          for _, t in ipairs(state.tracks) do if t.selected then if n == i then return t.id end; n = n + 1 end end
          return nil
        end
        reaper.SetOnlyTrackSelected = function(id) for _, t in ipairs(state.tracks) do t.selected = (t.id == id) end end
        reaper.Main_OnCommand = function(cmd, _)
          if cmd == 41223 then
            for _, t in ipairs(state.tracks) do if t.selected then t.I_FREEZECOUNT = (t.I_FREEZECOUNT or 0) + 1 end end
          end
        end
        "#,
    )
    .exec()
    .unwrap();
    lua.load("__test_state.tracks[3].selected = true; __test_state.tracks[1].selected = false; __test_state.tracks[2].selected = false").exec().unwrap();

    let dry = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch",
        json!({
            "track_indices": [0, 1, 2], "dry_run": true
        }),
    );
    assert_eq!(dry["ok"], true, "{dry}");
    let rows = dry["data"]["results"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let r0 = rows.iter().find(|r| r["track_index"] == 0).unwrap();
    assert_eq!(r0["is_folder_parent"], true);
    assert!(r0["warnings"].as_array().unwrap().len() >= 2, "{r0}");
    let r1 = rows.iter().find(|r| r["track_index"] == 1).unwrap();
    assert_eq!(r1["folder_parent_index"], 0);
    assert_eq!(r1["outgoing_sends"], 2);
    assert_eq!(r1["solo_on_chain"], true);

    lua.load(
        r#"
        local loop_ref = __unified_test_deferred
        __job_q = {}
        reaper.defer = function(f)
          if f ~= loop_ref then __job_q[#__job_q + 1] = f else loop_ref = f end
        end
        "#,
    )
    .exec()
    .unwrap();
    let start = call_lua(
        &lua,
        temp.path(),
        "track.freeze_batch_start",
        json!({
            "job_id": "batch-async-test-1", "track_indices": [0, 1], "allow_disk_write": true
        }),
    );
    assert_eq!(start["ok"], true, "{start}");
    assert_eq!(start["data"]["state"], "queued");
    assert_eq!(start["data"]["total"], 2);

    let job_path = temp.path().join("jobs/batch-async-test-1.json");
    let j0: Value = serde_json::from_str(&fs::read_to_string(&job_path).unwrap()).unwrap();
    assert_eq!(j0["completed"], 0);
    assert_eq!(j0["newly_frozen"], 0);

    lua.load("local f = table.remove(__job_q, 1); assert(type(f) == 'function', 'expected queued step'); f()").exec().unwrap();
    let j1: Value = serde_json::from_str(&fs::read_to_string(&job_path).unwrap()).unwrap();
    assert_eq!(j1["completed"], 1, "{j1}");
    assert_eq!(j1["total"], 2);
    assert_eq!(j1["newly_frozen"], 1);
    assert_eq!(j1["state"], "rendering");
    assert_eq!(j1["current_track_index"], 0);

    lua.load("local f = table.remove(__job_q, 1); assert(type(f) == 'function', 'expected second queued step'); f()").exec().unwrap();
    let j2: Value = serde_json::from_str(&fs::read_to_string(&job_path).unwrap()).unwrap();
    assert_eq!(j2["state"], "finished", "{j2}");
    assert_eq!(j2["completed"], 2);
    assert_eq!(j2["newly_frozen"], 2);
    assert_eq!(j2["verified"], true);
    assert_eq!(j2["selection_restored"], true);
    assert_eq!(j2["results"].as_array().unwrap().len(), 2);

    let sel1: bool = lua
        .load("return __test_state.tracks[3].selected")
        .eval()
        .unwrap();
    assert!(
        sel1,
        "selection restored to originally selected track 2 after batch"
    );
}

#[test]
fn audit_fx_owner_and_fx_set_param_item_guid() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = item_mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        local it = state.items[1]
        it.chunk = "<ITEM" .. string.char(10) .. "  IGUID {AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE}" .. string.char(10) .. ">"
        __fx_target_item_id = it.id
        __fx_target_guid = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"
        reaper.TakeFX_GetCount = function() return 1 end
        reaper.TrackFX_GetCount = function() return 4 end
        "#,
    )
    .exec()
    .unwrap();

    // Only item_guid (no item_index, no track_index): fx.get_chunk resolves take FX owner (1 FX -> fx_index 1 out of range (1 FX)).
    let r = call_lua(&lua, temp.path(), "fx.get_chunk", json!({
        "item_guid": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE", "fx_index": 1
    }));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("(1 FX)"), "{r}");

    // Explicit wrong track_index is cross-checked against guid-resolved item track.
    let other_ti: i64 = lua.load("for i = 0, 10 do local t = reaper.GetTrack(0, i); if t and t ~= reaper.GetMediaItemTrack(__fx_target_item_id) then return i end end return -1").eval().unwrap();
    assert!(other_ti >= 0);
    let r2 = call_lua(&lua, temp.path(), "fx.get_chunk", json!({
        "item_guid": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE", "track_index": other_ti, "fx_index": 0
    }));
    assert_eq!(r2["ok"], false, "{r2}");
    assert!(r2["error"]["message"].as_str().unwrap().contains("belongs to track"), "{r2}");

    // fx.set_param with only item_guid uses take FX iface (take chain has 1 FX vs track chain 4).
    let sp = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "item_guid": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE", "fx_index": 50, "param": 0, "normalized_value": 0.5
    }));
    assert_eq!(sp["ok"], false, "{sp}");
    assert!(sp["error"]["message"].as_str().unwrap().contains("1"), "{sp}");
    assert!(!sp["error"]["message"].as_str().unwrap().contains("track_index"), "{sp}");

    // item.create_midi start_seconds alias and conflict validation.
    let ok_alias = call_lua(&lua, temp.path(), "item.create_midi", json!({"track_index": 0, "start_seconds": 7.5, "length": 2}));
    assert_eq!(ok_alias["ok"], true, "{ok_alias}");
    assert_eq!(ok_alias["data"]["position"], 7.5);
    assert_eq!(ok_alias["data"]["item_position"], 7.5);
    let bad_conflict = call_lua(&lua, temp.path(), "item.create_midi", json!({"track_index": 0, "position": 1.0, "start_seconds": 2.0}));
    assert_eq!(bad_conflict["ok"], false, "{bad_conflict}");
}

#[test]
fn audit_compose_and_drum_guid_targeting() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u) = comp_test_lua(temp.path());
    lua.load(
        r#"
        local it = __test_add_item(__test_comp_tracks[2], 0, 8, true)
        local tk = it.take
        for i = 0, 15 do
          local s = (i * 0.25) * 960
          __test_notes_by_take[tk][#(__test_notes_by_take[tk]) + 1] = { s = s, e = s + 90, ch = 0, pitch = 36, vel = 100 }
        end
        __test_target_item = it
        local orig_chunk = reaper.GetItemStateChunk
        reaper.GetItemStateChunk = function(id, a, b)
          if id == it.id or id == it then
            return true, "<ITEM" .. string.char(10) .. "  IGUID {99999999-8888-7777-6666-555555555555}" .. string.char(10) .. ">"
          end
          return orig_chunk(id, a, b)
        end
        __target_guid = "99999999-8888-7777-6666-555555555555"
        "#,
    )
    .exec()
    .unwrap();

    let count_before: i64 = lua.load("return reaper.CountMediaItems(0)").eval().unwrap();

    let ch = call_lua(&lua, temp.path(), "compose.chords", json!({
        "item_guid": "99999999-8888-7777-6666-555555555555", "chords": "Am, F, C, G", "base_octave": 4
    }));
    assert_eq!(ch["ok"], true, "{ch}");
    let count_mid: i64 = lua.load("return reaper.CountMediaItems(0)").eval().unwrap();
    assert_eq!(count_mid, count_before, "compose.chords with item_guid must edit existing item, not create a new one");

    let riff = call_lua(&lua, temp.path(), "riff.insert", json!({
        "item_guid": "99999999-8888-7777-6666-555555555555", "part": "bass", "bars_text": "x...m...5...h...", "key": "A minor"
    }));
    assert_eq!(riff["ok"], true, "{riff}");
    assert_eq!(riff["data"]["item_created"], false, "{riff}");
    let count_after_riff: i64 = lua.load("return reaper.CountMediaItems(0)").eval().unwrap();
    assert_eq!(count_after_riff, count_before);

    let hum = call_lua(&lua, temp.path(), "drum.humanize_take", json!({
        "item_guid": "99999999-8888-7777-6666-555555555555", "amount": 60, "seed": 7
    }));
    assert_eq!(hum["ok"], true, "{hum}");
    assert!(hum["data"]["notes_on_item"].as_i64().unwrap() > 0, "{hum}");
}

#[test]
fn audit_api_call_effective_mutating_flags_via_dry_run() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = item_mutation_lua(temp.path()).unwrap();

    let cases = [
        ("Master_GetTempo", json!([]), false),
        ("DB2SLIDER", json!([0.5]), false),
        ("TimeMap2_QNToTime", json!([1.0]), false),
        ("TakeIsMIDI", json!([0]), false),
        ("GetSet_LoopTimeRange", json!([false, true, 0, false]), false),
        ("GetSet_LoopTimeRange", json!([true, true, 0, false]), true),
        ("Track_GetPeakHoldDB", json!([0, 0, false]), false),
        ("Track_GetPeakHoldDB", json!([0, 0, true]), true),
        ("MIDIEditorFlagsForTrack", json!([0, false]), false),
        ("MIDIEditorFlagsForTrack", json!([0, true]), true),
    ];
    for (method, args, expected) in cases {
        let r = dry_run_lua(&lua, temp.path(), "reaper.api_call", json!({"method": method, "args": args}), "MCP: test");
        assert_eq!(r["ok"], true, "{method} dry_run failed: {r}");
        assert_eq!(r["data"]["mutating"], expected, "{method} expected mutating={expected}: {r}");
    }

    // Also verify pure read-only catalog listing includes the fixed pure methods.
    let listed = call_lua(&lua, temp.path(), "reaper.api_list", json!({"method": "Master_GetTempo"}));
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(listed["data"]["methods"][0]["mutating"], false);
}

#[test]
fn script_run_sandbox_hints_and_undo_options() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _undo_log, _cmd_log) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __test_undo_calls = { begin = 0, finish = 0, labels = {} }
        reaper.Undo_BeginBlock = function() __test_undo_calls.begin = __test_undo_calls.begin + 1 end
        reaper.Undo_EndBlock = function(label)
          __test_undo_calls.finish = __test_undo_calls.finish + 1
          __test_undo_calls.labels[#__test_undo_calls.labels + 1] = label
        end
        reaper.SetEditCurPos = function() error("bad argument #2 to 'SetEditCurPos' (number has no integer representation)", 2) end
        reaper.TrackFX_GetPinMappings = function() error("bad argument #4 to 'TrackFX_GetPinMappings' (number expected, got boolean)", 2) end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "reaper.SetEditCurPos(0, 12.34, false, false)",
            "suppress_undo": true
        }),
    );
    assert_eq!(r["ok"], false, "{r}");
    let msg = r["error"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("SetEditCurPos2(0,"), "{msg}");
    let (beg, fin): (i64, i64) = lua
        .load("return __test_undo_calls.begin, __test_undo_calls.finish")
        .eval()
        .unwrap();
    assert_eq!((beg, fin), (0, 0));

    let r2 = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "local tr = reaper.GetTrack(0, 0); return reaper.TrackFX_GetPinMappings(tr, 0, true, false)",
            "undo_label": "Custom Script Undo"
        }),
    );
    assert_eq!(r2["ok"], false, "{r2}");
    let msg2 = r2["error"]["message"].as_str().unwrap_or("");
    assert!(msg2.contains("returns (low32, high32)"), "{msg2}");
    let (beg2, fin2, label2): (i64, i64, String) = lua
        .load("return __test_undo_calls.begin, __test_undo_calls.finish, __test_undo_calls.labels[1] or ''")
        .eval()
        .unwrap();
    assert_eq!((beg2, fin2), (1, 1));
    assert_eq!(label2, "Custom Script Undo");
}

#[test]
fn item_will_play_reflects_fixed_lane_lane_plays_and_mute() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = item_mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local t = __test_state.tracks[1]
        t.I_FREEMODE = 2
        t.I_NUMFIXEDLANES = 2
        t.B_MUTE = 0
        t.C_ALLLANESPLAY = 2
        local it = __test_state.items[1]
        it.I_FIXEDLANE = 0
        it.C_LANEPLAYS = 2
        "#,
    )
    .exec()
    .unwrap();

    let get_will_play = || {
        let r = call_lua(&lua, temp.path(), "item.get_all", json!({"track_index": 0}));
        assert_eq!(r["ok"], true, "{r}");
        r["data"]["items"][0]["will_play"].as_bool().unwrap()
    };
    assert!(get_will_play());

    lua.load("__test_state.items[1].C_LANEPLAYS = 0").exec().unwrap();
    assert!(!get_will_play());
    lua.load("__test_state.items[1].C_LANEPLAYS = 1").exec().unwrap();
    assert!(get_will_play());
    lua.load("__test_state.tracks[1].C_ALLLANESPLAY = 0").exec().unwrap();
    assert!(!get_will_play());
    lua.load("__test_state.tracks[1].C_ALLLANESPLAY = 2; __test_state.items[1].C_LANEPLAYS = 2")
        .exec()
        .unwrap();
    lua.load("__test_state.items[1].B_MUTE = 1").exec().unwrap();
    assert!(!get_will_play());
    lua.load("__test_state.items[1].B_MUTE = 0; __test_state.tracks[1].B_MUTE = 1")
        .exec()
        .unwrap();
    assert!(!get_will_play());
}

#[test]
fn send_routing_diagram_exposes_pan_send_mode_and_channels() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local dest = 102
        reaper.GetTrackNumSends = function(track, cat)
          if track == 101 and cat == 0 then return 1 end
          return 0
        end
        reaper.GetTrackSendInfo_Value = function(track, cat, idx, key)
          local vals = {
            P_DESTTRACK = dest, D_VOL = 0.5, B_MUTE = 0, I_SENDMODE = 2,
            D_PAN = -0.25, I_SRCCHAN = 2, I_DSTCHAN = 4,
          }
          return vals[key]
        end
        "#,
    )
    .exec()
    .unwrap();
    let r = call_lua(&lua, temp.path(), "send.get_routing_diagram", json!({}));
    assert_eq!(r["ok"], true, "{r}");
    let s = &r["data"]["tracks"][0]["sends"][0];
    assert_eq!(s["dest_track_index"], 1, "{s}");
    assert_eq!(s["send_mode"], "pre_fader_pre_fx", "{s}");
    assert_eq!(s["send_mode_raw"], 2, "{s}");
    assert_eq!(s["pan"], -0.25, "{s}");
    assert_eq!(s["src_chan"], 2, "{s}");
    assert_eq!(s["dest_chan"], 4, "{s}");
}

#[test]
fn render_project_track_indices_keeps_folder_ancestors_unmuted_and_restores_solos() {
    let temp = tempfile::tempdir().unwrap();
    let root_str = temp.path().to_string_lossy().replace('\\', "/");
    let (lua, _u, _c) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        table.insert(state.tracks, { id = 103, name = "Kid", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
          I_SOLO = 0.0, I_FOLDERDEPTH = -1.0, selected = false })
        state.tracks[1].I_FOLDERDEPTH = 1
        state.tracks[1].B_MUTE = 0
        state.tracks[2].B_MUTE = 0
        state.tracks[2].I_SOLO = 1
        state.tracks[3].B_MUTE = 1

        state.rcfg_num = {
          RENDER_SETTINGS = 0, RENDER_BOUNDSFLAG = 1, RENDER_STARTPOS = 0.0, RENDER_ENDPOS = 10.0,
          RENDER_ADDTOPROJ = 0, RENDER_NORMALIZE = 0, RENDER_DELAY = 0.0, PROJECT_SRATE = 48000,
        }
        state.rcfg_str = { RENDER_FILE = "orig_dir", RENDER_PATTERN = "orig_pat", RENDER_FORMAT = "evaw" }
        reaper.GetSetProjectInfo = function(_, key, value, set)
          if set then state.rcfg_num[key] = value end
          return state.rcfg_num[key] or 0
        end
        reaper.GetSetProjectInfo_String = function(_, key, value, set)
          if key == "RENDER_TARGETS" then
            return true, (state.rcfg_str.RENDER_FILE or "") .. "/" .. (state.rcfg_str.RENDER_PATTERN or "") .. ".wav"
          end
          if set then state.rcfg_str[key] = value return true end
          return true, state.rcfg_str[key] or ""
        end
        reaper.ValidatePtr2 = function() return true end
        reaper.GetProjectLength = function() return 10.0 end
        reaper.UpdateArrange = function() end
        reaper.Main_OnCommand = function(cmd, _)
          assert(cmd == 42230, "unexpected command " .. tostring(cmd))
          __test_render_observed = {
            t0_mute = state.tracks[1].B_MUTE, t1_mute = state.tracks[2].B_MUTE, t2_mute = state.tracks[3].B_MUTE,
            t0_solo = state.tracks[1].I_SOLO, t1_solo = state.tracks[2].I_SOLO, t2_solo = state.tracks[3].I_SOLO,
          }
          local dir = state.rcfg_str.RENDER_FILE or ""
          local pat = state.rcfg_str.RENDER_PATTERN or ""
          local f = assert(io.open(dir .. "/" .. pat .. ".wav", "wb"))
          f:write("RENDERED-AUDIO-BYTES")
          f:close()
        end
        reaper.PCM_Source_CreateFromFile = function(path)
          local f = io.open(path, "rb")
          if not f then return nil end
          f:close()
          return { path = path }
        end
        reaper.CalculateNormalization = function() return 10 ^ (9 / 20) end
        reaper.PCM_Source_Destroy = function() end
        reaper.GetMediaSourceFileName = function() return nil end
        "#,
    )
    .exec()
    .unwrap();

    let out = format!("{root_str}/bus_kid.wav");
    let r = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({"output_path": out, "track_indices": [1]}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["track_solo_states_changed"], 1, "{r}");

    let observed: (i64, i64, i64, i64, i64, i64) = lua
        .load(
            "local o = __test_render_observed; return o.t0_mute, o.t1_mute, o.t2_mute, o.t0_solo, o.t1_solo, o.t2_solo",
        )
        .eval()
        .unwrap();
    assert_eq!(
        observed,
        (0, 0, 1, 0, 2, 0),
        "included child (1) must have Solo-In-Place I_SOLO=2 and B_MUTE=0 during render, folder parent unmuted, unrelated track I_SOLO=0 and original mute preserved"
    );

    let after: (i64, i64, i64, i64, i64, i64) = lua
        .load("local s = __test_state.tracks; return s[1].B_MUTE, s[2].B_MUTE, s[3].B_MUTE, s[1].I_SOLO, s[2].I_SOLO, s[3].I_SOLO")
        .eval()
        .unwrap();
    assert_eq!(
        after,
        (0, 0, 1, 0, 1, 0),
        "original mute and solo states restored after render"
    );

    let conflict = call_lua(
        &lua,
        temp.path(),
        "render.project",
        json!({"output_path": format!("{root_str}/conflict.wav"), "track_indices": [1], "solo_tracks": [1]}),
    );
    assert_eq!(conflict["ok"], false, "{conflict}");
}

// ========================= Issue #14 / #17 / #18 bridge tests =========================

const FIXED_LANE_ITEM_MOCK: &str = r#"
local tracks = {
  { name = "Vocal 1", vals = { IP_TRACKNUMBER = 1, I_FREEMODE = 2, I_NUMFIXEDLANES = 3, B_MUTE = 0, C_ALLLANESPLAY = 2, D_VOL = 1.0, D_PAN = 0 } },
  { name = "Vocal 2", vals = { IP_TRACKNUMBER = 2, I_FREEMODE = 2, I_NUMFIXEDLANES = 2, B_MUTE = 0, C_ALLLANESPLAY = 1, D_VOL = 1.0, D_PAN = 0 } },
  { name = "Plain", vals = { IP_TRACKNUMBER = 3, I_FREEMODE = 0, I_NUMFIXEDLANES = 0, B_MUTE = 0, D_VOL = 1.0, D_PAN = 0 } },
}
local all_items = {}
local order = {}
local guid_counter = 0
local chunk_soff = 0
local gen_counter = 0

local function reindex()
  order = {}
  for _, tr in ipairs(tracks) do
    local n = 0
    for _, it in ipairs(all_items) do
      if it.tr == tr then n = n + 1; it.IP_ITEMNUMBER = n end
    end
  end
  for _, tr in ipairs(tracks) do
    for _, it in ipairs(all_items) do if it.tr == tr then order[#order + 1] = it end end
  end
end

local function make_item(tr, pos, len, lane, soff, lplays)
  guid_counter = guid_counter + 1
  local g = string.format("11111111-0000-0000-0000-%012X", guid_counter)
  local it = { tr = tr, D_POSITION = pos, D_LENGTH = len, D_VOL = 1.0, B_MUTE = 0, D_FADEINLEN = 0.1, D_FADEOUTLEN = 0.1, I_CUSTOMCOLOR = 0, guid = g }
  if lane ~= nil then it.I_FIXEDLANE = lane end
  if lplays ~= nil then it.C_LANEPLAYS = lplays end
  it.take = { D_STARTOFFS = soff or 0, D_PITCH = 0, D_PLAYRATE = 1, name = "take-" .. guid_counter }
  all_items[#all_items + 1] = it
  reindex()
  return it
end

reaper.CountTracks = function(_) return #tracks end
reaper.GetTrack = function(_, idx) return tracks[idx + 1] end
reaper.GetTrackName = function(tr) return tr.name end
reaper.GetMediaTrackInfo_Value = function(tr, k) return tr.vals[k] or 0 end
reaper.SetMediaTrackInfo_Value = function(tr, k, v) tr.vals[k] = v end
reaper.GetSetMediaTrackInfo_String = function(tr, k, v, set) if set then tr.name = v end return true, tr.name end
reaper.IsTrackSelected = function() return false end
reaper.TrackFX_GetCount = function() return 0 end
reaper.GetTrackNumSends = function() return 0 end
reaper.GetTrackAutomationMode = function() return 0 end
reaper.GetTrackStateChunk = function() return true, "" end
reaper.ColorFromNative = function() return 0, 0, 0 end
reaper.GetMasterTrack = function() return { vals = { IP_TRACKNUMBER = 0, D_VOL = 1.0 }, name = "Master" } end
reaper.UpdateArrange = function() end
reaper.PreventUIRefresh = function() end
reaper.Undo_BeginBlock = function() end
reaper.Undo_EndBlock = function() end
reaper.Undo_OnStateChangeEx2 = function() end
reaper.UpdateItemInProject = function() end
reaper.ValidatePtr2 = function(_, it) for _, x in ipairs(all_items) do if x == it then return true end end return false end

reaper.CountMediaItems = function() return #order end
reaper.GetMediaItem = function(_, idx) return order[idx + 1] end
reaper.GetMediaItemTrack = function(it) return it.tr end
reaper.CountTrackMediaItems = function(tr) local n = 0 for _, it in ipairs(all_items) do if it.tr == tr then n = n + 1 end end return n end
reaper.GetTrackMediaItem = function(tr, i)
  local n = 0
  for _, it in ipairs(all_items) do
    if it.tr == tr then if n == i then return it end n = n + 1 end
  end
  return nil
end
reaper.GetMediaItemInfo_Value = function(it, k)
  if k == "IP_ITEMNUMBER" then return it.IP_ITEMNUMBER or 1 end
  return it[k]
end
reaper.SetMediaItemInfo_Value = function(it, k, v) it[k] = v end
reaper.IsMediaItemSelected = function() return false end
reaper.GetItemStateChunk = function(it)
  chunk_soff = (it.take and it.take.D_STARTOFFS) or 0
  return true, "<ITEM\nIGUID {" .. it.guid .. "}\n>"
end
reaper.genGuid = function()
  gen_counter = gen_counter + 1
  return string.format("{F0000000-0000-0000-0000-%012X}", gen_counter)
end
reaper.SetItemStateChunk = function(clone, chunk)
  local g = chunk:match("IGUID%s+(%b{})")
  if g then clone.guid = (g:gsub("[{}]", "")):upper() end
  clone.take.D_STARTOFFS = chunk_soff
  return true
end
reaper.GetActiveTake = function(it) return it.take end
reaper.GetTakeName = function(tk) return tk.name end
reaper.TakeIsMIDI = function() return true end
reaper.GetMediaItemTakeInfo_Value = function(tk, k) return tk[k] or 0 end
reaper.SetMediaItemTakeInfo_Value = function(tk, k, v) tk[k] = v end
reaper.GetMediaItemTake_Source = function() return nil end
reaper.AddMediaItemToTrack = function(tr)
  return make_item(tr, 0.0, 1.0, nil, 0.0, nil)
end
reaper.DeleteTrackMediaItem = function(_, it)
  for i, x in ipairs(all_items) do if x == it then table.remove(all_items, i) break end end
  reindex()
  return true
end
reaper.MoveMediaItemToTrack = function(it, dest) it.tr = dest reindex() return true end
reaper.SplitMediaItem = function(it, at)
  local endp = it.D_POSITION + it.D_LENGTH
  if at <= it.D_POSITION or at >= endp then return nil end
  local right = make_item(it.tr, at, endp - at, it.I_FIXEDLANE, (it.take.D_STARTOFFS or 0) + (at - it.D_POSITION), it.C_LANEPLAYS)
  right.take.name = it.take.name
  right.B_MUTE = it.B_MUTE
  it.D_LENGTH = at - it.D_POSITION
  reindex()
  return right
end
reaper.AddTakeToMediaItem = function(it)
  it.take = { D_STARTOFFS = 0, D_PITCH = 0, D_PLAYRATE = 1, name = "new take" }
  return it.take
end
reaper.SetMediaItemTake_Source = function() end
reaper.PCM_Source_CreateFromFile = function() return { len = 5.0 } end
reaper.GetMediaSourceLength = function(src) return src.len, false end
reaper.PCM_Source_Destroy = function() end
reaper.TimeMap2_timeToQN = function(_, t) return t end
reaper.TimeMap2_QNToTime = function(_, q) return q end
reaper.GetSetMediaItemTakeInfo_String = function(tk, _, v, set) if set then tk.name = v end return true, tk.name end

-- Items: tr1 lane 0 (pos 1, len 2, soff 0.5), tr1 lane 1 (pos 10, len 4, soff 0), tr2 lane 0 (pos 5, len 3), tr3 non-fixed (pos 2, len 3)
local ia = make_item(tracks[1], 1.0, 2.0, 0, 0.5, 1)
local ib = make_item(tracks[1], 10.0, 4.0, 1, 0.0, 1)
local ic = make_item(tracks[2], 5.0, 3.0, 0, 0.0, 1)
local id_item = make_item(tracks[3], 2.0, 3.0, nil, 0.0, nil)
_G.__items = { a = ia, b = ib, c = ic, d = id_item }
_G.__tracks = tracks
_G.__reset_items = function() all_items = {}; order = {}; end
_G.__make_item = make_item
reindex()
"#;

#[test]
fn lua_item_fixed_lane_offset_lane_and_batch_dry_run() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(FIXED_LANE_ITEM_MOCK).exec().unwrap();

    // item.move + start_offset readback via item_guid (on raw bridge).
    let mv = call_lua(
        &lua,
        temp.path(),
        "item.move",
        json!({"item_guid": "11111111-0000-0000-0000-000000000001", "new_position": 4.5, "start_offset": 1.75}),
    );
    assert_eq!(mv["ok"], true, "{mv}");
    assert_eq!(mv["data"]["position"], 4.5, "{mv}");
    assert_eq!(mv["data"]["source_offset"], 1.75, "{mv}");
    assert_eq!(mv["data"]["guid"], "11111111-0000-0000-0000-000000000001");

    let sl = call_lua(
        &lua,
        temp.path(),
        "item.set_length",
        json!({"item_index": 0, "length": 3.0, "start_offset": 2.25}),
    );
    assert_eq!(sl["ok"], true, "{sl}");
    assert_eq!(sl["data"]["length"], 3.0);
    assert_eq!(sl["data"]["source_offset"], 2.25);

    // item.get_all / item.get_info expose source_offset.
    let info = call_lua(&lua, temp.path(), "item.get_info", json!({"item_index": 0}));
    assert_eq!(info["data"]["source_offset"], 2.25, "{info}");

    // item.duplicate with lane_index onto fixed lane, validated against lane count.
    let dup_bad = call_lua(
        &lua,
        temp.path(),
        "item.duplicate",
        json!({"item_index": 0, "count": 1, "lane_index": 3}),
    );
    assert_eq!(dup_bad["ok"], false, "{dup_bad}");
    let dup_ok = call_lua(
        &lua,
        temp.path(),
        "item.duplicate",
        json!({"item_index": 0, "count": 2, "lane_index": 2}),
    );
    assert_eq!(dup_ok["ok"], true, "{dup_ok}");
    assert_eq!(dup_ok["data"]["copies_created"], 2);
    for c in dup_ok["data"]["clones"].as_array().unwrap() {
        assert_eq!(c["lane_index"], 2, "{dup_ok}");
        assert!(c["guid"].as_str().unwrap().starts_with("F0000000"), "{c}");
    }

    // item.insert_media with lane_index (and invalid lane rejected on dry run).
    let im = call_lua(
        &lua,
        temp.path(),
        "item.insert_media",
        json!({"track_index": 0, "path": "C:/media/file.wav", "position": 20.0, "lane_index": 1}),
    );
    assert_eq!(im["ok"], true, "{im}");
    assert_eq!(im["data"]["lane_index"], 1, "{im}");
    let im_bad = dry_run_lua(
        &lua,
        temp.path(),
        "item.insert_media",
        json!({"track_index": 2, "path": "C:/media/file.wav", "lane_index": 0}),
        "MCP: test",
    );
    assert_eq!(im_bad["ok"], false, "lane_index on non-fixed track must fail even in dry run: {im_bad}");

    let guid_a = lua.load("return __items.a.guid").eval::<String>().unwrap();
    let guid_b = lua.load("return __items.b.guid").eval::<String>().unwrap();
    let guid_c = lua.load("return __items.c.guid").eval::<String>().unwrap();
    let guid_d = lua.load("return __items.d.guid").eval::<String>().unwrap();

    let bad_dry = dry_run_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({"entries": [{"item_guid": guid_a, "volume_db": -2.0}, {"item_guid": guid_d, "lane_index": 0}]}),
        "MCP: batch",
    );
    assert_eq!(bad_dry["ok"], false, "{bad_dry}");
    assert_eq!(bad_dry["error"]["code"], "BATCH_VALIDATION_FAILED");
    assert_eq!(bad_dry["error"]["details"]["dry_run"], true);
    assert_eq!(lua.load("return reaper.GetMediaItemInfo_Value(__items.a, 'D_POSITION')").eval::<f64>().unwrap(), 4.5);

    let dry = dry_run_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({
            "entries": [
                {"item_guid": guid_b, "position": 30.0, "start_offset": 0.75, "lane_index": 2},
                {"item_guid": guid_c, "duplicate": true, "duplicate_track": 1, "lane_index": 1, "start_offset": 1.2, "spacing_sec": 5.0},
                {"item_guid": guid_a, "move_to_track": 1},
                {"item_guid": guid_d, "delete": true}
            ]
        }),
        "MCP: batch",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    let d = &dry["data"];
    assert_eq!(d["dry_run"], true);
    assert_eq!(d["move_count"], 1, "{d}");
    assert_eq!(d["duplicate_count"], 1, "{d}");
    assert_eq!(d["delete_count"], 1, "{d}");
    let edits = d["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{d}");
    assert_eq!(edits[0]["after"]["position"], 30.0);
    assert_eq!(edits[0]["after"]["start_offset"], 0.75);
    assert_eq!(edits[0]["after"]["lane_index"], 2);
    assert_eq!(d["moves"][0]["to_track_index"], 1);
    assert_eq!(d["duplicates"][0]["track_index"], 1);
    assert_eq!(d["duplicates"][0]["lane_index"], 1);
    assert_eq!(d["duplicates"][0]["start_offset"], 1.2);
    assert_eq!(d["deletes"][0]["item_guid"], guid_d);
    assert_eq!(d["deletes"][0]["length"], 3.0);
    assert_eq!(lua.load("return reaper.GetMediaItemInfo_Value(__items.b, 'D_POSITION')").eval::<f64>().unwrap(), 10.0);

    let live = call_lua(
        &lua,
        temp.path(),
        "item.apply_batch",
        json!({
            "entries": [
                {"item_guid": guid_b, "move_to_track": 1, "lane_index": 1, "start_offset": 0.4},
                {"item_guid": guid_c, "duplicate": true, "duplicate_track": 1, "lane_index": 1, "start_offset": 1.2, "spacing_sec": 5.0}
            ]
        }),
    );
    assert_eq!(live["ok"], true, "{live}");
    let lane_b = lua.load("return reaper.GetMediaItemInfo_Value(__items.b, 'I_FIXEDLANE')").eval::<i64>().unwrap();
    assert_eq!(lane_b, 1, "lane_index applied after move_to_track on destination track");
    let on_dest_tr = lua.load("return reaper.GetMediaItemTrack(__items.b) == __tracks[2]").eval::<bool>().unwrap();
    assert!(on_dest_tr, "item b moved to track index 1");
    let src_soff_b = lua.load("return __items.b.take.D_STARTOFFS").eval::<f64>().unwrap();
    assert_eq!(src_soff_b, 0.4);
    let clones = live["data"]["clones"].as_array().unwrap();
    assert_eq!(clones.len(), 1);
    assert_eq!(clones[0]["lane_index"], 1, "{live}");
}

#[test]
fn lua_item_delete_in_range_lane_playing_trim_and_rich_dry_run() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(FIXED_LANE_ITEM_MOCK).exec().unwrap();
    lua.load(
        r#"
        __reset_items()
        local tr1 = __tracks[1]
        __make_item(tr1, 5.0, 10.0, 0, 0.0, 1)
        __make_item(tr1, 10.0, 5.0, 0, 0.0, 1)
        __make_item(tr1, 18.0, 6.0, 0, 0.0, 1)
        __make_item(tr1, 8.0, 14.0, 0, 0.0, 1)
        __make_item(tr1, 10.0, 10.0, 1, 0.0, 1)
        local f = __make_item(tr1, 10.0, 10.0, 0, 0.0, 1)
        f.B_MUTE = 1
        __make_item(tr1, 10.0, 10.0, 0, 0.0, 0)
        "#,
    )
    .exec()
    .unwrap();

    let dry = dry_run_lua(
        &lua,
        temp.path(),
        "item.delete_in_range",
        json!({
            "track_index": 0, "start_time": 10.0, "end_time": 20.0,
            "lanes": [0], "only_playing": true, "trim_boundary_items": true,
        }),
        "MCP: del-range",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    let d = &dry["data"];
    assert_eq!(d["would_remove_count"], 4, "{d}");
    assert_eq!(d["boundary_items_count"], 3, "{d}");
    assert_eq!(d["trim_boundary_items"], true);
    let items = d["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{d}");
    for it in items {
        assert!(it["guid"].is_string() && !it["guid"].as_str().unwrap().is_empty(), "{it}");
        assert!(it["position"].is_number() && it["length"].is_number());
        assert_eq!(it["lane_index"], 0);
        assert!(it["take_name"].is_string());
        assert!(it["item_index"].is_number());
    }
    let cnt_track = lua.load("return reaper.CountTrackMediaItems(__tracks[1])").eval::<i64>().unwrap();
    assert_eq!(cnt_track, 7);

    let live = call_lua(
        &lua,
        temp.path(),
        "item.delete_in_range",
        json!({
            "track_index": 0, "start_time": 10.0, "end_time": 20.0,
            "lanes": [0], "only_playing": true, "mode": "trim_to_range",
        }),
    );
    assert_eq!(live["ok"], true, "{live}");
    assert_eq!(live["data"]["removed_count"], 4, "{live}");
    assert_eq!(live["data"]["trimmed_boundary_count"], 3, "{live}");
    assert_eq!(live["data"]["partial"], false);

    lua.load(
        r#"
        __check_pieces = {}
        for i = 0, reaper.CountTrackMediaItems(__tracks[1]) - 1 do
          local it = reaper.GetTrackMediaItem(__tracks[1], i)
          if it.I_FIXEDLANE == 0 and it.B_MUTE == 0 and it.C_LANEPLAYS ~= 0 then
            __check_pieces[#__check_pieces + 1] = { it.D_POSITION, it.D_LENGTH }
          end
        end
        table.sort(__check_pieces, function(a, b) if a[1] ~= b[1] then return a[1] < b[1] end return a[2] < b[2] end)
        "#,
    )
    .exec()
    .unwrap();
    let mut got: Vec<(f64, f64)> = lua
        .load("return __check_pieces")
        .eval::<mlua::Table>()
        .unwrap()
        .pairs()
        .map(|kv: mlua::Result<(mlua::Value, mlua::Table)>| {
            let (_, t) = kv.unwrap();
            (t.get::<f64>(1).unwrap(), t.get::<f64>(2).unwrap())
        })
        .collect();
    got.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    assert_eq!(
        got,
        vec![(5.0, 5.0), (8.0, 2.0), (20.0, 2.0), (20.0, 4.0)],
        "trimmed pieces mismatch: {got:?}"
    );

    let special_alive: i64 = lua
        .load("local n = 0 for i = 0, reaper.CountTrackMediaItems(__tracks[1]) - 1 do local it = reaper.GetTrackMediaItem(__tracks[1], i) if it.D_POSITION == 10.0 and it.D_LENGTH == 10.0 then n = n + 1 end end return n")
        .eval()
        .unwrap();
    assert_eq!(special_alive, 3, "lane 1 item, muted item and non-playing lane item must survive");

    let del_lane1 = call_lua(
        &lua,
        temp.path(),
        "item.delete_in_range",
        json!({"track_index": 0, "start_time": 15.0, "end_time": 16.0, "lanes": [1]}),
    );
    assert_eq!(del_lane1["ok"], true, "{del_lane1}");
    assert_eq!(del_lane1["data"]["removed_count"], 1, "{del_lane1}");
}

const MARKER_MOCK_FOR_DRY: &str = r##"
        local state = __test_state
        reaper.GetMasterTrack = function(_) return 102 end
        state.markers_list = {}
        state.next_marker_number = 1
        state.tempo_markers = {
          { time = 0.0, measure = 0, beat = 0.0, bpm = 120.0, n = 4, d = 4, lin = false },
        }

        local function sorted_marker_refs()
          local copy = {}
          for i, m in ipairs(state.markers_list) do copy[i] = m end
          table.sort(copy, function(a, b)
            if a.pos ~= b.pos then return a.pos < b.pos end
            return a.num < b.num
          end)
          return copy
        end

        reaper.CountProjectMarkers = function(_) return #state.markers_list end
        reaper.EnumProjectMarkers3 = function(_, index)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false, false, 0, 0, "", 0, 0 end
          return true, m.is_region, m.pos, m.rgnend, m.name, m.num, m.color
        end
        reaper.AddProjectMarker2 = function(_, isrgn, pos, rgnend, name, _, color)
          local num = state.next_marker_number
          state.next_marker_number = num + 1
          table.insert(state.markers_list, { is_region = isrgn, pos = pos, rgnend = rgnend, name = name, num = num, color = color })
          __test_command("marker_add")
          return num
        end
        reaper.SetProjectMarkerByIndex2 = function(_, index, isrgn, pos, rgnend, num, name, color)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false end
          m.is_region, m.pos, m.rgnend, m.num, m.name, m.color = isrgn, pos, rgnend, num, name, color
          __test_command("marker_edit")
          return true
        end
        reaper.DeleteProjectMarkerByIndex = function(_, index)
          local m = sorted_marker_refs()[index + 1]
          if not m then return false end
          for i, item in ipairs(state.markers_list) do
            if item == m then table.remove(state.markers_list, i) break end
          end
          __test_command("marker_delete")
          return true
        end

        reaper.CountTempoTimeSigMarkers = function(_) return #state.tempo_markers end
        reaper.GetTempoTimeSigMarker = function(_, index)
          local m = state.tempo_markers[index + 1]
          if not m then return false, 0, 0, 0, 0, 0, 0, false end
          return true, m.time, m.measure or 0, m.beat or 0.0, m.bpm, m.n, m.d, m.lin
        end
        reaper.SetTempoTimeSigMarker = function(_, ptidx, timepos, measurepos, beatpos, bpm, n, d, lin)
          if ptidx == -1 then
            local t = timepos >= 0 and timepos or (measurepos * 8.0 + (beatpos or 0) * 2.0)
            local measure = measurepos >= 0 and measurepos or math.floor(t / 8.0)
            table.insert(state.tempo_markers, { time = t, measure = measure, beat = 0.0, bpm = bpm, n = n, d = d, lin = lin })
            table.sort(state.tempo_markers, function(a, b) return a.time < b.time end)
          else
            local m = state.tempo_markers[ptidx + 1]
            if not m then return false end
            m.time = timepos >= 0 and timepos or m.time
            m.bpm, m.n, m.d, m.lin = bpm, n, d, lin
          end
          if bpm and bpm > 0 then
            state.bpm = bpm
            for _, item in ipairs(state.test_audio_items) do
              if item.pos >= timepos - 1e-6 then
                item.pos = item.pos + 1.0
                item.len = item.len * 1.25
                item.rates[0] = item.rates[0] * 1.25
              end
            end
            for _, item in ipairs(state.test_midi_items) do
              if item.pos >= timepos - 1e-6 then item.pos = item.pos + 2.0 end
            end
          end
          __test_command("tempo_set")
          return true
        end
        reaper.DeleteTempoTimeSigMarker = function(_, index)
          if not state.tempo_markers[index + 1] then return false end
          if index == 0 and #state.tempo_markers > 1 then
            __test_command("tempo_delete_noop0")
            return true
          end
          table.remove(state.tempo_markers, index + 1)
          __test_command("tempo_delete")
          return true
        end
        reaper.TimeMap2_beatsToTime = function(_, beats, measure)
          return (measure or 0) * 8.0 + beats * 2.0
        end
        reaper.TimeMap2_timeToBeats = function(_, t)
          local total_beats = t / 2.0
          local m = math.floor(total_beats / 4)
          return total_beats - m * 4, m
        end
        reaper.TimeMap_GetTimeSigAtTime = function(_, t)
          local bpm = 120.0
          for _, m in ipairs(state.tempo_markers) do
            if m.time <= t and m.bpm > 0 then bpm = m.bpm end
          end
          return 4, 4, bpm
        end

        state.item_handles = {}
        local function add_mock_item(track_id, pos, len, midi)
          local h = {}
          local rec = { handle = h, track_id = track_id, pos = pos, len = len, rates = { [0] = 1.0 }, midi = midi }
          state.item_handles[#state.item_handles + 1] = { handle = h, rec = rec }
          if midi then
            state.test_midi_items = state.test_midi_items or {}
            table.insert(state.test_midi_items, rec)
          else
            state.test_audio_items = state.test_audio_items or {}
            table.insert(state.test_audio_items, rec)
          end
        end
        state.test_audio_items, state.test_midi_items = {}, {}
        add_mock_item(101, 20.0, 4.0, false)
        add_mock_item(101, 24.0, 4.0, true)

        reaper.CountTrackMediaItems = function(id) return id == 101 and 2 or 0 end
        reaper.GetTrackMediaItem = function(id, ii)
          if id ~= 101 then return nil end
          return state.item_handles[ii + 1].handle
        end
        local function rec_of(it)
          for _, entry in ipairs(state.item_handles) do
            if entry.handle == it then return entry.rec end
          end
        end
        reaper.GetActiveTake = function(it) return it end
        reaper.CountTakes = function(_) return 1 end
        reaper.GetTake = function(it, k) return k == 0 and it or nil end
        reaper.GetMediaItemInfo_Value = function(it, key)
          local r = rec_of(it)
          return key == "D_POSITION" and r.pos or r.len
        end
        reaper.SetMediaItemInfo_Value = function(it, key, value)
          local r = rec_of(it)
          if key == "D_POSITION" then r.pos = value else r.len = value end
        end
        reaper.GetMediaItemTakeInfo_Value = function(it, _) return rec_of(it).rates[0] end
        reaper.SetMediaItemTakeInfo_Value = function(it, _, value) rec_of(it).rates[0] = value end
        reaper.TakeIsMIDI = function(it) return rec_of(it).midi end
        reaper.GetCursorPosition = function() return state.cursor end
        reaper.SetEditCurPos = function(sec) state.cursor = sec end
        "##;

const ENV_MOCK_FOR_DRY: &str = r##"
        local state = __test_state
        state.envs_by_key = {}
        state.envs_by_id = {}
        state.env_next_id = 1
        state.auto_modes = {}
        state.fail_insert_at = nil

        local function make_env(key, name, chunk, seed_points)
          local id = state.env_next_id
          state.env_next_id = id + 1
          local rec = { id = id, key = key, name = name, points = {}, chunk = chunk }
          state.envs_by_id[id] = rec
          state.envs_by_key[key] = id
          for _, p in ipairs(seed_points or {}) do
            rec.points[#rec.points + 1] = { time = p[1], value = p[2], shape = p[3] or 0, tension = 0, selected = false }
          end
          table.sort(rec.points, function(a, b) return a.time < b.time end)
          return id
        end
        state.make_env = make_env

        make_env("T:101:Volume", "Volume", "<ENV>\nACT 1\nVIS 1\nARM 0\n>", { {1.0, 0.4}, {3.0, 0.8} })

        local ENV_ACTION_TO_NAME = {
          [40406] = "Volume", [40407] = "Pan", [40867] = "Mute",
          [40408] = "Volume (Pre-FX)", [40409] = "Pan (Pre-FX)", [41870] = "Width", [41869] = "Width (Pre-FX)",
        }

        reaper.TrackFX_GetCount = function(id) return id == 101 and 1 or 0 end
        reaper.TrackFX_GetNumParams = function(_, fx) return 16 end
        reaper.GetFXEnvelope = function(track, fx, param, create)
          local key = "F:" .. track .. ":" .. fx .. ":" .. param
          local id = state.envs_by_key[key]
          if not id and create then
            id = make_env(key, "Param Env", "<ENV>\nACT 0\nVIS 0\nARM 0\n>", { {0.0, 0.5} })
          end
          return id
        end
        reaper.GetTrackEnvelopeByName = function(track, name)
          return state.envs_by_key["T:" .. track .. ":" .. name]
        end
        reaper.CountEnvelopePoints = function(h) return #(state.envs_by_id[h].points) end
        reaper.CountEnvelopePointsEx = function(h, _) return #(state.envs_by_id[h].points) end
        reaper.GetEnvelopePoint = function(h, i)
          local p = state.envs_by_id[h].points[i + 1]
          if not p then return false, 0, 0, 0, 0, false end
          return true, p.time, p.value, p.shape, p.tension, p.selected
        end
        reaper.GetEnvelopePointEx = function(h, _, i) return reaper.GetEnvelopePoint(h, i) end
        reaper.InsertEnvelopePointEx = function(h, _, t, v, shape, tension, selected)
          if state.fail_insert_at and math.abs(t - state.fail_insert_at) < 1e-6 then
            return false
          end
          local pts = state.envs_by_id[h].points
          pts[#pts + 1] = { time = t, value = v, shape = shape or 0, tension = tension or 0, selected = selected and true or false }
          __test_command("env_insert")
          return true
        end
        reaper.InsertEnvelopePoint = function(h, t, v, shape, tension, selected)
          return reaper.InsertEnvelopePointEx(h, -1, t, v, shape, tension, selected)
        end
        reaper.DeleteEnvelopePointEx = function(h, _, idx)
          local pts = state.envs_by_id[h].points
          if not pts[idx + 1] then return false end
          table.remove(pts, idx + 1)
          __test_command("env_delete")
          return true
        end
        reaper.DeleteEnvelopePointRange = function(h, t0, t1)
          local pts = state.envs_by_id[h].points
          for i = #pts, 1, -1 do
            if pts[i].time >= t0 and pts[i].time <= t1 then table.remove(pts, i) end
          end
          return true
        end
        reaper.Envelope_SortPoints = function(h)
          local pts = state.envs_by_id[h].points
          table.sort(pts, function(a, b) return a.time < b.time end)
          return true
        end
        reaper.GetEnvelopeName = function(h) return true, state.envs_by_id[h].name end
        reaper.GetEnvelopeScalingMode = function() return 0 end
        reaper.ScaleToEnvelopeMode = function(_, v) return v end
        reaper.ScaleFromEnvelopeMode = function(_, v) return v end
        reaper.GetEnvelopeStateChunk = function(h) return true, state.envs_by_id[h].chunk end
        reaper.SetEnvelopeStateChunk = function(h, chunk)
          state.envs_by_id[h].chunk = chunk
          __test_command("env_chunk_set")
          return true
        end
        reaper.GetEnvelopeInfo_Value = function(h, key)
          local ch = state.envs_by_id[h].chunk
          if key == "B_ACTIVE" then return ch:match("ACT (%d)") == "1" and 1 or 0 end
          if key == "B_VISIBLE" then return ch:match("VIS (%d)") == "1" and 1 or 0 end
          if key == "B_ARM" then return ch:match("ARM (%d)") == "1" and 1 or 0 end
          return key == "I_TCPH" and 60 or 0
        end
        reaper.SetTrackAutomationMode = function(tr, mode)
          state.auto_modes[tr] = mode
          __test_command("auto_mode")
        end
        reaper.GetTrackAutomationMode = function(tr) return state.auto_modes[tr] or 0 end
        reaper.TrackList_AdjustWindows = function() end

        local old_main = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, flag)
          local env_name = ENV_ACTION_TO_NAME[cmd]
          if env_name then
            local sel_id = 101
            for _, tr in ipairs(state.tracks) do if tr.selected then sel_id = tr.id end end
            make_env("T:" .. sel_id .. ":" .. env_name, env_name, "<ENV>\nACT 1\nVIS 1\nARM 0\n>", { {0.0, 1.0} })
            __test_command("env_create_action")
            return
          end
          if old_main then return old_main(cmd, flag) end
        end
        reaper.SetOnlyTrackSelected = function(tr_id)
          for _, tr in ipairs(state.tracks) do tr.selected = (tr.id == tr_id) end
        end
        reaper.CountSelectedTracks = function() local n = 0 for _, tr in ipairs(state.tracks) do if tr.selected then n = n + 1 end end return n end
        reaper.GetSelectedTrack = function(_, i)
          local k = 0
          for _, tr in ipairs(state.tracks) do
            if tr.selected then k = k + 1; if k == i + 1 then return tr.id end end
          end
        end
        "##;

#[test]
fn lua_batch_dry_run_previews_for_tracks_envelopes_markers() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, command_log) = mutation_lua(temp.path()).unwrap();

    let tc_before = command_log.borrow().len();
    let tc = dry_run_lua(
        &lua,
        temp.path(),
        "tracks.configure",
        json!({"tracks": [{"track_index": 0, "name": "DryTrack", "volume_db": -7.5, "mute": true}, {"track_index": 4, "name": "Future"}], "create_missing": true}),
        "MCP: tracks_batch",
    );
    assert_eq!(tc["ok"], true, "{tc}");
    let td = &tc["data"];
    assert_eq!(td["dry_run"], true);
    assert_eq!(td["tracks_count"], 2);
    assert_eq!(td["will_create_count"], 1, "{td}");
    assert_eq!(td["tracks"][0]["will_create"], false);
    assert_eq!(td["tracks"][0]["after"]["name"], "DryTrack");
    assert_eq!(td["tracks"][0]["after"]["volume_db"], -7.5);
    assert_eq!(td["tracks"][0]["after"]["mute"], true);
    assert!(td["tracks"][0]["before"].is_object());
    assert_eq!(td["tracks"][1]["will_create"], true);
    assert_eq!(command_log.borrow().len(), tc_before, "tracks.configure dry_run must not execute writes");

    lua.load(MARKER_MOCK_FOR_DRY).exec().unwrap();
    call_lua(&lua, temp.path(), "marker.add", json!({"position": 5.0, "name": "M1"}));
    call_lua(&lua, temp.path(), "marker.add", json!({"position": 8.0, "name": "M2"}));
    let count_before = call_lua(&lua, temp.path(), "marker.get_all", json!({}))["data"]["count"].as_i64().unwrap();
    let md = dry_run_lua(
        &lua,
        temp.path(),
        "markers.apply",
        json!({"entries": [
            {"action": "add", "position": 12.5, "name": "Added"},
            {"action": "edit", "marker_number": 1, "position": 3.25, "name": "Edited1"},
            {"action": "delete", "marker_number": 2}
        ]}),
        "MCP: markers_batch",
    );
    assert_eq!(md["ok"], true, "{md}");
    let mdata = &md["data"];
    assert_eq!(mdata["dry_run"], true);
    assert_eq!(mdata["add_count"], 1);
    assert_eq!(mdata["edit_count"], 1);
    assert_eq!(mdata["delete_count"], 1);
    let ents = mdata["entries"].as_array().unwrap();
    assert_eq!(ents.len(), 3);
    assert_eq!(ents[0]["after"]["position"], 12.5);
    assert_eq!(ents[0]["name"], "Added");
    assert_eq!(ents[1]["before"]["position"], 5.0, "{ents:?}");
    assert_eq!(ents[1]["after"]["position"], 3.25);
    assert_eq!(ents[2]["action"], "delete");
    assert_eq!(call_lua(&lua, temp.path(), "marker.get_all", json!({}))["data"]["count"].as_i64().unwrap(), count_before);

    let mbad = dry_run_lua(
        &lua,
        temp.path(),
        "markers.apply",
        json!({"entries": [{"action": "bogus"}]}),
        "MCP: markers_batch",
    );
    assert_eq!(mbad["ok"], false, "{mbad}");

    lua.load(ENV_MOCK_FOR_DRY).exec().unwrap();
    let env_cmd_before = command_log.borrow().len();
    let ed = dry_run_lua(
        &lua,
        temp.path(),
        "automation.apply",
        json!({"writes": [{
            "track_index": 0, "envelope_name": "Volume",
            "points": [{"time": 1.0, "value": 0.5}, {"time": 2.0, "value": 0.9}],
            "ranges": [{"start_time": 0.5, "end_time": 2.5}]
        }]}),
        "MCP: env_batch",
    );
    assert_eq!(ed["ok"], true, "{ed}");
    let edw = &ed["data"]["writes"][0];
    assert_eq!(ed["data"]["dry_run"], true);
    assert_eq!(edw["existing_point_count"], 2, "{edw}");
    assert_eq!(edw["replaced_point_count"], 1, "{edw}");
    assert_eq!(edw["appended_point_count"], 2, "{edw}");
    assert_eq!(edw["total_points_after"], 3, "{edw}");
    assert_eq!(command_log.borrow().len(), env_cmd_before, "automation.apply dry_run must not write envelope points");
}

#[test]
fn lua_script_inspect_sha256_and_expected_sha256_guard() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    let res_dir = temp.path().join("resource");
    let scripts_dir = res_dir.join("Scripts").join("pack");
    fs::create_dir_all(&scripts_dir).unwrap();
    let content = "return 'ok' -- привет\n";
    fs::write(scripts_dir.join("probe.lua"), content.as_bytes()).unwrap();

    lua.load(format!("reaper.GetResourcePath = function() return '{}' end", res_dir.to_string_lossy().replace('\\', "/")))
        .exec()
        .unwrap();

    let full_sha = {
        let mut h = Sha256::new();
        h.update(content.as_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
    };

    let ins = call_lua(&lua, temp.path(), "script.inspect", json!({"path": "pack/probe.lua"}));
    assert_eq!(ins["ok"], true, "{ins}");
    assert_eq!(ins["data"]["content"], content);
    assert_eq!(ins["data"]["size_bytes"], content.len() as u64);
    assert_eq!(ins["data"]["sha256"], full_sha, "bridge sha256 must match standard SHA-256");
    assert_eq!(ins["data"]["truncated"], false);

    let idx_of_cyr = content.find('п').unwrap();
    let cut = idx_of_cyr + 2;
    let ins_t = call_lua(&lua, temp.path(), "script.inspect", json!({"path": "pack/probe.lua", "max_bytes": cut}));
    assert_eq!(ins_t["ok"], true, "{ins_t}");
    assert_eq!(ins_t["data"]["truncated"], true);
    assert_eq!(ins_t["data"]["size_bytes"], content.len() as u64);
    assert_eq!(ins_t["data"]["sha256"], full_sha, "sha256 is over full file even when truncated");
    let c_str = ins_t["data"]["content"].as_str().unwrap();
    assert!(c_str.len() <= cut && content.starts_with(c_str), "{c_str:?}");

    assert_eq!(call_lua(&lua, temp.path(), "script.inspect", json!({"path": "../evil.lua"}))["error"]["code"], "INVALID_PARAMETER");
    assert_eq!(call_lua(&lua, temp.path(), "script.inspect", json!({"path": "pack/evil.txt"}))["error"]["code"], "INVALID_PARAMETER");
    assert_eq!(call_lua(&lua, temp.path(), "script.inspect", json!({"path": "pack/nope.lua"}))["error"]["code"], "SCRIPT_NOT_FOUND");

    lua.load(
        r#"
        __ran_cmds = {}
        reaper.AddRemoveReaScript = function(_, _, path, _) return 777 end
        local prev_main = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, f)
          if cmd == 777 then __ran_cmds[#__ran_cmds + 1] = cmd return end
          return prev_main(cmd, f)
        end
        "#,
    )
    .exec()
    .unwrap();

    let script_file = scripts_dir.join("probe.lua");
    let mismatch = call_lua(&lua, temp.path(), "script.run_top_level", json!({
        "script_path": script_file.to_string_lossy(), "expected_sha256": "0".repeat(64),
    }));
    assert_eq!(mismatch["ok"], false, "{mismatch}");
    assert_eq!(mismatch["error"]["code"], "SCRIPT_HASH_MISMATCH", "{mismatch}");
    assert_eq!(mismatch["error"]["details"]["actual_sha256"], full_sha);
    assert_eq!(lua.load("return #__ran_cmds").eval::<i64>().unwrap(), 0, "script must NOT run on hash mismatch");

    let match_run = call_lua(&lua, temp.path(), "script.run_top_level", json!({
        "script_path": script_file.to_string_lossy(), "expected_sha256": full_sha.to_uppercase(),
    }));
    assert_eq!(match_run["ok"], true, "{match_run}");
    assert_eq!(match_run["data"]["ran"], true);
    assert_eq!(lua.load("return #__ran_cmds").eval::<i64>().unwrap(), 1, "script ran once after hash match");
}

#[test]
fn lua_midi_revision_hash_and_stale_guard() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local tr = 101
        local it = 5001
        local tk = 6001
        local notes = {
          { s = 0.0, e = 0.5, ch = 0, p = 60, v = 100, m = false },
          { s = 0.5, e = 1.0, ch = 0, p = 64, v = 90, m = false },
          { s = 1.0, e = 1.5, ch = 1, p = 67, v = 80, m = true },
        }
        local ccs = { { ppq = 0.0, cc = 7, val = 100 } }
        _G.__mnotes = notes
        _G.__mccs = ccs
        reaper.GetTrack = function(_, i) return i == 0 and tr or nil end
        reaper.CountTrackMediaItems = function(_) return 1 end
        reaper.GetTrackMediaItem = function(_, i) return i == 0 and it or nil end
        reaper.CountMediaItems = function() return 1 end
        reaper.GetMediaItem = function(_, idx) return idx == 0 and it or nil end
        reaper.GetMediaItemTrack = function(_) return tr end
        reaper.GetMediaItemInfo_Value = function(_, k) if k == "D_POSITION" then return 0.0 elseif k == "D_LENGTH" then return 10.0 end return 0 end
        reaper.SetMediaItemInfo_Value = function() end
        reaper.GetActiveTake = function(_) return tk end
        reaper.TakeIsMIDI = function() return true end
        reaper.GetTakeName = function() return "midi" end
        reaper.GetMediaItemTakeInfo_Value = function(_, k) if k == "D_PITCH" then return 0 elseif k == "D_PLAYRATE" then return 1 end return 0 end
        reaper.IsMediaItemSelected = function() return false end
        reaper.GetItemStateChunk = function() return true, "<ITEM\nIGUID {11111111-2222-3333-4444-555555555555}\n>" end
        reaper.MIDI_CountEvts = function(_) return 0, #notes, #ccs, 0 end
        reaper.MIDI_GetNote = function(_, i)
          local n = notes[i + 1]
          if not n then return false end
          return true, false, n.m, n.s * 960.0, n.e * 960.0, n.ch, n.p, n.v
        end
        reaper.MIDI_SetNote = function(_, i, _, m, s, e, ch, p, v)
          local n = notes[i + 1]
          if not n then return false end
          n.m, n.s, n.e, n.ch, n.p, n.v = m, s / 960.0, e / 960.0, ch, p, v
          return true
        end
        reaper.MIDI_DeleteNote = function(_, i) if not notes[i + 1] then return false end table.remove(notes, i + 1) return true end
        reaper.MIDI_InsertNote = function(_, _, _, s, e, ch, p, v)
          notes[#notes + 1] = { s = s / 960.0, e = e / 960.0, ch = ch, p = p, v = v, m = false }
          return true
        end
        reaper.MIDI_DisableSort = function() end
        reaper.MIDI_Sort = function() table.sort(notes, function(a, b) if a.s ~= b.s then return a.s < b.s end return a.p < b.p end) end
        reaper.MIDI_GetProjTimeFromPPQPos = function(_, ppq) return ppq / 960.0 end
        reaper.MIDI_GetPPQPosFromProjTime = function(_, sec) return sec * 960.0 end
        reaper.UpdateItemInProject = function() end
        reaper.CreateNewMIDIItemInProj = function() return nil end
        "#,
    )
    .exec()
    .unwrap();

    let n1 = call_lua(&lua, temp.path(), "midi.get_notes", json!({"item_index": 0}));
    assert_eq!(n1["ok"], true, "{n1}");
    let rev1 = n1["data"]["revision_hash"].as_str().unwrap().to_string();
    assert_eq!(rev1.len(), 20);
    // Verify exact shared formula (identical arithmetic in EEL2 midi_rev_hash_into).
    let init_notes: [(u64, f64, f64, u64, u64, u64); 3] = [
        (0, 0.0, 480.0, 0, 60, 100),
        (0, 480.0, 960.0, 0, 64, 90),
        (1, 960.0, 1440.0, 1, 67, 80),
    ];
    let mut h1: u64 = 2166136261;
    let mut h2: u64 = 1013904223;
    let mix = |h1: &mut u64, h2: &mut u64, tok: u64| {
        *h1 = (*h1 * 65599 + tok + 1) % 4294967296;
        *h2 = (*h2 * 131071 + tok + 17) % 4294967296;
    };
    for (m, s_ppq, e_ppq, ch, p, v) in init_notes {
        let s_t = ((s_ppq * 1_000_000.0 + 0.5).floor() as u64) % 2147483647;
        let e_t = ((e_ppq * 1_000_000.0 + 0.5).floor() as u64) % 2147483647;
        for tok in [m, s_t, e_t, ch, p, v] {
            mix(&mut h1, &mut h2, tok);
        }
    }
    for tok in [3_u64, 1_u64] {
        mix(&mut h1, &mut h2, tok);
    }
    assert_eq!(rev1, format!("{:010}{:010}", h1, h2), "Lua revision_hash matches shared EEL/Lua formula");
    let n1b = call_lua(&lua, temp.path(), "midi.get_notes", json!({"item_index": 0}));
    assert_eq!(n1b["data"]["revision_hash"], rev1, "revision_hash is deterministic across reads");

    let set1 = call_lua(&lua, temp.path(), "midi.set_note", json!({
        "item_index": 0, "note_index": 0, "pitch": 61, "expected_revision_hash": rev1,
    }));
    assert_eq!(set1["ok"], true, "{set1}");
    let rev2 = set1["data"]["revision_hash"].as_str().unwrap().to_string();
    assert_ne!(rev2, rev1, "hash changes after note edit");

    let stale_set = call_lua(&lua, temp.path(), "midi.set_note", json!({
        "item_index": 0, "note_index": 1, "pitch": 75, "expected_revision_hash": rev1,
    }));
    assert_eq!(stale_set["ok"], false, "{stale_set}");
    assert_eq!(stale_set["error"]["code"], "STALE_MIDI_REVISION", "{stale_set}");
    assert_eq!(stale_set["error"]["details"]["expected_hash"], rev1);
    assert_eq!(stale_set["error"]["details"]["current_hash"], rev2);
    assert_eq!(lua.load("return __mnotes[2].p").eval::<i64>().unwrap(), 64, "stale set_note must not modify note");

    let set_alias = call_lua(&lua, temp.path(), "midi.set_note", json!({
        "item_index": 0, "note_index": 1, "pitch": 70, "if_match_revision": rev2,
    }));
    assert_eq!(set_alias["ok"], true, "{set_alias}");
    let rev3 = set_alias["data"]["revision_hash"].as_str().unwrap().to_string();

    lua.load("__mnotes[#__mnotes + 1] = { s = 2.0, e = 2.5, ch = 0, p = 72, v = 99, m = false }").exec().unwrap();
    let stale_del = call_lua(&lua, temp.path(), "midi.delete_note", json!({
        "item_index": 0, "note_index": 0, "expected_revision_hash": rev3,
    }));
    assert_eq!(stale_del["ok"], false, "{stale_del}");
    assert_eq!(stale_del["error"]["code"], "STALE_MIDI_REVISION");
    assert_eq!(lua.load("return #__mnotes").eval::<i64>().unwrap(), 4, "stale delete_note must not delete");

    let n2 = call_lua(&lua, temp.path(), "midi.get_notes", json!({"item_index": 0}));
    let rev4 = n2["data"]["revision_hash"].as_str().unwrap().to_string();
    let del_ok = call_lua(&lua, temp.path(), "midi.delete_note", json!({
        "item_index": 0, "note_index": 0, "expected_revision_hash": rev4,
    }));
    assert_eq!(del_ok["ok"], true, "{del_ok}");
    assert_eq!(del_ok["data"]["remaining_notes"], 3);
    assert_ne!(del_ok["data"]["revision_hash"], rev4);

    let rr_dry = dry_run_lua(&lua, temp.path(), "midi.replace_range", json!({
        "track_index": 0, "start_beats": 0.0, "end_beats": 1.0, "time_unit": "seconds",
        "notes": [],
    }), "MCP: rr_dry");
    assert_eq!(rr_dry["ok"], true, "{rr_dry}");
    assert!(rr_dry["data"]["target_revision_hash"].is_string(), "no target_rev_hash in {rr_dry}");
    let cur_rev = rr_dry["data"]["target_revision_hash"].as_str().unwrap().to_string();
    assert_eq!(cur_rev, call_lua(&lua, temp.path(), "midi.get_notes", json!({"item_index": 0}))["data"]["revision_hash"]);
    let rr_bad = call_lua(&lua, temp.path(), "midi.replace_range", json!({
        "track_index": 0, "start_beats": 0.0, "end_beats": 2.0, "time_unit": "seconds",
        "notes": [{"pitch": 50, "velocity": 100, "start": 0.0, "duration": 0.5}],
        "expected_revision_hash": rev1,
    }));
    assert_eq!(rr_bad["ok"], false, "{rr_bad}");
    assert_eq!(rr_bad["error"]["code"], "STALE_MIDI_REVISION");
    assert_eq!(lua.load("return #__mnotes").eval::<i64>().unwrap(), 3, "stale midi_replace_range must not write");

    lua.load("for i = #__mnotes, 1, -1 do table.remove(__mnotes, i) end").exec().unwrap();
    let n_empty = call_lua(&lua, temp.path(), "midi.get_notes", json!({"item_index": 0}));
    assert_eq!(n_empty["data"]["note_count"], 0);
    let rev_before_cc = n_empty["data"]["revision_hash"].clone();
    lua.load("table.insert(__mccs, { ppq = 240.0, cc = 10, val = 64 })").exec().unwrap();
    let n_cc = call_lua(&lua, temp.path(), "midi.get_notes", json!({"item_index": 0}));
    assert_ne!(n_cc["data"]["revision_hash"], rev_before_cc, "adding a CC event changes revision_hash");
}

#[test]
fn lua_project_tabs_list_switch_close_non_modal() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local tabs = {
          { handle = 101, name = "Mix A", path = "C:/mix/A.rpp", dirty = 0 },
          { handle = 102, name = "Mix B", path = "C:/mix/B.rpp", dirty = 1 },
          { handle = 103, name = "Untitled", path = "", dirty = 1 },
        }
        local active_h = 101
        local actions = {}
        _G.__tab_actions = actions
        local function find_tab(h)
          for i, t in ipairs(tabs) do if t.handle == h then return t, i end end
          return nil
        end
        reaper.EnumProjects = function(idx, _)
          if idx == -1 then
            local t = find_tab(active_h)
            return t and t.handle or nil, t and t.path or ""
          end
          local t = tabs[idx + 1]
          if not t then return nil, nil end
          return t.handle, t.path
        end
        reaper.SelectProjectInstance = function(p)
          for _, t in ipairs(tabs) do if t.handle == p then active_h = p return end end
        end
        reaper.IsProjectDirty = function(p)
          local t = find_tab(p == 0 and active_h or p)
          return t and t.dirty or 0
        end
        reaper.GetProjectName = function(p)
          local t = find_tab((p == nil or p == 0) and active_h or p)
          return t and t.name or ""
        end
        reaper.Main_SaveProject = function(p, _)
          local t = find_tab(p == 0 and active_h or p)
          if t then t.dirty = 0 end
        end
        reaper.Main_SaveProjectEx = function(_, path, _)
          local t = find_tab(active_h)
          if t then t.path = path; t.name = "SavedSafety"; t.dirty = 0 end
        end
        reaper.Main_openProject = function(path)
          local clean = tostring(path):gsub("^noprompt:", "")
          local t = find_tab(active_h)
          if t then
            t.dirty = 0
            if clean:find("mcp_empty_project_template.rpp", 1, true) then
              t.path = clean
              t.name = "(clean template)"
            else
              t.path = clean
            end
          end
        end
        reaper.Main_OnCommand = function(cmd, _)
          actions[#actions + 1] = cmd
          if cmd == 40860 then
            local _, idx = find_tab(active_h)
            if idx then
              table.remove(tabs, idx)
              active_h = tabs[1] and tabs[1].handle or 0
            end
          end
        end
        "#,
    )
    .exec()
    .unwrap();

    let list = call_lua(&lua, temp.path(), "project.list_open", json!({}));
    assert_eq!(list["ok"], true, "{list}");
    assert_eq!(list["data"]["count"], 3);
    assert_eq!(list["data"]["active_project_id"], "101");
    assert_eq!(list["data"]["projects"][1]["is_dirty"], true);
    assert_eq!(list["data"]["projects"][2]["name"], "Untitled");

    let sw = call_lua(&lua, temp.path(), "project.switch", json!({"tab_index": 1}));
    assert_eq!(sw["ok"], true, "{sw}");
    assert_eq!(sw["data"]["switched"], true);
    assert_eq!(sw["data"]["project"]["name"], "Mix B");
    assert_eq!(sw["data"]["active_project_id"], "102");

    // Dirty close without on_unsaved_changes -> UNSAVED_CHANGES, tab NOT closed.
    let close_unsafe = call_lua(&lua, temp.path(), "project.close", json!({"project_id": "102"}));
    assert_eq!(close_unsafe["ok"], false, "{close_unsafe}");
    assert_eq!(close_unsafe["error"]["code"], "UNSAVED_CHANGES");
    assert_eq!(call_lua(&lua, temp.path(), "project.list_open", json!({}))["data"]["count"], 3);

    // Dry run close reports dirty plan without closing.
    let close_dry = dry_run_lua(&lua, temp.path(), "project.close", json!({"tab_index": 1}), "MCP: close");
    assert_eq!(close_dry["ok"], true, "{close_dry}");
    assert_eq!(close_dry["data"]["dirty"], true);
    assert_eq!(close_dry["data"]["unsaved_blocked"], true);
    assert_eq!(call_lua(&lua, temp.path(), "project.list_open", json!({}))["data"]["count"], 3);

    // Dirty save close -> saves then closes; restores prior active focus? Prior active is 102 (switched earlier), so switch to 101 first.
    call_lua(&lua, temp.path(), "project.switch", json!({"project_id": "101"}));
    let close_save = call_lua(&lua, temp.path(), "project.close", json!({"project_id": "102", "on_unsaved_changes": "save"}));
    assert_eq!(close_save["ok"], true, "{close_save}");
    assert_eq!(close_save["data"]["closed"], true);
    assert_eq!(close_save["data"]["remaining_count"], 2);
    assert_eq!(close_save["data"]["active_project_id"], "101");

    // Untitled dirty close with discard -> closes without modal dialog and without leaving dirty state.
    let close_disc = call_lua(&lua, temp.path(), "project.close", json!({"tab_index": 1, "on_unsaved_changes": "discard"}));
    assert_eq!(close_disc["ok"], true, "{close_disc}");
    assert_eq!(close_disc["data"]["remaining_count"], 1);
    assert_eq!(call_lua(&lua, temp.path(), "project.list_open", json!({}))["data"]["projects"][0]["name"], "Mix A");

    // Invalid targets and mutually-exclusive params.
    assert_eq!(call_lua(&lua, temp.path(), "project.switch", json!({"tab_index": 99}))["error"]["code"], "PROJECT_TAB_NOT_FOUND");
    assert_eq!(call_lua(&lua, temp.path(), "project.switch", json!({"tab_index": 0, "project_id": "101"}))["error"]["code"], "INVALID_PARAMETER");
}

#[test]
fn lua_batch_execute_atomic_rollback_and_tx_helpers() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = item_mutation_lua(temp.path()).unwrap();

    // Real batch.execute runs real bridge item.move handlers inside one undo block.
    // Simulate REAPER block undo stack on top of __test_state items' positions.
    lua.load(
        r#"
        local snap_stack = {}
        local depth = 0
        local block_snap = nil
        local function take_snap()
          local t = {}
          for i = 0, reaper.CountMediaItems(0) - 1 do
            local it = reaper.GetMediaItem(0, i)
            t[it] = reaper.GetMediaItemInfo_Value(it, "D_POSITION")
          end
          return t
        end
        local function restore_snap(s)
          for it, pos in pairs(s) do reaper.SetMediaItemInfo_Value(it, "D_POSITION", pos) end
        end
        reaper.Undo_BeginBlock = function()
          if depth == 0 then block_snap = take_snap() end
          depth = depth + 1
        end
        reaper.Undo_EndBlock = function(label, _)
          if depth > 0 then
            depth = depth - 1
            if depth == 0 and block_snap then
              snap_stack[#snap_stack + 1] = { label = label, snap = block_snap }
              block_snap = nil
            end
          end
        end
        reaper.Undo_CanUndo2 = function()
          local top = snap_stack[#snap_stack]
          if top then return top.label end
          return nil
        end
        reaper.Undo_CanRedo2 = function() return nil end
        reaper.Undo_OnStateChangeEx2 = function(_, label) end
        local prev_main = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd, f)
          if cmd == 40029 then
            local top = table.remove(snap_stack)
            if top then restore_snap(top.snap) end
            return
          end
          return prev_main(cmd, f)
        end
        _G.__undo_depth_test = function() return #snap_stack end
        "#,
    )
    .exec()
    .unwrap();

    // Pre-populate one pre-existing user undo point label.
    call_lua(&lua, temp.path(), "item.move", json!({"item_index": 0, "new_position": 2.0}));
    let base_depth: i64 = lua.load("return __undo_depth_test()").eval().unwrap();

    // atomic=true: step 0 moves item 0 to 7.0, step 1 fails on missing item 999 -> step 0 rolled back!
    let r_atomic = call_lua(&lua, temp.path(), "batch.execute", json!({
        "atomic": true,
        "commands": [
            {"command": "item.move", "args": {"item_index": 0, "new_position": 7.0}},
            {"command": "item.move", "args": {"item_index": 999, "new_position": 9.0}}
        ]
    }));
    assert_eq!(r_atomic["ok"], true, "{r_atomic}");
    assert_eq!(r_atomic["data"]["success"], false, "{r_atomic}");
    assert_eq!(r_atomic["data"]["failed_index"], 1, "{r_atomic}");
    assert_eq!(r_atomic["data"]["rolled_back"], true, "{r_atomic}");
    let pos_after_atomic: f64 = lua
        .load("return reaper.GetMediaItemInfo_Value(reaper.GetMediaItem(0, 0), 'D_POSITION')")
        .eval()
        .unwrap();
    assert!((pos_after_atomic - 2.0).abs() < 1e-9, "position restored by rollback, got {pos_after_atomic}");
    let depth_after_atomic: i64 = lua.load("return __undo_depth_test()").eval().unwrap();
    assert_eq!(depth_after_atomic, base_depth, "undo stack returned to pre-batch depth (user undo point preserved)");

    // Default atomic=false leaves completed step 0 in place.
    let r_nonatomic = call_lua(&lua, temp.path(), "batch.execute", json!({
        "commands": [
            {"command": "item.move", "args": {"item_index": 0, "new_position": 7.5}},
            {"command": "item.move", "args": {"item_index": 999, "new_position": 9.0}}
        ]
    }));
    assert_eq!(r_nonatomic["data"]["success"], false);
    assert_eq!(r_nonatomic["data"]["rolled_back"], false);
    let pos_after_non: f64 = lua
        .load("return reaper.GetMediaItemInfo_Value(reaper.GetMediaItem(0, 0), 'D_POSITION')")
        .eval()
        .unwrap();
    assert!((pos_after_non - 7.5).abs() < 1e-9, "non-atomic partial edit kept, got {pos_after_non}");

    // transaction.begin / transaction.end rollback session pair.
    let begin = call_lua(&lua, temp.path(), "transaction.begin", json!({"undo_label": "MCP: tx-test"}));
    assert_eq!(begin["ok"], true, "{begin}");
    let busy = call_lua(&lua, temp.path(), "transaction.begin", json!({}));
    assert_eq!(busy["ok"], false);
    assert_eq!(busy["error"]["code"], "TRANSACTION_BUSY");
    let mv2 = call_lua(&lua, temp.path(), "item.move", json!({"item_index": 0, "new_position": 12.0}));
    assert_eq!(mv2["ok"], true);
    let end_rb = call_lua(&lua, temp.path(), "transaction.end", json!({"committed": false}));
    assert_eq!(end_rb["ok"], true, "{end_rb}");
    assert_eq!(end_rb["data"]["rolled_back"], true, "{end_rb}");
    let pos_after_tx: f64 = lua
        .load("return reaper.GetMediaItemInfo_Value(reaper.GetMediaItem(0, 0), 'D_POSITION')")
        .eval()
        .unwrap();
    assert!((pos_after_tx - 7.5).abs() < 1e-9, "transaction rollback restored position, got {pos_after_tx}");
    let end_orphan = call_lua(&lua, temp.path(), "transaction.end", json!({"committed": true}));
    assert_eq!(end_orphan["error"]["code"], "NO_ACTIVE_TRANSACTION");
}

mod mcp_real_lua_tx_e2e_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use rmcp::ServiceExt;
    use stainless_reaper_mcp::server::ReaperUnifiedServer;
    use stainless_reaper_mcp::surface::SurfaceConfig;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct McpClientPipe {
        reader: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        next_id: i64,
        handle: tokio::task::JoinHandle<()>,
    }

    impl McpClientPipe {
        async fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
            loop {
                let mut buf = String::new();
                let n = tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut buf))
                    .await
                    .expect("MCP response timeout")
                    .unwrap();
                assert!(n > 0, "MCP pipe closed");
                let v: Value = serde_json::from_str(buf.trim()).unwrap();
                if v.get("id") == Some(&json!(id)) {
                    assert!(v.get("error").is_none(), "{v}");
                    return v["result"].clone();
                }
            }
        }

        async fn call(&mut self, name: &str, args: Value) -> (Value, bool) {
            let res = self.request("tools/call", json!({"name": name, "arguments": args})).await;
            let is_err = res["isError"].as_bool().unwrap_or(false);
            let text = res["content"][0]["text"].as_str().unwrap_or("");
            (serde_json::from_str(text).unwrap_or(json!({"raw": text})), is_err)
        }

        async fn init(&mut self) {
            self.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e-tx", "version": "1"}})).await;
            let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})).unwrap();
            line.push('\n');
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.flush().await.unwrap();
        }
    }

    impl Drop for McpClientPipe {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_reaper_tool_call_typed_batch_shared_undo_and_rollback_real_lua() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let res_dir = root.join("resource");
        fs::create_dir_all(res_dir.join("Scripts")).unwrap();
        let script_body = "return 123\n";
        fs::write(res_dir.join("Scripts/hello.lua"), script_body.as_bytes()).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let done_t = done.clone();
        let root_t = root.clone();
        let res_str = res_dir.to_string_lossy().replace('\\', "/");
        let res_str_for_fn = res_str.clone();
        let lua_thread = thread::spawn(move || -> Result<(), String> {
            let lua = detailed_lua(&root_t).map_err(|e| e.to_string())?;
            lua.load(format!(
                r#"
                local positions = {{ [501] = 1.0, [502] = 2.0 }}
                local ids = {{ 501, 502 }}
                local tracks_mock = {{ {{ vals = {{ IP_TRACKNUMBER = 1, I_FREEMODE = 0, B_MUTE = 0, D_VOL = 1.0, D_PAN = 0 }} }} }}
                local function cur_pos(it) return positions[it] or 0 end
                reaper.CountTracks = function() return 1 end
                reaper.GetTrack = function(_, i) return i == 0 and tracks_mock[1] or nil end
                reaper.GetMediaTrackInfo_Value = function(tr, k) return tr.vals[k] or 0 end
                reaper.CountMediaItems = function() return 2 end
                reaper.GetMediaItem = function(_, idx) return ids[idx + 1] end
                reaper.GetMediaItemTrack = function() return tracks_mock[1] end
                reaper.CountTrackMediaItems = function() return 2 end
                reaper.GetTrackMediaItem = function(_, i) return ids[i + 1] end
                reaper.GetItemStateChunk = function(it) local g = (it == 501 and "11111111-0000-0000-0000-000000000501" or "11111111-0000-0000-0000-000000000502") return true, "<ITEM\nIGUID " .. string.char(123) .. g .. string.char(125) .. "\n>" end
                reaper.genGuid = function() return "{{F0000000-0000-0000-0000-000000000099}}" end

                local undo_stack = {{}}
                local open_depth = 0
                local block_snap = nil
                local function snap() return {{ p1 = positions[501], p2 = positions[502] }} end
                local function restore(s) positions[501] = s.p1; positions[502] = s.p2 end

                reaper.SetMediaItemInfo_Value = function(it, k, v)
                  if k == "D_POSITION" then
                    if open_depth == 0 then undo_stack[#undo_stack + 1] = {{ label = "unlabeled", snap = snap() }} end
                    positions[it] = v
                  end
                end
                reaper.GetMediaItemInfo_Value = function(it, k)
                  if k == "D_POSITION" then return cur_pos(it) end
                  if k == "D_LENGTH" then return 2.0 end
                  if k == "D_VOL" then return 1.0 end
                  if k == "D_FADEINLEN" or k == "D_FADEOUTLEN" or k == "I_CUSTOMCOLOR" or k == "B_MUTE" then return 0.0 end
                  if k == "IP_ITEMNUMBER" then return it == 501 and 1 or 2 end
                  return 0.0
                end
                reaper.IsMediaItemSelected = function() return false end
                reaper.GetActiveTake = function() return 901 end
                reaper.GetTakeName = function() return "audio" end
                reaper.TakeIsMIDI = function() return true end
                reaper.GetMediaItemTakeInfo_Value = function(_, k) if k == "D_PLAYRATE" then return 1.0 end return 0.0 end
                reaper.UpdateArrange = function() end
                reaper.Undo_BeginBlock = function()
                  if open_depth == 0 then block_snap = snap() end
                  open_depth = open_depth + 1
                end
                reaper.Undo_EndBlock = function(label, _)
                  if open_depth > 0 then
                    open_depth = open_depth - 1
                    if open_depth == 0 and block_snap then
                      undo_stack[#undo_stack + 1] = {{ label = label, snap = block_snap }}
                      block_snap = nil
                    end
                  end
                end
                reaper.Undo_CanUndo2 = function() local t = undo_stack[#undo_stack] return t and t.label or nil end
                reaper.Undo_CanRedo2 = function() return nil end
                reaper.Undo_OnStateChangeEx2 = function(_, label)
                  if open_depth == 0 and #undo_stack > 0 then undo_stack[#undo_stack].label = label end
                end
                local old_main = reaper.Main_OnCommand
                reaper.Main_OnCommand = function(cmd, f)
                  if cmd == 40029 then
                    local top = table.remove(undo_stack)
                    if top then restore(top.snap) end
                    return
                  end
                  return old_main(cmd, f)
                end

                local tabs = {{ {{ handle = 201, name = "One", path = "", dirty = 0 }}, {{ handle = 202, name = "Two", path = "", dirty = 0 }} }}
                local active_h = 201
                reaper.EnumProjects = function(idx)
                  if idx == -1 then
                    for _, t in ipairs(tabs) do if t.handle == active_h then return t.handle, t.path end end
                    return nil
                  end
                  local t = tabs[idx + 1]
                  return t and t.handle or nil, t and t.path or ""
                end
                reaper.IsProjectDirty = function() return 0 end
                reaper.GetProjectName = function(p)
                  local target = (p == 0 or p == nil) and active_h or p
                  for _, t in ipairs(tabs) do if t.handle == target then return t.name end end
                  return ""
                end
                reaper.SelectProjectInstance = function(p) active_h = p end

                reaper.GetResourcePath = function() return "{res}" end
                "#,
                res = res_str
            )).exec().map_err(|e| e.to_string())?;
            let api_t = lua.globals().get::<mlua::Table>("reaper").map_err(|e| e.to_string())?;
            api_t.set("GetResourcePath", lua.create_function(move |_, ()| Ok(res_str_for_fn.clone())).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let check_t: mlua::Value = lua.load("return type(reaper.GetResourcePath)").eval().map_err(|e| e.to_string())?;
            assert!(matches!(check_t, mlua::Value::String(_)), "GetResourcePath must be function before loop");

            let deadline = Instant::now() + Duration::from_secs(45);
            while !done_t.load(Ordering::Relaxed) {
                if Instant::now() >= deadline {
                    return Err("E2E Lua bridge thread timed out".into());
                }
                let has_request = fs::read_dir(root_t.join("inbox"))
                    .map_err(|e| e.to_string())?
                    .filter_map(|e| e.ok())
                    .any(|e| e.path().extension().is_some_and(|x| x == "json"));
                if has_request {
                    tick(&lua).map_err(|e| e.to_string())?;
                } else {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            Ok(())
        });

        let client = BridgeClient::with_root(root);
        let server = ReaperUnifiedServer::with_bridge_and_surface_config(client, SurfaceConfig::default());
        let (cs, ss) = tokio::io::duplex(8 * 1024 * 1024);
        let server_handle = tokio::spawn(async move {
            let service = server.serve(ss).await.expect("MCP server starts");
            let _ = service.waiting().await;
        });
        let (r, w) = tokio::io::split(cs);
        let mut pipe = McpClientPipe {
            reader: BufReader::new(r),
            writer: w,
            next_id: 0,
            handle: server_handle,
        };
        pipe.init().await;

        // script_inspect via MCP -> Lua bridge -> file sha256 matches sha2.
        let (insp, insp_err) = pipe.call("script_inspect", json!({"path": "hello.lua"})).await;
        assert!(!insp_err && insp["success"] == true, "{insp}");
        assert_eq!(insp["data"]["content"], script_body);
        assert_eq!(insp["data"]["truncated"], false);

        // project_list_open is read-only: via reaper_tool_call WITHOUT describe it executes directly.
        let (pl, pl_err) = pipe.call("reaper_tool_call", json!({"name": "project_list_open"})).await;
        assert!(!pl_err && pl["success"] == true, "{pl}");
        assert_eq!(pl["data"]["count"], 2);
        assert_eq!(pl["data"]["active_project_id"], "201");

        // project_switch direct domain call via pipe switches tab and reports readback.
        let (psw, psw_err) = pipe.call("project_switch", json!({"project_id": "202"})).await;
        assert!(!psw_err && psw["success"] == true, "{psw}");
        assert_eq!(psw["data"]["project"]["name"], "Two");

        // Read baseline positions via item_get_info.
        let (i0_base, _) = pipe.call("item_get_info", json!({"item_index": 0})).await;
        let pos0_base = i0_base["data"]["position"].as_f64().unwrap();
        let (i1_base, _) = pipe.call("item_get_info", json!({"item_index": 1})).await;
        let pos1_base = i1_base["data"]["position"].as_f64().unwrap();
        assert!((pos0_base - 1.0).abs() < 1e-9 && (pos1_base - 2.0).abs() < 1e-9);

        // 1. Atomic multi-tool batch runs in ONE shared undo group labeled custom undo_label.
        let (batch_ok, b_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "calls": [
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 11.0}},
                        {"name": "item_move", "arguments": {"item_index": 1, "new_position": 22.0}}
                    ],
                    "undo_label": "MCP: shared-comp-undo",
                    "confirm": true
                }),
            )
            .await;
        assert!(!b_err && batch_ok["success"] == true, "{batch_ok}");
        assert_eq!(batch_ok["completed_count"], 2);

        // Single project_undo reverts BOTH moves at once (one named undo group).
        let (undo1, u_err) = pipe.call("project_undo", json!({})).await;
        assert!(!u_err && undo1["success"] == true, "{undo1}");
        assert_eq!(undo1["data"]["steps_undone"], 1, "{undo1}");
        assert_eq!(undo1["data"]["undone"], "MCP: shared-comp-undo");
        let (i0_after, _) = pipe.call("item_get_info", json!({"item_index": 0})).await;
        assert!((i0_after["data"]["position"].as_f64().unwrap() - pos0_base).abs() < 1e-9);

        // 2. atomic=true default rolls back step 0 when step 1 fails at runtime in bridge.
        let (roll, r_err) = pipe
            .call(
                "reaper_tool_call",
                json!({
                    "calls": [
                        {"name": "item_move", "arguments": {"item_index": 0, "new_position": 33.0}},
                        {"name": "item_move", "arguments": {"item_index": 999, "new_position": 44.0}}
                    ],
                    "confirm": true
                }),
            )
            .await;
        assert!(r_err, "{roll}");
        assert_eq!(roll["success"], false, "{roll}");
        assert_eq!(roll["failed_index"], 1, "{roll}");
        assert_eq!(roll["rolled_back"], true, "{roll}");
        assert_eq!(roll["completed_count"], 1);
        let (i0_after_roll, _) = pipe.call("item_get_info", json!({"item_index": 0})).await;
        assert!(
            (i0_after_roll["data"]["position"].as_f64().unwrap() - pos0_base).abs() < 1e-9,
            "step 0 move reverted after step 1 failure: {i0_after_roll}"
        );

        // No stray undo entries left from rolled-back batch: a fresh single move is undone by one project_undo to pre-move pos.
        let (mv_single, _) = pipe.call("item_move", json!({"item_index": 0, "new_position": 55.0})).await;
        assert_eq!(mv_single["success"], true, "{mv_single}");
        let (undo2, _) = pipe.call("project_undo", json!({})).await;
        assert_eq!(undo2["success"], true, "{undo2}");
        let (i0_final, _) = pipe.call("item_get_info", json!({"item_index": 0})).await;
        assert!((i0_final["data"]["position"].as_f64().unwrap() - pos0_base).abs() < 1e-9, "{i0_final}");

        done.store(true, Ordering::Relaxed);
        let joined = tokio::task::spawn_blocking(move || lua_thread.join()).await.unwrap();
        joined.expect("lua thread panicked").expect("lua thread ok");
    }
}

const RENDER_MOCK_FOR_20: &str = r##"
        local state = __test_state
        state.rcfg_num = {
          RENDER_SETTINGS = 0, RENDER_BOUNDSFLAG = 1, RENDER_STARTPOS = 0.0, RENDER_ENDPOS = 10.0,
          RENDER_ADDTOPROJ = 0, RENDER_NORMALIZE = 0, RENDER_DELAY = 0.0, PROJECT_SRATE = 48000,
          RENDER_NORMALIZE_TARGET = 0.5,
        }
        state.rcfg_str = { RENDER_FILE = "orig_dir", RENDER_PATTERN = "orig_pat", RENDER_FORMAT = "evaw" }
        state.meta_store = {}
        state.peak_db = -9.0
        state.last_bounds = nil
        state.rendered_paths = {}

        reaper.GetSetProjectInfo = function(_, key, value, set)
          if set then
            state.rcfg_num[key] = value
            __test_command("rcfg_num:" .. key)
          end
          return state.rcfg_num[key] or 0
        end
        local function resolve_targets()
          local dir = state.rcfg_str.RENDER_FILE or ""
          local pat = state.rcfg_str.RENDER_PATTERN or ""
          local fmt = state.rcfg_str.RENDER_FORMAT or "evaw"
          local ext = fmt == "evaw" and "wav" or (fmt == "calf" and "flac" or "wav")
          local settings = math.floor(state.rcfg_num.RENDER_SETTINGS or 0)
          local src = settings % 4
          local list = {}
          local function add_path(p)
            list[#list + 1] = p
          end
          if src == 3 or src == 0 and (settings & 128) ~= 0 then
            -- handled by selected-track branch below via src==3 only
          end
          if src == 3 and not pat:find("%$track") and not pat:find("%$tracknumber") then
            add_path(dir .. "/" .. pat .. "." .. ext)
          elseif src == 3 or (settings & 128) ~= 0 then
            for i = 0, #state.tracks - 1 do
              local t = state.tracks[i + 1]
              if t.selected then
                local name = t.name:gsub("[^%w%-_]", "_")
                local p_name = pat:gsub("%$tracknumber", tostring(i + 1)):gsub("%$track", function() return name end)
                add_path(dir .. "/" .. p_name .. "." .. ext)
              end
            end
            if #list == 0 then add_path(dir .. "/" .. pat .. "." .. ext) end
          else
            add_path(dir .. "/" .. pat .. "." .. ext)
          end
          return list
        end
        reaper.GetSetProjectInfo_String = function(_, key, value, set)
          if key == "RENDER_TARGETS" then
            return true, table.concat(resolve_targets(), ";")
          end
          if key == "RENDER_METADATA" then
            if set then
              local tag, val = tostring(value):match("^([^|]+)|(.*)$")
              if tag then state.meta_store[tag] = val end
              return true
            end
            return true, state.meta_store[value] or ""
          end
          if set then
            state.rcfg_str[key] = value
            __test_command("rcfg_str:" .. key)
            return true
          end
          return true, state.rcfg_str[key] or ""
        end
        reaper.Main_OnCommand = function(cmd, _)
          if cmd == 42230 then
            __test_command("render_exec")
            state.last_bounds = { state.rcfg_num.RENDER_STARTPOS, state.rcfg_num.RENDER_ENDPOS, state.rcfg_num.RENDER_BOUNDSFLAG }
            for _, p in ipairs(resolve_targets()) do
              local f = io.open(p, "wb")
              if f then
                f:write("RENDERED-AUDIO-BYTES")
                f:close()
                state.rendered_paths[#state.rendered_paths + 1] = p
              end
            end
          elseif cmd == 41999 or cmd == 40209 then
            __test_command("render_item_fx_cmd:" .. cmd)
            for _, entry in ipairs(state.items_sel) do
              entry.takes = (entry.takes or 1) + 1
            end
          end
        end
        reaper.PCM_Source_CreateFromFile = function(path)
          local f = io.open(path, "rb")
          if not f then return nil end
          f:close()
          return { path = path }
        end
        reaper.CalculateNormalization = function(_, _, target_db, _, _)
          if target_db == 0 then return 10 ^ (-state.peak_db / 20) end
          return 10 ^ (-state.peak_db / 20) / 10
        end
        reaper.PCM_Source_Destroy = function() end
        reaper.GetMediaSourceFileName = function() return nil end
        reaper.GetMediaSourceLength = function() return 2.0 end
        reaper.UpdateArrange = function() end

        state.marks = {
          { isr = true, pos = 10.0, rend = 14.0, name = "IntroSec", num = 11 },
          { isr = true, pos = 20.0, rend = 26.0, name = "MainSec", num = 12 },
        }
        reaper.CountProjectMarkers = function(_) return #state.marks end
        reaper.EnumProjectMarkers3 = function(_, idx)
          local m = state.marks[idx + 1]
          if not m then return false, false, 0, 0, "", 0, 0 end
          return true, m.isr, m.pos, m.rend, m.name, m.num, 0
        end

        state.it_list = {
          { pos = 10.0, len = 4.0, takes = 1, track_id = 101 },
          { pos = 20.0, len = 4.0, takes = 1, track_id = 101 },
          { pos = 30.0, len = 4.0, takes = 1, track_id = 102 },
        }
        state.track_items_map = { [101] = { state.it_list[1], state.it_list[2] }, [102] = { state.it_list[3] } }
        state.items_sel = {}
        reaper.CountMediaItems = function(_) return #state.it_list end
        reaper.GetMediaItem = function(_, idx) return state.it_list[idx + 1] end
        reaper.CountTrackMediaItems = function(id) return #(state.track_items_map[id] or {}) end
        reaper.GetTrackMediaItem = function(id, ii)
          local t = state.track_items_map[id]
          return t and t[ii + 1] or nil
        end
        reaper.GetMediaItemTrack = function(it) return it.track_id end
        reaper.GetActiveTake = function(it) return it end
        reaper.TakeIsMIDI = function() return false end
        reaper.GetTake = function(it, k) return k == 0 and it or nil end
        reaper.CountTakes = function(it) return it.takes or 1 end
        reaper.GetMediaItemInfo_Value = function(it, k) return k == "D_POSITION" and it.pos or it.len end
        reaper.GetMediaItemTakeInfo_Value = function(it, k) return k == "IP_TAKENUMBER" and 0 or 1 end
        reaper.GetSetMediaItemTakeInfo_String = function(_, _, _, _) return true, "Take 1" end
        reaper.SelectAllMediaItems = function(_, sel)
          state.items_sel = {}
          if sel then for _, it in ipairs(state.it_list) do state.items_sel[#state.items_sel + 1] = it end end
        end
        reaper.SetMediaItemSelected = function(it, sel)
          for i, x in ipairs(state.items_sel) do
            if x == it and not sel then table.remove(state.items_sel, i) break end
          end
          if sel then state.items_sel[#state.items_sel + 1] = it end
        end
        reaper.GetSelectedMediaItem = function(_, i)
          local entry = state.items_sel[i + 1]
          return entry
        end
        reaper.CountSelectedMediaItems = function() return #state.items_sel end
        reaper.SetEditCurPos = function(sec) state.cursor = sec end
        reaper.ValidatePtr2 = function() return true end
        "##;

const FX_MOCK_FOR_20: &str = r##"
        local res_path = "__RES_PATH__"
        reaper.GetResourcePath = function() return res_path end
        reaper.PreventUIRefresh = reaper.PreventUIRefresh or function() end
        reaper.UpdateArrange = reaper.PreventUIRefresh
        reaper.ColorToNative = function(r, g, b) return r * 65536 + g * 256 + b end
        reaper.GetMasterTrack = function() return 999 end

        local state = __test_state
        local master_track = { id = 999, name = "Master", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
          I_NCHAN = 2, B_MAINSEND = 0, I_SOLO = 0, I_FXEN = 1, fx = {}, sends = {} }
        state.fx_by_id = {}
        for i, t in ipairs(state.tracks) do
          state.fx_by_id[t.id] = {}
          t.sends = {}
          t.B_MAINSEND = 1
        end
        state.fx_by_id[999] = {}
        state.sends_by_id = {}
        for _, t in ipairs(state.tracks) do state.sends_by_id[t.id] = t.sends end
        state.sends_by_id[999] = master_track.sends

        local function info_wrap(key, orig)
          return function(id, ...)
            local rec = (id == 999) and master_track or nil
            if rec then
              if key == "IP_TRACKNUMBER" then return 0 end
              return rec[key] or 0
            end
            return orig(id, ...)
          end
        end
        local orig_info = reaper.GetMediaTrackInfo_Value
        local orig_set_info = reaper.SetMediaTrackInfo_Value
        local orig_track_name = reaper.GetTrackName
        local orig_set_name = reaper.GetSetMediaTrackInfo_String
        reaper.GetMediaTrackInfo_Value = function(id, key)
          if id == 999 then return info_wrap(key, orig_info)(999) end
          return orig_info(id, key)
        end
        reaper.SetMediaTrackInfo_Value = function(id, key, value)
          if id == 999 then master_track[key] = value return end
          return orig_set_info(id, key, value)
        end
        reaper.GetTrackName = function(id, _)
          if id == 999 then return true, "Master" end
          return orig_track_name(id)
        end
        reaper.GetSetMediaTrackInfo_String = function(id, key, val, set)
          if id == 999 then return true, "Master" end
          return orig_set_name(id, key, val, set)
        end

        local orig_insert = reaper.InsertTrackAtIndex
        reaper.InsertTrackAtIndex = function(index, sel)
          orig_insert(index, sel)
          local tr = reaper.GetTrack(0, index)
          state.fx_by_id[tr] = {}
          state.sends_by_id[tr] = {}
        end
        local orig_delete_track = reaper.DeleteTrack
        reaper.DeleteTrack = function(id)
          orig_delete_track(id)
          state.fx_by_id[id] = nil
          state.sends_by_id[id] = nil
        end

        local function make_eq_fx()
          local bands = {}
          for b = 0, 4 do
            local bt = ({[0]="0", "8", "8", "1", "4"})[b] or "8"
            bands[b] = { type_code = bt, enabled = b < 4, freq_norm = 0.25, gain_norm = 0.5, bw_norm = 0.3, bandidx = (b == 0 and 0 or (b - 1)) }
          end
          return {
            name = "ReaEQ", is_eq = true, enabled = true, preset = "", preset_index = 0,
            params = { [0]=0.25, [1]=0.5, [2]=0.3, [3]=0.25, [4]=0.5, [5]=0.3,
                       [6]=0.25, [7]=0.5, [8]=0.3, [9]=0.25, [10]=0.5, [11]=0.3,
                       [12]=0.1, [13]=0.5, [14]=0.5 },
            param_names = { [0]="Band 1 Freq", [1]="Band 1 Gain", [2]="Band 1 BW" },
            nc = { BANDTYPE0 = "0", BANDENABLED0 = "1", BANDTYPE1 = "8", BANDENABLED1 = "1",
                   BANDTYPE2 = "8", BANDENABLED2 = "1", BANDTYPE3 = "1", BANDENABLED3 = "1",
                   BANDTYPE4 = "4", BANDENABLED4 = "0" },
            bands = bands, presets = {"Default", "Bright"}, preset_num = 1,
          }
        end

        local function make_plugin_fx(name)
          if name:find("ReaEQ") then return make_eq_fx() end
          return {
            name = name, enabled = true, preset = "", preset_index = 0,
            params = { [0]=0.5, [1]=0.3, [2]=0.5 },
            param_names = { [0]="Threshold", [1]="Shape", [2]="Mix" },
            step_kind = { [0]="cont", [1]="enum", [2]="toggle" },
            nc = {}, presets = {"Factory"}, preset_num = 1,
          }
        end
        make_plugin_fx("ReaComp")
        state.fx_by_id[101][1] = make_plugin_fx("ReaComp")
        state.fx_by_id[101][2] = make_plugin_fx("ReaLimit")
        state.fx_by_id[102][1] = make_plugin_fx("ReaEQ")

        local function fx_list(owner, kind)
          if kind == "take" then return state.take_fx end
          return state.fx_by_id[owner] or {}
        end
        local function fx_entry(owner, idx, kind)
          return fx_list(owner, kind)[idx + 1]
        end

        local function fx_api(prefix, kind)
          reaper[prefix .. "GetCount"] = function(owner) return #fx_list(owner, kind) end
          reaper[prefix .. "GetNumParams"] = function(owner, fx)
            local c = 0
            for _ in pairs(fx_entry(owner, fx, kind).params) do c = c + 1 end
            return c
          end
          reaper[prefix .. "GetParamName"] = function(owner, fx, p)
            local f = fx_entry(owner, fx, kind)
            return true, f.param_names[p] or ("Param " .. p)
          end
          reaper[prefix .. "GetFXName"] = function(owner, fx)
            local f = fx_entry(owner, fx, kind)
            return f ~= nil, f and (f.renamed or f.name) or ""
          end
          reaper[prefix .. "GetEnabled"] = function(owner, fx) return fx_entry(owner, fx, kind).enabled end
          reaper[prefix .. "SetEnabled"] = function(owner, fx, en) fx_entry(owner, fx, kind).enabled = en end
          reaper[prefix .. "GetParam"] = function(owner, fx, p) return fx_entry(owner, fx, kind).params[p] or 0, 0, 1 end
          reaper[prefix .. "SetParam"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            f.params[p] = v
            __test_command(prefix .. "_set_param")
            return true
          end
          reaper[prefix .. "GetParamNormalized"] = function(owner, fx, p) return fx_entry(owner, fx, kind).params[p] or 0 end
          reaper[prefix .. "SetParamNormalized"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            f.params[p] = v
            __test_command(prefix .. "_set_norm")
            return true
          end
          reaper[prefix .. "FormatParamValueNormalized"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            if f.is_eq then
              local pt = p % 3
              local vc = math.max(0, math.min(1, v))
              if pt == 0 then return true, string.format("%.1f Hz", 20 * (1200 ^ vc)) end
              if pt == 1 then
                local max_amp = 10 ^ (12 / 20)
                local amp = vc <= 0.5 and (2 * vc) or (1 + (vc - 0.5) * 2 * (max_amp - 1))
                if amp <= 1e-6 then return true, "-inf dB" end
                return true, string.format("%.2f dB", 20 * math.log(amp, 10))
              end
              return true, string.format("%.2f oct", vc * 4)
            end
            if f.step_kind and f.step_kind[p] == "enum" then
              return true, ({"Off", "Low", "High"})[math.floor(v * 2 + 0.5) + 1]
            end
            if f.step_kind and f.step_kind[p] == "toggle" then
              return true, v >= 0.5 and "On" or "Off"
            end
            return true, string.format("%.2f dB", v * 60 - 60)
          end
          reaper[prefix .. "FormatParamValue"] = function(owner, fx, p, v)
            local f = fx_entry(owner, fx, kind)
            if f.is_eq then
              return reaper[prefix .. "FormatParamValueNormalized"](owner, fx, p, v)
            end
            return true, string.format("%.2f", v)
          end
          reaper[prefix .. "GetParameterStepSizes"] = function(owner, fx, p)
            local f = fx_entry(owner, fx, kind)
            local k = f.step_kind and f.step_kind[p]
            if k == "toggle" then return true, 1, 1, 1, true end
            if k == "enum" then return true, 0.5, 0.5, 0.5, false end
            return true, 0, 0, 0, false
          end
          reaper[prefix .. "GetInstrument"] = function() return -1 end
          reaper[prefix .. "SetPresetByIndex"] = function(owner, fx, idx) return true end
          reaper[prefix .. "GetPresetIndex"] = function(owner, fx)
            local f = fx_entry(owner, fx, kind)
            return (f.preset_num or 1) - 1, #(f.presets or {})
          end
          reaper[prefix .. "GetPreset"] = function(owner, fx)
            local f = fx_entry(owner, fx, kind)
            return true, (f.presets or { "Factory" })[f.preset_num or 1] or ""
          end
          reaper[prefix .. "SetPreset"] = function(owner, fx, name)
            local f = fx_entry(owner, fx, kind)
            for i, n in ipairs(f.presets or {}) do
              if n == name then f.preset_num = i return true end
            end
            return false
          end
          reaper[prefix .. "GetParameterStepCount"] = function(owner, fx, p) return 0 end
          reaper[prefix .. "GetParameterStepSizes2"] = reaper[prefix .. "GetParameterStepSizes"]
        end
        fx_api("TrackFX_", "track")
        fx_api("TakeFX_", "take")

        reaper.TrackFX_SetPresetByIndex = function(owner, fx, idx)
          local f = fx_entry(owner, fx, "track")
          if idx == -2 then f.factory_reset = true return true end
          if f.presets and f.presets[idx + 1] then
            f.preset_num = idx + 1
            __test_command("TrackFX_preset_step")
            return true
          end
          return false
        end

        reaper.TrackFX_AddByName = function(track, name, recfx, instantiate)
          if instantiate == 0 then
            for i, f in ipairs(fx_list(track, "track")) do
              if f.name:find(name:gsub("%%", ""), 1, true) or f.name:find(name, 1, true) then return i - 1 end
            end
            return -1
          end
          local list = fx_list(track, "track")
          local count = #list
          local pos = (instantiate <= -1000) and (-1000 - instantiate) or count
          if pos > count then pos = count end
          local created
          if name:lower():match("%.rfxchain$") then
            created = { make_plugin_fx("ChainPartA"), make_plugin_fx("ChainPartB") }
          else
            created = { make_plugin_fx(name) }
          end
          for i = #created, 1, -1 do
            table.insert(list, pos + 1, created[i])
          end
          __test_command("fx_add:" .. name)
          return pos
        end

        reaper.TakeFX_AddByName = function(take, name, instantiate)
          local list = state.take_fx
          local count = #list
          local pos = (instantiate <= -1000) and (-1000 - instantiate) or count
          if pos > count then pos = count end
          table.insert(list, pos + 1, make_plugin_fx(name))
          __test_command("take_fx_add")
          return pos
        end

        reaper.TrackFX_Delete = function(track, fx)
          local list = fx_list(track, "track")
          if not list[fx + 1] then return false end
          table.remove(list, fx + 1)
          __test_command("fx_delete")
          return true
        end
        reaper.TakeFX_Delete = function(_, fx)
          if not state.take_fx[fx + 1] then return false end
          table.remove(state.take_fx, fx + 1)
          __test_command("take_fx_delete")
          return true
        end
        reaper.TrackFX_CopyToTrack = function(src, fx, dst, dest_fx, is_move)
          local s = fx_list(src, "track")
          local entry = table.remove(s, fx + 1)
          table.insert(fx_list(dst, "track"), dest_fx + 1, entry)
          __test_command(is_move and "fx_move_x" or "fx_copy_x")
        end
        reaper.TrackFX_Show = function() return true end
        reaper.TrackFX_GetParameterStepCount = function() return 0 end

        reaper.TrackFX_GetNamedConfigParm = function(owner, fx, key)
          local f = fx_entry(owner, fx, "track")
          if not f then return false, "" end
          if key == "instance_oversample_shift" then return true, tostring(f.oversample or 0) end
          if f.nc and f.nc[key] ~= nil then return true, f.nc[key] end
          return false, ""
        end
        reaper.TrackFX_SetNamedConfigParm = function(owner, fx, key, value)
          local f = fx_entry(owner, fx, "track")
          if not f then return false end
          if key == "instance_oversample_shift" then f.oversample = tonumber(value) or 0
          elseif key == "renamed_name" then f.renamed = value
          else
            f.nc = f.nc or {}
            f.nc[key] = tostring(value)
            local bnum = tonumber(key:match("^BANDTYPE(%d+)$"))
            if bnum and f.bands and f.bands[bnum] then f.bands[bnum].type_code = tostring(value) end
            local ennum = tonumber(key:match("^BANDENABLED(%d+)$"))
            if ennum and f.bands and f.bands[ennum] then f.bands[ennum].enabled = tostring(value) == "1" end
          end
          return true
        end
        reaper.TrackFX_GetEQ = function(track, instantiate)
          for i, f in ipairs(fx_list(track, "track")) do
            if f.is_eq then return i - 1 end
          end
          if instantiate then return reaper.TrackFX_AddByName(track, "ReaEQ", false, -1) end
          return -1
        end
        reaper.TrackFX_GetEQParam = function(track, fx, p)
          local f = fx_entry(track, fx, "track")
          if not f or not f.is_eq then return false, 0, 0, 0, 0 end
          local bnum = math.floor(p / 3)
          local b = f.bands[bnum] or f.bands[0]
          local pt = p % 3
          local bt = tonumber(b.type_code) or 8
          local normval = (pt == 0 and b.freq_norm) or (pt == 1 and b.gain_norm) or b.bw_norm
          return true, (p == 0 and bnum == 0 and 1 or 2), b.bandidx, pt, normval
        end
        reaper.TrackFX_SetEQParam = function(track, fx, bandtype, bandidx, paramtype, val, isnorm)
          local f = fx_entry(track, fx, "track")
          local norm = val
          if not isnorm then
            if paramtype == 0 then
              norm = math.log(math.max(20, math.min(24000, val)) / 20) / math.log(1200)
            elseif paramtype == 1 then
              local amp = 10 ^ (val / 20)
              local max_amp = 10 ^ (12 / 20)
              norm = amp <= 1 and (amp / 2) or (0.5 + (amp - 1) / (2 * (max_amp - 1)))
            else
              norm = val / 4
            end
          end
          for b = 0, 4 do
            local bb = f.bands[b]
            local bt_cur = (b == 0 and 1 or 2)
            if bb and bb.bandidx == bandidx and (bandtype == -1 or bt_cur == bandtype) then
              if paramtype == 0 then bb.freq_norm = norm elseif paramtype == 1 then bb.gain_norm = norm else bb.bw_norm = norm end
              f.params[b * 3 + paramtype] = norm
              break
            end
          end
          f.last_eq_set = { bandtype = bandtype, bandidx = bandidx, paramtype = paramtype, val = val, isnorm = isnorm }
          __test_command("eq_set_param")
          return true
        end
        reaper.TrackFX_SetEQBandEnabled = function(track, fx, bt, bi, enabled)
          local f = fx_entry(track, fx, "track")
          for b = 0, 4 do if f.bands[b].bandidx == bi then f.bands[b].enabled = enabled end end
          __test_command("eq_band_enabled")
          return true
        end
        reaper.TrackFX_GetEQBandEnabled = function(track, fx, bt, bi)
          return fx_entry(track, fx, "track").bands[bi].enabled
        end
        reaper.TrackFX_SetPinMappings = function(track, fx, io, pin, low, high)
          __test_command("pin_map:" .. fx .. ":" .. pin .. ":" .. low)
          return true
        end
        reaper.TrackFX_GetFXName = function(track, fx)
          local f = fx_entry(track, fx, "track")
          return f ~= nil, f and (f.renamed or f.name) or ""
        end

        -- Sends / routing mocks
        reaper.CreateTrackSend = function(src, dst)
          local list = state.sends_by_id[src] or {}
          state.sends_by_id[src] = list
          list[#list + 1] = { dst = dst, D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0, I_SRCCHAN = 0, I_DSTCHAN = 0 }
          __test_command("create_send")
          return #list - 1
        end
        reaper.GetTrackNumSends = function(track, cat)
          if cat == 1 then return 0 end
          return #(state.sends_by_id[track] or {})
        end
        reaper.GetTrackSendInfo_Value = function(track, cat, idx, key)
          local s = (state.sends_by_id[track] or {})[idx + 1]
          if not s then return 0 end
          if key == "P_DESTTRACK" then return s.dst end
          return s[key] or 0
        end
        reaper.SetTrackSendInfo_Value = function(track, cat, idx, key, val)
          local s = state.sends_by_id[track][idx + 1]
          if type(val) == "boolean" then val = val and 1 or 0 end
          s[key] = val
          __test_command("set_send:" .. key)
          return true
        end

        -- Take resolution for take_fx_*
        state.take_fx = {}
        reaper.GetMediaItem = function(_, idx) return idx == 0 and 201 or nil end
        reaper.GetMediaItemTrack = function(item) return 101 end
        reaper.GetActiveTake = function(item) return 301 end
        reaper.GetTake = function(item, idx) return idx == 0 and 301 or nil end
        reaper.GetMediaItemTakeInfo_Value = function(take, key) return key == "IP_TAKENUMBER" and 0 or 0 end
        reaper.GetMediaItemInfo_Value = function(item, key) return 101 end
        reaper.TakeFX_SetParam = function(take, fx, p, val)
          local f = state.take_fx[fx + 1]
          if not f then return false end
          f.params[p] = val
          __test_command("take_fx_set_param")
          return true
        end
        reaper.TakeFX_SetEnabled = function(take, fx, en)
          state.take_fx[fx + 1].enabled = en
          __test_command("take_fx_set_enabled")
        end

        -- State chunk with FX blocks for save/get_chunk and staging track import
        local function make_chunk_for(id, tag)
          local list = state.fx_by_id[id] or {}
          if #list == 0 then return "<TRACK\nNAME " .. id .. "\n>" end
          local parts = { "<TRACK", tag, "SHOW 0" }
          for i, f in ipairs(list) do
            parts[#parts + 1] = "BYPASS 0 0 0\n<" .. f.name .. "\nPRESET " .. (f.preset or "") .. "\nWAK 0 0\n>\n"
          end
          parts[#parts + 1] = ">\n>"
          return table.concat(parts, "\n")
        end
        reaper.GetTrackStateChunk = function(id, _, _)
          return true, make_chunk_for(id, "<FXCHAIN")
        end
        reaper.SetTrackStateChunk = function(id, chunk, _)
          state.fx_by_id[id] = state.fx_by_id[id] or {}
          local count = 0
          for line in (chunk .. "\n"):gmatch("(.-)\n") do
            if line:match("^BYPASS") then count = count + 1 end
          end
          local list = {}
          for i = 1, count do list[i] = make_plugin_fx("ImportedFX" .. i) end
          state.fx_by_id[id] = list
          __test_command("set_chunk")
          return true
        end
        reaper.GetItemStateChunk = function(item, _, _)
          local parts = { "<ITEM", "<TAKEFX" }
          for i, f in ipairs(state.take_fx) do
            parts[#parts + 1] = "BYPASS 0 0 0\n<" .. f.name .. "\nWAK 0 0\n>\n"
          end
          parts[#parts + 1] = ">\n>"
          return true, table.concat(parts, "\n")
        end
        "##;


#[test]
fn lua_fx_set_param_async_never_extrapolates_and_settle_poll_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local norm_state = { [0] = { [0] = 1.0, [1] = 1.0 }, [1] = { [0] = 1.0, [1] = 1.0 } }
        local queue = {}
        local writes = {}
        local poll_reads_since_write = 0
        _G.__fx_async = { writes = writes, queue = queue, norm = norm_state, poll_reads = function() return poll_reads_since_write end }

        reaper.GetTrack = function(_, i) return i == 0 and 101 or nil end
        reaper.TrackFX_GetCount = function(tr) return tr == 101 and 2 or 0 end
        reaper.TrackFX_GetNumParams = function() return 3 end
        reaper.TrackFX_GetParamName = function(_, _, p) return p == 111 and "Threshold" or "Ceiling" end
        reaper.TrackFX_GetFXName = function(_, fx) return fx == 1 and "iZotope Ozone 9" or "ReaComp" end
        reaper.TrackFX_GetParam = function(_, fx, p) local n = norm_state[fx][p] or 1.0 return n, 0.0, 1.0 end
        reaper.TrackFX_GetParamNormalized = function(_, fx, p)
          if fx == 1 then poll_reads_since_write = poll_reads_since_write + 1 end
          return norm_state[fx][p] or 1.0
        end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, _, v) return true, string.format("%.2f dB", v * 20.0 - 20.0) end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_SetParamNormalized = function(_, fx, p, v)
          writes[#writes + 1] = { fx = fx, p = p, v = v }
          if fx == 0 then
            norm_state[0][p] = v
          else
            queue[#queue + 1] = { p = p, v = v }
            poll_reads_since_write = 0
          end
          return true
        end
        reaper.TrackFX_SetParam = function(_, fx, p, v)
          writes[#writes + 1] = { fx = fx, p = p, v = v, raw = true }
          norm_state[fx][p] = v
          return true
        end
        _G.__drain_ozone_one = function()
          local w = table.remove(queue, 1)
          if w then norm_state[1][w.p] = w.v end
        end
        "#,
    )
    .exec()
    .unwrap();

    // Async Ozone param (fx=1, param=0 — index resolves to 0 on fx 1): target 0.725 (-5.50 dB).
    let r = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "track_index": 0, "fx_index": 1, "param": 0, "normalized_value": 0.725,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["pending_settle"], true, "{r}");
    assert_eq!(r["data"]["verified"], false);
    assert_eq!(r["data"]["attempts"], 1, "{r}");
    // Exactly ONE write to plugin, equal to exact target (NO 0.45 extrapolated overshoot!).
    assert_eq!(lua.load("return #__fx_async.writes").eval::<i64>().unwrap(), 1);
    let w0: f64 = lua.load("return __fx_async.writes[1].v").eval().unwrap();
    assert!((w0 - 0.725).abs() < 1e-9, "bridge must write target only, got {w0}");

    // Poll before plugin drain -> not exact, did_rewrite false; then drain queue and poll with expected target -> exact true.
    let p_before = call_lua(&lua, temp.path(), "fx.param_settle_poll", json!({
        "track_index": 0, "fx_index": 1, "param": 0,
        "target_norm_value": 0.725, "normalized_value": 0.725,
    }));
    assert_eq!(p_before["ok"], true, "{p_before}");
    assert_eq!(p_before["data"]["exact"], false);
    assert_eq!(p_before["data"]["did_rewrite"], false);

    lua.load("__drain_ozone_one()").exec().unwrap();
    let p_after = call_lua(&lua, temp.path(), "fx.param_settle_poll", json!({
        "track_index": 0, "fx_index": 1, "param": 0,
        "target_norm_value": 0.725, "normalized_value": 0.725,
    }));
    assert_eq!(p_after["ok"], true, "{p_after}");
    assert_eq!(p_after["data"]["exact"], true, "{p_after}");
    assert_eq!(p_after["data"]["display_after"], "-5.50 dB");

    // Idempotent rewrite poll sends target_norm_value, never an extrapolated value.
    let p_rw = call_lua(&lua, temp.path(), "fx.param_settle_poll", json!({
        "track_index": 0, "fx_index": 1, "param": 1,
        "target_norm_value": 0.875, "rewrite_target": true,
    }));
    assert_eq!(p_rw["ok"], true, "{p_rw}");
    assert_eq!(p_rw["data"]["did_rewrite"], true);
    let last_w: f64 = lua.load("return __fx_async.writes[#__fx_async.writes].v").eval().unwrap();
    assert!((last_w - 0.875).abs() < 1e-9, "rewrite must be exact target");
    // Confirm no extrapolated guess (e.g. 0.75 or 0.45) appears anywhere in writes.
    let all_writes_ok: bool = lua.load("for _, w in ipairs(__fx_async.writes) do if math.abs(w.v - 0.725) > 1e-9 and math.abs(w.v - 0.875) > 1e-9 then return false end end return true").eval().unwrap();
    assert!(all_writes_ok, "extrapolated overshoot write found");

    // Synchronous plugin (fx=0) still verified immediately with no settle pending.
    let sync_ok = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "track_index": 0, "fx_index": 0, "param": 0, "normalized_value": 0.5,
    }));
    assert_eq!(sync_ok["data"]["verified"], true);
    assert_eq!(sync_ok["data"]["pending_settle"], false);
}

#[test]
fn lua_fx_eq_set_band_atomic_multi_field_and_conflicts() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _) = mutation_lua(temp.path()).unwrap();
    lua.load(FX_MOCK_FOR_20).exec().unwrap();

    let undo_before = undo_log.borrow().len();
    let r = call_lua(&lua, temp.path(), "fx.eq_set_band", json!({
        "track_index": 1, "band": 1,
        "freq_hz": 450.0, "gain_db": -3.0, "bw_octaves": 1.2,
        "band_type": "Band", "enabled": true,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["applied_fields"], 3, "{r}");
    assert_eq!(r["data"]["verified"], true, "{r}");
    assert_eq!(r["data"]["fields"].as_array().unwrap().len(), 3);
    assert!(r["data"]["fields"].as_array().unwrap().iter().all(|f| f["verified"] == true));
    for k in ["freq_hz", "gain_db", "bw_octaves"] {
        assert!(r["data"]["display_after_fields"][k].is_string(), "{r}");
    }
    assert_eq!(undo_log.borrow().len(), undo_before + 1, "multi-field EQ must produce ONE undo point");

    // Conflicting generic value with physical fields rejected before any write.
    let conflict = call_lua(&lua, temp.path(), "fx.eq_set_band", json!({
        "track_index": 1, "band": 1, "freq_hz": 900.0, "value": 5.0, "paramtype": 1,
    }));
    assert_eq!(conflict["ok"], false, "{conflict}");

    // Dry run multi-field returns all planned fields without applying.
    let d = dry_run_lua(&lua, temp.path(), "fx.eq_set_band", json!({
        "track_index": 1, "band": 1, "freq_hz": 800.0, "gain_db": -2.5,
    }), "MCP: eq_multi_dry");
    assert_eq!(d["ok"], true, "{d}");
    assert_eq!(d["data"]["applied_fields"], 2);
    assert_eq!(d["data"]["dry_run"], true);
}

#[test]
fn lua_fx_envelope_set_points_display_units_pt_domain_and_replace() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local vst_norm = { [0] = 0.5, [1] = 0.5 }
        local jsfx_raw = { [0] = -30.0 } -- JSFX slider raw in [-60..12]
        local envs = {}
        _G.__envs_20 = envs
        local function make_env_store(key)
          local e = { key = key, points = {} }
          envs[key] = e
          return e
        end
        reaper.GetTrack = function(_, i) return i == 0 and 101 or nil end
        reaper.TrackFX_GetCount = function() return 2 end
        reaper.TrackFX_GetNumParams = function() return 2 end
        reaper.TrackFX_GetParamName = function(_, _, p) return p == 0 and "Band Gain" or "JS Threshold" end
        reaper.TrackFX_GetFXName = function() return "Mock VST3 / JS" end
        reaper.TrackFX_GetParam = function(_, _, p)
          if p == 0 then return vst_norm[0], 0.0, 1.0 end
          return jsfx_raw[0], -60.0, 12.0
        end
        reaper.TrackFX_GetParamNormalized = function(_, _, p)
          if p == 0 then return vst_norm[0] end
          return (jsfx_raw[0] - (-60.0)) / 72.0
        end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, v)
          if p == 0 then return true, string.format("%.2f dB", 60.0 * v - 30.0) end
          return true, string.format("%.2f dB", -60.0 + 72.0 * v)
        end
        reaper.GetFXEnvelope = function(_, fx, p, create)
          local key = fx .. ":" .. p
          local e = envs[key]
          if not e and create then e = make_env_store(key) end
          return e
        end
        reaper.CountEnvelopePoints = function(e) return #e.points end
        reaper.GetEnvelopePoint = function(e, i)
          local pt = e.points[i + 1]
          if not pt then return false end
          return true, pt[1], pt[2], pt[3], pt[4], false
        end
        reaper.InsertEnvelopePointEx = function(e, _, t, v, shape, tension)
          e.points[#e.points + 1] = { t, v, shape or 0, tension or 0 }
          return true
        end
        reaper.DeleteEnvelopePointEx = function(e, _, i)
          if not e.points[i + 1] then return false end
          table.remove(e.points, i + 1)
          return true
        end
        reaper.Envelope_SortPoints = function(e)
          table.sort(e.points, function(a, b) return a[1] < b[1] end)
          return true
        end
        "#,
    )
    .exec()
    .unwrap();

    // Dry run on absent VST envelope must NOT create envelope and shows PT = norm for VST (0.2 for -18 dB).
    let dry = dry_run_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 0, "points": [{"time": 1.0, "value": -18.0}, {"time": 3.0, "value": 0.0}],
        "create": true,
    }), "MCP: env_dry");
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["envelope_exists"], false);
    assert_eq!(dry["data"]["would_create_envelope"], true);
    let pt0: f64 = dry["data"]["points"][0]["pt_value"].as_f64().unwrap();
    assert!((pt0 - 0.2).abs() < 1e-5, "VST PT for -18 dB must be normalized 0.2, got {pt0}");
    assert!(lua.load("return __envs_20['0:0'] == nil").eval::<bool>().unwrap(), "dry run must not create envelope");

    let r1 = call_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 0,
        "points": [{"time": 1.0, "value": -18.0}, {"time": 3.0, "value": 0.0}],
        "replace_in_range": true,
    }));
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["data"]["verified"], true, "{r1}");
    assert_eq!(r1["data"]["inserted"], 2);
    let w0pt: f64 = r1["data"]["written"][0]["pt_value"].as_f64().unwrap();
    assert!((w0pt - 0.2).abs() < 1e-5);
    let w0fmt = r1["data"]["written"][0]["formatted_value"].as_str().unwrap_or("");
    assert!(w0fmt.contains("-18"), "{r1}");

    // Re-running with replace_in_range replaces instead of duplicating; readback PT values correct.
    let r2 = call_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 0,
        "points": [{"time": 1.0, "value": -12.0}, {"time": 3.0, "value": 3.0}],
        "replace_in_range": true,
    }));
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["data"]["total_points"], 2, "replace_in_range must not stack duplicates: {r2}");
    assert_eq!(r2["data"]["replaced_points"], 2);

    // JSFX param 1: display -5.8 dB -> raw slider PT -5.8 (in [-60..12] range).
    let js = call_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 1,
        "points": [{"time": 0.0, "value": -5.8}],
    }));
    assert_eq!(js["ok"], true, "{js}");
    let js_pt: f64 = js["data"]["written"][0]["pt_value"].as_f64().unwrap();
    assert!((js_pt - (-5.8)).abs() < 0.01, "JSFX PT must be raw slider value near -5.8 (2-decimal display resolution), got {js_pt}");
}

#[test]
fn lua_render_stems_bounds_files_alias_and_async_render_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();
    // Put stale time selection at 2.0..9.0 and project length known.
    lua.load(
        r#"
        local state = __test_state
        reaper.GetSet_LoopTimeRange = function(_, _, _, _, _) return 2.0, 9.0 end
        reaper.GetSet_LoopTimeRange2 = function() return 2.0, 9.0 end
        reaper.GetProjectLength = function() return 30.0 end
        "#,
    )
    .exec()
    .unwrap();

    let folder = temp.path().join("stems_proj").to_string_lossy().into_owned();
    let s_def = call_lua(&lua, temp.path(), "render.stems", json!({
        "output_folder": folder, "track_indices": [0, 1], "overwrite": true,
    }));
    assert_eq!(s_def["ok"], true, "{s_def}");
    assert_eq!(s_def["data"]["render_bounds_flag"], 0, "{s_def}");
    assert_eq!(s_def["data"]["render_bounds"], "project");
    assert!((s_def["data"]["start_time"].as_f64().unwrap() - 0.0).abs() < 1e-6);
    assert!((s_def["data"]["end_time"].as_f64().unwrap() - 30.0).abs() < 1e-6, "{s_def}");
    assert!(s_def["data"]["files"].is_array(), "files alias missing");
    assert_eq!(s_def["data"]["files"], s_def["data"]["stems"]);

    let folder_ts = temp.path().join("stems_ts").to_string_lossy().into_owned();
    let s_ts = call_lua(&lua, temp.path(), "render.stems", json!({
        "output_folder": folder_ts, "track_indices": [0, 1], "overwrite": true, "render_bounds": "time_selection",
    }));
    assert_eq!(s_ts["ok"], true, "{s_ts}");
    assert_eq!(s_ts["data"]["render_bounds_flag"], 1);
    assert!((s_ts["data"]["start_time"].as_f64().unwrap() - 2.0).abs() < 1e-6);
    assert!((s_ts["data"]["end_time"].as_f64().unwrap() - 9.0).abs() < 1e-6);

    // Async render job via render.job_start: returns immediately with queued state, runs deferred step, writes job JSON.
    lua.load(
        r#"
        __job_defers = {}
        reaper.defer = function(fn) table.insert(__job_defers, fn) end
        "#,
    )
    .exec()
    .unwrap();
    let out_wav = temp.path().join("async_mix.wav").to_string_lossy().into_owned();
    let j = call_lua(&lua, temp.path(), "render.job_start", json!({
        "kind": "render.project", "job_id": "renderjob-test-1",
        "render_args": {"output_path": out_wav, "start_time": 0.0, "end_time": 5.0, "overwrite": true},
    }));
    assert_eq!(j["ok"], true, "{j}");
    assert_eq!(j["data"]["state"], "queued");
    assert_eq!(j["data"]["job_id"], "renderjob-test-1");

    let job_file = temp.path().join("jobs").join("renderjob-test-1.json");
    assert!(job_file.exists(), "job JSON must be written before deferred step runs");
    let job_queued = read_json(&job_file);
    assert_eq!(job_queued["state"], "queued");

    // Execute first scheduled defer (job run_step) directly.
    lua.load("__job_defers[1]()").exec().unwrap();
    let job_done = read_json(&job_file);
    assert_eq!(job_done["state"], "finished", "{job_done}");
    assert_eq!(job_done["verified"], true);
    assert_eq!(job_done["action"], "render.project");

    // Invalid render_args rejected synchronously during pre-validation (no job file written).
    let j_bad = call_lua(&lua, temp.path(), "render.job_start", json!({
        "kind": "render.stems", "job_id": "renderjob-bad",
        "render_args": {"output_folder": ""},
    }));
    assert_eq!(j_bad["ok"], false, "{j_bad}");
    assert!(!temp.path().join("jobs").join("renderjob-bad.json").exists());
}

#[test]
fn lua_21_fx_envelope_warped_pt_active_verify_evaluate_and_delete() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __param_db_21 = -2.0
        local knots = {
          {db = -24.0, raw = 0.0}, {db = -15.0, raw = 0.0884036},
          {db = -4.0, raw = 0.156834}, {db = 0.0, raw = 0.25}, {db = 24.0, raw = 0.5},
        }
        local function db_to_raw(db)
          if db <= knots[1].db then return knots[1].raw end
          for i = 1, #knots - 1 do
            local a, b = knots[i], knots[i + 1]
            if db <= b.db then return a.raw + (db - a.db) / (b.db - a.db) * (b.raw - a.raw) end
          end
          return knots[#knots].raw
        end
        local function raw_to_db(r)
          if r <= knots[1].raw then return knots[1].db end
          for i = 1, #knots - 1 do
            local a, b = knots[i], knots[i + 1]
            if r <= b.raw then return a.db + (r - a.raw) / (b.raw - a.raw) * (b.db - a.db) end
          end
          return knots[#knots].db
        end
        local function norm_to_db(n) return n * 48.0 - 24.0 end
        local function db_to_norm(db) return (db + 24.0) / 48.0 end

        reaper.TrackFX_GetCount = function() return 2 end
        reaper.TrackFX_GetNumParams = function() return 20 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, p == 4 and "Gain-Band 2" or ("Param " .. p) end
        reaper.TrackFX_GetFXName = function() return true, "VST: ReaEQ (Cockos)" end
        reaper.TrackFX_GetFXGUID = function() return "{FXGUID0000}" end
        reaper.TrackFX_GetParam = function(_, _, p) return db_to_raw(__param_db_21), 0.0, 1.0 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return db_to_norm(__param_db_21) end
        reaper.TrackFX_SetParamNormalized = function(_, _, _, n) __param_db_21 = norm_to_db(n); return true end
        reaper.TrackFX_SetParam = function(_, _, _, r) __param_db_21 = raw_to_db(r); return true end
        reaper.TrackFX_FormatParamValue = function(_, _, _, r) return true, string.format("%.2f dB", raw_to_db(r)) end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, _, n) return true, string.format("%.2f dB", norm_to_db(n)) end

        __envs_21 = {
          ["0:4"] = { key = "0:4", fx = 0, p = 4, act = false, eguid = "{ENVAAAA-1111}", points = {} },
        }
        reaper.GetFXEnvelope = function(_, fx, p, create)
          local k = fx .. ":" .. p
          local e = __envs_21[k]
          if not e and create then
            e = { key = k, fx = fx, p = p, act = false, eguid = "{ENVNEW-" .. k .. "}", points = {} }
            __envs_21[k] = e
          end
          return e
        end
        reaper.CountEnvelopePoints = function(e) return #e.points end
        reaper.GetEnvelopePoint = function(e, i)
          local pt = e.points[i + 1]
          if not pt then return false end
          return true, pt[1], pt[2], pt[3] or 0, pt[4] or 0, false
        end
        reaper.InsertEnvelopePointEx = function(e, _, t, v, sh, tn)
          e.points[#e.points + 1] = { t, v, sh or 0, tn or 0 }
          return true
        end
        reaper.DeleteEnvelopePointEx = function(e, _, i)
          if not e.points[i + 1] then return false end
          table.remove(e.points, i + 1)
          return true
        end
        reaper.Envelope_SortPoints = function(e)
          table.sort(e.points, function(a, b) return a[1] < b[1] end)
          return true
        end
        reaper.GetEnvelopeStateChunk = function(e)
          return true, string.format("PARMENV\nEGUID %s\nACT %d\nVIS 1\nARM 0\n>", e.eguid, e.act and 1 or 0)
        end
        reaper.SetEnvelopeStateChunk = function(e, chunk)
          local a = chunk:match("ACT (%d)")
          if a ~= nil then e.act = a == "1" end
          return true
        end
        reaper.GetEnvelopeInfo_Value = function(e, k)
          if k == "B_ACTIVE" then return e.act and 1 or 0 end
          return 0
        end
        reaper.Envelope_Evaluate = function(e, t, _, _)
          if #e.points == 0 then return 1, 0 end
          local first = e.points[1]
          if t <= first[1] then return 1, first[2] end
          for i = 1, #e.points - 1 do
            local a, b = e.points[i], e.points[i + 1]
            if t <= b[1] then
              local f = b[1] ~= a[1] and (t - a[1]) / (b[1] - a[1]) or 0
              return 1, a[2] + f * (b[2] - a[2])
            end
          end
          return 1, e.points[#e.points][2]
        end
        reaper.UpdateArrange = function() end

        __track_chunk_21 = ""
        reaper.GetTrackStateChunk = function()
          local lines = { "<TRACK", "  FXID {FXGUID0000}", "  <VST \"ReaEQ\"", "    <PARMENV 4 0 1" }
          if __envs_21["0:4"] then
            lines[#lines + 1] = "      EGUID " .. __envs_21["0:4"].eguid
            lines[#lines + 1] = "      ACT " .. (__envs_21["0:4"].act and "1" or "0")
            lines[#lines + 1] = "    >"
          end
          if __envs_21["0:5"] then
            lines[#lines + 1] = "    <PARMENV 5 0 1"
            lines[#lines + 1] = "      EGUID " .. __envs_21["0:5"].eguid
            lines[#lines + 1] = "    >"
          end
          for _, l in ipairs({ "  >", ">" }) do lines[#lines + 1] = l end
          return true, table.concat(lines, "\n") .. "\n"
        end
        reaper.SetTrackStateChunk = function(_, chunk, _)
          __track_chunk_21 = chunk
          for k, e in pairs(__envs_21) do
            if not chunk:find(e.eguid, 1, true) then __envs_21[k] = nil end
          end
          return true
        end
        "#,
    )
    .exec()
    .unwrap();

    // Envelope pre-exists with ACT 0. Writing points must activate it by default and compute raw PT (0.25 for 0 dB, not 0.5 norm).
    let r1 = call_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 4,
        "points": [{"time": 0.0, "value": 0.0}, {"time": 131.0, "value": -15.0}],
    }));
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["data"]["verified"], true, "{r1}");
    assert_eq!(r1["data"]["envelope_active"], true, "{r1}");
    assert_eq!(r1["data"]["pt_conversion_method"], "live_set_norm_to_get_param_probes", "{r1}");
    let pt0 = r1["data"]["written"][0]["pt_value"].as_f64().unwrap();
    assert!((pt0 - 0.25).abs() < 1e-6, "0 dB raw PT must be 0.25, got {pt0} ({r1})");
    let pt1 = r1["data"]["written"][1]["pt_value"].as_f64().unwrap();
    assert!((pt1 - 0.0884036).abs() < 1e-3, "-15 dB raw PT must be ~0.0884036 (display 2-decimal search tolerance), got {pt1}");
    assert!(r1["data"]["written"][1]["formatted_value"].as_str().unwrap().contains("-15.00"), "{r1}");
    assert!(r1["data"]["written"][1]["evaluated_formatted_value"].as_str().unwrap().contains("-15.00"), "{r1}");
    assert!(r1["data"]["written"][1]["evaluated_pt_value"].as_f64().unwrap() - pt1 < 1e-5);
    let restored_db: f64 = lua.load("return __param_db_21").eval().unwrap();
    assert!((restored_db - (-2.0)).abs() < 1e-6, "live parameter must be restored after calibration, got {restored_db}");

    // active:false explicitly writes deactivated envelope.
    let r2 = call_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 5, "active": false,
        "points": [{"time": 1.0, "value": -6.0}],
    }));
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["data"]["envelope_active"], false, "{r2}");

    // fx.envelope_evaluate: read-only, uses Envelope_Evaluate second return, does not create missing envelopes or move cursor.
    let ev = call_lua(&lua, temp.path(), "fx.envelope_evaluate", json!({
        "track_index": 0, "fx_index": 0, "param": 4, "times": [0.0, 131.0],
    }));
    assert_eq!(ev["ok"], true, "{ev}");
    assert_eq!(ev["data"]["envelope_active"], true);
    assert_eq!(ev["data"]["count"], 2);
    assert!(ev["data"]["values"][0]["formatted_value"].as_str().unwrap().contains("0.00"), "{ev}");
    let ev_missing = call_lua(&lua, temp.path(), "fx.envelope_evaluate", json!({
        "track_index": 0, "fx_index": 0, "param": 6, "times": [1.0],
    }));
    assert_eq!(ev_missing["ok"], true, "{ev_missing}");
    assert_eq!(ev_missing["data"]["envelope_exists"], false);
    assert!(lua.load("return __envs_21['0:6'] == nil").eval::<bool>().unwrap(), "evaluate must not create envelope");

    // fx.envelope_delete removes ONLY target PARMENV block; other envelope stays.
    let undo_before_del = undo_log.borrow().len();
    let del = call_lua(&lua, temp.path(), "fx.envelope_delete", json!({
        "track_index": 0, "fx_index": 0, "param": 4,
    }));
    assert_eq!(del["ok"], true, "{del}");
    assert_eq!(del["data"]["deleted"], true, "{del}");
    assert_eq!(del["data"]["envelope_exists_after"], false, "{del}");
    assert_eq!(undo_log.borrow().len(), undo_before_del + 1, "delete must be one undo step");
    assert!(lua.load("return __envs_21['0:4'] == nil and __envs_21['0:5'] ~= nil").eval::<bool>().unwrap());
}

#[test]
fn lua_21_fx_set_param_quantized_step_and_batch_set_params() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, undo_log, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local vals = { [6] = 0.219, [7] = 0.5, [8] = 0.4 }
        local names = { [6] = "1-Release", [7] = "1-Ratio", [8] = "1-Attack" }
        __q_writes_21 = 0
        local function quant(n)
          if math.abs(n - 0.221) < 1e-6 then return 0.22 end
          if math.abs(n - 0.218999996781349) < 1e-6 then return 0.217 end
          return n
        end
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return 9 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, names[p] or ("P" .. p) end
        reaper.TrackFX_GetFXName = function() return true, "Cockos ReaXComp" end
        reaper.TrackFX_GetParam = function(_, _, p) return vals[p], 0.0, 1.0 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return vals[p] end
        reaper.TrackFX_SetParam = function(_, _, p, v) vals[p] = v; __q_writes_21 = __q_writes_21 + 1; return true end
        reaper.TrackFX_SetParamNormalized = function(_, _, p, v) vals[p] = quant(v); __q_writes_21 = __q_writes_21 + 1; return true end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, v)
          if p == 6 then return true, string.format("%.0f ms", v * 500) end
          return true, string.format("%.3f", v)
        end
        reaper.TrackFX_FormatParamValue = function(_, _, p, v) return reaper.TrackFX_FormatParamValueNormalized(0, 0, p, v) end
        reaper.GetParameterStepSizes = function() return false end
        reaper.UpdateArrange = function() end
        "#,
    )
    .exec()
    .unwrap();

    // Quantized 0.221 -> 0.22 accepted immediately without settle pending or rewrites.
    let r = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "track_index": 0, "fx_index": 0, "param": 6, "normalized_value": 0.221,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["success"], true, "{r}");
    assert_eq!(r["data"]["verified"], true, "{r}");
    assert_eq!(r["data"]["exact"], false, "{r}");
    assert_eq!(r["data"]["quantized"], true, "{r}");
    assert_eq!(r["data"]["coerced"], true, "{r}");
    assert_eq!(r["data"]["pending_settle"], false, "{r}");
    assert_eq!(r["data"]["attempts"], 1);
    assert!((r["data"]["landed_normalized"].as_f64().unwrap() - 0.22).abs() < 1e-9);
    let writes_after_one = lua.load("return __q_writes_21").eval::<i64>().unwrap();
    assert_eq!(writes_after_one, 1, "must not do idempotent rewrites on quantized step landing");

    // Restore-like target also accepted within default tolerance.
    let r_rest = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "track_index": 0, "fx_index": 0, "param": 6, "normalized_value": 0.218999996781349,
    }));
    assert_eq!(r_rest["data"]["verified"], true, "{r_rest}");
    assert_eq!(r_rest["data"]["quantized"], true, "{r_rest}");
    assert!((r_rest["data"]["landed_normalized"].as_f64().unwrap() - 0.217).abs() < 1e-9);

    // tolerance=0 restores strict exactness -> pending_settle true on step mismatch.
    let r_strict = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "track_index": 0, "fx_index": 0, "param": 6, "normalized_value": 0.221, "tolerance": 0.0,
    }));
    assert_eq!(r_strict["data"]["pending_settle"], true, "{r_strict}");
    assert_eq!(r_strict["data"]["success"], false);

    // Batch: all validated first; invalid batch does ZERO writes; valid batch = ONE undo block.
    let undo_before = undo_log.borrow().len();
    let writes_before_bad = lua.load("return __q_writes_21").eval::<i64>().unwrap();
    let bad = call_lua(&lua, temp.path(), "fx.batch_set_params", json!({
        "track_index": 0,
        "entries": [
            {"fx_index": 0, "param": 6, "normalized_value": 0.221},
            {"fx_index": 0, "param": 999, "normalized_value": 0.5},
        ],
    }));
    assert_eq!(bad["ok"], false, "{bad}");
    assert_eq!(lua.load("return __q_writes_21").eval::<i64>().unwrap(), writes_before_bad, "invalid batch must perform zero writes");
    assert_eq!(undo_log.borrow().len(), undo_before);

    let ok = call_lua(&lua, temp.path(), "fx.batch_set_params", json!({
        "track_index": 0,
        "entries": [
            {"fx_index": 0, "param": 6, "normalized_value": 0.221},
            {"fx_index": 0, "param": 7, "normalized_value": 0.65},
            {"fx_index": 0, "param": 8, "value": 0.42, "normalized": true},
        ],
    }));
    assert_eq!(ok["ok"], true, "{ok}");
    assert_eq!(ok["data"]["success"], true, "{ok}");
    assert_eq!(ok["data"]["applied"], 3, "{ok}");
    assert_eq!(ok["data"]["quantized_count"], 1, "{ok}");
    assert_eq!(ok["data"]["exact_count"], 2, "{ok}");
    assert_eq!(undo_log.borrow().len(), undo_before + 1, "batch must produce exactly ONE undo point");
}

#[test]
fn lua_21_render_peak_0dbfs_speed_workrender_and_fx_chain_render() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();
    lua.load(
        r#"
        __cfg_vars_21 = { workrender = "17" }
        reaper.get_config_var_string = function(k)
          if __cfg_vars_21[k] ~= nil then return true, __cfg_vars_21[k] end
          return false, ""
        end
        __render_stats_reads_21 = 0
        local orig_gspis = reaper.GetSetProjectInfo_String
        reaper.GetSetProjectInfo_String = function(p, key, val, set)
          if tostring(key):find("^RENDER_STATS") then __render_stats_reads_21 = __render_stats_reads_21 + 1 end
          return orig_gspis(p, key, val, set)
        end
        reaper.set_config_var_string = function(k, v, _)
          __cfg_vars_21[k] = tostring(v)
          return 1
        end
        reaper.CalculateNormalization = function(src, mode, target_db, _, _)
          if src.path:find("zero_mix") then
            if target_db == 0 then return 1.0 end
            if target_db == -6 then return 0.5011872336 end
            return 0.5011872336
          end
          if target_db == 0 then return 3.9810717 end
          return 3.9810717 * 0.5011872
        end
        "#,
    )
    .exec()
    .unwrap();

    let out_wav = temp.path().join("zero_mix.wav").to_string_lossy().into_owned();
    let r = call_lua(&lua, temp.path(), "render.project", json!({
        "output_path": out_wav, "start_time": 0.0, "end_time": 10.0, "overwrite": true, "workrender": 16,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["silent"], false, "0 dBFS file must never be silent:true: {r}");
    assert!((r["data"]["peak_dbfs"].as_f64().unwrap()).abs() < 1e-6, "{r}");
    assert_eq!(r["data"]["files"][0]["silent"], false);
    assert!(r["data"]["render_wall_seconds"].is_number(), "{r}");
    assert!(r["data"]["render_speed_ratio"].is_number(), "{r}");
    assert!(r["data"]["render_speed"].is_string(), "{r}");
    assert_eq!(r["data"]["workrender_before"], 17);
    assert_eq!(r["data"]["workrender_override"], 16);
    assert_eq!(lua.load("return __render_stats_reads_21").eval::<i64>().unwrap(), 0,
        "render must NEVER query RENDER_STATS API (pops modal preference prompt on clean REAPER)");
    let wr_now: String = lua.load("return __cfg_vars_21.workrender").eval().unwrap();
    assert_eq!(wr_now, "17", "workrender must be restored after render");

    // Live render_fx_chain_to_file on cached input file with master FX chain: temp track deleted and master FX re-enabled.
    lua.load(
        r#"
        __master_en_21 = { [0] = true, [1] = true }
        __fx_copied_21 = {}
        reaper.GetMasterTrack = function() return 9001 end
        reaper.TrackFX_GetCount = function(tr) return tr == 9001 and 2 or 0 end
        reaper.TrackFX_GetNumParams = function() return 2 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, p == 0 and "Bypass" or "Gain" end
        reaper.TrackFX_GetFXName = function() return true, "Cockos ReaComp" end
        reaper.TrackFX_GetEnabled = function(_, fx) return __master_en_21[fx] ~= false end
        reaper.TrackFX_SetEnabled = function(_, fx, en) __master_en_21[fx] = en end
        reaper.TrackFX_CopyToTrack = function(_, fx, dst)
          __fx_copied_21[#__fx_copied_21 + 1] = fx
          return #__fx_copied_21 - 1
        end
        reaper.InsertTrackAtIndex = function(idx, _)
          local new_tr = { id = 9002, name = "", D_VOL = 1.0, D_PAN = 0.0, I_NCHAN = 2, I_SOLO = 0, B_MUTE = 0, I_FOLDERDEPTH = 0, selected = false }
          table.insert(__test_state.tracks, new_tr)
        end
        reaper.DeleteTrack = function(tr)
          for i, t in ipairs(__test_state.tracks) do
            if t.id == tr or t == tr then table.remove(__test_state.tracks, i); return end
          end
        end
        reaper.GetSetMediaTrackInfo_String = function(tr, k, v, set)
          if set then for _, t in ipairs(__test_state.tracks) do if t.id == tr then t.name = v end end end
          return true, ""
        end
        reaper.AddMediaItemToTrack = function(tr) return { track = tr } end
        reaper.AddTakeToMediaItem = function(it) return { item = it } end
        reaper.SetMediaItemTake_Source = function() end
        reaper.GetSetMediaItemTakeInfo_String = function() return true, "" end
        reaper.SetMediaItemInfo_Value = function() end
        reaper.DeleteTrackMediaItem = function() end
        reaper.GetMediaSourceLength = function() return 10.0, false end
        reaper.ValidatePtr2 = function() return true end
        "#,
    )
    .exec()
    .unwrap();

    let in_wav = temp.path().join("cached_premaster.wav");
    std::fs::write(&in_wav, b"fake pcm wav bytes for path open").unwrap();
    let out_fx = temp.path().join("master_preview.wav").to_string_lossy().into_owned();
    let rf = call_lua(&lua, temp.path(), "render.fx_chain_to_file", json!({
        "input_path": in_wav.to_string_lossy(), "output_path": out_fx, "overwrite": true,
    }));
    assert_eq!(rf["ok"], true, "{rf}");
    assert_eq!(rf["data"]["rendered"], true, "{rf}");
    assert_eq!(rf["data"]["fx_count_copied"], 2, "{rf}");
    assert_eq!(rf["data"]["temp_track_removed"], true);
    assert_eq!(rf["data"]["bypassed_master_fx"], true);
    let counts: bool = lua.load("return (#__test_state.tracks == 2) and __master_en_21[0] == true and __master_en_21[1] == true").eval().unwrap();
    assert!(counts, "temp track must be deleted and master FX enabled restored: {rf}");

    let dry = dry_run_lua(&lua, temp.path(), "render.fx_chain_to_file", json!({
        "input_path": in_wav.to_string_lossy(), "output_path": out_fx, "fx_indices": [1],
    }), "MCP: fx_chain_dry");
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["fx_count"], 1);
}

#[test]
fn lua_21_script_run_math_log10_and_reacomp_external_sidechain() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    let r = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "return math.log10(1000)", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["return_value"].as_f64().unwrap(), 3.0);
    let nil_code = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "return { present = 1 }", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(nil_code["ok"], true);
    assert!(nil_code["data"]["return_value"]["present"].is_number());

    // reacomp_external one-call sidechain recipe sets I_NCHAN=4, I_SRCCHAN=0, I_DSTCHAN=2, SignIn, Dry, Wet.
    lua.load(
        r#"
        __sc_params_21 = {}
        __send_ch_21 = {}
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return 10 end
        reaper.TrackFX_GetParamName = function(_, _, p)
          local m = { [0]="Thresh", [1]="Ratio", [2]="Attack", [3]="Release", [4]="Dry", [5]="Wet", [8]="SignIn" }
          return true, m[p] or ("P" .. p)
        end
        reaper.TrackFX_GetFXName = function() return true, "ReaComp" end
        reaper.TrackFX_SetParam = function(_, _, p, v) __sc_params_21[p] = v; return true end
        local __sc_norm_21 = {}
        local function fmt_sc(n) return string.format("%.1f dB", -60 + 60 * n) end
        reaper.TrackFX_GetParam = function(_, _, p) return __sc_norm_21[p] or __sc_params_21[p] or 0.5 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return __sc_norm_21[p] or 0.5 end
        reaper.TrackFX_SetParamNormalized = function(_, _, p, n) __sc_norm_21[p] = n; return true end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, n)
          if p == 0 then return true, fmt_sc(n) end
          if p == 1 then return true, string.format("%.2f", 1 + 19 * n) end
          if p == 2 then return true, string.format("%.1f ms", 0.1 + 200 * n) end
          if p == 3 then return true, string.format("%.0f ms", 1 + 3000 * n) end
          return true, string.format("%.3f", n)
        end
        reaper.TrackFX_FormatParamValue = function(_, _, p, v) return reaper.TrackFX_FormatParamValueNormalized(0, 0, p, v) end
        reaper.TrackFX_SetPinMappings = function() return true end
        reaper.GetTrackNumSends = function() return 0 end
        reaper.CreateTrackSend = function() return 0 end
        reaper.SetTrackSendInfo_Value = function(_, _, _, key, v) __send_ch_21[key] = v end
        reaper.GetTrackSendInfo_Value = function() return 0 end
        "#,
    )
    .exec()
    .unwrap();
    let sc = call_lua(&lua, temp.path(), "sidechain.setup", json!({
        "mode": "reacomp_external", "source_track": 0, "target_track": 1, "fx_index": 0,
    }));
    assert_eq!(sc["ok"], true, "{sc}");
    let nchan: i64 = lua.load("return reaper.GetMediaTrackInfo_Value(102, 'I_NCHAN')").eval().unwrap();
    assert_eq!(nchan, 4);
    assert_eq!(sc["data"]["send_index"], 0);
    let dst_ch: i64 = lua.load("return __send_ch_21.I_DSTCHAN").eval().unwrap();
    let src_ch: i64 = lua.load("return __send_ch_21.I_SRCCHAN").eval().unwrap();
    assert_eq!(dst_ch, 2);
    assert_eq!(src_ch, 0);
    assert!((lua.load("return __sc_params_21[8]").eval::<f64>().unwrap() - 0.0018450184725225).abs() < 1e-12);
    assert_eq!(lua.load("return __sc_params_21[4]").eval::<f64>().unwrap(), 0.0);
    assert_eq!(lua.load("return __sc_params_21[5]").eval::<f64>().unwrap(), 1.0);
}

#[test]
fn lua_followup_sidechain_calibrated_display_params_and_param_readback() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __sc_norms = { [0]=0.3, [1]=0.2, [2]=0.1, [3]=0.2, [8]=0 }
        __sc_raw_set_calls = 0
        local function disp_of(pi, n)
          if pi == 0 then return string.format("%.1f dB", -60 + 108 * n) end
          if pi == 1 then return string.format("%.1f", 1 + 36 * n) end
          if pi == 2 then return string.format("%.1f ms", 0.5 + 30 * n) end
          if pi == 3 then return string.format("%.0f ms", 5 + 295 * n) end
          return string.format("%.3f", n)
        end
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return 10 end
        reaper.TrackFX_GetParamName = function(_, _, p)
          local m = { [0]="Threshold", [1]="Ratio", [2]="Attack", [3]="Release", [4]="Dry", [5]="Wet", [8]="SignIn" }
          return true, m[p] or ("P" .. p)
        end
        reaper.TrackFX_GetFXName = function() return true, "ReaComp" end
        reaper.TrackFX_GetParam = function(_, _, p) return __sc_norms[p] * 0.5, 0, 1 end  -- raw != norm!
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return __sc_norms[p] end
        reaper.TrackFX_SetParam = function(_, _, p, v) if p < 8 then __sc_raw_set_calls = __sc_raw_set_calls + 1 end; __sc_norms[p] = v * 2 end
        reaper.TrackFX_SetParamNormalized = function(_, _, p, n) __sc_norms[p] = n end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, n) return true, disp_of(p, n) end
        reaper.TrackFX_FormatParamValue = function(_, _, p, raw_v) return true, disp_of(p, raw_v * 2) end
        reaper.TrackFX_SetPinMappings = function() return true end
        reaper.GetTrackNumSends = function() return 0 end
        reaper.CreateTrackSend = function() return 0 end
        reaper.SetTrackSendInfo_Value = function() end
        reaper.GetTrackSendInfo_Value = function() return 0 end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(&lua, temp.path(), "sidechain.setup", json!({
        "mode": "compress", "source_track": 0, "target_track": 1, "fx_index": 0,
        "threshold_db": -30.0, "ratio": 8.0, "attack_ms": 5.0, "release_ms": 80.0,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["success"], true, "{r}");
    assert_eq!(r["data"]["params_verified"], true, "{r}");
    let pr = r["data"]["param_readback"].as_array().expect("param_readback array");
    assert_eq!(pr.len(), 4, "{r}");
    for row in pr {
        assert_eq!(row["verified"], true, "row not verified: {row} in {r}");
    }
    let th = &pr[0];
    assert!(th["display_after"].as_str().unwrap().contains("-30.0"), "{th}");
    let ratio_v = th_or_num(&pr[1]["display_after"]);
    assert!((ratio_v - 8.0).abs() < 0.2, "ratio display {ratio_v} != 8: {r}");
    let atk_v = th_or_num(&pr[2]["display_after"]);
    assert!((atk_v - 5.0).abs() < 0.2, "attack {atk_v} != 5: {r}");
    let rel_v = th_or_num(&pr[3]["display_after"]);
    assert!((rel_v - 80.0).abs() < 0.6, "release {rel_v} != 80: {r}");
    assert_eq!(lua.load("return __sc_raw_set_calls").eval::<i64>().unwrap(), 0,
        "compress comp params (p0..p3) must never write via raw SetParam (only SignIn p8 uses raw)");
}

fn th_or_num(v: &serde_json::Value) -> f64 {
    v.as_str().and_then(|s| {
        s.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).find(|p| !p.is_empty())
    }).and_then(|s| s.parse::<f64>().ok()).unwrap_or(f64::NAN)
}

#[test]
fn lua_followup_envelope_active_defaults_and_pt_value_option() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local envs = { ["0:2"] = { key="0:2", act=false, points={} } }
        __e_envs = envs
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return 4 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, "P" .. p end
        reaper.TrackFX_GetFXName = function() return true, "FX" end
        reaper.TrackFX_GetParam = function(_, _, p) return 0.25, 0.0, 1.0 end
        reaper.TrackFX_GetParamNormalized = function() return 0.5 end
        reaper.TrackFX_SetParamNormalized = function() return true end
        reaper.TrackFX_SetParam = function() return true end
        reaper.TrackFX_FormatParamValue = function() return true, "0.00 dB" end
        reaper.TrackFX_FormatParamValueNormalized = function() return true, "0.0 dB" end
        reaper.GetFXEnvelope = function(_, fx, p, create)
          local k = fx .. ":" .. p
          local e = envs[k]
          if not e and create then e = { key=k, act=false, points={} }; envs[k] = e end
          return e
        end
        reaper.CountEnvelopePoints = function(e) return #e.points end
        reaper.GetEnvelopePoint = function(e, i)
          local pt = e.points[i+1]
          if not pt then return false end
          return true, pt[1], pt[2], pt[3] or 0, pt[4] or 0, false
        end
        reaper.InsertEnvelopePointEx = function(e, _, t, v, sh, tn)
          e.points[#e.points+1] = { t, v, sh or 0, tn or 0 }; return true
        end
        reaper.DeleteEnvelopePointEx = function(e, _, i) table.remove(e.points, i+1); return true end
        reaper.Envelope_SortPoints = function(e) table.sort(e.points, function(a,b) return a[1] < b[1] end); return true end
        reaper.GetEnvelopeStateChunk = function(e)
          return true, "PARMENV\nACT " .. (e.act and "1" or "0") .. "\nVIS 0\nARM 0\n>"
        end
        reaper.SetEnvelopeStateChunk = function(e, chunk)
          local a = chunk:match("ACT (%d)")
          if a then e.act = a == "1" end
          return true
        end
        reaper.UpdateArrange = function() end
        "#,
    )
    .exec()
    .unwrap();

    // envelope.add_points defaults active=true on pre-existing ACT 0 FX envelope.
    let add = call_lua(&lua, temp.path(), "envelope.add_points", json!({
        "track_index": 0, "fx_index": 0, "param_index": 2, "envelope_name": "P2",
        "points": [{"time": 1.0, "value": 1.0}, {"time": 2.0, "value": 0.3}],
    }));
    assert_eq!(add["ok"], true, "{add}");
    assert_eq!(add["data"]["envelope_active"], true, "{add}");
    assert_eq!(add["data"]["envelope"]["active"], true);
    assert_eq!(add["data"]["points"][0]["value"], 1.0, "envelope_add_points FX value must be raw PT direct");

    // envelope.add_points with active=false leaves ACT 0.
    let add_off = call_lua(&lua, temp.path(), "envelope.add_points", json!({
        "track_index": 0, "fx_index": 0, "param_index": 2, "envelope_name": "P2", "active": false,
        "points": [{"time": 3.0, "value": 0.5}],
    }));
    assert_eq!(add_off["ok"], true, "{add_off}");
    assert_eq!(add_off["data"]["envelope_active"], false, "{add_off}");

    // automation.apply defaults active=true and reports envelope_active; explicit active=false respected.
    let batch_on = call_lua(&lua, temp.path(), "automation.apply", json!({
        "writes": [{"track_index": 0, "fx_index": 0, "param_index": 2, "envelope_name": "P2",
                    "points": [{"time": 4.0, "value": 0.8}]}],
    }));
    assert_eq!(batch_on["ok"], true, "{batch_on}");
    assert_eq!(batch_on["data"]["writes"][0]["envelope_active"], true, "{batch_on}");

    let batch_off = call_lua(&lua, temp.path(), "automation.apply", json!({
        "writes": [{"track_index": 0, "fx_index": 0, "param_index": 2, "envelope_name": "P2",
                    "active": false, "points": [{"time": 5.0, "value": 0.2}]}],
    }));
    assert_eq!(batch_off["ok"], true, "{batch_off}");
    assert_eq!(batch_off["data"]["writes"][0]["envelope_active"], false, "{batch_off}");

    // fx.envelope_set_points pt_value direct raw PT bypasses norm conversion.
    let direct = call_lua(&lua, temp.path(), "fx.envelope_set_points", json!({
        "track_index": 0, "fx_index": 0, "param": 2,
        "points": [{"time": 10.0, "pt_value": 0.123456}],
    }));
    assert_eq!(direct["ok"], true, "{direct}");
    assert_eq!(direct["data"]["verified"], true, "{direct}");
    let landed = direct["data"]["written"][0]["landed_pt_value"].as_f64().unwrap();
    assert!((landed - 0.123456).abs() < 1e-9, "direct pt_value not preserved: {landed}");
}

#[test]
fn lua_followup_script_run_insert_media_warning() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load("reaper.InsertMedia = function(_, mode) __im_calls = (__im_calls or 0) + 1; return 1 end").exec().unwrap();
    // Default: mode 0 is blocked BEFORE any side effect with ACTION_BLOCKED and partial_effects=false.
    let r0 = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "local item = reaper.InsertMedia('a.wav', 0); reaper.SetMediaItemInfo_Value(item, 'D_POSITION', 0.0); return 7", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(r0["ok"], false, "{r0}");
    assert_eq!(r0["error"]["code"], "ACTION_BLOCKED", "{r0}");
    assert!(r0["error"]["message"].as_str().unwrap().contains("item_insert_media"), "{r0}");
    assert_eq!(r0["error"]["details"]["partial_effects"], false, "{r0}");
    let im_calls: i64 = lua.load("return __im_calls or 0").eval().unwrap();
    assert_eq!(im_calls, 0, "mode 0 must NOT reach underlying reaper.InsertMedia");

    // Explicit opt-in allow_unsafe_insert_media=true runs legacy behavior with warning.
    let r_allow = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.InsertMedia('a.wav', 0); return 7", "timeout_seconds": 5, "suppress_undo": true,
        "allow_unsafe_insert_media": true,
    }));
    assert_eq!(r_allow["ok"], true, "{r_allow}");
    assert_eq!(r_allow["data"]["return_value"], 7);
    assert_eq!(r_allow["data"]["warnings"].as_array().map(|a| a.len()), Some(1), "{r_allow}");
    assert!(r_allow["data"]["output"].as_str().unwrap().contains("WARNING"), "{r_allow}");

    let r1 = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.InsertMedia('a.wav', 1); return 8", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(r1["ok"], true);
    assert!(r1["data"]["warnings"].is_null(), "{r1}");
}

#[test]
fn lua_23_fx_envelope_delete_vst3_chunk_rejected_falls_back_to_clear() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local vst_env = { fx = 1, p = 2, act = true, points = { {0, 0.5}, {50, 0.5}, {200, 0.5} }, eguid = "{VST3ENV-1}" }
        __vst3_env_present = true
        __vst3_fb_points_cleared = false
        reaper.TrackFX_GetCount = function() return 2 end
        reaper.TrackFX_GetNumParams = function() return 10 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, p == 2 and "Offset" or ("P" .. p) end
        reaper.TrackFX_GetFXName = function() return true, "VST3: Stuttermation" end
        reaper.TrackFX_GetFXGUID = function() return "{VST3FXGUID}" end
        reaper.GetFXEnvelope = function(_, fx, p, _)
          if fx == 1 and p == 2 and __vst3_env_present then return vst_env end
          return nil
        end
        reaper.CountEnvelopePoints = function(e) return #e.points end
        reaper.GetEnvelopePoint = function(e, i)
          local pt = e.points[i + 1]
          if not pt then return false end
          return true, pt[1], pt[2], 0, 0, false
        end
        reaper.DeleteEnvelopePointEx = function(e, _, i)
          if not e.points[i + 1] then return false end
          table.remove(e.points, i + 1)
          if #e.points == 0 then __vst3_fb_points_cleared = true end
          return true
        end
        reaper.Envelope_SortPoints = function() return true end
        reaper.GetEnvelopeStateChunk = function(e)
          return true, "PARMENV\nEGUID " .. e.eguid .. "\nACT " .. (e.act and "1" or "0") .. "\nVIS 0\nARM 0\n>"
        end
        reaper.SetEnvelopeStateChunk = function(e, chunk)
          local a = chunk:match("ACT (%d)")
          if a then e.act = a == "1" end
          return true
        end
        reaper.UpdateArrange = function()
          -- Simulate REAPER dropping a deactivated 0-point VST3 PARMENV envelope after UpdateArrange.
          if __vst3_fb_points_cleared and not vst_env.act then __vst3_env_present = false end
        end
        -- Simulate VST3 <PARMENV> rewrite being rejected by REAPER chunk validation.
        reaper.GetTrackStateChunk = function()
          return true, "<TRACK\n  <VST \"VST3: Stuttermation\"\n    <PARMENV 2:12345 0 1\n      EGUID {VST3ENV-1}\n    >\n  >\n>\n"
        end
        reaper.SetTrackStateChunk = function() return false end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(&lua, temp.path(), "fx.envelope_delete", json!({
        "track_index": 0, "fx_index": 1, "param": 2,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["deleted"], true, "{r}");
    assert_eq!(r["data"]["method"], "deactivate_and_clear_points", "{r}");
    assert_eq!(r["data"]["chunk_rejected"], true, "{r}");
    assert_eq!(r["data"]["envelope_exists_after"], false, "{r}");
}

#[test]
fn lua_24_render_project_track_indices_sip_keeps_return_signal() {
    let temp = tempfile::tempdir().unwrap();
    let root_str = temp.path().to_string_lossy().replace('\\', "/");
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local state = __test_state
        state.tracks[1].B_MUTE = 0
        state.tracks[1].I_SOLO = 0
        state.tracks[2].B_MUTE = 0
        state.tracks[2].I_SOLO = 0
        state.rcfg_num = { RENDER_SETTINGS = 0, RENDER_BOUNDSFLAG = 1, RENDER_STARTPOS = 0, RENDER_ENDPOS = 10,
          RENDER_ADDTOPROJ = 0, RENDER_NORMALIZE = 0, RENDER_DELAY = 0 }
        state.rcfg_str = { RENDER_FILE = "orig", RENDER_PATTERN = "orig", RENDER_FORMAT = "evaw" }
        reaper.GetSetProjectInfo = function(_, k, v, set) if set then state.rcfg_num[k] = v end return state.rcfg_num[k] or 0 end
        reaper.GetSetProjectInfo_String = function(_, k, v, set)
          if k == "RENDER_TARGETS" then return true, (state.rcfg_str.RENDER_FILE or "") .. "/" .. (state.rcfg_str.RENDER_PATTERN or "") .. ".wav" end
          if set then state.rcfg_str[k] = v return true end
          return true, state.rcfg_str[k] or ""
        end
        reaper.GetProjectLength = function() return 10.0 end
        reaper.UpdateArrange = function() end
        reaper.Main_OnCommand = function(cmd)
          local r = state.rcfg_str.RENDER_FILE .. "/" .. state.rcfg_str.RENDER_PATTERN .. ".wav"
          local outdir = r:match("^(.*)[/\\]") or "."
          reaper.RecursiveCreateDirectory(outdir, 0)
          local f = assert(io.open(r, "wb")); f:write("WAV"); f:close()
          __obs_24 = {
            feeder_mute = state.tracks[1].B_MUTE, ret_mute = state.tracks[2].B_MUTE,
            feeder_solo = state.tracks[1].I_SOLO, ret_solo = state.tracks[2].I_SOLO,
          }
        end
        -- Simulate REAPER SIP: selected return (track idx 1, I_SOLO=2) receives signal from unmuted feeder (track idx 0).
        reaper.PCM_Source_CreateFromFile = function(p) return { path = p } end
        reaper.CalculateNormalization = function(src, _, target)
          local has_signal = __obs_24 and __obs_24.ret_solo == 2 and __obs_24.feeder_mute == 0
          local peak_lin = has_signal and 0.6 or 0
          if not has_signal then return 1.0 end
          local gain0 = 1 / peak_lin
          if target == 0 then return gain0 end
          return gain0 * 0.501187
        end
        reaper.PCM_Source_Destroy = function() end
        reaper.GetMediaSourceFileName = function() return nil end
        reaper.RecursiveCreateDirectory = function() return true end
        "#,
    )
    .exec()
    .unwrap();

    // Ensure dir exists for io.open in Main_OnCommand mock: render.project uses RENDER_FILE dir from output_path.
    let out = format!("{root_str}/sip_return.wav");
    let r = call_lua(&lua, temp.path(), "render.project", json!({
        "output_path": out, "track_indices": [1], "start_time": 1.0, "end_time": 3.0, "overwrite": true,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["silent"], false, "send-fed return with track_indices must not be silent: {r}");
    let obs = &r["data"];
    let feeder_mute: f64 = lua.load("return __obs_24.feeder_mute").eval().unwrap();
    let ret_solo: f64 = lua.load("return __obs_24.ret_solo").eval().unwrap();
    assert_eq!(feeder_mute, 0.0, "upstream feeder must NOT be B_MUTE-muted under track_indices: {obs}");
    assert_eq!(ret_solo, 2.0, "selected return must have I_SOLO=2 (Solo-In-Place) during render: {obs}");
    let after_solo: f64 = lua.load("return __test_state.tracks[2].I_SOLO").eval().unwrap();
    assert_eq!(after_solo, 0.0, "original I_SOLO must be restored after render");
}

#[test]
fn lua_25_and_26b_reaeq_no_extra_band_and_consistent_get_bands_schema() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        -- Realistic ReaEQ mock: 5 bands + Global Gain + wrapper params; SetEQParam/SetEQBandEnabled
        -- with non-existent (API bandtype, bandidx-within-type) APPENDS a new band copying band 0 (the bug).
        local band_configs = {
          [0] = { btype_code = 0, label = "Low Shelf", api_bt = 1, bandidx = 0, enabled = true, freq = 80, gain = 0, bw = 1 },
          [1] = { btype_code = 8, label = "Band", api_bt = 2, bandidx = 0, enabled = true, freq = 300, gain = 0, bw = 1 },
          [2] = { btype_code = 8, label = "Band", api_bt = 2, bandidx = 1, enabled = true, freq = 1200, gain = 0, bw = 1 },
          [3] = { btype_code = 1, label = "High Shelf", api_bt = 4, bandidx = 0, enabled = true, freq = 4000, gain = 0, bw = 1 },
          [4] = { btype_code = 4, label = "High Pass", api_bt = 0, bandidx = 0, enabled = false, freq = 40, gain = 0, bw = 1 },
        }
        local bands = band_configs
        __eq_bands_25 = bands
        local btype_map = { [0]="Low Shelf", [1]="High Shelf", [4]="High Pass", [8]="Band" }
        local api_bt_for_btype = { [0]=1, [1]=4, [4]=0, [8]=2 }

        local function band_count() local n = 0 for _ in pairs(bands) do n = n + 1 end return n end
        __eq_band_count = band_count
        local function find_band_by_addr(bt, bidx)
          local seen = 0
          for pos = 0, band_count() - 1 do
            local b = bands[pos]
            if b.api_bt == bt then
              if seen == bidx then return b, pos end
              seen = seen + 1
            end
          end
          return nil
        end
        local function slot_exists(pi) return pi >= 0 and pi < (band_count() * 3 + 4) end
        local function val_of(pi)
          local pos = math.floor(pi / 3)
          local pt = pi % 3
          local b = bands[pos]
          if not b then return 1 end
          return (pt == 0 and b.freq) or (pt == 1 and b.gain) or b.bw
        end
        local function disp_of(pi)
          local pos = math.floor(pi / 3)
          local pt = pi % 3
          local b = bands[pos]
          if not b then return string.format("%.2f dB", 0) end
          if pt == 0 then return string.format("%.1f Hz", b.freq) end
          if pt == 1 then return string.format("%.1f dB", b.gain) end
          return string.format("%.2f oct", b.bw)
        end

        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return band_count() * 3 + 4 end  -- includes Global Gain + wrapper
        reaper.TrackFX_GetEQ = function() return 0 end
        reaper.TrackFX_GetParamName = function(_, _, p) return true, p == band_count() * 3 and "Global Gain" or ("BandParam" .. p) end
        reaper.TrackFX_GetFXName = function() return true, "VST: ReaEQ (Cockos)" end
        reaper.TrackFX_GetNamedConfigParm = function(_, _, key)
          local n = tonumber(key:match("^BANDTYPE(%d+)"))
          if n then local b = bands[n]; if not b then return false, "" end return true, tostring(b.btype_code) end
          local e = tonumber(key:match("^BANDENABLED(%d+)"))
          if e then local b = bands[e]; if not b then return false, "" end return true, b.enabled and "1" or "0" end
          return false, ""
        end
        reaper.TrackFX_SetNamedConfigParm = function(_, _, key, value)
          local n = tonumber(key:match("^BANDTYPE(%d+)"))
          if n then
            local code = tonumber(value)
            if not bands[n] then return false end
            local label = btype_map[code] or "Band"
            bands[n].btype_code = code
            bands[n].label = label
            bands[n].api_bt = api_bt_for_btype[code] or 2
            return true
          end
          local e = tonumber(key:match("^BANDENABLED(%d+)"))
          if e then if not bands[e] then return false end; bands[e].enabled = value == "1"; return true end
          return true
        end
        reaper.TrackFX_GetEQParam = function(_, _, p)
          if not slot_exists(p) then return false, 0, 0, 0, 0 end
          local pos = math.floor(p / 3)
          local b = bands[pos]
          if not b then return false, -1, 0, -1, 0 end  -- Global Gain / wrapper params
          local pt = p % 3
          return true, b.api_bt, b.bandidx, pt, 0.5
        end
        reaper.TrackFX_GetParam = function(_, _, p) return val_of(p), 0, 1 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p)
          local pt = p % 3
          local val = val_of(p)
          if pt == 0 then return math.log(math.max(20, val) / 20) / math.log(1000) end
          if pt == 1 then return (val + 24) / 48 end
          return val / 4
        end
        local function phys_of(pt, v)
          if pt == 0 then return 20 * (1000 ^ v) end
          if pt == 1 then return -24 + 48 * v end
          return 4 * v
        end
        reaper.TrackFX_SetParamNormalized = function(_, _, p, v)
          local pos = math.floor(p / 3)
          local pt = p % 3
          local b = bands[pos]
          if not b then return false end
          local val = phys_of(pt, v)
          if pt == 0 then b.freq = val elseif pt == 1 then b.gain = val else b.bw = val end
          return true
        end
        reaper.TrackFX_SetParam = function(_, _, p, v)
          local pos = math.floor(p / 3)
          local pt = p % 3
          local b = bands[pos]
          if b then if pt == 0 then b.freq = v elseif pt == 1 then b.gain = v else b.bw = v end end
          return true
        end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, v)
          local pt = p % 3
          local val = phys_of(pt, v)
          if pt == 0 then return true, string.format("%.1f Hz", val) end
          if pt == 1 then return true, string.format("%.1f dB", val) end
          return true, string.format("%.2f oct", val)
        end
        reaper.TrackFX_FormatParamValue = function(_, _, p, raw_v)
          local pt = p % 3
          if p >= (band_count() * 3) then return true, "0.0 dB" end
          if pt == 0 then return true, string.format("%.1f Hz", val_of(p)) end
          if pt == 1 then return true, string.format("%.1f dB", val_of(p)) end
          return true, string.format("%.2f oct", val_of(p))
        end
        reaper.TrackFX_SetEQBandEnabled = function(_, _, bt, bi, en)
          local b = find_band_by_addr(bt, bi)
          if not b then
            -- BUGGY REAPER BEHAVIOR: creates a new band copying band 0!
            local n = band_count()
            local copy = {}
            for k, v in pairs(bands[0]) do copy[k] = v end
            copy.api_bt = bt
            local seen = 0
            for pos = 0, n - 1 do if bands[pos].api_bt == bt then seen = seen + 1 end end
            copy.bandidx = seen
            copy.enabled = en
            bands[n] = copy
            return true
          end
          b.enabled = en
          return true
        end
        reaper.TrackFX_SetEQParam = function(_, _, bt, bi, pt, val, isnorm)
          local b = find_band_by_addr(bt, bi)
          if not b then
            local n = band_count()
            local copy = {}
            for k, v in pairs(bands[0]) do copy[k] = v end
            copy.api_bt = bt
            local seen = 0
            for pos = 0, n - 1 do if bands[pos].api_bt == bt then seen = seen + 1 end end
            copy.bandidx = seen
            bands[n] = copy
            b = copy
          end
          local v = isnorm and val * 100 or val
          if pt == 0 then b.freq = v elseif pt == 1 then b.gain = v else b.bw = v end
          return true
        end
        "#,
    )
    .exec()
    .unwrap();

    // Exact #25 reproduction: band_index 0 Low Shelf -> High Shelf 6500 Hz +2.5 dB, must NOT create band 5.
    let r = call_lua(&lua, temp.path(), "fx.eq_set_band", json!({
        "track_index": 0, "fx_index": 0, "band_index": 0, "band_type": "High Shelf",
        "freq_hz": 6500.0, "gain_db": 2.5, "bw_octaves": 0.8, "enabled": true,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["success"], true, "{r}");
    assert_eq!(r["data"]["verified"], true, "{r}");
    assert_eq!(r["data"]["band_count_before"], 5, "{r}");
    assert_eq!(r["data"]["band_count_after"], 5, "{r}");
    assert_eq!(lua.load("return __eq_band_count()").eval::<i64>().unwrap(), 5, "no 6th band may be appended");
    let b4_enabled: bool = lua.load("return __eq_bands_25[4].enabled").eval().unwrap();
    assert!(!b4_enabled, "other bands enabled flags must stay untouched");

    // #26 B: fx_eq_get_bands schema consistency.
    let gb = call_lua(&lua, temp.path(), "fx.eq_get_bands", json!({"track_index": 0, "fx_index": 0}));
    assert_eq!(gb["ok"], true, "{gb}");
    let bc = gb["data"]["band_count"].as_i64().unwrap();
    let nb = gb["data"]["bands"].as_array().unwrap().len();
    let ns = gb["data"]["states"].as_array().unwrap().len();
    assert_eq!(bc as usize, nb);
    assert_eq!(nb, ns);
    assert!(gb["data"]["param_count"].as_i64().unwrap() > bc, "param_count includes global/wrapper params");
    for (i, b) in gb["data"]["bands"].as_array().unwrap().iter().enumerate() {
        assert_eq!(b["band_index"].as_i64().unwrap(), i as i64, "{b}");
        assert_eq!(b["band"].as_i64().unwrap(), i as i64);
        assert_eq!(b["type"], b["bandtype"]);
        assert!(b["bandtype"].is_i64());
        assert!(b["type_name"].is_string());
        assert!(b["gain_db"].is_number());
        let gf = b["gain_formatted"].as_str().unwrap_or("");
        assert!(gf.contains(&b["gain_db"].to_string()) || b["gain_db"].is_number());
    }
    assert!(gb["data"]["params"].as_array().unwrap().iter().any(|p| p["param_index"] == 0));

    // Round-trip bands[3].band_index into fx_eq_set_band edits band position 3 only.
    let pos3 = gb["data"]["bands"][3]["band_index"].as_i64().unwrap();
    let r3 = call_lua(&lua, temp.path(), "fx.eq_set_band", json!({
        "track_index": 0, "fx_index": 0, "band_index": pos3, "gain_db": -4.0,
    }));
    assert_eq!(r3["ok"], true, "{r3}");
    assert_eq!(r3["data"]["band_index"], 3);
    assert_eq!(lua.load("return __eq_band_count()").eval::<i64>().unwrap(), 5);
    assert!((lua.load("return __eq_bands_25[3].gain").eval::<f64>().unwrap() - (-4.0)).abs() < 0.1);
}

#[test]
fn lua_26a_project_close_last_tab_ack_then_deferred_close() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local tabs = { { handle = 501, name = "LastMix", path = "C:/mix/Last.rpp", dirty = 0 } }
        local active_h = 501
        reaper.EnumProjects = function(idx, _)
          if idx == -1 then return active_h, tabs[1] and tabs[1].path or "" end
          local t = tabs[idx + 1]
          return t and t.handle or nil, t and t.path or nil
        end
        reaper.SelectProjectInstance = function(p) active_h = p end
        reaper.IsProjectDirty = function() return 0 end
        reaper.GetProjectName = function(p) return (p == active_h or p == 0) and (tabs[1] and tabs[1].name or "(untitled)") or "" end
        __last_close_defers = {}
        reaper.defer = function(fn) __last_close_defers[#__last_close_defers + 1] = fn end
        __action_40860_calls = 0
        reaper.Main_OnCommand = function(cmd)
          if cmd == 40860 then
            __action_40860_calls = __action_40860_calls + 1
            tabs = {}
            active_h = 0
          end
        end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(&lua, temp.path(), "project.close", json!({"project_id": "501"}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["closed"], true);
    assert_eq!(r["data"]["close_scheduled_deferred"], true, "{r}");
    assert_eq!(r["data"]["closed_project_id"], "501");
    // At the moment response was written, close action must NOT have run yet (ack before teardown).
    assert_eq!(lua.load("return __action_40860_calls").eval::<i64>().unwrap(), 0,
        "Main_OnCommand(40860) must run AFTER response, on deferred tick");

    lua.load("__last_close_defers[1]()").exec().unwrap();
    assert_eq!(lua.load("return __action_40860_calls").eval::<i64>().unwrap(), 1);
}

#[test]
fn lua_26c_script_run_project_main_oncommand_explicit_action_blocked() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __mo_calls = 0
        reaper.Main_OnCommand = function() __mo_calls = __mo_calls + 1 end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.Main_OnCommand(40026, 0); return 'closed'", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"]["code"], "ACTION_BLOCKED", "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("project_close"), "{r}");
    assert_eq!(r["error"]["details"]["blocked_actions"], json!([40026]));
    assert_eq!(lua.load("return __mo_calls").eval::<i64>().unwrap(), 0, "blocked action must not execute");

    // pcall-wrapped blocked action: script succeeds, but blocked_actions and warnings surface it explicitly.
    let r2 = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "local ok = pcall(reaper.Main_OnCommand, 40026, 0); return tostring(ok)", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["data"]["blocked_actions"], json!([40026]), "{r2}");
    assert!(r2["data"]["warnings"].as_array().is_some_and(|a| !a.is_empty()), "{r2}");
    assert_eq!(lua.load("return __mo_calls").eval::<i64>().unwrap(), 0);

    // Non-blocked actions still run normally.
    let r3 = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.Main_OnCommand(12345, 0); return 1", "timeout_seconds": 5, "suppress_undo": true,
    }));
    assert_eq!(r3["ok"], true, "{r3}");
    assert_eq!(lua.load("return __mo_calls").eval::<i64>().unwrap(), 1);
}

#[test]
fn review_internal_reacomp_recipe_uses_calibrated_display_strings_not_raw_setparam() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local vals = { [0] = 0.5, [1] = 0.2, [2] = 0.1, [3] = 0.2, [11] = 1.0 }
        __rv_vals = vals
        __rv_raw_p = 0
        local function fmt_disp(p, n)
          if p == 0 then return string.format("%.2f dB", -60 + 100 * n) end
          if p == 1 then return string.format("%.2f:1", 1 + 49 * n) end
          if p == 2 then return string.format("%.1f ms", n * 200) end
          if p == 3 then return string.format("%.1f ms", n * 2000) end
          return string.format("%.2f dB", -60 + 120 * n)
        end
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return 20 end
        reaper.TrackFX_GetParamName = function() return true, "Param" end
        reaper.TrackFX_GetFXName = function() return true, "ReaComp" end
        reaper.TrackFX_GetParam = function(_, _, p) return vals[p] * 0.5, 0, 1 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return vals[p] end
        reaper.TrackFX_SetParam = function(_, _, p, v) __rv_raw_p = __rv_raw_p + 1; vals[p] = v end
        reaper.TrackFX_SetParamNormalized = function(_, _, p, v) vals[p] = v; return true end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, p, v) return true, fmt_disp(p, v) end
        reaper.TrackFX_FormatParamValue = function(_, _, p, r) return true, fmt_disp(p, r * 2) end
        reaper.PreventUIRefresh = function() end
        reaper.UpdateArrange = function() end
        reaper.TrackFX_AddByName = function() return 0 end
        reaper.TrackFX_SetPresetByIndex = function() return true end
        reaper.TrackFX_SetPreset = function() return true end
        reaper.TrackFX_GetPreset = function() return true, "Preset" end
        reaper.TrackFX_GetEnabled = function() return true end
        reaper.TrackFX_SetEnabled = function() return true end
        "#,
    )
    .exec()
    .unwrap();

    let r = call_lua(&lua, temp.path(), "fx.setup_chain", json!({
        "tracks": [{"track_index": 0, "fx_chain": [
            {"name": "ReaComp", "add_mode": "find_or_add", "params_by_index": {
                "0": "-30.00 dB", "1": "4.00", "2": "5.00 ms", "3": "80.00 ms", "11": "2.00 dB"
            }}
        ]}],
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(lua.load("return __rv_raw_p").eval::<i64>().unwrap(), 0, "string formatted values must never use raw SetParam");
    // Mock format_norm maps: threshold n -> -60+100n dB, attack n -> 200n ms; verify exact calibrated landings.
    assert!((lua.load("return __rv_vals[0]").eval::<f64>().unwrap() - 0.30).abs() < 1e-3,
        "threshold -30 dB must land at norm 0.30, not raw formula 10^(-30/20)");
    assert!((lua.load("return __rv_vals[2]").eval::<f64>().unwrap() - 0.025).abs() < 1e-3,
        "attack 5 ms must land at norm 0.025");
}

#[test]
fn bcd_fx_params_pagination_envelope_missing_and_inventory_matching() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();

    lua.load(r#"
        __fxm = { {n="Gain", v=0.5}, {n="Ratio", v=0.2}, {n="Mix", v=0.8}, {n="Attack", v=0.1} }
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetFXName = function() return true, "MockComp" end
        reaper.TrackFX_GetPreset = function() return true, "Default" end
        reaper.TrackFX_GetEnabled = function() return true end
        reaper.TrackFX_GetNumParams = function() return #__fxm end
        reaper.TrackFX_GetParamName = function(tr, fx, i) return true, __fxm[i + 1].n end
        reaper.TrackFX_GetParam = function(tr, fx, i) local p = __fxm[i + 1] return p.v, 0, 1 end
        reaper.TrackFX_GetParamNormalized = function(tr, fx, i) return __fxm[i + 1].v end
        reaper.TrackFX_FormatParamValue = function(tr, fx, i, v) return true, tostring(v) end
    "#).exec().unwrap();
    let page1 = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0, "max_results": 1, "offset": 0}),
    );
    assert_eq!(page1["ok"], true, "{page1}");
    assert_eq!(page1["data"]["max_results"], 1);
    assert_eq!(page1["data"]["params_shown"], 1);
    assert_eq!(page1["data"]["total_matched"], 4);
    assert_eq!(page1["data"]["has_more"], true);
    assert_eq!(page1["data"]["next_offset"], 1);
    let page_last = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0, "max_results": 1, "offset": 3}),
    );
    assert_eq!(page_last["data"]["params"][0]["name"], "Attack");
    assert_eq!(page_last["data"]["has_more"], false);
    assert_eq!(page_last["data"]["next_offset"], Value::Null);

    let default_page = call_lua(
        &lua,
        temp.path(),
        "fx.get_params",
        json!({"track_index": 0, "fx_index": 0}),
    );
    assert_eq!(default_page["data"]["max_results"], 64);

    lua.load("reaper.GetFXEnvelope = function() return nil end").exec().unwrap();
    let missing_fx_env = call_lua(
        &lua,
        temp.path(),
        "envelope.get_points",
        json!({"track_index": 0, "envelope_name": "Volume", "fx_index": 0, "param_index": 1}),
    );
    assert_eq!(missing_fx_env["ok"], true, "{missing_fx_env}");
    assert_eq!(missing_fx_env["data"]["envelope_exists"], false);

    lua.load(
        r#"
        local names = {
          "VST3: Pro-L (FabFilter)",
          "VST3: Pro-L 2 (FabFilter)",
          "VST3: ValhallaRoom (Valhalla)",
          "VST3: ValhallaDelay (Valhalla)",
          "VST3i: Kontakt 8 (Native Instruments)",
        }
        reaper.EnumInstalledFX = function(i)
          if i < #names then return true, names[i + 1], "id" end
          return false, "", ""
        end
        "#,
    )
    .exec()
    .unwrap();

    let lim = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "limiter"}),
    );
    assert_eq!(lim["data"]["best"], "VST3: Pro-L 2 (FabFilter)");
    assert_eq!(lim["data"]["available"][0], "VST3: Pro-L 2 (FabFilter)");
    assert_eq!(lim["data"]["available"].as_array().unwrap().len(), 2);

    let rev = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"category": "reverb"}),
    );
    assert_eq!(rev["data"]["best"], "VST3: ValhallaRoom (Valhalla)");
    assert_eq!(rev["data"]["available"][0], "VST3: ValhallaRoom (Valhalla)");

    let compact_inv = call_lua(&lua, temp.path(), "fx.list_installed", json!({}));
    assert!(compact_inv["data"].get("all_installed").is_none());
    assert_eq!(compact_inv["data"]["installed_fx_count"], 4);
    assert_eq!(compact_inv["data"]["excluded_instrument_count"], 1);
    assert_eq!(compact_inv["data"]["best_reverb"], "VST3: ValhallaRoom (Valhalla)");

    let fx_only = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"include_all_installed": true}),
    );
    assert_eq!(fx_only["data"]["all_installed"].as_array().unwrap().len(), 4);
    let with_inst = call_lua(
        &lua,
        temp.path(),
        "fx.list_installed",
        json!({"full_list": true, "include_instruments": true}),
    );
    assert_eq!(with_inst["data"]["all_installed"].as_array().unwrap().len(), 5);
}

#[test]
fn d_fx_set_param_verify_readback_false_and_batch_normalized() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();

    // Simulate cached-getter VST3: writes succeed on audio thread (counted), getters stay stale at 0.11.
    lua.load(
        r#"
        __writes = 0
        __written_norms = {}
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetFXName = function() return true, "CachedGetterVST" end
        reaper.TrackFX_GetNumParams = function(tr, fx) return 4 end
        reaper.TrackFX_GetParamName = function(tr, fx, p, buf) return true, "Param " .. p end
        reaper.TrackFX_SetParamNormalized = function(tr, fx, p, v)
          __writes = __writes + 1
          __written_norms[p] = v
          return true
        end
        reaper.TrackFX_GetParamNormalized = function() return 0.11 end
        reaper.TrackFX_GetParam = function() return 0.11, 0, 1 end
        reaper.TrackFX_FormatParamValue = function() return true, "stale" end
        reaper.TrackFX_FormatParamValueNormalized = function(tr, fx, p, v) return true, string.format("%.2f norm", v) end
        "#,
    )
    .exec()
    .unwrap();

    let unverified = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 0, "param_index": 2, "normalized_value": 0.42, "verify_readback": false}),
    );
    assert_eq!(unverified["ok"], true, "{unverified}");
    assert_eq!(unverified["data"]["written"], true);
    assert_eq!(unverified["data"]["readback_skipped"], true);
    assert_eq!(unverified["data"]["readback_verified"], false);
    assert_eq!(unverified["data"]["verified"], false);
    assert_eq!(unverified["data"]["pending_settle"], false);
    assert_eq!(unverified["data"]["param"], 2);
    assert_eq!(unverified["data"]["param_index"], 2);
    assert_eq!(unverified["data"]["target_norm"], 0.42);

    let default_checked = call_lua(
        &lua,
        temp.path(),
        "fx.set_param",
        json!({"track_index": 0, "fx_index": 0, "param": 2, "normalized_value": 0.42}),
    );
    assert_eq!(default_checked["data"]["verified"], false);
    assert_eq!(default_checked["data"]["readback_skipped"], false);

    // Batch normalized with verify_readback=false: 2 writes in one handler call, no settle.
    let before = unverified["data"].is_object();
    assert!(before);
    let batch = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_params_normalized",
        json!({
            "track_index": 0, "fx_index": 0, "verify_readback": false,
            "values": [
                {"param_index": 1, "normalized_value": 0.33},
                {"param": 3, "normalized_value": 0.77}
            ]
        }),
    );
    assert_eq!(batch["ok"], true, "{batch}");
    assert_eq!(batch["data"]["written_count"], 2);
    assert_eq!(batch["data"]["total"], 2);
    assert_eq!(batch["data"]["results"][0]["formatted_from_target"], "0.33 norm");
    assert_eq!(batch["data"]["results"][1]["param"], 3);

    let w_before: i64 = lua.globals().get("__writes").unwrap();
    let bad_batch = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_params_normalized",
        json!({
            "track_index": 0, "fx_index": 0,
            "values": [
                {"param": 1, "normalized_value": 0.5},
                {"param": 2, "normalized_value": 1.7}
            ]
        }),
    );
    assert_eq!(bad_batch["ok"], false);
    let w_after: i64 = lua.globals().get("__writes").unwrap();
    assert_eq!(w_before, w_after, "invalid batch must not write any parameter");

    let writes_recorded = lua.load("return __written_norms[1], __written_norms[3]").eval::<(f64, f64)>().unwrap();
    assert!((writes_recorded.0 - 0.33).abs() < 1e-6);
    assert!((writes_recorded.1 - 0.77).abs() < 1e-6);
}

#[test]
fn e_script_run_partial_effects_warnings_fuzzy_and_atomic_undo() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(r#"
        __cc = 100
        __undo_calls = 0
        __cur_pos = 0
        __entry_labels = {}
        __no_undo_block = false
        __force_undo_zero = false
        reaper.GetProjectStateChangeCount = function() return __cc end
        reaper.SetTrackName = function() __cc = __cc + 1 end
        reaper.TrackFX_GetNumParams = function() return 4 end
        reaper.TrackFX_GetNumParameters_alias_unused = function() return 4 end
        reaper.Undo_GetCurEntry = function() return __cur_pos end
        reaper.Undo_EndBlock = function(lbl)
          if not __no_undo_block then
            __cur_pos = __cur_pos + 1
            __entry_labels[__cur_pos] = lbl or "MCP: script_run"
          end
        end
        reaper.Undo_CanUndo2 = function() return __undo_label_now or __entry_labels[__cur_pos] or "MCP: script_run" end
        reaper.Undo_DoUndo2 = function()
          __undo_calls = __undo_calls + 1
          if __force_undo_zero then return 0 end -- real REAPER Undo_DoUndo2 returns integer 0 on failure
          __cur_pos = math.max(0, __cur_pos - 1)
          return 1
        end
    "#).exec().unwrap();

    // 1. Mid-execution error after mutation: partial_effects=true, warnings/undo_label preserved, fuzzy hint present.
    let r = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "print('before crash marker'); reaper.SetTrackName(nil, 'x'); reaper.TrackFX_GetNumParameters(nil, 0)",
        "timeout_seconds": 5,
    }));
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"]["code"], "SCRIPT_FAILED", "{r}");
    assert_eq!(r["error"]["details"]["partial_effects"], true, "{r}");
    assert_eq!(r["error"]["details"]["pre_execution"], Value::Null);
    assert!(r["error"]["details"]["undo_label"].is_string(), "{r}");
    assert!(r["error"]["details"]["output_tail"].as_str().unwrap_or("").contains("before crash marker"), "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("Closest API: TrackFX_GetNumParams"), "{r}");
    assert_eq!(r["error"]["details"]["did_you_mean"][0], "TrackFX_GetNumParams", "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("partial changes remain in project"), "{r}");
    let mlen = r["error"]["message"].as_str().unwrap().len();
    assert!(mlen < 2600, "message should stay compact for token economy, got {mlen}");
    assert_eq!(lua.load("return __undo_calls").eval::<i64>().unwrap(), 0);

    // 2. atomic_undo=true with matching undo label -> rolled_back=true and Undo_DoUndo2 called once.
    let r_atomic = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.SetTrackName(nil, 'y'); reaper.TrackFX_GetNumParameters(nil, 0)",
        "timeout_seconds": 5, "atomic_undo": true,
    }));
    assert_eq!(r_atomic["ok"], false);
    assert_eq!(r_atomic["error"]["details"]["rolled_back"], true, "{r_atomic}");
    assert_eq!(r_atomic["error"]["details"]["rollback_warning"], Value::Null, "{r_atomic}");
    assert!(!r_atomic["error"]["message"].as_str().unwrap_or("").contains("atomic_undo Undo_DoUndo2 failed"), "{r_atomic}");
    assert_eq!(lua.load("return __undo_calls").eval::<i64>().unwrap(), 1);
    assert_eq!(lua.load("return __cur_pos").eval::<i64>().unwrap(), 1);

    // 2b. Undo_DoUndo2 integer 0 failure reports rolled_back=false WITH explicit rollback_warning (never ok_ret ~= false).
    lua.load("__force_undo_zero = true").exec().unwrap();
    let r_ufail = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.SetTrackName(nil, 'u'); reaper.TrackFX_GetNumParameters(nil, 0)",
        "timeout_seconds": 5, "atomic_undo": true,
    }));
    assert_eq!(r_ufail["error"]["details"]["rolled_back"], false, "{r_ufail}");
    assert_eq!(r_ufail["error"]["details"]["rollback_warning"], "atomic_undo Undo_DoUndo2 failed", "{r_ufail}");
    lua.load("__force_undo_zero = false").exec().unwrap();
    let calls_before_noop: i64 = lua.load("return __undo_calls").eval::<i64>().unwrap();

    // 3b. Script added NO new undo entry but previous entry has the SAME label -> must NEVER undo prior entry.
    lua.load("__no_undo_block = true; __undo_label_now = nil").exec().unwrap();
    let r_noop = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.SetTrackName(nil, 'noop'); error('after selection/no undo entry', 0)",
        "timeout_seconds": 5, "atomic_undo": true,
    }));
    assert_eq!(r_noop["error"]["details"]["rolled_back"], false, "{r_noop}");
    assert_eq!(lua.load("return __undo_calls").eval::<i64>().unwrap(), calls_before_noop, "must not undo a previous same-label script_run: {r_noop}");
    lua.load("__no_undo_block = false").exec().unwrap();

    // 3. atomic_undo protection: unrelated current undo label -> never undo user history.
    lua.load("__undo_label_now = 'user unrelated previous edit'").exec().unwrap();
    let r_protect = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.SetTrackName(nil, 'z'); reaper.TrackFX_GetNumParameters(nil, 0)",
        "timeout_seconds": 5, "atomic_undo": true,
    }));
    assert_eq!(r_protect["error"]["details"]["rolled_back"], false, "{r_protect}");
    assert_eq!(lua.load("return __undo_calls").eval::<i64>().unwrap(), calls_before_noop);

    // 4. Read-only script failing before any mutation: partial_effects=false.
    lua.load("__undo_label_now = nil").exec().unwrap();
    let r_clean = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.TrackFX_GetNumParameters(nil, 0)", "timeout_seconds": 5,
    }));
    assert_eq!(r_clean["ok"], false);
    assert_eq!(r_clean["error"]["details"]["partial_effects"], false, "{r_clean}");
    assert!(r_clean["error"]["message"].as_str().unwrap().contains("Closest API: TrackFX_GetNumParams"));

    // 5. InsertMedia mode 0 blocked mid-script AFTER earlier mutation: partial_effects=true, error.action hints.
    lua.load("reaper.InsertMedia = function() __im_ran = true; return 1 end").exec().unwrap();
    let r_im_late = call_lua(&lua, temp.path(), "script.run", json!({
        "code": "reaper.SetTrackName(nil, 'x'); local item = reaper.InsertMedia('a.wav', 0); return item",
        "timeout_seconds": 5,
    }));
    assert_eq!(r_im_late["ok"], false);
    assert_eq!(r_im_late["error"]["code"], "ACTION_BLOCKED", "{r_im_late}");
    assert_eq!(r_im_late["error"]["details"]["partial_effects"], true);
    assert!(!lua.load("return __im_ran == true").eval::<bool>().unwrap());
}

#[test]
fn f_fx_set_chunk_splices_preserving_fxid_and_checks_counts() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(r#"
        __chunk = table.concat({
          "<TRACK",
          "  <FXCHAIN",
          "    SHOW 0",
          "    BYPASS 0 0 0",
          [[    <VST "VST3: PluginA"]],
          "      VAL 0 0.1",
          "      VAL 1 0.2",
          "    >",
          "    FXID {GUID-AAAA}",
          "    BYPASS 0 0 0",
          [[    <VST "VST3: PluginB"]],
          "      VAL 0 0.3",
          "      VAL 1 0.4",
          "    >",
          "    FXID {GUID-BBBB}",
          "  >",
          ">",
        }, "\n") .. "\n"
        __norms = { [0] = { [0] = 0.1, [1] = 0.2 }, [1] = { [0] = 0.3, [1] = 0.4 } }
        reaper.TrackFX_GetCount = function() return 2 end
        reaper.TrackFX_GetFXName = function(tr, i) return true, (i == 0 and "VST3: PluginA" or "VST3: PluginB") end
        reaper.TrackFX_GetNumParams = function() return 2 end
        reaper.TrackFX_GetParamNormalized = function(tr, i, p) return __norms[i][p] end
        reaper.GetTrackStateChunk = function(tr) return true, __chunk end
        reaper.SetTrackStateChunk = function(tr, new_chunk)
          __chunk = new_chunk
          local fx_slot = -1
          for ln in (new_chunk .. "\n"):gmatch("([^\n]*)\n") do
            local trimmed = ln:gsub("^%s+", ""):gsub("%s+$", "")
            if trimmed == "BYPASS 0 0 0" then fx_slot = fx_slot + 1 end
            local a, b = trimmed:match("^VAL (%d+) ([%d%.]+)$")
            if a and b and fx_slot >= 0 then __norms[fx_slot][tonumber(a)] = tonumber(b) end
          end
          return true
        end
        reaper.GetProjectStateChangeCount = function() return 10 end
        reaper.Undo_OnStateChangeEx2 = function() end
    "#).exec().unwrap();

    let before_chunk: String = lua.load("return __chunk").eval().unwrap();

    // dry_run must not write anything
    let dry = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 1, "dry_run": true,
        "chunk": "BYPASS 0 0 0\n<VST PluginB>\n"
    }));
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["dry_run"], true);
    assert_eq!(lua.load("return __chunk").eval::<String>().unwrap(), before_chunk);

    // Real splice of slot 1 via <VST> block text without BYPASS, containing donor FXID that must be stripped.
    let w = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 1,
        "chunk": r#"<VST "VST3: PluginB"
  VAL 0 0.91
  VAL 1 0.92
>
FXID {DONOR-GUID}
"#
    }));
    assert_eq!(w["ok"], true, "{w}");
    assert_eq!(w["data"]["fx_count_after"], 2);
    assert_eq!(w["data"]["state_verified"], true, "{w}");
    assert_eq!(w["data"]["params_changed"], 2);
    let after_chunk: String = lua.load("return __chunk").eval().unwrap();
    assert!(after_chunk.contains("FXID {GUID-BBBB}"), "{after_chunk}");
    assert!(after_chunk.contains("FXID {GUID-AAAA}"), "{after_chunk}");
    assert!(!after_chunk.contains("DONOR-GUID"), "donor FXID must not leak into target slot: {after_chunk}");
    assert!(after_chunk.contains("VAL 0 0.1"), "slot 0 state must remain untouched: {after_chunk}");
    assert!(after_chunk.contains("VAL 0 0.91"), "{after_chunk}");


    // Invalid fx_index rejected before any write.
    let bad = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 9, "chunk": r#"BYPASS 0 0 0
<VST x>
>
"#
    }));
    assert_eq!(bad["ok"], false);
    assert!(bad["error"]["message"].as_str().unwrap().contains("out of range"));

    // Layout mismatch protection: BYPASS count != TrackFX_GetCount
    lua.load("reaper.TrackFX_GetCount = function() return 3 end").exec().unwrap();
    let mismatch = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0, "chunk": r#"BYPASS 0 0 0
<VST "VST3: X">
>
"#
    }));
    assert_eq!(mismatch["ok"], false, "{mismatch}");
    assert!(mismatch["error"]["message"].as_str().unwrap().contains("refusing to splice blindly"));
}

#[test]
fn f_render_project_preserve_dirty_and_render_cfg_passthrough() {
    let temp = tempfile::tempdir().unwrap();
    let root_str = temp.path().to_str().unwrap().replace('\\', "/");
    let lua = start_lua(temp.path()).unwrap();
    let src = r#"
        __rcfg_num = { RENDER_SETTINGS=0, RENDER_BOUNDSFLAG=1, RENDER_STARTPOS=0, RENDER_ENDPOS=10, RENDER_ADDTOPROJ=0, RENDER_NORMALIZE=0, RENDER_DELAY=0 }
        __rcfg_str = { RENDER_FILE="orig_dir", RENDER_PATTERN="orig_pat", RENDER_FORMAT="orig_fmt", RENDER_TARGETS="" }
        __dirty = 0
        __undo_do = 0
        __cur_undo_lbl = ""
        reaper.GetSetProjectInfo = function(_, k, v, set)
          if set then __rcfg_num[k] = v; __dirty = 1; return 1 end
          return __rcfg_num[k] or 0
        end
        reaper.GetSetProjectInfo_String = function(_, k, v, set)
          if k == "RENDER_TARGETS" and not set then return true, __rcfg_str.RENDER_TARGETS or "" end
          if set then __rcfg_str[k] = v; __dirty = 1; return true end
          return true, __rcfg_str[k] or ""
        end
        reaper.IsProjectDirty = function() return __dirty end
        reaper.GetProjectLength = function() return 10.0 end
        reaper.CountTracks = function() return 0 end
        reaper.CountMediaItems = function() return 0 end
        reaper.Undo_BeginBlock = function() end
        reaper.Undo_EndBlock = function(lbl) __cur_undo_lbl = lbl end
        reaper.Undo_CanUndo2 = function() return __cur_undo_lbl end
        reaper.Undo_DoUndo2 = function() __undo_do = __undo_do + 1; __dirty = 0; return true end
        reaper.UpdateArrange = function() end
        reaper.Main_OnCommand = function(cmd)
          if cmd == 42230 then
            __rendered_fmt = __rcfg_str.RENDER_FORMAT
            local f = io.open("__OUT_PATH__", "wb"); if f then f:write("AUDIO"); f:close() end
          end
        end
        reaper.PCM_Source_CreateFromFile = function(path) local f = io.open(path, "rb"); if not f then return nil end; f:close(); return { path = path } end
        reaper.CalculateNormalization = function(_, _, target_db) if target_db == 0 then return 10 ^ (9 / 20) end return 0.1 end
        reaper.PCM_Source_Destroy = function() end
        reaper.GetMediaSourceFileName = function() return nil end
        reaper.GetMediaSourceLength = function() return 2.0 end
        reaper.ValidatePtr2 = function() return true end
        reaper.GetProjectStateChangeCount = function() return 1 end
    "#;
    lua.load(src.replace("__OUT_PATH__", &format!("{root_str}/pd.wav")).as_str()).exec().unwrap();

    let p = format!("{root_str}/pd.wav");
    let r = call_lua(&lua, temp.path(), "render.project", json!({
        "output_path": p, "preserve_dirty": true, "overwrite": true,
        "render_cfg_base64": "ZXZhdyAgAQ==", "start_time": 0.0, "end_time": 2.0,
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["preserve_dirty"], true);
    assert_eq!(r["data"]["dirty_preserved"], true, "{r}");
    assert_eq!(r["data"]["undo_cursor_restored"], true, "{r}");
    assert_eq!(r["data"]["dirty_after"], 0);
    assert_eq!(lua.load("return __undo_do").eval::<i64>().unwrap(), 1);
    assert_eq!(lua.load("return __rendered_fmt").eval::<String>().unwrap(), "ZXZhdyAgAQ==");
    assert_eq!(lua.load("return __rcfg_str.RENDER_FORMAT").eval::<String>().unwrap(), "orig_fmt");
    // Undo cursor index branch (coalesced net-zero block -> cursor already at start): undo_cursor_restored=true without Undo_DoUndo2.
    lua.load("__cur_entry = 7; reaper.Undo_GetCurEntry = function() return __cur_entry end; reaper.Undo_EndBlock = function(lbl) __cur_undo_lbl = lbl; __dirty = 0 end; __undo_do = 0").exec().unwrap();
    let r2 = call_lua(&lua, temp.path(), "render.project", json!({
        "output_path": p.clone(), "preserve_dirty": true, "overwrite": true,
        "start_time": 0.0, "end_time": 2.0,
    }));
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["data"]["dirty_preserved"], true, "{r2}");
    assert_eq!(r2["data"]["undo_cursor_restored"], true, "{r2}");
    assert_eq!(lua.load("return __undo_do").eval::<i64>().unwrap(), 0);
    assert!(r2["data"]["preserve_dirty_note"].as_str().unwrap().contains("undo_cursor_restored=true"));

    // Rejected RENDER_FORMAT write -> abort before render (Main_OnCommand 42230 never called).
    lua.load(r#"
        __render_called = 0
        __orig_fmt_fn = reaper.GetSetProjectInfo_String
        reaper.GetSetProjectInfo_String = function(proj, k, v, set)
          if k == "RENDER_FORMAT" and set then return false end
          return __orig_fmt_fn(proj, k, v, set)
        end
        local orig_main = reaper.Main_OnCommand
        reaper.Main_OnCommand = function(cmd)
          if cmd == 42230 then __render_called = __render_called + 1 end
          return orig_main(cmd)
        end
    "#).exec().unwrap();
    let r3 = call_lua(&lua, temp.path(), "render.project", json!({
        "output_path": format!("{root_str}/pd3.wav"), "overwrite": true,
        "start_time": 0.0, "end_time": 2.0,
    }));
    assert_eq!(r3["ok"], false, "{r3}");
    assert!(r3["error"]["message"].as_str().unwrap().contains("RENDER_FORMAT write rejected"), "{r3}");
    assert_eq!(lua.load("return __render_called").eval::<i64>().unwrap(), 0);
}



#[test]
fn issue33_binary_chunk_valid_utf8_json_and_base64_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(r#"
        __bin_seq = string.char(177, 199, 1, 2, 34, 92)
        __orig_track_chunk = table.concat({
          "<TRACK",
          "  <FXCHAIN",
          "    BYPASS 0 0 0",
          "    <VST \"VST3: Ozone Mock\"",
          "      VAL 0 0.5",
          "    >",
          "MULTIFXLINK 0",
          "PRESETNAME " .. __bin_seq,
          "    FXID {ORIG-GUID}",
          "  >",
          ">",
        }, "\n") .. "\n"
        __applied_chunk = nil
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetFXName = function() return true, "VST3: Ozone Mock" end
        reaper.TrackFX_GetNumParams = function() return 2 end
        reaper.TrackFX_GetParamNormalized = function(tr, fx, p) return p == 0 and 0.25 or 0.75 end
        reaper.GetTrackStateChunk = function() return true, __orig_track_chunk end
        reaper.SetTrackStateChunk = function(tr, c) __applied_chunk = c; return true end
        reaper.GetProjectStateChangeCount = function() return 5 end
    "#).exec().unwrap();

    // fx.get_chunk on binary PRESETNAME must succeed and emit valid UTF-8 JSON outbox (call_lua parses with Rust serde_json).
    let g = call_lua(&lua, temp.path(), "fx.get_chunk", json!({
        "track_index": 0, "fx_index": 0, "include_params": true,
    }));
    assert_eq!(g["ok"], true, "{g}");
    assert_eq!(g["data"]["chunk_non_utf8"], true, "{g}");
    assert!(g["data"]["chunk_base64"].as_str().unwrap().len() > 100);
    assert_eq!(g["data"]["param_values"], json!([0.25, 0.75]));
    assert!(g["data"]["chunk_byte_length"].as_u64().unwrap() > 50);

    // Byte-exact round-trip via chunk_base64 into fx.set_chunk: raw binary bytes preserved 1:1 in SetTrackStateChunk.
    let b64 = g["data"]["chunk_base64"].clone();
    let s = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0, "chunk_base64": b64,
        "verify_mode": "chunk_text", "state": {"param_values": [0.25, 0.75]},
    }));
    assert_eq!(s["ok"], true, "{s}");
    let preserved: bool = lua.load("return __applied_chunk ~= nil and __applied_chunk:find(__bin_seq, 1, true) ~= nil").eval().unwrap();
    assert!(preserved, "binary PRESETNAME bytes must survive chunk_base64 -> splice -> SetTrackStateChunk byte-exactly");
}

#[test]
fn issue35_fx_set_chunk_param_equivalence_vs_recompressed_text() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(r#"
        __norms = { [0] = 0.10, [1] = 0.20 }
        __chunk = table.concat({
          "<TRACK", "  <FXCHAIN", "    BYPASS 0 0 0",
          [[    <VST "VST3: Ozone 9"]],
          "      VAL 0 0.10",
          "      VAL 1 0.20",
          "    >", "    FXID {G-1}", "  >", ">",
        }, "\n") .. "\n"
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetFXName = function() return true, "VST3: Ozone 9 (iZotope)" end
        reaper.TrackFX_GetNumParams = function() return 2 end
        reaper.TrackFX_GetParamNormalized = function(tr, fx, p) return __norms[p] end
        reaper.GetTrackStateChunk = function() return true, __chunk end
        reaper.SetTrackStateChunk = function(tr, c)
          for ln in (c .. "\n"):gmatch("([^\n]*)\n") do
            local a, b = ln:match("^%s*VAL (%d+) ([%d%.]+)")
            if a then __norms[tonumber(a)] = tonumber(b) end
          end
          __chunk = table.concat({
            "<TRACK", "  <FXCHAIN", "    BYPASS 0 0 0",
            [[    <VST "VST3: Ozone 9"]],
            "      VAL 0 " .. string.format("%.6f", __norms[0]),
            "      VAL 1 " .. string.format("%.6f", __norms[1]),
            "      RECOMPRESSED_BLOB line-different-base64-bytes",
            "    >", "    FXID {G-1}", "  >", ">",
          }, "\n") .. "\n"
          return true
        end
        reaper.GetProjectStateChangeCount = function() return 1 end
        reaper.Undo_OnStateChangeEx2 = function() end
    "#).exec().unwrap();

    // Expected params matching what we import -> verified=true in auto mode even though <VST> text differs.
    let r = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0,
        "chunk": r#"BYPASS 0 0 0
    <VST "VST3: Ozone 9">
      VAL 0 0.55
      VAL 1 0.66
    >
"#,
        "expected_params": [0.55, 0.66],
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["state_text_exact"], false, "simulated recompression must differ in text: {r}");
    assert_eq!(r["data"]["params_mismatched_count"], 0, "{r}");
    assert_eq!(r["data"]["params_compared"], 2);
    assert_eq!(r["data"]["verified"], true, "auto mode with expected_params must verify=true: {r}");

    // verify_mode='chunk_text' reports text equality (false here).
    let rt = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0, "verify_mode": "chunk_text",
        "chunk": r#"BYPASS 0 0 0
    <VST "VST3: Ozone 9">
      VAL 0 0.55
      VAL 1 0.66
    >
"#,
    }));
    assert_eq!(rt["data"]["verified"], false);

    // verify_mode='params' via state.param_values from export works without passing expected_params explicitly.
    let rs = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0, "verify_mode": "params",
        "state": {
            "chunk": "BYPASS 0 0 0\n    <VST \"VST3: Ozone 9\">\n      VAL 0 0.33\n      VAL 1 0.44\n    >\n",
            "param_values": [0.33, 0.44]
        },
    }));
    assert_eq!(rs["ok"], true, "{rs}");
    assert_eq!(rs["data"]["verified"], true, "{rs}");
    assert_eq!(rs["data"]["params_mismatched_count"], 0);

    // Wrong expected_params -> verified=false and params_mismatched_count > 0.
    let rw = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0,
        "chunk": "BYPASS 0 0 0\n    <VST \"VST3: Ozone 9\">\n      VAL 0 0.20\n    >\n",
        "expected_params": [0.95, 0.95],
    }));
    assert_eq!(rw["data"]["verified"], false, "{rw}");
    assert!(rw["data"]["params_mismatched_count"].as_u64().unwrap() >= 1);

    // verify_mode='params' without expected_params fails before writing.
    let rbad = call_lua(&lua, temp.path(), "fx.set_chunk", json!({
        "track_index": 0, "fx_index": 0, "verify_mode": "params",
        "chunk": "BYPASS 0 0 0\n    <VST \"VST3: Ozone 9\">\n      VAL 0 0.99\n    >\n",
    }));
    assert_eq!(rbad["ok"], false);
    assert!(rbad["error"]["message"].as_str().unwrap().contains("expected_params"));
}

#[test]
fn audit_track_get_state_chunk_non_utf8_reports_flag_and_base64() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __raw_chunk = "<TRACK\nNAME Lead\nPRESETNAME " .. string.char(177, 199, 128) .. "\n>"
        reaper.GetTrackStateChunk = function() return true, __raw_chunk end
        "#,
    )
    .exec()
    .unwrap();

    let res = call_lua(&lua, temp.path(), "track.get_state_chunk", json!({"track_index": 0}));
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["data"]["chunk_non_utf8"], true, "{res}");
    let expected_len: usize = lua.load("return #__raw_chunk").eval::<usize>().unwrap();
    assert_eq!(res["data"]["chunk_byte_length"], expected_len);
    let b64 = res["data"]["chunk_base64"].as_str().expect("chunk_base64 present");
    assert!(!b64.is_empty());

    lua.load(r#"reaper.GetTrackStateChunk = function() return true, "<TRACK\nNAME Lead\n>" end"#)
        .exec()
        .unwrap();
    let clean = call_lua(
        &lua,
        temp.path(),
        "track.get_state_chunk",
        json!({"track_index": 0, "include_base64": true}),
    );
    assert_eq!(clean["ok"], true, "{clean}");
    assert_eq!(clean["data"]["chunk_non_utf8"], false);
    assert_eq!(clean["data"]["chunk"], "<TRACK\nNAME Lead\n>");
    assert!(clean["data"]["chunk_base64"].is_string());
}

#[test]
fn audit_fx_batch_set_params_top_level_verify_readback_false() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        __writes = 0
        reaper.UpdateArrange = function() end
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetFXName = function() return true, "CachedGetterVST" end
        reaper.TrackFX_GetNumParams = function() return 4 end
        reaper.TrackFX_GetParamName = function(tr, fx, p) return true, "Param " .. p end
        reaper.TrackFX_SetParamNormalized = function() __writes = __writes + 1; return true end
        reaper.TrackFX_GetParamNormalized = function() return 0.11 end
        reaper.TrackFX_GetParam = function() return 0.11, 0, 1 end
        reaper.TrackFX_FormatParamValue = function() return true, "stale" end
        reaper.TrackFX_FormatParamValueNormalized = function(tr, fx, p, v) return true, string.format("%.2f norm", v) end
        "#,
    )
    .exec()
    .unwrap();

    let batch = call_lua(
        &lua,
        temp.path(),
        "fx.batch_set_params",
        json!({
            "track_index": 0, "verify_readback": false,
            "entries": [
                {"fx_index": 0, "param": 1, "normalized_value": 0.33},
                {"fx_index": 0, "param_index": 3, "normalized_value": 0.77}
            ]
        }),
    );
    assert_eq!(batch["ok"], true, "{batch}");
    assert_eq!(batch["data"]["success"], true, "{batch}");
    assert_eq!(batch["data"]["applied"], 2);
    assert_eq!(batch["data"]["failed"], 0);
    assert_eq!(batch["data"]["results"][0]["readback_skipped"], true);
    assert_eq!(batch["data"]["results"][1]["param_index"], 3);
    let writes: i64 = lua.globals().get("__writes").unwrap();
    assert_eq!(writes, 2);
}

#[test]
fn audit_render_stems_and_export_audio_abort_on_format_reject_and_restore() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();
    lua.load(
        r#"
        local orig_gsps = reaper.GetSetProjectInfo_String
        __fail_fmt_writes = 0
        reaper.GetSetProjectInfo_String = function(proj, key, val, set)
          if key == "RENDER_FORMAT" and set and __fail_fmt_writes > 0 then
            __fail_fmt_writes = __fail_fmt_writes - 1
            return false
          end
          return orig_gsps(proj, key, val, set)
        end
        "#,
    )
    .exec()
    .unwrap();

    let folder = temp.path().join("stems_fmt_reject").to_string_lossy().into_owned();
    lua.globals().set("__fail_fmt_writes", 1).unwrap();
    let stems = call_lua(
        &lua,
        temp.path(),
        "render.stems",
        json!({
            "output_folder": folder, "track_indices": [0, 1],
            "format_code": "calf", "overwrite": true,
        }),
    );
    assert_eq!(stems["ok"], false, "{stems}");
    assert!(
        stems["error"]["message"].as_str().unwrap_or("").contains("RENDER_FORMAT write rejected")
            || stems.to_string().contains("RENDER_FORMAT write rejected"),
        "{stems}"
    );
    assert_eq!(lua.globals().get::<i64>("__fail_fmt_writes").unwrap(), 0);
    assert_eq!(
        lua.globals().get::<mlua::Table>("__test_state").unwrap().get::<mlua::Table>("rcfg_str").unwrap().get::<String>("RENDER_FORMAT").unwrap(),
        "evaw",
        "RENDER_FORMAT must be restored after rejected write"
    );
    assert!(
        !command_log.borrow().iter().any(|c| c == "render_exec"),
        "render must NOT execute when RENDER_FORMAT write is rejected"
    );

    lua.globals().set("__fail_fmt_writes", 1).unwrap();
    let rejected_export = call_lua(
        &lua,
        temp.path(),
        "project.export_audio",
        json!({
            "render_dir": folder, "render_pattern": "mix.wav",
            "format_code": "calf", "source": "master",
        }),
    );
    assert_eq!(rejected_export["ok"], false, "{rejected_export}");
    assert_eq!(lua.globals().get::<i64>("__fail_fmt_writes").unwrap(), 0);
    let rcfg: mlua::Table = lua.globals().get::<mlua::Table>("__test_state").unwrap().get("rcfg_str").unwrap();
    assert_eq!(rcfg.get::<String>("RENDER_FORMAT").unwrap(), "evaw");
    assert_eq!(rcfg.get::<String>("RENDER_FILE").unwrap(), "orig_dir");
    assert_eq!(rcfg.get::<String>("RENDER_PATTERN").unwrap(), "orig_pat");
    assert!(!command_log.borrow().iter().any(|c| c == "render_exec"));

    let ok_export = call_lua(
        &lua,
        temp.path(),
        "project.export_audio",
        json!({
            "render_dir": folder, "render_pattern": "mix.wav",
            "format_code": "calf", "source": "master",
        }),
    );
    assert_eq!(ok_export["ok"], true, "{ok_export}");
    assert_eq!(ok_export["data"]["settings_restored"], true);
    assert_eq!(ok_export["data"]["readback"]["render_format"], "calf");
    assert_eq!(rcfg.get::<String>("RENDER_FORMAT").unwrap(), "evaw");
    assert_eq!(rcfg.get::<String>("RENDER_FILE").unwrap(), "orig_dir");
    assert_eq!(rcfg.get::<String>("RENDER_PATTERN").unwrap(), "orig_pat");
    assert!(command_log.borrow().iter().any(|c| c == "render_exec"));
}

#[test]
fn lua_issue36_ozone_comma_locale_set_param_fields_consistent() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        local q_pts = { {0.0, 0.2}, {0.043, 0.71}, {0.06737288, 1.0}, {0.49152544, 6.0}, {1.0, 36.0} }
        local function q_of(n)
          n = math.max(0.0, math.min(1.0, n))
          for i = 1, #q_pts - 1 do
            local a, b = q_pts[i], q_pts[i + 1]
            if n >= a[1] and n <= b[1] then
              local t = (b[1] > a[1]) and ((n - a[1]) / (b[1] - a[1])) or 0
              return a[2] + t * (b[2] - a[2])
            end
          end
          return q_pts[#q_pts][2]
        end
        local function fmt_q(q) return (string.format("%.2f", q):gsub("%.", ",")) end
        _G.__oz = { landed = 0.49152544, pending = nil, calls = 0, stale_reads = 1 }
        reaper.GetTrack = function(_, i) return i == 0 and 101 or nil end
        reaper.GetMasterTrack = function() return 999 end
        reaper.TrackFX_GetCount = function(tr) return tr == 101 and 1 or 0 end
        reaper.TrackFX_GetNumParams = function() return 25 end
        reaper.TrackFX_GetParamName = function() return true, "EQ: St/M/L Q 3" end
        reaper.TrackFX_GetFXName = function() return true, "VST3: Ozone 9 (iZotope)" end
        reaper.TrackFX_GetPreset = function() return true, "default" end
        reaper.TrackFX_GetEnabled = function() return true end
        reaper.TrackFX_GetParameterStepSizes = function() return false, 0, 0, 0, false end
        reaper.TrackFX_FormatParamValueNormalized = function(_, _, _, v) return true, fmt_q(q_of(v)) end
        reaper.TrackFX_FormatParamValue = function(_, _, _, v) return true, fmt_q(q_of(v)) end
        reaper.TrackFX_SetParamNormalized = function(_, _, _, v)
          local st = _G.__oz
          st.pending = v
          st.calls = 0
          return true
        end
        reaper.TrackFX_SetParam = function(_, _, _, v)
          _G.__oz.landed = v
          return true
        end
        reaper.TrackFX_GetParamNormalized = function()
          local st = _G.__oz
          st.calls = st.calls + 1
          if st.pending ~= nil and st.calls > st.stale_reads then
            st.landed = st.pending
            st.pending = nil
          end
          return st.landed
        end
        reaper.TrackFX_GetParam = function() return _G.__oz.landed, 0.0, 1.0 end
        _G.__oz_reset = function(stale)
          _G.__oz.landed = 0.49152544
          _G.__oz.pending = nil
          _G.__oz.calls = 0
          _G.__oz.stale_reads = stale
        end
        _G.__oz_apply_now = function()
          local st = _G.__oz
          if st.pending ~= nil then st.landed = st.pending; st.pending = nil end
        end
        "#,
    )
    .exec()
    .unwrap();

    // Case A: first post-write read is stale (0.4915), a second read in the same handler would already be new (0.043).
    // All after-fields must come from ONE read: landed_normalized=0.4915 with display "0,71" must never happen.
    lua.load("__oz_reset(1)").exec().unwrap();
    let a = call_lua(&lua, temp.path(), "fx.set_param", json!({
        "track_index": 0, "fx_index": 0, "param": 19, "normalized_value": 0.043,
    }));
    assert_eq!(a["ok"], true, "{a}");
    assert_eq!(a["data"]["pending_settle"], true, "{a}");
    assert_eq!(a["data"]["verified"], false, "{a}");
    assert_eq!(a["data"]["readback_verified"], false, "{a}");
    assert!((a["data"]["landed_normalized"].as_f64().unwrap() - 0.49152544).abs() < 1e-5, "{a}");
    assert_eq!(a["data"]["display_after"], "6,00", "{a}");
    assert_eq!(a["data"]["display"], a["data"]["display_after"], "{a}");
    assert_eq!(a["data"]["raw_value_after"], a["data"]["raw_param_value"], "{a}");
    assert_eq!(a["data"]["landed_normalized"], a["data"]["landed_normalized_exact"], "{a}");

    // Settled readback poll reports consistent fields and readback_verified=true with value=0.71 for display "0,71".
    lua.load("__oz_apply_now()").exec().unwrap();
    let poll = call_lua(&lua, temp.path(), "fx.param_settle_poll", json!({
        "track_index": 0, "fx_index": 0, "param": 19,
        "target_norm_value": 0.043, "normalized_value": 0.043,
    }));
    assert_eq!(poll["ok"], true, "{poll}");
    assert_eq!(poll["data"]["verified"], true, "{poll}");
    assert_eq!(poll["data"]["readback_verified"], true, "{poll}");
    assert_eq!(poll["data"]["exact"], true, "{poll}");
    assert_eq!(poll["data"]["display_after"], "0,71", "{poll}");
    assert_eq!(poll["data"]["value"], json!(0.71), "{poll}");
    assert!((poll["data"]["landed_normalized"].as_f64().unwrap() - 0.043).abs() < 1e-6, "{poll}");
    assert_eq!(poll["data"]["raw_value_after"], poll["data"]["raw_param_value"], "{poll}");

    // Case B/C: comma formatted_value, dot formatted_value and display numeric value all land on 0.043 / "0,71" (not 0 or "1,00").
    for input in [
        json!({"formatted_value": "0,71"}),
        json!({"formatted_value": "0.71"}),
        json!({"value": 0.71}),
    ] {
        lua.load("__oz_reset(0)").exec().unwrap();
        let mut args = json!({"track_index": 0, "fx_index": 0, "param": 19});
        for (k, v) in input.as_object().unwrap() { args[k] = v.clone(); }
        let r = call_lua(&lua, temp.path(), "fx.set_param", args);
        assert_eq!(r["ok"], true, "{input}: {r}");
        assert_eq!(r["data"]["verified"], true, "{input}: {r}");
        assert_eq!(r["data"]["readback_verified"], true, "{input}: {r}");
        assert_eq!(r["data"]["exact"], true, "{input}: {r}");
        assert_eq!(r["data"]["display_after"], "0,71", "{input}: {r}");
        assert!((r["data"]["landed_normalized"].as_f64().unwrap() - 0.043).abs() < 1e-3, "{input}: {r}");
        let landed: f64 = lua.load("return _G.__oz.landed").eval().unwrap();
        assert!((landed - 0.043).abs() < 1e-3, "plugin actual norm after 0.3s landed wrong for {input}: {landed}");
    }

    // fx.get_params display round-trip value also handles comma display.
    lua.load("__oz_reset(0)").exec().unwrap();
    lua.load("__oz.landed = 0.043; __oz.pending = nil").exec().unwrap();
    let gp = call_lua(&lua, temp.path(), "fx.get_params", json!({"track_index": 0, "fx_index": 0, "param_indices": [19]}));
    assert_eq!(gp["ok"], true, "{gp}");
    assert_eq!(gp["data"]["params"][0]["display"], "0,71", "{gp}");
    assert_eq!(gp["data"]["params"][0]["value"], json!(0.71), "{gp}");
}

#[test]
fn lua_issue36_eq_bands_comma_locale_matches_dot_locale() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        reaper.TrackFX_GetCount = function() return 1 end
        reaper.TrackFX_GetNumParams = function() return 11 end
        local g_norms = { 0.5166667, 0.2916667, 0.7, 0.4 }
        local function pnorm(p)
          local b = math.floor(p / 3)
          local pt = p % 3
          if pt == 0 then return 0.25 end
          if pt == 1 then return g_norms[b + 1] or 0.5 end
          return 0.0
        end
        local function fmt_raw(p, raw)
          local pt = p % 3
          if pt == 0 then return string.format("%.1f Hz", raw * 10000) end
          if pt == 1 then return string.format("%.2f dB", raw * 12 - 6) end
          return string.format("%.2f", 0.25 + raw)
        end
        reaper.TrackFX_GetEQParam = function(_, _, p)
          return true, (p % 3 == 1 and 2 or 0), math.floor(p / 3), p % 3, pnorm(p)
        end
        reaper.TrackFX_GetNamedConfigParm = function(_, _, key)
          local b = tonumber(key:match("^BANDTYPE(%d+)$"))
          if b then
            if b < 4 then return true, "2" end
            return false, ""
          end
          if key:match("^BANDENABLED%d+$") then return true, "1" end
          return false, ""
        end
        reaper.TrackFX_GetParam = function(_, _, p) return pnorm(p), 0, 1 end
        reaper.TrackFX_GetParamNormalized = function(_, _, p) return pnorm(p) end
        reaper.TrackFX_FormatParamValue = function(_, _, p, v) return true, fmt_raw(p, v) end
        "#,
    )
    .exec()
    .unwrap();

    let gb_dot = call_lua(&lua, temp.path(), "fx.eq_get_bands", json!({"track_index": 0, "fx_index": 0}));
    assert_eq!(gb_dot["ok"], true, "{gb_dot}");

    lua.load(
        r#"
        local orig_fmt = reaper.TrackFX_FormatParamValue
        reaper.TrackFX_FormatParamValue = function(tr, fx, p, v, buf)
          local r1, r2 = orig_fmt(tr, fx, p, v, buf)
          if type(r2) == "string" then r2 = r2:gsub("%.", ",") end
          if type(r1) == "string" and r2 == nil then r1 = r1:gsub("%.", ",") end
          return r1, r2
        end
        "#,
    )
    .exec()
    .unwrap();

    let gb_comma = call_lua(&lua, temp.path(), "fx.eq_get_bands", json!({"track_index": 0, "fx_index": 0}));
    assert_eq!(gb_comma["ok"], true, "{gb_comma}");
    let bands_dot = gb_dot["data"]["bands"].as_array().unwrap();
    let bands_comma = gb_comma["data"]["bands"].as_array().unwrap();
    assert_eq!(bands_dot.len(), bands_comma.len());
    for (i, (d, c)) in bands_dot.iter().zip(bands_comma.iter()).enumerate() {
        for key in ["gain_db", "freq_hz", "bw_octaves"] {
            let vd = d[key].as_f64().unwrap_or(0.0);
            let vc = c[key].as_f64().unwrap_or(f64::NAN);
            assert!((vd - vc).abs() < 1e-9, "band {i} {key} differs under comma locale: dot={vd}, comma={vc}");
        }
    }
}

#[test]
fn lua_issue38_envelope_evaluate_matches_get_points_pt_domain() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        reaper.GetTrackEnvelopeByName = function(_, name)
          if name == "Volume" then return 501 elseif name == "Pan" then return 502 end
          return nil
        end
        reaper.CountEnvelopePoints = function() return 1 end
        reaper.GetEnvelopePoint = function() return true, 0.0, 358.0, 0, 0, false end
        reaper.GetEnvelopeScalingMode = function() return 1 end
        reaper.ScaleFromEnvelopeMode = function(m, v) return m == 1 and (v / 716.0) or v end
        reaper.ScaleToEnvelopeMode = function(m, v) return m == 1 and (v * 716.0) or v end
        reaper.GetEnvelopeStateChunk = function() return true, "<ENV>\nACT 1\nVIS 1\nARM 0\n>" end
        reaper.GetEnvelopeInfo_Value = function(_, k) return k == "B_ACTIVE" and 1 or 0 end
        reaper.GetEnvelopeName = function() return true, "Vol" end
        reaper.Envelope_Evaluate = function(env, t, _, _)
          if env == 501 then
            local pt = 0.84139514 + (1.0 - 0.84139514) * math.min(1.0, t / 10.0)
            return 1, pt * 716.0, 0, 0, 0
          elseif env == 502 then
            return 1, 358.0, 0, 0, 0
          end
          return 1, 0, 0, 0, 0
        end
        "#,
    )
    .exec()
    .unwrap();

    let ev = call_lua(&lua, temp.path(), "envelope.evaluate", json!({
        "track_index": 0, "envelope_name": "Volume", "times": [0.0, 10.0],
    }));
    assert_eq!(ev["ok"], true, "{ev}");
    assert_eq!(ev["data"]["envelope_exists"], true, "{ev}");
    assert_eq!(ev["data"]["scaling_mode"], 1, "{ev}");
    assert!((ev["data"]["values"][0]["value"].as_f64().unwrap() - 0.84139514).abs() < 1e-9, "{ev}");
    let want_db = 20.0 * (0.84139514_f64).log10();
    assert!((ev["data"]["values"][0]["value_db"].as_f64().unwrap() - want_db).abs() < 1e-9, "{ev}");
    assert!((ev["data"]["values"][1]["value"].as_f64().unwrap() - 1.0).abs() < 1e-9, "{ev}");

    // Domain parity with envelope_get_points: Volume point[0] in mock is scaled 358 -> PT 0.5; Pan applies sign convention too.
    let pts = call_lua(&lua, temp.path(), "envelope.get_points", json!({"track_index": 0, "envelope_name": "Volume"}));
    assert_eq!(pts["data"]["scaling_mode"], 1, "{pts}");
    assert!((pts["data"]["points"][0]["value"].as_f64().unwrap() - 0.5).abs() < 1e-9, "{pts}");

    let pan_ev = call_lua(&lua, temp.path(), "envelope.evaluate", json!({
        "track_index": 0, "envelope_name": "Pan", "time": 0.0,
    }));
    let pan_pts = call_lua(&lua, temp.path(), "envelope.get_points", json!({"track_index": 0, "envelope_name": "Pan"}));
    let pv_eval = pan_ev["data"]["values"][0]["value"].as_f64().unwrap();
    let pv_pts = pan_pts["data"]["points"][0]["value"].as_f64().unwrap();
    assert!((pv_eval - pv_pts).abs() < 1e-9, "pan domain mismatch: eval={pv_eval}, points={pv_pts}");

    // Missing envelope is read-only: envelope_exists=false, empty values, never created.
    let missing = call_lua(&lua, temp.path(), "envelope.evaluate", json!({
        "track_index": 0, "envelope_name": "Width", "times": [1.0],
    }));
    assert_eq!(missing["ok"], true, "{missing}");
    assert_eq!(missing["data"]["envelope_exists"], false, "{missing}");
    assert_eq!(missing["data"]["count"], 0, "{missing}");

    // Invalid envelope name or negative times rejected cleanly.
    let bad_name = call_lua(&lua, temp.path(), "envelope.evaluate", json!({
        "track_index": 0, "envelope_name": "Bogus", "times": [1.0],
    }));
    assert_eq!(bad_name["ok"], false, "{bad_name}");
    let bad_time = call_lua(&lua, temp.path(), "envelope.evaluate", json!({
        "track_index": 0, "envelope_name": "Volume", "times": [-1.0],
    }));
    assert_eq!(bad_time["ok"], false, "{bad_time}");
}

#[test]
fn lua_issue37_render_stems_cfg_base64_and_format_effective() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();

    let folder = temp.path().join("stems_fmt").to_string_lossy().into_owned();
    let r = call_lua(&lua, temp.path(), "render.stems", json!({
        "output_folder": folder, "track_indices": [0, 1], "overwrite": true,
        "render_cfg_base64": "ZXZhdyAAAQ==", "sample_format": "float32",
    }));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["data"]["render_format_effective"], "ZXZhdyAAAQ==", "{r}");
    assert_eq!(r["data"]["requested_sample_format"], "float32", "{r}");
    assert_eq!(r["data"]["format_code"], "ZXZhdyAAAQ==", "{r}");

    // RENDER_FORMAT restored to project value after render.
    let rcfg_fmt: String = lua.load("return __test_state.rcfg_str.RENDER_FORMAT").eval().unwrap();
    assert_eq!(rcfg_fmt, "evaw");

    // Default (no override) also reports render_format_effective and omits requested_sample_format.
    let folder2 = temp.path().join("stems_default").to_string_lossy().into_owned();
    let r2 = call_lua(&lua, temp.path(), "render.stems", json!({
        "output_folder": folder2, "track_indices": [0], "overwrite": true,
    }));
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(r2["data"]["render_format_effective"], "evaw", "{r2}");
    assert!(r2["data"].get("requested_sample_format").is_none() || r2["data"]["requested_sample_format"].is_null(), "{r2}");

    // Invalid base64 rejected before any render.
    let r_bad = call_lua(&lua, temp.path(), "render.stems", json!({
        "output_folder": folder2, "track_indices": [0], "overwrite": true,
        "render_cfg_base64": "not valid base64!!",
    }));
    assert_eq!(r_bad["ok"], false, "{r_bad}");
}

#[test]
fn lua_item_glue_validates_sources_count_duplicates_and_dry_run_before_action() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(FIXED_LANE_ITEM_MOCK).exec().unwrap();
    let ok_wav = temp.path().join("glue_src_ok.wav");
    fs::write(&ok_wav, b"RIFF....WAVE").unwrap();
    let ok_path = ok_wav.to_string_lossy().replace('\\', "/");

    lua.load(format!(r#"
        __reset_items()
        local tr = __tracks[1]
        local a = __make_item(tr, 0.0, 2.0, 0, 0.0, 1)
        local b = __make_item(tr, 2.0, 3.0, 0, 0.0, 1)
        local c = __make_item(tr, 10.0, 2.0, 0, 0.0, 1)
        __ok_file = [[{ok_path}]]
        __missing_file = [[{root}/does_not_exist.wav]]
        a.take.src_file = __ok_file
        b.take.src_file = __ok_file
        c.take.src_file = __ok_file
        __sel = {{}}
        __glue_calls = 0
        reaper.TakeIsMIDI = function() return false end
        reaper.CountTakes = function() return 1 end
        reaper.GetTake = function(it, i) if i == 0 then return it.take end return nil end
        reaper.GetMediaItemTake_Source = function(tk) return {{ file = tk.src_file }} end
        reaper.GetMediaSourceType = function() return "WAVE" end
        reaper.GetMediaSourceParent = function() return nil end
        reaper.GetMediaSourceFileName = function(src) return src.file end
        reaper.SetMediaItemSelected = function(it, sel) if sel then __sel[it] = true else __sel[it] = nil end end
        reaper.IsMediaItemSelected = function(it) return __sel[it] == true end
        reaper.SelectAllMediaItems = function(_, sel)
          for i = 0, reaper.CountMediaItems(0) - 1 do
            local it = reaper.GetMediaItem(0, i)
            if sel then __sel[it] = true else __sel[it] = nil end
          end
        end
        reaper.CountSelectedMediaItems = function()
          local n = 0
          for _, s in pairs(__sel) do if s then n = n + 1 end end
          return n
        end
        reaper.GetSelectedMediaItem = function(_, idx)
          local n = 0
          for i = 0, reaper.CountMediaItems(0) - 1 do
            local it = reaper.GetMediaItem(0, i)
            if __sel[it] then if n == idx then return it end n = n + 1 end
          end
          return nil
        end
        reaper.GetCursorPosition = function() return 0.0 end
        reaper.SetEditCurPos = function() end
        reaper.SetTrackSelected = function() end
        reaper.Main_OnCommand = function(cmd, _)
          if cmd == 40362 then
            __glue_calls = __glue_calls + 1
            local picked = {{}}
            for i = 0, reaper.CountMediaItems(0) - 1 do
              local it = reaper.GetMediaItem(0, i)
              if __sel[it] then picked[#picked + 1] = it end
            end
            table.sort(picked, function(x, y) return x.D_POSITION < y.D_POSITION end)
            if #picked == 0 then return end
            local minp, maxe, trg, first_src = picked[1].D_POSITION, 0, picked[1].tr, picked[1].take.src_file
            for _, it in ipairs(picked) do
              local e = it.D_POSITION + it.D_LENGTH
              if e > maxe then maxe = e end
            end
            local len = maxe - minp
            for _, it in ipairs(picked) do reaper.DeleteTrackMediaItem(0, it) end
            local glued = reaper.AddMediaItemToTrack(trg)
            glued.D_POSITION = minp
            glued.D_LENGTH = len
            glued.take.src_file = first_src
            __sel = {{ [glued] = true }}
          end
        end
    "#, root = temp.path().to_string_lossy().replace('\\', "/"))).exec().unwrap();

    let too_few = call_lua(&lua, temp.path(), "item.glue", json!({"item_indices": [0]}));
    assert_eq!(too_few["ok"], false, "{too_few}");
    assert!(too_few["error"]["message"].as_str().unwrap_or("").contains("Need at least 2"), "{too_few}");

    let dup = call_lua(&lua, temp.path(), "item.glue", json!({"item_indices": [0, 0]}));
    assert_eq!(dup["ok"], false, "{dup}");
    assert!(dup["error"]["message"].as_str().unwrap_or("").contains("Duplicate item target"), "{dup}");

    // Missing source file on item 1 must refuse BEFORE Main_OnCommand so nothing is glued into silence.
    lua.load("b = nil; for i = 0, reaper.CountMediaItems(0) - 1 do local it = reaper.GetMediaItem(0, i) if it.D_POSITION == 2.0 then it.take.src_file = __missing_file end end").exec().unwrap();
    let missing = call_lua(&lua, temp.path(), "item.glue", json!({"item_indices": [0, 1]}));
    assert_eq!(missing["ok"], false, "{missing}");
    let mmsg = missing["error"]["message"].as_str().unwrap_or("").to_string();
    assert!(mmsg.contains("REAPER could not find") && mmsg.contains("silence"), "unexpected missing-source error: {mmsg}");
    assert_eq!(lua.load("return __glue_calls").eval::<i64>().unwrap(), 0, "Main_OnCommand(40362) must never fire on missing source");
    assert_eq!(lua.load("return reaper.CountMediaItems(0)").eval::<i64>().unwrap(), 3);

    // Restore valid source and run dry_run: zero mutation, plan lists both global indices.
    lua.load("for i = 0, reaper.CountMediaItems(0) - 1 do local it = reaper.GetMediaItem(0, i) if it.D_POSITION == 2.0 then it.take.src_file = __ok_file end end").exec().unwrap();
    let dry = dry_run_lua(&lua, temp.path(), "item.glue", json!({"item_indices": [0, 1]}), "MCP: item_glue");
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["item_count"], 2, "{dry}");
    assert_eq!(dry["data"]["item_indices"].as_array().map(Vec::len), Some(2), "{dry}");
    assert_eq!(lua.load("return __glue_calls").eval::<i64>().unwrap(), 0, "dry_run must not execute glue action");
    assert_eq!(lua.load("return reaper.CountMediaItems(0)").eval::<i64>().unwrap(), 3);

    // Real run: Main_OnCommand(40362) glue simulation collapses two items into one of combined length 5.0.
    let glued = call_lua(&lua, temp.path(), "item.glue", json!({"item_indices": [0, 1]}));
    assert_eq!(glued["ok"], true, "{glued}");
    assert_eq!(glued["data"]["count"], 1, "{glued}");
    assert_eq!(lua.load("return reaper.CountMediaItems(0)").eval::<i64>().unwrap(), 2, "3 items - 2 glued + 1 result = 2");
    assert_eq!(lua.load("return __glue_calls").eval::<i64>().unwrap(), 1);
    let out_len = glued["data"]["items"][0]["length"].as_f64().unwrap_or(0.0);
    assert!((out_len - 5.0).abs() < 1e-6, "glued item length should be 2+3=5s, got {out_len}");
}

#[test]
fn lua_item_add_reverse_reverb_dry_run_plan_and_validation_gates() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(FIXED_LANE_ITEM_MOCK).exec().unwrap();
    let wav = temp.path().join("rr_line.wav");
    fs::write(&wav, b"RIFF....WAVE").unwrap();
    let wpath = wav.to_string_lossy().replace('\\', "/");

    lua.load(format!(r#"
        __reset_items()
        __make_item(__tracks[1], 1.0, 3.0, 0, 0.0, 1)
        __make_item(__tracks[1], 7.0, 3.0, 0, 0.0, 1)
        __wav_file = [[{wpath}]]
        __inserted_tracks = 0
        reaper.TakeIsMIDI = function() return false end
        reaper.GetMediaItemTake_Source = function() return {{}} end
        reaper.GetMediaSourceType = function() return "WAVE" end
        reaper.GetMediaSourceParent = function() return nil end
        reaper.GetMediaSourceSampleRate = function() return 48000 end
        reaper.GetMediaSourceLength = function() return 3.0 end
        reaper.GetMediaSourceFileName = function() return __wav_file end
        reaper.CalculateNormalization = function() return 0.5 end
        reaper.GetProjectPath = function() return [[{root}]] end
        reaper.InsertTrackAtIndex = function() __inserted_tracks = __inserted_tracks + 1 end
    "#, wpath = wpath, root = temp.path().to_string_lossy().replace('\\', "/"))).exec().unwrap();

    let dry = dry_run_lua(&lua, temp.path(), "item.add_reverse_reverb", json!({
        "track_index": 0, "words": [1.0, 7.0], "output_folder": temp.path().to_string_lossy(),
    }), "MCP: rr_plan");
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["length_s"].as_f64().unwrap(), 5.0, "{dry}");
    assert_eq!(dry["data"]["lead_in_s"].as_f64().unwrap(), 3.4, "{dry}");
    assert_eq!(dry["data"]["words"].as_array().map(Vec::len), Some(2), "{dry}");
    assert_eq!(dry["data"]["words"][1]["word_start"].as_f64().unwrap(), 7.0, "{dry}");
    assert_eq!(lua.load("return __inserted_tracks").eval::<i64>().unwrap(), 0, "dry_run must never insert source/render tracks");

    for (args, expect_sub) in [
        (json!({"track_index": 0, "words": []}), "words must be a non-empty array"),
        (json!({"track_index": 0, "words": [-1.0]}), "word time must be a finite number"),
        (json!({"track_index": 0, "words": [1.0, 7.0], "lead_in_s": -1}), "lead_in_s must be > 0"),
        (json!({"track_index": 0, "words": [1.0, 7.0], "lead_in_s": 6.0, "length_s": 5.0}), "lead_in_s must be shorter than length_s"),
        (json!({"track_index": 0, "words": [1.0, 7.0], "highpass_hz": -5}), "Filter frequencies must be > 0"),
        (json!({"track_index": 0, "words": [1.0, 7.0], "handoff": [{"time_s": 99.0, "level_db": -3}]}), "handoff entry 1 falls outside the swell"),
        (json!({"track_index": 0, "words": [20.0]}), "No word start within"),
        (json!({"track_index": 0, "words": [1.0, 2.0]}), "closer than length_s"),
        (json!({"track_index": 0, "words": [3.0]}), "No audio item on the track at"), // snapped candidate? word 3 snaps to 1.0? dist 2>snap 1 -> no word start; test message below handled
    ] {
        let r = call_lua(&lua, temp.path(), "item.add_reverse_reverb", args);
        assert_eq!(r["ok"], false, "expected validation failure: {r}");
        let msg = r["error"]["message"].as_str().unwrap_or("").to_string();
        if expect_sub == "No audio item on the track at" {
            // Either no snapped candidate or no item under word — both are clean validation refusals.
            assert!(msg.contains("No word start within") || msg.contains(expect_sub), "unexpected error message: {msg}");
        } else {
            assert!(msg.contains(expect_sub), "expected '{expect_sub}' in error '{msg}'");
        }
    }
    assert_eq!(lua.load("return __inserted_tracks").eval::<i64>().unwrap(), 0, "all failing validations must refuse before rr_execute");
}

#[test]
fn render_job_start_omits_heavy_plan_by_default_and_includes_on_request() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();
    let out_wav = temp
        .path()
        .join("async_mix_plan.wav")
        .to_string_lossy()
        .into_owned();
    let j1 = call_lua(
        &lua,
        temp.path(),
        "render.job_start",
        json!({
            "kind": "render.project", "job_id": "job_noplan_1",
            "render_args": {"output_path": out_wav, "start_time": 0.0, "end_time": 2.0, "overwrite": true},
        }),
    );
    assert_eq!(j1["ok"], true, "{j1}");
    assert_eq!(j1["data"]["started"], json!(true));
    assert!(
        j1["data"]["plan"].is_null(),
        "plan must be omitted by default: {}",
        serde_json::to_string(&j1["data"]).unwrap().len()
    );
    assert!(j1["data"]["job_file"].as_str().is_some());

    let j2 = call_lua(
        &lua,
        temp.path(),
        "render.job_start",
        json!({
            "kind": "render.project", "job_id": "job_plan_2", "include_plan": true,
            "render_args": {"output_path": out_wav, "start_time": 0.0, "end_time": 2.0, "overwrite": true},
        }),
    );
    assert_eq!(j2["ok"], true, "{j2}");
    assert!(
        j2["data"]["plan"].is_object(),
        "include_plan=true must return plan: {j2}"
    );
}

#[test]
fn script_run_bad_argument_errors_include_official_reascript_signature_and_hint() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();

    let r1 = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "error(\"bad argument #2 to 'RemoveTrackSend' (number expected, got string)\", 0)",
            "atomic_undo": true,
        }),
    );
    assert_eq!(r1["ok"], json!(false), "{r1}");
    assert_eq!(r1["error"]["code"], json!("SCRIPT_FAILED"), "{r1}");
    let d1 = &r1["error"]["details"];
    let sig1 = d1["reascript_signature"].as_str().unwrap_or("");
    assert!(
        sig1.contains("RemoveTrackSend(MediaTrack tr") && sig1.contains("category"),
        "exact official Lua signature expected: {sig1}"
    );
    let ah1 = d1["argument_hint"].as_str().unwrap_or("");
    assert!(
        ah1.contains("arg #2") && ah1.contains("category"),
        "arg hint must name failing arg #2 category: {ah1}"
    );
    assert!(
        ah1.contains("0 = track send"),
        "RemoveTrackSend category cheat sheet expected: {ah1}"
    );
    let msg1 = r1["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg1.contains("RemoveTrackSend(MediaTrack tr"),
        "signature also surfaced in error.message: {msg1}"
    );

    // GetSetProjectNotes is outside the 569 API_CATALOG — must still be covered from official Lua signatures table.
    let r2 = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "error(\"bad argument #2 to 'GetSetProjectNotes' (boolean expected, got number)\", 0)",
        }),
    );
    assert_eq!(r2["ok"], json!(false), "{r2}");
    let d2 = &r2["error"]["details"];
    assert!(
        d2["reascript_signature"]
            .as_str()
            .unwrap_or("")
            .contains("GetSetProjectNotes(ReaProject proj, boolean set, string notes)"),
        "{d2}"
    );
    assert!(
        d2["argument_hint"].as_str().unwrap_or("").contains("set"),
        "{d2}"
    );

    // Wrong type on MediaTrack pointer arg #1 gives pointer hint (use reaper.GetTrack).
    let r3 = call_lua(
        &lua,
        temp.path(),
        "script.run",
        json!({
            "code": "error(\"bad argument #1 to 'RemoveTrackSend' (MediaTrack expected, got number)\", 0)",
        }),
    );
    let ah3 = r3["error"]["details"]["argument_hint"]
        .as_str()
        .unwrap_or("");
    assert!(
        ah3.contains("reaper.GetTrack"),
        "MediaTrack arg hint should point to reaper.GetTrack: {ah3}"
    );
}

#[test]
fn tracks_configure_append_creates_contiguous_tail_tracks_and_returns_exact_indices() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(r#"
        __append_tracks = {}
        local function mk(name)
          return { name = name, D_VOL = 1, D_PAN = 0, B_MUTE = 0, I_SOLO = 0, I_FOLDERDEPTH = 0, B_MAINSEND = 1, I_CUSTOMCOLOR = 0, I_NCHAN = 2 }
        end
        for i = 1, 3 do __append_tracks[i] = mk("Existing" .. i) end
        reaper.CountTracks = function() return #__append_tracks end
        reaper.GetTrack = function(_, i) return __append_tracks[i + 1] end
        reaper.InsertTrackAtIndex = function(idx, _) table.insert(__append_tracks, idx + 1, mk("New")) end
        reaper.GetTrackName = function(t) return true, t.name end
        reaper.GetSetMediaTrackInfo_String = function(t, k, v, set) if set then t[k] = v; if k == "P_NAME" then t.name = v end end; return true, (k == "P_NAME" and t.name or t[k]) end
        reaper.GetMediaTrackInfo_Value = function(t, k)
          if t and t[k] ~= nil then return t[k] end
          if k == "IP_TRACKNUMBER" and t then for i, x in ipairs(__append_tracks) do if x == t then return i end end end
          return 0
        end
        reaper.SetMediaTrackInfo_Value = function(t, k, v) t[k] = v end
        reaper.GetTrackAutomationMode = function() return 0 end
        reaper.TrackFX_GetCount = function() return 0 end
        reaper.CountTrackMediaItems = function() return 0 end
        reaper.GetTrackNumSends = function() return 0 end
        reaper.IsTrackSelected = function() return false end
    "#).exec().unwrap();

    // dry_run previews planned append indices without inserting tracks.
    let dry = dry_run_lua(
        &lua,
        temp.path(),
        "tracks.configure",
        json!({
            "append": [{"name": "Kick"}, {"name": "Bass"}],
        }),
        "append dry run",
    );
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["data"]["dry_run"], json!(true), "{dry}");
    assert_eq!(dry["data"]["created_track_indices"], json!([3, 4]), "{dry}");
    let n_after_dry = lua.load("return #__append_tracks").eval::<i64>().unwrap();
    assert_eq!(n_after_dry, 3, "dry_run must not insert tracks");

    // Real append-only call (tracks omitted) appends at indices 3,4,5 in order and returns created_track_indices.
    let live = call_lua(
        &lua,
        temp.path(),
        "tracks.configure",
        json!({
            "append": [
                {"name": "Kick", "volume_db": -3.0, "pan": -0.5, "mute": false},
                {"name": "Bass"},
                {"name": "Keys", "mute": true},
            ],
        }),
    );
    assert_eq!(live["ok"], true, "{live}");
    assert_eq!(
        live["data"]["created_track_indices"],
        json!([3, 4, 5]),
        "{live}"
    );
    assert_eq!(
        live["data"]["tracks"].as_array().map(Vec::len),
        Some(3),
        "{live}"
    );
    assert_eq!(live["data"]["tracks"][0]["name"], json!("Kick"));
    assert_eq!(live["data"]["tracks"][2]["name"], json!("Keys"));
    assert_eq!(live["data"]["tracks"][2]["mute"], json!(true));
    let names = lua
        .load(
            "return { __append_tracks[4].name, __append_tracks[5].name, __append_tracks[6].name }",
        )
        .eval::<Vec<String>>()
        .unwrap();
    assert_eq!(names, vec!["Kick", "Bass", "Keys"]);

    // Plain tracks call still works and includes created_track_indices array (empty when nothing created).
    let plain = call_lua(
        &lua,
        temp.path(),
        "tracks.configure",
        json!({
            "tracks": [{"track_index": 0, "pan": 0.25}],
        }),
    );
    assert_eq!(plain["ok"], true, "{plain}");
    assert!(plain["data"]["created_track_indices"].is_array(), "{plain}");

    // Neither tracks nor append rejected cleanly.
    let none = call_lua(&lua, temp.path(), "tracks.configure", json!({}));
    assert_eq!(none["ok"], false, "{none}");
}

#[test]
fn render_stems_writes_stem_manifest_with_fader_pan_guid() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();
    lua.load(
        r#"
        reaper.GetProjectLength = function() return 10.0 end
        reaper.GetTrackGUID = function(t) return "{GUID-" .. tostring(t) .. "}" end
        reaper.GetProjectPath = function() return "/tmp/media" end
    "#,
    )
    .exec()
    .unwrap();

    let folder = temp
        .path()
        .join("stems_manifest_out")
        .to_string_lossy()
        .into_owned();
    let s = call_lua(
        &lua,
        temp.path(),
        "render.stems",
        json!({
            "output_folder": folder, "track_indices": [0, 1], "overwrite": true, "start_time": 0.0, "end_time": 2.0,
        }),
    );
    assert_eq!(s["ok"], true, "{s}");
    let mpath = s["data"]["manifest_path"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        !mpath.is_empty() && std::path::Path::new(&mpath).is_file(),
        "manifest_path file written: {s}"
    );
    let m: Value = read_json(std::path::Path::new(&mpath));
    assert_eq!(m["kind"], json!("srm_stem_manifest"));
    assert_eq!(m["stems"].as_array().map(Vec::len), Some(2), "{m}");
    assert!(
        m["stems"][0]["track_index"].is_number()
            && m["stems"][0]["volume_db"].is_number()
            && m["stems"][0]["pan"].is_number()
    );
    assert!(
        m["stems"][0]["track_guid"]
            .as_str()
            .is_some_and(|g| !g.is_empty())
    );
    assert_eq!(m["start_time"], json!(0.0));
    assert_eq!(m["end_time"], json!(2.0));
}

#[test]
fn render_cli_prepare_writes_snapshot_without_live_render_or_retarget() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, command_log) = mutation_lua(temp.path()).unwrap();
    lua.load(RENDER_MOCK_FOR_20).exec().unwrap();
    lua.load(
        r#"
        __save_ex_calls = {}
        reaper.Main_SaveProjectEx = function(proj, path, options)
          table.insert(__save_ex_calls, { path = path, options = options })
          local f = io.open(path, "wb")
          if f then
            local st = __test_state
            f:write("<REAPER_PROJECT 0.1\n")
            f:write("  RENDER_STARTPOS " .. tostring(st.rcfg_num.RENDER_STARTPOS) .. "\n")
            f:write("  RENDER_ENDPOS " .. tostring(st.rcfg_num.RENDER_ENDPOS) .. "\n")
            f:write("  RENDER_SETTINGS " .. tostring(st.rcfg_num.RENDER_SETTINGS) .. "\n")
            f:write(">\n")
            f:close()
          end
          return true
        end
        reaper.GetProjectLength = function() return 20.0 end
        reaper.GetProjectPath = function() return "D:/proj" end
        reaper.EnumProjects = function(i, _) return 0, "D:/proj/song.rpp" end
        reaper.GetResourcePath = function() return "D:/res" end
        reaper.GetExePath = function() return "D:/Program Files/REAPER/reaper.exe" end
        reaper.IsProjectDirty = function() return 0 end
        reaper.GetTrackGUID = function(t) return "{GUID-" .. tostring(t) .. "}" end
    "#,
    )
    .exec()
    .unwrap();

    let out_dir = temp.path().join("cli_out").to_string_lossy().into_owned();
    let rpp_path = temp.path().join("snap.rpp").to_string_lossy().into_owned();
    let r = call_lua(
        &lua,
        temp.path(),
        "render.cli_prepare",
        json!({
            "kind": "render.stems", "rpp_path": rpp_path,
            "render_args": {
                "output_folder": out_dir, "track_indices": [0, 1], "start_time": 2.0, "end_time": 4.0,
                "name_pattern": "$track", "overwrite": true, "format_code": "evaw",
            },
        }),
    );
    assert_eq!(r["ok"], true, "{r}");
    let d = &r["data"];
    assert_eq!(d["rpp_path"], json!(rpp_path));
    assert!(
        std::path::Path::new(&rpp_path).is_file(),
        "snapshot .rpp file exists"
    );
    let opts = lua
        .load("return { __save_ex_calls[1].options }")
        .eval::<Vec<i64>>()
        .unwrap();
    assert_eq!(
        opts,
        vec![0],
        "Main_SaveProjectEx must use options=0 (NOT 8 which retargets active project path)"
    );
    let exec_count = command_log
        .borrow()
        .iter()
        .filter(|c| c.as_str() == "render_exec")
        .count();
    assert_eq!(
        exec_count, 0,
        "render.cli_prepare must NEVER run live Main_OnCommand(42230)"
    );

    assert_eq!(d["targets"].as_array().map(Vec::len), Some(2), "{d}");
    assert!(
        (d["startpos_prepared"].as_f64().unwrap() - 2.0).abs() < 1e-6,
        "{d}"
    );
    assert!(
        (d["endpos_prepared"].as_f64().unwrap() - 4.0).abs() < 1e-6,
        "{d}"
    );
    assert_eq!(d["render_bounds_flag_prepared"], json!(0));
    assert!((d["audio_seconds"].as_f64().unwrap() - 2.0).abs() < 1e-6);
    assert_eq!(d["project_file_unchanged"], json!(true));
    assert_eq!(d["project_file_path"], json!("D:/proj/song.rpp"));
    assert_eq!(d["exe_path"], json!("D:/Program Files/REAPER/reaper.exe"));
    assert!(
        d["manifest_entries"].is_array()
            && d["manifest_entries"].as_array().map(Vec::len) == Some(2)
    );
    let restored_file: String = lua
        .load("return __test_state.rcfg_str.RENDER_FILE")
        .eval()
        .unwrap();
    assert_eq!(
        restored_file, "orig_dir",
        "live RENDER_FILE restored after snapshot"
    );

    // Also render.project snapshot works and prepares exact master bounds.
    let r2 = call_lua(
        &lua,
        temp.path(),
        "render.cli_prepare",
        json!({
            "kind": "render.project", "rpp_path": temp.path().join("snap_master.rpp").to_string_lossy(),
            "render_args": {
                "output_path": temp.path().join("cli_master.wav").to_string_lossy(), "start_time": 1.0, "end_time": 3.0,
                "format_code": "evaw", "overwrite": true,
            },
        }),
    );
    assert_eq!(r2["ok"], true, "{r2}");
    assert_eq!(
        r2["data"]["targets"].as_array().map(Vec::len),
        Some(1),
        "{r2}"
    );
    assert!(
        (r2["data"]["audio_seconds"].as_f64().unwrap() - 2.0).abs() < 1e-6,
        "{r2}"
    );
    let opts2 = lua
        .load("return { __save_ex_calls[2].options }")
        .eval::<Vec<i64>>()
        .unwrap();
    assert_eq!(opts2, vec![0]);
}

#[test]
fn track_guid_and_track_name_selectors_resolve_on_bridge_before_execution() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        reaper.GetTrackGUID = function(id) return "{GUID-" .. tostring(id) .. "}" end
        reaper.GetMasterTrack = function(_) return 999 end
        table.insert(__test_state.tracks, {
            id = 103, name = "Vox", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
            I_SOLO = 0.0, I_RECARM = 0.0, I_CUSTOMCOLOR = 0.0, I_NCHAN = 2.0,
            I_FOLDERDEPTH = 0.0, I_RECINPUT = 0.0, I_FXEN = 1.0, B_PHASE = 0.0,
            selected = false,
        })
        __test_state.tracks[3].name = "Vox"
        __test_state.tracks[4] = {
            id = 104, name = "Vox", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0,
            I_SOLO = 0.0, I_RECARM = 0.0, I_CUSTOMCOLOR = 0.0, I_NCHAN = 2.0,
            I_FOLDERDEPTH = 0.0, I_RECINPUT = 0.0, I_FXEN = 1.0, B_PHASE = 0.0,
            selected = false,
        }
        __test_state.tracks[3] = { id = 103, name = "Vox", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0, selected = false }
        __test_state.tracks[4] = { id = 104, name = "Vox", D_VOL = 1.0, D_PAN = 0.0, B_MUTE = 0.0, selected = false }
        reaper.GetMediaTrackInfo_Value = function(id, key)
          if key == "IP_TRACKNUMBER" then
            for i, tr in ipairs(__test_state.tracks) do if tr.id == id then return i end end
          end
          for _, tr in ipairs(__test_state.tracks) do if tr.id == id then return tr[key] end end
          return 0
        end
        reaper.SetMediaTrackInfo_Value = function(id, key, value)
          for _, tr in ipairs(__test_state.tracks) do
            if tr.id == id then tr[key] = value; return end
          end
        end
        reaper.GetSetMediaTrackInfo_String = function(id, key, value, set)
          for _, tr in ipairs(__test_state.tracks) do
            if tr.id == id then
              if set and key == "P_NAME" then tr.name = value end
              return true, tr.name
            end
          end
          return false, ""
        end
        "#,
    )
    .exec()
    .unwrap();

    // 1. track_guid resolves to fresh track_index on bridge; receipt carries track_guid + track_index + ip_tracknumber.
    let r1 = call_lua(
        &lua,
        temp.path(),
        "track.rename",
        json!({"track_guid": "{GUID-102}", "name": "Bass Renamed By GUID"}),
    );
    assert_eq!(r1["ok"], json!(true), "{r1}");
    assert_eq!(r1["data"]["track_index"], json!(1), "{r1}");
    assert_eq!(r1["data"]["track_guid"], json!("{GUID-102}"), "{r1}");
    assert_eq!(r1["data"]["ip_tracknumber"], json!(2), "{r1}");
    let nm: String = lua
        .load("local _, n = reaper.GetTrackName(reaper.GetTrack(0, 1)); return n")
        .eval()
        .unwrap();
    assert_eq!(nm, "Bass Renamed By GUID");

    // 2. track_index + track_guid together rejected with zero side effects.
    let r2 = call_lua(
        &lua,
        temp.path(),
        "track.set_volume",
        json!({"track_index": 0, "track_guid": "{GUID-101}", "volume_db": -9.0}),
    );
    assert_eq!(r2["ok"], json!(false), "{r2}");
    assert_eq!(r2["error"]["code"], json!("INVALID_PARAMETER"), "{r2}");

    // 3. Unknown GUID -> TRACK_GUID_NOT_FOUND before handler runs.
    let r3 = call_lua(
        &lua,
        temp.path(),
        "track.set_volume",
        json!({"track_guid": "{GUID-DOES-NOT-EXIST}", "volume_db": -9.0}),
    );
    assert_eq!(r3["ok"], json!(false), "{r3}");
    assert_eq!(r3["error"]["code"], json!("TRACK_GUID_NOT_FOUND"), "{r3}");
    let vol0: f64 = lua
        .load("return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, 0), 'D_VOL')")
        .eval()
        .unwrap();
    assert_eq!(vol0, 1.0, "volume on track 0 must not change on failed selector");

    // 4. Ambiguous track_name -> AMBIGUOUS_TRACK_NAME with track_index + track_guid candidates, zero writes.
    let r4 = call_lua(
        &lua,
        temp.path(),
        "track.set_volume",
        json!({"track_name": "Vox", "volume_db": -12.0}),
    );
    assert_eq!(r4["ok"], json!(false), "{r4}");
    assert_eq!(r4["error"]["code"], json!("AMBIGUOUS_TRACK_NAME"), "{r4}");
    let cands = r4["error"]["details"]["candidates"].as_array().cloned().unwrap_or_default();
    assert_eq!(cands.len(), 2, "{r4}");
    assert!(cands[0]["track_index"].is_number() && cands[0]["track_guid"].is_string(), "{r4}");

    // 5. Unique track_name resolves cleanly.
    let r5 = call_lua(
        &lua,
        temp.path(),
        "track.set_volume",
        json!({"track_name": "Drums", "volume_db": -6.0}),
    );
    assert_eq!(r5["ok"], json!(true), "{r5}");

    // 6. tracks.configure per-entry track_guid + batch.execute preflight atomic failure on bad GUID.
    let r6 = call_lua(
        &lua,
        temp.path(),
        "tracks.configure",
        json!({"tracks": [{"track_guid": "{GUID-102}", "pan": 0.42}]}),
    );
    assert_eq!(r6["ok"], json!(true), "{r6}");

    let before_names: (String, String) = lua
        .load("local _, a = reaper.GetTrackName(reaper.GetTrack(0, 0)); local _, b = reaper.GetTrackName(reaper.GetTrack(0, 1)); return a, b")
        .eval()
        .unwrap();
    let r7 = call_lua(
        &lua,
        temp.path(),
        "batch.execute",
        json!({
            "atomic": true,
            "commands": [
                {"command": "track.rename", "args": {"track_guid": "{GUID-101}", "name": "SHOULD-NOT-APPLY"}},
                {"command": "track.rename", "args": {"track_guid": "{MISSING-GUID}", "name": "BAD"}}
            ]
        }),
    );
    assert_eq!(r7["ok"], json!(false), "{r7}");
    assert_eq!(r7["error"]["code"], json!("TRACK_GUID_NOT_FOUND"), "{r7}");
    let after_names: (String, String) = lua
        .load("local _, a = reaper.GetTrackName(reaper.GetTrack(0, 0)); local _, b = reaper.GetTrackName(reaper.GetTrack(0, 1)); return a, b")
        .eval()
        .unwrap();
    assert_eq!(before_names, after_names, "batch preflight must not apply step 1 when step 2 GUID invalid");

    // 7. Valid batch with GUIDs resolves all entries and reports resolved_tracks.
    let r8 = call_lua(
        &lua,
        temp.path(),
        "batch.execute",
        json!({
            "atomic": true,
            "commands": [
                {"command": "track.set_volume", "args": {"track_guid": "{GUID-101}", "volume_db": -3.0}},
                {"command": "track.set_volume", "args": {"track_guid": "{GUID-102}", "volume_db": -4.0}}
            ]
        }),
    );
    assert_eq!(r8["ok"], json!(true), "{r8}");
    assert_eq!(r8["data"]["completed"], json!(2), "{r8}");

    // 8. render.stems track_guids dry_run reports resolved_tracks with both index and GUID.
    let r9 = call_lua_with_options(
        &lua,
        temp.path(),
        "render.stems",
        json!({"output_folder": temp.path().join("st45").to_string_lossy(), "track_guids": ["{GUID-102}", "{GUID-101}"], "start_time": 0.0, "end_time": 1.0}),
        true,
        None,
    );
    assert_eq!(r9["ok"], json!(true), "{r9}");
    let rt = r9["data"]["resolved_tracks"].as_array().cloned().unwrap_or_default();
    assert_eq!(rt.len(), 2, "{r9}");
    assert_eq!(rt[0]["track_index"], json!(1), "{r9}");
    assert_eq!(rt[0]["track_guid"], json!("{GUID-102}"), "{r9}");
}

#[test]
fn reaper_api_call_named_args_aliases_and_side_effect_free_dry_run_preflight() {
    let temp = tempfile::tempdir().unwrap();
    let (lua, _, _) = mutation_lua(temp.path()).unwrap();
    lua.load(
        r#"
        reaper.GetTrackGUID = function(id) return "{GUID-" .. tostring(id) .. "}" end
        reaper.GetMasterTrack = function(_) return 99999 end
        reaper.TrackFX_GetParam = function(tr, fx, p) return 0.25, 0.0, 1.0 end
        reaper.TrackFX_SetParam = function(tr, fx, p, v) __test_command("setfx") end
        local orig_gt = reaper.GetTrackName
        __gt_calls = 0
        reaper.GetTrackName = function(...)
          __gt_calls = __gt_calls + 1
          return orig_gt(...)
        end
        "#,
    )
    .exec()
    .unwrap();

    // 1. Named args with exact input name and friendly alias (track_index -> track kind track).
    let r1 = call_lua(
        &lua,
        temp.path(),
        "reaper.api_call",
        json!({"method": "GetTrackName", "args": {"track_index": 1}}),
    );
    assert_eq!(r1["ok"], json!(true), "{r1}");
    assert_eq!(r1["data"]["out"]["buf"], json!("Bass"), "friendly track_index alias mapped to `track` kind track: {r1}");

    // 2. GetTrack uses `trackidx` kind int — friendly track_index alias still maps cleanly.
    let r2 = call_lua(
        &lua,
        temp.path(),
        "reaper.api_call",
        json!({"method": "GetTrack", "args": {"track_index": 1}}),
    );
    assert_eq!(r2["ok"], json!(true), "{r2}");
    assert_eq!(r2["data"]["ret"], json!(1), "GetTrack trackidx alias mapped: {r2}");

    // 3. fx_index + param_index + track_index aliases on TrackFX_GetParam.
    let r3 = call_lua(
        &lua,
        temp.path(),
        "reaper.api_call",
        json!({"method": "TrackFX_GetParam", "args": {"track_index": 0, "fx_index": 0, "param_index": 0}}),
    );
    assert_eq!(r3["ok"], json!(true), "{r3}");
    assert_eq!(r3["data"]["ret"], json!(0.25), "TrackFX_GetParam named aliases mapped to track, fx, param positions: {r3}");

    // 4. Positional array args still work unchanged; unknown named key rejected with valid input names.
    let r4 = call_lua(
        &lua,
        temp.path(),
        "reaper.api_call",
        json!({"method": "GetTrackName", "args": [0]}),
    );
    assert_eq!(r4["ok"], json!(true), "{r4}");
    let r5 = call_lua(
        &lua,
        temp.path(),
        "reaper.api_call",
        json!({"method": "GetTrackName", "args": {"bogus_key": 0}}),
    );
    assert_eq!(r5["ok"], json!(false), "{r5}");
    assert!(r5["error"]["message"].as_str().unwrap_or("").contains("track"), "error lists valid inputs: {r5}");

    // 5. Side-effect-free dry_run preflight via real batch.execute: validates all, calls ZERO target functions, returns lua_signature.
    lua.load(" __gt_calls = 0 ").exec().unwrap();
    let pf = call_lua(
        &lua,
        temp.path(),
        "batch.execute",
        json!({
            "dry_run": true, "stop_on_error": false, "atomic": false,
            "commands": [
                {"command": "reaper.api_call", "args": {"method": "GetTrackName", "args": {"track_index": 0}}},
                {"command": "reaper.api_call", "args": {"method": "GetTrackName", "args": {"track_index": 99999}}},
                {"command": "reaper.api_call", "args": {"method": "TrackFX_SetParam", "args": {"track_index": 0, "fx_index": 0, "param_index": 0, "val": 0.5}}}
            ]
        }),
    );
    assert_eq!(pf["ok"], json!(true), "{pf}");
    assert_eq!(pf["data"]["success"], json!(false), "preflight batch overall success=false when any entry invalid: {pf}");
    let results = pf["data"]["results"].as_array().cloned().unwrap_or_default();
    assert_eq!(results.len(), 3, "stop_on_error=false validates ALL entries in preflight: {pf}");
    assert_eq!(results[0]["success"], json!(true), "{pf}");
    assert!(results[0]["data"]["lua_signature"].as_str().unwrap_or("").contains("GetTrackName"), "{pf}");
    assert_eq!(results[0]["data"]["mutating"], json!(false), "{pf}");
    assert_eq!(results[1]["success"], json!(false), "{pf}");
    assert!(results[1]["error"].as_str().unwrap_or("").contains("track not found"), "{pf}");
    assert!(results[1]["error"].as_str().unwrap_or("").contains("GetTrackName("), "preflight error includes lua_signature: {pf}");
    assert_eq!(results[2]["data"]["mutating"], json!(true), "TrackFX_SetParam mutating flag in preflight metadata: {pf}");
    let calls_after_dry: i64 = lua.globals().get("__gt_calls").unwrap();
    assert_eq!(calls_after_dry, 0, "dry-run preflight must call ZERO ReaScript functions!");
}

fn b64dec_test(input: &str) -> Vec<u8> {
    let table: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut map = [255u8; 256];
    for (i, &c) in table.iter().enumerate() { map[c as usize] = i as u8; }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in input.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() { continue; }
        acc = (acc << 6) | map[c as usize] as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    out
}

#[test]
fn render_fx_chain_source_returns_verbatim_fxchain_b64_and_master_support() {
    let temp = tempfile::tempdir().unwrap();
    let lua = start_lua(temp.path()).unwrap();
    lua.load(
        r#"
        reaper.GetTrackFXCountDummy = nil
        reaper.TrackFX_GetCount = function(tr) return 2 end
        reaper.GetMasterTrack = function() return "__MASTER_TR__" end
        reaper.GetTrack = function(_, i) return "__TR_" .. tostring(i) .. "__" end
        reaper.GetTrackStateChunk = function(tr)
          local tag = tr == "__MASTER_TR__" and "MASTER" or "T0"
          return true, "<TRACK\nNAME X\n<FXCHAIN\n  SHOW 0\n  BYPASS 0 0 0\n  <VST \"Demo_" .. tag .. "\">\n    payload\n  >\n>\n<ITEM\n  <SOURCE WAVE\n    FILE \"a.wav\"\n  >\n>\n>\n"
        end
        reaper.get_ini_file = function() return "/tmp/sim/reaper.ini" end
        reaper.GetResourcePath = function() return "/tmp/sim" end
        reaper.GetExePath = function() return "/tmp/sim/reaper" end
        "#,
    )
    .exec()
    .unwrap();

    let res = call_lua(&lua, temp.path(), "render.fx_chain_source", json!({"track_index": 0}));
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["data"]["fx_count"], 2);
    let b64 = res["data"]["fxchain_b64"].as_str().expect("fxchain_b64 string");
    let raw = b64dec_test(b64);
    let txt = String::from_utf8(raw).unwrap();
    assert!(txt.starts_with("<FXCHAIN"), "{txt}");
    assert!(txt.contains("Demo_T0") && !txt.contains("a.wav"), "FXCHAIN block only, excludes ITEM: {txt}");
    assert_eq!(res["data"]["ini_file"], json!("/tmp/sim/reaper.ini"));

    let mres = call_lua(&lua, temp.path(), "render.fx_chain_source", json!({"track_index": -1}));
    assert_eq!(mres["ok"], true, "{mres}");
    assert_eq!(mres["data"]["track_index"], -1);
    let mtxt = String::from_utf8(b64dec_test(mres["data"]["fxchain_b64"].as_str().unwrap())).unwrap();
    assert!(mtxt.contains("Demo_MASTER"), "{mtxt}");
}
