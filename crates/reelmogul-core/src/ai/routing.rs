// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Production tasks, their capability requirements, model qualification,
//! studio coverage and the "what to connect next" recommender.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::CoreError;
use crate::ai::quality;
use crate::ai::spec::{Capability, Lifecycle, ModelSpec};

/// Something the studio does that needs an AI model.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum ProductionTask {
    /// Writer's Room: screenplays, loglines, breakdown prose.
    Screenplay,
    /// Director Bar: typed edit proposals (structured JSON).
    DirectorNotes,
    /// Compare stills/takes against locked references.
    ContinuityReview,
    /// Library and Creative Direction: character sheets, locations, style frames.
    DesignReference,
    /// Storyboard: a shot still that keeps cast and location consistent.
    StoryboardStill,
    /// Director's Room: the moving take for a shot.
    ShotTake,
    /// Character dialogue lines (split-sync shots).
    Dialogue,
    /// Score bed under the cut.
    Score,
    /// Effects / ambience bed.
    Sound,
    /// A judgement call: one of a few listed choices, with a reason
    /// (is this the same person? which take is best?).
    Decide,
    /// The script supervisor's pass over a scene: who is on screen in each
    /// shot and how each line is delivered (structured JSON).
    Breakdown,
    /// The film's audio into words with their times, so each spoken line
    /// can be checked against the script.
    Transcribe,
}

impl ProductionTask {
    pub const ALL: [Self; 12] = [
        Self::Screenplay,
        Self::DirectorNotes,
        Self::ContinuityReview,
        Self::DesignReference,
        Self::StoryboardStill,
        Self::ShotTake,
        Self::Dialogue,
        Self::Score,
        Self::Sound,
        Self::Decide,
        Self::Breakdown,
        Self::Transcribe,
    ];

    /// Tasks that must be proven working before first-run setup can finish.
    pub const ONBOARDING_GATE: [Self; 2] = [Self::Screenplay, Self::StoryboardStill];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Screenplay => "screenplay",
            Self::DirectorNotes => "director_notes",
            Self::ContinuityReview => "continuity_review",
            Self::DesignReference => "design_reference",
            Self::StoryboardStill => "storyboard_still",
            Self::ShotTake => "shot_take",
            Self::Dialogue => "dialogue",
            Self::Score => "score",
            Self::Sound => "sound",
            Self::Decide => "decide",
            Self::Breakdown => "breakdown",
            Self::Transcribe => "transcribe",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        Self::ALL
            .into_iter()
            .find(|t| t.as_str() == raw.trim())
            .ok_or_else(|| CoreError::InvalidInput(format!("unknown production task: {raw}")))
    }

    /// The studio need a task belongs to, in user words (setup board rows).
    pub const fn need(self) -> StudioNeed {
        match self {
            Self::Screenplay | Self::DirectorNotes | Self::Breakdown => StudioNeed::Writing,
            Self::ContinuityReview | Self::Decide | Self::Transcribe => StudioNeed::Judging,
            Self::DesignReference | Self::StoryboardStill => StudioNeed::Images,
            Self::ShotTake => StudioNeed::Video,
            Self::Dialogue => StudioNeed::Voices,
            Self::Score => StudioNeed::Music,
            Self::Sound => StudioNeed::Sound,
        }
    }

    /// Whether this task's output defines the film's look or sound, so
    /// switching provider part-way through would break continuity (stills,
    /// takes, reference designs, cast voices). Other tasks are
    /// interchangeable: any qualifying model gives an equivalent result, so
    /// the engine may fall back to another connected service on its own.
    pub const fn look_defining(self) -> bool {
        matches!(
            self,
            Self::DesignReference | Self::StoryboardStill | Self::ShotTake | Self::Dialogue
        )
    }

    /// Whether the cheapest good-enough model should do this task rather
    /// than the best one. True for high-volume judgement calls.
    pub const fn prefers_cheap(self) -> bool {
        matches!(self, Self::Decide)
    }

    /// Capabilities a model must have: every group must be satisfied by at
    /// least one capability in it (all-of any-of).
    pub fn required(self) -> &'static [&'static [Capability]] {
        use Capability as C;
        match self {
            Self::Screenplay => &[&[C::TextWrite]],
            Self::DirectorNotes | Self::Breakdown => &[&[C::TextStructured]],
            Self::ContinuityReview | Self::Decide => &[&[C::VisionImage], &[C::TextStructured]],
            Self::DesignReference => &[&[C::ImageGenerate]],
            Self::StoryboardStill => &[&[C::ImageGenerate, C::ImageReference]],
            Self::ShotTake => &[&[C::VideoText, C::VideoImage]],
            Self::Dialogue => &[&[C::Speech]],
            Self::Score => &[&[C::Music]],
            Self::Sound => &[&[C::Sfx]],
            Self::Transcribe => &[&[C::Transcribe]],
        }
    }

    /// Capabilities that make a model better at the task.
    pub fn preferred(self) -> &'static [Capability] {
        use Capability as C;
        match self {
            Self::Screenplay => &[C::TextStructured],
            Self::DirectorNotes
            | Self::ContinuityReview
            | Self::Score
            | Self::Sound
            | Self::Decide
            | Self::Breakdown
            | Self::Transcribe => &[],
            Self::DesignReference => &[C::ImageReference],
            Self::StoryboardStill => &[C::ImageReference],
            Self::ShotTake => &[
                C::VideoImage,
                C::VideoReference,
                C::VideoNativeAudio,
                C::VideoLipSync,
            ],
            Self::Dialogue => &[C::SpeechStyle, C::SpeechMultiSpeaker],
        }
    }
}

/// User-facing grouping of tasks (rows on the setup board).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum StudioNeed {
    Writing,
    Images,
    Video,
    Voices,
    Music,
    Sound,
    /// Checking the work: continuity review and judgement calls.
    Judging,
}

impl StudioNeed {
    pub const ALL: [Self; 7] = [
        Self::Writing,
        Self::Images,
        Self::Video,
        Self::Voices,
        Self::Music,
        Self::Sound,
        Self::Judging,
    ];

    /// Needs that block first-run setup.
    pub const fn required_for_setup(self) -> bool {
        matches!(self, Self::Writing | Self::Images)
    }

    /// The task whose coverage defines this need on the board.
    pub const fn primary_task(self) -> ProductionTask {
        match self {
            Self::Writing => ProductionTask::Screenplay,
            Self::Images => ProductionTask::StoryboardStill,
            Self::Video => ProductionTask::ShotTake,
            Self::Voices => ProductionTask::Dialogue,
            Self::Music => ProductionTask::Score,
            Self::Sound => ProductionTask::Sound,
            Self::Judging => ProductionTask::Decide,
        }
    }
}

/// How well a model suits a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct TaskFit {
    pub qualifies: bool,
    /// Required groups not satisfied (each rendered as one capability, the
    /// first in its group).
    pub missing_required: Vec<Capability>,
    pub missing_preferred: Vec<Capability>,
    /// Lifecycle or other warnings in plain words.
    pub warnings: Vec<String>,
    /// The studio's quality tier for this model on this task, 1 to 5
    /// (see [`quality::tier`]).
    pub quality: u8,
    /// Higher is better; used to rank qualifying models. Quality outranks
    /// preferred capabilities: one tier is worth two of them.
    pub score: u32,
}

/// Score points per quality tier (a preferred capability is worth 10).
const QUALITY_WEIGHT: u32 = 20;

/// Evaluates `spec` against `task`.
pub fn evaluate_fit(spec: &ModelSpec, task: ProductionTask) -> TaskFit {
    let mut missing_required = Vec::new();
    for group in task.required() {
        if !group.iter().any(|c| spec.has(*c)) {
            missing_required.push(group[0]);
        }
    }
    let missing_preferred: Vec<Capability> = task
        .preferred()
        .iter()
        .copied()
        .filter(|c| !spec.has(*c))
        .collect();

    let mut warnings = Vec::new();
    let callable = spec.lifecycle.is_callable();
    match &spec.lifecycle {
        Lifecycle::Retired => warnings.push(format!("{} has been retired.", spec.display_name)),
        Lifecycle::Deprecated { retires_at } => warnings.push(match retires_at {
            Some(d) => format!("{} retires on {d}.", spec.display_name),
            None => format!("{} is deprecated.", spec.display_name),
        }),
        Lifecycle::Preview => warnings.push(format!("{} is a preview model.", spec.display_name)),
        Lifecycle::Active => {}
    }

    let qualifies = callable && missing_required.is_empty();
    let preferred_total = task.preferred().len() as u32;
    let preferred_hit = preferred_total - missing_preferred.len() as u32;
    let lifecycle_bonus = match spec.lifecycle {
        Lifecycle::Active => 3,
        Lifecycle::Preview => 2,
        Lifecycle::Deprecated { .. } => 1,
        Lifecycle::Retired => 0,
    };
    let quality = quality::tier(spec, task);
    let score = if qualifies {
        100 + u32::from(quality) * QUALITY_WEIGHT + preferred_hit * 10 + lifecycle_bonus
    } else {
        0
    };

    TaskFit {
        qualifies,
        missing_required,
        missing_preferred,
        warnings,
        quality,
        score,
    }
}

/// Best qualifying model for `task` among `models` (ties keep catalog order).
pub fn best_model_for(models: &[ModelSpec], task: ProductionTask) -> Option<&ModelSpec> {
    let mut best: Option<(&ModelSpec, u32)> = None;
    for m in models {
        let fit = evaluate_fit(m, task);
        if fit.qualifies && best.is_none_or(|(_, s)| fit.score > s) {
            best = Some((m, fit.score));
        }
    }
    best.map(|(m, _)| m)
}

/// Coverage of one need given the connected models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct NeedCoverage {
    pub need: StudioNeed,
    pub required_for_setup: bool,
    /// Providers (connected) with at least one model qualifying for the need's primary task.
    pub covered_by: Vec<String>,
}

/// Computes coverage of every need from the connected models.
pub fn coverage(connected_models: &[ModelSpec]) -> Vec<NeedCoverage> {
    StudioNeed::ALL
        .into_iter()
        .map(|need| {
            let mut providers: BTreeSet<String> = BTreeSet::new();
            for m in connected_models {
                if evaluate_fit(m, need.primary_task()).qualifies {
                    providers.insert(m.provider_id.clone());
                }
            }
            NeedCoverage {
                need,
                required_for_setup: need.required_for_setup(),
                covered_by: providers.into_iter().collect(),
            }
        })
        .collect()
}

/// A suggested provider to connect next and what it would add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ConnectSuggestion {
    pub provider_id: String,
    /// Uncovered needs this provider would cover.
    pub adds: Vec<StudioNeed>,
}

/// Greedy set cover over uncovered needs: setup-blocking needs first, then the
/// rest. `all_models` is the full catalog (works before any key exists);
/// `connected` the providers already working; `candidates` the providers the
/// user could still connect (e.g. excludes local providers not detected).
pub fn suggest_connections(
    all_models: &[ModelSpec],
    connected: &[String],
    candidates: &[String],
) -> Vec<ConnectSuggestion> {
    suggest_connections_for(all_models, connected, candidates, &StudioNeed::ALL)
}

/// [`suggest_connections`] for `needs` only: the fewest connections that put
/// someone on each of them, or as many as any candidate can cover.
pub fn suggest_connections_for(
    all_models: &[ModelSpec],
    connected: &[String],
    candidates: &[String],
    needs: &[StudioNeed],
) -> Vec<ConnectSuggestion> {
    let covers = |provider: &str, need: StudioNeed| {
        all_models
            .iter()
            .any(|m| m.provider_id == provider && evaluate_fit(m, need.primary_task()).qualifies)
    };
    let mut uncovered: Vec<StudioNeed> = needs
        .iter()
        .copied()
        .filter(|n| !connected.iter().any(|p| covers(p, *n)))
        .collect();
    let mut pool: Vec<String> = candidates
        .iter()
        .filter(|c| !connected.contains(c))
        .cloned()
        .collect();
    let mut out = Vec::new();

    while !uncovered.is_empty() && !pool.is_empty() {
        // Weight setup-blocking needs heavily so the gate closes first.
        let weight = |p: &str| -> u32 {
            uncovered
                .iter()
                .filter(|n| covers(p, **n))
                .map(|n| if n.required_for_setup() { 100 } else { 1 })
                .sum()
        };
        let Some((idx, w)) = pool
            .iter()
            .enumerate()
            .map(|(i, p)| (i, weight(p)))
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        else {
            break;
        };
        if w == 0 {
            break;
        }
        let provider = pool.remove(idx);
        let adds: Vec<StudioNeed> = uncovered
            .iter()
            .copied()
            .filter(|n| covers(&provider, *n))
            .collect();
        uncovered.retain(|n| !adds.contains(n));
        out.push(ConnectSuggestion {
            provider_id: provider,
            adds,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::spec::{Lifecycle, ModelSpec};

    #[test]
    fn quality_outranks_preferred_capabilities() {
        use Capability as C;
        // The weak voice model has one more preferred flag than the strong
        // one; counting flags alone used to pick it.
        let weak = spec("venice", "tts-qwen3-1-7b", &[C::Speech, C::SpeechStyle]);
        let strong = spec("venice", "tts-elevenlabs-turbo-v2-5", &[C::Speech]);
        let weak_fit = evaluate_fit(&weak, ProductionTask::Dialogue);
        let strong_fit = evaluate_fit(&strong, ProductionTask::Dialogue);
        assert!(weak_fit.missing_preferred.len() < strong_fit.missing_preferred.len());
        assert!(strong_fit.quality > weak_fit.quality);
        assert!(strong_fit.score > weak_fit.score);
        let models = [weak, strong];
        assert_eq!(
            best_model_for(&models, ProductionTask::Dialogue)
                .unwrap()
                .model_id,
            "tts-elevenlabs-turbo-v2-5"
        );

        // On the shipped Venice catalog, dialogue goes to ElevenLabs.
        let venice = crate::ai::catalog_for("venice");
        let pick = best_model_for(&venice, ProductionTask::Dialogue).expect("venice speaks");
        assert!(pick.model_id.contains("elevenlabs"), "{}", pick.model_id);
    }

    fn spec(provider: &str, id: &str, caps: &[Capability]) -> ModelSpec {
        ModelSpec {
            capabilities: caps.to_vec(),
            ..ModelSpec::new(provider, id, id)
        }
    }

    fn world() -> Vec<ModelSpec> {
        use Capability as C;
        vec![
            spec(
                "anthropic",
                "claude",
                &[C::TextWrite, C::TextStructured, C::VisionImage],
            ),
            spec(
                "openai",
                "gpt",
                &[C::TextWrite, C::TextStructured, C::VisionImage],
            ),
            spec(
                "openai",
                "gpt-image",
                &[C::ImageGenerate, C::ImageReference],
            ),
            spec(
                "google",
                "gemini",
                &[C::TextWrite, C::TextStructured, C::VisionImage],
            ),
            spec("google", "nano", &[C::ImageGenerate, C::ImageReference]),
            spec(
                "google",
                "omni",
                &[
                    C::VideoText,
                    C::VideoImage,
                    C::VideoNativeAudio,
                    C::VideoLipSync,
                ],
            ),
            spec(
                "google",
                "tts",
                &[C::Speech, C::SpeechStyle, C::SpeechMultiSpeaker],
            ),
            spec("google", "lyria", &[C::Music]),
            spec("venice", "chat", &[C::TextWrite, C::TextStructured]),
            spec("venice", "img", &[C::ImageGenerate]),
            spec("venice", "seedance", &[C::VideoImage]),
            spec("venice", "kokoro", &[C::Speech]),
            spec("venice", "music", &[C::Music]),
            spec("venice", "sfx", &[C::Sfx]),
            spec("ollama", "llama", &[C::TextWrite]),
        ]
    }

    #[test]
    fn fit_requires_all_groups_and_ranks_preferred() {
        let w = world();
        let omni = w.iter().find(|m| m.model_id == "omni").unwrap();
        let seed = w.iter().find(|m| m.model_id == "seedance").unwrap();
        let claude = w.iter().find(|m| m.model_id == "claude").unwrap();

        let f_omni = evaluate_fit(omni, ProductionTask::ShotTake);
        let f_seed = evaluate_fit(seed, ProductionTask::ShotTake);
        assert!(f_omni.qualifies && f_seed.qualifies);
        assert!(f_omni.score > f_seed.score);
        assert!(
            f_seed
                .missing_preferred
                .contains(&Capability::VideoNativeAudio)
        );

        let f = evaluate_fit(claude, ProductionTask::ShotTake);
        assert!(!f.qualifies);
        assert_eq!(f.missing_required, vec![Capability::VideoText]);

        // Continuity review needs vision AND structured output.
        assert!(evaluate_fit(claude, ProductionTask::ContinuityReview).qualifies);
        let ollama = w.iter().find(|m| m.model_id == "llama").unwrap();
        assert!(!evaluate_fit(ollama, ProductionTask::ContinuityReview).qualifies);
    }

    #[test]
    fn retired_models_never_qualify_and_deprecated_warn() {
        let mut m = spec("openai", "tts", &[Capability::Speech]);
        m.lifecycle = Lifecycle::Retired;
        assert!(!evaluate_fit(&m, ProductionTask::Dialogue).qualifies);
        m.lifecycle = Lifecycle::Deprecated {
            retires_at: Some("2027-01-06".into()),
        };
        let fit = evaluate_fit(&m, ProductionTask::Dialogue);
        assert!(fit.qualifies);
        assert!(fit.warnings[0].contains("2027-01-06"));
    }

    #[test]
    fn coverage_reports_which_providers_cover_each_need() {
        let w = world();
        let connected: Vec<ModelSpec> = w
            .iter()
            .filter(|m| m.provider_id == "anthropic" || m.provider_id == "venice")
            .cloned()
            .collect();
        let cov = coverage(&connected);
        let get = |n| cov.iter().find(|c| c.need == n).unwrap();
        assert_eq!(
            get(StudioNeed::Writing).covered_by,
            vec!["anthropic", "venice"]
        );
        assert_eq!(get(StudioNeed::Images).covered_by, vec!["venice"]);
        assert_eq!(get(StudioNeed::Sound).covered_by, vec!["venice"]);
        assert!(get(StudioNeed::Images).required_for_setup);
        assert!(!get(StudioNeed::Video).required_for_setup);
    }

    #[test]
    fn suggests_fewest_providers_closing_the_setup_gate_first() {
        let w = world();
        let all: Vec<String> = ["anthropic", "openai", "google", "venice", "ollama"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        // Only Ollama connected: Writing covered; Images (gate) uncovered.
        let s = suggest_connections(&w, &["ollama".into()], &all);
        assert!(s[0].adds.contains(&StudioNeed::Images));
        // Everything is covered by the end.
        let covered: BTreeSet<StudioNeed> = s.iter().flat_map(|x| x.adds.clone()).collect();
        assert!(covered.contains(&StudioNeed::Sound));
        assert!(covered.contains(&StudioNeed::Video));

        // Anthropic alone adds nothing new once Ollama covers writing.
        assert!(s.iter().all(|x| x.provider_id != "anthropic"));

        // Nothing to suggest when nothing is uncovered or no candidates.
        assert!(suggest_connections(&w, &all, &all).is_empty());
        assert!(suggest_connections(&w, &[], &[]).is_empty());
    }

    #[test]
    fn task_ids_round_trip_and_map_to_needs() {
        for t in ProductionTask::ALL {
            assert_eq!(ProductionTask::parse(t.as_str()).unwrap(), t);
        }
        assert!(ProductionTask::parse("nope").is_err());
        for n in StudioNeed::ALL {
            assert_eq!(n.primary_task().need(), n);
        }
        for t in ProductionTask::ONBOARDING_GATE {
            assert!(t.need().required_for_setup());
        }
    }
}
