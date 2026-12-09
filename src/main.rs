use anyhow::Result;
use frank_media_generation::{build_app, config::AppConfig};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("frank_media_generation=info,info")),
        )
        .init();

    let cfg = AppConfig::from_env();
    let bind_addr = format!("{}:{}", cfg.host, cfg.port);

    info!(
        "Starting Frank Media Studio on http://{bind_addr} (backend_mode={}, media_dir={}, db={})",
        cfg.backend_mode.as_str(),
        cfg.media_dir.display(),
        cfg.db_path.display()
    );

    let (router, _orchestrator) = build_app(cfg)?;
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    topcoat::serve(listener, router).await?;
    Ok(())
}
