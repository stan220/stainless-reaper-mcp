//! Automatic first-run REAPER + bridge setup so AI agents and users never need manual menu steps.
//! Safe by construction: never restarts already-live bridges, never touches project tracks/files.

use std::{
    env,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::install::{self, InstallOptions};

/// Matches BridgeClient HEARTBEAT_STALE_MS so "alive" means the exact same thing everywhere.
const STALE_MS: u64 = 5_000;
const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 25;

pub const SETUP_USAGE: &str = r#"stainless-reaper-mcp setup — install and verify REAPER bridges

Usage:
  stainless-reaper-mcp setup [options]

Options:
  --no-launch         Do not launch REAPER if it is not running
  --dry-run           Report planned actions without writing files or launching processes
  --json              Print machine-readable JSON SetupReport
  --no-autostart      Do not add managed bridge block to Scripts/__startup.lua
  --scripts-dir <dir> Override REAPER Scripts directory
  --reload-stale-bridges   Cooperatively stop and re-run stale bridge scripts in place (never restarts REAPER)
  --allow-reaper-restart   Explicit intent flag; server never force-closes REAPER to protect open projects
  -h, --help          Show this help and exit

Surface flags (--profile, --surface, --read-only) are parsed globally but do not change setup actions.
MCP server startup accepts --no-startup-auto-setup (or env REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP=1) to skip
background bridge auto-setup on server process start (recommended for multi-server stdio hosts and short-lived helper scripts).
Setup never bootstraps during an active render/job or render modal, and never spawns a second reaper.exe when REAPER is already running.
"#;

static SETUP_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn setup_lock() -> &'static Mutex<()> {
    SETUP_LOCK.get_or_init(|| Mutex::new(()))
}

fn bootstrap_lock_wait_timeout(opts: &SetupOptions) -> Duration {
    #[cfg(test)]
    {
        opts.wait_timeout
    }
    #[cfg(not(test))]
    {
        opts.wait_timeout.max(Duration::from_secs(30))
    }
}

fn final_health_poll_timeout() -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(40)
    }
    #[cfg(not(test))]
    {
        Duration::from_secs(10)
    }
}

#[derive(Debug, Clone)]
pub struct SetupOptions {
    /// Allow launching REAPER executable when no REAPER process is running.
    pub launch_reaper: bool,
    /// Ensure managed autostart block in Scripts/__startup.lua (so future REAPER launches start bridges too).
    pub ensure_autostart: bool,
    pub scripts_dir: Option<PathBuf>,
    pub bridge_root: Option<PathBuf>,
    pub reaper_exe: Option<PathBuf>,
    pub dry_run: bool,
    pub wait_timeout: Duration,
    /// Minimum interval between automatic setup attempts across all MCP server processes on this machine (0 = no rate limit, used by explicit reaper_setup calls).
    pub min_interval_seconds: u64,
    /// Opt-in permission for full REAPER restart (never performed automatically to protect open projects).
    /// Intent flag only: this server never restarts or force-closes REAPER automatically.
    pub allow_reaper_restart: bool,
    /// Opt-in cooperative in-place reload of stale running bridge scripts without restarting REAPER.
    pub reload_stale_bridges: bool,
    /// Background/startup automatic setup (never spawns reaper.exe when REAPER already running, rate-limits by default).
    pub automatic: bool,
}

impl Default for SetupOptions {
    fn default() -> Self {
        Self {
            launch_reaper: true,
            ensure_autostart: true,
            scripts_dir: None,
            bridge_root: None,
            reaper_exe: None,
            dry_run: false,
            wait_timeout: Duration::from_secs(DEFAULT_WAIT_TIMEOUT_SECS),
            min_interval_seconds: 0,
            allow_reaper_restart: false,
            reload_stale_bridges: false,
            automatic: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupReport {
    pub ok: bool,
    pub dry_run: bool,
    pub reaper_running_before: bool,
    pub reaper_launched: bool,
    pub reaper_exe: Option<String>,
    pub scripts_dir: String,
    pub lua_bridge_alive_before: bool,
    pub eel2_bridge_alive_before: bool,
    pub lua_bridge_alive: bool,
    pub eel2_bridge_alive: bool,
    pub lua_bridge_started: bool,
    pub eel2_bridge_started: bool,
    pub autostart_ensured: bool,
    pub restart_required: bool,
    pub stale_lua_bridge: bool,
    pub stale_eel2_bridge: bool,
    /// Any stale bridge was confirmed stopped and restarted on the new script build (see per-adapter flags).
    pub bridges_reloaded: bool,
    pub lua_bridge_reloaded: bool,
    pub eel2_bridge_reloaded: bool,
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_job_ids: Vec<String>,
    pub messages: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct MinimalHeartbeat {
    alive_at_unix_ms: u64,
    #[serde(default)]
    script_sha256_prefix: Option<String>,
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_heartbeat_retry(root: &Path) -> Option<MinimalHeartbeat> {
    // EEL2 writes heartbeat.json in place via fopen("wb") — retry brief partial-write windows.
    for attempt in 0..3 {
        if let Ok(raw) = fs::read_to_string(root.join("heartbeat.json"))
            && let Ok(hb) = serde_json::from_str::<MinimalHeartbeat>(&raw)
        {
            return Some(hb);
        }
        if attempt < 2 {
            thread::sleep(Duration::from_millis(5));
        }
    }
    None
}

fn heartbeat_fresh(root: &Path) -> bool {
    let Some(hb) = read_heartbeat_retry(root) else {
        return false;
    };
    let now = unix_now_ms();
    now >= hb.alive_at_unix_ms.saturating_sub(2_000)
        && now.saturating_sub(hb.alive_at_unix_ms) <= STALE_MS
}

fn read_heartbeat_script_sha(root: &Path) -> Option<String> {
    read_heartbeat_retry(root)?.script_sha256_prefix
}

fn expected_sha_for_root(root: &Path) -> &'static str {
    if root.file_name().and_then(|n| n.to_str()) == Some("eel2") {
        crate::bridge_identity::expected_eel2_sha256_prefix()
    } else {
        crate::bridge_identity::expected_lua_sha256_prefix()
    }
}

fn bridge_running_expected(root: &Path) -> bool {
    heartbeat_fresh(root)
        && read_heartbeat_script_sha(root).as_deref() == Some(expected_sha_for_root(root))
}

fn read_lock_owner(root: &Path) -> Option<String> {
    // Retry partial in-place lock writes by EEL2.
    for attempt in 0..3 {
        if let Some(owner) = fs::read_to_string(root.join("bridge.lock"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| v.get("owner").and_then(|o| o.as_str()).map(str::to_owned))
        {
            return Some(owner);
        }
        if attempt < 2 {
            thread::sleep(Duration::from_millis(5));
        }
    }
    None
}

fn stale_alive_flags(bridge_root: &Path) -> (bool, bool) {
    let eel_root = bridge_root.join("adapters").join("eel2");
    let lua_stale = crate::bridge_identity::classify_bridge(
        read_heartbeat_script_sha(bridge_root).as_deref(),
        crate::bridge_identity::expected_lua_sha256_prefix(),
        heartbeat_fresh(bridge_root),
    )
    .1;
    let eel_stale = crate::bridge_identity::classify_bridge(
        read_heartbeat_script_sha(&eel_root).as_deref(),
        crate::bridge_identity::expected_eel2_sha256_prefix(),
        heartbeat_fresh(&eel_root),
    )
    .1;
    (lua_stale, eel_stale)
}

fn stop_confirm_timeout() -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(120)
    }
    #[cfg(not(test))]
    {
        Duration::from_secs(3)
    }
}

fn remove_bridge_lock_if_owner(root: &Path, expected_owner: &str) {
    let path = root.join("bridge.lock");
    if let Ok(raw) = fs::read_to_string(&path)
        && serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("owner").and_then(|o| o.as_str()).map(str::to_owned))
            .as_deref()
            == Some(expected_owner)
    {
        let _ = fs::remove_file(&path);
    }
}

fn stop_lua_bridge_cooperative(
    bridge_root: &Path,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let stop_path = bridge_root.join("stop.flag");
    fs::create_dir_all(bridge_root).map_err(|e| format!("creating bridge root: {e}"))?;
    let owner_before = read_lock_owner(bridge_root);
    let _ = fs::remove_file(&stop_path);
    // Owner-scoped token: only the bridge generation owning bridge.lock obeys this stop signal.
    let token = match owner_before.as_deref() {
        Some(ob) => format!("stop:{ob}:{}\n", uuid::Uuid::new_v4()),
        None => format!("stop:{}\n", uuid::Uuid::new_v4()),
    };
    fs::write(&stop_path, token.as_bytes()).map_err(|e| format!("writing stop.flag: {e}"))?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !stop_path.exists() {
            let owner_after = read_lock_owner(bridge_root);
            if owner_before.is_none() || owner_after != owner_before {
                thread::sleep(Duration::from_millis(20));
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(15));
    }
    if !stop_path.exists() {
        // Loop consumed stop.flag and exited, but left bridge.lock behind (transient lock read).
        // Only remove lock if it still belongs to the bridge we stopped.
        match (&owner_before, read_lock_owner(bridge_root)) {
            (Some(ob), Some(oa)) if ob == &oa => {
                remove_bridge_lock_if_owner(bridge_root, ob);
                thread::sleep(Duration::from_millis(10));
                return Ok(());
            }
            (_, None) => {
                thread::sleep(Duration::from_millis(10));
                return Ok(());
            }
            _ => {}
        }
    }
    // Disarm on timeout so a future bridge instance cannot consume a stale stop.flag later.
    let _ = fs::remove_file(&stop_path);
    Err("stop.flag was not consumed by the Lua bridge in time (loop may be blocked by a modal dialog)".into())
}

fn stop_eel2_bridge_cooperative(
    eel2_root: &Path,
    timeout: Duration,
) -> std::result::Result<(), String> {
    fs::create_dir_all(eel2_root).map_err(|e| format!("creating EEL2 bridge root: {e}"))?;
    let stop_path = eel2_root.join("stop.flag");
    let ack_path = eel2_root.join("stop_ack.txt");
    let Some(owner_before) = read_lock_owner(eel2_root) else {
        return Err(
            "EEL2 bridge.lock is missing or has no owner; refusing blind cooperative stop".into(),
        );
    };
    let _ = fs::remove_file(&ack_path);
    let _ = fs::remove_file(&stop_path);
    // Owner-scoped token: only the bridge instance whose owner string is embedded obeys the flag;
    // leftover stop.flag files from crashed servers or old bridge owners are ignored by new instances.
    let token = format!("stop:{owner_before}:{}\n", uuid::Uuid::new_v4());
    fs::write(&stop_path, token.as_bytes()).map_err(|e| format!("writing EEL2 stop.flag: {e}"))?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(ack) = fs::read_to_string(&ack_path)
            && ack.trim() == owner_before
        {
            thread::sleep(Duration::from_millis(25));
            // EEL2 cannot unlink files itself: server disarms stop.flag after confirmed ack.
            let _ = fs::remove_file(&stop_path);
            let _ = fs::remove_file(&ack_path);
            return Ok(());
        }
        thread::sleep(Duration::from_millis(15));
    }
    let _ = fs::remove_file(&stop_path);
    let _ = fs::remove_file(&ack_path);
    Err(
        "EEL2 bridge stop_ack was not written in time (loop may be blocked by a modal dialog)"
            .into(),
    )
}

pub fn default_bridge_root_for(scripts_dir: &Path) -> PathBuf {
    if let Some(dir) = env::var_os("REAPER_UNIFIED_BRIDGE_DIR") {
        return PathBuf::from(dir);
    }
    scripts_dir.join("reaper_unified_bridge_data")
}

fn path_has_reaper_exe(dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let candidate = dir.join(bin_name);
    if candidate.is_file() {
        return Some(candidate);
    }
    None
}

pub fn find_reaper_executable(override_path: Option<&Path>) -> Option<PathBuf> {
    let bin_name = if cfg!(target_os = "windows") {
        "reaper.exe"
    } else if cfg!(target_os = "macos") {
        "REAPER"
    } else {
        "reaper"
    };

    for candidate in [
        override_path.map(PathBuf::from),
        env::var_os("STAINLESS_REAPER_MCP_REAPER_EXE").map(PathBuf::from),
        env::var_os("REAPER_EXE").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    #[cfg(target_os = "windows")]
    {
        let mut roots: Vec<PathBuf> = vec![
            PathBuf::from(r"C:\Program Files"),
            PathBuf::from(r"C:\Program Files (x86)"),
        ];
        for key in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Some(v) = env::var_os(key) {
                roots.push(PathBuf::from(v));
            }
        }
        for root in roots {
            if let Some(found) = path_has_reaper_exe(&root.join("REAPER (x64)"), bin_name)
                .or_else(|| path_has_reaper_exe(&root.join("REAPER"), bin_name))
                .or_else(|| path_has_reaper_exe(&root.join("REAPER64"), bin_name))
            {
                return Some(found);
            }
            if let Ok(entries) = fs::read_dir(&root) {
                for entry in entries.filter_map(|e| e.ok()) {
                    let name = entry.file_name().to_string_lossy().to_uppercase();
                    if name.starts_with("REAPER")
                        && let Some(found) = path_has_reaper_exe(&entry.path(), bin_name)
                    {
                        return Some(found);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = env::var_os("HOME") {
            let user_app =
                PathBuf::from(home).join("Applications/REAPER.app/Contents/MacOS/REAPER");
            if user_app.is_file() {
                return Some(user_app);
            }
        }
        for p in [
            "/Applications/REAPER.app/Contents/MacOS/REAPER",
            "/Applications/REAPER64.app/Contents/MacOS/REAPER",
        ] {
            let candidate = PathBuf::from(p);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(home) = env::var_os("HOME") {
            for rel in [
                "opt/REAPER/reaper",
                "REAPER/reaper",
                ".local/opt/REAPER/reaper",
            ] {
                let candidate = PathBuf::from(&home).join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        for p in [
            "/opt/REAPER/reaper",
            "/opt/reaper/reaper",
            "/usr/local/bin/reaper",
        ] {
            let candidate = PathBuf::from(p);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // Search PATH for reaper binary
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            if let Some(found) = path_has_reaper_exe(&dir, bin_name) {
                return Some(found);
            }
            if cfg!(unix) {
                let named = dir.join("reaper");
                if named.is_file() {
                    return Some(named);
                }
            }
        }
    }
    None
}

fn silence_command(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
}

pub fn reaper_process_running() -> bool {
    if cfg!(target_os = "windows") {
        let pids = crate::win32::process_ids_for_reaper();
        if !pids.is_empty() {
            return true;
        }
        let mut cmd = Command::new("tasklist");
        cmd.args(["/FI", "IMAGENAME eq reaper.exe", "/FO", "CSV", "/NH"]);
        silence_command(&mut cmd);
        cmd.output()
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .to_lowercase()
                    .contains("reaper.exe")
            })
            .unwrap_or(false)
    } else if cfg!(target_os = "macos") {
        Command::new("pgrep")
            .args(["-f", "REAPER.app/Contents/MacOS"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        Command::new("pgrep")
            .arg("-x")
            .arg("reaper")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

#[cfg(test)]
fn write_fresh_heartbeat_for_test(root: &Path) {
    let sha = if root.file_name().and_then(|n| n.to_str()) == Some("eel2") {
        crate::bridge_identity::expected_eel2_sha256_prefix()
    } else {
        crate::bridge_identity::expected_lua_sha256_prefix()
    };
    write_heartbeat_for_test(root, sha);
}

#[cfg(test)]
fn write_heartbeat_for_test(root: &Path, sha: &str) {
    fs::create_dir_all(root).unwrap();
    let body = format!(
        "{{\"alive_at_unix_ms\":{},\"script_sha256_prefix\":\"{}\"}}",
        unix_now_ms(),
        sha
    );
    fs::write(root.join("heartbeat.json"), body).unwrap();
}

#[cfg(test)]
fn write_legacy_heartbeat_for_test(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("heartbeat.json"),
        format!("{{\"alive_at_unix_ms\":{}}}", unix_now_ms()),
    )
    .unwrap();
}

fn startup_grace_timeout() -> Duration {
    #[cfg(test)]
    {
        Duration::from_millis(15)
    }
    #[cfg(not(test))]
    {
        Duration::from_secs(6)
    }
}

fn build_bootstrap_lua(
    lua_path: &Path,
    eel_path: &Path,
    start_lua: bool,
    start_eel: bool,
) -> Result<String> {
    let mut list = Vec::new();
    if start_lua {
        let p = install::lua_quoted_path(lua_path)?;
        list.push(format!("{{ path = {p}, hb = data_root .. \"/heartbeat.json\", lock = data_root .. \"/bridge.lock\" }}"));
    }
    if start_eel {
        let p = install::lua_quoted_path(eel_path)?;
        list.push(format!(
            "{{ path = {p}, hb = data_root .. \"/adapters/eel2/heartbeat.json\", lock = data_root .. \"/adapters/eel2/bridge.lock\" }}"
        ));
    }
    let entries = list.join(", ");
    Ok(format!(
        "-- Generated one-shot bridge bootstrap. Does not touch project contents; never duplicates a live or rendering bridge.\nlocal resource_path = reaper.GetResourcePath and reaper.GetResourcePath() or \"\"\nlocal data_root = os.getenv(\"REAPER_UNIFIED_BRIDGE_DIR\") or (resource_path .. \"/Scripts/reaper_unified_bridge_data\")\nlocal function hb_fresh(p)\n  local f = io.open(p, \"rb\")\n  if not f then return false end\n  local s = f:read(\"*a\") or \"\"\n  f:close()\n  local ms = tonumber(string.match(s, '\"alive_at_unix_ms\"%s*:%s*(%d+)'))\n  if not ms then return false end\n  local age = os.time() * 1000 - ms\n  return age >= -2000 and age < 5000\nend\nlocal function lock_fresh(p)\n  local f = io.open(p, \"rb\")\n  if not f then return false end\n  local s = f:read(\"*a\") or \"\"\n  f:close()\n  local ms = tonumber(string.match(s, '\"alive_at_unix_ms\"%s*:%s*(%d+)'))\n  if not ms then return false end\n  local age = os.time() * 1000 - ms\n  return age >= -2000 and age < 120000\nend\nlocal function has_active_job()\n  local jobs_dir = data_root .. \"/jobs\"\n  if type(reaper.EnumerateFiles) ~= \"function\" then return false end\n  local ok0 = pcall(reaper.EnumerateFiles, jobs_dir, -1)\n  if not ok0 then return false end\n  for i = 0, 255 do\n    local ok, fn = pcall(reaper.EnumerateFiles, jobs_dir, i)\n    if not ok or type(fn) ~= \"string\" then break end\n    if fn:match(\"%.json$\") and fn:sub(1, 1) ~= \".\" then\n      local fh = io.open(jobs_dir .. \"/\" .. fn, \"rb\")\n      if fh then\n        local txt = fh:read(\"*a\") or \"\"\n        fh:close()\n        local st = txt:match('\"state\"%s*:%s*\"([^\"]+)\"')\n        if st == \"rendering\" or st == \"queued\" or st == \"running\" then return true end\n      end\n    end\n  end\n  return false\nend\nif has_active_job() then return end\nlocal bridge_files = {{ {entries} }}\nfor _, item in ipairs(bridge_files) do\n  if not hb_fresh(item.hb) and not lock_fresh(item.lock) then\n    local cmd_id = reaper.AddRemoveReaScript(true, 0, item.path, false)\n    if cmd_id and cmd_id > 0 then reaper.Main_OnCommand(cmd_id, 0) end\n  end\nend\n"
    ))
}

fn real_spawn(exe: &Path, args: &[&OsStr]) -> io::Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    if !args.is_empty() {
        // Passing a script path delegates to running REAPER or starts REAPER to run it; suppress console flash.
        silence_command(&mut cmd);
    } else {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    cmd.spawn().map(|_| ())
}

pub fn extract_no_startup_auto_setup(args: &[String]) -> (bool, Vec<String>) {
    let mut disabled = false;
    let mut rest = Vec::with_capacity(args.len());
    for a in args {
        if a == "--no-startup-auto-setup" {
            disabled = true;
        } else {
            rest.push(a.clone());
        }
    }
    (disabled, rest)
}

fn effective_min_interval_seconds(opts: &SetupOptions) -> u64 {
    if opts.automatic && opts.min_interval_seconds == 0 {
        120
    } else {
        opts.min_interval_seconds
    }
}

fn active_render_job_ids(bridge_root: &Path) -> Vec<String> {
    let jobs_dir = bridge_root.join("jobs");
    let mut ids = Vec::new();
    let Ok(entries) = fs::read_dir(&jobs_dir) else {
        return ids;
    };
    let hb_path = bridge_root.join("heartbeat.json");
    let hb_mtime = fs::metadata(&hb_path).and_then(|m| m.modified()).ok();
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let state = v.get("state").and_then(|s| s.as_str()).unwrap_or("");
        let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
        let age = mtime.and_then(|t| t.elapsed().ok());
        let recent = age.is_some_and(|a| a < Duration::from_secs(15));
        let failed_or_cancelled = matches!(state, "failed" | "cancelled" | "canceled");
        let non_terminal = matches!(state, "queued" | "rendering" | "running" | "in_progress");

        // During a main-thread render the heartbeat freezes at render start and job file is last written
        // around that moment -> job_mtime >= hb_mtime - 1s and age < 1h. Once bridges tick again
        // (hb_mtime advances past job_mtime) an old leftover "rendering" file is an orphan and ignored.
        let active_long_running_job = non_terminal
            && !failed_or_cancelled
            && age.is_some_and(|a| a < Duration::from_secs(3600))
            && match (mtime, hb_mtime) {
                (Some(jm), Some(hm)) => jm + Duration::from_secs(1) >= hm,
                _ => false,
            };
        if active_long_running_job || (recent && !failed_or_cancelled) {
            let id = v
                .get("job_id")
                .and_then(|s| s.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| name.trim_end_matches(".json").to_string());
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids.sort();
    ids
}

fn render_or_job_block_reason(bridge_root: &Path) -> (Vec<String>, Option<String>) {
    let job_ids = active_render_job_ids(bridge_root);
    if !job_ids.is_empty() {
        return (job_ids, Some("render_or_job_in_progress".to_string()));
    }
    let dialogs = crate::win32::find_reaper_modal_dialogs();
    if dialogs
        .iter()
        .any(|d| d.title.to_ascii_lowercase().contains("render"))
    {
        return (job_ids, Some("render_or_job_in_progress".to_string()));
    }
    if !dialogs.is_empty() && !heartbeat_fresh(bridge_root) {
        return (job_ids, Some("modal_dialog_blocking_reaper".to_string()));
    }
    (job_ids, None)
}

#[allow(clippy::too_many_arguments)]
fn make_skipped_report(
    ok: bool,
    opts: &SetupOptions,
    bridge_root: &Path,
    scripts_dir: &Path,
    running_before: bool,
    reason: &str,
    job_ids: Vec<String>,
    restart_required: bool,
    messages: Vec<String>,
) -> SetupReport {
    let (ls, es) = stale_alive_flags(bridge_root);
    SetupReport {
        ok,
        dry_run: false,
        reaper_running_before: running_before,
        reaper_launched: false,
        reaper_exe: find_reaper_executable(opts.reaper_exe.as_deref())
            .map(|p| p.to_string_lossy().replace('\\', "/")),
        scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
        lua_bridge_alive_before: heartbeat_fresh(bridge_root),
        eel2_bridge_alive_before: heartbeat_fresh(&bridge_root.join("adapters").join("eel2")),
        lua_bridge_alive: heartbeat_fresh(bridge_root),
        eel2_bridge_alive: heartbeat_fresh(&bridge_root.join("adapters").join("eel2")),
        lua_bridge_started: false,
        eel2_bridge_started: false,
        autostart_ensured: opts.ensure_autostart,
        restart_required,
        stale_lua_bridge: ls,
        stale_eel2_bridge: es,
        bridges_reloaded: false,
        lua_bridge_reloaded: false,
        eel2_bridge_reloaded: false,
        skipped: true,
        reason: Some(reason.to_string()),
        active_job_ids: job_ids,
        messages,
    }
}

fn delegate_via_surviving_bridge(bridge_root: &Path, boot_path: &Path) -> io::Result<()> {
    use crate::bridge::client::{BridgeAdapterMode, BridgeClient};
    let br = bridge_root.to_path_buf();
    let bp = boot_path.to_path_buf();
    let handle = std::thread::spawn(move || -> io::Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| io::Error::other(format!("tokio runtime build failed: {e}")))?;
        rt.block_on(async move {
            let lua_fresh = heartbeat_fresh(&br);
            let eel_fresh = heartbeat_fresh(&br.join("adapters").join("eel2"));
            let order = if eel_fresh && !lua_fresh {
                [BridgeAdapterMode::Eel2, BridgeAdapterMode::Lua]
            } else {
                [BridgeAdapterMode::Lua, BridgeAdapterMode::Eel2]
            };
            let mut last_err = String::new();
            for mode in order {
                let client = BridgeClient::with_root(br.clone())
                    .with_adapter(mode)
                    .with_eel2_fallback(false);
                let mut req = client.new_request(
                    "script.run_top_level",
                    serde_json::json!({
                        "script_path": bp.to_string_lossy(),
                        "persist": false,
                        "allow_bridge_script": true,
                    }),
                );
                req.undo_label = None;
                match client
                    .execute_with_timeout(req, Duration::from_secs(15))
                    .await
                {
                    Ok(resp) if resp.ok => return Ok(()),
                    Ok(resp) => {
                        last_err = format!(
                            "{mode:?} script.run_top_level error: {:?}",
                            resp.error.map(|e| e.message)
                        );
                    }
                    Err(e) => {
                        last_err = format!("{mode:?} script.run_top_level transport error: {e}");
                    }
                }
            }
            Err(io::Error::other(format!(
                "No surviving bridge accepted bootstrap delegation: {last_err}"
            )))
        })
    });
    handle
        .join()
        .map_err(|_| io::Error::other("bridge delegation thread panicked"))?
}

fn run_inner(
    opts: &SetupOptions,
    spawn_fn: &dyn Fn(&Path, &[&OsStr]) -> io::Result<()>,
    running_fn: &dyn Fn() -> bool,
) -> Result<SetupReport> {
    let br = bridge_root_for_opts(opts);
    run_inner_with(opts, spawn_fn, running_fn, &|boot| {
        delegate_via_surviving_bridge(&br, boot)
    })
}

fn run_inner_with(
    opts: &SetupOptions,
    spawn_fn: &dyn Fn(&Path, &[&OsStr]) -> io::Result<()>,
    running_fn: &dyn Fn() -> bool,
    delegate_fn: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<SetupReport> {
    let scripts_dir = match &opts.scripts_dir {
        Some(p) => p.clone(),
        None => install::default_reaper_scripts_dir()?,
    };
    let bridge_root = match &opts.bridge_root {
        Some(p) => p.clone(),
        None => bridge_root_from_resource_scripts(),
    };
    let eel2_root = bridge_root.join("adapters").join("eel2");
    let reaper_exe_opt = find_reaper_executable(opts.reaper_exe.as_deref());
    let reaper_exe_str = reaper_exe_opt
        .as_ref()
        .map(|p| p.to_string_lossy().replace('\\', "/"));

    let lua_before = heartbeat_fresh(&bridge_root);
    let eel_before = heartbeat_fresh(&eel2_root);
    let mut messages = Vec::new();

    let install_report = install::run_install(&InstallOptions {
        scripts_dir: Some(scripts_dir.clone()),
        autostart: opts.ensure_autostart,
        dry_run: opts.dry_run,
        ..Default::default()
    })?;
    messages.extend(install_report.messages);
    let lua_dest = scripts_dir.join(install::LUA_BRIDGE_NAME);
    let eel_dest = scripts_dir.join(install::EEL2_BRIDGE_NAME);

    let running_before = running_fn();
    let effective_running_initial = running_before || lua_before || eel_before;
    let (lua_stale_init, eel_stale_init) = stale_alive_flags(&bridge_root);
    let mut restart_required = lua_stale_init || eel_stale_init;
    if restart_required && !opts.reload_stale_bridges {
        messages.push(format!(
            "Running bridge build is stale relative to server scripts (lua_stale={lua_stale_init}, eel2_stale={eel_stale_init}). REAPER was NOT restarted and project untouched. Reload bridges in place via reaper_setup with reload_stale_bridges=true or `stainless-reaper-mcp setup --reload-stale-bridges`, or restart REAPER manually after saving your project."
        ));
    }

    if opts.dry_run {
        return Ok(SetupReport {
            ok: true,
            dry_run: true,
            reaper_running_before: running_before,
            reaper_launched: false,
            reaper_exe: reaper_exe_str,
            scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
            lua_bridge_alive_before: lua_before,
            eel2_bridge_alive_before: eel_before,
            lua_bridge_alive: lua_before,
            eel2_bridge_alive: eel_before,
            lua_bridge_started: false,
            eel2_bridge_started: false,
            autostart_ensured: opts.ensure_autostart,
            restart_required,
            stale_lua_bridge: lua_stale_init,
            stale_eel2_bridge: eel_stale_init,
            bridges_reloaded: false,
            lua_bridge_reloaded: false,
            eel2_bridge_reloaded: false,
            skipped: false,
            reason: None,
            active_job_ids: Vec::new(),
            messages,
        });
    }

    // Pure-Rust render/job/modal guard BEFORE touching stop.flag, bootstrap files, locks or spawning anything.
    let (guard_jobs, guard_reason) = render_or_job_block_reason(&bridge_root);
    if let Some(reason) = guard_reason {
        messages.push(format!(
            "Setup skipped (reason={reason}, active_job_ids={guard_jobs:?}): an active render/job or modal dialog is in progress. stop.flag, bridge.lock, bootstrap_start_bridges.lua and REAPER processes were left untouched."
        ));
        return Ok(make_skipped_report(
            false,
            opts,
            &bridge_root,
            &scripts_dir,
            running_before,
            &reason,
            guard_jobs,
            restart_required,
            messages,
        ));
    }

    let mut lua_started = false;
    let mut eel_started = false;
    let mut lua_reload_stopped = false;
    let mut eel_reload_stopped = false;
    let mut reaper_launched = false;

    let do_bootstrap_via_delegate =
        |want_lua: bool, want_eel: bool, messages: &mut Vec<String>| -> bool {
            if !want_lua && !want_eel {
                return true;
            }
            let (_j, rsn) = render_or_job_block_reason(&bridge_root);
            if let Some(rsn) = rsn {
                messages.push(format!(
                    "Bootstrap delegation skipped because {rsn} appeared before delegation."
                ));
                return false;
            }
            fs::create_dir_all(&bridge_root).ok();
            if want_lua {
                let _ = fs::remove_file(bridge_root.join("stop.flag"));
            }
            if want_eel {
                let _ = fs::remove_file(eel2_root.join("stop.flag"));
                let _ = fs::remove_file(eel2_root.join("stop_ack.txt"));
            }
            let boot_path = bridge_root.join("bootstrap_start_bridges.lua");
            let boot_code = match build_bootstrap_lua(&lua_dest, &eel_dest, want_lua, want_eel) {
                Ok(c) => c,
                Err(e) => {
                    messages.push(format!("Failed to build bootstrap script: {e}"));
                    return false;
                }
            };
            if let Err(e) = fs::write(&boot_path, &boot_code) {
                messages.push(format!("Failed to write bootstrap script: {e}"));
                return false;
            }
            match delegate_fn(&boot_path) {
                Ok(()) => true,
                Err(e) => {
                    messages.push(format!("Surviving bridge bootstrap delegation failed: {e}"));
                    false
                }
            }
        };

    let poll_expected = |want_lua: bool, want_eel: bool, timeout: Duration| -> (bool, bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let sl = want_lua && bridge_running_expected(&bridge_root);
            let se = want_eel && bridge_running_expected(&eel2_root);
            if ((!want_lua || sl) && (!want_eel || se)) || Instant::now() >= deadline {
                return (sl, se);
            }
            thread::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 200 }));
        }
    };

    // Opt-in in-place reload of stale running bridges: one adapter at a time through the surviving sibling.
    if opts.reload_stale_bridges && restart_required && effective_running_initial {
        let mut reload_aborted = false;
        if lua_stale_init && heartbeat_fresh(&bridge_root) {
            match stop_lua_bridge_cooperative(&bridge_root, stop_confirm_timeout()) {
                Ok(()) => {
                    let _ = fs::remove_file(bridge_root.join("heartbeat.json"));
                    lua_reload_stopped = true;
                    messages.push("Cooperatively stopped stale Lua bridge via stop.flag; scheduling fresh in-place script start via surviving bridge (REAPER not restarted).".into());
                }
                Err(err) => {
                    messages.push(format!("Could not stop stale Lua bridge cleanly in place: {err}. Not starting a second bridge copy to avoid duplicate defer loops."));
                    reload_aborted = true;
                }
            }
            if lua_reload_stopped {
                if do_bootstrap_via_delegate(true, false, &mut messages) {
                    let (sl, _) = poll_expected(true, false, opts.wait_timeout);
                    lua_started = sl;
                }
                if !bridge_running_expected(&bridge_root) {
                    reload_aborted = true;
                    messages.push("Lua bridge did not come up on expected build after reload; aborting before stopping EEL2 so a surviving loop is never killed into a void.".into());
                }
            }
        }
        if !reload_aborted && eel_stale_init && heartbeat_fresh(&eel2_root) {
            match stop_eel2_bridge_cooperative(&eel2_root, stop_confirm_timeout()) {
                Ok(()) => {
                    let _ = fs::remove_file(eel2_root.join("heartbeat.json"));
                    eel_reload_stopped = true;
                    messages.push("Cooperatively stopped stale EEL2 bridge via stop.flag + stop_ack; scheduling fresh in-place script start via surviving bridge (REAPER not restarted).".into());
                }
                Err(err) => {
                    messages.push(format!("Could not stop stale EEL2 bridge cleanly in place: {err}. Not starting a second bridge copy to avoid duplicate defer loops."));
                    reload_aborted = true;
                }
            }
            if eel_reload_stopped && do_bootstrap_via_delegate(false, true, &mut messages) {
                let (_, se) = poll_expected(false, true, opts.wait_timeout);
                eel_started = se;
            }
        }
        if reload_aborted {
            let (ls, es) = stale_alive_flags(&bridge_root);
            let lua_now = heartbeat_fresh(&bridge_root);
            let eel_now = heartbeat_fresh(&eel2_root);
            let restart = ls || es || !lua_now || !eel_now;
            return Ok(SetupReport {
                ok: false,
                dry_run: false,
                reaper_running_before: running_before,
                reaper_launched: false,
                reaper_exe: reaper_exe_str,
                scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
                lua_bridge_alive_before: lua_before,
                eel2_bridge_alive_before: eel_before,
                lua_bridge_alive: lua_now,
                eel2_bridge_alive: eel_now,
                lua_bridge_started: lua_started,
                eel2_bridge_started: eel_started,
                autostart_ensured: opts.ensure_autostart,
                restart_required: restart,
                stale_lua_bridge: ls,
                stale_eel2_bridge: es,
                bridges_reloaded: false,
                lua_bridge_reloaded: lua_reload_stopped && lua_now && !ls,
                eel2_bridge_reloaded: eel_reload_stopped && eel_now && !es,
                skipped: false,
                reason: None,
                active_job_ids: Vec::new(),
                messages,
            });
        }
    }

    // Grace window for concurrent launchers (__startup.lua / another server) to bring bridges up.
    let mut start_lua = !heartbeat_fresh(&bridge_root);
    let mut start_eel = !heartbeat_fresh(&eel2_root);
    if (running_before || lua_before || eel_before) && (start_lua || start_eel) {
        let grace_deadline = Instant::now() + startup_grace_timeout();
        while Instant::now() < grace_deadline {
            start_lua = start_lua && !heartbeat_fresh(&bridge_root);
            start_eel = start_eel && !heartbeat_fresh(&eel2_root);
            if !start_lua && !start_eel {
                break;
            }
            thread::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 200 }));
        }
        if !start_lua && !start_eel {
            messages.push("Missing bridge heartbeats appeared during startup grace window; skipped duplicate bootstrap.".into());
        }
    }

    if !start_lua && !start_eel {
        let lua_now = heartbeat_fresh(&bridge_root);
        let eel_now = heartbeat_fresh(&eel2_root);
        let (ls, es) = stale_alive_flags(&bridge_root);
        restart_required = ls || es;
        let lua_reloaded = lua_reload_stopped && lua_now && !ls;
        let eel_reloaded = eel_reload_stopped && eel_now && !es;
        if restart_required {
            messages.push("Bridges are alive but stale: automatic bootstrap skipped to avoid duplicate defer loops; bridge reload is required (restart_required=true).".into());
        } else if lua_reload_stopped || eel_reload_stopped {
            messages.push(
                "Requested bridge reload completed and bridges report expected build.".into(),
            );
        } else {
            messages.push("Both bridges already alive — no bootstrap or restart performed.".into());
        }
        return Ok(SetupReport {
            ok: lua_now && eel_now && !(opts.reload_stale_bridges && restart_required),
            dry_run: false,
            reaper_running_before: running_before,
            reaper_launched: false,
            reaper_exe: reaper_exe_str,
            scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
            lua_bridge_alive_before: lua_before,
            eel2_bridge_alive_before: eel_before,
            lua_bridge_alive: lua_now,
            eel2_bridge_alive: eel_now,
            lua_bridge_started: lua_started,
            eel2_bridge_started: eel_started,
            autostart_ensured: opts.ensure_autostart,
            restart_required,
            stale_lua_bridge: ls,
            stale_eel2_bridge: es,
            bridges_reloaded: lua_reloaded || eel_reloaded,
            lua_bridge_reloaded: lua_reloaded,
            eel2_bridge_reloaded: eel_reloaded,
            skipped: false,
            reason: None,
            active_job_ids: Vec::new(),
            messages,
        });
    }

    let lua_alive_now = heartbeat_fresh(&bridge_root);
    let eel_alive_now = heartbeat_fresh(&eel2_root);
    let running_now = running_fn() || lua_alive_now || eel_alive_now;

    if running_now {
        if !lua_alive_now && !eel_alive_now {
            messages.push(
                "REAPER process is running (or job state implies it), but no bridge loop is responding. Refusing to spawn reaper.exe <script> (would open an Untitled scratch process and share/steal bridge.lock) or start a duplicate loop. Check active render/modal dialogs (track_job_status / bridge_get_logs), run bootstrap manually from REAPER Actions when idle, or restart REAPER after saving your project."
                    .into(),
            );
            return Ok(make_skipped_report(
                false,
                opts,
                &bridge_root,
                &scripts_dir,
                running_before,
                "bridge_unreachable_while_reaper_running",
                Vec::new(),
                true,
                messages,
            ));
        }
        // Surviving bridge available: delegate through it, NEVER spawn reaper.exe [script].
        messages.push("REAPER already running — delegating bootstrap script through surviving bridge loop via script.run_top_level (never spawning reaper.exe).".into());
        if do_bootstrap_via_delegate(start_lua, start_eel, &mut messages) {
            let (sl, se) = poll_expected(start_lua, start_eel, opts.wait_timeout);
            lua_started = lua_started || (start_lua && sl);
            eel_started = eel_started || (start_eel && se);
        }
    } else {
        // REAPER genuinely not running.
        if !opts.launch_reaper {
            messages.push("REAPER is not running and launch_reaper=false; skipping REAPER startup and bridge bootstrap.".into());
        } else if let Some(ref exe) = reaper_exe_opt {
            messages.push(format!("Launching REAPER: {}", exe.display()));
            spawn_fn(exe, &[])
                .with_context(|| format!("Failed to launch REAPER at {}", exe.display()))?;
            let proc_deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < proc_deadline {
                if running_fn() {
                    break;
                }
                thread::sleep(Duration::from_millis(if cfg!(test) { 2 } else { 300 }));
            }
            thread::sleep(if cfg!(test) {
                Duration::from_millis(5)
            } else {
                Duration::from_secs(2)
            });
            reaper_launched = true;
            // Allow __startup.lua autostart to bring bridges up first.
            let grace_deadline = Instant::now() + startup_grace_timeout();
            while Instant::now() < grace_deadline {
                if (!start_lua || heartbeat_fresh(&bridge_root))
                    && (!start_eel || heartbeat_fresh(&eel2_root))
                {
                    break;
                }
                thread::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 200 }));
            }
            let want_lua = start_lua && !heartbeat_fresh(&bridge_root);
            let want_eel = start_eel && !heartbeat_fresh(&eel2_root);
            if want_lua || want_eel {
                if heartbeat_fresh(&bridge_root) || heartbeat_fresh(&eel2_root) {
                    if do_bootstrap_via_delegate(want_lua, want_eel, &mut messages) {
                        let (sl, se) = poll_expected(want_lua, want_eel, opts.wait_timeout);
                        lua_started = lua_started || sl;
                        eel_started = eel_started || se;
                    }
                } else if running_fn() {
                    // Safe only because WE cold-launched this REAPER seconds ago and it was not running before.
                    fs::create_dir_all(&bridge_root)?;
                    if want_lua {
                        let _ = fs::remove_file(bridge_root.join("stop.flag"));
                    }
                    if want_eel {
                        let _ = fs::remove_file(eel2_root.join("stop.flag"));
                        let _ = fs::remove_file(eel2_root.join("stop_ack.txt"));
                    }
                    let boot_path = bridge_root.join("bootstrap_start_bridges.lua");
                    let boot_code = build_bootstrap_lua(&lua_dest, &eel_dest, want_lua, want_eel)?;
                    fs::write(&boot_path, boot_code)?;
                    spawn_fn(exe, &[boot_path.as_os_str()])
                        .context("Failed to run bootstrap in newly cold-launched REAPER")?;
                    let (sl, se) = poll_expected(want_lua, want_eel, opts.wait_timeout);
                    lua_started = lua_started || sl;
                    eel_started = eel_started || se;
                }
            }
        } else {
            messages.push("REAPER executable not found automatically. Set STAINLESS_REAPER_MCP_REAPER_EXE or launch REAPER manually.".into());
        }
    }

    // Tolerate transition right after bootstrap/reload: poll briefly before reporting false liveness.
    let health_poll_deadline = Instant::now() + final_health_poll_timeout();
    while Instant::now() < health_poll_deadline {
        if heartbeat_fresh(&bridge_root) && heartbeat_fresh(&eel2_root) {
            break;
        }
        thread::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 200 }));
    }

    let lua_now = heartbeat_fresh(&bridge_root);
    let eel_now = heartbeat_fresh(&eel2_root);
    let (now_ls, now_es) = stale_alive_flags(&bridge_root);
    let lua_stale_flag = now_ls;
    let eel_stale_flag = now_es;
    restart_required = lua_stale_flag || eel_stale_flag;
    let lua_bridge_reloaded = lua_reload_stopped && lua_now && !lua_stale_flag;
    let eel2_bridge_reloaded = eel_reload_stopped && eel_now && !eel_stale_flag;
    let bridges_reloaded = lua_bridge_reloaded || eel2_bridge_reloaded;
    let ok = lua_now && eel_now && !(opts.reload_stale_bridges && restart_required);
    if opts.reload_stale_bridges && restart_required {
        messages.push("Requested stale-bridge reload did not finish cleanly: restart_required=true remains set (REAPER was not restarted).".into());
    }
    if ok {
        messages.push("Both Lua and EEL2 bridges confirmed alive via heartbeat.".into());
    } else {
        messages.push("Setup ran, but not all bridges reported a fresh heartbeat yet (check REAPER ReaScript error dialogs or call bridge_get_status).".into());
    }

    Ok(SetupReport {
        ok,
        dry_run: false,
        reaper_running_before: running_before,
        reaper_launched,
        reaper_exe: reaper_exe_str,
        scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
        lua_bridge_alive_before: lua_before,
        eel2_bridge_alive_before: eel_before,
        lua_bridge_alive: lua_now,
        eel2_bridge_alive: eel_now,
        lua_bridge_started: lua_started,
        eel2_bridge_started: eel_started,
        autostart_ensured: opts.ensure_autostart,
        restart_required,
        stale_lua_bridge: lua_stale_flag,
        stale_eel2_bridge: eel_stale_flag,
        bridges_reloaded,
        lua_bridge_reloaded,
        eel2_bridge_reloaded,
        skipped: false,
        reason: None,
        active_job_ids: Vec::new(),
        messages,
    })
}

pub fn auto_setup_enabled_from_env() -> bool {
    if let Ok(v) = env::var("REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP") {
        let t = v.trim();
        if t == "1"
            || t.eq_ignore_ascii_case("true")
            || t.eq_ignore_ascii_case("yes")
            || t.eq_ignore_ascii_case("on")
        {
            return false;
        }
    }
    match env::var("STAINLESS_REAPER_MCP_AUTO_SETUP") {
        Ok(v) => !v.eq_ignore_ascii_case("false") && v != "0",
        Err(_) => true,
    }
}

struct CrossProcessLock {
    path: PathBuf,
    token: String,
}

impl Drop for CrossProcessLock {
    fn drop(&mut self) {
        if let Ok(raw) = fs::read_to_string(&self.path)
            && serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("token").and_then(|t| t.as_str()).map(str::to_owned))
                .as_deref()
                == Some(self.token.as_str())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn bridge_root_from_resource_scripts() -> PathBuf {
    if let Some(p) = env::var_os("REAPER_UNIFIED_BRIDGE_DIR") {
        return PathBuf::from(p);
    }
    let scripts_root =
        install::default_reaper_scripts_dir().unwrap_or_else(|_| PathBuf::from("Scripts"));
    scripts_root.join("reaper_unified_bridge_data")
}

fn bridge_root_for_opts(opts: &SetupOptions) -> PathBuf {
    if let Some(p) = &opts.bridge_root {
        return p.clone();
    }
    bridge_root_from_resource_scripts()
}

fn lock_file_token(raw: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()?
        .get("token")?
        .as_str()
        .map(str::to_owned)
}

fn lock_file_pid(raw: &str) -> Option<u32> {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()?
        .get("pid")?
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
}

fn cross_lock_is_stale(lock_path: &Path, stale_after: Duration) -> bool {
    let age = fs::metadata(lock_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .unwrap_or(Duration::ZERO);
    if age > stale_after {
        return true;
    }
    let Ok(raw) = fs::read_to_string(lock_path) else {
        return false;
    };
    if lock_file_token(&raw).is_none() {
        return age >= Duration::from_secs(2);
    }
    if let Some(pid) = lock_file_pid(&raw)
        && pid != std::process::id()
        && !crate::win32::process_is_running(pid)
    {
        return true;
    }
    false
}

#[cfg(test)]
fn acquire_cross_process_lock(bridge_root: &Path) -> io::Result<Option<CrossProcessLock>> {
    acquire_named_cross_process_lock(
        bridge_root,
        "auto_setup.lock",
        Duration::from_secs(30),
        Duration::from_secs(120),
    )
}

fn acquire_named_cross_process_lock(
    bridge_root: &Path,
    lock_name: &str,
    wait_timeout: Duration,
    stale_after: Duration,
) -> io::Result<Option<CrossProcessLock>> {
    use std::io::Write as _;
    fs::create_dir_all(bridge_root)?;
    let lock_path = bridge_root.join(lock_name);
    let stem = lock_name.trim_end_matches(".lock").to_string();
    let deadline = Instant::now() + wait_timeout;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut f) => {
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let token = uuid::Uuid::new_v4().to_string();
                write!(
                    f,
                    "{{\"pid\":{},\"unix_ms\":{},\"token\":\"{token}\"}}",
                    std::process::id(),
                    now_ms
                )?;
                f.flush()?;
                return Ok(Some(CrossProcessLock {
                    path: lock_path,
                    token,
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if cross_lock_is_stale(&lock_path, stale_after) {
                    // Atomically move stale lock aside, then verify contents before deleting so a
                    // freshly recreated lock owned by another process is never removed.
                    let raw_seen = fs::read_to_string(&lock_path).ok();
                    let trash = lock_path.with_file_name(format!(
                        ".{stem}.stale-{}.lock",
                        uuid::Uuid::new_v4()
                    ));
                    if fs::rename(&lock_path, &trash).is_ok() {
                        let trash_raw = fs::read_to_string(&trash);
                        let same_file = match (&raw_seen, &trash_raw) {
                            (Some(a), Ok(b)) => a == b,
                            (None, Err(_)) => true,
                            _ => false,
                        };
                        let remove_trash = if same_file {
                            true
                        } else {
                            fs::rename(&trash, &lock_path).is_err()
                        };
                        if remove_trash {
                            let _ = fs::remove_file(&trash);
                        }
                    }
                    continue;
                }
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

fn run_auto_setup_inner(opts: &SetupOptions, bridge_root: &Path) -> Result<SetupReport> {
    if !opts.dry_run {
        let (job_ids, guard_reason) = render_or_job_block_reason(bridge_root);
        if let Some(reason) = guard_reason {
            let msg = format!(
                "Auto-setup skipped: {reason} (active_job_ids={job_ids:?}); bridge bootstrap and REAPER process spawn deferred until after render/modal."
            );
            return Ok(make_skipped_report(
                false,
                opts,
                bridge_root,
                bridge_root,
                reaper_process_running(),
                &reason,
                job_ids,
                true,
                vec![msg],
            ));
        }
    }
    let min_interval = effective_min_interval_seconds(opts);
    if !opts.dry_run && min_interval > 0 && !opts.reload_stale_bridges {
        let dir = bridge_root.join("logs");
        let marker = dir.join("last_auto_setup_attempt_ms.txt");
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Ok(txt) = fs::read_to_string(&marker)
            && let Ok(prev_ms) = txt.trim().parse::<u64>()
            && now_ms >= prev_ms
            && now_ms - prev_ms < min_interval.saturating_mul(1_000)
        {
            let lua_alive = heartbeat_fresh(bridge_root);
            let eel_alive = heartbeat_fresh(&bridge_root.join("adapters").join("eel2"));
            let stale_here = stale_alive_flags(bridge_root);
            return Ok(SetupReport {
                ok: lua_alive && eel_alive,
                dry_run: false,
                reaper_running_before: reaper_process_running(),
                reaper_launched: false,
                reaper_exe: find_reaper_executable(opts.reaper_exe.as_deref())
                    .map(|p| p.to_string_lossy().replace('\\', "/")),
                scripts_dir: bridge_root.to_string_lossy().replace('\\', "/"),
                lua_bridge_alive_before: lua_alive,
                eel2_bridge_alive_before: eel_alive,
                lua_bridge_alive: lua_alive,
                eel2_bridge_alive: eel_alive,
                lua_bridge_started: false,
                eel2_bridge_started: false,
                autostart_ensured: opts.ensure_autostart,
                restart_required: stale_here.0 || stale_here.1,
                stale_lua_bridge: stale_here.0,
                stale_eel2_bridge: stale_here.1,
                bridges_reloaded: false,
                lua_bridge_reloaded: false,
                eel2_bridge_reloaded: false,
                skipped: false,
                reason: None,
                active_job_ids: Vec::new(),
                messages: vec![format!(
                    "Auto-setup rate-limited: another MCP server ran setup {}s ago (limit {}s); skipped to avoid duplicate REAPER windows.",
                    now_ms.saturating_sub(prev_ms) / 1_000,
                    min_interval
                )],
            });
        }
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(&marker, now_ms.to_string());
    }
    run_inner(opts, &real_spawn, &reaper_process_running)
}

fn busy_lock_report(bridge_root: &Path, lock_name: &str, opts: &SetupOptions) -> SetupReport {
    let lock_path = bridge_root.join(lock_name);
    let holder_raw = fs::read_to_string(&lock_path)
        .unwrap_or_else(|_| "unreadable or already released".to_string());
    let lua_alive = heartbeat_fresh(bridge_root);
    let eel_alive = heartbeat_fresh(&bridge_root.join("adapters").join("eel2"));
    let stale_here = stale_alive_flags(bridge_root);
    let restart_required = stale_here.0 || stale_here.1;
    let msg = format!(
        "Another process holds the shared cross-process setup/bootstrap lock ({lock_name}, path={}); skipped spawning REAPER or bootstrap to avoid duplicate bridge loops. Lock contents: {}",
        lock_path.display(),
        holder_raw.trim()
    );
    let eel_root = bridge_root.join("adapters").join("eel2");
    let both_expected = bridge_running_expected(bridge_root) && bridge_running_expected(&eel_root);
    SetupReport {
        ok: if opts.reload_stale_bridges {
            both_expected
        } else {
            lua_alive && eel_alive
        },
        dry_run: false,
        reaper_running_before: reaper_process_running(),
        reaper_launched: false,
        reaper_exe: find_reaper_executable(opts.reaper_exe.as_deref())
            .map(|p| p.to_string_lossy().replace('\\', "/")),
        scripts_dir: bridge_root.to_string_lossy().replace('\\', "/"),
        lua_bridge_alive_before: lua_alive,
        eel2_bridge_alive_before: eel_alive,
        lua_bridge_alive: lua_alive,
        eel2_bridge_alive: eel_alive,
        lua_bridge_started: false,
        eel2_bridge_started: false,
        autostart_ensured: opts.ensure_autostart,
        restart_required,
        stale_lua_bridge: stale_here.0,
        stale_eel2_bridge: stale_here.1,
        bridges_reloaded: false,
        lua_bridge_reloaded: false,
        eel2_bridge_reloaded: false,
        skipped: false,
        reason: None,
        active_job_ids: Vec::new(),
        messages: vec![msg],
    }
}

fn write_last_setup_report(bridge_root: &Path, report: &SetupReport) {
    let dir = bridge_root.join("logs");
    if fs::create_dir_all(&dir).is_ok()
        && let Ok(bytes) = serde_json::to_vec_pretty(report)
    {
        let _ = fs::write(dir.join("last_setup_report.json"), bytes);
    }
}

fn settled_busy_lock_report(bridge_root: &Path, opts: &SetupOptions) -> SetupReport {
    let eel_root = bridge_root.join("adapters").join("eel2");
    let deadline = Instant::now() + final_health_poll_timeout();
    while Instant::now() < deadline {
        if heartbeat_fresh(bridge_root) && heartbeat_fresh(&eel_root) {
            break;
        }
        thread::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 200 }));
    }
    busy_lock_report(bridge_root, "auto_setup.lock", opts)
}

pub fn run_auto_setup(opts: &SetupOptions) -> Result<SetupReport> {
    // Serialize every setup/bootstrap/reload path on one in-process mutex and one cross-process lock
    // (auto_setup.lock) so reload vs normal setup can never race on bootstrap_start_bridges.lua or stop.flag.
    let _guard = setup_lock().lock().unwrap_or_else(|e| e.into_inner());
    let bridge_root = bridge_root_for_opts(opts);
    if opts.automatic && !auto_setup_enabled_from_env() {
        return Ok(make_skipped_report(
            true,
            opts,
            &bridge_root,
            &bridge_root,
            reaper_process_running(),
            "auto_setup_disabled",
            Vec::new(),
            false,
            vec!["Startup auto-setup disabled via --no-startup-auto-setup or REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP".into()],
        ));
    }
    let mut effective_opts = opts.clone();
    effective_opts.bridge_root = Some(bridge_root.clone());
    if opts.reload_stale_bridges {
        effective_opts.launch_reaper = false;
    }
    if effective_opts.automatic && effective_opts.min_interval_seconds == 0 {
        effective_opts.min_interval_seconds = 120;
    }
    if opts.dry_run {
        let report = if effective_opts.reload_stale_bridges {
            run_inner(&effective_opts, &real_spawn, &reaper_process_running)?
        } else {
            run_auto_setup_inner(&effective_opts, &bridge_root)?
        };
        return Ok(report);
    }

    let cross_lock = acquire_named_cross_process_lock(
        &bridge_root,
        "auto_setup.lock",
        bootstrap_lock_wait_timeout(&effective_opts),
        Duration::from_secs(120),
    )?;
    if cross_lock.is_none() {
        let report = settled_busy_lock_report(&bridge_root, &effective_opts);
        write_last_setup_report(&bridge_root, &report);
        return Ok(report);
    }
    let report = run_auto_setup_inner(&effective_opts, &bridge_root)?;
    drop(cross_lock);
    write_last_setup_report(&bridge_root, &report);
    Ok(report)
}

pub fn format_human_report(report: &SetupReport) -> String {
    format!(
        "REAPER automatic setup (ok={}, restart_required={}):\n  - REAPER exe: {}\n  - scripts dir: {}\n  - Lua bridge alive: {} -> {}\n  - EEL2 bridge alive: {} -> {}\n{}\n",
        report.ok,
        report.restart_required,
        report.reaper_exe.as_deref().unwrap_or("not found"),
        report.scripts_dir,
        report.lua_bridge_alive_before,
        report.lua_bridge_alive,
        report.eel2_bridge_alive_before,
        report.eel2_bridge_alive,
        report
            .messages
            .iter()
            .map(|m| format!("  • {m}"))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    type CallLog = RcCalls;
    type RcCalls = std::rc::Rc<RefCell<Vec<(PathBuf, Vec<String>)>>>;

    #[test]
    fn auto_setup_disabled_env_values_work() {
        unsafe {
            env::set_var("STAINLESS_REAPER_MCP_AUTO_SETUP", "false");
            assert!(!auto_setup_enabled_from_env());
            env::set_var("STAINLESS_REAPER_MCP_AUTO_SETUP", "0");
            assert!(!auto_setup_enabled_from_env());
            env::set_var("STAINLESS_REAPER_MCP_AUTO_SETUP", "true");
            assert!(auto_setup_enabled_from_env());
            env::remove_var("STAINLESS_REAPER_MCP_AUTO_SETUP");
        }
    }

    #[test]
    fn already_live_bridges_are_never_bootstrapped_or_restarted() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::write(scripts.join("__startup.lua"), "-- user keep\n").unwrap();
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        write_fresh_heartbeat_for_test(&bridge_root);
        write_fresh_heartbeat_for_test(&bridge_root.join("adapters/eel2"));

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_clone = calls.clone();
        let spawn = move |exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_clone.borrow_mut().push((
                exe.to_path_buf(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(tmp.path().join("reaper.exe")),
            ..Default::default()
        };
        fs::write(tmp.path().join("reaper.exe"), b"dummy").unwrap();

        let report = run_inner(&opts, &spawn, &|| true).unwrap();
        assert!(report.ok);
        assert!(!report.reaper_launched);
        assert!(!report.lua_bridge_started);
        assert!(!report.eel2_bridge_started);
        assert!(
            calls.borrow().is_empty(),
            "runner must not be called when bridges alive"
        );
        assert_eq!(
            fs::read_to_string(scripts.join("__startup.lua"))
                .unwrap()
                .matches("-- === BEGIN STAINLESS REAPER MCP BRIDGES ===")
                .count(),
            1,
            "autostart block ensured once"
        );
    }

    #[test]
    fn cold_launch_and_bootstrap_starts_only_dead_bridges() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        // EEL2 is already alive; Lua is dead.
        write_fresh_heartbeat_for_test(&bridge_root.join("adapters/eel2"));
        let reaper_exe = tmp.path().join("reaper.exe");
        fs::write(&reaper_exe, b"dummy").unwrap();

        let spawn_calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let sc = spawn_calls.clone();
        let spawn = move |exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            sc.borrow_mut().push((
                exe.to_path_buf(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            Ok(())
        };
        let delegated: std::rc::Rc<RefCell<Vec<String>>> =
            std::rc::Rc::new(RefCell::new(Vec::new()));
        let dc = delegated.clone();
        let br_for_del = bridge_root.clone();
        let delegate = move |boot: &Path| -> io::Result<()> {
            dc.borrow_mut().push(boot.to_string_lossy().into_owned());
            write_fresh_heartbeat_for_test(&br_for_del);
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            wait_timeout: Duration::from_secs(2),
            ..Default::default()
        };

        let report = run_inner_with(&opts, &spawn, &|| false, &delegate).unwrap();
        assert!(report.ok, "expected setup ok: {:?}", report.messages);
        assert!(
            !report.reaper_launched,
            "never launched a second REAPER process"
        );
        assert!(!report.reaper_running_before);
        assert!(report.lua_bridge_started);
        assert!(
            !report.eel2_bridge_started,
            "already alive EEL2 bridge must not be restarted"
        );
        assert!(
            spawn_calls.borrow().is_empty(),
            "never spawn reaper.exe when a bridge already survives"
        );
        let log = delegated.borrow();
        assert_eq!(log.len(), 1);
        assert!(log[0].ends_with("bootstrap_start_bridges.lua"));
        let boot_code = fs::read_to_string(&log[0]).unwrap();
        assert!(boot_code.contains(install::LUA_BRIDGE_NAME));
        assert!(!boot_code.contains(install::EEL2_BRIDGE_NAME));
    }

    #[test]
    fn genuinely_cold_reaper_launches_plain_exe_once_then_bridges_start() {
        // Case A: plain launch + bootstrap script arg into the freshly cold-launched REAPER.
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        let reaper_exe = dummy_reaper(tmp.path());
        let spawn_calls: std::rc::Rc<RefCell<Vec<Vec<String>>>> =
            std::rc::Rc::new(RefCell::new(Vec::new()));
        let sc = spawn_calls.clone();
        let running_flag = std::rc::Rc::new(std::cell::Cell::new(false));
        let rf_spawn = running_flag.clone();
        let br_sp = bridge_root.clone();
        let spawn = move |_e: &Path, args: &[&OsStr]| -> io::Result<()> {
            sc.borrow_mut().push(
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            );
            if args.is_empty() {
                rf_spawn.set(true);
            } else {
                write_fresh_heartbeat_for_test(&br_sp);
                write_fresh_heartbeat_for_test(&br_sp.join("adapters/eel2"));
            }
            Ok(())
        };
        let is_running = move || running_flag.get();
        let delegate = move |_boot: &Path| -> io::Result<()> {
            panic!(
                "no bridge alive yet -> bootstrap should run via script arg in our newly cold-launched REAPER"
            );
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            wait_timeout: Duration::from_secs(1),
            ..Default::default()
        };
        let r = run_inner_with(&opts, &spawn, &is_running, &delegate).unwrap();
        assert!(r.ok, "{r:?}");
        assert!(r.reaper_launched);
        {
            let calls = spawn_calls.borrow();
            assert_eq!(
                calls.len(),
                2,
                "plain launch then bootstrap script: {calls:?}"
            );
            assert!(
                calls[0].is_empty(),
                "first spawn is plain reaper launch with no script args"
            );
            assert!(calls[1][0].ends_with("bootstrap_start_bridges.lua"));
        }

        // Case B: plain launch + __startup.lua brings both bridges up -> no second spawn, no delegation.
        let tmp2 = tempfile::tempdir().unwrap();
        let root2 = tmp2.path().join("Scripts/reaper_unified_bridge_data");
        let exe2 = dummy_reaper(tmp2.path());
        let sc2: std::rc::Rc<RefCell<Vec<Vec<String>>>> =
            std::rc::Rc::new(RefCell::new(Vec::new()));
        let sc2_c = sc2.clone();
        let rf2 = std::rc::Rc::new(std::cell::Cell::new(false));
        let rf2_s = rf2.clone();
        let root2_s = root2.clone();
        let spawn2 = move |_e: &Path, args: &[&OsStr]| -> io::Result<()> {
            sc2_c.borrow_mut().push(
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            );
            rf2_s.set(true);
            let r_root = root2_s.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(3));
                write_fresh_heartbeat_for_test(&r_root);
                write_fresh_heartbeat_for_test(&r_root.join("adapters/eel2"));
            });
            Ok(())
        };
        let rf2_c = rf2.clone();
        let r2 = run_inner_with(
            &SetupOptions {
                scripts_dir: Some(tmp2.path().join("Scripts")),
                bridge_root: Some(root2),
                reaper_exe: Some(exe2),
                ..Default::default()
            },
            &spawn2,
            &move || rf2_c.get(),
            &delegate,
        )
        .unwrap();
        assert!(r2.ok, "{r2:?}");
        assert_eq!(
            sc2.borrow().len(),
            1,
            "__startup.lua handled bridge start without bootstrap script spawn"
        );
        assert!(rf2.get());
    }

    #[test]
    fn dry_run_and_no_launch_flags_spawn_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        let reaper_exe = tmp.path().join("reaper.exe");
        fs::write(&reaper_exe, b"dummy").unwrap();

        let called = std::rc::Rc::new(std::cell::Cell::new(0));
        let c = called.clone();
        let spawn = move |_e: &Path, _a: &[&OsStr]| -> io::Result<()> {
            c.set(c.get() + 1);
            Ok(())
        };
        let opts_dry = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            dry_run: true,
            ..Default::default()
        };
        let r = run_inner(&opts_dry, &spawn, &|| false).unwrap();
        assert!(r.dry_run && r.ok);
        assert!(!scripts.exists(), "dry-run writes nothing");

        let opts_no_launch = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            launch_reaper: false,
            ..Default::default()
        };
        let r2 = run_inner(&opts_no_launch, &spawn, &|| false).unwrap();
        assert!(!r2.ok);
        assert_eq!(
            called.get(),
            0,
            "launch_reaper=false and REAPER not running must never spawn"
        );
    }

    #[test]
    fn find_reaper_respects_override_file() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("custom_reaper.exe");
        fs::write(&exe, b"x").unwrap();
        assert_eq!(find_reaper_executable(Some(&exe)), Some(exe));
    }

    #[test]
    fn bootstrap_lua_runs_in_lua_vm_and_starts_only_selected_bridges() {
        let tmp = tempfile::tempdir().unwrap();
        let lua_p = tmp.path().join("lua bridge.lua");
        let eel_p = tmp.path().join("eel bridge.eel");
        let code = build_bootstrap_lua(&lua_p, &eel_p, true, false).unwrap();

        let lua = mlua::Lua::new();
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, i64)>::new()));
        let calls2 = calls.clone();
        let api = lua.create_table().unwrap();
        api.set(
            "AddRemoveReaScript",
            lua.create_function(
                |_, (_add, _sec, path, _commit): (bool, i32, String, bool)| {
                    assert!(path.ends_with(".lua"), "unexpected bridge path: {path}");
                    Ok(777_i64)
                },
            )
            .unwrap(),
        )
        .unwrap();
        api.set(
            "Main_OnCommand",
            lua.create_function(move |_, (id, _flags): (i64, i32)| {
                calls2.borrow_mut().push(("run".into(), id));
                Ok(())
            })
            .unwrap(),
        )
        .unwrap();
        lua.globals().set("reaper", api).unwrap();
        lua.load(&code).exec().unwrap();
        assert_eq!(calls.borrow().as_slice(), &[("run".to_string(), 777)]);
    }

    #[test]
    fn already_running_reaper_bootstraps_via_script_without_plain_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        write_fresh_heartbeat_for_test(&bridge_root.join("adapters/eel2"));
        let reaper_exe = tmp.path().join("reaper.exe");
        fs::write(&reaper_exe, b"dummy").unwrap();

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_clone = calls.clone();
        let spawn = move |_exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_clone.borrow_mut().push((
                PathBuf::new(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            Ok(())
        };
        let delegated = std::rc::Rc::new(RefCell::new(Vec::new()));
        let dc = delegated.clone();
        let bridge_root_for_del = bridge_root.clone();
        let delegate = move |boot: &Path| -> io::Result<()> {
            dc.borrow_mut().push(boot.to_string_lossy().into_owned());
            write_fresh_heartbeat_for_test(&bridge_root_for_del);
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            wait_timeout: Duration::from_secs(2),
            ..Default::default()
        };
        let report = run_inner_with(&opts, &spawn, &|| true, &delegate).unwrap();
        assert!(report.ok, "{:?}", report.messages);
        assert!(report.reaper_running_before);
        assert!(!report.reaper_launched);
        assert!(
            calls.borrow().is_empty(),
            "spawn_fn must never be called when REAPER already running"
        );
        let log = delegated.borrow();
        assert_eq!(
            log.len(),
            1,
            "bootstrap delegated once via surviving bridge"
        );
        assert!(log[0].ends_with("bootstrap_start_bridges.lua"));
        let boot_code = fs::read_to_string(&log[0]).unwrap();
        assert!(boot_code.contains(install::LUA_BRIDGE_NAME));
        assert!(!boot_code.contains(install::EEL2_BRIDGE_NAME));
    }

    #[test]
    fn auto_setup_rate_limit_and_cross_process_lock_skip_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let bridge_root = tmp.path().join("bridge_data");
        let logs_dir = bridge_root.join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
            .to_string();
        fs::write(logs_dir.join("last_auto_setup_attempt_ms.txt"), &now_ms).unwrap();

        let opts = SetupOptions {
            scripts_dir: Some(tmp.path().join("Scripts")),
            bridge_root: Some(bridge_root.clone()),
            min_interval_seconds: 120,
            ..Default::default()
        };
        let report = run_auto_setup(&opts).unwrap();
        assert!(!report.reaper_launched);
        assert!(
            report.messages.iter().any(|m| m.contains("rate-limited")),
            "{:?}",
            report.messages
        );
        assert!(
            !bridge_root.join("auto_setup.lock").exists(),
            "cross-process lock not released"
        );
    }

    #[test]
    fn stale_legacy_bridges_set_restart_required_without_spawning_or_restarting() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        write_legacy_heartbeat_for_test(&bridge_root);
        write_legacy_heartbeat_for_test(&bridge_root.join("adapters/eel2"));
        fs::write(tmp.path().join("reaper.exe"), b"dummy").unwrap();

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_c = calls.clone();
        let spawn = move |exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_c.borrow_mut().push((
                exe.to_path_buf(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(tmp.path().join("reaper.exe")),
            allow_reaper_restart: false,
            reload_stale_bridges: false,
            ..Default::default()
        };
        let report = run_inner(&opts, &spawn, &|| true).unwrap();
        assert!(report.ok, "alive bridges remain ok on liveness");
        assert!(report.restart_required);
        assert!(report.stale_lua_bridge && report.stale_eel2_bridge);
        assert!(!report.bridges_reloaded && !report.reaper_launched);
        assert!(
            calls.borrow().is_empty(),
            "no bootstrap or plain launch allowed on stale alive bridges without opt-in"
        );
        assert!(
            report
                .messages
                .iter()
                .any(|m| m.contains("reload_stale_bridges"))
        );

        // dry_run with reload_stale_bridges=true still performs no stop flag or spawn
        let mut dry_opts = opts.clone();
        dry_opts.reload_stale_bridges = true;
        dry_opts.dry_run = true;
        let dry = run_inner(&dry_opts, &spawn, &|| true).unwrap();
        assert!(dry.dry_run && dry.restart_required && !dry.bridges_reloaded);
        assert!(!bridge_root.join("stop.flag").exists());
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn stale_reload_cooperative_in_place_stops_before_bootstrap_and_never_restarts_reaper() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        let eel_root = bridge_root.join("adapters/eel2");
        write_legacy_heartbeat_for_test(&bridge_root);
        write_legacy_heartbeat_for_test(&eel_root);
        fs::create_dir_all(&eel_root).unwrap();
        fs::write(eel_root.join("bridge.lock"), b"{\"owner\":\"old-eel\"}").unwrap();
        fs::write(bridge_root.join("bridge.lock"), b"{\"owner\":\"old-lua\"}").unwrap();
        fs::write(tmp.path().join("reaper.exe"), b"dummy").unwrap();

        // Simulates running Lua and EEL2 bridge loops responding to cooperative stop signals.
        let br_sim = bridge_root.clone();
        let eel_sim = eel_root.clone();
        let simulator = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut lua_latched = false;
            let mut eel_latched = false;
            while Instant::now() < deadline {
                let stop_p = br_sim.join("stop.flag");
                if stop_p.exists() {
                    let _ = fs::remove_file(br_sim.join("bridge.lock"));
                    let _ = fs::remove_file(&stop_p);
                }
                if !stop_p.exists() {
                    lua_latched = true;
                }
                let eel_stop_p = eel_sim.join("stop.flag");
                let eel_ack_p = eel_sim.join("stop_ack.txt");
                if eel_stop_p.exists() && !eel_ack_p.exists() {
                    fs::write(&eel_ack_p, b"old-eel").unwrap();
                    fs::write(eel_sim.join("bridge.lock"), b"{}").unwrap();
                }
                if fs::read_to_string(&eel_ack_p)
                    .map(|s| s.trim() == "old-eel")
                    .unwrap_or(false)
                {
                    eel_latched = true;
                }
                if lua_latched && eel_latched {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        });

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_c = calls.clone();
        let spawn = move |exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_c.borrow_mut().push((
                exe.to_path_buf(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            Ok(())
        };
        let del_calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let dc = del_calls.clone();
        let br_del = bridge_root.clone();
        let eel_del = eel_root.clone();
        let delegate = move |boot: &Path| -> io::Result<()> {
            dc.borrow_mut().push(boot.to_string_lossy().into_owned());
            assert!(
                !br_del.join("stop.flag").exists(),
                "target Lua stop.flag disarmed before bootstrap"
            );
            assert!(
                !eel_del.join("stop.flag").exists(),
                "target EEL2 stop.flag disarmed before bootstrap"
            );
            let code = fs::read_to_string(boot).unwrap();
            if code.contains(install::LUA_BRIDGE_NAME) {
                write_fresh_heartbeat_for_test(&br_del);
                fs::write(br_del.join("bridge.lock"), b"{\"owner\":\"new-lua\"}").unwrap();
            }
            if code.contains(install::EEL2_BRIDGE_NAME) {
                write_fresh_heartbeat_for_test(&eel_del);
                fs::write(eel_del.join("bridge.lock"), b"{\"owner\":\"new-eel\"}").unwrap();
            }
            Ok(())
        };

        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(tmp.path().join("reaper.exe")),
            reload_stale_bridges: true,
            allow_reaper_restart: false,
            wait_timeout: Duration::from_secs(15),
            ..Default::default()
        };
        let report = run_inner_with(&opts, &spawn, &|| true, &delegate).unwrap();
        assert!(
            simulator.join().unwrap(),
            "simulator bridges consumed cooperative stop signals"
        );
        assert!(report.ok, "post-reload bridges alive: {report:?}");
        assert!(report.bridges_reloaded);
        assert!(!report.restart_required);
        assert!(!report.stale_lua_bridge && !report.stale_eel2_bridge);
        assert!(!report.reaper_launched);
        assert!(
            calls.borrow().is_empty(),
            "reload must never spawn reaper.exe"
        );
        assert!(
            !del_calls.borrow().is_empty(),
            "reload delegated bootstrap via surviving bridge"
        );
    }

    #[test]
    fn stale_reload_stop_timeout_never_bootstraps_duplicate_loop() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        write_legacy_heartbeat_for_test(&bridge_root);
        write_legacy_heartbeat_for_test(&bridge_root.join("adapters/eel2"));
        fs::write(tmp.path().join("reaper.exe"), b"dummy").unwrap();

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_c = calls.clone();
        let spawn = move |exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_c.borrow_mut().push((
                exe.to_path_buf(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            Ok(())
        };
        let del_n = std::rc::Rc::new(RefCell::new(0usize));
        let dn = del_n.clone();
        let delegate = move |_b: &Path| -> io::Result<()> {
            *dn.borrow_mut() += 1;
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(tmp.path().join("reaper.exe")),
            reload_stale_bridges: true,
            ..Default::default()
        };
        let report = run_inner_with(&opts, &spawn, &|| true, &delegate).unwrap();
        assert_eq!(
            *del_n.borrow(),
            0,
            "never delegate bootstrap when stop timed out"
        );
        assert!(report.restart_required);
        assert!(!report.bridges_reloaded);
        assert!(
            calls.borrow().is_empty(),
            "must never start a second bridge copy when old loop did not confirm stop"
        );
        assert!(report.messages.iter().any(|m| m.contains("duplicate")));
        assert!(
            !report.ok,
            "failed requested reload must not report ok=true"
        );
        assert!(
            !bridge_root.join("stop.flag").exists(),
            "stop.flag must be disarmed on timeout"
        );
        assert!(
            !bridge_root.join("adapters/eel2/stop.flag").exists(),
            "EEL2 stop.flag must be disarmed on timeout"
        );
    }

    #[test]
    fn cross_process_lock_drop_preserves_foreign_token_and_refuses_plain_launch_on_fresh_heartbeat()
    {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bridge_data");
        let guard = acquire_cross_process_lock(&root).unwrap().unwrap();
        assert!(root.join("auto_setup.lock").exists());
        // Simulate another owner replacing lock file: Drop must NOT delete foreign token.
        fs::write(root.join("auto_setup.lock"), b"{\"token\":\"other-owner\"}").unwrap();
        drop(guard);
        assert!(root.join("auto_setup.lock").exists());

        // Fresh heartbeat on EEL2 + launch_reaper=false must delegate bootstrap without plain launch.
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        write_fresh_heartbeat_for_test(&bridge_root.join("adapters/eel2"));
        let reaper_exe = tmp.path().join("reaper.exe");
        fs::write(&reaper_exe, b"dummy").unwrap();
        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_c = calls.clone();
        let _br_s = bridge_root.clone();
        let spawn = move |e: &Path, args: &[&OsStr]| -> io::Result<()> {
            panic!(
                "must never spawn reaper.exe when heartbeat is fresh: {} {args:?}",
                e.display()
            );
        };
        let br_del = bridge_root.clone();
        let delegate = move |_boot: &Path| -> io::Result<()> {
            write_fresh_heartbeat_for_test(&br_del);
            Ok(())
        };
        let _ = calls_c;
        let opts = SetupOptions {
            scripts_dir: Some(scripts),
            bridge_root: Some(bridge_root),
            reaper_exe: Some(reaper_exe),
            launch_reaper: false,
            wait_timeout: Duration::from_secs(1),
            ..Default::default()
        };
        let report = run_inner_with(&opts, &spawn, &|| false, &delegate).unwrap();
        assert!(report.ok, "{:?}", report.messages);
        assert!(!report.reaper_launched);
    }

    #[test]
    fn eel2_coop_stop_writes_owner_scoped_token_in_stop_flag() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eel2_root");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("bridge.lock"),
            b"{\"owner\":\"eel2_test_owner_1\"}",
        )
        .unwrap();
        let r2 = root.clone();
        let h = thread::spawn(move || {
            let sp = r2.join("stop.flag");
            for _ in 0..200 {
                if let Ok(raw) = fs::read_to_string(&sp)
                    && raw.starts_with("stop:")
                    && raw.trim().len() > 5
                {
                    let _ = fs::write(r2.join("stop.flag.captured"), raw);
                    fs::write(r2.join("stop_ack.txt"), b"eel2_test_owner_1").unwrap();
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
        });
        let res = stop_eel2_bridge_cooperative(&root, Duration::from_millis(500));
        h.join().unwrap();
        assert!(res.is_ok(), "expected Ok: {res:?}");
        let cap = fs::read_to_string(root.join("stop.flag.captured")).unwrap();
        assert!(
            cap.trim_start_matches("stop:")
                .starts_with("eel2_test_owner_1:"),
            "flag token must embed owner id: {cap}"
        );
        assert!(
            !root.join("stop.flag").exists(),
            "server disarmed stop.flag after ack"
        );
    }

    #[test]
    fn lua_coop_stop_clears_leftover_own_lock_after_flag_consumed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lua_root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("bridge.lock"), b"{\"owner\":\"old-lua\"}").unwrap();
        let r2 = root.clone();
        let h = thread::spawn(move || {
            let sp = r2.join("stop.flag");
            for _ in 0..100 {
                if sp.exists() {
                    fs::remove_file(&sp).unwrap();
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
        });
        let res = stop_lua_bridge_cooperative(&root, Duration::from_millis(500));
        h.join().unwrap();
        assert!(res.is_ok(), "expected Ok on consumed flag: {res:?}");
        assert!(
            !root.join("bridge.lock").exists(),
            "leftover own lock cleaned"
        );
    }

    #[test]
    fn dead_pid_and_zero_byte_locks_are_cleared_quickly() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bridge_data");
        fs::create_dir_all(&root).unwrap();
        let dead_pid: u32 = u32::MAX;
        fs::write(
            root.join("auto_setup.lock"),
            format!("{{\"pid\":{dead_pid},\"unix_ms\":1,\"token\":\"dead-owner\"}}"),
        )
        .unwrap();
        let t0 = Instant::now();
        let guard = acquire_cross_process_lock(&root).unwrap().unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "dead-pid lock must be reclaimed immediately"
        );
        drop(guard);

        fs::write(root.join("auto_setup.lock"), b"").unwrap();
        let t1 = Instant::now();
        let guard2 = acquire_cross_process_lock(&root).unwrap().unwrap();
        assert!(
            t1.elapsed() < Duration::from_secs(5),
            "0-byte leftover lock must be reclaimed without 30s stall"
        );
        drop(guard2);
        assert!(!root.join("auto_setup.lock").exists());
    }

    #[test]
    fn reload_and_auto_setup_share_single_cross_process_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        fs::create_dir_all(&scripts).unwrap();
        let root = scripts.join("reaper_unified_bridge_data");
        fs::create_dir_all(&root).unwrap();
        let reaper_exe = tmp.path().join("reaper.exe");
        fs::write(&reaper_exe, b"dummy").unwrap();
        write_fresh_heartbeat_for_test(&root);
        write_fresh_heartbeat_for_test(&root.join("adapters/eel2"));

        // Hold the shared cross-process lock; reload_stale_bridges=true must not bypass it on a separate lock.
        let held = acquire_cross_process_lock(&root).unwrap().unwrap();
        assert!(root.join("auto_setup.lock").exists());
        let reload_opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            reload_stale_bridges: true,
            wait_timeout: Duration::from_millis(80),
            ..Default::default()
        };
        let r_reload = run_auto_setup(&reload_opts).unwrap();
        assert!(!r_reload.lua_bridge_started && !r_reload.eel2_bridge_started);
        assert!(!root.join("bridge_reload.lock").exists(), "reload must not use a separate lock");
        assert!(!root.join("bootstrap_start_bridges.lua").exists(), "contended reload must not delegate bootstrap");

        // Normal setup path must also respect the same held cross-process lock.
        let normal_opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(root.clone()),
            reaper_exe: Some(reaper_exe),
            reload_stale_bridges: false,
            launch_reaper: false,
            wait_timeout: Duration::from_millis(80),
            ..Default::default()
        };
        let r_normal = run_auto_setup(&normal_opts).unwrap();
        assert!(!r_normal.lua_bridge_started && !r_normal.eel2_bridge_started);
        assert!(!root.join("bootstrap_start_bridges.lua").exists());

        // Once released, both paths acquire the same lock and complete without contention errors.
        drop(held);
        assert!(!root.join("auto_setup.lock").exists());
        let r_after = run_auto_setup(&normal_opts).unwrap();
        assert!(r_after.ok, "after lock release setup should see live bridges: {r_after:?}");
    }

    #[test]
    fn concurrent_launcher_heartbeat_skips_duplicate_bootstrap() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let bridge_root = scripts.join("reaper_unified_bridge_data");
        write_fresh_heartbeat_for_test(&bridge_root.join("adapters/eel2"));
        fs::write(tmp.path().join("reaper.exe"), b"dummy").unwrap();

        let br_bg = bridge_root.clone();
        let starter = thread::spawn(move || {
            thread::sleep(Duration::from_millis(2));
            write_fresh_heartbeat_for_test(&br_bg);
        });
        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_c = calls.clone();
        let spawn = move |exe: &Path, _args: &[&OsStr]| -> io::Result<()> {
            calls_c.borrow_mut().push((exe.to_path_buf(), Vec::new()));
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts),
            bridge_root: Some(bridge_root),
            reaper_exe: Some(tmp.path().join("reaper.exe")),
            ..Default::default()
        };
        let report = run_inner(&opts, &spawn, &|| true).unwrap();
        starter.join().unwrap();
        assert!(report.ok, "{:?}", report.messages);
        assert!(calls.borrow().is_empty(), "no duplicate bootstrap spawn");
    }

    #[test]
    fn bootstrap_lua_skips_bridge_with_fresh_heartbeat_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let lua_p = tmp.path().join("stainless_reaper_mcp_bridge.lua");
        let code = build_bootstrap_lua(&lua_p, &tmp.path().join("b.eel"), true, false).unwrap();
        let res_dir = tmp.path().join("Resource");
        let data_dir = res_dir.join("Scripts/reaper_unified_bridge_data");
        write_fresh_heartbeat_for_test(&data_dir);
        let lua = mlua::Lua::new();
        let ran = std::rc::Rc::new(std::cell::Cell::new(0));
        let ran_c = ran.clone();
        let api = lua.create_table().unwrap();
        api.set(
            "GetResourcePath",
            lua.create_function(move |_, ()| Ok(res_dir.to_string_lossy().replace('\\', "/")))
                .unwrap(),
        )
        .unwrap();
        api.set(
            "AddRemoveReaScript",
            lua.create_function(move |_, (_a, _s, _p, _c): (bool, i32, String, bool)| {
                ran_c.set(ran_c.get() + 1);
                Ok(123_i64)
            })
            .unwrap(),
        )
        .unwrap();
        lua.globals().set("reaper", api).unwrap();
        lua.load(&code).exec().unwrap();
        assert_eq!(ran.get(), 0, "already-fresh heartbeat must not be restarted");
    }

    #[test]
    fn eel2_coop_stop_refuses_missing_owner_and_never_touches_foreign_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let eel_root = tmp.path().join("eel2");
        fs::create_dir_all(&eel_root).unwrap();
        fs::write(eel_root.join("bridge.lock"), b"{}").unwrap();
        assert!(stop_eel2_bridge_cooperative(&eel_root, Duration::from_millis(50)).is_err());
        assert!(!eel_root.join("stop.flag").exists());
        assert_eq!(
            fs::read_to_string(eel_root.join("bridge.lock")).unwrap(),
            "{}"
        );
    }

    struct Recorder {
        spawns: std::rc::Rc<RefCell<Vec<Vec<String>>>>,
        delegates: std::rc::Rc<RefCell<Vec<String>>>,
    }

    #[allow(clippy::type_complexity)]
    fn make_recorder() -> (
        Recorder,
        impl Fn(&Path, &[&OsStr]) -> io::Result<()>,
        impl Fn(&Path) -> io::Result<()>,
    ) {
        let spawns = std::rc::Rc::new(RefCell::new(Vec::new()));
        let delegates = std::rc::Rc::new(RefCell::new(Vec::new()));
        let sp_c = spawns.clone();
        let del_c = delegates.clone();
        let spawn = move |_e: &Path, args: &[&OsStr]| -> io::Result<()> {
            sp_c.borrow_mut().push(
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            );
            Ok(())
        };
        let delegate = move |p: &Path| -> io::Result<()> {
            del_c.borrow_mut().push(p.to_string_lossy().into_owned());
            Ok(())
        };
        (Recorder { spawns, delegates }, spawn, delegate)
    }

    fn dummy_reaper(tmp: &Path) -> PathBuf {
        let p = tmp.join("reaper.exe");
        fs::write(&p, b"dummy").unwrap();
        p
    }

    #[test]
    fn active_render_job_guard_skips_before_stop_flag_or_bootstrap_side_effects() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let root = scripts.join("reaper_unified_bridge_data");
        fs::create_dir_all(root.join("jobs")).unwrap();
        fs::write(
            root.join("jobs/86128719.json"),
            r#"{"job_id":"86128719","state":"rendering","action":"render.stems"}"#,
        )
        .unwrap();
        let stop_path = root.join("stop.flag");
        fs::write(&stop_path, b"stop:existing-owner:keep\n").unwrap();
        let exe = dummy_reaper(tmp.path());
        let (rec, spawn, delegate) = make_recorder();
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(root.clone()),
            reaper_exe: Some(exe),
            automatic: true,
            min_interval_seconds: 120,
            ..Default::default()
        };
        let r = run_inner_with(&opts, &spawn, &|| true, &delegate).unwrap();
        assert!(!r.ok && r.skipped, "{r:?}");
        assert_eq!(r.reason.as_deref(), Some("render_or_job_in_progress"));
        assert!(r.active_job_ids.iter().any(|id| id == "86128719"), "{r:?}");
        assert_eq!(
            fs::read_to_string(&stop_path).unwrap(),
            "stop:existing-owner:keep\n",
            "stop.flag untouched during render"
        );
        assert!(
            !root.join("bootstrap_start_bridges.lua").exists(),
            "bootstrap script not written during render"
        );
        assert!(
            rec.spawns.borrow().is_empty(),
            "spawn_fn must never be called during render"
        );
        assert!(
            rec.delegates.borrow().is_empty(),
            "delegate_fn must never be called during render"
        );

        // Also when a bridge heartbeat is stale but lock file exists (render froze heartbeat): still skipped.
        fs::write(
            root.join("heartbeat.json"),
            "{\"alive_at_unix_ms\":1,\"script_sha256_prefix\":\"x\"}",
        )
        .unwrap();
        let r2 = run_auto_setup_inner(&opts, &root).unwrap();
        assert!(
            r2.skipped && !r2.ok,
            "run_auto_setup_inner also guarded: {r2:?}"
        );
    }

    #[test]
    fn job_guard_ignores_old_terminal_jobs_and_catches_recent_job_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bridge_data");
        fs::create_dir_all(root.join("jobs")).unwrap();
        let jobs_dir = root.join("jobs");
        let old_path = jobs_dir.join("old_done.json");
        fs::write(&old_path, r#"{"job_id":"old_done","state":"finished"}"#).unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(3600);
        fs::OpenOptions::new()
            .write(true)
            .open(&old_path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        fs::write(
            root.join("bridge.lock"),
            "{\"owner\":\"gone\",\"alive_at_unix_ms\":1}",
        )
        .unwrap();

        assert!(
            active_render_job_ids(&root).is_empty(),
            "old finished job is not active"
        );
        fs::write(
            jobs_dir.join("recent.json"),
            r#"{"job_id":"recent","state":"queued"}"#,
        )
        .unwrap();
        assert!(active_render_job_ids(&root).contains(&"recent".to_string()));

        fs::write(
            jobs_dir.join("recent.json"),
            r#"{"job_id":"recent","state":"failed"}"#,
        )
        .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(jobs_dir.join("recent.json"))
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        assert!(
            active_render_job_ids(&root).is_empty(),
            "old failed job not active"
        );
    }

    #[test]
    fn running_reaper_with_unreachable_bridges_never_spawns_second_reaper_process() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let root = scripts.join("reaper_unified_bridge_data");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("stop.flag"), b"stop:keep-me").unwrap();
        let exe = dummy_reaper(tmp.path());
        for automatic in [true, false] {
            let (rec, spawn, delegate) = make_recorder();
            let opts = SetupOptions {
                scripts_dir: Some(scripts.clone()),
                bridge_root: Some(root.clone()),
                reaper_exe: Some(exe.clone()),
                automatic,
                wait_timeout: Duration::from_millis(100),
                ..Default::default()
            };
            let r = run_inner_with(&opts, &spawn, &|| true, &delegate).unwrap();
            assert!(!r.ok && r.skipped, "{r:?}");
            assert_eq!(
                r.reason.as_deref(),
                Some("bridge_unreachable_while_reaper_running")
            );
            assert!(r.restart_required || r.skipped);
            assert!(
                rec.spawns.borrow().is_empty(),
                "must never spawn reaper.exe when REAPER already running: {:?}",
                rec.spawns.borrow()
            );
            assert!(
                rec.delegates.borrow().is_empty(),
                "no surviving bridge -> no delegation"
            );
            assert!(
                !root.join("bootstrap_start_bridges.lua").exists(),
                "bootstrap not written when no bridge survives"
            );
            assert_eq!(
                fs::read_to_string(root.join("stop.flag")).unwrap(),
                "stop:keep-me"
            );
        }
    }

    #[test]
    fn running_reaper_with_surviving_bridge_delegates_via_bridge_not_process_spawn() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        let root = scripts.join("reaper_unified_bridge_data");
        write_fresh_heartbeat_for_test(&root.join("adapters/eel2"));
        let exe = dummy_reaper(tmp.path());
        let (rec, spawn, _unused_del) = make_recorder();
        let delegates = std::rc::Rc::new(RefCell::new(Vec::new()));
        let del_c = delegates.clone();
        let root_s = root.clone();
        let delegate = move |boot: &Path| -> io::Result<()> {
            del_c.borrow_mut().push(boot.to_string_lossy().into_owned());
            write_fresh_heartbeat_for_test(&root_s);
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(root.clone()),
            reaper_exe: Some(exe),
            wait_timeout: Duration::from_secs(1),
            ..Default::default()
        };
        let r = run_inner_with(&opts, &spawn, &|| true, &delegate).unwrap();
        assert!(r.ok, "{r:?}");
        assert!(
            rec.spawns.borrow().is_empty(),
            "must never call spawn_fn(reaper.exe, [lua]) for already-running REAPER"
        );
        assert_eq!(
            delegates.borrow().len(),
            1,
            "delegate_fn called once on surviving bridge"
        );
        let boot_code = fs::read_to_string(root.join("bootstrap_start_bridges.lua")).unwrap();
        assert!(boot_code.contains(install::LUA_BRIDGE_NAME));
        assert!(!boot_code.contains(install::EEL2_BRIDGE_NAME));
    }

    #[test]
    fn job_guard_distinguishes_frozen_render_job_from_orphaned_stale_job_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bridge_data");
        fs::create_dir_all(root.join("jobs")).unwrap();
        // Live 70s render: job file modified at render start (70s ago), heartbeat ALSO frozen at that time.
        fs::write(root.join("heartbeat.json"), b"{\"alive_at_unix_ms\":1}").unwrap();
        let hb_path = root.join("heartbeat.json");
        let t_render_start = SystemTime::now() - Duration::from_secs(70);
        fs::OpenOptions::new()
            .write(true)
            .open(&hb_path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(t_render_start))
            .unwrap();
        let job_path = root.join("jobs/live_render.json");
        fs::write(&job_path, r#"{"job_id":"live_render","state":"rendering"}"#).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&job_path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(t_render_start + Duration::from_millis(100)),
            )
            .unwrap();
        let ids = active_render_job_ids(&root);
        assert_eq!(
            ids,
            vec!["live_render".to_string()],
            "long render with frozen heartbeat and job mtime >= frozen heartbeat must stay active"
        );

        // Orphaned rendering job from a dead bridge: job mtime 2 min ago while bridge heartbeat keeps ticking (mtime now).
        fs::write(root.join("heartbeat.json"), b"{\"alive_at_unix_ms\":1}").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&hb_path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(SystemTime::now()))
            .unwrap();
        let ids2 = active_render_job_ids(&root);
        assert!(
            ids2.is_empty(),
            "orphan job file older than live ticking heartbeat must not block setup forever: {ids2:?}"
        );
    }

    #[test]
    fn startup_auto_setup_rate_limit_default_and_env_cli_opt_out() {
        let opts_auto = SetupOptions {
            automatic: true,
            min_interval_seconds: 0,
            ..Default::default()
        };
        assert_eq!(effective_min_interval_seconds(&opts_auto), 120);
        let opts_explicit = SetupOptions {
            automatic: false,
            min_interval_seconds: 0,
            ..Default::default()
        };
        assert_eq!(effective_min_interval_seconds(&opts_explicit), 0);

        let args: Vec<String> = [
            "--surface",
            "typed",
            "--no-startup-auto-setup",
            "--read-only",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let (disabled, rest) = extract_no_startup_auto_setup(&args);
        assert!(disabled);
        assert_eq!(rest, vec!["--surface", "typed", "--read-only"]);
        let (disabled2, _) = extract_no_startup_auto_setup(&rest);
        assert!(!disabled2);

        unsafe {
            env::remove_var("STAINLESS_REAPER_MCP_AUTO_SETUP");
            env::set_var("REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP", "1");
            assert!(!auto_setup_enabled_from_env());
            env::set_var("REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP", "true");
            assert!(!auto_setup_enabled_from_env());
            env::set_var("REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP", "0");
            assert!(auto_setup_enabled_from_env());
            env::remove_var("REAPER_UNIFIED_DISABLE_STARTUP_AUTO_SETUP");
        }
    }

    #[test]
    fn bootstrap_lua_never_starts_bridges_when_lock_fresh_or_render_job_active() {
        let tmp = tempfile::tempdir().unwrap();
        let lua_p = tmp.path().join("stainless_reaper_mcp_bridge.lua");
        let code = build_bootstrap_lua(&lua_p, &tmp.path().join("b.eel"), true, false).unwrap();
        let res_dir = tmp.path().join("Resource");
        let data_dir = res_dir.join("Scripts/reaper_unified_bridge_data");
        fs::create_dir_all(data_dir.join("jobs")).unwrap();
        // Stale heartbeat (>5s), fresh bridge.lock (<120s): must NOT start duplicate bridge.
        fs::write(
            data_dir.join("heartbeat.json"),
            format!("{{\"alive_at_unix_ms\":{}}}", unix_now_ms() - 60_000),
        )
        .unwrap();
        fs::write(
            data_dir.join("bridge.lock"),
            format!(
                "{{\"owner\":\"live\",\"alive_at_unix_ms\":{}}}",
                unix_now_ms()
            ),
        )
        .unwrap();

        let ran = std::rc::Rc::new(std::cell::Cell::new(0));
        let lua = mlua::Lua::new();
        let rc = res_dir.to_string_lossy().replace('\\', "/");
        let api = lua.create_table().unwrap();
        api.set(
            "GetResourcePath",
            lua.create_function(move |_, ()| Ok(rc.clone())).unwrap(),
        )
        .unwrap();
        api.set(
            "EnumerateFiles",
            lua.create_function(|_, (dir, idx): (String, i32)| {
                if idx < 0 {
                    return Ok(None::<String>);
                }
                let mut names: Vec<String> = fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                Ok(names.get(idx as usize).cloned())
            })
            .unwrap(),
        )
        .unwrap();
        let ran_c = ran.clone();
        api.set(
            "AddRemoveReaScript",
            lua.create_function(move |_, (_a, _s, _p, _c): (bool, i32, String, bool)| {
                ran_c.set(ran_c.get() + 1);
                Ok(123_i64)
            })
            .unwrap(),
        )
        .unwrap();
        api.set(
            "Main_OnCommand",
            lua.create_function(|_, (_id, _f): (i64, i32)| Ok(()))
                .unwrap(),
        )
        .unwrap();
        lua.globals().set("reaper", api).unwrap();
        lua.load(&code).exec().unwrap();
        assert_eq!(
            ran.get(),
            0,
            "fresh bridge.lock must prevent duplicate bootstrap start"
        );

        // Stale lock + active render job on disk -> still never start a duplicate bridge.
        fs::write(
            data_dir.join("bridge.lock"),
            format!(
                "{{\"owner\":\"stale\",\"alive_at_unix_ms\":{}}}",
                unix_now_ms() - 600_000
            ),
        )
        .unwrap();
        fs::write(
            data_dir.join("jobs/j1.json"),
            "{\"job_id\":\"j1\",\"state\":\"rendering\"}",
        )
        .unwrap();
        lua.load(&code).exec().unwrap();
        assert_eq!(
            ran.get(),
            0,
            "active render job must prevent bootstrap start"
        );

        // Positive control: job finished, lock stale, heartbeat stale -> bootstrap starts bridge.
        fs::write(
            data_dir.join("jobs/j1.json"),
            "{\"job_id\":\"j1\",\"state\":\"finished\"}",
        )
        .unwrap();
        lua.load(&code).exec().unwrap();
        assert_eq!(
            ran.get(),
            1,
            "truly dead bridge starts once render job is finished"
        );
    }
}
