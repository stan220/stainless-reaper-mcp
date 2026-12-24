use anyhow::{Context, Result};
use rmcp::{ServiceExt, transport::stdio};
use stainless_reaper_mcp::{install, server::ReaperUnifiedServer, setup};
use tracing_subscriber::{self, EnvFilter};

async fn run_mcp_server() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    tracing::info!("Starting stainless-reaper-mcp");
    if setup::auto_setup_enabled_from_env() {
        // Non-blocking: initialize/tools/list answer immediately while bridges bootstrap in background.
        tokio::task::spawn_blocking(|| {
            let opts = setup::SetupOptions {
                min_interval_seconds: 120,
                ..Default::default()
            };
            match setup::run_auto_setup(&opts) {
                Ok(report) => {
                    if report.ok {
                        tracing::info!(
                            lua_alive = report.lua_bridge_alive,
                            eel2_alive = report.eel2_bridge_alive,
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
    let service = ReaperUnifiedServer::new()
        .serve(stdio())
        .await
        .inspect_err(|error| tracing::error!(?error, "MCP server startup failed"))?;
    service.waiting().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => run_mcp_server().await,
        Some("install") | Some("--install") => {
            let opts = install::parse_install_args(&args[1..])?;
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
