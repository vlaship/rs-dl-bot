//! gallery-dl wrapper for photo posts and mixed carousels.

use super::{
    AudioMeta, DownloadError, DownloadResult, MediaExtractor, MediaItem, PhotoMeta, Quality,
    VideoMeta, run_tool,
};
use crate::url_parser::{ParsedUrl, Platform};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use walkdir::WalkDir;

const GDL_RETRIES: &str = "1";
const GDL_HTTP_TIMEOUT_SECS: &str = "30";
const GDL_SLEEP_429_SECS: u32 = 10;

pub struct GalleryDl {
    pub bin: PathBuf,
    pub proxy: Option<String>,
    pub cookies_dir: PathBuf,
    pub timeout: Duration,
}

impl GalleryDl {
    async fn extract_once(
        &self,
        url: &ParsedUrl,
        workdir: &Path,
        cookies: Option<&Path>,
    ) -> Result<DownloadResult, DownloadError> {
        let mut cmd = Command::new(&self.bin);
        // Flatten into workdir (no site/user subdirs).
        cmd.arg("-D")
            .arg(workdir)
            .arg("--filename")
            .arg("{num:03}.{extension}")
            .arg("--write-metadata")
            // Fail fast on rate limits; defaults (4 retries, 60 s per 429) exceed the bot timeout.
            .arg("--retries")
            .arg(GDL_RETRIES)
            .arg("--http-timeout")
            .arg(GDL_HTTP_TIMEOUT_SECS)
            .arg("-o")
            .arg(format!("sleep-429={GDL_SLEEP_429_SECS}"))
            .arg(&url.normalized);
        if let Some(proxy) = &self.proxy {
            cmd.arg("--proxy").arg(proxy);
        }
        if let Some(c) = cookies {
            cmd.arg("--cookies").arg(c);
        }
        if matches!(url.platform, Platform::Reddit) {
            cmd.arg("-o").arg("user-agent=Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36");
        }

        let out = run_tool(cmd, self.timeout, "gallery-dl").await?;
        if !out.status.success() {
            return Err(DownloadError::Tool(
                String::from_utf8_lossy(&out.stderr).into(),
            ));
        }

        let items = collect_media(workdir)?;
        let caption = extract_caption(workdir);
        Ok(DownloadResult { items, caption })
    }
}

#[async_trait::async_trait]
impl MediaExtractor for GalleryDl {
    async fn extract(
        &self,
        url: &ParsedUrl,
        _quality: Quality,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError> {
        super::extract_no_cookies_then_with_cookies(
            url,
            &self.cookies_dir,
            workdir,
            "gallery-dl",
            |dir, cookies| async move {
                self.extract_once(url, &dir, cookies.as_deref()).await
            },
        )
        .await
    }
}

fn extract_caption(workdir: &Path) -> Option<String> {
    let mut jsons: Vec<PathBuf> = WalkDir::new(workdir)
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|e| e.into_path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        })
        .collect();
    jsons.sort();
    for path in jsons {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        for key in ["description", "content", "title"] {
            if let Some(s) = val
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_string());
            }
        }
    }
    None
}

pub fn collect_media(workdir: &Path) -> Result<Vec<MediaItem>, DownloadError> {
    let mut items = Vec::new();
    let mut paths: Vec<PathBuf> = WalkDir::new(workdir)
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|e| e.into_path())
        .filter(|p| p.is_file())
        .collect();
    paths.sort();

    for p in paths {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "webp" | "gif" => {
                items.push(MediaItem::Photo(PhotoMeta { path: p }));
            }
            "mp4" | "mkv" | "webm" | "mov" => {
                items.push(MediaItem::Video(VideoMeta {
                    path: p,
                    width: 0,
                    height: 0,
                    duration: 0.0,
                    thumbnail: None,
                    max_height: None,
                    finalized: false,
                }));
            }
            "mp3" | "m4a" | "aac" | "opus" => {
                items.push(MediaItem::Audio(AudioMeta { path: p }));
            }
            _ => {}
        }
    }

    if items.is_empty() {
        Err(DownloadError::Empty)
    } else {
        Ok(items)
    }
}
