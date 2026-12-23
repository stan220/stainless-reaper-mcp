use anyhow::Result;
use rmcp::{ServiceExt, transport::stdio};
use stainless_reaper_mcp::{install, server::ReaperUnifiedServer};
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
