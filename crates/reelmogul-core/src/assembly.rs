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
use crate::production::Shot;
use crate::project::MediaAsset;
use crate::storage::{StudioStore, next_staging_path, unix_millis};
use crate::takes::{AssemblyConfig, Take, load_assembly};

/// Single shot input into the deterministic FFmpeg Animatic compiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimaticShotInput {
    pub image_path: PathBuf,
    pub duration_ms: u32,
}

/// Single shot input into the deterministic FFmpeg Master Timeline Assembler.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterShotInput {
    pub media_path: PathBuf,
    /// `true` for a video take MP4/WebM/MOV, `false` for a still image fallback.
    pub is_video: bool,
    pub duration_ms: u32,
    pub trim_in_ms: u32,
    /// How much of a video take is shown from `trim_in_ms`. When shorter
    /// than `duration_ms` the last frame shown is held for the rest.
    pub source_ms: u32,
    pub speech_path: Option<PathBuf>,
    /// Silence between the shot's start and the first word of `speech_path`.
    pub speech_lead_ms: u32,
    /// Length of the line in `speech_path`.
    pub speech_ms: u32,
    /// Mix the video take's own audio stream at this gain (dB). `Some` only
    /// for video inputs known to carry audio (joint-AV dialogue or ambience).
    pub take_audio_gain_db: Option<f64>,
}

/// Complete deterministic Master Timeline render plan.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterAssemblyPlan {
    pub shots: Vec<MasterShotInput>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// `"cut"` or `"crossfade"`.
    pub transition_kind: String,
    pub transition_ms: u32,
    pub dialogue_gain_db: f64,
    pub music_path: Option<PathBuf>,
    pub music_gain_db: f64,
    pub sfx_path: Option<PathBuf>,
    pub sfx_gain_db: f64,
}

/// Silence between a cut and the first word of a line.
pub const LINE_LEAD_MS: u32 = 200;
/// Silence after a line before the cut.
pub const LINE_TAIL_MS: u32 = 300;
/// Shortest shot given to a separately voiced line, however brief the line.
pub const MIN_LINE_SHOT_MS: u32 = 1500;
/// Least silence between one line ending and the next beginning.
pub const LINE_GAP_MS: u32 = 100;
const MIN_SHOT_MS: u32 = 200;
const MAX_SHOT_MS: u32 = 60_000;

/// What a selected video take contributes to a shot's timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSpan {
    pub duration_ms: u32,
    pub trim_in_ms: u32,
    pub trim_out_ms: Option<u32>,
    /// The take speaks the shot's line itself (joint sync).
    pub speaks: bool,
}

/// How one shot sits in the cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShotTiming {
    /// Length of the shot in the cut.
    pub duration_ms: u32,
    /// Where in the video take the shot starts.
    pub trim_in_ms: u32,
    /// How much of the take is shown from there: up to the editor's
    /// trim-out or the end of the take. The whole shot when nothing is held.
    pub source_ms: u32,
    /// Silence between the cut and the first word of a separately voiced
    /// line (0 when there is none).
    pub speech_lead_ms: u32,
    /// How long the last frame shown is held because the footage (to the
    /// trim-out or the take's end) ran out before the line did. Anything
    /// above 0 is a fault worth reshooting.
    pub held_ms: u32,
}

/// One separately voiced line on the master timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinePlacement {
    /// Where the line's shot starts in the cut.
    pub shot_start_ms: u64,
    /// Silence its shot gives it before the first word.
    pub lead_ms: u32,
    pub length_ms: u32,
}

/// When each line starts in the cut, in order.
///
/// A line starts after its shot's lead, but never before the previous line
/// has ended and [`LINE_GAP_MS`] has passed. With hard cuts the two agree.
/// Under a crossfade each shot starts before the last one ends, and a line
/// that followed the picture into the overlap would be two voices at once.
pub fn place_lines(lines: &[LinePlacement]) -> Vec<u64> {
    let mut free_at: u64 = 0;
    lines
        .iter()
        .map(|l| {
            let start = (l.shot_start_ms + u64::from(l.lead_ms)).max(free_at);
            free_at = start + u64::from(l.length_ms) + u64::from(LINE_GAP_MS);
            start
        })
        .collect()
}

/// The one rule for how long a shot runs, shared by the assembler and the
/// review so they cannot disagree.
///
/// - No line: the planned length, never past the end of the take.
/// - The editor's trims are kept: footage before the trim-in or after the
///   trim-out is never shown.
/// - A separately voiced line (`speech_ms`): the line plus its handles, at
///   least [`MIN_LINE_SHOT_MS`], never past the end of the take. The line
///   itself always fits: handles give way first, then the last frame holds.
///   It is never cut short and never runs into the next shot.
/// - A take that speaks the line itself plays whole.
pub fn effective_shot_timing(
    planned_ms: u32,
    video: Option<VideoSpan>,
    speech_ms: Option<u32>,
) -> ShotTiming {
    // A speech take beside a take that speaks the line is not mixed.
    let speech_ms = speech_ms.filter(|_| !video.is_some_and(|v| v.speaks));
    let line_ms = speech_ms.map(|s| {
        (LINE_LEAD_MS + s + LINE_TAIL_MS)
            .max(MIN_LINE_SHOT_MS)
            .max(MIN_SHOT_MS)
    });
    // `footage_ms`: what the take can show from the trim-in, to the
    // editor's trim-out or its own end.
    let (trim_in_ms, picture_ms, footage_ms) = match video {
        Some(v) => {
            let trim_in = v.trim_in_ms.min(v.duration_ms.saturating_sub(MIN_SHOT_MS));
            let end = v
                .trim_out_ms
                .map_or(v.duration_ms, |out| out.min(v.duration_ms));
            let footage = end.saturating_sub(trim_in).max(MIN_SHOT_MS);
            let picture = match v.trim_out_ms {
                Some(_) => footage,
                None if v.speaks || trim_in > 0 => footage,
                None => line_ms.unwrap_or(planned_ms).min(footage),
            };
            (trim_in, picture, Some(footage))
        }
        None => (0, line_ms.unwrap_or(planned_ms), None),
    };
    let duration_ms = picture_ms
        .max(speech_ms.unwrap_or(0))
        .clamp(MIN_SHOT_MS, MAX_SHOT_MS);
    let speech_lead_ms =
        speech_ms.map_or(0, |s| LINE_LEAD_MS.min(duration_ms.saturating_sub(s) / 2));
    let source_ms = footage_ms.map_or(duration_ms, |f| f.min(duration_ms));
    ShotTiming {
        duration_ms,
        trim_in_ms,
        source_ms,
        speech_lead_ms,
        held_ms: duration_ms - source_ms,
    }
}

/// [`effective_shot_timing`] for a shot and its selected takes. The take's
/// own flags say whether it speaks; the assembler also checks the file.
pub fn shot_timing(shot: &Shot, video: Option<&Take>, speech: Option<&Take>) -> ShotTiming {
    effective_shot_timing(
        shot.duration_ms,
        video.map(|v| VideoSpan {
            duration_ms: v.duration_ms,
            trim_in_ms: v.trim_in_ms,
            trim_out_ms: v.trim_out_ms,
            speaks: v.has_audio && v.use_take_audio && v.audio_role == "dialogue",
        }),
        speech.map(|s| s.duration_ms),
    )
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
            "[{i}:v]scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height},setsar=1,fps={fps},format=yuv420p[v{i}]"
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

/// Compiles a complete Master Timeline MP4 from per-shot video takes (or still fallbacks),
/// optional cut/crossfade transitions, per-shot dialogue audio takes, and optional
/// background music & SFX lanes mixed at user-configured dB gains.
///
/// Produces an unwatermarked `+faststart` `yuv420p` H.264/AAC MP4.
pub fn compile_master_mp4(plan: &MasterAssemblyPlan, dst: &Path) -> Result<(), CoreError> {
    if plan.shots.is_empty() {
        return Err(CoreError::InvalidInput(
            "cannot assemble master cut with zero shots".to_string(),
        ));
    }
    if plan.shots.len() > MAX_ANIMATIC_SHOTS {
        return Err(CoreError::InvalidInput(format!(
            "master assembly supports at most {MAX_ANIMATIC_SHOTS} shots (got {})",
            plan.shots.len()
        )));
    }
    if plan.width < 160
        || plan.height < 90
        || !plan.width.is_multiple_of(2)
        || !plan.height.is_multiple_of(2)
    {
        return Err(CoreError::InvalidInput(format!(
            "master dimensions must be even and >= 160x90 (got {}x{})",
            plan.width, plan.height
        )));
    }
    if !(1..=60).contains(&plan.fps) {
        return Err(CoreError::InvalidInput(format!(
            "master fps must be between 1 and 60 (got {})",
            plan.fps
        )));
    }
    if !plan.dialogue_gain_db.is_finite()
        || !plan.music_gain_db.is_finite()
        || !plan.sfx_gain_db.is_finite()
    {
        return Err(CoreError::InvalidInput(
            "master audio mix dB gains must be finite numbers".to_string(),
        ));
    }

    let mut min_shot_ms = u32::MAX;
    for (idx, sh) in plan.shots.iter().enumerate() {
        if !(200..=60_000).contains(&sh.duration_ms) {
            return Err(CoreError::InvalidInput(format!(
                "shot {} duration_ms {} out of valid range (200..=60000)",
                idx + 1,
                sh.duration_ms
            )));
        }
        if !sh.media_path.is_file() {
            return Err(CoreError::NotFound(format!(
                "master shot {} media missing: {}",
                idx + 1,
                sh.media_path.display()
            )));
        }
        if let Some(ref sp) = sh.speech_path
            && !sp.is_file()
        {
            return Err(CoreError::NotFound(format!(
                "master shot {} speech missing: {}",
                idx + 1,
                sp.display()
            )));
        }
        min_shot_ms = min_shot_ms.min(sh.duration_ms);
    }

    let use_crossfade =
        plan.transition_kind == "crossfade" && plan.shots.len() >= 2 && min_shot_ms >= 400;
    let fade_ms = if use_crossfade {
        let max_safe = (min_shot_ms / 3).max(100);
        plan.transition_ms.clamp(100, max_safe)
    } else {
        0
    };

    // Compute exact timeline start offset of each shot (accounting for crossfade overlap)
    let mut shot_starts_ms: Vec<u64> = Vec::with_capacity(plan.shots.len());
    let mut cursor_ms: u64 = 0;
    for (idx, sh) in plan.shots.iter().enumerate() {
        shot_starts_ms.push(cursor_ms);
        cursor_ms = cursor_ms.saturating_add(u64::from(sh.duration_ms));
        if use_crossfade && idx + 1 < plan.shots.len() {
            cursor_ms = cursor_ms.saturating_sub(u64::from(fade_ms));
        }
    }
    let total_ms = cursor_ms.max(200);
    let total_secs = (total_ms as f64) / 1000.0;

    let mut cmd = Command::new(media::resolve_ffmpeg());
    cmd.args(["-y", "-v", "error"]);

    let mut next_input_idx: usize = 0;
    let mut video_input_indices: Vec<usize> = Vec::with_capacity(plan.shots.len());
    for sh in &plan.shots {
        let dur_s = format!("{:.3}", f64::from(sh.duration_ms) / 1000.0);
        if sh.is_video {
            // Read only the footage the shot may show; the filter below
            // holds its last frame for whatever the shot runs beyond that.
            let trim_s = format!("{:.3}", f64::from(sh.trim_in_ms) / 1000.0);
            let source_ms = sh.source_ms.clamp(1, sh.duration_ms.max(1));
            let source_s = format!("{:.3}", f64::from(source_ms) / 1000.0);
            cmd.args(["-ss", &trim_s, "-t", &source_s, "-i"])
                .arg(&sh.media_path);
        } else {
            cmd.args(["-loop", "1", "-t", &dur_s, "-i"])
                .arg(&sh.media_path);
        }
        video_input_indices.push(next_input_idx);
        next_input_idx += 1;
    }

    // Silent base stereo audio track guaranteeing clean A/V playback everywhere
    let silence_idx = next_input_idx;
    next_input_idx += 1;
    let total_dur_str = format!("{total_secs:.3}");
    cmd.args([
        "-f",
        "lavfi",
        "-t",
        &total_dur_str,
        "-i",
        "anullsrc=r=44100:cl=stereo",
    ]);

    // Optional per-shot speech takes
    let mut speech_inputs: Vec<(usize, u64)> = Vec::new();
    let mut lines: Vec<LinePlacement> = Vec::new();
    for (idx, sh) in plan.shots.iter().enumerate() {
        if let Some(ref sp) = sh.speech_path {
            cmd.arg("-i").arg(sp);
            speech_inputs.push((next_input_idx, 0));
            lines.push(LinePlacement {
                shot_start_ms: shot_starts_ms[idx],
                lead_ms: sh.speech_lead_ms,
                length_ms: sh.speech_ms,
            });
            next_input_idx += 1;
        }
    }
    for (input, start_ms) in speech_inputs.iter_mut().zip(place_lines(&lines)) {
        input.1 = start_ms;
    }

    // Optional looping background music track
    let music_idx = if let Some(ref mp) = plan.music_path {
        if !mp.is_file() {
            return Err(CoreError::NotFound(format!(
                "music track missing: {}",
                mp.display()
            )));
        }
        cmd.args(["-stream_loop", "-1", "-t", &total_dur_str, "-i"])
            .arg(mp);
        let idx = next_input_idx;
        next_input_idx += 1;
        Some(idx)
    } else {
        None
    };

    // Optional SFX track
    let sfx_idx = if let Some(ref sp) = plan.sfx_path {
        if !sp.is_file() {
            return Err(CoreError::NotFound(format!(
                "sfx track missing: {}",
                sp.display()
            )));
        }
        cmd.args(["-t", &total_dur_str, "-i"]).arg(sp);
        let idx = next_input_idx;
        Some(idx)
    } else {
        None
    };

    let w = plan.width;
    let h = plan.height;
    let fps = plan.fps;
    let mut filter_parts: Vec<String> = Vec::new();

    for (i, (&in_idx, sh)) in video_input_indices
        .iter()
        .zip(plan.shots.iter())
        .enumerate()
    {
        let dur_s = format!("{:.3}", f64::from(sh.duration_ms) / 1000.0);
        if sh.is_video {
            // Reset PTS to 0 BEFORE fps/tpad/trim and normalize timebase so mixed video+still xfade never mismatches!
            filter_parts.push(format!(
                "[{in_idx}:v]setpts=PTS-STARTPTS,scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},setsar=1,fps={fps},settb=1/{fps},format=yuv420p,tpad=stop_mode=clone:stop_duration={dur_s},trim=duration={dur_s},setpts=PTS-STARTPTS[v{i}]"
            ));
        } else {
            filter_parts.push(format!(
                "[{in_idx}:v]setpts=PTS-STARTPTS,scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},setsar=1,fps={fps},settb=1/{fps},format=yuv420p[v{i}]"
            ));
        }
    }

    if use_crossfade {
        let fade_s = format!("{:.3}", f64::from(fade_ms) / 1000.0);
        let mut prev_label = "[v0]".to_string();
        for (i, &start_ms) in shot_starts_ms.iter().enumerate().skip(1) {
            let offset_s = format!("{:.3}", (start_ms as f64) / 1000.0);
            let out_label = if i + 1 == plan.shots.len() {
                "[vout]".to_string()
            } else {
                format!("[xf{i}]")
            };
            filter_parts.push(format!(
                "{prev_label}[v{i}]xfade=transition=fade:duration={fade_s}:offset={offset_s}{out_label}"
            ));
            prev_label = out_label;
        }
    } else {
        let mut concat_in = String::new();
        for i in 0..plan.shots.len() {
            concat_in.push_str(&format!("[v{i}]"));
        }
        filter_parts.push(format!(
            "{concat_in}concat=n={}:v=1:a=0[vout]",
            plan.shots.len()
        ));
    }

    // Audio bus filter graph
    let mut audio_labels: Vec<String> = Vec::new();
    filter_parts.push(format!(
        "[{silence_idx}:a]aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo[abase]"
    ));
    audio_labels.push("[abase]".to_string());

    // Embedded take audio (joint AV dialogue / ambience), trimmed with the
    // picture by the input's -ss/-t and placed at the shot start.
    for (i, (&in_idx, sh)) in video_input_indices
        .iter()
        .zip(plan.shots.iter())
        .enumerate()
    {
        if let (true, Some(db)) = (sh.is_video, sh.take_audio_gain_db) {
            if !db.is_finite() {
                return Err(CoreError::InvalidInput(
                    "take audio gain must be a finite number".to_string(),
                ));
            }
            let db = db.clamp(-40.0, 12.0);
            let delay_ms = shot_starts_ms[i];
            let dur_s = format!("{:.3}", f64::from(sh.duration_ms) / 1000.0);
            let label = format!("[atk{i}]");
            filter_parts.push(format!(
                "[{in_idx}:a]asetpts=PTS-STARTPTS,atrim=duration={dur_s},aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo,volume={db:.1}dB,adelay={delay_ms}|{delay_ms}{label}"
            ));
            audio_labels.push(label);
        }
    }

    let dlg_db = plan.dialogue_gain_db.clamp(-40.0, 12.0);
    for (k, &(in_idx, delay_ms)) in speech_inputs.iter().enumerate() {
        let label = format!("[adlg{k}]");
        filter_parts.push(format!(
            "[{in_idx}:a]aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo,volume={dlg_db:.1}dB,adelay={delay_ms}|{delay_ms}{label}"
        ));
        audio_labels.push(label);
    }

    if let Some(m_idx) = music_idx {
        let m_db = plan.music_gain_db.clamp(-40.0, 12.0);
        filter_parts.push(format!(
            "[{m_idx}:a]aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo,volume={m_db:.1}dB[amus]"
        ));
        audio_labels.push("[amus]".to_string());
    }

    if let Some(s_idx) = sfx_idx {
        let s_db = plan.sfx_gain_db.clamp(-40.0, 12.0);
        filter_parts.push(format!(
            "[{s_idx}:a]aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=stereo,volume={s_db:.1}dB[asfx]"
        ));
        audio_labels.push("[asfx]".to_string());
    }

    if audio_labels.len() == 1 {
        filter_parts.push("[abase]acopy[aout]".to_string());
    } else {
        let joined = audio_labels.join("");
        filter_parts.push(format!(
            "{joined}amix=inputs={}:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95[aout]",
            audio_labels.len()
        ));
    }

    let filter_complex = filter_parts.join(";");
    cmd.args([
        "-filter_complex",
        &filter_complex,
        "-map",
        "[vout]",
        "-map",
        "[aout]",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-preset",
        "ultrafast",
        "-crf",
        "23",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-movflags",
        "+faststart",
        "-t",
        &total_dur_str,
    ])
    .arg(dst);

    let output = cmd
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to launch ffmpeg for master: {e}")))?;
    if !output.status.success() {
        return Err(CoreError::MediaTool(format!(
            "ffmpeg master assembly failed: {}",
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

    /// Assembles a Video's Master Cut MP4 from each shot's selected video take (falling back to
    /// its storyboard still or a color slate), selected dialogue speech takes, transitions, and
    /// music/SFX audio mix. Stores the unwatermarked MP4 in CAS and marks `assemblies.is_stale = 0`.
    pub fn assemble_video_master(
        &self,
        video_id: &str,
    ) -> Result<(MediaAsset, AssemblyConfig), CoreError> {
        let detail = self.get_video_detail(video_id)?;
        if detail.shots.is_empty() {
            return Err(CoreError::InvalidInput(
                "extract or add at least one shot before assembling a master cut".to_string(),
            ));
        }
        let asm = self.get_or_create_assembly(video_id)?;
        let takes = self.list_video_takes(video_id)?;

        let width = (detail.video.width.clamp(320, 1920) / 2) * 2;
        let height = (detail.video.height.clamp(180, 1080) / 2) * 2;
        let fps = (detail.video.fps_num / detail.video.fps_den.max(1)).clamp(12, 60);

        let palette = [
            "#0ea5e9", "#f59e0b", "#8b5cf6", "#10b981", "#ec4899", "#ef4444",
        ];
        let mut temp_guard = TempFileGuard(Vec::new());
        let mut shot_inputs: Vec<MasterShotInput> = Vec::with_capacity(detail.shots.len());

        for (idx, shot) in detail.shots.iter().enumerate() {
            let selected_video = takes
                .iter()
                .find(|t| t.shot_id == shot.id && t.modality == "video" && t.is_selected);
            let selected_speech = takes
                .iter()
                .find(|t| t.shot_id == shot.id && t.modality == "speech" && t.is_selected);

            let speech_path = match selected_speech {
                Some(sp) => Some(self.cas.blob_path(&sp.blob_sha256)?),
                None => None,
            };

            if let Some(vt) = selected_video {
                let path = self.cas.blob_path(&vt.blob_sha256)?;
                // Joint-AV takes speak the line in-picture: their audio is the
                // dialogue and replaces any TTS take. Ambient take audio sits
                // on the effects bed under TTS dialogue.
                // Trust the file, not the flag: an imported or hand-edited
                // take may claim audio it doesn't have, which would break
                // the FFmpeg graph for the whole cut.
                let take_audio = vt.has_audio
                    && vt.use_take_audio
                    && media::probe_media(&path, "take.mp4").is_ok_and(|p| p.has_audio);
                let take_is_dialogue = take_audio && vt.audio_role == "dialogue";
                let take_audio_gain_db = take_audio.then_some(if take_is_dialogue {
                    asm.dialogue_gain_db
                } else {
                    asm.sfx_gain_db
                });
                let speech_path = if take_is_dialogue { None } else { speech_path };
                let timing = effective_shot_timing(
                    shot.duration_ms,
                    Some(VideoSpan {
                        duration_ms: vt.duration_ms,
                        trim_in_ms: vt.trim_in_ms,
                        trim_out_ms: vt.trim_out_ms,
                        speaks: take_is_dialogue,
                    }),
                    selected_speech.map(|s| s.duration_ms),
                );
                shot_inputs.push(MasterShotInput {
                    media_path: path,
                    is_video: true,
                    duration_ms: timing.duration_ms,
                    trim_in_ms: timing.trim_in_ms,
                    source_ms: timing.source_ms,
                    speech_path,
                    speech_lead_ms: timing.speech_lead_ms,
                    speech_ms: selected_speech.map_or(0, |s| s.duration_ms),
                    take_audio_gain_db,
                });
            } else if let Some(ref still_sha) = shot.still_blob_sha256 {
                let path = self.cas.blob_path(still_sha)?;
                let timing = shot_timing(shot, None, selected_speech);
                shot_inputs.push(MasterShotInput {
                    media_path: path,
                    is_video: false,
                    duration_ms: timing.duration_ms,
                    trim_in_ms: 0,
                    source_ms: timing.duration_ms,
                    speech_path,
                    speech_lead_ms: timing.speech_lead_ms,
                    speech_ms: selected_speech.map_or(0, |s| s.duration_ms),
                    take_audio_gain_db: None,
                });
            } else {
                let slate = next_staging_path(&self.data_dir, "master-slate", "png");
                temp_guard.0.push(slate.clone());
                media::generate_demo_image(&slate, palette[idx % palette.len()], width, height)?;
                let timing = shot_timing(shot, None, selected_speech);
                shot_inputs.push(MasterShotInput {
                    media_path: slate,
                    is_video: false,
                    duration_ms: timing.duration_ms,
                    trim_in_ms: 0,
                    source_ms: timing.duration_ms,
                    speech_path,
                    speech_lead_ms: timing.speech_lead_ms,
                    speech_ms: selected_speech.map_or(0, |s| s.duration_ms),
                    take_audio_gain_db: None,
                });
            }
        }

        let music_path = match asm.music_blob_sha256 {
            Some(ref sha) => Some(self.cas.blob_path(sha)?),
            None => None,
        };
        let sfx_path = match asm.sfx_blob_sha256 {
            Some(ref sha) => Some(self.cas.blob_path(sha)?),
            None => None,
        };

        let out_mp4 = next_staging_path(&self.data_dir, "master", "mp4");
        temp_guard.0.push(out_mp4.clone());

        let plan = MasterAssemblyPlan {
            shots: shot_inputs,
            width,
            height,
            fps,
            transition_kind: asm.transition_kind.clone(),
            transition_ms: asm.transition_ms,
            dialogue_gain_db: asm.dialogue_gain_db,
            music_path,
            music_gain_db: asm.music_gain_db,
            sfx_path,
            sfx_gain_db: asm.sfx_gain_db,
        };
        compile_master_mp4(&plan, &out_mp4)?;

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
            "master-cut.mp4".to_string()
        } else {
            format!("{clean_slug}-master.mp4")
        };

        let provenance = serde_json::json!({
            "kind": "master_assembly",
            "video_id": video_id,
            "shot_count": detail.shots.len(),
            "transition": asm.transition_kind,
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
            "UPDATE assemblies
             SET master_asset_id = ?2, is_stale = 0, stale_reason = NULL, updated_at_ms = ?3
             WHERE video_id = ?1",
            params![video_id, asset.id, now_str],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!(
                "assembly for video {video_id}"
            )));
        }
        let updated_asm = load_assembly(&conn, video_id)?;
        Ok((asset, updated_asm))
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
        store.set_demo_providers(true);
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
        assert_eq!(animatic.width, Some(1280));
        assert_eq!(animatic.height, Some(720));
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

    #[tokio::test]
    async fn assembles_master_mp4_with_video_takes_speech_music_and_crossfade() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Master Cut Test").expect("project");

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Ep 1 Master".to_string(),
                synopsis: String::new(),
                script_text: "INT. BRIDGE - NIGHT\n\nAmber consoles glow.\n\nMARA\nAll clear.\n\nEXT. AIRLOCK - NIGHT\n\nHatch opens.".to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;

        // Shoot video & speech take on Shot 1; leave Shot 2/3 as still/slate fallbacks
        let secrets = crate::secrets::SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .generate_shot_take(&secrets, &detail.shots[0].id, "video", false)
            .await
            .expect("video take");
        store
            .generate_shot_take(&secrets, &detail.shots[1].id, "speech", false)
            .await
            .expect("speech take");

        // Attach a music track and switch to crossfade transitions
        let (asm_music, _) = store
            .generate_video_audio_track(
                &secrets,
                &video.id,
                "music",
                "Warm analog synth pad",
                false,
            )
            .await
            .expect("music track");
        store
            .update_assembly(crate::takes::UpdateAssemblyRequest {
                video_id: video.id.clone(),
                transition_kind: "crossfade".to_string(),
                transition_ms: 300,
                dialogue_gain_db: 1.5,
                music_gain_db: -16.0,
                sfx_gain_db: -8.0,
                music_asset_id: asm_music.music_asset_id,
                sfx_asset_id: None,
            })
            .expect("update assembly");

        let (master, asm) = store
            .assemble_video_master(&video.id)
            .expect("assemble master");
        assert_eq!(master.mime_type, "video/mp4");
        assert_eq!(master.width, Some(1280));
        assert_eq!(master.height, Some(720));
        assert!(master.duration_ms.unwrap_or(0) >= 4_000);
        assert_eq!(asm.master_asset_id.as_deref(), Some(master.id.as_str()));
        assert!(!asm.is_stale);
    }

    /// Film-loop regression: shot length came from a word count, and each
    /// line was laid in at its shot's start however long it ran. A line
    /// longer than its shot kept playing over the next shot's line, so two
    /// characters talked at once. A shot now lasts as long as its line needs.
    #[tokio::test]
    async fn a_line_longer_than_its_planned_shot_does_not_run_into_the_next() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Two Lines").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Two Lines".to_string(),
                synopsis: String::new(),
                script_text: "INT. BRIDGE - NIGHT\n\nMARA\nAll clear.\n\nJONAS\nCopy that.\n"
                    .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let lines: Vec<_> = detail
            .shots
            .iter()
            .filter(|s| !s.dialogue_line.is_empty())
            .collect();
        assert_eq!(lines.len(), 2);
        let planned_ms: u32 = detail.shots.iter().map(|s| s.duration_ms).sum();
        assert!(planned_ms < 5_000, "the word count plans short shots");

        // Each line, as actually spoken, runs four seconds.
        let wav = dir.path().join("line.wav");
        media::generate_demo_audio(&wav, 330, 4.0).expect("audio");
        for shot in &lines {
            let asset = store
                .import_media_file(&wav, Some(&proj.id), "test", "{}")
                .expect("import");
            store
                .create_take(&shot.id, "speech", &asset.id, None, "", true)
                .expect("speech take");
        }

        let (master, _) = store.assemble_video_master(&video.id).expect("assemble");
        let total = master.duration_ms.unwrap_or(0);
        assert!(
            total >= 8_000,
            "two four-second lines need eight seconds, the cut is {total} ms"
        );

        // The same cut with a take trimmed to one second under the first
        // line. A trimmed shot gives up its handles, so it runs the line's
        // four seconds: one of footage, three held on the last kept frame.
        let secrets = crate::secrets::SecretStore::isolated_file(dir.path().join("secrets.env"));
        let take = store
            .generate_shot_take(&secrets, &lines[0].id, "video", false)
            .await
            .expect("video take")
            .take
            .expect("take");
        store
            .update_take_trim(&take.id, 0, Some(1000), "")
            .expect("trim");
        let (held, _) = store
            .assemble_video_master(&video.id)
            .expect("assemble held");
        let held_total = held.duration_ms.unwrap_or(0);
        assert!(
            held_total.abs_diff(total - LINE_LEAD_MS - LINE_TAIL_MS) <= 200,
            "the line still fits over the trimmed take: {held_total} vs {total} ms"
        );
    }

    /// The editor's trim-out ends the footage. A line that runs longer holds
    /// the last kept frame; it does not bring back what was cut away.
    #[test]
    fn a_long_line_holds_at_the_trim_out_and_never_shows_cut_footage() {
        let t = effective_shot_timing(
            3000,
            Some(VideoSpan {
                duration_ms: 8000,
                trim_in_ms: 500,
                trim_out_ms: Some(2500),
                speaks: false,
            }),
            Some(4000),
        );
        assert_eq!(t.duration_ms, 4000, "the line still fits");
        assert_eq!(t.trim_in_ms, 500);
        assert_eq!(t.source_ms, 2000, "footage stops at the trim-out");
        assert_eq!(t.held_ms, 2000, "and the hold is reported");

        // A take that simply runs out is the same rule.
        let short = effective_shot_timing(
            3000,
            Some(VideoSpan {
                duration_ms: 3000,
                trim_in_ms: 0,
                trim_out_ms: None,
                speaks: false,
            }),
            Some(4000),
        );
        assert_eq!(
            (short.duration_ms, short.source_ms, short.held_ms),
            (4000, 3000, 1000)
        );
        // Nothing held: the footage shown is the whole shot.
        let plain = effective_shot_timing(3000, None, None);
        assert_eq!((plain.source_ms, plain.held_ms), (3000, 0));
    }

    /// Under a crossfade each shot starts before the last one ends. Lines
    /// must not follow the picture into the overlap: two voices at once.
    #[test]
    fn lines_never_overlap_under_a_crossfade() {
        // Two 4 s shots, 1 s crossfade: the second starts at 3.0 s. Each
        // line is 3.5 s after a 200 ms lead, so the first ends at 3.7 s.
        let starts = place_lines(&[
            LinePlacement {
                shot_start_ms: 0,
                lead_ms: 200,
                length_ms: 3500,
            },
            LinePlacement {
                shot_start_ms: 3000,
                lead_ms: 200,
                length_ms: 3500,
            },
            LinePlacement {
                shot_start_ms: 6000,
                lead_ms: 200,
                length_ms: 1000,
            },
        ]);
        assert_eq!(starts[0], 200);
        assert_eq!(
            starts[1],
            3700 + u64::from(LINE_GAP_MS),
            "waits for the first line"
        );
        // The delay carries: the third waits for the second.
        assert_eq!(starts[2], starts[1] + 3500 + u64::from(LINE_GAP_MS));
        // Hard cuts with normal handles are untouched.
        let cut = place_lines(&[
            LinePlacement {
                shot_start_ms: 0,
                lead_ms: 200,
                length_ms: 3500,
            },
            LinePlacement {
                shot_start_ms: 4000,
                lead_ms: 200,
                length_ms: 3500,
            },
        ]);
        assert_eq!(cut, vec![200, 4200]);
    }

    #[test]
    fn shot_timing_follows_the_line_and_never_outruns_the_take() {
        let take = |duration_ms, trim_in_ms, trim_out_ms, speaks| {
            Some(VideoSpan {
                duration_ms,
                trim_in_ms,
                trim_out_ms,
                speaks,
            })
        };
        let t = |planned, video, speech| effective_shot_timing(planned, video, speech);

        // No line: the planned length, but never past the end of the take.
        assert_eq!(t(3000, None, None).duration_ms, 3000);
        assert_eq!(t(3000, take(5000, 0, None, false), None).duration_ms, 3000);
        let short = t(6000, take(4000, 0, None, false), None);
        assert_eq!((short.duration_ms, short.held_ms), (4000, 0));
        // The editor's trims are kept.
        assert_eq!(
            t(3000, take(5000, 1000, None, false), None).duration_ms,
            4000
        );
        let trimmed = t(3000, take(5000, 500, Some(2500), false), None);
        assert_eq!((trimmed.duration_ms, trimmed.trim_in_ms), (2000, 500));
        assert_eq!(
            t(3000, take(1000, 5000, None, false), None).duration_ms,
            200
        );

        // A separately voiced line: the line plus its handles.
        let line = t(2000, None, Some(4000));
        assert_eq!(line.duration_ms, LINE_LEAD_MS + 4000 + LINE_TAIL_MS);
        assert_eq!(line.speech_lead_ms, LINE_LEAD_MS);
        // The take is cut to the line, not left running.
        let cut = t(5000, take(8000, 0, None, false), Some(2000));
        assert_eq!(cut.duration_ms, LINE_LEAD_MS + 2000 + LINE_TAIL_MS);
        // A one-word line still gets a shot long enough to read.
        assert_eq!(t(2000, None, Some(400)).duration_ms, MIN_LINE_SHOT_MS);
        // A take barely longer than the line: the handles give way first.
        let tight = t(4000, take(4200, 0, None, false), Some(4000));
        assert_eq!(
            (tight.duration_ms, tight.speech_lead_ms, tight.held_ms),
            (4200, 100, 0)
        );
        // A line longer than the take: the line is never cut short or left
        // to run over the next shot; the last frame holds and says so.
        let over = t(4000, take(3000, 0, None, false), Some(4000));
        assert_eq!(
            (over.duration_ms, over.speech_lead_ms, over.held_ms),
            (4000, 0, 1000)
        );
        // The line always ends inside its shot.
        for speech in [300, 1500, 4000, 9000] {
            for video in [
                None,
                take(2500, 0, None, false),
                take(6000, 800, Some(3000), false),
            ] {
                let x = t(3000, video, Some(speech));
                assert!(x.speech_lead_ms + speech <= x.duration_ms, "{x:?}");
            }
        }

        // A take that speaks the line itself plays whole; a speech take
        // beside it is not used.
        let joint = t(2000, take(5000, 0, None, true), Some(9000));
        assert_eq!((joint.duration_ms, joint.speech_lead_ms), (5000, 0));
    }
}
