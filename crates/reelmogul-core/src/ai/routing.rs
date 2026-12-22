// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Production tasks, their capability requirements, model qualification,
//! studio coverage and the "what to connect next" recommender.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::CoreError;
use crate::ai::spec::{Capability, EstimateUnits, Lifecycle, ModelSpec, VendorMark, published_usd};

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

    /// One typical job of this task, for comparing what models charge.
    /// The sizes only have to be the same for every model: they put prices
    /// stated per token, per character, per second and per item on one scale.
    pub const fn typical_units(self) -> EstimateUnits {
        match self {
            Self::Screenplay
            | Self::DirectorNotes
            | Self::ContinuityReview
            | Self::Decide
            | Self::Breakdown => EstimateUnits {
                input_tokens: 4_000,
                output_tokens: 1_000,
                items: 1,
                seconds: 0.0,
                chars: 0,
            },
            Self::DesignReference | Self::StoryboardStill => EstimateUnits {
                input_tokens: 500,
                output_tokens: 1_300,
                items: 1,
                seconds: 0.0,
                chars: 0,
            },
            Self::ShotTake | Self::Sound => EstimateUnits {
                input_tokens: 0,
                output_tokens: 0,
                items: 1,
                seconds: 5.0,
                chars: 200,
            },
            // A line of dialogue: about a hundred characters, six seconds.
            Self::Dialogue => EstimateUnits {
                input_tokens: 30,
                output_tokens: 150,
                items: 1,
                seconds: 6.0,
                chars: 100,
            },
            Self::Score => EstimateUnits {
                input_tokens: 0,
                output_tokens: 0,
                items: 1,
                seconds: 30.0,
                chars: 200,
            },
            // A minute of sound to listen to.
            Self::Transcribe => EstimateUnits {
                input_tokens: 1_500,
                output_tokens: 200,
                items: 1,
                seconds: 60.0,
                chars: 0,
            },
        }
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
            | Self::Breakdown => &[],
            // The review places each line by when its words were heard.
            Self::Transcribe => &[C::TranscribeWordTimes],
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
    /// The vendor's own model list marks this model as its default for the
    /// task's kind of work.
    pub vendor_default: bool,
    /// What one typical job costs at the published price, in USD. `None`
    /// when the price is quoted per run or not published.
    pub typical_usd: Option<f64>,
    /// How much of what the task prefers the model declares; higher is
    /// better. Counts capabilities only, never a model or vendor name.
    pub score: u32,
}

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
    let score = if qualifies {
        100 + preferred_hit * 10
    } else {
        0
    };
    let needs_eyes = task
        .required()
        .iter()
        .any(|g| g.contains(&Capability::VisionImage));
    let vendor_default = spec.vendor_marks.contains(&VendorMark::Default)
        || (needs_eyes && spec.vendor_marks.contains(&VendorMark::DefaultVision));

    TaskFit {
        qualifies,
        missing_required,
        missing_preferred,
        warnings,
        vendor_default,
        typical_usd: published_usd(spec, task.typical_units()),
        score,
    }
}

/// The models among `models` that qualify for `task`, the studio's default
/// first.
///
/// No model and no vendor is ranked by name: the studio has no opinion of
/// its own about which is better, and the filmmaker's pick on the call sheet
/// always wins over this order. Of two qualifying models the default is, in
/// turn:
///
/// 1. a real service, before the offline demo's placeholders;
/// 2. the one that declares more of what the task prefers;
/// 3. one its vendor is not retiring;
/// 4. one its vendor's own model list marks as its default for this kind
///    of work;
/// 5. the cheaper for a typical job (a price that is quoted per run or not
///    published cannot be compared, and sorts last);
/// 6. one out of preview;
/// 7. the one listed first.
pub fn ranked_for(models: &[ModelSpec], task: ProductionTask) -> Vec<(ModelSpec, TaskFit)> {
    let mut opts: Vec<(usize, &ModelSpec, TaskFit)> = models
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let fit = evaluate_fit(m, task);
            fit.qualifies.then_some((i, m, fit))
        })
        .collect();
    opts.sort_by(|(ai, a, af), (bi, b, bf)| {
        let retiring = |m: &ModelSpec| matches!(m.lifecycle, Lifecycle::Deprecated { .. });
        let preview = |m: &ModelSpec| matches!(m.lifecycle, Lifecycle::Preview);
        let price = |f: &TaskFit| f.typical_usd.unwrap_or(f64::INFINITY);
        (a.provider_id == "demo")
            .cmp(&(b.provider_id == "demo"))
            .then(bf.score.cmp(&af.score))
            .then(retiring(a).cmp(&retiring(b)))
            .then(bf.vendor_default.cmp(&af.vendor_default))
            .then(price(af).total_cmp(&price(bf)))
            .then(preview(a).cmp(&preview(b)))
            .then(ai.cmp(bi))
    });
    opts.into_iter().map(|(_, m, f)| (m.clone(), f)).collect()
}

/// The studio's default model for `task` among `models`: the first of
/// [`ranked_for`].
pub fn best_model_for(models: &[ModelSpec], task: ProductionTask) -> Option<&ModelSpec> {
    let best = ranked_for(models, task).into_iter().next()?.0;
    models
        .iter()
        .find(|m| m.provider_id == best.provider_id && m.model_id == best.model_id)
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

    fn priced(mut m: ModelSpec, usd: f64) -> ModelSpec {
        m.pricing = crate::ai::spec::Pricing::PerMillionChars { usd };
        m
    }

    fn order(models: &[ModelSpec], task: ProductionTask) -> Vec<String> {
        ranked_for(models, task)
            .into_iter()
            .map(|(m, _)| m.model_id)
            .collect()
    }

    #[test]
    fn no_model_or_vendor_is_ranked_by_name() {
        use Capability as C;
        // Two voice models that declare the same thing and are marked by
        // nobody: the cheaper is the default, whatever either is called and
        // whoever sells it, in whichever order they were listed.
        let a = priced(
            spec("venice", "tts-elevenlabs-turbo-v2-5", &[C::Speech]),
            62.5,
        );
        let b = priced(spec("anthropic", "tts-qwen3-1-7b", &[C::Speech]), 3.5);
        let t = ProductionTask::Dialogue;
        assert_eq!(order(&[a.clone(), b.clone()], t)[0], "tts-qwen3-1-7b");
        assert_eq!(order(&[b.clone(), a.clone()], t)[0], "tts-qwen3-1-7b");
        // Swap the prices and the default swaps with them.
        let (a, b) = (priced(a, 3.5), priced(b, 62.5));
        assert_eq!(order(&[b, a], t)[0], "tts-elevenlabs-turbo-v2-5");
    }

    #[test]
    fn the_default_goes_by_capabilities_then_the_vendors_mark_then_price() {
        use Capability as C;
        let t = ProductionTask::Dialogue;
        let cheap = priced(spec("v", "cheap", &[C::Speech]), 1.0);
        let dear = priced(spec("v", "dear", &[C::Speech]), 90.0);
        let unpriced = spec("v", "unpriced", &[C::Speech]);
        // Cheaper first; a price nobody published cannot be called cheap.
        assert_eq!(
            order(&[unpriced.clone(), dear.clone(), cheap.clone()], t),
            ["cheap", "dear", "unpriced"]
        );
        // The vendor's own default mark outranks price.
        let mut marked = dear.clone();
        marked.model_id = "marked".into();
        marked.vendor_marks = vec![VendorMark::Default];
        assert_eq!(order(&[cheap.clone(), marked.clone()], t)[0], "marked");
        // Declaring more of what the task prefers outranks the mark.
        let directed = priced(spec("v", "directed", &[C::Speech, C::SpeechStyle]), 200.0);
        assert_eq!(
            order(&[cheap.clone(), marked.clone(), directed.clone()], t)[0],
            "directed"
        );
        // A model its vendor is retiring is the default only when nothing
        // else can do as much.
        let mut retiring = cheap.clone();
        retiring.model_id = "retiring".into();
        retiring.lifecycle = Lifecycle::Deprecated { retires_at: None };
        assert_eq!(order(&[retiring, dear.clone()], t), ["dear", "retiring"]);
        // The offline demo's placeholders lose to any real service.
        let demo = spec("demo", "demo-voice", &[C::Speech, C::SpeechStyle]);
        assert_eq!(order(&[demo, dear], t), ["dear", "demo-voice"]);
        // A mark for looking at pictures counts only where the task looks.
        let mut eyes = spec(
            "v",
            "eyes",
            &[C::TextWrite, C::TextStructured, C::VisionImage],
        );
        eyes.vendor_marks = vec![VendorMark::DefaultVision];
        assert!(evaluate_fit(&eyes, ProductionTask::Decide).vendor_default);
        assert!(!evaluate_fit(&eyes, ProductionTask::Screenplay).vendor_default);
    }

    #[test]
    fn prices_in_different_units_are_compared_on_one_typical_job() {
        use crate::ai::spec::Pricing;
        use Capability as C;
        // A six-second, hundred-character line: $30 per million characters
        // is 0.3 cents; a cent a second is 6 cents.
        let mut by_char = spec("v", "by-char", &[C::Speech]);
        by_char.pricing = Pricing::PerMillionChars { usd: 30.0 };
        let mut by_second = spec("v", "by-second", &[C::Speech]);
        by_second.pricing = Pricing::PerSecond { usd: 0.01 };
        let mut free = spec("ollama", "local", &[C::Speech]);
        free.pricing = Pricing::Free;
        assert_eq!(
            order(&[by_second, by_char, free], ProductionTask::Dialogue),
            ["local", "by-char", "by-second"]
        );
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
