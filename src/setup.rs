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
        list.push(format!("{{ path = {p}, hb = data_root .. \"/heartbeat.json\" }}"));
    }
    if start_eel {
        let p = install::lua_quoted_path(eel_path)?;
        list.push(format!(
            "{{ path = {p}, hb = data_root .. \"/adapters/eel2/heartbeat.json\" }}"
        ));
    }
    let entries = list.join(", ");
    Ok(format!(
        "-- Generated one-shot bridge bootstrap. Does not touch project contents.\nlocal resource_path = reaper.GetResourcePath and reaper.GetResourcePath() or \"\"\nlocal data_root = os.getenv(\"REAPER_UNIFIED_BRIDGE_DIR\") or (resource_path .. \"/Scripts/reaper_unified_bridge_data\")\nlocal function hb_fresh(p)\n  local f = io.open(p, \"rb\")\n  if not f then return false end\n  local s = f:read(\"*a\") or \"\"\n  f:close()\n  local ms = tonumber(string.match(s, '\"alive_at_unix_ms\":(%d+)'))\n  if not ms then return false end\n  local age = os.time() * 1000 - ms\n  return age >= -2000 and age < 5000\nend\nlocal bridge_files = {{ {entries} }}\nfor _, item in ipairs(bridge_files) do\n  if not hb_fresh(item.hb) then\n    local cmd_id = reaper.AddRemoveReaScript(true, 0, item.path, false)\n    if cmd_id and cmd_id > 0 then reaper.Main_OnCommand(cmd_id, 0) end\n  end\nend\n"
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

fn run_inner(
    opts: &SetupOptions,
    spawn_fn: &dyn Fn(&Path, &[&OsStr]) -> io::Result<()>,
    running_fn: &dyn Fn() -> bool,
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

    let lua_before = heartbeat_fresh(&bridge_root);
    let eel_before = heartbeat_fresh(&eel2_root);
    let mut messages = Vec::new();

    // 1. Ensure bridge scripts and optional autostart are installed (dry-run safe).
    let install_report = install::run_install(&InstallOptions {
        scripts_dir: Some(scripts_dir.clone()),
        autostart: opts.ensure_autostart,
        dry_run: opts.dry_run,
        ..Default::default()
    })?;
    messages.extend(install_report.messages);
    let lua_dest = scripts_dir.join(install::LUA_BRIDGE_NAME);
    let eel_dest = scripts_dir.join(install::EEL2_BRIDGE_NAME);

    let mut start_lua = !lua_before;
    let mut start_eel = !eel_before;
    let running_before = running_fn();
    let (mut lua_stale_flag, mut eel_stale_flag) = stale_alive_flags(&bridge_root);
    let mut restart_required = lua_stale_flag || eel_stale_flag;
    let mut bridges_reloaded = false;
    if restart_required && !opts.reload_stale_bridges {
        messages.push(format!(
            "Running bridge build is stale relative to server scripts (lua_stale={lua_stale_flag}, eel2_stale={eel_stale_flag}). REAPER was NOT restarted and project untouched. Reload bridges in place via reaper_setup with reload_stale_bridges=true or `stainless-reaper-mcp setup --reload-stale-bridges`, or restart REAPER manually after saving your project."
        ));
    }

    if opts.dry_run {
        return Ok(SetupReport {
            ok: true,
            dry_run: true,
            reaper_running_before: running_before,
            reaper_launched: false,
            reaper_exe: find_reaper_executable(opts.reaper_exe.as_deref())
                .map(|p| p.to_string_lossy().replace('\\', "/")),
            scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
            lua_bridge_alive_before: lua_before,
            eel2_bridge_alive_before: eel_before,
            lua_bridge_alive: lua_before,
            eel2_bridge_alive: eel_before,
            lua_bridge_started: false,
            eel2_bridge_started: false,
            autostart_ensured: opts.ensure_autostart,
            restart_required,
            stale_lua_bridge: lua_stale_flag,
            stale_eel2_bridge: eel_stale_flag,
            bridges_reloaded,
            lua_bridge_reloaded: false,
            eel2_bridge_reloaded: false,
            messages,
        });
    }

    let mut lua_reload_stopped = false;
    let mut eel_reload_stopped = false;
    let effective_running = running_before || lua_before || eel_before;
    if opts.reload_stale_bridges && restart_required && effective_running {
        let timeout = stop_confirm_timeout();
        if lua_stale_flag && lua_before {
            match stop_lua_bridge_cooperative(&bridge_root, timeout) {
                Ok(()) => {
                    let _ = fs::remove_file(bridge_root.join("heartbeat.json"));
                    start_lua = true;
                    lua_reload_stopped = true;
                    messages.push("Cooperatively stopped stale Lua bridge via stop.flag; scheduling fresh in-place script start (REAPER not restarted).".into());
                }
                Err(err) => {
                    messages.push(format!("Could not stop stale Lua bridge cleanly in place: {err}. Not starting a second bridge copy to avoid duplicate defer loops."));
                }
            }
        }
        if eel_stale_flag && eel_before {
            match stop_eel2_bridge_cooperative(&eel2_root, timeout) {
                Ok(()) => {
                    let _ = fs::remove_file(eel2_root.join("heartbeat.json"));
                    start_eel = true;
                    eel_reload_stopped = true;
                    messages.push("Cooperatively stopped stale EEL2 bridge via stop.flag + stop_ack; scheduling fresh in-place script start (REAPER not restarted).".into());
                }
                Err(err) => {
                    messages.push(format!("Could not stop stale EEL2 bridge cleanly in place: {err}. Not starting a second bridge copy to avoid duplicate defer loops."));
                }
            }
        }
    }

    if effective_running && (start_lua || start_eel) {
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
            messages.push("Missing bridge heartbeats appeared during startup grace window (another launcher such as __startup.lua started them); skipped duplicate bootstrap delegation.".into());
        }
    }

    if !start_lua && !start_eel {
        if restart_required {
            messages.push("Bridges are alive but stale: automatic bootstrap skipped to avoid duplicate defer loops; bridge reload is required (restart_required=true).".into());
        } else {
            messages.push("Both bridges already alive — no bootstrap or restart performed.".into());
        }
        let lua_now_liveness = heartbeat_fresh(&bridge_root);
        let eel_now_liveness = heartbeat_fresh(&eel2_root);
        let ok = lua_now_liveness
            && eel_now_liveness
            && !(opts.reload_stale_bridges && restart_required);
        return Ok(SetupReport {
            ok,
            dry_run: false,
            reaper_running_before: running_before,
            reaper_launched: false,
            reaper_exe: find_reaper_executable(opts.reaper_exe.as_deref())
                .map(|p| p.to_string_lossy().replace('\\', "/")),
            scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
            lua_bridge_alive_before: lua_before,
            eel2_bridge_alive_before: eel_before,
            lua_bridge_alive: lua_now_liveness,
            eel2_bridge_alive: eel_now_liveness,
            lua_bridge_started: false,
            eel2_bridge_started: false,
            autostart_ensured: opts.ensure_autostart,
            restart_required,
            stale_lua_bridge: lua_stale_flag,
            stale_eel2_bridge: eel_stale_flag,
            bridges_reloaded: false,
            lua_bridge_reloaded: false,
            eel2_bridge_reloaded: false,
            messages,
        });
    }

    // Some bridge is not running: we will run a one-shot bootstrap script containing ONLY non-alive bridges.
    let mut reaper_launched = false;
    let mut started_lua = false;
    let mut started_eel = false;

    let reaper_exe = find_reaper_executable(opts.reaper_exe.as_deref());
    match reaper_exe {
        None => {
            messages.push(
                "REAPER executable not found automatically. Set STAINLESS_REAPER_MCP_REAPER_EXE or launch REAPER manually."
                    .into(),
            );
        }
        Some(ref exe) => {
            let need_launch = !effective_running && opts.launch_reaper;
            if !effective_running && !opts.launch_reaper {
                messages.push(
                    "REAPER is not running and launch_reaper=false; skipping REAPER startup and bridge bootstrap."
                        .into(),
                );
            } else {
                if need_launch {
                    messages.push(format!("Launching REAPER: {}", exe.display()));
                    spawn_fn(exe, &[])
                        .with_context(|| format!("Failed to launch REAPER at {}", exe.display()))?;
                    // Wait until process is observable, then give script engine a brief warm-up.
                    let proc_deadline = Instant::now() + Duration::from_secs(15);
                    while Instant::now() < proc_deadline {
                        if running_fn() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(300));
                    }
                    thread::sleep(Duration::from_secs(2));
                    reaper_launched = running_fn();
                } else {
                    messages.push(
                        "REAPER already running — delegating bootstrap script to existing instance without -new."
                            .into(),
                    );
                }

                fs::create_dir_all(&bridge_root)?;
                // Disarm any leftover stop signals before starting/restarting bridge scripts on every bootstrap path.
                if start_lua {
                    let _ = fs::remove_file(bridge_root.join("stop.flag"));
                }
                if start_eel {
                    let _ = fs::remove_file(eel2_root.join("stop.flag"));
                    let _ = fs::remove_file(eel2_root.join("stop_ack.txt"));
                }
                let boot_path = bridge_root.join("bootstrap_start_bridges.lua");
                let boot_code = build_bootstrap_lua(&lua_dest, &eel_dest, start_lua, start_eel)?;
                fs::write(&boot_path, boot_code)?;

                // Pass script path as sole argument — REAPER delegates to running instance in default config.
                spawn_fn(exe, &[boot_path.as_os_str()])
                    .context("Failed to delegate bootstrap script to REAPER")?;

                let deadline = Instant::now() + opts.wait_timeout;
                while Instant::now() < deadline {
                    started_lua = start_lua && bridge_running_expected(&bridge_root);
                    started_eel = start_eel && bridge_running_expected(&eel2_root);
                    let lua_done = !start_lua || started_lua;
                    let eel_done = !start_eel || started_eel;
                    if lua_done && eel_done {
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                started_lua = start_lua && bridge_running_expected(&bridge_root);
                started_eel = start_eel && bridge_running_expected(&eel2_root);
            }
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
    lua_stale_flag = now_ls;
    eel_stale_flag = now_es;
    restart_required = lua_stale_flag || eel_stale_flag;
    let lua_bridge_reloaded = lua_reload_stopped && started_lua && !lua_stale_flag;
    let eel2_bridge_reloaded = eel_reload_stopped && started_eel && !eel_stale_flag;
    bridges_reloaded = lua_bridge_reloaded || eel2_bridge_reloaded;
    let ok = lua_now && eel_now && !(opts.reload_stale_bridges && restart_required);
    if opts.reload_stale_bridges && restart_required {
        messages.push("Requested stale-bridge reload did not finish cleanly: restart_required=true remains set (REAPER was not restarted).".into());
    }
    if ok {
        messages.push("Both Lua and EEL2 bridges confirmed alive via heartbeat.".into());
    } else {
        messages.push(
            "Setup ran, but not all bridges reported a fresh heartbeat yet (check REAPER ReaScript error dialogs or call bridge_get_status).".into(),
        );
    }

    Ok(SetupReport {
        ok,
        dry_run: false,
        reaper_running_before: running_before,
        reaper_launched,
        reaper_exe: reaper_exe.map(|p| p.to_string_lossy().replace('\\', "/")),
        scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
        lua_bridge_alive_before: lua_before,
        eel2_bridge_alive_before: eel_before,
        lua_bridge_alive: lua_now,
        eel2_bridge_alive: eel_now,
        lua_bridge_started: started_lua,
        eel2_bridge_started: started_eel,
        autostart_ensured: opts.ensure_autostart,
        restart_required,
        stale_lua_bridge: lua_stale_flag,
        stale_eel2_bridge: eel_stale_flag,
        bridges_reloaded,
        lua_bridge_reloaded,
        eel2_bridge_reloaded,
        messages,
    })
}

pub fn auto_setup_enabled_from_env() -> bool {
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
    if !opts.dry_run && opts.min_interval_seconds > 0 {
        let dir = bridge_root.join("logs");
        let marker = dir.join("last_auto_setup_attempt_ms.txt");
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Ok(txt) = fs::read_to_string(&marker)
            && let Ok(prev_ms) = txt.trim().parse::<u64>()
            && now_ms >= prev_ms
            && now_ms - prev_ms < opts.min_interval_seconds.saturating_mul(1_000)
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
                messages: vec![format!(
                    "Auto-setup rate-limited: another MCP server ran setup {}s ago (limit {}s); skipped to avoid duplicate REAPER windows.",
                    now_ms.saturating_sub(prev_ms) / 1_000,
                    opts.min_interval_seconds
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
    let mut effective_opts = opts.clone();
    if opts.reload_stale_bridges {
        effective_opts.launch_reaper = false;
    }
    let bridge_root = bridge_root_for_opts(&effective_opts);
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

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_clone = calls.clone();
        let running_flag = std::rc::Rc::new(std::cell::Cell::new(false));
        let running_flag_for_spawn = running_flag.clone();
        let bridge_root_for_spawn = bridge_root.clone();
        let spawn = move |_exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_clone.borrow_mut().push((
                PathBuf::new(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            if args.is_empty() {
                running_flag_for_spawn.set(true);
            } else {
                // Bootstrap delegated -> simulate bridge heartbeat appearing after script runs.
                write_fresh_heartbeat_for_test(&bridge_root_for_spawn);
            }
            Ok(())
        };
        let is_running = {
            let rf = running_flag.clone();
            move || rf.get()
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            wait_timeout: Duration::from_secs(2),
            ..Default::default()
        };

        let report = run_inner(&opts, &spawn, &is_running).unwrap();
        assert!(report.ok, "expected setup ok: {:?}", report.messages);
        assert!(
            !report.reaper_launched,
            "fresh EEL2 heartbeat implies running REAPER even when process scan misses it"
        );
        assert!(!report.reaper_running_before);
        assert!(report.lua_bridge_started);
        assert!(
            !report.eel2_bridge_started,
            "already alive EEL2 bridge must not be restarted"
        );

        let log = calls.borrow();
        assert_eq!(
            log.len(),
            1,
            "only bootstrap delegation, never plain launch"
        );
        assert_eq!(log[0].1.len(), 1);
        assert!(log[0].1[0].ends_with("bootstrap_start_bridges.lua"));
        let boot_code = fs::read_to_string(&log[0].1[0]).unwrap();
        assert!(boot_code.contains(install::LUA_BRIDGE_NAME));
        assert!(!boot_code.contains(install::EEL2_BRIDGE_NAME));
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
        let bridge_root_for_spawn = bridge_root.clone();
        let spawn = move |_exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            calls_clone.borrow_mut().push((
                PathBuf::new(),
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            ));
            assert!(
                !args.is_empty(),
                "must never plain-launch when REAPER already running"
            );
            write_fresh_heartbeat_for_test(&bridge_root_for_spawn);
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(reaper_exe.clone()),
            wait_timeout: Duration::from_secs(2),
            ..Default::default()
        };
        let report = run_inner(&opts, &spawn, &|| true).unwrap();
        assert!(report.ok);
        assert!(report.reaper_running_before);
        assert!(!report.reaper_launched);
        let log = calls.borrow();
        assert_eq!(log.len(), 1, "only bootstrap delegation, no plain launch");
        assert!(log[0].1[0].ends_with("bootstrap_start_bridges.lua"));
        let boot_code = fs::read_to_string(&log[0].1[0]).unwrap();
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
            // Outlive run_inner's wait budgets even on loaded CI runners; returns immediately once both loops stop.
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                let stop_p = br_sim.join("stop.flag");
                if stop_p.exists() {
                    let _ = fs::remove_file(br_sim.join("bridge.lock"));
                    let _ = fs::remove_file(&stop_p);
                }
                let lua_done = !stop_p.exists();
                let eel_stop_p = eel_sim.join("stop.flag");
                let eel_ack_p = eel_sim.join("stop_ack.txt");
                if eel_stop_p.exists() && !eel_ack_p.exists() {
                    // EEL2 writes stop_ack.txt with its owner and never deletes stop.flag itself.
                    fs::write(&eel_ack_p, b"old-eel").unwrap();
                    fs::write(eel_sim.join("bridge.lock"), b"{}").unwrap();
                }
                let eel_done = fs::read_to_string(&eel_ack_p)
                    .map(|s| s.trim() == "old-eel")
                    .unwrap_or(false);
                if lua_done && eel_done {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        });

        let calls: CallLog = std::rc::Rc::new(RefCell::new(Vec::new()));
        let calls_c = calls.clone();
        let br_spawn = bridge_root.clone();
        let eel_spawn = eel_root.clone();
        let spawn = move |exe: &Path, args: &[&OsStr]| -> io::Result<()> {
            let arg_strs: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                arg_strs.len(),
                1,
                "reload must only delegate a bootstrap .lua script, never launch plain REAPER: {arg_strs:?}"
            );
            assert!(arg_strs[0].ends_with(".lua"));
            // At delegation time both old loops must have already stopped (no two loops coexisting).
            assert!(
                !br_spawn.join("stop.flag").exists(),
                "old Lua loop still active when bootstrap delegated"
            );
            assert!(
                !eel_spawn.join("stop.flag").exists(),
                "server must disarm EEL2 stop.flag before bootstrap so new loop does not die"
            );
            calls_c.borrow_mut().push((exe.to_path_buf(), arg_strs));
            // Simulate REAPER executing the bootstrap: new stamped bridge instances write heartbeats and locks.
            write_fresh_heartbeat_for_test(&br_spawn);
            write_fresh_heartbeat_for_test(&eel_spawn);
            fs::write(br_spawn.join("bridge.lock"), b"{\"owner\":\"new-lua\"}").unwrap();
            fs::write(eel_spawn.join("bridge.lock"), b"{\"owner\":\"new-eel\"}").unwrap();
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
        let report = run_inner(&opts, &spawn, &|| true).unwrap();
        assert!(
            simulator.join().unwrap(),
            "simulator bridges consumed cooperative stop signals"
        );
        assert!(report.ok, "post-reload bridges alive: {report:?}");
        assert!(report.bridges_reloaded);
        assert!(!report.restart_required);
        assert!(!report.stale_lua_bridge && !report.stale_eel2_bridge);
        assert!(!report.reaper_launched);
        assert!(!calls.borrow().is_empty());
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
        let opts = SetupOptions {
            scripts_dir: Some(scripts.clone()),
            bridge_root: Some(bridge_root.clone()),
            reaper_exe: Some(tmp.path().join("reaper.exe")),
            reload_stale_bridges: true,
            ..Default::default()
        };
        let report = run_inner(&opts, &spawn, &|| true).unwrap();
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
        let br_s = bridge_root.clone();
        let spawn = move |_e: &Path, args: &[&OsStr]| -> io::Result<()> {
            assert!(
                !args.is_empty(),
                "must never plain-launch when heartbeat is fresh"
            );
            write_fresh_heartbeat_for_test(&br_s);
            calls_c.borrow_mut().push((PathBuf::new(), Vec::new()));
            Ok(())
        };
        let opts = SetupOptions {
            scripts_dir: Some(scripts),
            bridge_root: Some(bridge_root),
            reaper_exe: Some(reaper_exe),
            launch_reaper: false,
            wait_timeout: Duration::from_secs(1),
            ..Default::default()
        };
        let report = run_inner(&opts, &spawn, &|| false).unwrap();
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
}
