//! Out-of-process CLI rendering supervision (`reaper -renderproject`) with disk job controller, timeout and cancel.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

#[derive(Debug)]
pub struct CliSupervisorConfig {
    pub job_id: String,
    pub job_path: PathBuf,
    pub cancel_marker_path: PathBuf,
    pub temp_dir: PathBuf,
    pub stderr_log_path: PathBuf,
    pub kind: String,
    pub targets: Vec<String>,
    /// Prebuilt result base map (`files` / `stems` / `start_time` / `end_time` / etc.).
    pub result_base: Value,
    pub manifest_folder: Option<PathBuf>,
    pub manifest_entries: Vec<Value>,
    pub audio_seconds: f64,
    pub timeout: Duration,
    /// `(original_target_path, backup_path_in_temp)` pairs moved before child launch; restored on failure/cancel/timeout.
    pub backup_pairs: Vec<(PathBuf, PathBuf)>,
    pub analysis_request: Option<Value>,
}

fn reaper_exe_from_exe_path_or_dir(raw: &Path) -> Option<PathBuf> {
    if raw.is_file() {
        return Some(raw.to_path_buf());
    }
    let bin_name = if cfg!(target_os = "windows") {
        "reaper.exe"
    } else if cfg!(target_os = "macos") {
        "REAPER"
    } else {
        "reaper"
    };
    for rel in [
        bin_name,
        "reaper.exe",
        "reaper",
        "REAPER",
        "Contents/MacOS/REAPER",
    ] {
        let cand = raw.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub fn resolve_reaper_cli_executable(exe_from_bridge: Option<&Path>) -> Option<PathBuf> {
    if let Some(env_exe) = std::env::var_os("STAINLESS_REAPER_MCP_REAPER_EXE")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(env_exe);
    }
    if let Some(found) = exe_from_bridge
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(reaper_exe_from_exe_path_or_dir)
    {
        return Some(found);
    }
    crate::setup::find_reaper_executable(None)
}

pub fn build_reaper_cli_args(cfg_file: Option<&Path>, rpp_path: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    if let Some(cfg) = cfg_file {
        args.push(OsString::from("-cfgfile"));
        args.push(cfg.as_os_str().to_owned());
    }
    args.push(OsString::from("-nosplash"));
    args.push(OsString::from("-ignoreerrors"));
    args.push(OsString::from("-newinst"));
    args.push(OsString::from("-renderproject"));
    args.push(rpp_path.as_os_str().to_owned());
    args
}


fn split_ini_kv(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('[') || t.starts_with(';') || t.starts_with('#') {
        return None;
    }
    t.split_once('=').map(|(k, v)| (k.trim(), v))
}

fn forced_ini_entries(os: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let mut out: Vec<(&'static str, &'static str, &'static str)> = vec![
        ("reaper", "audiocfgopen", "0"),
        ("reaper", "autosaveint", "0"),
        ("reaper", "autosavemode", "0"),
        ("reaper", "loadlastproj", "0"),
        ("reaper", "projecttabs", "0"),
        ("reaper", "lastproject", ""),
        ("reaper", "verchk", "0"),
        ("reaper", "vst_scan", "2"),
    ];
    match os {
        "windows" => {
            // REAPER 7.86 Windows Audio_Init mode switch maps [audioconfig] mode=4 to Dummy Audio.
            out.push(("audioconfig", "mode", "4"));
        }
        "linux" => {
            out.push(("audioconfig", "audiodev", "dummy"));
            out.push(("audioconfig", "mode", "0"));
            out.push(("reaper", "linux_audio_mode", "2"));
        }
        _ => {}
    }
    out
}

fn is_projecttab_index_key(kl: &str) -> bool {
    kl.strip_prefix("projecttab")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

pub fn sanitize_ini_text_for_cli(source: &str, os: &str) -> String {
    let forced = forced_ini_entries(os);
    let sections_order: Vec<&str> = vec!["audioconfig", "reaper"];
    let mut out: Vec<String> = Vec::new();
    let mut cur_sec = String::new();
    let mut written_here: Vec<String> = Vec::new();
    let mut seen_sections: Vec<String> = Vec::new();

    let flush_missing = |out: &mut Vec<String>, sec: &str, written: &[String]| {
        if sec.is_empty() {
            return;
        }
        for (ssec, key, val) in &forced {
            if *ssec == sec && !written.iter().any(|w| w == key) {
                out.push(format!("{key}={val}"));
            }
        }
    };

    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush_missing(&mut out, &cur_sec, &written_here);
            written_here.clear();
            cur_sec = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            if !seen_sections.iter().any(|s| s == &cur_sec) {
                seen_sections.push(cur_sec.clone());
            }
            out.push(raw_line.to_string());
            continue;
        }
        if let Some((k, _)) = split_ini_kv(raw_line) {
            let kl = k.to_ascii_lowercase();
            if cur_sec == "reaper" && is_projecttab_index_key(&kl) {
                continue;
            }
            let forced_match = forced
                .iter()
                .find(|(ssec, fk, _)| *ssec == cur_sec && *fk == kl.as_str());
            if let Some((_, fk, fv)) = forced_match {
                if !written_here.iter().any(|w| w == fk) {
                    out.push(format!("{fk}={fv}"));
                    written_here.push((*fk).to_string());
                }
                continue;
            }
        }
        out.push(raw_line.to_string());
    }
    flush_missing(&mut out, &cur_sec, &written_here);

    for sec in sections_order {
        if !seen_sections.iter().any(|s| s == sec) {
            let entries: Vec<_> = forced.iter().filter(|(ssec, _, _)| *ssec == sec).collect();
            if !entries.is_empty() {
                out.push(format!("[{sec}]"));
                for (_, key, val) in entries {
                    out.push(format!("{key}={val}"));
                }
            }
        }
    }
    if out.is_empty() {
        return String::new();
    }
    format!("{}\n", out.join("\n"))
}

pub fn sanitize_midihw_ini_for_cli(source: &str) -> String {
    let mut out = Vec::new();
    for line in source.lines() {
        if let Some((k, _)) = split_ini_kv(line) {
            let kl = k.to_ascii_lowercase();
            let is_dev_flag = kl
                .strip_prefix("it")
                .or_else(|| kl.strip_prefix("ot"))
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
            if is_dev_flag {
                out.push(format!("{k}=0"));
                continue;
            }
        }
        out.push(line.to_string());
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n"))
    }
}

fn copy_dir_no_symlinks(
    src: &Path,
    dst: &Path,
    budget_files: &mut usize,
    budget_bytes: &mut u64,
) -> io::Result<()> {
    if *budget_files == 0 || *budget_bytes == 0 {
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)?.filter_map(|e| e.ok()) {
        if *budget_files == 0 || *budget_bytes == 0 {
            break;
        }
        let ft = match entry.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_no_symlinks(&from, &to, budget_files, budget_bytes)?;
        } else if ft.is_file() {
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if sz > *budget_bytes {
                continue;
            }
            if fs::copy(&from, &to).is_ok() {
                *budget_files -= 1;
                *budget_bytes = budget_bytes.saturating_sub(sz);
            }
        }
    }
    Ok(())
}

pub async fn prepare_isolated_child_config(
    cli_temp_dir: &Path,
    live_cfg_file: Option<&str>,
    live_resource_path: Option<&str>,
    os: &str,
) -> io::Result<PathBuf> {
    tokio::fs::create_dir_all(cli_temp_dir).await?;
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(rp) = live_resource_path.map(str::trim).filter(|s| !s.is_empty()) {
        search_dirs.push(PathBuf::from(rp));
    }
    if let Some(cf) = live_cfg_file.map(str::trim).filter(|s| !s.is_empty())
        && let Some(parent) = Path::new(cf).parent()
        && !search_dirs.iter().any(|d| d == parent)
    {
        search_dirs.push(parent.to_path_buf());
    }

    let mut ini_src = String::new();
    if let Some(cf) = live_cfg_file.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(cf);
        if tokio::fs::metadata(&p).await.map(|m| m.len() > 0).unwrap_or(false) {
            ini_src = tokio::fs::read_to_string(&p).await.unwrap_or_default();
        }
    }
    if ini_src.is_empty() {
        for d in &search_dirs {
            let cand = d.join("reaper.ini");
            let meta_ok = tokio::fs::metadata(&cand).await.map(|m| m.len() > 0).unwrap_or(false);
            if meta_ok
                && let Ok(t) = tokio::fs::read_to_string(&cand).await
                && !t.trim().is_empty()
            {
                ini_src = t;
                break;
            }
        }
    }

    let child_ini = cli_temp_dir.join("reaper.ini");
    tokio::fs::write(&child_ini, sanitize_ini_text_for_cli(&ini_src, os)).await?;
    tokio::fs::write(
        cli_temp_dir.join(".stainless_disable_bridge"),
        b"render_via_cli isolated child resource directory: bridges disabled\n",
    )
    .await?;

    let skip_names = [
        "reaper.ini",
        "reaper-wndpos.ini",
        "reaper-mouse.ini",
        "reaper-reginfo.ini",
        "reaper-reginfo2.ini",
    ];
    let mut copied_caches: Vec<String> = Vec::new();
    for d in &search_dirs {
        let mut rd = match tokio::fs::read_dir(d).await {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        while let Ok(Some(ent)) = rd.next_entry().await {
            let fname = ent.file_name().to_string_lossy().into_owned();
            let lower = fname.to_ascii_lowercase();
            if !lower.starts_with("reaper-") || !lower.ends_with(".ini") {
                continue;
            }
            let ft = match ent.file_type().await {
                Ok(t) => t,
                Err(_) => continue,
            };
            if !ft.is_file() || copied_caches.contains(&fname) {
                continue;
            }
            let dst = cli_temp_dir.join(&fname);
            if lower.starts_with("reaper-midihw") {
                if let Ok(raw) = tokio::fs::read_to_string(ent.path()).await {
                    let clean = sanitize_midihw_ini_for_cli(&raw);
                    if tokio::fs::write(&dst, clean).await.is_ok() {
                        copied_caches.push(fname);
                    }
                }
            } else if !skip_names.contains(&lower.as_str())
                && tokio::fs::copy(ent.path(), &dst).await.is_ok()
            {
                copied_caches.push(fname);
            }
        }
    }

    for d in &search_dirs {
        let src_fx = d.join("Effects");
        if tokio::fs::metadata(&src_fx).await.map(|m| m.is_dir()).unwrap_or(false) {
            let dst_fx = cli_temp_dir.join("Effects");
            let _ = tokio::task::spawn_blocking(move || {
                let mut files = 10_000usize;
                let mut bytes = 128u64 * 1024 * 1024;
                copy_dir_no_symlinks(&src_fx, &dst_fx, &mut files, &mut bytes)
            })
            .await;
            break;
        }
    }

    Ok(child_ini)
}

pub fn write_job_json_atomic(path: &Path, v: &Value) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default(),
        std::process::id()
    ));
    fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(path);
        if let Err(e2) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(if e2.kind() == io::ErrorKind::Other {
                e
            } else {
                e2
            });
        }
    }
    Ok(())
}

pub fn read_tail_lossy(path: &Path, max_bytes: usize) -> String {
    let Ok(raw) = fs::read(path) else {
        return String::new();
    };
    let start = raw.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&raw[start..]).into_owned()
}

pub fn move_file_replace(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            if dst.exists() {
                let _ = fs::remove_file(dst);
            }
            fs::copy(src, dst).map(|_| ())?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

pub fn restore_backups(cfg: &CliSupervisorConfig) {
    restore_backup_pairs(&cfg.backup_pairs);
}

pub fn restore_backup_pairs(pairs: &[(PathBuf, PathBuf)]) {
    for (orig, backup) in pairs {
        if backup.exists() {
            if orig.exists() {
                let _ = fs::remove_file(orig);
            }
            if let Err(e) = move_file_replace(backup, orig) {
                tracing::warn!(original = %orig.display(), %e, "Failed to restore pre-render backup file");
            }
        }
    }
}

pub fn is_valid_job_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn kill_pid_now(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000);
        let _ = cmd.status();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new("kill");
        cmd.args(["-9", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = cmd.status();
    }
}

pub fn prepare_existing_target_backups(
    targets: &[String],
    overwrite: bool,
    temp_dir: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    if !overwrite {
        let existing: Vec<String> = targets
            .iter()
            .filter(|t| Path::new(t.as_str()).exists())
            .cloned()
            .collect();
        if !existing.is_empty() {
            return Err(format!(
                "Render target already exists: {} (pass overwrite=true to replace it)",
                existing.join(", ")
            ));
        }
    }
    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (i, t) in targets.iter().enumerate() {
        let tp = PathBuf::from(t);
        if let Some(parent) = tp.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            restore_backup_pairs(&pairs);
            return Err(format!(
                "Cannot create output directory {}: {e}",
                parent.display()
            ));
        }
        if tp.exists() {
            let backup_dir = temp_dir.join("backups");
            if let Err(e) = fs::create_dir_all(&backup_dir) {
                restore_backup_pairs(&pairs);
                return Err(format!(
                    "Cannot create backup directory {}: {e}",
                    backup_dir.display()
                ));
            }
            let fname = tp
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "out".into());
            let bp = backup_dir.join(format!("{i}_{fname}"));
            if let Err(e) = move_file_replace(&tp, &bp) {
                restore_backup_pairs(&pairs);
                return Err(format!(
                    "Cannot move existing target {} to backup: {e}",
                    tp.display()
                ));
            }
            pairs.push((tp, bp));
        }
    }
    Ok(pairs)
}

pub fn terminate_child_tree(child: &mut Child) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let pid_s = child.id().to_string();
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid_s, "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000);
        let _ = cmd.status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

enum FinishMode {
    Cancelled,
    Timeout,
    Exited(std::process::ExitStatus),
    Failed(String),
}

fn merge_job(base: &Value, extra: Value) -> Value {
    let mut m = base.as_object().cloned().unwrap_or_default();
    if let Some(em) = extra.as_object() {
        for (k, v) in em {
            m.insert(k.clone(), v.clone());
        }
    }
    Value::Object(m)
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn target_present_nonempty(path_str: &str) -> bool {
    fs::metadata(path_str)
        .map(|m| m.is_file() && m.len() >= 44)
        .unwrap_or(false)
}

pub fn run_cli_supervisor(mut child: Child, cfg: CliSupervisorConfig) {
    let child_pid = child.id();
    let started = Instant::now();
    let start_wall_ms = unix_now_ms();
    let job_file_str = cfg.job_path.to_string_lossy().into_owned();
    let mut base_job = json!({
        "job_id": cfg.job_id,
        "kind": cfg.kind,
        "action": cfg.kind,
        "child_pid": child_pid,
        "via_cli": true,
        "render_via_cli": true,
        "total": 1,
        "source": "job_json_on_disk",
        "job_file": job_file_str,
        "started_at": start_wall_ms as f64 / 1000.0,
        "started_unix_ms": start_wall_ms,
        "timeout_seconds": cfg.timeout.as_secs_f64(),
    });
    if let Some(ar) = &cfg.analysis_request {
        base_job["analysis_request"] = ar.clone();
    }
    if let Some(p) = cfg.cancel_marker_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = write_job_json_atomic(
        &cfg.job_path,
        &merge_job(
            &base_job,
            json!({"state": "rendering", "completed": 0, "verified": false, "progress_note": "CLI child render running out-of-process"}),
        ),
    );

    let mode = loop {
        if cfg.cancel_marker_path.exists() {
            break FinishMode::Cancelled;
        }
        if started.elapsed() >= cfg.timeout {
            break FinishMode::Timeout;
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                if cfg.cancel_marker_path.exists() {
                    break FinishMode::Cancelled;
                }
                break FinishMode::Exited(st);
            }
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(e) => break FinishMode::Failed(format!("child wait error: {e}")),
        }
    };

    let wall_s = round4(started.elapsed().as_secs_f64());
    let stderr_tail = read_tail_lossy(&cfg.stderr_log_path, 2048);
    let audio_s = if cfg.audio_seconds.is_finite() && cfg.audio_seconds > 0.0 {
        cfg.audio_seconds
    } else {
        let s = cfg
            .result_base
            .get("start_time")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let e = cfg
            .result_base
            .get("end_time")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        (e - s).max(0.0)
    };

    let is_success = match &mode {
        FinishMode::Exited(st) => {
            st.success() && cfg.targets.iter().all(|t| target_present_nonempty(t))
        }
        _ => false,
    };

    if is_success {
        let speed_ratio = if wall_s > 0.0 {
            round4(audio_s / wall_s)
        } else {
            0.0
        };
        let mut result_map = cfg.result_base.as_object().cloned().unwrap_or_default();
        result_map.insert("rendered".into(), json!(true));
        result_map.insert("render_wall_seconds".into(), json!(wall_s));
        result_map.insert("audio_seconds".into(), json!(round4(audio_s)));
        result_map.insert("render_speed_ratio".into(), json!(speed_ratio));
        result_map.insert("render_via_cli".into(), json!(true));

        if let Some(folder) = &cfg.manifest_folder {
            let _ = fs::create_dir_all(folder);
            let manifest_path = folder.join(crate::stem_mix::STEM_MANIFEST_FILE);
            let manifest = json!({
                "version": 1,
                "kind": crate::stem_mix::STEM_MANIFEST_KIND,
                "created_unix_ms": unix_now_ms(),
                "folder": folder.to_string_lossy(),
                "start_time": result_map.get("start_time").cloned().unwrap_or(json!(0.0)),
                "end_time": result_map.get("end_time").cloned().unwrap_or(Value::Null),
                "source": "render_via_cli",
                "stems": cfg.manifest_entries,
                "boundary_note": crate::stem_mix::BOUNDARY_NOTE,
            });
            if write_job_json_atomic(&manifest_path, &manifest).is_ok() {
                result_map.insert("manifest_path".into(), json!(manifest_path.to_string_lossy()));
            }
        }
        let result = Value::Object(result_map);

        let _ = fs::remove_dir_all(&cfg.temp_dir);
        let _ = fs::remove_file(&cfg.cancel_marker_path);
        let exit_code = match &mode {
            FinishMode::Exited(st) => st.code(),
            _ => None,
        };
        let final_job = merge_job(
            &base_job,
            json!({
                "state": "finished", "completed": 1, "verified": true,
                "finished_unix_ms": unix_now_ms(), "finished_at": unix_now_ms() as f64 / 1000.0,
                "render_wall_seconds": wall_s, "audio_seconds": round4(audio_s),
                "result": result, "exit_code": exit_code,
            }),
        );
        let _ = write_job_json_atomic(&cfg.job_path, &final_job);
        return;
    }

    terminate_child_tree(&mut child);
    restore_backups(&cfg);
    let _ = fs::remove_dir_all(&cfg.temp_dir);
    let _ = fs::remove_file(&cfg.cancel_marker_path);

    let mut extra = json!({
        "state": "failed", "completed": 1, "verified": false,
        "finished_unix_ms": unix_now_ms(), "render_wall_seconds": wall_s,
        "stderr_tail": stderr_tail,
        "hint": "CLI render did not complete. Live REAPER main thread was not blocked. Retry without render_via_cli (normal bridge render) or fix cause before retrying — never blind-loop identical renders.",
    });
    match &mode {
        FinishMode::Cancelled => {
            extra["cancelled"] = json!(true);
            extra["error"] =
                json!("CLI render cancelled by track_job_cancel (child process terminated)");
        }
        FinishMode::Timeout => {
            extra["timeout"] = json!(true);
            extra["error"] = json!(format!(
                "CLI render timed out after {:.1}s and child process was terminated",
                cfg.timeout.as_secs_f64()
            ));
        }
        FinishMode::Exited(st) => {
            let exit_code = st.code();
            extra["exit_code"] = exit_code.map(|c| json!(c)).unwrap_or(Value::Null);
            let missing: Vec<&String> = cfg
                .targets
                .iter()
                .filter(|t| !target_present_nonempty(t))
                .collect();
            if let Some(code) = exit_code
                && code != 0
            {
                extra["error"] = json!(format!(
                    "reaper -renderproject child exited with non-zero exit code {code}"
                ));
            } else {
                extra["error"] = json!(format!(
                    "reaper -renderproject exited with status {exit_code:?} and expected output files are missing or empty: {missing:?}"
                ));
            }
            extra["fallback_suggested"] = json!(true);
        }
        FinishMode::Failed(msg) => {
            extra["error"] = json!(msg);
        }
    }
    let _ = write_job_json_atomic(&cfg.job_path, &merge_job(&base_job, extra));
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn resolves_reaper_binary_from_get_exe_path_dir_or_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(reaper_exe_from_exe_path_or_dir(dir.path()).is_none());
        let bin_name = if cfg!(target_os = "windows") {
            "reaper.exe"
        } else {
            "reaper"
        };
        let bin_path = dir.path().join(bin_name);
        fs::write(&bin_path, b"stub").unwrap();
        assert_eq!(
            reaper_exe_from_exe_path_or_dir(dir.path()),
            Some(bin_path.clone())
        );
        assert_eq!(reaper_exe_from_exe_path_or_dir(&bin_path), Some(bin_path));
    }

    #[test]
    fn cli_fake_child_entrypoint() {
        let Ok(mode) = std::env::var("SRM_FAKE_CLI_MODE") else {
            return;
        };
        let out = std::env::var("SRM_FAKE_OUT").unwrap_or_default();
        match mode.as_str() {
            "success" => {
                std::thread::sleep(Duration::from_millis(120));
                std::fs::write(&out, vec![b'R'; 128]).unwrap();
                std::process::exit(0);
            }
            "fail" => {
                eprintln!("fake plugin render crash: VST timeout");
                std::process::exit(7);
            }
            "hang" => {
                std::thread::sleep(Duration::from_secs(30));
            }
            _ => std::process::exit(2),
        }
    }

    fn spawn_fake(mode: &str, out_file: &Path, err_log: &Path) -> Child {
        let err_f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(err_log)
            .unwrap();
        let out_log = fs::File::create(out_file.with_extension("stdout.log")).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "cli_fake_child_entrypoint",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("SRM_FAKE_CLI_MODE", mode)
        .env("SRM_FAKE_OUT", out_file.as_os_str())
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_log))
        .stderr(Stdio::from(err_f));
        cmd.spawn().expect("spawn fake child")
    }

    fn make_cfg(root: &Path, target: &Path, timeout: Duration) -> CliSupervisorConfig {
        let temp_dir = root.join("cli_work");
        fs::create_dir_all(&temp_dir).unwrap();
        let stderr_log = temp_dir.join("stderr.log");
        CliSupervisorConfig {
            job_id: "jobtest123".into(),
            job_path: root.join("jobs/jobtest123.json"),
            cancel_marker_path: root.join("jobs/jobtest123.cancel"),
            temp_dir,
            stderr_log_path: stderr_log,
            kind: "render.project".into(),
            targets: vec![target.to_string_lossy().into_owned()],
            result_base: json!({
                "files": [{"file": target.to_string_lossy()}],
                "output": target.to_string_lossy(),
                "start_time": 0.0, "end_time": 2.0, "render_via_cli": true,
            }),
            manifest_folder: None,
            manifest_entries: Vec::new(),
            audio_seconds: 2.0,
            timeout,
            backup_pairs: Vec::new(),
            analysis_request: None,
        }
    }

    #[test]
    fn cli_args_builder_uses_newinst_cfgfile_and_renderproject() {
        let args = build_reaper_cli_args(
            Some(Path::new("/cfg/reaper.ini")),
            Path::new("/tmp/snap.rpp"),
        );
        let strs: Vec<String> = args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(strs.iter().any(|s| s == "-nosplash"), "{strs:?}");
        assert!(strs.iter().any(|s| s == "-ignoreerrors"), "{strs:?}");
        assert!(
            strs.iter().any(|s| s == "-newinst"),
            "must force -newinst so render never delegates into live GUI process: {strs:?}"
        );
        assert!(strs.iter().any(|s| s == "-renderproject"), "{strs:?}");
        assert!(strs.iter().any(|s| s == "/tmp/snap.rpp"), "{strs:?}");
        let cfg_pos = strs.iter().position(|s| s == "-cfgfile").unwrap();
        let rp_pos = strs.iter().position(|s| s == "-renderproject").unwrap();
        assert!(cfg_pos < rp_pos, "-cfgfile before -renderproject: {strs:?}");
        assert_eq!(strs[cfg_pos + 1], "/cfg/reaper.ini");
    }

    #[test]
    fn supervisor_success_writes_finished_job_and_cleans_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("out_mix.wav");
        fs::write(&target, b"OLD-FILE-CONTENT").unwrap();
        let mut cfg = make_cfg(tmp.path(), &target, Duration::from_secs(10));
        let backup = cfg.temp_dir.join("backups/0_old.wav");
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::rename(&target, &backup).unwrap();
        cfg.backup_pairs.push((target.clone(), backup.clone()));
        let err_log = cfg.stderr_log_path.clone();
        let child = spawn_fake("success", &target, &err_log);

        let t0 = Instant::now();
        run_cli_supervisor(child, cfg);
        assert!(t0.elapsed() < Duration::from_secs(6));

        let job: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("jobs/jobtest123.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(job["state"], json!("finished"), "{job}");
        assert_eq!(job["verified"], json!(true), "{job}");
        assert_eq!(
            job["result"]["files"][0]["file"],
            json!(target.to_string_lossy())
        );
        assert!(
            job["result"]["render_wall_seconds"].as_f64().is_some(),
            "{job}"
        );
        assert_eq!(
            fs::read(&target).unwrap().len(),
            128,
            "new output replaced old target"
        );
        assert!(
            !tmp.path().join("cli_work").exists(),
            "temp dir cleaned after success"
        );
    }

    #[test]
    fn supervisor_stems_success_writes_manifest_file_and_path() {
        let tmp = tempfile::tempdir().unwrap();
        let stems_dir = tmp.path().join("stems");
        let target = stems_dir.join("StemA.wav");
        fs::create_dir_all(&stems_dir).unwrap();
        let mut cfg = make_cfg(tmp.path(), &target, Duration::from_secs(10));
        cfg.kind = "render.stems".into();
        cfg.manifest_folder = Some(stems_dir.clone());
        cfg.manifest_entries = vec![json!({
            "track_index": 2, "track_name": "StemA", "file": target.to_string_lossy(),
            "volume_db": -3.0, "pan": 0.0, "track_guid": "{GUID}",
        })];
        let err_log = cfg.stderr_log_path.clone();
        let child = spawn_fake("success", &target, &err_log);

        run_cli_supervisor(child, cfg);

        let manifest_p = stems_dir.join(crate::stem_mix::STEM_MANIFEST_FILE);
        assert!(manifest_p.is_file(), "stem_manifest.json must be written");
        let m: Value = serde_json::from_str(&fs::read_to_string(&manifest_p).unwrap()).unwrap();
        assert_eq!(m["kind"], json!(crate::stem_mix::STEM_MANIFEST_KIND));
        assert_eq!(m["stems"][0]["volume_db"], json!(-3.0));
        let job: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("jobs/jobtest123.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(job["state"], json!("finished"), "{job}");
        assert_eq!(
            job["result"]["manifest_path"].as_str(),
            Some(manifest_p.to_string_lossy().as_ref()),
            "{job}"
        );
    }

    #[test]
    fn supervisor_failure_restores_backups_and_records_exit_and_stderr() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("out_mix.wav");
        fs::write(&target, b"OLD-FILE-CONTENT-KEEP-ME").unwrap();
        let mut cfg = make_cfg(tmp.path(), &target, Duration::from_secs(10));
        let backup = cfg.temp_dir.join("backups/0_old.wav");
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::rename(&target, &backup).unwrap();
        cfg.backup_pairs.push((target.clone(), backup.clone()));
        let err_log = cfg.stderr_log_path.clone();
        let child = spawn_fake("fail", &target, &err_log);

        run_cli_supervisor(child, cfg);
        let job: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("jobs/jobtest123.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(job["state"], json!("failed"), "{job}");
        assert_eq!(job["verified"], json!(false), "{job}");
        assert_eq!(job["exit_code"], json!(7), "{job}");
        assert!(
            job["stderr_tail"]
                .as_str()
                .unwrap_or("")
                .contains("fake plugin render crash"),
            "{job}"
        );
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "OLD-FILE-CONTENT-KEEP-ME",
            "original target restored from backup"
        );
        assert!(
            !tmp.path().join("cli_work").exists(),
            "temp dir cleaned after failure"
        );
    }

    #[test]
    fn supervisor_timeout_kills_hung_child_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("out_mix.wav");
        let cfg = make_cfg(tmp.path(), &target, Duration::from_millis(600));
        let err_log = cfg.stderr_log_path.clone();
        let child = spawn_fake("hang", &target, &err_log);

        let t0 = Instant::now();
        run_cli_supervisor(child, cfg);
        assert!(
            t0.elapsed() < Duration::from_secs(8),
            "hung child must be killed near timeout: {:?}",
            t0.elapsed()
        );
        let job: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("jobs/jobtest123.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(job["state"], json!("failed"), "{job}");
        assert_eq!(job["timeout"], json!(true), "{job}");
        assert!(!tmp.path().join("cli_work").exists());
    }

    #[test]
    fn supervisor_cancel_marker_kills_child_and_marks_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("out_mix.wav");
        let cfg = make_cfg(tmp.path(), &target, Duration::from_secs(30));
        let marker = cfg.cancel_marker_path.clone();
        let err_log = cfg.stderr_log_path.clone();
        let child = spawn_fake("hang", &target, &err_log);

        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            fs::write(&marker, b"cancel").unwrap();
        });
        let t0 = Instant::now();
        run_cli_supervisor(child, cfg);
        writer.join().unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "cancel marker must terminate child quickly: {:?}",
            t0.elapsed()
        );
        let job: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("jobs/jobtest123.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(job["state"], json!("failed"), "{job}");
        assert_eq!(job["cancelled"], json!(true), "{job}");
        assert!(
            !tmp.path().join("jobs/jobtest123.cancel").exists(),
            "cancel marker cleaned"
        );
        assert!(!tmp.path().join("cli_work").exists());
    }
}

#[cfg(test)]
mod cli_isolation_tests {
    use super::*;

    #[test]
    fn sanitize_ini_disables_audio_midi_startup_side_effects_and_keeps_plugin_paths() {
        let src = "\
[nag]\r\n\
nag=ABC123\r\n\
[reaper]\r\n\
vstpath=C:\\VST2\r\n\
vstpath64=C:\\VST64\r\n\
clap_path_win64=C:\\CLAP64\r\n\
projecttab1=C:\\Songs\\Song1.rpp\r\n\
projecttab2=C:\\Songs\\Song2.rpp\r\n\
projecttabs=3\r\n\
lastproject=C:\\Songs\\Song1.rpp\r\n\
loadlastproj=19\r\n\
autosaveint=10\r\n\
vst_scan=0\r\n\
customkeep=42\r\n\
[audioconfig]\r\n\
mode=0\r\n\
asio_driver_name=ASIO Rubix22\r\n\
asio_bsize=256\r\n\
";
        let win = sanitize_ini_text_for_cli(src, "windows");
        assert!(win.contains("vstpath64=C:\\VST64"), "{win}");
        assert!(win.contains("clap_path_win64=C:\\CLAP64"), "{win}");
        assert!(win.contains("customkeep=42"), "{win}");
        assert!(win.contains("asio_driver_name=ASIO Rubix22"), "{win}");
        assert!(win.contains("nag=ABC123"), "{win}");
        assert!(!win.contains("Song1.rpp"), "projecttab/lastproject removed from child ini: {win}");
        assert!(win.contains("projecttabs=0"), "{win}");
        assert!(win.contains("autosaveint=0") && win.contains("autosavemode=0"), "{win}");
        assert!(win.contains("loadlastproj=0") && win.contains("vst_scan=2"), "{win}");
        assert!(win.contains("audiocfgopen=0") && win.contains("verchk=0"), "{win}");
        assert!(win.contains("[audioconfig]\nmode=4\n") || win.contains("mode=4\n"), "windows Dummy mode=4: {win}");
        assert_eq!(win.lines().filter(|l| l.starts_with("mode=")).count(), 1, "duplicate mode keys not emitted: {win}");
        assert_eq!(sanitize_ini_text_for_cli(&win, "windows"), win, "idempotent");

        let lin = sanitize_ini_text_for_cli(src, "linux");
        assert!(lin.contains("audiodev=dummy") && lin.contains("mode=0") && lin.contains("linux_audio_mode=2"), "{lin}");
        assert!(lin.contains("vstpath=C:\\VST2"), "{lin}");

        let empty = sanitize_ini_text_for_cli("", "windows");
        assert!(empty.contains("[audioconfig]") && empty.contains("mode=4") && empty.contains("[reaper]"), "{empty}");
    }

    #[test]
    fn sanitize_midihw_zeroes_device_flags_and_keeps_names() {
        let src = "[mididevcache]\not0=1\non0=Rubix MIDI\nit0=3\nin0=Rubix MIDI\not12=7\non12=Launchpad\nit12=1\n";
        let clean = sanitize_midihw_ini_for_cli(src);
        assert!(clean.contains("ot0=0\n") && clean.contains("it0=0\n"), "{clean}");
        assert!(clean.contains("ot12=0\n") && clean.contains("it12=0\n"), "{clean}");
        assert!(clean.contains("on0=Rubix MIDI\n") && clean.contains("in0=Rubix MIDI\n"), "{clean}");
        assert!(clean.contains("on12=Launchpad\n"), "{clean}");
    }

    #[tokio::test]
    async fn prepare_isolated_child_config_copies_caches_fx_and_disables_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let live = tmp.path().join("live_res");
        fs::create_dir_all(live.join("Effects/custom")).unwrap();
        fs::write(live.join("Effects/custom/myfx"), b"desc: Custom JSFX\n").unwrap();
        fs::write(live.join("reaper.ini"), b"[reaper]\nvstpath64=D:\\VST3\nlastproject=D:\\live.rpp\n[audioconfig]\nmode=0\nasio_driver_name=Rubix\n").unwrap();
        fs::write(live.join("reaper-vstplugins64.ini"), b"[vstcache]\nx=1\n").unwrap();
        fs::write(live.join("reaper-clap-win64.ini"), b"[clapcache]\ny=1\n").unwrap();
        fs::write(live.join("reaper-wndpos.ini"), b"[w]\nh=1\n").unwrap();
        fs::write(live.join("reaper-midihw.ini"), b"[mididevcache]\nit0=1\not0=1\nin0=Rubix\n").unwrap();

        let job = tmp.path().join("job1");
        let p = prepare_isolated_child_config(
            &job,
            Some(&live.join("reaper.ini").to_string_lossy()),
            Some(&live.to_string_lossy()),
            "windows",
        )
        .await
        .unwrap();
        assert_eq!(p, job.join("reaper.ini"));
        let ini = fs::read_to_string(&p).unwrap();
        assert!(ini.contains("vstpath64=D:\\VST3") && ini.contains("mode=4") && !ini.contains("D:\\live.rpp"), "{ini}");
        assert_eq!(fs::read_to_string(job.join("reaper-vstplugins64.ini")).unwrap(), "[vstcache]\nx=1\n");
        assert!(job.join("reaper-clap-win64.ini").is_file(), "CLAP cache copied");
        assert!(!job.join("reaper-wndpos.ini").exists(), "window positions cache skipped");
        assert!(job.join(".stainless_disable_bridge").is_file(), "disable marker written");
        assert!(fs::read_to_string(job.join("reaper-midihw.ini")).unwrap().contains("it0=0\not0=0\n"), "MIDI hw cache sanitized");
        assert!(job.join("Effects/custom/myfx").is_file(), "custom JSFX copied into child resource dir");
    }
}
