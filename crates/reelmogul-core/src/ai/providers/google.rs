// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Google Gemini Developer API adapter (AI Studio keys).
//!
//! Every current Google media model (Nano Banana images, Gemini Omni video,
//! Gemini TTS, Lyria music) and the Gemini text models are reached through the
//! **Interactions API** (`POST /v1beta/interactions`, `Api-Revision:
//! 2026-05-20`). Veo `predictLongRunning`, Imagen and Lyria RealTime are shut
//! down and deliberately not used. Google sells no sound-effect model.
//!
//! - Text, images, speech and music run synchronously with `store: false`.
//! - Video runs with `background: true, store: true` and returns a
//!   [`Submission::Pending`] keyed by the interaction id; [`poll`] re-reads the
//!   interaction. Video delivered as a Files API URI is fetched through the
//!   configured base URL only (never the host named in the URI), and a
//!   download redirect is followed *without* the key, to Google hosts only.
//! - Speech with more than two distinct speakers is rejected with
//!   `InvalidInput` (Google's multi-speaker TTS voices at most two); the engine
//!   splits such scenes into several requests.
//!
//! The key travels only in the `x-goog-api-key` header.

use serde_json::{Value, json};

use crate::CoreError;
use crate::ai::http::{decode_b64, ext_for_mime, extract_error_message, send, send_json};
use crate::ai::request::*;
use crate::ai::spec::{
    Capability, Lifecycle, ModelConstraints, ModelSpec, NativeAudio, Pricing, VoiceOption,
};

pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";

const PROVIDER: &str = "google";
const PROVIDER_NAME: &str = "Google";
const KEY_HEADER: &str = "x-goog-api-key";
const API_REVISION: &str = "2026-05-20";
const INTERACTIONS: &str = "v1beta/interactions";
/// Host that may appear in Files API URIs returned by the Interactions API.
const FILES_HOST: &str = "generativelanguage.googleapis.com";
const TTS_SAMPLE_RATE: u32 = 24_000;
const VIDEO_RETRY: std::time::Duration = std::time::Duration::from_secs(10);
const AUDIO_RETRY: std::time::Duration = std::time::Duration::from_secs(5);
/// Omni first/last-frame interpolation is limited to 10 s per turn.
const FIRST_LAST_MAX_S: f32 = 10.0;

/// Prebuilt Gemini TTS voices (identical for both TTS models).
const VOICES: [&str; 30] = [
    "Zephyr",
    "Puck",
    "Charon",
    "Kore",
    "Fenrir",
    "Leda",
    "Orus",
    "Aoede",
    "Callirrhoe",
    "Autonoe",
    "Enceladus",
    "Iapetus",
    "Umbriel",
    "Algieba",
    "Despina",
    "Erinome",
    "Algenib",
    "Rasalgethi",
    "Laomedeia",
    "Achernar",
    "Alnilam",
    "Schedar",
    "Gacrux",
    "Pulcherrima",
    "Achird",
    "Zubenelgenubi",
    "Vindemiatrix",
    "Sadachbia",
    "Sadaltager",
    "Sulafat",
];

/// Default voices for the first and second speaker when casting has none.
const DEFAULT_VOICES: [&str; 2] = ["Kore", "Puck"];

// ---------------------------------------------------------------------------
// Catalog
// ---------------------------------------------------------------------------

fn spec(
    id: &str,
    name: &str,
    caps: &[Capability],
    pricing: Pricing,
    lifecycle: Lifecycle,
    note: &str,
) -> ModelSpec {
    ModelSpec {
        capabilities: caps.to_vec(),
        pricing,
        lifecycle,
        note: note.to_string(),
        ..ModelSpec::new(PROVIDER, id, name)
    }
}

fn tokens(input_usd: f64, output_usd: f64) -> Pricing {
    Pricing::PerMillionTokens {
        input_usd,
        output_usd,
    }
}

fn deprecated(retires_at: Option<&str>) -> Lifecycle {
    Lifecycle::Deprecated {
        retires_at: retires_at.map(str::to_string),
    }
}

fn image_constraints(max_refs: u32) -> ModelConstraints {
    ModelConstraints {
        aspect_ratios: ["16:9", "9:16", "1:1", "4:3", "3:4"]
            .map(String::from)
            .to_vec(),
        resolutions: ["1K", "2K", "4K"].map(String::from).to_vec(),
        max_reference_images: max_refs,
        ..ModelConstraints::default()
    }
}

fn voice_options() -> Vec<VoiceOption> {
    VOICES
        .iter()
        .map(|v| VoiceOption {
            id: (*v).to_string(),
            label: (*v).to_string(),
            description: String::new(),
        })
        .collect()
}

/// Researched baseline catalog (2026-12).
pub fn catalog() -> Vec<ModelSpec> {
    use Capability as C;
    let text_caps = [
        C::TextWrite,
        C::TextStructured,
        C::VisionImage,
        C::VisionVideo,
    ];
    let image_caps = [C::ImageGenerate, C::ImageReference];
    let speech_caps = [C::Speech, C::SpeechStyle, C::SpeechMultiSpeaker];

    let mut out = vec![
        // Text
        spec(
            "gemini-4-carbon",
            "Gemini 4 Carbon",
            &text_caps,
            tokens(4.0, 20.0),
            Lifecycle::Active,
            "Google's strongest writer: screenplays, notes and visual review",
        ),
        spec(
            "gemini-4-neon",
            "Gemini 4 Neon",
            &text_caps,
            tokens(3.0, 15.0),
            Lifecycle::Active,
            "Strong writing and review for less",
        ),
        spec(
            "gemini-4-hydrogen",
            "Gemini 4 Hydrogen",
            &text_caps,
            tokens(1.5, 7.5),
            Lifecycle::Active,
            "Fast, capable everyday writing",
        ),
        spec(
            "gemini-3.5-flash-lite",
            "Gemini 3.5 Flash-Lite",
            &text_caps,
            tokens(0.3, 2.5),
            Lifecycle::Active,
            "Cheapest Gemini for quick structured tasks",
        ),
        spec(
            "gemini-4-argon",
            "Gemini 4 Argon",
            &text_caps,
            tokens(4.0, 20.0),
            deprecated(Some("2026-12-15")),
            "Deprecated: Google routes it to Gemini 4 Carbon from 2026-12-15",
        ),
        spec(
            "gemini-2.5-pro",
            "Gemini 2.5 Pro",
            &text_caps,
            tokens(1.25, 10.0),
            deprecated(None),
            "Deprecated; prefer Gemini 4 Carbon",
        ),
        spec(
            "gemini-2.5-flash",
            "Gemini 2.5 Flash",
            &text_caps,
            tokens(0.3, 2.5),
            deprecated(None),
            "Deprecated; prefer Gemini 4 Hydrogen",
        ),
    ];

    // Images
    for (id, name, caps, price, max_refs, lifecycle, note) in [
        (
            "gemini-nano-banana-3",
            "Nano Banana 3",
            &image_caps[..],
            Pricing::PerImage { usd: 0.0504 },
            14,
            Lifecycle::Active,
            "Reference-faithful stills with up to 14 references (2K default)",
        ),
        (
            "gemini-nano-banana-2.1",
            "Nano Banana 2.1",
            &image_caps[..],
            Pricing::PerImage { usd: 0.0504 },
            14,
            Lifecycle::Active,
            "Previous Nano Banana with up to 14 references",
        ),
        (
            "gemini-3.1-flash-lite-image",
            "Gemini 3.1 Flash-Lite Image",
            &[C::ImageGenerate][..],
            Pricing::PerImage { usd: 0.0336 },
            0,
            Lifecycle::Active,
            "Cheapest stills; weak with references",
        ),
        (
            "gemini-3-pro-image",
            "Nano Banana Pro",
            &image_caps[..],
            Pricing::PerImage { usd: 0.134 },
            14,
            Lifecycle::Active,
            "High-fidelity stills (6 object, 5 character, 3 style references)",
        ),
        (
            "gemini-3.1-flash-image",
            "Gemini 3.1 Flash Image",
            &image_caps[..],
            Pricing::Unknown,
            14,
            deprecated(None),
            "Deprecated; prefer Nano Banana 3",
        ),
        (
            "gemini-2.5-flash-image",
            "Gemini 2.5 Flash Image",
            &image_caps[..],
            Pricing::Unknown,
            3,
            deprecated(Some("2027-03-15")),
            "Deprecated; retires 2027-03-15",
        ),
    ] {
        out.push(ModelSpec {
            constraints: image_constraints(max_refs),
            ..spec(id, name, caps, price, lifecycle, note)
        });
    }

    // Video
    out.push(ModelSpec {
        native_audio: NativeAudio::Always,
        constraints: ModelConstraints {
            min_duration_s: Some(3.0),
            max_duration_s: Some(15.0),
            aspect_ratios: ["16:9", "9:16"].map(String::from).to_vec(),
            resolutions: ["360p", "720p", "1080p", "4k"].map(String::from).to_vec(),
            max_reference_images: 6,
            ..ModelConstraints::default()
        },
        ..spec(
            "gemini-omni-1.2-flash",
            "Gemini Omni 1.2 Flash",
            &[
                C::VideoText,
                C::VideoImage,
                C::VideoFirstLast,
                C::VideoReference,
                C::VideoNativeAudio,
                C::VideoLipSync,
            ],
            Pricing::PerSecond { usd: 0.07 },
            Lifecycle::Active,
            "Video with always-on synced sound and lip-synced dialogue, 3–15 s",
        )
    });

    // Speech
    for (id, name, out_usd, note) in [
        (
            "gemini-3.8-flash-tts",
            "Gemini 3.8 Flash TTS",
            9.0,
            "Directed voices, two speakers per scene",
        ),
        (
            "gemini-3.8-flash-lite-tts",
            "Gemini 3.8 Flash-Lite TTS",
            6.0,
            "Cheaper directed voices, two speakers per scene",
        ),
    ] {
        out.push(ModelSpec {
            constraints: ModelConstraints {
                voices: voice_options(),
                ..ModelConstraints::default()
            },
            ..spec(
                id,
                name,
                &speech_caps,
                tokens(0.5, out_usd),
                Lifecycle::Active,
                note,
            )
        });
    }

    // Music
    out.push(spec(
        "lyria-3.5",
        "Lyria 3.5",
        &[C::Music],
        Pricing::PerItem { usd: 0.08 },
        Lifecycle::Active,
        "Full songs or instrumentals, 44.1 kHz stereo",
    ));
    out.push(ModelSpec {
        constraints: ModelConstraints {
            durations_s: vec![30.0],
            ..ModelConstraints::default()
        },
        ..spec(
            "lyria-3-clip-preview",
            "Lyria 3 Clip (preview)",
            &[C::Music],
            Pricing::PerItem { usd: 0.04 },
            Lifecycle::Preview,
            "Fixed 30-second music clips",
        )
    });
    out
}

// ---------------------------------------------------------------------------
// Transport helpers
// ---------------------------------------------------------------------------

fn upstream(msg: impl Into<String>) -> CoreError {
    ProviderFailure::new(ProviderFailureKind::Upstream, msg).into()
}

/// Ids we interpolate into URL paths: conservative charset, no traversal.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !id.contains("..")
        && id != "."
}

/// Google answers a bad key with `400 INVALID_ARGUMENT "API key not valid"`,
/// which the shared classifier would call a bad request; it is an auth problem.
fn fix_key_error(e: CoreError) -> CoreError {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    if failure_kind_of(&msg) == Some(ProviderFailureKind::BadRequest)
        && (lower.contains("api key not valid") || lower.contains("api_key_invalid"))
    {
        let detail = msg.split_once("] ").map_or(msg.as_str(), |(_, d)| d);
        return ProviderFailure::new(ProviderFailureKind::Auth, detail).into();
    }
    e
}

/// Sends a JSON request, remapping Google's invalid-key 400 to `Auth`.
async fn google_json(ctx: &ProviderCtx, req: reqwest::RequestBuilder) -> Result<Value, CoreError> {
    send_json(ctx, req).await.map_err(fix_key_error)
}

/// POST /v1beta/interactions.
async fn create_interaction(ctx: &ProviderCtx, body: &Value) -> Result<Value, CoreError> {
    let key = ctx.require_key(PROVIDER_NAME)?;
    let req = ctx
        .http
        .post(ctx.url(INTERACTIONS))
        .header(KEY_HEADER, key)
        .header("Api-Revision", API_REVISION)
        .json(body);
    google_json(ctx, req).await
}

/// GET /v1beta/interactions/{id}.
async fn get_interaction(ctx: &ProviderCtx, id: &str) -> Result<Value, CoreError> {
    let key = ctx.require_key(PROVIDER_NAME)?;
    if !safe_id(id) {
        return Err(upstream("Google returned an invalid interaction id"));
    }
    let req = ctx
        .http
        .get(ctx.url(&format!("{INTERACTIONS}/{id}")))
        .header(KEY_HEADER, key)
        .header("Api-Revision", API_REVISION);
    google_json(ctx, req).await
}

fn status_of(resp: &Value) -> &str {
    resp.get("status").and_then(Value::as_str).unwrap_or("")
}

/// Content items of `kind` across all `model_output` steps, in order.
fn output_items<'a>(resp: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
    resp.get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("model_output"))
        .filter_map(|s| s.get("content").and_then(Value::as_array))
        .flatten()
        .filter(move |c| c.get("type").and_then(Value::as_str) == Some(kind))
}

/// Last output item of `kind` (the final answer when a model iterates).
fn last_output<'a>(resp: &'a Value, kind: &'a str) -> Option<&'a Value> {
    output_items(resp, kind).last()
}

/// Classified failure for an interaction that ended `failed`, `cancelled`,
/// `incomplete` … from its `errors[]`.
fn interaction_failure(ctx: &ProviderCtx, resp: &Value) -> ProviderFailure {
    let status = status_of(resp);
    let errors: Vec<&Value> = resp
        .get("errors")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let messages: Vec<String> = errors
        .iter()
        .filter_map(|e| {
            e.get("message")
                .and_then(Value::as_str)
                .or_else(|| e.as_str())
                .map(str::to_string)
        })
        .filter(|m| !m.trim().is_empty())
        .collect();
    let codes: Vec<&str> = errors
        .iter()
        .filter_map(|e| e.get("code").and_then(Value::as_str))
        .collect();
    let probe = format!("{} {}", codes.join(" "), messages.join(" ")).to_ascii_lowercase();
    // Reuse the shared keyword rules (billing, safety, verification) first.
    // A 4xx status is keyword-classified; `BadRequest` means nothing matched.
    let keyword = ProviderFailure::from_http(400, &probe).kind;
    let kind = if keyword != ProviderFailureKind::BadRequest {
        keyword
    } else if probe.contains("permission") || probe.contains("unauthenticated") {
        ProviderFailureKind::Auth
    } else if probe.contains("rate") || probe.contains("exhausted") {
        ProviderFailureKind::RateLimit
    } else if probe.contains("not_found") || probe.contains("not found") {
        ProviderFailureKind::ModelUnavailable
    } else if probe.contains("invalid") {
        ProviderFailureKind::BadRequest
    } else {
        ProviderFailureKind::Upstream
    };
    let detail = if messages.is_empty() {
        String::new()
    } else {
        format!(": {}", messages.join("; "))
    };
    let status = if status.is_empty() { "unknown" } else { status };
    ProviderFailure::new(
        kind,
        ctx.redact(&format!(
            "Google generation ended with status {status}{detail}"
        )),
    )
}

/// Outcome of reading a (possibly unfinished) interaction.
enum Progress {
    Running,
    Completed,
    Failed(ProviderFailure),
}

/// `kind` is the expected output item type ("text", "image", "video", …).
fn progress_of(ctx: &ProviderCtx, resp: &Value, kind: &str) -> Progress {
    match status_of(resp) {
        "completed" => Progress::Completed,
        // No status (some sync responses) but output present: treat as done.
        // A background video job with steps but no video item yet is still
        // running, not a completed job missing its output.
        "" if resp.get("steps").is_some()
            && (kind != "video" || last_output(resp, kind).is_some()) =>
        {
            Progress::Completed
        }
        "in_progress" | "" => Progress::Running,
        "requires_action" | "requires_continuation" => Progress::Failed(ProviderFailure::new(
            ProviderFailureKind::BadRequest,
            format!(
                "Google asked for a follow-up action ({}) the studio does not support",
                status_of(resp)
            ),
        )),
        _ => Progress::Failed(interaction_failure(ctx, resp)),
    }
}

fn usage_of(resp: &Value) -> Usage {
    let n = |k: &str| {
        resp.pointer(&format!("/usage/{k}"))
            .and_then(Value::as_u64)
            .map_or(0, |v| u32::try_from(v).unwrap_or(u32::MAX))
    };
    Usage {
        input_tokens: n("total_input_tokens"),
        output_tokens: n("total_output_tokens"),
    }
}

fn image_item(img: &ImageInput) -> Value {
    json!({"type": "image", "mime_type": img.mime_type, "data": img.base64()})
}

fn avoid_clause(neg: Option<&String>) -> Option<String> {
    neg.map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .map(|n| format!("Avoid: {n}."))
}

fn join_nonempty(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Verify / discovery
// ---------------------------------------------------------------------------

fn not_ok(message: String, failure: Option<ProviderFailureKind>) -> VerifyResult {
    VerifyResult {
        ok: false,
        message,
        models: Vec::new(),
        failure,
    }
}

async fn list_model_ids(ctx: &ProviderCtx, key: &str) -> Result<Vec<String>, CoreError> {
    let mut ids = Vec::new();
    let mut token: Option<String> = None;
    // Bounded: at most 1000 models per page, a handful of pages in practice.
    for _ in 0..10 {
        let mut url = reqwest::Url::parse(&ctx.url("v1beta/models"))
            .map_err(|e| CoreError::InvalidInput(format!("invalid Google base URL: {e}")))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("pageSize", "1000");
            if let Some(t) = &token {
                q.append_pair("pageToken", t);
            }
        }
        let body = google_json(ctx, ctx.http.get(url).header(KEY_HEADER, key)).await?;
        ids.extend(
            body.get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|m| m.get("name").and_then(Value::as_str))
                .map(|n| n.strip_prefix("models/").unwrap_or(n).to_string()),
        );
        token = body
            .get("nextPageToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        if token.is_none() {
            break;
        }
    }
    Ok(ids)
}

/// Checks the key against the model listing and returns the catalog models
/// this key can see. The listing carries no billing information, so the
/// message reminds the user that media models need billing.
pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    let key = match ctx.require_key(PROVIDER_NAME) {
        Ok(k) => k,
        Err(_) => {
            return Ok(not_ok(
                "Paste a Google AI Studio API key to connect.".to_string(),
                Some(ProviderFailureKind::Auth),
            ));
        }
    };
    let listed = match list_model_ids(ctx, key).await {
        Ok(ids) => ids,
        Err(e) => {
            let msg = ctx.redact(&e.to_string());
            let kind = failure_kind_of(&msg);
            let message = match kind {
                Some(ProviderFailureKind::Auth) => format!(
                    "Google rejected this API key. Create a new key in Google AI Studio. ({msg})"
                ),
                Some(ProviderFailureKind::Network) => {
                    format!("Could not reach Google. Check your internet connection. ({msg})")
                }
                _ => format!("Google could not list models for this key. ({msg})"),
            };
            return Ok(not_ok(message, kind));
        }
    };
    let (models, missing): (Vec<ModelSpec>, Vec<ModelSpec>) = catalog()
        .into_iter()
        .filter(|m| m.lifecycle.is_callable())
        .partition(|m| listed.contains(&m.model_id));
    let mut message = format!(
        "Connected — {} models available. Images, video and music need billing enabled.",
        models.len()
    );
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|m| m.display_name.as_str()).collect();
        message.push_str(&format!(" Not offered to this key: {}.", names.join(", ")));
    }
    Ok(VerifyResult {
        ok: true,
        message,
        models,
        failure: None,
    })
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let mut input: Vec<Value> = req.images.iter().map(image_item).collect();
    input.push(json!({"type": "text", "text": req.prompt}));
    let mut body = json!({
        "model": spec.model_id,
        "input": input,
        "store": false,
    });
    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        body["system_instruction"] = json!(sys);
    }
    if req.max_output_tokens > 0 {
        body["generation_config"] = json!({"max_output_tokens": req.max_output_tokens});
    }
    if let Some(schema) = &req.json_schema {
        body["response_format"] = json!({
            "type": "text",
            "mime_type": "application/json",
            "schema": schema,
        });
    }
    let resp = create_interaction(ctx, &body).await?;
    if let Progress::Failed(f) = progress_of(ctx, &resp, "text") {
        return Err(f.into());
    }
    let text = last_text(&resp).ok_or_else(|| upstream("Google response had no text output"))?;
    Ok(TextOutput {
        text,
        model: resp
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&spec.model_id)
            .to_string(),
        usage: usage_of(&resp),
        cost_usd: None,
    })
}

/// Text of the last `model_output` step that has any (a step may split its
/// answer across several text items).
fn last_text(resp: &Value) -> Option<String> {
    resp.get("steps")?
        .as_array()?
        .iter()
        .rev()
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("model_output"))
        .find_map(|s| {
            let parts: Vec<&str> = s
                .get("content")?
                .as_array()?
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|c| c.get("text").and_then(Value::as_str))
                .collect();
            (!parts.is_empty()).then(|| parts.concat())
        })
}

// ---------------------------------------------------------------------------
// Image
// ---------------------------------------------------------------------------

/// Maps the studio's long-edge request to Google's size tiers.
fn image_size(long_edge_px: u32) -> &'static str {
    match long_edge_px {
        0 => "2K",
        1..=1024 => "1K",
        1025..=2048 => "2K",
        _ => "4K",
    }
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    let max_refs = spec.constraints.max_reference_images as usize;
    let refs = &req.references[..req.references.len().min(max_refs)];
    let prompt = join_nonempty(&[
        req.prompt.clone(),
        reference_legend(refs, 1),
        avoid_clause(req.negative_prompt.as_ref()).unwrap_or_default(),
    ]);
    let mut input = vec![json!({"type": "text", "text": prompt})];
    input.extend(refs.iter().map(image_item));
    let mut format = json!({
        "type": "image",
        "mime_type": "image/png",
        "image_size": image_size(req.long_edge_px),
    });
    if !req.aspect_ratio.trim().is_empty() {
        format["aspect_ratio"] = json!(spec.fit_aspect(req.aspect_ratio.trim()));
    }
    let body = json!({
        "model": spec.model_id,
        "input": input,
        "response_format": format,
        "store": false,
    });
    let resp = create_interaction(ctx, &body).await?;
    if let Progress::Failed(f) = progress_of(ctx, &resp, "image") {
        return Err(f.into());
    }
    let item = last_output(&resp, "image")
        .ok_or_else(|| upstream("Google response had no image output"))?;
    let data = item
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream("Google image output had no inline data"))?;
    let bytes = decode_b64(data)?;
    let mime = item
        .get("mime_type")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| sniff_image_mime(&bytes).to_string());
    Ok(MediaOutput {
        ext: ext_for_mime(&mime).to_string(),
        mime_type: mime,
        bytes,
        model: spec.model_id.clone(),
        cost_usd: None,
    })
}

fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        "image/png"
    }
}

// ---------------------------------------------------------------------------
// Video
// ---------------------------------------------------------------------------

/// Builds the Omni request body (exposed for tests).
fn video_body(spec: &ModelSpec, req: &VideoRequest) -> Value {
    let max_refs = if spec.constraints.max_reference_images == 0 {
        6
    } else {
        spec.constraints.max_reference_images as usize
    };
    let refs = &req.references[..req.references.len().min(max_refs)];

    let mut input = Vec::new();
    let mut frame_notes = Vec::new();
    if let Some(start) = &req.start_frame {
        input.push(image_item(start));
        frame_notes.push(format!("Image {} is the opening frame.", input.len()));
    }
    if let Some(end) = &req.end_frame {
        input.push(image_item(end));
        frame_notes.push(format!("Image {} is the final frame.", input.len()));
    }
    let legend = reference_legend(refs, input.len() + 1);
    input.extend(refs.iter().map(image_item));

    let mut parts = vec![req.prompt.clone()];
    parts.extend(frame_notes);
    parts.push(legend);
    parts.push(req.audio.prompt_clause());
    parts.push(avoid_clause(req.negative_prompt.as_ref()).unwrap_or_default());
    input.push(json!({"type": "text", "text": join_nonempty(&parts)}));

    let mut duration = spec.fit_duration(req.duration_s);
    if req.end_frame.is_some() {
        duration = duration.min(FIRST_LAST_MAX_S);
    }
    let duration = duration.round().clamp(1.0, 60.0) as u32;

    let aspect = if req.aspect_ratio.trim().is_empty() {
        "16:9".to_string()
    } else {
        spec.fit_aspect(req.aspect_ratio.trim())
    };
    let resolution = spec
        .constraints
        .resolutions
        .iter()
        .find(|r| r.eq_ignore_ascii_case(req.resolution.trim()))
        .cloned()
        .unwrap_or_else(|| "720p".to_string());

    let mut body = json!({
        "model": spec.model_id,
        "input": input,
        "response_format": {
            "type": "video",
            "aspect_ratio": aspect,
            "resolution": resolution,
            "duration": format!("{duration}s"),
            "delivery": "uri",
        },
        "background": true,
        "store": true,
    });
    // The task enum has no first+last or mixed value; Google advises leaving
    // it out when unsure, so it is only set for the unambiguous shapes.
    let task = match (
        req.start_frame.is_some(),
        req.end_frame.is_some(),
        refs.is_empty(),
    ) {
        (false, false, true) => Some("text_to_video"),
        (true, false, true) => Some("image_to_video"),
        (false, false, false) => Some("reference_to_video"),
        _ => None,
    };
    if let Some(task) = task {
        body["generation_config"] = json!({"video_config": {"task": task}});
    }
    body
}

fn job(spec_model: &str, id: &str, kind: &str) -> RemoteJob {
    RemoteJob {
        provider_id: PROVIDER.to_string(),
        model_id: spec_model.to_string(),
        remote_id: id.to_string(),
        state: json!({"kind": kind}),
    }
}

/// Turns a create response into a submission: done now, failed, or pending.
async fn submission(
    ctx: &ProviderCtx,
    model: &str,
    kind: &str,
    resp: &Value,
) -> Result<Submission, CoreError> {
    let id = resp.get("id").and_then(Value::as_str).unwrap_or("");
    match progress_of(ctx, resp, kind) {
        Progress::Failed(f) => Err(f.into()),
        Progress::Completed => match extract_media(ctx, resp, kind, model).await {
            Ok(Some(out)) => Ok(Submission::Done(out)),
            // Output is a file still processing: poll it later.
            Ok(None) if safe_id(id) => Ok(Submission::Pending(job(model, id, kind))),
            Ok(None) => Err(upstream("Google output is still processing but has no id")),
            // The work is done and paid for; a transient download failure must
            // not orphan it. Hand it to the poller, which re-reads and fetches.
            // Only video interactions are stored (`store: true`) and so can be
            // re-read; synchronous audio runs with `store: false`.
            Err(e)
                if kind == "video"
                    && safe_id(id)
                    && failure_kind_of(&e.to_string()).is_some_and(|k| k.retryable()) =>
            {
                Ok(Submission::Pending(job(model, id, kind)))
            }
            Err(e) => Err(e),
        },
        Progress::Running if safe_id(id) => Ok(Submission::Pending(job(model, id, kind))),
        Progress::Running => Err(upstream(
            "Google accepted the request but returned no interaction id",
        )),
    }
}

pub async fn video(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Submission, CoreError> {
    let body = video_body(spec, req);
    let resp = create_interaction(ctx, &body).await?;
    submission(ctx, &spec.model_id, "video", &resp).await
}

/// Polls an interaction started by [`video`] (or any other background job).
pub async fn poll(ctx: &ProviderCtx, job: &RemoteJob) -> Result<PollResult, CoreError> {
    let kind = job
        .state
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("video");
    let retry_after = if kind == "video" {
        VIDEO_RETRY
    } else {
        AUDIO_RETRY
    };
    let resp = get_interaction(ctx, &job.remote_id).await?;
    match progress_of(ctx, &resp, kind) {
        Progress::Running => Ok(PollResult::Pending {
            progress: None,
            retry_after,
        }),
        Progress::Failed(failure) => Ok(PollResult::Failed { failure }),
        Progress::Completed => {
            // A malformed result will never get better: fail, don't retry.
            if let Err(failure) = check_output(&resp, kind) {
                return Ok(PollResult::Failed { failure });
            }
            match extract_media(ctx, &resp, kind, &job.model_id).await {
                Ok(Some(out)) => Ok(PollResult::Done(out)),
                Ok(None) => Ok(PollResult::Pending {
                    progress: Some(1.0),
                    retry_after,
                }),
                Err(e) => {
                    let msg = e.to_string();
                    match failure_kind_of(&msg) {
                        // Transient (network, 5xx, rate limit): let the poller retry.
                        Some(k) if k.retryable() => Err(e),
                        Some(kind) => Ok(PollResult::Failed {
                            failure: ProviderFailure::new(
                                kind,
                                msg.split_once("] ").map_or(msg.as_str(), |(_, d)| d),
                            ),
                        }),
                        None => Err(e),
                    }
                }
            }
        }
    }
}

/// Validates that a completed interaction carries usable `kind` output
/// (inline data, or a Files API URI on Google's host).
fn check_output(resp: &Value, kind: &str) -> Result<(), ProviderFailure> {
    let fail = |msg: String| ProviderFailure::new(ProviderFailureKind::Upstream, msg);
    let item = last_output(resp, kind)
        .ok_or_else(|| fail(format!("Google finished without a {kind} output")))?;
    if item.get("data").and_then(Value::as_str).is_some() {
        return Ok(());
    }
    let uri = item
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| fail(format!("Google {kind} output had neither data nor uri")))?;
    file_id_from_uri_checked(uri).map(|_| ()).map_err(fail)
}

/// Media of `kind` ("video" / "audio") from a completed interaction: inline
/// data, or a Files API URI (fetched once the file is ACTIVE). `Ok(None)`
/// means the file is still processing.
async fn extract_media(
    ctx: &ProviderCtx,
    resp: &Value,
    kind: &str,
    model: &str,
) -> Result<Option<MediaOutput>, CoreError> {
    let item = last_output(resp, kind)
        .ok_or_else(|| upstream(format!("Google finished without a {kind} output")))?;
    let item_mime = item.get("mime_type").and_then(Value::as_str);
    let (bytes, mime) = if let Some(data) = item.get("data").and_then(Value::as_str) {
        (decode_b64(data)?, item_mime.map(str::to_string))
    } else if let Some(uri) = item.get("uri").and_then(Value::as_str) {
        match fetch_file(ctx, uri).await? {
            Some((bytes, file_mime)) => (bytes, item_mime.map(str::to_string).or(file_mime)),
            None => return Ok(None),
        }
    } else {
        return Err(upstream(format!(
            "Google {kind} output had neither data nor uri"
        )));
    };
    let out = if kind == "audio" {
        let rate = item
            .get("sample_rate")
            .and_then(Value::as_u64)
            .and_then(|r| u32::try_from(r).ok());
        let channels = item
            .get("channels")
            .and_then(Value::as_u64)
            .and_then(|c| u16::try_from(c).ok());
        normalize_audio(bytes, mime.as_deref(), rate, channels, model)
    } else {
        let mime = mime.unwrap_or_else(|| "video/mp4".to_string());
        MediaOutput {
            ext: ext_for_mime(&mime).to_string(),
            mime_type: mime,
            bytes,
            model: model.to_string(),
            cost_usd: None,
        }
    };
    Ok(Some(out))
}

/// Extracts the Files API id from a URI the Interactions API returned.
/// Only `https://generativelanguage.googleapis.com/<ver>/files/<id>[:download]`
/// or a bare `files/<id>` resource name are accepted.
fn file_id_from_uri(uri: &str) -> Result<String, CoreError> {
    file_id_from_uri_checked(uri).map_err(upstream)
}

fn file_id_from_uri_checked(uri: &str) -> Result<String, String> {
    let uri = uri.trim();
    let path = if let Some(rest) = uri.strip_prefix("files/") {
        format!("/v1beta/files/{rest}")
    } else {
        let url = reqwest::Url::parse(uri)
            .map_err(|_| "Google returned an invalid file URI".to_string())?;
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        if url.scheme() != "https" || host != FILES_HOST {
            return Err(format!(
                "refusing Google file URI on unexpected host: {host}"
            ));
        }
        url.path().to_string()
    };
    let mut segs = path.trim_start_matches('/').split('/');
    let (_ver, files, id, extra) = (segs.next(), segs.next(), segs.next(), segs.next());
    let id = id.map(|s| s.split(':').next().unwrap_or(""));
    match (files, id, extra) {
        (Some("files"), Some(id), None) if safe_id(id) => Ok(id.to_string()),
        _ => Err("Google returned an unrecognized file URI".to_string()),
    }
}

/// Waits for a Files API file to be ACTIVE and downloads it through the
/// configured base URL. `Ok(None)` = still processing.
async fn fetch_file(
    ctx: &ProviderCtx,
    uri: &str,
) -> Result<Option<(Vec<u8>, Option<String>)>, CoreError> {
    let key = ctx.require_key(PROVIDER_NAME)?;
    let id = file_id_from_uri(uri)?;
    let meta = google_json(
        ctx,
        ctx.http
            .get(ctx.url(&format!("v1beta/files/{id}")))
            .header(KEY_HEADER, key),
    )
    .await?;
    let meta = meta.get("file").unwrap_or(&meta);
    match meta
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("ACTIVE")
    {
        "ACTIVE" => {}
        "FAILED" => {
            let why = meta
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("file processing failed");
            return Err(upstream(ctx.redact(&format!("Google file {id}: {why}"))));
        }
        _ => return Ok(None),
    }
    let mime = meta
        .get("mimeType")
        .or_else(|| meta.get("mime_type"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let bytes = download(
        ctx,
        key,
        &ctx.url(&format!("v1beta/files/{id}:download?alt=media")),
    )
    .await?;
    Ok(Some((bytes, mime)))
}

/// Redirect targets allowed for a keyless media download: https on port 443
/// to Google's storage hosts only (`storage.googleapis.com`,
/// `*.googleusercontent.com`), with no credentials in the URL.
fn redirect_target(location: &str) -> Result<reqwest::Url, CoreError> {
    let url = reqwest::Url::parse(location.trim())
        .map_err(|_| upstream("Google download redirect had an invalid Location"))?;
    // `domain()` is `None` for IP literals.
    let host = url.domain().unwrap_or("").to_ascii_lowercase();
    let google = host == "storage.googleapis.com" || host.ends_with(".googleusercontent.com");
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || !google
    {
        return Err(upstream(format!(
            "refusing Google download redirect to untrusted host: {host}"
        )));
    }
    Ok(url)
}

/// Downloads media with the key. The shared client never follows redirects;
/// a redirect (e.g. to a signed storage URL) is followed once, without the key.
async fn download(ctx: &ProviderCtx, key: &str, url: &str) -> Result<Vec<u8>, CoreError> {
    let resp = ctx
        .http
        .get(url)
        .header(KEY_HEADER, key)
        .send()
        .await
        .map_err(|e| {
            CoreError::from(ProviderFailure::new(
                if e.is_timeout() {
                    ProviderFailureKind::Upstream
                } else {
                    ProviderFailureKind::Network
                },
                ctx.redact(&format!("could not download from Google: {e}")),
            ))
        })?;
    let status = resp.status();
    if status.is_redirection() {
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| upstream("Google download redirect had no Location"))?
            .to_string();
        let target = redirect_target(&location)?;
        // No key on the redirected request.
        return Ok(send(ctx, ctx.http.get(target)).await?.bytes);
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| upstream(ctx.redact(&format!("Google download failed: {e}"))))?
        .to_vec();
    if status.is_success() {
        Ok(bytes)
    } else {
        let msg = ctx.redact(&extract_error_message(&bytes));
        let mut f = ProviderFailure::from_http(status.as_u16(), &msg);
        f.message = ctx.redact(&f.message);
        Err(f.into())
    }
}

// ---------------------------------------------------------------------------
// Audio helpers
// ---------------------------------------------------------------------------

/// Wraps raw 16-bit little-endian PCM in a WAV (RIFF) header.
/// Untrusted `channels` / `sample_rate` are clamped to sane ranges.
fn pcm_to_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let channels = channels.clamp(1, 8);
    let sample_rate = sample_rate.clamp(8_000, 192_000);
    let bits: u16 = 16;
    let block_align = channels.saturating_mul(bits / 8);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// `rate=` parameter of an `audio/l16;rate=24000` style MIME type.
fn mime_rate(mime: &str) -> Option<u32> {
    mime.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k.trim().eq_ignore_ascii_case("rate")).then(|| v.trim().parse().ok())?
    })
}

/// Normalizes provider audio: WAV/MP3/other containers pass through
/// (sniffed when unlabeled); headerless PCM is wrapped as WAV.
fn normalize_audio(
    bytes: Vec<u8>,
    mime: Option<&str>,
    rate: Option<u32>,
    channels: Option<u16>,
    model: &str,
) -> MediaOutput {
    let lower = mime.unwrap_or("").to_ascii_lowercase();
    let is_pcm = lower.contains("l16") || lower.contains("pcm");
    let (bytes, mime) = if bytes.starts_with(b"RIFF") {
        (bytes, "audio/wav".to_string())
    } else if is_pcm {
        let rate = mime_rate(&lower).or(rate).unwrap_or(TTS_SAMPLE_RATE);
        (
            pcm_to_wav(&bytes, rate, channels.unwrap_or(1)),
            "audio/wav".to_string(),
        )
    } else if !lower.is_empty() {
        (bytes, lower)
    } else if bytes.starts_with(b"ID3") || bytes.first() == Some(&0xFF) {
        (bytes, "audio/mpeg".to_string())
    } else {
        (bytes, "application/octet-stream".to_string())
    };
    MediaOutput {
        ext: ext_for_mime(&mime).to_string(),
        mime_type: mime,
        bytes,
        model: model.to_string(),
        cost_usd: None,
    }
}

// ---------------------------------------------------------------------------
// Speech
// ---------------------------------------------------------------------------

/// Canonical Google voice name for a cast voice id. No cast voice is `None`
/// (the default voice speaks); a voice Google does not have is an error, so
/// a line is never spoken in someone else's voice.
fn known_voice(id: Option<&str>) -> Result<Option<&'static str>, CoreError> {
    let Some(id) = id.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    VOICES
        .iter()
        .copied()
        .find(|v| v.eq_ignore_ascii_case(id))
        .map(Some)
        .ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "Google has no voice called \"{id}\". Cast a voice this model offers."
            ))
        })
}

fn speaker_name(line: &SpeechLine) -> String {
    let s = line.speaker.trim();
    if s.is_empty() {
        "Narrator".to_string()
    } else {
        s.to_string()
    }
}

/// Builds the TTS request body (exposed for tests).
fn speech_body(spec: &ModelSpec, req: &SpeechRequest) -> Result<Value, CoreError> {
    let lines: Vec<&SpeechLine> = req
        .lines
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .collect();
    // Distinct speakers in order of appearance, each with a voice.
    let mut speakers: Vec<(String, Option<&'static str>)> = Vec::new();
    for l in &lines {
        let name = speaker_name(l);
        let voice = known_voice(l.voice_id.as_deref())?;
        match speakers.iter_mut().find(|(n, _)| *n == name) {
            Some((_, v)) => *v = v.or(voice),
            None => speakers.push((name, voice)),
        }
    }
    if speakers.len() > 2 {
        return Err(CoreError::InvalidInput(format!(
            "Google speech voices at most 2 speakers per request; this one has {} ({}). \
             Split the scene into smaller requests.",
            speakers.len(),
            speakers
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    // Fill missing voices with defaults not already taken.
    let taken: Vec<&str> = speakers.iter().filter_map(|(_, v)| *v).collect();
    let mut spare = DEFAULT_VOICES
        .iter()
        .copied()
        .chain(VOICES.iter().copied())
        .filter(|v| !taken.contains(v));
    let speakers: Vec<(String, &str)> = speakers
        .into_iter()
        .map(|(n, v)| (n, v.or_else(|| spare.next()).unwrap_or("Kore")))
        .collect();

    let multi = speakers.len() == 2;
    let styled = spec.has(Capability::SpeechStyle);
    let content: Vec<Value> = lines
        .iter()
        .map(|l| {
            let mut meta = serde_json::Map::new();
            if multi {
                meta.insert("speaker".into(), json!(speaker_name(l)));
            }
            if styled && !l.style.trim().is_empty() {
                meta.insert("style".into(), json!(l.style.trim()));
            }
            let mut item = json!({"type": "text", "text": l.text.trim()});
            if !meta.is_empty() {
                meta.insert("type".into(), json!("speech_metadata"));
                item["annotations"] = json!([Value::Object(meta)]);
            }
            item
        })
        .collect();
    let speech_config = if multi {
        json!({"speakers": speakers
            .iter()
            .map(|(n, v)| json!({"speaker": n, "voice": v}))
            .collect::<Vec<_>>()})
    } else {
        json!([{"voice": speakers.first().map_or("Kore", |(_, v)| *v)}])
    };
    Ok(json!({
        "model": spec.model_id,
        "input": [{"type": "user_input", "content": content}],
        "generation_config": {"speech_config": speech_config},
        "response_format": {
            "type": "audio",
            "mime_type": "audio/wav",
            "sample_rate": TTS_SAMPLE_RATE,
        },
        "store": false,
    }))
}

pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    let body = speech_body(spec, req)?;
    let resp = create_interaction(ctx, &body).await?;
    submission(ctx, &spec.model_id, "audio", &resp).await
}

// ---------------------------------------------------------------------------
// Music
// ---------------------------------------------------------------------------

/// Builds the Lyria request body (exposed for tests). Lyria has no duration
/// or lyrics fields; both go in the prompt.
fn music_body(spec: &ModelSpec, req: &MusicRequest) -> Value {
    let fixed_length = !spec.constraints.durations_s.is_empty();
    let mut parts = vec![req.prompt.trim().to_string()];
    if !fixed_length && req.duration_s.is_finite() && req.duration_s > 0.0 {
        parts.push(format!(
            "Length: about {} seconds.",
            req.duration_s.round() as u32
        ));
    }
    let lyrics = req
        .lyrics
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    if req.instrumental {
        parts.push("Instrumental only, no vocals.".to_string());
    } else if let Some(l) = lyrics {
        parts.push(format!("Lyrics:\n{l}"));
    }
    let mut body = json!({
        "model": spec.model_id,
        "input": join_nonempty(&parts),
        "store": false,
    });
    body["response_format"] = if fixed_length {
        // Clip model: MP3 only.
        json!({"type": "audio"})
    } else {
        json!({"type": "audio", "mime_type": "audio/wav"})
    };
    body
}

pub async fn music(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &MusicRequest,
) -> Result<Submission, CoreError> {
    let body = music_body(spec, req);
    let resp = create_interaction(ctx, &body).await?;
    submission(ctx, &spec.model_id, "audio", &resp).await
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute, RecordedRequest};

    const KEY: &str = "AIzaSyTestKey123456";

    fn ctx(base: &str) -> ProviderCtx {
        ProviderCtx {
            provider_id: "google".into(),
            base_url: base.to_string(),
            api_key: Some(KEY.into()),
            http: reqwest::Client::new(),
        }
    }

    fn model(id: &str) -> ModelSpec {
        catalog()
            .into_iter()
            .find(|m| m.model_id == id)
            .unwrap_or_else(|| panic!("{id} in catalog"))
    }

    fn img(role: RefRole, label: &str, byte: u8) -> ImageInput {
        ImageInput {
            mime_type: "image/png".into(),
            bytes: Arc::new(vec![byte]),
            role,
            label: label.into(),
        }
    }

    fn b64(bytes: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn interaction(id: &str, status: &str, content: Value) -> Value {
        json!({
            "id": id,
            "object": "interaction",
            "status": status,
            "model": "x",
            "steps": [
                {"type": "user_input", "content": [{"type": "text", "text": "echo"}]},
                {"type": "model_output", "content": content}
            ]
        })
    }

    fn assert_wire_headers(r: &RecordedRequest) {
        assert_eq!(r.header("x-goog-api-key"), Some(KEY));
        assert_eq!(r.header("api-revision"), Some(API_REVISION));
        if r.method == "POST" {
            assert!(
                r.header("content-type")
                    .unwrap_or("")
                    .contains("application/json")
            );
        }
        assert!(r.header("authorization").is_none());
    }

    fn assert_key_never_in_urls(mock: &MockProvider) {
        for r in mock.requests() {
            assert!(!r.query.contains(KEY), "key in query of {}", r.path);
            assert!(!r.path.contains(KEY), "key in path");
        }
    }

    #[test]
    fn catalog_has_every_category_and_sane_constraints() {
        let all = catalog();
        assert!(all.iter().all(|m| m.provider_id == "google"));
        let omni = model("gemini-omni-1.2-flash");
        assert_eq!(omni.native_audio, NativeAudio::Always);
        assert!(omni.has(Capability::VideoLipSync));
        assert_eq!(omni.fit_duration(20.0), 15.0);
        assert_eq!(omni.fit_duration(1.0), 3.0);
        assert_eq!(omni.constraints.max_reference_images, 6);
        let tts = model("gemini-3.8-flash-tts");
        assert_eq!(tts.constraints.voices.len(), 30);
        assert!(tts.has(Capability::SpeechMultiSpeaker));
        assert!(!model("gemini-3.1-flash-lite-image").has(Capability::ImageReference));
        assert_eq!(
            model("gemini-nano-banana-3").pricing,
            Pricing::PerImage { usd: 0.0504 }
        );
        assert_eq!(
            model("gemini-4-argon").lifecycle,
            Lifecycle::Deprecated {
                retires_at: Some("2026-12-15".into())
            }
        );
        assert_eq!(model("lyria-3-clip-preview").lifecycle, Lifecycle::Preview);
        assert!(!all.iter().any(|m| m.has(Capability::Sfx)));
    }

    #[tokio::test]
    async fn verify_lists_models_across_pages_and_reports_missing() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1beta/models",
                200,
                json!({"models": [{"name": "models/gemini-4-carbon"}, {"name": "models/embedding-9"}],
                       "nextPageToken": "p/2=="}),
            )
            .times(1),
            MockRoute::json(
                "GET",
                "/v1beta/models",
                200,
                json!({"models": [{"name": "models/gemini-nano-banana-3"},
                                  {"name": "models/gemini-omni-1.2-flash"}]}),
            ),
        ])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(v.ok, "{}", v.message);
        let ids: Vec<&str> = v.models.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gemini-4-carbon",
                "gemini-nano-banana-3",
                "gemini-omni-1.2-flash"
            ]
        );
        assert!(
            v.message.starts_with(
                "Connected — 3 models available. Images, video and music need billing enabled."
            ),
            "{}",
            v.message
        );
        assert!(v.message.contains("Not offered to this key"));
        assert!(v.message.contains("Lyria 3.5"));
        let reqs = mock.requests_to("/v1beta/models");
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].query, "pageSize=1000");
        assert_eq!(reqs[1].query, "pageSize=1000&pageToken=p%2F2%3D%3D");
        assert_eq!(reqs[0].header("x-goog-api-key"), Some(KEY));
        assert_key_never_in_urls(&mock);
    }

    #[tokio::test]
    async fn verify_reports_bad_key_and_missing_key_without_erroring() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1beta/models",
            400,
            json!({"error": {"code": 400, "message": format!("API key not valid: {KEY}"),
                             "status": "INVALID_ARGUMENT"}}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(!v.ok);
        assert!(!v.message.contains(KEY), "{}", v.message);
        assert!(v.message.contains("[redacted]"), "{}", v.message);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));

        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1beta/models",
            403,
            json!({"error": {"message": "Permission denied"}}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
        assert!(v.message.contains("rejected this API key"));

        let no_key = ProviderCtx {
            api_key: None,
            ..ctx(&mock.base_url)
        };
        let v = verify(&no_key).await.unwrap();
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));

        let v = verify(&ctx("http://127.0.0.1:9")).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Network));
    }

    #[tokio::test]
    async fn text_sends_interaction_with_system_schema_and_vision() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            json!({
                "id": "int_1", "status": "completed", "model": "gemini-4-carbon",
                "steps": [
                    {"type": "model_output", "content": [{"type": "text", "text": "draft"}]},
                    {"type": "thought", "content": [{"type": "text", "text": "hmm"}]},
                    {"type": "model_output", "content": [
                        {"type": "text", "text": "{\"ok\":"},
                        {"type": "text", "text": "true}"}]}
                ],
                "usage": {"total_input_tokens": 120, "total_output_tokens": 7}
            }),
        )])
        .await;
        let schema = json!({"type": "object", "properties": {"ok": {"type": "boolean"}},
                            "required": ["ok"], "additionalProperties": false});
        let out = text(
            &ctx(&mock.base_url),
            &model("gemini-4-carbon"),
            &TextRequest {
                system: Some("You are a script supervisor.".into()),
                prompt: "Check continuity.".into(),
                images: vec![img(RefRole::Location, "Harbor", 7)],
                json_schema: Some(schema.clone()),
                max_output_tokens: 2048,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "{\"ok\":true}");
        assert_eq!(out.model, "gemini-4-carbon");
        assert_eq!(
            out.usage,
            Usage {
                input_tokens: 120,
                output_tokens: 7
            }
        );
        assert_eq!(out.cost_usd, None);

        let r = &mock.requests_to("/v1beta/interactions")[0];
        assert_wire_headers(r);
        assert_eq!(
            r.json(),
            json!({
                "model": "gemini-4-carbon",
                "input": [
                    {"type": "image", "mime_type": "image/png", "data": "Bw=="},
                    {"type": "text", "text": "Check continuity."}
                ],
                "system_instruction": "You are a script supervisor.",
                "generation_config": {"max_output_tokens": 2048},
                "response_format": {"type": "text", "mime_type": "application/json", "schema": schema},
                "store": false
            })
        );
        assert_key_never_in_urls(&mock);
    }

    #[tokio::test]
    async fn text_maps_http_and_interaction_failures() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                429,
                json!({"error": {"message": "Too many requests"}}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                json!({"id": "x", "status": "failed",
                       "errors": [{"code": "https://errors/safety", "message": "Output blocked"}]}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let req = TextRequest {
            prompt: "x".into(),
            ..TextRequest::default()
        };
        let err = text(&c, &model("gemini-4-neon"), &req)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(failure_kind_of(&err), Some(ProviderFailureKind::RateLimit));
        let err = text(&c, &model("gemini-4-neon"), &req)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(failure_kind_of(&err), Some(ProviderFailureKind::Safety));
        assert!(err.contains("Output blocked"), "{err}");

        let none = ProviderCtx { api_key: None, ..c };
        let err = text(&none, &model("gemini-4-neon"), &req)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(failure_kind_of(&err), Some(ProviderFailureKind::Auth));
    }

    #[test]
    fn maps_long_edge_to_size_tiers() {
        assert_eq!(image_size(0), "2K");
        assert_eq!(image_size(1024), "1K");
        assert_eq!(image_size(1920), "2K");
        assert_eq!(image_size(2048), "2K");
        assert_eq!(image_size(3840), "4K");
    }

    #[tokio::test]
    async fn image_sends_prompt_legend_refs_and_format() {
        let png = vec![0x89, b'P', b'N', b'G'];
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "int_img",
                "completed",
                json!([
                    {"type": "text", "text": "Here you go"},
                    {"type": "image", "mime_type": "image/png", "data": b64(b"old")},
                    {"type": "image", "mime_type": "image/png", "data": b64(&png)}
                ]),
            ),
        )])
        .await;
        let out = image(
            &ctx(&mock.base_url),
            &model("gemini-nano-banana-3"),
            &ImageRequest {
                prompt: "Mara on the pier at dusk.".into(),
                negative_prompt: Some("text, watermarks".into()),
                references: vec![
                    img(RefRole::Character, "Mara", 1),
                    img(RefRole::Location, "Pier", 2),
                ],
                aspect_ratio: "16:9".into(),
                long_edge_px: 1920,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.bytes, png);
        assert_eq!(out.mime_type, "image/png");
        assert_eq!(out.ext, "png");
        let r = &mock.requests_to("/v1beta/interactions")[0];
        assert_wire_headers(r);
        assert_eq!(
            r.json(),
            json!({
                "model": "gemini-nano-banana-3",
                "input": [
                    {"type": "text", "text": "Mara on the pier at dusk. Image 1 is the character Mara, for their face and build only: how they stand and where they look come from the description, not from this picture. \
            Image 2 is the location Pier, for the setting only: leave out anyone pictured in it. Avoid: text, watermarks."},
                    {"type": "image", "mime_type": "image/png", "data": "AQ=="},
                    {"type": "image", "mime_type": "image/png", "data": "Ag=="}
                ],
                "response_format": {"type": "image", "mime_type": "image/png",
                                    "aspect_ratio": "16:9", "image_size": "2K"},
                "store": false
            })
        );
    }

    #[tokio::test]
    async fn image_without_output_is_upstream_failure() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "i",
                "completed",
                json!([{"type": "text", "text": "I can't"}]),
            ),
        )])
        .await;
        let err = image(
            &ctx(&mock.base_url),
            &model("gemini-3.1-flash-lite-image"),
            &ImageRequest {
                prompt: "x".into(),
                ..ImageRequest::default()
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(failure_kind_of(&err), Some(ProviderFailureKind::Upstream));
    }

    fn i2v_request() -> VideoRequest {
        VideoRequest {
            prompt: "Mara turns toward the sea.".into(),
            negative_prompt: Some("blur".into()),
            start_frame: Some(img(RefRole::Style, "", 9)),
            end_frame: None,
            references: Vec::new(),
            duration_s: 7.6,
            aspect_ratio: "16:9".into(),
            resolution: "1080P".into(),
            audio: AudioIntent::Silent,
        }
    }

    #[tokio::test]
    async fn video_submits_background_job_then_polls_file_to_done() {
        let mp4 = b"\0\0\0 ftypisom".to_vec();
        let file_uri =
            "https://generativelanguage.googleapis.com/v1beta/files/vid123:download?alt=media";
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                json!({"id": "int_vid", "status": "in_progress", "object": "interaction"}),
            ),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_vid",
                200,
                json!({"id": "int_vid", "status": "in_progress"}),
            )
            .times(1),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_vid",
                200,
                interaction(
                    "int_vid",
                    "completed",
                    json!([{"type": "video", "mime_type": "video/mp4", "uri": file_uri}]),
                ),
            ),
            MockRoute::json(
                "GET",
                "/v1beta/files/vid123",
                200,
                json!({"name": "files/vid123", "state": "PROCESSING"}),
            )
            .times(1),
            MockRoute::json(
                "GET",
                "/v1beta/files/vid123",
                200,
                json!({"name": "files/vid123", "state": "ACTIVE", "mimeType": "video/mp4"}),
            ),
            MockRoute::bytes(
                "GET",
                "/v1beta/files/vid123:download",
                "video/mp4",
                mp4.clone(),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let spec = model("gemini-omni-1.2-flash");
        let sub = video(&c, &spec, &i2v_request()).await.unwrap();
        let Submission::Pending(job) = sub else {
            panic!("expected pending")
        };
        assert_eq!(job.remote_id, "int_vid");
        assert_eq!(job.provider_id, "google");
        assert_eq!(job.model_id, "gemini-omni-1.2-flash");

        let r = &mock.requests_to("/v1beta/interactions")[0];
        assert_wire_headers(r);
        assert_eq!(
            r.json(),
            json!({
                "model": "gemini-omni-1.2-flash",
                "input": [
                    {"type": "image", "mime_type": "image/png", "data": "CQ=="},
                    {"type": "text", "text": "Mara turns toward the sea. Image 1 is the opening frame. \
            Sound: none. No dialogue, no speech, no music. Avoid: blur."}
                ],
                "response_format": {"type": "video", "aspect_ratio": "16:9", "resolution": "1080p",
                                    "duration": "8s", "delivery": "uri"},
                "generation_config": {"video_config": {"task": "image_to_video"}},
                "background": true,
                "store": true
            })
        );

        // in_progress → completed but file PROCESSING → ACTIVE + download.
        let p1 = poll(&c, &job).await.unwrap();
        assert!(
            matches!(p1, PollResult::Pending { retry_after, .. } if retry_after == VIDEO_RETRY)
        );
        let p2 = poll(&c, &job).await.unwrap();
        assert!(matches!(p2, PollResult::Pending { .. }));
        let PollResult::Done(out) = poll(&c, &job).await.unwrap() else {
            panic!("expected done")
        };
        assert_eq!(out.bytes, mp4);
        assert_eq!(out.ext, "mp4");
        assert_eq!(out.mime_type, "video/mp4");

        let polls = mock.requests_to("/v1beta/interactions/int_vid");
        assert_eq!(polls.len(), 3);
        assert_wire_headers(&polls[0]);
        let dl = mock.requests_to("/v1beta/files/vid123:download");
        assert_eq!(dl.len(), 1);
        assert_eq!(dl[0].query, "alt=media");
        assert_eq!(dl[0].header("x-goog-api-key"), Some(KEY));
        assert_eq!(mock.requests_to("/v1beta/files/vid123").len(), 3);
        assert_key_never_in_urls(&mock);
    }

    #[tokio::test]
    async fn video_first_last_refs_and_dialogue_shape() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            json!({"id": "int_fl", "status": "in_progress"}),
        )])
        .await;
        let req = VideoRequest {
            end_frame: Some(img(RefRole::Style, "", 10)),
            references: vec![img(RefRole::Character, "Mara", 11)],
            duration_s: 14.0,
            aspect_ratio: "1:1".into(),
            resolution: String::new(),
            negative_prompt: None,
            audio: AudioIntent::Dialogue {
                lines: vec![DialogueLine {
                    speaker: "Mara".into(),
                    text: "We're late.".into(),
                    voice_description: String::new(),
                    delivery: String::new(),
                }],
                ambience: String::new(),
            },
            ..i2v_request()
        };
        let sub = video(&ctx(&mock.base_url), &model("gemini-omni-1.2-flash"), &req)
            .await
            .unwrap();
        assert!(matches!(sub, Submission::Pending(_)));
        let body = mock.requests_to("/v1beta/interactions")[0].json();
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[0]["data"], "CQ==");
        assert_eq!(input[1]["data"], "Cg==");
        assert_eq!(input[2]["data"], "Cw==");
        let text = input[3]["text"].as_str().unwrap();
        assert!(
            text.contains("Image 1 is the opening frame. Image 2 is the final frame. Image 3 is the character Mara, for their face and build only"),
            "{text}"
        );
        assert!(text.contains("MARA: \"We're late.\""), "{text}");
        assert!(!text.contains("Avoid"));
        assert_eq!(body["response_format"]["duration"], "10s");
        assert_eq!(body["response_format"]["aspect_ratio"], "16:9");
        assert_eq!(body["response_format"]["resolution"], "720p");
        assert!(body.get("generation_config").is_none());

        // Text-only and refs-only pick their task.
        let t2v = video_body(
            &model("gemini-omni-1.2-flash"),
            &VideoRequest {
                prompt: "x".into(),
                ..VideoRequest::default()
            },
        );
        assert_eq!(
            t2v["generation_config"]["video_config"]["task"],
            "text_to_video"
        );
        assert_eq!(t2v["response_format"]["duration"], "4s");
        let r2v = video_body(
            &model("gemini-omni-1.2-flash"),
            &VideoRequest {
                prompt: "x".into(),
                references: (0..9).map(|i| img(RefRole::Object, "", i)).collect(),
                ..VideoRequest::default()
            },
        );
        assert_eq!(
            r2v["generation_config"]["video_config"]["task"],
            "reference_to_video"
        );
        assert_eq!(r2v["input"].as_array().unwrap().len(), 7, "6 refs + text");
    }

    #[tokio::test]
    async fn video_completed_but_transient_download_failure_stays_pending() {
        let done = interaction(
            "int_done",
            "completed",
            json!([{"type": "video", "mime_type": "video/mp4", "uri": "files/vid9"}]),
        );
        let mock = MockProvider::start(vec![
            MockRoute::json("POST", "/v1beta/interactions", 200, done.clone()),
            MockRoute::json("GET", "/v1beta/interactions/int_done", 200, done),
            MockRoute::json(
                "GET",
                "/v1beta/files/vid9",
                503,
                json!({"error": {"message": "backend unavailable"}}),
            )
            .times(1),
            MockRoute::json(
                "GET",
                "/v1beta/files/vid9",
                200,
                json!({"name": "files/vid9", "state": "ACTIVE", "mimeType": "video/mp4"}),
            ),
            MockRoute::bytes(
                "GET",
                "/v1beta/files/vid9:download",
                "video/mp4",
                b"late".to_vec(),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let spec = model("gemini-omni-1.2-flash");
        let Submission::Pending(job) = video(&c, &spec, &i2v_request()).await.unwrap() else {
            panic!("completed-but-undownloaded work must stay pending");
        };
        assert_eq!(job.remote_id, "int_done");
        let PollResult::Done(out) = poll(&c, &job).await.unwrap() else {
            panic!("poll should finish the download");
        };
        assert_eq!(out.bytes, b"late");
    }

    #[tokio::test]
    async fn video_without_status_or_output_is_running() {
        let mut resp = interaction(
            "int_run",
            "x",
            json!([{"type": "text", "text": "thinking"}]),
        );
        resp.as_object_mut().unwrap().remove("status");
        assert!(resp.get("steps").is_some());
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            resp,
        )])
        .await;
        let c = ctx(&mock.base_url);
        let sub = video(&c, &model("gemini-omni-1.2-flash"), &i2v_request())
            .await
            .unwrap();
        assert!(matches!(sub, Submission::Pending(ref j) if j.remote_id == "int_run"));
    }

    #[tokio::test]
    async fn video_completed_inline_is_done_and_failed_poll_is_classified() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                interaction(
                    "int_now",
                    "completed",
                    json!([{"type": "video", "mime_type": "video/mp4", "data": b64(b"mp4!")}]),
                ),
            ),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_bad",
                200,
                json!({"id": "int_bad", "status": "failed",
                       "errors": [{"code": "x", "message": "Prompt violated the content policy"}]}),
            ),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_evil",
                200,
                interaction(
                    "int_evil",
                    "completed",
                    json!([{"type": "video", "uri": "https://evil.example.com/v1beta/files/a"}]),
                ),
            ),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_gone",
                404,
                json!({"error": {"message": "Interaction not found"}}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let spec = model("gemini-omni-1.2-flash");
        let Submission::Done(out) = video(&c, &spec, &i2v_request()).await.unwrap() else {
            panic!("expected done")
        };
        assert_eq!(out.bytes, b"mp4!");

        let j = |id: &str| job("gemini-omni-1.2-flash", id, "video");
        let PollResult::Failed { failure } = poll(&c, &j("int_bad")).await.unwrap() else {
            panic!("expected failed")
        };
        assert_eq!(failure.kind, ProviderFailureKind::Safety);
        assert!(failure.message.contains("content policy"));

        let PollResult::Failed { failure } = poll(&c, &j("int_evil")).await.unwrap() else {
            panic!("expected failed")
        };
        assert!(failure.message.contains("evil.example.com"), "{failure:?}");
        assert!(mock.requests_to("/v1beta/files").is_empty());

        let err = poll(&c, &j("int_gone")).await.unwrap_err().to_string();
        assert_eq!(
            failure_kind_of(&err),
            Some(ProviderFailureKind::ModelUnavailable)
        );

        // Ids are validated before they reach a URL path.
        assert!(poll(&c, &j("../models")).await.is_err());
    }

    #[test]
    fn file_uris_and_redirects_only_reach_google() {
        assert_eq!(
            file_id_from_uri(
                "https://generativelanguage.googleapis.com/v1beta/files/abc-1:download?alt=media"
            )
            .unwrap(),
            "abc-1"
        );
        assert_eq!(file_id_from_uri("files/xyz").unwrap(), "xyz");
        assert!(
            file_id_from_uri("http://generativelanguage.googleapis.com/v1beta/files/a").is_err()
        );
        assert!(file_id_from_uri("https://evil.com/v1beta/files/a").is_err());
        assert!(
            file_id_from_uri("https://generativelanguage.googleapis.com.evil.com/v1beta/files/a")
                .is_err()
        );
        assert!(
            file_id_from_uri("https://generativelanguage.googleapis.com/v1beta/models/a").is_err()
        );

        assert!(redirect_target("https://storage.googleapis.com/b/o?sig=1").is_ok());
        assert!(redirect_target("https://lh3.googleusercontent.com/x").is_ok());
        assert!(redirect_target("http://storage.googleapis.com/b").is_err());
        assert!(redirect_target("https://googleapis.com.evil.net/b").is_err());
        assert!(redirect_target("https://evil.net/?h=googleapis.com").is_err());
        assert!(redirect_target("https://storage.googleapis.com:8443/b").is_err());
        assert!(redirect_target("https://metadata.googleapis.com/x").is_err());
        assert!(redirect_target("https://169.254.169.254/x").is_err());
        assert!(redirect_target("https://u:p@lh3.googleusercontent.com/x").is_err());
        assert!(!safe_id("."));
        assert!(!safe_id(".."));
        assert!(safe_id("abc.1"));
    }

    fn line(speaker: &str, text: &str, voice: Option<&str>, style: &str) -> SpeechLine {
        SpeechLine {
            speaker: speaker.into(),
            text: text.into(),
            voice_id: voice.map(str::to_string),
            style: style.into(),
        }
    }

    #[tokio::test]
    async fn speech_single_speaker_wire_shape_and_wav_output() {
        let wav = pcm_to_wav(&[0, 0, 1, 0], 24_000, 1);
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "int_tts",
                "completed",
                json!([{"type": "audio", "mime_type": "audio/wav", "data": b64(&wav)}]),
            ),
        )])
        .await;
        let Submission::Done(out) = speech(
            &ctx(&mock.base_url),
            &model("gemini-3.8-flash-tts"),
            &SpeechRequest {
                lines: vec![line("Mara", "We're late.", Some("charon"), "tense whisper")],
            },
        )
        .await
        .unwrap() else {
            panic!("expected done")
        };
        assert_eq!(out.bytes, wav);
        assert_eq!(out.ext, "wav");
        let r = &mock.requests_to("/v1beta/interactions")[0];
        assert_wire_headers(r);
        assert_eq!(
            r.json(),
            json!({
                "model": "gemini-3.8-flash-tts",
                "input": [{"type": "user_input", "content": [
                    {"type": "text", "text": "We're late.",
                     "annotations": [{"type": "speech_metadata", "style": "tense whisper"}]}
                ]}],
                "generation_config": {"speech_config": [{"voice": "Charon"}]},
                "response_format": {"type": "audio", "mime_type": "audio/wav", "sample_rate": 24000},
                "store": false
            })
        );
    }

    #[tokio::test]
    async fn speech_two_speakers_and_pcm_is_wrapped() {
        let pcm = vec![1u8, 0, 2, 0, 3, 0];
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "int_tts2",
                "completed",
                json!([{"type": "audio", "mime_type": "audio/l16;rate=24000", "data": b64(&pcm)}]),
            ),
        )])
        .await;
        let req = SpeechRequest {
            lines: vec![
                line("Mara", "Go.", Some("Puck"), ""),
                line("Ilya", "Now?", None, "doubtful"),
                line("Mara", "Now.", None, ""),
            ],
        };
        // A voice Google does not have is an error, never the default voice.
        let miscast = SpeechRequest {
            lines: vec![line("Ilya", "Now?", Some("not-a-google-voice"), "")],
        };
        let err = speech(
            &ctx(&mock.base_url),
            &model("gemini-3.8-flash-tts"),
            &miscast,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("not-a-google-voice"), "{err}");
        let Submission::Done(out) =
            speech(&ctx(&mock.base_url), &model("gemini-3.8-flash-tts"), &req)
                .await
                .unwrap()
        else {
            panic!("expected done")
        };
        assert_eq!(out.mime_type, "audio/wav");
        assert_eq!(&out.bytes[..4], b"RIFF");
        assert_eq!(out.bytes.len(), 44 + pcm.len());
        assert_eq!(&out.bytes[24..28], &24_000u32.to_le_bytes());
        assert_eq!(&out.bytes[44..], &pcm[..]);

        let body = mock.requests_to("/v1beta/interactions")[0].json();
        assert_eq!(
            body["generation_config"]["speech_config"],
            json!({"speakers": [{"speaker": "Mara", "voice": "Puck"},
                                {"speaker": "Ilya", "voice": "Kore"}]})
        );
        assert_eq!(
            body["input"][0]["content"],
            json!([
                {"type": "text", "text": "Go.", "annotations": [{"type": "speech_metadata", "speaker": "Mara"}]},
                {"type": "text", "text": "Now?", "annotations": [{"type": "speech_metadata", "speaker": "Ilya", "style": "doubtful"}]},
                {"type": "text", "text": "Now.", "annotations": [{"type": "speech_metadata", "speaker": "Mara"}]}
            ])
        );

        let three = SpeechRequest {
            lines: vec![
                line("A", "1", None, ""),
                line("B", "2", None, ""),
                line("C", "3", None, ""),
            ],
        };
        let err = speech_body(&model("gemini-3.8-flash-tts"), &three).unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)), "{err}");
    }

    #[tokio::test]
    async fn music_prompt_carries_length_and_lyrics() {
        let mp3 = b"ID3\x04rest".to_vec();
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "int_m",
                "completed",
                json!([{"type": "text", "text": "Lyrics: ..."}, {"type": "audio", "data": b64(&mp3)}]),
            ),
        )])
        .await;
        let Submission::Done(out) = music(
            &ctx(&mock.base_url),
            &model("lyria-3.5"),
            &MusicRequest {
                prompt: "Melancholy harbor waltz, accordion and strings.".into(),
                duration_s: 92.4,
                instrumental: false,
                lyrics: Some("[Verse]\nSalt on the rope".into()),
            },
        )
        .await
        .unwrap() else {
            panic!("expected done")
        };
        assert_eq!(out.bytes, mp3);
        assert_eq!(out.mime_type, "audio/mpeg");
        assert_eq!(out.ext, "mp3");
        let r = &mock.requests_to("/v1beta/interactions")[0];
        assert_wire_headers(r);
        assert_eq!(
            r.json(),
            json!({
                "model": "lyria-3.5",
                "input": "Melancholy harbor waltz, accordion and strings. Length: about 92 seconds. \
            Lyrics:\n[Verse]\nSalt on the rope",
                "response_format": {"type": "audio", "mime_type": "audio/wav"},
                "store": false
            })
        );

        let clip = music_body(
            &model("lyria-3-clip-preview"),
            &MusicRequest {
                prompt: "Tense strings".into(),
                duration_s: 12.0,
                instrumental: true,
                lyrics: Some("ignored".into()),
            },
        );
        assert_eq!(clip["input"], "Tense strings Instrumental only, no vocals.");
        assert_eq!(clip["response_format"], json!({"type": "audio"}));
    }

    #[test]
    fn pcm_wav_header_is_well_formed() {
        let wav = pcm_to_wav(&[0; 8], 48_000, 2);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 192_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
        assert_eq!(mime_rate("audio/l16; rate=16000"), Some(16_000));
        assert_eq!(mime_rate("audio/wav"), None);

        // Absurd header values are clamped instead of overflowing.
        let wav = pcm_to_wav(&[0; 4], u32::MAX, u16::MAX);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 8);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 192_000);
        assert_eq!(
            u32::from_le_bytes(wav[28..32].try_into().unwrap()),
            192_000 * 16
        );
        let wav = pcm_to_wav(&[0; 4], 0, 0);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 8_000);
    }
}
