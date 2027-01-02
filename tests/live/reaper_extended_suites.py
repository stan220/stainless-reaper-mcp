#!/usr/bin/env python3
"""Extended live REAPER suites for stainless-reaper-mcp (stdlib Python 3 only).

Called by tests/live/reaper_windows_e2e.py inside the SAME running isolated REAPER instance:
  1. EEL2 <-> Lua native command parity matrix (bridge protocol v4 direct inbox/outbox calls);
  2. Field-bug regression groups for stock REAPER plugins/renderers (no commercial VST required);
  3. End-to-end agent journeys (MCP domain tools -> FX/envelopes/render, save/close/reopen/freeze, MIDI -> VSTi stem);
  4. Opt-in commercial VST field checks (--include-vst, local runs with plugin licenses).

Strategy and rationale: docs/testing-strategy.md.
"""
from __future__ import annotations

import base64
import json
import math
import os
import re
import shutil
import struct
import subprocess
import threading
import time
import uuid
import wave
from pathlib import Path
from typing import Any


def require(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def as_list(value: Any) -> list[Any]:
    if isinstance(value, list):
        return value
    if isinstance(value, dict):
        if all(str(i) in value for i in range(1, len(value) + 1)):
            return [value[str(i)] for i in range(1, len(value) + 1)]
        return list(value.values())
    return [value]


def describe_tools(client: Any, names: list[str]) -> None:
    # reaper_tool_describe accepts at most 20 names per call.
    for off in range(0, len(names), 20):
        client.call("reaper_tool_describe", {"names": names[off:off + 20]})


def delete_tracks_by_prefix(e2e: Any, c: Any, prefix: str) -> int:
    removed = e2e.run_lua(c, f"""
    local removed = 0
    for i = reaper.CountTracks(0) - 1, 0, -1 do
      local tr = reaper.GetTrack(0, i)
      local _, nm = reaper.GetTrackName(tr)
      if nm and nm:sub(1, #"{prefix}") == "{prefix}" then
        reaper.DeleteTrack(tr)
        removed = removed + 1
      end
    end
    return removed
    """, timeout=40)
    return int(removed or 0)


def safe_delete_tracks(e2e: Any, c: Any, prefix: str) -> None:
    try:
        delete_tracks_by_prefix(e2e, c, prefix)
    except Exception:
        pass  # never mask an assertion failure with a cleanup timeout


def write_tone_wav(path: Path, seconds: float = 2.0, freq: float = 220.0, gain: float = 0.4,
                   sr: int = 44100, stereo: bool = True) -> None:
    n = int(sr * seconds)
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(2 if stereo else 1)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        frames = bytearray()
        for i in range(n):
            v = gain * math.sin(2.0 * math.pi * freq * (i / sr))
            s = int(max(-32767, min(32767, v * 32767)))
            frames += struct.pack("<hh", s, s) if stereo else struct.pack("<h", s)
        wf.writeframes(bytes(frames))


def write_midi_file(path: Path) -> None:
    def vlq(n: int) -> bytes:
        b = [n & 0x7F]
        n >>= 7
        while n:
            b.insert(0, 0x80 | (n & 0x7F))
            n >>= 7
        return bytes(b)

    evs: list[tuple[int, bytes]] = []
    for t, p, v in [(0, 60, 110), (240, 64, 110), (480, 67, 110), (720, 72, 110)]:
        evs.append((t, bytes([0x90, p, v])))
        evs.append((t + 210, bytes([0x80, p, 0])))
    evs.sort(key=lambda x: x[0])
    events = bytearray()
    last = 0
    for t, msg in evs:
        events += vlq(t - last) + msg
        last = t
    events += vlq(0) + b"\xff\x2f\x00"
    track = b"MTrk" + struct.pack(">I", len(events)) + bytes(events)
    path.write_bytes(b"MThd" + struct.pack(">IHHH", 6, 0, 1, 480) + track)


def wav_info(path: str | Path) -> dict[str, Any]:
    """Read RIFF/WAVE header and compute actual sample peak from PCM/float payload (not tool reports)."""
    raw = Path(path).read_bytes()
    require(len(raw) >= 12 and raw[:4] == b"RIFF" and raw[8:12] == b"WAVE", f"{path} is not RIFF/WAVE")
    pos = 12
    tag: int | None = None
    ch = sr = bits = 0
    data: bytes | None = None
    while pos + 8 <= len(raw):
        cid = raw[pos:pos + 4]
        sz = struct.unpack_from("<I", raw, pos + 4)[0]
        body = raw[pos + 8:pos + 8 + sz]
        if cid == b"fmt " and len(body) >= 16:
            tag, ch, sr, _, _, bits = struct.unpack_from("<HHIIHH", body[:16])
            if tag == 0xFFFE and len(body) >= 26:  # WAVE_FORMAT_EXTENSIBLE -> SubFormat GUID first uint16
                tag = struct.unpack_from("<H", body, 24)[0]
        elif cid == b"data":
            data = body
        pos += 8 + sz + (sz & 1)
    require(tag is not None and data is not None, f"missing fmt/data chunks in {path}")
    peak = 0.0
    if tag == 1 and bits == 16:
        for (v,) in struct.iter_unpack("<h", data[:len(data) // 2 * 2]):
            peak = max(peak, abs(v / 32768.0))
    elif tag == 1 and bits == 24:
        for i in range(0, len(data) - 2, 3):
            peak = max(peak, abs(int.from_bytes(data[i:i + 3], "little", signed=True) / 8388608.0))
    elif tag == 1 and bits == 32:
        for (v,) in struct.iter_unpack("<i", data[:len(data) // 4 * 4]):
            peak = max(peak, abs(v / 2147483648.0))
    elif tag == 3 and bits == 32:
        for (v,) in struct.iter_unpack("<f", data[:len(data) // 4 * 4]):
            if math.isfinite(v):
                peak = max(peak, abs(v))
    peak_db = 20.0 * math.log10(peak) if peak > 0 else -400.0
    return {
        "tag": tag, "bits": bits, "channels": ch, "sample_rate": sr, "data_bytes": len(data),
        "peak_linear": peak, "peak_dbfs": round(peak_db, 2),
    }


# ---------------------------------------------------------------------------
# Direct bridge protocol v4 calls (one command, exact adapter root)
# ---------------------------------------------------------------------------

def bridge_direct_call(e2e: Any, adapter: str, command: str, args: dict[str, Any],
                       timeout: float = 20.0) -> dict[str, Any]:
    """Send one BridgeRequest v4 straight to Lua or EEL2 inbox and clean up inbox/outbox markers.

    Direct root addressing removes domain-tool parameter translation noise so the matrix compares
    the Lua and EEL2 bridge handlers themselves, including on native commands without an MCP tool.
    """
    require(adapter in ("lua", "eel2"), f"unknown bridge adapter {adapter}")
    root = e2e.bridge_root if adapter == "lua" else e2e.eel_root
    rid = str(uuid.uuid4())
    inbox = root / "inbox"
    outbox = root / "outbox"
    inbox.mkdir(parents=True, exist_ok=True)
    outbox.mkdir(parents=True, exist_ok=True)
    req_path = inbox / f"{rid}.json"
    tmp_path = inbox / f".{rid}.{os.getpid()}.tmp"
    resp_path = outbox / f"{rid}.json"
    payload: dict[str, Any] = {
        "version": 4, "id": rid, "command": command, "args": args, "dry_run": False,
    }
    if command.startswith(("track.", "item.", "send.", "fx.", "midi.", "marker.", "selection.", "take_fx.")):
        payload["undo_label"] = f"E2E parity {command}"
    tmp_path.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
    os.replace(tmp_path, req_path)
    deadline = time.monotonic() + timeout
    try:
        while time.monotonic() < deadline:
            if resp_path.exists():
                try:
                    txt = resp_path.read_text(encoding="utf-8")
                    if txt.strip():
                        parsed = json.loads(txt)
                        if isinstance(parsed, dict):
                            return parsed
                except (UnicodeDecodeError, json.JSONDecodeError):
                    time.sleep(0.02)  # tolerate a partially flushed write for a few polls
            time.sleep(0.03)
        raise TimeoutError(f"{adapter}:{command} produced no valid UTF-8 response within {timeout}s")
    finally:
        for p in (
            req_path, tmp_path, resp_path,
            inbox / f"{rid}.json.done", inbox / f"{rid}.json.claim", inbox / f"{rid}.json.cancel",
        ):
            try:
                p.unlink()
            except OSError:
                pass


# ---------------------------------------------------------------------------
# Pure normalization/diff helpers for parity matrix (offline unit-testable)
# ---------------------------------------------------------------------------

GLOBAL_PARITY_IGNORE = frozenset({"elapsed_ms", "latency_ms", "duration_ms", "request_id", "id"})


def normalize_parity(value: Any, ignore: frozenset[str] | set[str] = frozenset()) -> Any:
    """Canonicalize bridge JSON for Lua/EEL2 comparison.

    Normalizes representation-only differences (GUID case, sample_filenames basename vs full path,
    optional null fields vs omitted keys); caller passes ignore/optional for documented extras.
    """
    if isinstance(value, dict):
        out: dict[str, Any] = {}
        for k, v in value.items():
            if k in ignore or k in GLOBAL_PARITY_IGNORE or v is None:
                continue
            if k in ("guid", "item_guid") and isinstance(v, str):
                out[k] = v.lower()
            elif k == "sample_filenames" and isinstance(v, list):
                out[k] = [str(p).replace("\\", "/").split("/")[-1] for p in v]
            elif isinstance(v, str) and (k.endswith("_dir") or k in ("path", "file_path", "output_folder")):
                out[k] = v.replace("\\", "/")
            else:
                out[k] = normalize_parity(v, ignore)
        return out
    if isinstance(value, list):
        return [normalize_parity(x, ignore) for x in value]
    return value


def diff_values(a: Any, b: Any, path: str = "$", out: list[str] | None = None,
                max_diffs: int = 8, tol: float = 1e-4,
                optional: frozenset[str] | set[str] = frozenset()) -> list[str]:
    """Return human-readable diffs. `optional` keys may be absent on one side but are compared if both have them."""
    if out is None:
        out = []
    if len(out) >= max_diffs:
        return out
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted((set(a) ^ set(b)) - optional):
            only_a = k in a
            val = a[k] if only_a else b[k]
            out.append(f"{path}.{k}: only in {'A' if only_a else 'B'} ({str(val)[:60]})")
        for k in sorted(set(a) & set(b)):
            if len(out) >= max_diffs:
                break
            diff_values(a[k], b[k], f"{path}.{k}", out, max_diffs, tol, optional)
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append(f"{path}: length {len(a)} != {len(b)}")
        else:
            for i, (x, y) in enumerate(zip(a, b)):
                if len(out) >= max_diffs:
                    break
                diff_values(x, y, f"{path}[{i}]", out, max_diffs, tol, optional)
    elif isinstance(a, bool) or isinstance(b, bool):
        if a is not b:
            out.append(f"{path}: {a!r} != {b!r}")
    elif isinstance(a, (int, float)) and isinstance(b, (int, float)):
        if abs(float(a) - float(b)) > tol:
            out.append(f"{path}: {a} != {b}")
    elif a != b:
        out.append(f"{path}: {str(a)[:80]!r} != {str(b)[:80]!r}")
    return out


NATIVE_103_FALLBACK = [
    "bridge.ping", "project.get_info", "project.get_change_count", "transport.get_state",
    "marker.get_all", "tempo.list_markers", "transport.set_position", "transport.set_bpm",
    "marker.add", "marker.delete", "bridge.capabilities", "track.get_all", "track.set_volume",
    "track.get_info", "track.get_peak", "track.get_state_chunk", "track.rename", "track.set_pan",
    "track.set_mute", "track.set_solo", "track.set_record_arm", "track.set_color", "track.select",
    "track.set_input", "track.set_master_send", "track.set_phase", "track.set_channels",
    "track.set_width", "track.set_automation_mode", "track.set_folder", "track.clear_peak_indicators",
    "selection.get_selected_tracks", "selection.get_selected_items", "selection.select_all_tracks",
    "selection.deselect_all_tracks", "selection.select_all_items", "selection.deselect_all_items",
    "selection.get_time", "selection.set_time", "selection.set_loop", "transport.play",
    "transport.pause", "transport.stop", "transport.record", "transport.set_playrate",
    "transport.set_time_signature", "project.get_notes", "item.get_all", "item.get_info",
    "item.set_volume", "item.set_mute", "item.set_fade", "item.set_length", "item.move",
    "item.delete", "item.select", "item.take_list", "item.take_set_active", "send.get_all",
    "send.remove", "send.set_volume", "send.set_mute", "send.set_pan", "send.set_midi_channel",
    "send.set_channels", "fx.get_chain", "fx.get_params", "fx.get_preset", "fx.get_instrument",
    "fx.enable", "fx.disable", "fx.show_ui", "fx.navigate_preset", "fx.move", "fx.rename",
    "midi.get_notes", "midi.count_events", "midi.get_note_names", "midi.list_inputs",
    "midi.insert_note", "midi.insert_cc", "midi.set_note", "midi.delete_note", "midi.select_notes",
    "midi.delete_all_notes", "midi.sort", "midi.insert_program_change", "marker.go_to",
    "view.zoom", "item.split", "item.move_to_track", "track.get_instruments", "take_fx.get_list",
    "take_fx.get_params", "take_fx.add", "take_fx.remove", "take_fx.set_enabled",
    "take_fx.set_param", "reaper.api_list", "reaper.api_call", "config.list_keys",
    "config.backups", "script.run_top_level",
]


def native_eel2_commands() -> set[str]:
    client_rs = Path(__file__).resolve().parents[2] / "src" / "bridge" / "client.rs"
    if client_rs.is_file():
        txt = client_rs.read_text(encoding="utf-8")
        m = re.search(r"EEL2_NATIVE_COMMANDS:\s*&\[&str\]\s*=\s*&\[(.*?)\];", txt, re.S)
        if m:
            cmds = set(re.findall(r'"([^"]+)"', m.group(1)))
            if cmds:
                return cmds
    return set(NATIVE_103_FALLBACK)


# Explicitly excluded from bridge-handler parity matrix (all must be justified here; anti-drift partition check below).
PARITY_SKIPS = {
    "transport.record": "requires a working audio input device and writes recording media; modal error risk on headless CI",
    "fx.show_ui": "opens a floating plugin UI window on the main thread and steals focus; window-open side effect",
    "script.run_top_level": "async Main_OnCommand top-level script registration; covered live by bridge_run_script_file_top_level_and_reload_lock",
}


# Documented response extras (missing on one adapter today): keys are compared by value whenever BOTH emit them.
PARITY_OPTIONAL_KEYS = {
    "freeze_count", "recmon", "total_params", "take_fx_count", "view_start", "view_end",
    "dest_channels", "mode", "mono", "phase_inverted", "src_channels",
    # fixed_lanes sub-object extras emitted by Lua build_track_info:
    "lanesolo_raw", "soloed_lane_indices",
}


def _parity_cases(t0: int, a_item: int, m_item: int) -> list[tuple[str, dict[str, Any], bool, dict[str, Any]]]:
    # (bridge_command, args, mutating, opts)
    return [
        ("bridge.ping", {}, False, {"ignore": [
            "script_sha256_prefix", "bridge_version", "build_version", "adapter", "pid", "project_name", "source",
        ]}),
        ("bridge.capabilities", {}, False, {"mode": "capabilities"}),
        ("project.get_info", {}, False, {"ignore": ["file_path", "name"]}),
        ("project.get_change_count", {}, False, {"mode": "nonempty"}),
        ("transport.get_state", {}, False, {}),
        ("marker.get_all", {}, False, {}),
        ("tempo.list_markers", {}, False, {}),
        ("transport.set_position", {"seconds": 2.5}, True, {}),
        ("transport.set_bpm", {"bpm": 133.0}, True, {}),
        ("marker.add", {"position": 2.25, "name": "ParityNew", "is_region": False}, True, {}),
        ("marker.delete", {"marker_index": 0}, True, {}),
        ("track.get_all", {}, False, {}),
        ("track.set_volume", {"track_index": t0, "volume_db": -5.5}, True, {}),
        ("track.get_info", {"track_index": t0}, False, {}),
        ("track.get_peak", {"track_index": t0}, False, {}),
        ("track.get_state_chunk", {"track_index": t0}, False, {}),
        ("track.rename", {"track_index": t0, "name": "Parity Renamed"}, True, {}),
        ("track.set_pan", {"track_index": t0, "pan": 0.4}, True, {}),
        ("track.set_mute", {"track_index": t0, "mute": True}, True, {}),
        ("track.set_solo", {"track_index": t0, "solo": True}, True, {}),
        ("track.set_record_arm", {"track_index": t0, "arm": True}, True, {}),
        ("track.set_color", {"track_index": t0, "r": 10, "g": 200, "b": 30}, True, {}),
        ("track.select", {"track_index": t0, "selected": True, "exclusive": True}, True, {}),
        ("track.set_input", {"track_index": t0, "input_index": 2}, True, {}),
        ("track.set_master_send", {"track_index": t0, "enabled": False}, True, {}),
        ("track.set_phase", {"track_index": t0, "invert": True}, True, {}),
        ("track.set_channels", {"track_index": t0, "channels": 4}, True, {}),
        ("track.set_width", {"track_index": t0, "width": 0.5}, True, {}),
        ("track.set_automation_mode", {"track_index": t0, "mode": 2}, True, {}),
        ("track.set_folder", {"track_index": t0, "folder_depth": 1}, True, {}),
        ("track.clear_peak_indicators", {}, True, {}),
        ("selection.get_selected_tracks", {}, False, {}),
        ("selection.get_selected_items", {}, False, {}),
        ("selection.select_all_tracks", {}, True, {}),
        ("selection.deselect_all_tracks", {}, True, {}),
        ("selection.select_all_items", {}, True, {}),
        ("selection.deselect_all_items", {}, True, {}),
        ("selection.get_time", {}, False, {}),
        ("selection.set_time", {"start": 1.0, "end": 2.2}, True, {}),
        ("selection.set_loop", {"start": 1.5, "end": 3.5}, True, {}),
        ("transport.play", {}, True, {"ignore": ["position", "cursor_position", "play_position"]}),
        ("transport.pause", {}, True, {"ignore": ["position", "cursor_position"]}),
        ("transport.stop", {}, True, {}),
        ("transport.set_playrate", {"rate": 1.25}, True, {}),
        ("transport.set_time_signature", {"numerator": 3, "denominator": 4}, True, {}),
        ("project.get_notes", {}, False, {}),
        ("item.get_all", {"track_index": -1, "max_results": 50}, False, {}),
        ("item.get_info", {"item_index": a_item}, False, {}),
        ("item.set_volume", {"item_index": a_item, "volume_db": -2.5}, True, {}),
        ("item.set_mute", {"item_index": a_item, "mute": True}, True, {}),
        ("item.set_fade", {"item_index": a_item, "fade_in": 0.05, "fade_out": 0.08}, True, {}),
        ("item.set_length", {"item_index": a_item, "length": 1.5}, True, {}),
        ("item.move", {"item_index": a_item, "new_position": 2.75}, True, {}),
        ("item.delete", {"item_index": a_item}, True, {}),
        ("item.select", {"item_index": a_item, "selected": True, "exclusive": True}, True, {}),
        ("item.take_list", {"item_index": a_item}, False, {}),
        ("item.take_set_active", {"item_index": a_item, "take_index": 1}, True, {}),
        ("send.get_all", {"track_index": t0}, False, {}),
        ("send.remove", {"track_index": t0, "send_index": 0}, True, {}),
        ("send.set_volume", {"track_index": t0, "send_index": 0, "volume_db": -9.0}, True, {}),
        ("send.set_mute", {"track_index": t0, "send_index": 0, "mute": True}, True, {}),
        ("send.set_pan", {"track_index": t0, "send_index": 0, "pan": -0.3}, True, {}),
        ("send.set_midi_channel", {
            "track_index": t0, "send_index": 0, "midi_source_channel": 1, "midi_dest_channel": 2,
        }, True, {}),
        ("send.set_channels", {"track_index": t0, "send_index": 0, "src_chan": 0, "dest_chan": 2}, True, {}),
        ("fx.get_chain", {"track_index": t0}, False, {}),
        ("fx.get_params", {"track_index": t0, "fx_index": 0, "max_results": 8}, False, {}),
        ("fx.get_preset", {"track_index": t0, "fx_index": 0}, False, {}),
        ("fx.get_instrument", {"track_index": t0 + 3}, False, {}),
        ("fx.enable", {"track_index": t0, "fx_index": 0}, True, {}),
        ("fx.disable", {"track_index": t0, "fx_index": 0}, True, {}),
        ("fx.navigate_preset", {"track_index": t0, "fx_index": 0, "direction": 1}, True, {}),
        ("fx.move", {"track_index": t0, "fx_index": 0, "new_index": 1}, True, {}),
        ("fx.rename", {"track_index": t0, "fx_index": 0, "new_name": "ParityFXName"}, True, {}),
        ("midi.get_notes", {"item_index": m_item, "max_results": 50}, False, {}),
        ("midi.count_events", {"item_index": m_item}, False, {}),
        ("midi.get_note_names", {"item_index": m_item}, False, {}),
        ("midi.list_inputs", {}, False, {}),
        ("midi.insert_note", {
            "item_index": m_item, "track_index": t0 + 3, "channel": 0, "pitch": 70, "velocity": 90,
            "start_position": 3.2, "end_position": 3.45,
        }, True, {}),
        ("midi.insert_cc", {
            "item_index": m_item, "track_index": t0 + 3, "channel": 0, "cc_number": 10,
            "cc_value": 64, "position": 1.4,
        }, True, {}),
        ("midi.set_note", {
            "item_index": m_item, "track_index": t0 + 3, "note_index": 0, "velocity": 111, "pitch": 61,
        }, True, {}),
        ("midi.delete_note", {"item_index": m_item, "track_index": t0 + 3, "note_index": 0}, True, {}),
        ("midi.select_notes", {"item_index": m_item, "select_all": True}, True, {}),
        ("midi.delete_all_notes", {"item_index": m_item, "track_index": t0 + 3}, True, {}),
        ("midi.sort", {"item_index": m_item, "track_index": t0 + 3}, True, {}),
        ("midi.insert_program_change", {
            "item_index": m_item, "track_index": t0 + 3, "channel": 0, "program": 12, "position": 0.8,
        }, True, {}),
        ("marker.go_to", {"marker_index": 0}, True, {}),
        ("view.zoom", {"mode": "project"}, True, {}),
        ("item.split", {"item_index": a_item, "position": 1.8}, True, {"ignore": ["guid"]}),
        ("item.move_to_track", {"item_index": a_item, "dest_track_index": t0 + 1}, True, {}),
        ("track.get_instruments", {}, False, {}),
        ("take_fx.get_list", {"item_index": a_item}, False, {}),
        ("take_fx.get_params", {"item_index": a_item, "fx_index": 0, "max_results": 6}, False, {}),
        ("take_fx.add", {"item_index": a_item, "fx_name": "ReaGate"}, True, {}),
        ("take_fx.remove", {"item_index": a_item, "fx_index": 1}, True, {}),
        ("take_fx.set_enabled", {"item_index": a_item, "fx_index": 0, "enabled": False}, True, {}),
        ("take_fx.set_param", {
            "item_index": a_item, "fx_index": 0, "param_index": 0, "value": 0.4,
        }, True, {"ignore": ["fx_index", "index"]}),
        ("reaper.api_list", {"method": "GetPlayState", "limit": 2}, False, {}),
        ("reaper.api_call", {"method": "GetPlayState", "args": []}, False, {}),
        ("config.list_keys", {"search": "splash", "limit": 5, "include_current": True}, False, {}),
        ("config.backups", {"limit": 3}, False, {}),
    ]


PARITY_STATE_LUA = r"""
local tracks = {}
for i = 0, reaper.CountTracks(0) - 1 do
  local tr = reaper.GetTrack(0, i)
  local _, name = reaper.GetTrackName(tr)
  tracks[#tracks+1] = {
    n = name, v = reaper.GetMediaTrackInfo_Value(tr, "D_VOL"),
    p = reaper.GetMediaTrackInfo_Value(tr, "D_PAN"), m = reaper.GetMediaTrackInfo_Value(tr, "B_MUTE"),
    s = reaper.GetMediaTrackInfo_Value(tr, "I_SOLO"), a = reaper.GetMediaTrackInfo_Value(tr, "I_RECARM"),
    col = reaper.GetMediaTrackInfo_Value(tr, "I_COLOR"), ch = reaper.GetMediaTrackInfo_Value(tr, "I_NCHAN"),
    f = reaper.GetMediaTrackInfo_Value(tr, "I_FOLDERDEPTH"), w = reaper.GetMediaTrackInfo_Value(tr, "I_WIDTH"),
    ph = reaper.GetMediaTrackInfo_Value(tr, "B_PHASE"), inp = reaper.GetMediaTrackInfo_Value(tr, "I_INPUT"),
    ms = reaper.GetMediaTrackInfo_Value(tr, "B_MAINSEND"), au = reaper.GetMediaTrackInfo_Value(tr, "I_AUTOMODE"),
    sel = reaper.IsTrackSelected(tr), fx = reaper.TrackFX_GetCount(tr),
  }
end
local items = {}
for i = 0, reaper.CountMediaItems(0) - 1 do
  local it = reaper.GetMediaItem(0, i)
  local tk = reaper.GetActiveTake(it)
  items[#items+1] = {
    pos = reaper.GetMediaItemInfo_Value(it, "D_POSITION"), len = reaper.GetMediaItemInfo_Value(it, "D_LENGTH"),
    m = reaper.GetMediaItemInfo_Value(it, "B_MUTE"), v = reaper.GetMediaItemInfo_Value(it, "D_VOL"),
    fi = reaper.GetMediaItemInfo_Value(it, "D_FADEINLEN"), fo = reaper.GetMediaItemInfo_Value(it, "D_FADEOUTLEN"),
    sel = reaper.IsMediaItemSelected(it),
    ti = reaper.GetMediaTrackInfo_Value(reaper.GetMediaItemTrack(it), "IP_TRACKNUMBER") - 1,
    nt = reaper.CountTakes(it), at = tk and reaper.GetMediaItemTakeInfo_Value(tk, "IP_TAKENUMBER") or -1,
    tfx = tk and reaper.TakeFX_GetCount(tk) or 0, tp = tk and reaper.GetMediaItemTakeInfo_Value(tk, "D_PITCH") or 0,
  }
end
local markers = {}
for i = 0, reaper.CountProjectMarkers(0) - 1 do
  local _, isrgn, pos, rgnend, name, num = reaper.EnumProjectMarkers3(0, i)
  markers[#markers+1] = {r = isrgn and 1 or 0, p = pos, e = rgnend, n = name, num = num}
end
local sends = {}
local tr0 = reaper.GetTrack(0, %d)
if tr0 then
  for i = 0, reaper.GetTrackNumSends(tr0, 0) - 1 do
    sends[#sends+1] = {
      v = reaper.GetTrackSendInfo_Value(tr0, 0, i, "D_VOL"), p = reaper.GetTrackSendInfo_Value(tr0, 0, i, "D_PAN"),
      m = reaper.GetTrackSendInfo_Value(tr0, 0, i, "B_MUTE"), sc = reaper.GetTrackSendInfo_Value(tr0, 0, i, "I_SRCCHAN"),
      dc = reaper.GetTrackSendInfo_Value(tr0, 0, i, "I_DSTCHAN"), mc = reaper.GetTrackSendInfo_Value(tr0, 0, i, "I_MIDIFLAGS"),
    }
  end
end
local midi_hash = 0
for i = 0, reaper.CountMediaItems(0) - 1 do
  local tk = reaper.GetActiveTake(reaper.GetMediaItem(0, i))
  if tk and reaper.TakeIsMIDI(tk) then
    local _, cnt, cc, sy = reaper.MIDI_CountEvts(tk)
    local nsum = 0
    for n = 0, cnt - 1 do
      local _, _, _, sp, ep, _, pi, ve = reaper.MIDI_GetNote(tk, n)
      nsum = nsum + pi * 3 + math.floor(sp) + math.floor(ep) + ve
    end
    midi_hash = midi_hash + cnt * 100000 + cc * 1000 + sy * 10 + nsum
  end
end
local _, play_state = reaper.GetPlayState()
return { tracks = tracks, items = items, markers = markers, sends = sends, midi_hash = midi_hash,
  bpm = reaper.Master_GetTempo(), playrate = reaper.Master_GetPlayRate(0), ps = play_state }
"""


def run_eel2_lua_parity(e2e: Any, c: Any) -> dict[str, Any]:
    """Run 100 native EEL2 commands on BOTH adapters from identical saved .rpp snapshots and compare results + state."""
    describe_tools(c, ["project_save_as", "script_run"])
    tone_wav = e2e.work / "parity_tone.wav"
    write_tone_wav(tone_wav, seconds=3.0, freq=220.0, gain=0.32, stereo=True)

    setup_lua = f"""
    local sr_wav = [[{tone_wav.as_posix()}]]
    local base = reaper.CountTracks(0)
    for k = 0, 3 do reaper.InsertTrackAtIndex(base + k, true) end
    local tr0, tr1, tr2, tr3 = reaper.GetTrack(0, base), reaper.GetTrack(0, base+1), reaper.GetTrack(0, base+2), reaper.GetTrack(0, base+3)
    reaper.GetSetMediaTrackInfo_String(tr0, "P_NAME", "Parity Src", true)
    reaper.GetSetMediaTrackInfo_String(tr1, "P_NAME", "Parity Dest", true)
    reaper.GetSetMediaTrackInfo_String(tr2, "P_NAME", "Parity Bus", true)
    reaper.GetSetMediaTrackInfo_String(tr3, "P_NAME", "Parity MIDI", true)
    reaper.SetMediaTrackInfo_Value(tr0, "D_VOL", 0.70794578)
    reaper.SetMediaTrackInfo_Value(tr0, "D_PAN", -0.25)
    reaper.SetMediaTrackInfo_Value(tr0, "I_COLOR", reaper.ColorToNative(120, 80, 40) | 16777216)
    local item = reaper.AddMediaItemToTrack(tr0)
    local tk1 = reaper.AddTakeToMediaItem(item)
    reaper.SetMediaItemTake_Source(tk1, reaper.PCM_Source_CreateFromFile(sr_wav))
    reaper.SetMediaItemInfo_Value(item, "D_POSITION", 1.0)
    reaper.SetMediaItemInfo_Value(item, "D_LENGTH", 2.0)
    local tk2 = reaper.AddTakeToMediaItem(item)
    reaper.SetMediaItemTake_Source(tk2, reaper.PCM_Source_CreateFromFile(sr_wav))
    reaper.GetSetMediaItemTakeInfo_String(tk1, "P_NAME", "Take One", true)
    reaper.GetSetMediaItemTakeInfo_String(tk2, "P_NAME", "Take Two", true)
    reaper.SetActiveTake(tk1)
    local tfx1 = reaper.TakeFX_AddByName(tk1, "VST: ReaEQ (Cockos)", -1)
    local tfx2 = reaper.TakeFX_AddByName(tk1, "VST: ReaDelay (Cockos)", -1)
    local trfx1 = reaper.TrackFX_AddByName(tr0, "VST: ReaEQ (Cockos)", false, -1)
    local trfx2 = reaper.TrackFX_AddByName(tr0, "VST: ReaComp (Cockos)", false, -1)
    local send_idx = reaper.CreateTrackSend(tr0, tr2)
    reaper.SetTrackSendInfo_Value(tr0, 0, send_idx, "D_VOL", 0.5)
    local inst_name = ""
    for _, nm in ipairs({{"VSTi: ReaSynth (Cockos)", "ReaSynth", "VST: ReaSynth (Cockos)"}}) do
      local idx = reaper.TrackFX_AddByName(tr3, nm, false, -1)
      if idx >= 0 then inst_name = nm break end
    end
    local mitem = reaper.CreateNewMIDIItemInProj(tr3, 0.5, 4.5, false)
    local mtake = reaper.GetActiveTake(mitem)
    for n, p in ipairs({{60, 64, 67, 72}}) do
      local ppq1 = reaper.MIDI_GetPPQPosFromProjTime(mtake, 0.5 + n * 0.4)
      local ppq2 = reaper.MIDI_GetPPQPosFromProjTime(mtake, 0.5 + n * 0.4 + 0.25)
      reaper.MIDI_InsertNote(mtake, false, false, ppq1, ppq2, 0, p, 100, false)
    end
    local pcc = reaper.MIDI_GetPPQPosFromProjTime(mtake, 0.5)
    reaper.MIDI_InsertCC(mtake, false, false, pcc, 176, 0, 7, 100)
    reaper.AddProjectMarker2(0, false, 0.5, 0, "MarkA", 1, 0)
    reaper.AddProjectMarker2(0, false, 3.0, 0, "MarkB", 2, 0)
    reaper.AddProjectMarker2(0, true, 4.0, 6.0, "RegA", 3, 0)
    reaper.SetCurrentBPM(0, 120, false)
    reaper.GetSet_LoopTimeRange(true, false, 0.25, 1.75, false)
    reaper.GetSet_LoopTimeRange(true, true, 0.5, 2.5, false)
    reaper.SetEditCurPos(1.25, false, false)
    reaper.GetSetProjectNotes(0, true, "E2E parity notes")
    local audio_gi, midi_gi = -1, -1
    for i = 0, reaper.CountMediaItems(0) - 1 do
      local it = reaper.GetMediaItem(0, i)
      if it == item then audio_gi = i end
      if it == mitem then midi_gi = i end
    end
    return {{base = base, audio_gi = audio_gi, midi_gi = midi_gi, tfx1 = tfx1, tfx2 = tfx2, trfx1 = trfx1, trfx2 = trfx2, inst_name = inst_name}}
    """
    info = e2e.run_lua(c, setup_lua)
    require(isinstance(info, dict) and info.get("audio_gi", -1) >= 0 and info.get("midi_gi", -1) >= 0,
            f"parity fixture setup failed: {info}")
    base = int(info["base"])
    t0 = base
    a_item = int(info["audio_gi"])
    m_item = int(info["midi_gi"])

    rpp_a = (e2e.work / "parity_fixture_a.rpp").as_posix()
    rpp_b = (e2e.work / "parity_fixture_b.rpp").as_posix()
    sv, _ = e2e.call_meta(c, "project_save_as", {"path": rpp_a})
    require(sv.get("success") is True, f"parity fixture save failed: {sv}")
    shutil.copyfile(rpp_a, rpp_b)
    rel_paths = [rpp_a, rpp_b]
    rel_idx = [0]

    def state() -> Any:
        return e2e.run_lua(c, PARITY_STATE_LUA % base, timeout=40)

    baseline: list[Any] = [None]

    def reload_fixture() -> None:
        # Main_openProject on the ALREADY active file path only activates its tab in REAPER without
        # re-reading from disk; alternating two byte-identical .rpp files forces a real disk reload.
        # Open is also verified against the baseline oracle snapshot before returning.
        last_err: Any = None
        for attempt in range(4):
            rel_idx[0] ^= 1
            target = rel_paths[rel_idx[0]]
            tname = target.split("/")[-1]
            body, _ = e2e.call_meta(c, "script_run", {
                "code": f'reaper.Main_OnCommand(1016, 0); reaper.Main_openProject("noprompt:{target}"); return true',
                "suppress_undo": True, "timeout_seconds": 30,
            }, timeout=45)
            require(body.get("success") is True, f"fixture reload script_run failed: {body}")
            deadline = time.time() + 10.0
            while time.time() < deadline:
                st = state()
                cur_fn = e2e.run_lua(c, 'local _, fn = reaper.EnumProjects(-1, ""); return tostring(fn or "")', timeout=20)
                if str(cur_fn).lower().replace("\\", "/").endswith(tname.lower()):
                    if baseline[0] is None or not diff_values(st, baseline[0]):
                        if baseline[0] is None:
                            baseline[0] = st
                        return
                    last_err = diff_values(st, baseline[0])
                time.sleep(0.1)
        raise RuntimeError(f"fixture reload did not settle to baseline after 4 attempts: {last_err}")

    cases = _parity_cases(t0, a_item, m_item)
    case_cmds = [row[0] for row in cases]
    require(len(case_cmds) == len(set(case_cmds)), f"duplicate bridge commands in parity cases: {len(case_cmds) - len(set(case_cmds))}")
    native_set = native_eel2_commands()
    tested_set = set(case_cmds)
    skip_set = set(PARITY_SKIPS)
    require(not (tested_set & skip_set), f"commands both tested and skipped: {tested_set & skip_set}")
    require(tested_set | skip_set == native_set,
            f"parity matrix partition mismatch vs EEL2_NATIVE_COMMANDS: missing={sorted(native_set - (tested_set | skip_set))} unknown={sorted((tested_set | skip_set) - native_set)}")
    require(len(tested_set) >= 100, f"expected at least 100 native EEL2 commands in parity matrix, got {len(tested_set)}")

    mismatches: list[dict[str, Any]] = []
    failures: list[dict[str, Any]] = []
    matched = 0
    t_start = time.time()
    try:
        reload_fixture()
        for cmd, args, mutating, opts in cases:
            try:
                ignore = set(opts.get("ignore", []))
                optional = set(PARITY_OPTIONAL_KEYS) | set(opts.get("optional", []))
                reload_fixture()
                rl = bridge_direct_call(e2e, "lua", cmd, args, timeout=25)
                st_l = state() if mutating else None
                reload_fixture()
                re_ = bridge_direct_call(e2e, "eel2", cmd, args, timeout=25)
                st_e = state() if mutating else None
                if cmd in ("transport.play", "transport.pause"):
                    bridge_direct_call(e2e, "lua", "transport.stop", {})
                    bridge_direct_call(e2e, "eel2", "transport.stop", {})
                if not rl.get("ok"):
                    failures.append({"command": cmd, "side": "lua", "error": rl.get("error")})
                    continue
                if not re_.get("ok"):
                    failures.append({"command": cmd, "side": "eel2", "error": re_.get("error")})
                    continue
                eng_l, eng_e = rl.get("engine"), re_.get("engine")
                pair_diffs: list[str] = []
                if eng_l not in (None, "lua") or eng_e not in (None, "eel2"):
                    pair_diffs.append(f"bridge engine field mismatch: lua_resp={eng_l} eel2_resp={eng_e}")
                mode = opts.get("mode")
                if mode == "capabilities":
                    for side, r in (("lua", rl), ("eel2", re_)):
                        d = r.get("data") or {}
                        cmds_list = d.get("commands") or []
                        require(isinstance(cmds_list, list) and len(cmds_list) > 0 and int(d.get("command_count", 0)) > 0,
                                f"bridge.capabilities returned empty commands on {side}: {str(d)[:200]}")
                elif mode == "nonempty":
                    require(rl.get("data") is not None and re_.get("data") is not None,
                            f"{cmd} returned null data")
                else:
                    d_l = normalize_parity(rl.get("data"), ignore)
                    d_e = normalize_parity(re_.get("data"), ignore)
                    pair_diffs.extend(diff_values(d_l, d_e, optional=optional))
                if mutating:
                    pair_diffs.extend(diff_values(st_l, st_e, path="$.state"))
                if pair_diffs:
                    mismatches.append({"command": cmd, "diffs": pair_diffs[:8]})
                else:
                    matched += 1
            except Exception as exc:
                failures.append({"command": cmd, "side": "harness", "error": str(exc)[:600]})
        require(
            not failures and not mismatches,
            f"Lua/EEL2 parity failed: matched={matched}/{len(cases)}; failures={json.dumps(failures[:6], ensure_ascii=False)}; mismatches={json.dumps(mismatches[:8], ensure_ascii=False)}",
        )
        return {
            "native_commands_total": len(native_set),
            "tested_parity_commands": len(cases),
            "exact_matches": matched,
            "documented_skips": PARITY_SKIPS,
            "elapsed_seconds": round(time.time() - t_start, 1),
        }
    finally:
        try:
            bridge_direct_call(e2e, "lua", "transport.stop", {}, timeout=5)
        except Exception:
            pass
        safe_delete_tracks(e2e, c, "Parity ")
        # Leave active project clean and unplaying for subsequent checks.
        try:
            e2e.run_lua(c, "reaper.Main_OnCommand(1016, 0); return true", timeout=15)
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Field-bug regression groups on stock REAPER (no commercial VST required)
# ---------------------------------------------------------------------------

REG_RENDER_TOOLS = [
    "item_insert_media", "render_project", "render_stems", "project_save_as",
]


def run_render_format_regressions(e2e: Any, c: Any) -> dict[str, Any]:
    """#34 render_project format overrides & #37 render_stems parity verified against on-disk RIFF headers and peaks."""
    describe_tools(c, REG_RENDER_TOOLS)
    wav_in = e2e.work / "reg_tone.wav"
    write_tone_wav(wav_in, seconds=2.0, gain=0.5)
    ti = int(e2e.run_lua(c, f"""
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    local tr = reaper.GetTrack(0, base)
    reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E Reg R Source", true)
    local src = reaper.PCM_Source_CreateFromFile([[{wav_in.as_posix()}]])
    local it = reaper.AddMediaItemToTrack(tr)
    local tk = reaper.AddTakeToMediaItem(it)
    reaper.SetMediaItemTake_Source(tk, src)
    reaper.SetMediaItemInfo_Value(it, "D_POSITION", 0.0)
    reaper.SetMediaItemInfo_Value(it, "D_LENGTH", reaper.GetMediaSourceLength(src))
    return base
    """))
    try:
        masters: dict[str, Any] = {}
        # int24 first, then float32: float32 must switch away from non-float project render config (#34).
        for label, extra, etag, ebits in [
            ("int24", {"sample_format": "int24", "bit_depth": 24}, 1, 24),
            ("int16", {"sample_format": "int16", "bit_depth": 16}, 1, 16),
            ("float32", {"sample_format": "float32"}, 3, 32),
        ]:
            out_p = e2e.work / f"reg_master_{label}.wav"
            body, err = e2e.call_meta(c, "render_project", {
                "output_path": out_p.as_posix(), "start_time": 0.0, "end_time": 1.2,
                "format": "wav", "overwrite": True, "preserve_dirty": False, **extra,
            }, timeout=120)
            require(not err and body.get("success") is True, f"render_project {label} failed: {str(body)[:600]}")
            info = wav_info(out_p)
            require(info["tag"] == etag and info["bits"] == ebits,
                    f"#34 render_project {label} RIFF mismatch: {info} (want tag={etag} bits={ebits})")
            require(info["peak_linear"] > 0.1, f"render_project {label} rendered silence: {info}")
            require((body.get("data") or {}).get("format_matches_requested") is True,
                    f"render_project {label} format_matches_requested false: {body.get('data')}")
            masters[label] = {"riff_tag_bits": [info["tag"], info["bits"]], "peak_dbfs": info["peak_dbfs"]}

        stems_info: dict[str, Any] = {}
        for label, extra, etag, ebits in [
            ("float32", {"sample_format": "float32"}, 3, 32),
            ("int24", {"sample_format": "int24", "bit_depth": 24}, 1, 24),
        ]:
            sdir = e2e.work / f"reg_stems_{label}"
            sb, serr = e2e.call_meta(c, "render_stems", {
                "output_folder": sdir.as_posix(), "track_indices": [ti], "start_time": 0.0, "end_time": 1.0,
                "format": "wav", "overwrite": True, **extra,
            }, timeout=120)
            require(not serr and sb.get("success") is True, f"#37 render_stems {label} failed: {str(sb)[:600]}")
            sd = sb.get("data") or {}
            files = sd.get("files") or sd.get("stems") or []
            require(len(files) >= 1 and files[0].get("file"), f"render_stems {label} missing files: {sd}")
            sinfo = wav_info(files[0]["file"])
            require(sinfo["tag"] == etag and sinfo["bits"] == ebits and sinfo["peak_linear"] > 0.05,
                    f"#37 render_stems {label} on-disk RIFF mismatch: {sinfo}")
            require(sd.get("render_format_effective"), f"#37 render_stems missing render_format_effective: {list(sd.keys())}")
            if "format_matches_requested" in sd:
                require(sd["format_matches_requested"] is True, f"render_stems {label} format_matches_requested false: {sd.get('render_format_effective')}")
            stems_info[label] = {"riff_tag_bits": [sinfo["tag"], sinfo["bits"]], "peak_dbfs": sinfo["peak_dbfs"]}

        saved, serr = e2e.call_meta(c, "project_save_as", {"path": (e2e.work / "reg_pd.rpp").as_posix()})
        require(saved.get("success") is True, f"project_save_as before preserve_dirty failed: {saved}")
        pd, _ = e2e.call_meta(c, "render_project", {
            "output_path": (e2e.work / "reg_master_pd.wav").as_posix(), "start_time": 0.0, "end_time": 0.5,
            "format": "wav", "sample_format": "int24", "overwrite": True, "preserve_dirty": True,
        }, timeout=120)
        require(pd.get("success") is True, f"preserve_dirty render failed: {pd}")
        live_dirty = int(e2e.run_lua(c, "return reaper.IsProjectDirty(0)"))
        require((pd.get("data") or {}).get("dirty_after") == 0 and live_dirty == 0,
                f"preserve_dirty from clean state left project dirty: reported={(pd.get('data') or {}).get('dirty_after')} live={live_dirty}")

        return {"track_index": ti, "masters": masters, "stems": stems_info, "preserve_dirty_clean": True}
    finally:
        safe_delete_tracks(e2e, c, "E2E Reg R")


def run_return_render_regression(e2e: Any, c: Any) -> dict[str, Any]:
    """#24 render_project(track_indices=[send-fed return track]) must keep send feed alive (Solo-In-Place) and restore mutes/solos."""
    describe_tools(c, ["render_project"])
    wav_in = e2e.work / "reg_return_feed.wav"
    write_tone_wav(wav_in, seconds=2.0, freq=330.0, gain=0.5)
    info = e2e.run_lua(c, f"""
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    local feeder = reaper.GetTrack(0, base)
    reaper.GetSetMediaTrackInfo_String(feeder, "P_NAME", "E2E Reg Return Feeder", true)
    local it = reaper.AddMediaItemToTrack(feeder)
    local tk = reaper.AddTakeToMediaItem(it)
    reaper.SetMediaItemTake_Source(tk, reaper.PCM_Source_CreateFromFile([[{wav_in.as_posix()}]]))
    reaper.SetMediaItemInfo_Value(it, "D_POSITION", 0.0)
    reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 1.5)
    reaper.SetMediaTrackInfo_Value(feeder, "B_MAINSEND", 0)
    reaper.InsertTrackAtIndex(base + 1, true)
    local bus = reaper.GetTrack(0, base + 1)
    reaper.GetSetMediaTrackInfo_String(bus, "P_NAME", "E2E Reg Return Bus", true)
    local si = reaper.CreateTrackSend(feeder, bus)
    reaper.SetTrackSendInfo_Value(feeder, 0, si, "D_VOL", 1.0)
    reaper.InsertTrackAtIndex(base + 2, true)
    local other = reaper.GetTrack(0, base + 2)
    reaper.GetSetMediaTrackInfo_String(other, "P_NAME", "E2E Reg Return Other", true)
    reaper.SetMediaTrackInfo_Value(other, "B_MUTE", 1)
    local before = {{}}
    for i = 0, reaper.CountTracks(0) - 1 do
      local t = reaper.GetTrack(0, i)
      before[tostring(i)] = {{m = reaper.GetMediaTrackInfo_Value(t, "B_MUTE"), s = reaper.GetMediaTrackInfo_Value(t, "I_SOLO")}}
    end
    return {{feeder = base, bus = base + 1, before = before}}
    """)
    try:
        bus_ti = int(info["bus"])
        out_p = e2e.work / "reg_return_only.wav"
        rr, rr_err = e2e.call_meta(c, "render_project", {
            "track_indices": [bus_ti], "start_time": 0.0, "end_time": 1.5,
            "output_path": out_p.as_posix(), "format": "wav", "sample_format": "float32", "overwrite": True,
        }, timeout=120)
        require(not rr_err and rr.get("success") is True, f"return render failed: {str(rr)[:600]}")
        rinfo = wav_info(out_p)
        require(rinfo["peak_linear"] > 0.05 and (rr.get("data") or {}).get("silent") is not True,
                f"#24 regression: return render silent or peak mismatch: file={rinfo} reported_silent={(rr.get('data') or {}).get('silent')}")
        after = e2e.run_lua(c, """
        local out = {}
        for i = 0, reaper.CountTracks(0) - 1 do
          local t = reaper.GetTrack(0, i)
          out[tostring(i)] = {m = reaper.GetMediaTrackInfo_Value(t, "B_MUTE"), s = reaper.GetMediaTrackInfo_Value(t, "I_SOLO")}
        end
        return out
        """)
        require(after == info["before"], f"mute/solo states not restored after track_indices render: before={info['before']} after={after}")
        return {"return_peak_dbfs": rinfo["peak_dbfs"], "mutes_and_solos_restored": True}
    finally:
        safe_delete_tracks(e2e, c, "E2E Reg Return")


def run_chunk_utf8_regressions(e2e: Any, c: Any) -> dict[str, Any]:
    """#33 non-UTF-8 bytes never break bridge JSON transport (no outbox orphans/timeouts) + #35 chunk/state round-trip."""
    describe_tools(c, ["fx_export_state", "fx_import_state", "fx_set_chunk", "script_run"])
    ti = int(e2e.run_lua(c, """
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    local tr = reaper.GetTrack(0, base)
    reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E Reg Chunk Track", true)
    local fi = reaper.TrackFX_AddByName(tr, "VST: ReaEQ (Cockos)", false, -1)
    reaper.TrackFX_SetParamNormalized(tr, fi, 0, 0.73)
    reaper.TrackFX_SetParamNormalized(tr, fi, 1, 0.61)
    return base
    """))
    try:
        # Non-UTF-8 raw Lua bytes returned through bridge JSON response (exact transport mechanism of #33).
        u8_b, u8_err = e2e.call_meta(c, "script_run", {
            "code": "return {bin = string.char(0xB1, 0xC7, 0x80, 0xFE, 0x41)}", "timeout_seconds": 10,
        }, timeout=20)
        require(not u8_err and u8_b.get("success") is True,
                f"#33 non-UTF-8 script return caused bridge transport failure: {str(u8_b)[:500]}")

        exp_b, exp_err = e2e.call_meta(c, "fx_export_state", {"track_index": ti, "fx_index": 0}, timeout=30)
        require(not exp_err and exp_b.get("success") is True, f"fx_export_state failed/timed out: {str(exp_b)[:500]}")
        ed = exp_b.get("data") or {}
        require(isinstance(ed.get("param_values"), list) and len(ed["param_values"]) > 0 and isinstance(ed.get("chunk"), str),
                f"fx_export_state missing chunk/param_values: {list(ed.keys())}")

        # Round-trip via state object on fx_import_state.
        e2e.run_lua(c, f"local tr = reaper.GetTrack(0, {ti}); reaper.TrackFX_SetParamNormalized(tr, 0, 0, 0.11); return true")
        imp1, _ = e2e.call_meta(c, "fx_import_state", {
            "track_index": ti, "fx_index": 0, "state": ed, "verify_mode": "auto",
        }, timeout=60)
        require(imp1.get("success") is True and (imp1.get("data") or {}).get("verified") is True,
                f"fx_import_state(state) failed verification: {str(imp1)[:600]}")

        # Byte-exact base64 path via fx_set_chunk after perturbing params again.
        b64 = base64.b64encode(ed["chunk"].encode("utf-8")).decode("ascii")
        e2e.run_lua(c, f"local tr = reaper.GetTrack(0, {ti}); reaper.TrackFX_SetParamNormalized(tr, 0, 0, 0.22); return true")
        set_c, _ = e2e.call_meta(c, "fx_set_chunk", {
            "track_index": ti, "fx_index": 0, "chunk_base64": b64, "expected_params": ed["param_values"],
        }, timeout=60)
        scd = set_c.get("data") or {}
        require(set_c.get("success") is True and scd.get("verified") is True and scd.get("params_mismatched_count") == 0,
                f"fx_set_chunk(chunk_base64) failed param verification: {str(set_c)[:600]}")

        norm_now = e2e.run_lua(c, f"local tr = reaper.GetTrack(0, {ti}); return {{reaper.TrackFX_GetParamNormalized(tr, 0, 0), reaper.TrackFX_GetParamNormalized(tr, 0, 1)}}")
        require(abs(float(norm_now[0]) - 0.73) < 0.02 and abs(float(norm_now[1]) - 0.61) < 0.02,
                f"chunk round-trip did not restore FX params: {norm_now}")
        outbox_leftovers = list((e2e.bridge_root / "outbox").glob("*.json"))
        require(len(outbox_leftovers) == 0, f"orphan response files left in bridge outbox after chunk/non-UTF-8 calls: {len(outbox_leftovers)}")
        return {
            "non_utf8_string_transport_ok": True, "state_verified": True,
            "chunk_base64_params_mismatched": scd.get("params_mismatched_count"),
            "restored_normalized_params": norm_now, "outbox_orphans": 0,
        }
    finally:
        safe_delete_tracks(e2e, c, "E2E Reg Chunk")


def run_script_run_failure_regressions(e2e: Any, c: Any) -> dict[str, Any]:
    """#29 script_run failure safety: mode-0 InsertMedia blocked pre-effect, warnings/output preserved on error, atomic_undo rollback."""
    describe_tools(c, ["script_run"])
    wav_in = e2e.work / "reg_srun_tone.wav"
    write_tone_wav(wav_in, seconds=0.5, gain=0.3, stereo=False)
    try:
        srun_ti = int(e2e.run_lua(c, """
        local base = reaper.CountTracks(0)
        reaper.InsertTrackAtIndex(base, true)
        local tr = reaper.GetTrack(0, base)
        reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E Reg SRun Track", true)
        return base
        """))
        ic0 = int(e2e.run_lua(c, "return reaper.CountMediaItems(0)"))

        blk_b, _ = e2e.call_meta(c, "script_run", {
            "code": f'reaper.SetOnlyTrackSelected(reaper.GetTrack(0, {srun_ti})); local r = reaper.InsertMedia([[{wav_in.as_posix()}]], 0); reaper.SetMediaItemInfo_Value(r, "D_POSITION", 0.0); return r',
            "atomic_undo": True, "timeout_seconds": 20,
        }, timeout=40)
        blk_err = blk_b.get("error") or {}
        ic_after_block = int(e2e.run_lua(c, "return reaper.CountMediaItems(0)"))
        require(blk_b.get("success") is False and blk_err.get("code") == "ACTION_BLOCKED",
                f"InsertMedia mode 0 must fail with ACTION_BLOCKED: {str(blk_b)[:500]}")
        require(ic_after_block == ic0, f"blocked InsertMedia left orphan items: {ic0} -> {ic_after_block}")

        mb, _ = e2e.call_meta(c, "script_run", {
            "code": "reaper.Main_OnCommand(40860, 0)", "timeout_seconds": 20,
        }, timeout=40)
        me = mb.get("error") or {}
        md = me.get("details") or {}
        warnings = md.get("warnings") or me.get("warnings") or []
        blocked = md.get("blocked_actions") or me.get("blocked_actions") or []
        require(mb.get("success") is False and me.get("code") == "ACTION_BLOCKED" and len(warnings) >= 1 and len(blocked) >= 1,
                f"ACTION_BLOCKED error dropped warnings/blocked_actions (#29): code={me.get('code')} details_keys={list(md.keys())}")

        # Atomic rollback on runtime error mid-edit: inserted track + item rolled back, output kept, no bogus rollback warning.
        tc_before = int(e2e.run_lua(c, "return reaper.CountTracks(0)"))
        ic_before = int(e2e.run_lua(c, "return reaper.CountMediaItems(0)"))
        fb, _ = e2e.call_meta(c, "script_run", {
            "code": f'print("E2E_ATOMIC_STEP_OUTPUT"); local tr = reaper.GetTrack(0, {srun_ti}); reaper.AddMediaItemToTrack(tr); reaper.InsertTrackAtIndex({tc_before}, true); error("E2E boom after insert", 0)',
            "atomic_undo": True, "timeout_seconds": 20,
        }, timeout=40)
        fe = fb.get("error") or {}
        fd = fe.get("details") or {}
        rolled = fe.get("rolled_back", fd.get("rolled_back"))
        rb_warn = fe.get("rollback_warning", fd.get("rollback_warning"))
        tc_after = int(e2e.run_lua(c, "return reaper.CountTracks(0)"))
        ic_after = int(e2e.run_lua(c, "return reaper.CountMediaItems(0)"))
        require(fb.get("success") is False and rolled is True, f"atomic_undo did not report rolled_back=true: {str(fb)[:500]}")
        require(tc_after == tc_before and ic_after == ic_before,
                f"atomic_undo did not restore track/item counts: tracks {tc_before}->{tc_after} items {ic_before}->{ic_after}")
        require(rb_warn is None,
                f"successful atomic_undo produced bogus rollback_warning: {rb_warn!r}")
        out_tail = str(fd.get("output_tail") or fe.get("output_tail") or "")
        require("E2E_ATOMIC_STEP_OUTPUT" in out_tail,
                f"script_run error dropped captured output (#29): output_tail={out_tail!r} details_keys={list(fd.keys())}")

        pb, _ = e2e.call_meta(c, "script_run", {
            "code": 'print("E2E_NONATOMIC_OUT"); error("E2E non-atomic", 0)', "timeout_seconds": 20,
        }, timeout=40)
        pe = pb.get("error") or {}
        pd = pe.get("details") or {}
        require(pb.get("success") is False and ("partial_effects" in pd or "partial_effects" in pe),
                f"non-atomic script_run failure must report partial_effects: {str(pb)[:500]}")

        return {
            "insert_media_mode0_blocked_action": blk_err.get("code"),
            "warnings_preserved_count": len(warnings),
            "blocked_actions_preserved": len(blocked),
            "atomic_rollback_restored_counts": True,
            "atomic_rollback_warning_absent": True,
            "output_tail_preserved": True,
        }
    finally:
        safe_delete_tracks(e2e, c, "E2E Reg SRun")


def run_fx_band_and_envelope_regressions(e2e: Any, c: Any) -> dict[str, Any]:
    """#25 fx_eq_set_band band_index=0 no extra band; #21 non-linear FX envelope PT; #38 envelope_evaluate PT domain."""
    describe_tools(c, [
        "fx_eq_set_band", "fx_envelope_set_points", "fx_envelope_evaluate",
        "envelope_batch_apply", "envelope_get_points", "envelope_evaluate",
    ])
    ti = int(e2e.run_lua(c, """
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    local tr = reaper.GetTrack(0, base)
    reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E Reg EQ Env Track", true)
    local fi = reaper.TrackFX_AddByName(tr, "VST: ReaEQ (Cockos)", false, -1)
    return base
    """))

    def eq_snapshot() -> dict[str, Any]:
        return e2e.run_lua(c, f"""
        local tr = reaper.GetTrack(0, {ti})
        local nparam = reaper.TrackFX_GetNumParams(tr, 0)
        local enabled = 0
        local en_list = {{}}
        for i = 0, 7 do
          local ok, v = reaper.TrackFX_GetNamedConfigParm(tr, 0, "BANDENABLED" .. i)
          if ok and v == "1" then enabled = enabled + 1 end
          en_list[#en_list+1] = tostring(ok and v or "?")
        end
        return {{nparam = nparam, enabled = enabled, en_list = en_list}}
        """)

    try:
        before_eq = eq_snapshot()
        require(before_eq["nparam"] >= 19, f"expected ReaEQ default param layout (>=19 params), got {before_eq}")
        for selector_key in ("band_index", "band"):
            eq_b, eq_err = e2e.call_meta(c, "fx_eq_set_band", {
                "track_index": ti, "fx_index": 0, selector_key: 0, "band_type": "High Shelf",
                "freq_hz": 6500.0, "gain_db": 2.5, "bw_octaves": 0.8, "enabled": True,
            }, timeout=40)
            require(not eq_err and eq_b.get("success") is True, f"fx_eq_set_band ({selector_key}=0) failed: {str(eq_b)[:500]}")
            after_eq = eq_snapshot()
            require(after_eq["nparam"] == before_eq["nparam"] and after_eq["enabled"] == before_eq["enabled"]
                    and after_eq["en_list"][5] == before_eq["en_list"][5],
                    f"#25 fx_eq_set_band ({selector_key}=0) changed band count/params: before={before_eq} after={after_eq}")

        # #21: ReaEQ param 4 (band gain) has nonlinear PT (norm 0.5 -> raw PT 0.25, not min+0.5*(max-min)).
        native_raw = e2e.run_lua(c, f"""
        local tr = reaper.GetTrack(0, {ti})
        reaper.TrackFX_SetParamNormalized(tr, 0, 4, 0.5)
        local raw_v = reaper.TrackFX_GetParam(tr, 0, 4)
        return {{raw = raw_v}}
        """)
        native_pt = float(native_raw["raw"])
        fes, _ = e2e.call_meta(c, "fx_envelope_set_points", {
            "track_index": ti, "fx_index": 0, "param": 4,
            "points": [{"time": 0.0, "normalized_value": 0.5}, {"time": 2.0, "normalized_value": 0.5}],
            "replace_in_range": True, "active": True,
        }, timeout=60)
        require(fes.get("success") is True and (fes.get("data") or {}).get("verified") is True,
                f"#21 fx_envelope_set_points failed/non-verified: {str(fes)[:700]}")
        fee, _ = e2e.call_meta(c, "fx_envelope_evaluate", {
            "track_index": ti, "fx_index": 0, "param": 4, "times": [0.0, 1.0, 2.0],
        }, timeout=40)
        fee_vals = (fee.get("data") or {}).get("values") or []
        require(fee.get("success") is True and len(fee_vals) == 3, f"fx_envelope_evaluate failed: {fee}")
        pts = [float(v["pt_value"]) for v in fee_vals]
        require(abs(pts[0] - native_pt) < 1e-3 and max(pts) - min(pts) < 1e-3,
                f"#21 envelope PT differs from native nonlinear PT at norm 0.5: env_pts={pts} native_pt={native_pt}")
        require(str(fee_vals[0].get("formatted_value") or "").strip() != "",
                f"fx_envelope_evaluate missing formatted_value: {fee_vals[0]}")

        # #38: Volume track envelope evaluate returns same PT linear-amplitude domain as write/read (not 663x scaled).
        target_amp = 0.84139514
        env_b, _ = e2e.call_meta(c, "envelope_batch_apply", {
            "writes": [{"track_index": ti, "envelope_name": "Volume", "points": [
                {"time": 0.0, "value": target_amp}, {"time": 2.0, "value": target_amp},
            ]}],
        }, timeout=40)
        require(env_b.get("success") is True, f"envelope_batch_apply failed: {env_b}")
        egp, _ = e2e.call_meta(c, "envelope_get_points", {
            "track_index": ti, "envelope_name": "Volume", "max_results": 20,
        })
        gp_pts = (egp.get("data") or {}).get("points") or []
        require(len(gp_pts) >= 2 and abs(float(gp_pts[0]["value"]) - target_amp) < 1e-4,
                f"envelope_get_points value mismatch: {egp}")
        ev_b, _ = e2e.call_meta(c, "envelope_evaluate", {
            "track_index": ti, "envelope_name": "Volume", "times": [0.0, 1.0, 2.0],
        }, timeout=40)
        ev_d = ev_b.get("data") or {}
        ev_vals = ev_d.get("values") or []
        expected_db = 20.0 * math.log10(target_amp)
        require(ev_b.get("success") is True and len(ev_vals) == 3, f"envelope_evaluate failed: {ev_b}")
        for row in ev_vals:
            require(abs(float(row["value"]) - target_amp) < 0.005 and abs(float(row["value_db"]) - expected_db) < 0.1,
                    f"#38 envelope_evaluate value not in PT domain: {row} (expected ~{target_amp} / {expected_db:.2f} dB)")

        return {
            "fx_eq_extra_band_regression_absent": True,
            "fx_env_norm05_native_pt": native_pt, "fx_env_norm05_eval_pt": pts[0],
            "track_env_eval_value": ev_vals[0]["value"], "track_env_eval_value_db": ev_vals[0]["value_db"],
            "track_env_scaling_mode": ev_d.get("scaling_mode"),
        }
    finally:
        safe_delete_tracks(e2e, c, "E2E Reg EQ Env")


# ---------------------------------------------------------------------------
# End-to-end agent journeys (MCP domain tools only for workflow steps)
# ---------------------------------------------------------------------------

def run_journey_mix_fx_envelope_render(e2e: Any, c: Any) -> dict[str, Any]:
    """Journey 1: create track -> insert media -> add/tune EQ -> write volume envelope -> render proves envelope audio effect."""
    describe_tools(c, [
        "track_create", "item_insert_media", "fx_add", "fx_eq_set_band",
        "envelope_batch_apply", "envelope_evaluate", "render_project",
    ])
    wav1 = e2e.work / "j1_tone.wav"
    write_tone_wav(wav1, seconds=2.0, freq=330.0, gain=0.5)
    try:
        b1, _ = e2e.call_meta(c, "track_create", {"name": "E2E J1 Mix", "index": -1})
        require(b1.get("success") is True, f"J1 track_create failed: {b1}")
        ti1 = int(b1["data"]["index"])
        ib, _ = e2e.call_meta(c, "item_insert_media", {"track_index": ti1, "path": wav1.as_posix(), "position": 0.0})
        require(ib.get("success") is True, f"J1 item_insert_media failed: {ib}")
        fa, _ = e2e.call_meta(c, "fx_add", {"track_index": ti1, "fx_name": "ReaEQ"})
        require(fa.get("success") is True, f"J1 fx_add ReaEQ failed: {fa}")
        eb, _ = e2e.call_meta(c, "fx_eq_set_band", {"track_index": ti1, "fx_index": 0, "band": 1, "gain_db": 2.0})
        require(eb.get("success") is True, f"J1 fx_eq_set_band failed: {eb}")

        env1, _ = e2e.call_meta(c, "envelope_batch_apply", {
            "writes": [{"track_index": ti1, "envelope_name": "Volume", "points": [{"time": 0.0, "value": 1.0}, {"time": 2.0, "value": 1.0}]}],
        })
        require(env1.get("success") is True, f"J1 baseline envelope failed: {env1}")
        p_base = e2e.work / "j1_env1.wav"
        r1, _ = e2e.call_meta(c, "render_project", {
            "output_path": p_base.as_posix(), "track_indices": [ti1], "start_time": 0.0, "end_time": 1.5,
            "format": "wav", "sample_format": "float32", "overwrite": True,
        }, timeout=120)
        require(r1.get("success") is True, f"J1 baseline render failed: {r1}")
        w1 = wav_info(p_base)

        env2, _ = e2e.call_meta(c, "envelope_batch_apply", {
            "writes": [{"track_index": ti1, "envelope_name": "Volume", "clear_existing_in_range": True,
                        "points": [{"time": 0.0, "value": 0.5}, {"time": 2.0, "value": 0.5}]}],
        })
        require(env2.get("success") is True, f"J1 half-gain envelope failed: {env2}")
        ev_b, _ = e2e.call_meta(c, "envelope_evaluate", {"track_index": ti1, "envelope_name": "Volume", "times": [0.25, 0.75]})
        ev_vals = (ev_b.get("data") or {}).get("values") or []
        require(len(ev_vals) == 2 and all(abs(float(v["value"]) - 0.5) < 1e-3 for v in ev_vals),
                f"J1 envelope_evaluate mismatch: {ev_b}")

        p_half = e2e.work / "j1_env05.wav"
        r2, _ = e2e.call_meta(c, "render_project", {
            "output_path": p_half.as_posix(), "track_indices": [ti1], "start_time": 0.0, "end_time": 1.5,
            "format": "wav", "sample_format": "float32", "overwrite": True,
        }, timeout=120)
        require(r2.get("success") is True, f"J1 half-gain render failed: {r2}")
        w2 = wav_info(p_half)
        drop_db = float(w1["peak_dbfs"]) - float(w2["peak_dbfs"])
        require(abs(drop_db - 6.0206) < 0.8,
                f"J1 expected ~6.02 dB render peak drop from 0.5 envelope, got {drop_db}: {w1} -> {w2}")
        return {"track_index": ti1, "peak_dbfs_before": w1["peak_dbfs"], "peak_dbfs_half_env": w2["peak_dbfs"], "drop_db": round(drop_db, 2)}
    finally:
        safe_delete_tracks(e2e, c, "E2E J1")


def run_journey_save_close_reopen_freeze(e2e: Any, c: Any) -> dict[str, Any]:
    """Journey 2: build track/FX/param/envelope -> save .rpp -> close tab -> reopen -> readback all -> freeze/unfreeze."""
    describe_tools(c, [
        "track_create", "track_read", "item_insert_media", "fx_add", "fx_get_params", "fx_set_param",
        "envelope_batch_apply", "envelope_get_points", "project_save_as", "project_close",
        "project_open", "track_freeze", "track_unfreeze",
    ])
    wav1 = e2e.work / "j2_tone.wav"
    write_tone_wav(wav1, seconds=2.0, freq=260.0, gain=0.5)
    try:
        b2, _ = e2e.call_meta(c, "track_create", {"name": "E2E J2 Persist", "index": -1})
        require(b2.get("success") is True, f"J2 track_create failed: {b2}")
        ti2 = int(b2["data"]["index"])
        ib2, _ = e2e.call_meta(c, "item_insert_media", {"track_index": ti2, "path": wav1.as_posix(), "position": 1.0})
        require(ib2.get("success") is True, f"J2 item insert failed: {ib2}")
        fa2, _ = e2e.call_meta(c, "fx_add", {"track_index": ti2, "fx_name": "ReaComp"})
        require(fa2.get("success") is True, f"J2 fx_add ReaComp failed: {fa2}")
        gp, _ = e2e.call_meta(c, "fx_get_params", {"track_index": ti2, "fx_index": 0, "max_results": 40})
        plist = (gp.get("data") or {}).get("params") or []
        require(len(plist) > 0, f"J2 ReaComp params empty: {gp}")
        p_idx = int(plist[0]["index"])
        cur_n = float(plist[0]["normalized_value"])
        target_n = round(min(0.95, cur_n + 0.17), 4)
        sp, _ = e2e.call_meta(c, "fx_set_param", {
            "track_index": ti2, "fx_index": 0, "param": p_idx, "normalized_value": target_n,
        })
        require(sp.get("success") is True, f"J2 fx_set_param failed: {sp}")
        e2 = e2e.call_meta(c, "envelope_batch_apply", {
            "writes": [{"track_index": ti2, "envelope_name": "Volume", "points": [{"time": 0.0, "value": 0.7}, {"time": 3.0, "value": 0.7}]}],
        })[0]
        require(e2.get("success") is True, f"J2 envelope write failed: {e2}")

        rpp2 = (e2e.work / "j2_persist.rpp").as_posix()
        sv2, _ = e2e.call_meta(c, "project_save_as", {"path": rpp2})
        require(sv2.get("success") is True, f"J2 project_save_as failed: {sv2}")

        # Mutate live state after saving so successful reload from disk must restore saved values.
        e2e.run_lua(c, f"local tr = reaper.GetTrack(0, {ti2}); reaper.SetMediaTrackInfo_Value(tr, 'D_VOL', 0.1); reaper.TrackFX_SetParamNormalized(tr, 0, {p_idx}, 0.05); return true")
        tab_idx = int(e2e.run_lua(c, "local act = reaper.EnumProjects(-1, ''); for i = 0, 63 do local p = reaper.EnumProjects(i, ''); if not p then break end; if p == act then return i end end; return -1"))
        require(tab_idx >= 0, "could not resolve active project tab_index for project_close")
        cl, _ = e2e.call_meta(c, "project_close", {"tab_index": tab_idx, "on_unsaved_changes": "discard"}, timeout=60)
        require(cl.get("success") is True, f"J2 project_close failed: {cl}")
        # Last-tab close is scheduled deferred by design; give it a tick and confirm bridges still respond.
        time.sleep(0.8)
        e2e.run_lua(c, "return true", timeout=20)

        op, _ = e2e.call_meta(c, "project_open", {"path": rpp2, "on_unsaved_changes": "discard"}, timeout=90)
        require(op.get("success") is True, f"J2 project_open failed: {op}")

        tl, _ = e2e.call_meta(c, "track_read", {"action": "list"})
        tlist = (tl.get("data") or {}).get("tracks") or []
        found = [t for t in tlist if t.get("name") == "E2E J2 Persist"]
        require(len(found) == 1, f"reopened project missing persisted track 'E2E J2 Persist': {len(tlist)} tracks")
        ri = int(found[0].get("index", found[0].get("track_index")))
        items_r = int(e2e.run_lua(c, f"return reaper.CountTrackMediaItems(reaper.GetTrack(0, {ri}))"))
        gp_after, _ = e2e.call_meta(c, "fx_get_params", {"track_index": ri, "fx_index": 0, "param": p_idx})
        params_a = (gp_after.get("data") or {}).get("params") or []
        got_n = float(params_a[0]["normalized_value"]) if params_a else None
        egp, _ = e2e.call_meta(c, "envelope_get_points", {"track_index": ri, "envelope_name": "Volume", "max_results": 20})
        pts = (egp.get("data") or {}).get("points") or []
        require(items_r == 1, f"reopened item count mismatch: {items_r}")
        require(got_n is not None and abs(got_n - target_n) < 0.01,
                f"reopened FX param mismatch: expected {target_n} got {got_n}")
        require(len(pts) >= 2 and abs(float(pts[0]["value"]) - 0.7) < 1e-3, f"reopened envelope points mismatch: {egp}")

        frz, _ = e2e.call_meta(c, "track_freeze", {"track_index": ri, "allow_disk_write": True}, timeout=180)
        require(frz.get("success") is True and (frz.get("data") or {}).get("verified") is True,
                f"J2 freeze after reopen failed: {str(frz)[:600]}")
        unf, _ = e2e.call_meta(c, "track_unfreeze", {"track_index": ri}, timeout=120)
        require(unf.get("success") is True, f"J2 unfreeze after reopen failed: {str(unf)[:400]}")
        fc_end = int(e2e.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {ri}), 'I_FREEZECOUNT')"))
        require(fc_end == 0, f"I_FREEZECOUNT not 0 after unfreeze: {fc_end}")
        return {"reopened_track_index": ri, "fx_param_restored": round(got_n, 4), "envelope_points": len(pts), "freeze_unfreeze_verified": True}
    finally:
        # Track indices changed after reopen; match by prefix across all tracks.
        safe_delete_tracks(e2e, c, "E2E J2")


def run_journey_midi_vsti_stem_render(e2e: Any, c: Any) -> dict[str, Any]:
    """Journey 3: MIDI .mid file -> domain insert -> notes readback -> ReaSynth VSTi -> stem render produces non-silent audio."""
    describe_tools(c, ["track_create", "item_insert_midi_file", "midi_get_notes", "fx_add", "render_stems"])
    mid_path = e2e.work / "j3_notes.mid"
    write_midi_file(mid_path)
    try:
        b3, _ = e2e.call_meta(c, "track_create", {"name": "E2E J3 Synth", "index": -1})
        require(b3.get("success") is True, f"J3 track_create failed: {b3}")
        ti3 = int(b3["data"]["index"])
        im_b, _ = e2e.call_meta(c, "item_insert_midi_file", {
            "track_index": ti3, "midi_path": mid_path.as_posix(), "position": 0.0, "length": 2.0,
        }, timeout=60)
        require(im_b.get("success") is True, f"J3 item_insert_midi_file failed: {im_b}")
        imd = im_b.get("data") or {}
        gi3 = imd.get("item_index")
        if gi3 is None:
            gi3 = int(e2e.run_lua(c, f"local tr = reaper.GetTrack(0, {ti3}); local it = reaper.GetTrackMediaItem(tr, 0); for i = 0, reaper.CountMediaItems(0) - 1 do if reaper.GetMediaItem(0, i) == it then return i end end; return -1"))
        notes_b, _ = e2e.call_meta(c, "midi_get_notes", {"item_index": int(gi3), "max_results": 50})
        nd = notes_b.get("data") or {}
        notes = nd.get("notes") or []
        note_cnt = len(notes) if notes else int(nd.get("count", 0))
        require(notes_b.get("success") is True and note_cnt == 4, f"J3 expected 4 MIDI notes back, got {str(notes_b)[:600]}")

        inst_b, _ = e2e.call_meta(c, "fx_add", {"track_index": ti3, "fx_name": "ReaSynth"})
        require(inst_b.get("success") is True, f"J3 fx_add ReaSynth failed: {inst_b}")
        st3_b, _ = e2e.call_meta(c, "render_stems", {
            "output_folder": (e2e.work / "j3_stems").as_posix(), "track_indices": [ti3],
            "start_time": 0.0, "end_time": 1.5, "sample_format": "float32", "format": "wav", "overwrite": True,
        }, timeout=120)
        require(st3_b.get("success") is True, f"J3 render_stems synth failed: {str(st3_b)[:600]}")
        sfiles = (st3_b.get("data") or {}).get("files") or []
        require(len(sfiles) >= 1 and sfiles[0].get("file"), f"J3 no stem files: {st3_b}")
        w3 = wav_info(sfiles[0]["file"])
        require(w3["peak_linear"] > 0.01, f"J3 ReaSynth rendered silence from MIDI: {w3} stem_info={sfiles[0]}")
        return {"midi_notes_readback": note_cnt, "vsti_fx_name": (inst_b.get("data") or {}).get("fx_name"), "stem_peak_dbfs": w3["peak_dbfs"]}
    finally:
        safe_delete_tracks(e2e, c, "E2E J3")


# ---------------------------------------------------------------------------
# Opt-in commercial VST field regressions (--include-vst on a machine with plugins)
# ---------------------------------------------------------------------------

def run_vst_plugin_regressions(e2e: Any, c: Any, fx_name_filters: list[str]) -> dict[str, Any]:
    """Run field regressions (#19/#30/#33/#35/#36 param round-trip, UTF-8/base64 chunk, envelope lifecycle) on requested FX plugins."""
    describe_tools(c, [
        "item_insert_media", "fx_add", "fx_get_params", "fx_set_param",
        "fx_export_state", "fx_import_state", "fx_envelope_set_points",
        "fx_envelope_evaluate", "fx_envelope_delete",
    ])
    wav_in = e2e.work / "vst_check_tone.wav"
    write_tone_wav(wav_in, seconds=2.0, gain=0.4)
    per_plugin: dict[str, Any] = {}
    try:
        for flt in fx_name_filters:
            flt_clean = flt.strip()
            require(bool(flt_clean), "empty FX name filter passed to --vst-fx-name")
            c_alias = int(e2e.run_lua(c, """
            local base = reaper.CountTracks(0)
            reaper.InsertTrackAtIndex(base, true)
            local tr = reaper.GetTrack(0, base)
            reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E VST " .. tostring(base), true)
            return base
            """))
            try:
                ib, _ = e2e.call_meta(c, "item_insert_media", {"track_index": c_alias, "path": wav_in.as_posix(), "position": 0.0})
                require(ib.get("success") is True, f"[{flt_clean}] item_insert_media failed: {str(ib)[:400]}")
                fa, _ = e2e.call_meta(c, "fx_add", {"track_index": c_alias, "fx_name": flt_clean}, timeout=120)
                require(fa.get("success") is True and (fa.get("data") or {}).get("fx_index") is not None,
                        f"[{flt_clean}] fx_add failed (is the VST installed and licensed in this REAPER install?): {str(fa)[:600]}")
                fx_index = int(fa["data"]["fx_index"])
                fx_full_name = (fa.get("data") or {}).get("fx_name") or flt_clean

                gp, _ = e2e.call_meta(c, "fx_get_params", {"track_index": c_alias, "fx_index": fx_index, "max_results": 120}, timeout=60)
                params = (gp.get("data") or {}).get("params") or []
                candidates = [p for p in params if isinstance(p.get("normalized_value"), (int, float))]
                require(candidates, f"[{flt_clean}] fx_get_params returned no numeric normalized params: {str(gp)[:400]}")
                preferred = [p for p in candidates if any(k in str(p.get("name", "")).lower() for k in ("gain", "threshold", "mix"))]
                chosen = preferred[0] if preferred else candidates[0]
                p_idx = int(chosen["index"])
                norm0 = float(chosen["normalized_value"])
                target_n = round(min(0.95, norm0 + 0.08) if norm0 < 0.85 else max(0.05, norm0 - 0.08), 4)

                sp, _ = e2e.call_meta(c, "fx_set_param", {
                    "track_index": c_alias, "fx_index": fx_index, "param": p_idx, "normalized_value": target_n,
                }, timeout=120)
                require(sp.get("success") is True and (sp.get("data") or {}).get("verified") is True,
                        f"[{flt_clean}] fx_set_param round-trip not verified (#19/#30/#36): {str(sp)[:600]}")

                exp, _ = e2e.call_meta(c, "fx_export_state", {"track_index": c_alias, "fx_index": fx_index}, timeout=30)
                require(exp.get("success") is True, f"[{flt_clean}] fx_export_state timed out or failed (#33): {str(exp)[:500]}")
                ed = exp.get("data") or {}
                if ed.get("chunk_non_utf8"):
                    cb64 = ed.get("chunk_base64")
                    require(isinstance(cb64, str) and len(cb64) > 20 and base64.b64decode(cb64),
                            f"[{flt_clean}] chunk_non_utf8=true but chunk_base64 missing/undecodable")

                # Perturb parameter, then restore full state via export object.
                pert = round(0.05 if target_n > 0.5 else 0.95, 4)
                e2e.call_meta(c, "fx_set_param", {
                    "track_index": c_alias, "fx_index": fx_index, "param": p_idx,
                    "normalized_value": pert, "verify_readback": False,
                }, timeout=60)
                imp, _ = e2e.call_meta(c, "fx_import_state", {
                    "track_index": c_alias, "fx_index": fx_index, "state": ed, "verify_mode": "auto",
                }, timeout=120)
                require(imp.get("success") is True and (imp.get("data") or {}).get("verified") is True,
                        f"[{flt_clean}] fx_import_state(state) did not verify (#33/#35): {str(imp)[:600]}")

                fes, _ = e2e.call_meta(c, "fx_envelope_set_points", {
                    "track_index": c_alias, "fx_index": fx_index, "param": p_idx,
                    "points": [{"time": 0.0, "normalized_value": target_n}, {"time": 1.0, "normalized_value": target_n}],
                    "replace_in_range": True, "active": True, "verify_audio": False,
                }, timeout=60)
                require(fes.get("success") is True, f"[{flt_clean}] fx_envelope_set_points failed: {str(fes)[:500]}")
                fee, _ = e2e.call_meta(c, "fx_envelope_evaluate", {
                    "track_index": c_alias, "fx_index": fx_index, "param": p_idx, "times": [0.0, 0.5, 1.0],
                }, timeout=60)
                require(fee.get("success") is True and len((fee.get("data") or {}).get("values") or []) == 3,
                        f"[{flt_clean}] fx_envelope_evaluate failed: {str(fee)[:500]}")
                fed, _ = e2e.call_meta(c, "fx_envelope_delete", {
                    "track_index": c_alias, "fx_index": fx_index, "param": p_idx,
                }, timeout=60)
                require(fed.get("success") is True, f"[{flt_clean}] fx_envelope_delete cleanup failed: {str(fed)[:500]}")

                outbox_leftovers = list((e2e.bridge_root / "outbox").glob("*.json"))
                require(len(outbox_leftovers) == 0, f"[{flt_clean}] orphan outbox files after chunk calls: {len(outbox_leftovers)}")
                per_plugin[flt_clean] = {
                    "resolved_fx_name": fx_full_name, "tested_param_index": p_idx,
                    "param_name": chosen.get("name"), "set_param_verified": True,
                    "import_state_verified": True, "chunk_non_utf8": bool(ed.get("chunk_non_utf8")),
                    "envelope_lifecycle_ok": True,
                }
            except Exception:
                safe_delete_tracks(e2e, c, "E2E VST ")
                raise
        return {"plugins": per_plugin, "count": len(per_plugin)}
    finally:
        safe_delete_tracks(e2e, c, "E2E VST ")


def _extract_eel_function(source: str, name: str) -> str:
    marker = f"function {name}("
    start = source.find(marker)
    require(start >= 0, f"EEL2 function {name} not found in bridge source")
    nxt = source.find("\nfunction ", start + len(marker))
    body = source[start:nxt if nxt > 0 else len(source)]
    return body.strip()


def run_eel2_locale_display_regression(e2e: Any, c: Any) -> dict[str, Any]:
    """#39 run the REAL EEL2 emit_display_value_roundtrip source on REAPER's EEL2 VM with decimal-comma strings."""
    eel_src = Path(e2e.eel_script).read_text(encoding="utf-8")
    blocks = [
        _extract_eel_function(eel_src, "norm_minus_str"),
        _extract_eel_function(eel_src, "str_lower_ascii"),
        _extract_eel_function(eel_src, "contains_plain"),
        _extract_eel_function(eel_src, "emit_display_value_roundtrip"),
    ]
    cases: list[tuple[str, Any]] = [
        ("1,50 dB", 1.5), ("0,85", 0.85), ("0,90", 0.9), ("0,71", 0.71),
        ("-1,25 dB", -1.25), ("12,00", 12.0), ("1.50 dB", 1.5),
        ("1,234.56 Hz", 1234.56), ("1.234,56 dB", 1234.56),
        ("-inf", "-inf"), ("Off", "Off"),
    ]
    out_file = e2e.work / "eel_comma_parser_out.txt"
    script_path = e2e.work / "eel_comma_parser_test.eel"
    driver = []
    for disp, _ in cases:
        driver.append(f'strcpy(31010, "{disp}"); emit_display_value_roundtrip(0.0, 31010);')
    script_text = "\n".join([
        "// Standalone live test harness running bridge EEL2 display parser source verbatim.",
        "fp_disp_norm = 0; fp_disp_lc = 0; g_test_fp = 0;",
        f'g_test_fp = fopen("{out_file.as_posix()}", "wb");',
        'function kv_num(k v) ( fprintf(g_test_fp, "N:%.10f\\n", v); );',
        'function kv_str(k s) ( fprintf(g_test_fp, "S:%s\\n", s); );',
        *blocks,
        *driver,
        "fclose(g_test_fp);",
        "return;",
    ]) + "\n"
    script_path.write_text(script_text, encoding="utf-8")

    run_lua_res = e2e.run_lua(c, f"""
    local p = [[{script_path.as_posix()}]]
    local id = reaper.AddRemoveReaScript(true, 0, p, false)
    if not id or id <= 0 then return {{ok = false, id = id}} end
    reaper.Main_OnCommand(id, 0)
    reaper.AddRemoveReaScript(false, 0, p, false)
    return {{ok = true, id = id}}
    """)
    require(run_lua_res.get("ok") is True, f"failed to execute EEL2 comma parser test script: {run_lua_res}")
    require(out_file.is_file(), "EEL2 comma parser test wrote no output file")
    lines = out_file.read_text(encoding="utf-8").splitlines()
    require(len(lines) == len(cases), f"expected {len(cases)} parser output lines, got {len(lines)}: {lines[:5]}")

    mismatches = []
    for (disp, expected), line in zip(cases, lines):
        tag, _, rest = line.partition(":")
        if isinstance(expected, str):
            if tag != "S" or rest != expected:
                mismatches.append({"display": disp, "expected": expected, "got": line})
        else:
            got = float(rest) if tag == "N" and rest else None
            if got is None or abs(got - expected) > 1e-6:
                mismatches.append({"display": disp, "expected": expected, "got": line})
    require(not mismatches, f"#39 EEL2 decimal-comma display parser mismatches: {mismatches}")
    return {"cases_passed": len(cases), "sample": {d: e for d, e in cases[:5]}}


def run_setup_race_regression(e2e: Any, c: Any) -> dict[str, Any]:
    """#40 concurrent setup/reload processes + owner-scoped Lua stop.flag + lock grace during main-thread stall."""
    import concurrent.futures

    def bridge_status() -> dict[str, Any]:
        st, _ = e2e.call_meta(c, "bridge_get_status", {}, timeout=30)
        return st.get("data", st) if isinstance(st, dict) else {}

    def bridges_healthy_and_matched(sd: dict[str, Any]) -> bool:
        return (
            sd.get("lua_adapter_alive") is True
            and sd.get("eel2_adapter_alive") is True
            and sd.get("lua_bridge_identity") == "matched"
            and sd.get("eel2_bridge_identity") == "matched"
        )

    def wait_healthy(seconds: float = 25.0) -> dict[str, Any]:
        deadline = time.time() + seconds
        last: dict[str, Any] = {}
        while time.time() < deadline:
            try:
                last = bridge_status()
                if bridges_healthy_and_matched(last):
                    return last
            except Exception:
                pass
            time.sleep(0.5)
        return last

    require(bridges_healthy_and_matched(wait_healthy()), "precondition: both bridges must start healthy")

    def cli_setup(reload_flag: bool) -> dict[str, Any]:
        args = [
            str(e2e.binary), "setup", "--no-launch", "--no-autostart", "--json",
            "--scripts-dir", str(e2e.scripts),
        ]
        if reload_flag:
            args.append("--reload-stale-bridges")
        env = e2e.child_env()
        env["REAPER_UNIFIED_BRIDGE_DIR"] = str(e2e.bridge_root)
        res = subprocess.run(args, env=env, capture_output=True, text=True, encoding="utf-8", timeout=120)
        require(res.returncode == 0, f"CLI setup failed rc={res.returncode}: {res.stderr[-400:]}")
        return json.loads(res.stdout)

    # 1. 4 concurrent plain setups, then 4 concurrent mixed setup + reload setups across processes.
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        plain_reports = list(pool.map(lambda _: cli_setup(False), range(4)))
    require(all(isinstance(r, dict) for r in plain_reports), "plain CLI setup returned non-JSON reports")

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        futs = [pool.submit(cli_setup, i % 2 == 1) for i in range(4)]
        mixed_reports = [f.result() for f in futs]
    sd_after_cli = wait_healthy()
    require(bridges_healthy_and_matched(sd_after_cli), f"bridges unhealthy/mismatched after concurrent CLI setups: {sd_after_cli}")

    # 2. Concurrent explicit reaper_setup MCP calls from 3 separate MCP stdio clients.
    extra_clients = [e2e.client(), e2e.client()]
    try:
        def mcp_setup(cl: Any) -> dict[str, Any]:
            body, _ = cl.call("reaper_setup", {"launch_reaper": False, "ensure_autostart": False, "dry_run": False}, timeout=120)
            return body
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
            mcp_reports = list(pool.map(mcp_setup, [c, *extra_clients]))
        sd_after_mcp = wait_healthy()
        require(bridges_healthy_and_matched(sd_after_mcp), f"bridges unhealthy after concurrent MCP reaper_setup: {sd_after_mcp}")

        # 3. Lua stop.flag owner scoping live: a stop.flag for another owner must not stop Lua or be consumed.
        lock_path = e2e.bridge_root / "bridge.lock"
        stop_path = e2e.bridge_root / "stop.flag"
        lock_owner_before = json.loads(lock_path.read_text(encoding="utf-8"))["owner"]
        stop_path.write_text("stop:other-lua-generation-owner:12345\n", encoding="utf-8")
        try:
            time.sleep(1.5)
            lhb = e2e.bridge_root / "heartbeat.json"
            hb_age = time.time() - lhb.stat().st_mtime
            require(hb_age < 3.0, f"Lua heartbeat stalled after foreign stop.flag: age={hb_age}")
            require(stop_path.exists(), "Lua bridge consumed a stop.flag targeted at another owner")
            lock_owner_after = json.loads(lock_path.read_text(encoding="utf-8"))["owner"]
            require(lock_owner_after == lock_owner_before, "Lua bridge.lock owner changed under foreign stop.flag")
        finally:
            stop_path.unlink(missing_ok=True)

        # 4. Main-thread stall (6.5s) exceeding 5s heartbeat staleness must NOT cause lock steal / BRIDGE_LOCK_LOST.
        log_path = e2e.bridge_root / "bridge.log"
        def count_lock_lost() -> int:
            if not log_path.exists():
                return 0
            return log_path.read_text(encoding="utf-8", errors="replace").count("BRIDGE_LOCK_LOST")

        lost_before = count_lock_lost()
        stall_holder: dict[str, Any] = {}

        def stall_main_thread() -> None:
            stall_holder["result"] = e2e.call_meta(c, "script_run", {
                "code": "local t = reaper.time_precise(); while reaper.time_precise() - t < 6.5 do end; return true",
                "suppress_undo": True, "timeout_seconds": 15,
            }, timeout=30)

        t_stall = threading.Thread(target=stall_main_thread)
        t_stall.start()
        time.sleep(5.3)  # inside main-thread stall: heartbeat age now exceeds old 5s lock freshness window
        setup_during_stall = e2e.call_meta(
            extra_clients[0], "reaper_setup",
            {"launch_reaper": False, "ensure_autostart": False, "dry_run": False}, timeout=90,
        )[0]
        t_stall.join(timeout=30)
        require(not t_stall.is_alive(), "main-thread stall script_run did not finish")
        sd_after_stall = wait_healthy(seconds=25.0)
        lost_after = count_lock_lost()
        require(bridges_healthy_and_matched(sd_after_stall),
                f"bridges unhealthy after main-thread stall + concurrent setup: {sd_after_stall}")
        require(lost_after == lost_before,
                f"concurrent setup during main-thread stall triggered lock steal ({lost_before} -> {lost_after} BRIDGE_LOCK_LOST)")

        hb1 = (e2e.bridge_root / "heartbeat.json").stat().st_mtime_ns
        ehb1 = (e2e.eel_root / "heartbeat.json").stat().st_mtime_ns
        time.sleep(1.5)
        hb2 = (e2e.bridge_root / "heartbeat.json").stat().st_mtime_ns
        ehb2 = (e2e.eel_root / "heartbeat.json").stat().st_mtime_ns
        require(hb2 > hb1 and ehb2 > ehb1, "heartbeat mtimes not advancing after concurrency checks")

        return {
            "parallel_cli_reports": len(plain_reports) + len(mixed_reports),
            "parallel_mcp_reaper_setup_reports": len(mcp_reports),
            "foreign_stop_flag_ignored": True,
            "main_thread_stall_no_lock_steal": True,
            "both_bridges_matched_and_ticking": True,
            "setup_during_stall_ok": bool(setup_during_stall.get("ok") or (setup_during_stall.get("data") or {}).get("ok")),
        }
    finally:
        for extra in extra_clients:
            try:
                extra.close()
            except Exception:
                pass


def run_setup_render_guard_regression(e2e: Any, c: Any) -> dict[str, Any]:
    """#41 setup never bootstraps during active render/job and --no-startup-auto-setup disables startup auto-setup."""
    import sys

    def process_count() -> int:
        if sys.platform.startswith("linux"):
            cnt = 0
            for p in Path("/proc").iterdir():
                if not p.name.isdigit():
                    continue
                try:
                    if (p / "comm").read_text(encoding="utf-8", errors="replace").strip() == "reaper":
                        cnt += 1
                except Exception:
                    pass
            return cnt
        out = subprocess.run(["tasklist", "/FI", "IMAGENAME eq reaper.exe", "/FO", "CSV", "/NH"], capture_output=True, text=True).stdout
        return sum(1 for line in out.splitlines() if line.lower().startswith('"reaper.exe"'))

    lock_path = e2e.bridge_root / "bridge.lock"
    boot_path = e2e.bridge_root / "bootstrap_start_bridges.lua"
    jobs_dir = e2e.bridge_root / "jobs"
    jobs_dir.mkdir(parents=True, exist_ok=True)
    fake_job = jobs_dir / "e2e41guardjob.json"
    describe_tools(c, ["reaper_setup", "project_get_info"])
    fake_job.write_text(json.dumps({"job_id": "e2e41guardjob", "state": "rendering", "action": "render.stems"}), encoding="utf-8")
    try:
        owner_before = json.loads(lock_path.read_text(encoding="utf-8"))["owner"]
        boot_mtime_before = boot_path.stat().st_mtime_ns if boot_path.exists() else 0
        procs_before = process_count()

        body, is_err = e2e.call_meta(c, "reaper_setup", {"launch_reaper": True, "ensure_autostart": False, "dry_run": False}, timeout=60)
        require(not is_err, f"reaper_setup during active render job must not be MCP isError: {body}")
        require(body.get("skipped") is True and body.get("reason") == "render_or_job_in_progress", f"expected render_or_job_in_progress skip: {body}")
        require(body.get("ok") is False and "e2e41guardjob" in (body.get("active_job_ids") or []), f"expected active_job_ids with ok=false: {body}")

        args = [str(e2e.binary), "setup", "--no-launch", "--json", "--scripts-dir", str(e2e.scripts)]
        env = e2e.child_env()
        env["REAPER_UNIFIED_BRIDGE_DIR"] = str(e2e.bridge_root)
        res = subprocess.run(args, env=env, capture_output=True, text=True, encoding="utf-8", timeout=60)
        require(res.returncode == 0, f"CLI setup rc={res.returncode}: {res.stderr[-300:]}")
        cli_rep = json.loads(res.stdout)
        require(cli_rep.get("skipped") is True and cli_rep.get("reason") == "render_or_job_in_progress", f"CLI setup must also skip during job: {cli_rep}")

        time.sleep(1.2)
        owner_after = json.loads(lock_path.read_text(encoding="utf-8"))["owner"]
        boot_mtime_after = boot_path.stat().st_mtime_ns if boot_path.exists() else 0
        procs_after = process_count()
        require(owner_after == owner_before, "bridge.lock owner changed during active render job setup attempt")
        require(boot_mtime_after == boot_mtime_before, "bootstrap_start_bridges.lua rewritten during active render job")
        require(procs_after == procs_before, f"extra reaper process spawned during render job: {procs_before} -> {procs_after}")
        info = e2e.call_meta(c, "project_get_info", {}, timeout=30)[0]
        require(info.get("success") is True, f"project_get_info broken after guard checks: {info}")
    finally:
        fake_job.unlink(missing_ok=True)

    # --no-startup-auto-setup and REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1 prevent startup auto-setup attempts.
    marker = e2e.bridge_root / "logs" / "last_auto_setup_attempt_ms.txt"
    marker.unlink(missing_ok=True)
    c_no = e2e.client(extra_args=["--no-startup-auto-setup", "--surface", "typed"], env_extra={"STAINLESS_REAPER_MCP_AUTO_SETUP": "true"})
    try:
        b, err = e2e.call_meta(c_no, "project_get_info", {}, timeout=30)
        require(not err and b.get("success") is True, f"server with --no-startup-auto-setup failed project_get_info: {b}")
        time.sleep(1.5)
        require(not marker.exists(), "--no-startup-auto-setup server still ran startup auto-setup (wrote rate-limit marker)")
    finally:
        c_no.close()

    c_env = e2e.client(extra_args=["--surface", "typed"], env_extra={"REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP": "1", "STAINLESS_REAPER_MCP_AUTO_SETUP": "true"})
    try:
        time.sleep(1.5)
        require(not marker.exists(), "REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1 still ran startup auto-setup")
    finally:
        c_env.close()

    # Positive control: default startup auto-setup does write its rate-limit marker.
    c_def = e2e.client(extra_args=["--surface", "typed"], env_extra={"STAINLESS_REAPER_MCP_AUTO_SETUP": "true"})
    try:
        deadline = time.time() + 8
        wrote = False
        while time.time() < deadline:
            if marker.exists():
                wrote = True
                break
            time.sleep(0.1)
        require(wrote, "default startup auto-setup did not run (positive control marker missing)")
    finally:
        c_def.close()

    return {
        "render_job_guard_skipped_mcp_and_cli": True,
        "lock_and_bootstrap_untouched": True,
        "no_extra_reaper_process": True,
        "no_startup_auto_setup_flag_and_env_work": True,
    }


def run_token_economy_live_regressions(e2e: Any, c: Any) -> dict[str, Any]:
    """#42 live field checks: disk FX chunks, fields/compact projections, fx_get_params rows, append tracks, batch MCP names, ReaScript hints, diff_only, journal redaction."""
    prefix = "E2E T42 "
    describe_tools(c, [
        "track_create", "track_read", "fx_add", "fx_get_chunk", "fx_set_chunk", "fx_get_params",
        "send_get_all", "track_batch_configure", "bridge_batch_execute", "script_run",
        "compare_audio_files", "track_job_status",
    ])
    safe_delete_tracks(e2e, c, prefix)
    try:
        created = e2e.run_lua(c, """
        local out = {}
        for _, nm in ipairs({"E2E T42 Main", "E2E T42 Fx"}) do
          reaper.InsertTrackAtIndex(reaper.CountTracks(0), true)
          local ti = reaper.CountTracks(0) - 1
          local tr = reaper.GetTrack(0, ti)
          reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", nm, true)
          out[#out + 1] = ti
        end
        local base = reaper.CountTracks(0) - 2
        local fx = reaper.TrackFX_AddByName(reaper.GetTrack(0, base + 1), "ReaEQ", false, -1)
        return { base = base, fx = fx, ti_fx = base + 1, count_before_append = reaper.CountTracks(0) }
        """)
        require(isinstance(created, dict) and created.get("fx", -1) >= 0, f"T42 fixture failed: {created}")
        ti_fx = int(created["ti_fx"])
        n_before_append = int(created["count_before_append"])

        # 1. fx_get_chunk summary_only and output_path keep 100+KB chunk out of context; chunk_path roundtrips.
        sm, sm_err = e2e.call_meta(c, "fx_get_chunk", {"track_index": ti_fx, "fx_index": 0, "summary_only": True})
        require(not sm_err and sm.get("success") is True, f"fx_get_chunk summary_only failed: {str(sm)[:500]}")
        smd = sm.get("data") or {}
        require(smd.get("chunk") is None and smd.get("chunk_base64") is None, f"summary_only leaked inline chunk: {list(smd.keys())}")
        require(isinstance(smd.get("preview"), str) and isinstance(smd.get("sha256"), str) and len(smd["sha256"]) == 64,
                f"summary_only missing preview/sha256: {smd}")

        chunk_path = e2e.work / "t42_fx_chunk.bin"
        gc, gc_err = e2e.call_meta(c, "fx_get_chunk", {"track_index": ti_fx, "fx_index": 0, "output_path": str(chunk_path)})
        require(not gc_err and gc.get("success") is True, f"fx_get_chunk output_path failed: {str(gc)[:500]}")
        gcd = gc.get("data") or {}
        require(gcd.get("chunk") is None and Path(str(gcd.get("path") or "")).is_file(), f"chunk file not written: {gcd}")
        raw_disk = chunk_path.read_bytes()
        require(len(raw_disk) == int(gcd.get("bytes") or 0) and len(raw_disk) > 100, f"chunk bytes mismatch on disk: {gcd}")
        require(len(json.dumps(gcd)) < 2000, f"output_path data payload not compact: {len(json.dumps(gcd))}")

        sc, sc_err = e2e.call_meta(c, "fx_set_chunk", {"track_index": ti_fx, "fx_index": 0, "chunk_path": str(chunk_path)})
        require(not sc_err and sc.get("success") is True, f"fx_set_chunk chunk_path failed: {str(sc)[:700]}")

        # 2. fx_get_params compact rows and slim default rows.
        gp_c, gp_c_err = e2e.call_meta(c, "fx_get_params", {"track_index": ti_fx, "fx_index": 0, "max_results": 8, "compact": True})
        require(not gp_c_err and gp_c.get("success") is True, f"fx_get_params compact=true rejected: {gp_c}")
        gpd = gp_c.get("data") or {}
        fields = gpd.get("fields")
        rows = gpd.get("rows")
        require(isinstance(fields, list) and fields == ["index", "name", "normalized_value"], f"unexpected compact fields: {gpd}")
        require(isinstance(rows, list) and len(rows) > 0 and all(isinstance(r, list) and len(r) == 3 for r in rows), f"bad compact rows: {rows}")
        require(gpd.get("params") is None and isinstance(gpd.get("returned"), int), f"compact must replace params with rows: {list(gpd.keys())}")

        gp_d, _ = e2e.call_meta(c, "fx_get_params", {"track_index": ti_fx, "fx_index": 0, "max_results": 8})
        d_rows = ((gp_d.get("data") or {}).get("params")) or []
        require(d_rows and all("raw_param_value" not in r for r in d_rows), "default fx_get_params should omit raw_param_value")

        # 3. track_read compact + universal fields projection via reaper_tool_call.
        tr_c, tr_err = e2e.call_meta(c, "track_read", {"action": "list", "compact": True})
        require(not tr_err and tr_c.get("success") is True, f"track_read compact failed: {str(tr_c)[:400]}")
        trow = ((tr_c.get("data") or {}).get("tracks") or [{}])[0]
        require("track_index" in trow and "name" in trow and "color_r" not in trow and "sample_filenames" not in trow,
                f"track_read compact row not flat minimal: {trow}")

        pf, pf_err = e2e.call_meta(c, "track_read", {"action": "list", "fields": ["tracks.name", "tracks.index"]})
        require(not pf_err and pf.get("success") is True, f"universal fields projection failed: {pf}")
        for r in (pf.get("data") or {}).get("tracks") or []:
            require(set(r.keys()) == {"name", "index"}, f"fields allowlist left extra keys: {r}")

        # 4. send_get_all compact + track_indices batch in one call.
        sg, sg_err = e2e.call_meta(c, "send_get_all", {"track_indices": [ti_fx], "compact": True})
        require(not sg_err and sg.get("success") is True, f"send_get_all track_indices failed: {sg}")
        s_tracks = (sg.get("data") or {}).get("tracks") or []
        require(len(s_tracks) == 1 and s_tracks[0].get("track_index") == ti_fx, f"send_get_all batch grouping wrong: {sg}")

        # 5. track_batch_configure append returns exact indices without filler gaps.
        ap, ap_err = e2e.call_meta(c, "track_batch_configure", {
            "append": [{"name": prefix + "App1", "volume_db": -4.0}, {"name": prefix + "App2", "pan": 0.3}],
        })
        require(not ap_err and ap.get("success") is True, f"track_batch_configure append failed: {str(ap)[:700]}")
        apd = ap.get("data") or {}
        require(apd.get("created_track_indices") == [n_before_append, n_before_append + 1],
                f"append created_track_indices wrong (expected {n_before_append},{n_before_append+1}): {apd}")
        native_names = e2e.run_lua(c, f"""
        local _, a = reaper.GetTrackName(reaper.GetTrack(0, {n_before_append}))
        local _, b = reaper.GetTrackName(reaper.GetTrack(0, {n_before_append + 1}))
        return {{ a = a, b = b, n = reaper.CountTracks(0) }}
        """)
        require(native_names.get("a") == prefix + "App1" and native_names.get("b") == prefix + "App2" and native_names.get("n") == n_before_append + 2,
                f"native appended tracks mismatch: {native_names}")

        # 6. bridge_batch_execute auto-resolves MCP-style underscore command names (track_rename -> track.rename).
        bb, bb_err = e2e.call_meta(c, "bridge_batch_execute", {
            "commands": [{"command": "track_rename", "args": {"track_index": ti_fx, "name": prefix + "Renamed"}}],
        })
        require(not bb_err and bb.get("success") is True, f"bridge_batch_execute MCP-name resolve failed: {str(bb)[:700]}")
        rnm = e2e.run_lua(c, f"local _, n = reaper.GetTrackName(reaper.GetTrack(0, {ti_fx})); return n")
        require(rnm == prefix + "Renamed", f"track_rename via batch did not rename track: {rnm}")

        # 7. script_run real Lua bad argument error includes exact ReaScript signature + arg hint.
        sr, sr_err = e2e.call_meta(c, "script_run", {
            "code": f"local tr = reaper.GetTrack(0, {ti_fx}); reaper.RemoveTrackSend(tr, 'bad_type_string', 0); return true",
        }, timeout=60)
        require(sr_err and sr.get("success") is False, f"expected script_run failure on bad RemoveTrackSend arg: {sr}")
        err_obj = sr.get("error") or {}
        sig = err_obj.get("reascript_signature") or (err_obj.get("details") or {}).get("reascript_signature") or ""
        ahint = err_obj.get("argument_hint") or (err_obj.get("details") or {}).get("argument_hint") or ""
        require("RemoveTrackSend(MediaTrack tr" in sig and "category" in ahint, f"missing ReaScript signature/arg hint on real error: {str(sr)[:900]}")

        # 8. compare_audio_files diff_only slim band deltas.
        wa = e2e.work / "t42_a.wav"
        wb = e2e.work / "t42_b.wav"
        write_tone_wav(wa, seconds=2.0, freq=220.0, gain=0.3)
        write_tone_wav(wb, seconds=2.0, freq=220.0, gain=0.45)
        cmp_v, cmp_err = e2e.call_meta(c, "compare_audio_files", {
            "path_a": str(wa), "path_b": str(wb), "compact": True, "diff_only": True,
        })
        require(not cmp_err and cmp_v.get("success") is True, f"compare_audio_files diff_only failed: {str(cmp_v)[:400]}")
        zsub = ((cmp_v.get("data") or {}).get("perceptual_zones") or {}).get("sub") or {}
        require("delta_db" in zsub and "a_dbfs" not in zsub and "a_share_pct" not in zsub, f"diff_only zone still verbose: {zsub}")

        # 9. Journal economy: server_started separated to server_lifecycle.jsonl, large code args redacted.
        pad_code = ("-- padding_line_to_exceed_two_kib_for_redaction_check\n" * 80) + "return 1"
        require(len(pad_code.encode("utf-8")) > 2048, "pad_code must exceed 2 KiB")
        pr, pr_err = e2e.call_meta(c, "script_run", {"code": pad_code}, timeout=30)
        require(not pr_err and pr.get("success") is True, f"padding script_run failed: {str(pr)[:300]}")

        logs_dir = e2e.bridge_root / "logs"
        op_log = logs_dir / "operations.jsonl"
        life_log = logs_dir / "server_lifecycle.jsonl"
        require(op_log.is_file(), f"operations.jsonl missing at {op_log}")
        require(life_log.is_file(), "server_lifecycle.jsonl should exist after server_started events")
        tail_bytes = op_log.read_bytes()[-1024 * 1024:].decode("utf-8", errors="replace").splitlines()
        started_in_tail = 0
        redacted_code_seen = False
        for ln in tail_bytes:
            if not ln.strip():
                continue
            try:
                ev = json.loads(ln)
            except Exception:
                continue
            if ev.get("event") == "server_started":
                started_in_tail += 1
            if ev.get("event") == "operation_started" and ev.get("tool") == "script_run":
                arg_code = ((ev.get("arguments") or {}).get("code"))
                if isinstance(arg_code, dict) and arg_code.get("omitted_bytes"):
                    redacted_code_seen = True
        require(started_in_tail == 0, f"operations.jsonl still contains server_started lifecycle events in tail: {started_in_tail}")
        require(redacted_code_seen, "script_run >2KB code argument was not redacted in operations.jsonl")

        return {
            "chunk_disk_and_summary_modes": True,
            "compact_rows_and_fields_projection": True,
            "append_tracks_indices": apd.get("created_track_indices"),
            "batch_mcp_name_resolved": True,
            "script_run_reascript_signature_live": sig[:110],
            "compare_diff_only": True,
            "journal_redaction_and_lifecycle_split": True,
        }
    finally:
        safe_delete_tracks(e2e, c, prefix)


def run_cli_render_and_offline_mix_live(e2e: Any, c: Any) -> dict[str, Any]:
    """#43 live checks: render_stems manifest, mix_stems_offline cached-stem sum, render_via_cli child render without blocking live bridge, track_job_cancel idempotency."""
    prefix = "E2E R43 "
    describe_tools(c, [
        "render_stems", "render_project", "track_job_status", "track_job_cancel", "mix_stems_offline",
        "render_fx_chain_to_file",
        "project_get_info", "compare_audio_files",
    ])
    safe_delete_tracks(e2e, c, prefix)
    wav_a = e2e.work / "r43_src_a.wav"
    wav_b = e2e.work / "r43_src_b.wav"
    write_tone_wav(wav_a, seconds=4.0, freq=220.0, gain=0.4)
    write_tone_wav(wav_b, seconds=4.0, freq=660.0, gain=0.3)

    bridge_log = e2e.bridge_root / "bridge.log"
    lock_lost_before = bridge_log.read_text(encoding="utf-8", errors="replace").count("BRIDGE_LOCK_LOST") if bridge_log.exists() else 0

    try:
        setup = e2e.run_lua(c, f"""
        local out = {{}}
        local specs = {{
          {{ name = "{prefix}A", path = [[{wav_a.as_posix()}]], freq = 220 }},
          {{ name = "{prefix}B", path = [[{wav_b.as_posix()}]], freq = 660 }},
        }}
        for _, sp in ipairs(specs) do
          reaper.InsertTrackAtIndex(reaper.CountTracks(0), true)
          local ti = reaper.CountTracks(0) - 1
          local tr = reaper.GetTrack(0, ti)
          reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", sp.name, true)
          local it = reaper.AddMediaItemToTrack(tr)
          local tk = reaper.AddTakeToMediaItem(it)
          local src = reaper.PCM_Source_CreateFromFile(sp.path)
          reaper.SetMediaItemTake_Source(tk, src)
          reaper.SetMediaItemInfo_Value(it, "D_POSITION", 0.0)
          reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 3.0)
          out[#out + 1] = ti
        end
        local ret_idx = reaper.CountTracks(0)
        reaper.InsertTrackAtIndex(ret_idx, true)
        local rt = reaper.GetTrack(0, ret_idx)
        reaper.GetSetMediaTrackInfo_String(rt, "P_NAME", "{prefix}Return", true)
        reaper.CreateTrackSend(reaper.GetTrack(0, out[1]), rt)
        return {{ ti_a = out[1], ti_b = out[2], ret_ti = ret_idx }}
        """)
        ti_a, ti_b = int(setup["ti_a"]), int(setup["ti_b"])
        ret_ti = int(setup["ret_ti"])

        # 1. Bridge render_stems produces stems + stem_manifest.json on disk.
        stems_dir = e2e.work / "r43_stems"
        rs, rs_err = e2e.call_meta(c, "render_stems", {
            "output_folder": str(stems_dir), "track_indices": [ti_a, ti_b], "start_time": 0.0, "end_time": 3.0,
            "overwrite": True, "sample_format": "float32",
        }, timeout=120)
        require(not rs_err and rs.get("success") is True, f"render_stems failed: {str(rs)[:800]}")
        manifest_p = (rs.get("data") or {}).get("manifest_path")
        require(manifest_p and Path(str(manifest_p)).is_file(), f"render_stems did not write manifest_path: {str(rs.get('data'))[:500]}")
        manifest = json.loads(Path(str(manifest_p)).read_text(encoding="utf-8"))
        require(len(manifest.get("stems") or []) == 2 and "volume_db" in manifest["stems"][0], f"bad manifest content: {str(manifest)[:500]}")

        # 2. mix_stems_offline: single stem at -6.0206 dB relative has ~half peak of source stem WAV (independent RIFF oracle).
        stem_a_entry = next(s for s in manifest["stems"] if int(s["track_index"]) == ti_a)
        stem_a_info = wav_info(stem_a_entry["file"])
        out_half = e2e.work / "r43_mix_half.wav"
        mx, mx_err = e2e.call_meta(c, "mix_stems_offline", {
            "from_render_dir": str(stems_dir),
            "overrides": [{"track_index": ti_a, "volume_delta_db": -6.020599913279624}, {"track_index": ti_b, "mute": True}],
            "output_wav": str(out_half), "format": "float32", "overwrite": True,
        }, timeout=60)
        require(not mx_err and mx.get("success") is True, f"mix_stems_offline failed: {str(mx)[:800]}")
        require((mx.get("data") or {}).get("source") == "cached_stem_sum", f"missing source cached_stem_sum: {mx}")
        half_info = wav_info(out_half)
        require(half_info["tag"] == 3 and half_info["bits"] == 32, f"float32 header mismatch: {half_info}")
        ratio = (half_info["peak_linear"] / stem_a_info["peak_linear"]) if stem_a_info["peak_linear"] > 0 else 0.0
        require(0.47 <= ratio <= 0.53, f"offline -6.0206 dB gain peak ratio expected ~0.5, got {ratio:.4f} ({stem_a_info} -> {half_info})")
        require(isinstance(((mx.get("data") or {}).get("metrics") or {}).get("integrated_lufs"), (int, float)), "offline metrics integrated_lufs missing")

        # 2b. #58: manifest carries sends; mix_stems_offline v2 guid override + LTI post-fader send bus + variants batch.
        a_entry_m = next(s for s in manifest["stems"] if int(s["track_index"]) == ti_a)
        sends_m = a_entry_m.get("sends")
        require(isinstance(sends_m, list) and any(int(sd.get("dest_track_index", -1)) == ret_ti for sd in sends_m),
                f"manifest source stem ti_a must list sends to return track {ret_ti}: {str(sends_m)[:500]}")
        guid_a = a_entry_m.get("track_guid")
        require(isinstance(guid_a, str) and len(guid_a) > 3, f"manifest track_guid present: {a_entry_m}")
        v_batch, v_batch_err = e2e.call_meta(c, "mix_stems_offline", {
            "from_render_dir": str(stems_dir), "strict_overrides": True, "overwrite": True,
            "output_wav": str(e2e.work / "r43_v58" / "base.wav"),
            "variants": [
                {"label": "base_send", "overrides": [{"track_index": ti_b, "mute": True}]},
                {"label": "up6_send", "overrides": [{"track_index": ti_b, "mute": True}, {"track_guid": guid_a, "volume_delta_db": 6.020599913279624}]},
            ],
            "buses": [{"bus_track_index": ret_ti, "label": "ret_pre_bus", "include_sends": True, "include_metrics": True}],
            "format": "float32", "include_metrics": True,
        }, timeout=60)
        require(not v_batch_err and v_batch.get("success") is True, f"mix_stems_offline variants+buses failed: {str(v_batch)[:1000]}")
        vb_d = v_batch.get("data") or {}
        v_list = vb_d.get("variants") or []
        require(len(v_list) == 2 and (vb_d.get("bus_stems") is None), f"variants envelope shape unexpected: {str(vb_d)[:400]}")
        b0 = (v_list[0].get("bus_stems") or [{}])[0]
        b1 = (v_list[1].get("bus_stems") or [{}])[0]
        require(b0.get("output_wav") and b1.get("output_wav") and Path(b0["output_wav"]).is_file() and Path(b1["output_wav"]).is_file(),
                f"bus_stems WAV outputs must be written per variant: {b0} {b1}")
        pk0 = wav_info(b0["output_wav"])["peak_linear"]
        pk1 = wav_info(b1["output_wav"])["peak_linear"]
        require(pk0 > 1e-4 and 1.95 <= (pk1 / pk0) <= 2.05,
                f"+6.0206 dB source fader delta must double modeled post-fader send bus peak: pk0={pk0} pk1={pk1}")

        # 3. Reference bridge render captured FIRST on steady live audio engine (before any child REAPER opens/closes audio device).
        bridge_out = e2e.work / "r43_bridge_master.wav"
        br, br_err = e2e.call_meta(c, "render_project", {
            "output_path": str(bridge_out), "track_indices": [ti_a], "start_time": 0.2, "end_time": 1.7,
            "sample_format": "float32", "overwrite": True,
        }, timeout=120)
        require(not br_err and br.get("success") is True, f"reference bridge render failed: {str(br)[:600]}")
        binfo = wav_info(bridge_out)
        require(binfo["peak_linear"] > 0.01, f"reference bridge render itself produced silence: {binfo} br_meta={{k: br.get('data', {{}}).get(k) for k in ('peak_dbfs','silent','render_wall_seconds')}}")

        # Bridge reference renders for routing checks are captured BEFORE any child REAPER opens/closes audio device (Windows audio device stability).
        ret_br_folder = e2e.work / "r43_bridge_ret"
        rbr, rbr_err = e2e.call_meta(c, "render_stems", {
            "output_folder": str(ret_br_folder), "track_indices": [ret_ti], "start_time": 0.0, "end_time": 2.0,
            "overwrite": True, "sample_format": "float32",
        }, timeout=120)
        require(not rbr_err and rbr.get("success") is True, f"bridge stem of item-less return failed: {str(rbr)[:600]}")
        ret_br_info = wav_info(next(e for e in (rbr.get("data") or {}).get("stems") or [] if int(e["track_index"]) == ret_ti)["file"])
        require(ret_br_info["peak_linear"] > 0.005, f"bridge return stem itself silent: {ret_br_info}")

        rdef, rdef_err = e2e.call_meta(c, "render_stems", {
            "output_folder": str(e2e.work / "r43_def_stems"), "start_time": 0.0, "end_time": 0.5, "overwrite": True,
        }, timeout=60)
        require(not rdef_err and rdef.get("success") is True, f"default render_stems failed: {str(rdef)[:500]}")
        rd_d = rdef.get("data") or {}
        require(ret_ti in (rd_d.get("unselected_audio_receive_tracks") or []), f"item-less return must be listed in unselected_audio_receive_tracks: {rd_d.get('unselected_audio_receive_tracks')} ret_ti={ret_ti}")
        require(isinstance(rd_d.get("selection_note"), str) and rd_d.get("selection_note"), f"selection_note missing on default render_stems: {list(rd_d.keys())}")

        # render_via_cli async render_project on track_indices: live bridge must stay responsive and lock owner must not change.
        import threading as _threading
        lock_owner_before = json.loads((e2e.bridge_root / "bridge.lock").read_text(encoding="utf-8"))["owner"]

        class _LiveLoopSampler:
            def __init__(self) -> None:
                self.stop_evt = _threading.Event()
                self.thread = _threading.Thread(target=self._run, daemon=True)
                self.hb_age_max = 0.0
                self.lock_age_max = 0.0
                self.owners: set[str] = set()
                self.samples = 0

            def _run(self) -> None:
                hb_p = e2e.bridge_root / "heartbeat.json"
                lk_p = e2e.bridge_root / "bridge.lock"
                while not self.stop_evt.is_set():
                    now_ms = time.time() * 1000.0
                    try:
                        hb = json.loads(hb_p.read_text(encoding="utf-8"))
                        ts = hb.get("alive_at_unix_ms")
                        if isinstance(ts, (int, float)):
                            self.hb_age_max = max(self.hb_age_max, now_ms - float(ts))
                    except (OSError, ValueError):
                        pass
                    try:
                        lk = json.loads(lk_p.read_text(encoding="utf-8"))
                        own = lk.get("owner")
                        if isinstance(own, str) and own:
                            self.owners.add(own)
                        lts = lk.get("alive_at_unix_ms")
                        if isinstance(lts, (int, float)):
                            self.lock_age_max = max(self.lock_age_max, now_ms - float(lts))
                    except (OSError, ValueError):
                        pass
                    self.samples += 1
                    self.stop_evt.wait(0.25)

            def start(self) -> None:
                self.thread.start()

            def stop(self) -> None:
                self.stop_evt.set()
                self.thread.join(timeout=3.0)

        sampler = _LiveLoopSampler()
        sampler.start()
        try:
            cli_out = e2e.work / "r43_cli_master.wav"
            t0 = time.time()
            rc, rc_err = e2e.call_meta(c, "render_project", {
                "output_path": str(cli_out), "track_indices": [ti_a], "start_time": 0.2, "end_time": 1.7,
                "sample_format": "float32", "overwrite": True, "render_via_cli": True, "async": True,
                "cli_timeout_seconds": 180,
            }, timeout=45)
            start_elapsed = time.time() - t0
            require(not rc_err and rc.get("success") is True, f"render_via_cli async start failed ({start_elapsed:.1f}s): {str(rc)[:900]}")
            job_id = (rc.get("data") or {}).get("job_id")
            require(job_id, f"no job_id from render_via_cli start: {rc}")

            # Live bridge answers during/around child CLI render (no main-thread modal block on live REAPER).
            pi, pi_err = e2e.call_meta(c, "project_get_info", {}, timeout=20)
            require(not pi_err and pi.get("success") is True, f"live bridge project_get_info failed during CLI render: {str(pi)[:500]}")

            # Poll to terminal via track_job_status (reads job JSON on disk).
            final_st: dict[str, Any] = {}
            deadline = time.time() + 120.0
            saw_wait_success = False
            while time.time() < deadline:
                st, st_err = e2e.call_meta(c, "track_job_status", {"job_id": job_id, "wait": True, "timeout_seconds": 5}, timeout=20)
                require(not st_err, f"track_job_status raised MCP isError during CLI job: {str(st)[:700]}")
                d = st.get("data") or {}
                require(st.get("success") is True, f"track_job_status returned success=false while polling CLI job: {str(st)[:800]}")
                js = d.get("job_state")
                if js == "finished":
                    final_st = st
                    break
                if js == "failed":
                    raise AssertionError(f"CLI render job failed: {json.dumps(st)[:1500]}")
                require(d.get("wait_timed_out") is True or js in ("queued", "rendering"), f"unexpected poll response: {str(st)[:500]}")
                if d.get("wait_timed_out") is True:
                    saw_wait_success = True
                time.sleep(0.5)
            require(final_st, "CLI render job did not reach finished state within 120s")
            fd = final_st.get("data") or {}
            require(fd.get("job_file") and Path(str(fd["job_file"])).is_file(), f"data.job_file missing/not on disk: {fd.keys()}")
            require(isinstance(fd.get("render_wall_seconds"), (int, float)), f"render_wall_seconds not hoisted to data: {list(fd.keys())}")
            require(fd.get("slow_render") is not None, f"slow_render advisory field missing on finished render: {list(fd.keys())}")
            # #54: render_via_cli finished results must NOT flag startup/load-dominated wall time as slow_render.
            require(fd.get("slow_render") is False, f"CLI finished job must have slow_render=false, got {fd.get('slow_render')}: {list(fd.keys())}")
            require(fd.get("slow_render_warning") is None and fd.get("retry_advice") is None, f"CLI finished job must omit slow_render_warning/retry_advice: {fd.get('slow_render_warning')} {fd.get('retry_advice')}")
            require(fd.get("render_speed_ratio_scope") == "end_to_end_child_including_startup_and_project_load", f"CLI render_speed_ratio_scope missing/wrong: {fd.get('render_speed_ratio_scope')}")

            # Independent RIFF check of CLI render output: float32 tag 3, non-silent, duration ~1.5s, peak comparable to bridge master render of same window.
            cinfo = wav_info(cli_out)
            dur = cinfo["data_bytes"] / float(cinfo["channels"] * (cinfo["bits"] // 8) * cinfo["sample_rate"])
            require(cinfo["tag"] == 3 and cinfo["bits"] == 32, f"CLI WAV format header wrong: {cinfo}")
            require(cinfo["peak_linear"] > 0.01, f"CLI render produced silent audio: {cinfo}")
            require(1.3 <= dur <= 1.8, f"CLI render window duration expected ~1.5s, got {dur:.3f}s ({cinfo})")

            peak_delta_db = abs(20.0 * math.log10(cinfo["peak_linear"] / max(1e-12, binfo["peak_linear"])))
            require(peak_delta_db < 1.0, f"CLI render peak differs from bridge render by {peak_delta_db:.2f} dB (cli={cinfo}, bridge={binfo})")

            # Live project path/lock unaffected and zero new BRIDGE_LOCK_LOST.
            lock_owner_after = json.loads((e2e.bridge_root / "bridge.lock").read_text(encoding="utf-8"))["owner"]
            require(lock_owner_after == lock_owner_before, "bridge.lock owner changed during CLI render")
            lock_lost_after = bridge_log.read_text(encoding="utf-8", errors="replace").count("BRIDGE_LOCK_LOST") if bridge_log.exists() else 0
            require(lock_lost_after == lock_lost_before, f"new BRIDGE_LOCK_LOST during CLI render: {lock_lost_before} -> {lock_lost_after}")

            # 4. Sync render_stems via CLI (track_indices) writes stems + manifest.
            cli_stems_dir = e2e.work / "r43_cli_stems"
            scs, scs_err = e2e.call_meta(c, "render_stems", {
                "output_folder": str(cli_stems_dir), "track_indices": [ti_a, ti_b], "start_time": 0.0, "end_time": 1.0,
                "overwrite": True, "sample_format": "float32", "render_via_cli": True, "cli_timeout_seconds": 120,
            }, timeout=90)
            require(not scs_err and scs.get("success") is True, f"sync render_stems render_via_cli failed: {str(scs)[:900]}")
            for entry in (scs.get("data") or {}).get("files") or []:
                wi = wav_info(entry["file"])
                require(wi["peak_linear"] > 0.005, f"CLI stem file silent: {entry} {wi}")
            require((cli_stems_dir / "stem_manifest.json").is_file(), "CLI stems render should also write stem_manifest.json")

            # 4b. #53: item-less audio return track via render_via_cli compared to pre-captured bridge reference stem.
            ret_cli_folder = e2e.work / "r43_cli_ret"
            rcr, rcr_err = e2e.call_meta(c, "render_stems", {
                "output_folder": str(ret_cli_folder), "track_indices": [ret_ti], "start_time": 0.0, "end_time": 2.0,
                "overwrite": True, "sample_format": "float32", "render_via_cli": True, "cli_timeout_seconds": 120,
                "render_delay_seconds": 1.5,
            }, timeout=90)
            require(not rcr_err and rcr.get("success") is True, f"render_via_cli of item-less return failed: {str(rcr)[:800]}")
            rc_data = rcr.get("data") or {}
            ret_cli_entry = next(e for e in (rc_data.get("stems") or rc_data.get("files")) if int(e["track_index"]) == ret_ti)
            ret_cli_info = wav_info(ret_cli_entry["file"])
            require(ret_cli_info["peak_linear"] > 0.005 and ret_cli_entry.get("silent") is False, f"CLI item-less return stem silent (#53): {ret_cli_info} entry={ret_cli_entry}")
            ret_delta_db = abs(20.0 * math.log10(ret_cli_info["peak_linear"] / max(1e-12, ret_br_info["peak_linear"])))
            require(ret_delta_db < 1.0, f"item-less return CLI peak differs from bridge stem by {ret_delta_db:.2f} dB: cli={ret_cli_info}, bridge={ret_br_info}")
            require(abs(float(rc_data.get("render_delay_seconds", 0.0)) - 1.5) < 1e-6, f"explicit render_delay_seconds=1.5 not echoed in result: {rc_data.get('render_delay_seconds')}")
            require(rc_data.get("slow_render") is False and rc_data.get("slow_render_warning") is None and rc_data.get("retry_advice") is None, f"sync CLI slow_render advisory should be suppressed: {rc_data.get('slow_render')} {rc_data.get('slow_render_warning')}")

            # 5. track_job_cancel idempotency on finished CLI job.
            tc, tc_err = e2e.call_meta(c, "track_job_cancel", {"job_id": job_id})
            require(not tc_err and tc.get("success") is True and (tc.get("data") or {}).get("already_terminal") is True,
                    f"track_job_cancel on finished job should be idempotent success: {tc}")


        finally:
            sampler.stop()

        sampler_stop_tail = time.time() + 3.0
        while time.time() < sampler_stop_tail:
            time.sleep(0.2)
        require(sampler.samples >= 5, f"too few live heartbeat samples during CLI renders: {sampler.samples}")
        require(sampler.owners == {lock_owner_before}, f"bridge.lock owner set changed during CLI renders: {sampler.owners} vs {lock_owner_before}")
        require(sampler.hb_age_max < 5000.0, f"live REAPER main-thread heartbeat stalled during render_via_cli: max heartbeat age {sampler.hb_age_max:.0f} ms (limit 5000 ms) — issue #47 regression")
        max_hb_age_ms = int(round(sampler.hb_age_max))
        max_lock_age_ms = int(round(sampler.lock_age_max))

        # 6. #59 render_fx_chain_to_file render_via_cli: isolated mini-.rpp child pass, variants stems batch, check_baseline.
        fa59, fa59_err = e2e.call_meta(c, "fx_add", {"track_index": ti_a, "fx_name": "ReaEQ"})
        require(not fa59_err and fa59.get("success") is True, f"#59 fx_add ReaEQ on source track failed: {str(fa59)[:500]}")
        mfx_probe = """
        local mt = reaper.GetMasterTrack(0)
        local flags = {}
        for i = 0, reaper.TrackFX_GetCount(mt) - 1 do flags[#flags + 1] = reaper.TrackFX_GetEnabled(mt, i) and "1" or "0" end
        return { n = reaper.CountTracks(0), dirty = reaper.IsProjectDirty(0), mfx_n = reaper.TrackFX_GetCount(mt), mfx_en = table.concat(flags, ",") }
        """
        live_before59 = e2e.run_lua(c, mfx_probe)

        fx_in = str(stem_a_entry["file"])
        r59_single = e2e.work / "r59_single.wav"
        single_v, single_err = e2e.call_meta(c, "render_fx_chain_to_file", {
            "render_via_cli": True, "input_path": fx_in, "output_path": str(r59_single),
            "source_track_index": ti_a, "start_time": 0.25, "end_time": 1.75,
            "sample_format": "float32", "overwrite": True, "cli_timeout_seconds": 120,
        }, timeout=150)
        require(not single_err and single_v.get("success") is True, f"#59 single mini-CLI fx chain render failed: {str(single_v)[:1400]}")
        sd59 = single_v.get("data") or {}
        require(sd59.get("render_via_cli") is True and int(sd59.get("fx_count") or 0) >= 1, f"#59 fx_count>=1 expected in result data: {str(sd59)[:800]}")
        sinfo59 = wav_info(r59_single)
        sdur59 = sinfo59["data_bytes"] / float(sinfo59["sample_rate"] * sinfo59["channels"] * (sinfo59["bits"] // 8))
        require(sinfo59["peak_linear"] > 0.001 and abs(sdur59 - 1.5) < 0.05,
                f"#59 rendered WAV must be non-silent and ~1.5s slice: dur={sdur59} info={sinfo59}")
        require(isinstance(sd59.get("lufs_i"), (int, float)), f"#59 lufs_i computed on mini CLI result: {str(sd59)[:600]}")
        require(sd59.get("slow_render") is not True and not sd59.get("slow_render_warning"), f"#59 render_via_cli must not carry slow_render warning: {sd59.get('slow_render')} {sd59.get('slow_render_warning')}")

        var_dir = e2e.work / "r59_variants"
        var_v, var_err = e2e.call_meta(c, "render_fx_chain_to_file", {
            "render_via_cli": True, "input_path": fx_in, "output_dir": str(var_dir),
            "output_path": str(var_dir / "base.wav"), "source_track_index": ti_a,
            "start_time": 0.25, "end_time": 1.75, "sample_format": "float32", "overwrite": True,
            "cli_timeout_seconds": 120,
            "variants": [{"label": "flat", "gain_db": 0.0}, {"label": "soft", "gain_db": -12.0}],
            "check_baseline": {"baseline_wav": str(r59_single), "max_lufs_delta_db": 0.5, "max_zone_delta_db": 2.0},
        }, timeout=150)
        require(not var_err and var_v.get("success") is True, f"#59 variants mini-CLI batch failed: {str(var_v)[:1400]}")
        vd59 = var_v.get("data") or {}
        vrows59 = vd59.get("variants") or []
        require(len(vrows59) == 2 and all(Path(v["output"]).is_file() for v in vrows59), f"#59 variants rows/outputs wrong: {str(vd59)[:800]}")
        p0 = wav_info(vrows59[0]["output"])["peak_dbfs"]
        p1 = wav_info(vrows59[1]["output"])["peak_dbfs"]
        require(abs((p0 - p1) - 12.0) < 1.2, f"#59 variant gain_db -12 must drop peak by ~12 dB: p0={p0} p1={p1}")
        require(vd59.get("fidelity_verified") is True, f"#59 variant[0] identical to single baseline must pass fidelity guard: {str(vd59.get('fidelity'))[:600]} warn={vd59.get('fidelity_warning')}")

        # Async variant with deliberately wrong baseline (soft -12 dB file) -> fidelity_verified=False + warning after job finish.
        soft_wav = vrows59[1]["output"]
        as59, as_err = e2e.call_meta(c, "render_fx_chain_to_file", {
            "render_via_cli": True, "async": True, "input_path": fx_in,
            "output_path": str(e2e.work / "r59_async.wav"), "source_track_index": ti_a,
            "start_time": 0.25, "end_time": 1.75, "sample_format": "float32", "overwrite": True,
            "cli_timeout_seconds": 120,
            "check_baseline": {"baseline_wav": soft_wav, "max_lufs_delta_db": 0.3, "max_zone_delta_db": 1.5},
        }, timeout=30)
        require(not as_err and as59.get("success") is True and (as59.get("data") or {}).get("job_id"), f"#59 async start failed: {str(as59)[:700]}")
        j59_id = as59["data"]["job_id"]
        jst, jst_err = e2e.call_meta(c, "track_job_status", {"job_id": j59_id, "wait": True, "timeout_seconds": 120}, timeout=150)
        require(not jst_err and jst.get("success") is True, f"#59 async track_job_status failed: {str(jst)[:900]}")
        jd59 = jst.get("data") or {}
        res59 = jd59.get("result") or ((jd59.get("job") or {}).get("result") or {})
        require(jd59.get("job_state") == "finished" and res59.get("fidelity_verified") is False and isinstance(res59.get("fidelity_warning"), str) and res59.get("fidelity_warning"),
                f"#59 async finished result must carry fidelity_verified=false and fidelity_warning: state={jd59.get('job_state')} res_keys={list(res59.keys())} fw={res59.get('fidelity_warning')}")

        live_after59 = e2e.run_lua(c, mfx_probe)
        require(int(live_after59["n"]) == int(live_before59["n"]), f"#59 live track count changed: {live_before59} -> {live_after59}")
        require(int(live_after59["mfx_n"]) == int(live_before59["mfx_n"]) and live_after59["mfx_en"] == live_before59["mfx_en"],
                f"#59 live master FX count/enabled flags changed: {live_before59} -> {live_after59}")
        require(bool(live_after59["dirty"]) == bool(live_before59["dirty"]), f"#59 IsProjectDirty changed: {live_before59} -> {live_after59}")

        return {
            "stems_manifest_written": True,
            "offline_stem_sum_gain_oracle_ratio": round(ratio, 4),
            "cli_async_start_elapsed_s": round(start_elapsed, 2),
            "cli_render_non_silent_peak_matches_bridge_db": round(peak_delta_db, 3),
            "cli_window_duration_s": round(dur, 3),
            "live_bridge_unblocked_lock_preserved": True,
            "saw_wait_timeout_success_shape": saw_wait_success,
            "cli_sync_stems_and_cancel_idempotent": True,
            "cli_itemless_return_peak_matches_bridge_db": round(ret_delta_db, 3),
            "cli_render_delay_echoed_s": rc_data.get("render_delay_seconds"),
            "max_live_heartbeat_age_ms_during_cli": max_hb_age_ms,
            "max_live_lock_age_ms_during_cli": max_lock_age_ms,
        }
    finally:
        safe_delete_tracks(e2e, c, prefix)


def run_live_glue_regression(e2e: Any, c: Any) -> dict[str, Any]:
    """Live item_glue on two contiguous stock audio items: real REAPER glue renders one WAV item of combined length."""
    describe_tools(c, ["item_glue"])
    wav_in = e2e.work / "glue_tone.wav"
    write_tone_wav(wav_in, seconds=2.0, freq=240.0, gain=0.4)
    setup = e2e.run_lua(c, f"""
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    local tr = reaper.GetTrack(0, base)
    reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E Glue Track", true)
    local gi = {{}}
    for idx, pos in ipairs({{0.0, 0.7}}) do
      local it = reaper.AddMediaItemToTrack(tr)
      local tk = reaper.AddTakeToMediaItem(it)
      local src = reaper.PCM_Source_CreateFromFile([[{wav_in.as_posix()}]])
      reaper.SetMediaItemTake_Source(tk, src)
      reaper.SetMediaItemInfo_Value(it, "D_POSITION", pos)
      reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 0.7)
      for g = 0, reaper.CountMediaItems(0) - 1 do
        if reaper.GetMediaItem(0, g) == it then gi[idx] = g break end
      end
    end
    return {{ti = base, gi0 = gi[1], gi1 = gi[2], tc = reaper.CountTrackMediaItems(tr)}}
    """)
    ti = int(setup["ti"])
    gi0, gi1 = int(setup["gi0"]), int(setup["gi1"])
    require(setup["tc"] == 2 and gi0 >= 0 and gi1 >= 0 and gi0 != gi1, f"glue fixture setup bad: {setup}")
    try:
        body, is_err = e2e.call_meta(c, "item_glue", {"item_indices": [gi0, gi1]}, timeout=120)
        require(not is_err and body.get("success") is True, f"item_glue failed: {str(body)[:700]}")
        d = body.get("data") or {}
        cnt = d.get("count", d.get("item_count"))
        require(cnt == 1, f"item_glue expected count=1 for two contiguous items, got: {str(body)[:600]}")

        native = e2e.run_lua(c, f"""
        local tr = reaper.GetTrack(0, {ti})
        local n = reaper.CountTrackMediaItems(tr)
        local it = n > 0 and reaper.GetTrackMediaItem(tr, 0) or nil
        local pos = it and reaper.GetMediaItemInfo_Value(it, "D_POSITION") or -1
        local len = it and reaper.GetMediaItemInfo_Value(it, "D_LENGTH") or -1
        local tk = it and reaper.GetActiveTake(it) or nil
        local src = tk and reaper.GetMediaItemTake_Source(tk) or nil
        local fn = src and reaper.GetMediaSourceFileName(src, "") or ""
        local f = fn ~= "" and io.open(fn, "rb") or nil
        local fsize = 0
        if f then f:seek("end"); fsize = f:seek() or 0; f:close() end
        return {{n = n, pos = pos, len = len, fn = fn or "", fsize = fsize}}
        """)
        require(native["n"] == 1, f"native track item count after glue expected 1, got {native}")
        require(abs(float(native["pos"])) < 0.02 and abs(float(native["len"]) - 1.4) < 0.05,
                f"glued item bounds unexpected (expected pos~0 len~1.4): {native}")
        require(native["fsize"] > 1000, f"glued WAV file missing or tiny on disk: {native}")
        return {
            "before_items": 2, "after_track_items": native["n"],
            "glued_length_seconds": native["len"], "glued_source_bytes": native["fsize"],
        }
    finally:
        safe_delete_tracks(e2e, c, "E2E Glue ")


def run_live_read_only_client(e2e: Any, c: Any) -> dict[str, Any]:
    """Live --read-only client cannot mutate project via meta reaper_tool_call, legacy alias or direct typed tools/call."""
    wav_in = e2e.work / "ro_tone.wav"
    write_tone_wav(wav_in, seconds=0.5, gain=0.3, stereo=False)
    ro_ti = int(e2e.run_lua(c, f"""
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    local tr = reaper.GetTrack(0, base)
    reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E RO Track", true)
    reaper.SetMediaTrackInfo_Value(tr, "D_VOL", 1.0)
    local it = reaper.AddMediaItemToTrack(tr)
    local tk = reaper.AddTakeToMediaItem(it)
    reaper.SetMediaItemTake_Source(tk, reaper.PCM_Source_CreateFromFile([[{wav_in.as_posix()}]]))
    reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 0.5)
    return base
    """))

    c_ro = e2e.client(["--read-only"])
    c_ro_typed = e2e.client(["--surface", "typed", "--read-only"])
    try:
        ro_compact_names = {t["name"] for t in c_ro.tools_list()}
        ro_typed_names = {t["name"] for t in c_ro_typed.tools_list()}
        require("track_write" not in ro_typed_names and "project_get_info" in ro_typed_names,
                f"read-only typed tools/list wrong filtering: track_write present={('track_write' in ro_typed_names)}")

        def snap() -> dict[str, Any]:
            vol = e2e.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {ro_ti}), 'D_VOL')")
            tc = e2e.run_lua(c, "return reaper.CountTracks(0)")
            ic = e2e.run_lua(c, "return reaper.CountMediaItems(0)")
            notes = bridge_direct_call(e2e, "lua", "project.get_notes", {})
            return {"vol": vol, "tc": tc, "ic": ic, "notes": notes.get("data")}

        before = snap()
        attempts: list[tuple[str, Any]] = []
        if "reaper_tool_call" in ro_compact_names:
            attempts += [
                ("meta project_set_notes", lambda: c_ro.call("reaper_tool_call", {"name": "project_set_notes", "arguments": {"notes": "SHOULD_NEVER_APPEAR_RO"}}, timeout=30)),
                ("meta legacy track_set_volume", lambda: c_ro.call("reaper_tool_call", {"name": "track_set_volume", "arguments": {"track_index": ro_ti, "volume_db": -12.0}}, timeout=30)),
                ("meta track_write", lambda: c_ro.call("reaper_tool_call", {"name": "track_write", "arguments": {"action": "volume", "track_index": ro_ti, "volume_db": -10.0}}, timeout=30)),
            ]
        attempts += [
            ("typed track_write direct", lambda: c_ro_typed.call("track_write", {"action": "volume", "track_index": ro_ti, "volume_db": -11.0}, timeout=30)),
            ("typed project_set_notes direct", lambda: c_ro_typed.call("project_set_notes", {"notes": "SHOULD_NEVER_APPEAR_RO"}, timeout=30)),
        ]
        modes: list[str] = []
        for label, fn in attempts:
            try:
                body, is_err = fn()
                ok_flag = isinstance(body, dict) and body.get("success") is True
                require(not ok_flag, f"--read-only client MUTATED via {label}: {str(body)[:500]}")
                modes.append(f"{label}: rejected (is_err={is_err}, code={(body.get('error') or {}).get('code') if isinstance(body, dict) else None})")
            except RuntimeError as exc:
                modes.append(f"{label}: rejected (rpc error)")
            after = snap()
            require(after == before, f"project state changed after --read-only attempt {label}: {before} -> {after}")

        # Read-only calls must still succeed on both read-only clients.
        pg1, e1 = c_ro_typed.call("project_get_info", {}, timeout=30)
        require(not e1 and pg1.get("success") is True, f"read-only project_get_info failed on typed client: {pg1}")
        if "reaper_tool_call" in ro_compact_names:
            pg2, _ = e2e.call_meta(c_ro, "project_get_info", {}, timeout=30)
            require(pg2.get("success") is True, f"read-only project_get_info via meta failed: {pg2}")

        return {"mutating_attempts_rejected": len(attempts), "read_only_calls_work": True, "snapshot_unchanged": True, "modes": modes}
    finally:
        safe_delete_tracks(e2e, c, "E2E RO ")


def run_live_dry_run_invariant(e2e: Any, c: Any) -> dict[str, Any]:
    """Every selected tool declaring dry_run in its schema must not mutate project state (nor return DRY_RUN_UNSUPPORTED)."""
    wav_in = e2e.work / "dry_tone.wav"
    write_tone_wav(wav_in, seconds=2.5, gain=0.35)
    # Create our own fixture tracks explicitly and add ReaEQ via native API for deterministic fx_index 0.
    base = e2e.run_lua(c, f"""
    local base = reaper.CountTracks(0)
    reaper.InsertTrackAtIndex(base, true)
    reaper.InsertTrackAtIndex(base + 1, true)
    local a, b = reaper.GetTrack(0, base), reaper.GetTrack(0, base + 1)
    reaper.GetSetMediaTrackInfo_String(a, "P_NAME", "E2E DryRun A", true)
    reaper.GetSetMediaTrackInfo_String(b, "P_NAME", "E2E DryRun B", true)
    local it = reaper.AddMediaItemToTrack(a)
    local tk = reaper.AddTakeToMediaItem(it)
    reaper.SetMediaItemTake_Source(tk, reaper.PCM_Source_CreateFromFile([[{wav_in.as_posix()}]]))
    reaper.SetMediaItemInfo_Value(it, "D_POSITION", 0.0)
    reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 2.0)
    local sidx = reaper.CreateTrackSend(a, b)
    local fx0 = reaper.TrackFX_AddByName(a, "ReaEQ", false, -1)
    reaper.AddProjectMarker2(0, false, 0.8, 0, "DryMark", 77, 0)
    reaper.AddTempoTimeSigMarker(0, 0.0, 120.0, 4, 4, false)
    local gi = -1
    for g = 0, reaper.CountMediaItems(0) - 1 do
      if reaper.GetMediaItem(0, g) == it then gi = g break end
    end
    return {{base = base, ti0 = base, ti1 = base + 1, gi = gi, send = sidx, fx = fx0}}
    """)

    try:
        ti0, ti1, gi = int(base["ti0"]), int(base["ti1"]), int(base["gi"])
        fx_eq = int(base.get("fx", 0))

        def snap() -> Any:
            return e2e.run_lua(c, """
            local tracks = {}
            for i = 0, reaper.CountTracks(0) - 1 do
              local tr = reaper.GetTrack(0, i)
              local _, nm = reaper.GetTrackName(tr)
              tracks[#tracks+1] = {n = nm, v = reaper.GetMediaTrackInfo_Value(tr, "D_VOL"), p = reaper.GetMediaTrackInfo_Value(tr, "D_PAN"), m = reaper.GetMediaTrackInfo_Value(tr, "B_MUTE")}
            end
            local items = {}
            for i = 0, reaper.CountMediaItems(0) - 1 do
              local it = reaper.GetMediaItem(0, i)
              items[#items+1] = {pos = reaper.GetMediaItemInfo_Value(it, "D_POSITION"), len = reaper.GetMediaItemInfo_Value(it, "D_LENGTH"), v = reaper.GetMediaItemInfo_Value(it, "D_VOL"), m = reaper.GetMediaItemInfo_Value(it, "B_MUTE"), tr = reaper.GetMediaTrackInfo_Value(reaper.GetMediaItemTrack(it), "IP_TRACKNUMBER")}
            end
            local markers = {}
            for i = 0, reaper.CountProjectMarkers(0) - 1 do
              local _, isr, pos, _, name, num = reaper.EnumProjectMarkers3(0, i)
              markers[#markers+1] = {p = pos, n = name, num = num, r = isr and 1 or 0}
            end
            local _, rf = reaper.GetSetProjectInfo_String(0, "RENDER_FORMAT", "", false)
            local ts, te = reaper.GetSet_LoopTimeRange(false, false, 0, 0, false)
            local ls, le = reaper.GetSet_LoopTimeRange(false, true, 0, 0, false)
            local _, notes_txt = reaper.GetSetProjectNotes(0, false, "")
            return {
              tc = reaper.CountTracks(0), ic = reaper.CountMediaItems(0), cur = reaper.GetCursorPosition(),
              ts = ts, te = te, ls = ls, le = le, bpm = reaper.Master_GetTempo(),
              tmc = reaper.CountTempoTimeSigMarkers(0), rf = rf or "", dirty = reaper.IsProjectDirty(0),
              notes = notes_txt or "", tracks = tracks, items = items, markers = markers,
            }
            """, timeout=40)

        candidates: list[tuple[str, dict[str, Any]]] = [
            ("track_write", {"action": "volume", "track_index": ti0, "volume_db": -6.0}),
            ("track_write", {"action": "pan", "track_index": ti1, "pan": 0.4}),
            ("transport_control", {"action": "set_bpm", "bpm": 141.0}),
            ("transport_control", {"action": "set_position", "seconds": 2.5}),
            ("selection_write", {"action": "set_time", "start": 0.5, "end": 2.0}),
            ("selection_write", {"action": "select_all_tracks"}),
            ("envelope_batch_apply", {"writes": [{"track_index": ti0, "envelope_name": "Volume", "points": [{"time": 0.0, "value": 0.8}, {"time": 1.0, "value": 0.5}]}]}),
            ("fx_envelope_set_points", {"track_index": ti0, "fx_index": 0, "param": 1, "points": [{"time": 0.0, "pt_value": 0.4}]}),
            ("item_take_edit", {"action": "rename", "item_index": gi, "name": "ShouldNotStick"}),
            ("item_batch_apply", {"entries": [{"item_index": gi, "move_to_track": ti1}]}),
            ("marker_go_to", {"marker_index": 0}),
            ("send_edit", {"track_index": ti0, "send_index": 0, "volume_db": -3.0}),
            ("send_batch_edit", {"sends": [{"track_index": ti0, "send_index": 0, "volume_db": -4.0}]}),
            ("tempo_clear_all", {}),
            ("fx_batch_set_enabled", {"enabled": False, "track_indices": [ti0]}),
            ("fx_eq_set_band", {"track_index": ti0, "fx_index": fx_eq, "band": 0, "freq_hz": 500.0, "gain_db": -2.0}),
            ("fx_set_param", {"track_index": ti0, "fx_index": fx_eq, "param": 0, "normalized_value": 0.2}),
            ("track_freeze_batch", {"track_indices": [ti0]}),
            ("script_run", {"code": "reaper.InsertTrackAtIndex(reaper.CountTracks(0), true); return 99"}),
            ("reaper_api_call", {"method": "SetEditCurPos", "args": [3.5, False, False]}),
            ("view_zoom", {"mode": "project"}),
        ]
        successes: list[str] = []
        soft_failures: list[dict[str, Any]] = []
        for tool, args0 in candidates:
            args = dict(args0)
            args["dry_run"] = True
            before = snap()
            body, _ = e2e.call_meta(c, tool, args, timeout=90)
            after = snap()
            err_code = (body.get("error") or {}).get("code") if isinstance(body, dict) else None
            require(err_code != "DRY_RUN_UNSUPPORTED",
                    f"{tool} declares dry_run in schema but returned DRY_RUN_UNSUPPORTED: {str(body)[:400]}")
            diffs = diff_values(before, after, path="$state", max_diffs=6)
            require(not diffs,
                    f"{tool} dry_run MUTATED project state: diffs={diffs}; response={str(body)[:500]}")
            if body.get("success") is True:
                successes.append(tool)
            else:
                soft_failures.append({"tool": tool, "code": err_code, "msg": (body.get("error") or {}).get("message")})
        require(len(successes) >= 14,
                f"expected >=14 successful dry_run plans on valid fixture, got {len(successes)}; non-success={json.dumps(soft_failures, ensure_ascii=False)[:1500]}")
        return {
            "dry_run_tools_checked": len(candidates),
            "dry_run_plans_succeeded": len(successes),
            "state_unchanged_on_all": True,
            "soft_non_success_codes": sorted({x["code"] for x in soft_failures if x["code"]}),
        }
    finally:
        safe_delete_tracks(e2e, c, "E2E DryRun ")



def run_track_guid_selectors_live(e2e: Any, c: Any) -> dict[str, Any]:
    """#45 track_guid / track_name / track_guids resolved on bridge at execution time (even after track reorder)."""
    prefix = "E2E G45 "
    describe_tools(c, [
        "track_read", "track_write", "track_batch_configure", "fx_get_chain", "fx_get_params",
        "fx_set_param", "fx_batch_set_params_normalized", "fx_batch_add", "fx_batch_set_enabled",
        "fx_remove_batch", "send_batch_create", "send_batch_edit", "send_batch_delete",
        "render_stems", "fx_add", "reaper_api_call",
    ])
    safe_delete_tracks(e2e, c, prefix)
    try:
        created = e2e.run_lua(c, f"""
        local out = {{}}
        local names = {{ "{prefix}Alpha", "{prefix}Beta", "{prefix}Dup", "{prefix}Dup" }}
        for _, nm in ipairs(names) do
          local ti = reaper.CountTracks(0)
          reaper.InsertTrackAtIndex(ti, true)
          local tr = reaper.GetTrack(0, ti)
          reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", nm, true)
          reaper.SetMediaTrackInfo_Value(tr, "D_VOL", 1.0)
          out[#out + 1] = {{ index = ti, guid = reaper.GetTrackGUID(tr), name = nm }}
        end
        return out
        """)
        require(isinstance(created, list) and len(created) == 4, f"expected 4 fixture tracks: {created}")
        alpha_guid = created[0]["guid"]
        beta_guid = created[1]["guid"]
        alpha_orig_idx = int(created[0]["index"])

        # Insert a new track at index 0 AFTER reading indices -> old cached index of Alpha now points to a different track.
        e2e.run_lua(c, f"""
        reaper.InsertTrackAtIndex(0, true)
        local tr = reaper.GetTrack(0, 0)
        reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "{prefix}InsertedFirst", true)
        return reaper.CountTracks(0)
        """)
        alpha_cur_idx = alpha_orig_idx + 1

        w, w_err = e2e.call_meta(c, "track_write", {
            "action": "rename", "track_guid": alpha_guid, "name": prefix + "AlphaGUIDOk",
        })
        require(not w_err and w.get("success") is True, f"track_write by track_guid failed: {w}")
        verify_pos = e2e.run_lua(c, f"""
        local _, n_guid_track = reaper.GetTrackName(reaper.GetTrack(0, {alpha_cur_idx}))
        local _, n_old_idx_track = reaper.GetTrackName(reaper.GetTrack(0, {alpha_orig_idx}))
        local _, n_first = reaper.GetTrackName(reaper.GetTrack(0, 0))
        return {{ n_guid = n_guid_track, n_old = n_old_idx_track, n_first = n_first }}
        """)
        require(verify_pos.get("n_guid") == prefix + "AlphaGUIDOk"
                and verify_pos.get("n_old") != prefix + "AlphaGUIDOk"
                and verify_pos.get("n_first") == prefix + "InsertedFirst",
                f"track_guid write must land on GUID track ({alpha_cur_idx}) and NOT stale index ({alpha_orig_idx}): {verify_pos}")

        tr_g, tr_g_err = e2e.call_meta(c, "track_read", {"action": "get", "track_guid": alpha_guid})
        require(not tr_g_err and tr_g.get("success") is True, f"track_read by track_guid failed: {tr_g}")
        tgd = tr_g.get("data") or {}
        require(tgd.get("track_guid") == alpha_guid and (tgd.get("track_index") == alpha_cur_idx or tgd.get("index") == alpha_cur_idx),
                f"track_read receipt track_guid/track_index mismatch: {tgd}")

        tc, tc_err = e2e.call_meta(c, "track_batch_configure", {
            "tracks": [{"track_guid": beta_guid, "volume_db": -5.0, "pan": 0.25}],
        })
        require(not tc_err and tc.get("success") is True, f"track_batch_configure entry track_guid failed: {str(tc)[:600]}")

        beta_pos = e2e.run_lua(c, f"""
        for i = 0, reaper.CountTracks(0) - 1 do
          local tr = reaper.GetTrack(0, i)
          if reaper.GetTrackGUID(tr) == [[{beta_guid}]] then
            return {{ index = i, vol = reaper.GetMediaTrackInfo_Value(tr, "D_VOL"), pan = reaper.GetMediaTrackInfo_Value(tr, "D_PAN") }}
          end
        end
        return nil
        """)
        beta_cur_idx = int(beta_pos["index"])
        require(abs(beta_pos["vol"] - (10 ** (-5.0 / 20))) < 1e-3 and abs(beta_pos["pan"] - 0.25) < 1e-4,
                f"track_batch_configure track_guid volume/pan wrong: {beta_pos}")

        # FX tools by track_guid: get_chain, get_params, set_param, batch_set_params_normalized, batch_set_enabled, batch_add, remove_batch.
        add_fx = e2e.call_meta(c, "fx_add", {"track_index": alpha_cur_idx, "fx_name": "ReaEQ"})
        require(add_fx[0].get("success") is True, f"fx_add setup failed: {add_fx}")

        fc, fc_err = e2e.call_meta(c, "fx_get_chain", {"track_guid": alpha_guid})
        require(not fc_err and fc.get("success") is True, f"fx_get_chain track_guid failed: {str(fc)[:400]}")
        gp, gp_err = e2e.call_meta(c, "fx_get_params", {"track_guid": alpha_guid, "fx_index": 0, "max_results": 4, "compact": True})
        require(not gp_err and gp.get("success") is True and ((gp.get("data") or {}).get("rows") or []), f"fx_get_params compact track_guid failed: {str(gp)[:400]}")

        sp, sp_err = e2e.call_meta(c, "fx_set_param", {
            "track_guid": alpha_guid, "fx_index": 0, "param": 0, "normalized_value": 0.42, "verify_readback": False,
        })
        require(not sp_err and sp.get("success") is True, f"fx_set_param track_guid failed: {str(sp)[:600]}")
        native_param = e2e.run_lua(c, f"""
        local tr = reaper.GetTrack(0, {alpha_cur_idx})
        return reaper.TrackFX_GetParamNormalized(tr, 0, 0)
        """)
        require(abs(float(native_param) - 0.42) < 0.03, f"fx_set_param track_guid did not land on expected FX param: got {native_param}")

        bpn, bpn_err = e2e.call_meta(c, "fx_batch_set_params_normalized", {
            "track_guid": alpha_guid, "fx_index": 0, "values": [{"param": 0, "normalized_value": 0.33}],
        })
        require(not bpn_err and bpn.get("success") is True, f"fx_batch_set_params_normalized track_guid failed: {str(bpn)[:600]}")

        bse, bse_err = e2e.call_meta(c, "fx_batch_set_enabled", {
            "targets": [{"track_guid": alpha_guid, "fx_index": 0}], "enabled": False,
        })
        require(not bse_err and bse.get("success") is True, f"fx_batch_set_enabled targets track_guid failed: {str(bse)[:600]}")
        fx_en = e2e.run_lua(c, f"return reaper.TrackFX_GetEnabled(reaper.GetTrack(0, {alpha_cur_idx}), 0)")
        require(fx_en is False or fx_en == 0, f"fx_batch_set_enabled track_guid did not disable FX on target track: {fx_en}")

        ba, ba_err = e2e.call_meta(c, "fx_batch_add", {
            "track_guids": [beta_guid], "fx_name": "ReaComp",
        })
        require(not ba_err and ba.get("success") is True, f"fx_batch_add track_guids failed: {str(ba)[:600]}")
        beta_fx_cnt = e2e.run_lua(c, f"return reaper.TrackFX_GetCount(reaper.GetTrack(0, {beta_cur_idx}))")
        require(int(beta_fx_cnt) == 1, f"fx_batch_add track_guids expected 1 FX on Beta, got {beta_fx_cnt}")

        fr, fr_err = e2e.call_meta(c, "fx_remove_batch", {
            "entries": [{"track_guid": beta_guid, "fx_index": 0}],
        })
        require(not fr_err and fr.get("success") is True, f"fx_remove_batch entry track_guid failed: {str(fr)[:600]}")
        beta_fx_after_rm = e2e.run_lua(c, f"return reaper.TrackFX_GetCount(reaper.GetTrack(0, {beta_cur_idx}))")
        require(int(beta_fx_after_rm) == 0, f"fx_remove_batch track_guid expected 0 FX left on Beta, got {beta_fx_after_rm}")

        # Send batch tools with GUID selectors.
        sc, sc_err = e2e.call_meta(c, "send_batch_create", {
            "sends": [{"source_track_guid": alpha_guid, "dest_track_guid": beta_guid, "volume_db": -6.0}],
        })
        require(not sc_err and sc.get("success") is True, f"send_batch_create GUIDs failed: {str(sc)[:700]}")
        send_check = e2e.run_lua(c, f"""
        local src = reaper.GetTrack(0, {alpha_cur_idx})
        local btr = reaper.GetTrack(0, {beta_cur_idx})
        local _, bn = reaper.GetTrackName(btr)
        local n = reaper.GetTrackNumSends(src, 0)
        local dst = reaper.GetTrackSendInfo_Value(src, 0, 0, "P_DESTTRACK")
        local _, dn = reaper.GetTrackName(dst)
        local vol = reaper.GetTrackSendInfo_Value(src, 0, 0, "D_VOL")
        return {{ n = n, dst_name = dn, beta_name = bn, vol = vol }}
        """)
        require(send_check.get("n") == 1 and send_check.get("dst_name") == send_check.get("beta_name"),
                f"send_batch_create GUIDs wrong dest/count: {send_check}")
        require(abs(send_check["vol"] - (10 ** (-6.0 / 20))) < 1e-3, f"send volume wrong: {send_check}")

        se, se_err = e2e.call_meta(c, "send_batch_edit", {
            "sends": [{"track_guid": alpha_guid, "send_index": 0, "volume_db": -12.0}],
        })
        require(not se_err and se.get("success") is True, f"send_batch_edit track_guid failed: {str(se)[:600]}")
        sd, sd_err = e2e.call_meta(c, "send_batch_delete", {
            "sends": [{"track_guid": alpha_guid, "send_index": 0}],
        })
        require(not sd_err and sd.get("success") is True, f"send_batch_delete track_guid failed: {str(sd)[:600]}")
        after_sd = e2e.run_lua(c, f"return reaper.GetTrackNumSends(reaper.GetTrack(0, {alpha_cur_idx}), 0)")
        require(int(after_sd) == 0, f"send_batch_delete track_guid did not delete send: {after_sd}")

        # Unique track_name selector works; ambiguous track_name fails with candidates; exact-one-of enforced; bad GUID code.
        tnu, tnu_err = e2e.call_meta(c, "track_write", {
            "action": "volume", "track_name": prefix + "AlphaGUIDOk", "volume_db": -2.5,
        })
        require(not tnu_err and tnu.get("success") is True, f"unique track_name selector failed: {str(tnu)[:400]}")

        both_b, both_err = e2e.call_meta(c, "track_write", {
            "action": "volume", "track_index": alpha_cur_idx, "track_guid": alpha_guid, "volume_db": -10.0,
        })
        require(both_err and both_b.get("success") is False and (both_b.get("error") or {}).get("code") == "INVALID_PARAMETER",
                f"track_index+track_guid both must fail INVALID_PARAMETER: {both_b}")

        miss_b, miss_err = e2e.call_meta(c, "track_write", {
            "action": "volume", "track_guid": "{00000000-0000-0000-0000-DEADBEEF0000}", "volume_db": -10.0,
        })
        require(miss_err and (miss_b.get("error") or {}).get("code") == "TRACK_GUID_NOT_FOUND",
                f"missing GUID must fail TRACK_GUID_NOT_FOUND: {miss_b}")

        amb_b, amb_err = e2e.call_meta(c, "track_write", {
            "action": "volume", "track_name": prefix + "Dup", "volume_db": -10.0,
        })
        amb_details = (amb_b.get("error") or {}).get("details") or {}
        cands = amb_details.get("candidates") or []
        require(amb_err and (amb_b.get("error") or {}).get("code") == "AMBIGUOUS_TRACK_NAME" and len(cands) == 2,
                f"ambiguous track_name must fail AMBIGUOUS_TRACK_NAME with 2 candidates: {amb_b}")

        # render_stems track_guids (real short render) + render project track_guids validation.
        wav_g = e2e.work / "g45_src.wav"
        write_tone_wav(wav_g, seconds=1.5, freq=330.0, gain=0.4)
        e2e.run_lua(c, f"""
        for _, ti in ipairs({{{alpha_cur_idx}, {beta_cur_idx}}}) do
          local tr = reaper.GetTrack(0, ti)
          local it = reaper.AddMediaItemToTrack(tr)
          local tk = reaper.AddTakeToMediaItem(it)
          reaper.SetMediaItemTake_Source(tk, reaper.PCM_Source_CreateFromFile([[{wav_g.as_posix()}]]))
          reaper.SetMediaItemInfo_Value(it, "D_POSITION", 0.0)
          reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 1.2)
        end
        return true
        """)
        rs_g, rs_g_err = e2e.call_meta(c, "render_stems", {
            "output_folder": str(e2e.work / "g45_stems"), "track_guids": [alpha_guid, beta_guid],
            "start_time": 0.0, "end_time": 1.0, "overwrite": True, "sample_format": "float32",
        }, timeout=120)
        require(not rs_g_err and rs_g.get("success") is True, f"render_stems track_guids failed: {str(rs_g)[:700]}")
        rgd = rs_g.get("data") or {}
        rt_list = rgd.get("resolved_tracks") or []
        require(len(rt_list) == 2 and {t["track_guid"] for t in rt_list} == {alpha_guid, beta_guid},
                f"render_stems track_guids resolved_tracks missing/wrong: {rgd}")

        return {
            "stale_index_survived_via_guid": True,
            "fx_and_send_guid_tools_worked": True,
            "guid_error_codes_and_candidates": True,
            "render_stems_track_guids_resolved": rt_list,
        }
    finally:
        safe_delete_tracks(e2e, c, prefix)


def run_render_metrics_live(e2e: Any, c: Any) -> dict[str, Any]:
    """#46 render_project analyze, compare_to, metrics_only, analyze_window, mutes_verified and async job result caching."""
    prefix = "E2E M46 "
    describe_tools(c, ["render_project", "render_stems", "track_job_status", "analyze_file"])
    safe_delete_tracks(e2e, c, prefix)
    try:
        src_wav = e2e.work / "m46_src.wav"
        base_wav = e2e.work / "m46_baseline.wav"
        write_tone_wav(src_wav, seconds=4.0, freq=220.0, gain=0.35)
        write_tone_wav(base_wav, seconds=3.0, freq=220.0, gain=0.16)

        setup = e2e.run_lua(c, f"""
        reaper.InsertTrackAtIndex(reaper.CountTracks(0), true)
        local ti = reaper.CountTracks(0) - 1
        local tr = reaper.GetTrack(0, ti)
        reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "{prefix}Track", true)
        local it = reaper.AddMediaItemToTrack(tr)
        local tk = reaper.AddTakeToMediaItem(it)
        local src = reaper.PCM_Source_CreateFromFile([[{src_wav.as_posix()}]])
        reaper.SetMediaItemTake_Source(tk, src)
        reaper.SetMediaItemInfo_Value(it, "D_POSITION", 0.0)
        reaper.SetMediaItemInfo_Value(it, "D_LENGTH", 4.0)
        return {{ ti = ti }}
        """)
        ti = int(setup["ti"])

        # 1. Sync render with analyze + compare_to + mutes_verified.
        out1 = e2e.work / "m46_r1.wav"
        r1, r1_err = e2e.call_meta(c, "render_project", {
            "output_path": str(out1), "track_indices": [ti], "start_time": 0.0, "end_time": 3.0,
            "sample_format": "float32", "overwrite": True, "analyze": True,
            "compare_to": str(base_wav), "compare_normalize": "none",
        }, timeout=120)
        require(not r1_err and r1.get("success") is True, f"render_project analyze/compare_to failed: {str(r1)[:900]}")
        d1 = r1.get("data") or {}
        m = d1.get("metrics") or {}
        for k in ("lufs_i", "lufs_s_max", "lra", "true_peak_dbtp", "sample_peak_dbfs", "flat_top_ratio",
                  "samples_over_0dbfs", "crest_factor_db", "micro_crest_20ms_median_db", "duration_s", "sr"):
            require(isinstance(m.get(k), (int, float)), f"metrics.{k} missing/not number: {m}")
        require(isinstance(m.get("clipping"), bool), f"metrics.clipping not bool: {m}")
        pzs = m.get("perceptual_zones_share_pct") or {}
        require(len(pzs) == 5, f"perceptual_zones_share_pct must have 5 zones: {pzs}")
        cmp1 = d1.get("comparison") or {}
        require(isinstance(cmp1.get("lufs_delta_db"), (int, float)) and cmp1["lufs_delta_db"] > 3.0,
                f"comparison lufs_delta_db (render minus quieter baseline) expected > 3: {cmp1}")
        st_text = cmp1.get("summary_text") or ""
        require(len(st_text.strip().splitlines()) == 3, f"summary_text must be 3 lines: {st_text}")
        mv1 = d1.get("mutes_verified") or {}
        mv_tracks = mv1.get("tracks") or []
        require(mv1.get("ok") is True and any(t.get("track_index") == ti and t.get("restored") is True for t in mv_tracks),
                f"mutes_verified must confirm post-render mutes restored on track {ti}: {mv1}")

        # 2. metrics_only: true (implies analyze=true when omitted) trims verbose fields.
        out2 = e2e.work / "m46_r2.wav"
        r2, r2_err = e2e.call_meta(c, "render_project", {
            "output_path": str(out2), "track_indices": [ti], "start_time": 0.0, "end_time": 3.0,
            "sample_format": "float32", "overwrite": True, "metrics_only": True,
        }, timeout=120)
        require(not r2_err and r2.get("success") is True, f"metrics_only render failed: {str(r2)[:600]}")
        d2 = r2.get("data") or {}
        require(isinstance((d2.get("metrics") or {}).get("lufs_i"), (int, float)), f"metrics_only missing metrics.lufs_i: {d2}")
        require(d2.get("track_solo_states_changed") is None and d2.get("track_mute_states_changed") is None,
                f"metrics_only leaked verbose fields: {list(d2.keys())}")
        require(all(isinstance(x, str) for x in (d2.get("files") or [])), f"metrics_only files should be path strings: {d2.get('files')}")
        require(d2.get("mutes_verified") is not None, f"metrics_only should preserve mutes_verified: {d2}")

        # 3. analyze_window trim relative to rendered file.
        out3 = e2e.work / "m46_r3.wav"
        r3, r3_err = e2e.call_meta(c, "render_project", {
            "output_path": str(out3), "track_indices": [ti], "start_time": 0.0, "end_time": 3.0,
            "sample_format": "float32", "overwrite": True, "analyze": True, "metrics_only": True,
            "analyze_window": {"start_seconds": 0.5, "end_seconds": 1.5},
        }, timeout=120)
        require(not r3_err and r3.get("success") is True, f"analyze_window render failed: {str(r3)[:600]}")
        dur_m = ((r3.get("data") or {}).get("metrics") or {}).get("duration_s") or 0
        require(0.92 <= dur_m <= 1.08, f"analyze_window duration_s expected ~1.0, got {dur_m}")

        # 4. Invalid compare_to rejected BEFORE render with zero output file.
        out_bad = e2e.work / "m46_should_not_exist.wav"
        rb, rb_err = e2e.call_meta(c, "render_project", {
            "output_path": str(out_bad), "start_time": 0.0, "end_time": 1.0, "overwrite": True,
            "compare_to": str(e2e.work / "missing_baseline_m46.wav"),
        }, timeout=30)
        require(rb_err and rb.get("success") is False and (rb.get("error") or {}).get("code") == "INVALID_PARAMETER",
                f"missing compare_to must fail INVALID_PARAMETER: {rb}")
        require(not out_bad.exists(), "render output must not be produced when compare_to invalid")

        # 5. Async render: metrics/comparison computed once and stored in jobs/<id>.json result, then cached.
        out4 = e2e.work / "m46_async.wav"
        ra, ra_err = e2e.call_meta(c, "render_project", {
            "output_path": str(out4), "track_indices": [ti], "start_time": 0.0, "end_time": 2.0,
            "sample_format": "float32", "overwrite": True, "async": True,
            "analyze": True, "compare_to": str(base_wav), "metrics_only": True,
        }, timeout=30)
        require(not ra_err and ra.get("success") is True and (ra.get("data") or {}).get("job_id"),
                f"async render analyze start failed: {str(ra)[:700]}")
        job_id = ra["data"]["job_id"]
        require(ra["data"].get("analysis_on_finish") is True, f"analysis_on_finish flag expected on async start: {ra['data']}")

        final_st = None
        deadline = time.time() + 120.0
        while time.time() < deadline:
            st, st_err = e2e.call_meta(c, "track_job_status", {"job_id": job_id, "wait": True, "timeout_seconds": 10}, timeout=30)
            require(not st_err, f"track_job_status poll raised isError on async analysis render: {str(st)[:600]}")
            js = (st.get("data") or {}).get("job_state")
            if js == "finished":
                final_st = st
                break
            require(js in ("queued", "rendering", "running"), f"job failed or unexpected state while polling: {str(st)[:800]}")
        require(final_st is not None, "async analysis render did not finish within 120s")

        fd = final_st["data"]
        fres = fd.get("result") or {}
        require(isinstance((fres.get("metrics") or {}).get("lufs_i"), (int, float)), f"async result.metrics missing on first poll: {list(fd.keys())}")
        require(isinstance((fres.get("comparison") or {}).get("lufs_delta_db"), (int, float)), "async result.comparison missing")
        require(fres.get("track_solo_states_changed") is None, "async metrics_only result should be compact")

        job_disk_p = e2e.bridge_root / "jobs" / f"{job_id}.json"
        job_disk = json.loads(job_disk_p.read_text(encoding="utf-8"))
        jd_res = job_disk.get("result") or {}
        require(isinstance((jd_res.get("metrics") or {}).get("lufs_i"), (int, float)) and jd_res.get("analysis_done") is True,
                f"jobs/<id>.json result must contain cached metrics + analysis_done: {list(jd_res.keys())}")
        require(fd.get("job", {}).get("analysis_request") is None and (fd.get("job", {}).get("result") or {}).get("analysis_done") is None,
                "client data.job must not leak internal analysis_request/analysis_done markers")

        st2, st2_err = e2e.call_meta(c, "track_job_status", {"job_id": job_id, "wait": False}, timeout=20)
        require(not st2_err and ((st2.get("data") or {}).get("result") or {}).get("metrics", {}).get("lufs_i") == fres["metrics"]["lufs_i"],
                f"second poll must return identical cached metrics from job JSON: {st2}")

        return {
            "sync_metrics_and_compare_lufs_delta": round(cmp1["lufs_delta_db"], 2),
            "mutes_verified_ok": True,
            "metrics_only_and_window_trim": dur_m,
            "async_job_cached_metrics_in_result_file": True,
        }
    finally:
        safe_delete_tracks(e2e, c, prefix)


def run_plan_execute_live(e2e: Any, c: Any) -> dict[str, Any]:
    """#44 plan_execute greedy bridge batching, $ref, expect, lua/tool steps, side-effect-free preflight, continue skip and calls quick wins."""
    prefix = "E2E P44 "
    describe_tools(c, ["plan_execute", "reaper_tool_call", "track_write", "analyze_file", "reaper_api_call"])
    safe_delete_tracks(e2e, c, prefix)
    try:
        setup = e2e.run_lua(c, f"""
        reaper.InsertTrackAtIndex(reaper.CountTracks(0), true)
        local ti = reaper.CountTracks(0) - 1
        local tr = reaper.GetTrack(0, ti)
        reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "{prefix}Before", true)
        reaper.SetMediaTrackInfo_Value(tr, "D_VOL", 0.8)
        return {{ ti = ti, n_tracks = reaper.CountTracks(0) }}
        """)
        ti = int(setup["ti"])

        # 1. Domain reaper_api_call accepts named args map with friendly track_index alias.
        api_r, api_err = e2e.call_meta(c, "reaper_api_call", {
            "method": "GetTrackName", "args": {"track_index": ti},
        })
        require(not api_err and api_r.get("success") is True and ((api_r.get("data") or {}).get("out") or {}).get("buf") == prefix + "Before",
                f"reaper_api_call named args track_index alias failed: {api_r}")

        # 2. Preflight failure on step 1 aborts group BEFORE mutating step 0 executes (native D_VOL unchanged).
        pf, pf_err = e2e.call_meta(c, "plan_execute", {
            "preflight": True,
            "steps": [
                {"api": "SetMediaTrackInfo_Value", "args": {"track_index": ti, "parmname": "D_VOL", "newvalue": 0.123}},
                {"api": "SetMediaTrackInfo_Value", "args": {"track_index": 99999, "parmname": "D_VOL", "newvalue": 0.5}},
            ],
        }, timeout=60)
        require(pf_err and pf.get("success") is False and pf.get("preflight_failed") is True,
                f"expected plan preflight failure envelope: {str(pf)[:900]}")
        require(pf.get("completed") == 0 and pf.get("failed_index") == 1, f"preflight counters wrong: {pf}")
        sig1 = ((pf.get("steps") or [{}]) + [{}])[1].get("error", {}).get("lua_signature") or ""
        require("SetMediaTrackInfo_Value" in sig1, f"preflight error row must include lua_signature: {str(pf)[:900]}")
        vol_after_pf = e2e.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {ti}), 'D_VOL')")
        require(abs(float(vol_after_pf) - 0.8) < 1e-6,
                f"mutating api step 0 must NOT execute when group preflight fails on step 1 (vol={vol_after_pf})")

        # 3. Mixed pipeline: batched api+bridge group, $ref break into second group, expect, lua args $ref, offline tool.
        wav_t = e2e.work / "p44_src.wav"
        write_tone_wav(wav_t, seconds=1.5, freq=440.0, gain=0.3)
        steps = [
            {"api": "GetTrack", "args": {"track_index": ti}, "id": "trk", "expect": {"path": "ret", "op": "gte", "value": 0}},
        ]
        # Note: step 0 has expect -> group breaks AFTER step 0, so make explicit groups without expect on step 0:
        steps = [
            {"api": "GetTrack", "args": {"track_index": ti}, "id": "trk"},
            {"bridge": "track.get_info", "args": {"track_index": ti}},
            {"bridge": "track.get_info", "args": {"track_index": ti}},
            {"bridge": "track.get_info", "args": {"track_index": ti}},
            {"api": "GetTrackName", "args": {"track_index": "$trk.ret"}, "id": "nm",
             "expect": {"path": "out.buf", "op": "eq", "value": prefix + "Before"}, "pick": ["out.buf"]},
            {"lua": "return (args.n - args.base) + 77", "args": {"n": "$trk.ret", "base": ti},
             "expect": {"path": "return_value", "op": "eq", "value": 77}},
            {"tool": "analyze_file", "args": {"path": str(wav_t)}, "pick": ["loudness.integrated_lufs"]},
        ]
        pl, pl_err = e2e.call_meta(c, "plan_execute", {
            "steps": steps, "max_response_chars": 30000,
        }, timeout=60)
        require(not pl_err and pl.get("success") is True and pl.get("completed") == 7 and pl.get("failed") == 0,
                f"mixed plan_execute pipeline failed: {str(pl)[:1500]}")
        pst = pl.get("stats") or {}
        # Group 1 = steps 0..3 (4 cmds), Group 2 = step 4 only (intra-group ref $trk.ret broke group; api step 5 -> grouped? step 4 has expect -> break after 4, so group 2 = [4], then lua breaks). bridge_cmds = 4 + 1 = 5.
        require(pst.get("bridge_batches") == 2 and pst.get("bridge_cmds") == 5,
                f"expected 2 bridge groups / 5 bridge commands from grouping rules: {pst}")
        require(pst.get("lua_calls") == 1 and pst.get("tool_calls") == 1, f"lua/tool stats wrong: {pst}")
        summary_nm = pl["steps"][4].get("summary") or {}
        require(summary_nm.get("out", {}).get("buf") == prefix + "Before", f"pick summary out.buf mismatch: {summary_nm}")
        lufs_pick = ((pl["steps"][6].get("summary") or {}).get("loudness") or {}).get("integrated_lufs")
        require(isinstance(lufs_pick, (int, float)), f"analyze_file pick loudness.integrated_lufs missing: {pl['steps'][6]}")

        # 4. 20 bridge steps in ONE batch.execute round-trip.
        t0 = time.time()
        b20, b20_err = e2e.call_meta(c, "plan_execute", {
            "preflight": False,
            "steps": [{"bridge": "project.get_info", "args": {}} for _ in range(20)],
        }, timeout=30)
        el20 = time.time() - t0
        require(not b20_err and b20.get("success") is True, f"20 bridge steps plan failed: {str(b20)[:800]}")
        bst = b20.get("stats") or {}
        require(bst.get("bridge_batches") == 1 and bst.get("bridge_cmds") == 20,
                f"20 bridge steps must execute in exactly 1 batch.execute round-trip: {bst}")
        require(el20 < 5.0, f"20 batched bridge commands took suspiciously long: {el20:.2f}s")

        # 5. on_error=continue skips failed dependency cleanly while independent offline step still runs.
        cont, cont_err = e2e.call_meta(c, "plan_execute", {
            "on_error": "continue", "preflight": False,
            "steps": [
                {"bridge": "track.rename", "id": "bad", "args": {"track_index": 99999, "name": "Bad"}},
                {"bridge": "track.rename", "args": {"track_index": "$bad.track_index", "name": "Dep"}},
                {"tool": "analyze_file", "args": {"path": str(wav_t)}},
            ],
        }, timeout=60)
        require(cont_err and cont.get("success") is False, f"plan with failed step should report success=false: {str(cont)[:800]}")
        require(cont.get("completed") == 1 and cont.get("failed") == 1 and cont.get("skipped") == 1,
                f"continue plan counters wrong: {str(cont)[:1000]}")
        s1 = cont["steps"][1]
        require(s1.get("skipped") is True and s1.get("reason") == "dependency_failed", f"dependency skip row wrong: {s1}")

        # 6. calls quick wins: read-only skips bridge undo block, include_results=false and output_results_json_path work live.
        calls_ro, calls_ro_err = c.call("reaper_tool_call", {
            "calls": [
                {"name": "project_get_info", "arguments": {}},
                {"name": "project_get_info", "arguments": {}},
                {"name": "project_get_info", "arguments": {}},
            ],
            "include_results": False,
        }, timeout=30)
        require(not calls_ro_err and calls_ro.get("success") is True and calls_ro.get("bridge_undo_block") is False,
                f"read-only calls must skip bridge undo block: {str(calls_ro)[:700]}")
        require("results" not in calls_ro and calls_ro.get("completed_count") == 3,
                f"include_results=false shape wrong: {calls_ro}")

        out_calls = e2e.work / "calls_full_44.json"
        calls_f, calls_f_err = c.call("reaper_tool_call", {
            "calls": [
                {"name": "project_get_info", "arguments": {}, "pick": ["track_count"]},
                {"name": "project_get_info", "arguments": {}, "pick": ["track_count"]},
            ],
            "output_results_json_path": str(out_calls),
        }, timeout=30)
        require(not calls_f_err and calls_f.get("success") is True and out_calls.is_file(),
                f"calls output_results_json_path failed: {str(calls_f)[:700]}")
        full_calls = json.loads(out_calls.read_text(encoding="utf-8"))
        require(len(full_calls.get("results") or []) == 2 and isinstance(calls_f.get("results_path"), str),
                f"full results file content wrong: {str(full_calls)[:500]}")

        # 7. #57: script batch in one batch.execute round trip + rollback_on_error on expect fail restores real D_VOL.
        ro_t, ro_terr = e2e.call_meta(c, "plan_execute", {
            "preflight": False,
            "steps": [
                {"tool": "project_get_info", "args": {}},
                {"tool": "project_get_info", "args": {}},
            ],
        }, timeout=30)
        require(not ro_terr and ro_t.get("success") is True and (ro_t.get("stats") or {}).get("tool_batches") == 1,
                f"#57 read-only tool batch must group into 1 tool_batch: {str(ro_t)[:800]}")

        vb = float(e2e.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {ti}), 'D_VOL')"))
        try:
            srb, srb_err = e2e.call_meta(c, "plan_execute", {
                "rollback_on_error": True, "preflight": False,
                "steps": [
                    {"lua": "reaper.SetMediaTrackInfo_Value(reaper.GetTrack(0, args.ti), 'D_VOL', args.v); return 11",
                     "args": {"ti": ti, "v": round(vb * 0.6, 6)}},
                    {"lua": "reaper.SetMediaTrackInfo_Value(reaper.GetTrack(0, args.ti), 'D_VOL', args.v); return 42",
                     "args": {"ti": ti, "v": round(vb * 0.4, 6)},
                     "expect": {"path": "return_value", "op": "eq", "value": 999}},
                ],
            }, timeout=30)
            require(srb_err and srb.get("success") is False and srb.get("rolled_back") is True
                    and (srb.get("error") or {}).get("code") == "EXPECT_FAILED_ROLLED_BACK",
                    f"#57 expected EXPECT_FAILED_ROLLED_BACK envelope: {str(srb)[:1000]}")
            v_after_rb = float(e2e.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {ti}), 'D_VOL')"))
            require(abs(v_after_rb - vb) < 1e-5,
                    f"#57 rollback_on_error did NOT restore D_VOL in REAPER: before={vb}, after={v_after_rb}")

            lbatch, lbatch_err = e2e.call_meta(c, "plan_execute", {
                "preflight": False,
                "steps": [
                    {"lua": "return 2 * (args.n or 1)", "args": {"n": 3}, "pick": ["return_value"]},
                    {"lua": "return (args.n or 1) + 10", "args": {"n": 4}, "pick": ["return_value"]},
                    {"lua": "return 7", "args": {}, "pick": ["return_value"]},
                ],
            }, timeout=30)
            require(not lbatch_err and lbatch.get("success") is True
                    and (lbatch.get("stats") or {}).get("script_batches") == 1
                    and (lbatch.get("stats") or {}).get("lua_calls") == 3,
                    f"#57 3 lua steps must run as 1 script_batch with 3 lua calls: {str(lbatch)[:1000]}")
            rvs = [((st.get("summary") or {}).get("return_value")) for st in (lbatch.get("steps") or [])]
            require(rvs == [6, 14, 7], f"#57 batched lua per-step return_value/pick mismatch: {lbatch.get('steps')}")
        finally:
            e2e.run_lua(c, f"reaper.SetMediaTrackInfo_Value(reaper.GetTrack(0, {ti}), 'D_VOL', {vb})")

        return {
            "reaper_api_call_named_args": True,
            "preflight_zero_side_effects_and_signature": True,
            "issue57_tool_and_script_batches_and_rollback": True,
            "grouping_batches_cmds_stats": pst,
            "twenty_bridge_cmds_single_batch_wall_s": round(el20, 3),
            "continue_dependency_skip_and_expect": True,
            "calls_undo_skip_and_file_output": True,
        }
    finally:
        safe_delete_tracks(e2e, c, prefix)
