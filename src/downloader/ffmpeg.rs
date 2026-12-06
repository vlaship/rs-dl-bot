//! ffprobe / ffmpeg helpers for dimensions, codec, and faststart.

use super::{DownloadError, run_tool};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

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
        "error",
        "-print_format",
        "json",
        "-show_streams",
        "-show_format",
    ])
    .arg(file);

    let out = run_tool(cmd, TOOL_TIMEOUT, "ffprobe").await?;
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

fn scale_filter(width: u32, height: u32, max_short_side: Option<u32>) -> Option<String> {
    let max = max_short_side?;
    if width == 0 || height == 0 || width.min(height) <= max {
        return None;
    }
    if width <= height {
        Some(format!("scale={max}:-2"))
    } else {
        Some(format!("scale=-2:{max}"))
    }
}

/// Remux with faststart; transcode non-H.264/HEVC video and/or non-AAC audio for iOS Telegram.
pub async fn finalize_video(
    ffmpeg: &Path,
    ffprobe: &Path,
    file: &Path,
    max_short_side: Option<u32>,
    timeout: Duration,
) -> Result<(PathBuf, ProbeInfo), DownloadError> {
    let probed = probe(ffprobe, file).await?;
    let video_xcode = needs_video_transcode(&probed.vcodec);
    let audio_xcode = !is_aac(&probed.acodec);
    let vf = video_xcode
        .then(|| scale_filter(probed.width, probed.height, max_short_side))
        .flatten();

    let out = if video_xcode {
        file.with_extension("h264.mp4")
    } else if audio_xcode {
        file.with_extension("aac.mp4")
    } else {
        file.with_extension("faststart.mp4")
    };

    tracing::info!(
        vcodec = %probed.vcodec,
        acodec = %probed.acodec,
        width = probed.width,
        height = probed.height,
        duration = probed.duration,
        video_xcode,
        audio_xcode,
        scale = vf.as_deref().unwrap_or("none"),
        "finalizing video"
    );

    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-nostdin").arg("-y").arg("-i").arg(file);
    if video_xcode {
        if let Some(ref vf) = vf {
            cmd.args(["-vf", vf]);
        }
        cmd.args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "23",
            "-pix_fmt",
            "yuv420p",
        ]);
        if audio_xcode {
            cmd.args(["-c:a", "aac", "-b:a", "128k"]);
        } else {
            cmd.args(["-c:a", "copy"]);
        }
        cmd.args(["-movflags", "+faststart"]);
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
    cmd.arg(&out);

    let res = run_tool(cmd, timeout, "ffmpeg").await?;

    if res.status.success() && out.is_file() {
        let _ = std::fs::remove_file(file);
        let probed2 = probe(ffprobe, &out).await.unwrap_or(probed);
        Ok((out, probed2))
    } else {
        tracing::warn!(
            status = ?res.status,
            stderr = %String::from_utf8_lossy(&res.stderr).trim(),
            "ffmpeg failed; keeping original file"
        );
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

    #[test]
    fn scale_filter_respects_orientation_and_limit() {
        assert_eq!(
            scale_filter(1080, 1920, Some(720)).as_deref(),
            Some("scale=720:-2")
        );
        assert_eq!(
            scale_filter(1920, 1080, Some(720)).as_deref(),
            Some("scale=-2:720")
        );
        assert_eq!(scale_filter(720, 1280, Some(720)), None);
        assert_eq!(scale_filter(1080, 1920, None), None);
    }
}
