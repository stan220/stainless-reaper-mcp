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
    args.push(OsString::from("-newinst"));
    args.push(OsString::from("-renderproject"));
    args.push(rpp_path.as_os_str().to_owned());
    args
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
