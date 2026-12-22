// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Automated film review ("critic").
//!
//! [`StudioStore::review_video`] watches an assembled master the way a script
//! supervisor, DP and dialogue editor would, and reports per-shot scores and
//! concrete issues. It exists for a render → review → fix → re-render loop
//! driven by an agent that can look at still images but cannot play video or
//! hear audio, and doubles as the app's "continuity review".
//!
//! Pipeline:
//! 1. Use the video's latest master (assembling one if none exists) and place
//!    every shot on the master timeline exactly like the assembler does
//!    ([`master_shot_windows`]).
//! 2. One FFmpeg analysis pass over the master: scene cuts, black / frozen
//!    segments, baked-in letterbox bars, silences, EBU R128 loudness. Every
//!    detected segment is attributed to the shot(s) it overlaps.
//! 3. Per shot: frames sampled inside the window, saved as JPEGs plus a
//!    horizontal contact sheet; one film-wide grid.
//! 4. Vision critique per shot through the job engine
//!    ([`ProductionTask::ContinuityReview`]) against the whole cast, the
//!    location references and the shot description. Every person on screen
//!    is accounted for ([`account_for_people`]), and so is where each of
//!    them looks ([`account_for_eyelines`]). Then, across shots, each
//!    character's appearances are compared with their reference, one
//!    judgement call each ([`ProductionTask::Decide`]).
//! 5. Dialogue check: each shot with a line is listened to on its own and
//!    the line is compared against the words heard there.
//! 6. Voice and pacing, read from the edit's own records with no model:
//!    one voice per character ([`check_voices`]), rhythm ([`check_pacing`]).
//!    Scores ([`shot_score`], [`film_score`], and how the film holds
//!    together, see [`FilmScores`]) and issues with likely causes.
//! 7. `review.json` + `review.md` (and the images) in `out_dir`.
//!
//! Optional stages degrade gracefully: a missing vision or transcription
//! model is recorded in [`FilmReview::notes`] and the review continues.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

use crate::CoreError;
use crate::ai::{
    self, EstimateUnits, ModelSpec, ProductionTask, RefRole, TranscribeOutput, TranscribeRequest,
    TranscriptWord,
};
use crate::blocking::{Blocking, FrameSide, Gaze};
use crate::decide::DecideRequest;
use crate::generation::{JobExtras, JobStatus, LabeledRef, Modality, SubmitJobRequest};
use crate::library::{ElementKind, LibraryElement};
use crate::media::{self, MediaKind};
use crate::production::Shot;
use crate::secrets::SecretStore;
use crate::storage::{StudioStore, next_staging_path, unix_millis};
use crate::takes::{Take, clean_speaker, is_off_screen_speaker};

/// Frames are never sampled closer than this to a shot's (clean) edges, so a
/// cut or the last frame of a crossfade never lands in a review frame.
pub const FRAME_EDGE_MARGIN_MS: u64 = 150;
/// Words this far outside a shot window still count as that shot's line.
pub const DIALOGUE_PAD_MS: u64 = 300;
/// FFmpeg `scene` score above which a frame counts as a cut.
pub const SCENE_CUT_THRESHOLD: f64 = 0.3;
/// Long edge of review frames (keeps vision uploads small).
const FRAME_MAX_WIDTH: u32 = 768;
/// Whisper-style endpoints reject uploads over 25 MB.
const MAX_TRANSCRIBE_BYTES: usize = 24 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Options for [`StudioStore::review_video`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewOptions {
    /// Frames sampled per shot (clamped to 1..=8). Default 3.
    pub frames_per_shot: u32,
    /// Run the per-shot vision critique (one text+vision job per shot).
    pub vision: bool,
    /// Transcribe the master and check every dialogue line.
    pub transcribe: bool,
    /// Authorize paid work above the studio's confirmation threshold.
    pub confirm_paid: bool,
    /// Write per-shot frames + contact sheets, a film grid, `review.json` and
    /// `review.md` here (created if missing).
    pub out_dir: Option<PathBuf>,
}

impl Default for ReviewOptions {
    fn default() -> Self {
        Self {
            frames_per_shot: 3,
            vision: true,
            transcribe: true,
            confirm_paid: false,
            out_dir: None,
        }
    }
}

/// Machine review of one assembled film.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct FilmReview {
    pub video_id: String,
    pub title: String,
    pub master_asset_id: String,
    pub master_path: String,
    /// The review assembled the master because none existed.
    pub assembled_for_review: bool,
    /// The master predates edits to the cut (shot windows may not match).
    pub master_stale: bool,
    pub scores: FilmScores,
    pub metrics: FilmMetrics,
    pub shots: Vec<ShotReview>,
    /// Every issue, most severe first.
    pub issues: Vec<ReviewIssue>,
    pub transcript: Option<TranscriptInfo>,
    /// Degradations and context ("transcription unavailable: …").
    pub notes: Vec<String>,
    pub cost: ReviewCost,
    pub out_dir: Option<String>,
    pub film_grid: Option<String>,
    pub reviewed_at_ms: String,
    /// Per character: whether they look like the same person in every shot.
    #[serde(default)]
    pub cast_consistency: Vec<CharacterConsistency>,
}

/// How consistently one character looks across the shots that call for them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct CharacterConsistency {
    pub character: String,
    /// What each appearance was compared with: `"reference"`, or
    /// `"shot N"` when the character has no reference image.
    pub compared_with: String,
    /// Shot numbers compared.
    pub shots_checked: Vec<u32>,
    /// Shots that call for them where they could not be seen well enough to
    /// judge (back to camera, too small, too dark). Not counted either way.
    #[serde(default)]
    pub not_judged: Vec<u32>,
    /// Shots where the character looks like someone else.
    pub outliers: Vec<IdentityOutlier>,
    /// 0-10: the share of checked shots that match.
    pub score: f32,
}

/// A shot in which a character does not look like themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct IdentityOutlier {
    pub shot_number: u32,
    /// What differs, in the judge's words.
    pub reason: String,
}

/// Film-level scores (0–10). Dimension scores are duration-weighted means
/// over the shots that have them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Type)]
pub struct FilmScores {
    /// The duration-weighted mean of [`ShotReview::score`], blended with
    /// `continuity` as far as that was measured (see [`overall_score`]).
    pub overall: f32,
    pub identity: Option<f32>,
    pub wardrobe: Option<f32>,
    pub location: Option<f32>,
    pub adherence: Option<f32>,
    pub composition: Option<f32>,
    pub artifacts: Option<f32>,
    /// Mean dialogue match over checked dialogue shots.
    pub dialogue: Option<f32>,
    /// Each character is the same person in every shot (mean of
    /// [`CharacterConsistency::score`], weighted by shots checked).
    #[serde(default)]
    pub cross_shot_identity: Option<f32>,
    /// Each character keeps one voice and no two share one.
    #[serde(default)]
    pub voice: Option<f32>,
    /// Rhythm of the cut (see [`check_pacing`]).
    #[serde(default)]
    pub pacing: Option<f32>,
    /// Mean of the cross-shot dimensions that were measured (the three
    /// above, `expected_cast` and `eyelines`). It
    /// counts for up to a fifth of `overall`: a film of fine shots that do
    /// not hold together is not a fine film.
    #[serde(default)]
    pub continuity: Option<f32>,
    /// People on screen that no shot called for, over the whole film.
    #[serde(default)]
    pub unexpected_people: Option<u32>,
    /// Shots whose pictures no critic judged, though the review asked for
    /// it: the critic failed, or only the offline placeholder answered.
    /// The picture scores say nothing about these shots.
    #[serde(default)]
    pub shots_not_judged: Option<u32>,
    /// Only the people each shot called for are on screen: ten times the
    /// share of critiqued shots with nobody extra ([`expected_cast_score`]).
    #[serde(default)]
    pub expected_cast: Option<f32>,
    /// Eyes stay in the scene: ten times the share of people whose eyes
    /// could be seen who do not look into the lens unasked
    /// ([`eyeline_score`]).
    #[serde(default)]
    pub eyelines: Option<f32>,
    /// People looking into the lens whom nothing has address the camera,
    /// over the whole film.
    #[serde(default)]
    pub lens_stares: Option<u32>,
}

/// Ten times the share of the people whose eyes could be seen who keep them
/// in the scene. `None` when nobody's eyes were seen.
pub fn eyeline_score(eyes_seen: usize, lens_stares: usize) -> Option<f32> {
    (eyes_seen > 0).then(|| 10.0 * eyes_seen.saturating_sub(lens_stares) as f32 / eyes_seen as f32)
}

/// Ten times the share of critiqued shots that show nobody the shot did not
/// call for. `None` when no shot was critiqued.
pub fn expected_cast_score(shots_critiqued: usize, shots_with_strangers: usize) -> Option<f32> {
    (shots_critiqued > 0).then(|| {
        10.0 * shots_critiqued.saturating_sub(shots_with_strangers) as f32 / shots_critiqued as f32
    })
}

/// Share of `overall` that comes from the cross-shot dimensions when all of
/// them were measured.
pub const CONTINUITY_WEIGHT: f32 = 0.2;

/// The film's overall score and how it holds together.
///
/// `across` is the cross-shot dimensions (same face, one voice, pacing,
/// nobody extra on screen, eyes in the scene);
/// their mean is the continuity score. It moves the shots' mean by
/// [`CONTINUITY_WEIGHT`] scaled by how many of them were measured, so one
/// clean dimension out of three counts for a third of the weight.
pub fn overall_score<const N: usize>(
    shots_mean: f32,
    across: [Option<f32>; N],
) -> (f32, Option<f32>) {
    let measured: Vec<f32> = across.into_iter().flatten().collect();
    if measured.is_empty() || N == 0 {
        return (shots_mean, None);
    }
    let continuity = measured.iter().sum::<f32>() / measured.len() as f32;
    let weight = CONTINUITY_WEIGHT * measured.len() as f32 / N as f32;
    (
        (1.0 - weight) * shots_mean + weight * continuity,
        Some(continuity),
    )
}

/// Measured properties of the master.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Type)]
pub struct FilmMetrics {
    pub duration_s: f64,
    /// Length the current edit should produce (from [`master_shot_windows`]).
    pub expected_duration_s: f64,
    /// Sum of the shots' planned durations (the script plan).
    pub planned_duration_s: f64,
    pub width: u32,
    pub height: u32,
    pub aspect_ratio: f64,
    /// The video's configured frame size.
    pub planned_width: u32,
    pub planned_height: u32,
    pub has_audio: bool,
    pub transition_kind: String,
    /// Crossfade overlap actually used by the assembler (0 for cuts).
    pub crossfade_ms: u32,
    pub expected_cuts: u32,
    pub detected_cuts: u32,
    pub cut_times_s: Vec<f64>,
    pub black_segments: Vec<Segment>,
    pub frozen_segments: Vec<Segment>,
    pub silences: Vec<Segment>,
    pub integrated_lufs: Option<f64>,
    pub loudness_range_lu: Option<f64>,
    pub true_peak_dbfs: Option<f64>,
    /// Set when the FFmpeg analysis pass failed (metrics are then empty).
    pub analysis_error: Option<String>,
}

/// A detected time range on the master and the shots it overlaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Segment {
    pub start_s: f64,
    pub end_s: f64,
    pub shot_numbers: Vec<u32>,
}

/// What the assembler put on screen for a shot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ShotSource {
    /// The selected video take.
    VideoTake,
    /// No video take: the storyboard still held for the shot.
    Still,
    /// Neither: a solid color slate.
    Slate,
}

/// Review of one shot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ShotReview {
    pub shot_id: String,
    pub shot_number: u32,
    /// 1-based position in the cut.
    pub cut_index: u32,
    pub title: String,
    pub source: ShotSource,
    /// Window on the master, including crossfade overlap.
    pub start_s: f64,
    pub end_s: f64,
    /// Window with crossfade overlaps removed (only this shot visible).
    pub clean_start_s: f64,
    pub clean_end_s: f64,
    pub has_dialogue: bool,
    pub frame_times_s: Vec<f64>,
    /// Paths of the sampled frames (only when `out_dir` was given).
    pub frames: Vec<String>,
    pub contact_sheet: Option<String>,
    pub vision: Option<VisionCritique>,
    pub dialogue: Option<DialogueCheck>,
    pub black_s: f64,
    pub frozen_s: f64,
    pub silence_s: f64,
    /// Black bars baked into the picture (pillarbox / letterbox).
    pub letterboxed: bool,
    /// 0–10, see [`shot_score`].
    pub score: f32,
    pub issue_count: u32,
}

/// Critic scores, 0–10 (10 best; `artifacts` 10 = none).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, Type)]
pub struct VisionScores {
    pub identity: f32,
    pub wardrobe: f32,
    pub location: f32,
    pub adherence: f32,
    pub composition: f32,
    pub artifacts: f32,
}

/// `who` of a person the script calls for who is not in the cast (a
/// passer-by, a crowd).
pub const PERSON_EXTRA: &str = "extra";
/// `who` of a person neither in the cast nor called for by the shot.
pub const PERSON_UNKNOWN: &str = "unknown";

/// Whether a person on screen looks like the cast member they were named as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RefMatch {
    Yes,
    No,
    /// Nothing to compare against (no reference image or description).
    NoReference,
}

/// Where a person's eyes are, as the critic saw them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum EyesOn {
    /// Straight into the lens, as if at the viewer, in any frame.
    Camera,
    /// On someone or something in the scene, on or off screen.
    InScene,
    /// Cannot be seen (back to the camera, out of frame, shut), or the
    /// critic did not say.
    #[default]
    Hidden,
}

impl EyesOn {
    /// The JSON schema enum.
    pub const ALL: [&'static str; 3] = ["camera", "in_scene", "hidden"];

    /// Reads the critic's word; anything else is [`EyesOn::Hidden`].
    pub fn parse(raw: &str) -> Self {
        match raw
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "camera" | "lens" => Self::Camera,
            "in_scene" | "scene" => Self::InScene,
            _ => Self::Hidden,
        }
    }
}

/// One person the critic saw in a shot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PersonSeen {
    /// A cast member's name, [`PERSON_EXTRA`] or [`PERSON_UNKNOWN`].
    pub who: String,
    pub description: String,
    pub matches_reference: RefMatch,
    /// Where their eyes are. Absent in reviews saved before eyes were asked
    /// about.
    #[serde(default)]
    pub eyes: EyesOn,
}

/// Result of the vision critique for one shot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct VisionCritique {
    pub scores: VisionScores,
    /// Weighted composite (see [`VISION_WEIGHTS`]).
    pub composite: f32,
    /// Every person on screen, each accounted for as a cast member, a
    /// scripted extra or unknown.
    #[serde(default)]
    pub people: Vec<PersonSeen>,
    /// People on screen the shot does not call for.
    #[serde(default)]
    pub unexpected_people: u32,
    /// People looking into the lens whom the shot does not have address
    /// the camera ([`account_for_eyelines`]).
    #[serde(default)]
    pub lens_stares: u32,
    /// `people` in words ("MARA: woman in a grey coat").
    pub people_seen: Vec<String>,
    pub summary: String,
    pub provider: String,
    pub model: String,
    pub job_id: String,
    /// The offline demo provider answered: scores are placeholders and are
    /// left out of the shot score.
    pub placeholder: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum DialogueVerdict {
    /// The line is heard in its shot.
    Ok,
    /// Something is said in the shot but it only partly matches the line.
    Garbled,
    /// The line is heard, but outside its shot.
    Misplaced,
    /// The line is not heard.
    Missing,
}

/// Comparison of a shot's scripted line against the transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct DialogueCheck {
    pub speaker: String,
    pub expected: String,
    /// Words heard in the shot window (whole transcript without timings).
    pub heard: String,
    /// Fraction of the expected words heard (0–1, order-insensitive).
    pub similarity: f32,
    /// First heard word relative to the shot start (negative = early).
    pub first_word_offset_s: Option<f64>,
    /// Where the line was found when misplaced (master time).
    pub found_at_s: Option<f64>,
    /// False when the transcriber returned no word timings.
    pub timing_known: bool,
    pub verdict: DialogueVerdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum IssueCategory {
    // Vision critic categories.
    Identity,
    Wardrobe,
    Location,
    Adherence,
    Artifact,
    Continuity,
    TextOverlay,
    Other,
    /// Someone looks into the lens, or the wrong way, or stands on the
    /// wrong side of the frame for the shot's blocking.
    Eyeline,
    // Measured / pipeline categories.
    BlackFrames,
    Frozen,
    Silence,
    Dialogue,
    Duration,
    Aspect,
    Loudness,
    Pipeline,
    /// A character's voice changes, or two characters share one.
    Voice,
    /// Rhythm of the cut: held frames, dead air, rushed lines.
    Pacing,
}

impl IssueCategory {
    /// Vision critic categories (the JSON schema enum).
    pub const VISION: [&'static str; 9] = [
        "identity",
        "wardrobe",
        "location",
        "adherence",
        "artifact",
        "continuity",
        "eyeline",
        "text_overlay",
        "other",
    ];

    fn from_vision(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "identity" => Self::Identity,
            "wardrobe" => Self::Wardrobe,
            "location" => Self::Location,
            "adherence" => Self::Adherence,
            "artifact" | "artifacts" => Self::Artifact,
            "continuity" => Self::Continuity,
            "eyeline" | "eyelines" | "gaze" => Self::Eyeline,
            "text_overlay" | "text" => Self::TextOverlay,
            _ => Self::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Wardrobe => "wardrobe",
            Self::Location => "location",
            Self::Adherence => "adherence",
            Self::Artifact => "artifact",
            Self::Continuity => "continuity",
            Self::TextOverlay => "text_overlay",
            Self::Other => "other",
            Self::Eyeline => "eyeline",
            Self::BlackFrames => "black_frames",
            Self::Frozen => "frozen",
            Self::Silence => "silence",
            Self::Dialogue => "dialogue",
            Self::Duration => "duration",
            Self::Aspect => "aspect",
            Self::Loudness => "loudness",
            Self::Pipeline => "pipeline",
            Self::Voice => "voice",
            Self::Pacing => "pacing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum IssueSource {
    Vision,
    Metrics,
    Dialogue,
    Pipeline,
}

/// One problem found in the film.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ReviewIssue {
    /// `None` for film-level issues.
    pub shot_number: Option<u32>,
    pub category: IssueCategory,
    pub severity: Severity,
    pub detail: String,
    /// Best guess at what to fix ("shot not linked to MARA").
    pub likely_cause: Option<String>,
    pub source: IssueSource,
}

/// What the transcriber heard.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct TranscriptInfo {
    pub provider: String,
    pub model: String,
    pub text: String,
    pub word_count: u32,
    pub has_word_timings: bool,
    /// How many stretches of the film were heard separately: one for each
    /// shot with a line (see [`line_stretches`]), and the shots either side
    /// of a line that was not in its own.
    #[serde(default)]
    pub pieces: u32,
}

/// Spend on the review itself.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Type)]
pub struct ReviewCost {
    /// Vision jobs + transcription, in cents.
    pub cents: u32,
    pub transcription_cents: u32,
    /// Some provider charged without reporting the amount.
    pub unknown: bool,
    pub job_ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// Timeline math (mirrors `assembly::compile_master_mp4`)
// ---------------------------------------------------------------------------

/// A shot's placement on the master timeline.
///
/// With crossfades, shot `i`'s tail and shot `i+1`'s head play together for
/// `fade_ms`: `[start_ms, end_ms)` is everything the shot contributes to,
/// while [`ShotWindow::clean`] drops `overlap_in_ms` / `overlap_out_ms` so
/// only this shot is on screen. Detected segments are attributed using the
/// full window (a black flash inside a crossfade belongs to both shots);
/// frames are sampled from the clean window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShotWindow {
    pub start_ms: u64,
    pub end_ms: u64,
    pub overlap_in_ms: u64,
    pub overlap_out_ms: u64,
}

impl ShotWindow {
    /// Window with crossfade overlaps removed (never empty: falls back to the
    /// full window when the overlaps would consume it).
    pub fn clean(&self) -> (u64, u64) {
        let a = self.start_ms + self.overlap_in_ms;
        let b = self.end_ms.saturating_sub(self.overlap_out_ms);
        if b > a {
            (a, b)
        } else {
            (self.start_ms, self.end_ms)
        }
    }

    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// Places shots exactly like `compile_master_mp4`: crossfade only when
/// `transition_kind == "crossfade"`, there are ≥2 shots and the shortest is
/// ≥400 ms; the fade is `transition_ms` clamped to `100..=max(min/3, 100)`;
/// each next shot starts `fade` before the previous one ends. Returns the
/// windows, the fade actually used and the master length (≥200 ms).
pub fn master_shot_windows(
    durations_ms: &[u32],
    transition_kind: &str,
    transition_ms: u32,
) -> (Vec<ShotWindow>, u32, u64) {
    let min_shot_ms = durations_ms.iter().copied().min().unwrap_or(0);
    let use_crossfade =
        transition_kind == "crossfade" && durations_ms.len() >= 2 && min_shot_ms >= 400;
    let fade_ms = if use_crossfade {
        let max_safe = (min_shot_ms / 3).max(100);
        transition_ms.clamp(100, max_safe)
    } else {
        0
    };
    let fade = u64::from(fade_ms);
    let n = durations_ms.len();
    let mut out = Vec::with_capacity(n);
    let mut cursor: u64 = 0;
    for (idx, &d) in durations_ms.iter().enumerate() {
        let start = cursor;
        let end = start + u64::from(d);
        out.push(ShotWindow {
            start_ms: start,
            end_ms: end,
            overlap_in_ms: if idx > 0 { fade } else { 0 },
            overlap_out_ms: if idx + 1 < n { fade } else { 0 },
        });
        cursor = end;
        if use_crossfade && idx + 1 < n {
            cursor = cursor.saturating_sub(fade);
        }
    }
    (out, fade_ms, cursor.max(200))
}

/// The duration the assembler gives a shot and what it shows: the selected
/// video take, else the storyboard still, else a slate. The length comes
/// from the assembler's own rule ([`crate::assembly::shot_timing`]).
pub fn planned_shot_input(
    shot: &Shot,
    selected_video: Option<&Take>,
    selected_speech: Option<&Take>,
) -> (u32, ShotSource) {
    let source = if selected_video.is_some() {
        ShotSource::VideoTake
    } else if shot.still_blob_sha256.is_some() {
        ShotSource::Still
    } else {
        ShotSource::Slate
    };
    let timing = crate::assembly::shot_timing(shot, selected_video, selected_speech);
    (timing.duration_ms, source)
}

/// `n` evenly spaced sample times inside the clean window, at least
/// [`FRAME_EDGE_MARGIN_MS`] from either edge (first and last samples sit on
/// the margins). Very short windows yield a single midpoint.
pub fn frame_times_ms(win: &ShotWindow, n: u32) -> Vec<u64> {
    let (a, b) = win.clean();
    let a2 = a + FRAME_EDGE_MARGIN_MS;
    let b2 = b.saturating_sub(FRAME_EDGE_MARGIN_MS);
    if b2 <= a2 || n <= 1 {
        return vec![if b2 > a2 { (a2 + b2) / 2 } else { (a + b) / 2 }];
    }
    let span = b2 - a2;
    let n = u64::from(n);
    (0..n).map(|k| a2 + span * k / (n - 1)).collect()
}

fn overlap_ms(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    a1.min(b1).saturating_sub(a0.max(b0))
}

fn secs_to_ms(s: f64) -> u64 {
    if s.is_finite() && s > 0.0 {
        (s * 1000.0).round() as u64
    } else {
        0
    }
}

fn ms_to_secs(ms: u64) -> f64 {
    ms as f64 / 1000.0
}

/// Indices of windows overlapping `[start_s, end_s)` (zero-length segments
/// match the window containing the instant).
fn overlapping_shots(windows: &[ShotWindow], start_s: f64, end_s: f64) -> Vec<usize> {
    let a = secs_to_ms(start_s);
    let b = secs_to_ms(end_s).max(a + 1);
    // Detector timestamps land on frame boundaries: ignore slivers under
    // ~one frame so a segment ending just past a cut is not blamed on the
    // next shot.
    let min_overlap = ((b - a) / 2).clamp(1, 45);
    windows
        .iter()
        .enumerate()
        .filter(|(_, w)| overlap_ms(a, b, w.start_ms, w.end_ms) >= min_overlap)
        .map(|(i, _)| i)
        .collect()
}

// ---------------------------------------------------------------------------
// FFmpeg analysis parsing
// ---------------------------------------------------------------------------

/// Everything parsed from the single FFmpeg analysis pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnalysisLog {
    pub black: Vec<(f64, f64)>,
    pub frozen: Vec<(f64, f64)>,
    pub silences: Vec<(f64, f64)>,
    pub cuts: Vec<f64>,
    /// `(t, crop_w, crop_h)` per analysed frame from `cropdetect`.
    pub crops: Vec<(f64, u32, u32)>,
    pub integrated_lufs: Option<f64>,
    pub loudness_range_lu: Option<f64>,
    pub true_peak_dbfs: Option<f64>,
}

fn value_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = &line[line.find(key)? + key.len()..];
    rest.split_whitespace().next()
}

fn num_after(line: &str, key: &str) -> Option<f64> {
    value_after(line, key)?
        .trim_end_matches(['|', ','])
        .parse::<f64>()
        .ok()
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

/// Parses FFmpeg stderr from the analysis pass (`blackdetect`,
/// `freezedetect`, `cropdetect`, `select=gt(scene,…)` + `metadata=print`,
/// `silencedetect`, `ebur128`). Segments still open at EOF are closed at
/// `duration_s`.
pub fn parse_analysis_stderr(stderr: &str, duration_s: f64) -> AnalysisLog {
    let mut log = AnalysisLog::default();
    let mut freeze_open: Option<f64> = None;
    let mut silence_open: Option<f64> = None;
    let mut in_summary = false;
    for line in stderr.lines() {
        if line.contains("black_start:") {
            if let (Some(s), Some(e)) = (
                num_after(line, "black_start:"),
                num_after(line, "black_end:"),
            ) {
                log.black.push((s, e));
            }
        } else if line.contains("freezedetect.freeze_start:") {
            freeze_open = num_after(line, "freeze_start:");
        } else if line.contains("freezedetect.freeze_end:") {
            if let (Some(s), Some(e)) = (freeze_open.take(), num_after(line, "freeze_end:")) {
                log.frozen.push((s, e));
            }
        } else if line.contains("silence_start:") {
            silence_open = num_after(line, "silence_start:");
        } else if line.contains("silence_end:") {
            if let (Some(s), Some(e)) = (silence_open.take(), num_after(line, "silence_end:")) {
                log.silences.push((s.max(0.0), e));
            }
        } else if line.contains("Parsed_metadata") && line.contains("pts_time:") {
            if let Some(t) = num_after(line, "pts_time:") {
                log.cuts.push(t);
            }
        } else if line.contains("Parsed_cropdetect") && line.contains("crop=") {
            let t = num_after(line, " t:");
            let crop = value_after(line, "crop=").map(|c| {
                let mut it = c.split(':').map(|p| p.parse::<u32>().ok());
                (it.next().flatten(), it.next().flatten())
            });
            if let (Some(t), Some((Some(w), Some(h)))) = (t, crop) {
                log.crops.push((t, w, h));
            }
        } else if line.contains("Parsed_ebur128") && line.contains("Summary:") {
            in_summary = true;
        } else if in_summary {
            let tl = line.trim_start();
            if let Some(rest) = tl.strip_prefix("I:") {
                log.integrated_lufs = finite(num_after(rest, ""));
            } else if let Some(rest) = tl.strip_prefix("LRA:") {
                log.loudness_range_lu = finite(num_after(rest, ""));
            } else if let Some(rest) = tl.strip_prefix("Peak:") {
                log.true_peak_dbfs = finite(num_after(rest, ""));
            }
        }
    }
    if let Some(s) = freeze_open {
        log.frozen.push((s, duration_s.max(s)));
    }
    if let Some(s) = silence_open {
        log.silences.push((s, duration_s.max(s)));
    }
    log
}

// ---------------------------------------------------------------------------
// Dialogue matching
// ---------------------------------------------------------------------------

/// Lowercased alphanumeric tokens (punctuation, including apostrophes,
/// removed: "Don't!" → "dont"; a hyphen parts words). Numbers under a
/// hundred read the same spelled out or in figures ("forty-two" → "42"): a
/// script spells them and a transcriber writes digits.
pub fn normalize_tokens(text: &str) -> Vec<String> {
    const UNITS: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    let mut out: Vec<String> = Vec::new();
    // The tens just read, waiting for a unit ("forty" then "two").
    let mut tens: Option<usize> = None;
    for word in text.split(|c: char| c.is_whitespace() || c == '-') {
        let w: String = word
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        if w.is_empty() {
            continue;
        }
        if let Some(t) = TENS.iter().position(|x| *x == w) {
            // "Forty. Two of them left." is forty, then two.
            let ends_there = word.ends_with(|c: char| !c.is_alphanumeric());
            tens = (!ends_there).then_some(out.len());
            out.push(((t + 2) * 10).to_string());
            continue;
        }
        match UNITS.iter().position(|x| *x == w) {
            Some(u) if (1..=9).contains(&u) && tens == Some(out.len().wrapping_sub(1)) => {
                let at = out.len() - 1;
                let whole = out[at].parse::<usize>().unwrap_or(0) + u;
                out[at] = whole.to_string();
            }
            // "One" and "a" are too common as plain words to turn into "1".
            Some(u) if u != 1 => out.push(u.to_string()),
            _ => out.push(w),
        }
        tens = None;
    }
    out
}

/// Fraction of `expected` tokens found in `heard`, as a multiset (order-
/// insensitive; each heard token matches once). Empty `expected` → 1.0.
pub fn token_match_ratio(expected: &[String], heard: &[String]) -> f32 {
    if expected.is_empty() {
        return 1.0;
    }
    let mut bag: HashMap<&str, u32> = HashMap::new();
    for h in heard {
        *bag.entry(h.as_str()).or_default() += 1;
    }
    let mut hits = 0u32;
    for e in expected {
        if let Some(c) = bag.get_mut(e.as_str())
            && *c > 0
        {
            *c -= 1;
            hits += 1;
        }
    }
    hits as f32 / expected.len() as f32
}

/// Similarity at or above which a line counts as heard.
const LINE_OK: f32 = 0.8;
/// Similarity at or above which a line elsewhere counts as misplaced.
const LINE_FOUND_ELSEWHERE: f32 = 0.7;
/// Similarity at or above which a partly-heard line is garbled, not missing.
const LINE_GARBLED: f32 = 0.4;

/// One shot's line and where to listen for it, in seconds on the film's
/// clock.
#[derive(Debug, Clone, PartialEq)]
pub struct LineStretch {
    /// The shot's place among the film's shots.
    pub shot: usize,
    pub line: String,
    /// The shot's own window.
    pub window: (f64, f64),
    /// What is listened to: the window with [`DIALOGUE_PAD_MS`] either side.
    pub span: (f64, f64),
    /// The shots without a line directly before and after this one. They
    /// are listened to only when the line is not heard in its own shot.
    pub before: Option<(f64, f64)>,
    pub after: Option<(f64, f64)>,
}

/// Where a film's lines are listened for: each shot with a line, on its own.
///
/// A line is then "heard in its shot" because it was heard in that shot's
/// audio, whatever the transcriber says about when. Live render 2026-12-22:
/// asked for one transcript of the whole film, a speech model's word timings
/// slid early across the music between lines, and three correctly placed
/// lines were reported misplaced or missing.
///
/// Shots without a line are not listened to as a matter of course. Given
/// music and no speech, a speech model makes words up (the same day's review
/// had a line of Korean over the opening shot). They are listened to when a
/// line is not in its own shot, to tell out of place from missing.
///
/// `shots` is each shot's window and its line (empty for none). A shot the
/// film ends before is left out: there is nothing of it to hear.
pub fn line_stretches(shots: &[(f64, f64, &str)], duration_s: f64) -> Vec<LineStretch> {
    let pad = DIALOGUE_PAD_MS as f64 / 1000.0;
    let speaks = |i: usize| !shots[i].2.trim().is_empty();
    // The run of shots without a line that starts or ends at `i`.
    let quiet = |mut i: usize, forward: bool| -> Option<(f64, f64)> {
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        loop {
            i = if forward { i + 1 } else { i.checked_sub(1)? };
            if i >= shots.len() || speaks(i) {
                break;
            }
            lo = lo.min(shots[i].0);
            hi = hi.max(shots[i].1.min(duration_s));
            if !forward && i == 0 {
                break;
            }
        }
        (hi - lo >= 0.25).then_some((lo, hi))
    };
    (0..shots.len())
        .filter(|&i| speaks(i))
        .filter_map(|i| {
            let (start, end, line) = shots[i];
            let span = ((start - pad).max(0.0), (end + pad).min(duration_s));
            // Too short to hold a word (or to send at all).
            (span.1 - span.0 >= 0.25).then(|| LineStretch {
                shot: i,
                line: line.trim().to_string(),
                window: (start, end),
                span,
                before: quiet(i, false),
                after: quiet(i, true),
            })
        })
        .collect()
}

/// Cuts `[start_s, end_s)` out of PCM WAV bytes, as a WAV of its own.
/// `None` for anything that is not plain PCM WAV.
fn wav_span(wav: &[u8], start_s: f64, end_s: f64) -> Option<Vec<u8>> {
    if wav.get(0..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
        return None;
    }
    let u32_at = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(wav.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    let (mut at, mut fmt, mut data) = (12, None, None);
    while at + 8 <= wav.len() && (fmt.is_none() || data.is_none()) {
        let size = u32_at(at + 4)?;
        let body = at + 8;
        // A streamed file may claim more than it holds.
        let end = body.saturating_add(size).min(wav.len());
        match wav.get(at..at + 4)? {
            b"fmt " => fmt = Some(wav.get(body..end)?),
            b"data" => data = Some(wav.get(body..end)?),
            _ => {}
        }
        at = end + (size & 1);
    }
    let (fmt, data) = (fmt?.get(0..16)?, data?);
    let pcm = u16::from_le_bytes([fmt[0], fmt[1]]) == 1;
    let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]) as f64;
    let frame = u16::from_le_bytes([fmt[12], fmt[13]]) as usize;
    if !pcm || frame == 0 || rate <= 0.0 {
        return None;
    }
    let frames = data.len() / frame;
    let at_frame = |s: f64| ((s.max(0.0) * rate).round() as usize).min(frames);
    let cut = data.get(at_frame(start_s) * frame..at_frame(end_s) * frame)?;
    let mut out = Vec::with_capacity(44 + cut.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + cut.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(cut.len() as u32).to_le_bytes());
    out.extend_from_slice(cut);
    Some(out)
}

/// Puts what was heard in one stretch on the film's clock. Timed words keep
/// their place within the stretch and never leave it, however far off the
/// transcriber's clock runs; with no timings, the words are spread evenly
/// across it.
fn place_words(span: (f64, f64), text: &str, words: Vec<TranscriptWord>) -> Vec<TranscriptWord> {
    // Kept clear of the edges: a word on the boundary would belong to no shot.
    const EDGE: f64 = 0.01;
    let (lo, hi) = (span.0 + EDGE, (span.1 - EDGE).max(span.0 + EDGE));
    let at = |s: f64| s.clamp(lo, hi) as f32;
    if !words.is_empty() {
        return words
            .into_iter()
            .map(|w| TranscriptWord {
                start_s: at(span.0 + f64::from(w.start_s)),
                end_s: at(span.0 + f64::from(w.end_s)),
                word: w.word,
            })
            .collect();
    }
    let said: Vec<&str> = text.split_whitespace().collect();
    let each = (hi - lo) / said.len().max(1) as f64;
    said.iter()
        .enumerate()
        .map(|(i, w)| TranscriptWord {
            word: (*w).to_string(),
            start_s: at(lo + each * i as f64),
            end_s: at(lo + each * (i + 1) as f64),
        })
        .collect()
}

/// Checks one scripted line against the transcript. With word timings, only
/// words whose midpoint lies inside the shot window ± [`DIALOGUE_PAD_MS`]
/// count; if the line is not there, a sliding search over everything that
/// was heard tells "misplaced" from "missing". Without timings the line is
/// compared against the whole transcript and timing is unknown.
pub fn check_dialogue_line(
    speaker: &str,
    expected: &str,
    words: &[TranscriptWord],
    full_text: &str,
    win_start_s: f64,
    win_end_s: f64,
) -> DialogueCheck {
    let exp = normalize_tokens(expected);
    if words.is_empty() {
        let heard_tokens = normalize_tokens(full_text);
        let sim = token_match_ratio(&exp, &heard_tokens);
        let verdict = if sim >= LINE_FOUND_ELSEWHERE {
            DialogueVerdict::Ok
        } else if sim >= LINE_GARBLED {
            DialogueVerdict::Garbled
        } else {
            DialogueVerdict::Missing
        };
        return DialogueCheck {
            speaker: speaker.to_string(),
            expected: expected.to_string(),
            heard: full_text.trim().to_string(),
            similarity: sim,
            first_word_offset_s: None,
            found_at_s: None,
            timing_known: false,
            verdict,
        };
    }
    let pad = DIALOGUE_PAD_MS as f64 / 1000.0;
    let lo = win_start_s - pad;
    let hi = win_end_s + pad;
    let in_window: Vec<&TranscriptWord> = words
        .iter()
        .filter(|w| {
            let mid = f64::from(w.start_s + w.end_s) / 2.0;
            mid >= lo && mid < hi
        })
        .collect();
    let heard = in_window
        .iter()
        .map(|w| w.word.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let sim = token_match_ratio(&exp, &normalize_tokens(&heard));
    let first_word_offset_s = in_window
        .first()
        .map(|w| f64::from(w.start_s) - win_start_s);

    let mut found_at_s = None;
    let verdict = if sim >= LINE_OK {
        DialogueVerdict::Ok
    } else {
        // Best-matching run of words anywhere in the film. It is somewhere
        // else when most of its words that belong to the line lie outside
        // this shot: a run that only borrows the last word of the shot
        // before is not.
        let span = exp.len() + 2;
        let mut best: (f32, Option<f64>) = (0.0, None);
        for i in 0..words.len() {
            let end = (i + span).min(words.len());
            let run = &words[i..end];
            let toks = normalize_tokens(
                &run.iter()
                    .map(|w| w.word.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            let s = token_match_ratio(&exp, &toks);
            if s > best.0 {
                let (mut outside, mut inside, mut first_outside) = (0, 0, None);
                for w in run
                    .iter()
                    .filter(|w| normalize_tokens(&w.word).iter().any(|t| exp.contains(t)))
                {
                    let mid = f64::from(w.start_s + w.end_s) / 2.0;
                    if mid >= lo && mid < hi {
                        inside += 1;
                    } else {
                        outside += 1;
                        first_outside.get_or_insert(f64::from(w.start_s));
                    }
                }
                best = (s, first_outside.filter(|_| outside > inside));
            }
        }
        // Misplaced only when it is somewhere else, and better heard there.
        if let Some(at) = best
            .1
            .filter(|_| best.0 >= LINE_FOUND_ELSEWHERE && best.0 > sim)
        {
            found_at_s = Some(at);
            DialogueVerdict::Misplaced
        } else if sim >= LINE_GARBLED {
            DialogueVerdict::Garbled
        } else {
            DialogueVerdict::Missing
        }
    };
    DialogueCheck {
        speaker: speaker.to_string(),
        expected: expected.to_string(),
        heard,
        similarity: sim,
        first_word_offset_s,
        found_at_s,
        timing_known: true,
        verdict,
    }
}

// ---------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------

/// Weights of the vision dimensions in [`VisionCritique::composite`]
/// (sum 1.0): who is on screen and whether the shot does what the script
/// says matter most.
pub const VISION_WEIGHTS: [(&str, f32); 6] = [
    ("identity", 0.25),
    ("adherence", 0.25),
    ("wardrobe", 0.15),
    ("location", 0.15),
    ("composition", 0.10),
    ("artifacts", 0.10),
];

/// Weight of the vision composite vs the dialogue match in a shot's base
/// score (renormalized over the components that exist).
pub const SHOT_VISION_WEIGHT: f32 = 0.7;
pub const SHOT_DIALOGUE_WEIGHT: f32 = 0.3;

pub fn vision_composite(s: &VisionScores) -> f32 {
    s.identity * 0.25
        + s.adherence * 0.25
        + s.wardrobe * 0.15
        + s.location * 0.15
        + s.composition * 0.10
        + s.artifacts * 0.10
}

/// Dialogue match on the 0–10 scale.
pub fn dialogue_points(check: &DialogueCheck) -> f32 {
    match check.verdict {
        DialogueVerdict::Ok | DialogueVerdict::Garbled => check.similarity * 10.0,
        DialogueVerdict::Misplaced => 5.0,
        DialogueVerdict::Missing => 0.0,
    }
}

/// Inputs to [`shot_score`]. Fractions are of the shot's full window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScoreInputs {
    /// Vision composite (0–10), `None` when not critiqued (or placeholder).
    pub vision: Option<f32>,
    /// [`dialogue_points`], `None` when the shot has no checked line.
    pub dialogue: Option<f32>,
    pub black_frac: f32,
    /// Frozen fraction; only counted for video takes (stills are static by
    /// design and penalized via `still_fallback`).
    pub frozen_frac: f32,
    /// Silence fraction on a dialogue shot whose line was not transcribed.
    pub dialogue_silence_frac: f32,
    pub still_fallback: bool,
    pub letterboxed: bool,
}

/// Shot score, 0–10:
///
/// `base` = weighted mean of the available components — vision composite
/// (weight 0.7) and dialogue match (0.3); 10 when neither ran (metrics-only
/// review). Then metric penalties are subtracted:
/// - black frames: 6 × fraction of the shot that is black;
/// - frozen picture on a video take: 4 × frozen fraction;
/// - silence on a dialogue shot without a transcript check: 4 × fraction;
/// - still/slate instead of a video take: 2;
/// - baked-in letterbox/pillarbox bars: 1.5.
///
/// Clamped to 0–10.
pub fn shot_score(inp: &ScoreInputs) -> f32 {
    let mut num = 0.0;
    let mut den = 0.0;
    if let Some(v) = inp.vision {
        num += SHOT_VISION_WEIGHT * v.clamp(0.0, 10.0);
        den += SHOT_VISION_WEIGHT;
    }
    if let Some(d) = inp.dialogue {
        num += SHOT_DIALOGUE_WEIGHT * d.clamp(0.0, 10.0);
        den += SHOT_DIALOGUE_WEIGHT;
    }
    let base = if den > 0.0 { num / den } else { 10.0 };
    let mut penalty = 6.0 * inp.black_frac.clamp(0.0, 1.0)
        + 4.0 * inp.frozen_frac.clamp(0.0, 1.0)
        + 4.0 * inp.dialogue_silence_frac.clamp(0.0, 1.0);
    if inp.still_fallback {
        penalty += 2.0;
    }
    if inp.letterboxed {
        penalty += 1.5;
    }
    (base - penalty).clamp(0.0, 10.0)
}

/// Duration-weighted mean of `(score, duration_ms)`; 0 when empty.
pub fn film_score(shots: &[(f32, u64)]) -> f32 {
    let total: u64 = shots.iter().map(|(_, d)| *d).sum();
    if total == 0 {
        return 0.0;
    }
    shots.iter().map(|(s, d)| s * *d as f32).sum::<f32>() / total as f32
}

fn weighted_mean(vals: impl Iterator<Item = (f32, u64)>) -> Option<f32> {
    let mut num = 0.0f32;
    let mut den = 0u64;
    for (v, d) in vals {
        num += v * d as f32;
        den += d;
    }
    (den > 0).then(|| num / den as f32)
}

// ---------------------------------------------------------------------------
// Critic prompt + parsing
// ---------------------------------------------------------------------------

const CRITIC_SYSTEM: &str = "You are a strict script supervisor and director of photography reviewing frames from an assembled AI-generated film. \
Compare the frames against the reference images and the shot description. Be specific and concrete: name who appears to be on screen versus who should be, \
call out wrong faces, hair, age, build or wardrobe versus the character references, wrong or inconsistent locations, actions that do not match the description, \
weak composition, generation artifacts (extra fingers, melted faces, warped objects, flicker) and any rendered text, subtitles or watermarks. \
Do not praise. Do not invent problems you cannot see. Score every dimension 0-10 where 10 is perfect (for artifacts, 10 means none). \
If the shot should show no particular person, score identity and wardrobe 10 unless an unexpected or inconsistent person appears. \
Account for every person visible in the frames, one entry each in `people`. Decide who each person is by comparing their face, hair, age and build with the cast reference images and written descriptions, never from the shot description alone: \
`who` is the cast member's name only when the person looks like that cast member; `extra` when the description calls for someone who is not in the cast (a passer-by, a crowd); `unknown` for anyone else, including someone standing where a cast member should be who does not look like them. \
`matches_reference` is `yes` or `no` against that cast member's reference image, or `no_reference` when you have nothing to compare. A person who is only similar (same age and hair colour, different face) is `no`. \
For each person also say where their eyes are, in `eyes`: `camera` when they look straight into the lens in any frame, as if at the viewer; `in_scene` when their eyes are on someone or something in the scene, on or off screen; `hidden` when their eyes cannot be seen (back to the camera, out of frame, shut, too small to tell). Look at the eyes themselves: a face turned toward the camera with the eyes on something else is `in_scene`. \
When the shot's blocking is given, check each person against it: someone on the wrong side of the frame, in the wrong place, or looking the wrong way or at the wrong thing is an `eyeline` issue. So is anyone looking into the lens whom the blocking does not have address the camera. \
Answer with JSON only, matching the schema.";

/// Strict JSON schema for the critic (objects closed, every property
/// required). `cast` is the film's whole cast: each person on screen must be
/// named as one of them, as an extra or as unknown.
pub fn critic_schema(cast: &[String]) -> Value {
    let score = |desc: &str| json!({"type": "integer", "description": desc});
    let mut who: Vec<&str> = cast.iter().map(String::as_str).collect();
    who.push(PERSON_EXTRA);
    who.push(PERSON_UNKNOWN);
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["scores", "people", "issues", "summary"],
        "properties": {
            "scores": {
                "type": "object",
                "additionalProperties": false,
                "required": ["identity", "wardrobe", "location", "adherence", "composition", "artifacts"],
                "properties": {
                    "identity": score("0-10: the right people, recognizable as their references"),
                    "wardrobe": score("0-10: costumes match the references and stay consistent"),
                    "location": score("0-10: the setting matches the location references and description"),
                    "adherence": score("0-10: frames show the described action, framing and camera"),
                    "composition": score("0-10: framing, staging, lighting quality"),
                    "artifacts": score("0-10: 10 = no generation artifacts")
                }
            },
            "people": {
                "type": "array",
                "description": "every person visible in the frames, one entry each",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["who", "description", "matches_reference", "eyes"],
                    "properties": {
                        "who": {"type": "string", "enum": who},
                        "description": {"type": "string", "description": "what this person looks like: apparent age, hair, build, clothing"},
                        "matches_reference": {"type": "string", "enum": ["yes", "no", "no_reference"]},
                        "eyes": {"type": "string", "enum": EyesOn::ALL, "description": "where their eyes are: camera = straight into the lens in any frame; in_scene = on someone or something in the scene; hidden = eyes cannot be seen"}
                    }
                }
            },
            "issues": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["category", "severity", "detail"],
                    "properties": {
                        "category": {"type": "string", "enum": IssueCategory::VISION},
                        "severity": {"type": "string", "enum": ["low", "medium", "high"]},
                        "detail": {"type": "string"}
                    }
                }
            },
            "summary": {"type": "string"}
        }
    })
}

/// One issue reported by the critic: category, severity, detail.
pub type CriticIssue = (IssueCategory, Severity, String);

/// Critic output after validation.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCritique {
    pub scores: VisionScores,
    /// People accounted for (empty for output in the older `people_seen`
    /// shape, which named nobody).
    pub people: Vec<PersonSeen>,
    pub people_seen: Vec<String>,
    pub issues: Vec<CriticIssue>,
    pub summary: String,
}

fn lenient_num(v: &Value) -> Option<f32> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then(|| (n as f32).clamp(0.0, 10.0))
}

fn parse_severity(raw: &str) -> Severity {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "critical" | "major" => Severity::High,
        "low" | "minor" => Severity::Low,
        _ => Severity::Medium,
    }
}

/// Parses critic output, tolerating code fences and prose around the JSON
/// object. `None` when no object with all six numeric scores is present.
/// A `who` outside `cast` (and not an extra) counts as unknown.
pub fn parse_critic_json(raw: &str, cast: &[String]) -> Option<ParsedCritique> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    let v: Value = serde_json::from_str(&raw[start..=end]).ok()?;
    let s = v.get("scores")?;
    let get = |k: &str| s.get(k).and_then(lenient_num);
    let scores = VisionScores {
        identity: get("identity")?,
        wardrobe: get("wardrobe")?,
        location: get("location")?,
        adherence: get("adherence")?,
        composition: get("composition")?,
        artifacts: get("artifacts")?,
    };
    let people: Vec<PersonSeen> = v
        .get("people")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|p| {
                    let raw_who = p.get("who").and_then(Value::as_str).unwrap_or("").trim();
                    let who = cast
                        .iter()
                        .find(|c| c.trim().eq_ignore_ascii_case(raw_who))
                        .cloned()
                        .unwrap_or_else(|| {
                            if raw_who.eq_ignore_ascii_case(PERSON_EXTRA) {
                                PERSON_EXTRA.to_string()
                            } else {
                                PERSON_UNKNOWN.to_string()
                            }
                        });
                    let matches_reference = match p
                        .get("matches_reference")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "yes" => RefMatch::Yes,
                        "no" => RefMatch::No,
                        _ => RefMatch::NoReference,
                    };
                    PersonSeen {
                        who,
                        description: p
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string(),
                        matches_reference,
                        eyes: EyesOn::parse(p.get("eyes").and_then(Value::as_str).unwrap_or("")),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let people_seen: Vec<String> = if people.is_empty() {
        v.get("people_seen")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        people
            .iter()
            .map(|p| {
                if p.description.is_empty() {
                    p.who.clone()
                } else {
                    format!("{}: {}", p.who, p.description)
                }
            })
            .collect()
    };
    let issues = v
        .get("issues")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|i| {
                    let detail = i.get("detail")?.as_str()?.trim();
                    if detail.is_empty() {
                        return None;
                    }
                    Some((
                        IssueCategory::from_vision(
                            i.get("category").and_then(Value::as_str).unwrap_or("other"),
                        ),
                        parse_severity(
                            i.get("severity")
                                .and_then(Value::as_str)
                                .unwrap_or("medium"),
                        ),
                        detail.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let summary = v
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some(ParsedCritique {
        scores,
        people,
        people_seen,
        issues,
        summary,
    })
}

/// Identity can score no higher than this when the wrong person, or a person
/// nobody asked for, is on screen.
pub const WRONG_PERSON_IDENTITY_CAP: f32 = 4.0;
/// Identity can score no higher than this when a character the shot calls
/// for is not on screen.
pub const MISSING_PERSON_IDENTITY_CAP: f32 = 6.0;

/// A character a shot calls for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPerson {
    pub name: String,
    /// They speak the shot's line on screen.
    pub speaks: bool,
}

/// What the people on screen add up to against who the shot calls for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeopleAccount {
    pub issues: Vec<CriticIssue>,
    /// People on screen the shot does not call for.
    pub unexpected: u32,
    /// Upper bound on the identity score, when someone is wrong or missing.
    pub identity_cap: Option<f32>,
}

/// Checks the critic's list of people against who the shot calls for.
///
/// The critic used to hand back one identity number, and scored a different
/// woman 9.8 as the lead. Here every person must be someone: an unknown
/// person, a cast member who does not match their reference and a cast
/// member the shot did not ask for are each named as an issue, and identity
/// is capped whatever number the critic gave.
pub fn account_for_people(expected: &[ExpectedPerson], people: &[PersonSeen]) -> PeopleAccount {
    let mut acct = PeopleAccount::default();
    let cap = |acct: &mut PeopleAccount, to: f32| {
        acct.identity_cap = Some(acct.identity_cap.map_or(to, |c: f32| c.min(to)));
    };
    let seen = |name: &str| people.iter().any(|p| p.who.eq_ignore_ascii_case(name));
    let missing: Vec<&ExpectedPerson> = expected.iter().filter(|e| !seen(&e.name)).collect();
    let missing_names = missing
        .iter()
        .map(|e| e.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let unknown: Vec<&PersonSeen> = people.iter().filter(|p| p.who == PERSON_UNKNOWN).collect();
    let looks = |p: &PersonSeen| {
        if p.description.is_empty() {
            String::new()
        } else {
            format!(": {}", p.description)
        }
    };

    for p in &unknown {
        acct.unexpected += 1;
        let detail = if missing.is_empty() {
            format!("a person nobody called for is on screen{}", looks(p))
        } else {
            format!(
                "an unrecognised person is on screen where {missing_names} should be{}",
                looks(p)
            )
        };
        acct.issues
            .push((IssueCategory::Identity, Severity::High, detail));
        cap(&mut acct, WRONG_PERSON_IDENTITY_CAP);
    }
    for p in people {
        if p.who == PERSON_UNKNOWN || p.who == PERSON_EXTRA {
            continue;
        }
        let called_for = expected.iter().any(|e| e.name.eq_ignore_ascii_case(&p.who));
        if !called_for {
            acct.unexpected += 1;
            acct.issues.push((
                IssueCategory::Identity,
                Severity::Medium,
                format!(
                    "{} is on screen but this shot does not call for them",
                    p.who
                ),
            ));
        } else if p.matches_reference == RefMatch::No {
            acct.issues.push((
                IssueCategory::Identity,
                Severity::High,
                format!("{} does not match their reference{}", p.who, looks(p)),
            ));
            cap(&mut acct, WRONG_PERSON_IDENTITY_CAP);
        }
    }
    // Someone unrecognised standing in for a missing character is already
    // reported above; otherwise the character is simply absent.
    if unknown.is_empty() {
        for e in &missing {
            acct.issues.push((
                IssueCategory::Adherence,
                if e.speaks {
                    Severity::High
                } else {
                    Severity::Medium
                },
                if e.speaks {
                    format!("{} speaks in this shot but is not on screen", e.name)
                } else {
                    format!("{} should be on screen and is not", e.name)
                },
            ));
            cap(&mut acct, MISSING_PERSON_IDENTITY_CAP);
        }
    }
    acct
}

/// Adherence can score no higher than this when someone looks into the
/// lens and nothing has them address the camera.
pub const LENS_STARE_ADHERENCE_CAP: f32 = 6.0;

/// What the eyes on screen add up to against the shot's blocking.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EyelineAccount {
    pub issues: Vec<CriticIssue>,
    /// People whose eyes could be seen.
    pub eyes_seen: u32,
    /// Of those, the ones looking into the lens unasked.
    pub lens_stares: u32,
    /// Upper bound on the adherence score, when anyone does.
    pub adherence_cap: Option<f32>,
}

/// Checks where the critic saw each person's eyes against the shot's
/// blocking.
///
/// In the film that prompted this (rendered 2026-12-22) most shots had the
/// characters looking at the audience, and no score moved: nothing asked
/// where anyone looked. Here a person looking into the lens is an issue
/// from the review itself, whatever the critic scored, unless the shot is
/// blocked with them addressing the camera.
pub fn account_for_eyelines(blocking: &Blocking, people: &[PersonSeen]) -> EyelineAccount {
    let mut acct = EyelineAccount::default();
    for p in people {
        if p.eyes == EyesOn::Hidden {
            continue;
        }
        acct.eyes_seen += 1;
        if p.eyes != EyesOn::Camera {
            continue;
        }
        let named = p.who != PERSON_UNKNOWN && p.who != PERSON_EXTRA;
        let blocked = named.then(|| blocking.subject(&p.who)).flatten();
        if blocked.is_some_and(|b| b.gaze == Some(Gaze::Camera)) {
            continue;
        }
        let who = if named {
            p.who.clone()
        } else {
            let kind = if p.who == PERSON_EXTRA {
                "An extra"
            } else {
                "An unrecognised person"
            };
            if p.description.is_empty() {
                kind.to_string()
            } else {
                format!("{kind} ({})", p.description)
            }
        };
        let meant = match blocked.map(|b| b.looks_at.trim()).filter(|t| !t.is_empty()) {
            Some(target) => format!("the shot has them looking at {target}"),
            None => "nothing has them address the camera".to_string(),
        };
        acct.lens_stares += 1;
        acct.issues.push((
            IssueCategory::Eyeline,
            Severity::High,
            format!("{who} looks into the lens; {meant}"),
        ));
        acct.adherence_cap = Some(LENS_STARE_ADHERENCE_CAP);
    }
    acct
}

/// The shot's blocking as the critic reads it: the scene's set, then where
/// the camera and each person stand and what each looks at. Empty when
/// nothing was blocked.
pub fn blocking_brief(staging: &str, blocking: &Blocking) -> String {
    let mut out = String::new();
    let staging = staging.trim();
    if !staging.is_empty() {
        out.push_str(&format!("The set: {staging}\n"));
    }
    if blocking.is_empty() {
        return out;
    }
    out.push_str("Blocking:");
    if !blocking.camera.is_empty() {
        out.push_str(&format!(" the camera is {}.", blocking.camera));
    }
    for b in &blocking.subjects {
        let mut parts: Vec<String> = Vec::new();
        if !b.place.is_empty() {
            parts.push(b.place.clone());
        }
        if let Some(side) = b.side {
            parts.push(match side {
                FrameSide::Left => "on the left of frame".to_string(),
                FrameSide::Center => "in the centre of frame".to_string(),
                FrameSide::Right => "on the right of frame".to_string(),
            });
        }
        let way = b.gaze.map(|g| match g {
            Gaze::ScreenLeft => "toward the left of frame",
            Gaze::ScreenRight => "toward the right of frame",
            Gaze::Down => "downward",
            Gaze::Up => "upward",
            Gaze::Away => "away from the camera",
            Gaze::Camera => "into the lens",
        });
        match (b.looks_at.is_empty(), way) {
            (false, Some(way)) => parts.push(format!("eyes on {}, {way}", b.looks_at)),
            (false, None) => parts.push(format!("eyes on {}", b.looks_at)),
            (true, Some(way)) => parts.push(format!("looking {way}")),
            (true, None) => {}
        }
        if parts.is_empty() {
            continue;
        }
        out.push_str(&format!(" {}: {}.", b.name, parts.join(", ")));
    }
    if !blocking.foreground.is_empty() {
        out.push_str(&format!(" Foreground: {}.", blocking.foreground));
    }
    if !blocking.background.is_empty() {
        out.push_str(&format!(" Background: {}.", blocking.background));
    }
    out.push('\n');
    out
}

/// A film-level or per-shot finding from a deterministic check:
/// shot number (`None` = the film), severity, detail, likely cause.
pub type Finding = (Option<u32>, Severity, String, Option<String>);

/// One spoken line and the voice that spoke it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpokenLine {
    pub shot_number: u32,
    pub speaker: String,
    /// What spoke: a voice (`"model/voice id"`), or `None` when it cannot
    /// be told.
    pub voice: Option<String>,
    /// The video model spoke the line in-picture, in a voice of its own.
    pub by_video_model: bool,
}

/// Checks that each character keeps one voice and no two share one.
///
/// Nothing here listens to the audio: it reads which voice each line was
/// generated with, which is exact and free. Returns the findings and a 0-10
/// score (the share of lines with nothing wrong); `None` when no line's
/// voice is known.
pub fn check_voices(lines: &[SpokenLine]) -> (Vec<Finding>, Option<f32>) {
    let mut findings: Vec<Finding> = Vec::new();
    let mut faulty: Vec<u32> = Vec::new();
    let known: Vec<&SpokenLine> = lines
        .iter()
        .filter(|l| l.voice.is_some() || l.by_video_model)
        .collect();
    if known.is_empty() {
        return (findings, None);
    }
    let shots_of = |ls: &[&SpokenLine]| {
        ls.iter()
            .map(|l| l.shot_number.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    // Speakers in order of first line.
    let mut speakers: Vec<&str> = Vec::new();
    for l in &known {
        if !speakers.iter().any(|s| s.eq_ignore_ascii_case(&l.speaker)) {
            speakers.push(&l.speaker);
        }
    }
    // The voice each speaker mostly has (ties go to the earliest).
    let mut main_voice: Vec<(&str, &str)> = Vec::new();
    for sp in &speakers {
        let mine: Vec<&SpokenLine> = known
            .iter()
            .copied()
            .filter(|l| l.speaker.eq_ignore_ascii_case(sp))
            .collect();
        let by_model: Vec<&SpokenLine> =
            mine.iter().copied().filter(|l| l.by_video_model).collect();
        if !by_model.is_empty() {
            findings.push((
                None,
                Severity::Medium,
                format!(
                    "{sp} is voiced by the video model in shot{} {}, not by a cast voice",
                    if by_model.len() == 1 { "" } else { "s" },
                    shots_of(&by_model)
                ),
                Some(
                    "the shot is set to joint sync; the video model picks its own voice each take"
                        .into(),
                ),
            ));
            faulty.extend(by_model.iter().map(|l| l.shot_number));
        }
        let mut voices: Vec<(&str, Vec<&SpokenLine>)> = Vec::new();
        for l in mine.iter().copied().filter(|l| !l.by_video_model) {
            let v = l.voice.as_deref().unwrap_or_default();
            match voices.iter_mut().find(|(k, _)| *k == v) {
                Some((_, ls)) => ls.push(l),
                None => voices.push((v, vec![l])),
            }
        }
        let Some(top) = voices.iter().map(|(_, ls)| ls.len()).max() else {
            continue;
        };
        let main = voices
            .iter()
            .find(|(_, ls)| ls.len() == top)
            .map(|(v, _)| *v)
            .unwrap_or_default();
        main_voice.push((sp, main));
        if voices.len() > 1 {
            findings.push((
                None,
                Severity::High,
                format!(
                    "{sp} speaks in {} different voices: {}",
                    voices.len(),
                    voices
                        .iter()
                        .map(|(v, ls)| format!("{v} in shot{} {}", if ls.len() == 1 { "" } else { "s" }, shots_of(ls)))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                Some("lines were generated on different speech models or before the voice was cast: regenerate the odd ones".into()),
            ));
            for (v, ls) in &voices {
                if *v != main {
                    faulty.extend(ls.iter().map(|l| l.shot_number));
                }
            }
        }
    }
    // Two characters, one voice.
    for (i, (a, va)) in main_voice.iter().enumerate() {
        let sharers: Vec<&str> = main_voice[i + 1..]
            .iter()
            .filter(|(_, vb)| vb == va)
            .map(|(b, _)| *b)
            .collect();
        let first = !main_voice[..i].iter().any(|(_, v)| v == va);
        if sharers.is_empty() || !first {
            continue;
        }
        findings.push((
            None,
            Severity::High,
            format!("{a} and {} share one voice ({va})", sharers.join(", ")),
            Some("cast a different voice for each character".into()),
        ));
        // The first speaker keeps the voice; the others' lines are wrong.
        for l in &known {
            if !l.by_video_model
                && l.voice.as_deref() == Some(*va)
                && sharers.iter().any(|b| b.eq_ignore_ascii_case(&l.speaker))
            {
                faulty.push(l.shot_number);
            }
        }
    }
    faulty.sort_unstable();
    faulty.dedup();
    let score = 10.0 * (known.len().saturating_sub(faulty.len()) as f32) / (known.len() as f32);
    (findings, Some(score.clamp(0.0, 10.0)))
}

/// What the pacing check needs to know about one shot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacingInput {
    pub shot_number: u32,
    pub duration_ms: u32,
    /// Last frame held because the take ended before the line.
    pub held_ms: u32,
    /// Length of the separately voiced line, when there is one.
    pub speech_ms: Option<u32>,
    pub speech_lead_ms: u32,
    /// Words in the shot's line (0 = no line).
    pub words: u32,
}

/// Slowest and fastest a line can be said and still sound spoken.
pub const MIN_WORDS_PER_S: f32 = 1.2;
pub const MAX_WORDS_PER_S: f32 = 4.5;
/// Silence after a line beyond which the shot drags.
pub const DEAD_AIR_MS: u32 = 1500;
/// A shot shorter than this cannot be read.
pub const FLASH_SHOT_MS: u32 = 700;

/// Checks the rhythm of the cut from the edit's own numbers.
///
/// Per shot: a frame held because the take ran out, silence left after a
/// line, a line said implausibly fast or slow, a shot too short to read.
/// Over the film: every line shot running the same length. Returns findings
/// and a 0-10 score: each shot loses a share by its worst finding (High 1,
/// Medium 0.6, Low 0.3).
pub fn check_pacing(shots: &[PacingInput]) -> (Vec<Finding>, Option<f32>) {
    if shots.is_empty() {
        return (Vec::new(), None);
    }
    let mut findings: Vec<Finding> = Vec::new();
    let mut lost = 0.0f32;
    for s in shots {
        let mut worst: Option<Severity> = None;
        let mut note = |sev: Severity, detail: String, cause: &str| {
            findings.push((Some(s.shot_number), sev, detail, Some(cause.to_string())));
            worst = Some(worst.map_or(sev, |w| w.max(sev)));
        };
        if s.held_ms > 0 {
            note(
                if s.held_ms >= 500 {
                    Severity::High
                } else {
                    Severity::Medium
                },
                format!(
                    "the last frame holds for {:.1}s: the take ends before the line does",
                    f64::from(s.held_ms) / 1000.0
                ),
                "shoot a longer take, or shorten the line",
            );
        }
        if let Some(speech) = s.speech_ms {
            let after = s.duration_ms.saturating_sub(s.speech_lead_ms + speech);
            if after > DEAD_AIR_MS {
                note(
                    Severity::Low,
                    format!(
                        "{:.1}s of nothing after the line",
                        f64::from(after) / 1000.0
                    ),
                    "trim the take to the line",
                );
            }
            if s.words >= 3 && speech > 0 {
                let rate = s.words as f32 / (speech as f32 / 1000.0);
                if rate > MAX_WORDS_PER_S {
                    note(
                        Severity::Medium,
                        format!("the line is rushed: {rate:.1} words a second"),
                        "the speech model cut the line short or sped it up: regenerate it",
                    );
                } else if rate < MIN_WORDS_PER_S {
                    note(
                        Severity::Low,
                        format!("the line drags: {rate:.1} words a second"),
                        "the speech take has long pauses or trailing silence",
                    );
                }
            }
        } else if s.duration_ms < FLASH_SHOT_MS {
            note(
                Severity::Low,
                format!(
                    "the shot lasts {:.1}s, too short to read",
                    f64::from(s.duration_ms) / 1000.0
                ),
                "lengthen the shot or drop it",
            );
        }
        lost += match worst {
            Some(Severity::High) => 1.0,
            Some(Severity::Medium) => 0.6,
            Some(Severity::Low) => 0.3,
            None => 0.0,
        };
    }
    // A cut whose line shots all run the same length ticks like a clock.
    let lines: Vec<f32> = shots
        .iter()
        .filter(|s| s.words > 0)
        .map(|s| s.duration_ms as f32)
        .collect();
    if lines.len() >= 5 {
        let mean = lines.iter().sum::<f32>() / lines.len() as f32;
        let var = lines.iter().map(|d| (d - mean).powi(2)).sum::<f32>() / lines.len() as f32;
        if mean > 0.0 && var.sqrt() / mean < 0.08 {
            findings.push((
                None,
                Severity::Low,
                format!(
                    "all {} line shots run about {:.1}s: the cut has one rhythm",
                    lines.len(),
                    mean / 1000.0
                ),
                Some("shot length is not following the lines as spoken".into()),
            ));
            lost += 0.3 * lines.len() as f32;
        }
    }
    let score = 10.0 * (1.0 - lost / shots.len() as f32);
    (findings, Some(score.clamp(0.0, 10.0)))
}

/// Most appearance comparisons one review will pay for.
pub const MAX_IDENTITY_COMPARISONS: usize = 60;
/// The cross-shot judge's three answers.
const IDENTITY_SAME: &str = "same person";
const IDENTITY_DIFFERENT: &str = "different person";
const IDENTITY_UNSEEN: &str = "cannot tell";
const IDENTITY_ANSWERS: [&str; 3] = [IDENTITY_SAME, IDENTITY_DIFFERENT, IDENTITY_UNSEEN];

/// 0-10: the share of checked shots in which the character matches.
pub fn consistency_score(checked: usize, outliers: usize) -> f32 {
    if checked == 0 {
        return 10.0;
    }
    10.0 * (checked.saturating_sub(outliers) as f32) / (checked as f32)
}

/// Characters a shot calls for (those it names plus those linked to it) and
/// the locations linked to it, by name.
fn shot_calls_for(
    shot: &Shot,
    named: &[&LibraryElement],
    element_by_id: &HashMap<&str, &LibraryElement>,
) -> (Vec<String>, Vec<String>) {
    let mut should: Vec<String> = named.iter().map(|e| e.name.clone()).collect();
    let mut location: Vec<String> = Vec::new();
    for id in &shot.linked_element_ids {
        if let Some(e) = element_by_id.get(id.as_str()) {
            match e.kind {
                ElementKind::Character | ElementKind::Creature => {
                    if !should.contains(&e.name) {
                        should.push(e.name.clone());
                    }
                }
                ElementKind::Location => location.push(e.name.clone()),
                _ => {}
            }
        }
    }
    (should, location)
}

/// A character's first reference image.
fn face_ref(e: &LibraryElement) -> Option<LabeledRef> {
    e.assets
        .iter()
        .find(|a| a.asset.kind == MediaKind::Image)
        .map(|a| LabeledRef {
            asset_id: a.asset.id.clone(),
            role: RefRole::Character,
            label: e.name.clone(),
        })
}

/// Whole-word, case-insensitive mention of `name` in `hay_lower`.
fn mentions(hay_lower: &str, name: &str) -> bool {
    let needle = name.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(pos) = hay_lower[from..].find(&needle) {
        let s = from + pos;
        let e = s + needle.len();
        let before_ok = hay_lower[..s]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = hay_lower[e..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        from = s + needle.len().max(1);
    }
    false
}

/// Characters (and creatures) a shot calls for. Once the scene plan has
/// decided who is on screen, the characters are those it linked: the action
/// text a shot carries describes the whole beat, and names people the camera
/// is not on. Until then, whoever the description and the on-screen speaker
/// name.
fn named_characters<'a>(shot: &Shot, characters: &'a [LibraryElement]) -> Vec<&'a LibraryElement> {
    let planned = shot.plan_source == "scene_plan";
    let mut hay = format!("{} {}", shot.title, shot.description);
    if !shot.dialogue_speaker.trim().is_empty() && !is_off_screen_speaker(&shot.dialogue_speaker) {
        hay.push(' ');
        hay.push_str(&clean_speaker(&shot.dialogue_speaker));
    }
    let hay = hay.to_lowercase();
    characters
        .iter()
        .filter(|c| {
            // The plan places characters only; anything else it had no say
            // over (a creature) is still read out of the text.
            if planned && c.kind == ElementKind::Character {
                shot.linked_element_ids.contains(&c.id)
            } else {
                mentions(&hay, &c.name)
            }
        })
        .collect()
}

fn has_image(e: &LibraryElement) -> bool {
    e.assets.iter().any(|a| a.asset.kind == MediaKind::Image)
}

/// Context the issue builder needs about one shot.
struct ShotFacts<'a> {
    shot: &'a Shot,
    /// The set of the shot's scene ([`Scene::staging`]).
    ///
    /// [`Scene::staging`]: crate::production::Scene::staging
    staging: &'a str,
    source: ShotSource,
    named: Vec<&'a LibraryElement>,
    linked_locations: usize,
    refs_dropped: bool,
}

fn likely_cause(cat: IssueCategory, f: &ShotFacts<'_>) -> Option<String> {
    match cat {
        IssueCategory::Identity | IssueCategory::Wardrobe => {
            let unlinked: Vec<&str> = f
                .named
                .iter()
                .filter(|e| !f.shot.linked_element_ids.contains(&e.id))
                .map(|e| e.name.as_str())
                .collect();
            if !unlinked.is_empty() {
                return Some(format!("shot not linked to {}", unlinked.join(", ")));
            }
            let no_ref: Vec<&str> = f
                .named
                .iter()
                .filter(|e| !has_image(e))
                .map(|e| e.name.as_str())
                .collect();
            if !no_ref.is_empty() {
                return Some(format!(
                    "{} has no reference image in the Library",
                    no_ref.join(", ")
                ));
            }
            if f.refs_dropped {
                return Some("reference images dropped (model reference limit)".into());
            }
            (f.source != ShotSource::VideoTake)
                .then(|| "no video take: storyboard still/slate shown".into())
        }
        IssueCategory::Location => {
            (f.linked_locations == 0).then(|| "shot not linked to a location element".into())
        }
        IssueCategory::Adherence => match f.source {
            ShotSource::VideoTake => None,
            ShotSource::Still => Some("no video take: storyboard still shown".into()),
            ShotSource::Slate => Some("no video take or still: slate shown".into()),
        },
        IssueCategory::TextOverlay => {
            Some("model rendered on-screen text; ask for no text/subtitles".into())
        }
        IssueCategory::Eyeline => f
            .shot
            .blocking
            .is_empty()
            .then(|| "shot has no blocking: nothing says where anyone stands or looks".into()),
        IssueCategory::Artifact => (f.source == ShotSource::VideoTake)
            .then(|| "generation artifact: re-roll the take".into()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// FFmpeg execution
// ---------------------------------------------------------------------------

fn run_ffmpeg(args: &[OsString]) -> Result<String, CoreError> {
    let out = Command::new(media::resolve_ffmpeg())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| CoreError::MediaTool(format!("failed to run ffmpeg: {e}")))?;
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        let tail: String = stderr
            .lines()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" / ");
        return Err(CoreError::MediaTool(format!("ffmpeg failed: {tail}")));
    }
    Ok(stderr)
}

fn os(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

fn analysis_args(master: &Path, with_audio: bool) -> Vec<OsString> {
    let mut a = os(&["-hide_banner", "-nostats", "-nostdin", "-i"]);
    a.push(master.into());
    a.extend(os(&[
        "-map",
        "0:v:0",
        "-vf",
        &format!(
            "blackdetect=d=0.2:pix_th=0.10,freezedetect=n=-60dB:d=0.5,cropdetect=limit=24:round=2:skip=0:reset=1,select=gt(scene\\,{SCENE_CUT_THRESHOLD}),metadata=print:key=lavfi.scene_score"
        ),
    ]));
    if with_audio {
        a.extend(os(&[
            "-map",
            "0:a:0",
            "-af",
            "silencedetect=n=-50dB:d=0.5,ebur128=peak=true:framelog=quiet",
        ]));
    }
    a.extend(os(&["-f", "null", "-"]));
    a
}

fn extract_frame(master: &Path, t_s: f64, width: u32, dst: &Path) -> Result<(), CoreError> {
    let mut a = os(&["-hide_banner", "-v", "error", "-nostdin", "-y", "-ss"]);
    a.push(format!("{t_s:.3}").into());
    a.push("-i".into());
    a.push(master.into());
    a.extend(os(&[
        "-frames:v",
        "1",
        "-vf",
        &format!("scale={width}:-2"),
        "-q:v",
        "3",
    ]));
    a.push(dst.into());
    run_ffmpeg(&a)?;
    if dst.is_file() {
        Ok(())
    } else {
        Err(CoreError::MediaTool(format!(
            "no frame extracted at {t_s:.3}s"
        )))
    }
}

fn contact_sheet(frames: &[PathBuf], dst: &Path) -> Result<(), CoreError> {
    if frames.len() == 1 {
        fs::copy(&frames[0], dst)?;
        return Ok(());
    }
    let mut a = os(&["-hide_banner", "-v", "error", "-nostdin", "-y"]);
    let mut graph = String::new();
    for (i, f) in frames.iter().enumerate() {
        a.push("-i".into());
        a.push(f.into());
        graph.push_str(&format!("[{i}:v]"));
    }
    graph.push_str(&format!("hstack=inputs={}", frames.len()));
    a.extend(os(&[
        "-filter_complex",
        &graph,
        "-frames:v",
        "1",
        "-q:v",
        "3",
    ]));
    a.push(dst.into());
    run_ffmpeg(&a).map(|_| ())
}

fn film_grid(frames: &[PathBuf], dst: &Path) -> Result<(), CoreError> {
    let n = frames.len();
    if n == 0 {
        return Err(CoreError::InvalidInput("no frames for film grid".into()));
    }
    let cols = n.min(5);
    let rows = n.div_ceil(cols);
    let mut a = os(&["-hide_banner", "-v", "error", "-nostdin", "-y"]);
    let mut graph = String::new();
    let mut labels = String::new();
    for (i, f) in frames.iter().enumerate() {
        a.push("-i".into());
        a.push(f.into());
        graph.push_str(&format!("[{i}:v]scale=320:-2,setsar=1[t{i}];"));
        labels.push_str(&format!("[t{i}]"));
    }
    graph.push_str(&format!(
        "{labels}concat=n={n}:v=1:a=0,tile={cols}x{rows}:padding=4:margin=4:color=black"
    ));
    a.extend(os(&[
        "-filter_complex",
        &graph,
        "-frames:v",
        "1",
        "-q:v",
        "3",
    ]));
    a.push(dst.into());
    run_ffmpeg(&a).map(|_| ())
}

fn extract_wav(master: &Path, dst: &Path) -> Result<Vec<u8>, CoreError> {
    let mut a = os(&["-hide_banner", "-v", "error", "-nostdin", "-y", "-i"]);
    a.push(master.into());
    a.extend(os(&[
        "-vn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
    ]));
    a.push(dst.into());
    run_ffmpeg(&a)?;
    let bytes = fs::read(dst)?;
    let _ = fs::remove_file(dst);
    Ok(bytes)
}

/// Inputs to the blocking media stage.
struct MediaJob {
    master: PathBuf,
    work_dir: PathBuf,
    /// Write contact sheets + grid (only with an `out_dir`).
    sheets: bool,
    frames: bool,
    windows: Vec<ShotWindow>,
    cut_indices: Vec<u32>,
    frames_per_shot: u32,
    want_audio: bool,
}

struct MediaOut {
    width: u32,
    height: u32,
    duration_s: f64,
    has_audio: bool,
    analysis: Result<AnalysisLog, String>,
    frames: Vec<Vec<(f64, PathBuf)>>,
    sheets: Vec<Option<PathBuf>>,
    grid: Option<PathBuf>,
    audio: Option<Result<Vec<u8>, String>>,
    notes: Vec<String>,
}

fn run_media_job(job: MediaJob) -> Result<MediaOut, CoreError> {
    let probe = media::probe_media(&job.master, "master.mp4")?;
    let width = probe.width.unwrap_or(0);
    let height = probe.height.unwrap_or(0);
    let duration_s = probe
        .duration_ms
        .map(|d| f64::from(d) / 1000.0)
        .unwrap_or(0.0);
    let mut notes = Vec::new();

    let analysis = run_ffmpeg(&analysis_args(&job.master, probe.has_audio))
        .map(|stderr| parse_analysis_stderr(&stderr, duration_s))
        .map_err(|e| e.to_string());

    let mut frames = vec![Vec::new(); job.windows.len()];
    let mut sheets = vec![None; job.windows.len()];
    let mut grid = None;
    if job.frames {
        let frames_dir = job.work_dir.join("frames");
        fs::create_dir_all(&frames_dir)?;
        let fw = (width.clamp(2, FRAME_MAX_WIDTH) / 2) * 2;
        for (i, win) in job.windows.iter().enumerate() {
            let n = job.cut_indices[i];
            for (k, t) in frame_times_ms(win, job.frames_per_shot)
                .into_iter()
                .enumerate()
            {
                let dst = frames_dir.join(format!("shot-{n:03}-f{}.jpg", k + 1));
                let t_s = ms_to_secs(t);
                match extract_frame(&job.master, t_s, fw, &dst) {
                    Ok(()) => frames[i].push((t_s, dst)),
                    Err(e) => notes.push(format!("shot #{n}: frame at {t_s:.2}s failed: {e}")),
                }
            }
            if job.sheets && !frames[i].is_empty() {
                let dst = job.work_dir.join(format!("shot-{n:03}-sheet.jpg"));
                let paths: Vec<PathBuf> = frames[i].iter().map(|(_, p)| p.clone()).collect();
                match contact_sheet(&paths, &dst) {
                    Ok(()) => sheets[i] = Some(dst),
                    Err(e) => notes.push(format!("shot #{n}: contact sheet failed: {e}")),
                }
            }
        }
        if job.sheets {
            let mids: Vec<PathBuf> = frames
                .iter()
                .filter(|f| !f.is_empty())
                .map(|f| f[f.len() / 2].1.clone())
                .collect();
            if !mids.is_empty() {
                let dst = job.work_dir.join("film-grid.jpg");
                match film_grid(&mids, &dst) {
                    Ok(()) => grid = Some(dst),
                    Err(e) => notes.push(format!("film grid failed: {e}")),
                }
            }
        }
    }

    let audio = job.want_audio.then(|| {
        if probe.has_audio {
            extract_wav(&job.master, &job.work_dir.join("review-audio.wav"))
                .map_err(|e| e.to_string())
        } else {
            Err("master has no audio stream".to_string())
        }
    });

    Ok(MediaOut {
        width,
        height,
        duration_s,
        has_audio: probe.has_audio,
        analysis,
        frames,
        sheets,
        grid,
        audio,
        notes,
    })
}

/// Removes a staging directory on drop.
struct DirGuard(Option<PathBuf>);

impl Drop for DirGuard {
    fn drop(&mut self) {
        if let Some(d) = self.0.take() {
            let _ = fs::remove_dir_all(d);
        }
    }
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Transcription models in preference order: the one routed for the task
/// (`(provider, model)`), then the studio's default order
/// ([`ai::ranked_for`]). Providers with an open account alert go last:
/// transcription is interchangeable, so a provider that's out of credits
/// shouldn't block the review.
fn rank_transcribers(
    models: &[ModelSpec],
    alerted: &[String],
    routed: Option<(&str, &str)>,
) -> Vec<ModelSpec> {
    // A stable sort keeps the default order within each group.
    let mut usable: Vec<ModelSpec> = ai::ranked_for(models, ProductionTask::Transcribe)
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    usable.sort_by_key(|m| {
        (
            alerted.contains(&m.provider_id),
            routed != Some((m.provider_id.as_str(), m.model_id.as_str())),
        )
    });
    usable
}

fn usd_cents(usd: f64) -> u32 {
    if !usd.is_finite() || usd <= 0.0 {
        0
    } else {
        ((usd * 100.0) - 1e-6).ceil().max(1.0) as u32
    }
}

// ---------------------------------------------------------------------------
// The review
// ---------------------------------------------------------------------------

/// Per-shot accumulator.
struct ShotWork {
    black_ms: u64,
    frozen_ms: u64,
    frozen_tail: bool,
    silence_ms: u64,
}

impl StudioStore {
    /// Reviews a video's assembled master. See the module docs.
    pub async fn review_video(
        &self,
        secrets: &SecretStore,
        video_id: &str,
        opts: ReviewOptions,
    ) -> Result<FilmReview, CoreError> {
        let detail = self.get_video_detail(video_id)?;
        if detail.shots.is_empty() {
            return Err(CoreError::InvalidInput(
                "the video has no shots to review".into(),
            ));
        }
        let project_id = detail.video.project_id.clone();
        let mut notes: Vec<String> = Vec::new();
        let mut issues: Vec<ReviewIssue> = Vec::new();

        // 1. Master + shot windows.
        let mut asm = self.get_or_create_assembly(video_id)?;
        let mut assembled_for_review = false;
        let master_ok = asm
            .master_blob_sha256
            .as_ref()
            .and_then(|sha| self.cas.blob_path(sha).ok())
            .is_some_and(|p| p.is_file());
        if asm.master_asset_id.is_none() || !master_ok {
            let (_, a) = self.assemble_video_master(video_id)?;
            asm = a;
            assembled_for_review = true;
            notes.push("no master cut existed; assembled one for this review".into());
        }
        let master_asset_id = asm
            .master_asset_id
            .clone()
            .ok_or_else(|| CoreError::NotFound(format!("master cut for video {video_id}")))?;
        let master_sha = asm
            .master_blob_sha256
            .clone()
            .ok_or_else(|| CoreError::NotFound(format!("master blob for video {video_id}")))?;
        let master_path = self.cas.blob_path(&master_sha)?;
        let master_stale = asm.is_stale && !assembled_for_review;
        if master_stale {
            issues.push(ReviewIssue {
                shot_number: None,
                category: IssueCategory::Pipeline,
                severity: Severity::High,
                detail: format!(
                    "master cut is stale ({}); shot windows are computed from the current edit and may not line up",
                    asm.stale_reason.as_deref().unwrap_or("edit changed")
                ),
                likely_cause: Some("edit changed since the last assembly: re-assemble".into()),
                source: IssueSource::Pipeline,
            });
        }

        let takes = self.list_video_takes(video_id)?;
        let selected_video: Vec<Option<&Take>> = detail
            .shots
            .iter()
            .map(|s| {
                takes
                    .iter()
                    .find(|t| t.shot_id == s.id && t.modality == "video" && t.is_selected)
            })
            .collect();
        let planned: Vec<(u32, ShotSource)> = detail
            .shots
            .iter()
            .zip(&selected_video)
            .map(|(s, t)| {
                let speech = takes
                    .iter()
                    .find(|t| t.shot_id == s.id && t.modality == "speech" && t.is_selected);
                planned_shot_input(s, *t, speech)
            })
            .collect();
        let durations: Vec<u32> = planned.iter().map(|p| p.0).collect();
        let (windows, fade_ms, expected_ms) =
            master_shot_windows(&durations, &asm.transition_kind, asm.transition_ms);

        // Output / work directories.
        let out_dir = match &opts.out_dir {
            Some(d) => {
                fs::create_dir_all(d)?;
                // Absolute, so FFmpeg never reads a path as an option.
                Some(fs::canonicalize(d)?)
            }
            None => None,
        };
        let (work_dir, _guard) = match &out_dir {
            Some(d) => (d.clone(), DirGuard(None)),
            None => {
                let d = next_staging_path(&self.data_dir, "review", "");
                fs::create_dir_all(&d)?;
                (d.clone(), DirGuard(Some(d)))
            }
        };

        // 2-3. Media analysis, frames, sheets, audio (blocking FFmpeg work).
        let frames_per_shot = opts.frames_per_shot.clamp(1, 8);
        let job = MediaJob {
            master: master_path.clone(),
            work_dir: work_dir.clone(),
            sheets: out_dir.is_some(),
            frames: out_dir.is_some() || opts.vision,
            windows: windows.clone(),
            cut_indices: (1..=windows.len() as u32).collect(),
            frames_per_shot,
            want_audio: opts.transcribe,
        };
        let media = tokio::task::spawn_blocking(move || run_media_job(job))
            .await
            .map_err(|e| CoreError::MediaTool(format!("review media task failed: {e}")))??;
        notes.extend(media.notes.iter().cloned());

        let duration_s = media.duration_s;
        let (log, analysis_error) = match &media.analysis {
            Ok(l) => (l.clone(), None),
            Err(e) => {
                notes.push(format!("film analysis unavailable: {e}"));
                (AnalysisLog::default(), Some(e.clone()))
            }
        };

        // Library context for likely causes and the critic prompt.
        let elements = self.list_library_elements(Some(&project_id), true, None)?;
        // Whoever can be on screen as themselves: characters and creatures.
        let characters: Vec<LibraryElement> = elements
            .iter()
            .filter(|e| matches!(e.kind, ElementKind::Character | ElementKind::Creature))
            .cloned()
            .collect();
        let element_by_id: HashMap<&str, &LibraryElement> =
            elements.iter().map(|e| (e.id.as_str(), e)).collect();
        // This film's cast: every character a shot links or names. The
        // critic is shown all of them for every shot, so it can tell a cast
        // member in the wrong shot from a stranger.
        let film_cast: Vec<&LibraryElement> = characters
            .iter()
            .filter(|c| {
                detail.shots.iter().any(|s| {
                    s.linked_element_ids.contains(&c.id)
                        || named_characters(s, std::slice::from_ref(*c)).len() == 1
                })
            })
            .collect();

        // Segment attribution.
        let mut work: Vec<ShotWork> = (0..windows.len())
            .map(|_| ShotWork {
                black_ms: 0,
                frozen_ms: 0,
                frozen_tail: false,
                silence_ms: 0,
            })
            .collect();
        let shot_nums = |idx: &[usize]| -> Vec<u32> {
            idx.iter().map(|&i| detail.shots[i].shot_number).collect()
        };
        let seg = |(s, e): (f64, f64)| Segment {
            start_s: s,
            end_s: e,
            shot_numbers: shot_nums(&overlapping_shots(&windows, s, e)),
        };
        for &(s, e) in &log.black {
            for i in overlapping_shots(&windows, s, e) {
                let w = &windows[i];
                work[i].black_ms += overlap_ms(secs_to_ms(s), secs_to_ms(e), w.start_ms, w.end_ms);
            }
        }
        // A black stretch is also frozen; report it once, as black.
        let frozen: Vec<(f64, f64)> = log
            .frozen
            .iter()
            .copied()
            .filter(|&(fs_, fe)| {
                !log.black
                    .iter()
                    .any(|&(bs, be)| bs <= fs_ + 0.05 && be >= fe - 0.05)
            })
            .collect();
        for &(s, e) in &frozen {
            for i in overlapping_shots(&windows, s, e) {
                let w = &windows[i];
                work[i].frozen_ms += overlap_ms(secs_to_ms(s), secs_to_ms(e), w.start_ms, w.end_ms);
                let (_, ce) = w.clean();
                if secs_to_ms(e) + 100 >= ce {
                    work[i].frozen_tail = true;
                }
            }
        }
        for &(s, e) in &log.silences {
            for i in overlapping_shots(&windows, s, e) {
                let w = &windows[i];
                work[i].silence_ms +=
                    overlap_ms(secs_to_ms(s), secs_to_ms(e), w.start_ms, w.end_ms);
            }
        }

        // Letterbox per shot (cropdetect, excluding black stretches).
        let letterboxed: Vec<bool> = windows
            .iter()
            .map(|w| {
                if media.width == 0 || media.height == 0 {
                    return false;
                }
                let (a, b) = w.clean();
                let samples: Vec<&(f64, u32, u32)> = log
                    .crops
                    .iter()
                    .filter(|(t, _, _)| {
                        let ms = secs_to_ms(*t);
                        ms >= a && ms < b && !log.black.iter().any(|&(bs, be)| *t >= bs && *t <= be)
                    })
                    .collect();
                if samples.len() < 3 {
                    return false;
                }
                let barred = samples
                    .iter()
                    .filter(|(_, cw, ch)| {
                        (*cw as f32) < media.width as f32 * 0.92
                            || (*ch as f32) < media.height as f32 * 0.92
                    })
                    .count();
                barred * 5 >= samples.len() * 4
            })
            .collect();

        // Film metrics + film-level issues.
        let planned_ms: u64 = detail.shots.iter().map(|s| u64::from(s.duration_ms)).sum();
        let metrics = FilmMetrics {
            duration_s,
            expected_duration_s: ms_to_secs(expected_ms),
            planned_duration_s: ms_to_secs(planned_ms),
            width: media.width,
            height: media.height,
            aspect_ratio: if media.height > 0 {
                f64::from(media.width) / f64::from(media.height)
            } else {
                0.0
            },
            planned_width: detail.video.width,
            planned_height: detail.video.height,
            has_audio: media.has_audio,
            transition_kind: asm.transition_kind.clone(),
            crossfade_ms: fade_ms,
            expected_cuts: windows.len().saturating_sub(1) as u32,
            detected_cuts: log.cuts.len() as u32,
            cut_times_s: log.cuts.clone(),
            black_segments: log.black.iter().copied().map(seg).collect(),
            frozen_segments: frozen.iter().copied().map(seg).collect(),
            silences: log.silences.iter().copied().map(seg).collect(),
            integrated_lufs: log.integrated_lufs,
            loudness_range_lu: log.loudness_range_lu,
            true_peak_dbfs: log.true_peak_dbfs,
            analysis_error,
        };
        self.film_level_issues(&metrics, &windows, &detail.shots, &log, &mut issues);

        // 4. Vision critique.
        let staging_of = |shot: &Shot| -> &str {
            detail
                .scenes
                .iter()
                .find(|sc| sc.id == shot.scene_id)
                .map_or("", |sc| sc.staging.as_str())
        };
        let mut cost = ReviewCost::default();
        let mut vision: Vec<Option<VisionCritique>> = vec![None; windows.len()];
        if opts.vision {
            match self.route_for(secrets, ProductionTask::ContinuityReview) {
                Err(e) => notes.push(format!("vision critique unavailable: {e}")),
                Ok(spec) => {
                    let max_images = match spec.constraints.max_reference_images {
                        0 => 6,
                        n => n as usize,
                    };
                    for (i, shot) in detail.shots.iter().enumerate() {
                        if media.frames[i].is_empty() {
                            continue;
                        }
                        let facts = ShotFacts {
                            shot,
                            staging: staging_of(shot),
                            source: planned[i].1,
                            named: named_characters(shot, &characters),
                            linked_locations: 0,
                            refs_dropped: false,
                        };
                        match self
                            .critique_shot(
                                secrets,
                                &project_id,
                                &detail.video.title,
                                (i, detail.shots.len()),
                                &facts,
                                &windows[i],
                                &media.frames[i],
                                max_images,
                                &element_by_id,
                                &film_cast,
                                opts.confirm_paid,
                            )
                            .await
                        {
                            Ok(outcome) => {
                                cost.job_ids.push(outcome.job_id.clone());
                                cost.cents += outcome.cents;
                                cost.unknown |= outcome.cost_unknown;
                                match outcome.result {
                                    Ok((critique, found)) => {
                                        let f = ShotFacts {
                                            refs_dropped: outcome.refs_dropped,
                                            linked_locations: linked_locations(
                                                shot,
                                                &element_by_id,
                                            ),
                                            ..facts
                                        };
                                        for (cat, sev, detail_text) in found {
                                            issues.push(ReviewIssue {
                                                shot_number: Some(shot.shot_number),
                                                category: cat,
                                                severity: sev,
                                                detail: detail_text,
                                                likely_cause: likely_cause(cat, &f),
                                                source: IssueSource::Vision,
                                            });
                                        }
                                        vision[i] = Some(critique);
                                    }
                                    // A shot nobody looked at is not a
                                    // footnote: its scores say nothing
                                    // about its pictures.
                                    Err(why) => issues.push(ReviewIssue {
                                        shot_number: Some(shot.shot_number),
                                        category: IssueCategory::Pipeline,
                                        severity: Severity::High,
                                        detail: format!("The pictures were not judged: {why}"),
                                        likely_cause: None,
                                        source: IssueSource::Pipeline,
                                    }),
                                }
                            }
                            Err(e) => {
                                let budget = matches!(e, CoreError::BudgetExceeded(_));
                                notes.push(format!(
                                    "vision critique stopped at shot #{}: {e}",
                                    shot.shot_number
                                ));
                                if budget {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        // 4b. Cross-shot identity: the same face in every shot.
        let mut cast_consistency: Vec<CharacterConsistency> = Vec::new();
        if opts.vision {
            let calls_for: Vec<Vec<String>> = detail
                .shots
                .iter()
                .map(|s| shot_calls_for(s, &named_characters(s, &characters), &element_by_id).0)
                .collect();
            match self
                .cross_shot_identity(
                    secrets,
                    &project_id,
                    &film_cast,
                    &detail.shots,
                    &calls_for,
                    &media.frames,
                    opts.confirm_paid,
                    &mut cost,
                    &mut notes,
                )
                .await
            {
                Ok(found) => cast_consistency = found,
                Err(e) => notes.push(format!("cross-shot identity check unavailable: {e}")),
            }
            for c in &cast_consistency {
                for o in &c.outliers {
                    let Some(i) = detail
                        .shots
                        .iter()
                        .position(|s| s.shot_number == o.shot_number)
                    else {
                        continue;
                    };
                    // The shot's own identity score cannot stand.
                    if let Some(v) = vision[i].as_mut() {
                        v.scores.identity = v.scores.identity.min(WRONG_PERSON_IDENTITY_CAP);
                        v.composite = vision_composite(&v.scores);
                    }
                    let shot = &detail.shots[i];
                    let facts = ShotFacts {
                        shot,
                        staging: staging_of(shot),
                        source: planned[i].1,
                        named: named_characters(shot, &characters),
                        linked_locations: linked_locations(shot, &element_by_id),
                        refs_dropped: false,
                    };
                    issues.push(ReviewIssue {
                        shot_number: Some(o.shot_number),
                        category: IssueCategory::Identity,
                        severity: Severity::High,
                        detail: format!(
                            "{} does not look like the same person as in {}: {}",
                            c.character,
                            if c.compared_with == "reference" {
                                "their reference".to_string()
                            } else {
                                c.compared_with.clone()
                            },
                            o.reason
                        ),
                        likely_cause: likely_cause(IssueCategory::Identity, &facts)
                            .or_else(|| Some("the face drifted between shots".into())),
                        source: IssueSource::Vision,
                    });
                }
            }
        }

        // 5. Dialogue check.
        let mut transcript: Option<TranscriptInfo> = None;
        let mut words: Vec<TranscriptWord> = Vec::new();
        // Only the shots with a line are listened to; a film with none is
        // not transcribed at all.
        let lines: Vec<(f64, f64, &str)> = detail
            .shots
            .iter()
            .zip(&windows)
            .map(|(shot, w)| {
                (
                    ms_to_secs(w.start_ms),
                    ms_to_secs(w.end_ms),
                    shot.dialogue_line.as_str(),
                )
            })
            .collect();
        let stretches = line_stretches(&lines, duration_s);
        // The shots whose lines were listened for. A line nobody listened
        // for is not reported as not heard.
        let mut listened: Vec<usize> = Vec::new();
        if let Some(audio) = media.audio.as_ref().filter(|_| !stretches.is_empty()) {
            match audio {
                Err(e) => notes.push(format!("transcription unavailable: {e}")),
                Ok(wav) => match self
                    .transcribe_master(
                        secrets,
                        &project_id,
                        video_id,
                        wav,
                        duration_s,
                        &stretches,
                        opts.confirm_paid,
                    )
                    .await
                {
                    Err(e) => notes.push(format!("transcription unavailable: {e}")),
                    Ok(heard) => {
                        cost.transcription_cents = heard.cents;
                        cost.cents += heard.cents;
                        cost.unknown |= heard.cost_unknown;
                        notes.extend(heard.note);
                        words = heard.words;
                        listened = heard.shots;
                        transcript = Some(heard.info);
                    }
                },
            }
        }
        if media.audio.is_some() {
            let past_the_end: Vec<String> = detail
                .shots
                .iter()
                .enumerate()
                .filter(|(i, shot)| {
                    !shot.dialogue_line.trim().is_empty() && !stretches.iter().any(|s| s.shot == *i)
                })
                .map(|(_, shot)| shot.shot_number.to_string())
                .collect();
            if !past_the_end.is_empty() {
                notes.push(format!(
                    "the film ends before shot {}: its line was not listened for",
                    past_the_end.join(", ")
                ));
            }
        }

        // 6. Per-shot assembly of results, issues, scores.
        let mut shots_out = Vec::with_capacity(windows.len());
        for (i, shot) in detail.shots.iter().enumerate() {
            let w = &windows[i];
            let win_ms = w.duration_ms().max(1);
            let source = planned[i].1;
            let has_dialogue = !shot.dialogue_line.trim().is_empty();
            let n = shot.shot_number;
            let mut push = |category, severity, detail: String, cause: Option<String>, src| {
                issues.push(ReviewIssue {
                    shot_number: Some(n),
                    category,
                    severity,
                    detail,
                    likely_cause: cause,
                    source: src,
                });
            };

            let black_frac = work[i].black_ms as f32 / win_ms as f32;
            if work[i].black_ms > 0 {
                let edge = (i == 0 || i + 1 == windows.len()) && work[i].black_ms < 1000;
                push(
                    IssueCategory::BlackFrames,
                    if black_frac >= 0.5 {
                        Severity::High
                    } else if edge {
                        Severity::Low
                    } else {
                        Severity::Medium
                    },
                    format!(
                        "{:.1}s of black ({:.0}% of the shot)",
                        ms_to_secs(work[i].black_ms),
                        black_frac * 100.0
                    ),
                    Some(match source {
                        ShotSource::VideoTake if edge => "fade from/to black in the take".into(),
                        ShotSource::VideoTake => {
                            "take contains black frames (failed or faded generation)".into()
                        }
                        _ => "still/slate is black or very dark".into(),
                    }),
                    IssueSource::Metrics,
                );
            }

            let frozen_frac = if source == ShotSource::VideoTake {
                work[i].frozen_ms as f32 / win_ms as f32
            } else {
                0.0
            };
            if source == ShotSource::VideoTake && work[i].frozen_ms > 0 {
                let take_short = selected_video[i].is_some_and(|t| {
                    t.duration_ms.saturating_sub(t.trim_in_ms) + 50 < planned[i].0
                });
                let cause = if work[i].frozen_tail && take_short {
                    let t = selected_video[i].map(|t| t.duration_ms).unwrap_or(0);
                    format!(
                        "take is {:.1}s but the shot holds {:.1}s: last frame frozen",
                        ms_to_secs(u64::from(t)),
                        ms_to_secs(u64::from(planned[i].0))
                    )
                } else {
                    "video model produced a static clip: re-roll the take".into()
                };
                push(
                    IssueCategory::Frozen,
                    if frozen_frac >= 0.5 {
                        Severity::High
                    } else {
                        Severity::Medium
                    },
                    format!(
                        "picture frozen for {:.1}s ({:.0}% of the shot)",
                        ms_to_secs(work[i].frozen_ms),
                        frozen_frac * 100.0
                    ),
                    Some(cause),
                    IssueSource::Metrics,
                );
            }
            if source != ShotSource::VideoTake {
                push(
                    IssueCategory::Adherence,
                    Severity::Medium,
                    match source {
                        ShotSource::Still => "no motion: storyboard still held for the shot".into(),
                        _ => "no picture: color slate shown for the shot".into(),
                    },
                    Some(if source == ShotSource::Still {
                        "no video take selected".into()
                    } else {
                        "no video take or storyboard still".into()
                    }),
                    IssueSource::Pipeline,
                );
            }
            if letterboxed[i] {
                push(
                    IssueCategory::Aspect,
                    Severity::Medium,
                    "black bars (pillarbox/letterbox) baked into the picture".into(),
                    Some("aspect mismatch: take generated at a different aspect ratio".into()),
                    IssueSource::Metrics,
                );
            }

            // Dialogue.
            let mut dialogue = None;
            let silence_frac = work[i].silence_ms as f32 / win_ms as f32;
            let mut dialogue_silence_frac = 0.0;
            if has_dialogue {
                let speaker = clean_speaker(&shot.dialogue_speaker);
                let audio_source = dialogue_audio_source(shot, &takes, selected_video[i]);
                if let Some(t) = transcript.as_ref().filter(|_| listened.contains(&i)) {
                    let check = check_dialogue_line(
                        &speaker,
                        &shot.dialogue_line,
                        &words,
                        &t.text,
                        ms_to_secs(w.start_ms),
                        ms_to_secs(w.end_ms),
                    );
                    let cause = if audio_source {
                        None
                    } else {
                        Some(
                            "no dialogue audio: select a speech take or a joint-audio video take"
                                .to_string(),
                        )
                    };
                    match check.verdict {
                        DialogueVerdict::Ok => {}
                        DialogueVerdict::Garbled => push(
                            IssueCategory::Dialogue,
                            Severity::Medium,
                            format!(
                                "line garbled ({:.0}% of words heard): expected \"{}\", heard \"{}\"",
                                check.similarity * 100.0,
                                check.expected,
                                check.heard
                            ),
                            cause.or_else(|| Some("TTS/lip-sync mispronounced or line cut off".into())),
                            IssueSource::Dialogue,
                        ),
                        DialogueVerdict::Misplaced => push(
                            IssueCategory::Dialogue,
                            Severity::Medium,
                            format!(
                                "line \"{}\" heard at {:.1}s, outside the shot ({:.1}-{:.1}s)",
                                check.expected,
                                check.found_at_s.unwrap_or(0.0),
                                ms_to_secs(w.start_ms),
                                ms_to_secs(w.end_ms)
                            ),
                            Some("dialogue out of sync with picture: speech take longer than the shot or trims shifted".into()),
                            IssueSource::Dialogue,
                        ),
                        DialogueVerdict::Missing => push(
                            IssueCategory::Dialogue,
                            Severity::High,
                            format!("line \"{}\" ({speaker}) not heard", check.expected),
                            cause.or_else(|| Some("dialogue missing".into())),
                            IssueSource::Dialogue,
                        ),
                    }
                    dialogue = Some(check);
                } else if silence_frac >= 0.6 {
                    dialogue_silence_frac = silence_frac;
                    push(
                        IssueCategory::Silence,
                        Severity::High,
                        format!(
                            "dialogue shot is silent for {:.0}% of its length",
                            silence_frac * 100.0
                        ),
                        Some(if audio_source {
                            "dialogue missing".into()
                        } else {
                            "dialogue missing: no speech take or joint-audio take selected".into()
                        }),
                        IssueSource::Metrics,
                    );
                } else if !audio_source {
                    push(
                        IssueCategory::Dialogue,
                        Severity::Medium,
                        "dialogue shot has no dialogue audio source".into(),
                        Some("no speech take or joint-audio take selected".into()),
                        IssueSource::Pipeline,
                    );
                }
            }

            let v = vision[i].as_ref();
            let score = shot_score(&ScoreInputs {
                vision: v.filter(|c| !c.placeholder).map(|c| c.composite),
                dialogue: dialogue.as_ref().map(dialogue_points),
                black_frac,
                frozen_frac,
                dialogue_silence_frac,
                still_fallback: source != ShotSource::VideoTake,
                letterboxed: letterboxed[i],
            });
            let (cs, ce) = w.clean();
            shots_out.push(ShotReview {
                shot_id: shot.id.clone(),
                shot_number: shot.shot_number,
                cut_index: i as u32 + 1,
                title: shot.title.clone(),
                source,
                start_s: ms_to_secs(w.start_ms),
                end_s: ms_to_secs(w.end_ms),
                clean_start_s: ms_to_secs(cs),
                clean_end_s: ms_to_secs(ce),
                has_dialogue,
                frame_times_s: media.frames[i].iter().map(|(t, _)| *t).collect(),
                frames: if out_dir.is_some() {
                    media.frames[i].iter().map(|(_, p)| path_str(p)).collect()
                } else {
                    Vec::new()
                },
                contact_sheet: media.sheets[i].as_deref().map(path_str),
                vision: vision[i].clone(),
                dialogue,
                black_s: ms_to_secs(work[i].black_ms),
                frozen_s: ms_to_secs(work[i].frozen_ms),
                silence_s: ms_to_secs(work[i].silence_ms),
                letterboxed: letterboxed[i],
                score,
                issue_count: 0,
            });
        }

        // 6b. Voice and pacing, from the edit's own records.
        let mut spoken: Vec<SpokenLine> = Vec::new();
        let mut pacing_in: Vec<PacingInput> = Vec::with_capacity(detail.shots.len());
        for (i, shot) in detail.shots.iter().enumerate() {
            let video = selected_video[i];
            let speech = takes
                .iter()
                .find(|t| t.shot_id == shot.id && t.modality == "speech" && t.is_selected);
            let timing = crate::assembly::shot_timing(shot, video, speech);
            let has_line = !shot.dialogue_line.trim().is_empty();
            let by_video_model = has_line
                && video
                    .is_some_and(|v| v.has_audio && v.use_take_audio && v.audio_role == "dialogue");
            let speech = speech.filter(|_| has_line && !by_video_model);
            pacing_in.push(PacingInput {
                shot_number: shot.shot_number,
                duration_ms: timing.duration_ms,
                held_ms: timing.held_ms,
                speech_ms: speech.map(|t| t.duration_ms),
                speech_lead_ms: timing.speech_lead_ms,
                words: shot.dialogue_line.split_whitespace().count() as u32,
            });
            if has_line && (by_video_model || speech.is_some()) {
                let speaker = clean_speaker(&shot.dialogue_speaker);
                let voice = match speech {
                    Some(t) => self.spoken_voice(&project_id, &speaker, t)?,
                    None => None,
                };
                spoken.push(SpokenLine {
                    shot_number: shot.shot_number,
                    speaker,
                    voice,
                    by_video_model,
                });
            }
        }
        let (voice_findings, voice_score) = check_voices(&spoken);
        let (pacing_findings, pacing_score) = check_pacing(&pacing_in);
        for (category, source, found) in [
            (IssueCategory::Voice, IssueSource::Pipeline, voice_findings),
            (IssueCategory::Pacing, IssueSource::Metrics, pacing_findings),
        ] {
            for (shot_number, severity, detail, likely_cause) in found {
                issues.push(ReviewIssue {
                    shot_number,
                    category,
                    severity,
                    detail,
                    likely_cause,
                    source,
                });
            }
        }

        // Order issues and count them per shot.
        issues.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then(a.shot_number.unwrap_or(0).cmp(&b.shot_number.unwrap_or(0)))
        });
        for s in &mut shots_out {
            s.issue_count = issues
                .iter()
                .filter(|i| i.shot_number == Some(s.shot_number))
                .count() as u32;
        }

        let dur = |i: usize| windows[i].duration_ms();
        let critiqued = || {
            shots_out
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.vision.as_ref().filter(|v| !v.placeholder).map(|v| (i, v)))
        };
        let cross_shot_identity = weighted_mean(
            cast_consistency
                .iter()
                .map(|c| (c.score, c.shots_checked.len() as u64)),
        );
        let shots_mean = film_score(
            &shots_out
                .iter()
                .enumerate()
                .map(|(i, s)| (s.score, dur(i)))
                .collect::<Vec<_>>(),
        );
        // A stranger standing in for a character is never compared with
        // that character across shots (the shot does not link them), so
        // strangers count against how the film holds together directly.
        let expected_cast = expected_cast_score(
            critiqued().count(),
            critiqued().filter(|(_, v)| v.unexpected_people > 0).count(),
        );
        // Whoever looks at the audience has left the scene, in every shot
        // they do it: eyelines are a property of the film, like the cast.
        let lens_stares: u32 = critiqued().map(|(_, v)| v.lens_stares).sum();
        let eyes_seen = critiqued()
            .flat_map(|(_, v)| v.people.iter())
            .filter(|p| p.eyes != EyesOn::Hidden)
            .count();
        let eyelines = eyeline_score(eyes_seen, lens_stares as usize);
        let (overall, continuity) = overall_score(
            shots_mean,
            [
                cross_shot_identity,
                voice_score,
                pacing_score,
                expected_cast,
                eyelines,
            ],
        );
        let scores = FilmScores {
            overall,
            cross_shot_identity,
            voice: voice_score,
            pacing: pacing_score,
            continuity,
            expected_cast,
            eyelines,
            lens_stares: eyelines.is_some().then_some(lens_stares),
            shots_not_judged: opts
                .vision
                .then(|| (shots_out.len() - critiqued().count()) as u32),
            unexpected_people: critiqued()
                .next()
                .is_some()
                .then(|| critiqued().map(|(_, v)| v.unexpected_people).sum()),
            identity: weighted_mean(critiqued().map(|(i, v)| (v.scores.identity, dur(i)))),
            wardrobe: weighted_mean(critiqued().map(|(i, v)| (v.scores.wardrobe, dur(i)))),
            location: weighted_mean(critiqued().map(|(i, v)| (v.scores.location, dur(i)))),
            adherence: weighted_mean(critiqued().map(|(i, v)| (v.scores.adherence, dur(i)))),
            composition: weighted_mean(critiqued().map(|(i, v)| (v.scores.composition, dur(i)))),
            artifacts: weighted_mean(critiqued().map(|(i, v)| (v.scores.artifacts, dur(i)))),
            dialogue: {
                let d: Vec<f32> = shots_out
                    .iter()
                    .filter_map(|s| s.dialogue.as_ref().map(dialogue_points))
                    .collect();
                (!d.is_empty()).then(|| d.iter().sum::<f32>() / d.len() as f32)
            },
        };

        let review = FilmReview {
            video_id: video_id.to_string(),
            title: detail.video.title.clone(),
            master_asset_id,
            master_path: path_str(&master_path),
            assembled_for_review,
            master_stale,
            scores,
            metrics,
            shots: shots_out,
            issues,
            transcript,
            notes,
            cost,
            out_dir: out_dir.as_deref().map(path_str),
            film_grid: media.grid.as_deref().map(path_str),
            reviewed_at_ms: unix_millis().to_string(),
            cast_consistency,
        };

        // 7. Report files.
        if let Some(d) = &out_dir {
            fs::write(
                d.join("review.json"),
                serde_json::to_string_pretty(&review)?,
            )?;
            fs::write(d.join("review.md"), render_markdown(&review))?;
        }
        Ok(review)
    }

    fn film_level_issues(
        &self,
        m: &FilmMetrics,
        windows: &[ShotWindow],
        shots: &[Shot],
        log: &AnalysisLog,
        issues: &mut Vec<ReviewIssue>,
    ) {
        let mut film = |category, severity, detail: String, cause: Option<&str>, src| {
            issues.push(ReviewIssue {
                shot_number: None,
                category,
                severity,
                detail,
                likely_cause: cause.map(str::to_string),
                source: src,
            });
        };
        if m.duration_s > 0.0 && (m.duration_s - m.expected_duration_s).abs() > 0.5 {
            film(
                IssueCategory::Duration,
                Severity::High,
                format!(
                    "master is {:.2}s but the current edit should run {:.2}s",
                    m.duration_s, m.expected_duration_s
                ),
                Some("master stale or assembled from different takes: re-assemble"),
                IssueSource::Pipeline,
            );
        }
        if m.planned_duration_s > 0.0
            && (m.expected_duration_s - m.planned_duration_s).abs() > 0.1 * m.planned_duration_s
        {
            film(
                IssueCategory::Duration,
                Severity::Low,
                format!(
                    "cut runs {:.1}s vs {:.1}s planned",
                    m.expected_duration_s, m.planned_duration_s
                ),
                Some("take durations/trims (or crossfades) differ from the shot plan"),
                IssueSource::Metrics,
            );
        }
        if m.width > 0 && m.height > 0 && m.planned_width > 0 && m.planned_height > 0 {
            let want = f64::from(m.planned_width) / f64::from(m.planned_height);
            if (m.aspect_ratio / want - 1.0).abs() > 0.02 {
                film(
                    IssueCategory::Aspect,
                    Severity::Medium,
                    format!(
                        "master is {}x{} ({:.3}:1) but the video is set to {}x{} ({want:.3}:1)",
                        m.width, m.height, m.aspect_ratio, m.planned_width, m.planned_height
                    ),
                    Some("aspect mismatch"),
                    IssueSource::Metrics,
                );
            }
        }
        if m.analysis_error.is_none() {
            if !m.has_audio {
                film(
                    IssueCategory::Silence,
                    Severity::Medium,
                    "master has no audio stream".into(),
                    Some("assembly produced no audio"),
                    IssueSource::Metrics,
                );
            } else {
                let silent: f64 = m.silences.iter().map(|s| s.end_s - s.start_s).sum();
                if m.duration_s > 0.0 && silent >= 0.9 * m.duration_s {
                    film(
                        IssueCategory::Silence,
                        Severity::Medium,
                        format!("film is silent for {silent:.1}s of {:.1}s", m.duration_s),
                        Some("no music, effects or dialogue mixed"),
                        IssueSource::Metrics,
                    );
                }
                match m.integrated_lufs {
                    Some(i) if i > -60.0 && !(-27.0..=-10.0).contains(&i) => film(
                        IssueCategory::Loudness,
                        Severity::Low,
                        format!("integrated loudness {i:.1} LUFS (aim for about -16 to -14)"),
                        Some(if i < -27.0 {
                            "mix too quiet: raise dialogue/music gain"
                        } else {
                            "mix too loud: lower gains"
                        }),
                        IssueSource::Metrics,
                    ),
                    _ => {}
                }
                if let Some(p) = m.true_peak_dbfs
                    && p > -1.0
                {
                    film(
                        IssueCategory::Loudness,
                        Severity::Medium,
                        format!("true peak {p:.1} dBFS (clipping risk above -1)"),
                        Some("mix too hot: lower gains"),
                        IssueSource::Metrics,
                    );
                }
            }
        }
        // A cut detected well inside a shot means the take itself jumps.
        for &t in &log.cuts {
            let ms = secs_to_ms(t);
            let near_boundary = windows
                .iter()
                .skip(1)
                .any(|w| ms + 500 >= w.start_ms && ms <= w.start_ms + w.overlap_in_ms + 500);
            let in_black = log
                .black
                .iter()
                .any(|&(bs, be)| t >= bs - 0.1 && t <= be + 0.1);
            if near_boundary || in_black {
                continue;
            }
            if let Some(i) = windows
                .iter()
                .position(|w| ms >= w.start_ms && ms < w.end_ms)
            {
                issues.push(ReviewIssue {
                    shot_number: Some(shots[i].shot_number),
                    category: IssueCategory::Continuity,
                    severity: Severity::Low,
                    detail: format!("hard cut detected inside the shot at {t:.2}s"),
                    likely_cause: Some("take contains a scene change or jump".into()),
                    source: IssueSource::Metrics,
                });
            }
        }
    }

    /// The voice that spoke a speech take, as `"model/voice id"`. `None`
    /// when it cannot be told (no job on record, or the offline demo, whose
    /// placeholder tone is nobody's voice).
    fn spoken_voice(
        &self,
        project_id: &str,
        speaker: &str,
        take: &Take,
    ) -> Result<Option<String>, CoreError> {
        let Some(job) = take.job_id.as_deref().and_then(|id| self.get_job(id).ok()) else {
            return Ok(None);
        };
        if job.provider_id == "demo" {
            return Ok(None);
        }
        let spec = self
            .provider_models(&job.provider_id)
            .unwrap_or_default()
            .into_iter()
            .find(|m| m.model_id == job.model_id);
        let model_default = || {
            spec.as_ref()
                .and_then(|m| m.constraints.voices.first())
                .map_or_else(|| "default".to_string(), |v| v.id.clone())
        };
        let voice = match self.job_speech_voices(&job.id)? {
            Some(asked) => asked
                .into_iter()
                .next()
                .flatten()
                .unwrap_or_else(model_default),
            // A take from before jobs recorded their voice. Adapters then
            // spoke the cast voice when the model had it and otherwise fell
            // back, without a word, to the model's first voice.
            None => {
                let cast = self
                    .cast_voice_for(project_id, speaker, Some((&job.provider_id, &job.model_id)))?
                    .voice_id;
                match (cast, &spec) {
                    (Some(id), Some(m))
                        if m.constraints.voices.is_empty() || m.offers_voice(&id) =>
                    {
                        id
                    }
                    (Some(id), None) => id,
                    _ => model_default(),
                }
            }
        };
        Ok(Some(format!("{}/{voice}", job.model_id)))
    }

    /// Checks that each character looks like the same person in every shot
    /// that calls for them.
    ///
    /// The per-shot critic judges one shot at a time, so a face that drifts
    /// a little each shot passes every time. Here each appearance is put
    /// beside the character's reference (or their first appearance when
    /// there is none) and a judge answers one question: same person,
    /// different person, or cannot tell. "Different" names the shot and what
    /// differs; "cannot tell" (back to camera, too small) blames nobody.
    ///
    /// Every answer is paid for, so whatever stops the pass early (a failed
    /// call, the comparison limit) the verdicts already in hand are kept.
    #[allow(clippy::too_many_arguments)]
    async fn cross_shot_identity(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        film_cast: &[&LibraryElement],
        shots: &[Shot],
        calls_for: &[Vec<String>],
        frames: &[Vec<(f64, PathBuf)>],
        confirm_paid: bool,
        cost: &mut ReviewCost,
        notes: &mut Vec<String>,
    ) -> Result<Vec<CharacterConsistency>, CoreError> {
        let mut out = Vec::new();
        let mut asked = 0usize;
        let mut stopped: Option<String> = None;
        // Only the offline demo is answering: it cannot see, so there is
        // nothing to report and nothing more to ask.
        let mut demo_only = false;
        // One imported frame per shot, however many characters it is asked about.
        let mut imported: HashMap<u32, String> = HashMap::new();
        let mut frame_ref = |shot_number: u32, path: &Path| -> Result<LabeledRef, CoreError> {
            let asset_id = match imported.get(&shot_number) {
                Some(id) => id.clone(),
                None => {
                    let asset = self.import_media_file_as(
                        path,
                        &format!("review-shot{shot_number:03}-face.jpg"),
                        Some(project_id),
                        "review_frame",
                        &json!({"kind": "review_frame", "shot_number": shot_number}).to_string(),
                    )?;
                    imported.insert(shot_number, asset.id.clone());
                    asset.id
                }
            };
            Ok(LabeledRef {
                asset_id,
                role: RefRole::Object,
                label: format!("frame from shot {shot_number}"),
            })
        };
        for who in film_cast {
            if stopped.is_some() || demo_only {
                break;
            }
            // One frame per shot that calls for them: the middle of the shot.
            let mut appearances: Vec<(u32, &Path)> = shots
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    calls_for[*i]
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(&who.name))
                        && !frames[*i].is_empty()
                })
                .map(|(i, s)| (s.shot_number, frames[i][frames[i].len() / 2].1.as_path()))
                .collect();
            if appearances.len() < 2 {
                continue;
            }
            if asked >= MAX_IDENTITY_COMPARISONS {
                stopped = Some(format!("after {MAX_IDENTITY_COMPARISONS} comparisons"));
                break;
            }
            let (anchor, compared_with, anchor_words) = match face_ref(who) {
                Some(r) => (
                    r,
                    "reference".to_string(),
                    format!("the reference image of {}", who.name),
                ),
                None => {
                    let (n, path) = appearances.remove(0);
                    (
                        LabeledRef {
                            role: RefRole::Character,
                            label: who.name.clone(),
                            ..frame_ref(n, path)?
                        },
                        format!("shot {n}"),
                        format!("{} as first seen, in shot {n}", who.name),
                    )
                }
            };
            let written = if who.description.trim().is_empty() {
                who.prompt_notes.trim()
            } else {
                who.description.trim()
            };
            let mut entry = CharacterConsistency {
                character: who.name.clone(),
                compared_with,
                shots_checked: Vec::new(),
                not_judged: Vec::new(),
                outliers: Vec::new(),
                score: 10.0,
            };
            for (n, path) in appearances {
                if asked >= MAX_IDENTITY_COMPARISONS {
                    stopped = Some(format!("after {MAX_IDENTITY_COMPARISONS} comparisons"));
                    break;
                }
                asked += 1;
                let name = &who.name;
                let request = DecideRequest {
                    project_id: Some(project_id.to_string()),
                    context: if written.is_empty() {
                        String::new()
                    } else {
                        format!("{name} as written: {written}")
                    },
                    images: vec![anchor.clone(), frame_ref(n, path)?],
                    target_kind: "review_identity".into(),
                    target_id: Some(who.id.clone()),
                    confirm_paid,
                    ..DecideRequest::among(
                        format!(
                            "Image 1 is {anchor_words}. Image 2 is a frame from shot {n}, which should show {name}. \
                             Is {name} in image 2 the same person as in image 1? Judge face shape, apparent age, \
                             hair colour and style, and build. Ignore pose, expression, lighting and clothing. \
                             Answer \"{IDENTITY_UNSEEN}\" when image 2 does not show them well enough to judge: \
                             nobody in frame, back to the camera, too small or too dark. \
                             If you answer \"{IDENTITY_DIFFERENT}\", the reason says what differs."
                        ),
                        IDENTITY_ANSWERS,
                    )
                };
                let decision = match self.decide(secrets, request).await {
                    Ok(d) => d,
                    Err(e) => {
                        stopped = Some(format!("({e})"));
                        break;
                    }
                };
                cost.job_ids.push(decision.job_id.clone());
                cost.cents += decision.cents;
                if decision.placeholder {
                    // Its answer is no verdict. After real answers, it means
                    // the judge gave out part-way.
                    if asked > 1 {
                        stopped = Some("(no connected model can judge images)".to_string());
                    } else {
                        demo_only = true;
                    }
                    break;
                }
                match decision.choice.as_str() {
                    IDENTITY_UNSEEN => entry.not_judged.push(n),
                    choice => {
                        entry.shots_checked.push(n);
                        if choice == IDENTITY_DIFFERENT {
                            entry.outliers.push(IdentityOutlier {
                                shot_number: n,
                                reason: decision.reason,
                            });
                        }
                    }
                }
            }
            if !entry.shots_checked.is_empty() {
                entry.score = consistency_score(entry.shots_checked.len(), entry.outliers.len());
                out.push(entry);
            }
        }
        if let Some(why) = stopped {
            notes.push(format!(
                "cross-shot identity check stopped early {why}; the verdicts so far are kept"
            ));
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn critique_shot(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        film_title: &str,
        (idx, total): (usize, usize),
        facts: &ShotFacts<'_>,
        win: &ShotWindow,
        frames: &[(f64, PathBuf)],
        max_images: usize,
        element_by_id: &HashMap<&str, &LibraryElement>,
        film_cast: &[&LibraryElement],
        confirm_paid: bool,
    ) -> Result<CritiqueOutcome, CoreError> {
        let shot = facts.shot;
        let max_images = max_images.max(1);
        let frames = &frames[..frames.len().min(max_images)];

        let (should, location) = shot_calls_for(shot, &facts.named, element_by_id);
        let called_for =
            |e: &LibraryElement| should.iter().any(|n| n.eq_ignore_ascii_case(&e.name));

        // References, most useful first: the faces this shot calls for, the
        // shot's other references (location, props), then the rest of the
        // cast, so a cast member in the wrong shot is told from a stranger.
        let face = face_ref;
        let ctx = self.shot_generation_context(&shot.id)?;
        let mut wanted: Vec<LabeledRef> = film_cast
            .iter()
            .filter(|e| called_for(e))
            .filter_map(|e| face(e))
            .collect();
        // The cast's own images are chosen above and below; everything else
        // the shot links (costume, location, props) is what it is judged
        // against.
        let cast_images: HashSet<&str> = film_cast
            .iter()
            .flat_map(|e| e.assets.iter().map(|a| a.asset.id.as_str()))
            .collect();
        wanted.extend(
            ctx.references
                .into_iter()
                .filter(|r| !cast_images.contains(r.asset_id.as_str())),
        );
        wanted.extend(
            film_cast
                .iter()
                .filter(|e| !called_for(e))
                .filter_map(|e| face(e)),
        );
        wanted.dedup_by(|a, b| a.asset_id == b.asset_id);

        // Frames go in separately while everything fits. When references
        // would be cut to make room, the frames share one contact sheet
        // instead: losing a face to compare against costs more than detail.
        let as_sheet = frames.len() > 1 && frames.len() + wanted.len() > max_images;
        let mut refs: Vec<LabeledRef> = Vec::new();
        if as_sheet {
            let paths: Vec<PathBuf> = frames.iter().map(|(_, p)| p.clone()).collect();
            let sheet =
                paths[0].with_file_name(format!("shot-{:03}-critic-sheet.jpg", shot.shot_number));
            contact_sheet(&paths, &sheet)?;
            let asset = self.import_media_file_as(
                &sheet,
                &format!("review-shot{:03}-sheet.jpg", shot.shot_number),
                Some(project_id),
                "review_frame",
                &json!({"kind": "review_frame", "shot_id": shot.id}).to_string(),
            )?;
            refs.push(LabeledRef {
                asset_id: asset.id,
                role: RefRole::Object,
                label: "frames".into(),
            });
        } else {
            for (k, (_, path)) in frames.iter().enumerate() {
                let asset = self.import_media_file_as(
                    path,
                    &format!("review-shot{:03}-f{}.jpg", shot.shot_number, k + 1),
                    Some(project_id),
                    "review_frame",
                    &json!({"kind": "review_frame", "shot_id": shot.id}).to_string(),
                )?;
                refs.push(LabeledRef {
                    asset_id: asset.id,
                    role: RefRole::Object,
                    label: format!("frame {}", k + 1),
                });
            }
        }
        let budget = max_images.saturating_sub(refs.len());
        let refs_dropped = wanted.len() > budget;
        let shot_refs: Vec<LabeledRef> = wanted.into_iter().take(budget).collect();

        // Prompt.
        let mut p = format!(
            "Film: \"{film_title}\". Shot {} (#{} of {total} in the cut): \"{}\".\n",
            shot.shot_number,
            idx + 1,
            shot.title
        );
        p.push_str(&format!(
            "Planned: {} framing, {}mm lens, {} camera.",
            shot.framing, shot.lens_mm, shot.camera_movement
        ));
        if !shot.lighting_note.trim().is_empty() {
            p.push_str(&format!(" Lighting: {}.", shot.lighting_note.trim()));
        }
        p.push_str(&format!("\nDescription: {}\n", shot.description.trim()));
        p.push_str(&blocking_brief(facts.staging, &shot.blocking));
        if !shot.dialogue_line.trim().is_empty() {
            let off = is_off_screen_speaker(&shot.dialogue_speaker);
            p.push_str(&format!(
                "Dialogue: {} {}says \"{}\"{}\n",
                clean_speaker(&shot.dialogue_speaker),
                if off { "(off screen) " } else { "" },
                shot.dialogue_line.trim(),
                if off {
                    ""
                } else {
                    " (the speaker should be on screen)"
                }
            ));
        }
        p.push_str(&format!(
            "Who should be on screen: {}.\n",
            if should.is_empty() {
                "no specific character".to_string()
            } else {
                should.join(", ")
            }
        ));
        // Written cast descriptions, so identity is judged against the
        // character even when no reference image reached this shot (the
        // first review scored a dark-haired stranger 8/10 as "MARA" because
        // it had nothing to compare against).
        // The whole cast is described, not only who this shot calls for.
        let mut cast_members: Vec<&LibraryElement> = film_cast.to_vec();
        for name in &should {
            if let Some(e) = element_by_id.values().find(|e| {
                matches!(e.kind, ElementKind::Character | ElementKind::Creature)
                    && e.name.eq_ignore_ascii_case(name)
            }) && !cast_members.iter().any(|c| c.id == e.id)
            {
                cast_members.push(e);
            }
        }
        let cast_names: Vec<String> = cast_members.iter().map(|e| e.name.clone()).collect();
        let described: Vec<String> = cast_members
            .iter()
            .filter_map(|e| {
                let d = if e.description.trim().is_empty() {
                    e.prompt_notes.trim()
                } else {
                    e.description.trim()
                };
                (!d.is_empty()).then(|| format!("{}: {d}", e.name))
            })
            .collect();
        if !described.is_empty() {
            p.push_str(&format!(
                "The film's cast as written: {}. Judge identity and wardrobe against these descriptions even without a reference image: a person whose age, hair or clothing contradicts them is the wrong person (identity 4 or lower).\n",
                described.join("; ")
            ));
        }
        if !cast_names.is_empty() {
            p.push_str(&format!(
                "In `people`, name each person as one of: {}, extra, unknown.\n",
                cast_names.join(", ")
            ));
        }
        if !location.is_empty() {
            p.push_str(&format!("Location: {}.\n", location.join(", ")));
        }
        let (cs, ce) = win.clean();
        let times = frames
            .iter()
            .map(|(t, _)| format!("{t:.2}s"))
            .collect::<Vec<_>>()
            .join(", ");
        if as_sheet {
            p.push_str(&format!(
                "Image 1: {} frames sampled from the cut at {times}, side by side in time order (shot runs {:.2}-{:.2}s).\n",
                frames.len(),
                ms_to_secs(cs),
                ms_to_secs(ce)
            ));
        } else {
            p.push_str(&format!(
                "Images 1-{}: frames sampled from the cut at {times} (shot runs {:.2}-{:.2}s).\n",
                refs.len(),
                ms_to_secs(cs),
                ms_to_secs(ce)
            ));
        }
        if shot_refs.is_empty() {
            p.push_str("No reference images are linked to this shot.\n");
        } else {
            for (k, r) in shot_refs.iter().enumerate() {
                let role = match r.role {
                    RefRole::Character => "character",
                    RefRole::Location => "location",
                    RefRole::Style => "style",
                    RefRole::Object => "object",
                };
                let label = if r.label.is_empty() {
                    "unnamed"
                } else {
                    r.label.as_str()
                };
                p.push_str(&format!(
                    "Image {}: reference for {role} {label}.\n",
                    refs.len() + k + 1
                ));
            }
        }
        p.push_str("Review the frames: account for every person on screen and where their eyes are, then who appears versus who should, wardrobe, location, whether the action matches the description, composition and artifacts.");
        refs.extend(shot_refs);

        let req = SubmitJobRequest {
            project_id: Some(project_id.to_string()),
            target_kind: "review".into(),
            target_id: Some(shot.id.clone()),
            confirm_paid,
            ..SubmitJobRequest::new(ProductionTask::ContinuityReview, p)
        };
        debug_assert_eq!(req.modality, Modality::Text);
        let res = self
            .run_job_with(
                secrets,
                req,
                JobExtras {
                    references: refs,
                    system: Some(CRITIC_SYSTEM.to_string()),
                    json_schema: Some(critic_schema(&cast_names)),
                    ..JobExtras::default()
                },
            )
            .await?;
        let job = res.job;
        let result = if job.status != JobStatus::Completed {
            Err(job
                .error_message
                .clone()
                .unwrap_or_else(|| "the critic did not finish".to_string()))
        } else {
            match job
                .output_text
                .as_deref()
                .and_then(|raw| parse_critic_json(raw, &cast_names))
            {
                None => Err("the critic's answer could not be read".to_string()),
                Some(mut parsed) => {
                    let placeholder = job.provider_id == "demo";
                    // Every person must be someone. A placeholder answer
                    // saw nothing, so there is nobody to account for.
                    let account = if placeholder {
                        PeopleAccount::default()
                    } else {
                        let expected: Vec<ExpectedPerson> = should
                            .iter()
                            .map(|name| ExpectedPerson {
                                name: name.clone(),
                                speaks: !shot.dialogue_line.trim().is_empty()
                                    && !is_off_screen_speaker(&shot.dialogue_speaker)
                                    && clean_speaker(&shot.dialogue_speaker)
                                        .eq_ignore_ascii_case(name),
                            })
                            .collect();
                        account_for_people(&expected, &parsed.people)
                    };
                    if let Some(cap) = account.identity_cap {
                        parsed.scores.identity = parsed.scores.identity.min(cap);
                    }
                    // And everyone's eyes must be somewhere in the scene.
                    let eyelines = if placeholder {
                        EyelineAccount::default()
                    } else {
                        account_for_eyelines(&shot.blocking, &parsed.people)
                    };
                    if let Some(cap) = eyelines.adherence_cap {
                        parsed.scores.adherence = parsed.scores.adherence.min(cap);
                    }
                    let mut issues = account.issues;
                    issues.extend(eyelines.issues);
                    issues.extend(parsed.issues);
                    Ok((
                        VisionCritique {
                            composite: vision_composite(&parsed.scores),
                            scores: parsed.scores,
                            people: parsed.people,
                            unexpected_people: account.unexpected,
                            lens_stares: eyelines.lens_stares,
                            people_seen: parsed.people_seen,
                            summary: parsed.summary,
                            provider: job.provider_id.clone(),
                            model: job.model_id.clone(),
                            job_id: job.id.clone(),
                            placeholder,
                        },
                        issues,
                    ))
                }
            }
        };
        Ok(CritiqueOutcome {
            job_id: job.id,
            cents: job.actual_cost_cents.unwrap_or(0),
            cost_unknown: job.cost_unknown,
            refs_dropped,
            result,
        })
    }

    /// Listens for the film's lines, shot by shot (see [`line_stretches`]),
    /// as one job on the ledger ([`ProductionTask::Transcribe`],
    /// `target_kind` `review_transcript`). The words come back on the film's
    /// clock. With no stretches, or audio that cannot be cut up, the film is
    /// heard whole.
    ///
    /// A service with an account problem is passed over for the next one,
    /// as long as nothing has been heard yet. Once listening is under way a
    /// failure ends it: what was heard is kept and paid for, and the result
    /// says which shots were not listened to.
    #[allow(clippy::too_many_arguments)]
    async fn transcribe_master(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        video_id: &str,
        wav: &[u8],
        duration_s: f64,
        stretches: &[LineStretch],
        confirm_paid: bool,
    ) -> Result<Listening, CoreError> {
        if wav.len() > MAX_TRANSCRIBE_BYTES {
            return Err(CoreError::InvalidInput(format!(
                "film audio is {} MB, over the transcription upload limit",
                wav.len() / (1024 * 1024)
            )));
        }
        let models = self.connected_models(secrets)?;
        let routed = self
            .stored_route(ProductionTask::Transcribe)?
            .map(|(provider, model, _)| (provider, model));
        let ranked = rank_transcribers(
            &models,
            &self.alerted_providers()?,
            routed.as_ref().map(|(p, m)| (p.as_str(), m.as_str())),
        );
        if ranked.is_empty() {
            return Err(CoreError::NotFound(
                "no connected model offers transcription".into(),
            ));
        }
        let mut last_err = None;
        let mut tried: Vec<String> = Vec::new();
        for spec in ranked {
            if tried.contains(&spec.provider_id) {
                continue;
            }
            match self
                .listen_with(
                    secrets,
                    &spec,
                    (project_id, video_id),
                    wav,
                    duration_s,
                    stretches,
                    confirm_paid,
                )
                .await
            {
                Ok(done) => return Ok(done),
                Err(err) => {
                    let msg = err.to_string();
                    match ai::failure_kind_of(&msg)
                        .filter(|k| crate::generation::is_account_failure(*k))
                    {
                        Some(kind) => {
                            self.record_provider_alert(&spec.provider_id, kind, &msg)?;
                            tried.push(spec.provider_id.clone());
                            last_err = Some(err);
                        }
                        None => return Err(err),
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| CoreError::NotFound("no transcription model left".into())))
    }

    /// Listens with one model. An error means nothing was heard.
    #[allow(clippy::too_many_arguments)]
    async fn listen_with(
        &self,
        secrets: &SecretStore,
        spec: &ModelSpec,
        (project_id, video_id): (&str, &str),
        wav: &[u8],
        duration_s: f64,
        stretches: &[LineStretch],
        confirm_paid: bool,
    ) -> Result<Listening, CoreError> {
        let cuts_up = !stretches.is_empty() && wav_span(wav, 0.0, duration_s).is_some();
        let seconds: f64 = if cuts_up {
            stretches.iter().map(|s| s.span.1 - s.span.0).sum()
        } else {
            duration_s
        };
        let estimate = |seconds: f64| {
            ai::estimate_cents(
                spec,
                EstimateUnits {
                    seconds: seconds as f32,
                    ..EstimateUnits::default()
                },
            )
        };
        let ctx = self.provider_ctx(&spec.provider_id, secrets)?;
        // The job row is where the budget is checked and the spend recorded.
        let job_id = self.begin_ledgered_job(
            &SubmitJobRequest {
                project_id: Some(project_id.to_string()),
                target_kind: "review_transcript".into(),
                target_id: Some(video_id.to_string()),
                confirm_paid,
                ..SubmitJobRequest::new(
                    ProductionTask::Transcribe,
                    if cuts_up {
                        format!(
                            "Listen for the film's lines ({} shots, {seconds:.1} s)",
                            stretches.len()
                        )
                    } else {
                        format!("Transcribe the film's audio ({duration_s:.1} s)")
                    },
                )
            },
            ProductionTask::Transcribe,
            spec,
            estimate(seconds),
        )?;
        let hear = async |audio: Vec<u8>| {
            ai::transcribe(
                &ctx,
                spec,
                &TranscribeRequest {
                    audio,
                    mime_type: "audio/wav".into(),
                    filename: "film.wav".into(),
                    language: None,
                    // No vocabulary hint: Whisper treats the prompt as
                    // preceding speech and echoed "JONAS, MARA." into pauses
                    // (first live review), which polluted the dialogue match.
                    prompt: None,
                },
            )
            .await
        };

        let mut ear = Ear::default();
        let mut shots: Vec<usize> = Vec::new();
        let mut failed: Option<CoreError> = None;
        if cuts_up {
            // Shots without a line already listened to, for a line before.
            let mut around: Vec<(f64, f64)> = Vec::new();
            'lines: for s in stretches {
                let Some(piece) = wav_span(wav, s.span.0, s.span.1) else {
                    continue;
                };
                let own = match hear(piece).await {
                    Ok(out) => ear.take(out, s.span, true),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                };
                shots.push(s.shot);
                let there = check_dialogue_line("", &s.line, &own, "", s.window.0, s.window.1);
                if there.verdict == DialogueVerdict::Ok {
                    continue;
                }
                // Not in its own shot: out of place, or not there at all?
                for span in [s.before, s.after].into_iter().flatten() {
                    if around.contains(&span) {
                        continue;
                    }
                    let Some(piece) = wav_span(wav, span.0, span.1) else {
                        continue;
                    };
                    match hear(piece).await {
                        // Kept out of the transcript: over music alone a
                        // speech model makes words up.
                        Ok(out) => {
                            ear.take(out, span, false);
                            around.push(span);
                        }
                        Err(e) => {
                            failed = Some(e);
                            break 'lines;
                        }
                    }
                }
            }
        } else {
            match hear(wav.to_vec()).await {
                Ok(out) => {
                    ear.take(out, (0.0, duration_s), true);
                    shots.extend(stretches.iter().map(|s| s.shot));
                }
                Err(e) => failed = Some(e),
            }
        }

        if ear.pieces == 0
            && let Some(err) = failed
        {
            self.finish_ledgered_job(&job_id, Err(&err), ctx.api_key.as_deref())?;
            return Err(err);
        }
        // What the service said it cost, plus its list price for whatever
        // it did not put a figure on. Summed before rounding: a few seconds
        // of speech is a small fraction of a cent.
        let unpriced = estimate(ear.unpriced_s);
        let cents = usd_cents(ear.usd) + unpriced;
        let cost_unknown = unpriced > 0;
        let text = ear.text.trim().to_string();
        self.finish_ledgered_job(&job_id, Ok((&text, cents, cost_unknown)), None)?;
        let note = failed.map(|err| {
            format!(
                "the lines of {} of {} shots were listened for before the speech service stopped: {err}",
                shots.len(),
                stretches.len(),
            )
        });
        Ok(Listening {
            info: TranscriptInfo {
                provider: spec.provider_id.clone(),
                model: ear.model.unwrap_or_else(|| spec.model_id.clone()),
                text,
                word_count: ear.words.len() as u32,
                has_word_timings: ear.timed,
                pieces: ear.pieces,
            },
            words: ear.words,
            cents,
            cost_unknown,
            shots,
            note,
        })
    }
}

/// What listening to a film came to.
#[derive(Debug)]
struct Listening {
    info: TranscriptInfo,
    /// Every word heard, on the film's clock.
    words: Vec<TranscriptWord>,
    cents: u32,
    /// Part of `cents` is the list price, not a figure from the service.
    cost_unknown: bool,
    /// The shots, by their place in the film, whose lines were listened for.
    shots: Vec<usize>,
    /// Set when the service stopped part way: what was not listened to.
    note: Option<String>,
}

/// Collects what is heard, stretch by stretch.
#[derive(Default)]
struct Ear {
    text: String,
    words: Vec<TranscriptWord>,
    model: Option<String>,
    timed: bool,
    pieces: u32,
    usd: f64,
    /// Seconds the service put no price on.
    unpriced_s: f64,
}

impl Ear {
    /// Takes in one stretch. Returns its words on the film's clock.
    /// `scripted` is false for a stretch no line belongs to: its words can
    /// be searched but stay out of the transcript.
    fn take(
        &mut self,
        out: TranscribeOutput,
        span: (f64, f64),
        scripted: bool,
    ) -> Vec<TranscriptWord> {
        self.pieces += 1;
        self.timed |= !out.words.is_empty();
        self.model.get_or_insert(out.model);
        match out.cost_usd {
            Some(usd) if usd.is_finite() && usd > 0.0 => self.usd += usd,
            Some(_) => {}
            None => self.unpriced_s += span.1 - span.0,
        }
        let said = out.text.trim();
        if scripted && !said.is_empty() {
            if !self.text.is_empty() {
                self.text.push(' ');
            }
            self.text.push_str(said);
        }
        let placed = place_words(span, said, out.words);
        self.words.extend(placed.iter().cloned());
        placed
    }
}

struct CritiqueOutcome {
    job_id: String,
    cents: u32,
    cost_unknown: bool,
    refs_dropped: bool,
    result: Result<(VisionCritique, Vec<CriticIssue>), String>,
}

fn linked_locations(shot: &Shot, by_id: &HashMap<&str, &LibraryElement>) -> usize {
    shot.linked_element_ids
        .iter()
        .filter(|id| {
            by_id
                .get(id.as_str())
                .is_some_and(|e| e.kind == ElementKind::Location)
        })
        .count()
}

/// Whether the cut carries this shot's dialogue: a selected speech take, or a
/// selected video take whose own audio is the (joint) dialogue.
fn dialogue_audio_source(shot: &Shot, takes: &[Take], video: Option<&Take>) -> bool {
    let speech = takes
        .iter()
        .any(|t| t.shot_id == shot.id && t.modality == "speech" && t.is_selected);
    let joint =
        video.is_some_and(|t| t.has_audio && t.use_take_audio && t.audio_role == "dialogue");
    speech || joint
}

// ---------------------------------------------------------------------------
// Markdown report
// ---------------------------------------------------------------------------

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

fn fmt_opt(v: Option<f32>) -> String {
    v.map_or_else(|| "–".to_string(), |x| format!("{x:.1}"))
}

/// Concise human/agent-readable report.
pub fn render_markdown(r: &FilmReview) -> String {
    let mut s = String::new();
    s.push_str(&format!("# Review: {}\n\n", md_cell(&r.title)));
    s.push_str(&format!(
        "**Overall {:.1}/10** — identity {}, wardrobe {}, location {}, adherence {}, composition {}, artifacts {}, dialogue {}\n\n",
        r.scores.overall,
        fmt_opt(r.scores.identity),
        fmt_opt(r.scores.wardrobe),
        fmt_opt(r.scores.location),
        fmt_opt(r.scores.adherence),
        fmt_opt(r.scores.composition),
        fmt_opt(r.scores.artifacts),
        fmt_opt(r.scores.dialogue),
    ));
    if let Some(n) = r.scores.shots_not_judged.filter(|n| *n > 0) {
        s.push_str(&format!(
            "**The pictures in {n} of {} shots were not judged.** The picture scores cover only the rest, and the overall score leans on what could be measured without looking.\n\n",
            r.shots.len(),
        ));
    }
    if r.scores.continuity.is_some() {
        s.push_str(&format!(
            "**Holds together {}/10** — same face across shots {}, one voice per character {}, pacing {}, only the cast on screen {}, people nobody called for {}, eyes in the scene {}, looks into the lens {}\n\n",
            fmt_opt(r.scores.continuity),
            fmt_opt(r.scores.cross_shot_identity),
            fmt_opt(r.scores.voice),
            fmt_opt(r.scores.pacing),
            fmt_opt(r.scores.expected_cast),
            r.scores
                .unexpected_people
                .map_or_else(|| "–".to_string(), |n| n.to_string()),
            fmt_opt(r.scores.eyelines),
            r.scores
                .lens_stares
                .map_or_else(|| "–".to_string(), |n| n.to_string()),
        ));
    }
    s.push_str(&format!(
        "Master: `{}` ({})",
        r.master_asset_id, r.master_path
    ));
    if r.master_stale {
        s.push_str(" — **stale**");
    }
    if r.assembled_for_review {
        s.push_str(" — assembled for this review");
    }
    s.push_str("\n\n");
    if let Some(g) = &r.film_grid {
        s.push_str(&format!("Film grid: `{g}`\n\n"));
    }

    s.push_str("## Shots\n\n| # | Shot | Time | Source | Score | Vision | Dialogue | Top issue |\n|---|---|---|---|---|---|---|---|\n");
    for sh in &r.shots {
        let top = r
            .issues
            .iter()
            .find(|i| i.shot_number == Some(sh.shot_number))
            .map(|i| format!("{} ({:?}): {}", i.category.as_str(), i.severity, i.detail))
            .unwrap_or_default();
        let dlg = sh.dialogue.as_ref().map_or_else(
            || {
                if sh.has_dialogue {
                    "unchecked".into()
                } else {
                    "–".into()
                }
            },
            |d| format!("{:?} {:.0}%", d.verdict, d.similarity * 100.0),
        );
        s.push_str(&format!(
            "| {} | {} | {:.2}–{:.2}s | {:?} | {:.1} | {} | {} | {} |\n",
            sh.shot_number,
            md_cell(&sh.title),
            sh.start_s,
            sh.end_s,
            sh.source,
            sh.score,
            sh.vision.as_ref().map_or_else(
                || "–".into(),
                |v| format!("{:.1}{}", v.composite, if v.placeholder { "*" } else { "" })
            ),
            dlg,
            md_cell(&top),
        ));
    }
    if r.shots
        .iter()
        .any(|s| s.vision.as_ref().is_some_and(|v| v.placeholder))
    {
        s.push_str("\n\\* placeholder critique from the offline demo provider (not scored)\n");
    }

    let m = &r.metrics;
    s.push_str("\n## Film metrics\n\n");
    s.push_str(&format!(
        "- Duration {:.2}s (edit {:.2}s, planned {:.2}s)\n- Frame {}x{} ({:.3}:1), planned {}x{}\n- Transitions: {} (crossfade {} ms); cuts detected {} / expected {}\n",
        m.duration_s,
        m.expected_duration_s,
        m.planned_duration_s,
        m.width,
        m.height,
        m.aspect_ratio,
        m.planned_width,
        m.planned_height,
        m.transition_kind,
        m.crossfade_ms,
        m.detected_cuts,
        m.expected_cuts
    ));
    let segs = |v: &[Segment]| {
        if v.is_empty() {
            "none".to_string()
        } else {
            v.iter()
                .map(|g| {
                    format!(
                        "{:.2}–{:.2}s (shots {})",
                        g.start_s,
                        g.end_s,
                        g.shot_numbers
                            .iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
        }
    };
    s.push_str(&format!(
        "- Black: {}\n- Frozen: {}\n- Silence: {}\n",
        segs(&m.black_segments),
        segs(&m.frozen_segments),
        segs(&m.silences)
    ));
    s.push_str(&format!(
        "- Loudness: {} LUFS integrated, {} dBFS true peak, {} LU range\n",
        m.integrated_lufs.map_or("–".into(), |v| format!("{v:.1}")),
        m.true_peak_dbfs.map_or("–".into(), |v| format!("{v:.1}")),
        m.loudness_range_lu
            .map_or("–".into(), |v| format!("{v:.1}")),
    ));
    if let Some(e) = &m.analysis_error {
        s.push_str(&format!("- Analysis error: {}\n", md_cell(e)));
    }

    if !r.cast_consistency.is_empty() {
        s.push_str("\n## Cast across shots\n\n| Character | Compared with | Shots checked | Not seen well enough | Looks different in | Score |\n|---|---|---|---|---|---|\n");
        for c in &r.cast_consistency {
            let odd = if c.outliers.is_empty() {
                "none".to_string()
            } else {
                c.outliers
                    .iter()
                    .map(|o| format!("shot {} ({})", o.shot_number, md_cell(&o.reason)))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} | {:.1} |\n",
                md_cell(&c.character),
                md_cell(&c.compared_with),
                c.shots_checked.len(),
                c.not_judged.len(),
                odd,
                c.score
            ));
        }
    }

    s.push_str(&format!("\n## Issues ({})\n\n", r.issues.len()));
    for i in r.issues.iter().take(40) {
        let shot = i
            .shot_number
            .map_or_else(|| "film".to_string(), |n| format!("shot {n}"));
        s.push_str(&format!(
            "- **{:?}** [{}] {}: {}",
            i.severity,
            i.category.as_str(),
            shot,
            md_cell(&i.detail)
        ));
        if let Some(c) = &i.likely_cause {
            s.push_str(&format!(" — likely: {}", md_cell(c)));
        }
        s.push('\n');
    }
    if r.issues.len() > 40 {
        s.push_str(&format!(
            "- … {} more in review.json\n",
            r.issues.len() - 40
        ));
    }
    if let Some(t) = &r.transcript {
        s.push_str(&format!(
            "\n## Transcript ({} {}, {}, heard in {})\n\n> {}\n",
            t.provider,
            t.model,
            if t.has_word_timings {
                "word timings"
            } else {
                "no word timings"
            },
            if t.pieces == 1 {
                "one piece".to_string()
            } else {
                format!("{} pieces", t.pieces)
            },
            md_cell(&t.text)
        ));
    }
    if !r.notes.is_empty() {
        s.push_str("\n## Notes\n\n");
        for n in &r.notes {
            s.push_str(&format!("- {}\n", md_cell(n)));
        }
    }
    s.push_str(&format!(
        "\n## Cost\n\n{}¢ ({} vision jobs, transcription {}¢){}\n",
        r.cost.cents,
        r.cost.job_ids.len(),
        r.cost.transcription_cents,
        if r.cost.unknown {
            " — some charges unreported"
        } else {
            ""
        }
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocking::BlockedSubject;

    fn win(start: u64, end: u64, oi: u64, oo: u64) -> ShotWindow {
        ShotWindow {
            start_ms: start,
            end_ms: end,
            overlap_in_ms: oi,
            overlap_out_ms: oo,
        }
    }

    #[test]
    fn cut_windows_are_back_to_back() {
        let (w, fade, total) = master_shot_windows(&[2000, 3000, 1500], "cut", 300);
        assert_eq!(fade, 0);
        assert_eq!(total, 6500);
        assert_eq!(
            w,
            vec![
                win(0, 2000, 0, 0),
                win(2000, 5000, 0, 0),
                win(5000, 6500, 0, 0)
            ]
        );
    }

    #[test]
    fn crossfade_windows_overlap_like_the_assembler() {
        let (w, fade, total) = master_shot_windows(&[2000, 3000, 1500], "crossfade", 300);
        assert_eq!(fade, 300);
        assert_eq!(total, 6500 - 600);
        assert_eq!(w[0], win(0, 2000, 0, 300));
        assert_eq!(w[1], win(1700, 4700, 300, 300));
        assert_eq!(w[2], win(4400, 5900, 300, 0));
        assert_eq!(w[1].clean(), (2000, 4400));
        // Fade clamped to a third of the shortest shot, minimum 100 ms.
        let (_, fade, _) = master_shot_windows(&[900, 3000], "crossfade", 2000);
        assert_eq!(fade, 300);
        let (_, fade, _) = master_shot_windows(&[600, 3000], "crossfade", 20);
        assert_eq!(fade, 100);
        // Too short a shot, or a single shot: plain cuts.
        let (_, fade, total) = master_shot_windows(&[399, 3000], "crossfade", 300);
        assert_eq!((fade, total), (0, 3399));
        let (_, fade, _) = master_shot_windows(&[3000], "crossfade", 300);
        assert_eq!(fade, 0);
    }

    #[test]
    fn frames_sample_inside_margins() {
        let w = win(1700, 4700, 300, 300); // clean 2000..4400
        assert_eq!(frame_times_ms(&w, 3), vec![2150, 3200, 4250]);
        assert_eq!(frame_times_ms(&w, 1), vec![3200]);
        let tiny = win(0, 250, 0, 0);
        assert_eq!(frame_times_ms(&tiny, 3), vec![125]);
    }

    fn shot(dur: u32, still: bool) -> Shot {
        Shot {
            id: "s".into(),
            scene_id: "sc".into(),
            video_id: "v".into(),
            shot_number: 1,
            title: "t".into(),
            description: "MARA walks in".into(),
            dialogue_speaker: String::new(),
            dialogue_line: String::new(),
            framing: "wide".into(),
            camera_movement: "static".into(),
            lens_mm: 35,
            lighting_note: String::new(),
            duration_ms: dur,
            still_asset_id: None,
            still_blob_sha256: still.then(|| "abc".into()),
            linked_element_ids: Vec::new(),
            linked_collection_ids: Vec::new(),
            is_stale: false,
            stale_reason: None,
            created_at_ms: "0".into(),
            updated_at_ms: "0".into(),
            sync_strategy: "auto".into(),
            delivery: String::new(),
            plan_source: "parser".into(),
            blocking: crate::blocking::Blocking::default(),
        }
    }

    fn take(dur: u32, trim_in: u32, trim_out: Option<u32>) -> Take {
        Take {
            id: "t".into(),
            shot_id: "s".into(),
            video_id: "v".into(),
            modality: "video".into(),
            take_number: 1,
            asset_id: "a".into(),
            blob_sha256: "b".into(),
            thumbnail_sha256: None,
            mime_type: "video/mp4".into(),
            job_id: None,
            is_selected: true,
            is_stale: false,
            stale_reason: None,
            duration_ms: dur,
            trim_in_ms: trim_in,
            trim_out_ms: trim_out,
            notes: String::new(),
            created_at_ms: "0".into(),
            has_audio: false,
            audio_role: "none".into(),
            use_take_audio: true,
        }
    }

    #[test]
    fn planned_durations_follow_assembler_rules() {
        let s = shot(3000, false);
        assert_eq!(
            planned_shot_input(&s, None, None),
            (3000, ShotSource::Slate)
        );
        assert_eq!(
            planned_shot_input(&shot(3000, true), None, None),
            (3000, ShotSource::Still)
        );
        // Untrimmed take: the shot's planned duration.
        assert_eq!(
            planned_shot_input(&s, Some(&take(5000, 0, None)), None),
            (3000, ShotSource::VideoTake)
        );
        // Trim-in only: rest of the take.
        assert_eq!(
            planned_shot_input(&s, Some(&take(5000, 1000, None)), None).0,
            4000
        );
        // Trim-out: the trimmed range.
        assert_eq!(
            planned_shot_input(&s, Some(&take(5000, 500, Some(2500))), None).0,
            2000
        );
        // Trim-in clamped to leave 200 ms.
        assert_eq!(
            planned_shot_input(&s, Some(&take(1000, 5000, None)), None).0,
            200
        );
        // A separately voiced line sets the length (the assembler's rule).
        let mut line = take(4000, 0, None);
        line.modality = "speech".into();
        assert_eq!(
            planned_shot_input(&s, Some(&take(8000, 0, None)), Some(&line)).0,
            crate::assembly::LINE_LEAD_MS + 4000 + crate::assembly::LINE_TAIL_MS
        );
    }

    // Captured from `ffmpeg 9.1` running the analysis graph on a clip with
    // 2s test pattern, 1s black, 1.5s red still; tone then silence.
    const SAMPLE_STDERR: &str = r"Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'sample.mp4':
  Duration: 00:00:04.50, start: 0.000000, bitrate: 60 kb/s
[Parsed_cropdetect_2 @ 0x7fa040a06980] x1:40 x2:359 y1:0 y2:179 w:320 h:180 x:40 y:0 pts:0 t:0.000000 limit:24.000000 crop=320:180:40:0
[Parsed_metadata_4 @ 0x7fc29bf15900] frame:0    pts:24576   pts_time:2
[Parsed_metadata_4 @ 0x7fc29bf15900] lavfi.scene_score=1.000000
[Parsed_silencedetect_0 @ 0x7fc29bf0ed80] silence_start: 2
[Parsed_freezedetect_1 @ 0x7fc29bf152c0] lavfi.freezedetect.freeze_start: 2
[Parsed_blackdetect_0 @ 0x7fc29bf150c0] black_start:2 black_end:3 black_duration:1
[Parsed_freezedetect_1 @ 0x7fc29bf152c0] lavfi.freezedetect.freeze_duration: 1
[Parsed_freezedetect_1 @ 0x7fc29bf152c0] lavfi.freezedetect.freeze_end: 3
[Parsed_metadata_4 @ 0x7fc29bf15900] frame:1    pts:36864   pts_time:3
[Parsed_metadata_4 @ 0x7fc29bf15900] lavfi.scene_score=0.650000
[Parsed_freezedetect_1 @ 0x7fc29bf152c0] lavfi.freezedetect.freeze_start: 3
[Parsed_silencedetect_0 @ 0x7fc29bf0ed80] silence_end: 4.5 | silence_duration: 2.5
[Parsed_ebur128_1 @ 0x7fc29bf0f840] Summary:

  Integrated loudness:
    I:         -22.1 LUFS
    Threshold: -32.3 LUFS

  Loudness range:
    LRA:         5.0 LU
    Threshold: -45.6 LUFS
    LRA low:   -28.8 LUFS
    LRA high:  -23.7 LUFS

  True peak:
    Peak:      -17.8 dBFS
frame=    2 fps=0.0 q=-0.0 Lsize=N/A time=00:00:04.50 bitrate=N/A speed=97.9x
";

    #[test]
    fn parses_ffmpeg_analysis_stderr() {
        let log = parse_analysis_stderr(SAMPLE_STDERR, 4.5);
        assert_eq!(log.black, vec![(2.0, 3.0)]);
        assert_eq!(log.frozen, vec![(2.0, 3.0), (3.0, 4.5)]);
        assert_eq!(log.silences, vec![(2.0, 4.5)]);
        assert_eq!(log.cuts, vec![2.0, 3.0]);
        assert_eq!(log.crops, vec![(0.0, 320, 180)]);
        assert_eq!(log.integrated_lufs, Some(-22.1));
        assert_eq!(log.loudness_range_lu, Some(5.0));
        assert_eq!(log.true_peak_dbfs, Some(-17.8));
        // Silent film: -inf peak is dropped, open silence closed at EOF.
        let log = parse_analysis_stderr(
            "[Parsed_silencedetect_0 @ 0x1] silence_start: 0\n[Parsed_ebur128_1 @ 0x2] Summary:\n    I:         -70.0 LUFS\n    Peak:       -inf dBFS\n",
            3.0,
        );
        assert_eq!(log.silences, vec![(0.0, 3.0)]);
        assert_eq!(log.integrated_lufs, Some(-70.0));
        assert_eq!(log.true_peak_dbfs, None);
    }

    #[test]
    fn segments_are_attributed_to_overlapping_shots() {
        let (w, _, _) = master_shot_windows(&[2000, 2000, 2000], "crossfade", 300);
        // Shot 2 runs 1.7..3.7; shot 3 runs 3.4..5.4.
        assert_eq!(overlapping_shots(&w, 3.5, 3.6), vec![1, 2]);
        assert_eq!(overlapping_shots(&w, 0.1, 0.2), vec![0]);
        assert_eq!(overlapping_shots(&w, 2.5, 2.5), vec![1]);
    }

    fn words(spec: &[(&str, f32)]) -> Vec<TranscriptWord> {
        spec.iter()
            .map(|(w, t)| TranscriptWord {
                word: (*w).to_string(),
                start_s: *t,
                end_s: *t + 0.3,
            })
            .collect()
    }

    #[test]
    fn dialogue_matching() {
        assert_eq!(
            normalize_tokens("Don't  MOVE, Mara!"),
            vec!["dont", "move", "mara"]
        );
        let e = normalize_tokens("all clear all");
        assert!((token_match_ratio(&e, &normalize_tokens("clear all")) - 2.0 / 3.0).abs() < 1e-6);

        let w = words(&[
            ("Places,", 0.5),
            ("everyone.", 0.9),
            ("All", 4.2),
            ("clear.", 4.6),
        ]);
        let text = "Places, everyone. All clear.";
        // In its window.
        let c = check_dialogue_line("MARA", "All clear.", &w, text, 4.0, 6.0);
        assert_eq!(c.verdict, DialogueVerdict::Ok);
        assert!((c.first_word_offset_s.unwrap() - 0.2).abs() < 1e-3);
        // Heard, but in another shot.
        let c = check_dialogue_line("MARA", "Places, everyone!", &w, text, 2.0, 4.0);
        assert_eq!(c.verdict, DialogueVerdict::Misplaced);
        assert!((c.found_at_s.unwrap() - 0.5).abs() < 1e-3);
        // Partly heard.
        let c = check_dialogue_line("MARA", "All clear, captain sir.", &w, text, 4.0, 6.0);
        assert_eq!(c.verdict, DialogueVerdict::Garbled);
        // Not heard anywhere.
        let c = check_dialogue_line("MARA", "Open the hatch now.", &w, text, 6.0, 8.0);
        assert_eq!(c.verdict, DialogueVerdict::Missing);
        // Pad: a word 200 ms before the window still counts.
        let c = check_dialogue_line("MARA", "All clear", &w, text, 4.3, 6.0);
        assert_eq!(c.verdict, DialogueVerdict::Ok);
        // No timings: whole transcript, timing unknown.
        let c = check_dialogue_line("MARA", "All clear", &[], text, 4.0, 6.0);
        assert_eq!(c.verdict, DialogueVerdict::Ok);
        assert!(!c.timing_known && c.first_word_offset_s.is_none());
    }

    #[test]
    fn scoring() {
        let perfect = VisionScores {
            identity: 10.0,
            wardrobe: 10.0,
            location: 10.0,
            adherence: 10.0,
            composition: 10.0,
            artifacts: 10.0,
        };
        assert!((vision_composite(&perfect) - 10.0).abs() < 1e-4);
        let weights: f32 = VISION_WEIGHTS.iter().map(|(_, w)| w).sum();
        assert!((weights - 1.0).abs() < 1e-6);
        let mut bad_identity = perfect;
        bad_identity.identity = 0.0;
        assert!((vision_composite(&bad_identity) - 7.5).abs() < 1e-4);

        assert_eq!(shot_score(&ScoreInputs::default()), 10.0);
        let s = shot_score(&ScoreInputs {
            vision: Some(8.0),
            dialogue: Some(4.0),
            ..ScoreInputs::default()
        });
        assert!((s - (0.7 * 8.0 + 0.3 * 4.0)).abs() < 1e-4);
        let s = shot_score(&ScoreInputs {
            vision: Some(9.0),
            black_frac: 0.5,
            still_fallback: true,
            ..ScoreInputs::default()
        });
        assert!((s - (9.0 - 3.0 - 2.0)).abs() < 1e-4);
        assert_eq!(
            shot_score(&ScoreInputs {
                vision: Some(1.0),
                black_frac: 1.0,
                ..ScoreInputs::default()
            }),
            0.0
        );
        assert!((film_score(&[(10.0, 3000), (4.0, 1000)]) - 8.5).abs() < 1e-4);
        assert_eq!(film_score(&[]), 0.0);
    }

    #[test]
    fn critic_json_parsing() {
        let raw = "```json\n{\"scores\":{\"identity\":3,\"wardrobe\":\"7\",\"location\":12,\"adherence\":6.5,\"composition\":8,\"artifacts\":9},\"people_seen\":[\"older man, grey beard\"],\"issues\":[{\"category\":\"identity\",\"severity\":\"high\",\"detail\":\"Man shown instead of MARA\"},{\"category\":\"weird\",\"severity\":\"?\",\"detail\":\"x\"}],\"summary\":\"Wrong actor.\"}\n```";
        let p = parse_critic_json(raw, &[]).expect("parsed");
        assert!(p.people.is_empty(), "the older shape names nobody");
        assert_eq!(p.scores.identity, 3.0);
        assert_eq!(p.scores.wardrobe, 7.0);
        assert_eq!(p.scores.location, 10.0);
        assert_eq!(p.people_seen, vec!["older man, grey beard"]);
        assert_eq!(
            p.issues[0],
            (
                IssueCategory::Identity,
                Severity::High,
                "Man shown instead of MARA".into()
            )
        );
        assert_eq!(p.issues[1].0, IssueCategory::Other);
        assert_eq!(p.issues[1].1, Severity::Medium);
        assert!(parse_critic_json("not json", &[]).is_none());
        assert!(parse_critic_json("{\"scores\":{\"identity\":1}}", &[]).is_none());

        // People are accounted for by name; anything off the list is unknown.
        let cast = vec!["MARA".to_string(), "JONAS".to_string()];
        let raw = json!({
            "scores": {"identity": 9, "wardrobe": 9, "location": 9, "adherence": 9,
                       "composition": 9, "artifacts": 9},
            "people": [
                {"who": "mara", "description": "woman, 40s, grey coat", "matches_reference": "yes",
                 "eyes": "camera"},
                {"who": "Extra", "description": "dock worker", "matches_reference": "no_reference",
                 "eyes": "In Scene"},
                {"who": "the janitor", "description": "man with a mop", "matches_reference": "?"}
            ],
            "issues": [{"category": "eyeline", "severity": "medium",
                        "detail": "Jonas looks right; Mara is on his left"}],
            "summary": ""
        })
        .to_string();
        let p = parse_critic_json(&raw, &cast).expect("parsed");
        let who: Vec<&str> = p.people.iter().map(|x| x.who.as_str()).collect();
        assert_eq!(who, vec!["MARA", PERSON_EXTRA, PERSON_UNKNOWN]);
        // Where each looks; an answer that does not say is eyes unseen.
        let eyes: Vec<EyesOn> = p.people.iter().map(|x| x.eyes).collect();
        assert_eq!(eyes, vec![EyesOn::Camera, EyesOn::InScene, EyesOn::Hidden]);
        assert_eq!(p.issues[0].0, IssueCategory::Eyeline);
        // A review saved before eyes were asked about still loads.
        let old: PersonSeen = serde_json::from_value(json!({
            "who": "MARA", "description": "", "matches_reference": "yes"
        }))
        .expect("older person");
        assert_eq!(old.eyes, EyesOn::Hidden);
        assert_eq!(p.people[0].matches_reference, RefMatch::Yes);
        assert_eq!(p.people[2].matches_reference, RefMatch::NoReference);
        assert_eq!(p.people_seen[0], "MARA: woman, 40s, grey coat");
    }

    fn seen(who: &str, description: &str, m: RefMatch) -> PersonSeen {
        PersonSeen {
            who: who.into(),
            description: description.into(),
            matches_reference: m,
            eyes: EyesOn::Hidden,
        }
    }

    fn looking(who: &str, eyes: EyesOn) -> PersonSeen {
        PersonSeen {
            eyes,
            ..seen(who, "", RefMatch::Yes)
        }
    }

    fn blocked(name: &str, looks_at: &str, gaze: Gaze) -> BlockedSubject {
        BlockedSubject {
            name: name.into(),
            place: "seated at the console".into(),
            side: Some(FrameSide::Left),
            looks_at: looks_at.into(),
            gaze: Some(gaze),
        }
    }

    /// The film rendered 2026-12-22: in most shots the characters look into
    /// the camera, and the review that scored it had no way to say so.
    #[test]
    fn a_person_looking_into_the_lens_is_a_high_issue_whatever_the_score() {
        let blocking = Blocking {
            subjects: vec![
                blocked("Mara", "the tide table", Gaze::Down),
                blocked("Jonas", "Mara", Gaze::ScreenLeft),
            ],
            ..Blocking::default()
        };
        let acct = account_for_eyelines(
            &blocking,
            &[
                looking("MARA", EyesOn::Camera),
                looking("Jonas", EyesOn::InScene),
            ],
        );
        assert_eq!((acct.eyes_seen, acct.lens_stares), (2, 1));
        assert_eq!(acct.adherence_cap, Some(LENS_STARE_ADHERENCE_CAP));
        assert_eq!(
            acct.issues,
            vec![(
                IssueCategory::Eyeline,
                Severity::High,
                "MARA looks into the lens; the shot has them looking at the tide table".into()
            )]
        );

        // A shot nobody blocked, a stranger and an extra: the lens is still
        // not somewhere to look.
        let acct = account_for_eyelines(
            &Blocking::default(),
            &[
                looking("MARA", EyesOn::Camera),
                PersonSeen {
                    description: "man with a mop".into(),
                    ..looking(PERSON_UNKNOWN, EyesOn::Camera)
                },
                looking(PERSON_EXTRA, EyesOn::Camera),
            ],
        );
        assert_eq!((acct.eyes_seen, acct.lens_stares), (3, 3));
        let said: Vec<&str> = acct.issues.iter().map(|i| i.2.as_str()).collect();
        assert_eq!(
            said,
            vec![
                "MARA looks into the lens; nothing has them address the camera",
                "An unrecognised person (man with a mop) looks into the lens; nothing has them address the camera",
                "An extra looks into the lens; nothing has them address the camera",
            ]
        );
        assert!(acct.issues.iter().all(|i| i.1 == Severity::High));
    }

    #[test]
    fn eyeline_accounting_rules() {
        // Blocked to address the camera: that is the shot.
        let aside = Blocking {
            subjects: vec![blocked("Mara", "the audience", Gaze::Camera)],
            ..Blocking::default()
        };
        let acct = account_for_eyelines(&aside, &[looking("MARA", EyesOn::Camera)]);
        assert_eq!((acct.eyes_seen, acct.lens_stares), (1, 0));
        assert_eq!(acct.adherence_cap, None);
        assert!(acct.issues.is_empty());

        // Eyes nobody could see are neither in the scene nor out of it.
        let acct = account_for_eyelines(
            &Blocking::default(),
            &[
                looking("MARA", EyesOn::Hidden),
                looking("JONAS", EyesOn::InScene),
            ],
        );
        assert_eq!(
            acct,
            EyelineAccount {
                eyes_seen: 1,
                ..EyelineAccount::default()
            }
        );
        assert_eq!(account_for_eyelines(&aside, &[]), EyelineAccount::default());

        // The score is the share of eyes seen that stay in the scene.
        assert_eq!(eyeline_score(0, 0), None);
        assert_eq!(eyeline_score(4, 0), Some(10.0));
        assert_eq!(eyeline_score(4, 3), Some(2.5));
        assert_eq!(eyeline_score(2, 5), Some(0.0));
    }

    #[test]
    fn the_critic_is_told_how_the_shot_is_blocked() {
        assert_eq!(blocking_brief("", &Blocking::default()), "");
        let blocking = Blocking {
            camera: "low over the console, facing both of them".into(),
            subjects: vec![
                blocked("Mara", "the tide table", Gaze::Down),
                BlockedSubject {
                    name: "Jonas".into(),
                    side: Some(FrameSide::Right),
                    looks_at: "Mara".into(),
                    ..BlockedSubject::default()
                },
                BlockedSubject {
                    name: "Keeper".into(),
                    ..BlockedSubject::default()
                },
            ],
            foreground: String::new(),
            background: "the door".into(),
        };
        assert_eq!(
            blocking_brief(" The console runs under the window. ", &blocking),
            "The set: The console runs under the window.\n\
             Blocking: the camera is low over the console, facing both of them. \
             Mara: seated at the console, on the left of frame, eyes on the tide table, downward. \
             Jonas: on the right of frame, eyes on Mara. Background: the door.\n"
        );
        // A set with no blocking is still worth knowing.
        assert_eq!(
            blocking_brief("The console runs under the window.", &Blocking::default()),
            "The set: The console runs under the window.\n"
        );
    }

    fn expects(name: &str, speaks: bool) -> ExpectedPerson {
        ExpectedPerson {
            name: name.into(),
            speaks,
        }
    }

    /// Modelled on shots 7 and 8 of the 2026-12-17 render: MARA's close-ups
    /// showed a different woman, and the critic scored identity 9.8.
    #[test]
    fn a_stranger_in_the_leads_place_is_a_high_issue_whatever_the_score() {
        let acct = account_for_people(
            &[expects("MARA", true)],
            &[seen(
                PERSON_UNKNOWN,
                "woman, 20s, blonde bob",
                RefMatch::NoReference,
            )],
        );
        assert_eq!(acct.unexpected, 1);
        assert_eq!(acct.identity_cap, Some(WRONG_PERSON_IDENTITY_CAP));
        assert_eq!(acct.issues.len(), 1, "{:?}", acct.issues);
        let (cat, sev, detail) = &acct.issues[0];
        assert_eq!((*cat, *sev), (IssueCategory::Identity, Severity::High));
        assert!(
            detail.contains("MARA") && detail.contains("blonde bob"),
            "{detail}"
        );

        // Named as the lead, but not matching her reference: just as wrong.
        let acct = account_for_people(
            &[expects("MARA", true)],
            &[seen("MARA", "woman, 20s, blonde bob", RefMatch::No)],
        );
        assert_eq!(acct.unexpected, 0);
        assert_eq!(acct.identity_cap, Some(WRONG_PERSON_IDENTITY_CAP));
        assert_eq!(acct.issues[0].1, Severity::High);
        assert!(acct.issues[0].2.contains("does not match"));
    }

    #[test]
    fn people_accounting_rules() {
        // The right people, and a scripted extra: nothing to report.
        let ok = account_for_people(
            &[expects("MARA", true), expects("JONAS", false)],
            &[
                seen("MARA", "", RefMatch::Yes),
                seen("jonas", "", RefMatch::NoReference),
                seen(PERSON_EXTRA, "dock worker", RefMatch::NoReference),
            ],
        );
        assert_eq!(ok, PeopleAccount::default());

        // A cast member the shot did not ask for.
        let extra_cast = account_for_people(
            &[expects("MARA", false)],
            &[
                seen("MARA", "", RefMatch::Yes),
                seen("JONAS", "", RefMatch::Yes),
            ],
        );
        assert_eq!(extra_cast.unexpected, 1);
        assert_eq!(extra_cast.identity_cap, None);
        assert_eq!(extra_cast.issues[0].1, Severity::Medium);
        assert!(extra_cast.issues[0].2.contains("JONAS"));

        // A stranger in an empty establishing shot.
        let stranger = account_for_people(&[], &[seen(PERSON_UNKNOWN, "", RefMatch::NoReference)]);
        assert_eq!(stranger.unexpected, 1);
        assert_eq!(stranger.issues[0].1, Severity::High);
        assert!(stranger.issues[0].2.contains("nobody called for"));

        // Nobody on screen at all: the speaker missing is worse than a
        // bystander missing.
        let empty = account_for_people(&[expects("MARA", true), expects("JONAS", false)], &[]);
        assert_eq!(empty.identity_cap, Some(MISSING_PERSON_IDENTITY_CAP));
        let sev: Vec<Severity> = empty.issues.iter().map(|i| i.1).collect();
        assert_eq!(sev, vec![Severity::High, Severity::Medium]);
        assert!(empty.issues.iter().all(|i| i.0 == IssueCategory::Adherence));
    }

    #[test]
    fn schema_is_strict() {
        fn check(v: &Value) {
            if v.get("type").and_then(Value::as_str) == Some("object") {
                assert_eq!(v["additionalProperties"], json!(false));
                let props = v["properties"].as_object().unwrap();
                let req: Vec<&str> = v["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r.as_str().unwrap())
                    .collect();
                for (k, p) in props {
                    assert!(req.contains(&k.as_str()), "{k} not required");
                    check(p);
                }
            }
            if let Some(items) = v.get("items") {
                check(items);
            }
        }
        let schema = critic_schema(&["MARA".to_string(), "JONAS".to_string()]);
        check(&schema);
        assert_eq!(
            schema["properties"]["people"]["items"]["properties"]["who"]["enum"],
            json!(["MARA", "JONAS", "extra", "unknown"])
        );
        // Everyone's eyes are somewhere, from a closed list.
        let person = &schema["properties"]["people"]["items"];
        assert_eq!(
            person["properties"]["eyes"]["enum"],
            json!(["camera", "in_scene", "hidden"])
        );
        assert!(
            person["required"]
                .as_array()
                .unwrap()
                .contains(&json!("eyes"))
        );
        assert!(
            schema["properties"]["issues"]["items"]["properties"]["category"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("eyeline"))
        );
    }

    /// Live render 2026-12-22: the scene plan put MARA alone in her
    /// close-up, the action text it carried still named JONAS, and the
    /// cross-shot check compared Jonas's reference with Mara's face and
    /// reported that Jonas had changed.
    #[test]
    fn a_planned_shot_calls_for_who_the_plan_put_in_it() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let proj = store.create_project("Harbor Light").expect("project");
        let character = |name: &str| {
            store
                .create_library_element(crate::library::CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind: ElementKind::Character,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .expect("element")
        };
        let cast = vec![character("MARA"), character("JONAS")];
        let by_id: HashMap<&str, &LibraryElement> =
            cast.iter().map(|e| (e.id.as_str(), e)).collect();
        let calls_for = |s: &Shot| shot_calls_for(s, &named_characters(s, &cast), &by_id).0;

        let mut close_up = shot(2000, true);
        close_up.description =
            "Mara speaks. A weathered hand stops her pencil. JONAS, 70s, stares at the letters."
                .into();
        close_up.dialogue_speaker = "Mara".into();
        close_up.linked_element_ids = vec![cast[0].id.clone()];

        // As the parser left it, the text is all there is to go on.
        assert_eq!(calls_for(&close_up), ["MARA", "JONAS"]);

        // Once the scene plan has said who is on screen, that is the answer.
        close_up.plan_source = "scene_plan".into();
        assert_eq!(calls_for(&close_up), ["MARA"]);
        let facts = ShotFacts {
            shot: &close_up,
            staging: "",
            source: ShotSource::VideoTake,
            named: named_characters(&close_up, &cast),
            linked_locations: 0,
            refs_dropped: false,
        };
        // Nobody blocked this shot, so nothing told the model where to look.
        assert!(
            likely_cause(IssueCategory::Eyeline, &facts).is_some_and(|c| c.contains("no blocking"))
        );
        let cause = likely_cause(IssueCategory::Identity, &facts).unwrap_or_default();
        assert!(!cause.contains("not linked"), "{cause}");

        // The plan places characters only. A creature the text names is
        // still called for.
        let hound = store
            .create_library_element(crate::library::CreateElementRequest {
                project_id: Some(proj.id.clone()),
                kind: ElementKind::Creature,
                name: "THE HOUND".into(),
                description: String::new(),
                prompt_notes: String::new(),
                initial_asset_ids: Vec::new(),
            })
            .expect("element");
        let mut everyone = cast.clone();
        everyone.push(hound);
        close_up.description = "Mara speaks. The hound lifts its head.".into();
        let named: Vec<&str> = named_characters(&close_up, &everyone)
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(named, ["MARA", "THE HOUND"]);
    }

    #[test]
    fn mentions_whole_words_only() {
        assert!(mentions("mara walks in", "MARA"));
        assert!(mentions("we see mara.", "Mara"));
        assert!(!mentions("tamara walks in", "Mara"));
        assert!(mentions("tamara and mara", "Mara"));
    }

    /// A transcript used to be paid for outside the ledger: no job row, its
    /// spend missing from the budget, nothing to see in the Production Office.
    #[tokio::test]
    async fn a_transcript_is_a_job_on_the_ledger() {
        use crate::ai::mock::{MockProvider, MockRoute};
        use crate::generation::JobStatus;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(false);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let openai = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"object": "list", "data": [
                    {"id": "whisper-1", "object": "model", "owned_by": "openai"},
                    {"id": "gpt-6.2-sol", "object": "model", "owned_by": "openai"}
                ]}),
            ),
            MockRoute::json(
                "POST",
                "/v1/audio/transcriptions",
                200,
                json!({"task": "transcribe", "language": "english", "duration": 100.0,
                       "text": " We're late. ",
                       "words": [{"word": "We're", "start": 0.1, "end": 0.42},
                                 {"word": "late.", "start": 0.5, "end": 0.9}]}),
            ),
        ])
        .await;
        store
            .set_base_url_override("openai", &format!("{}/v1", openai.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "sk-proj-test-key", None)
            .await
            .expect("connects");
        let proj = store.create_project("Harbor Light").expect("project");
        let before = store.get_budget_summary().expect("budget");

        let heard = store
            .transcribe_master(
                &secrets,
                &proj.id,
                "video_1",
                b"RIFF-not-really",
                100.0,
                &[],
                false,
            )
            .await
            .expect("transcript");
        assert_eq!(heard.info.text, "We're late.");
        assert_eq!(heard.words.len(), 2);
        // whisper-1 is $0.006 a minute: 100 seconds is one cent.
        assert_eq!((heard.cents, heard.cost_unknown), (1, false));

        let jobs = store.list_jobs(Some(&proj.id), 10).expect("jobs");
        assert_eq!(jobs.len(), 1, "{jobs:#?}");
        let job = &jobs[0];
        assert_eq!(job.task, Some(ProductionTask::Transcribe));
        assert_eq!(job.status, JobStatus::Completed);
        assert_eq!(
            (job.provider_id.as_str(), job.model_id.as_str()),
            ("openai", "whisper-1")
        );
        assert_eq!(job.target_kind, "review_transcript");
        assert_eq!(job.actual_cost_cents, Some(1));
        assert_eq!(job.output_text.as_deref(), Some("We're late."));
        let after = store.get_budget_summary().expect("budget");
        assert_eq!(after.total_spent_cents, before.total_spent_cents + 1);
        assert_eq!(after.active_jobs, 0);

        // With no money left it is refused before anything is sent.
        store
            .update_budget_limit(after.total_spent_cents)
            .expect("limit");
        let err = store
            .transcribe_master(
                &secrets,
                &proj.id,
                "video_1",
                b"RIFF-not-really",
                100.0,
                &[],
                false,
            )
            .await
            .expect_err("over budget");
        assert!(matches!(err, CoreError::BudgetExceeded(_)), "{err}");
        assert_eq!(openai.requests_to("/v1/audio/transcriptions").len(), 1);
        assert_eq!(store.list_jobs(Some(&proj.id), 10).expect("jobs").len(), 1);
    }

    /// One second of silence per second asked for, as 16 kHz mono PCM.
    fn silent_wav(seconds: usize) -> Vec<u8> {
        let data = vec![0u8; seconds * 16_000 * 2];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    /// Live review 2026-12-22: the script says "Forty years ago tonight."
    /// and the transcriber wrote "40 years ago tonight."; the line scored
    /// 75% and, because the search for it elsewhere began one word early,
    /// in the shot before, it was reported misplaced.
    #[test]
    fn a_number_is_the_same_spelled_or_in_figures() {
        assert_eq!(
            normalize_tokens("Forty years ago tonight."),
            normalize_tokens("40 years ago tonight.")
        );
        assert_eq!(
            normalize_tokens("Pier twenty-one, at seven."),
            normalize_tokens("Pier 21 at 7")
        );
        assert_eq!(
            normalize_tokens("a well-known reef"),
            normalize_tokens("a well known reef")
        );
        // Not everything with a number in it is a number.
        assert_eq!(normalize_tokens("someone"), ["someone"]);
        // A full stop ends the number.
        assert_eq!(
            normalize_tokens("I said forty. Two of them left."),
            ["i", "said", "40", "2", "of", "them", "left"]
        );
    }

    #[test]
    fn a_line_is_not_misplaced_by_the_word_before_it() {
        let w = words(&[
            ("reef?", 3.5),
            ("Forty", 4.2),
            ("years", 4.5),
            ("ago", 4.8),
            ("tonight.", 5.1),
        ]);
        // Three words of four heard, in the shot: garbled, and where it is.
        let c = check_dialogue_line(
            "JONAS",
            "Forty winters ago tonight.",
            &w,
            "reef? Forty years ago tonight.",
            4.0,
            6.0,
        );
        assert_eq!(c.verdict, DialogueVerdict::Garbled, "{c:?}");
        assert_eq!(c.found_at_s, None);

        // Nor when that word happens to be one of the line's own.
        let w = words(&[("you", 3.0), ("go", 4.2), ("ahead", 4.5), ("now.", 4.8)]);
        let c = check_dialogue_line("JONAS", "You go ahead now.", &w, "", 4.0, 6.0);
        assert_eq!(c.verdict, DialogueVerdict::Garbled, "{c:?}");
        assert_eq!(c.found_at_s, None);
    }

    #[test]
    fn the_film_is_heard_shot_by_shot() {
        // Harbor Light's first six shots: lines in the third and the fifth.
        let shots = [
            (0.0, 2.5, ""),
            (2.5, 4.5, ""),
            (4.5, 6.5, "Nothing out there, Jonas."),
            (6.5, 8.5, ""),
            (8.5, 12.0, "That's a K."),
            (12.0, 14.5, ""),
        ];
        let near =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
        let got = line_stretches(&shots, 14.5);
        // Only the shots with a line: over music alone a speech model makes
        // words up.
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!((got[0].shot, got[1].shot), (2, 4));
        assert_eq!(got[0].line, "Nothing out there, Jonas.");
        assert!(
            near(got[0].window, (4.5, 6.5)) && near(got[0].span, (4.2, 6.8)),
            "{got:?}"
        );
        assert!(near(got[1].span, (8.2, 12.3)), "{got:?}");
        // The shots without a line either side are where a line that is not
        // in its own shot is looked for.
        assert!(near(got[0].before.unwrap(), (0.0, 4.5)), "{got:?}");
        assert!(near(got[0].after.unwrap(), (6.5, 8.5)), "{got:?}");
        assert!(near(got[1].before.unwrap(), (6.5, 8.5)), "{got:?}");
        assert!(near(got[1].after.unwrap(), (12.0, 14.5)), "{got:?}");
        // Lines back to back keep a stretch each, with nothing between;
        // nothing spills past the film.
        let talk = line_stretches(&[(0.0, 2.0, "Yes."), (2.0, 4.0, "No.")], 4.0);
        assert_eq!(talk.len(), 2);
        assert_eq!((talk[0].span.0, talk[1].span.1), (0.0, 4.0));
        assert!(talk[0].before.is_none() && talk[0].after.is_none() && talk[1].before.is_none());
        // With no lines there is nothing to listen for.
        assert!(line_stretches(&[(0.0, 9.0, " ")], 9.0).is_empty());
        assert!(line_stretches(&[], 9.0).is_empty());
        // A shot the film ends before cannot be listened to.
        let cut_short = line_stretches(&[(0.0, 4.0, "Yes."), (4.0, 6.0, "No.")], 3.9);
        assert_eq!(cut_short.len(), 1, "{cut_short:?}");

        // A stretch is cut out as a WAV of its own, of the right length.
        let wav = silent_wav(10);
        let piece = wav_span(&wav, 4.2, 6.8).expect("a piece");
        assert_eq!(&piece[0..4], b"RIFF");
        assert_eq!(piece.len(), 44 + (2.6f64 * 32_000.0).round() as usize);
        assert_eq!(
            wav_span(&piece, 0.0, 99.0).expect("whole").len(),
            piece.len()
        );
        assert!(wav_span(b"RIFF-not-really", 0.0, 1.0).is_none());

        // Words keep their place inside the stretch and cannot leave it,
        // however far off the transcriber's clock is: a word timed past the
        // end still counts for the shot.
        let said = |w: &str, a: f32, b: f32| TranscriptWord {
            word: w.into(),
            start_s: a,
            end_s: b,
        };
        for span in [(8.2, 12.3), (4.2, 6.8), (1.7, 4.3), (0.0, 3.8)] {
            let placed = place_words(
                span,
                "That's a K.",
                vec![
                    said("That's", 0.0, 0.0),
                    said("a", 0.4, 0.7),
                    said("K.", 30.0, 31.0),
                ],
            );
            let c = check_dialogue_line(
                "MARA",
                "That's a K.",
                &placed,
                "That's a K.",
                span.0 + 0.3,
                span.1 - 0.3,
            );
            assert_eq!(c.verdict, DialogueVerdict::Ok, "{span:?} {placed:?}");
            assert!((c.similarity - 1.0).abs() < 1e-6, "{span:?} {c:?}");
        }
        // With no timings, they are spread across it.
        let spread = place_words((4.0, 6.0), "Nothing out there, Jonas.", Vec::new());
        assert_eq!(spread.len(), 4);
        assert!(
            spread[0].start_s >= 4.0 && spread[3].end_s <= 6.0,
            "{spread:?}"
        );
        assert!(spread[1].start_s > spread[0].start_s);
    }

    /// A speech service that hears each request's words in turn, every word
    /// "at" one second in: its clock is no use.
    async fn hearing(
        answers: Vec<Result<&str, u16>>,
    ) -> (
        tempfile::TempDir,
        StudioStore,
        SecretStore,
        String,
        crate::ai::mock::MockProvider,
    ) {
        use crate::ai::mock::{MockProvider, MockRoute};
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(false);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let mut routes = vec![MockRoute::json(
            "GET",
            "/v1/models",
            200,
            json!({"object": "list", "data": [
                {"id": "whisper-1", "object": "model", "owned_by": "openai"},
                {"id": "gpt-6.2-sol", "object": "model", "owned_by": "openai"}
            ]}),
        )];
        for answer in answers {
            routes.push(match answer {
                Ok(text) => {
                    let words: Vec<serde_json::Value> = text
                        .split_whitespace()
                        .map(|w| json!({"word": w, "start": 1.0, "end": 1.1}))
                        .collect();
                    MockRoute::json(
                        "POST",
                        "/v1/audio/transcriptions",
                        200,
                        json!({"task": "transcribe", "duration": 3.0, "text": text, "words": words}),
                    )
                    .times(1)
                }
                Err(status) => MockRoute::json(
                    "POST",
                    "/v1/audio/transcriptions",
                    status,
                    json!({"error": {"message": "The server had an error."}}),
                ),
            });
        }
        let openai = MockProvider::start(routes).await;
        store
            .set_base_url_override("openai", &format!("{}/v1", openai.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "sk-proj-test-key", None)
            .await
            .expect("connects");
        let proj = store.create_project("Harbor Light").expect("project");
        (dir, store, secrets, proj.id, openai)
    }

    const FIRST_LINE: &str = "Nothing out there, Jonas.";
    const SECOND_LINE: &str = "That's a K. The light's telling her to go ahead.";

    fn two_lines() -> Vec<LineStretch> {
        line_stretches(
            &[
                (0.0, 4.5, ""),
                (4.5, 6.5, FIRST_LINE),
                (6.5, 8.5, ""),
                (8.5, 12.0, SECOND_LINE),
            ],
            12.0,
        )
    }

    /// Live render 2026-12-22: one transcript of the whole film put the
    /// second line right after the first, three seconds before its shot, and
    /// the review called a correctly placed line misplaced. Heard shot by
    /// shot, a line is where its audio is.
    #[tokio::test]
    async fn a_line_is_placed_by_the_stretch_it_was_heard_in() {
        let (_dir, store, secrets, project, openai) =
            hearing(vec![Ok(FIRST_LINE), Ok(SECOND_LINE)]).await;
        let heard = store
            .transcribe_master(
                &secrets,
                &project,
                "video_1",
                &silent_wav(12),
                12.0,
                &two_lines(),
                false,
            )
            .await
            .expect("transcript");
        assert_eq!(heard.info.pieces, 2);
        assert_eq!(heard.info.text, format!("{FIRST_LINE} {SECOND_LINE}"));
        assert_eq!(heard.shots, [1, 3]);
        assert_eq!(heard.note, None);
        assert_eq!(openai.requests_to("/v1/audio/transcriptions").len(), 2);
        // One job, and one cent, for the film: whisper-1 is $0.006 a minute
        // and under seven seconds were sent.
        let jobs = store.list_jobs(Some(&project), 10).expect("jobs");
        assert_eq!(jobs.len(), 1, "{jobs:#?}");
        assert_eq!(jobs[0].actual_cost_cents, Some(1));
        assert_eq!((heard.cents, heard.cost_unknown), (1, false));

        let check = |line: &str, a: f64, b: f64| {
            check_dialogue_line("MARA", line, &heard.words, &heard.info.text, a, b)
        };
        let first = check(FIRST_LINE, 4.5, 6.5);
        assert_eq!(first.verdict, DialogueVerdict::Ok, "{first:?}");
        let second = check(SECOND_LINE, 8.5, 12.0);
        assert_eq!(second.verdict, DialogueVerdict::Ok, "{second:?}");
        // A line that really is in another shot is still caught.
        let elsewhere = check(FIRST_LINE, 8.5, 12.0);
        assert_eq!(
            elsewhere.verdict,
            DialogueVerdict::Misplaced,
            "{elsewhere:?}"
        );
    }

    /// A line that plays over the shot after its own, one with no line, is
    /// out of place and not missing: when a line is not in its shot, the
    /// shots either side are listened to as well.
    #[tokio::test]
    async fn a_line_not_in_its_shot_is_looked_for_either_side() {
        let (_dir, store, secrets, project, openai) = hearing(vec![
            Ok(""),          // the first line's own shot
            Ok(""),          // the shots before it
            Ok(FIRST_LINE),  // the shot after it
            Ok(SECOND_LINE), // the second line's own shot
        ])
        .await;
        let heard = store
            .transcribe_master(
                &secrets,
                &project,
                "video_1",
                &silent_wav(12),
                12.0,
                &two_lines(),
                false,
            )
            .await
            .expect("transcript");
        assert_eq!(openai.requests_to("/v1/audio/transcriptions").len(), 4);
        assert_eq!(store.list_jobs(Some(&project), 10).expect("jobs").len(), 1);
        let first =
            check_dialogue_line("MARA", FIRST_LINE, &heard.words, &heard.info.text, 4.5, 6.5);
        assert_eq!(first.verdict, DialogueVerdict::Misplaced, "{first:?}");
        let at = first.found_at_s.expect("where it was heard");
        assert!((6.5..8.5).contains(&at), "{at}");
    }

    /// The service gives out part way through. What was heard is kept and
    /// paid for, and the shots that were not listened to are named, not
    /// judged.
    #[tokio::test]
    async fn listening_cut_short_keeps_what_was_heard() {
        let (_dir, store, secrets, project, _openai) =
            hearing(vec![Ok(FIRST_LINE), Err(500)]).await;
        let heard = store
            .transcribe_master(
                &secrets,
                &project,
                "video_1",
                &silent_wav(12),
                12.0,
                &two_lines(),
                false,
            )
            .await
            .expect("what was heard");
        assert_eq!(heard.shots, [1]);
        assert_eq!(heard.info.text, FIRST_LINE);
        let note = heard.note.clone().expect("a note");
        assert!(note.contains("1 of 2"), "{note}");
        let jobs = store.list_jobs(Some(&project), 10).expect("jobs");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, crate::generation::JobStatus::Completed);
        assert_eq!(jobs[0].actual_cost_cents, Some(heard.cents));
        assert!(heard.cents >= 1);

        // With nothing heard at all it is an error, as before.
        let (_dir, store, secrets, project, _openai) = hearing(vec![Err(500)]).await;
        let err = store
            .transcribe_master(
                &secrets,
                &project,
                "video_1",
                &silent_wav(12),
                12.0,
                &two_lines(),
                false,
            )
            .await
            .expect_err("nothing heard");
        assert!(matches!(err, CoreError::Provider(_)), "{err}");
        let jobs = store.list_jobs(Some(&project), 10).expect("jobs");
        assert_eq!(jobs[0].status, crate::generation::JobStatus::Failed);
    }

    /// The transcriber the filmmaker routed comes first, then one that
    /// declares word timings, and a service with an account problem goes
    /// last.
    #[test]
    fn transcribers_rank_by_route_then_what_they_declare() {
        let model = |provider: &str, id: &str| ModelSpec {
            capabilities: vec![ai::Capability::Transcribe],
            ..ModelSpec::new(provider, id, id)
        };
        let mut timed = model("openai", "whisper-1");
        timed.capabilities.push(ai::Capability::TranscribeWordTimes);
        let models = vec![
            model("openai", "gpt-transcribe"),
            model("venice", "some-transcriber"),
            timed,
        ];
        let ids = |v: Vec<ModelSpec>| v.into_iter().map(|m| m.model_id).collect::<Vec<_>>();
        assert_eq!(
            ids(rank_transcribers(&models, &[], None)),
            ["whisper-1", "gpt-transcribe", "some-transcriber"]
        );
        assert_eq!(
            ids(rank_transcribers(
                &models,
                &[],
                Some(("venice", "some-transcriber"))
            )),
            ["some-transcriber", "whisper-1", "gpt-transcribe"]
        );
        assert_eq!(
            ids(rank_transcribers(&models, &["openai".to_string()], None)),
            ["some-transcriber", "whisper-1", "gpt-transcribe"]
        );
    }

    /// Reproduces the 2026-12-22 Venice baseline: every critique came back
    /// HTTP 413, and the review still printed "overall 8.3/10" with one Low
    /// note. A review that could not look at the pictures has to say so
    /// where nobody can miss it.
    #[tokio::test]
    async fn a_review_whose_critic_failed_says_the_pictures_were_not_judged() {
        use crate::ai::mock::{MockProvider, MockRoute};
        use crate::production::CreateVideoRequest;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(false);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let critic = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model", "display_name": "Claude Opus 5.5",
                                 "capabilities": {"structured_outputs": {"supported": true},
                                                  "image_input": {"supported": true}}}],
                       "has_more": false}),
            ),
            MockRoute {
                status: 413,
                ..MockRoute::bytes(
                    "POST",
                    "/v1/messages",
                    "text/html",
                    b"<html><head>\n<title>413 Request Entity Too Large</title>\n</head>\n<body>\n<h1>Error: Request Entity Too Large</h1>\n</body></html>".to_vec(),
                )
            },
        ])
        .await;
        store
            .set_base_url_override("anthropic", &critic.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("critic connects");
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text:
                    "INT. HARBOR OFFICE - NIGHT\n\nRain on the glass.\n\nMARA\nNothing out there.\n\nJONAS\nLook again.\n"
                        .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let n = detail.shots.len() as u32;
        assert!(n >= 2);

        let review = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    out_dir: Some(dir.path().join("out")),
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("review");

        assert_eq!(review.scores.shots_not_judged, Some(n));
        assert!(review.scores.identity.is_none());
        let unjudged: Vec<&ReviewIssue> = review
            .issues
            .iter()
            .filter(|i| i.category == IssueCategory::Pipeline && i.severity == Severity::High)
            .collect();
        assert_eq!(unjudged.len(), n as usize, "{:#?}", review.issues);
        for issue in &unjudged {
            assert!(
                issue.detail.starts_with("The pictures were not judged: "),
                "{}",
                issue.detail
            );
            assert!(issue.detail.contains("413 Request Entity Too Large"));
            assert!(!issue.detail.contains('<') && !issue.detail.contains('\n'));
        }
        let md = render_markdown(&review);
        assert!(
            md.contains(&format!("The pictures in {n} of {n} shots were not judged")),
            "{md}"
        );
    }

    /// The film rendered 2026-12-22: in most shots the characters look into
    /// the camera. A critic pleased with the picture cannot pass that, and
    /// the film's scores say how much of it there is.
    #[tokio::test]
    async fn a_generous_critic_cannot_pass_a_stare_into_the_lens() {
        use crate::production::CreateVideoRequest;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let answer = json!({
            "scores": {"identity": 9, "wardrobe": 9, "location": 9, "adherence": 10,
                       "composition": 9, "artifacts": 9},
            "people": [{"who": "Mara", "description": "woman, 40s, yellow raincoat",
                        "matches_reference": "yes", "eyes": "camera"}],
            "issues": [],
            "summary": "A fine portrait."
        })
        .to_string();
        let critic = crate::generation::tests::anthropic_mock(&answer).await;
        store
            .set_base_url_override("anthropic", &critic.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("critic connects");

        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there.\n\nMARA\nI looked twice.\n"
                    .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        assert_eq!(detail.shots.len(), 2);
        // The first shot is blocked, in a set; the second is as parsed.
        let blocking = Blocking {
            camera: "across the console".into(),
            subjects: vec![BlockedSubject {
                name: "Mara".into(),
                place: "seated at the console".into(),
                side: Some(FrameSide::Left),
                looks_at: "the radar screen".into(),
                gaze: Some(Gaze::Down),
            }],
            ..Blocking::default()
        };
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE shots SET blocking_json = ?2 WHERE id = ?1",
                rusqlite::params![detail.shots[0].id, blocking.to_column()],
            )
            .unwrap();
        store
            .set_scene_staging(&detail.scenes[0].id, "The console runs under the window.")
            .expect("set");

        let review = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    out_dir: Some(dir.path().join("out")),
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("review");

        for shot in &review.shots {
            let v = shot.vision.as_ref().expect("critique");
            assert_eq!(v.lens_stares, 1);
            assert_eq!(v.people[0].eyes, EyesOn::Camera);
            assert!(
                v.scores.adherence <= LENS_STARE_ADHERENCE_CAP,
                "the critic said 10, the account says otherwise: {}",
                v.scores.adherence
            );
        }
        let said = |n: u32| -> Vec<&ReviewIssue> {
            review
                .issues
                .iter()
                .filter(|i| i.shot_number == Some(n) && i.category == IssueCategory::Eyeline)
                .collect()
        };
        let first = said(detail.shots[0].shot_number);
        assert_eq!(first.len(), 1, "{:#?}", review.issues);
        assert_eq!(first[0].severity, Severity::High);
        assert_eq!(
            first[0].detail,
            "Mara looks into the lens; the shot has them looking at the radar screen"
        );
        assert_eq!(first[0].likely_cause, None);
        let second = said(detail.shots[1].shot_number);
        assert_eq!(
            second[0].detail,
            "Mara looks into the lens; nothing has them address the camera"
        );
        assert!(
            second[0]
                .likely_cause
                .as_deref()
                .is_some_and(|c| c.contains("no blocking")),
            "{:?}",
            second[0]
        );
        // Two people seen, both looking at the audience.
        assert_eq!(review.scores.eyelines, Some(0.0));
        assert_eq!(review.scores.lens_stares, Some(2));
        let md = render_markdown(&review);
        assert!(
            md.contains("eyes in the scene 0.0, looks into the lens 2"),
            "{md}"
        );

        // The critic is told how the blocked shot is blocked, and only it.
        let sent: Vec<String> = critic
            .requests_to("/v1/messages")
            .into_iter()
            .map(|r| r.json().to_string())
            .collect();
        let blocked: Vec<&String> = sent.iter().filter(|b| b.contains("Blocking:")).collect();
        assert_eq!(blocked.len(), 1, "{sent:#?}");
        assert!(
            blocked[0].contains("Mara: seated at the console, on the left of frame, eyes on the radar screen, downward."),
            "{}",
            blocked[0]
        );
        assert!(
            sent.iter()
                .filter(|b| b.contains("Description:"))
                .all(|b| b.contains("The set: The console runs under the window.")),
            "{sent:#?}"
        );
    }

    /// The critic is shown the whole cast, must name every person, and a
    /// stranger in the lead's close-up is a High issue even when the critic
    /// itself scores identity 10 (as it did for the 2026-12-17 render).
    #[tokio::test]
    async fn a_generous_critic_cannot_pass_a_stranger_as_the_lead() {
        use crate::production::CreateVideoRequest;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let answer = json!({
            "scores": {"identity": 10, "wardrobe": 9, "location": 9, "adherence": 9,
                       "composition": 8, "artifacts": 9},
            "people": [{"who": "unknown", "description": "woman, 20s, blonde bob",
                        "matches_reference": "no_reference"}],
            "issues": [],
            "summary": "Clean close-up."
        })
        .to_string();
        let critic = crate::generation::tests::anthropic_mock(&answer).await;
        store
            .set_base_url_override("anthropic", &critic.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("critic connects");

        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nRain on the glass.\n\nMARA\nNothing out there.\n\nJONAS\nLook again.\n\nILYA\nShe is right.\n\nTOMAS\nQuiet.\n"
                    .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        // Every cast member has a face on file.
        let png = dir.path().join("face.png");
        for (i, e) in store
            .list_library_elements(Some(&proj.id), true, None)
            .unwrap()
            .iter()
            .filter(|e| e.kind == ElementKind::Character)
            .enumerate()
        {
            media::generate_demo_image(
                &png,
                ["#aa3311", "#11aa33", "#3311aa", "#aaaa11"][i % 4],
                320,
                320,
            )
            .expect("face");
            let asset = store
                .import_media_file(&png, Some(&proj.id), "test", "{}")
                .expect("import");
            store
                .add_element_asset(&e.id, &asset.id, "Headshot", true)
                .expect("attach");
        }

        let review = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    out_dir: Some(dir.path().join("out")),
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("review");

        let mara_shot = detail
            .shots
            .iter()
            .position(|s| s.dialogue_speaker == "Mara")
            .expect("MARA's close-up");
        let v = review.shots[mara_shot].vision.as_ref().expect("critique");
        assert!(!v.placeholder);
        assert!(
            v.scores.identity <= WRONG_PERSON_IDENTITY_CAP,
            "the critic said 10, the account says otherwise: {}",
            v.scores.identity
        );
        assert_eq!(v.unexpected_people, 1);
        assert_eq!(v.people[0].who, PERSON_UNKNOWN);
        let n = detail.shots[mara_shot].shot_number;
        assert!(
            review.issues.iter().any(|i| i.shot_number == Some(n)
                && i.category == IssueCategory::Identity
                && i.severity == Severity::High
                && i.detail.contains("Mara")
                && i.detail.contains("blonde bob")),
            "{:#?}",
            review.issues
        );

        // What the critic was sent for that shot.
        let sent = critic
            .requests_to("/v1/messages")
            .into_iter()
            .map(|r| r.json())
            .find(|b| b.to_string().contains("Mara Close-Up"))
            .expect("MARA's critique");
        let body = sent.to_string();
        // The whole cast is named and offered, not only who the shot calls for.
        for name in ["Mara", "Jonas", "Ilya", "Tomas"] {
            assert!(
                body.contains(&format!("reference for character {name}.")),
                "{name}: {body}"
            );
        }
        assert!(body.contains("name each person as one of:"), "{body}");
        let who = &sent["output_config"]["format"]["schema"]["properties"]["people"]["items"]["properties"]
            ["who"]["enum"];
        assert_eq!(who.as_array().map(Vec::len), Some(6), "{who}");
        // Three frames and four faces do not fit in six images: the frames
        // share one sheet so that no face is dropped.
        assert_eq!(body.matches("\"type\":\"image\"").count(), 5, "{body}");
        assert!(body.contains("side by side in time order"), "{body}");
        assert!(
            body.contains("Image 2: reference for character Mara."),
            "{body}"
        );
    }

    fn line(shot: u32, speaker: &str, voice: Option<&str>) -> SpokenLine {
        SpokenLine {
            shot_number: shot,
            speaker: speaker.into(),
            voice: voice.map(str::to_string),
            by_video_model: false,
        }
    }

    /// The 2026-12-17 render: every character spoke as "Aiden".
    #[test]
    fn characters_sharing_a_voice_is_a_high_issue() {
        let (found, score) = check_voices(&[
            line(2, "MARA", Some("tts-qwen3/Aiden")),
            line(3, "JONAS", Some("tts-qwen3/Aiden")),
            line(4, "MARA", Some("tts-qwen3/Aiden")),
            line(5, "JONAS", Some("tts-qwen3/Aiden")),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        let (shot, sev, detail, _) = &found[0];
        assert_eq!((*shot, *sev), (None, Severity::High));
        assert!(
            detail.contains("MARA and JONAS share one voice"),
            "{detail}"
        );
        // MARA keeps the voice; both of JONAS's lines are wrong.
        assert_eq!(score, Some(5.0));
    }

    #[test]
    fn voice_check_rules() {
        // One voice each, different voices: clean.
        let (found, score) = check_voices(&[
            line(1, "MARA", Some("kokoro/af_bella")),
            line(2, "JONAS", Some("kokoro/am_adam")),
            line(3, "mara", Some("kokoro/af_bella")),
        ]);
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(score, Some(10.0));

        // A character whose voice changes: the odd line is named.
        let (found, score) = check_voices(&[
            line(1, "MARA", Some("kokoro/af_bella")),
            line(2, "MARA", Some("kokoro/af_bella")),
            line(3, "MARA", Some("qwen3/Vivian")),
            line(4, "JONAS", Some("kokoro/am_adam")),
        ]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, Severity::High);
        assert!(found[0].2.contains("MARA speaks in 2 different voices"));
        assert!(
            found[0].2.contains("qwen3/Vivian in shot 3"),
            "{}",
            found[0].2
        );
        assert_eq!(score, Some(7.5));

        // A line the video model voiced is not the cast voice.
        let mut joint = line(2, "MARA", None);
        joint.by_video_model = true;
        let (found, score) = check_voices(&[line(1, "MARA", Some("kokoro/af_bella")), joint]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, Severity::Medium);
        assert!(found[0].2.contains("voiced by the video model in shot 2"));
        assert_eq!(score, Some(5.0));

        // Nothing known: nothing claimed.
        assert_eq!(check_voices(&[line(1, "MARA", None)]), (Vec::new(), None));
        assert_eq!(check_voices(&[]), (Vec::new(), None));
    }

    /// How the film holds together counts for a fifth of the overall score
    /// when all three of its dimensions were measured, and for
    /// proportionally less when fewer were: one clean dimension is thin
    /// evidence and must not lift a film of bad shots.
    #[test]
    fn overall_leans_on_continuity_only_as_far_as_it_was_measured() {
        // Nothing measured across shots: the shots' mean stands.
        assert_eq!(overall_score(3.0, [None, None, None]), (3.0, None));
        // Pacing alone, spotless: a third of the weight, not all of it.
        let (overall, continuity) = overall_score(3.0, [None, None, Some(10.0)]);
        assert_eq!(continuity, Some(10.0));
        assert!(
            (overall - (3.0 + (10.0 - 3.0) * 0.2 / 3.0)).abs() < 1e-4,
            "{overall}"
        );
        assert!(overall < 3.5);
        // All three: the full fifth.
        let (overall, continuity) = overall_score(9.0, [Some(4.0), Some(5.0), Some(9.0)]);
        assert_eq!(continuity, Some(6.0));
        assert!(
            (overall - (0.8 * 9.0 + 0.2 * 6.0)).abs() < 1e-4,
            "{overall}"
        );
    }

    #[test]
    fn pacing_check_rules() {
        let shot = |n, duration_ms, held_ms, speech_ms: Option<u32>, words| PacingInput {
            shot_number: n,
            duration_ms,
            held_ms,
            speech_ms,
            speech_lead_ms: if speech_ms.is_some() { 200 } else { 0 },
            words,
        };
        // A well-cut scene: nothing to say.
        let (found, score) = check_pacing(&[
            shot(1, 2500, 0, None, 0),
            shot(2, 2600, 0, Some(2100), 6),
            shot(3, 4100, 0, Some(3600), 9),
        ]);
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(score, Some(10.0));

        let (found, score) = check_pacing(&[
            // The take ran out a second before the line did.
            shot(1, 4000, 1000, Some(4000), 9),
            // Three seconds of nothing after a short line.
            shot(2, 5000, 0, Some(1500), 4),
            // Twelve words in a second and a half.
            shot(3, 2000, 0, Some(1500), 12),
            // A flash of a shot.
            shot(4, 400, 0, None, 0),
        ]);
        let by_shot =
            |n: u32| -> Vec<&Finding> { found.iter().filter(|f| f.0 == Some(n)).collect() };
        assert_eq!(by_shot(1)[0].1, Severity::High);
        assert!(by_shot(1)[0].2.contains("holds for 1.0s"));
        assert_eq!(by_shot(2)[0].1, Severity::Low);
        assert!(by_shot(2)[0].2.contains("3.3s of nothing"));
        assert_eq!(by_shot(3)[0].1, Severity::Medium);
        assert!(by_shot(3)[0].2.contains("rushed"));
        assert!(by_shot(4)[0].2.contains("too short to read"));
        // 1 + 0.3 + 0.6 + 0.3 of four shots lost.
        assert!((score.unwrap() - 10.0 * (1.0 - 2.2 / 4.0)).abs() < 1e-3);

        // Five line shots of one length: the metronome.
        let even: Vec<PacingInput> = (1..=5).map(|n| shot(n, 3000, 0, Some(2500), 7)).collect();
        let (found, _) = check_pacing(&even);
        assert_eq!(found.len(), 1);
        assert!(found[0].0.is_none() && found[0].2.contains("one rhythm"));
        assert_eq!(check_pacing(&[]), (Vec::new(), None));
    }

    #[test]
    fn consistency_is_the_share_of_matching_shots() {
        assert_eq!(consistency_score(0, 0), 10.0);
        assert_eq!(consistency_score(4, 0), 10.0);
        assert_eq!(consistency_score(4, 1), 7.5);
        assert_eq!(consistency_score(2, 2), 0.0);
    }

    /// Each shot passes the critic alone; only putting the appearances side
    /// by side shows that one of them is a different woman.
    #[tokio::test]
    async fn cross_shot_pass_names_the_shot_where_the_lead_changes_face() {
        use crate::ai::mock::{MockProvider, MockRoute};
        use crate::production::CreateVideoRequest;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let message = |text: String| {
            MockRoute::json(
                "POST",
                "/v1/messages",
                200,
                json!({"model": "claude-opus-5-5", "stop_reason": "end_turn",
                       "content": [{"type": "text", "text": text}],
                       "usage": {"input_tokens": 40, "output_tokens": 25}}),
            )
        };
        // The per-shot critic is content with every shot.
        let content = json!({
            "scores": {"identity": 9, "wardrobe": 9, "location": 9, "adherence": 9,
                       "composition": 8, "artifacts": 9},
            "people": [{"who": "Mara", "description": "woman, 40s", "matches_reference": "yes"}],
            "issues": [],
            "summary": "Fine."
        })
        .to_string();
        let same = json!({"choice": "same person", "reason": "Same face and hair."}).to_string();
        let different = json!({"choice": "different person",
            "reason": "The woman in image 2 is blonde and about twenty years younger."})
        .to_string();
        let judge = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model", "display_name": "Claude Opus 5.5",
                                 "capabilities": {"structured_outputs": {"supported": true},
                                                  "image_input": {"supported": true}}}],
                       "has_more": false}),
            ),
            // Five shots critiqued, then MARA's three appearances compared.
            message(content).times(5),
            message(same.clone()).times(1),
            message(different).times(1),
            message(same),
        ])
        .await;
        store
            .set_base_url_override("anthropic", &judge.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("judge connects");

        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nRain on the glass.\n\nMARA\nNothing out there.\n\nJONAS\nLook again.\n\nMARA\nI did.\n\nMARA\nTwice.\n"
                    .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        assert_eq!(detail.shots.len(), 5);
        let mara = store
            .list_library_elements(Some(&proj.id), true, None)
            .unwrap()
            .into_iter()
            .find(|e| e.name == "Mara")
            .expect("MARA");
        let png = dir.path().join("face.png");
        media::generate_demo_image(&png, "#aa3311", 320, 320).expect("face");
        let asset = store
            .import_media_file(&png, Some(&proj.id), "test", "{}")
            .expect("import");
        store
            .add_element_asset(&mara.id, &asset.id, "Headshot", true)
            .expect("attach");

        let review = store
            .review_video(&secrets, &video.id, ReviewOptions::default())
            .await
            .expect("review");

        let mara_shots: Vec<u32> = detail
            .shots
            .iter()
            .filter(|s| s.dialogue_speaker == "Mara")
            .map(|s| s.shot_number)
            .collect();
        assert_eq!(mara_shots.len(), 3);
        // JONAS appears once: nothing to compare.
        assert_eq!(
            review.cast_consistency.len(),
            1,
            "{:?}",
            review.cast_consistency
        );
        let c = &review.cast_consistency[0];
        assert_eq!(c.character, "Mara");
        assert_eq!(c.compared_with, "reference");
        assert_eq!(c.shots_checked, mara_shots);
        assert_eq!(c.outliers.len(), 1);
        assert_eq!(c.outliers[0].shot_number, mara_shots[1]);
        assert!((c.score - 10.0 * 2.0 / 3.0).abs() < 1e-3);

        // The outlier is a High issue that says what differs, and the shot's
        // own identity score no longer stands.
        assert!(
            review
                .issues
                .iter()
                .any(|i| i.shot_number == Some(mara_shots[1])
                    && i.category == IssueCategory::Identity
                    && i.severity == Severity::High
                    && i.detail.contains("blonde")
                    && i.detail.contains("their reference")),
            "{:#?}",
            review.issues
        );
        let by_number = |n: u32| {
            review
                .shots
                .iter()
                .find(|s| s.shot_number == n)
                .and_then(|s| s.vision.as_ref())
                .expect("critique")
        };
        assert!(by_number(mara_shots[1]).scores.identity <= WRONG_PERSON_IDENTITY_CAP);
        assert_eq!(by_number(mara_shots[0]).scores.identity, 9.0);

        // Each comparison is one judgement call on two images.
        let asked: Vec<_> = judge
            .requests_to("/v1/messages")
            .into_iter()
            .map(|r| r.json().to_string())
            .filter(|b| b.contains("the same person as in image 1?"))
            .collect();
        assert_eq!(asked.len(), 3);
        assert!(
            asked
                .iter()
                .all(|b| b.matches("\"type\":\"image\"").count() == 2)
        );
        let calls = review
            .cost
            .job_ids
            .iter()
            .filter(|id| store.get_job(id).unwrap().task == Some(ProductionTask::Decide))
            .count();
        assert_eq!(calls, 3, "judgement calls are on the ledger");

        // The scorecard carries it.
        let cross = review.scores.cross_shot_identity.expect("cross-shot score");
        assert!((cross - 10.0 * 2.0 / 3.0).abs() < 1e-3);
        assert!(review.scores.continuity.is_some());
        // The mock critic sees MARA in all five shots; two do not call for her.
        assert_eq!(review.scores.unexpected_people, Some(2));
        // Two of five shots show somebody extra, and that counts against
        // how the film holds together.
        assert_eq!(review.scores.expected_cast, Some(6.0));
        assert_eq!(expected_cast_score(11, 3), Some(10.0 * 8.0 / 11.0));
        assert_eq!(expected_cast_score(0, 0), None);
        let md = render_markdown(&review);
        assert!(md.contains("only the cast on screen 6.0"), "{md}");
        assert!(md.contains("## Cast across shots"), "{md}");
        assert!(md.contains("Holds together"), "{md}");
    }

    /// A costume linked to a shot is what wardrobe is judged against, and a
    /// creature is cast like anyone else: both reach the critic.
    #[tokio::test]
    async fn the_critic_sees_the_costume_and_counts_a_creature_as_cast() {
        use crate::library::CreateElementRequest;
        use crate::production::{CreateVideoRequest, UpdateShotRequest};
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let answer = json!({
            "scores": {"identity": 9, "wardrobe": 9, "location": 9, "adherence": 9,
                       "composition": 8, "artifacts": 9},
            "people": [
                {"who": "Mara", "description": "woman, 40s", "matches_reference": "yes"},
                {"who": "The Hound", "description": "grey wolfhound", "matches_reference": "yes"}
            ],
            "issues": [],
            "summary": "Fine."
        })
        .to_string();
        let critic = crate::generation::tests::anthropic_mock(&answer).await;
        store
            .set_base_url_override("anthropic", &critic.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("critic connects");

        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there.\n".to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let png = dir.path().join("ref.png");
        let with_image = |kind, name: &str, colour: &str| {
            let el = store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .expect("element");
            media::generate_demo_image(&png, colour, 320, 320).expect("image");
            let asset = store
                .import_media_file(&png, Some(&proj.id), "test", "{}")
                .expect("import");
            store
                .add_element_asset(&el.id, &asset.id, "Reference", true)
                .expect("attach");
            el.id
        };
        let coat = with_image(ElementKind::Costume, "Yellow raincoat", "#ddcc11");
        let hound = with_image(ElementKind::Creature, "The Hound", "#777777");
        let shot = detail
            .shots
            .iter()
            .find(|s| s.dialogue_speaker == "Mara")
            .expect("MARA's shot");
        let mut linked = shot.linked_element_ids.clone();
        linked.extend([coat, hound]);
        store
            .update_shot(UpdateShotRequest {
                sync_strategy: None,
                blocking: None,
                shot_id: shot.id.clone(),
                title: shot.title.clone(),
                description: shot.description.clone(),
                dialogue_speaker: shot.dialogue_speaker.clone(),
                dialogue_line: shot.dialogue_line.clone(),
                framing: shot.framing.clone(),
                camera_movement: shot.camera_movement.clone(),
                lens_mm: shot.lens_mm,
                lighting_note: shot.lighting_note.clone(),
                duration_ms: shot.duration_ms,
                linked_element_ids: linked,
                linked_collection_ids: shot.linked_collection_ids.clone(),
            })
            .expect("link costume and creature");

        let review = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    transcribe: false,
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("review");

        let sent = critic.requests_to("/v1/messages")[0].json();
        let body = sent.to_string();
        assert!(
            body.contains("Yellow raincoat"),
            "the costume reference was not sent"
        );
        let who = sent["output_config"]["format"]["schema"]["properties"]["people"]["items"]
            ["properties"]["who"]["enum"]
            .to_string();
        assert!(who.contains("The Hound"), "{who}");
        assert!(
            !review
                .issues
                .iter()
                .any(|i| i.detail.contains("The Hound") || i.detail.contains("Mara")),
            "{:#?}",
            review.issues
        );
    }

    /// The cross-shot pass pays per comparison, so it keeps what it has
    /// learned when a later call fails, and a shot where the character
    /// cannot be seen well enough is left out instead of called an impostor.
    #[tokio::test]
    async fn cross_shot_pass_keeps_its_verdicts_and_skips_what_it_cannot_see() {
        use crate::ai::mock::{MockProvider, MockRoute};
        use crate::production::CreateVideoRequest;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let message = |text: String| {
            MockRoute::json(
                "POST",
                "/v1/messages",
                200,
                json!({"model": "claude-opus-5-5", "stop_reason": "end_turn",
                       "content": [{"type": "text", "text": text}],
                       "usage": {"input_tokens": 40, "output_tokens": 25}}),
            )
        };
        let answer =
            |choice: &str, reason: &str| json!({"choice": choice, "reason": reason}).to_string();
        let judge = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model", "display_name": "Claude Opus 5.5",
                                 "capabilities": {"structured_outputs": {"supported": true},
                                                  "image_input": {"supported": true}}}],
                       "has_more": false}),
            ),
            // Four shots critiqued, then MARA's four appearances compared.
            message(
                json!({
                    "scores": {"identity": 9, "wardrobe": 9, "location": 9, "adherence": 9,
                               "composition": 8, "artifacts": 9},
                    "people": [{"who": "Mara", "description": "woman, 40s",
                                "matches_reference": "yes"}],
                    "issues": [],
                    "summary": "Fine."
                })
                .to_string(),
            )
            .times(4),
            message(answer("same person", "Same face and hair.")).times(1),
            message(answer("cannot tell", "She has her back to the camera.")).times(1),
            message(answer("different person", "The woman in image 2 is blonde.")).times(1),
            // The account gives out before the fourth comparison.
            MockRoute::json(
                "POST",
                "/v1/messages",
                400,
                json!({"type": "error", "error": {"type": "invalid_request_error",
                       "message": "Your credit balance is too low to access the Anthropic API."}}),
            ),
        ])
        .await;
        store
            .set_base_url_override("anthropic", &judge.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("judge connects");

        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there.\n\nMARA\nI looked.\n\nMARA\nTwice.\n\nMARA\nGo home.\n"
                    .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let mara = store
            .list_library_elements(Some(&proj.id), true, None)
            .unwrap()
            .into_iter()
            .find(|e| e.name == "Mara")
            .expect("MARA");
        let png = dir.path().join("face.png");
        media::generate_demo_image(&png, "#aa3311", 320, 320).expect("face");
        let asset = store
            .import_media_file(&png, Some(&proj.id), "test", "{}")
            .expect("import");
        store
            .add_element_asset(&mara.id, &asset.id, "Headshot", true)
            .expect("attach");
        let shots: Vec<u32> = detail
            .shots
            .iter()
            .filter(|s| s.dialogue_speaker == "Mara")
            .map(|s| s.shot_number)
            .collect();
        assert_eq!(shots.len(), 4);

        let review = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    transcribe: false,
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("review");

        assert_eq!(review.cast_consistency.len(), 1, "{:?}", review.notes);
        let c = &review.cast_consistency[0];
        assert_eq!(c.shots_checked, vec![shots[0], shots[2]]);
        assert_eq!(c.not_judged, vec![shots[1]]);
        assert_eq!(c.outliers.len(), 1);
        assert_eq!(c.outliers[0].shot_number, shots[2]);
        assert!((c.score - 5.0).abs() < 1e-3);
        // The unseen shot is not blamed.
        assert!(
            !review
                .issues
                .iter()
                .any(|i| i.shot_number == Some(shots[1]) && i.category == IssueCategory::Identity),
            "{:#?}",
            review.issues
        );
        let stopped: Vec<&String> = review
            .notes
            .iter()
            .filter(|n| n.contains("cross-shot identity check stopped early"))
            .collect();
        assert_eq!(stopped.len(), 1, "{:?}", review.notes);
    }

    #[tokio::test]
    async fn reviews_a_demo_film_end_to_end() {
        use crate::production::CreateVideoRequest;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let proj = store.create_project("Review Test").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Critic Cut".to_string(),
                synopsis: String::new(),
                script_text: "INT. BRIDGE - NIGHT\n\nAmber consoles glow.\n\nMARA\nAll clear.\n\nEXT. AIRLOCK - NIGHT\n\nHatch opens.".to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        store
            .generate_shot_take(&secrets, &detail.shots[0].id, "video", false)
            .await
            .expect("video take");

        let out = dir.path().join("review-out");
        let review = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    out_dir: Some(out.clone()),
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("review");

        assert!(review.assembled_for_review);
        assert_eq!(review.shots.len(), detail.shots.len());
        assert!(review.metrics.duration_s > 1.0);
        assert!((review.metrics.duration_s - review.metrics.expected_duration_s).abs() < 0.5);
        assert!(
            review.metrics.analysis_error.is_none(),
            "{:?}",
            review.metrics.analysis_error
        );
        assert!(review.metrics.integrated_lufs.is_some());
        // Demo has no transcriber: degrade, don't fail.
        assert!(
            review
                .notes
                .iter()
                .any(|n| n.starts_with("transcription unavailable")),
            "{:?}",
            review.notes
        );
        assert!(review.transcript.is_none());
        // Every shot was critiqued through the job engine (demo placeholder).
        for s in &review.shots {
            let v = s.vision.as_ref().expect("vision critique");
            assert!(v.placeholder);
            assert_eq!(s.frames.len(), 3);
            assert!(s.frames.iter().all(|f| Path::new(f).is_file()));
            assert!(Path::new(s.contact_sheet.as_deref().unwrap()).is_file());
            assert!((0.0..=10.0).contains(&s.score));
        }
        let job = store.get_job(&review.cost.job_ids[0]).expect("job");
        assert_eq!(job.target_kind, "review");
        assert_eq!(job.task, Some(ProductionTask::ContinuityReview));
        assert_eq!(review.cost.cents, 0);
        // Shots without a video take are flagged with a cause.
        assert!(review.issues.iter().any(|i| {
            i.shot_number == Some(detail.shots[1].shot_number)
                && i.likely_cause
                    .as_deref()
                    .is_some_and(|c| c.contains("no video take"))
        }));
        assert!(review.shots[0].source == ShotSource::VideoTake);
        assert!(Path::new(review.film_grid.as_deref().unwrap()).is_file());
        let json_txt = fs::read_to_string(out.join("review.json")).expect("review.json");
        let back: FilmReview = serde_json::from_str(&json_txt).expect("roundtrip");
        assert_eq!(back.video_id, video.id);
        let md = fs::read_to_string(out.join("review.md")).expect("review.md");
        assert!(md.contains("# Review: Critic Cut"));
        assert!(md.contains("| # | Shot |"));

        // Metrics-only review without out_dir leaves no staging behind.
        let quick = store
            .review_video(
                &secrets,
                &video.id,
                ReviewOptions {
                    vision: false,
                    transcribe: false,
                    ..ReviewOptions::default()
                },
            )
            .await
            .expect("quick review");
        assert!(!quick.assembled_for_review);
        assert!(
            quick
                .shots
                .iter()
                .all(|s| s.vision.is_none() && s.frames.is_empty())
        );
        let staging_reviews = fs::read_dir(dir.path().join("staging"))
            .map(|d| {
                d.filter_map(Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().starts_with("review-"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(staging_reviews, 0);
    }
}
