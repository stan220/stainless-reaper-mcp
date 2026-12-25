use serde_json::{Value, json};

pub fn chunk_first_number(chunk: &str, key: &str) -> Option<f64> {
    for line in chunk.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some(key)
            && let Some(v) = parts.next().and_then(|tok| tok.parse::<f64>().ok())
        {
            return Some(v);
        }
    }
    None
}

pub fn lane_index_from_ypos(
    ypos: Option<f64>,
    lane_height: Option<f64>,
    freemode: i64,
    lanes_total: i64,
) -> Option<i64> {
    if freemode != 2 {
        return None;
    }
    let y = ypos?;
    let h = lane_height?;
    if !y.is_finite() || !h.is_finite() || h <= 0.0 {
        return None;
    }
    let rounded = (y / h).round() as i64;
    if lanes_total > 0 {
        Some(rounded.clamp(0, lanes_total - 1))
    } else {
        Some(rounded.max(0))
    }
}

pub fn decode_soloed_lanes(lanesolo_raw: i64, lanes_total: i64) -> Vec<i64> {
    let bits = lanesolo_raw as u64;
    let max_bit = if lanes_total > 0 {
        lanes_total.min(64)
    } else {
        64
    };
    (0..max_bit)
        .filter(|b| (bits >> *b) & 1 != 0)
        .collect()
}

pub fn build_fixed_lanes_summary(
    freemode: i64,
    lanes_total: i64,
    lanesolo_raw: Option<i64>,
    lane_items: &[Value],
    lane_height: Option<f64>,
) -> Value {
    if freemode != 2 {
        return Value::Null;
    }
    let n_lanes = lanes_total.max(0) as usize;
    let mut counts = vec![0_i64; n_lanes];
    for item in lane_items {
        if let Some(lane) = lane_index_from_ypos(
            item.get("ypos").and_then(Value::as_f64),
            lane_height,
            freemode,
            lanes_total,
        ) && let Some(slot) = counts.get_mut(lane as usize)
        {
            *slot += 1;
        }
    }
    json!({
        "lanes_total": lanes_total,
        "lanesolo_raw": lanesolo_raw,
        "soloed_lane_indices": decode_soloed_lanes(lanesolo_raw.unwrap_or(0), lanes_total),
        "item_count_by_lane": counts,
    })
}

fn item_in_range(item: &Value, start: f64, end: f64) -> bool {
    let pos = item.get("position").and_then(Value::as_f64);
    let len = item.get("length").and_then(Value::as_f64);
    match (pos, len) {
        (Some(p), Some(l)) if p.is_finite() && l.is_finite() && l > 0.0 => p + l > start && p < end,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LaneTrackContext {
    pub freemode: i64,
    pub lanes_total: i64,
    pub lanesolo_raw: Option<i64>,
    pub lane_height: Option<f64>,
}

pub fn silence_lane_warning(
    ctx: LaneTrackContext,
    lane_items: &[Value],
    start: f64,
    end: f64,
    has_unmuted_items_in_range: bool,
) -> Option<Value> {
    if ctx.freemode == 2
        && let Some(raw) = ctx.lanesolo_raw.filter(|r| *r != 0)
    {
        let soloed = decode_soloed_lanes(raw, ctx.lanes_total);
        let mut off_lanes: Vec<i64> = Vec::new();
        for item in lane_items {
            if item.get("mute").and_then(Value::as_bool) == Some(true)
                || !item_in_range(item, start, end)
            {
                continue;
            }
            if let Some(lane) = lane_index_from_ypos(
                item.get("ypos").and_then(Value::as_f64),
                ctx.lane_height,
                ctx.freemode,
                ctx.lanes_total,
            ) && !soloed.contains(&lane)
                && !off_lanes.contains(&lane)
            {
                off_lanes.push(lane);
            }
        }
        off_lanes.sort_unstable();
        if !off_lanes.is_empty() {
            return Some(json!({
                "warning_code": "ITEMS_ON_NON_SOLOED_FIXED_LANE",
                "note": format!(
                    "Track is in fixed-lane mode with lane solo active (LANESOLO={raw}). Unmuted items in the measured range lie on lane(s) {off_lanes:?} which are NOT in the lane-solo bitmask ({soloed:?}), so lane solo silences them during rendering. Solo the lane(s) that hold your items in REAPER's fixed-lane controls (or clear lane solo) and measure again."
                ),
                "non_soloed_item_lanes": off_lanes,
                "lanesolo_raw": raw,
            }));
        }
    }
    if has_unmuted_items_in_range {
        return Some(json!({
            "warning_code": "SILENT_RENDER_WITH_UNMUTED_ITEMS",
            "note": "Unmuted items exist on this track in the measured range, but the rendered output stayed silent. Check track mute/solo, volume fader, master/parent send and routing, FX bypass or extreme negative gain, and fixed-lane solo (LANESOLO) before trusting silence values.",
        }));
    }
    None
}
