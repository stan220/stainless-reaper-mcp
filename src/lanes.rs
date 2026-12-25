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

pub fn decode_soloed_lanes(lanesolo_raw: i64, lanes_total: i64) -> Vec<i64> {
    let bits = lanesolo_raw as u64;
    let max_bit = if lanes_total > 0 {
        lanes_total.min(64)
    } else {
        64
    };
    (0..max_bit).filter(|b| (bits >> *b) & 1 != 0).collect()
}

/// Fixed-lane playback context from official ReaScript parameters.
/// `lane_plays` is ordered by 0-based lane index (`lane_plays[lane]` = `C_LANEPLAYS:lane`):
/// 0 = lane does not play, 1 = plays exclusively, 2 = plays and other lanes also play, -1 = unknown.
/// `all_lanes_play` = `C_ALLLANESPLAY`: 0 = no lanes play, 1 = all lanes play, 2 = some lanes play.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaneTrackContext {
    pub freemode: i64,
    pub all_lanes_play: Option<i64>,
    pub lane_plays: Vec<i64>,
}

impl LaneTrackContext {
    pub fn from_track_info(info: &Value) -> Self {
        let fixed = info.get("fixed_lanes").filter(|v| v.is_object());
        let freemode = info
            .get("freemode")
            .and_then(Value::as_i64)
            .or_else(|| fixed.map(|_| 2))
            .unwrap_or(0);
        if freemode != 2 || fixed.is_none() {
            return Self::default();
        }
        let fl = fixed.unwrap();
        Self {
            freemode: 2,
            all_lanes_play: fl.get("all_lanes_play").and_then(Value::as_i64),
            lane_plays: fl
                .get("lane_plays")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default(),
        }
    }

    /// Whether a specific 0-based lane plays per C_LANEPLAYS (only values 1 and 2 play).
    pub fn lane_plays_lane(&self, lane: i64) -> Option<i64> {
        if lane < 0 {
            return None;
        }
        self.lane_plays
            .get(lane as usize)
            .copied()
            .filter(|v| *v >= 0)
    }
}

fn item_lane_state(item: &Value, ctx: &LaneTrackContext) -> (Option<i64>, Option<i64>) {
    let lane = item
        .get("lane_index")
        .and_then(Value::as_i64)
        .filter(|l| *l >= 0);
    let lp_item = item
        .get("lane_plays")
        .and_then(Value::as_i64)
        .filter(|v| *v >= 0);
    let lp = lp_item.or_else(|| lane.and_then(|l| ctx.lane_plays_lane(l)));
    (lane, lp)
}

fn item_in_range(item: &Value, start: f64, end: f64) -> bool {
    let pos = item.get("position").and_then(Value::as_f64);
    let len = item.get("length").and_then(Value::as_f64);
    match (pos, len) {
        (Some(p), Some(l)) if p.is_finite() && l.is_finite() && l > 0.0 => p + l > start && p < end,
        _ => false,
    }
}

pub fn silence_lane_warning(
    ctx: &LaneTrackContext,
    items: &[Value],
    start: f64,
    end: f64,
    has_unmuted_items_in_range: bool,
) -> Option<Value> {
    if ctx.freemode == 2 {
        let mut off_lanes: Vec<i64> = Vec::new();
        let mut any_non_playing_item = false;
        let mut unmuted_in_range = 0usize;
        for item in items {
            if item.get("mute").and_then(Value::as_bool) == Some(true)
                || !item_in_range(item, start, end)
            {
                continue;
            }
            unmuted_in_range += 1;
            let (lane, lp) = item_lane_state(item, ctx);
            if lp == Some(0) {
                any_non_playing_item = true;
                if let Some(l) = lane
                    && !off_lanes.contains(&l)
                {
                    off_lanes.push(l);
                }
            }
        }
        off_lanes.sort_unstable();
        let all_none = ctx.all_lanes_play == Some(0);
        if any_non_playing_item || (all_none && unmuted_in_range > 0) {
            let note = if off_lanes.is_empty() {
                format!(
                    "Track is in fixed-lane mode and C_ALLLANESPLAY={:?} indicates no fixed lanes play (or items' C_LANEPLAYS=0). Items exist in the measured range, but their fixed lanes are not active for playback, so the render is silent. Activate the lane holding your items in REAPER's fixed-lane controls or run track_select_comp_lane for that lane (sets C_LANEPLAYS:N=1) and measure again.",
                    ctx.all_lanes_play
                )
            } else {
                format!(
                    "Track is in fixed-lane mode and unmuted items in the measured range lie on non-playing fixed lane(s) {off_lanes:?} (official C_LANEPLAYS:N = 0 means lane does not play; all_lanes_play={:?}). Lane play selection silences them during rendering. Activate the lane(s) holding your items in REAPER's fixed-lane controls (e.g. track_select_comp_lane with lane_index for one exclusive lane) and measure again.",
                    ctx.all_lanes_play
                )
            };
            return Some(json!({
                "warning_code": "ITEMS_ON_NON_SOLOED_FIXED_LANE",
                "note": note,
                "non_playing_item_lanes": off_lanes,
                "all_lanes_play": ctx.all_lanes_play,
            }));
        }
    }
    if has_unmuted_items_in_range {
        return Some(json!({
            "warning_code": "SILENT_RENDER_WITH_UNMUTED_ITEMS",
            "note": "Unmuted items exist on this track in the measured range, but the rendered output stayed silent. Check track mute/solo, volume fader, master/parent send and routing, FX bypass or extreme negative gain, and fixed-lane play selection (C_LANEPLAYS) before trusting silence values.",
        }));
    }
    None
}
