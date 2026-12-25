use std::process::Command;

fn run_bin(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_stainless-reaper-mcp"))
        .args(args)
        .output()
        .expect("spawn server binary");
    (
        out.status.success(),
        String::from_utf8(out.stdout).expect("stdout must be UTF-8"),
        String::from_utf8(out.stderr).expect("stderr must be UTF-8"),
    )
}

#[test]
fn version_flags_print_package_version_and_exit_zero() {
    for flag in ["--version", "-V"] {
        let (ok, stdout, stderr) = run_bin(&[flag]);
        assert!(ok, "{flag} failed: {stderr}");
        assert_eq!(
            stdout.trim(),
            format!("stainless-reaper-mcp {}", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn install_and_setup_help_exit_zero_and_list_options() {
    for args in [
        &["install", "--help"][..],
        &["install", "-h"][..],
        &["setup", "--help"][..],
        &["setup", "-h"][..],
        &["help"][..],
    ] {
        let (ok, stdout, stderr) = run_bin(args);
        assert!(ok, "{args:?} failed: {stderr}");
        assert!(!stdout.is_empty(), "{args:?} produced empty help");
        if args[0] == "install" {
            assert!(
                stdout.contains("--client"),
                "install help missing --client: {stdout}"
            );
            assert!(
                stdout.contains("--adapter"),
                "install help missing --adapter"
            );
        } else if args[0] == "setup" {
            assert!(
                stdout.contains("--no-launch"),
                "setup help missing --no-launch: {stdout}"
            );
            assert!(stdout.contains("--dry-run"), "setup help missing --dry-run");
            assert!(
                stdout.contains("--scripts-dir"),
                "setup help missing --scripts-dir"
            );
        }
    }
}

#[test]
fn version_flag_works_after_surface_flags() {
    let (ok, stdout, _) = run_bin(&["--profile", "core", "--version"]);
    assert!(ok);
    assert!(stdout.trim().ends_with(env!("CARGO_PKG_VERSION")));
}

#[test]
fn help_and_version_ignore_broken_surface_env_vars() {
    for (k, v) in [
        ("REAPER_MCP_PROFILE", "bogus"),
        ("REAPER_MCP_PROFILE", ""),
        ("REAPER_MCP_SURFACE", "huge"),
        ("REAPER_MCP_READ_ONLY", "maybe"),
    ] {
        for args in [
            &["--version"][..],
            &["-V"][..],
            &["help"][..],
            &["install", "--help"][..],
            &["setup", "--help"][..],
        ] {
            let out = Command::new(env!("CARGO_BIN_EXE_stainless-reaper-mcp"))
                .args(args)
                .env(k, v)
                .output()
                .expect("spawn binary");
            assert!(
                out.status.success(),
                "{args:?} failed with {k}={v}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    let (ok, _, stderr) = run_bin(&["--version", "--profile", "bogus"]);
    assert!(
        ok,
        "--version should win over trailing bad surface flag: {stderr}"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_stainless-reaper-mcp"))
        .args(["install", "--help", "--profile", "bogus"])
        .output()
        .unwrap();
    assert!(out.status.success());
}

#[test]
fn install_persists_surface_env_and_cli_flags_into_client_args() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_string_lossy().into_owned();
    let scripts = tmp.path().join("Scripts").to_string_lossy().into_owned();

    let out = Command::new(env!("CARGO_BIN_EXE_stainless-reaper-mcp"))
        .args([
            "install",
            "--dry-run",
            "--client",
            "claude-code",
            "--scripts-dir",
            &scripts,
            "--json",
        ])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("APPDATA", &home)
        .env(
            "CLAUDE_CONFIG_DIR",
            tmp.path().join("claude").to_string_lossy().to_string(),
        )
        .env("REAPER_MCP_PROFILE", "core")
        .env("REAPER_MCP_READ_ONLY", "true")
        .output()
        .expect("install dry run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let args = v["mcp_entry_json"]["args"].as_array().unwrap();
    assert!(
        args.iter().any(|a| a == "--profile"),
        "env profile not persisted: {args:?}"
    );
    assert!(
        args.iter().any(|a| a == "--read-only"),
        "env read_only not persisted: {args:?}"
    );

    let out2 = Command::new(env!("CARGO_BIN_EXE_stainless-reaper-mcp"))
        .args([
            "install",
            "--dry-run",
            "--client",
            "claude-code",
            "--scripts-dir",
            &scripts,
            "--profile",
            "midi",
            "--json",
        ])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("APPDATA", &home)
        .env(
            "CLAUDE_CONFIG_DIR",
            tmp.path().join("claude").to_string_lossy().to_string(),
        )
        .env("REAPER_MCP_PROFILE", "core")
        .output()
        .expect("install dry run 2");
    assert!(out2.status.success());
    let v2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    let args2: Vec<&str> = v2["mcp_entry_json"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    let last_profile = args2
        .windows(2)
        .filter(|w| w[0] == "--profile")
        .map(|w| w[1])
        .next_back();
    assert_eq!(last_profile, Some("midi"), "{args2:?}");
}
