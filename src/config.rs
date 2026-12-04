//! Runtime configuration from environment / `.env`.

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Config {
    pub bot_token: String,
    pub bot_api_url: Option<String>,
    pub allowed_chats: HashSet<i64>,
    pub allowed_users: HashSet<u64>,
    pub db_path: PathBuf,
    pub cookies_dir: PathBuf,
    pub ru_proxy_url: Option<String>,
    pub default_proxy_url: Option<String>,
    pub pot_provider_url: Option<String>,
    pub max_duration: Duration,
    pub max_file_bytes: u64,
    pub download_timeout: Duration,
    pub concurrency: usize,
    pub auto_update_hours: Option<u64>,
    pub ytdlp_path: PathBuf,
    pub gallery_dl_path: PathBuf,
    pub ffmpeg_path: PathBuf,
    pub ffprobe_path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("missing required env var: {0}")]
    Missing(&'static str),
    #[error("invalid value for {key}: {message}")]
    Invalid { key: &'static str, message: String },
}

fn parse_i64_list(raw: &str) -> Result<HashSet<i64>, String> {
    let mut out = HashSet::new();
    for part in raw.split([',', ' ', ';']).filter(|s| !s.is_empty()) {
        let v: i64 = part
            .parse()
            .map_err(|_| format!("not an i64: {part}"))?;
        out.insert(v);
    }
    Ok(out)
}

fn parse_u64_list(raw: &str) -> Result<HashSet<u64>, String> {
    let mut out = HashSet::new();
    for part in raw.split([',', ' ', ';']).filter(|s| !s.is_empty()) {
        let v: u64 = part
            .parse()
            .map_err(|_| format!("not a u64: {part}"))?;
        out.insert(v);
    }
    Ok(out)
}

fn env_or<F>(get: &F, key: &str, default: &str) -> String
where
    F: Fn(&str) -> Option<String>,
{
    get(key)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Build config from an env lookup function.
pub fn from_env_map<F>(get: F) -> Result<Config, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let bot_token = get("BOT_TOKEN")
        .filter(|s| !s.is_empty())
        .ok_or(ConfigError::Missing("BOT_TOKEN"))?;

    let allowed_chats = match get("ALLOWED_CHATS") {
        Some(s) if !s.trim().is_empty() => parse_i64_list(&s).map_err(|message| {
            ConfigError::Invalid {
                key: "ALLOWED_CHATS",
                message,
            }
        })?,
        _ => HashSet::new(),
    };

    let allowed_users = match get("ALLOWED_USERS") {
        Some(s) if !s.trim().is_empty() => parse_u64_list(&s).map_err(|message| {
            ConfigError::Invalid {
                key: "ALLOWED_USERS",
                message,
            }
        })?,
        _ => HashSet::new(),
    };

    let bot_api_url = get("BOT_API_URL").filter(|s| !s.is_empty());
    let ru_proxy_url = get("RU_PROXY_URL").filter(|s| !s.is_empty());
    let default_proxy_url = get("DEFAULT_PROXY_URL").filter(|s| !s.is_empty());
    let pot_provider_url = get("POT_PROVIDER_URL").filter(|s| !s.is_empty());

    let db_path = PathBuf::from(env_or(&get, "DB_PATH", "data/bot.db"));
    let cookies_dir = PathBuf::from(env_or(&get, "COOKIES_DIR", "cookies"));

    let max_duration_secs: u64 = env_or(&get, "MAX_DURATION_SECS", "600")
        .parse()
        .map_err(|e| ConfigError::Invalid {
            key: "MAX_DURATION_SECS",
            message: format!("{e}"),
        })?;

    let default_mb = if bot_api_url.is_some() { "1800" } else { "49" };
    let max_file_mb: u64 = env_or(&get, "MAX_FILE_MB", default_mb)
        .parse()
        .map_err(|e| ConfigError::Invalid {
            key: "MAX_FILE_MB",
            message: format!("{e}"),
        })?;

    let download_timeout_secs: u64 = env_or(&get, "DOWNLOAD_TIMEOUT_SECS", "300")
        .parse()
        .map_err(|e| ConfigError::Invalid {
            key: "DOWNLOAD_TIMEOUT_SECS",
            message: format!("{e}"),
        })?;

    let concurrency: usize = env_or(&get, "CONCURRENCY", "2")
        .parse()
        .map_err(|e| ConfigError::Invalid {
            key: "CONCURRENCY",
            message: format!("{e}"),
        })?;

    let auto_update_hours = match get("AUTO_UPDATE_HOURS") {
        Some(s) if !s.trim().is_empty() => Some(s.parse().map_err(|e| ConfigError::Invalid {
            key: "AUTO_UPDATE_HOURS",
            message: format!("{e}"),
        })?),
        _ => None,
    };

    Ok(Config {
        bot_token,
        bot_api_url,
        allowed_chats,
        allowed_users,
        db_path,
        cookies_dir,
        ru_proxy_url,
        default_proxy_url,
        pot_provider_url,
        max_duration: Duration::from_secs(max_duration_secs),
        max_file_bytes: max_file_mb * 1024 * 1024,
        download_timeout: Duration::from_secs(download_timeout_secs),
        concurrency: concurrency.max(1),
        auto_update_hours,
        ytdlp_path: PathBuf::from(env_or(&get, "YTDLP_PATH", "yt-dlp")),
        gallery_dl_path: PathBuf::from(env_or(&get, "GALLERY_DL_PATH", "gallery-dl")),
        ffmpeg_path: PathBuf::from(env_or(&get, "FFMPEG_PATH", "ffmpeg")),
        ffprobe_path: PathBuf::from(env_or(&get, "FFPROBE_PATH", "ffprobe")),
    })
}

pub fn load() -> Result<Config, ConfigError> {
    let _ = dotenvy::dotenv();
    from_env_map(|k| env::var(k).ok())
}

impl Config {
    pub fn is_authorized(&self, chat_id: i64, user_id: Option<u64>) -> bool {
        if self.allowed_chats.is_empty() && self.allowed_users.is_empty() {
            return false;
        }
        if self.allowed_chats.contains(&chat_id) {
            return true;
        }
        if let Some(uid) = user_id {
            if self.allowed_users.contains(&uid) {
                return true;
            }
        }
        false
    }

    pub fn proxy_for_host(&self, host: &str) -> Option<&str> {
        let h = host.to_ascii_lowercase();
        let h = h.trim_start_matches("www.");
        let ru = h == "rutube.ru"
            || h == "m.rutube.ru"
            || h == "vk.com"
            || h == "vk.ru"
            || h == "vkvideo.ru"
            || h == "m.vk.com"
            || h == "m.vk.ru"
            || h == "m.vkvideo.ru"
            || h == "dzen.ru"
            || h == "m.dzen.ru"
            || h == "zen.yandex.ru"
            || h == "ok.ru"
            || h == "m.ok.ru"
            || h == "odnoklassniki.ru"
            || h.ends_with(".vk.com")
            || h.ends_with(".vk.ru")
            || h.ends_with(".vkvideo.ru")
            || h.ends_with(".rutube.ru");
        if ru {
            self.ru_proxy_url
                .as_deref()
                .or(self.default_proxy_url.as_deref())
        } else {
            self.default_proxy_url.as_deref()
        }
    }
}
