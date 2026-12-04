//! Fast native X/Twitter extractor via api.fxtwitter.com.

use super::{DownloadError, DownloadResult, MediaExtractor, MediaItem, PhotoMeta, Quality, VideoMeta};
use crate::url_parser::ParsedUrl;
use serde::Deserialize;
use std::path::Path;
use tokio::io::AsyncWriteExt;

pub struct FxTwitter {
    http: reqwest::Client,
    max_file_bytes: u64,
}

impl FxTwitter {
    pub fn new(http: reqwest::Client, max_file_bytes: u64) -> Self {
        Self {
            http,
            max_file_bytes,
        }
    }
}

#[derive(Debug, Deserialize)]
struct FxResponse {
    code: Option<i64>,
    message: Option<String>,
    tweet: Option<FxTweet>,
}

#[derive(Debug, Deserialize)]
struct FxTweet {
    #[serde(default)]
    text: Option<String>,
    media: Option<FxMedia>,
}

#[derive(Debug, Deserialize)]
struct FxMedia {
    photos: Option<Vec<FxPhoto>>,
    videos: Option<Vec<FxVideo>>,
    #[serde(default)]
    all: Option<Vec<FxAll>>,
}

#[derive(Debug, Deserialize)]
struct FxPhoto {
    url: String,
}

#[derive(Debug, Deserialize)]
struct FxVideo {
    url: String,
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<f64>,
    #[serde(default)]
    _thumbnail_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FxAll {
    #[serde(rename = "type")]
    kind: Option<String>,
    url: String,
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<f64>,
    thumbnail_url: Option<String>,
}

pub fn status_api_url(normalized: &str) -> Option<String> {
    let u = url::Url::parse(normalized).ok()?;
    let segs: Vec<_> = u.path_segments()?.collect();
    let idx = segs.iter().position(|s| *s == "status")?;
    let id = segs.get(idx + 1)?;
    if id.is_empty() {
        return None;
    }
    Some(format!("https://api.fxtwitter.com/status/{id}"))
}

fn image_ext(raw_url: &str) -> &'static str {
    let Ok(u) = url::Url::parse(raw_url) else {
        return "jpg";
    };
    if let Some(fmt) = u
        .query_pairs()
        .find(|(k, _)| k == "format")
        .map(|(_, v)| v.to_ascii_lowercase())
    {
        return match fmt.as_str() {
            "jpg" | "jpeg" => "jpg",
            "png" => "png",
            "webp" => "webp",
            _ => "jpg",
        };
    }
    match u
        .path_segments()
        .and_then(|mut s| s.next_back())
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "jpg",
        Some("png") => "png",
        Some("webp") => "webp",
        _ => "jpg",
    }
}

async fn download_file(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    max_file_bytes: u64,
) -> Result<(), DownloadError> {
    let mut resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| DownloadError::Other(e.to_string()))?
        .error_for_status()
        .map_err(|e| DownloadError::Other(e.to_string()))?;

    let mut f = tokio::fs::File::create(dest).await.map_err(DownloadError::Io)?;
    let mut written: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| DownloadError::Other(e.to_string()))?
    {
        written += chunk.len() as u64;
        if written > max_file_bytes {
            let _ = tokio::fs::remove_file(dest).await;
            return Err(DownloadError::LimitExceeded(format!(
                "download exceeds limit {max_file_bytes}"
            )));
        }
        f.write_all(&chunk).await.map_err(DownloadError::Io)?;
    }
    Ok(())
}

fn video_max_height(_quality: Quality, _height: Option<u32>) -> Option<u32> {
    // FxTwitter always returns the best available variant — no HD upsell.
    None
}

#[async_trait::async_trait]
impl MediaExtractor for FxTwitter {
    async fn extract(
        &self,
        url: &ParsedUrl,
        quality: Quality,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError> {
        let api = status_api_url(&url.normalized)
            .ok_or_else(|| DownloadError::Other("not a status URL".into()))?;
        let resp: FxResponse = self
            .http
            .get(&api)
            .send()
            .await
            .map_err(|e| DownloadError::Other(e.to_string()))?
            .error_for_status()
            .map_err(|e| DownloadError::Other(e.to_string()))?
            .json()
            .await
            .map_err(|e| DownloadError::Other(e.to_string()))?;

        if resp.code.is_some_and(|c| c != 200) {
            return Err(DownloadError::Other(
                resp.message.unwrap_or_else(|| "fxtwitter error".into()),
            ));
        }
        let tweet = resp.tweet.ok_or(DownloadError::Empty)?;
        let caption = tweet
            .text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let media = tweet.media.ok_or(DownloadError::Empty)?;

        let mut items = Vec::new();
        let mut i = 0u32;

        if let Some(all) = media.all {
            for m in all {
                i += 1;
                let kind = m.kind.as_deref().unwrap_or("");
                if kind == "video" || kind == "gif" {
                    let dest = workdir.join(format!("{i}.mp4"));
                    download_file(&self.http, &m.url, &dest, self.max_file_bytes).await?;
                    let thumb = if let Some(t) = m.thumbnail_url {
                        let tp = workdir.join(format!("{i}.jpg"));
                        let _ = download_file(&self.http, &t, &tp, self.max_file_bytes).await;
                        tp.is_file().then_some(tp)
                    } else {
                        None
                    };
                    items.push(MediaItem::Video(VideoMeta {
                        path: dest,
                        width: m.width.unwrap_or(0),
                        height: m.height.unwrap_or(0),
                        duration: m.duration.unwrap_or(0.0),
                        thumbnail: thumb,
                        max_height: video_max_height(quality, m.height),
                        finalized: false,
                    }));
                } else {
                    let ext = image_ext(&m.url);
                    let dest = workdir.join(format!("{i}.{ext}"));
                    download_file(&self.http, &m.url, &dest, self.max_file_bytes).await?;
                    items.push(MediaItem::Photo(PhotoMeta { path: dest }));
                }
            }
        } else {
            if let Some(photos) = media.photos {
                for p in photos {
                    i += 1;
                    let dest = workdir.join(format!("{i}.jpg"));
                    download_file(&self.http, &p.url, &dest, self.max_file_bytes).await?;
                    items.push(MediaItem::Photo(PhotoMeta { path: dest }));
                }
            }
            if let Some(videos) = media.videos {
                for v in videos {
                    i += 1;
                    let dest = workdir.join(format!("{i}.mp4"));
                    download_file(&self.http, &v.url, &dest, self.max_file_bytes).await?;
                    items.push(MediaItem::Video(VideoMeta {
                        path: dest,
                        width: v.width.unwrap_or(0),
                        height: v.height.unwrap_or(0),
                        duration: v.duration.unwrap_or(0.0),
                        thumbnail: None,
                        max_height: video_max_height(quality, v.height),
                        finalized: false,
                    }));
                }
            }
        }

        if items.is_empty() {
            Err(DownloadError::Empty)
        } else {
            Ok(DownloadResult { items, caption })
        }
    }
}
