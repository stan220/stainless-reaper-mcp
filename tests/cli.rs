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
