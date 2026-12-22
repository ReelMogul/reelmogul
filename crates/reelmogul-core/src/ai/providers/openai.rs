// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! OpenAI adapter (see `docs/ai-services.md`).
//!
//! - Text: Responses API (`POST /responses`), structured output via
//!   `text.format` JSON schema, images as `input_image` data URLs.
//! - Images: GPT Image (`POST /images/generations`, or `POST /images/edits`
//!   with reference images as data URLs). Always base64, never URLs. May need
//!   organization verification, which surfaces as
//!   [`ProviderFailureKind::Verification`].
//! - Speech: `POST /audio/speech` (deprecated by OpenAI, retires 2027-01-06).
//!   One request per call; multi-line requests are joined into one input and
//!   spoken with the first line's voice.
//! - Transcription: `POST /audio/transcriptions` (multipart). `whisper-1`
//!   is asked for `verbose_json` with word timestamps; other models return
//!   plain `json` text only.
//! - No video (Sora API shut down 2026-09-24), no music, no SFX.
//!
//! The key travels only in `Authorization: Bearer`.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::CoreError;
use crate::ai::http::{decode_b64, ext_for_mime, send, send_json};
use crate::ai::request::*;
use crate::ai::spec::{Capability, Lifecycle, ModelConstraints, ModelSpec, Pricing, VoiceOption};

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

const PROVIDER: &str = "openai";
const PROVIDER_NAME: &str = "OpenAI";
/// `/audio/speech` input limit.
const SPEECH_MAX_CHARS: usize = 4096;
/// OpenAI text-to-speech endpoint retirement date.
const SPEECH_RETIRES: &str = "2027-01-06";
const IMAGE_MAX_REFS: u32 = 16;
/// The only OpenAI transcription model that returns word timestamps.
const WHISPER_MODEL: &str = "whisper-1";
const WHISPER_RETIRES: &str = "2027-02-26";

fn deprecated(date: &str) -> Lifecycle {
    Lifecycle::Deprecated {
        retires_at: Some(date.to_string()),
    }
}

fn text_spec(id: &str, name: &str, input_usd: f64, output_usd: f64, note: &str) -> ModelSpec {
    ModelSpec {
        capabilities: vec![
            Capability::TextWrite,
            Capability::TextStructured,
            Capability::VisionImage,
        ],
        pricing: Pricing::PerMillionTokens {
            input_usd,
            output_usd,
        },
        note: note.to_string(),
        ..ModelSpec::new(PROVIDER, id, name)
    }
}

fn image_spec(id: &str, name: &str, usd: f64, lifecycle: Lifecycle, note: &str) -> ModelSpec {
    ModelSpec {
        capabilities: vec![Capability::ImageGenerate, Capability::ImageReference],
        constraints: ModelConstraints {
            aspect_ratios: vec!["16:9".into(), "9:16".into(), "1:1".into()],
            resolutions: vec![
                "1536x864".into(),
                "864x1536".into(),
                "1536x1024".into(),
                "1024x1536".into(),
                "1024x1024".into(),
            ],
            max_reference_images: IMAGE_MAX_REFS,
            ..ModelConstraints::default()
        },
        pricing: Pricing::PerImage { usd },
        lifecycle,
        note: note.to_string(),
        ..ModelSpec::new(PROVIDER, id, name)
    }
}

fn voice(id: &str, description: &str) -> VoiceOption {
    let mut label = id.to_string();
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    VoiceOption {
        id: id.to_string(),
        label,
        description: description.to_string(),
    }
}

/// Voices for `gpt-4o-mini-tts` (recommended ones first; the first is the default).
fn mini_tts_voices() -> Vec<VoiceOption> {
    vec![
        voice("marin", "natural, recommended"),
        voice("cedar", "natural, recommended"),
        voice("alloy", "neutral, balanced"),
        voice("ash", "clear, steady"),
        voice("ballad", "soft, melodic"),
        voice("coral", "warm, friendly"),
        voice("echo", "calm, resonant"),
        voice("fable", "expressive storyteller"),
        voice("nova", "bright, youthful"),
        voice("onyx", "deep, authoritative"),
        voice("sage", "measured, wise"),
        voice("shimmer", "light, airy"),
        voice("verse", "dynamic, versatile"),
    ]
}

/// Voices for `tts-1` (the newer voices are `gpt-4o-mini-tts` only).
fn tts1_voices() -> Vec<VoiceOption> {
    mini_tts_voices()
        .into_iter()
        .filter(|v| !matches!(v.id.as_str(), "marin" | "cedar" | "ballad" | "verse"))
        .collect()
}

/// Researched baseline catalog (2026-12-12).
pub fn catalog() -> Vec<ModelSpec> {
    let speech_note = "Deprecated by OpenAI; text-to-speech retires 2027-01-06.";
    vec![
        text_spec(
            "gpt-6.3-astra",
            "GPT-6.3 Astra",
            8.0,
            40.0,
            "Flagship writer and reviewer; 1.05M-token context, 128K output.",
        ),
        text_spec(
            "gpt-6.2-sol",
            "GPT-6.2 Sol",
            2.0,
            10.0,
            "Strong all-round writing and structured notes at a mid price.",
        ),
        text_spec(
            "gpt-6.1-terra",
            "GPT-6.1 Terra",
            1.0,
            5.0,
            "Capable, economical writing and structured output.",
        ),
        text_spec(
            "gpt-6-luna",
            "GPT-6 Luna",
            0.10,
            0.50,
            "Very cheap and fast; good for drafts and quick checks.",
        ),
        image_spec(
            "gpt-image-2.6-sunburst",
            "GPT Image 2.6 Sunburst",
            0.25,
            Lifecycle::Active,
            "Highest-quality stills with up to 16 references. Price is an estimate \
             (~$0.25 per high-quality 1536x1024 image; OpenAI has not published 2.6 \
             per-image prices). May require organization verification.",
        ),
        image_spec(
            "gpt-image-2.6-flare",
            "GPT Image 2.6 Flare",
            0.06,
            Lifecycle::Active,
            "Fast stills with up to 16 references. Price is an estimate (~$0.06 per \
             image). May require organization verification.",
        ),
        image_spec(
            "gpt-image-2",
            "GPT Image 2",
            0.053,
            deprecated("2027-02-10"),
            "Previous GPT Image (medium quality); retires 2027-02-10. Price is an \
             estimate (~$0.053 per image). May require organization verification.",
        ),
        ModelSpec {
            capabilities: vec![Capability::Speech, Capability::SpeechStyle],
            constraints: ModelConstraints {
                max_input_chars: Some(SPEECH_MAX_CHARS as u32),
                voices: mini_tts_voices(),
                ..ModelConstraints::default()
            },
            // $0.60/1M text in + $12/1M audio out ≈ $15 per 1M characters.
            pricing: Pricing::PerMillionChars { usd: 15.0 },
            lifecycle: deprecated(SPEECH_RETIRES),
            note: format!("Steerable voices (delivery direction). {speech_note}"),
            ..ModelSpec::new(PROVIDER, "gpt-4o-mini-tts", "GPT-4o mini TTS")
        },
        ModelSpec {
            capabilities: vec![Capability::Speech],
            constraints: ModelConstraints {
                max_input_chars: Some(SPEECH_MAX_CHARS as u32),
                voices: tts1_voices(),
                ..ModelConstraints::default()
            },
            pricing: Pricing::PerMillionChars { usd: 15.0 },
            lifecycle: deprecated(SPEECH_RETIRES),
            note: format!("Basic voices, no delivery direction. {speech_note}"),
            ..ModelSpec::new(PROVIDER, "tts-1", "TTS-1")
        },
        ModelSpec {
            capabilities: vec![Capability::Transcribe, Capability::TranscribeWordTimes],
            // $0.006 per minute.
            pricing: Pricing::PerSecond { usd: 0.0001 },
            lifecycle: deprecated(WHISPER_RETIRES),
            note: format!(
                "Transcription with word timings. Deprecated by OpenAI; retires \
                 {WHISPER_RETIRES}."
            ),
            ..ModelSpec::new(PROVIDER, WHISPER_MODEL, "Whisper")
        },
        ModelSpec {
            capabilities: vec![Capability::Transcribe],
            // $0.0045 per minute.
            pricing: Pricing::PerSecond { usd: 0.000075 },
            note: "Accurate transcription, text only (no word timings).".to_string(),
            ..ModelSpec::new(PROVIDER, "gpt-transcribe", "GPT Transcribe")
        },
    ]
}

fn authed(
    ctx: &ProviderCtx,
    req: reqwest::RequestBuilder,
) -> Result<reqwest::RequestBuilder, CoreError> {
    Ok(req.bearer_auth(ctx.require_key(PROVIDER_NAME)?))
}

fn upstream(msg: impl Into<String>) -> CoreError {
    ProviderFailure::new(ProviderFailureKind::Upstream, msg).into()
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Days since 1970-01-01 → (year, month, day), proleptic Gregorian.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn iso_date_from_unix(secs: i64) -> String {
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

fn today_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    iso_date_from_unix(secs)
}

/// `shutdown_date` may be an ISO date/datetime string or a unix timestamp.
fn shutdown_date_of(entry: &Value) -> Option<String> {
    match entry.get("shutdown_date")? {
        // Char-based: a byte slice would panic on untrusted multibyte input.
        Value::String(s) if s.chars().count() >= 10 => Some(s.chars().take(10).collect()),
        Value::Number(n) => n.as_i64().map(iso_date_from_unix),
        _ => None,
    }
}

fn lifecycle_for_shutdown(date: &str, today: &str) -> Lifecycle {
    if date < today {
        Lifecycle::Retired
    } else {
        deprecated(date)
    }
}

/// Unknown ids worth offering as text models: the current `gpt-6*` family,
/// minus non-chat endpoints.
fn is_discoverable_text_id(id: &str) -> bool {
    id.starts_with("gpt-6")
        && !["audio", "realtime", "transcribe", "tts", "search", "image"]
            .iter()
            .any(|k| id.contains(k))
}

fn discovered_text_spec(id: &str) -> ModelSpec {
    ModelSpec {
        capabilities: vec![
            Capability::TextWrite,
            Capability::TextStructured,
            Capability::VisionImage,
        ],
        pricing: Pricing::Unknown,
        note: "Discovered in your OpenAI account; price not yet catalogued.".to_string(),
        source: "discovered".to_string(),
        ..ModelSpec::new(PROVIDER, id, id)
    }
}

/// Merges the researched catalog with a `GET /models` listing.
fn merge_listing(listing: &Value, today: &str) -> Vec<ModelSpec> {
    let entries: Vec<&Value> = listing
        .get("data")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let find = |id: &str| {
        entries
            .iter()
            .copied()
            .find(|e| e.get("id").and_then(Value::as_str) == Some(id))
    };
    let catalog = catalog();
    let mut models: Vec<ModelSpec> = catalog
        .iter()
        .filter_map(|spec| {
            let entry = find(&spec.model_id)?;
            let mut spec = spec.clone();
            if let Some(date) = shutdown_date_of(entry) {
                spec.lifecycle = lifecycle_for_shutdown(&date, today);
            }
            Some(spec)
        })
        .collect();
    for entry in &entries {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if catalog.iter().any(|c| c.model_id == id) || !is_discoverable_text_id(id) {
            continue;
        }
        let mut spec = discovered_text_spec(id);
        if let Some(date) = shutdown_date_of(entry) {
            spec.lifecycle = lifecycle_for_shutdown(&date, today);
        }
        models.push(spec);
    }
    models
}

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    let not_ok = |e: CoreError| {
        let msg = ctx.redact(&e.to_string());
        let failure = failure_kind_of(&msg);
        let message = match failure {
            Some(ProviderFailureKind::Auth) => {
                format!("OpenAI rejected the API key. Check it and try again. ({msg})")
            }
            Some(ProviderFailureKind::Network) => {
                format!("Could not reach OpenAI. Check your connection. ({msg})")
            }
            _ => format!("OpenAI could not be verified. ({msg})"),
        };
        VerifyResult {
            ok: false,
            message,
            models: Vec::new(),
            failure,
        }
    };
    let req = match authed(ctx, ctx.http.get(ctx.url("models"))) {
        Ok(r) => r,
        Err(e) => return Ok(not_ok(e)),
    };
    let listing = match send_json(ctx, req).await {
        Ok(v) => v,
        Err(e) => return Ok(not_ok(e)),
    };
    let models = merge_listing(&listing, &today_iso());
    if models.is_empty() {
        return Ok(VerifyResult {
            ok: false,
            message: "The key works, but none of the OpenAI models the studio uses are \
                      available to it. Check the project's model access settings."
                .to_string(),
            models,
            failure: Some(ProviderFailureKind::ModelUnavailable),
        });
    }
    let count = |cat: Capability| models.iter().filter(|m| m.has(cat)).count();
    Ok(VerifyResult {
        ok: true,
        message: format!(
            "Connected to OpenAI: {} writing, {} image and {} voice models. Image \
             generation may require organization verification in the OpenAI \
             Platform settings.",
            count(Capability::TextWrite),
            count(Capability::ImageGenerate),
            count(Capability::Speech),
        ),
        models,
        failure: None,
    })
}

// ---------------------------------------------------------------------------
// Text (Responses API)
// ---------------------------------------------------------------------------

fn text_body(spec: &ModelSpec, req: &TextRequest) -> Value {
    let mut content = vec![json!({"type": "input_text", "text": req.prompt})];
    content.extend(
        req.images
            .iter()
            .map(|img| json!({"type": "input_image", "image_url": img.data_url()})),
    );
    let mut body = json!({
        "model": spec.model_id,
        "input": [{"role": "user", "content": content}],
        // Do not retain prompts/outputs server-side; nothing reads them back.
        "store": false,
    });
    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        body["instructions"] = json!(sys);
    }
    if req.max_output_tokens > 0 {
        body["max_output_tokens"] = json!(req.max_output_tokens);
    }
    if let Some(schema) = &req.json_schema {
        body["text"] = json!({
            "format": {
                "type": "json_schema",
                "name": "output",
                "schema": schema,
                "strict": true
            }
        });
    }
    body
}

fn parse_text_response(spec: &ModelSpec, resp: &Value) -> Result<TextOutput, CoreError> {
    let status = resp.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "failed" {
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("no details");
        return Err(upstream(format!("OpenAI response failed: {msg}")));
    }
    let mut text = String::new();
    let items = resp
        .get("output")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for item in items
        .iter()
        .filter(|i| i.get("type").and_then(Value::as_str) == Some("message"))
    {
        let parts = item
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("output_text") => {
                    text.push_str(part.get("text").and_then(Value::as_str).unwrap_or(""));
                }
                Some("refusal") => {
                    let why = part
                        .get("refusal")
                        .and_then(Value::as_str)
                        .unwrap_or("no reason given");
                    return Err(ProviderFailure::new(
                        ProviderFailureKind::Safety,
                        format!("OpenAI declined the request: {why}"),
                    )
                    .into());
                }
                _ => {}
            }
        }
    }
    if status == "incomplete" {
        let reason = resp
            .pointer("/incomplete_details/reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(upstream(format!(
            "OpenAI response was truncated (incomplete: {reason}); raise the output \
             token limit or shorten the request."
        )));
    }
    if text.is_empty() {
        return Err(upstream("OpenAI response had no output text"));
    }
    let tokens = |ptr: &str| resp.pointer(ptr).and_then(Value::as_u64).unwrap_or(0) as u32;
    Ok(TextOutput {
        text,
        model: resp
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&spec.model_id)
            .to_string(),
        usage: Usage {
            input_tokens: tokens("/usage/input_tokens"),
            output_tokens: tokens("/usage/output_tokens"),
        },
        cost_usd: None,
    })
}

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let body = text_body(spec, req);
    let resp = send_json(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("responses")).json(&body))?,
    )
    .await?;
    parse_text_response(spec, &resp)
}

// ---------------------------------------------------------------------------
// Images (GPT Image)
// ---------------------------------------------------------------------------

/// Maps an aspect ratio to a GPT Image size. Film frames get exact custom
/// sizes (multiples of 16 within the documented pixel range) so stills match
/// the 16:9 / 9:16 picture instead of the nearest 3:2 preset, which made
/// image-to-video takes come back 4:3 and pillarboxed (seen live, 2026-12).
fn image_size(aspect_ratio: &str) -> &'static str {
    match aspect_ratio.trim() {
        "16:9" => return "1536x864",
        "9:16" => return "864x1536",
        _ => {}
    }
    let parsed = aspect_ratio
        .split_once(':')
        .and_then(|(w, h)| Some((w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?)));
    match parsed {
        Some((w, h)) if w > 0.0 && h > 0.0 => {
            let r = w / h;
            if r > 1.15 {
                "1536x1024"
            } else if r < 0.87 {
                "1024x1536"
            } else {
                "1024x1024"
            }
        }
        // Unknown / empty: the studio's default frame is landscape.
        _ => "1536x1024",
    }
}

/// `gpt-image-2` runs at medium quality (matching its catalogued estimate);
/// the 2.6 models at high.
fn image_quality(model_id: &str) -> &'static str {
    if model_id == "gpt-image-2" {
        "medium"
    } else {
        "high"
    }
}

fn image_prompt(req: &ImageRequest) -> String {
    let mut prompt = req.prompt.trim().to_string();
    if let Some(neg) = req
        .negative_prompt
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        prompt.push_str("\nAvoid: ");
        prompt.push_str(neg);
    }
    if !req.references.is_empty() {
        prompt.push('\n');
        // Describe only the references actually sent (see `image_body`).
        let sent = req.references.len().min(IMAGE_MAX_REFS as usize);
        prompt.push_str(&reference_legend(&req.references[..sent], 1));
    }
    prompt
}

/// Returns (endpoint path, JSON body).
fn image_body(spec: &ModelSpec, req: &ImageRequest) -> (&'static str, Value) {
    let mut body = json!({
        "model": spec.model_id,
        "prompt": image_prompt(req),
        "size": image_size(&req.aspect_ratio),
        "quality": image_quality(&spec.model_id),
        "output_format": "png",
        "n": 1
    });
    if req.references.is_empty() {
        return ("images/generations", body);
    }
    let refs: Vec<Value> = req
        .references
        .iter()
        .take(IMAGE_MAX_REFS as usize)
        .map(|r| json!({"image_url": r.data_url()}))
        .collect();
    body["images"] = json!(refs);
    ("images/edits", body)
}

fn parse_image_response(spec: &ModelSpec, resp: &Value) -> Result<MediaOutput, CoreError> {
    let b64 = resp
        .pointer("/data/0/b64_json")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream("OpenAI image response had no data[0].b64_json"))?;
    let mime_type = match resp
        .get("output_format")
        .and_then(Value::as_str)
        .unwrap_or("png")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpeg" | "jpg" => "image/jpeg",
        "webp" => "image/webp",
        _ => "image/png",
    }
    .to_string();
    Ok(MediaOutput {
        bytes: decode_b64(b64)?,
        ext: ext_for_mime(&mime_type).to_string(),
        mime_type,
        model: spec.model_id.clone(),
        cost_usd: None,
    })
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    let (path, body) = image_body(spec, req);
    let resp = send_json(ctx, authed(ctx, ctx.http.post(ctx.url(path)).json(&body))?).await?;
    parse_image_response(spec, &resp)
}

// ---------------------------------------------------------------------------
// Speech
// ---------------------------------------------------------------------------

/// Builds the `/audio/speech` body. Multiple lines become one input spoken in
/// the first line's voice (the endpoint has a single voice per request).
fn speech_body(spec: &ModelSpec, req: &SpeechRequest) -> Result<Value, CoreError> {
    let lines: Vec<&SpeechLine> = req
        .lines
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .collect();
    let first = lines
        .first()
        .ok_or_else(|| CoreError::InvalidInput("speech request has no text".into()))?;
    let input = lines
        .iter()
        .map(|l| l.text.trim())
        .collect::<Vec<_>>()
        .join("\n");
    let chars = input.chars().count();
    if chars > SPEECH_MAX_CHARS {
        return Err(ProviderFailure::new(
            ProviderFailureKind::BadRequest,
            format!(
                "Speech text is {chars} characters; OpenAI accepts at most \
                 {SPEECH_MAX_CHARS} per request."
            ),
        )
        .into());
    }
    let voice = spec
        .voice_for(first.voice_id.as_deref())?
        .unwrap_or_else(|| "marin".to_string());
    let mut body = json!({
        "model": spec.model_id,
        "input": input,
        "voice": voice,
        "response_format": "wav",
        "speed": 1.0
    });
    if spec.has(Capability::SpeechStyle)
        && let Some(style) = lines.iter().map(|l| l.style.trim()).find(|s| !s.is_empty())
    {
        body["instructions"] = json!(style);
    }
    Ok(body)
}

pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    let body = speech_body(spec, req)?;
    let resp = send(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("audio/speech")).json(&body))?,
    )
    .await?;
    if resp.bytes.is_empty() || resp.is_json() {
        return Err(upstream("OpenAI speech response contained no audio"));
    }
    let mime_type = if resp.content_type.starts_with("audio/") {
        resp.content_type
            .split(';')
            .next()
            .unwrap_or("audio/wav")
            .trim()
            .to_string()
    } else {
        "audio/wav".to_string()
    };
    Ok(Submission::Done(MediaOutput {
        bytes: resp.bytes,
        ext: ext_for_mime(&mime_type).to_string(),
        mime_type,
        model: spec.model_id.clone(),
        cost_usd: None,
    }))
}

// ---------------------------------------------------------------------------
// Transcription
// ---------------------------------------------------------------------------

/// Hand-built `multipart/form-data` body (the workspace's reqwest is built
/// without its `multipart` feature). Shared with the Venice adapter.
pub(crate) struct Multipart {
    boundary: String,
    parts: Vec<(Vec<u8>, Vec<u8>)>,
}

/// Strips characters that would break a quoted header parameter.
fn header_param(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '"' | '\\' | '\r' | '\n'))
        .collect()
}

impl Multipart {
    pub(crate) fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        Self {
            boundary: format!("ReelMogulBoundary{nanos:016x}{seq:08x}"),
            parts: Vec::new(),
        }
    }

    pub(crate) fn text(&mut self, name: &str, value: &str) {
        let head = format!(
            "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
            header_param(name)
        );
        self.parts
            .push((head.into_bytes(), value.as_bytes().to_vec()));
    }

    pub(crate) fn file(&mut self, name: &str, filename: &str, mime: &str, bytes: &[u8]) {
        let mime = if mime.trim().is_empty() || mime.contains(['\r', '\n']) {
            "application/octet-stream"
        } else {
            mime.trim()
        };
        let head = format!(
            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n\
             Content-Type: {mime}\r\n\r\n",
            header_param(name),
            header_param(filename),
        );
        self.parts.push((head.into_bytes(), bytes.to_vec()));
    }

    /// Returns (Content-Type header value, body). The boundary is extended
    /// until it occurs in no part, so payload bytes can never end a part.
    pub(crate) fn finish(mut self) -> (String, Vec<u8>) {
        let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
        while self
            .parts
            .iter()
            .any(|(_, v)| contains(v, self.boundary.as_bytes()))
        {
            self.boundary.push('x');
        }
        let mut body = Vec::new();
        for (head, value) in &self.parts {
            body.extend_from_slice(format!("--{}\r\n", self.boundary).as_bytes());
            body.extend_from_slice(head);
            body.extend_from_slice(value);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        (
            format!("multipart/form-data; boundary={}", self.boundary),
            body,
        )
    }
}

/// File name for the upload part: the request's, or one derived from the MIME
/// type (providers sniff the format from the extension).
pub(crate) fn upload_filename(req: &TranscribeRequest) -> String {
    let name = req.filename.trim();
    if name.is_empty() {
        format!("audio.{}", ext_for_mime(&req.mime_type))
    } else {
        name.to_string()
    }
}

/// Cost from the billed audio length when the model is priced per second.
pub(crate) fn per_second_cost(spec: &ModelSpec, duration_s: Option<f64>) -> Option<f64> {
    match (&spec.pricing, duration_s) {
        (Pricing::PerSecond { usd }, Some(d)) if d.is_finite() && d >= 0.0 => Some(usd * d),
        _ => None,
    }
}

/// Reads `[{<text_key>, start, end}]` timing items, skipping malformed ones.
pub(crate) fn timed_items(items: Option<&Value>, text_key: &str) -> Vec<TranscriptWord> {
    items
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|w| {
            Some(TranscriptWord {
                word: w.get(text_key)?.as_str()?.trim().to_string(),
                start_s: w.get("start")?.as_f64()? as f32,
                end_s: w.get("end")?.as_f64()? as f32,
            })
        })
        .filter(|w| !w.word.is_empty())
        .collect()
}

/// Builds the `/audio/transcriptions` form. A model that declares word
/// timings gets `verbose_json` with word granularity; the others only
/// support `json` (text only).
fn transcribe_form(spec: &ModelSpec, req: &TranscribeRequest) -> (String, Vec<u8>) {
    let mut form = Multipart::new();
    form.text("model", &spec.model_id);
    if spec.has(Capability::TranscribeWordTimes) {
        form.text("response_format", "verbose_json");
        form.text("timestamp_granularities[]", "word");
    } else {
        form.text("response_format", "json");
    }
    if let Some(lang) = req
        .language
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        // ISO-639-1: the primary subtag of a BCP-47 tag (`en-US` → `en`).
        let primary = lang.split(['-', '_']).next().unwrap_or(lang);
        form.text("language", &primary.to_ascii_lowercase());
    }
    if let Some(prompt) = req
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        form.text("prompt", prompt);
    }
    form.file("file", &upload_filename(req), &req.mime_type, &req.audio);
    form.finish()
}

fn parse_transcription(spec: &ModelSpec, resp: &Value) -> Result<TranscribeOutput, CoreError> {
    let text = resp
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream("OpenAI transcription response had no text"))?
        .trim()
        .to_string();
    let duration = resp
        .get("duration")
        .and_then(Value::as_f64)
        .or_else(|| resp.pointer("/usage/seconds").and_then(Value::as_f64));
    Ok(TranscribeOutput {
        text,
        words: timed_items(resp.get("words"), "word"),
        model: spec.model_id.clone(),
        cost_usd: per_second_cost(spec, duration),
    })
}

pub async fn transcribe(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TranscribeRequest,
) -> Result<TranscribeOutput, CoreError> {
    let (content_type, body) = transcribe_form(spec, req);
    let http = ctx
        .http
        .post(ctx.url("audio/transcriptions"))
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(body);
    let resp = send_json(ctx, authed(ctx, http)?).await?;
    parse_transcription(spec, &resp)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};

    const KEY: &str = "sk-proj-test-secret-key";

    fn ctx(base: &str) -> ProviderCtx {
        ProviderCtx {
            provider_id: "openai".into(),
            base_url: format!("{base}/v1"),
            api_key: Some(KEY.into()),
            http: reqwest::Client::new(),
        }
    }

    fn spec(id: &str) -> ModelSpec {
        catalog()
            .into_iter()
            .find(|m| m.model_id == id)
            .unwrap_or_else(|| panic!("{id} not in catalog"))
    }

    fn img(role: RefRole, label: &str) -> ImageInput {
        ImageInput {
            mime_type: "image/png".into(),
            bytes: Arc::new(vec![1, 2]),
            role,
            label: label.into(),
        }
    }

    fn kind(err: &CoreError) -> Option<ProviderFailureKind> {
        failure_kind_of(&err.to_string())
    }

    #[test]
    fn catalog_has_expected_models_and_lifecycles() {
        let c = catalog();
        assert!(c.iter().all(|m| m.provider_id == "openai"));
        for id in [
            "gpt-6.3-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6-luna",
        ] {
            let s = spec(id);
            assert!(s.has(Capability::TextWrite) && s.has(Capability::TextStructured));
            assert!(s.has(Capability::VisionImage));
        }
        assert_eq!(
            spec("gpt-image-2.6-sunburst")
                .constraints
                .max_reference_images,
            16
        );
        assert_eq!(spec("gpt-image-2").lifecycle, deprecated("2027-02-10"));
        assert_eq!(spec("tts-1").lifecycle, deprecated("2027-01-06"));
        assert!(spec("gpt-4o-mini-tts").has(Capability::SpeechStyle));
        assert!(!spec("tts-1").has(Capability::SpeechStyle));
        assert_eq!(spec("gpt-4o-mini-tts").constraints.voices[0].id, "marin");
        assert!(
            !spec("tts-1")
                .constraints
                .voices
                .iter()
                .any(|v| v.id == "marin")
        );
        assert!(!c.iter().any(|m| {
            m.categories()
                .contains(&crate::ai::spec::ServiceCategory::Video)
        }));
    }

    #[test]
    fn computes_civil_dates() {
        assert_eq!(iso_date_from_unix(0), "1970-01-01");
        assert_eq!(iso_date_from_unix(951_782_400), "2000-02-29");
        assert_eq!(iso_date_from_unix(1_797_033_600), "2026-12-12");
        assert_eq!(today_iso().len(), 10);
    }

    #[tokio::test]
    async fn text_sends_responses_api_shape_and_concatenates_output() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/responses",
            200,
            json!({
                "id": "resp_1",
                "status": "completed",
                "model": "gpt-6.2-sol-2026-11-01",
                "output": [
                    {"type": "reasoning", "summary": []},
                    {"type": "message", "content": [
                        {"type": "output_text", "text": "{\"scene\":"},
                        {"type": "output_text", "text": "\"harbor\"}"}
                    ]}
                ],
                "usage": {"input_tokens": 42, "output_tokens": 7}
            }),
        )])
        .await;
        let schema = json!({"type": "object", "properties": {"scene": {"type": "string"}},
                            "required": ["scene"], "additionalProperties": false});
        let out = text(
            &ctx(&mock.base_url),
            &spec("gpt-6.2-sol"),
            &TextRequest {
                system: Some("You are a script supervisor.".into()),
                prompt: "Review this frame.".into(),
                images: vec![img(RefRole::Location, "Harbor")],
                json_schema: Some(schema.clone()),
                max_output_tokens: 500,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "{\"scene\":\"harbor\"}");
        assert_eq!(out.model, "gpt-6.2-sol-2026-11-01");
        assert_eq!(
            out.usage,
            Usage {
                input_tokens: 42,
                output_tokens: 7
            }
        );

        let r = &mock.requests_to("/v1/responses")[0];
        assert_eq!(r.header("authorization"), Some(&*format!("Bearer {KEY}")));
        assert!(r.query.is_empty());
        let b = r.json();
        assert_eq!(b["model"], "gpt-6.2-sol");
        assert_eq!(b["instructions"], "You are a script supervisor.");
        assert_eq!(b["store"], false);
        assert_eq!(b["max_output_tokens"], 500);
        assert_eq!(b["input"][0]["role"], "user");
        let content = &b["input"][0]["content"];
        assert_eq!(
            content[0],
            json!({"type": "input_text", "text": "Review this frame."})
        );
        assert_eq!(content[1]["type"], "input_image");
        assert_eq!(content[1]["image_url"], "data:image/png;base64,AQI=");
        assert_eq!(
            b["text"]["format"],
            json!({"type": "json_schema", "name": "output", "schema": schema, "strict": true})
        );
    }

    #[tokio::test]
    async fn text_omits_optional_fields_and_maps_refusal_and_truncation() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/v1/responses",
                200,
                json!({"status": "completed", "output": [{"type": "message", "content": [
                    {"type": "refusal", "refusal": "I can't help with that."}]}]}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/v1/responses",
                200,
                json!({"status": "incomplete",
                       "incomplete_details": {"reason": "max_output_tokens"},
                       "output": [{"type": "message", "content": [
                           {"type": "output_text", "text": "INT. HARB"}]}]}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let plain = TextRequest {
            prompt: "x".into(),
            ..TextRequest::default()
        };
        let err = text(&c, &spec("gpt-6-luna"), &plain).await.unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::Safety));
        assert!(err.to_string().contains("can't help"));

        let err = text(&c, &spec("gpt-6-luna"), &plain).await.unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::Upstream));
        assert!(err.to_string().contains("truncated"), "{err}");

        let b = mock.requests_to("/v1/responses")[0].json();
        for absent in ["instructions", "max_output_tokens", "text"] {
            assert!(b.get(absent).is_none(), "{absent} should be omitted");
        }
        assert_eq!(b["input"][0]["content"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn image_generation_sends_gpt_image_shape_and_decodes_png() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/images/generations",
            200,
            json!({"created": 1, "data": [{"b64_json": "aGk="}], "output_format": "png"}),
        )])
        .await;
        let out = image(
            &ctx(&mock.base_url),
            &spec("gpt-image-2.6-sunburst"),
            &ImageRequest {
                prompt: "Harbor at night, rain.".into(),
                negative_prompt: Some("text, watermarks".into()),
                aspect_ratio: "9:16".into(),
                long_edge_px: 1536,
                ..ImageRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.bytes, b"hi");
        assert_eq!(
            (out.mime_type.as_str(), out.ext.as_str()),
            ("image/png", "png")
        );

        let r = &mock.requests_to("/v1/images/generations")[0];
        assert_eq!(r.header("authorization"), Some(&*format!("Bearer {KEY}")));
        let b = r.json();
        assert_eq!(b["model"], "gpt-image-2.6-sunburst");
        assert_eq!(
            b["prompt"],
            "Harbor at night, rain.\nAvoid: text, watermarks"
        );
        assert_eq!(b["size"], "864x1536");
        assert_eq!(b["quality"], "high");
        assert_eq!(b["output_format"], "png");
        assert_eq!(b["n"], 1);
        for absent in ["seed", "negative_prompt", "response_format", "images"] {
            assert!(b.get(absent).is_none(), "{absent} should be omitted");
        }
    }

    #[tokio::test]
    async fn image_with_references_uses_edits_with_data_urls_and_legend() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/images/edits",
            200,
            json!({"data": [{"b64_json": "aGk="}], "output_format": "webp"}),
        )])
        .await;
        let out = image(
            &ctx(&mock.base_url),
            &spec("gpt-image-2.6-flare"),
            &ImageRequest {
                prompt: "Mara on the pier.".into(),
                references: vec![
                    img(RefRole::Character, "Mara"),
                    img(RefRole::Location, "Pier"),
                ],
                aspect_ratio: "16:9".into(),
                ..ImageRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            (out.mime_type.as_str(), out.ext.as_str()),
            ("image/webp", "webp")
        );
        assert!(mock.requests_to("/v1/images/generations").is_empty());
        let b = mock.requests_to("/v1/images/edits")[0].json();
        assert_eq!(
            b["prompt"],
            "Mara on the pier.\nImage 1 is the character Mara, for their face and build only: how they stand and where they look come from the description, not from this picture. Image 2 is the location Pier, for the setting only: leave out anyone pictured in it."
        );
        assert_eq!(
            b["images"],
            json!([{"image_url": "data:image/png;base64,AQI="},
                   {"image_url": "data:image/png;base64,AQI="}])
        );
        assert_eq!(b["size"], "1536x864");
        assert!(b.get("input_fidelity").is_none());
    }

    #[tokio::test]
    async fn image_org_verification_error_maps_to_verification_and_redacts_key() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/images/generations",
            403,
            json!({"error": {"message": format!(
                "Your organization must be verified to use the model `gpt-image-2.6-sunburst`. \
                 Please go to https://platform.openai.com/settings/organization/general (key {KEY})"),
                "type": "invalid_request_error"}}),
        )])
        .await;
        let err = image(
            &ctx(&mock.base_url),
            &spec("gpt-image-2.6-sunburst"),
            &ImageRequest {
                prompt: "x".into(),
                aspect_ratio: "1:1".into(),
                ..ImageRequest::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::Verification));
        assert!(!err.to_string().contains(KEY), "{err}");
        assert_eq!(
            mock.requests_to("/v1/images/generations")[0].json()["size"],
            "1024x1024"
        );
    }

    #[test]
    fn maps_aspect_ratios_to_sizes() {
        assert_eq!(image_size("16:9"), "1536x864");
        assert_eq!(image_size("9:16"), "864x1536");
        assert_eq!(image_size("3:2"), "1536x1024");
        assert_eq!(image_size("2:3"), "1024x1536");
        assert_eq!(image_size("1:1"), "1024x1024");
        assert_eq!(image_size("2.39:1"), "1536x1024");
        assert_eq!(image_size("4:5"), "1024x1536");
        assert_eq!(image_size(""), "1536x1024");
        assert_eq!(image_quality("gpt-image-2"), "medium");
    }

    #[tokio::test]
    async fn speech_joins_lines_uses_first_voice_and_returns_wav() {
        let wav = b"RIFF\x00\x00\x00\x00WAVE".to_vec();
        let mock = MockProvider::start(vec![MockRoute::bytes(
            "POST",
            "/v1/audio/speech",
            "audio/wav",
            wav.clone(),
        )])
        .await;
        let c = ctx(&mock.base_url);
        let line = |text: &str, voice: Option<&str>, style: &str| SpeechLine {
            speaker: "Mara".into(),
            text: text.into(),
            voice_id: voice.map(Into::into),
            style: style.into(),
        };
        let req = SpeechRequest {
            lines: vec![
                line("We're late.", Some("cedar"), "whispered urgently"),
                line("  ", None, ""),
                line("Run.", Some("onyx"), "shouted"),
            ],
        };
        let Submission::Done(out) = speech(&c, &spec("gpt-4o-mini-tts"), &req).await.unwrap()
        else {
            panic!("expected Done");
        };
        assert_eq!(out.bytes, wav);
        assert_eq!(
            (out.mime_type.as_str(), out.ext.as_str()),
            ("audio/wav", "wav")
        );
        let r = &mock.requests_to("/v1/audio/speech")[0];
        assert_eq!(r.header("authorization"), Some(&*format!("Bearer {KEY}")));
        assert_eq!(
            r.json(),
            json!({"model": "gpt-4o-mini-tts", "input": "We're late.\nRun.", "voice": "cedar",
                   "instructions": "whispered urgently", "response_format": "wav", "speed": 1.0})
        );

        // tts-1 has no "cedar": an error, never another voice.
        let err = speech(&c, &spec("tts-1"), &req).await.unwrap_err();
        assert!(err.to_string().contains("cedar"), "{err}");
        // tts-1: no instructions; an uncast line takes the model's default voice.
        let uncast = SpeechRequest {
            lines: vec![line("We're late.", None, "whispered urgently")],
        };
        speech(&c, &spec("tts-1"), &uncast).await.unwrap();
        let b = mock.requests_to("/v1/audio/speech")[1].json();
        assert_eq!(b["voice"], "alloy");
        assert!(b.get("instructions").is_none());

        let long = SpeechRequest {
            lines: vec![line(&"a".repeat(SPEECH_MAX_CHARS + 1), None, "")],
        };
        let err = speech(&c, &spec("tts-1"), &long).await.unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::BadRequest));
        assert_eq!(mock.requests_to("/v1/audio/speech").len(), 2);
    }

    #[tokio::test]
    async fn verify_merges_listing_with_catalog_lifecycles_and_discovery() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1/models",
            200,
            json!({"object": "list", "data": [
                {"id": "gpt-6.2-sol", "object": "model", "created": 1, "owned_by": "openai",
                 "shutdown_date": null},
                {"id": "gpt-image-2.6-sunburst", "object": "model", "owned_by": "openai"},
                {"id": "gpt-image-2", "object": "model", "owned_by": "openai",
                 "shutdown_date": "2027-02-10"},
                {"id": "tts-1", "object": "model", "owned_by": "openai",
                 "shutdown_date": "2020-01-01"},
                {"id": "gpt-6.4-nova", "object": "model", "owned_by": "openai"},
                {"id": "gpt-6-realtime", "object": "model", "owned_by": "openai"},
                {"id": "whisper-1", "object": "model", "owned_by": "openai"},
                {"id": "gpt-transcribe", "object": "model", "owned_by": "openai"}
            ]}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(v.ok, "{}", v.message);
        assert!(
            v.message.contains("organization verification"),
            "{}",
            v.message
        );
        let ids: Vec<&str> = v.models.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gpt-6.2-sol",
                "gpt-image-2.6-sunburst",
                "gpt-image-2",
                "tts-1",
                "whisper-1",
                "gpt-transcribe",
                "gpt-6.4-nova"
            ]
        );
        let by = |id: &str| v.models.iter().find(|m| m.model_id == id).unwrap();
        assert_eq!(by("gpt-6.2-sol").lifecycle, Lifecycle::Active);
        assert_eq!(by("gpt-image-2").lifecycle, deprecated("2027-02-10"));
        assert_eq!(by("tts-1").lifecycle, Lifecycle::Retired);
        assert!(by("whisper-1").has(Capability::Transcribe));
        assert_eq!(by("whisper-1").lifecycle, deprecated("2027-02-26"));
        assert!(by("gpt-transcribe").has(Capability::Transcribe));
        let nova = by("gpt-6.4-nova");
        assert_eq!(nova.source, "discovered");
        assert_eq!(nova.pricing, Pricing::Unknown);
        assert!(nova.has(Capability::TextStructured) && nova.has(Capability::VisionImage));

        let r = &mock.requests_to("/v1/models")[0];
        assert_eq!(r.header("authorization"), Some(&*format!("Bearer {KEY}")));
        assert!(r.query.is_empty());
    }

    #[test]
    fn shutdown_dates_accept_strings_and_timestamps() {
        assert_eq!(
            shutdown_date_of(&json!({"shutdown_date": "2027-01-06T00:00:00Z"})).as_deref(),
            Some("2027-01-06")
        );
        assert_eq!(
            shutdown_date_of(&json!({"shutdown_date": 1_797_033_600})).as_deref(),
            Some("2026-12-12")
        );
        assert_eq!(shutdown_date_of(&json!({"shutdown_date": null})), None);
        // Multibyte input must not panic on a byte boundary.
        assert_eq!(
            shutdown_date_of(&json!({"shutdown_date": "2027-01-0\u{e9}T00"})).as_deref(),
            Some("2027-01-0\u{e9}")
        );
        assert_eq!(
            shutdown_date_of(&json!({"shutdown_date": "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}"})),
            None
        );
        assert_eq!(
            lifecycle_for_shutdown("2026-12-11", "2026-12-12"),
            Lifecycle::Retired
        );
        assert_eq!(
            lifecycle_for_shutdown("2026-12-12", "2026-12-12"),
            deprecated("2026-12-12")
        );
    }

    #[tokio::test]
    async fn verify_reports_auth_network_and_missing_key_as_not_ok() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1/models",
            401,
            json!({"error": {"message": format!("Incorrect API key provided: {KEY}"),
                             "code": "invalid_api_key"}}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
        assert!(!v.message.contains(KEY), "{}", v.message);
        assert!(v.models.is_empty());

        let v = verify(&ctx("http://127.0.0.1:9")).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Network));

        let no_key = ProviderCtx {
            api_key: None,
            ..ctx(&mock.base_url)
        };
        let v = verify(&no_key).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
        assert_eq!(mock.requests().len(), 1, "no request without a key");
    }

    #[tokio::test]
    async fn verify_with_no_studio_models_is_not_ok() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1/models",
            200,
            json!({"data": [{"id": "dall-e-3"}]}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::ModelUnavailable));
    }

    fn transcribe_req() -> TranscribeRequest {
        TranscribeRequest {
            audio: b"RIFF\x01\x02WAVEdata".to_vec(),
            mime_type: "audio/wav".into(),
            filename: "take-3.wav".into(),
            language: Some("en-US".into()),
            prompt: Some("Mara, Pier 9".into()),
        }
    }

    fn body_str(r: &crate::ai::mock::RecordedRequest) -> String {
        String::from_utf8_lossy(&r.body).into_owned()
    }

    fn field(name: &str, value: &str) -> String {
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
    }

    #[test]
    fn catalog_prefers_whisper_for_word_timings() {
        let ids: Vec<String> = catalog()
            .into_iter()
            .filter(|m| m.has(Capability::Transcribe))
            .map(|m| m.model_id)
            .collect();
        assert_eq!(ids, ["whisper-1", "gpt-transcribe"]);
        assert_eq!(spec("whisper-1").lifecycle, deprecated("2027-02-26"));
        assert_eq!(
            spec("gpt-transcribe").pricing,
            Pricing::PerSecond { usd: 0.000075 }
        );
    }

    #[test]
    fn multipart_boundary_never_occurs_in_payload() {
        let mut probe = Multipart::new();
        probe.text("x", "");
        let boundary = probe.boundary.clone();
        let mut form = Multipart::new();
        form.boundary = boundary.clone();
        form.file("file", "a\"b\r\n.wav", "audio/wav", boundary.as_bytes());
        let (ct, body) = form.finish();
        let used = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        assert_ne!(used, boundary);
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{used}\r\n")));
        assert!(text.ends_with(&format!("--{used}--\r\n")));
        assert!(text.contains("filename=\"ab.wav\""), "{text}");
    }

    #[tokio::test]
    async fn transcribe_whisper_sends_multipart_with_word_granularity() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/audio/transcriptions",
            200,
            json!({"task": "transcribe", "language": "english", "duration": 2.5,
                   "text": " We're late. ",
                   "words": [{"word": "We're", "start": 0.1, "end": 0.42},
                             {"word": "late.", "start": 0.5, "end": 0.9},
                             {"word": "bad"}]}),
        )])
        .await;
        let out = transcribe(&ctx(&mock.base_url), &spec("whisper-1"), &transcribe_req())
            .await
            .unwrap();
        assert_eq!(out.text, "We're late.");
        assert_eq!(
            out.words,
            vec![
                TranscriptWord {
                    word: "We're".into(),
                    start_s: 0.1,
                    end_s: 0.42
                },
                TranscriptWord {
                    word: "late.".into(),
                    start_s: 0.5,
                    end_s: 0.9
                },
            ]
        );
        assert_eq!(out.model, "whisper-1");
        assert!((out.cost_usd.unwrap() - 0.00025).abs() < 1e-12);

        let r = &mock.requests_to("/v1/audio/transcriptions")[0];
        assert_eq!(r.header("authorization"), Some(&*format!("Bearer {KEY}")));
        assert!(r.query.is_empty());
        let ct = r.header("content-type").unwrap();
        let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        let b = body_str(r);
        assert!(b.contains(&field("model", "whisper-1")), "{b}");
        assert!(b.contains(&field("response_format", "verbose_json")), "{b}");
        assert!(
            b.contains(&field("timestamp_granularities[]", "word")),
            "{b}"
        );
        assert!(b.contains(&field("language", "en")), "{b}");
        assert!(b.contains(&field("prompt", "Mara, Pier 9")), "{b}");
        assert!(b.contains(
            "Content-Disposition: form-data; name=\"file\"; filename=\"take-3.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\nRIFF\x01\x02WAVEdata\r\n"
        ));
        assert!(b.ends_with(&format!("--{boundary}--\r\n")));
        assert!(!b.contains(KEY));
    }

    #[tokio::test]
    async fn transcribe_gpt_transcribe_is_text_only_json() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/audio/transcriptions",
            200,
            json!({"text": "Run."}),
        )])
        .await;
        let req = TranscribeRequest {
            filename: String::new(),
            language: None,
            prompt: None,
            ..transcribe_req()
        };
        let out = transcribe(&ctx(&mock.base_url), &spec("gpt-transcribe"), &req)
            .await
            .unwrap();
        assert_eq!(out.text, "Run.");
        assert!(out.words.is_empty());
        assert_eq!(out.cost_usd, None);
        let b = body_str(&mock.requests_to("/v1/audio/transcriptions")[0]);
        assert!(b.contains(&field("model", "gpt-transcribe")));
        assert!(b.contains(&field("response_format", "json")));
        assert!(!b.contains("timestamp_granularities"));
        assert!(!b.contains("name=\"language\"") && !b.contains("name=\"prompt\""));
        assert!(b.contains("filename=\"audio.wav\""), "{b}");
    }

    #[tokio::test]
    async fn transcribe_maps_auth_and_http_failures() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/v1/audio/transcriptions",
                401,
                json!({"error": {"message": format!("Incorrect API key provided: {KEY}")}}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/v1/audio/transcriptions",
                400,
                json!({"error": {"message": "Invalid file format."}}),
            )
            .times(1),
            MockRoute::json("POST", "/v1/audio/transcriptions", 200, json!({"x": 1})),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let s = spec("whisper-1");
        let err = transcribe(&c, &s, &transcribe_req()).await.unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::Auth));
        assert!(!err.to_string().contains(KEY), "{err}");
        let err = transcribe(&c, &s, &transcribe_req()).await.unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::BadRequest));
        let err = transcribe(&c, &s, &transcribe_req()).await.unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::Upstream));

        let no_key = ProviderCtx {
            api_key: None,
            ..ctx(&mock.base_url)
        };
        let err = transcribe(&no_key, &s, &transcribe_req())
            .await
            .unwrap_err();
        assert_eq!(kind(&err), Some(ProviderFailureKind::Auth));
        assert_eq!(mock.requests().len(), 3, "no request without a key");
    }
}
