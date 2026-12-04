//! yt-dlp wrapper: 720p H.264 default and best-quality upgrade.

use super::ffmpeg;
use super::{DownloadError, DownloadResult, MediaExtractor, MediaItem, Quality, VideoMeta};
use crate::url_parser::{ParsedUrl, Platform};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

pub struct YtDlp {
    pub bin: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub proxy: Option<String>,
    pub cookies_dir: PathBuf,
    pub timeout: Duration,
    pub max_duration: Option<Duration>,
    pub max_file_bytes: u64,
    pub pot_provider_url: Option<String>,
}

/// Format + sort args: orientation-aware `res:` sorting (short side for vertical).
pub fn format_args(quality: Quality) -> (&'static str, &'static str) {
    match quality {
        Quality::P720 => ("bv*+ba/b", "res:720,vcodec:h264,acodec:aac"),
        Quality::Best => ("bv*+ba/b", "res:2160,vcodec:h264,acodec:aac"),
    }
}

fn cookies_for(url: &ParsedUrl, cookies_dir: &Path) -> Option<PathBuf> {
    let name = match url.platform {
        crate::url_parser::Platform::Instagram => "instagram.txt",
        crate::url_parser::Platform::YouTube => "youtube.txt",
        crate::url_parser::Platform::Vk | crate::url_parser::Platform::RuTube => "vk.txt",
        crate::url_parser::Platform::Reddit => "reddit.txt",
        crate::url_parser::Platform::LinkedIn => "linkedin.txt",
        _ => return None,
    };
    let p = cookies_dir.join(name);
    p.is_file().then_some(p)
}

/// Copy cookies into the writable per-download workdir so `yt-dlp` can save updated cookies.
fn stage_cookies(url: &ParsedUrl, cookies_dir: &Path, workdir: &Path) -> Option<PathBuf> {
    let src = cookies_for(url, cookies_dir)?;
    let dst = workdir.join("cookies.txt");
    std::fs::copy(&src, &dst).ok()?;
    Some(dst)
}

fn format_nominal_height(f: &Value) -> Option<u64> {
    let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("");
    let ext = f.get("ext").and_then(|v| v.as_str()).unwrap_or("");
    if vcodec == "none" || ext == "mhtml" {
        return None;
    }
    let height = f.get("height").and_then(|v| v.as_u64())?;
    let width = f.get("width").and_then(|v| v.as_u64());
    Some(match width {
        Some(w) => height.min(w),
        None => height,
    })
}

impl YtDlp {
    fn apply_common(&self, cmd: &mut Command, url: &ParsedUrl, cookies: Option<&Path>) {
        if let Some(proxy) = &self.proxy {
            cmd.arg("--proxy").arg(proxy);
        }
        if let Some(c) = cookies {
            cmd.arg("--cookies").arg(c);
        }
        if let Some(pot) = &self.pot_provider_url {
            cmd.arg("--extractor-args").arg(format!(
                "youtubepot-bgutilhttp:base_url={pot}"
            ));
        }
        if matches!(url.platform, Platform::YouTube) {
            cmd.arg("--remote-components").arg("ejs:github");
        }
        if matches!(url.platform, Platform::Reddit) {
            cmd.arg("--impersonate").arg("chrome");
        }
    }

    pub async fn dump_json(
        &self,
        media_url: &str,
        url: &ParsedUrl,
        cookies: Option<&Path>,
    ) -> Result<Value, DownloadError> {
        let mut cmd = Command::new(&self.bin);
        cmd.arg("--no-playlist")
            .arg("--no-warnings")
            .arg("--dump-json")
            .arg("--skip-download")
            .arg(media_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        self.apply_common(&mut cmd, url, cookies);

        let out = timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| DownloadError::Timeout)?
            .map_err(|e| DownloadError::Tool(e.to_string()))?;
        if !out.status.success() {
            return Err(DownloadError::Tool(
                String::from_utf8_lossy(&out.stderr).into(),
            ));
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    pub fn max_height_from_json(meta: &Value) -> Option<u32> {
        let mut max = 0u64;
        if let (Some(h), w) = (
            meta.get("height").and_then(|v| v.as_u64()),
            meta.get("width").and_then(|v| v.as_u64()),
        ) {
            max = match w {
                Some(w) => h.min(w),
                None => h,
            };
        }
        if let Some(formats) = meta.get("formats").and_then(|v| v.as_array()) {
            for f in formats {
                if let Some(h) = format_nominal_height(f) {
                    max = max.max(h);
                }
            }
        }
        if max == 0 {
            None
        } else {
            Some(max as u32)
        }
    }
}

#[async_trait::async_trait]
impl MediaExtractor for YtDlp {
    async fn extract(
        &self,
        url: &ParsedUrl,
        quality: Quality,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError> {
        let staged_cookies = stage_cookies(url, &self.cookies_dir, workdir);
        let meta = self
            .dump_json(&url.normalized, url, staged_cookies.as_deref())
            .await
            .ok();
        if let Some(ref m) = meta {
            if m.get("is_live") == Some(&Value::Bool(true)) {
                return Err(DownloadError::LimitExceeded(
                    "livestreams are not supported".into(),
                ));
            }
            if let (Some(max_dur), Some(dur)) = (
                self.max_duration,
                m.get("duration").and_then(|v| v.as_f64()),
            ) {
                if dur > max_dur.as_secs_f64() {
                    return Err(DownloadError::DurationExceeded {
                        duration_secs: dur.round() as u64,
                        limit_secs: max_dur.as_secs(),
                    });
                }
            }
        }

        let (format, sort) = format_args(quality);
        let outtmpl = workdir.join("media.%(ext)s");
        let mut cmd = Command::new(&self.bin);
        cmd.arg("--no-playlist")
            .arg("--no-warnings")
            .arg("-f")
            .arg(format)
            .arg("-S")
            .arg(sort)
            .arg("--merge-output-format")
            .arg("mp4")
            .arg("--max-filesize")
            .arg(self.max_file_bytes.to_string())
            .arg("-o")
            .arg(&outtmpl)
            .arg("--write-thumbnail")
            .arg(&url.normalized)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        self.apply_common(&mut cmd, url, staged_cookies.as_deref());

        let out = timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| DownloadError::Timeout)?
            .map_err(|e| DownloadError::Tool(e.to_string()))?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let oversized = combined.contains("File is larger than max-filesize");
        if !out.status.success() {
            if oversized {
                return Err(DownloadError::LimitExceeded(format!(
                    "file exceeds max-filesize limit {}",
                    self.max_file_bytes
                )));
            }
            return Err(DownloadError::Tool(
                String::from_utf8_lossy(&out.stderr).into(),
            ));
        }

        let mut video_path: Option<PathBuf> = None;
        let mut thumb: Option<PathBuf> = None;
        for entry in std::fs::read_dir(workdir)?.flatten() {
            let p = entry.path();
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            match ext.as_str() {
                "mp4" | "mkv" | "webm" | "mov" => video_path = Some(p),
                "jpg" | "jpeg" => thumb = Some(p),
                _ => {}
            }
        }
        let Some(path) = video_path else {
            if oversized {
                return Err(DownloadError::LimitExceeded(format!(
                    "file exceeds max-filesize limit {}",
                    self.max_file_bytes
                )));
            }
            return Err(DownloadError::Empty);
        };

        let size = std::fs::metadata(&path)?.len();
        if size > self.max_file_bytes {
            let _ = std::fs::remove_file(&path);
            return Err(DownloadError::LimitExceeded(format!(
                "file {size} bytes exceeds limit {}",
                self.max_file_bytes
            )));
        }

        let (path, probed) = ffmpeg::finalize_video(&self.ffmpeg, &self.ffprobe, &path).await?;
        if let Some(max_dur) = self.max_duration {
            if probed.duration > max_dur.as_secs_f64() && probed.duration > 0.0 {
                let _ = std::fs::remove_file(&path);
                return Err(DownloadError::DurationExceeded {
                    duration_secs: probed.duration.round() as u64,
                    limit_secs: max_dur.as_secs(),
                });
            }
        }
        let size = std::fs::metadata(&path)?.len();
        if size > self.max_file_bytes {
            let _ = std::fs::remove_file(&path);
            return Err(DownloadError::LimitExceeded(format!(
                "file {size} bytes exceeds limit {}",
                self.max_file_bytes
            )));
        }

        let caption = meta.as_ref().and_then(|m| {
            let keys = if matches!(
                url.platform,
                Platform::YouTube | Platform::RuTube | Platform::Twitch
            ) {
                ["title", "description"]
            } else {
                ["description", "title"]
            };
            keys.into_iter().find_map(|k| {
                m.get(k)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        });

        Ok(DownloadResult {
            items: vec![MediaItem::Video(VideoMeta {
                path,
                width: probed.width,
                height: probed.height,
                duration: probed.duration,
                thumbnail: thumb,
                max_height: meta.as_ref().and_then(Self::max_height_from_json),
                finalized: true,
            })],
            caption,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn max_height_uses_min_dimension_for_vertical() {
        let meta = json!({
            "width": 720,
            "height": 1280,
            "formats": [
                { "width": 720, "height": 1280, "vcodec": "avc1.64001F", "ext": "mp4" },
                { "width": 1080, "height": 1920, "vcodec": "avc1.640028", "ext": "mp4" },
                { "vcodec": "none", "height": 9999, "ext": "m4a" },
                { "ext": "mhtml", "height": 9999, "vcodec": "none" }
            ]
        });
        assert_eq!(YtDlp::max_height_from_json(&meta), Some(1080));
    }
}
