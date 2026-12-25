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
  -h, --help          Show this help and exit

Server surface flags may also be passed alongside setup: --profile <list>, --surface compact|typed, --read-only.
"#;

static SETUP_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn setup_lock() -> &'static Mutex<()> {
    SETUP_LOCK.get_or_init(|| Mutex::new(()))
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
    pub messages: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct MinimalHeartbeat {
    alive_at_unix_ms: u64,
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn heartbeat_fresh(root: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(root.join("heartbeat.json")) else {
        return false;
    };
    let Ok(hb) = serde_json::from_str::<MinimalHeartbeat>(&raw) else {
        return false;
    };
    unix_now_ms().saturating_sub(hb.alive_at_unix_ms) <= STALE_MS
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
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("heartbeat.json"),
        format!("{{\"alive_at_unix_ms\":{}}}", unix_now_ms()),
    )
    .unwrap();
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
        list.push(p);
    }
    if start_eel {
        let p = install::lua_quoted_path(eel_path)?;
        list.push(p);
    }
    let entries = list.join(", ");
    Ok(format!(
        "-- Generated one-shot bridge bootstrap. Does not touch project contents.\nlocal bridge_files = {{ {entries} }}\nfor _, script_path in ipairs(bridge_files) do\n  local cmd_id = reaper.AddRemoveReaScript(true, 0, script_path, true)\n  if cmd_id and cmd_id > 0 then reaper.Main_OnCommand(cmd_id, 0) end\nend\n"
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
        None => default_bridge_root_for(&scripts_dir),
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

    let start_lua = !lua_before;
    let start_eel = !eel_before;
    let running_before = running_fn();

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
            messages,
        });
    }

    if !start_lua && !start_eel {
        messages.push("Both bridges already alive — no bootstrap or restart performed.".into());
        return Ok(SetupReport {
            ok: true,
            dry_run: false,
            reaper_running_before: running_before,
            reaper_launched: false,
            reaper_exe: find_reaper_executable(opts.reaper_exe.as_deref())
                .map(|p| p.to_string_lossy().replace('\\', "/")),
            scripts_dir: scripts_dir.to_string_lossy().replace('\\', "/"),
            lua_bridge_alive_before: lua_before,
            eel2_bridge_alive_before: eel_before,
            lua_bridge_alive: true,
            eel2_bridge_alive: true,
            lua_bridge_started: false,
            eel2_bridge_started: false,
            autostart_ensured: opts.ensure_autostart,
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
            let need_launch = !running_before && opts.launch_reaper;
            if !running_before && !opts.launch_reaper {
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
                    reaper_launched = true;
                } else {
                    messages.push(
                        "REAPER already running — delegating bootstrap script to existing instance without -new."
                            .into(),
                    );
                }

                fs::create_dir_all(&bridge_root)?;
                let boot_path = bridge_root.join("bootstrap_start_bridges.lua");
                let boot_code = build_bootstrap_lua(&lua_dest, &eel_dest, start_lua, start_eel)?;
                fs::write(&boot_path, boot_code)?;

                // Pass script path as sole argument — REAPER delegates to running instance in default config.
                spawn_fn(exe, &[boot_path.as_os_str()])
                    .context("Failed to delegate bootstrap script to REAPER")?;

                let deadline = Instant::now() + opts.wait_timeout;
                while Instant::now() < deadline {
                    started_lua = start_lua && heartbeat_fresh(&bridge_root);
                    started_eel = start_eel && heartbeat_fresh(&eel2_root);
                    let lua_done = !start_lua || started_lua;
                    let eel_done = !start_eel || started_eel;
                    if lua_done && eel_done {
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                started_lua = start_lua && heartbeat_fresh(&bridge_root);
                started_eel = start_eel && heartbeat_fresh(&eel2_root);
            }
        }
    }

    let lua_now = heartbeat_fresh(&bridge_root);
    let eel_now = heartbeat_fresh(&eel2_root);
    let ok = lua_now && eel_now;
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
}

impl Drop for CrossProcessLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn bridge_root_for_opts(opts: &SetupOptions) -> PathBuf {
    if let Some(p) = &opts.bridge_root {
        return p.clone();
    }
    let scripts_dir = opts.scripts_dir.clone().unwrap_or_else(|| {
        install::default_reaper_scripts_dir().unwrap_or_else(|_| PathBuf::from("."))
    });
    default_bridge_root_for(&scripts_dir)
}

fn acquire_cross_process_lock(bridge_root: &Path) -> Option<CrossProcessLock> {
    use std::io::Write as _;
    fs::create_dir_all(bridge_root).ok()?;
    let lock_path = bridge_root.join("auto_setup.lock");
    let deadline = Instant::now() + Duration::from_secs(30);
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
                let _ = write!(f, "{{\"pid\":{},\"unix_ms\":{}}}", std::process::id(), now_ms);
                return Some(CrossProcessLock { path: lock_path });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let stale = fs::metadata(&lock_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|age| age > Duration::from_secs(120))
                    .unwrap_or(false);
                if stale {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(250));
            }
            Err(_) => return None,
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
            && now_ms - prev_ms < opts.min_interval_seconds * 1000
        {
            let lua_alive = heartbeat_fresh(bridge_root);
            let eel_alive = heartbeat_fresh(&bridge_root.join("adapters").join("eel2"));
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
                messages: vec![format!(
                    "Auto-setup rate-limited: another MCP server ran setup {}s ago (limit {}s); skipped to avoid duplicate REAPER windows.",
                    (now_ms - prev_ms) / 1000,
                    opts.min_interval_seconds
                )],
            });
        }
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(&marker, now_ms.to_string());
    }
    run_inner(opts, &real_spawn, &reaper_process_running)
}

pub fn run_auto_setup(opts: &SetupOptions) -> Result<SetupReport> {
    let _guard = setup_lock().lock().unwrap_or_else(|e| e.into_inner());
    let bridge_root = bridge_root_for_opts(opts);
    let cross_lock = if opts.dry_run {
        None
    } else {
        acquire_cross_process_lock(&bridge_root)
    };
    if !opts.dry_run && cross_lock.is_none() {
        let lua_alive = heartbeat_fresh(&bridge_root);
        let eel_alive = heartbeat_fresh(&bridge_root.join("adapters").join("eel2"));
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
            messages: vec!["Another process holds the cross-process auto-setup lock; skipped spawning REAPER or bootstrap to avoid duplicate instances.".into()],
        });
    }
    let report = run_auto_setup_inner(opts, &bridge_root)?;
    drop(cross_lock);
    if !opts.dry_run {
        let dir = bridge_root.join("logs");
        if fs::create_dir_all(&dir).is_ok()
            && let Ok(bytes) = serde_json::to_vec_pretty(&report)
        {
            let _ = fs::write(dir.join("last_setup_report.json"), bytes);
        }
    }
    Ok(report)
}

pub fn format_human_report(report: &SetupReport) -> String {
    format!(
        "REAPER automatic setup (ok={}):\n  - REAPER exe: {}\n  - scripts dir: {}\n  - Lua bridge alive: {} -> {}\n  - EEL2 bridge alive: {} -> {}\n{}\n",
        report.ok,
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
        assert!(report.reaper_launched);
        assert!(!report.reaper_running_before);
        assert!(report.lua_bridge_started);
        assert!(
            !report.eel2_bridge_started,
            "already alive EEL2 bridge must not be restarted"
        );

        let log = calls.borrow();
        assert_eq!(
            log.len(),
            2,
            "one plain REAPER launch + one bootstrap delegation"
        );
        assert!(
            log[0].1.is_empty(),
            "first spawn launches REAPER without args"
        );
        assert_eq!(log[1].1.len(), 1);
        assert!(log[1].1[0].ends_with("bootstrap_start_bridges.lua"));
        let boot_code = fs::read_to_string(&log[1].1[0]).unwrap();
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
        assert!(report.messages.iter().any(|m| m.contains("rate-limited")), "{:?}", report.messages);
        assert!(!bridge_root.join("auto_setup.lock").exists(), "cross-process lock not released");
    }
}
