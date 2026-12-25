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
fn lane_index_rounding_tolerates_float_noise_and_null_cases() {
    assert_eq!(lane_index_from_ypos(Some(180.0), Some(60.0), 2, 4), Some(3));
    assert_eq!(
        lane_index_from_ypos(Some(180.0005), Some(60.0), 2, 4),
        Some(3)
    );
    assert_eq!(
        lane_index_from_ypos(Some(-0.001), Some(60.0), 2, 4),
        Some(0)
    );
    // Non fixed-lane mode returns None (serialized as null on tools).
    assert_eq!(lane_index_from_ypos(Some(180.0), Some(60.0), 0, 0), None);
    assert_eq!(lane_index_from_ypos(Some(180.0), Some(60.0), 1, 4), None);
    assert_eq!(lane_index_from_ypos(None, Some(60.0), 2, 4), None);
    assert_eq!(lane_index_from_ypos(Some(180.0), None, 2, 4), None);
    assert_eq!(lane_index_from_ypos(Some(180.0), Some(0.0), 2, 4), None);
}

#[test]
fn lanesolo_bitmask_decode_matches_field_ground_truth() {
    // Field observation: LANESOLO 8 = lane index 3 soloed on a 4-lane track.
    assert_eq!(decode_soloed_lanes(8, 4), vec![3]);
    assert_eq!(decode_soloed_lanes(5, 4), vec![0, 2]);
    assert_eq!(decode_soloed_lanes(0, 4), Vec::<i64>::new());
    assert_eq!(decode_soloed_lanes(3, 0), vec![0, 1]);
}

fn lane_ctx(freemode: i64, lanes_total: i64, lanesolo_raw: Option<i64>) -> LaneTrackContext {
    LaneTrackContext {
        freemode,
        lanes_total,
        lanesolo_raw,
        lane_height: Some(60.0),
    }
}

fn lane_item(ypos: f64, pos: f64, len: f64, mute: bool) -> Value {
    json!({"ypos": ypos, "position": pos, "length": len, "mute": mute})
}

#[test]
fn fixed_lanes_summary_counts_items_by_lane() {
    let items = vec![
        lane_item(180.0, 0.0, 4.0, false), // lane 3
        lane_item(181.0, 5.0, 4.0, false), // lane 3
        lane_item(0.0, 2.0, 4.0, true),    // lane 0 (still counted in item_count_by_lane)
    ];
    let summary = build_fixed_lanes_summary(2, 4, Some(8), &items, Some(60.0));
    assert_eq!(summary["lanes_total"], 4);
    assert_eq!(summary["lanesolo_raw"], 8);
    assert_eq!(summary["soloed_lane_indices"], json!([3]));
    assert_eq!(
        summary["item_count_by_lane"],
        json!([1, 0, 0, 2]),
        "{summary}"
    );

    let non_free = build_fixed_lanes_summary(0, 0, None, &items, None);
    assert!(non_free.is_null());
}

#[test]
fn silence_warnings_distinguish_lane_solo_from_generic_unmuted_items() {
    // Window 0..10; item on lane 0 (non-soloed, lane 3 is soloed via raw=8) is unmuted -> lane warning.
    let items = vec![lane_item(0.0, 2.0, 4.0, false)];
    let w = silence_lane_warning(lane_ctx(2, 4, Some(8)), &items, 0.0, 10.0, true)
        .expect("expected lane warning");
    assert_eq!(w["warning_code"], "ITEMS_ON_NON_SOLOED_FIXED_LANE");
    assert!(w["note"].as_str().unwrap().contains("lane"));

    // Same item on soloed lane 3 (ypos 180) -> no lane-solo warning (and it is audible so only generic could apply if silent).
    let items_soloed = vec![lane_item(180.0, 2.0, 4.0, false)];
    let w2 = silence_lane_warning(lane_ctx(2, 4, Some(8)), &items_soloed, 0.0, 10.0, false);
    assert!(
        w2.is_none(),
        "items on soloed lane should not trigger lane-solo warning: {w2:?}"
    );

    // Muted item on non-soloed lane with no unmuted items in range -> no warning.
    let items_muted = vec![lane_item(0.0, 2.0, 4.0, true)];
    assert!(
        silence_lane_warning(lane_ctx(2, 4, Some(8)), &items_muted, 0.0, 10.0, false).is_none()
    );

    // Item outside range -> no warning.
    let items_far = vec![lane_item(0.0, 20.0, 4.0, false)];
    assert!(silence_lane_warning(lane_ctx(2, 4, Some(8)), &items_far, 0.0, 10.0, false).is_none());

    // No lane solo, unmuted items exist in range but render is silent -> generic hint code.
    let w3 = silence_lane_warning(lane_ctx(2, 4, Some(0)), &items_soloed, 0.0, 10.0, true)
        .expect("generic hint");
    assert_eq!(w3["warning_code"], "SILENT_RENDER_WITH_UNMUTED_ITEMS");

    // Non-free-mode track with unmuted items silent -> generic hint still applies.
    let w4 =
        silence_lane_warning(lane_ctx(0, 0, None), &[], 0.0, 10.0, true).expect("generic hint");
    assert_eq!(w4["warning_code"], "SILENT_RENDER_WITH_UNMUTED_ITEMS");
}
