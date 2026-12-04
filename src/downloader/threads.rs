//! Threads: native HTTP HTML/JSON extractor with yt-dlp fallback.

use super::ytdlp::YtDlp;
use super::{DownloadError, DownloadResult, MediaExtractor, MediaItem, PhotoMeta, Quality, VideoMeta};
use crate::url_parser::ParsedUrl;
use regex::Regex;
use serde_json::Value;
use std::path::Path;
use std::sync::OnceLock;
use tokio::io::AsyncWriteExt;

const GOOGLEBOT_UA: &str =
    "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)";
const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub struct ThreadsExtractor {
    pub http: reqwest::Client,
    pub max_file_bytes: u64,
    pub ytdlp: YtDlp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadsMedia {
    Video(String),
    Photo(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedThreads {
    pub media: Vec<ThreadsMedia>,
    pub caption: Option<String>,
}

fn sjs_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<script[^>]*\bdata-sjs\b[^>]*>([\s\S]*?)</script>").expect("sjs regex")
    })
}

fn og_regex_prop_first() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*\bproperty=["'](og:video(?::secure_url)?|og:image)["'][^>]*\bcontent=["']([^"']+)["'][^>]*>"#)
            .expect("og regex 1")
    })
}

fn og_regex_content_first() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*\bcontent=["']([^"']+)["'][^>]*\bproperty=["'](og:video(?::secure_url)?|og:image)["'][^>]*>"#)
            .expect("og regex 2")
    })
}

/// Extract the post shortcode from a Threads URL path.
pub fn extract_shortcode(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let segs: Vec<_> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        if (*seg == "post" || *seg == "t") && i + 1 < segs.len() {
            return Some(segs[i + 1].to_string());
        }
    }
    None
}

fn pick_best_url(versions: &[Value]) -> Option<String> {
    let mut best: Option<(u64, String)> = None;
    let mut fallback: Option<String> = None;

    for v in versions {
        let Some(url) = v.get("url").and_then(|u| u.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        if fallback.is_none() {
            fallback = Some(url.to_string());
        }
        let w = v.get("width").and_then(|x| x.as_u64()).unwrap_or(0);
        let h = v.get("height").and_then(|x| x.as_u64()).unwrap_or(0);
        let area = w.saturating_mul(h);
        if area > best.as_ref().map_or(0, |(b, _)| *b) {
            best = Some((area, url.to_string()));
        }
    }

    best.map(|(_, u)| u).or(fallback)
}

fn extract_media_from_item(item: &Value) -> Option<ThreadsMedia> {
    if let Some(versions) = item.get("video_versions").and_then(|v| v.as_array()) {
        if let Some(url) = pick_best_url(versions) {
            return Some(ThreadsMedia::Video(url));
        }
    }
    if let Some(candidates) = item
        .get("image_versions2")
        .and_then(|v| v.get("candidates"))
        .and_then(|v| v.as_array())
    {
        if let Some(url) = pick_best_url(candidates) {
            return Some(ThreadsMedia::Photo(url));
        }
    }
    None
}

fn extract_media_from_post(post: &Value) -> Vec<ThreadsMedia> {
    if let Some(carousel) = post.get("carousel_media").and_then(|v| v.as_array()) {
        if !carousel.is_empty() {
            let items: Vec<ThreadsMedia> = carousel
                .iter()
                .filter_map(extract_media_from_item)
                .collect();
            if !items.is_empty() {
                return items;
            }
        }
    }
    extract_media_from_item(post).into_iter().collect()
}

fn find_posts_recursive<'a>(
    val: &'a Value,
    shortcode: Option<&str>,
    exact_matches: &mut Vec<&'a Value>,
    thread_items_posts: &mut Vec<&'a Value>,
) {
    match val {
        Value::Object(map) => {
            if let Some(target) = shortcode {
                if map.get("code").and_then(|v| v.as_str()) == Some(target) {
                    exact_matches.push(val);
                }
            }
            if let Some(Value::Array(items)) = map.get("thread_items") {
                for item in items {
                    if let Some(post) = item.get("post") {
                        thread_items_posts.push(post);
                    }
                }
            }
            for child in map.values() {
                find_posts_recursive(child, shortcode, exact_matches, thread_items_posts);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                find_posts_recursive(child, shortcode, exact_matches, thread_items_posts);
            }
        }
        _ => {}
    }
}

fn unescape_html_url(raw: &str) -> String {
    raw.replace("&amp;", "&")
}

fn parse_og_fallback(html: &str) -> Vec<ThreadsMedia> {
    let mut video: Option<String> = None;
    let mut image: Option<String> = None;

    for cap in og_regex_prop_first().captures_iter(html) {
        let prop = cap[1].to_ascii_lowercase();
        let content = unescape_html_url(&cap[2]);
        if prop.starts_with("og:video") && video.is_none() {
            video = Some(content);
        } else if prop == "og:image"
            && image.is_none()
            && !content.contains("static.cdninstagram.com")
        {
            image = Some(content);
        }
    }

    for cap in og_regex_content_first().captures_iter(html) {
        let content = unescape_html_url(&cap[1]);
        let prop = cap[2].to_ascii_lowercase();
        if prop.starts_with("og:video") && video.is_none() {
            video = Some(content);
        } else if prop == "og:image"
            && image.is_none()
            && !content.contains("static.cdninstagram.com")
        {
            image = Some(content);
        }
    }

    if let Some(v) = video {
        vec![ThreadsMedia::Video(v)]
    } else if let Some(i) = image {
        vec![ThreadsMedia::Photo(i)]
    } else {
        Vec::new()
    }
}

fn og_desc_prop_first() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*\bproperty=["']og:description["'][^>]*\bcontent=["']([^"']+)["'][^>]*>"#)
            .expect("og desc regex 1")
    })
}

fn og_desc_content_first() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*\bcontent=["']([^"']+)["'][^>]*\bproperty=["']og:description["'][^>]*>"#)
            .expect("og desc regex 2")
    })
}

fn parse_og_description(html: &str) -> Option<String> {
    og_desc_prop_first()
        .captures(html)
        .or_else(|| og_desc_content_first().captures(html))
        .map(|cap| unescape_html_url(&cap[1]).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn extract_post_caption(post: &Value) -> Option<String> {
    post.get("caption")
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Parse Threads HTML (`data-sjs` JSON blocks first, OpenGraph meta tags as fallback).
pub fn parse_threads_html(html: &str, shortcode: Option<&str>) -> ParsedThreads {
    let mut exact_matches = Vec::new();
    let mut thread_items_posts = Vec::new();
    let mut parsed_roots = Vec::new();

    for cap in sjs_regex().captures_iter(html) {
        let raw = cap[1].trim();
        if let Ok(val) = serde_json::from_str::<Value>(raw) {
            parsed_roots.push(val);
        }
    }

    for root in &parsed_roots {
        find_posts_recursive(
            root,
            shortcode,
            &mut exact_matches,
            &mut thread_items_posts,
        );
    }

    for post in exact_matches {
        let media = extract_media_from_post(post);
        if !media.is_empty() {
            let caption = extract_post_caption(post).or_else(|| parse_og_description(html));
            return ParsedThreads { media, caption };
        }
    }

    for post in thread_items_posts {
        let media = extract_media_from_post(post);
        if !media.is_empty() {
            let caption = extract_post_caption(post).or_else(|| parse_og_description(html));
            return ParsedThreads { media, caption };
        }
    }

    ParsedThreads {
        media: parse_og_fallback(html),
        caption: parse_og_description(html),
    }
}

fn image_ext(raw_url: &str) -> &'static str {
    let Ok(u) = url::Url::parse(raw_url) else {
        return "jpg";
    };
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

    if let Some(len) = resp.content_length() {
        if len > max_file_bytes {
            return Err(DownloadError::LimitExceeded(format!(
                "file {len} bytes exceeds limit {max_file_bytes}"
            )));
        }
    }

    let mut file = tokio::fs::File::create(dest).await?;
    let mut total: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| DownloadError::Other(e.to_string()))?
    {
        total = total.saturating_add(chunk.len() as u64);
        if total > max_file_bytes {
            let _ = tokio::fs::remove_file(dest).await;
            return Err(DownloadError::LimitExceeded(format!(
                "file exceeds limit {max_file_bytes}"
            )));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(())
}

fn clean_threads_url(raw: &str) -> Result<String, DownloadError> {
    let u = url::Url::parse(raw).map_err(|e| DownloadError::Other(e.to_string()))?;
    Ok(format!("https://www.threads.com{}", u.path()))
}

fn is_retryable(err: &DownloadError) -> bool {
    !matches!(
        err,
        DownloadError::LimitExceeded(_)
            | DownloadError::DurationExceeded { .. }
            | DownloadError::Timeout
    )
}

impl ThreadsExtractor {
    async fn fetch_html(&self, url: &str, ua: &str) -> Result<String, DownloadError> {
        let resp = self
            .http
            .get(url)
            .header(reqwest::header::USER_AGENT, ua)
            .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .header("Sec-Fetch-Mode", "navigate")
            .send()
            .await
            .map_err(|e| DownloadError::Other(e.to_string()))?
            .error_for_status()
            .map_err(|e| DownloadError::Other(e.to_string()))?;
        resp.text()
            .await
            .map_err(|e| DownloadError::Other(e.to_string()))
    }

    async fn extract_native(
        &self,
        url: &ParsedUrl,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError> {
        let clean_url = clean_threads_url(&url.normalized)?;
        let shortcode = extract_shortcode(&clean_url);

        let mut parsed = match self.fetch_html(&clean_url, GOOGLEBOT_UA).await {
            Ok(html) => parse_threads_html(&html, shortcode.as_deref()),
            Err(_) => ParsedThreads {
                media: Vec::new(),
                caption: None,
            },
        };

        if parsed.media.is_empty() {
            let embed_url = format!("{}/embed", clean_url.trim_end_matches('/'));
            let html = self.fetch_html(&embed_url, CHROME_UA).await?;
            parsed = parse_threads_html(&html, shortcode.as_deref());
        }

        if parsed.media.is_empty() {
            return Err(DownloadError::Empty);
        }

        let mut out = Vec::with_capacity(parsed.media.len());
        for (i, item) in parsed.media.into_iter().enumerate() {
            match item {
                ThreadsMedia::Video(media_url) => {
                    let path = workdir.join(format!("{i:03}.mp4"));
                    download_file(&self.http, &media_url, &path, self.max_file_bytes).await?;
                    out.push(MediaItem::Video(VideoMeta {
                        path,
                        width: 0,
                        height: 0,
                        duration: 0.0,
                        thumbnail: None,
                        max_height: None,
                        finalized: false,
                    }));
                }
                ThreadsMedia::Photo(media_url) => {
                    let ext = image_ext(&media_url);
                    let path = workdir.join(format!("{i:03}.{ext}"));
                    download_file(&self.http, &media_url, &path, self.max_file_bytes).await?;
                    out.push(MediaItem::Photo(PhotoMeta { path }));
                }
            }
        }
        Ok(DownloadResult {
            items: out,
            caption: parsed.caption,
        })
    }
}

#[async_trait::async_trait]
impl MediaExtractor for ThreadsExtractor {
    async fn extract(
        &self,
        url: &ParsedUrl,
        quality: Quality,
        workdir: &Path,
    ) -> Result<DownloadResult, DownloadError> {
        match self.extract_native(url, workdir).await {
            Ok(res) if !res.items.is_empty() => Ok(res),
            Ok(_) => {
                let ydir = workdir.join("ytdlp");
                std::fs::create_dir_all(&ydir)?;
                self.ytdlp.extract(url, quality, &ydir).await
            }
            Err(e) if !is_retryable(&e) => Err(e),
            Err(primary_err) => {
                let ydir = workdir.join("ytdlp");
                std::fs::create_dir_all(&ydir)?;
                match self.ytdlp.extract(url, quality, &ydir).await {
                    Ok(res) if !res.items.is_empty() => Ok(res),
                    _ => Err(primary_err),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_shortcode_from_post_url() {
        assert_eq!(
            extract_shortcode("https://threads.com/@amber_bhowmick/post/DgVwcamjwp2"),
            Some("DgVwcamjwp2".to_string())
        );
    }

    #[test]
    fn parses_video_from_sjs_matching_shortcode() {
        let html = r#"
        <html><body>
        <script type="application/json" data-sjs>
        {
          "require": [[{
            "thread_items": [{
              "post": {
                "code": "OTHER",
                "image_versions2": {"candidates": [{"url": "https://cdn.example/other.jpg", "width": 500, "height": 500}]}
              }
            }, {
              "post": {
                "code": "DgVwcamjwp2",
                "caption": {"text": "Hello Threads"},
                "video_versions": [
                  {"url": "https://cdn.example/low.mp4", "width": 360, "height": 640},
                  {"url": "https://cdn.example/hd.mp4", "width": 720, "height": 1280}
                ]
              }
            }]
          }]]
        }
        </script>
        </body></html>"#;

        let parsed = parse_threads_html(html, Some("DgVwcamjwp2"));
        assert_eq!(
            parsed.media,
            vec![ThreadsMedia::Video("https://cdn.example/hd.mp4".to_string())]
        );
        assert_eq!(parsed.caption.as_deref(), Some("Hello Threads"));
    }

    #[test]
    fn parses_mixed_carousel_from_sjs() {
        let html = r#"
        <script type="application/json" data-sjs>
        {
          "post": {
            "code": "ABC123",
            "carousel_media": [
              {"image_versions2": {"candidates": [{"url": "https://cdn.example/1.jpg", "width": 1080, "height": 1350}]}},
              {"video_versions": [{"url": "https://cdn.example/2.mp4", "width": 720, "height": 1280}]}
            ]
          }
        }
        </script>"#;

        let parsed = parse_threads_html(html, Some("ABC123"));
        assert_eq!(
            parsed.media,
            vec![
                ThreadsMedia::Photo("https://cdn.example/1.jpg".to_string()),
                ThreadsMedia::Video("https://cdn.example/2.mp4".to_string()),
            ]
        );
    }

    #[test]
    fn falls_back_to_og_video_meta_tag() {
        let html = r#"
        <html><head>
        <meta property="og:video" content="https://cdn.example/vid.mp4?a=1&amp;b=2" />
        <meta property="og:image" content="https://cdn.example/thumb.jpg" />
        </head></html>"#;

        let parsed = parse_threads_html(html, Some("MISSING"));
        assert_eq!(
            parsed.media,
            vec![ThreadsMedia::Video(
                "https://cdn.example/vid.mp4?a=1&b=2".to_string()
            )]
        );
    }
}
