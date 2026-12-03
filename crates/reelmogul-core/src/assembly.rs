// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Deterministic FFmpeg media assembly: Animatic preview compiler (Phase 4)
//! and Master Timeline Assembler (Phase 5).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::params;

use crate::error::CoreError;
use crate::media;
use crate::project::MediaAsset;
use crate::storage::{StudioStore, next_staging_path, unix_millis};

/// Single shot input into the deterministic FFmpeg Animatic compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimaticShotInput {
    pub image_path: PathBuf,
    pub duration_ms: u32,
}

/// Maximum shot count accepted in a single FFmpeg animatic filter graph.
pub const MAX_ANIMATIC_SHOTS: usize = 200;

struct TempFileGuard(Vec<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

/// Validates an animatic render plan before invoking FFmpeg.
pub fn validate_animatic_plan(
    shots: &[AnimaticShotInput],
    width: u32,
    height: u32,
    fps: u32,
) -> Result<u64, CoreError> {
    if shots.is_empty() {
        return Err(CoreError::InvalidInput(
            "cannot render animatic with zero shots".to_string(),
        ));
    }
    if shots.len() > MAX_ANIMATIC_SHOTS {
        return Err(CoreError::InvalidInput(format!(
            "animatic supports at most {MAX_ANIMATIC_SHOTS} shots (got {})",
            shots.len()
        )));
    }
    if width < 160 || height < 90 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(CoreError::InvalidInput(format!(
            "animatic dimensions must be even and >= 160x90 (got {width}x{height})"
        )));
    }
    if !(1..=60).contains(&fps) {
        return Err(CoreError::InvalidInput(format!(
            "animatic fps must be between 1 and 60 (got {fps})"
        )));
    }

    let mut total_ms: u64 = 0;
    for (idx, shot) in shots.iter().enumerate() {
        if !(200..=60_000).contains(&shot.duration_ms) {
            return Err(CoreError::InvalidInput(format!(
                "shot {} duration_ms {} out of valid range (200..=60000)",
                idx + 1,
                shot.duration_ms
            )));
        }
        if !shot.image_path.is_file() {
            return Err(CoreError::NotFound(format!(
                "animatic shot {} image missing: {}",
                idx + 1,
                shot.image_path.display()
            )));
        }
        total_ms = total_ms.saturating_add(u64::from(shot.duration_ms));
    }
    Ok(total_ms)
}

/// Compiles an ordered sequence of still images + rational durations into a
/// single `+faststart` H.264/AAC MP4 animatic via FFmpeg.
pub fn compile_animatic_mp4(
    shots: &[AnimaticShotInput],
    width: u32,
    height: u32,
    fps: u32,
    dst: &Path,
) -> Result<(), CoreError> {
    let total_ms = validate_animatic_plan(shots, width, height, fps)?;
    let total_secs = (total_ms as f64) / 1000.0;

    let mut cmd = Command::new(media::resolve_ffmpeg());
    cmd.args(["-y", "-v", "error"]);

    for shot in shots {
        let dur_s = format!("{:.3}", f64::from(shot.duration_ms) / 1000.0);
        cmd.args(["-loop", "1", "-t", &dur_s, "-i"])
            .arg(&shot.image_path);
    }

    // Add a clean silent stereo audio stream so WebKitGTK/Chromium <video> always gets valid A/V tracks.
    let audio_idx = shots.len();
    let audio_dur = format!("{total_secs:.3}");
    cmd.args([
        "-f",
        "lavfi",
        "-t",
        &audio_dur,
        "-i",
        "anullsrc=r=44100:cl=stereo",
    ]);

    let mut filter_parts = Vec::with_capacity(shots.len() + 1);
    let mut concat_inputs = String::new();
    for i in 0..shots.len() {
        filter_parts.push(format!(
            "[{i}:v]scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,fps={fps},format=yuv420p[v{i}]"
        ));
        concat_inputs.push_str(&format!("[v{i}]"));
    }
    filter_parts.push(format!(
        "{concat_inputs}concat=n={}:v=1:a=0[vout]",
        shots.len()
    ));
    let filter_complex = filter_parts.join(";");

    cmd.args([
        "-filter_complex",
        &filter_complex,
        "-map",
        "[vout]",
        "-map",
        &format!("{audio_idx}:a"),
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-preset",
        "ultrafast",
        "-crf",
        "26",
        "-c:a",
        "aac",
        "-b:a",
        "96k",
        "-movflags",
        "+faststart",
        "-shortest",
    ])
    .arg(dst);

    let output = cmd
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to launch ffmpeg for animatic: {e}")))?;
    if !output.status.success() {
        return Err(CoreError::MediaTool(format!(
            "ffmpeg animatic compile failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

impl StudioStore {
    /// Compiles a Video's ordered storyboard shots into a playable H.264/AAC
    /// Animatic MP4 in the CAS and attaches it to `videos.animatic_asset_id`.
    pub fn render_video_animatic(&self, video_id: &str) -> Result<MediaAsset, CoreError> {
        let detail = self.get_video_detail(video_id)?;
        if detail.shots.is_empty() {
            return Err(CoreError::InvalidInput(
                "extract or add at least one shot before rendering an animatic".to_string(),
            ));
        }

        let width = (detail.video.width.clamp(320, 1920) / 2) * 2;
        let height = (detail.video.height.clamp(180, 1080) / 2) * 2;
        let fps = (detail.video.fps_num / detail.video.fps_den.max(1)).clamp(12, 60);

        let palette = [
            "#f59e0b", "#0ea5e9", "#8b5cf6", "#10b981", "#ec4899", "#ef4444",
        ];
        let mut temp_guard = TempFileGuard(Vec::new());
        let mut inputs: Vec<AnimaticShotInput> = Vec::with_capacity(detail.shots.len());

        for (idx, shot) in detail.shots.iter().enumerate() {
            let img_path = if let Some(ref sha) = shot.still_blob_sha256 {
                self.cas.blob_path(sha)?
            } else {
                let slate = next_staging_path(&self.data_dir, "animatic-slate", "png");
                temp_guard.0.push(slate.clone());
                media::generate_demo_image(&slate, palette[idx % palette.len()], width, height)?;
                slate
            };
            inputs.push(AnimaticShotInput {
                image_path: img_path,
                duration_ms: shot.duration_ms,
            });
        }

        let out_mp4 = next_staging_path(&self.data_dir, "animatic", "mp4");
        temp_guard.0.push(out_mp4.clone());
        compile_animatic_mp4(&inputs, width, height, fps, &out_mp4)?;

        let slug: String = detail
            .video
            .title
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let clean_slug = slug.trim_matches('-');
        let display_name = if clean_slug.is_empty() {
            "animatic.mp4".to_string()
        } else {
            format!("{clean_slug}-animatic.mp4")
        };

        let provenance = serde_json::json!({
            "kind": "animatic",
            "video_id": video_id,
            "shot_count": detail.shots.len(),
        })
        .to_string();

        let asset = self.import_media_file_as(
            &out_mp4,
            &display_name,
            Some(&detail.video.project_id),
            "assembled",
            &provenance,
        )?;
        drop(temp_guard);

        let now_str = unix_millis().to_string();
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let updated = conn.execute(
            "UPDATE videos SET animatic_asset_id = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![video_id, asset.id, now_str],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!("video {video_id}")));
        }
        Ok(asset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::production::CreateVideoRequest;
    use tempfile::TempDir;

    #[test]
    fn validates_animatic_render_plan_bounds() {
        assert!(validate_animatic_plan(&[], 640, 360, 24).is_err());
        let fake = AnimaticShotInput {
            image_path: PathBuf::from("/nonexistent/file.png"),
            duration_ms: 2000,
        };
        assert!(validate_animatic_plan(std::slice::from_ref(&fake), 641, 360, 24).is_err());
        assert!(validate_animatic_plan(&[fake], 640, 360, 24).is_err());
    }

    #[test]
    fn renders_three_shot_animatic_mp4_verified_by_ffprobe() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        let proj = store.create_project("Frontier Station").expect("project");

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Ep 1 Animatic".to_string(),
                synopsis: String::new(),
                script_text: "INT. BRIDGE - NIGHT\n\nAmber light sweeps across the deck.\n\nMARA\nCheck the beacon.\n\nEXT. AIRLOCK - NIGHT\n\nThe steel hatch shudders.".to_string(),
            })
            .expect("video");
        let breakdown = store
            .analyze_and_populate_video(&video.id, true)
            .expect("breakdown");
        assert_eq!(breakdown.detail.shots.len(), 3);

        // Give shot 1 a real storyboard still; leave shots 2-3 to use slate fallbacks
        let still_tmp = dir.path().join("shot1.png");
        media::generate_demo_image(&still_tmp, "#f59e0b", 640, 360).expect("still");
        let still_asset = store
            .import_media_file(&still_tmp, Some(&proj.id), "generated", "{}")
            .expect("import still");
        store
            .set_shot_still(&breakdown.detail.shots[0].id, &still_asset.id)
            .expect("set still");

        let animatic = store
            .render_video_animatic(&video.id)
            .expect("render animatic");
        assert_eq!(animatic.mime_type, "video/mp4");
        assert_eq!(animatic.width, Some(640));
        assert_eq!(animatic.height, Some(360));
        let dur_ms = animatic.duration_ms.expect("animatic duration");
        assert!(dur_ms >= 5_000, "expected >= 5s animatic, got {dur_ms}ms");

        let guide = store.get_production_guide(&proj.id).expect("guide");
        assert!(
            guide
                .steps
                .iter()
                .any(|s| s.id == "animatic" && s.status == "complete")
        );
    }
}
