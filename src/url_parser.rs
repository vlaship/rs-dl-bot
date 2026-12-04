//! Find, normalize, and classify media URLs in chat messages.

use regex::Regex;
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Instagram,
    Threads,
    Twitter,
    TikTok,
    YouTube,
    RuTube,
    Vk,
    Reddit,
    LinkedIn,
    Pinterest,
    Dzen,
    Ok,
    Twitch,
    Other,
}

impl Platform {
    /// Lowercase platform name for structured logging.
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Instagram => "instagram",
            Platform::Threads => "threads",
            Platform::Twitter => "twitter",
            Platform::TikTok => "tiktok",
            Platform::YouTube => "youtube",
            Platform::RuTube => "rutube",
            Platform::Vk => "vk",
            Platform::Reddit => "reddit",
            Platform::LinkedIn => "linkedin",
            Platform::Pinterest => "pinterest",
            Platform::Dzen => "dzen",
            Platform::Ok => "ok",
            Platform::Twitch => "twitch",
            Platform::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub original: String,
    pub normalized: String,
    pub platform: Platform,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"https?://[^\s<>"')\]]+"#).expect("url regex"))
}

const TRACKER_PARAMS: &[&str] = &[
    "igsh",
    "igshid",
    "si",
    "feature",
    "fbclid",
    "gclid",
    "mc_cid",
    "mc_eid",
    "trackingid",
    "lipi",
    "licu",
    "rcm",
    "xmt",
    "slof",
];

fn is_tracker_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    TRACKER_PARAMS.contains(&lower.as_str()) || lower.starts_with("utm_")
}

fn host_of(u: &Url) -> String {
    u.host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_ascii_lowercase()
}

pub fn classify_platform(url: &Url) -> Option<Platform> {
    let host = host_of(url);
    let path = url.path().to_ascii_lowercase();

    let platform = match host.as_str() {
        "instagram.com" | "instagr.am" | "m.instagram.com" | "kkinstagram.com" => Platform::Instagram,
        "threads.net" | "threads.com" => Platform::Threads,
        "twitter.com"
        | "x.com"
        | "mobile.twitter.com"
        | "mobile.x.com"
        | "vxtwitter.com"
        | "fxtwitter.com"
        | "fixupx.com"
        | "fixvx.com" => Platform::Twitter,
        "tiktok.com" | "vm.tiktok.com" | "vt.tiktok.com" | "m.tiktok.com" => Platform::TikTok,
        "youtube.com"
        | "youtu.be"
        | "m.youtube.com"
        | "music.youtube.com"
        | "youtube-nocookie.com" => Platform::YouTube,
        "rutube.ru" | "m.rutube.ru" => Platform::RuTube,
        "vk.com" | "vk.ru" | "vkvideo.ru" | "m.vk.com" | "m.vk.ru" | "m.vkvideo.ru" => {
            Platform::Vk
        }
        "reddit.com"
        | "old.reddit.com"
        | "new.reddit.com"
        | "m.reddit.com"
        | "redd.it"
        | "i.redd.it"
        | "v.redd.it" => Platform::Reddit,
        "linkedin.com" | "lnkd.in" => Platform::LinkedIn,
        "pin.it" => Platform::Pinterest,
        "dzen.ru" | "m.dzen.ru" | "zen.yandex.ru" => Platform::Dzen,
        "ok.ru" | "m.ok.ru" | "odnoklassniki.ru" => Platform::Ok,
        "twitch.tv" | "clips.twitch.tv" => Platform::Twitch,
        h if h == "pinterest.com" || h.ends_with(".pinterest.com") => Platform::Pinterest,
        _ => return None,
    };

    if path.is_empty() || path == "/" {
        return None;
    }

    match platform {
        Platform::YouTube => {
            if host == "youtu.be" {
                return Some(platform);
            }
            if path.contains("/watch")
                || path.contains("/shorts/")
                || path.contains("/live/")
                || path.contains("/embed/")
                || path.contains("/v/")
            {
                Some(platform)
            } else {
                None
            }
        }
        Platform::Twitter => {
            if path.contains("/status/") {
                Some(platform)
            } else {
                None
            }
        }
        Platform::Instagram => {
            if path.contains("/p/")
                || path.contains("/reel/")
                || path.contains("/reels/")
                || path.contains("/tv/")
                || path.contains("/stories/")
                || path.contains("/share/")
            {
                Some(platform)
            } else {
                None
            }
        }
        Platform::Threads => {
            if path.contains("/post/") || path.contains("/share/") || path.starts_with("/t/") {
                Some(platform)
            } else {
                None
            }
        }
        Platform::Reddit => {
            // Short links and direct media hosts are always media.
            if matches!(host.as_str(), "redd.it" | "i.redd.it" | "v.redd.it") {
                return Some(platform);
            }
            if path.contains("/comments/")
                || path.contains("/gallery/")
                || path.contains("/s/")
                || path.starts_with("/video/")
            {
                Some(platform)
            } else {
                None
            }
        }
        Platform::LinkedIn => {
            if host == "lnkd.in" {
                return Some(platform);
            }
            if path.contains("/posts/")
                || path.contains("/feed/update/")
                || path.contains("/pulse/")
                || path.contains("/video/")
                || path.contains("/embed/feed/update/")
            {
                Some(platform)
            } else {
                None
            }
        }
        _ => Some(platform),
    }
}

pub fn normalize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim_end_matches(['.', ',', ';', '!', '?', ')', ']', '"', '\'']);
    let mut url = Url::parse(trimmed).ok()?;

    url.set_fragment(None);

    if let Some(host) = url.host_str().map(|h| h.to_string()) {
        let bare = host.strip_prefix("www.").unwrap_or(&host);
        if bare.eq_ignore_ascii_case("fixupx.com")
            || bare.eq_ignore_ascii_case("fixvx.com")
            || bare.eq_ignore_ascii_case("vxtwitter.com")
            || bare.eq_ignore_ascii_case("fxtwitter.com")
        {
            let _ = url.set_host(Some("x.com"));
        } else if bare.eq_ignore_ascii_case("kkinstagram.com") {
            let _ = url.set_host(Some("instagram.com"));
        } else if host.starts_with("www.") {
            let _ = url.set_host(Some(bare));
        }
    }

    let platform = classify_platform(&url);
    match platform {
        Some(
            Platform::Instagram
            | Platform::Twitter
            | Platform::Threads
            | Platform::TikTok
            | Platform::Reddit
            | Platform::Pinterest,
        ) => {
            url.set_query(None);
        }
        Some(Platform::YouTube) => {
            let pairs: Vec<(String, String)> = url
                .query_pairs()
                .filter(|(k, _)| k == "v")
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            if pairs.is_empty() {
                url.set_query(None);
            } else {
                let mut ser = url::form_urlencoded::Serializer::new(String::new());
                for (k, v) in &pairs {
                    ser.append_pair(k, v);
                }
                url.set_query(Some(&ser.finish()));
            }
        }
        _ => {
            let pairs: Vec<(String, String)> = url
                .query_pairs()
                .filter(|(k, _)| !is_tracker_key(k))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();

            if pairs.is_empty() {
                url.set_query(None);
            } else {
                let mut ser = url::form_urlencoded::Serializer::new(String::new());
                for (k, v) in &pairs {
                    ser.append_pair(k, v);
                }
                url.set_query(Some(&ser.finish()));
            }
        }
    }

    Some(url.to_string())
}

/// Parse, normalize, and classify a single raw URL string.
pub fn parse_media_url(raw: &str) -> Option<ParsedUrl> {
    let original = raw.to_string();
    let normalized = normalize_url(&original)?;
    let url = Url::parse(&normalized).ok()?;
    let platform = classify_platform(&url)?;
    Some(ParsedUrl {
        original,
        normalized,
        platform,
    })
}

/// Extract supported media URLs from free-form message text.
pub fn extract_media_urls(text: &str) -> Vec<ParsedUrl> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for m in url_regex().find_iter(text) {
        let Some(parsed) = parse_media_url(m.as_str()) else {
            continue;
        };
        if !seen.insert(parsed.normalized.clone()) {
            continue;
        }
        out.push(parsed);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_all_urls_from_multiline_batch() {
        let text = "\
[2026-12-02 20:56] ■: https://www.instagram.com/reel/De6tbyoNfye/?hvrq=MTJqaHl2bmlmY21wZA==
[2026-12-02 20:57] ■: https://www.instagram.com/reel/Dftt6rZOQ_Z/?jplx=cmUyanRxNjVoMHZ4
[2026-12-02 20:57] ■: https://www.instagram.com/reel/Dga3PXgOMJS/?gwpx=MTBtaWxsZDIwcDB1eQ==
[2026-12-03 06:44] ■:
Forwarded from upuk star
https://vt.tiktok.com/ZSsqFfsub/
[2026-12-03 20:32] ■: https://www.instagram.com/reel/Dgd_qLpBzZu/?hvrq=YzNjcHltcjBxM2Z6";

        let urls = extract_media_urls(text);
        assert_eq!(urls.len(), 5);
        assert_eq!(urls[0].platform, Platform::Instagram);
        assert_eq!(urls[0].platform.as_str(), "instagram");
        assert_eq!(urls[1].platform, Platform::Instagram);
        assert_eq!(urls[2].platform, Platform::Instagram);
        assert_eq!(urls[3].platform, Platform::TikTok);
        assert_eq!(urls[3].platform.as_str(), "tiktok");
        assert_eq!(urls[4].platform, Platform::Instagram);
    }

    #[test]
    fn deduplicates_urls_with_tracker_params() {
        let text = "\
https://www.instagram.com/reel/De6tbyoNfye/?igsh=abc123
https://instagram.com/reel/De6tbyoNfye/?utm_source=ig_web_copy_link";

        let urls = extract_media_urls(text);
        assert_eq!(urls.len(), 1);
        assert_eq!(
            urls[0].normalized,
            "https://instagram.com/reel/De6tbyoNfye/"
        );
    }

    #[test]
    fn parse_media_url_filters_unsupported_domains() {
        assert!(parse_media_url("https://vt.tiktok.com/ZSsqFfsub/").is_some());
        assert!(parse_media_url("https://example.com/video/123").is_none());
    }

    #[test]
    fn parses_threads_share_links() {
        let parsed = parse_media_url("https://www.threads.com/share/BANcyH_n5a")
            .expect("threads share link should be parsed");
        assert_eq!(parsed.platform, Platform::Threads);
        assert_eq!(parsed.platform.as_str(), "threads");
    }

    #[test]
    fn parses_fixupx_and_fixvx_as_twitter() {
        let p1 = parse_media_url("https://fixupx.com/complaints_ru/status/2128180987410477297")
            .expect("fixupx should be parsed");
        assert_eq!(p1.platform, Platform::Twitter);
        assert_eq!(
            p1.normalized,
            "https://x.com/complaints_ru/status/2128180987410477297"
        );

        let p2 = parse_media_url("https://fixvx.com/tunguz/status/2011594536020250923?s=20")
            .expect("fixvx should be parsed");
        assert_eq!(p2.platform, Platform::Twitter);
        assert_eq!(
            p2.normalized,
            "https://x.com/tunguz/status/2011594536020250923"
        );

        let p3 = parse_media_url("https://vxtwitter.com/tunguz/status/2011594536020250923")
            .expect("vxtwitter should be parsed");
        assert_eq!(p3.platform, Platform::Twitter);
        assert_eq!(
            p3.normalized,
            "https://x.com/tunguz/status/2011594536020250923"
        );
    }

    #[test]
    fn parses_kkinstagram_as_instagram() {
        let parsed = parse_media_url("https://kkinstagram.com/p/DgcdB2jDxfF/")
            .expect("kkinstagram should be parsed");
        assert_eq!(parsed.platform, Platform::Instagram);
        assert_eq!(parsed.normalized, "https://instagram.com/p/DgcdB2jDxfF/");
    }

    #[test]
    fn cleans_tracking_query_params() {
        let ig = parse_media_url(
            "https://instagram.com/reel/De6tbyoNfye/?hvrq=MTJqaHl2bmlmY21wZA%3D%3D",
        )
        .unwrap();
        assert_eq!(ig.normalized, "https://instagram.com/reel/De6tbyoNfye/");

        let tt = parse_media_url(
            "https://tiktok.com/@ivan_otsimik/video/7710033317344677151?_r=1&_t=ZS-9BulPhyTTUO",
        )
        .unwrap();
        assert_eq!(
            tt.normalized,
            "https://tiktok.com/@ivan_otsimik/video/7710033317344677151"
        );

        let yt = parse_media_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=abc&pp=xyz")
            .unwrap();
        assert_eq!(yt.normalized, "https://youtube.com/watch?v=dQw4w9WgXcQ");
    }
}
