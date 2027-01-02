#!/usr/bin/env python3
"""Isolated live functional checks for stainless-reaper-mcp against a real REAPER instance (Windows and Linux).

Runs a disposable REAPER instance with an isolated -cfgfile resource directory and isolated APPDATA
for the MCP child processes. Never touches the user's %APPDATA%\\REAPER scripts, bridge data, or .rpp files.
Project edits happen in the isolated temp project; the Lua name check saves one test .rpp inside that
same isolated temp directory and everything is removed on teardown.

Primary target is Windows (uses Win32 DialogGuardian and is what --strict-known-issues / --include-hang-probe
CI expects). On Linux run under xvfb-run with libgtk-3 and libXtst installed: script downloads/extracts the
official Linux REAPER .tar.xz via stdlib, sets linux_audio_mode=2 (Dummy Audio, no audio-device modal), and
uses an X11/XTest guardian that closes About REAPER, chooses New instance on ReaScript task control
dialogs and records ReaScript error dialogs. On Linux the
non-gating known-issue probes are not strict-gated unless --strict-known-issues is explicitly passed.

Core checks fail with exit code 1 on any failure. Known-issue probes report open bugs separately and only
fail the run when --strict-known-issues is passed.
"""
from __future__ import annotations

import argparse
import ctypes
import json
import os
import queue
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request
from ctypes import wintypes
from pathlib import Path
from typing import Any

try:
    import reaper_extended_suites as extended_suites
except ImportError:  # imported by path without tests/live on sys.path
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import reaper_extended_suites as extended_suites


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


class DialogGuardian:
    """Background thread dismissing REAPER startup/evaluation dialogs belonging ONLY to our portable exe."""

    def __init__(self, reaper_exe: Path) -> None:
        self.reaper_exe = reaper_exe
        self.exe_norm = str(reaper_exe).lower()
        self.stop_event = threading.Event()
        self.script_errors: list[str] = []
        self.seen_dialogs: list[str] = []
        self.startup_phase = True
        self.thread: threading.Thread | None = None
        self.u = ctypes.WinDLL("user32", use_last_error=True)
        self.k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self.CB = ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM)
        self.u.EnumWindows.argtypes = [self.CB, wintypes.LPARAM]
        self.u.EnumChildWindows.argtypes = [wintypes.HWND, self.CB, wintypes.LPARAM]
        self.u.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        self.u.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        self.u.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        self.u.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
        self.u.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
        self.u.IsWindowEnabled.argtypes = [wintypes.HWND]
        self.u.SetForegroundWindow.argtypes = [wintypes.HWND]
        self.k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        self.k32.OpenProcess.restype = wintypes.HANDLE
        self.k32.QueryFullProcessImageNameW.argtypes = [
            wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)
        ]
        self.k32.CloseHandle.argtypes = [wintypes.HANDLE]

    def _proc_matches(self, pid: int) -> bool:
        h = self.k32.OpenProcess(0x1000, False, pid)
        if not h:
            return False
        try:
            buf = ctypes.create_unicode_buffer(1024)
            sz = wintypes.DWORD(1024)
            ok = self.k32.QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(sz))
            return bool(ok) and buf.value.lower() == self.exe_norm
        finally:
            self.k32.CloseHandle(h)

    def reaper_pids(self) -> set[int]:
        pids: set[int] = set()

        def cb(h: int, _lp: int) -> bool:
            p = wintypes.DWORD()
            self.u.GetWindowThreadProcessId(h, ctypes.byref(p))
            if p.value and p.value not in pids and self._proc_matches(p.value):
                pids.add(p.value)
            return True

        self.u.EnumWindows(self.CB(cb), 0)
        return pids

    def _enum_dialogs(self) -> list[tuple[int, str, list[tuple[int, str, str]]]]:
        result: list[tuple[int, str, list[tuple[int, str, str]]]] = []

        def cb(h: int, _lp: int) -> bool:
            p = wintypes.DWORD()
            self.u.GetWindowThreadProcessId(h, ctypes.byref(p))
            if not self._proc_matches(p.value):
                return True
            cc = ctypes.create_unicode_buffer(64)
            self.u.GetClassNameW(h, cc, 64)
            tt = ctypes.create_unicode_buffer(256)
            self.u.GetWindowTextW(h, tt, 256)
            if cc.value == "#32770" or "About REAPER" in tt.value:
                children: list[tuple[int, str, str]] = []

                def bc(ch: int, _l2: int) -> bool:
                    c2 = ctypes.create_unicode_buffer(64)
                    self.u.GetClassNameW(ch, c2, 64)
                    b = ctypes.create_unicode_buffer(2048)
                    self.u.GetWindowTextW(ch, b, 2048)
                    if c2.value == "Edit" and not b.value:
                        eb = ctypes.create_unicode_buffer(8192)
                        self.u.SendMessageW(ch, 0x000D, 8192, ctypes.cast(eb, ctypes.c_void_p).value)
                        b.value = eb.value
                    children.append((ch, c2.value, b.value))
                    return True

                self.u.EnumChildWindows(h, self.CB(bc), 0)
                result.append((h, tt.value, children))
            return True

        self.u.EnumWindows(self.CB(cb), 0)
        return result

    def _pass_once(self) -> None:
        for h, title, children in self._enum_dialogs():
            buttons = [(ch, txt) for ch, cls, txt in children if cls == "Button"]
            statics = " ".join(txt for _, cls, txt in children if cls == "Static")
            body_l = statics.lower()
            title_l = title.lower()

            def click_label(prefixes: list[str]) -> bool:
                for want in prefixes:
                    for ch, txt in buttons:
                        clean = txt.replace("&", "").strip().lower()
                        if clean.startswith(want) and self.u.IsWindowEnabled(ch):
                            self.u.SendMessageW(ch, 0x00F5, 0, 0)
                            return True
                return False

            if "about reaper" in title_l:
                label = " ".join(t for _, t in buttons)
                key = f"about:{label}"
                if key not in self.seen_dialogs:
                    self.seen_dialogs.append(key)
                for ch, txt in buttons:
                    if "still evaluating" in txt.lower() and self.u.IsWindowEnabled(ch):
                        self.u.SetForegroundWindow(h)
                        self.u.SendMessageW(ch, 0x00F5, 0, 0)
                continue
            key = f"{title}:{[t for _, t in buttons]}:{statics[:100]}"
            if key not in self.seen_dialogs:
                self.seen_dialogs.append(key)
            if "reascript error" in title_l:
                msg = statics.strip() or title
                if msg not in self.script_errors:
                    self.script_errors.append(msg)
                self.u.PostMessageW(h, 0x0010, 0, 0)
                continue
            if "scanning vst" in title_l:
                continue
            if "task control" in title_l:
                click_label(["new instance"])
                continue
            if "audio device" in body_l or "scan system" in body_l or "audio" in title_l:
                if not click_label(["no", "нет"]):
                    if buttons:
                        self.u.SendMessageW(buttons[-1][0], 0x00F5, 0, 0)
            elif click_label(["still evaluating", "ok", "ок", "close", "закрыть"]):
                pass
            elif self.startup_phase and "save" not in body_l and "сохран" not in body_l:
                click_label(["no", "нет"])

    def run(self) -> None:
        while not self.stop_event.is_set():
            try:
                self._pass_once()
            except Exception as exc:  # pragma: no cover - diagnostic guard
                self.seen_dialogs.append(f"watcher-error:{exc}")
            time.sleep(0.25)

    def start(self) -> None:
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def stop(self) -> None:
        self.stop_event.set()
        if self.thread:
            self.thread.join(timeout=3)


class LinuxDialogGuardian:
    """Minimal X11/XTest guardian for Linux REAPER under Xvfb (Dummy Audio configured in reaper.ini)."""

    def __init__(self, reaper_exe: Path) -> None:
        self.reaper_exe = reaper_exe
        self.exe_name = reaper_exe.name.lower()
        self.stop_event = threading.Event()
        self.script_errors: list[str] = []
        self.seen_dialogs: list[str] = []
        self.startup_phase = True
        self.thread: threading.Thread | None = None
        self.proc_pid: int | None = None

        self.x11 = ctypes.CDLL("libX11.so.6")
        self.xtst = ctypes.CDLL("libXtst.so.6")
        c_void_p, c_ulong, c_int, c_uint, c_long, c_char_p = (
            ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_uint, ctypes.c_long, ctypes.c_char_p
        )
        self._err_cb = ctypes.CFUNCTYPE(c_int, c_void_p, c_void_p)(lambda _d, _e: 0)
        self.x11.XSetErrorHandler.argtypes = [ctypes.CFUNCTYPE(c_int, c_void_p, c_void_p)]
        self.x11.XSetErrorHandler.restype = ctypes.c_void_p
        self.x11.XSetErrorHandler(self._err_cb)

        self.x11.XOpenDisplay.argtypes = [c_char_p]
        self.x11.XOpenDisplay.restype = c_void_p
        self.x11.XDefaultRootWindow.argtypes = [c_void_p]
        self.x11.XDefaultRootWindow.restype = c_ulong
        self.x11.XQueryTree.argtypes = [c_void_p, c_ulong, ctypes.POINTER(c_ulong), ctypes.POINTER(c_ulong), ctypes.POINTER(ctypes.POINTER(c_ulong)), ctypes.POINTER(c_int)]
        self.x11.XFetchName.argtypes = [c_void_p, c_ulong, ctypes.POINTER(c_char_p)]
        self.x11.XFree.argtypes = [c_void_p]
        self.x11.XCloseDisplay.argtypes = [c_void_p]
        self.x11.XFlush.argtypes = [c_void_p]
        self.x11.XRaiseWindow.argtypes = [c_void_p, c_ulong]
        self.x11.XSetInputFocus.argtypes = [c_void_p, c_ulong, c_int, c_ulong]
        self.x11.XStringToKeysym.argtypes = [c_char_p]
        self.x11.XStringToKeysym.restype = c_ulong
        self.x11.XKeysymToKeycode.argtypes = [c_void_p, c_ulong]
        self.x11.XKeysymToKeycode.restype = ctypes.c_ubyte
        self.xtst.XTestFakeKeyEvent.argtypes = [c_void_p, c_uint, c_int, c_ulong]
        self.xtst.XTestFakeKeyEvent.restype = c_int
        self.xtst.XTestFakeMotionEvent.argtypes = [c_void_p, c_int, c_int, c_int, c_ulong]
        self.xtst.XTestFakeButtonEvent.argtypes = [c_void_p, c_uint, c_int, c_ulong]

        class WinAttrs(ctypes.Structure):
            _fields_ = [
                ("x", c_int), ("y", c_int), ("width", c_int), ("height", c_int), ("border_width", c_int),
                ("depth", c_int), ("visual", c_void_p), ("root", c_ulong), ("cls", c_int),
                ("bit_gravity", c_int), ("win_gravity", c_int), ("backing_store", c_int),
                ("backing_planes", c_ulong), ("backing_pixel", c_ulong), ("save_under", c_int),
                ("colormap", c_ulong), ("map_installed", c_int), ("map_state", c_int),
                ("all_event_masks", c_long), ("your_event_mask", c_long), ("do_not_propagate_mask", c_long),
                ("override_redirect", c_int), ("screen", c_void_p),
            ]

        self._win_attrs_cls = WinAttrs
        self.x11.XGetWindowAttributes.argtypes = [c_void_p, c_ulong, ctypes.POINTER(WinAttrs)]

    def _viewable_windows(self) -> list[tuple[int, str]]:
        d = self.x11.XOpenDisplay(None)
        if not d:
            return []
        out: list[tuple[int, str]] = []

        def walk(w: int) -> None:
            a = self._win_attrs_cls()
            viewable = bool(self.x11.XGetWindowAttributes(d, w, ctypes.byref(a))) and a.map_state == 2
            if viewable:
                name = ctypes.c_char_p()
                if self.x11.XFetchName(d, w, ctypes.byref(name)) and name.value:
                    out.append((w, name.value.decode("utf-8", "replace")))
                    self.x11.XFree(name)
            r, pr, children, n = (ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(), ctypes.c_int())
            if self.x11.XQueryTree(d, w, ctypes.byref(r), ctypes.byref(pr), ctypes.byref(children), ctypes.byref(n)):
                for i in range(n.value):
                    walk(children[i])
                if children:
                    self.x11.XFree(children)

        try:
            walk(self.x11.XDefaultRootWindow(d))
        finally:
            self.x11.XCloseDisplay(d)
        return out

    def _press_escape(self, win: int) -> None:
        d = self.x11.XOpenDisplay(None)
        if not d:
            return
        try:
            ks = self.x11.XStringToKeysym(b"Escape")
            kc = self.x11.XKeysymToKeycode(d, ks)
            self.x11.XRaiseWindow(d, win)
            self.x11.XSetInputFocus(d, win, 1, 0)
            self.xtst.XTestFakeKeyEvent(d, kc, 1, 0)
            self.xtst.XTestFakeKeyEvent(d, kc, 0, 0)
            self.x11.XFlush(d)
        finally:
            self.x11.XCloseDisplay(d)

    def _click_new_instance(self, win: int) -> None:
        d = self.x11.XOpenDisplay(None)
        if not d:
            return
        try:
            a = self._win_attrs_cls()
            if not self.x11.XGetWindowAttributes(d, win, ctypes.byref(a)):
                return
            self.x11.XRaiseWindow(d, win)
            self.x11.XSetInputFocus(d, win, 1, 0)
            self.x11.XFlush(d)
            time.sleep(0.05)
            tx = int(a.width * 0.526)
            ty = int(a.height * 0.84)
            self.xtst.XTestFakeMotionEvent(d, -1, a.x + tx, a.y + ty, 0)
            self.xtst.XTestFakeButtonEvent(d, 1, 1, 0)
            self.xtst.XTestFakeButtonEvent(d, 1, 0, 0)
            self.x11.XFlush(d)
        finally:
            self.x11.XCloseDisplay(d)

    def _pass_once(self) -> None:
        for w, title in self._viewable_windows():
            tl = title.lower()
            if "about reaper" in tl:
                if title not in self.seen_dialogs:
                    self.seen_dialogs.append(title)
                self._press_escape(w)
            elif "task control" in tl:
                if title not in self.seen_dialogs:
                    self.seen_dialogs.append(title)
                self._click_new_instance(w)
            elif "reascript" in tl and "error" in tl:
                if title not in self.script_errors:
                    self.script_errors.append(title)
                self._press_escape(w)

    def reaper_pids(self) -> set[int]:
        return {self.proc_pid} if self.proc_pid else set()

    def run(self) -> None:
        while not self.stop_event.is_set():
            try:
                self._pass_once()
            except Exception as exc:  # pragma: no cover - diagnostic guard
                self.seen_dialogs.append(f"watcher-error:{exc}")
            self.stop_event.wait(0.3)

    def start(self) -> None:
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def stop(self) -> None:
        self.stop_event.set()
        if self.thread:
            self.thread.join(timeout=3)


class McpClient:
    def __init__(self, binary: Path, env: dict[str, str], extra_args: list[str] | None = None) -> None:
        cmd = [str(binary)] + (extra_args or [])
        self.proc = subprocess.Popen(
            cmd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            bufsize=1,
        )
        self.messages: queue.Queue[dict[str, Any]] = queue.Queue()
        self.stderr_lines: list[str] = []
        self.non_json_stdout: list[str] = []
        self._next_id = 0

        def out_reader() -> None:
            assert self.proc.stdout is not None
            for line in self.proc.stdout:
                line = line.strip()
                if not line:
                    continue
                try:
                    self.messages.put(json.loads(line))
                except json.JSONDecodeError:
                    self.non_json_stdout.append(line)

        def err_reader() -> None:
            assert self.proc.stderr is not None
            for line in self.proc.stderr:
                self.stderr_lines.append(line.rstrip())
                if len(self.stderr_lines) > 200:
                    del self.stderr_lines[0]

        threading.Thread(target=out_reader, daemon=True).start()
        threading.Thread(target=err_reader, daemon=True).start()
        self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "reaper-windows-e2e", "version": "1.0"},
            },
            timeout=30,
        )
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

    def _send(self, obj: dict[str, Any]) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(obj, separators=(",", ":")) + "\n")
        self.proc.stdin.flush()

    def rpc(self, method: str, params: dict[str, Any], timeout: float = 60.0) -> dict[str, Any]:
        self._next_id += 1
        req_id = self._next_id
        self._send({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(
                    f"MCP {method} timed out after {timeout}s; stderr tail: {self.stderr_lines[-15:]}"
                )
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"MCP server exited rc={self.proc.returncode}; stderr: {self.stderr_lines[-20:]}"
                )
            try:
                msg = self.messages.get(timeout=min(rem, 0.25))
            except queue.Empty:
                continue
            if msg.get("id") == req_id:
                if "error" in msg:
                    raise RuntimeError(f"MCP JSON-RPC error for {method}: {msg['error']}")
                return msg.get("result", {})

    def tools_list(self) -> list[dict[str, Any]]:
        return self.rpc("tools/list", {}, timeout=60).get("tools", [])

    def call(
        self, tool: str, args: dict[str, Any] | None = None, timeout: float = 90.0
    ) -> tuple[dict[str, Any], bool]:
        res = self.rpc(
            "tools/call", {"name": tool, "arguments": args or {}}, timeout=timeout
        )
        is_error = bool(res.get("isError"))
        content = res.get("content") or []
        text = content[0].get("text", "") if content and isinstance(content[0], dict) else ""
        try:
            body = json.loads(text)
            if not isinstance(body, dict):
                body = {"value": body}
        except Exception:
            body = {"raw_text": text}
        return body, is_error

    def close(self) -> None:
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except Exception:
            pass
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)


class E2E:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.results: list[dict[str, Any]] = []
        self.probes: list[dict[str, Any]] = []
        self.clients: list[McpClient] = []
        self.guardian: DialogGuardian | None = None
        self.reaper_exe: Path | None = None

    def _write_report(self) -> None:
        if getattr(self.args, "report", ""):
            p = Path(self.args.report)
            p.parent.mkdir(parents=True, exist_ok=True)
            failed = [r for r in self.results if not r["passed"]]
            p.write_text(json.dumps({"summary": {"core_passed": sum(1 for r in self.results if r["passed"]), "core_failed": len(failed), "total_core": len(self.results), "probes": self.probes, "failures": failed}, "checks": self.results}, indent=2, ensure_ascii=False), encoding="utf-8")

    def check(self, name: str, fn) -> None:
        t0 = time.time()
        try:
            info = fn()
            dt = time.time() - t0
            self.results.append({"name": name, "passed": True, "seconds": round(dt, 2), "info": info or {}})
            print(f"[PASS] {name} ({dt:.1f}s)", flush=True)
            self._write_report()
        except Exception as exc:
            dt = time.time() - t0
            self.results.append({"name": name, "passed": False, "seconds": round(dt, 2), "error": str(exc)})
            print(f"[FAIL] {name} ({dt:.1f}s): {exc}", flush=True)
        self._write_report()

    def probe(self, name: str, fn) -> None:
        try:
            outcome = fn()
            self.probes.append({"name": name, **outcome})
            print(f"[PROBE] {name}: {json.dumps(outcome, ensure_ascii=False)}", flush=True)
        except Exception as exc:
            self.probes.append({"name": name, "error": str(exc)})
            print(f"[PROBE-ERROR] {name}: {exc}", flush=True)

    def setup_environment(self) -> None:
        work = Path(self.args.workdir) if self.args.workdir else Path(
            tempfile.mkdtemp(prefix="reaper-mcp-e2e-")
        )
        work.mkdir(parents=True, exist_ok=True)
        self.work = work.resolve()
        self.binary = Path(self.args.binary).resolve()
        require(self.binary.is_file(), f"MCP binary not found: {self.binary}")

        is_linux = sys.platform.startswith("linux")
        portable_dir = self.work / "reaper-portable"
        portable_dir.mkdir(parents=True, exist_ok=True)
        if self.args.reaper_exe:
            src_exe = Path(self.args.reaper_exe).resolve()
            require(src_exe.is_file(), f"--reaper-exe not found: {src_exe}")
            src_dir = src_exe.parent
            if is_linux:
                for item in src_dir.iterdir():
                    if item.is_dir():
                        shutil.copytree(item, portable_dir / item.name, dirs_exist_ok=True)
                    elif not item.name.startswith("Uninstall"):
                        shutil.copy2(item, portable_dir / item.name)
                self.reaper_exe = portable_dir / src_exe.name
                self.reaper_exe.chmod(self.reaper_exe.stat().st_mode | 0o111)
            else:
                for item in src_dir.iterdir():
                    if item.name in ("Plugins", "InstallData", "Docs", "ColorThemes"):
                        shutil.copytree(item, portable_dir / item.name, dirs_exist_ok=True)
                    elif item.is_file() and item.suffix.lower() in (".exe", ".dll", ".ini", ".txt"):
                        if item.name.startswith("Uninstall"):
                            continue
                        shutil.copy2(item, portable_dir / item.name)
                self.reaper_exe = portable_dir / "reaper.exe"
        elif is_linux:
            ver = os.environ.get("REAPER_E2E_REAPER_VERSION", "7.86")
            compact = ver.replace(".", "")
            url = f"https://www.reaper.fm/files/{ver.split('.')[0]}.x/reaper{compact}_linux_x86_64.tar.xz"
            tarball = self.work / "reaper-linux.tar.xz"
            print(f"Downloading REAPER Linux {ver} from {url}", flush=True)
            req = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0 reaper-mcp-e2e"})
            with urllib.request.urlopen(req, timeout=180) as r, open(tarball, "wb") as f:
                shutil.copyfileobj(r, f)
            with tarfile.open(tarball, "r:xz") as tf:
                tf.extractall(portable_dir, filter="data")
            # Official tarball wraps files in reaper_linux_x86_64/REAPER/reaper (outer name varies by version).
            found_bins = sorted(
                p for p in portable_dir.rglob("reaper")
                if p.is_file() and p.parent.name == "REAPER"
            )
            require(bool(found_bins), f"Linux REAPER binary missing after tar.xz extract under {portable_dir}")
            self.reaper_exe = found_bins[0]
            self.reaper_exe.chmod(self.reaper_exe.stat().st_mode | 0o111)
        else:
            ver = os.environ.get("REAPER_E2E_REAPER_VERSION", "7.86")
            compact = ver.replace(".", "")
            url = f"https://www.reaper.fm/files/{ver.split('.')[0]}.x/reaper{compact}_x64-install.exe"
            installer = self.work / "reaper-install.exe"
            print(f"Downloading REAPER {ver} from {url}", flush=True)
            try:
                subprocess.run(["curl.exe", "-fL", "--retry", "3", "-o", str(installer), url], check=True, timeout=180)
            except Exception:
                req = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0 reaper-mcp-e2e"})
                with urllib.request.urlopen(req, timeout=180) as r, open(installer, "wb") as f:
                    shutil.copyfileobj(r, f)
            seven_zip = shutil.which("7z") or (r"C:\Program Files\7-Zip\7z.exe" if Path(r"C:\Program Files\7-Zip\7z.exe").is_file() else None)
            require(seven_zip is not None, "7z is required to extract the REAPER installer (preinstalled on windows-latest runners)")
            res7z = subprocess.run(
                [seven_zip, "x", "-y", f"-o{portable_dir}", str(installer)],
                capture_output=True,
                text=True,
                timeout=120,
            )
            require(res7z.returncode == 0, f"7z extraction failed rc={res7z.returncode}: {res7z.stdout[-1500:]} {res7z.stderr[-500:]}")
            for d in portable_dir.iterdir():
                if d.is_dir() and d.name.startswith("$INSTDIR"):
                    target = portable_dir / "InstallData"
                    if not target.exists():
                        shutil.move(str(d), str(target))
                    else:
                        shutil.rmtree(d, ignore_errors=True)
            self.reaper_exe = portable_dir / "reaper.exe"
        require(self.reaper_exe and self.reaper_exe.is_file(), "Portable reaper.exe missing after install")

        self.appdata = self.work / "appdata"
        self.res = self.appdata / "REAPER"
        self.scripts = self.res / "Scripts"
        self.scripts.mkdir(parents=True, exist_ok=True)
        self.bridge_root = self.scripts / "reaper_unified_bridge_data"
        self.eel_root = self.bridge_root / "adapters" / "eel2"

        if is_linux:
            self.ini = self.res / "reaper.ini"
            self.ini.write_text(
                f"[reaper]\nlastprojdir={self.res.as_posix()}\n"
                "linux_audio_mode=2\nsplash=0\nrenderclosewhendone=4\n",
                encoding="utf-8",
            )
        else:
            # Seed VST scan caches from host user cache if present (only plugin metadata caches, no scripts/configs).
            real_res = Path(os.environ.get("APPDATA", "")) / "REAPER"
            if real_res.is_dir():
                for name in (
                    "reaper-vstplugins64.ini",
                    "reaper-vstplugins.ini",
                    "reaper-clapplugins.ini",
                    "reaper-fxtags.ini",
                ):
                    if (real_res / name).is_file():
                        shutil.copy2(real_res / name, self.res / name)

            audio_block = ""
            host_ini = real_res / "reaper.ini"
            if host_ini.is_file():
                lines = host_ini.read_text(encoding="utf-8", errors="replace").splitlines()
                in_audio = False
                for line in lines:
                    if line.strip() == "[audioconfig]":
                        in_audio = True
                        audio_block += line + "\n"
                        continue
                    if in_audio:
                        if line.startswith("["):
                            break
                        audio_block += line + "\n"

            self.ini = self.res / "reaper.ini"
            self.ini.write_text(
                f"[reaper]\nlastprojdir={self.res.as_posix()}\n"
                f"vstpath64={(self.res / 'no_vst').as_posix()}\n"
                f"vstpath={(self.res / 'no_vst').as_posix()}\n"
                "splash=0\n" + audio_block,
                encoding="utf-8",
            )

        env = self.child_env()
        inst = subprocess.run(
            [str(self.binary), "install", "--scripts-dir", str(self.scripts), "--json"],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        require(inst.returncode == 0, f"bridge install failed: {inst.stdout}\n{inst.stderr}")
        self.bridge_root = self.scripts / "reaper_unified_bridge_data"
        self.eel_root = self.bridge_root / "adapters" / "eel2"
        self.lua_script = self.scripts / "stainless_reaper_mcp_bridge.lua"
        self.eel_script = self.scripts / "stainless_reaper_mcp_bridge.eel"

        self.trigger = self.res / "start_bridges.flag"
        (self.scripts / "__startup.lua").write_text(
            f'''local flag = [[{self.trigger.as_posix()}]]
local function tick()
  local f = io.open(flag, "rb")
  if f then
    f:close()
    os.remove(flag)
    local files = {{ [[{self.lua_script.as_posix()}]], [[{self.eel_script.as_posix()}]] }}
    for _, p in ipairs(files) do
      local id = reaper.AddRemoveReaScript(true, 0, p, false)
      if id and id > 0 then reaper.Main_OnCommand(id, 0) end
    end
    return
  end
  reaper.defer(tick)
end
reaper.defer(tick)
''',
            encoding="utf-8",
        )
        self.trigger.write_text("start", encoding="utf-8")

        self.guardian = LinuxDialogGuardian(self.reaper_exe) if is_linux else DialogGuardian(self.reaper_exe)
        self.guardian.start()
        t0 = time.time()
        self.reaper_proc = subprocess.Popen(
            [str(self.reaper_exe), "-cfgfile", str(self.ini), "-new", "-nosplash"],
            cwd=str(self.res),
            env=env,
        )
        if is_linux:
            self.guardian.proc_pid = self.reaper_proc.pid

        lhb = self.bridge_root / "heartbeat.json"
        ehb = self.eel_root / "heartbeat.json"
        deadline = time.time() + 100
        while time.time() < deadline:
            require(
                not (self.guardian and self.guardian.script_errors),
                f"ReaScript error during bridge startup: {self.guardian.script_errors if self.guardian else []}",
            )
            if lhb.exists() and ehb.exists():
                m1 = (lhb.stat().st_mtime_ns, ehb.stat().st_mtime_ns)
                time.sleep(1.3)
                m2 = (lhb.stat().st_mtime_ns, ehb.stat().st_mtime_ns)
                if m1 != m2:
                    print(f"Both bridges ticking in {time.time() - t0:.1f}s", flush=True)
                    if self.guardian:
                        self.guardian.startup_phase = False
                    return
            time.sleep(0.5)
        raise RuntimeError(
            f"Timed out waiting for both bridges to tick; lua_hb={lhb.exists()} eel_hb={ehb.exists()}"
        )

    def child_env(self) -> dict[str, str]:
        env = dict(os.environ)
        env["APPDATA"] = str(self.appdata)
        env["REAPER_RESOURCE_PATH"] = str(self.res)
        env["STAINLESS_REAPER_MCP_AUTO_SETUP"] = "0"
        env["STAINLESS_REAPER_MCP_BRIDGE_ADAPTER"] = "eel2"
        env["STAINLESS_REAPER_MCP_EEL2_FALLBACK"] = "true"
        if hasattr(self, "bridge_root"):
            env["REAPER_UNIFIED_BRIDGE_DIR"] = str(self.bridge_root)
        return env

    def client(self, extra_args: list[str] | None = None, env_extra: dict[str, str] | None = None) -> McpClient:
        env = self.child_env()
        if env_extra:
            env.update(env_extra)
        c = McpClient(self.binary, env, extra_args)
        self.clients.append(c)
        return c

    def call_meta(
        self, c: McpClient, name: str, args: dict[str, Any], timeout: float = 90.0
    ) -> tuple[dict[str, Any], bool]:
        return c.call("reaper_tool_call", {"name": name, "arguments": args}, timeout=timeout)

    def run_lua(self, c: McpClient, code: str, timeout: float = 40.0) -> Any:
        body, _ = self.call_meta(
            c, "script_run", {"code": code, "timeout_seconds": max(5, int(timeout) - 5)}, timeout=timeout
        )
        if (body.get("error") or {}).get("code") == "DESCRIBE_REQUIRED":
            c.call("reaper_tool_describe", {"name": "script_run"})
            body, _ = self.call_meta(
                c, "script_run", {"code": code, "timeout_seconds": max(5, int(timeout) - 5)}, timeout=timeout
            )
        require(body.get("success") is True, f"script_run failed: {body}")
        return body.get("data", {}).get("return_value")

    def restart_eel2(self, c: McpClient) -> None:
        lua_code = (
            f"local id = reaper.AddRemoveReaScript(true, 0, [[{self.eel_script.as_posix()}]], false); "
            "if id and id > 0 then reaper.Main_OnCommand(id, 0); return id end; return 0"
        )
        cid = self.run_lua(c, lua_code)
        require(cid and cid > 0, f"failed to restart EEL2 via Main_OnCommand: {cid}")

    def run_all(self) -> None:
        self.setup_environment()
        assert self.guardian is not None

        # Compact default session (canonical meta-tool workflow).
        c = self.client()
        # Typed session to inspect schemas and verify typed surface.
        c_typed = self.client(["--surface", "typed"])
        tools_typed = c_typed.tools_list()
        tools_compact = c.tools_list()
        c.call("reaper_tool_describe", {"names": ["script_run", "project_undo", "transport_control", "marker_add_region", "item_take_edit", "marker_add", "item_set_fade"]})

        def t_surface() -> dict[str, Any]:
            names_t = {t["name"] for t in tools_typed}
            names_c = {t["name"] for t in tools_compact}
            require(len(names_t) >= 200, f"expected full typed domain tools, got {len(names_t)}")
            for req in ("reaper_tool_call", "reaper_tool_search", "reaper_tool_describe"):
                require(req in names_c, f"{req} missing from compact tools/list")
            require(len(names_c) < len(names_t), "compact tools/list should be smaller than typed")
            return {"typed_count": len(names_t), "compact_count": len(names_c)}

        self.check("mcp_surface_compact_and_typed_listing", t_surface)

        def t_status() -> dict[str, Any]:
            body, is_err = self.call_meta(c, "bridge_get_status", {})
            d = body.get("data", body)
            require(not is_err and d.get("alive") is True, f"bridge_get_status failed: {body}")
            for k in ("alive", "lua_adapter_alive", "eel2_adapter_alive"):
                require(d.get(k) is True, f"expected {k}=true: {json.dumps(d)[:1200]}")
            require(d.get("stale_lua_bridge") is False and d.get("stale_eel2_bridge") is False, f"unexpected stale flags: {d.get('stale_lua_bridge')}, {d.get('stale_eel2_bridge')}")
            require(d.get("lua_script_sha256_prefix") == d.get("expected_lua_sha256_prefix"), "lua sha prefix mismatch")
            require(d.get("eel2_script_sha256_prefix") == d.get("expected_eel2_sha256_prefix"), "eel2 sha prefix mismatch")
            eel_hb = json.loads((self.eel_root / "heartbeat.json").read_text(encoding="utf-8"))
            require(type(eel_hb.get("alive_at_unix_ms")) is int, f"alive_at_unix_ms not integer: {eel_hb.get('alive_at_unix_ms')!r}")
            return {
                "lua_sha": d.get("lua_script_sha256_prefix"),
                "eel2_sha": d.get("eel2_script_sha256_prefix"),
                "adapter": d.get("adapter"),
            }

        self.check("bridge_status_alive_and_script_hashes_match", t_status)

        def t_native_routing() -> dict[str, Any]:
            b1, _ = self.call_meta(c, "project_get_info", {})
            require(b1.get("success") is True, f"project_get_info failed: {b1}")
            b2, _ = self.call_meta(c, "marker_get_all", {"max_results": 10})
            require(b2.get("success") is True, f"marker_get_all failed: {b2}")
            return {"project_engine": b1.get("engine"), "markers_engine": b2.get("engine"), "marker_count": b2.get("data", {}).get("count")}

        self.check("native_eel2_commands_route_to_eel2_engine", t_native_routing)

        def t_dry_run_guards() -> dict[str, Any]:
            # DRY_RUN_UNSUPPORTED: schema lacks dry_run
            b1, err1 = self.call_meta(c, "project_set_notes", {"notes": "should_not_write", "dry_run": True})
            code1 = (b1.get("error") or {}).get("code")
            require(err1 and code1 == "DRY_RUN_UNSUPPORTED", f"expected DRY_RUN_UNSUPPORTED, got err={err1} body={b1}")
            # DESCRIBE_REQUIRED on undescribed mutating tool (use project_set_notes after dry_run rejection)
            b2, err2 = self.call_meta(c, "project_set_notes", {"notes": "should_not_write"})
            code2 = (b2.get("error") or {}).get("code")
            require(err2 and code2 == "DESCRIBE_REQUIRED", f"expected DESCRIBE_REQUIRED, got err={err2} body={b2}")
            # project_undo steps:0 must be rejected via Lua fallback without undoing
            c.call("reaper_tool_describe", {"name": "project_undo"})
            b3, err3 = self.call_meta(c, "project_undo", {"steps": 0})
            msg3 = json.dumps(b3)
            require(not b3.get("success") and err3, f"project_undo steps=0 unexpectedly succeeded: {b3}")
            # transport dry_run play must NOT start playback (plan_transport_control dry_run propagation)
            before_play = self.run_lua(c, "return reaper.GetPlayState()")
            require(before_play == 0, f"expected stopped transport before dry_run play, got {before_play}")
            c.call("reaper_tool_describe", {"name": "transport_control"})
            b4, _ = self.call_meta(c, "transport_control", {"action": "play", "dry_run": True})
            time.sleep(0.4)
            after_play = self.run_lua(c, "return reaper.GetPlayState()")
            require(b4.get("success") is True, f"transport play dry_run failed: {b4}")
            require(after_play == 0, f"dry_run play changed transport state to {after_play}")
            return {"dry_run_unsupported": code1, "describe_required": code2, "undo_steps0_error": msg3[:200], "play_state_after_dry": after_play}

        self.check("dry_run_guard_describer_and_transport_dry_run", t_dry_run_guards)

        def t_c4_fallback() -> dict[str, Any]:
            c.call("reaper_tool_describe", {"name": "marker_add_region"})
            before = self.run_lua(c, "local m, r = reaper.CountProjectMarkers(0); return {m, r}")
            b1, _ = self.call_meta(c, "marker_add_region", {"start": 12.0, "end": 6.0, "name": "inverted_should_fail"})
            after = self.run_lua(c, "local m, r = reaper.CountProjectMarkers(0); return {m, r}")
            require(before == after, f"inverted region modified markers count: {before} -> {after}")
            c.call("reaper_tool_describe", {"name": "transport_control"})
            b2, _ = self.call_meta(c, "transport_control", {"action": "set_metronome", "enabled": True})
            require(b2.get("success") is True, f"metronome via lua fallback failed: {b2}")
            require(b2.get("engine") == "lua", f"expected lua safety fallback engine for set_metronome, got {b2.get('engine')}")
            # restore metronome off? set to previous value unknown; set enabled False to keep deterministic
            self.call_meta(c, "transport_control", {"action": "set_metronome", "enabled": False})
            return {"inverted_region_success": b1.get("success"), "inverted_engine": b1.get("engine"), "metronome_engine": b2.get("engine")}

        self.check("c4_lua_safety_fallback_region_and_metronome", t_c4_fallback)

        # Track index for our created track will be track 0 (project starts empty).
        def t_c3_take_handlers() -> dict[str, Any]:
            setup_code = """
            reaper.InsertTrackAtIndex(0, true)
            local tr = reaper.GetTrack(0, 0)
            local item = reaper.CreateNewMIDIItemInProj(tr, 0.0, 4.0, false)
            local tk0 = reaper.GetActiveTake(item)
            local tk1 = reaper.AddTakeToMediaItem(item)
            reaper.GetSetMediaItemInfo_String(item, "P_NAME", "MultiTake", true)
            reaper.SetMediaItemTakeInfo_Value(tk0, "D_PITCH", 0)
            reaper.SetMediaItemTakeInfo_Value(tk1, "D_PITCH", 0)
            reaper.GetSetMediaItemTakeInfo_String(tk0, "P_NAME", "TakeZero", true)
            reaper.GetSetMediaItemTakeInfo_String(tk1, "P_NAME", "TakeOne", true)
            reaper.SetActiveTake(tk0)
            local gi = -1
            for i = 0, reaper.CountMediaItems(0) - 1 do
              if reaper.GetMediaItem(0, i) == item then gi = i; break end
            end
            return { item_index = gi, track_index = 0 }
            """
            # Some REAPER builds lack GetSetMediaItemInfo_String item name overload; keep item naming optional below.
            setup_code = setup_code.replace('            reaper.GetSetMediaItemInfo_String(item, "P_NAME", "MultiTake", true)\n', "")
            info = self.run_lua(c, setup_code)
            ii = info["item_index"]
            c.call("reaper_tool_describe", {"name": "item_take_edit"})
            bp, _ = self.call_meta(c, "item_take_edit", {"action": "set_pitch", "item_index": ii, "take_index": 1, "semitones": 5.0})
            require(bp.get("success") is True, f"take_set_pitch failed: {bp}")
            pitches = as_list(self.run_lua(
                c,
                f"local it = reaper.GetMediaItem(0, {ii}); return {{ reaper.GetMediaItemTakeInfo_Value(reaper.GetTake(it, 0), 'D_PITCH'), reaper.GetMediaItemTakeInfo_Value(reaper.GetTake(it, 1), 'D_PITCH') }}",
            ))
            require(pitches == [0.0, 5.0], f"wrong take pitches after set_pitch: {pitches}")

            self.call_meta(c, "item_take_edit", {"action": "set_active", "item_index": ii, "take_index": 0})
            br, _ = self.call_meta(c, "item_take_edit", {"action": "rename", "item_index": ii, "take_index": 1, "name": "RenamedTakeOne"})
            require(br.get("success") is True, f"take_rename failed: {br}")
            names = as_list(self.run_lua(
                c,
                f"local it = reaper.GetMediaItem(0, {ii}); local _, n0 = reaper.GetSetMediaItemTakeInfo_String(reaper.GetTake(it, 0), 'P_NAME', '', false); local _, n1 = reaper.GetSetMediaItemTakeInfo_String(reaper.GetTake(it, 1), 'P_NAME', '', false); return {{ n0, n1 }}",
            ))
            require(names == ["TakeZero", "RenamedTakeOne"], f"wrong take names after rename: {names}")
            return {"engine_pitch": bp.get("engine"), "pitches": pitches, "names": names, "engine_rename": br.get("engine")}

        self.check("c3_take_pitch_and_rename_target_correct_take", t_c3_take_handlers)

        def t_script_timeout_recovery() -> dict[str, Any]:
            c.call("reaper_tool_describe", {"name": "script_run"})
            b1, err1 = self.call_meta(c, "script_run", {"code": "while true do end", "timeout_seconds": 0.25}, timeout=30)
            s1 = json.dumps(b1)
            require(not b1.get("success") and err1 and "SCRIPT_TIMEOUT" in s1, f"expected SCRIPT_TIMEOUT on infinite loop: {b1}")
            b2, _ = self.call_meta(c, "script_run", {"code": "pcall(function() while true do end end); return 42", "timeout_seconds": 0.25}, timeout=30)
            require(not b2.get("success") and "SCRIPT_TIMEOUT" in json.dumps(b2), f"swallowed timeout returned success: {b2}")
            bp, _ = c.call("bridge_ping", {})
            require(bp.get("ok") is True or bp.get("success") is True, f"bridge_ping failed after script_run timeout: {bp}")
            return {"infinite_loop_rejected": True, "swallow_and_return_rejected": True, "ping_after_ok": True}

        self.check("script_run_timeout_and_bridge_recovery", t_script_timeout_recovery)

        def t_meta_describe_alias_and_setup() -> dict[str, Any]:
            # Legacy alias path via reaper_tool_call
            b_alias, err_alias = c.call(
                "reaper_tool_call",
                {"name": "track_set_volume", "arguments": {"track_index": 0, "volume_db": -6.0}},
                timeout=40,
            )
            # track_set_volume alias may need describe first on target track_write
            if (b_alias.get("error") or {}).get("code") == "DESCRIBE_REQUIRED":
                b_alias, err_alias = c.call(
                    "reaper_tool_call",
                    {"name": "track_set_volume", "arguments": {"track_index": 0, "volume_db": -6.0}},
                    timeout=40,
                )
            require(b_alias.get("success") is True and not err_alias, f"legacy alias track_set_volume failed: {b_alias}")

            # reaper_setup while bridges alive and fresh should not spawn duplicates or disturb locks.
            body_setup, _ = c.call("reaper_setup", {"launch_reaper": False, "ensure_autostart": False, "dry_run": False}, timeout=120)
            require(body_setup.get("ok") is True or (body_setup.get("data") or {}).get("ok") is True, f"reaper_setup on live bridges failed: {json.dumps(body_setup)[:800]}")
            sd = {}
            setup_deadline = time.time() + 15.0
            while time.time() < setup_deadline:
                st, _ = self.call_meta(c, "bridge_get_status", {})
                sd = st.get("data", st)
                if sd.get("lua_adapter_alive") is True and sd.get("eel2_adapter_alive") is True:
                    break
                time.sleep(0.5)
            require(sd.get("lua_adapter_alive") is True and sd.get("eel2_adapter_alive") is True, f"bridges dead after reaper_setup: {sd.get('lua_adapter_alive')}, {sd.get('eel2_adapter_alive')}")
            return {"alias_engine": b_alias.get("engine"), "setup_ok": True}

        self.check("legacy_alias_and_reaper_setup_live_no_duplicates", t_meta_describe_alias_and_setup)

        def t_bridge_run_script_file_top_level() -> dict[str, Any]:
            work_dir = Path(tempfile.mkdtemp(prefix="srmcp_top_level_"))
            try:
                c.call("reaper_tool_describe", {"name": "bridge_run_script_file"})

                lua_marker = work_dir / "via_lua.txt"
                lua_script = work_dir / "probe_from_lua.lua"
                lua_script.write_text(
                    f'local f = io.open("{lua_marker.as_posix()}", "wb"); if f then f:write("lua_runner_ok"); f:close() end\n',
                    encoding="utf-8",
                )
                b_lua, err_lua = self.call_meta(
                    c,
                    "bridge_run_script_file",
                    {"script_path": lua_script.as_posix(), "engine": "lua"},
                    timeout=30,
                )
                require(not err_lua and b_lua.get("success") is True, f"engine=lua script.run_top_level failed: {b_lua}")
                deadline = time.time() + 8
                while time.time() < deadline and not lua_marker.exists():
                    time.sleep(0.2)
                require(lua_marker.exists() and lua_marker.read_text(encoding="utf-8") == "lua_runner_ok",
                        "lua_runner_ok marker not written by script")

                eel_marker = work_dir / "via_eel2.txt"
                eel_script = work_dir / "probe_from_eel2.lua"
                eel_script.write_text(
                    f'local f = io.open("{eel_marker.as_posix()}", "wb"); if f then f:write("eel2_runner_ok"); f:close() end\n',
                    encoding="utf-8",
                )
                b_eel, err_eel = self.call_meta(
                    c,
                    "bridge_run_script_file",
                    {"script_path": eel_script.as_posix(), "engine": "eel2"},
                    timeout=30,
                )
                require(not err_eel and b_eel.get("success") is True, f"engine=eel2 script.run_top_level failed: {b_eel}")
                require((b_eel.get("data") or {}).get("runner") == "eel2", f"expected eel2 runner: {b_eel}")
                deadline = time.time() + 8
                while time.time() < deadline and not eel_marker.exists():
                    time.sleep(0.2)
                require(eel_marker.exists() and eel_marker.read_text(encoding="utf-8") == "eel2_runner_ok",
                        "eel2_runner_ok marker not written by script")

                b_guard, _ = self.call_meta(
                    c,
                    "bridge_run_script_file",
                    {"script_path": "C:/nonexistent/stainless_reaper_mcp_bridge.lua", "engine": "lua"},
                    timeout=30,
                )
                require(b_guard.get("success") is False and "BRIDGE_SCRIPT_GUARD" in json.dumps(b_guard),
                        f"bridge script guard must refuse without allow_bridge_script: {b_guard}")

                dry_marker = work_dir / "dry_marker.txt"
                dry_script = work_dir / "probe_dry.lua"
                dry_script.write_text(
                    f'local f = io.open("{dry_marker.as_posix()}", "wb"); if f then f:write("bad"); f:close() end\n',
                    encoding="utf-8",
                )
                b_dry, _ = self.call_meta(
                    c,
                    "bridge_run_script_file",
                    {"script_path": dry_script.as_posix(), "engine": "lua", "dry_run": True},
                    timeout=30,
                )
                require(b_dry.get("success") is True and (b_dry.get("data") or {}).get("dry_run") is True,
                        f"dry_run plan failed: {b_dry}")
                time.sleep(1.0)
                require(not dry_marker.exists(), "dry_run must not execute script")

                t0 = time.time()
                body_reload, _ = c.call(
                    "reaper_setup",
                    {"launch_reaper": False, "ensure_autostart": False, "dry_run": False, "reload_stale_bridges": True},
                    timeout=30,
                )
                elapsed = time.time() - t0
                require(elapsed < 15, f"reaper_setup reload_stale_bridges took too long ({elapsed:.1f}s)")
                require(body_reload.get("ok") is True or (body_reload.get("data") or {}).get("ok") is True,
                        f"reaper_setup reload on healthy bridges failed: {body_reload}")

                st_after, _ = self.call_meta(c, "bridge_get_status", {})
                sd_after = st_after.get("data", st_after)
                require(sd_after.get("lua_adapter_alive") is True and sd_after.get("eel2_adapter_alive") is True,
                        f"bridges not alive after bridge_run_script_file checks: {sd_after}")
                return {
                    "lua_engine_ran": True,
                    "eel2_engine_ran": True,
                    "bridge_guard_code": "BRIDGE_SCRIPT_GUARD",
                    "reload_healthy_elapsed_s": round(elapsed, 2),
                }
            finally:
                shutil.rmtree(work_dir, ignore_errors=True)

        self.check("bridge_run_script_file_top_level_and_reload_lock", t_bridge_run_script_file_top_level)

        # Protocol-level EEL2 timeout cancel tombstone test with cooperative stop + restart.
        def t_eel2_timeout_cancel_and_coop_stop() -> dict[str, Any]:
            c.call("reaper_tool_describe", {"name": "marker_add"})
            # Read EEL2 lock owner before stop
            lock_before = json.loads((self.eel_root / "bridge.lock").read_text(encoding="utf-8"))
            owner_before = lock_before.get("owner")
            require(owner_before, f"EEL2 lock has no owner: {lock_before}")
            (self.eel_root / "stop.flag").write_text(f"stop:{owner_before}:e2e", encoding="utf-8")
            ack_path = self.eel_root / "stop_ack.txt"
            deadline = time.time() + 6
            ack_ok = False
            while time.time() < deadline:
                if ack_path.exists():
                    ack_txt = ack_path.read_text(encoding="utf-8").strip()
                    if ack_txt == owner_before:
                        ack_ok = True
                        break
                time.sleep(0.1)
            require(ack_ok, f"EEL2 stop_ack.txt owner did not match {owner_before}: exists={ack_path.exists()}")
            # Disarm stop.flag and ack just like stop_eel2_bridge_cooperative (setup.rs:270-272) after confirmed ack.
            (self.eel_root / "stop.flag").unlink(missing_ok=True)
            ack_path.unlink(missing_ok=True)
            # EEL2 heartbeat should stop advancing
            ehb = self.eel_root / "heartbeat.json"
            m1 = ehb.stat().st_mtime_ns if ehb.exists() else 0
            time.sleep(1.2)
            m2 = ehb.stat().st_mtime_ns if ehb.exists() else 0
            require(m1 == m2, "EEL2 heartbeat kept advancing after cooperative stop")

            # (a) With EEL2 fallback disabled, EEL2-native marker_add must timeout cleanly with outcome_unknown=false and leave .cancel tombstone.
            c_strict = self.client(env_extra={"STAINLESS_REAPER_MCP_EEL2_FALLBACK": "false"})
            c_strict.call("reaper_tool_describe", {"name": "marker_add"})
            b_to, err_to = self.call_meta(c_strict, "marker_add", {"position": 33.0, "name": "e2e_cancel_tombstone_marker"}, timeout=30)
            require(err_to and b_to.get("success") is False, f"marker_add unexpectedly succeeded with stopped EEL2 (strict): {b_to}")
            err_obj = b_to.get("error") or {}
            require(err_obj.get("outcome_unknown") is False, f"expected outcome_unknown=false for unclaimed EEL2 timeout: {b_to}")
            inbox = self.eel_root / "inbox"
            left_json = list(inbox.glob("*.json"))
            cancels = list(inbox.glob("*.json.cancel"))
            require(not left_json, f"EEL2 inbox still has .json after timeout: {left_json}")
            require(len(cancels) >= 1, "no .json.cancel tombstone left after unclaimed EEL2 timeout")

            # (b) With normal EEL2 fallback enabled, an unclaimed EEL2 timeout must fail over to live Lua bridge.
            b_fo, err_fo = self.call_meta(c, "marker_add", {"position": 34.0, "name": "e2e_failover_to_lua_marker"}, timeout=40)
            require(not err_fo and b_fo.get("success") is True, f"expected failover marker_add success via Lua: {b_fo}")
            require(b_fo.get("engine") == "lua", f"expected engine=lua on failover: {b_fo}")

            # Restart EEL2 bridge via Lua script_run and ensure canceled marker NEVER executes.
            self.restart_eel2(c)
            deadline = time.time() + 40
            ticking = False
            while time.time() < deadline:
                if ehb.exists():
                    ma = ehb.stat().st_mtime_ns
                    time.sleep(1.2)
                    mb = ehb.stat().st_mtime_ns
                    if mb > ma:
                        ticking = True
                        break
                time.sleep(0.5)
            require(ticking, "EEL2 bridge did not resume heartbeats after restart")
            time.sleep(2.0)
            markers = as_list(self.run_lua(
                c,
                "local t = {}; for i = 0, reaper.CountProjectMarkers(0) - 1 do local _, _, _, _, nm = reaper.EnumProjectMarkers(i); t[#t+1] = nm end; return t",
            ))
            require("e2e_cancel_tombstone_marker" not in markers, f"canceled request executed late after bridge restart! markers={markers}")
            require("e2e_failover_to_lua_marker" in markers, "failover marker must have executed once via Lua")
            run_lua_cleanup = self.run_lua(c, "local i = reaper.CountProjectMarkers(0) - 1; while i >= 0 do local _, isr, _, _, nm = reaper.EnumProjectMarkers(i); if nm == 'e2e_failover_to_lua_marker' then reaper.DeleteProjectMarkerByIndex(0, i) end; i = i - 1 end; return true")
            require(run_lua_cleanup is True, "cleanup of failover marker failed")
            # Clean cancel tombstones from temp inbox so janitor/other tests are undisturbed
            for p in inbox.glob("*.json.cancel"):
                p.unlink(missing_ok=True)
            return {"ack_matched_owner": True, "outcome_unknown": err_obj.get("outcome_unknown"), "cancel_tombstones": len(cancels), "late_marker_executed": False, "failover_engine": b_fo.get("engine")}

        self.check("eel2_cooperative_stop_and_cancel_tombstone_at_most_once", t_eel2_timeout_cancel_and_coop_stop)

        # Fixed lanes fields on live REAPER
        def t_fixed_lanes() -> dict[str, Any]:
            code = """
            reaper.InsertTrackAtIndex(1, true)
            local tr = reaper.GetTrack(0, 1)
            reaper.SetMediaTrackInfo_Value(tr, "I_FREEMODE", 2)
            local it0 = reaper.CreateNewMIDIItemInProj(tr, 0.0, 4.0, false)
            local it1 = reaper.CreateNewMIDIItemInProj(tr, 0.0, 4.0, false)
            reaper.SetMediaItemInfo_Value(it0, "I_FIXEDLANE", 0)
            reaper.SetMediaItemInfo_Value(it1, "I_FIXEDLANE", 2)
            reaper.SetMediaTrackInfo_Value(tr, "C_LANEPLAYS:0", 1)
            reaper.SetMediaTrackInfo_Value(tr, "C_LANEPLAYS:1", 0)
            reaper.SetMediaTrackInfo_Value(tr, "C_LANEPLAYS:2", 2)
            local i0, i1 = -1, -1
            for i = 0, reaper.CountMediaItems(0) - 1 do
              local it = reaper.GetMediaItem(0, i)
              if it == it0 then i0 = i elseif it == it1 then i1 = i end
            end
            return { i0 = i0, i1 = i1, fm = reaper.GetMediaTrackInfo_Value(tr, "I_FREEMODE"), nlanes = reaper.GetMediaTrackInfo_Value(tr, "I_NUMFIXEDLANES") }
            """
            info = self.run_lua(c, code)
            if info["fm"] != 2:
                return {"skipped": f"I_FREEMODE could not be enabled via API: {info}"}
            ti, _ = self.call_meta(c, "track_read", {"action": "get", "track_index": 1})
            td = ti.get("data", {})
            fl = td.get("fixed_lanes") or {}
            require(fl.get("lanes_total", 0) >= 3, f"fixed_lanes summary missing/short: ti={json.dumps(ti)[:1000]}")
            lane_plays = fl.get("lane_plays")
            require(isinstance(lane_plays, list) and len(lane_plays) == int(fl.get("lanes_total", 0)),
                    f"lane_plays must be an array of length lanes_total: {fl}")
            # Lane 1 was explicitly set to 0 (does not play); lanes 0 and 2 must play (1 or 2).
            require(lane_plays[1] == 0, f"lane 1 should not play per C_LANEPLAYS:1=0, got {lane_plays}")
            require(lane_plays[0] in (1, 2) and lane_plays[2] in (1, 2), f"lanes 0 and 2 should play, got {lane_plays}")
            # Item builders must report exact 0-based lane_index from official I_FIXEDLANE.
            ii0, _ = self.call_meta(c, "item_get_info", {"item_index": info["i0"]})
            ii1, _ = self.call_meta(c, "item_get_info", {"item_index": info["i1"]})
            require((ii0.get("data") or {}).get("lane_index") == 0,
                    f"item on lane 0 must report lane_index=0, got {ii0}")
            require((ii1.get("data") or {}).get("lane_index") == 2,
                    f"item on lane 2 must report lane_index=2, got {ii1}")
            return {"freemode": info["fm"], "lanes_total": fl.get("lanes_total"), "lane_plays": lane_plays,
                    "all_lanes_play": fl.get("all_lanes_play"), "lane_index_0": (ii0.get("data") or {}).get("lane_index"),
                    "lane_index_1": (ii1.get("data") or {}).get("lane_index")}

        self.check("fixed_lanes_official_fields_live", t_fixed_lanes)

        def t_lua_adapter_names() -> dict[str, Any]:
            # Force Lua adapter so bridge responses cannot silently come from EEL2.
            c_lua = self.client(env_extra={
                "STAINLESS_REAPER_MCP_BRIDGE_ADAPTER": "lua",
                "STAINLESS_REAPER_MCP_EEL2_FALLBACK": "false",
            })
            for tool in ("item_take_edit", "project_save_as", "project_read"):
                c_lua.call("reaper_tool_describe", {"name": tool})

            prep = self.run_lua(c_lua, """
            local tr = reaper.GetTrack(0, 0)
            if not tr then return { error = "no track 0" } end
            local it = reaper.CreateNewMIDIItemInProj(tr, 30.0, 32.0, false)
            local tk = reaper.GetActiveTake(it)
            reaper.GetSetMediaItemTakeInfo_String(tk, "P_NAME", "E2ELuaTakeName", true)
            reaper.SetActiveTake(tk)
            local gi = -1
            for i = 0, reaper.CountMediaItems(0) - 1 do
              if reaper.GetMediaItem(0, i) == it then gi = i; break end
            end
            return { item_index = gi, take_name = reaper.GetTakeName(tk), nret = select("#", reaper.GetTakeName(tk)) }
            """)
            require(prep.get("take_name") == "E2ELuaTakeName" and prep.get("nret") == 1,
                    f"GetTakeName signature check failed: {prep}")
            ii = prep["item_index"]
            require(isinstance(ii, int) and ii >= 0, f"item_index not found: {prep}")

            ii_info, _ = self.call_meta(c_lua, "item_get_info", {"item_index": ii})
            require(ii_info.get("success") is True and ii_info.get("engine") == "lua",
                    f"item_get_info did not run on lua engine: {ii_info}")
            ii_data = ii_info.get("data") or {}
            require(ii_data.get("name") == "E2ELuaTakeName",
                    f"item_get_info name mismatch: {ii_data}")

            ii_all, _ = self.call_meta(c_lua, "item_get_all", {"track_index": -1, "max_results": 200})
            require(ii_all.get("success") is True and ii_all.get("engine") == "lua",
                    f"item_get_all did not run on lua engine: {ii_all}")
            all_items = as_list((ii_all.get("data") or {}).get("items"))
            found_item = [it for it in all_items if isinstance(it, dict) and it.get("index") == ii]
            require(found_item and found_item[0].get("name") == "E2ELuaTakeName",
                    f"item_get_all missing real take name for index {ii}: {found_item}")

            crop, _ = self.call_meta(
                c_lua, "item_take_edit",
                {"action": "crop", "item_index": ii, "dry_run": True},
            )
            require(crop.get("success") is True and crop.get("engine") == "lua",
                    f"item_take_edit crop dry_run failed on lua: {crop}")
            crop_data = crop.get("data") or {}
            require(crop_data.get("kept_take") == "E2ELuaTakeName",
                    f"item_take_crop dry_run kept_take mismatch: {crop_data}")

            proj_filename = "e2e_lua_name.rpp"
            proj_path = (self.res / proj_filename).as_posix()
            saved, _ = self.call_meta(c_lua, "project_save_as", {"path": proj_path})
            require(saved.get("success") is True and saved.get("engine") == "lua",
                    f"project_save_as failed on lua engine: {saved}")
            require((saved.get("data") or {}).get("name") == proj_filename,
                    f"project_save_as name mismatch: {saved.get('data')}")

            lhb_path = self.bridge_root / "heartbeat.json"
            deadline = time.time() + 10.0
            hb_name = None
            while time.time() < deadline:
                try:
                    hb_name = json.loads(lhb_path.read_text(encoding="utf-8")).get("project_name")
                except Exception:
                    hb_name = None
                if hb_name == proj_filename:
                    break
                time.sleep(0.5)
            require(hb_name == proj_filename,
                    f"lua heartbeat project_name should be {proj_filename!r}, got {hb_name!r}")

            pinfo, _ = self.call_meta(c_lua, "project_get_info", {})
            require(pinfo.get("success") is True and pinfo.get("engine") == "lua",
                    f"project_get_info did not run on lua engine: {pinfo}")
            require((pinfo.get("data") or {}).get("name") == proj_filename,
                    f"project_get_info name mismatch: {pinfo.get('data')}")

            pov, _ = self.call_meta(c_lua, "project_read", {"section": "overview"})
            require(pov.get("success") is True and pov.get("engine") == "lua",
                    f"project_read overview did not run on lua engine: {pov}")
            require((pov.get("data") or {}).get("name") == proj_filename,
                    f"project_read overview name mismatch: {pov.get('data')}")

            return {
                "heartbeat_project_name": hb_name,
                "project_get_info_name": (pinfo.get("data") or {}).get("name"),
                "item_get_info_name": ii_data.get("name"),
                "crop_dry_run_kept_take": crop_data.get("kept_take"),
            }

        self.check("lua_adapter_project_and_take_names_live", t_lua_adapter_names)

        # Gating checks for project_get_structure, send/item batches and I_FREEZECOUNT freeze lifecycle.
        def t_structure_and_batch_tools_live() -> dict[str, Any]:
            import math
            import struct
            import wave

            base_n = int(self.run_lua(c, "return reaper.CountTracks(0)"))
            wav_path = (self.work / "e2e_freeze_tone.wav").as_posix()
            sr = 44100
            n_samples = int(sr * 0.5)
            with wave.open(wav_path, "wb") as wf:
                wf.setnchannels(1)
                wf.setsampwidth(2)
                wf.setframerate(sr)
                frames = b"".join(
                    struct.pack("<h", int(12000 * math.sin(2.0 * math.pi * 220.0 * i / sr)))
                    for i in range(n_samples)
                )
                wf.writeframes(frames)

            setup_lua = f"""
            local base = {base_n}
            reaper.InsertTrackAtIndex(base, true)
            local tr_src = reaper.GetTrack(0, base)
            reaper.GetSetMediaTrackInfo_String(tr_src, "P_NAME", "E2E Batch Src", true)
            -- Explicit-track non-copying insert (script_run blocks InsertMedia mode 0 by default).
            local item_src = reaper.AddMediaItemToTrack(tr_src)
            local take_src = reaper.AddTakeToMediaItem(item_src)
            local pcm_src = reaper.PCM_Source_CreateFromFile([[{wav_path}]])
            reaper.SetMediaItemTake_Source(take_src, pcm_src)
            reaper.SetMediaItemInfo_Value(item_src, "D_POSITION", 0.0)
            reaper.SetMediaItemInfo_Value(item_src, "D_LENGTH", reaper.GetMediaSourceLength(pcm_src))
            reaper.InsertTrackAtIndex(base + 1, true)
            local tr_dst = reaper.GetTrack(0, base + 1)
            reaper.GetSetMediaTrackInfo_String(tr_dst, "P_NAME", "E2E Batch SC Dest", true)
            reaper.SetMediaTrackInfo_Value(tr_dst, "I_NCHAN", 4)
            reaper.InsertTrackAtIndex(base + 2, true)
            local tr_mv = reaper.GetTrack(0, base + 2)
            reaper.GetSetMediaTrackInfo_String(tr_mv, "P_NAME", "E2E Batch Move Dest", true)
            local target_item = reaper.GetTrackMediaItem(tr_src, 0)
            local gi = -1
            for i = 0, reaper.CountMediaItems(0) - 1 do
              if reaper.GetMediaItem(0, i) == target_item then gi = i break end
            end
            return {{base, base + 1, base + 2, gi}}
            """
            idxs = self.run_lua(c, setup_lua)
            require(isinstance(idxs, list) and len(idxs) == 4 and idxs[3] >= 0,
                    f"script_run array setup failed: {idxs}")
            src_i, sc_dst_i, mv_dst_i, item_gi = [int(x) for x in idxs]
            c.call("reaper_tool_describe", {"names": [
                "project_get_structure", "send_batch_create", "send_batch_edit", "send_batch_delete",
                "item_batch_apply", "track_freeze", "track_freeze_batch", "track_unfreeze_batch",
            ]})
            try:
                ps, _ = self.call_meta(c, "project_get_structure", {})
                require(ps.get("success") is True, f"project_get_structure failed: {str(ps)[:600]}")
                pd = ps.get("data") or {}
                require(isinstance(pd.get("tracks"), list) and pd.get("track_count", 0) >= 3,
                        f"project_get_structure missing tracks: {list(pd.keys())}")
                require(isinstance(pd.get("groups"), list) and isinstance(pd.get("sidechains"), list)
                        and isinstance((pd.get("effects") or {}).get("unique"), list),
                        "project_get_structure missing groups/sidechains/effects.unique")

                sc_created, _ = self.call_meta(c, "send_batch_create", {
                    "sends": [{"source_track": src_i, "dest_track": sc_dst_i, "volume_db": -6.0}]
                })
                require(sc_created.get("success") is True, f"send_batch_create failed: {str(sc_created)[:500]}")
                sc_edit, _ = self.call_meta(c, "send_batch_edit", {
                    "sends": [{"track_index": src_i, "send_index": 0, "dest_chan": 2, "volume_db": -9.0}]
                })
                require(sc_edit.get("success") is True, f"send_batch_edit failed: {str(sc_edit)[:500]}")
                ps2, _ = self.call_meta(c, "project_get_structure", {})
                sidechains = (ps2.get("data") or {}).get("sidechains") or []
                matched_sc = [s for s in sidechains if s.get("source_track_index") == src_i
                              and s.get("dest_track_index") == sc_dst_i and s.get("dst_channels") == "3/4"]
                require(len(matched_sc) == 1, f"sidechain ch3/4 not detected by project_get_structure: {sidechains}")

                sc_del, _ = self.call_meta(c, "send_batch_delete", {
                    "sends": [{"track_index": src_i, "send_index": 0}]
                })
                require(sc_del.get("success") is True and (sc_del.get("data") or {}).get("removed") == 1,
                        f"send_batch_delete failed: {str(sc_del)[:500]}")

                ib, _ = self.call_meta(c, "item_batch_apply", {
                    "entries": [
                        {"item_index": item_gi, "move_to_track": mv_dst_i},
                        {"item_index": item_gi, "duplicate": True},
                    ]
                })
                require(ib.get("success") is True, f"item_batch_apply native array failed: {str(ib)[:600]}")
                id_data = ib.get("data") or {}
                require(id_data.get("moved") == 1 and id_data.get("duplicated") == 1 and id_data.get("errors") == [],
                        f"item_batch_apply move/duplicate mismatch: {id_data}")
                items_on_mv = int(self.run_lua(
                    c, f"return reaper.CountTrackMediaItems(reaper.GetTrack(0, {mv_dst_i}))"
                ))

                empty_frz, _ = self.call_meta(c, "track_freeze", {
                    "track_index": sc_dst_i, "allow_disk_write": True,
                }, timeout=120)
                require(empty_frz.get("success") is False,
                        f"empty-track freeze must be refused without modal: {str(empty_frz)[:400]}")

                frz1, _ = self.call_meta(c, "track_freeze", {
                    "track_index": src_i, "allow_disk_write": True,
                }, timeout=180)
                require(frz1.get("success") is True and (frz1.get("data") or {}).get("verified") is True,
                        f"real track_freeze failed verification: {str(frz1)[:600]}")
                fc1 = int(self.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {src_i}), 'I_FREEZECOUNT')"))

                frz2, _ = self.call_meta(c, "track_freeze", {
                    "track_index": src_i, "allow_disk_write": True,
                }, timeout=120)
                require(frz2.get("success") is True and (frz2.get("data") or {}).get("already_frozen") is True,
                        f"repeat track_freeze not idempotent: {str(frz2)[:500]}")

                frz_stack, _ = self.call_meta(c, "track_freeze", {
                    "track_index": src_i, "allow_disk_write": True, "stack": True,
                }, timeout=180)
                require(frz_stack.get("success") is True, f"stack=True freeze failed: {str(frz_stack)[:500]}")
                fc_stacked = int(self.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {src_i}), 'I_FREEZECOUNT')"))

                unf, _ = self.call_meta(c, "track_unfreeze_batch", {
                    "track_indices": [src_i],
                }, timeout=180)
                require(unf.get("success") is True, f"track_unfreeze_batch failed: {str(unf)[:600]}")
                fc_after_unf = int(self.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {src_i}), 'I_FREEZECOUNT')"))
                require(fc1 >= 1 and fc_stacked >= fc1 and fc_after_unf == 0,
                        f"I_FREEZECOUNT lifecycle mismatch: {fc1}, {fc_stacked}, {fc_after_unf}")

                return {
                    "sidechain_detected_channels": matched_sc[0].get("dst_channels"),
                    "items_on_move_dest_after_dup": items_on_mv,
                    "empty_freeze_refused": True,
                    "freeze_counts": [fc1, fc_stacked, fc_after_unf],
                    "unfreeze_steps": (unf.get("data") or {}).get("results", [{}])[0].get("unfreeze_steps"),
                }
            finally:
                self.run_lua(c, f"""
                for idx = {base_n + 2}, {base_n}, -1 do
                  local tr = reaper.GetTrack(0, idx)
                  if tr then reaper.DeleteTrack(tr) end
                end
                return true
                """, timeout=30)

        self.check("structure_batch_sidechain_and_freeze_lifecycle_live", t_structure_and_batch_tools_live)

        def t_issue4_feature_roadmap_live() -> dict[str, Any]:
            import math
            import struct
            import wave

            def write_tone(path: Path, gain: float, seconds: float = 1.5) -> None:
                sr = 44100
                n = int(sr * seconds)
                with wave.open(str(path), "wb") as wf:
                    wf.setnchannels(2)
                    wf.setsampwidth(2)
                    wf.setframerate(sr)
                    frames = bytearray()
                    for i in range(n):
                        t = i / sr
                        v = gain * (
                            0.22 * math.sin(2.0 * math.pi * 90.0 * t)
                            + 0.20 * math.sin(2.0 * math.pi * 300.0 * t)
                            + 0.16 * math.sin(2.0 * math.pi * 1200.0 * t)
                            + 0.10 * math.sin(2.0 * math.pi * 4500.0 * t)
                        )
                        s16 = max(-32767, min(32767, int(v * 32767)))
                        frames += struct.pack("<hh", s16, int(s16 * 0.92))
                    wf.writeframes(bytes(frames))

            pa = self.work / "issue4_ref_a.wav"
            pb = self.work / "issue4_ref_b_plus3db.wav"
            write_tone(pa, 0.5, seconds=4.0)
            write_tone(pb, 0.5 * (10.0 ** (3.0 / 20.0)), seconds=4.0)

            cmp_body, cmp_err = self.call_meta(c, "compare_audio_files", {
                "path_a": pa.as_posix(), "path_b": pb.as_posix(), "normalize": "lufs",
            })
            require(not cmp_err and cmp_body.get("success") is True, f"compare_audio_files failed: {str(cmp_body)[:600]}")
            cd = cmp_body.get("data") or {}
            lufs_d = (cd.get("loudness_and_dynamics") or {}).get("lufs_i", {}).get("delta")
            require(isinstance(lufs_d, (int, float)) and abs(lufs_d - 3.0) < 0.3, f"expected +3 LU delta: {lufs_d}")
            lm_norm = (cd.get("perceptual_zones") or {}).get("low_mid", {}).get("delta_db")
            require(isinstance(lm_norm, (int, float)) and abs(lm_norm) < 0.5, f"normalized low_mid delta not ~0: {lm_norm}")
            require(isinstance(cd.get("octave_bands"), list) and cd["octave_bands"] and "center_hz" in cd["octave_bands"][0],
                    "compare_audio_files missing center_hz octave bands")

            md_body, _ = self.call_meta(c, "measure_dynamics", {
                "path": pa.as_posix(), "start_time": 0.2, "end_time": 3.4,
            })
            require(md_body.get("success") is True, f"measure_dynamics failed: {str(md_body)[:500]}")
            md = md_body.get("data") or {}
            sw = md.get("source_window") or {}
            require("start_seconds_in_file" in sw and abs(sw["start_seconds_in_file"] - 0.2) < 1e-6,
                    f"measure_dynamics missing file source_window: {sw}")
            l3 = md.get("loudest_3s_window") or {}
            require("offset_in_file_seconds" in l3 and l3["offset_in_file_seconds"] >= 0.19,
                    f"measure_dynamics missing offset_in_file_seconds on loudest window: {l3}")

            # Track with an audio item for verify_audio / fx_tune_multi / async freeze job.
            tone_wav = (self.work / "issue4_track_tone.wav").as_posix()
            import shutil as _shutil
            _shutil.copyfile(pa.as_posix(), tone_wav)
            base_n = int(self.run_lua(c, "return reaper.CountTracks(0)"))
            ti = int(self.run_lua(c, f"""
            local base = {base_n}
            reaper.InsertTrackAtIndex(base, true)
            local tr = reaper.GetTrack(0, base)
            reaper.GetSetMediaTrackInfo_String(tr, "P_NAME", "E2E Issue4 Tune", true)
            reaper.SetOnlyTrackSelected(tr)
            return base
            """))
            c.call("reaper_tool_describe", {"name": "item_insert_media"})
            ins_b, ins_err = self.call_meta(c, "item_insert_media", {
                "track_index": ti, "path": tone_wav, "position": 0.0,
            }, timeout=60)
            require(not ins_err and ins_b.get("success") is True,
                    f"item_insert_media failed: {str(ins_b)[:800]}")
            c.call("reaper_tool_describe", {"names": [
                "fx_add", "fx_eq_set_band", "fx_get_params", "fx_set_param", "fx_tune_multi",
                "measure_loudness", "track_freeze", "track_unfreeze", "track_job_status", "track_delete_batch",
            ]})
            try:
                fx_added, _ = self.call_meta(c, "fx_add", {"track_index": ti, "fx_name": "ReaEQ"})
                require(fx_added.get("success") is True, f"fx_add ReaEQ failed: {str(fx_added)[:500]}")
                eq, _ = self.call_meta(c, "fx_eq_set_band", {
                    "track_index": ti, "fx_index": 0, "band": 0, "gain_db": 0.0,
                })
                require(eq.get("success") is True, f"fx_eq_set_band failed: {str(eq)[:500]}")
                gp, _ = self.call_meta(c, "fx_get_params", {
                    "track_index": ti, "fx_index": 0, "name_contains": "Gain", "max_results": 50,
                })
                plist = ((gp.get("data") or {}).get("params")) or []
                gain_params = [p for p in plist if "gain" in str(p.get("name", "")).lower()]
                require(gain_params, f"no Gain parameter found on ReaEQ: {str(gp)[:500]}")
                g0 = gain_params[0]
                pidx = int(g0["index"])
                cur_val = float(g0["value"])
                norm_before = float(g0["normalized_value"])

                va_body, va_err = self.call_meta(c, "fx_set_param", {
                    "track_index": ti, "fx_index": 0, "param": pidx,
                    "value": round(cur_val + 6.0, 3), "verify_audio": True,
                }, timeout=180)
                require(not va_err and va_body.get("success") is True, f"verify_audio set failed: {str(va_body)[:700]}")
                vad = va_body.get("data") or {}
                require(vad.get("verified") is True and vad.get("audible_effect") is True and vad.get("metric_delta"),
                        f"verify_audio did not confirm audible effect: {str(vad)[:700]}")

                tsec = 1.2
                win_s, win_e = 0.05, 0.05 + tsec
                ml, _ = self.call_meta(c, "measure_loudness", {
                    "track_index": ti, "start_time": win_s, "end_time": win_e,
                }, timeout=120)
                require(ml.get("success") is True, f"measure_loudness failed: {str(ml)[:500]}")
                base_lufs = float((ml.get("data") or {}).get("integrated_lufs"))

                gp_before, _ = self.call_meta(c, "fx_get_params", {
                    "track_index": ti, "fx_index": 0, "param": pidx,
                })
                norm_before_tune = float(((gp_before.get("data") or {}).get("params") or [{}])[0]["normalized_value"])
                tune_dry, _ = self.call_meta(c, "fx_tune_multi", {
                    "track_index": ti, "params": [{"fx_index": 0, "param": pidx}],
                    "targets": [{"metric": "lufs_i", "value": round(base_lufs - 2.0, 2)}],
                    "start_time": win_s, "end_time": win_e, "max_renders": 6, "dry_run": True,
                })
                require(tune_dry.get("success") is True and (tune_dry.get("data") or {}).get("dry_run") is True,
                        f"fx_tune_multi dry_run failed: {str(tune_dry)[:600]}")
                gp_after, _ = self.call_meta(c, "fx_get_params", {
                    "track_index": ti, "fx_index": 0, "param": pidx,
                })
                norm_after_dry = float(((gp_after.get("data") or {}).get("params") or [{}])[0]["normalized_value"])
                require(abs(norm_after_dry - norm_before_tune) < 1e-9,
                        f"fx_tune_multi dry_run changed parameter value: {norm_before_tune} -> {norm_after_dry}")

                target_lufs = round(base_lufs - 2.0, 2)
                tune, tune_err = self.call_meta(c, "fx_tune_multi", {
                    "track_index": ti, "params": [{"fx_index": 0, "param": pidx}],
                    "targets": [{"metric": "lufs_i", "value": target_lufs}],
                    "start_time": win_s, "end_time": win_e, "max_renders": 6,
                }, timeout=240)
                require(not tune_err and tune.get("success") is True, f"fx_tune_multi failed: {str(tune)[:700]}")
                td = tune.get("data") or {}
                require(td.get("renders_done", 999) <= 6 and td.get("params") and td["params"][0].get("host_verified") is True,
                        f"fx_tune_multi budget or readback invalid: {str(td)[:700]}")
                tr0 = (td.get("targets_result") or [{}])[0]
                require(float(tr0.get("abs_error", 999)) < abs(base_lufs - target_lufs),
                        f"fx_tune_multi did not reduce error toward target: {tr0} base={base_lufs}")

                sel_before = self.run_lua(c, "local s = {} for i = 0, reaper.CountSelectedTracks(0) - 1 do s[#s+1] = reaper.GetTrack(0, reaper.GetMediaTrackInfo_Value(reaper.GetSelectedTrack(0, i), 'IP_TRACKNUMBER') - 1) end return s")
                fz_async, _ = self.call_meta(c, "track_freeze", {
                    "track_index": ti, "allow_disk_write": True, "async": True,
                }, timeout=30)
                require(fz_async.get("success") is True and (fz_async.get("data") or {}).get("job_id"),
                        f"async track_freeze start failed: {str(fz_async)[:600]}")
                job_id = fz_async["data"]["job_id"]

                # Disk-only status read from a SECOND MCP client while job runs (no bridge roundtrip).
                snap, snap_err = c_typed.call("track_job_status", {"job_id": job_id}, timeout=20)
                require(snap.get("success") is True and (snap.get("data") or {}).get("job_id") == job_id,
                        f"track_job_status immediate disk read failed: err={snap_err} {str(snap)[:500]} expected_job_file={fz_async.get('data', {}).get('job_file')} engine={fz_async.get('engine')} start_data={str(fz_async.get('data'))[:300]}")

                done, done_err = self.call_meta(c, "track_job_status", {
                    "job_id": job_id, "wait": True, "timeout_seconds": 120,
                }, timeout=150)
                require(not done_err and done.get("success") is True, f"track_job_status wait failed: {str(done)[:700]}")
                dd = done.get("data") or {}
                require(dd.get("verified_freeze_count") is True and dd.get("selection_restored") is True,
                        f"async freeze verification flags false: {str(dd)[:700]}")
                fc_live = int(self.run_lua(c, f"return reaper.GetMediaTrackInfo_Value(reaper.GetTrack(0, {ti}), 'I_FREEZECOUNT')"))
                sel_after = self.run_lua(c, "local s = {} for i = 0, reaper.CountSelectedTracks(0) - 1 do s[#s+1] = reaper.GetTrack(0, reaper.GetMediaTrackInfo_Value(reaper.GetSelectedTrack(0, i), 'IP_TRACKNUMBER') - 1) end return s")
                require(fc_live >= 1 and sorted(sel_before or []) == sorted(sel_after or []),
                        f"selection or I_FREEZECOUNT mismatch after async freeze: fc={fc_live} sel {sel_before} -> {sel_after}")

                unf, _ = self.call_meta(c, "track_unfreeze", {"track_index": ti}, timeout=120)
                require(unf.get("success") is True, f"unfreeze cleanup failed: {str(unf)[:400]}")

                return {
                    "compare_lufs_delta": lufs_d,
                    "verify_audio_delta": vad.get("metric_delta"),
                    "fx_tune_multi_renders": td.get("renders_done"),
                    "fx_tune_multi_abs_error": tr0.get("abs_error"),
                    "async_job_id": job_id,
                    "async_freeze_count": fc_live,
                }
            finally:
                try:
                    self.run_lua(c, f"""
                    local tr = reaper.GetTrack(0, {base_n})
                    if tr then reaper.DeleteTrack(tr) end
                    return true
                    """, timeout=30)
                except Exception:
                    pass  # never mask the original failure with a cleanup timeout

        self.check("issue4_feature_roadmap_live", t_issue4_feature_roadmap_live)

        # Extended ROI suites (strategy in docs/testing-strategy.md): reuse this same REAPER instance,
        # clean up their own tracks in finally. VST checks are opt-in via --include-vst.
        self.check("lua_eel2_native_command_parity_matrix", lambda: extended_suites.run_eel2_lua_parity(self, c))
        self.check("field_regression_render_formats_and_stems_parity", lambda: extended_suites.run_render_format_regressions(self, c))
        self.check("field_regression_return_track_track_indices_non_silent", lambda: extended_suites.run_return_render_regression(self, c))
        self.check("field_regression_chunk_utf8_and_base64_roundtrip", lambda: extended_suites.run_chunk_utf8_regressions(self, c))
        self.check("field_regression_script_run_failure_atomic_undo", lambda: extended_suites.run_script_run_failure_regressions(self, c))
        self.check("field_regression_fx_eq_band_and_envelope_domains", lambda: extended_suites.run_fx_band_and_envelope_regressions(self, c))
        self.check("field_regression_eel2_locale_comma_display_value", lambda: extended_suites.run_eel2_locale_display_regression(self, c))
        self.check("field_regression_concurrent_setup_and_lock_ownership", lambda: extended_suites.run_setup_race_regression(self, c))
        self.check("issue41_setup_render_guard_and_auto_setup_opt_out", lambda: extended_suites.run_setup_render_guard_regression(self, c))
        self.check("issue42_token_economy_and_journal_live", lambda: extended_suites.run_token_economy_live_regressions(self, c))
        self.check("issue43_cli_render_and_offline_mix_live", lambda: extended_suites.run_cli_render_and_offline_mix_live(self, c))
        self.check("issue44_plan_execute_and_calls_live", lambda: extended_suites.run_plan_execute_live(self, c))
        self.check("issue45_track_guid_selectors_live", lambda: extended_suites.run_track_guid_selectors_live(self, c))
        self.check("issue46_render_metrics_and_compare_live", lambda: extended_suites.run_render_metrics_live(self, c))
        self.check("field_regression_item_glue_stock_live", lambda: extended_suites.run_live_glue_regression(self, c))
        self.check("live_read_only_client_blocks_mutations", lambda: extended_suites.run_live_read_only_client(self, c))
        self.check("live_dry_run_leaves_project_unchanged", lambda: extended_suites.run_live_dry_run_invariant(self, c))
        self.check("agent_journey_mix_fx_envelope_to_render", lambda: extended_suites.run_journey_mix_fx_envelope_render(self, c))
        self.check("agent_journey_save_close_reopen_freeze", lambda: extended_suites.run_journey_save_close_reopen_freeze(self, c))
        self.check("agent_journey_midi_vsti_stem_render", lambda: extended_suites.run_journey_midi_vsti_stem_render(self, c))
        if self.args.include_vst:
            vst_names = [s.strip() for s in str(getattr(self.args, "vst_fx_name", "") or "Ozone").split(",") if s.strip()]
            self.check("opt_in_vst_plugin_field_regressions", lambda: extended_suites.run_vst_plugin_regressions(self, c, vst_names))

        # ---------------- Non-gating known-issue probes ----------------
        def p_item_set_fade_frac() -> dict[str, Any]:
            c.call("reaper_tool_describe", {"name": "item_set_fade"})
            b, _ = self.call_meta(c, "item_set_fade", {"item_index": 0, "fade_in": -0.5})
            return {
                "confirmed_silent_accept_of_-0.5": bool(b.get("success")),
                "engine": b.get("engine"),
                "response_excerpt": json.dumps(b)[:2000],
            }

        self.probe("item_set_fade_minus_0_5_validation_parity", p_item_set_fade_frac)

        def p_leftover_eel_stop_flag() -> dict[str, Any]:
            (self.eel_root / "stop.flag").write_text("pre-stop", encoding="utf-8")
            ehb = self.eel_root / "heartbeat.json"
            deadline = time.time() + 6
            while time.time() < deadline:
                m1 = ehb.stat().st_mtime_ns if ehb.exists() else 0
                time.sleep(1.2)
                m2 = ehb.stat().st_mtime_ns if ehb.exists() else 0
                if m1 == m2:
                    break
            (self.eel_root / "stop_ack.txt").unlink(missing_ok=True)
            (self.eel_root / "stop.flag").write_text("leftover-from-crashed-server", encoding="utf-8")
            self.restart_eel2(c)
            time.sleep(8.0)
            m1 = ehb.stat().st_mtime_ns if ehb.exists() else 0
            time.sleep(1.5)
            m2 = ehb.stat().st_mtime_ns if ehb.exists() else 0
            running_after = m2 > m1
            flag_on_disk_before_cleanup = (self.eel_root / "stop.flag").exists()
            (self.eel_root / "stop.flag").unlink(missing_ok=True)
            (self.eel_root / "stop_ack.txt").unlink(missing_ok=True)
            if not running_after:
                self.restart_eel2(c)
                time.sleep(5.0)
            return {
                "leftover_flag_killed_new_eel2_instance": not running_after,
                "stop_flag_left_on_disk_while_running": running_after and flag_on_disk_before_cleanup,
            }

        self.probe("eel2_leftover_stop_flag_restart_probe", p_leftover_eel_stop_flag)

        if self.args.include_hang_probe:
            def p_hang_after_swallow() -> dict[str, Any]:
                hung = False
                try:
                    b, _ = self.call_meta(
                        c,
                        "script_run",
                        {"code": "pcall(function() while true do end end); while true do end", "timeout_seconds": 0.2},
                        timeout=12,
                    )
                    if b.get("success") is False and "SCRIPT_TIMEOUT" in json.dumps(b):
                        return {"timed_out_cleanly": True}
                    return {"unexpected_return": b, "unexpected_no_timeout_error": True}
                except TimeoutError:
                    hung = True
                    # Kill wedged REAPER processes only on confirmed timeout hang so teardown stays clean.
                    self._force_kill_reaper()
                return {"main_thread_hang_confirmed": hung}

            self.probe("script_run_swallow_then_loop_hang_probe", p_hang_after_swallow)

        require(
            not self.guardian.script_errors,
            f"Unexpected ReaScript Error dialogs during session: {self.guardian.script_errors}",
        )

    def _terminate_pid(self, pid: int) -> None:
        if sys.platform != "win32":
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            return
        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        k32.OpenProcess.restype = wintypes.HANDLE
        k32.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
        k32.CloseHandle.argtypes = [wintypes.HANDLE]
        h = k32.OpenProcess(0x0001, False, pid)
        if h:
            try:
                k32.TerminateProcess(h, 1)
            finally:
                k32.CloseHandle(h)

    def _force_kill_reaper(self) -> None:
        if self.reaper_exe:
            pids = self.guardian.reaper_pids() if self.guardian else set()
            for pid in pids:
                self._terminate_pid(pid)
            if sys.platform != "win32" and getattr(self, "reaper_proc", None) is not None:
                try:
                    self.reaper_proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
            time.sleep(0.8)

    def teardown(self) -> None:
        for c in self.clients:
            c.close()
        self._force_kill_reaper()
        if self.guardian:
            self.guardian.stop()
        if not self.args.keep_workdir and hasattr(self, "work"):
            shutil.rmtree(self.work, ignore_errors=True)
        elif hasattr(self, "work"):
            print(f"Workdir kept at: {self.work}", flush=True)

    def summary(self) -> int:
        passed = sum(1 for r in self.results if r["passed"])
        failed = [r for r in self.results if not r["passed"]]
        summary = {
            "core_passed": passed,
            "core_failed": len(failed),
            "total_core": len(self.results),
            "probes": self.probes,
            "failures": failed,
        }
        out_path = Path(self.args.report) if self.args.report else None
        if out_path:
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps({"summary": summary, "checks": self.results}, indent=2, ensure_ascii=False), encoding="utf-8")
        print("\n=== SUMMARY ===", flush=True)
        print(json.dumps(summary, indent=2, ensure_ascii=False)[:4000], flush=True)
        strict_bad = []
        if self.args.strict_known_issues:
            for pr in self.probes:
                if pr.get("confirmed_silent_accept_of_-0.5") or pr.get("leftover_flag_killed_new_eel2_instance") or pr.get("main_thread_hang_confirmed") or pr.get("unexpected_no_timeout_error"):
                    strict_bad.append(pr["name"])
        return 1 if (failed or strict_bad) else 0



def main() -> None:
    is_linux = sys.platform.startswith("linux")
    if sys.platform != "win32" and not is_linux:
        raise SystemExit("reaper_windows_e2e.py supports Windows and Linux (Linux requires Xvfb + GTK3).")
    default_bin = "target/release/stainless-reaper-mcp" if is_linux else "target/release/stainless-reaper-mcp.exe"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.environ.get("REAPER_MCP_BIN", default_bin))
    parser.add_argument("--reaper-exe", default=os.environ.get("REAPER_E2E_REAPER_EXE", ""), help="Existing reaper.exe to copy into an isolated portable dir; if omitted, downloads REAPER installer.")
    parser.add_argument("--workdir", default="")
    parser.add_argument("--report", default=os.environ.get("REAPER_E2E_REPORT", ""))
    parser.add_argument("--keep-workdir", action="store_true")
    parser.add_argument("--include-hang-probe", action="store_true", help="Also run the main-thread hang probe at the very end (force-kills isolated REAPER).")
    parser.add_argument("--strict-known-issues", action="store_true")
    parser.add_argument("--include-vst", action="store_true", help="Opt-in field regressions on user-installed/commercial VST plugins (never enabled in CI; requires plugin licenses on this machine).")
    parser.add_argument("--vst-fx-name", default=os.environ.get("REAPER_E2E_VST_FX", "Ozone"), help="Comma-separated FX name filters for --include-vst (default 'Ozone', e.g. 'Ozone 9,Neutron 5').")
    args = parser.parse_args()

    e2e = E2E(args)
    try:
        e2e.run_all()
    except Exception as exc:
        print(f"[FATAL] E2E harness aborted: {exc}", flush=True)
        e2e.results.append({"name": "harness_fatal", "passed": False, "error": str(exc)})
    finally:
        e2e.teardown()
    rc = e2e.summary()
    raise SystemExit(rc)


if __name__ == "__main__":
    main()
