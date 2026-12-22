// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Curated quality tiers.
//!
//! Capability flags say what a model *can* do, not how well. Counting flags
//! alone once routed dialogue to the weakest voice model on offer because it
//! had one more flag than the best. A tier is the studio's own judgement of
//! output quality for one kind of work, from 1 (rough draft) to 5 (best
//! available), and outranks preferred-capability counts when routing.
//!
//! Tiers are matched on the model id so models found by live discovery are
//! rated too. Anything unlisted gets [`UNRATED`], the middle of the scale.
//! This table is a default to be corrected by measured film-loop scores; keep
//! it short and only rate where there is a reason to.

use super::routing::ProductionTask;
use super::spec::ModelSpec;

pub const MIN_TIER: u8 = 1;
pub const MAX_TIER: u8 = 5;
/// Tier of a model the table does not mention.
pub const UNRATED: u8 = 3;

/// The kind of work a tier is judged for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Text,
    Image,
    Video,
    Speech,
    Music,
    Sfx,
    Transcribe,
}

const fn work_of(task: ProductionTask) -> Work {
    match task {
        ProductionTask::Screenplay
        | ProductionTask::DirectorNotes
        | ProductionTask::ContinuityReview
        | ProductionTask::Decide
        | ProductionTask::Breakdown => Work::Text,
        ProductionTask::DesignReference | ProductionTask::StoryboardStill => Work::Image,
        ProductionTask::ShotTake => Work::Video,
        ProductionTask::Dialogue => Work::Speech,
        ProductionTask::Score => Work::Music,
        ProductionTask::Sound => Work::Sfx,
        ProductionTask::Transcribe => Work::Transcribe,
    }
}

/// `(every fragment must appear in the model id, tier)`. First match wins, so
/// narrower rows (fast, lite, turbo variants) come before their families.
type Row = (&'static [&'static str], u8);

const SPEECH: &[Row] = &[
    (&["elevenlabs"], 5),
    (&["gemini", "tts", "lite"], 3),
    (&["gemini", "tts"], 4),
    (&["gpt-4o-mini-tts"], 4),
    (&["kokoro"], 3),
    (&["tts-1"], 2),
    (&["qwen3"], 2),
    (&["phonon"], 2),
];

const VIDEO: &[Row] = &[
    (&["seedance-2", "fast"], 4),
    (&["seedance-2"], 5),
    (&["kling-v4"], 5),
    (&["kling-v3"], 4),
    (&["veo3", "fast"], 4),
    (&["gemini-omni"], 4),
    (&["wan-3"], 4),
    (&["flux-3"], 3),
    (&["ltx"], 3),
];

const IMAGE: &[Row] = &[
    (&["flash-lite"], 2),
    (&["turbo"], 2),
    (&["nano-banana-pro"], 5),
    (&["nano-banana-3"], 5),
    (&["gpt-image-2.6-sunburst"], 5),
    (&["nano-banana"], 4),
    (&["gpt-image"], 4),
    (&["flux-2-pro"], 4),
    (&["seedream"], 4),
];

const TEXT: &[Row] = &[
    (&["flash-lite"], 2),
    (&["haiku"], 3),
    (&["luna"], 3),
    (&["hydrogen"], 3),
    (&["gemma"], 2),
    (&["opus"], 5),
    (&["fable"], 5),
    (&["astra"], 5),
    (&["carbon"], 5),
    (&["sonnet"], 4),
    (&["sol"], 4),
    (&["neon"], 4),
    (&["grok-4"], 4),
];

const MUSIC: &[Row] = &[
    (&["lyria", "clip"], 3),
    (&["lyria"], 5),
    (&["elevenlabs"], 4),
    (&["minimax"], 3),
];

const SFX: &[Row] = &[(&["elevenlabs"], 5), (&["mmaudio"], 3)];

/// A transcript is only as useful as its word timings: with them each line
/// is checked inside its own shot, without them against the whole film.
/// ("transcribe" is listed before "scribe", which it contains.)
const TRANSCRIBE: &[Row] = &[(&["transcribe"], 4), (&["whisper"], 5), (&["scribe"], 5)];

/// Quality tier of `spec` for `task`, from 1 to 5.
pub fn tier(spec: &ModelSpec, task: ProductionTask) -> u8 {
    if spec.provider_id == "demo" {
        return MIN_TIER;
    }
    let table = match work_of(task) {
        Work::Text => TEXT,
        Work::Image => IMAGE,
        Work::Video => VIDEO,
        Work::Speech => SPEECH,
        Work::Music => MUSIC,
        Work::Sfx => SFX,
        Work::Transcribe => TRANSCRIBE,
    };
    let id = spec.model_id.to_ascii_lowercase();
    table
        .iter()
        .find(|(fragments, _)| fragments.iter().all(|f| id.contains(f)))
        .map_or(UNRATED, |(_, t)| *t)
        .clamp(MIN_TIER, MAX_TIER)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(provider: &str, id: &str) -> ModelSpec {
        ModelSpec::new(provider, id, id)
    }

    #[test]
    fn narrower_rows_win_and_unlisted_models_sit_in_the_middle() {
        let t = |id: &str, task| tier(&spec("venice", id), task);
        assert_eq!(t("tts-elevenlabs-turbo-v2-5", ProductionTask::Dialogue), 5);
        assert_eq!(t("tts-qwen3-1-7b", ProductionTask::Dialogue), 2);
        assert_eq!(t("gemini-3.8-flash-tts", ProductionTask::Dialogue), 4);
        assert_eq!(t("gemini-3.8-flash-lite-tts", ProductionTask::Dialogue), 3);
        assert_eq!(
            t(
                "seedance-2-0-fast-text-to-video-basic",
                ProductionTask::ShotTake
            ),
            4
        );
        assert_eq!(
            t("seedance-2-0-text-to-video-basic", ProductionTask::ShotTake),
            5
        );
        assert_eq!(t("z-image-turbo", ProductionTask::StoryboardStill), 2);
        assert_eq!(t("brand-new-model", ProductionTask::Screenplay), UNRATED);
        // The same id is judged per kind of work.
        assert_eq!(t("elevenlabs-music-v2-5", ProductionTask::Score), 4);
    }

    #[test]
    fn the_offline_demo_is_always_the_lowest_tier() {
        assert_eq!(
            tier(&spec("demo", "demo-text-v1"), ProductionTask::Screenplay),
            MIN_TIER
        );
    }

    #[test]
    fn every_tier_in_the_table_is_on_the_scale() {
        for table in [SPEECH, VIDEO, IMAGE, TEXT, MUSIC, SFX] {
            for (fragments, t) in table {
                assert!(!fragments.is_empty());
                assert!((MIN_TIER..=MAX_TIER).contains(t), "{fragments:?}");
            }
        }
    }
}
