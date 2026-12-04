//! Startup checks for external binaries required by the downloader.

use crate::config::Config;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStatus {
    pub name: &'static str,
    pub path: PathBuf,
    pub ok: bool,
    pub detail: String,
}

async fn probe(name: &'static str, path: &Path, args: &[&str]) -> ToolStatus {
    let mut cmd = Command::new(path);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match cmd.output().await {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let line = stdout.lines().next().unwrap_or("ok").trim().to_string();
            ToolStatus {
                name,
                path: path.to_path_buf(),
                ok: true,
                detail: line,
            }
        }
        Ok(out) => ToolStatus {
            name,
            path: path.to_path_buf(),
            ok: false,
            detail: format!("exit {}", out.status),
        },
        Err(e) => ToolStatus {
            name,
            path: path.to_path_buf(),
            ok: false,
            detail: e.to_string(),
        },
    }
}

pub async fn check_required_tools(cfg: &Config) -> Vec<ToolStatus> {
    vec![
        probe("yt-dlp", &cfg.ytdlp_path, &["--version"]).await,
        probe("gallery-dl", &cfg.gallery_dl_path, &["--version"]).await,
        probe("ffmpeg", &cfg.ffmpeg_path, &["-version"]).await,
        probe("ffprobe", &cfg.ffprobe_path, &["-version"]).await,
    ]
}

pub fn all_ok(statuses: &[ToolStatus]) -> bool {
    statuses.iter().all(|s| s.ok)
}
