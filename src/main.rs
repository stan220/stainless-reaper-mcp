use anyhow::Result;
use rmcp::{ServiceExt, transport::stdio};
use stainless_reaper_mcp::server::ReaperUnifiedServer;
use tracing_subscriber::{self, EnvFilter};

#[tokio::main]
async fn main() -> Result<()> {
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
