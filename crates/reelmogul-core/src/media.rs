// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Native FFmpeg/FFprobe resolution, media probing, thumbnail extraction, and
//! deterministic procedural media generation for offline tests & Demo mode.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::error::CoreError;

/// High-level media category for an ingested asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
}

impl MediaKind {
    /// Returns the canonical database string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }

    /// Parses a stored database kind string.
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        match s {
            "image" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            "audio" => Ok(Self::Audio),
            other => Err(CoreError::InvalidInput(format!(
                "unknown media kind: {other}"
            ))),
        }
    }
}

/// Metadata extracted by probing an imported or generated media file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaProbe {
    pub kind: MediaKind,
    pub mime_type: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u32>,
    pub has_audio: bool,
}

/// Resolves the `ffmpeg` binary: env override → bundled sidecar → `PATH`.
pub fn resolve_ffmpeg() -> PathBuf {
    resolve_tool("REELMOGUL_FFMPEG_PATH", "ffmpeg")
}

/// Resolves the `ffprobe` binary: env override → bundled sidecar → `PATH`.
pub fn resolve_ffprobe() -> PathBuf {
    resolve_tool("REELMOGUL_FFPROBE_PATH", "ffprobe")
}

fn resolve_tool(env_var: &str, name: &str) -> PathBuf {
    if let Ok(val) = std::env::var(env_var) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sidecar_name = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        let candidate = dir.join(&sidecar_name);
        if candidate.is_file() {
            return candidate;
        }
    }

    PathBuf::from(name)
}

/// Maps a filename extension to `(MediaKind, mime_type)`.
pub fn infer_media_type(filename: &str) -> Option<(MediaKind, &'static str)> {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some((MediaKind::Image, "image/png")),
        "jpg" | "jpeg" => Some((MediaKind::Image, "image/jpeg")),
        "webp" => Some((MediaKind::Image, "image/webp")),
        "gif" => Some((MediaKind::Image, "image/gif")),
        "mp4" | "m4v" => Some((MediaKind::Video, "video/mp4")),
        "webm" => Some((MediaKind::Video, "video/webm")),
        "mov" => Some((MediaKind::Video, "video/quicktime")),
        "mkv" => Some((MediaKind::Video, "video/x-matroska")),
        "wav" => Some((MediaKind::Audio, "audio/wav")),
        "mp3" => Some((MediaKind::Audio, "audio/mpeg")),
        "aac" | "m4a" => Some((MediaKind::Audio, "audio/mp4")),
        "ogg" => Some((MediaKind::Audio, "audio/ogg")),
        "flac" => Some((MediaKind::Audio, "audio/flac")),
        _ => None,
    }
}

#[derive(Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Deserialize)]
struct FfprobeDisposition {
    #[serde(default)]
    attached_pic: i32,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<String>,
    channels: Option<u32>,
    sample_rate: Option<String>,
    disposition: Option<FfprobeDisposition>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    format_name: Option<String>,
}

/// Probes `path` via `ffprobe` to determine media kind, MIME type,
/// resolution, duration, and audio presence.
///
/// The kind comes from what ffprobe actually decodes, never from the filename
/// alone: `filename_hint` only disambiguates (e.g. picks `.mov` vs `.mp4`
/// MIME, or keeps a still-codec track in a video container a video). Files
/// ffprobe can't decode into a real picture or sound are rejected — note that
/// ffprobe's `image2` demuxer "succeeds" on arbitrary bytes named `*.png`
/// (0x0 stream), so dimensions and audio parameters are checked explicitly.
/// Without ffprobe nothing can be validated, so probing fails.
pub fn probe_media(path: &Path, filename_hint: &str) -> Result<MediaProbe, CoreError> {
    let inferred = infer_media_type(filename_hint);

    let output = Command::new(resolve_ffprobe())
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-i",
        ])
        .arg(path)
        .output();

    let output = match output {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(CoreError::MediaTool(format!(
                "ffprobe rejected media file: {}",
                stderr.trim()
            )));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(CoreError::MediaTool(format!(
                "ffprobe not found, so media can't be checked: {err}"
            )));
        }
        Err(err) => {
            return Err(CoreError::MediaTool(format!(
                "failed to launch ffprobe: {err}"
            )));
        }
    };

    let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout)?;
    let format_name = parsed
        .format
        .as_ref()
        .and_then(|f| f.format_name.as_deref())
        .unwrap_or("");
    let video_stream = parsed.streams.iter().find(|s| {
        s.codec_type.as_deref() == Some("video")
            && s.disposition.as_ref().is_none_or(|d| d.attached_pic == 0)
    });
    // Only an audio stream with real parameters counts (a raw-FLAC demuxer
    // will "find" a 0-channel stream in arbitrary bytes).
    let audio_stream = parsed.streams.iter().find(|s| {
        s.codec_type.as_deref() == Some("audio")
            && s.channels.unwrap_or(0) > 0
            && s.sample_rate
                .as_deref()
                .and_then(|r| r.parse::<u32>().ok())
                .unwrap_or(0)
                > 0
    });

    let width = video_stream.and_then(|s| s.width).filter(|w| *w > 0);
    let height = video_stream.and_then(|s| s.height).filter(|h| *h > 0);
    let duration_secs = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .or_else(|| video_stream.and_then(|s| s.duration.as_deref()))
        .or_else(|| audio_stream.and_then(|s| s.duration.as_deref()))
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 0.0);
    let duration_ms = duration_secs.map(|d| (d * 1000.0).round() as u32);

    let video_codec = video_stream.and_then(|s| s.codec_name.as_deref());
    let is_still_codec =
        video_codec.is_some_and(|c| matches!(c, "png" | "mjpeg" | "webp" | "bmp" | "gif"));
    // Single-image demuxers (`png_pipe`, `image2`, `gif`, ...) only ever hold a picture.
    let is_image_format =
        format_name.ends_with("_pipe") || matches!(format_name, "image2" | "gif" | "webp");
    let hinted_kind = inferred.map(|(k, _)| k);

    let kind = if video_stream.is_some() {
        if is_image_format || (is_still_codec && hinted_kind != Some(MediaKind::Video)) {
            MediaKind::Image
        } else {
            MediaKind::Video
        }
    } else if audio_stream.is_some() {
        MediaKind::Audio
    } else {
        return Err(CoreError::InvalidInput(format!(
            "unsupported or undecodable media file: {filename_hint}"
        )));
    };
    if matches!(kind, MediaKind::Image | MediaKind::Video) && (width.is_none() || height.is_none())
    {
        return Err(CoreError::InvalidInput(format!(
            "media file has no decodable picture: {filename_hint}"
        )));
    }

    let mime_type = match inferred {
        Some((k, m)) if k == kind => m,
        _ => content_mime(kind, format_name, video_codec),
    }
    .to_string();

    Ok(MediaProbe {
        kind,
        mime_type,
        width,
        height,
        duration_ms: if kind == MediaKind::Image {
            None
        } else {
            duration_ms
        },
        has_audio: audio_stream.is_some(),
    })
}

/// MIME type from decoded content, for files whose extension is missing or
/// doesn't match what they actually contain.
fn content_mime(kind: MediaKind, format_name: &str, video_codec: Option<&str>) -> &'static str {
    match kind {
        MediaKind::Image => match video_codec {
            Some("mjpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("gif") => "image/gif",
            Some("bmp") => "image/bmp",
            _ => "image/png",
        },
        MediaKind::Video => {
            if format_name.contains("webm") {
                "video/webm"
            } else {
                "video/mp4"
            }
        }
        MediaKind::Audio => match format_name {
            "mp3" => "audio/mpeg",
            "ogg" => "audio/ogg",
            "flac" => "audio/flac",
            f if f.contains("mp4") || f == "aac" => "audio/mp4",
            _ => "audio/wav",
        },
    }
}

/// Extracts a 480px-wide JPEG thumbnail for an image or video file via FFmpeg.
pub fn generate_thumbnail(src: &Path, dst: &Path) -> Result<(), CoreError> {
    let output = Command::new(resolve_ffmpeg())
        .args(["-y", "-v", "error", "-i"])
        .arg(src)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale='min(480,iw)':-2",
            "-q:v",
            "4",
        ])
        .arg(dst)
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;

    if !output.status.success() {
        return Err(CoreError::MediaTool(format!(
            "ffmpeg thumbnail failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Generates a deterministic H.264 + AAC MP4 test/demo clip (with `+faststart`
/// for clean Range seeking in WebKitGTK, WKWebView, WebView2, and Chromium).
pub fn generate_demo_video(
    dst: &Path,
    color_hex: &str,
    duration_secs: f32,
    freq_hz: u32,
) -> Result<(), CoreError> {
    let dur = duration_secs.clamp(0.5, 30.0);
    let freq = freq_hz.clamp(20, 20_000);
    let color_clean = sanitize_hex_color(color_hex);
    let video_src = format!("testsrc2=size=640x360:rate=24:duration={dur:.2}");
    let tint_filter = format!("drawbox=x=0:y=0:w=iw:h=44:color=0x{color_clean}@0.85:t=fill");
    let audio_src = format!("sine=frequency={freq}:sample_rate=44100:duration={dur:.2}");

    let output = Command::new(resolve_ffmpeg())
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", &video_src])
        .args(["-f", "lavfi", "-i", &audio_src])
        .args([
            "-vf",
            &tint_filter,
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
            "-shortest",
        ])
        .arg(dst)
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;

    if !output.status.success() {
        return Err(CoreError::MediaTool(format!(
            "ffmpeg demo video failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Parses `"16:9"` into a width/height ratio.
pub fn parse_aspect(aspect: &str) -> Option<f64> {
    let (w, h) = aspect.trim().split_once(':')?;
    let (w, h) = (w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?);
    (w > 0.0 && h > 0.0).then_some(w / h)
}

static CROP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Center-crops an image to `aspect` (e.g. `"16:9"`) when it is more than 2%
/// off, returning PNG bytes; `None` when it already fits or can't be read.
/// Used to give image-to-video models an opening frame of the shot's shape,
/// since they follow the frame's aspect.
pub fn crop_image_to_aspect(bytes: &[u8], aspect: &str) -> Result<Option<Vec<u8>>, CoreError> {
    let Some(target) = parse_aspect(aspect) else {
        return Ok(None);
    };
    let seq = CROP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir();
    let src = dir.join(format!("reelmogul-crop-{}-{seq}.img", std::process::id()));
    let dst = dir.join(format!("reelmogul-crop-{}-{seq}.png", std::process::id()));
    std::fs::write(&src, bytes)?;
    let result = (|| -> Result<Option<Vec<u8>>, CoreError> {
        let probe = probe_media(&src, "frame.png")?;
        let (Some(w), Some(h)) = (probe.width, probe.height) else {
            return Ok(None);
        };
        let current = f64::from(w) / f64::from(h);
        if (current / target - 1.0).abs() <= 0.02 {
            return Ok(None);
        }
        let (cw, ch) = if current > target {
            (((f64::from(h) * target) as u32) & !1, h & !1)
        } else {
            (w & !1, ((f64::from(w) / target) as u32) & !1)
        };
        let output = Command::new(resolve_ffmpeg())
            .args(["-v", "error", "-y", "-i"])
            .arg(&src)
            .args(["-vf", &format!("crop={cw}:{ch}"), "-frames:v", "1"])
            .arg(&dst)
            .output()
            .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;
        if !output.status.success() {
            return Err(CoreError::MediaTool(format!(
                "ffmpeg crop failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(Some(std::fs::read(&dst)?))
    })();
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&dst);
    result
}

/// The most one picture may weigh when it is sent to a service. Image
/// models hand back 2.7K PNGs of nine megabytes and more; three of those as
/// references overran a service's request limit (HTTP 413).
pub const WIRE_IMAGE_MAX_BYTES: usize = 1_500_000;

/// A copy of a picture small enough to send to a service, or `None` when
/// the picture already is.
///
/// The copy is a JPEG no longer than 2048 pixels on its long edge, which is
/// more than any model reads from a reference; if that still weighs too much
/// it is made smaller again. An error means the bytes could not be read as
/// a picture (the caller sends the original and lets the service say so).
pub fn fit_image_for_request(bytes: &[u8]) -> Result<Option<Vec<u8>>, CoreError> {
    if bytes.len() <= WIRE_IMAGE_MAX_BYTES {
        return Ok(None);
    }
    // Longest edge and JPEG quality (ffmpeg's -q:v, lower is finer). The
    // first that fits is used.
    const STEPS: [(u32, u32); 3] = [(2048, 3), (1536, 5), (1024, 8)];
    let seq = CROP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let src = std::env::temp_dir().join(format!("reelmogul-fit-{}-{seq}.img", std::process::id()));
    std::fs::write(&src, bytes)?;
    let result = (|| -> Result<Option<Vec<u8>>, CoreError> {
        let mut smallest: Option<Vec<u8>> = None;
        for (edge, quality) in STEPS {
            let scale = format!(
                "scale='min({edge},iw)':'min({edge},ih)':force_original_aspect_ratio=decrease"
            );
            let output = Command::new(resolve_ffmpeg())
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(&src)
                .args([
                    "-frames:v",
                    "1",
                    "-vf",
                    &scale,
                    "-q:v",
                    &quality.to_string(),
                ])
                .args([
                    "-pix_fmt",
                    "yuvj420p",
                    "-c:v",
                    "mjpeg",
                    "-f",
                    "image2pipe",
                    "pipe:1",
                ])
                .output()
                .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;
            if !output.status.success() || output.stdout.is_empty() {
                return Err(CoreError::MediaTool(format!(
                    "could not shrink the picture: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
            let fits = output.stdout.len() <= WIRE_IMAGE_MAX_BYTES;
            smallest = Some(output.stdout);
            if fits {
                break;
            }
        }
        Ok(smallest)
    })();
    let _ = std::fs::remove_file(&src);
    result
}

/// Generates a deterministic cinema still PNG via FFmpeg.
pub fn generate_demo_image(
    dst: &Path,
    color_hex: &str,
    width: u32,
    height: u32,
) -> Result<(), CoreError> {
    let w = width.clamp(64, 1920);
    let h = height.clamp(64, 1080);
    let color_clean = sanitize_hex_color(color_hex);
    let src = format!("color=c=0x{color_clean}:s={w}x{h}:d=0.1");
    let vf = "drawbox=x=iw*0.08:y=ih*0.12:w=iw*0.84:h=ih*0.76:color=white@0.18:t=3";

    let output = Command::new(resolve_ffmpeg())
        .args(["-y", "-v", "error", "-f", "lavfi", "-i", &src])
        .args(["-vf", vf, "-frames:v", "1"])
        .arg(dst)
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;

    if !output.status.success() {
        return Err(CoreError::MediaTool(format!(
            "ffmpeg demo image failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Generates a deterministic WAV audio clip via FFmpeg.
pub fn generate_demo_audio(dst: &Path, freq_hz: u32, duration_secs: f32) -> Result<(), CoreError> {
    let dur = duration_secs.clamp(0.5, 30.0);
    let freq = freq_hz.clamp(20, 20_000);
    let src = format!("sine=frequency={freq}:sample_rate=44100:duration={dur:.2}");

    let output = Command::new(resolve_ffmpeg())
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &src,
            "-c:a",
            "pcm_s16le",
        ])
        .arg(dst)
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;

    if !output.status.success() {
        return Err(CoreError::MediaTool(format!(
            "ffmpeg demo audio failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

fn sanitize_hex_color(input: &str) -> String {
    let stripped = input.trim().trim_start_matches('#');
    if stripped.len() == 6 && stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        stripped.to_ascii_lowercase()
    } else {
        "1f2937".to_string()
    }
}

#[cfg(test)]
mod crop_tests {
    use super::*;

    #[test]
    fn crops_opening_frames_to_the_shot_aspect() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("still.png");
        generate_demo_image(&p, "#0ea5e9", 1536, 1024).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        let cropped = crop_image_to_aspect(&bytes, "16:9")
            .unwrap()
            .expect("3:2 gets cropped");
        let out = dir.path().join("out.png");
        std::fs::write(&out, &cropped).unwrap();
        let probe = probe_media(&out, "out.png").unwrap();
        let (w, h) = (probe.width.unwrap(), probe.height.unwrap());
        assert!(
            (f64::from(w) / f64::from(h) - 16.0 / 9.0).abs() < 0.01,
            "{w}x{h}"
        );
        assert_eq!(h, 864);

        generate_demo_image(&p, "#0ea5e9", 1280, 720).unwrap();
        let fits = std::fs::read(&p).unwrap();
        assert!(crop_image_to_aspect(&fits, "16:9").unwrap().is_none());
        assert!(crop_image_to_aspect(&fits, "").unwrap().is_none());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A multi-megabyte PNG the size image models return (noise does not
    /// compress).
    pub(crate) fn huge_png(dst: &Path) {
        let out = Command::new(resolve_ffmpeg())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=s=2720x1530,noise=alls=40:allf=t")
            .args(["-frames:v", "1"])
            .arg(dst)
            .output()
            .expect("ffmpeg runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Reproduces the 2026-12-22 Venice render: nine-megabyte reference
    /// PNGs went out as they were, and every request carrying three of them
    /// came back HTTP 413.
    #[test]
    fn oversize_pictures_are_shrunk_for_the_wire() {
        let dir = TempDir::new().expect("temp dir");
        let big = dir.path().join("big.png");
        huge_png(&big);
        let bytes = std::fs::read(&big).expect("read");
        assert!(bytes.len() > 3 * WIRE_IMAGE_MAX_BYTES, "{}", bytes.len());

        let small = fit_image_for_request(&bytes)
            .expect("fit")
            .expect("a big picture is shrunk");
        assert!(small.len() <= WIRE_IMAGE_MAX_BYTES, "{}", small.len());
        assert_eq!(&small[..3], &[0xFF, 0xD8, 0xFF], "a JPEG");
        let out = dir.path().join("small.jpg");
        std::fs::write(&out, &small).expect("write");
        let probe = probe_media(&out, "small.jpg").expect("probe");
        let (w, h) = (probe.width.expect("w"), probe.height.expect("h"));
        assert!(w <= 2048 && h <= 2048, "{w}x{h}");
        // Same shape as it went in.
        assert!((f64::from(w) / f64::from(h) - 2720.0 / 1530.0).abs() < 0.01);

        // A picture that already fits is left alone.
        let fine = dir.path().join("fine.png");
        generate_demo_image(&fine, "#336699", 640, 360).expect("demo image");
        let fine_bytes = std::fs::read(&fine).expect("read");
        assert!(fit_image_for_request(&fine_bytes).expect("fit").is_none());
        // And something that is not a picture is not an error to trip on.
        assert!(
            fit_image_for_request(&vec![7u8; WIRE_IMAGE_MAX_BYTES + 1]).is_err(),
            "unreadable bytes say so; the caller sends the original"
        );
    }

    #[test]
    fn infers_media_types_from_extensions() {
        assert_eq!(
            infer_media_type("still.PNG"),
            Some((MediaKind::Image, "image/png"))
        );
        assert_eq!(
            infer_media_type("take_01.mp4"),
            Some((MediaKind::Video, "video/mp4"))
        );
        assert_eq!(
            infer_media_type("dialogue.wav"),
            Some((MediaKind::Audio, "audio/wav"))
        );
        assert_eq!(infer_media_type("notes.txt"), None);
    }

    #[test]
    fn generates_and_probes_demo_video_and_thumbnail() {
        let dir = TempDir::new().expect("temp dir");
        let mp4 = dir.path().join("demo.mp4");
        generate_demo_video(&mp4, "#f59e0b", 1.5, 440).expect("generate demo video");

        let probe = probe_media(&mp4, "demo.mp4").expect("probe demo video");
        assert_eq!(probe.kind, MediaKind::Video);
        assert_eq!(probe.mime_type, "video/mp4");
        assert_eq!(probe.width, Some(640));
        assert_eq!(probe.height, Some(360));
        assert!(probe.has_audio);
        assert!(probe.duration_ms.unwrap_or(0) >= 1200);

        let thumb = dir.path().join("thumb.jpg");
        generate_thumbnail(&mp4, &thumb).expect("generate thumbnail");
        let thumb_probe = probe_media(&thumb, "thumb.jpg").expect("probe thumb");
        assert_eq!(thumb_probe.kind, MediaKind::Image);
        assert_eq!(thumb_probe.width, Some(480));
    }

    #[test]
    fn generates_and_probes_demo_image_and_audio() {
        let dir = TempDir::new().expect("temp dir");
        let png = dir.path().join("still.png");
        generate_demo_image(&png, "#1e293b", 640, 360).expect("demo image");
        let img_probe = probe_media(&png, "still.png").expect("probe image");
        assert_eq!(img_probe.kind, MediaKind::Image);
        assert_eq!(img_probe.width, Some(640));
        assert_eq!(img_probe.height, Some(360));

        let wav = dir.path().join("line.wav");
        generate_demo_audio(&wav, 330, 1.0).expect("demo audio");
        let aud_probe = probe_media(&wav, "line.wav").expect("probe audio");
        assert_eq!(aud_probe.kind, MediaKind::Audio);
        assert!(aud_probe.has_audio);
    }

    #[test]
    fn probe_rejects_undecodable_bytes_whatever_the_extension() {
        let dir = TempDir::new().expect("temp dir");
        // ffprobe's image2/flac demuxers "succeed" on junk named by extension.
        for name in [
            "junk.png",
            "junk.jpg",
            "junk.webp",
            "junk.flac",
            "junk.wav",
            "junk.mp4",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"definitely not a png").unwrap();
            assert!(probe_media(&path, name).is_err(), "{name} must be rejected");
        }
    }

    #[test]
    fn probe_kind_follows_content_not_extension() {
        let dir = TempDir::new().expect("temp dir");
        let wav = dir.path().join("line.wav");
        generate_demo_audio(&wav, 330, 1.0).expect("demo audio");
        let p = probe_media(&wav, "mislabeled.png").expect("probe wav named png");
        assert_eq!(p.kind, MediaKind::Audio);
        assert_eq!(p.mime_type, "audio/wav");

        let png = dir.path().join("still.png");
        generate_demo_image(&png, "#1e293b", 128, 96).expect("demo image");
        let p = probe_media(&png, "mislabeled.mp4").expect("probe png named mp4");
        assert_eq!(p.kind, MediaKind::Image);
        assert_eq!(p.mime_type, "image/png");
        assert_eq!((p.width, p.height), (Some(128), Some(96)));
    }
}
