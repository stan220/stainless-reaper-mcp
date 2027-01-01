use anyhow::{Context, Result};
use rmcp::{ServiceExt, transport::stdio};
use stainless_reaper_mcp::{install, server::ReaperUnifiedServer, setup, surface::SurfaceConfig};
use tracing_subscriber::{self, EnvFilter};

async fn run_mcp_server(cfg: SurfaceConfig, startup_auto_setup_disabled: bool) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    tracing::info!(surface = %surface_summary(&cfg), "Starting stainless-reaper-mcp");
    if !startup_auto_setup_disabled && setup::auto_setup_enabled_from_env() {
        // Non-blocking: initialize/tools/list answer immediately while bridges bootstrap in background.
        tokio::task::spawn_blocking(|| {
            let opts = setup::SetupOptions {
                min_interval_seconds: 120,
                automatic: true,
                ..Default::default()
            };
            match setup::run_auto_setup(&opts) {
                Ok(report) => {
                    if report.ok {
                        tracing::info!(
                            lua_alive = report.lua_bridge_alive,
                            eel2_bridge_alive = report.eel2_bridge_alive,
                            reaper_launched = report.reaper_launched,
                            "automatic REAPER bridge setup complete"
                        );
                    } else {
                        tracing::warn!(messages = ?report.messages, "automatic REAPER setup did not confirm all bridges alive yet");
                    }
                }
                Err(error) => tracing::warn!(%error, "automatic REAPER setup failed"),
            }
        });
    }
    let service = ReaperUnifiedServer::with_surface_config(cfg)
        .serve(stdio())
        .await
        .inspect_err(|error| tracing::error!(?error, "MCP server startup failed"))?;
    service.waiting().await?;
    Ok(())
}

fn surface_summary(cfg: &SurfaceConfig) -> String {
    serde_json::to_string(&stainless_reaper_mcp::surface::config_json(cfg)).unwrap_or_default()
}

#[tokio::main]
async fn main() -> Result<()> {
    let raw_args_all: Vec<String> = std::env::args().skip(1).collect();
    let (no_startup_auto_setup, raw_args) = setup::extract_no_startup_auto_setup(&raw_args_all);
    match raw_args.first().map(String::as_str) {
        Some("--version") | Some("-V") => {
            println!("stainless-reaper-mcp {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("help") | Some("--help") | Some("-h") => {
            print!("{}", install::USAGE);
            return Ok(());
        }
        _ => {}
    }
    if let Some(sub @ ("install" | "--install" | "setup")) = raw_args.first().map(String::as_str)
        && raw_args[1..].iter().any(|a| a == "--help" || a == "-h")
    {
        if sub == "setup" {
            print!("{}", setup::SETUP_USAGE);
        } else {
            print!("{}", install::USAGE);
        }
        return Ok(());
    }
    let is_subcommand = matches!(
        raw_args.first().map(String::as_str),
        Some("install" | "--install" | "setup")
    );
    let base_cfg = match SurfaceConfig::from_env() {
        Ok(cfg) => cfg,
        Err(e) if is_subcommand => {
            eprintln!("Ignoring invalid surface environment: {e}");
            SurfaceConfig::default()
        }
        Err(e) => return Err(anyhow::anyhow!(e)),
    };
    let mut cfg = base_cfg.clone();
    let args = stainless_reaper_mcp::surface::apply_cli_args(&mut cfg, &raw_args)
        .map_err(|e| anyhow::anyhow!(e))?;
    match args.first().map(String::as_str) {
        None => run_mcp_server(cfg, no_startup_auto_setup).await,
        Some("--version") | Some("-V") => {
            println!("stainless-reaper-mcp {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("install") | Some("--install") => {
            let mut opts = install::parse_install_args(&args[1..])?;
            opts.surface_args =
                stainless_reaper_mcp::surface::cli_surface_args(&SurfaceConfig::default(), &cfg);
            let report = install::run_install(&opts)?;
            if opts.json_output {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", install::format_human_summary(&report));
            }
            Ok(())
        }
        Some("setup") => {
            let mut opts = setup::SetupOptions::default();
            let mut json_out = false;
            let mut i = 0;
            while i < args[1..].len() {
                match args[1 + i].as_str() {
                    "--no-launch" => opts.launch_reaper = false,
                    "--dry-run" => opts.dry_run = true,
                    "--json" => json_out = true,
                    "--no-autostart" => opts.ensure_autostart = false,
                    "--reload-stale-bridges" => opts.reload_stale_bridges = true,
                    "--allow-reaper-restart" => opts.allow_reaper_restart = true,
                    "--scripts-dir" => {
                        i += 1;
                        let v = args.get(1 + i).context("--scripts-dir requires a path")?;
                        opts.scripts_dir = Some(std::path::PathBuf::from(v));
                    }
                    other => anyhow::bail!("Unknown setup option '{other}'"),
                }
                i += 1;
            }
            let report = setup::run_auto_setup(&opts)?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", setup::format_human_report(&report));
            }
            Ok(())
        }
        Some("help") | Some("--help") | Some("-h") => {
            print!("{}", install::USAGE);
            Ok(())
        }
        Some(other) => {
            eprintln!("Unknown argument '{other}'. Run `stainless-reaper-mcp help` for usage.");
            std::process::exit(2);
        }
    }
}
