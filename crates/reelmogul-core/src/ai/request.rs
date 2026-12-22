// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Typed, category-specific requests and outputs shared by every adapter, plus
//! the remote-job and failure types. Adapters translate these to wire formats.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use specta::Type;

use crate::CoreError;

/// What a reference image is for. Adapters without role fields describe roles
/// in the prompt ("image 2 is the character Mara").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RefRole {
    Character,
    Location,
    Style,
    Object,
}

/// Image bytes loaded from CAS by the engine before dispatch.
#[derive(Debug, Clone)]
pub struct ImageInput {
    pub mime_type: String,
    pub bytes: Arc<Vec<u8>>,
    pub role: RefRole,
    /// Human label used in prompts ("Mara", "Harbor at night").
    pub label: String,
}

impl ImageInput {
    pub fn base64(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(self.bytes.as_slice())
    }

    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime_type, self.base64())
    }
}

/// Text generation (writing, structured output, vision review).
#[derive(Debug, Clone, Default)]
pub struct TextRequest {
    pub system: Option<String>,
    pub prompt: String,
    /// Images to review (vision).
    pub images: Vec<ImageInput>,
    /// When set, output must be JSON matching this schema (objects must use
    /// `additionalProperties: false` and list every property in `required`,
    /// the strictest common subset across providers).
    pub json_schema: Option<Value>,
    pub max_output_tokens: u32,
}

/// Token usage reported by a provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

#[derive(Debug, Clone)]
pub struct TextOutput {
    pub text: String,
    /// Upstream model that actually answered.
    pub model: String,
    pub usage: Usage,
    /// Exact charge in USD when the provider reports it.
    pub cost_usd: Option<f64>,
}

/// Image generation, optionally conditioned on references.
#[derive(Debug, Clone, Default)]
pub struct ImageRequest {
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub references: Vec<ImageInput>,
    /// `"16:9"`, `"9:16"`, `"1:1"` …
    pub aspect_ratio: String,
    /// Long-edge pixels the studio wants (adapters map to the nearest tier).
    pub long_edge_px: u32,
}

/// What sound a video generation should carry.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum AudioIntent {
    /// No audio wanted (models with `NativeAudio::Always` are told "no sound"
    /// and the take is muted).
    #[default]
    Silent,
    /// Ambience and effects only, explicitly no speech.
    Ambient { description: String },
    /// On-screen dialogue spoken in the clip, lip-synced, plus ambience.
    Dialogue {
        lines: Vec<DialogueLine>,
        ambience: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogueLine {
    pub speaker: String,
    pub text: String,
    /// Casting description of the voice ("low, warm, slight rasp").
    pub voice_description: String,
    /// Delivery direction ("whispered urgently").
    pub delivery: String,
}

impl AudioIntent {
    /// Whether the generation should carry any sound.
    pub fn wants_audio(&self) -> bool {
        !matches!(self, Self::Silent)
    }

    /// Prompt text expressing the intent, shared by every adapter so all video
    /// models are directed the same way. Empty-free: always says something,
    /// because models with always-on audio otherwise invent dialogue.
    pub fn prompt_clause(&self) -> String {
        match self {
            Self::Silent => "Sound: none. No dialogue, no speech, no music.".to_string(),
            Self::Ambient { description } => {
                let amb = description.trim();
                if amb.is_empty() {
                    "Sound: natural ambience and effects only. No dialogue, no speech, no music."
                        .to_string()
                } else {
                    format!(
                        "Sound: {amb}. Ambience and effects only. No dialogue, no speech, no music."
                    )
                }
            }
            Self::Dialogue { lines, ambience } => {
                let mut out = String::from("Dialogue, spoken on screen with accurate lip sync:");
                for l in lines {
                    let mut voice = Vec::new();
                    if !l.voice_description.trim().is_empty() {
                        voice.push(l.voice_description.trim());
                    }
                    if !l.delivery.trim().is_empty() {
                        voice.push(l.delivery.trim());
                    }
                    let speaker = l.speaker.trim().to_uppercase();
                    if voice.is_empty() {
                        out.push_str(&format!("\n{speaker}: \"{}\"", l.text.trim()));
                    } else {
                        out.push_str(&format!(
                            "\n{speaker} ({}): \"{}\"",
                            voice.join("; "),
                            l.text.trim()
                        ));
                    }
                }
                let amb = ambience.trim();
                out.push_str(if amb.is_empty() {
                    "\nSound: natural ambience under the dialogue. No music."
                } else {
                    "\nSound: "
                });
                if !amb.is_empty() {
                    out.push_str(amb);
                    out.push_str(" under the dialogue. No music.");
                }
                out
            }
        }
    }
}

/// Describes labeled reference images for models without per-image role
/// fields: "Image 2 is the character Mara, for their appearance only…
/// Image 3 is the location Harbor, for the setting only…"
/// `first_index` is the 1-based position of the first reference among all
/// images sent (e.g. 2 when a start frame is image 1).
pub fn reference_legend(refs: &[ImageInput], first_index: usize) -> String {
    refs.iter()
        .enumerate()
        .map(|(i, r)| {
            let what = match r.role {
                RefRole::Character => "the character",
                RefRole::Location => "the location",
                RefRole::Style => "the visual style reference",
                RefRole::Object => "the object",
            };
            // A place's picture often has somebody in it, and a model
            // asked to match the picture brings them along. A character's
            // picture is a casting headshot, square to the camera with
            // eyes on the lens, and a model asked to match it copies that
            // too: the stance and the look, into every shot. What the
            // picture is for is everything else (the face, the build, the
            // clothes: a costume is sent under this role too).
            let only = match r.role {
                RefRole::Location => ", for the setting only: leave out anyone pictured in it",
                RefRole::Character => {
                    ", for their appearance only: how they stand and where they look \
                     come from the description, not from this picture"
                }
                _ => "",
            };
            let label = r.label.trim();
            if label.is_empty() {
                format!("Image {} is {what}{only}.", first_index + i)
            } else {
                format!("Image {} is {what} {label}{only}.", first_index + i)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Video generation.
#[derive(Debug, Clone, Default)]
pub struct VideoRequest {
    pub prompt: String,
    pub negative_prompt: Option<String>,
    /// Opening frame (usually the storyboard still).
    pub start_frame: Option<ImageInput>,
    pub end_frame: Option<ImageInput>,
    /// Subject references (cast, props, location).
    pub references: Vec<ImageInput>,
    pub duration_s: f32,
    pub aspect_ratio: String,
    /// `"720p"`, `"1080p"` … empty = model default.
    pub resolution: String,
    pub audio: AudioIntent,
}

/// One spoken line for TTS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechLine {
    pub speaker: String,
    pub text: String,
    /// Provider voice id from casting; `None` = adapter default.
    pub voice_id: Option<String>,
    /// Delivery direction, used when the model supports `SpeechStyle`.
    pub style: String,
}

#[derive(Debug, Clone, Default)]
pub struct SpeechRequest {
    pub lines: Vec<SpeechLine>,
}

#[derive(Debug, Clone, Default)]
pub struct MusicRequest {
    pub prompt: String,
    pub duration_s: f32,
    pub instrumental: bool,
    pub lyrics: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SfxRequest {
    pub prompt: String,
    pub duration_s: f32,
}

/// Speech-to-text request (used by the film review loop).
#[derive(Debug, Clone, Default)]
pub struct TranscribeRequest {
    pub audio: Vec<u8>,
    pub mime_type: String,
    /// File name with extension; providers sniff the format from it.
    pub filename: String,
    /// BCP-47 language hint (e.g. `"en"`).
    pub language: Option<String>,
    /// Vocabulary / context hint (character names, places).
    pub prompt: Option<String>,
}

/// One transcribed word with its time in the audio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct TranscriptWord {
    pub word: String,
    pub start_s: f32,
    pub end_s: f32,
}

#[derive(Debug, Clone)]
pub struct TranscribeOutput {
    pub text: String,
    /// Word timings when the model provides them (empty otherwise).
    pub words: Vec<TranscriptWord>,
    pub model: String,
    pub cost_usd: Option<f64>,
}

/// Generated media bytes.
#[derive(Debug, Clone)]
pub struct MediaOutput {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    /// File extension without dot (`png`, `mp4`, `wav`).
    pub ext: String,
    pub model: String,
    pub cost_usd: Option<f64>,
}

/// Handle to work still running at the provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteJob {
    pub provider_id: String,
    pub model_id: String,
    /// Provider's id for the operation / queue entry / interaction.
    pub remote_id: String,
    /// Adapter-private state needed to resume polling after a restart.
    pub state: Value,
}

/// Result of submitting long-running work.
#[derive(Debug, Clone)]
pub enum Submission {
    Done(MediaOutput),
    Pending(RemoteJob),
}

/// Result of polling a [`RemoteJob`].
#[derive(Debug, Clone)]
pub enum PollResult {
    Pending {
        /// 0.0–1.0 when the provider reports progress.
        progress: Option<f32>,
        retry_after: Duration,
    },
    Done(MediaOutput),
    Failed {
        failure: ProviderFailure,
    },
}

/// Why a provider call failed, in terms the UI can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailureKind {
    /// Key missing, invalid or revoked.
    Auth,
    /// Billing not enabled / out of credit / plan does not include this.
    Billing,
    /// Organization or identity verification required (e.g. OpenAI images).
    Verification,
    RateLimit,
    /// Model unknown, retired, or not available to this account/region.
    ModelUnavailable,
    /// Request blocked by the provider's content policy.
    Safety,
    /// The studio sent something the provider rejected.
    BadRequest,
    /// Provider-side error or timeout.
    Upstream,
    /// Could not reach the provider.
    Network,
    /// No connected service can do what was asked; the UI offers setup.
    NotConnected,
}

impl ProviderFailureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Billing => "billing",
            Self::Verification => "verification",
            Self::RateLimit => "rate_limit",
            Self::ModelUnavailable => "model_unavailable",
            Self::Safety => "safety",
            Self::BadRequest => "bad_request",
            Self::Upstream => "upstream",
            Self::Network => "network",
            Self::NotConnected => "not_connected",
        }
    }

    pub const fn retryable(self) -> bool {
        matches!(self, Self::RateLimit | Self::Upstream | Self::Network)
    }
}

/// Classified provider failure. Converts into
/// `CoreError::Provider("[kind] message")` so the UI can parse the kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    pub kind: ProviderFailureKind,
    pub message: String,
}

impl ProviderFailure {
    pub fn new(kind: ProviderFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Classifies an HTTP error status + provider message.
    pub fn from_http(status: u16, provider_message: &str) -> Self {
        let lower = provider_message.to_ascii_lowercase();
        // Server-side statuses are classified by status alone: a 5xx saying
        // "insufficient capacity" is an outage, not billing.
        // A 429 is a rate limit unless it says the account is out of money
        // (OpenAI returns 429 for no credits / insufficient_quota). A bare
        // "quota" is not enough: Google's per-minute 429 says "Quota exceeded".
        let kind = if matches!(status, 408 | 500..=599) {
            ProviderFailureKind::Upstream
        } else if status == 429 {
            let out_of_money = [
                "credit",
                "insufficient_quota",
                "exceeded your current quota",
                "billing",
                "balance",
                "payment",
            ]
            .iter()
            .any(|w| lower.contains(w));
            if out_of_money {
                ProviderFailureKind::Billing
            } else {
                ProviderFailureKind::RateLimit
            }
        } else if lower.contains("verif") && lower.contains("organization") {
            ProviderFailureKind::Verification
        } else if lower.contains("billing")
            || lower.contains("quota")
            || lower.contains("credit")
            || lower.contains("insufficient")
            || lower.contains("balance")
            || lower.contains("payment")
        {
            ProviderFailureKind::Billing
        } else if lower.contains("safety")
            || lower.contains("content policy")
            || lower.contains("moderation")
            || lower.contains("blocked")
        {
            ProviderFailureKind::Safety
        } else {
            match status {
                401 | 403 => ProviderFailureKind::Auth,
                402 => ProviderFailureKind::Billing,
                404 | 410 => ProviderFailureKind::ModelUnavailable,
                _ => ProviderFailureKind::BadRequest,
            }
        };
        let gist = html_gist(provider_message);
        let msg = gist.as_deref().unwrap_or(provider_message).trim();
        let msg = if msg.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {}", truncate(msg, 400))
        };
        Self::new(kind, msg)
    }
}

impl From<ProviderFailure> for CoreError {
    fn from(f: ProviderFailure) -> Self {
        CoreError::Provider(format!("[{}] {}", f.kind.as_str(), f.message))
    }
}

/// Extracts the failure kind from a `CoreError::Provider` message produced by
/// [`ProviderFailure`], if present.
pub fn failure_kind_of(err_message: &str) -> Option<ProviderFailureKind> {
    let start = err_message.find('[')?;
    let end = err_message[start..].find(']')? + start;
    let kind = &err_message[start + 1..end];
    [
        ProviderFailureKind::Auth,
        ProviderFailureKind::Billing,
        ProviderFailureKind::Verification,
        ProviderFailureKind::RateLimit,
        ProviderFailureKind::ModelUnavailable,
        ProviderFailureKind::Safety,
        ProviderFailureKind::BadRequest,
        ProviderFailureKind::Upstream,
        ProviderFailureKind::Network,
        ProviderFailureKind::NotConnected,
    ]
    .into_iter()
    .find(|k| k.as_str() == kind)
}

/// What a web page says, when a gateway answered an API call with one: its
/// title, else its text on one line. `None` for anything that is not a page.
fn html_gist(body: &str) -> Option<String> {
    // ASCII lowercasing keeps every byte offset.
    let lower = body.to_ascii_lowercase();
    let start = lower.trim_start();
    if !(start.starts_with("<!doctype") || start.starts_with("<html")) {
        return None;
    }
    let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    if let (Some(a), Some(b)) = (lower.find("<title>"), lower.find("</title>")) {
        let title = body.get(a + "<title>".len()..b).map(one_line);
        if let Some(title) = title.filter(|t| !t.is_empty()) {
            return Some(title);
        }
    }
    // No title: the text between the tags, without scripts and styles.
    let mut text = String::new();
    let mut rest = 0;
    while rest < body.len() {
        let Some(open) = lower[rest..].find('<').map(|i| rest + i) else {
            text.push_str(&body[rest..]);
            break;
        };
        text.push_str(&body[rest..open]);
        text.push(' ');
        let skip_to = ["script", "style"].iter().find_map(|tag| {
            lower[open..]
                .starts_with(&format!("<{tag}"))
                .then(|| lower[open..].find(&format!("</{tag}")).map(|i| open + i))
                .flatten()
        });
        let from = skip_to.unwrap_or(open);
        rest = lower[from..].find('>').map_or(body.len(), |i| from + i + 1);
    }
    Some(one_line(&text))
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max_chars).collect();
        format!("{cut}…")
    }
}

/// Everything an adapter needs to talk to its provider.
#[derive(Debug, Clone)]
pub struct ProviderCtx {
    pub provider_id: String,
    /// Always honored (tests point this at a local mock server).
    pub base_url: String,
    pub api_key: Option<String>,
    pub http: reqwest::Client,
}

impl ProviderCtx {
    /// Returns the API key or an `Auth` failure naming the provider.
    pub fn require_key(&self, provider_name: &str) -> Result<&str, CoreError> {
        self.api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                ProviderFailure::new(
                    ProviderFailureKind::Auth,
                    format!("No {provider_name} API key is connected."),
                )
                .into()
            })
    }

    /// Joins `base_url` and an API path.
    pub fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Redacts the key from any text that may be logged or shown.
    pub fn redact(&self, text: &str) -> String {
        match self.api_key.as_deref().map(str::trim) {
            Some(k) if k.len() >= 6 => text.replace(k, "[redacted]"),
            _ => text.to_string(),
        }
    }
}

/// Result of verifying a connection.
#[derive(Debug, Clone)]
pub struct VerifyResult {
    pub ok: bool,
    pub message: String,
    /// Catalog merged with what the live listing says this key can use.
    pub models: Vec<crate::ai::spec::ModelSpec>,
    pub failure: Option<ProviderFailureKind>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_http_failures_for_ui_directions() {
        use ProviderFailureKind as K;
        assert_eq!(
            ProviderFailure::from_http(401, "invalid x-api-key").kind,
            K::Auth
        );
        assert_eq!(
            ProviderFailure::from_http(403, "Your organization must be verified to use gpt-image")
                .kind,
            K::Verification
        );
        assert_eq!(
            ProviderFailure::from_http(400, "This model requires billing to be enabled").kind,
            K::Billing
        );
        assert_eq!(ProviderFailure::from_http(402, "").kind, K::Billing);
        assert_eq!(
            ProviderFailure::from_http(404, "model not found").kind,
            K::ModelUnavailable
        );
        assert_eq!(
            ProviderFailure::from_http(429, "slow down").kind,
            K::RateLimit
        );
        assert_eq!(
            ProviderFailure::from_http(503, "overloaded").kind,
            K::Upstream
        );
        assert_eq!(
            ProviderFailure::from_http(400, "Request blocked by safety filters").kind,
            K::Safety
        );
        assert_eq!(
            ProviderFailure::from_http(400, "bad field").kind,
            K::BadRequest
        );
    }

    /// A gateway answers with a web page, not JSON. The page is not a
    /// message: it filled the render log and every table it was printed in.
    #[test]
    fn an_html_error_page_is_reported_by_its_title() {
        let page = "<html><head>\n<meta http-equiv=\"content-type\" content=\"text/html;charset=utf-8\">\n<title>413 Request Entity Too Large</title>\n</head>\n<body text=#000000 bgcolor=#ffffff>\n<h1>Error: Request Entity Too Large</h1>\n<h2>Your client issued a request that was too large.\n</h2>\n<h2></h2>\n<script>(function(){var a=1;})()</script></body></html>";
        let f = ProviderFailure::from_http(413, page);
        assert_eq!(f.message, "HTTP 413: 413 Request Entity Too Large");
        // No title: the text of the page, on one line, without the markup.
        let f = ProviderFailure::from_http(
            502,
            "<html>\n<body>\n<h1>Bad   Gateway</h1>\n<p>try later</p></body></html>",
        );
        assert_eq!(f.message, "HTTP 502: Bad Gateway try later");
        // A plain message is untouched, even one that mentions a tag.
        let f = ProviderFailure::from_http(400, "prompt must not contain <script> tags");
        assert_eq!(f.message, "HTTP 400: prompt must not contain <script> tags");
    }

    #[test]
    fn out_of_credits_429_is_billing_not_rate_limit() {
        use ProviderFailureKind as K;
        // OpenAI signals an empty account with 429, not 402. Retrying never
        // helps, so it must not be classified as a rate limit.
        assert_eq!(
            ProviderFailure::from_http(
                429,
                "You have no credits remaining. Add credits to continue using the API at https://platform.openai.com/settings/organization/billing/."
            )
            .kind,
            K::Billing
        );
        assert_eq!(
            ProviderFailure::from_http(
                429,
                "You exceeded your current quota, please check your plan and billing details. (insufficient_quota)"
            )
            .kind,
            K::Billing
        );
        assert!(!K::Billing.retryable());
        // Per-minute quotas are still rate limits (Google's 429 wording).
        assert_eq!(
            ProviderFailure::from_http(
                429,
                "RESOURCE_EXHAUSTED: Quota exceeded for quota metric 'Generate requests per minute'"
            )
            .kind,
            K::RateLimit
        );
        assert_eq!(
            ProviderFailure::from_http(429, "Rate limit reached for requests per min").kind,
            K::RateLimit
        );
        // Outages stay outages even when they mention capacity.
        assert_eq!(
            ProviderFailure::from_http(503, "insufficient capacity").kind,
            K::Upstream
        );
    }

    #[test]
    fn failure_kind_round_trips_through_core_error() {
        let err: CoreError =
            ProviderFailure::new(ProviderFailureKind::Billing, "enable billing").into();
        let msg = err.to_string();
        assert_eq!(failure_kind_of(&msg), Some(ProviderFailureKind::Billing));
        assert_eq!(failure_kind_of("provider error: plain"), None);
    }

    #[test]
    fn audio_intent_prompt_clauses_direct_sound_explicitly() {
        assert!(AudioIntent::Silent.prompt_clause().contains("No dialogue"));
        assert!(!AudioIntent::Silent.wants_audio());
        let amb = AudioIntent::Ambient {
            description: "rain on tin roofs".into(),
        };
        assert!(amb.wants_audio());
        assert!(amb.prompt_clause().starts_with("Sound: rain on tin roofs."));
        let dlg = AudioIntent::Dialogue {
            lines: vec![DialogueLine {
                speaker: "Mara".into(),
                text: "We're late.".into(),
                voice_description: "low, warm".into(),
                delivery: "whispered".into(),
            }],
            ambience: "harbor wind".into(),
        };
        let c = dlg.prompt_clause();
        assert!(
            c.contains("MARA (low, warm; whispered): \"We're late.\""),
            "{c}"
        );
        assert!(
            c.ends_with("harbor wind under the dialogue. No music."),
            "{c}"
        );
    }

    #[test]
    fn reference_legend_numbers_and_labels_images() {
        let img = |role, label: &str| ImageInput {
            mime_type: "image/png".into(),
            bytes: Arc::new(vec![1, 2]),
            role,
            label: label.into(),
        };
        let legend = reference_legend(
            &[img(RefRole::Character, "Mara"), img(RefRole::Location, "")],
            2,
        );
        // Live baseline 2026-12-22: the location's picture had a man sitting
        // in it, and he turned up in three shots. A place is a place only.
        // And a casting headshot looks into the lens, square to the camera:
        // sent as "the character", it is copied pose, gaze and all. A face
        // is a face only.
        assert_eq!(
            legend,
            "Image 2 is the character Mara, for their appearance only: how \
             they stand and where they look come from the description, not from \
             this picture. Image 3 is the location, for the setting only: leave \
             out anyone pictured in it."
        );
        assert_eq!(
            reference_legend(&[img(RefRole::Location, "Harbor")], 1),
            "Image 1 is the location Harbor, for the setting only: leave out \
             anyone pictured in it."
        );
        assert_eq!(
            img(RefRole::Style, "").data_url(),
            "data:image/png;base64,AQI="
        );
    }

    #[test]
    fn ctx_joins_urls_and_redacts_keys() {
        let ctx = ProviderCtx {
            provider_id: "x".into(),
            base_url: "http://127.0.0.1:9/v1/".into(),
            api_key: Some("sk-secret-123".into()),
            http: reqwest::Client::new(),
        };
        assert_eq!(ctx.url("/models"), "http://127.0.0.1:9/v1/models");
        assert_eq!(ctx.redact("bad key sk-secret-123"), "bad key [redacted]");
        assert!(ctx.require_key("X").is_ok());
        let none = ProviderCtx {
            api_key: None,
            ..ctx
        };
        let err = none.require_key("Venice").unwrap_err().to_string();
        assert_eq!(failure_kind_of(&err), Some(ProviderFailureKind::Auth));
    }
}
