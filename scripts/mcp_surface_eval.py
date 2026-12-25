#!/usr/bin/env python3
"""Offline and LLM evaluation harness for stainless-reaper-mcp tool surfaces.

Dev-time tool only: the server and bridges never spawn Python.

Modes:
  static (default, offline, no API keys or REAPER needed):
    Launches the compiled server binary over stdio in several surface/profile/read-only
    configurations. Measures tools/list JSON size, instruction size, annotation coverage,
    direct-list and search-assisted reachability over 32 realistic tasks (calling the real
    reaper_tool_search over MCP), and verifies DESCRIBE_REQUIRED and READ_ONLY_PROFILE
    enforcement via live JSON-RPC calls (never reaching the bridge).

  llm (requires ANTHROPIC_API_KEY or OPENAI_API_KEY):
    Runs a real LLM agent loop per task per surface configuration to measure tool-selection
    accuracy, argument-schema grounding, number of turns, search/describe overhead and token
    usage. Domain tool executions are intercepted and validated against their exact JSON
    Schema offline (mutations never touch REAPER); meta tools search/describe and guard
    errors run against the real MCP server over stdio, and legacy alias targets are
    validated safely via bridge dry_run calls (never executing real mutations).

Examples:
  python3 scripts/mcp_surface_eval.py --mode static --json-out /tmp/surface_eval.json
  python3 scripts/mcp_surface_eval.py --mode llm --llm-api anthropic --model claude-sonnet-4-5
  python3 scripts/mcp_surface_eval.py --mode llm --llm-api openai --model gpt-4o-mini --llm-configs default_compact_all,typed_core --stop-on-target
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import Any

META_NAMES = {"reaper_tool_search", "reaper_tool_describe", "reaper_tool_call"}

CONFIGS: dict[str, list[str]] = {
    "default_compact_all": [],
    "typed_all": ["--surface", "typed", "--profile", "all"],
    "typed_core": ["--surface", "typed", "--profile", "core"],
    "compact_core": ["--surface", "compact", "--profile", "core"],
    "typed_read_only": ["--surface", "typed", "--read-only"],
    "compact_read_only": ["--read-only"],
}


class StdioMcp:
    def __init__(self, binary: str, extra_args: list[str] | None = None):
        self.stderr_file = tempfile.TemporaryFile()
        self.bridge_dir = tempfile.TemporaryDirectory(prefix="mcp-eval-bridge-")
        env = dict(os.environ)
        env["STAINLESS_REAPER_MCP_AUTO_SETUP"] = "false"
        env["REAPER_UNIFIED_BRIDGE_DIR"] = self.bridge_dir.name
        self.proc = subprocess.Popen(
            [binary] + (extra_args or []),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr_file,
            env=env,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        self._id = 0
        self.init = self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "surface-eval", "version": "1"},
            },
        )
        self.notify("notifications/initialized", {})

    def _send(self, payload: dict[str, Any]) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(payload, separators=(",", ":")) + "\n")
        self.proc.stdin.flush()

    def notify(self, method: str, params: dict[str, Any]) -> None:
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def rpc(self, method: str, params: dict[str, Any], timeout_s: float = 20.0) -> Any:
        self._id += 1
        rid = self._id
        self._send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        assert self.proc.stdout is not None
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError(f"MCP server closed stdout; exited={self.proc.poll()}")
            msg = json.loads(line)
            if msg.get("id") == rid:
                if "error" in msg:
                    return {"_rpc_error": msg["error"]}
                return msg.get("result")
        raise TimeoutError(f"MCP {method} timed out")

    def list_tools(self) -> list[dict[str, Any]]:
        return self.rpc("tools/list", {}).get("tools", [])

    def call_tool(self, name: str, arguments: dict[str, Any]) -> tuple[bool, dict[str, Any]]:
        res = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if "_rpc_error" in res:
            return True, {"error": res["_rpc_error"]}
        is_err = bool(res.get("isError"))
        content = res.get("content") or []
        text = content[0].get("text", "") if content and isinstance(content[0], dict) else ""
        try:
            parsed = json.loads(text)
        except Exception:
            parsed = {"text": text}
        return is_err, parsed if isinstance(parsed, dict) else {"result": parsed}

    def close(self) -> None:
        try:
            self.proc.terminate()
            self.proc.wait(timeout=5)
        except Exception:
            self.proc.kill()
        self.stderr_file.close()
        self.bridge_dir.cleanup()


def inline_schema(node: Any, defs: dict[str, Any] | None = None, root: dict[str, Any] | None = None) -> Any:
    if root is None and isinstance(node, dict):
        root = node
        defs = node.get("$defs") or node.get("definitions") or {}
    if isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/$defs/") and defs and ref[8:] in defs:
            return inline_schema(defs[ref[8:]], defs, root)
        if isinstance(ref, str) and ref.startswith("#/definitions/") and defs and ref[14:] in defs:
            return inline_schema(defs[ref[14:]], defs, root)
        return {
            k: inline_schema(v, defs, root)
            for k, v in node.items()
            if k not in ("$schema", "$defs", "definitions", "title")
        }
    if isinstance(node, list):
        return [inline_schema(x, defs, root) for x in node]
    return node


def type_matches(val: Any, expected: str) -> bool:
    return {
        "object": isinstance(val, dict),
        "array": isinstance(val, list),
        "string": isinstance(val, str),
        "integer": isinstance(val, int) and not isinstance(val, bool),
        "number": isinstance(val, (int, float)) and not isinstance(val, bool),
        "boolean": isinstance(val, bool),
        "null": val is None,
    }.get(expected, True)


def validate_schema(value: Any, schema: dict[str, Any]) -> list[str]:
    """Minimal JSON Schema validator for schemars tool input schemas (type/required/enum/anyOf/oneOf/allOf)."""
    errors: list[str] = []
    if not isinstance(schema, dict) or not schema:
        return errors
    if "anyOf" in schema:
        if not any(not validate_schema(value, s) for s in schema["anyOf"]):
            return ["value does not match anyOf branches"]
        return errors
    if "oneOf" in schema:
        matched = sum(1 for s in schema["oneOf"] if not validate_schema(value, s))
        if matched != 1:
            return [f"value matches {matched} oneOf branches (expected 1)"]
        return errors
    for s in schema.get("allOf", []):
        errors.extend(validate_schema(value, s))
    t = schema.get("type")
    if t is not None:
        types = t if isinstance(t, list) else [t]
        if not any(type_matches(value, x) for x in types):
            return [f"expected type {types}, got {type(value).__name__}"]
    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"value {value!r} not in enum {schema['enum']}")
    if isinstance(value, dict):
        for req in schema.get("required", []):
            if req not in value:
                errors.append(f"missing required field '{req}'")
        props = schema.get("properties") or {}
        for k, v in value.items():
            if k in props:
                for err in validate_schema(v, props[k]):
                    errors.append(f"{k}: {err}")
    if isinstance(value, list) and "items" in schema:
        for i, item in enumerate(value):
            for err in validate_schema(item, schema["items"]):
                errors.append(f"[{i}].{err}")
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if "minimum" in schema and value < schema["minimum"]:
            errors.append(f"{value} < minimum {schema['minimum']}")
        if "maximum" in schema and value > schema["maximum"]:
            errors.append(f"{value} > maximum {schema['maximum']}")
    return errors


def run_static(binary: str, tasks_data: dict[str, Any]) -> dict[str, Any]:
    tasks = tasks_data["tasks"]
    legacy_base = tasks_data["baseline_legacy"]
    legacy_names = set(legacy_base["tool_names"])

    # Reference full domain catalog (read-only flags from real server annotations).
    ref = StdioMcp(binary, ["--surface", "typed"])
    try:
        ref_tools = ref.list_tools()
    finally:
        ref.close()
    ro_by_name = {
        t["name"]: bool((t.get("annotations") or {}).get("readOnlyHint")) for t in ref_tools
    }

    legacy_direct_cov = sum(
        1 for t in tasks if set(t["legacy"]) & legacy_names
    )
    rows: list[dict[str, Any]] = [
        {
            "mode": "legacy_baseline (previous 291 tools, measured before changes)",
            "listed_tools": legacy_base["domain_tools"],
            "tools_list_bytes": legacy_base["tools_list_compact_bytes"],
            "approx_tokens": round(legacy_base["tools_list_compact_bytes"] / 4),
            "instructions_bytes": 3883,
            "annotated_tools": legacy_base["annotated_tools"],
            "direct_list_tasks": f"{legacy_direct_cov}/{len(tasks)}",
            "effective_reach_tasks": f"{legacy_direct_cov}/{len(tasks)}",
            "search_recall_at_5": "n/a (no search)",
            "search_recall_at_1": "n/a",
            "search_misses_top5": [],
            "probes_passed": "baseline",
        }
    ]

    for cfg_name, args in CONFIGS.items():
        srv = StdioMcp(binary, args)
        try:
            tools = srv.list_tools()
            names = {t["name"] for t in tools}
            listed_bytes = len(json.dumps({"tools": tools}, separators=(",", ":")).encode())
            annotated = sum(1 for t in tools if t.get("annotations"))
            instructions_bytes = len((srv.init.get("instructions") or "").encode())

            probes: list[tuple[str, bool]] = []
            if "read_only" in cfg_name:
                e, d = srv.call_tool("track_write", {"action": "mute", "track_index": 0, "mute": True})
                probes.append(("direct write blocked", e and d.get("error", {}).get("code") == "READ_ONLY_PROFILE"))
                e, d = srv.call_tool("reaper_tool_call", {"name": "config_set", "arguments": {"key": "x", "value": 1, "dry_run": True}})
                probes.append(("meta config_set dry_run blocked", e and d.get("error", {}).get("code") == "READ_ONLY_PROFILE"))
                e, d = srv.call_tool("reaper_tool_call", {"name": "script_run", "arguments": {"code": "reaper.ShowMessageBox('hi','',0)"}})
                probes.append(("meta script_run blocked", e and d.get("error", {}).get("code") == "READ_ONLY_PROFILE"))
                e, d = srv.call_tool("reaper_tool_call", {"name": "track_read", "arguments": {"action": "get"}})
                probes.append(("meta read-only target validation works", d.get("error", {}).get("code") == "INVALID_PARAMETER"))
            else:
                e, d = srv.call_tool("reaper_tool_call", {"name": "item_take_edit", "arguments": {"action": "delete", "item_index": 0}})
                probes.append(("unreviewed mutation guarded", e and d.get("error", {}).get("code") == "DESCRIBE_REQUIRED" and "input_schema" in d["error"]))
                # After describe, planner validation still fires offline.
                srv.call_tool("reaper_tool_describe", {"name": "track_write"})
                e, d = srv.call_tool("reaper_tool_call", {"name": "track_write", "arguments": {"action": "channels", "track_index": 0, "channels": 3}})
                probes.append(("described mutation reaches real validation", d.get("error", {}).get("code") == "VALUE_OUT_OF_RANGE"))

            # Determine which expected tools the server allows under this profile via reaper_tool_describe.
            all_expected = sorted({e for task in tasks for e in task["expected"]})
            allowed_expected: set[str] = set()
            for i in range(0, len(all_expected), 20):
                desc = srv.call_tool("reaper_tool_describe", {"names": all_expected[i:i + 20]})[1]
                for item in desc.get("tools") or []:
                    if item.get("name") in all_expected:
                        allowed_expected.add(item["name"])

            direct_cov = 0
            reach_cov = 0
            s1 = 0
            s5 = 0
            denom_search = 0
            for task in tasks:
                exp = set(task["expected"])
                if exp & names:
                    direct_cov += 1
                eff_exp = exp & allowed_expected
                r = srv.call_tool("reaper_tool_search", {"query": task["prompt"], "limit": 5})[1]
                found = [x.get("name") for x in (r.get("tools") or [])]
                if eff_exp:
                    denom_search += 1
                    if found and found[0] in eff_exp:
                        s1 += 1
                    if set(found[:5]) & eff_exp:
                        s5 += 1
                if (exp & names) or (set(found[:5]) & exp):
                    reach_cov += 1

            passed = sum(1 for _, ok in probes if ok)
            search_label = f"{s5}/{denom_search}" if denom_search else "n/a"
            misses = []
            for task in tasks:
                eff_exp = set(task["expected"]) & allowed_expected
                if eff_exp:
                    r = srv.call_tool("reaper_tool_search", {"query": task["prompt"], "limit": 5})[1]
                    found = [x.get("name") for x in (r.get("tools") or [])]
                    if not (set(found[:5]) & eff_exp):
                        misses.append({"id": task["id"], "top5": found})
            rows.append(
                {
                    "mode": cfg_name,
                    "search_recall_at_1": f"{s1}/{denom_search}" if denom_search else "n/a",
                    "search_misses_top5": misses,
                    "listed_tools": len(tools),
                    "tools_list_bytes": listed_bytes,
                    "approx_tokens": round(listed_bytes / 4),
                    "instructions_bytes": instructions_bytes,
                    "annotated_tools": annotated,
                    "direct_list_tasks": f"{direct_cov}/{len(tasks)}",
                    "effective_reach_tasks": f"{reach_cov}/{len(tasks)}",
                    "search_recall_at_5": search_label,
                    "search_recall_at_1_count": s1,
                    "search_evaluable_tasks": denom_search,
                    "probes_passed": f"{passed}/{len(probes)}",
                    "probes_detail": {label: ok for label, ok in probes},
                }
            )
        finally:
            srv.close()
    return {"kind": "static", "legacy_baseline": {k: v for k, v in legacy_base.items() if k != "tool_names"}, "modes": rows}


def anthropic_turn(api_key: str, model: str, base_url: str, system: str, messages: list[dict], tools: list[dict]) -> dict:
    url = base_url.rstrip("/") + "/v1/messages"
    body = {
        "model": model,
        "max_tokens": 2048,
        "system": system,
        "messages": messages,
        "tools": tools,
    }
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"x-api-key": api_key, "anthropic-version": "2023-06-01", "content-type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=120) as resp:
        return json.loads(resp.read().decode())


def simulate_tool_call(
    tname: str,
    tin: dict[str, Any],
    expected: set[str],
    schema_map: dict[str, dict],
    ro_map: dict[str, bool],
    described: set[str],
    srv: StdioMcp,
) -> tuple[bool, Any, int, bool]:
    """Execute a simulated tool call offline. Returns (is_error, payload, schema_err_delta, target_hit)."""
    if tname == "reaper_tool_search":
        _, res = srv.call_tool(tname, tin)
        return False, res, 0, False
    if tname == "reaper_tool_describe":
        _, res = srv.call_tool(tname, tin)
        if isinstance(tin.get("name"), str):
            described.add(tin["name"])
        for n in tin.get("names") or []:
            if isinstance(n, str):
                described.add(n)
        for item in (res.get("tools") or []) if isinstance(res, dict) else []:
            if item.get("name"):
                described.add(item["name"])
        return False, res, 0, False

    if tname == "reaper_tool_call":
        target = tin.get("name") or ""
        targs = tin.get("arguments") if tin.get("arguments") is not None else {}
        if isinstance(targs, str):
            try:
                targs = json.loads(targs)
            except Exception:
                return True, {"success": False, "error": "arguments JSON string is invalid"}, 1, False
        if not isinstance(targs, dict):
            return True, {"success": False, "error": "arguments must be an object"}, 1, False
        target_ro = ro_map.get(target, False)
        is_dry = targs.get("dry_run") is True
        if not target_ro and target not in described and not is_dry:
            is_err, res = srv.call_tool(tname, tin)
            if isinstance(res, dict) and (res.get("error") or {}).get("code") == "DESCRIBE_REQUIRED":
                described.add(target)
            return is_err, res, 0, False
        schema = schema_map.get(target)
        if schema is None:
            # Legacy 1.4.0 alias name: ask server describe for mapping, then run real validation via dry_run only.
            _, dres = srv.call_tool("reaper_tool_describe", {"name": target})
            tools_d = (dres.get("tools") or []) if isinstance(dres, dict) else []
            if tools_d and isinstance(tools_d[0], dict) and tools_d[0].get("name"):
                repl = tools_d[0]["name"]
                rschema = tools_d[0].get("input_schema") or {}
                props = rschema.get("properties") or {}
                if props.get("dry_run") is not None and not targs.get("dry_run"):
                    dry_args = dict(targs)
                    dry_args["dry_run"] = True
                    is_err, dcall = srv.call_tool("reaper_tool_call", {"name": target, "arguments": dry_args})
                    ok_sim = not is_err and isinstance(dcall, dict) and dcall.get("success") is not False and (dcall.get("error") is None)
                    return (not ok_sim), {"success": ok_sim, "simulated": True, "alias_target": repl, "preview": dcall}, 0, (repl in expected or target in expected)
                desc_map = tools_d[0].get("argument_map") or {}
                fixed = desc_map.get("fixed_args") or {}
                ttrans = dict(fixed)
                for k in desc_map.get("forwarded_args") or []:
                    if k in targs:
                        ttrans[k] = targs[k]
                errs_t = validate_schema(ttrans, rschema)
                if errs_t:
                    return True, {"success": False, "simulated": True, "alias_target": repl, "validation_errors": errs_t}, 1, False
                return False, {"success": True, "simulated": True, "alias_target": repl, "data": {}}, 0, (repl in expected or target in expected)
        errs = validate_schema(targs, schema) if schema is not None else [f"unknown tool {target}"]
        if errs:
            return True, {"success": False, "simulated": True, "validation_errors": errs}, 1, False
        return False, {"success": True, "simulated": True, "data": {}}, 0, (target in expected)

    schema = schema_map.get(tname)
    errs = validate_schema(tin, schema) if schema is not None else [f"unknown tool {tname}"]
    if errs:
        return True, {"success": False, "simulated": True, "validation_errors": errs}, 1, False
    return False, {"success": True, "simulated": True, "data": {}}, 0, (tname in expected)


def http_post_json(url: str, headers: dict[str, str], body: dict[str, Any]) -> dict[str, Any]:
    req = urllib.request.Request(
        url, data=json.dumps(body).encode(),
        headers={**headers, "content-type": "application/json"}, method="POST",
    )
    with urllib.request.urlopen(req, timeout=120) as resp:
        return json.loads(resp.read().decode())


def to_anthropic_messages(internal: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out = []
    for m in internal:
        if m["role"] == "user":
            out.append({"role": "user", "content": [{"type": "text", "text": m["text"]}]})
        elif m["role"] == "assistant":
            blocks = []
            if m.get("text"):
                blocks.append({"type": "text", "text": m["text"]})
            for c in m.get("calls", []):
                blocks.append({"type": "tool_use", "id": c["id"], "name": c["name"], "input": c["input"]})
            out.append({"role": "assistant", "content": blocks})
        elif m["role"] == "tool":
            blocks = [
                {
                    "type": "tool_result",
                    "tool_use_id": r["id"],
                    "content": json.dumps(r["payload"]),
                    "is_error": r["is_error"],
                }
                for r in m["results"]
            ]
            out.append({"role": "user", "content": blocks})
    return out


def to_openai_messages(internal: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out = []
    for m in internal:
        if m["role"] == "user":
            out.append({"role": "user", "content": m["text"]})
        elif m["role"] == "assistant":
            msg: dict[str, Any] = {"role": "assistant", "content": m.get("text") or ""}
            if m.get("calls"):
                msg["tool_calls"] = [
                    {
                        "id": c["id"],
                        "type": "function",
                        "function": {"name": c["name"], "arguments": json.dumps(c["input"])},
                    }
                    for c in m["calls"]
                ]
            out.append(msg)
        elif m["role"] == "tool":
            for r in m["results"]:
                out.append({"role": "tool", "tool_call_id": r["id"], "content": json.dumps(r["payload"])})
    return out


def run_llm(binary: str, tasks_data: dict[str, Any], args: argparse.Namespace) -> dict[str, Any]:
    if args.llm_api == "anthropic":
        api_key = os.environ.get("ANTHROPIC_API_KEY") or args.api_key
        if not api_key:
            raise SystemExit("ANTHROPIC_API_KEY (or --api-key) is required for --llm-api anthropic")
        base_url = (args.base_url or "https://api.anthropic.com").rstrip("/")
    else:
        api_key = os.environ.get("OPENAI_API_KEY") or args.api_key or "unused"
        base_url = (args.base_url or "https://api.openai.com/v1").rstrip("/")
    model = args.model or ("claude-sonnet-4-5" if args.llm_api == "anthropic" else "gpt-4o-mini")

    ref = StdioMcp(binary, ["--surface", "typed"])
    try:
        all_domain = ref.list_tools()
    finally:
        ref.close()
    schema_map = {t["name"]: inline_schema(t["inputSchema"]) for t in all_domain}
    ro_map = {t["name"]: bool((t.get("annotations") or {}).get("readOnlyHint")) for t in all_domain}

    tasks = tasks_data["tasks"]
    if args.task_limit:
        tasks = tasks[: args.task_limit]

    cfg_names = args.llm_configs.split(",") if args.llm_configs else ["default_compact_all", "typed_all", "typed_core"]
    results: list[dict[str, Any]] = []

    for cfg_name in cfg_names:
        srv = StdioMcp(binary, CONFIGS[cfg_name])
        try:
            listed = srv.list_tools()
            compact = "compact" in cfg_name
            system = (
                "You control REAPER via MCP tools. Complete the user's task using the tools. "
                "Do not ask the user questions; act decisively. When finished, reply with DONE: and a one-line summary. "
                + (
                    "Tools not listed in your tool list can be found with reaper_tool_search(query), "
                    "inspected with reaper_tool_describe(name or names) and executed with reaper_tool_call(name, arguments). "
                    "Non-read-only tools via reaper_tool_call must be described first (DESCRIBE_REQUIRED gives schema without executing)."
                    if compact
                    else ""
                )
            )
            anth_tools = [
                {
                    "name": t["name"],
                    "description": t.get("description") or "",
                    "input_schema": inline_schema(t["inputSchema"]),
                }
                for t in listed
            ]
            oai_tools = [
                {
                    "type": "function",
                    "function": {
                        "name": t["name"],
                        "description": t.get("description") or "",
                        "parameters": inline_schema(t["inputSchema"]),
                    },
                }
                for t in listed
            ]

            ok_count = 0
            tot_in = tot_out = tot_turns = tot_schema_err = tot_calls = tot_search = tot_desc = 0
            for task in tasks:
                expected = set(task["expected"])
                internal: list[dict[str, Any]] = [{"role": "user", "text": task["prompt"]}]
                described: set[str] = set()
                target_valid_hit = False
                schema_errs = 0
                calls = searches = descs = 0
                t_in = t_out = turns = 0

                for _ in range(args.max_turns):
                    turns += 1
                    if args.llm_api == "anthropic":
                        data = http_post_json(
                            f"{base_url}/v1/messages",
                            {"x-api-key": api_key, "anthropic-version": "2023-06-01"},
                            {
                                "model": model, "max_tokens": 2048, "system": system,
                                "messages": to_anthropic_messages(internal), "tools": anth_tools,
                            },
                        )
                        usage = data.get("usage") or {}
                        t_in += usage.get("input_tokens", 0)
                        t_out += usage.get("output_tokens", 0)
                        calls_norm = []
                        text_parts = []
                        for block in data.get("content") or []:
                            if block.get("type") == "text":
                                text_parts.append(block.get("text") or "")
                            elif block.get("type") == "tool_use":
                                calls_norm.append({"id": block["id"], "name": block["name"], "input": block.get("input") or {}})
                        stop = not calls_norm or data.get("stop_reason") == "end_turn"
                    else:
                        data = http_post_json(
                            f"{base_url}/chat/completions",
                            {"Authorization": f"Bearer {api_key}"},
                            {
                                "model": model, "max_tokens": 2048,
                                "messages": [{"role": "system", "content": system}] + to_openai_messages(internal),
                                "tools": oai_tools,
                            },
                        )
                        usage = data.get("usage") or {}
                        t_in += usage.get("prompt_tokens", 0)
                        t_out += usage.get("completion_tokens", 0)
                        choice = (data.get("choices") or [{}])[0]
                        msg = choice.get("message") or {}
                        calls_norm = []
                        for tc in msg.get("tool_calls") or []:
                            fn = tc.get("function") or {}
                            raw_args = fn.get("arguments") or "{}"
                            try:
                                parsed_args = json.loads(raw_args) if isinstance(raw_args, str) else raw_args
                            except Exception:
                                parsed_args = {"__invalid_json": raw_args}
                            calls_norm.append({"id": tc["id"], "name": fn.get("name") or "", "input": parsed_args})
                        text_parts = [msg.get("content")] if msg.get("content") else []
                        stop = not calls_norm or choice.get("finish_reason") == "stop"

                    internal.append({"role": "assistant", "text": " ".join(text_parts) or None, "calls": calls_norm})
                    if stop:
                        break

                    results_block = []
                    for c in calls_norm:
                        calls += 1
                        tn = c["name"]
                        if tn == "reaper_tool_search":
                            searches += 1
                        elif tn == "reaper_tool_describe":
                            descs += 1
                        is_err, payload, derr, hit = simulate_tool_call(
                            tn, c["input"], expected, schema_map, ro_map, described, srv
                        )
                        schema_errs += derr
                        target_valid_hit = target_valid_hit or hit
                        results_block.append({"id": c["id"], "payload": payload, "is_error": is_err})
                    internal.append({"role": "tool", "results": results_block})
                    if target_valid_hit and args.stop_on_target:
                        break

                if target_valid_hit:
                    ok_count += 1
                tot_in += t_in
                tot_out += t_out
                tot_turns += turns
                tot_schema_err += schema_errs
                tot_calls += calls
                tot_search += searches
                tot_desc += descs
                print(f"  [{cfg_name}] {task['id']}: hit={target_valid_hit} turns={turns} schema_errs={schema_errs}", flush=True)

            n = max(1, len(tasks))
            results.append(
                {
                    "mode": cfg_name,
                    "tasks_ok": f"{ok_count}/{len(tasks)}",
                    "task_success_rate": round(ok_count / n, 4),
                    "avg_turns": round(tot_turns / n, 2),
                    "avg_tool_calls": round(tot_calls / n, 2),
                    "avg_search_calls": round(tot_search / n, 2),
                    "avg_describe_calls": round(tot_desc / n, 2),
                    "total_schema_error_calls": tot_schema_err,
                    "avg_input_tokens_per_task": round(tot_in / n),
                    "avg_output_tokens_per_task": round(tot_out / n),
                }
            )
        finally:
            srv.close()
    return {
        "kind": "llm_tool_selection_offline_bridge_intercepted",
        "model": model,
        "llm_api": args.llm_api,
        "note": "Domain executions were simulated against exact inputSchema (no REAPER mutations). Search/describe and DESCRIBE_REQUIRED guard ran against the real MCP server.",
        "modes": results,
    }


def print_markdown_table(report: dict[str, Any]) -> None:
    if report["kind"] == "static":
        cols = [
            ("mode", "Mode"),
            ("listed_tools", "Listed"),
            ("tools_list_bytes", "tools/list B"),
            ("approx_tokens", "~Tokens(B/4)"),
            ("annotated_tools", "Annotated"),
            ("direct_list_tasks", "Direct tasks"),
            ("effective_reach_tasks", "Reachable tasks"),
            ("search_recall_at_5", "Search R@5 (in-profile)"),
            ("search_recall_at_1", "Search R@1"),
            ("probes_passed", "Safety probes"),
        ]
    else:
        cols = [
            ("mode", "Mode"),
            ("tasks_ok", "Tasks OK"),
            ("task_success_rate", "Success"),
            ("avg_turns", "Avg turns"),
            ("avg_tool_calls", "Calls/task"),
            ("avg_search_calls", "Search/task"),
            ("avg_describe_calls", "Describe/task"),
            ("total_schema_error_calls", "Schema errs"),
            ("avg_input_tokens_per_task", "Avg in tok"),
            ("avg_output_tokens_per_task", "Avg out tok"),
        ]
    print("\n| " + " | ".join(h for _, h in cols) + " |")
    print("|" + "|".join("---" for _ in cols) + "|")
    for row in report["modes"]:
        print("| " + " | ".join(str(row.get(k, "—")) for k, _ in cols) + " |")
    print()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--mode", choices=["static", "llm"], default="static")
    ap.add_argument("--binary", default=str(Path(__file__).resolve().parent.parent / "target" / "debug" / "stainless-reaper-mcp"))
    ap.add_argument("--tasks-file", default=str(Path(__file__).resolve().parent / "mcp_surface_eval_tasks.json"))
    ap.add_argument("--json-out", default=None)
    ap.add_argument("--llm-api", choices=["anthropic", "openai"], default="anthropic")
    ap.add_argument("--model", default=None)
    ap.add_argument("--base-url", default=None)
    ap.add_argument("--api-key", default=None)
    ap.add_argument("--max-turns", type=int, default=8)
    ap.add_argument("--llm-configs", default=None, help="Comma-separated config names for LLM mode")
    ap.add_argument("--task-limit", type=int, default=0)
    ap.add_argument("--stop-on-target", action="store_true", help="Stop task loop as soon as a valid expected tool call is seen")
    args = ap.parse_args()

    tasks_data = json.loads(Path(args.tasks_file).read_text(encoding="utf-8"))
    if args.mode == "static":
        report = run_static(args.binary, tasks_data)
    else:
        report = run_llm(args.binary, tasks_data, args)
    print_markdown_table(report)
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"Wrote {args.json_out}")


if __name__ == "__main__":
    main()
