use rs_dl_bot::bot::{self, App};
use rs_dl_bot::config;
use rs_dl_bot::db::Db;
use rs_dl_bot::downloader::Orchestrator;
use rs_dl_bot::tools::{all_ok, check_required_tools};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use teloxide::prelude::*;
use tokio::process::Command;
use tokio::sync::{Mutex, Semaphore};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("info,teloxide=warn")
            }),
        )
        .init();

    let cfg = config::load()?;
    let statuses = check_required_tools(&cfg).await;
    for s in &statuses {
        if s.ok {
            tracing::info!(tool = s.name, detail = %s.detail, "tool ok");
        } else {
            tracing::warn!(
                tool = s.name,
                path = %s.path.display(),
                detail = %s.detail,
                "tool missing"
            );
        }
    }
    if !all_ok(&statuses) {
        tracing::warn!(
            "some tools missing — downloads may fail until installed (Docker image includes them)"
        );
    }

    if let Some(hours) = cfg.auto_update_hours.filter(|&h| h > 0) {
        tokio::spawn(async move {
            let period = Duration::from_secs(hours.saturating_mul(3600));
            loop {
                tokio::time::sleep(period).await;
                tracing::info!("auto-updating yt-dlp / gallery-dl / pot-provider via pip");
                match Command::new("pip3")
                    .args([
                        "install",
                        "--break-system-packages",
                        "--no-cache-dir",
                        "-U",
                        "yt-dlp[default]",
                        "gallery-dl",
                        "bgutil-ytdlp-pot-provider",
                    ])
                    .output()
                    .await
                {
                    Ok(out) if out.status.success() => {
                        tracing::info!("auto-update finished successfully");
                    }
                    Ok(out) => {
                        tracing::warn!(
                            status = ?out.status,
                            stderr = %String::from_utf8_lossy(&out.stderr),
                            "auto-update failed"
                        );
                    }
                    Err(e) => tracing::warn!(error = %e, "auto-update spawn failed"),
                }
            }
        });
    }

    let db = Db::open(&cfg.db_path)?;
    let dl = Orchestrator::new(cfg.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let concurrency = cfg.concurrency;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .tcp_keepalive(Duration::from_secs(60))
        .build()?;

    let mut bot = Bot::with_client(cfg.bot_token.clone(), client);
    if let Some(url) = &cfg.bot_api_url {
        bot = bot.set_api_url(reqwest::Url::parse(url)?);
    }

    let me = bot.get_me().await?;
    let bot_username = me.username.clone().unwrap_or_default();

    let app = App {
        cfg: Arc::new(cfg.clone()),
        db: Arc::new(db),
        dl: Arc::new(dl),
        sem: Arc::new(Semaphore::new(concurrency)),
        bot_username: Arc::new(bot_username),
        hd_inflight: Arc::new(Mutex::new(HashSet::new())),
    };

    tracing::info!("bot starting");
    bot::run(app, bot).await?;
    Ok(())
}
