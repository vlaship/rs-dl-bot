//! Media extraction orchestration.

pub mod ffmpeg;
pub mod fxtwitter;
pub mod gallery_dl;
pub mod threads;
pub mod ytdlp;

use crate::config::Config;
use crate::url_parser::{ParsedUrl, Platform};
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    P720,
    Best,
}

impl Quality {
    pub fn cache_key(self) -> &'static str {
        match self {
            Quality::P720 => "720",
            Quality::Best => "best",
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoMeta {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub thumbnail: Option<PathBuf>,
    pub max_height: Option<u32>,
    /// True when `ffmpeg::finalize_video` already ran (e.g. yt-dlp path).
    pub finalized: bool,
}

#[derive(Debug, Clone)]
pub struct PhotoMeta {
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct AudioMeta {
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub enum MediaItem {
    Video(VideoMeta),
    Photo(PhotoMeta),
    Audio(AudioMeta),
}

#[derive(Debug, Clone)]
pub struct DownloadResult {
    pub items: Vec<MediaItem>,
    pub caption: Option<String>,
}

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("unsupported or empty result")]
    Empty,
    #[error("tool failed: {0}")]
    Tool(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("timeout")]
    Timeout,
    #[error("{0}")]
    LimitExceeded(String),
    #[error("duration {duration_secs}s exceeds limit {limit_secs}s")]
    DurationExceeded { duration_secs: u64, limit_secs: u64 },
    #[error("{0}")]
    Other(String),
}

/// Max stderr bytes to log when a tool hits the timeout.
const STDERR_TAIL_BYTES: usize = 2000;

/// Run `cmd` with a time limit. On timeout, kill the process and log its stderr tail.
pub(crate) async fn run_tool(
    mut cmd: tokio::process::Command,
    limit: Duration,
    tool: &str,
) -> Result<std::process::Output, DownloadError> {
    use tokio::io::AsyncReadExt;

    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| DownloadError::Tool(e.to_string()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    });
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    });

    match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => {
            let status = status.map_err(|e| DownloadError::Tool(e.to_string()))?;
            let stdout = out_task.await.unwrap_or_default();
            let stderr = err_task.await.unwrap_or_default();
            Ok(std::process::Output {
                status,
                stdout,
                stderr,
            })
        }
        Err(_) => {
            let _ = child.kill().await;
            out_task.abort();
            // Child processes (e.g. ffmpeg) can keep the pipe open; do not wait long.
            let stderr = tokio::time::timeout(Duration::from_secs(5), err_task)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            let start = stderr.len().saturating_sub(STDERR_TAIL_BYTES);
            let tail = String::from_utf8_lossy(&stderr[start..]).replace('\r', " ");
            tracing::warn!(
                tool,
                timeout_secs = limit.as_secs(),
                stderr = %tail.trim(),
                "tool timed out"
            );
            Err(DownloadError::Timeout)
        }
    }
}

fn is_retryable(err: &DownloadError) -> bool {
    !matches!(
        err,
        DownloadError::LimitExceeded(_)
            | DownloadError::DurationExceeded { .. }
            | DownloadError::Timeout
    )
}

/// Run `primary`; on empty/retryable failure try `fallback`, preserving the primary error.
async fn try_then_fallback<P, F, FutP, FutF>(
    primary: P,
    fallback: F,
) -> Result<DownloadResult, DownloadError>
where
    P: FnOnce() -> FutP,
    F: FnOnce() -> FutF,
    FutP: std::future::Future<Output = Result<DownloadResult, DownloadError>>,
    FutF: std::future::Future<Output = Result<DownloadResult, DownloadError>>,
{
    match primary().await {
        Ok(res) if !res.items.is_empty() => Ok(res),
        Ok(_) => match fallback().await {
            Ok(res) if !res.items.is_empty() => Ok(res),
            Ok(_) => Err(DownloadError::Empty),
            Err(e) => Err(e),
        },
        Err(e) if !is_retryable(&e) => Err(e),
        Err(primary_err) => match fallback().await {
            Ok(res) if !res.items.is_empty() => Ok(res),
            Err(fallback_err) => {
                tracing::warn!(
                    primary = %primary_err,
                    fallback = %fallback_err,
                    "both primary and fallback extractors failed"
                );
                let primary_lower = primary_err.to_string().to_ascii_lowercase();
                let prefer_fallback = matches!(
                    fallback_err,
                    DownloadError::DurationExceeded { .. } | DownloadError::LimitExceeded(_)
                ) || primary_lower.contains("blocked by network security")
                    || primary_lower.contains("unsupported url");
                if prefer_fallback {
                    Err(fallback_err)
                } else {
                    Err(primary_err)
                }
            }
            Ok(_) => Err(primary_err),
        },
    }
}

#[async_trait::async_trait]
pub trait MediaExtractor: Send + Sync {
    async fn extract(
        &self,
        url: &ParsedUrl,
        quality: Quality,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError>;
}

pub struct Orchestrator {
    pub cfg: Config,
    pub http: reqwest::Client,
}

fn path_of(url: &ParsedUrl) -> String {
    url::Url::parse(&url.normalized)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Prefer gallery-dl for photo/carousel posts; yt-dlp for video-first URLs.
fn prefers_gallery_first(url: &ParsedUrl) -> bool {
    let path = path_of(url);
    match url.platform {
        Platform::Instagram => {
            !(path.contains("/reel/") || path.contains("/reels/") || path.contains("/tv/"))
        }
        Platform::TikTok => path.contains("/photo/"),
        Platform::Vk => {
            !(path.contains("/video") || path.contains("/clip") || path.contains("video-"))
        }
        Platform::LinkedIn | Platform::Pinterest => true,
        _ => false,
    }
}

impl Orchestrator {
    pub fn new(cfg: Config) -> Result<Self, DownloadError> {
        let mut builder = reqwest::Client::builder()
            .user_agent("rs-dl-bot/0.1")
            .connect_timeout(Duration::from_secs(30))
            .timeout(cfg.download_timeout)
            .tcp_keepalive(Duration::from_secs(60));
        if let Some(proxy) = &cfg.default_proxy_url {
            builder = builder.proxy(
                reqwest::Proxy::all(proxy).map_err(|e| DownloadError::Other(e.to_string()))?,
            );
        }
        let http = builder
            .build()
            .map_err(|e| DownloadError::Other(e.to_string()))?;
        Ok(Self { cfg, http })
    }

    fn ytdlp(&self, proxy: Option<String>, ignore_duration_limit: bool) -> ytdlp::YtDlp {
        ytdlp::YtDlp {
            bin: self.cfg.ytdlp_path.clone(),
            ffmpeg: self.cfg.ffmpeg_path.clone(),
            ffprobe: self.cfg.ffprobe_path.clone(),
            proxy,
            cookies_dir: self.cfg.cookies_dir.clone(),
            timeout: self.cfg.download_timeout,
            max_duration: (!ignore_duration_limit).then_some(self.cfg.max_duration),
            max_file_bytes: self.cfg.max_file_bytes,
            pot_provider_url: self.cfg.pot_provider_url.clone(),
        }
    }

    fn gallery(&self, proxy: Option<String>) -> gallery_dl::GalleryDl {
        gallery_dl::GalleryDl {
            bin: self.cfg.gallery_dl_path.clone(),
            proxy,
            cookies_dir: self.cfg.cookies_dir.clone(),
            timeout: self.cfg.download_timeout,
        }
    }

    /// Expand short-link / share redirects (e.g. `vm.tiktok.com`, `threads.com/share/...`, `instagram.com/share/...`) before cache lookup.
    pub async fn resolve_url(&self, url: &ParsedUrl) -> ParsedUrl {
        let mut url = url.clone();
        let parsed = url::Url::parse(&url.normalized).ok();
        let host = parsed
            .as_ref()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            .unwrap_or_default();
        let path = parsed
            .as_ref()
            .map(|u| u.path().to_ascii_lowercase())
            .unwrap_or_default();

        let should_expand = match url.platform {
            Platform::TikTok => host == "vm.tiktok.com" || host == "vt.tiktok.com",
            Platform::Threads => path.contains("/share/") || path.starts_with("/t/"),
            Platform::Instagram => path.contains("/share/"),
            _ => false,
        };
        if !should_expand {
            return url;
        }

        if let Ok(expanded) = expand_redirect(&self.http, &url.normalized).await {
            if let Some(parsed) = crate::url_parser::extract_media_urls(&expanded)
                .into_iter()
                .next()
            {
                url = parsed;
            } else if matches!(url.platform, Platform::TikTok) {
                url.normalized = expanded;
            }
        }
        url
    }

    pub async fn download_into(
        &self,
        url: &ParsedUrl,
        quality: Quality,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError> {
        self.download_into_with_options(url, quality, workdir, false)
            .await
    }

    pub async fn download_into_with_options(
        &self,
        url: &ParsedUrl,
        quality: Quality,
        workdir: &Path,
        ignore_duration_limit: bool,
    ) -> Result<DownloadResult, DownloadError> {
        let host = url::Url::parse(&url.normalized)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_default();
        let proxy = self.cfg.proxy_for_host(&host).map(|s| s.to_string());

        let result = match url.platform {
            Platform::Twitter => {
                let fx = fxtwitter::FxTwitter::new(self.http.clone(), self.cfg.max_file_bytes);
                let fx_dir = workdir.join("fx");
                std::fs::create_dir_all(&fx_dir)?;
                let gdir = workdir.join("gdl");
                std::fs::create_dir_all(&gdir)?;
                let gallery = self.gallery(proxy);
                try_then_fallback(
                    || fx.extract(url, quality, &fx_dir),
                    || gallery.extract(url, quality, &gdir),
                )
                .await
            }
            Platform::Threads => {
                threads::ThreadsExtractor {
                    http: self.http.clone(),
                    max_file_bytes: self.cfg.max_file_bytes,
                    ytdlp: self.ytdlp(proxy, ignore_duration_limit),
                }
                .extract(url, quality, workdir)
                .await
            }
            Platform::YouTube | Platform::RuTube | Platform::Twitch => {
                let ydir = workdir.join("ytdlp");
                std::fs::create_dir_all(&ydir)?;
                self.ytdlp(proxy, ignore_duration_limit)
                    .extract(url, quality, &ydir)
                    .await
            }
            Platform::Instagram
            | Platform::Vk
            | Platform::TikTok
            | Platform::Reddit
            | Platform::LinkedIn
            | Platform::Pinterest => {
                if prefers_gallery_first(url) {
                    let gdir = workdir.join("gdl");
                    std::fs::create_dir_all(&gdir)?;
                    let ydir = workdir.join("ytdlp");
                    std::fs::create_dir_all(&ydir)?;
                    let gallery = self.gallery(proxy.clone());
                    let ytdlp = self.ytdlp(proxy, ignore_duration_limit);
                    try_then_fallback(
                        || gallery.extract(url, quality, &gdir),
                        || ytdlp.extract(url, quality, &ydir),
                    )
                    .await
                } else {
                    let ydir = workdir.join("ytdlp");
                    std::fs::create_dir_all(&ydir)?;
                    let gdir = workdir.join("gdl");
                    std::fs::create_dir_all(&gdir)?;
                    let ytdlp = self.ytdlp(proxy.clone(), ignore_duration_limit);
                    let gallery = self.gallery(proxy);
                    try_then_fallback(
                        || ytdlp.extract(url, quality, &ydir),
                        || gallery.extract(url, quality, &gdir),
                    )
                    .await
                }
            }
            _ => {
                let ydir = workdir.join("ytdlp");
                std::fs::create_dir_all(&ydir)?;
                let gdir = workdir.join("gdl");
                std::fs::create_dir_all(&gdir)?;
                let ytdlp = self.ytdlp(proxy.clone(), ignore_duration_limit);
                let gallery = self.gallery(proxy);
                try_then_fallback(
                    || ytdlp.extract(url, quality, &ydir),
                    || gallery.extract(url, quality, &gdir),
                )
                .await
            }
        }?;

        let items =
            postprocess_videos(&self.cfg, result.items, quality, ignore_duration_limit).await?;
        if items.is_empty() {
            Err(DownloadError::Empty)
        } else {
            Ok(DownloadResult {
                items,
                caption: result.caption,
            })
        }
    }
}

async fn postprocess_videos(
    cfg: &Config,
    items: Vec<MediaItem>,
    quality: Quality,
    ignore_duration_limit: bool,
) -> Result<Vec<MediaItem>, DownloadError> {
    let max_short_side = (quality == Quality::P720).then_some(720);
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            MediaItem::Video(mut v) => {
                if !v.finalized {
                    let (path, probed) = ffmpeg::finalize_video(
                        &cfg.ffmpeg_path,
                        &cfg.ffprobe_path,
                        &v.path,
                        max_short_side,
                        cfg.download_timeout,
                    )
                    .await?;
                    v.path = path;
                    if probed.width > 0 {
                        v.width = probed.width;
                    }
                    if probed.height > 0 {
                        v.height = probed.height;
                    }
                    if probed.duration > 0.0 {
                        v.duration = probed.duration;
                    }
                    v.finalized = true;
                }
                if !ignore_duration_limit
                    && v.duration > cfg.max_duration.as_secs_f64()
                    && v.duration > 0.0
                {
                    let _ = std::fs::remove_file(&v.path);
                    return Err(DownloadError::DurationExceeded {
                        duration_secs: v.duration.round() as u64,
                        limit_secs: cfg.max_duration.as_secs(),
                    });
                }
                let size = std::fs::metadata(&v.path)?.len();
                if size > cfg.max_file_bytes {
                    let _ = std::fs::remove_file(&v.path);
                    return Err(DownloadError::LimitExceeded(format!(
                        "file {size} bytes exceeds limit {}",
                        cfg.max_file_bytes
                    )));
                }
                out.push(MediaItem::Video(v));
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

async fn expand_redirect(http: &reqwest::Client, url: &str) -> Result<String, DownloadError> {
    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| DownloadError::Other(e.to_string()))?;
    Ok(resp.url().to_string())
}

pub fn hd_button_label(max_height: Option<u32>) -> Option<String> {
    let h = max_height?;
    if h <= 720 {
        return None;
    }
    let label = if h >= 2160 {
        "🎬 2160p"
    } else if h >= 1440 {
        "🎬 1440p"
    } else if h >= 1080 {
        "🎬 1080p"
    } else {
        "🎬 Best"
    };
    Some(label.to_string())
}
