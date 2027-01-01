//! Self-contained bridge and MCP client installer invoked by the binary's `install` subcommand.
//! Bridge sources are embedded at compile time so a lone binary can install everything.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};

pub const SERVER_KEY: &str = "stainless-reaper-mcp";
pub const LUA_BRIDGE_NAME: &str = "stainless_reaper_mcp_bridge.lua";
pub const EEL2_BRIDGE_NAME: &str = "stainless_reaper_mcp_bridge.eel";
pub(crate) const EMBEDDED_LUA_BRIDGE: &str =
    include_str!("../bridge/stainless_reaper_mcp_bridge.lua");
pub(crate) const EMBEDDED_EEL2_BRIDGE: &str =
    include_str!("../bridge/stainless_reaper_mcp_bridge.eel");

const STARTUP_BEGIN: &str = "-- === BEGIN STAINLESS REAPER MCP BRIDGES ===";
const STARTUP_END: &str = "-- === END STAINLESS REAPER MCP BRIDGES ===";
const CODEX_BEGIN: &str = "# === BEGIN STAINLESS REAPER MCP ===";
const CODEX_END: &str = "# === END STAINLESS REAPER MCP ===";

pub const USAGE: &str = r#"stainless-reaper-mcp — REAPER MCP server

Usage:
  stainless-reaper-mcp                       Run MCP server over stdio (default, used by AI clients)
  stainless-reaper-mcp install [options]     Install REAPER bridges and optional MCP client entries
  stainless-reaper-mcp setup [options]       Run automatic REAPER/bridge setup now (auto-runs on server start)
  stainless-reaper-mcp --no-startup-auto-setup   Run MCP server without background bridge auto-setup on start
  stainless-reaper-mcp --version | -V        Print package version and exit
  stainless-reaper-mcp help | --help | -h    Show this help (also: install --help, setup --help)

Install options:
  --autostart             Add managed block to <REAPER>/Scripts/__startup.lua (with backup) so both
                          Lua and EEL2 bridges start automatically when REAPER launches
  --uninstall             Remove the managed autostart block (and use with --remove-files to delete bridges)
  --remove-files          With --uninstall, also delete the installed bridge scripts from Scripts folder
  --scripts-dir <dir>     Override REAPER Scripts directory (default: OS REAPER Scripts folder or REAPER_RESOURCE_PATH/Scripts)
  --client <name>         Also write MCP client config; repeatable or comma-separated:
                          claude-code, claude-desktop, kimi, codex, or all
  --adapter <eel2|lua>    Set STAINLESS_REAPER_MCP_BRIDGE_ADAPTER env for written client configs
  --dry-run               Print planned actions without writing files or running external commands
  --json                  Print machine-readable JSON report instead of text summary

Examples (Windows PowerShell):
  .\stainless-reaper-mcp.exe install --autostart
  .\stainless-reaper-mcp.exe install --autostart --client claude-code --client kimi --client codex
  .\stainless-reaper-mcp.exe install --uninstall

Notes:
  - Existing configs are never overwritten on error and get a one-time `.stainless-reaper-mcp.bak` backup.
  - Codex config (~/.codex/config.toml) is shared by Codex CLI, ChatGPT desktop app and IDE extension.
Server (stdio) options — also accepted by install to embed in written client config args:
  --profile <list>        Domain profile(s): all (default) or comma-separated core,midi,mix,analysis
  --surface <mode>        compact (default: core anchors + reaper_tool_search/describe/call) or typed
  --read-only             Expose and allow only read-only tools (wins over profile and meta calls)
  Env equivalents: REAPER_MCP_PROFILE, REAPER_MCP_SURFACE, REAPER_MCP_READ_ONLY.
  - Run without `install` and without flags = MCP stdio server. Clients must point `command` at this binary.
"#;

#[derive(Debug, Default, Clone)]
pub struct InstallOptions {
    pub scripts_dir: Option<PathBuf>,
    pub autostart: bool,
    pub uninstall: bool,
    pub remove_files: bool,
    pub clients: Vec<String>,
    pub adapter: Option<String>,
    pub dry_run: bool,
    pub json_output: bool,
    pub surface_args: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct InstallReport {
    pub ok: bool,
    pub dry_run: bool,
    pub scripts_dir: String,
    pub lua_bridge_path: String,
    pub eel2_bridge_path: String,
    pub autostart_configured: bool,
    pub startup_file: String,
    pub updated_client_configs: Vec<String>,
    pub skipped_clients: Vec<String>,
    pub messages: Vec<String>,
    pub mcp_entry_json: Value,
    pub snippets: Value,
}

pub fn user_home() -> Result<PathBuf> {
    let home = if cfg!(windows) {
        env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))
    } else {
        env::var_os("HOME")
    };
    home.map(PathBuf::from).context(
        "Cannot determine user home directory (set HOME/USERPROFILE or pass --scripts-dir)",
    )
}

pub fn default_reaper_scripts_dir() -> Result<PathBuf> {
    if let Some(res) = env::var_os("REAPER_RESOURCE_PATH") {
        return Ok(PathBuf::from(res).join("Scripts"));
    }
    if cfg!(target_os = "windows") {
        if let Some(appdata) = env::var_os("APPDATA") {
            return Ok(PathBuf::from(appdata).join("REAPER").join("Scripts"));
        }
        return Ok(user_home()?.join("AppData/Roaming/REAPER/Scripts"));
    }
    if cfg!(target_os = "macos") {
        return Ok(user_home()?.join("Library/Application Support/REAPER/Scripts"));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(xdg).join("REAPER/Scripts"));
    }
    Ok(user_home()?.join(".config/REAPER/Scripts"))
}

pub fn default_claude_code_config() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("CLAUDE_CONFIG_DIR") {
        return Ok(PathBuf::from(dir).join("claude.json"));
    }
    Ok(user_home()?.join(".claude.json"))
}

pub fn default_claude_desktop_config() -> Result<PathBuf> {
    if cfg!(target_os = "windows") {
        if let Some(appdata) = env::var_os("APPDATA") {
            return Ok(PathBuf::from(appdata).join("Claude/claude_desktop_config.json"));
        }
    } else if cfg!(target_os = "macos") {
        return Ok(
            user_home()?.join("Library/Application Support/Claude/claude_desktop_config.json")
        );
    } else {
        if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
            return Ok(PathBuf::from(xdg).join("Claude/claude_desktop_config.json"));
        }
        return Ok(user_home()?.join(".config/Claude/claude_desktop_config.json"));
    }
    Ok(user_home()?.join("AppData/Roaming/Claude/claude_desktop_config.json"))
}

pub fn default_kimi_mcp_json() -> Result<PathBuf> {
    if let Some(home) = env::var_os("KIMI_CODE_HOME") {
        return Ok(PathBuf::from(home).join("mcp.json"));
    }
    Ok(user_home()?.join(".kimi-code/mcp.json"))
}

pub fn default_codex_config() -> Result<PathBuf> {
    if let Some(home) = env::var_os("CODEX_HOME") {
        return Ok(PathBuf::from(home).join("config.toml"));
    }
    Ok(user_home()?.join(".codex/config.toml"))
}

fn write_text_atomic(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config");
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{file_name}.srmcp-{}-{seq}.tmp",
        std::process::id()
    ));
    if let Err(e) = fs::write(&tmp, content.as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    // std::fs::rename uses MOVEFILE_REPLACE_EXISTING on Windows: never unlink the target first.
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn backup_once(path: &Path, dry_run: bool) -> io::Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let bak = path.with_file_name(format!(
        "{}.stainless-reaper-mcp.bak",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
    ));
    if !bak.exists() && !dry_run {
        fs::copy(path, &bak)?;
    }
    Ok(Some(bak))
}

fn resolve_client_names(raw: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for item in raw {
        for part in item.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let expanded = if part == "all" {
                vec!["claude-code", "claude-desktop", "kimi", "codex"]
            } else {
                vec![part]
            };
            for name in expanded {
                match name {
                    "claude-code" | "claude-desktop" | "kimi" | "codex" => {
                        if !out.contains(&name.to_string()) {
                            out.push(name.to_string());
                        }
                    }
                    other => bail!(
                        "Unknown client '{other}'. Expected one of: claude-code, claude-desktop, kimi, codex, all"
                    ),
                }
            }
        }
    }
    Ok(out)
}

pub fn parse_install_args(args: &[String]) -> Result<InstallOptions> {
    let mut opts = InstallOptions::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--autostart" => opts.autostart = true,
            "--uninstall" | "--remove-autostart" => opts.uninstall = true,
            "--remove-files" => opts.remove_files = true,
            "--dry-run" => opts.dry_run = true,
            "--json" => opts.json_output = true,
            "--scripts-dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .context("--scripts-dir requires a directory path")?;
                if v.trim().is_empty() {
                    bail!("--scripts-dir must not be empty");
                }
                opts.scripts_dir = Some(PathBuf::from(v));
            }
            "--client" => {
                i += 1;
                let v = args
                    .get(i)
                    .context("--client requires a client name (or 'all')")?;
                if v.trim().is_empty() {
                    bail!("--client must not be empty");
                }
                opts.clients.push(v.clone());
            }
            "--adapter" => {
                i += 1;
                let v = args.get(i).context("--adapter requires 'eel2' or 'lua'")?;
                if v != "eel2" && v != "lua" {
                    bail!("--adapter must be 'eel2' or 'lua', got '{v}'");
                }
                opts.adapter = Some(v.clone());
            }
            other if other.starts_with("--scripts-dir=") => {
                let val = &other["--scripts-dir=".len()..];
                if val.trim().is_empty() {
                    bail!("--scripts-dir must not be empty");
                }
                opts.scripts_dir = Some(PathBuf::from(val));
            }
            other if other.starts_with("--client=") => {
                let val = &other["--client=".len()..];
                if val.trim().is_empty() {
                    bail!("--client must not be empty");
                }
                opts.clients.push(val.to_string());
            }
            other if other.starts_with("--adapter=") => {
                let v = &other["--adapter=".len()..];
                if v != "eel2" && v != "lua" {
                    bail!("--adapter must be 'eel2' or 'lua', got '{v}'");
                }
                opts.adapter = Some(v.to_string());
            }
            other => bail!(
                "Unknown install option '{other}' (run `stainless-reaper-mcp help` for usage)"
            ),
        }
        i += 1;
    }
    opts.clients = resolve_client_names(&opts.clients)?;
    if opts.uninstall && opts.autostart {
        bail!("--uninstall and --autostart cannot be combined");
    }
    if opts.remove_files && !opts.uninstall {
        bail!("--remove-files requires --uninstall");
    }
    Ok(opts)
}

fn normalize_forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn lua_quoted_path(path: &Path) -> Result<String> {
    lua_long_string(&normalize_forward_slashes(path))
}

fn lua_long_string(s: &str) -> Result<String> {
    if s.contains("]]") {
        bail!("Path cannot contain ']]' for Lua long string literal: {s}");
    }
    Ok(format!("[[{s}]]"))
}

fn toml_basic_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn mcp_entry_json(exe: &str, adapter: &Option<String>) -> Value {
    let mut obj = Map::new();
    obj.insert("command".into(), Value::String(exe.to_string()));
    obj.insert("args".into(), json!([]));
    if let Some(ad) = adapter {
        obj.insert(
            "env".into(),
            json!({"STAINLESS_REAPER_MCP_BRIDGE_ADAPTER": ad}),
        );
    }
    Value::Object(obj)
}

fn merge_mcp_into_json_file(path: &Path, entry: Value, dry_run: bool) -> Result<()> {
    let mut root = if path.exists() {
        let raw =
            fs::read_to_string(path).with_context(|| format!("Reading {}", path.display()))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            json!({})
        } else {
            serde_json::from_str::<Value>(&raw).with_context(|| {
                format!("Invalid JSON in {} — refusing to overwrite", path.display())
            })?
        }
    } else {
        json!({})
    };
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{} root must be a JSON object", path.display()))?;
    let servers = root_obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| json!({}));
    let servers_obj = servers
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("'mcpServers' in {} must be an object", path.display()))?;
    servers_obj.insert(SERVER_KEY.to_string(), entry);

    let rendered = serde_json::to_string_pretty(&root)? + "\n";
    if !dry_run {
        backup_once(path, false)?;
        write_text_atomic(path, &rendered)?;
    }
    Ok(())
}

fn codex_block_toml(exe: &str, adapter: &Option<String>) -> String {
    let mut lines = vec![
        CODEX_BEGIN.to_string(),
        format!("[mcp_servers.{SERVER_KEY}]"),
        format!("command = {}", toml_basic_string(exe)),
        "args = []".to_string(),
    ];
    if let Some(ad) = adapter {
        lines.push(format!("[mcp_servers.{SERVER_KEY}.env]"));
        lines.push(format!(
            "STAINLESS_REAPER_MCP_BRIDGE_ADAPTER = {}",
            toml_basic_string(ad)
        ));
    }
    lines.push(CODEX_END.to_string());
    lines.join("\n")
}

fn upsert_marked_region(existing: &str, begin: &str, end: &str, new_block: &str) -> Result<String> {
    let has_begin = existing.contains(begin);
    let has_end = existing.contains(end);
    if has_begin != has_end {
        bail!("Unmatched marker pair ({begin} / {end}) in target file — refusing to overwrite");
    }
    if has_begin {
        let b = existing.find(begin).unwrap();
        let e_rel = existing[b..]
            .find(end)
            .ok_or_else(|| anyhow::anyhow!("Missing end marker after start marker"))?;
        let e = b + e_rel + end.len();
        let mut out = String::with_capacity(existing.len() + new_block.len());
        out.push_str(&existing[..b]);
        out.push_str(new_block);
        out.push_str(&existing[e..]);
        Ok(out)
    } else if existing.trim().is_empty() {
        Ok(format!("{new_block}\n"))
    } else {
        let mut base = existing.to_string();
        if !base.ends_with('\n') {
            base.push('\n');
        }
        if !base.ends_with("\n\n") {
            base.push('\n');
        }
        base.push_str(new_block);
        base.push('\n');
        Ok(base)
    }
}

fn remove_marked_region(existing: &str, begin: &str, end: &str) -> Result<String> {
    if !existing.contains(begin) {
        return Ok(existing.to_string());
    }
    let has_end = existing.contains(end);
    if !has_end {
        bail!("Unmatched marker pair ({begin} / {end}) in target file — refusing to overwrite");
    }
    let b = existing.find(begin).unwrap();
    let e_rel = existing[b..].find(end).unwrap();
    let e = b + e_rel + end.len();
    // Absorb at most one adjacent blank line so user content stays tidy and exact.
    let before = &existing[..b];
    let after = &existing[e..];
    let (before_trimmed, after_trimmed) = if before.ends_with("\n\n") && after.starts_with('\n') {
        (&before[..before.len() - 1], &after[1..])
    } else {
        (before, after)
    };
    Ok(format!("{before_trimmed}{after_trimmed}"))
}

fn codex_block_toml_with_args(
    exe: &str,
    adapter: &Option<String>,
    surface_args: &[String],
) -> String {
    let mut block = codex_block_toml(exe, adapter);
    if !surface_args.is_empty() {
        let rendered = surface_args
            .iter()
            .map(|s| toml_basic_string(s))
            .collect::<Vec<_>>()
            .join(", ");
        block = block.replace("args = []", &format!("args = [{rendered}]"));
    }
    block
}

fn merge_codex_toml_file(
    path: &Path,
    exe: &str,
    adapter: &Option<String>,
    surface_args: &[String],
    dry_run: bool,
) -> Result<bool> {
    let existing = if path.exists() {
        fs::read_to_string(path).with_context(|| format!("Reading {}", path.display()))?
    } else {
        String::new()
    };
    let has_managed = existing.contains(CODEX_BEGIN);
    if !has_managed
        && (existing.contains(&format!("[mcp_servers.{SERVER_KEY}]"))
            || existing.contains(&format!("[mcp_servers.\"{SERVER_KEY}\"]")))
    {
        bail!(
            "{} already defines [mcp_servers.{SERVER_KEY}] outside our managed block; remove it or edit manually",
            path.display()
        );
    }
    let block = codex_block_toml_with_args(exe, adapter, surface_args);
    let updated = upsert_marked_region(&existing, CODEX_BEGIN, CODEX_END, &block)?;
    if !dry_run {
        backup_once(path, false)?;
        write_text_atomic(path, &updated)?;
    }
    Ok(true)
}

fn startup_block_for(lua_path: &Path, eel_path: &Path) -> Result<String> {
    let lua_lit = lua_long_string(&normalize_forward_slashes(lua_path))?;
    let eel_lit = lua_long_string(&normalize_forward_slashes(eel_path))?;
    Ok(format!(
        "{STARTUP_BEGIN}\ndo\n  local resource_path = reaper.GetResourcePath and reaper.GetResourcePath() or \"\"\n  local data_root = os.getenv(\"REAPER_UNIFIED_BRIDGE_DIR\") or (resource_path .. \"/Scripts/reaper_unified_bridge_data\")\n  local function hb_fresh(p)\n    local f = io.open(p, \"rb\")\n    if not f then return false end\n    local s = f:read(\"*a\") or \"\"\n    f:close()\n    local ms = tonumber(string.match(s, '\"alive_at_unix_ms\":(%d+)'))\n    if not ms then return false end\n    local age = os.time() * 1000 - ms\n    return age >= -2000 and age < 5000\n  end\n  local bridge_scripts = {{ {{ path = {lua_lit}, hb = data_root .. \"/heartbeat.json\" }}, {{ path = {eel_lit}, hb = data_root .. \"/adapters/eel2/heartbeat.json\" }} }}\n  for _, item in ipairs(bridge_scripts) do\n    if not hb_fresh(item.hb) then\n      local cmd_id = reaper.AddRemoveReaScript(true, 0, item.path, false)\n      if cmd_id and cmd_id > 0 then reaper.Main_OnCommand(cmd_id, 0) end\n    end\n  end\nend\n{STARTUP_END}"
    ))
}

fn apply_startup_file(
    scripts_dir: &Path,
    lua_path: &Path,
    eel_path: &Path,
    opts: &InstallOptions,
) -> Result<(PathBuf, Vec<String>)> {
    let startup_path = scripts_dir.join("__startup.lua");
    let mut messages = Vec::new();
    let existing = if startup_path.exists() {
        fs::read_to_string(&startup_path)
            .with_context(|| format!("Reading {}", startup_path.display()))?
    } else {
        String::new()
    };

    let updated = if opts.uninstall {
        remove_marked_region(&existing, STARTUP_BEGIN, STARTUP_END)?
    } else {
        startup_block_for(lua_path, eel_path)
            .and_then(|block| upsert_marked_region(&existing, STARTUP_BEGIN, STARTUP_END, &block))?
    };

    if updated != existing {
        if opts.dry_run {
            messages.push(format!(
                "dry-run: would update {} ({})",
                startup_path.display(),
                if opts.uninstall {
                    "remove autostart"
                } else {
                    "install autostart"
                }
            ));
        } else {
            backup_once(&startup_path, false)?;
            write_text_atomic(&startup_path, &updated)?;
            messages.push(format!(
                "Updated {} ({})",
                startup_path.display(),
                if opts.uninstall {
                    "removed autostart block"
                } else {
                    "added managed bridge autostart block"
                }
            ));
        }
    } else {
        messages.push(format!(
            "__startup.lua already in desired state ({})",
            startup_path.display()
        ));
    }
    Ok((startup_path, messages))
}

pub fn run_install(opts: &InstallOptions) -> Result<InstallReport> {
    let scripts_dir = match &opts.scripts_dir {
        Some(p) => p.clone(),
        None => default_reaper_scripts_dir()?,
    };
    let lua_dest = scripts_dir.join(LUA_BRIDGE_NAME);
    let eel_dest = scripts_dir.join(EEL2_BRIDGE_NAME);
    let mut messages = Vec::new();
    let mut updated_clients = Vec::new();
    let mut skipped_clients = Vec::new();

    if !opts.dry_run {
        fs::create_dir_all(&scripts_dir)
            .with_context(|| format!("Creating Scripts directory {}", scripts_dir.display()))?;
    }

    if opts.remove_files && !opts.uninstall {
        bail!("--remove-files requires --uninstall");
    }

    let mut startup_done = false;
    if opts.uninstall {
        // Remove autostart reference BEFORE deleting bridge scripts.
        let (_path, startup_msgs) = apply_startup_file(&scripts_dir, &lua_dest, &eel_dest, opts)?;
        messages.extend(startup_msgs);
        startup_done = true;
        if opts.remove_files {
            for f in [&lua_dest, &eel_dest] {
                if f.exists() {
                    if opts.dry_run {
                        messages.push(format!("dry-run: would remove {}", f.display()));
                    } else {
                        fs::remove_file(f).with_context(|| format!("Removing {}", f.display()))?;
                        messages.push(format!("Removed {}", f.display()));
                    }
                }
            }
        } else {
            messages.push(
                "Uninstall removes only autostart (bridge files left in place; pass --remove-files to also delete them)"
                    .to_string(),
            );
        }
    } else {
        for (content, dest) in [
            (crate::bridge_identity::stamped_lua_bridge(), &lua_dest),
            (crate::bridge_identity::stamped_eel2_bridge(), &eel_dest),
        ] {
            let identical = dest.exists()
                && fs::read(dest)
                    .map(|b| b == content.as_bytes())
                    .unwrap_or(false);
            if !identical {
                if opts.dry_run {
                    messages.push(format!("dry-run: would write bridge {}", dest.display()));
                } else {
                    if dest.exists() {
                        backup_once(dest, false)?;
                    }
                    write_text_atomic(dest, content)?;
                    messages.push(format!("Installed bridge {}", dest.display()));
                }
            } else {
                messages.push(format!("Bridge already up to date {}", dest.display()));
            }
        }
    }

    let startup_path = scripts_dir.join("__startup.lua");
    if !startup_done && (opts.autostart || opts.uninstall) {
        let (_path, startup_msgs) = apply_startup_file(&scripts_dir, &lua_dest, &eel_dest, opts)?;
        messages.extend(startup_msgs);
    } else {
        messages.push(
            "__startup.lua untouched (pass --autostart to enable automatic bridge startup on REAPER launch)"
                .to_string(),
        );
    }

    let exe = env::current_exe()
        .map(|p| normalize_forward_slashes(&p))
        .unwrap_or_else(|_| SERVER_KEY.to_string());
    let mut entry = mcp_entry_json(&exe, &opts.adapter);
    if !opts.surface_args.is_empty()
        && let Some(obj) = entry.as_object_mut()
    {
        obj.insert("args".into(), json!(opts.surface_args));
    }

    for client in opts.clients.iter().filter(|_| !opts.uninstall) {
        match client.as_str() {
            "claude-code" => {
                let path = default_claude_code_config()?;
                merge_mcp_into_json_file(&path, entry.clone(), opts.dry_run)?;
                updated_clients.push(format!("claude-code ({})", path.display()));
            }
            "claude-desktop" => {
                let path = default_claude_desktop_config()?;
                merge_mcp_into_json_file(&path, entry.clone(), opts.dry_run)?;
                updated_clients.push(format!("claude-desktop ({})", path.display()));
            }
            "kimi" => {
                let path = default_kimi_mcp_json()?;
                merge_mcp_into_json_file(&path, entry.clone(), opts.dry_run)?;
                updated_clients.push(format!("kimi ({})", path.display()));
            }
            "codex" => {
                let path = default_codex_config()?;
                merge_codex_toml_file(
                    &path,
                    &exe,
                    &opts.adapter,
                    &opts.surface_args,
                    opts.dry_run,
                )?;
                updated_clients.push(format!("codex/chatgpt-desktop ({})", path.display()));
            }
            _ => skipped_clients.push(client.clone()),
        }
    }

    if !opts.dry_run && !opts.uninstall {
        messages.push(
            "Restart REAPER once to launch bridges from __startup.lua (or run them once from REAPER Action List now)."
                .to_string(),
        );
    }

    let claude_cmd = format!("claude mcp add --transport stdio {SERVER_KEY} -- \"{exe}\"");
    let codex_cmd = format!("codex mcp add {SERVER_KEY} -- \"{exe}\"");
    let snippets = json!({
        "claude_code_cli": claude_cmd,
        "claude_json": serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_KEY: entry.clone()}})).unwrap_or_default(),
        "kimi_mcp_json": serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_KEY: entry.clone()}})).unwrap_or_default(),
        "codex_cli": codex_cmd,
        "codex_toml": codex_block_toml_with_args(&exe, &opts.adapter, &opts.surface_args).trim_matches(&['\n'][..]).replace(CODEX_BEGIN, "").replace(CODEX_END, "").trim().to_string(),
        "claude_desktop_config": serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_KEY: entry.clone()}})).unwrap_or_default(),
    });

    Ok(InstallReport {
        ok: true,
        dry_run: opts.dry_run,
        scripts_dir: normalize_forward_slashes(&scripts_dir),
        lua_bridge_path: normalize_forward_slashes(&lua_dest),
        eel2_bridge_path: normalize_forward_slashes(&eel_dest),
        autostart_configured: !opts.uninstall && opts.autostart,
        startup_file: normalize_forward_slashes(&startup_path),
        updated_client_configs: updated_clients,
        skipped_clients,
        messages,
        mcp_entry_json: entry,
        snippets,
    })
}

pub fn format_human_summary(report: &InstallReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        if report.dry_run {
            "Stainless REAPER MCP install (dry-run, nothing written):"
        } else {
            "Stainless REAPER MCP install complete:"
        }
    ));
    for m in &report.messages {
        out.push_str(&format!("  - {m}\n"));
    }
    out.push_str(&format!("  - Lua bridge:  {}\n", report.lua_bridge_path));
    out.push_str(&format!("  - EEL2 bridge: {}\n", report.eel2_bridge_path));
    for c in &report.updated_client_configs {
        out.push_str(&format!("  - Client configured: {c}\n"));
    }
    out.push_str(
        "\nTo connect manually in any MCP client, point its stdio command at this binary:\n",
    );
    out.push_str(&format!(
        "{}\n",
        serde_json::to_string_pretty(&json!({"mcpServers": {SERVER_KEY: report.mcp_entry_json}}))
            .unwrap_or_default()
    ));
    out.push_str("\nClient shortcuts:\n");
    out.push_str(&format!(
        "  Claude Code:  {}\n",
        report.snippets["claude_code_cli"].as_str().unwrap_or("")
    ));
    out.push_str(&format!(
        "  Codex / ChatGPT desktop:  {}\n",
        report.snippets["codex_cli"].as_str().unwrap_or("")
    ));
    out.push_str("  Kimi Code:    add the mcpServers JSON block to ~/.kimi-code/mcp.json (or run install --client kimi), then check with /mcp in Kimi.\n");
    out.push_str(
        "  Verify inside your agent: call `bridge_get_status` and expect `alive: true`.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn embedded_bridges_match_repo_files() {
        assert_eq!(
            EMBEDDED_LUA_BRIDGE,
            include_str!("../bridge/stainless_reaper_mcp_bridge.lua")
        );
        assert_eq!(
            EMBEDDED_EEL2_BRIDGE,
            include_str!("../bridge/stainless_reaper_mcp_bridge.eel")
        );
    }

    #[test]
    fn install_writes_bridges_and_autostart_is_idempotent_and_preserves_user_code() {
        let tmp = tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        fs::create_dir_all(&scripts).unwrap();
        let startup = scripts.join("__startup.lua");
        fs::write(
            &startup,
            "-- user startup code\nreaper.ShowConsoleMsg('keep me')\n",
        )
        .unwrap();

        let mut opts = InstallOptions {
            scripts_dir: Some(scripts.clone()),
            autostart: true,
            ..Default::default()
        };
        let r1 = run_install(&opts).unwrap();
        assert!(r1.ok);
        assert_eq!(
            fs::read_to_string(scripts.join(LUA_BRIDGE_NAME)).unwrap(),
            crate::bridge_identity::stamped_lua_bridge()
        );
        assert!(scripts.join(EEL2_BRIDGE_NAME).exists());

        let after1 = fs::read_to_string(&startup).unwrap();
        assert!(after1.contains("reaper.ShowConsoleMsg('keep me')"));
        assert_eq!(after1.matches(STARTUP_BEGIN).count(), 1);
        assert!(
            startup
                .with_file_name("__startup.lua.stainless-reaper-mcp.bak")
                .exists()
        );

        // second run must not duplicate block or change content
        run_install(&opts).unwrap();
        let after2 = fs::read_to_string(&startup).unwrap();
        assert_eq!(
            after2, after1,
            "autostart second run must be byte-identical"
        );
        assert_eq!(after2.matches(STARTUP_BEGIN).count(), 1);

        // uninstall removes only our block
        opts.uninstall = true;
        opts.autostart = false;
        opts.remove_files = false;
        run_install(&opts).unwrap();
        let after_un = fs::read_to_string(&startup).unwrap();
        assert!(!after_un.contains(STARTUP_BEGIN));
        assert!(after_un.contains("reaper.ShowConsoleMsg('keep me')"));
        assert_eq!(
            after_un,
            "-- user startup code\nreaper.ShowConsoleMsg('keep me')\n"
        );

        // remove-files removes bridge files
        opts.remove_files = true;
        run_install(&opts).unwrap();
        assert!(!scripts.join(LUA_BRIDGE_NAME).exists());
        assert!(!scripts.join(EEL2_BRIDGE_NAME).exists());
    }

    #[test]
    fn install_without_autostart_flag_never_touches_startup_file() {
        let tmp = tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        fs::create_dir_all(&scripts).unwrap();
        let startup = scripts.join("__startup.lua");
        fs::write(
            &startup,
            "-- keep exact user bytes
",
        )
        .unwrap();
        let opts = InstallOptions {
            scripts_dir: Some(scripts.clone()),
            ..Default::default()
        };
        run_install(&opts).unwrap();
        assert_eq!(
            fs::read_to_string(&startup).unwrap(),
            "-- keep exact user bytes
"
        );

        let scripts2 = tmp.path().join("Scripts2");
        let opts2 = InstallOptions {
            scripts_dir: Some(scripts2.clone()),
            ..Default::default()
        };
        run_install(&opts2).unwrap();
        assert!(!scripts2.join("__startup.lua").exists());
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempdir().unwrap();
        let scripts = tmp.path().join("nonexistent_scripts");
        let opts = InstallOptions {
            scripts_dir: Some(scripts.clone()),
            autostart: true,
            dry_run: true,
            ..Default::default()
        };
        let r = run_install(&opts).unwrap();
        assert!(r.dry_run);
        assert!(
            !scripts.exists(),
            "dry-run must not even create Scripts folder"
        );
    }

    #[test]
    fn json_client_merge_preserves_other_servers_and_backs_up() {
        let tmp = tempdir().unwrap();
        let cfg = tmp.path().join("mcp.json");
        fs::write(
            &cfg,
            r#"{"mcpServers":{"other":{"command":"other-cmd"}},"note":"keep"}"#,
        )
        .unwrap();
        merge_mcp_into_json_file(
            &cfg,
            mcp_entry_json("C:/bin/stainless-reaper-mcp.exe", &Some("lua".into())),
            false,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["other"]["command"], "other-cmd");
        assert_eq!(v["note"], "keep");
        assert_eq!(
            v["mcpServers"][SERVER_KEY]["command"],
            "C:/bin/stainless-reaper-mcp.exe"
        );
        assert_eq!(
            v["mcpServers"][SERVER_KEY]["env"]["STAINLESS_REAPER_MCP_BRIDGE_ADAPTER"],
            "lua"
        );
        assert!(
            cfg.with_file_name("mcp.json.stainless-reaper-mcp.bak")
                .exists()
        );

        // malformed JSON must error and leave original untouched
        let bad = tmp.path().join("bad.json");
        fs::write(&bad, "{not json").unwrap();
        assert!(merge_mcp_into_json_file(&bad, mcp_entry_json("x", &None), false).is_err());
        assert_eq!(fs::read_to_string(&bad).unwrap(), "{not json");
    }

    #[test]
    fn codex_toml_block_is_valid_and_idempotent_and_escapes_backslashes() {
        let tmp = tempdir().unwrap();
        let toml_path = tmp.path().join("config.toml");
        fs::write(&toml_path, "model = \"gpt-5\"\n").unwrap();
        merge_codex_toml_file(&toml_path, "C:\\Tools\\srmcp.exe", &None, &[], false).unwrap();
        merge_codex_toml_file(&toml_path, "C:\\Tools\\srmcp.exe", &None, &[], false).unwrap();
        let content = fs::read_to_string(&toml_path).unwrap();
        assert_eq!(
            content
                .matches("[mcp_servers.stainless-reaper-mcp]")
                .count(),
            1
        );
        assert!(content.contains("command = \"C:\\\\Tools\\\\srmcp.exe\""));
        assert!(content.contains("model = \"gpt-5\""));

        // duplicate table outside managed block is refused
        fs::write(
            &toml_path,
            "[mcp_servers.stainless-reaper-mcp]\ncommand = \"old\"\n",
        )
        .unwrap();
        assert!(merge_codex_toml_file(&toml_path, "x", &None, &[], false).is_err());
        assert!(
            fs::read_to_string(&toml_path)
                .unwrap()
                .contains("command = \"old\"")
        );
    }

    #[test]
    fn parse_args_handles_flags_and_rejects_bad_input() {
        let args = vec![
            "--autostart".to_string(),
            "--client".to_string(),
            "kimi,codex".to_string(),
            "--client".to_string(),
            "claude-code".to_string(),
            "--adapter".to_string(),
            "lua".to_string(),
            "--dry-run".to_string(),
        ];
        let opts = parse_install_args(&args).unwrap();
        assert!(opts.autostart);
        assert!(opts.dry_run);
        assert_eq!(opts.clients, vec!["kimi", "codex", "claude-code"]);
        assert_eq!(opts.adapter.as_deref(), Some("lua"));

        assert!(parse_install_args(&["--client".into(), "not-a-client".into()]).is_err());
        assert!(parse_install_args(&["--uninstall".into(), "--autostart".into()]).is_err());
        assert!(parse_install_args(&["--scripts-dir".into()]).is_err());
    }

    #[test]
    fn resolve_client_all_expands_cleanly() {
        let opts = parse_install_args(&["--client=all".to_string()]).unwrap();
        assert_eq!(opts.clients.len(), 4);
    }

    #[test]
    fn surface_args_are_written_into_client_entries_and_codex_toml() {
        let sa = vec![
            "--profile".to_string(),
            "core".to_string(),
            "--read-only".to_string(),
        ];
        let mut entry = mcp_entry_json("C:/bin/mcp.exe", &None);
        entry["args"] = json!(sa.clone());
        assert_eq!(entry["args"], json!(["--profile", "core", "--read-only"]));
        let toml = codex_block_toml_with_args("C:/bin/mcp.exe", &None, &sa);
        assert!(
            toml.contains(r#"args = ["--profile", "core", "--read-only"]"#),
            "{toml}"
        );
        let empty = codex_block_toml_with_args("C:/bin/mcp.exe", &None, &[]);
        assert!(empty.contains("args = []"));
    }
}

#[cfg(test)]
mod wave6_install_tests {
    use super::*;

    #[test]
    fn parse_rejects_remove_files_without_uninstall_and_empty_paths_clients() {
        assert!(parse_install_args(&["--remove-files".into()]).is_err());
        assert!(parse_install_args(&["--scripts-dir".into(), "".into()]).is_err());
        assert!(parse_install_args(&["--scripts-dir=".into()]).is_err());
        assert!(parse_install_args(&["--client".into(), "".into()]).is_err());
        assert!(parse_install_args(&["--client=".into()]).is_err());
        assert!(parse_install_args(&["--uninstall".into(), "--remove-files".into()]).is_ok());
    }

    #[test]
    fn uninstall_skips_client_config_writes_and_removes_files_after_autostart() {
        let tmp = tempfile::tempdir().unwrap();
        let scripts = tmp.path().join("Scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::write(scripts.join(LUA_BRIDGE_NAME), b"-- lua").unwrap();
        fs::write(scripts.join(EEL2_BRIDGE_NAME), b"// eel").unwrap();

        let opts = InstallOptions {
            scripts_dir: Some(scripts.clone()),
            autostart: false,
            uninstall: true,
            remove_files: true,
            clients: vec!["claude-code".into(), "kimi".into()],
            adapter: None,
            dry_run: false,
            json_output: false,
            surface_args: vec![],
        };
        let report = run_install(&opts).unwrap();
        assert!(report.ok);
        assert!(
            report.updated_client_configs.is_empty(),
            "uninstall must not upsert MCP client configs"
        );
        assert!(!scripts.join(LUA_BRIDGE_NAME).exists());
        assert!(!scripts.join(EEL2_BRIDGE_NAME).exists());
        assert!(
            !report
                .messages
                .iter()
                .any(|m| m.contains("Restart REAPER once"))
        );
    }
}
