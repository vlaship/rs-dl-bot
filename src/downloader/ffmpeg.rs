//! ffprobe / ffmpeg helpers for dimensions, codec, and faststart.

use super::DownloadError;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const TOOL_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone)]
pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub vcodec: String,
    pub acodec: String,
}

pub async fn probe(ffprobe: &Path, file: &Path) -> Result<ProbeInfo, DownloadError> {
    let mut cmd = Command::new(ffprobe);
    cmd.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_streams",
        "-show_format",
    ])
    .arg(file)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    let out = timeout(TOOL_TIMEOUT, cmd.output())
        .await
        .map_err(|_| DownloadError::Timeout)?
        .map_err(|e| DownloadError::Tool(e.to_string()))?;
    if !out.status.success() {
        return Err(DownloadError::Tool(
            String::from_utf8_lossy(&out.stderr).into(),
        ));
    }
    parse_probe(&serde_json::from_slice(&out.stdout)?)
}

fn stream_rotation(video: &Value) -> Option<f64> {
    if let Some(tags) = video.get("tags") {
        if let Some(r) = tags
            .get("rotate")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
        {
            return Some(r);
        }
        if let Some(r) = tags.get("rotate").and_then(|v| v.as_f64()) {
            return Some(r);
        }
    }
    if let Some(side) = video.get("side_data_list").and_then(|s| s.as_array()) {
        for sd in side {
            if let Some(r) = sd.get("rotation").and_then(|v| v.as_f64()) {
                return Some(r);
            }
        }
    }
    None
}

pub fn parse_probe(v: &Value) -> Result<ProbeInfo, DownloadError> {
    let streams = v
        .get("streams")
        .and_then(|s| s.as_array())
        .ok_or_else(|| DownloadError::Other("no streams".into()))?;
    let video = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"))
        .ok_or_else(|| DownloadError::Other("no video stream".into()))?;

    let mut width = video.get("width").and_then(|w| w.as_u64()).unwrap_or(0) as u32;
    let mut height = video.get("height").and_then(|h| h.as_u64()).unwrap_or(0) as u32;
    if let Some(rot) = stream_rotation(video) {
        let abs = rot.abs() as i32;
        if abs == 90 || abs == 270 {
            std::mem::swap(&mut width, &mut height);
        }
    }

    let vcodec = video
        .get("codec_name")
        .and_then(|c| c.as_str())
        .unwrap_or("unknown")
        .to_string();
    let acodec = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("audio"))
        .and_then(|s| s.get("codec_name").and_then(|c| c.as_str()))
        .unwrap_or("")
        .to_string();
    let duration = v
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            video
                .get("duration")
                .and_then(|d| d.as_str())
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(0.0);

    Ok(ProbeInfo {
        width,
        height,
        duration,
        vcodec,
        acodec,
    })
}

fn is_h264_family(vcodec: &str) -> bool {
    let c = vcodec.to_ascii_lowercase();
    c.contains("h264") || c.contains("avc")
}

fn is_hevc(vcodec: &str) -> bool {
    let c = vcodec.to_ascii_lowercase();
    c.contains("hevc") || c.contains("h265") || c.contains("hev1") || c.contains("hvc1")
}

fn needs_video_transcode(vcodec: &str) -> bool {
    !is_h264_family(vcodec) && !is_hevc(vcodec)
}

fn is_aac(acodec: &str) -> bool {
    if acodec.is_empty() {
        return true;
    }
    let c = acodec.to_ascii_lowercase();
    c.contains("aac") || c.contains("mp4a")
}

/// Remux with faststart; transcode non-H.264/HEVC video and/or non-AAC audio for iOS Telegram.
pub async fn finalize_video(
    ffmpeg: &Path,
    ffprobe: &Path,
    file: &Path,
) -> Result<(PathBuf, ProbeInfo), DownloadError> {
    let probed = probe(ffprobe, file).await?;
    let video_xcode = needs_video_transcode(&probed.vcodec);
    let audio_xcode = !is_aac(&probed.acodec);

    let out = if video_xcode {
        file.with_extension("h264.mp4")
    } else if audio_xcode {
        file.with_extension("aac.mp4")
    } else {
        file.with_extension("faststart.mp4")
    };

    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-y").arg("-i").arg(file).kill_on_drop(true);
    if video_xcode {
        cmd.args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ]);
    } else if audio_xcode {
        cmd.args([
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ]);
    } else {
        cmd.args(["-c", "copy", "-movflags", "+faststart"]);
    }
    // Never pipe stderr without draining it — ffmpeg will deadlock the OS pipe.
    cmd.arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let status = timeout(TOOL_TIMEOUT, cmd.status())
        .await
        .map_err(|_| DownloadError::Timeout)?
        .map_err(|e| DownloadError::Tool(e.to_string()))?;

    if status.success() && out.is_file() {
        let _ = std::fs::remove_file(file);
        let probed2 = probe(ffprobe, &out).await.unwrap_or(probed);
        Ok((out, probed2))
    } else {
        Ok((file.to_path_buf(), probed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn swaps_dimensions_for_90_degree_rotate_tag() {
        let v = json!({
            "streams": [{
                "codec_type": "video",
                "codec_name": "h264",
                "width": 1920,
                "height": 1080,
                "tags": { "rotate": "90" }
            }, {
                "codec_type": "audio",
                "codec_name": "aac"
            }],
            "format": { "duration": "12.5" }
        });
        let p = parse_probe(&v).unwrap();
        assert_eq!(p.width, 1080);
        assert_eq!(p.height, 1920);
        assert_eq!(p.acodec, "aac");
    }

    #[test]
    fn swaps_dimensions_for_side_data_rotation() {
        let v = json!({
            "streams": [{
                "codec_type": "video",
                "codec_name": "h264",
                "width": 1280,
                "height": 720,
                "side_data_list": [{ "rotation": -90.0 }]
            }],
            "format": { "duration": "1.0" }
        });
        let p = parse_probe(&v).unwrap();
        assert_eq!(p.width, 720);
        assert_eq!(p.height, 1280);
    }
}
