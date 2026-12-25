use serde_json::{Value, json};
use stainless_reaper_mcp::lanes::*;

#[test]
fn chunk_token_parsing_handles_spaces_tabs_and_missing_keys() {
    let chunk = "<TRACK\n  ITEMLANES 4\n\tLANESOLO\t8\nLANEHEIGHT 60.5\r\n  YPOS   -0.25\n>";
    assert_eq!(chunk_first_number(chunk, "LANESOLO"), Some(8.0));
    assert_eq!(chunk_first_number(chunk, "LANEHEIGHT"), Some(60.5));
    assert_eq!(chunk_first_number(chunk, "YPOS"), Some(-0.25));
    assert_eq!(chunk_first_number(chunk, "ITEMLANES"), Some(4.0));
    assert_eq!(chunk_first_number(chunk, "MISSING"), None);
    assert_eq!(chunk_first_number("", "LANESOLO"), None);
}

#[test]
fn lanesolo_bitmask_decode_matches_field_ground_truth() {
    // Informational chunk LANESOLO bitmask (field observation: 8 = lane index 3 on a 4-lane track).
    assert_eq!(decode_soloed_lanes(8, 4), vec![3]);
    assert_eq!(decode_soloed_lanes(5, 4), vec![0, 2]);
    assert_eq!(decode_soloed_lanes(0, 4), Vec::<i64>::new());
    assert_eq!(decode_soloed_lanes(3, 0), vec![0, 1]);
}

fn lane_item(lane: i64, lp: i64, pos: f64, len: f64, mute: bool) -> Value {
    json!({"lane_index": lane, "lane_plays": lp, "position": pos, "length": len, "mute": mute})
}

fn fixed_ctx(all_lanes_play: i64, lane_plays: Vec<i64>) -> LaneTrackContext {
    LaneTrackContext {
        freemode: 2,
        all_lanes_play: Some(all_lanes_play),
        lane_plays,
    }
}

#[test]
fn lane_track_context_reads_track_info_fixed_lanes() {
    let info = json!({
        "freemode": 2,
        "fixed_lanes": {
            "lanes_total": 4,
            "all_lanes_play": 2,
            "lane_plays": [0, 0, 0, 1],
        }
    });
    let ctx = LaneTrackContext::from_track_info(&info);
    assert_eq!(ctx.freemode, 2);
    assert_eq!(ctx.all_lanes_play, Some(2));
    assert_eq!(ctx.lane_plays_lane(3), Some(1));
    assert_eq!(ctx.lane_plays_lane(0), Some(0));
    assert_eq!(ctx.lane_plays_lane(9), None);

    let non_fixed = LaneTrackContext::from_track_info(&json!({"freemode": 0}));
    assert_eq!(non_fixed, LaneTrackContext::default());
}

#[test]
fn silence_warnings_use_official_lane_plays_and_comp_lane_parity() {
    // track_select_comp_lane(lane_index=3) sets C_LANEPLAYS:3 = 1 (exclusive play) -> lane_plays [0,0,0,1].
    let ctx = fixed_ctx(2, vec![0, 0, 0, 1]);
    // Item on non-playing lane 0 (unmuted, in range) triggers specific warning code.
    let items_off = vec![lane_item(0, 0, 2.0, 4.0, false)];
    let w = silence_lane_warning(&ctx, &items_off, 0.0, 10.0, true).expect("lane warning");
    assert_eq!(w["warning_code"], "ITEMS_ON_NON_SOLOED_FIXED_LANE");
    assert_eq!(w["non_playing_item_lanes"], json!([0]));
    assert!(w["note"].as_str().unwrap().contains("C_LANEPLAYS"));

    // Item on exclusive playing lane 3 does NOT trigger lane warning.
    let items_on = vec![lane_item(3, 1, 2.0, 4.0, false)];
    assert!(silence_lane_warning(&ctx, &items_on, 0.0, 10.0, false).is_none());

    // Track lane_plays fallback when item lacks lane_plays field.
    let bare_item = json!({"lane_index": 0, "position": 1.0, "length": 3.0, "mute": false});
    let w_fallback = silence_lane_warning(&ctx, &[bare_item], 0.0, 10.0, true)
        .expect("fallback via track lane_plays");
    assert_eq!(w_fallback["warning_code"], "ITEMS_ON_NON_SOLOED_FIXED_LANE");

    // C_ALLLANESPLAY = 0 (no lanes play) with items present -> lane warning even if lane_plays unknown.
    let ctx_none = fixed_ctx(0, vec![]);
    let item_no_lp = json!({"lane_index": 2, "position": 1.0, "length": 3.0, "mute": false});
    let w_none = silence_lane_warning(&ctx_none, &[item_no_lp], 0.0, 10.0, true)
        .expect("all lanes off warning");
    assert_eq!(w_none["warning_code"], "ITEMS_ON_NON_SOLOED_FIXED_LANE");

    // Muted item or out-of-range item -> no lane warning.
    assert!(
        silence_lane_warning(&ctx, &[lane_item(0, 0, 2.0, 4.0, true)], 0.0, 10.0, false).is_none()
    );
    assert!(
        silence_lane_warning(&ctx, &[lane_item(0, 0, 20.0, 4.0, false)], 0.0, 10.0, false)
            .is_none()
    );

    // Generic silent-with-unmuted-items hint applies when lanes play (or non-fixed track).
    let w_gen = silence_lane_warning(&ctx, &items_on, 0.0, 10.0, true).expect("generic hint");
    assert_eq!(w_gen["warning_code"], "SILENT_RENDER_WITH_UNMUTED_ITEMS");
    let w_nonfixed = silence_lane_warning(&LaneTrackContext::default(), &[], 0.0, 10.0, true)
        .expect("non-fixed generic hint");
    assert_eq!(
        w_nonfixed["warning_code"],
        "SILENT_RENDER_WITH_UNMUTED_ITEMS"
    );
}
