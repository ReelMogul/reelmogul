// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Capability-aware AI provider adapters (Built-in Procedural Demo, Google
//! Gemini REST API, and OpenAI-Compatible / Local endpoints).
//!
//! Automated tests and offline demos always use the `demo` provider ($0 cost,
//! zero network, deterministic FFmpeg outputs). External providers require an
//! explicit user key (or local base URL) and pass keys only in HTTP headers —
//! never in URLs or logs.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

use crate::{CasStore, CoreError, media};

static DEMO_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Default Google Gemini API base URL.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// Default OpenAI-compatible local endpoint (Ollama).
pub const DEFAULT_OPENAI_COMPAT_BASE_URL: &str = "http://127.0.0.1:11434/v1";

/// Supported generation modalities across the studio pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    Video,
    Speech,
    Music,
    Sfx,
}

impl Modality {
    pub const ALL: [Self; 6] = [
        Self::Text,
        Self::Image,
        Self::Video,
        Self::Speech,
        Self::Music,
        Self::Sfx,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Video => "video",
            Self::Speech => "speech",
            Self::Music => "music",
            Self::Sfx => "sfx",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "image" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            "speech" => Ok(Self::Speech),
            "music" => Ok(Self::Music),
            "sfx" => Ok(Self::Sfx),
            other => Err(CoreError::InvalidInput(format!(
                "unknown generation modality: {other}"
            ))),
        }
    }
}

/// Validates a supported provider identifier (`"demo"`, `"gemini"`, `"openai_compat"`).
pub fn validate_provider_id(id: &str) -> Result<&'static str, CoreError> {
    match id.trim() {
        "demo" => Ok("demo"),
        "gemini" => Ok("gemini"),
        "openai_compat" => Ok("openai_compat"),
        other => Err(CoreError::InvalidInput(format!(
            "unknown provider id: {other}"
        ))),
    }
}

/// Model descriptor discovered from a provider or built into the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderModelInfo {
    /// Model identifier passed to API calls (e.g. `"gemini-3.5-flash-lite"`).
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Modalities supported by this model.
    pub modalities: Vec<Modality>,
    /// Short capability note.
    pub description: String,
}

/// Static capability metadata for a provider backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderCapabilities {
    pub provider_id: String,
    pub display_name: String,
    pub subtitle: String,
    pub requires_key: bool,
    pub configurable_base_url: bool,
    pub default_base_url: String,
    pub supported_modalities: Vec<Modality>,
    pub recommended_models: Vec<ProviderModelInfo>,
}

/// Result of testing a provider connection & discovering live models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub provider_id: String,
    pub message: String,
    pub discovered_models: Vec<ProviderModelInfo>,
    pub latency_ms: u32,
}

/// Reference image attached to a multimodal generation request.
#[derive(Debug, Clone)]
pub struct ReferenceImageInput {
    pub sha256: String,
    pub mime_type: String,
}

/// Normalized generation request dispatched to any provider adapter.
#[derive(Debug, Clone)]
pub struct GenerationRequest {
    pub modality: Modality,
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub reference_images: Vec<ReferenceImageInput>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f32>,
    pub color_hex: Option<String>,
    pub model_id: String,
}

/// Output produced by a provider adapter.
#[derive(Debug, Clone)]
pub enum GeneratedOutput {
    Text {
        text: String,
        model: String,
    },
    MediaBytes {
        bytes: Vec<u8>,
        filename: String,
        mime_type: String,
        model: String,
    },
}

/// Returns the static catalog of supported providers and recommended models.
pub fn provider_catalog() -> Vec<ProviderCapabilities> {
    vec![
        ProviderCapabilities {
            provider_id: "demo".to_string(),
            display_name: "Built-in Demo Studio".to_string(),
            subtitle: "Zero-cost offline FFmpeg media & deterministic text synthesis".to_string(),
            requires_key: false,
            configurable_base_url: false,
            default_base_url: String::new(),
            supported_modalities: Modality::ALL.to_vec(),
            recommended_models: vec![
                ProviderModelInfo {
                    id: "demo-text-v1".to_string(),
                    display_name: "Demo Screenplay & Notes Engine".to_string(),
                    modalities: vec![Modality::Text],
                    description: "Instant deterministic offline text synthesis".to_string(),
                },
                ProviderModelInfo {
                    id: "demo-image-v1".to_string(),
                    display_name: "Demo Concept Art & Storyboard Still".to_string(),
                    modalities: vec![Modality::Image],
                    description: "Procedural FFmpeg 16:9 PNG frames (free & offline)".to_string(),
                },
                ProviderModelInfo {
                    id: "demo-video-v1".to_string(),
                    display_name: "Demo Motion Take (H.264 + AAC)".to_string(),
                    modalities: vec![Modality::Video],
                    description: "Procedural FFmpeg H.264/AAC MP4 takes with timecode".to_string(),
                },
                ProviderModelInfo {
                    id: "demo-audio-v1".to_string(),
                    display_name: "Demo Audio Synth (WAV)".to_string(),
                    modalities: vec![Modality::Speech, Modality::Music, Modality::Sfx],
                    description: "Procedural FFmpeg WAV dialogue, score, and SFX tones".to_string(),
                },
            ],
        },
        ProviderCapabilities {
            provider_id: "gemini".to_string(),
            display_name: "Google Gemini (BYOK)".to_string(),
            subtitle: "Direct Gemini Text, Multimodal Image, TTS Speech & Veo Video".to_string(),
            requires_key: true,
            configurable_base_url: false,
            default_base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            supported_modalities: vec![
                Modality::Text,
                Modality::Image,
                Modality::Video,
                Modality::Speech,
                Modality::Music,
            ],
            recommended_models: vec![
                ProviderModelInfo {
                    id: "gemini-3.5-flash-lite".to_string(),
                    display_name: "Gemini 3.5 Flash-Lite".to_string(),
                    modalities: vec![Modality::Text],
                    description: "Fast, low-cost scripts, breakdowns & director notes".to_string(),
                },
                ProviderModelInfo {
                    id: "gemini-3.5-flash".to_string(),
                    display_name: "Gemini 3.5 Flash".to_string(),
                    modalities: vec![Modality::Text],
                    description: "Balanced reasoning for scripts & continuity checks".to_string(),
                },
                ProviderModelInfo {
                    id: "gemini-3.1-flash-image".to_string(),
                    display_name: "Gemini 3.1 Flash Image".to_string(),
                    modalities: vec![Modality::Image],
                    description: "Multimodal character & storyboard image generation".to_string(),
                },
                ProviderModelInfo {
                    id: "gemini-3-pro-image".to_string(),
                    display_name: "Gemini 3 Pro Image".to_string(),
                    modalities: vec![Modality::Image],
                    description: "High-fidelity reference sheets & hero stills".to_string(),
                },
                ProviderModelInfo {
                    id: "gemini-3.8-flash-tts".to_string(),
                    display_name: "Gemini 3.8 Flash TTS".to_string(),
                    modalities: vec![Modality::Speech],
                    description: "Expressive character voice synthesis (WAV)".to_string(),
                },
                ProviderModelInfo {
                    id: "veo-3.0-generate-001".to_string(),
                    display_name: "Veo 3 Video".to_string(),
                    modalities: vec![Modality::Video],
                    description: "Cinematic video take generation (requires paid billing)"
                        .to_string(),
                },
            ],
        },
        ProviderCapabilities {
            provider_id: "openai_compat".to_string(),
            display_name: "Local / OpenAI-Compatible".to_string(),
            subtitle: "Ollama, LM Studio, vLLM, OpenRouter, or OpenAI API endpoints".to_string(),
            requires_key: false,
            configurable_base_url: true,
            default_base_url: DEFAULT_OPENAI_COMPAT_BASE_URL.to_string(),
            supported_modalities: vec![Modality::Text, Modality::Image],
            recommended_models: vec![
                ProviderModelInfo {
                    id: "llama3.2".to_string(),
                    display_name: "Local LLM (Ollama / LM Studio)".to_string(),
                    modalities: vec![Modality::Text],
                    description: "OpenAI-compatible /v1/chat/completions endpoint".to_string(),
                },
                ProviderModelInfo {
                    id: "gpt-4o-mini".to_string(),
                    display_name: "GPT-4o Mini".to_string(),
                    modalities: vec![Modality::Text],
                    description: "Fast OpenAI text model".to_string(),
                },
                ProviderModelInfo {
                    id: "gpt-image-1".to_string(),
                    display_name: "GPT Image 1".to_string(),
                    modalities: vec![Modality::Image],
                    description: "OpenAI-compatible /v1/images/generations endpoint".to_string(),
                },
            ],
        },
    ]
}

/// Returns the default model ID for `(provider_id, modality)`.
pub fn default_model_for(provider_id: &str, modality: Modality) -> &'static str {
    match (provider_id, modality) {
        ("gemini", Modality::Text) => "gemini-3.5-flash-lite",
        ("gemini", Modality::Image) => "gemini-3.1-flash-image",
        ("gemini", Modality::Video) => "veo-3.0-generate-001",
        ("gemini", Modality::Speech) => "gemini-3.8-flash-tts",
        ("gemini", Modality::Music) => "lyria-3.5",
        ("gemini", Modality::Sfx) => "gemini-3.8-flash-tts",
        ("openai_compat", Modality::Text) => "llama3.2",
        ("openai_compat", Modality::Image) => "gpt-image-1",
        ("openai_compat", _) => "llama3.2",
        (_, Modality::Text) => "demo-text-v1",
        (_, Modality::Image) => "demo-image-v1",
        (_, Modality::Video) => "demo-video-v1",
        (_, Modality::Speech | Modality::Music | Modality::Sfx) => "demo-audio-v1",
    }
}

/// Pure-function cost estimator in US cents for upfront budget authorization.
///
/// Built-in Demo and verified loopback local endpoints always estimate `0` cents.
pub fn estimate_generation_cost_cents(
    provider_id: &str,
    base_url: &str,
    modality: Modality,
    duration_secs: f32,
) -> u32 {
    if provider_id == "demo" {
        return 0;
    }
    if provider_id == "openai_compat" && is_loopback_url(base_url) {
        return 0;
    }
    let finite_dur = if duration_secs.is_finite() {
        duration_secs
    } else {
        4.0
    };
    let effective_dur = if provider_id == "gemini" && modality == Modality::Video {
        finite_dur.clamp(4.0, 8.0)
    } else {
        finite_dur.clamp(1.0, 60.0)
    };
    let dur = effective_dur.ceil() as u32;
    match modality {
        Modality::Text => 1,
        Modality::Image => 4,
        Modality::Speech | Modality::Sfx => 2,
        Modality::Music => 5,
        Modality::Video => 15 * dur.min(10),
    }
}

/// Strictly validates whether `url` points to a loopback host (`127.0.0.1`, `::1`, or exact `localhost`).
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.host_str() {
        Some(host) if host.eq_ignore_ascii_case("localhost") => true,
        Some(host) => host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// Tests connectivity and discovers available models for `provider_id`.
pub async fn test_provider_connection(
    provider_id: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Result<ProviderTestResult, CoreError> {
    let provider_id = validate_provider_id(provider_id)?;
    let started = Instant::now();

    match provider_id {
        "demo" => {
            let models = provider_catalog()
                .into_iter()
                .find(|p| p.provider_id == "demo")
                .map(|p| p.recommended_models)
                .unwrap_or_default();
            Ok(ProviderTestResult {
                ok: true,
                provider_id: "demo".to_string(),
                message: "Built-in offline FFmpeg & deterministic text studio is ready ($0.00)."
                    .to_string(),
                discovered_models: models,
                latency_ms: started.elapsed().as_millis() as u32,
            })
        }
        "gemini" => {
            let key = api_key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .ok_or_else(|| {
                    CoreError::Provider(
                        "No Google Gemini API key saved. Enter your AI Studio key first."
                            .to_string(),
                    )
                })?;
            let client = build_http_client(30)?;
            let url = format!("{}/v1beta/models", DEFAULT_GEMINI_BASE_URL);
            let resp = client
                .get(&url)
                .header("x-goog-api-key", key)
                .send()
                .await
                .map_err(|e| CoreError::Provider(format!("Gemini network error: {e}")))?;

            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                return Ok(ProviderTestResult {
                    ok: false,
                    provider_id: "gemini".to_string(),
                    message: format_gemini_error(status.as_u16(), &body),
                    discovered_models: Vec::new(),
                    latency_ms: started.elapsed().as_millis() as u32,
                });
            }

            let models = parse_gemini_models_response(&body);
            Ok(ProviderTestResult {
                ok: true,
                provider_id: "gemini".to_string(),
                message: format!(
                    "Connected to Google Gemini — discovered {} models.",
                    models.len()
                ),
                discovered_models: models,
                latency_ms: started.elapsed().as_millis() as u32,
            })
        }
        "openai_compat" => {
            let clean_base = sanitize_base_url(base_url, DEFAULT_OPENAI_COMPAT_BASE_URL)?;
            let client = build_http_client(15)?;
            let url = format!("{clean_base}/models");
            let mut req = client.get(&url);
            if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
                req = req.bearer_auth(key);
            }
            let resp = req.send().await.map_err(|e| {
                CoreError::Provider(format!("Could not reach {clean_base}/models: {e}"))
            })?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                let err_msg = body
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("endpoint returned an error");
                let safe_msg = redact_secret(err_msg, api_key);
                return Ok(ProviderTestResult {
                    ok: false,
                    provider_id: "openai_compat".to_string(),
                    message: format!("HTTP {}: {safe_msg}", status.as_u16()),
                    discovered_models: Vec::new(),
                    latency_ms: started.elapsed().as_millis() as u32,
                });
            }

            let mut models = Vec::new();
            if let Some(arr) = body.get("data").and_then(Value::as_array) {
                for item in arr.iter().take(40) {
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        let mods = if id.to_ascii_lowercase().contains("image")
                            || id.to_ascii_lowercase().contains("dall")
                        {
                            vec![Modality::Image]
                        } else {
                            vec![Modality::Text]
                        };
                        models.push(ProviderModelInfo {
                            id: id.to_string(),
                            display_name: id.to_string(),
                            modalities: mods,
                            description: "Discovered from OpenAI-compatible endpoint".to_string(),
                        });
                    }
                }
            }
            Ok(ProviderTestResult {
                ok: true,
                provider_id: "openai_compat".to_string(),
                message: format!(
                    "Connected to {clean_base} — discovered {} models.",
                    models.len()
                ),
                discovered_models: models,
                latency_ms: started.elapsed().as_millis() as u32,
            })
        }
        _ => unreachable!(),
    }
}

/// Executes a generation request against the selected provider adapter.
pub async fn execute_generation(
    provider_id: &str,
    base_url: &str,
    api_key: Option<&str>,
    cas: &CasStore,
    staging_dir: &Path,
    req: &GenerationRequest,
) -> Result<GeneratedOutput, CoreError> {
    let provider_id = validate_provider_id(provider_id)?;
    if req.prompt.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "generation prompt must not be empty".to_string(),
        ));
    }

    match provider_id {
        "demo" => {
            let staging = staging_dir.to_path_buf();
            let req_cloned = req.clone();
            tokio::task::spawn_blocking(move || execute_demo(&staging, &req_cloned))
                .await
                .map_err(|e| CoreError::Provider(format!("demo worker failed: {e}")))?
        }
        "gemini" => {
            let key = api_key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .ok_or_else(|| {
                    CoreError::Provider(
                        "Google Gemini API key not configured. Add it in Production Office."
                            .to_string(),
                    )
                })?;
            execute_gemini(key, cas, req).await
        }
        "openai_compat" => {
            let clean_base = sanitize_base_url(base_url, DEFAULT_OPENAI_COMPAT_BASE_URL)?;
            execute_openai_compat(&clean_base, api_key, req).await
        }
        _ => unreachable!(),
    }
}

fn execute_demo(staging_dir: &Path, req: &GenerationRequest) -> Result<GeneratedOutput, CoreError> {
    let model = if req.model_id.is_empty() {
        default_model_for("demo", req.modality).to_string()
    } else {
        req.model_id.clone()
    };

    // Derive deterministic visual tint & tone from prompt hash so distinct prompts look distinct.
    let hash = fnv1a_hash(req.prompt.as_bytes());
    let palette = [
        "#f59e0b", "#0ea5e9", "#8b5cf6", "#10b981", "#ec4899", "#ef4444",
    ];
    let color = req
        .color_hex
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(palette[(hash as usize) % palette.len()]);

    let seq = DEMO_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    match req.modality {
        Modality::Text => {
            let snippet = req.prompt.trim();
            let text = format!(
                "STUDIO SYNTHESIS ({model})\n\nDirectorial Beat:\n{snippet}\n\nVisual Notes:\n- Framing: 35mm anamorphic medium-wide, subtle atmospheric haze\n- Lighting: Warm amber practicals against deep indigo shadow fill\n- Continuity: Preserve locked cast wardrobe and location geometry"
            );
            Ok(GeneratedOutput::Text { text, model })
        }
        Modality::Image => {
            let w = req.width.unwrap_or(640).clamp(160, 1920);
            let h = req.height.unwrap_or(360).clamp(90, 1080);
            let tmp = staging_dir.join(format!(
                "demo-img-{}-{seq}-{hash:08x}.png",
                std::process::id()
            ));
            let gen_res = media::generate_demo_image(&tmp, color, w, h);
            let bytes = gen_res.and_then(|()| Ok(std::fs::read(&tmp)?));
            let _ = std::fs::remove_file(&tmp);
            Ok(GeneratedOutput::MediaBytes {
                bytes: bytes?,
                filename: format!("gen-{:06x}.png", hash & 0x00ff_ffff),
                mime_type: "image/png".to_string(),
                model,
            })
        }
        Modality::Video => {
            let dur = req.duration_secs.unwrap_or(2.0).clamp(0.5, 10.0);
            let freq = 260 + ((hash % 400) as u32);
            let tmp = staging_dir.join(format!(
                "demo-vid-{}-{seq}-{hash:08x}.mp4",
                std::process::id()
            ));
            let gen_res = media::generate_demo_video(&tmp, color, dur, freq);
            let bytes = gen_res.and_then(|()| Ok(std::fs::read(&tmp)?));
            let _ = std::fs::remove_file(&tmp);
            Ok(GeneratedOutput::MediaBytes {
                bytes: bytes?,
                filename: format!("take-{:06x}.mp4", hash & 0x00ff_ffff),
                mime_type: "video/mp4".to_string(),
                model,
            })
        }
        Modality::Speech | Modality::Music | Modality::Sfx => {
            let dur = req.duration_secs.unwrap_or(1.5).clamp(0.5, 10.0);
            let base_freq = match req.modality {
                Modality::Speech => 330,
                Modality::Music => 440,
                Modality::Sfx => 620,
                _ => 440,
            };
            let freq = base_freq + ((hash % 180) as u32);
            let tmp = staging_dir.join(format!(
                "demo-aud-{}-{seq}-{hash:08x}.wav",
                std::process::id()
            ));
            let gen_res = media::generate_demo_audio(&tmp, freq, dur);
            let bytes = gen_res.and_then(|()| Ok(std::fs::read(&tmp)?));
            let _ = std::fs::remove_file(&tmp);
            Ok(GeneratedOutput::MediaBytes {
                bytes: bytes?,
                filename: format!("{}-{:06x}.wav", req.modality.as_str(), hash & 0x00ff_ffff),
                mime_type: "audio/wav".to_string(),
                model,
            })
        }
    }
}

async fn execute_gemini(
    api_key: &str,
    cas: &CasStore,
    req: &GenerationRequest,
) -> Result<GeneratedOutput, CoreError> {
    let model = if req.model_id.trim().is_empty() {
        default_model_for("gemini", req.modality).to_string()
    } else {
        req.model_id
            .trim()
            .trim_start_matches("models/")
            .to_string()
    };
    validate_gemini_model_id(&model)?;

    if req.modality == Modality::Video {
        return execute_gemini_veo(api_key, &model, req).await;
    }

    let payload = build_gemini_generate_payload_async(cas, req).await?;
    let url = format!("{DEFAULT_GEMINI_BASE_URL}/v1beta/models/{model}:generateContent");
    let client = build_http_client(120)?;
    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(&payload)
        .send()
        .await
        .map_err(|e| CoreError::Provider(format!("Gemini request failed: {e}")))?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Provider(format!("Invalid Gemini JSON response: {e}")))?;

    if !status.is_success() {
        return Err(CoreError::Provider(format_gemini_error(
            status.as_u16(),
            &body,
        )));
    }

    let parts = body
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CoreError::Provider("Gemini returned no candidate content parts".to_string())
        })?;

    match req.modality {
        Modality::Text => {
            let mut combined = String::new();
            for p in parts {
                if let Some(t) = p.get("text").and_then(Value::as_str) {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(t);
                }
            }
            if combined.trim().is_empty() {
                return Err(CoreError::Provider(
                    "Gemini returned an empty text response".to_string(),
                ));
            }
            Ok(GeneratedOutput::Text {
                text: combined,
                model,
            })
        }
        Modality::Image => {
            for p in parts {
                if let Some(inline) = p.get("inlineData")
                    && let Some(b64) = inline.get("data").and_then(Value::as_str)
                {
                    let mime = inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            CoreError::Provider(format!("Gemini returned invalid image data: {e}"))
                        })?;
                    let ext = if mime.contains("jpeg") || mime.contains("jpg") {
                        "jpg"
                    } else if mime.contains("webp") {
                        "webp"
                    } else {
                        "png"
                    };
                    return Ok(GeneratedOutput::MediaBytes {
                        bytes,
                        filename: format!("gemini-image.{ext}"),
                        mime_type: mime.to_string(),
                        model,
                    });
                }
            }
            Err(CoreError::Provider(
                "Gemini response contained no inline image data".to_string(),
            ))
        }
        Modality::Speech | Modality::Music | Modality::Sfx => {
            for p in parts {
                if let Some(inline) = p.get("inlineData")
                    && let Some(b64) = inline.get("data").and_then(Value::as_str)
                {
                    let mime = inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("audio/L16;rate=24000");
                    let raw = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| {
                            CoreError::Provider(format!("Gemini returned invalid audio data: {e}"))
                        })?;
                    let (bytes, out_mime, ext) = if mime.to_ascii_lowercase().contains("l16")
                        || mime.to_ascii_lowercase().contains("pcm")
                    {
                        let sample_rate = parse_pcm_rate(mime).unwrap_or(24_000);
                        (
                            wrap_pcm_s16le_to_wav(&raw, sample_rate, 1),
                            "audio/wav",
                            "wav",
                        )
                    } else if mime.contains("mpeg") || mime.contains("mp3") {
                        (raw, "audio/mpeg", "mp3")
                    } else {
                        (raw, "audio/wav", "wav")
                    };
                    return Ok(GeneratedOutput::MediaBytes {
                        bytes,
                        filename: format!("gemini-audio.{ext}"),
                        mime_type: out_mime.to_string(),
                        model,
                    });
                }
            }
            Err(CoreError::Provider(
                "Gemini response contained no inline audio data".to_string(),
            ))
        }
        Modality::Video => unreachable!(),
    }
}

async fn execute_gemini_veo(
    api_key: &str,
    model: &str,
    req: &GenerationRequest,
) -> Result<GeneratedOutput, CoreError> {
    let client = build_http_client(120)?;
    let url = format!("{DEFAULT_GEMINI_BASE_URL}/v1beta/models/{model}:predictLongRunning");
    let payload = json!({
        "instances": [{ "prompt": req.prompt }],
        "parameters": {
            "aspectRatio": "16:9",
            "durationSeconds": req.duration_secs.unwrap_or(4.0).clamp(4.0, 8.0).round() as u32
        }
    });

    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(&payload)
        .send()
        .await
        .map_err(|e| CoreError::Provider(format!("Veo video request failed: {e}")))?;

    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        return Err(CoreError::Provider(format_gemini_error(
            status.as_u16(),
            &body,
        )));
    }

    let op_name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Provider("Veo response missing operation name".to_string()))?;
    validate_gemini_op_name(op_name)?;

    let poll_url = format!("{DEFAULT_GEMINI_BASE_URL}/v1beta/{op_name}");
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let poll_resp = client
            .get(&poll_url)
            .header("x-goog-api-key", api_key)
            .send()
            .await
            .map_err(|e| CoreError::Provider(format!("Veo polling failed: {e}")))?;
        let poll_status = poll_resp.status();
        let poll_body: Value = poll_resp.json().await.unwrap_or_else(|_| json!({}));
        if !poll_status.is_success() {
            return Err(CoreError::Provider(format_gemini_error(
                poll_status.as_u16(),
                &poll_body,
            )));
        }
        if poll_body.get("done").and_then(Value::as_bool) == Some(true) {
            if let Some(err_msg) = poll_body.pointer("/error/message").and_then(Value::as_str) {
                return Err(CoreError::Provider(format!("Veo job failed: {err_msg}")));
            }
            if let Some(uri) = poll_body
                .pointer("/response/generateVideoResponse/generatedSamples/0/video/uri")
                .and_then(Value::as_str)
            {
                let validated_uri = validate_google_download_uri(uri)?;
                // Redirect policy is none on `client` so x-goog-api-key can never leak to external hosts.
                let dl = client
                    .get(validated_uri.as_str())
                    .header("x-goog-api-key", api_key)
                    .send()
                    .await
                    .map_err(|e| CoreError::Provider(format!("Veo video download failed: {e}")))?;
                let dl = if dl.status().is_redirection() {
                    let loc = dl
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| {
                            CoreError::Provider(
                                "Veo download redirect missing Location".to_string(),
                            )
                        })?;
                    let target = validate_google_download_uri(loc)?;
                    // Never forward x-goog-api-key on redirect (e.g. signed GCS download URL).
                    client.get(target.as_str()).send().await.map_err(|e| {
                        CoreError::Provider(format!("Veo redirected download failed: {e}"))
                    })?
                } else {
                    dl
                };
                if !dl.status().is_success() {
                    return Err(CoreError::Provider(format!(
                        "Veo video download returned HTTP {}",
                        dl.status().as_u16()
                    )));
                }
                let bytes = dl
                    .bytes()
                    .await
                    .map_err(|e| CoreError::Provider(format!("Veo video read failed: {e}")))?
                    .to_vec();
                return Ok(GeneratedOutput::MediaBytes {
                    bytes,
                    filename: "veo-take.mp4".to_string(),
                    mime_type: "video/mp4".to_string(),
                    model: model.to_string(),
                });
            }
            return Err(CoreError::Provider(
                "Veo finished without a downloadable video URI".to_string(),
            ));
        }
    }

    Err(CoreError::Provider(
        "Timed out waiting for Veo video generation to finish".to_string(),
    ))
}

async fn execute_openai_compat(
    base_url: &str,
    api_key: Option<&str>,
    req: &GenerationRequest,
) -> Result<GeneratedOutput, CoreError> {
    let model = if req.model_id.trim().is_empty() {
        default_model_for("openai_compat", req.modality).to_string()
    } else {
        req.model_id.trim().to_string()
    };
    let client = build_http_client(120)?;

    match req.modality {
        Modality::Text => {
            let url = format!("{base_url}/chat/completions");
            let mut http_req = client.post(&url).json(&json!({
                "model": model,
                "messages": [
                    { "role": "user", "content": req.prompt }
                ]
            }));
            if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
                http_req = http_req.bearer_auth(key);
            }
            let resp = http_req
                .send()
                .await
                .map_err(|e| CoreError::Provider(format!("OpenAI-compat request failed: {e}")))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                let msg = body
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("chat completion failed");
                return Err(CoreError::Provider(format!(
                    "HTTP {}: {msg}",
                    status.as_u16()
                )));
            }
            let text = body
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Provider("OpenAI-compatible response missing text content".into())
                })?
                .to_string();
            Ok(GeneratedOutput::Text { text, model })
        }
        Modality::Image => {
            let url = format!("{base_url}/images/generations");
            let mut http_req = client.post(&url).json(&json!({
                "model": model,
                "prompt": req.prompt,
                "response_format": "b64_json",
                "n": 1
            }));
            if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
                http_req = http_req.bearer_auth(key);
            }
            let resp = http_req
                .send()
                .await
                .map_err(|e| CoreError::Provider(format!("Image generation failed: {e}")))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                let msg = body
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("image generation failed");
                return Err(CoreError::Provider(format!(
                    "HTTP {}: {msg}",
                    status.as_u16()
                )));
            }
            let b64 = body
                .pointer("/data/0/b64_json")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Provider("Image response missing data[0].b64_json".to_string())
                })?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| CoreError::Provider(format!("Invalid base64 image: {e}")))?;
            Ok(GeneratedOutput::MediaBytes {
                bytes,
                filename: "openai-image.png".to_string(),
                mime_type: "image/png".to_string(),
                model,
            })
        }
        other => Err(CoreError::Provider(format!(
            "OpenAI-compatible adapter currently supports Text and Image (requested: {})",
            other.as_str()
        ))),
    }
}

/// Async variant of `build_gemini_generate_payload` using non-blocking `tokio::fs::read`.
async fn build_gemini_generate_payload_async(
    cas: &CasStore,
    req: &GenerationRequest,
) -> Result<Value, CoreError> {
    let mut parts: Vec<Value> = Vec::new();
    for reference in req.reference_images.iter().take(6) {
        let path = cas.blob_path(&reference.sha256)?;
        let bytes = tokio::fs::read(&path).await?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        parts.push(json!({
            "inlineData": {
                "mimeType": reference.mime_type,
                "data": encoded
            }
        }));
    }
    Ok(finalize_gemini_payload(parts, req))
}

/// Builds the Gemini `generateContent` JSON request body, injecting any locked
/// character/location reference images as `inlineData` multimodal parts.
pub fn build_gemini_generate_payload(
    cas: &CasStore,
    req: &GenerationRequest,
) -> Result<Value, CoreError> {
    let mut parts: Vec<Value> = Vec::new();
    for reference in req.reference_images.iter().take(6) {
        let path = cas.blob_path(&reference.sha256)?;
        let bytes = std::fs::read(&path)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        parts.push(json!({
            "inlineData": {
                "mimeType": reference.mime_type,
                "data": encoded
            }
        }));
    }
    Ok(finalize_gemini_payload(parts, req))
}

fn finalize_gemini_payload(mut parts: Vec<Value>, req: &GenerationRequest) -> Value {
    let mut prompt = req.prompt.trim().to_string();
    if let Some(neg) = req
        .negative_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prompt.push_str(&format!("\nAvoid: {neg}"));
    }
    parts.push(json!({ "text": prompt }));

    let mut body = json!({
        "contents": [{ "parts": parts }]
    });

    match req.modality {
        Modality::Image => {
            body["generationConfig"] = json!({
                "responseModalities": ["TEXT", "IMAGE"]
            });
        }
        Modality::Speech | Modality::Music | Modality::Sfx => {
            body["generationConfig"] = json!({
                "responseModalities": ["AUDIO"]
            });
        }
        Modality::Text | Modality::Video => {}
    }
    body
}

/// Parses `/v1beta/models` response into categorized studio models.
pub fn parse_gemini_models_response(body: &Value) -> Vec<ProviderModelInfo> {
    let mut out = Vec::new();
    let Some(arr) = body.get("models").and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = raw_name.trim_start_matches("models/").to_string();
        let lower = id.to_ascii_lowercase();
        let methods: Vec<&str> = item
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let mut modalities = Vec::new();
        if lower.contains("image") || lower.contains("imagen") {
            modalities.push(Modality::Image);
        } else if lower.contains("veo") {
            modalities.push(Modality::Video);
        } else if lower.contains("tts") {
            modalities.push(Modality::Speech);
        } else if lower.contains("lyria") {
            modalities.push(Modality::Music);
        } else if methods.contains(&"generateContent") {
            modalities.push(Modality::Text);
        }
        if modalities.is_empty() {
            continue;
        }

        let display_name = item
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();

        out.push(ProviderModelInfo {
            id,
            display_name,
            modalities,
            description,
        });
    }
    out
}

/// Wraps raw 16-bit signed little-endian PCM audio bytes in a standard 44-byte RIFF WAV header.
pub fn wrap_pcm_s16le_to_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX - 36);
    let chunk_size = 36u32.saturating_add(data_len);

    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&chunk_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

fn format_gemini_error(status: u16, body: &Value) -> String {
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("Gemini API returned an error");
    if status == 429 && (msg.contains("limit: 0") || msg.contains("RESOURCE_EXHAUSTED")) {
        return format!(
            "Gemini quota limit reached (HTTP 429). Image/Video generation requires a billing-enabled Google AI Studio project, or switch to Built-in Demo mode for free offline generation. Details: {msg}"
        );
    }
    if status == 400 || status == 401 || status == 403 {
        return format!("Gemini authentication/request error (HTTP {status}): {msg}");
    }
    format!("Gemini HTTP {status}: {msg}")
}

pub fn sanitize_base_url(input: &str, default_url: &str) -> Result<String, CoreError> {
    let candidate = if input.trim().is_empty() {
        default_url
    } else {
        input.trim()
    };
    let parsed = reqwest::Url::parse(candidate)
        .map_err(|_| CoreError::InvalidInput("invalid provider base URL".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::InvalidInput(
            "provider base URL must start with http:// or https://".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::InvalidInput(
            "provider base URL must include a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::InvalidInput(
            "provider base URL must not contain embedded credentials".to_string(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CoreError::InvalidInput(
            "provider base URL must not contain query parameters or fragments".to_string(),
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn validate_gemini_model_id(model: &str) -> Result<(), CoreError> {
    if model.is_empty()
        || model.len() > 128
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || model.contains("..")
    {
        return Err(CoreError::InvalidInput(format!(
            "invalid Gemini model identifier: {model}"
        )));
    }
    Ok(())
}

fn validate_gemini_op_name(op_name: &str) -> Result<(), CoreError> {
    if op_name.is_empty()
        || op_name.starts_with('/')
        || op_name.contains("..")
        || !op_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(CoreError::Provider(
            "Gemini returned an invalid operation path".to_string(),
        ));
    }
    Ok(())
}

fn validate_google_download_uri(raw: &str) -> Result<reqwest::Url, CoreError> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|_| CoreError::Provider("Veo returned an invalid download URI".to_string()))?;
    if parsed.scheme() != "https" {
        return Err(CoreError::Provider(
            "Veo download URI must use https://".to_string(),
        ));
    }
    let host = parsed.host_str().unwrap_or("");
    let allowed = host.eq_ignore_ascii_case("generativelanguage.googleapis.com")
        || host.to_ascii_lowercase().ends_with(".googleapis.com")
        || host
            .to_ascii_lowercase()
            .ends_with(".googleusercontent.com");
    if !allowed {
        return Err(CoreError::Provider(format!(
            "refusing Veo download from untrusted host: {host}"
        )));
    }
    Ok(parsed)
}

fn parse_pcm_rate(mime: &str) -> Option<u32> {
    for part in mime.split(';').skip(1) {
        if let Some((k, v)) = part.split_once('=')
            && k.trim().eq_ignore_ascii_case("rate")
            && let Ok(rate) = v.trim().parse::<u32>()
            && (8_000..=192_000).contains(&rate)
        {
            return Some(rate);
        }
    }
    None
}

fn redact_secret(msg: &str, secret: Option<&str>) -> String {
    let mut cleaned = msg.to_string();
    if let Some(s) = secret.map(str::trim).filter(|s| s.len() >= 6) {
        cleaned = cleaned.replace(s, "[REDACTED]");
    }
    cleaned
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, CoreError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!("ReelMogulStudio/{}", crate::version()))
        .build()
        .map_err(|e| CoreError::Provider(format!("failed to create HTTP client: {e}")))
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn wraps_pcm_into_valid_wav_header() {
        let pcm = vec![0u8; 4800];
        let wav = wrap_pcm_s16le_to_wav(&pcm, 24_000, 1);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + pcm.len());
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(data_len, 4800);
    }

    #[test]
    fn estimates_costs_conservatively() {
        assert_eq!(
            estimate_generation_cost_cents("demo", "", Modality::Video, 5.0),
            0
        );
        assert_eq!(
            estimate_generation_cost_cents(
                "openai_compat",
                "http://127.0.0.1:11434/v1",
                Modality::Text,
                1.0
            ),
            0
        );
        assert_eq!(
            estimate_generation_cost_cents("gemini", "", Modality::Image, 1.0),
            4
        );
        assert_eq!(
            estimate_generation_cost_cents("gemini", "", Modality::Video, 4.0),
            60
        );
        // Veo enforces minimum 4s duration and handles NaN safely
        assert_eq!(
            estimate_generation_cost_cents("gemini", "", Modality::Video, 2.0),
            60
        );
        assert_eq!(
            estimate_generation_cost_cents("gemini", "", Modality::Video, f32::NAN),
            60
        );
        // Spoofed localhost domain must NOT be treated as free loopback
        assert!(!is_loopback_url("http://localhost.evil.com/v1"));
        assert!(!is_loopback_url("http://localhost@evil.com/v1"));
        assert!(is_loopback_url("http://127.0.0.1:11434/v1"));
        assert!(is_loopback_url("http://[::1]:11434/v1"));
        assert!(
            sanitize_base_url("http://user:pass@example.com/v1", "http://127.0.0.1/v1").is_err()
        );
        assert!(validate_gemini_model_id("../other").is_err());
        assert!(validate_gemini_model_id("gemini-3.5-flash").is_ok());
        assert!(
            validate_google_download_uri("http://generativelanguage.googleapis.com/x").is_err()
        );
        assert!(validate_google_download_uri("https://evil.example.com/x").is_err());
        assert!(
            validate_google_download_uri(
                "https://generativelanguage.googleapis.com/v1beta/files/1"
            )
            .is_ok()
        );
    }

    #[test]
    fn builds_multimodal_gemini_payload_with_reference_images() {
        let dir = TempDir::new().expect("temp dir");
        let cas = CasStore::open(dir.path()).expect("open cas");
        let stored = cas.ingest_bytes(b"fake-png-bytes").expect("ingest");

        let req = GenerationRequest {
            modality: Modality::Image,
            prompt: "Captain Mara standing on the bridge".to_string(),
            negative_prompt: Some("blurry".to_string()),
            reference_images: vec![ReferenceImageInput {
                sha256: stored.sha256,
                mime_type: "image/png".to_string(),
            }],
            width: None,
            height: None,
            duration_secs: None,
            color_hex: None,
            model_id: "gemini-3.1-flash-image".to_string(),
        };

        let payload = build_gemini_generate_payload(&cas, &req).expect("build payload");
        let parts = payload
            .pointer("/contents/0/parts")
            .and_then(Value::as_array)
            .expect("parts");
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0]
                .pointer("/inlineData/mimeType")
                .and_then(Value::as_str),
            Some("image/png")
        );
        assert!(
            parts[1]["text"]
                .as_str()
                .expect("prompt")
                .contains("Avoid: blurry")
        );
        assert_eq!(
            payload.pointer("/generationConfig/responseModalities/1"),
            Some(&json!("IMAGE"))
        );
    }

    #[test]
    fn parses_gemini_model_catalog_by_modality() {
        let sample = json!({
            "models": [
                {
                    "name": "models/gemini-3.5-flash-lite",
                    "displayName": "Gemini 3.5 Flash-Lite",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.1-flash-image",
                    "displayName": "Gemini 3.1 Flash Image",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.8-flash-tts",
                    "displayName": "Gemini 3.8 Flash TTS",
                    "supportedGenerationMethods": ["generateContent"]
                }
            ]
        });
        let parsed = parse_gemini_models_response(&sample);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].modalities, vec![Modality::Text]);
        assert_eq!(parsed[1].modalities, vec![Modality::Image]);
        assert_eq!(parsed[2].modalities, vec![Modality::Speech]);
    }

    #[tokio::test]
    async fn demo_provider_generates_text_image_video_and_audio() {
        let dir = TempDir::new().expect("temp dir");
        let cas = CasStore::open(dir.path()).expect("cas");
        let staging = dir.path().join("staging");

        for modality in [
            Modality::Text,
            Modality::Image,
            Modality::Video,
            Modality::Speech,
        ] {
            let req = GenerationRequest {
                modality,
                prompt: "Orbital lighthouse beam sweeping through fog".to_string(),
                negative_prompt: None,
                reference_images: Vec::new(),
                width: Some(320),
                height: Some(180),
                duration_secs: Some(1.0),
                color_hex: None,
                model_id: String::new(),
            };
            let out = execute_generation("demo", "", None, &cas, &staging, &req)
                .await
                .expect("demo generate");
            match (modality, out) {
                (Modality::Text, GeneratedOutput::Text { text, .. }) => {
                    assert!(text.contains("Orbital lighthouse"));
                }
                (_, GeneratedOutput::MediaBytes { bytes, .. }) => {
                    assert!(!bytes.is_empty());
                }
                _ => panic!("unexpected output variant"),
            }
        }
    }
}
