// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Capability vocabulary and per-model specifications.
//!
//! Providers sell services in categories (text, image, video, audio). A
//! [`ModelSpec`] states exactly which [`Capability`]s one model has, with its
//! constraints, price and lifecycle, so routing can match production tasks to
//! models that can really do them. See `docs/ai-services.md`.

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::CoreError;

/// Supported provider identifiers.
///
/// `reelmogul_cloud` is reserved for the future managed service (one account,
/// every category); it is not in this list until that service exists.
pub const PROVIDER_IDS: [&str; 7] = [
    "demo",
    "ollama",
    "openai_compat",
    "anthropic",
    "openai",
    "google",
    "venice",
];

/// Validates and canonicalizes a provider id. Accepts the legacy `gemini` id.
pub fn canonical_provider_id(raw: &str) -> Result<&'static str, CoreError> {
    let trimmed = raw.trim();
    if trimmed == "gemini" {
        return Ok("google");
    }
    PROVIDER_IDS
        .iter()
        .copied()
        .find(|id| *id == trimmed)
        .ok_or_else(|| CoreError::InvalidInput(format!("unknown provider id: {trimmed}")))
}

/// Broad service category a provider sells.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum ServiceCategory {
    Text,
    Image,
    Video,
    Audio,
}

/// One atomic thing a model can do.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Long-form prose / screenplay writing.
    TextWrite,
    /// Output constrained to a JSON schema.
    TextStructured,
    /// Understands still images given as input.
    VisionImage,
    /// Understands video given as input.
    VisionVideo,
    /// Text → image.
    ImageGenerate,
    /// Image generation conditioned on one or more reference images.
    ImageReference,
    /// Text → video.
    VideoText,
    /// Image → video with the image as the opening frame.
    VideoImage,
    /// Video constrained by both a first and a last frame.
    VideoFirstLast,
    /// Video conditioned on subject reference images (characters, objects).
    VideoReference,
    /// Continue an existing clip.
    VideoExtend,
    /// Generates an audio track together with the picture (see [`NativeAudio`]).
    VideoNativeAudio,
    /// Generated speech in the audio track is lip-synced to on-screen faces.
    VideoLipSync,
    /// Text → speech.
    Speech,
    /// Several named speakers with distinct voices in one request.
    SpeechMultiSpeaker,
    /// Delivery / style direction ("tense whisper").
    SpeechStyle,
    /// Music generation.
    Music,
    /// Sound-effect generation.
    Sfx,
    /// Speech → text.
    Transcribe,
    /// The transcript says when each word was spoken.
    TranscribeWordTimes,
}

impl Capability {
    /// Category this capability belongs to.
    pub const fn category(self) -> ServiceCategory {
        match self {
            Self::TextWrite | Self::TextStructured | Self::VisionImage | Self::VisionVideo => {
                ServiceCategory::Text
            }
            Self::ImageGenerate | Self::ImageReference => ServiceCategory::Image,
            Self::VideoText
            | Self::VideoImage
            | Self::VideoFirstLast
            | Self::VideoReference
            | Self::VideoExtend
            | Self::VideoNativeAudio
            | Self::VideoLipSync => ServiceCategory::Video,
            Self::Speech
            | Self::SpeechMultiSpeaker
            | Self::SpeechStyle
            | Self::Music
            | Self::Sfx
            | Self::Transcribe
            | Self::TranscribeWordTimes => ServiceCategory::Audio,
        }
    }
}

/// Whether a video model produces sound with the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum NativeAudio {
    /// Picture only.
    #[default]
    None,
    /// Audio can be requested or omitted per call.
    Optional,
    /// Audio is always generated (strip or mute it if unwanted).
    Always,
}

/// Selectable voice offered by a speech model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VoiceOption {
    pub id: String,
    pub label: String,
    /// Short character note ("bright", "gravelly", "warm baritone").
    pub description: String,
}

/// Hard limits of a model, used to shape requests and filter routes.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, Type)]
pub struct ModelConstraints {
    /// Allowed clip durations in seconds; empty = any within min/max.
    pub durations_s: Vec<f32>,
    pub min_duration_s: Option<f32>,
    pub max_duration_s: Option<f32>,
    /// e.g. `"16:9"`, `"9:16"`, `"1:1"`. Empty = unconstrained / unknown.
    pub aspect_ratios: Vec<String>,
    /// e.g. `"720p"`, `"1080p"`, `"2K"`.
    pub resolutions: Vec<String>,
    /// Max reference images accepted in one request (0 = none).
    pub max_reference_images: u32,
    /// Max input characters (speech) or prompt length, when documented.
    pub max_input_chars: Option<u32>,
    pub voices: Vec<VoiceOption>,
}

/// How a model is billed. Amounts are USD.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "unit", rename_all = "snake_case")]
pub enum Pricing {
    /// No charge (demo, local models).
    Free,
    PerMillionTokens {
        input_usd: f64,
        output_usd: f64,
    },
    PerImage {
        usd: f64,
    },
    /// Per second of generated video or audio.
    PerSecond {
        usd: f64,
    },
    PerMillionChars {
        usd: f64,
    },
    /// Flat price per generated item (song, clip).
    PerItem {
        usd: f64,
    },
    /// The provider quotes an exact price before submission.
    Quote,
    /// Not documented; budget guard uses a conservative fallback.
    Unknown,
}

/// Availability of a model at the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Lifecycle {
    Active,
    Preview,
    /// Still callable; `retires_at` is an ISO date when announced.
    Deprecated {
        retires_at: Option<String>,
    },
    /// No longer callable.
    Retired,
}

impl Lifecycle {
    pub const fn is_callable(&self) -> bool {
        !matches!(self, Self::Retired)
    }
}

/// What a vendor's own model list says about one of its models. The studio
/// has no opinion of its own about which model is better: these marks, the
/// capabilities a model declares and its price are all routing goes by.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum VendorMark {
    /// The vendor's default model for this kind of work.
    Default,
    /// The vendor's default for looking at pictures.
    DefaultVision,
    /// The vendor's default for reasoning.
    DefaultReasoning,
    /// The vendor calls it its most capable.
    MostCapable,
    /// The vendor calls it its fastest.
    Fastest,
}

/// Alternate upstream model id used for a specific input shape, e.g. Venice
/// ships separate text-to-video and image-to-video ids for one model family.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ModelVariant {
    pub capability: Capability,
    pub model_id: String,
}

/// Everything the studio knows about one model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ModelSpec {
    pub provider_id: String,
    /// Stable id the studio routes to (for families, the family id).
    pub model_id: String,
    pub display_name: String,
    pub capabilities: Vec<Capability>,
    pub native_audio: NativeAudio,
    pub constraints: ModelConstraints,
    pub pricing: Pricing,
    pub lifecycle: Lifecycle,
    /// Upstream ids keyed by the input-shape capability they serve.
    pub variants: Vec<ModelVariant>,
    /// One-line description in the studio's words.
    pub note: String,
    /// `"catalog"` (researched baseline) or `"discovered"` (live listing).
    pub source: String,
    /// What the vendor's own model list says about this model.
    #[serde(default)]
    pub vendor_marks: Vec<VendorMark>,
}

impl ModelSpec {
    /// Minimal constructor; callers fill the rest with struct update syntax.
    pub fn new(provider_id: &str, model_id: &str, display_name: &str) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            display_name: display_name.to_string(),
            capabilities: Vec::new(),
            native_audio: NativeAudio::None,
            constraints: ModelConstraints::default(),
            pricing: Pricing::Unknown,
            lifecycle: Lifecycle::Active,
            variants: Vec::new(),
            note: String::new(),
            source: "catalog".to_string(),
            vendor_marks: Vec::new(),
        }
    }

    pub fn has(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Whether this model lists `voice_id` among its voices.
    pub fn offers_voice(&self, voice_id: &str) -> bool {
        self.constraints
            .voices
            .iter()
            .any(|v| v.id.eq_ignore_ascii_case(voice_id.trim()))
    }

    /// The voice id to speak with. `requested` when this model offers it (a
    /// model that lists no voices takes any id); the model's first voice
    /// when nothing is requested. A requested voice the model does not offer
    /// is an error: a line is never spoken in someone else's voice.
    pub fn voice_for(&self, requested: Option<&str>) -> Result<Option<String>, CoreError> {
        let voices = &self.constraints.voices;
        let Some(id) = requested.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(voices.first().map(|v| v.id.clone()));
        };
        if voices.is_empty() {
            return Ok(Some(id.to_string()));
        }
        voices
            .iter()
            .find(|v| v.id.eq_ignore_ascii_case(id))
            .map(|v| Some(v.id.clone()))
            .ok_or_else(|| {
                CoreError::InvalidInput(format!(
                    "{} has no voice called \"{id}\". Cast a voice this model offers.",
                    self.display_name
                ))
            })
    }

    pub fn categories(&self) -> Vec<ServiceCategory> {
        let mut cats: Vec<ServiceCategory> =
            self.capabilities.iter().map(|c| c.category()).collect();
        cats.sort();
        cats.dedup();
        cats
    }

    /// Upstream model id to call for an input shape, falling back to `model_id`.
    pub fn upstream_id_for(&self, cap: Capability) -> &str {
        self.variants
            .iter()
            .find(|v| v.capability == cap)
            .map_or(self.model_id.as_str(), |v| v.model_id.as_str())
    }

    /// Clamps a requested duration into this model's allowed set/range.
    pub fn fit_duration(&self, requested_s: f32) -> f32 {
        let req = if requested_s.is_finite() && requested_s > 0.0 {
            requested_s
        } else {
            4.0
        };
        let c = &self.constraints;
        if !c.durations_s.is_empty() {
            // Smallest allowed duration that covers the request, else the longest.
            let mut allowed = c.durations_s.clone();
            allowed.sort_by(f32::total_cmp);
            return allowed
                .iter()
                .copied()
                .find(|d| *d >= req)
                .unwrap_or(*allowed.last().unwrap_or(&req));
        }
        let lo = c.min_duration_s.unwrap_or(0.5);
        let hi = c.max_duration_s.unwrap_or(f32::MAX).max(lo);
        req.clamp(lo, hi)
    }

    /// Picks the requested aspect ratio if allowed, else the first allowed one.
    pub fn fit_aspect(&self, requested: &str) -> String {
        let c = &self.constraints;
        if c.aspect_ratios.is_empty() || c.aspect_ratios.iter().any(|a| a == requested) {
            requested.to_string()
        } else {
            c.aspect_ratios[0].clone()
        }
    }
}

/// Conservative pre-spend estimate in US cents for one generation.
///
/// `units` means: images for `PerImage`, seconds for `PerSecond`, characters
/// for `PerMillionChars`, estimated (input, output) tokens for tokens, 1 for
/// `PerItem`. `Quote` / `Unknown` fall back to category ceilings so the budget
/// guard never under-reserves.
pub fn estimate_cents(spec: &ModelSpec, units: EstimateUnits) -> u32 {
    let usd = published_usd(spec, units).unwrap_or_else(|| fallback_ceiling_usd(spec, &units));
    if usd <= 0.0 {
        return 0;
    }
    // Round up to whole cents (minus float noise, so 0.07 × 8 stays 56¢);
    // any paid call costs at least 1 cent.
    (((usd * 100.0) - 1e-6).ceil() as u32).max(1)
}

/// What `units` cost in USD at the model's published price, unrounded.
/// `None` when the price is quoted per run or not published.
pub fn published_usd(spec: &ModelSpec, units: EstimateUnits) -> Option<f64> {
    Some(match &spec.pricing {
        Pricing::Free => 0.0,
        Pricing::PerMillionTokens {
            input_usd,
            output_usd,
        } => {
            (f64::from(units.input_tokens) * input_usd
                + f64::from(units.output_tokens) * output_usd)
                / 1_000_000.0
        }
        Pricing::PerImage { usd } => usd * f64::from(units.items.max(1)),
        Pricing::PerSecond { usd } => usd * f64::from(units.seconds.max(0.0)),
        Pricing::PerMillionChars { usd } => usd * f64::from(units.chars) / 1_000_000.0,
        Pricing::PerItem { usd } => usd * f64::from(units.items.max(1)),
        Pricing::Quote | Pricing::Unknown => return None,
    })
}

/// Inputs to [`estimate_cents`].
#[derive(Debug, Clone, Copy, Default)]
pub struct EstimateUnits {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub items: u32,
    pub seconds: f32,
    pub chars: u32,
}

fn fallback_ceiling_usd(spec: &ModelSpec, units: &EstimateUnits) -> f64 {
    let has = |c| spec.has(c);
    if has(Capability::VideoText) || has(Capability::VideoImage) {
        0.75 * f64::from(units.seconds.max(1.0))
    } else if has(Capability::ImageGenerate) {
        0.25 * f64::from(units.items.max(1))
    } else if has(Capability::Music) {
        1.00
    } else if has(Capability::Sfx) || has(Capability::Speech) {
        0.25
    } else {
        0.10
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video_spec() -> ModelSpec {
        ModelSpec {
            capabilities: vec![Capability::VideoText, Capability::VideoImage],
            constraints: ModelConstraints {
                durations_s: vec![4.0, 6.0, 8.0],
                aspect_ratios: vec!["16:9".into(), "9:16".into()],
                ..ModelConstraints::default()
            },
            pricing: Pricing::PerSecond { usd: 0.07 },
            ..ModelSpec::new("google", "omni", "Omni")
        }
    }

    #[test]
    fn canonicalizes_provider_ids_and_legacy_gemini() {
        assert_eq!(canonical_provider_id("gemini").unwrap(), "google");
        assert_eq!(canonical_provider_id(" venice ").unwrap(), "venice");
        assert_eq!(canonical_provider_id("ollama").unwrap(), "ollama");
        assert!(canonical_provider_id("sora").is_err());
    }

    #[test]
    fn fits_durations_to_allowed_set_and_range() {
        let s = video_spec();
        assert_eq!(s.fit_duration(2.5), 4.0);
        assert_eq!(s.fit_duration(6.0), 6.0);
        assert_eq!(s.fit_duration(7.1), 8.0);
        assert_eq!(s.fit_duration(30.0), 8.0);
        assert_eq!(s.fit_duration(f32::NAN), 4.0);

        let mut r = video_spec();
        r.constraints.durations_s.clear();
        r.constraints.min_duration_s = Some(3.0);
        r.constraints.max_duration_s = Some(15.0);
        assert_eq!(r.fit_duration(1.0), 3.0);
        assert_eq!(r.fit_duration(20.0), 15.0);
    }

    #[test]
    fn fits_aspect_and_resolves_variants() {
        let mut s = video_spec();
        assert_eq!(s.fit_aspect("9:16"), "9:16");
        assert_eq!(s.fit_aspect("4:3"), "16:9");
        s.variants.push(ModelVariant {
            capability: Capability::VideoImage,
            model_id: "omni-i2v".into(),
        });
        assert_eq!(s.upstream_id_for(Capability::VideoImage), "omni-i2v");
        assert_eq!(s.upstream_id_for(Capability::VideoText), "omni");
        assert_eq!(s.categories(), vec![ServiceCategory::Video]);
    }

    #[test]
    fn estimates_round_up_and_fall_back_conservatively() {
        let s = video_spec();
        let eight_s = EstimateUnits {
            seconds: 8.0,
            ..EstimateUnits::default()
        };
        assert_eq!(estimate_cents(&s, eight_s), 56);

        let mut q = video_spec();
        q.pricing = Pricing::Quote;
        assert_eq!(estimate_cents(&q, eight_s), 600);

        let text = ModelSpec {
            capabilities: vec![Capability::TextWrite],
            pricing: Pricing::PerMillionTokens {
                input_usd: 2.0,
                output_usd: 10.0,
            },
            ..ModelSpec::new("anthropic", "m", "M")
        };
        let tiny = EstimateUnits {
            input_tokens: 10,
            output_tokens: 10,
            ..EstimateUnits::default()
        };
        assert_eq!(estimate_cents(&text, tiny), 1);

        let free = ModelSpec {
            pricing: Pricing::Free,
            ..text.clone()
        };
        assert_eq!(estimate_cents(&free, tiny), 0);
    }
}
