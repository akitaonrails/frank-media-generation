pub mod app;
pub mod comfy;
pub mod config;
pub mod db;
pub mod director;
pub mod docker_ctl;
pub mod highlight_restore;
pub mod icons;
pub mod mock_backend;
pub mod orchestrator;
pub mod workflows;

use std::{fs, path::Path, sync::Arc};

use anyhow::{Context, Result};
use topcoat::{
    asset::{AssetBundle, RouterBuilderAssetExt},
    router::{BodyLimit, Router, RouterBuilderDirectoryExt, RouterBuilderDiscoverExt},
    runtime::RuntimeLayer,
};

use crate::{config::AppConfig, db::Db, orchestrator::MediaOrchestrator};

pub fn build_app(cfg: AppConfig) -> Result<(Router, Arc<MediaOrchestrator>)> {
    fs::create_dir_all(cfg.media_dir.join("uploads")).with_context(|| {
        format!(
            "failed creating uploads dir under {}",
            cfg.media_dir.display()
        )
    })?;
    fs::create_dir_all(cfg.media_dir.join("outputs")).with_context(|| {
        format!(
            "failed creating outputs dir under {}",
            cfg.media_dir.display()
        )
    })?;

    let db = Db::open(&cfg.db_path)?;
    db.ensure_default_thread()?;

    let media_dir = cfg.media_dir.clone();
    let orchestrator = MediaOrchestrator::new(cfg, db);
    let assets = load_asset_bundle()?;

    let router = build_router_root()
        .discover()
        .with(BodyLimit::max(120 * 1024 * 1024))
        .with(Arc::clone(&orchestrator))
        .serve_dir("/media/{*rest}", &media_dir)
        .assets(assets)
        .layer(RuntimeLayer::new())
        .build();

    Ok((router, orchestrator))
}

fn build_router_root() -> topcoat::router::RouterBuilder {
    app::router_builder()
}

fn load_asset_bundle() -> Result<AssetBundle> {
    if let Ok(bundle) = AssetBundle::load() {
        return Ok(bundle);
    }
    for candidate in ["assets", "target/debug/assets", "target/release/assets"] {
        if Path::new(candidate).exists()
            && let Ok(bundle) = AssetBundle::load_dir(candidate)
        {
            return Ok(bundle);
        }
    }
    AssetBundle::load().context(
        "Topcoat asset bundle not found. Run `topcoat asset bundle` (or `--release`) first.",
    )
}
