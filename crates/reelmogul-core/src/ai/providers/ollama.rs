// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Ollama adapter (native API at the server root, not the `/v1` shim).
//!
//! - Detection: `GET /api/version`; models: `GET /api/tags`; capabilities per
//!   model: `POST /api/show` (`capabilities: ["completion", "vision", …]`).
//! - Text: `POST /api/chat` (non-streaming). Structured output uses `format`
//!   with the JSON schema; Ollama Cloud models (`…:cloud` / `…-cloud` tags) are
//!   not claimed to support it.
//! - Images: `POST /api/generate` returning `{"image": "<b64>"}`. Only Ollama
//!   ≤ 0.32.5 on macOS shipped this (removed in 0.32.6), so routing only reaches
//!   it for models whose `/api/show` capabilities include `image`.
//! - Speech: `POST /v1/audio/speech` returning WAV.
//! - Onboarding helpers: [`detect`], [`recommended_models`], [`pull`].
//!
//! Thinking: requests never send `think`. Thinking-capable models then use
//! their default (reasoning arrives separately in `message.thinking`, the
//! answer in `message.content`), and non-thinking models are never sent a
//! field some versions reject. Inline `<think>…</think>` blocks from older
//! servers are stripped from the answer.
//!
//! The optional API key (Ollama Cloud at `https://ollama.com`) is sent only as
//! `Authorization: Bearer`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

use crate::CoreError;
use crate::ai::http::{decode_b64, extract_error_message, send, send_json};
use crate::ai::request::*;
use crate::ai::spec::{Capability, ModelConstraints, ModelSpec, Pricing, VoiceOption};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";

const PROVIDER_ID: &str = "ollama";
/// Context window requested for local text generation.
const NUM_CTX: u32 = 32_768;
/// Most models inspected with `/api/show` during one verify.
const MAX_DISCOVERED: usize = 50;
/// `/v1/audio/speech` input limit.
const SPEECH_MAX_CHARS: usize = 4096;
/// Pause inserted between spoken lines when several are joined.
const LINE_GAP_S: f64 = 0.3;
const DETECT_TIMEOUT: Duration = Duration::from_secs(2);
/// A pull is abandoned when the server sends nothing for this long.
const PULL_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Upper bound for a whole pull (large models on slow links).
const PULL_TOTAL_TIMEOUT: Duration = Duration::from_secs(12 * 3600);
const NOT_RUNNING: &str =
    "Ollama isn't running on this computer. Open the Ollama app, then try again.";

// ---------------------------------------------------------------------------
// Catalog and onboarding recommendations
// ---------------------------------------------------------------------------

/// A model the onboarding screen suggests downloading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct RecommendedModel {
    /// Ollama model tag to pull, e.g. `gemma4:e4b`.
    pub name: String,
    /// Approximate download size in GB; `None` when not documented.
    pub size_gb: Option<f32>,
    /// Smallest computer memory (GB) it runs comfortably on.
    pub min_ram_gb: u32,
    /// What the studio uses it for, in plain words.
    pub purpose: String,
}

/// Models suggested for one-click download, smallest first per purpose.
pub fn recommended_models() -> Vec<RecommendedModel> {
    let rec = |name: &str, size_gb: Option<f32>, min_ram_gb: u32, purpose: &str| RecommendedModel {
        name: name.to_string(),
        size_gb,
        min_ram_gb,
        purpose: purpose.to_string(),
    };
    vec![
        rec(
            "gemma4:e4b",
            Some(6.6),
            16,
            "Writing, scene breakdowns and reviewing stills. Best for 16 GB computers.",
        ),
        rec(
            "gemma4:12b",
            Some(8.0),
            24,
            "Stronger writing and reviewing stills, with a longer memory for big scripts.",
        ),
        rec(
            "gemma4:26b",
            Some(17.0),
            32,
            "The best local writer and reviewer. Needs a 32 GB computer.",
        ),
        rec("phonon", None, 8, "Character voices for dialogue."),
    ]
}

fn catalog_text(id: &str, name: &str, ctx_k: u32, size_gb: f32, ram: u32) -> ModelSpec {
    ModelSpec {
        capabilities: vec![
            Capability::TextWrite,
            Capability::TextStructured,
            Capability::VisionImage,
        ],
        pricing: Pricing::Free,
        note: format!(
            "Recommended download (~{size_gb} GB, needs {ram} GB of memory, {ctx_k}K context). Runs privately on this computer."
        ),
        ..ModelSpec::new(PROVIDER_ID, id, name)
    }
}

/// Researched baseline: the recommended models (not necessarily downloaded).
/// Live models come from [`verify`].
pub fn catalog() -> Vec<ModelSpec> {
    vec![
        catalog_text("gemma4:e4b", "Gemma 4 E4B", 128, 6.6, 16),
        catalog_text("gemma4:12b", "Gemma 4 12B", 256, 8.0, 24),
        catalog_text("gemma4:26b", "Gemma 4 26B", 256, 17.0, 32),
        ModelSpec {
            capabilities: vec![Capability::Speech],
            pricing: Pricing::Free,
            constraints: ModelConstraints {
                max_input_chars: Some(SPEECH_MAX_CHARS as u32),
                ..ModelConstraints::default()
            },
            note: "Recommended download for character voices (24 kHz WAV). Runs privately on this computer.".to_string(),
            ..ModelSpec::new(PROVIDER_ID, "phonon", "Phonon voices")
        },
    ]
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn with_auth(ctx: &ProviderCtx, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match ctx
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        Some(k) => req.bearer_auth(k),
        None => req,
    }
}

fn upstream(msg: impl Into<String>) -> CoreError {
    ProviderFailure::new(ProviderFailureKind::Upstream, msg).into()
}

/// Ollama Cloud models run remotely and do not honor `format` schemas.
fn is_cloud_model(name: &str) -> bool {
    name.ends_with(":cloud") || name.ends_with("-cloud")
}

fn is_loopback(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    if let Some(host) = url.domain() {
        return host.eq_ignore_ascii_case("localhost");
    }
    // IP literal: parse the bracket-free form (`host_str` keeps IPv6 brackets).
    url.host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|h| h.parse::<std::net::IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback())
}

/// Validates an Ollama model tag before it is sent anywhere.
fn validate_model_name(name: &str) -> Result<(), CoreError> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
        && !name.split('/').any(|seg| seg == "." || seg == "..");
    if ok {
        Ok(())
    } else {
        Err(CoreError::InvalidInput(format!(
            "not a valid Ollama model name: {:?}",
            name.chars().take(140).collect::<String>()
        )))
    }
}

// ---------------------------------------------------------------------------
// Detection and verification
// ---------------------------------------------------------------------------

async fn version(ctx: &ProviderCtx) -> Result<String, CoreError> {
    let v = send_json(
        ctx,
        with_auth(ctx, ctx.http.get(ctx.url("api/version"))).timeout(DETECT_TIMEOUT),
    )
    .await?;
    Ok(v.get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

/// Returns Ollama's version when the server at `ctx.base_url` answers within
/// two seconds, else `None`. Cheap enough to call when onboarding opens.
pub async fn detect(ctx: &ProviderCtx) -> Option<String> {
    version(ctx).await.ok()
}

/// Maps `/api/show` capability strings to studio capabilities.
fn map_capabilities(name: &str, caps: &[&str]) -> Vec<Capability> {
    let has = |c: &str| caps.contains(&c);
    let mut out = Vec::new();
    if has("completion") {
        out.push(Capability::TextWrite);
        if !is_cloud_model(name) {
            out.push(Capability::TextStructured);
        }
    }
    if has("vision") && has("completion") {
        out.push(Capability::VisionImage);
    }
    if has("image") {
        out.push(Capability::ImageGenerate);
    }
    if has("speech") {
        out.push(Capability::Speech);
    }
    out
}

/// Voices advertised by a TTS model, wherever `/api/show` puts them: a
/// top-level `voices`, or a `model_info` key ending in `voices`. Entries may be
/// strings or `{id|name, description}` objects.
fn voices_from_show(show: &Value) -> Vec<VoiceOption> {
    let mut lists: Vec<&Value> = Vec::new();
    if let Some(v) = show.get("voices") {
        lists.push(v);
    }
    if let Some(info) = show.get("model_info").and_then(Value::as_object) {
        lists.extend(
            info.iter()
                .filter(|(k, _)| k.to_ascii_lowercase().ends_with("voices"))
                .map(|(_, v)| v),
        );
    }
    let mut out: Vec<VoiceOption> = Vec::new();
    for item in lists.into_iter().filter_map(Value::as_array).flatten() {
        let (id, description) = match item {
            Value::String(s) => (s.clone(), String::new()),
            Value::Object(o) => {
                let id = o
                    .get("id")
                    .or_else(|| o.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let desc = o
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                (id, desc)
            }
            _ => continue,
        };
        if !id.trim().is_empty() && !out.iter().any(|v| v.id == id) {
            out.push(VoiceOption {
                label: id.clone(),
                id,
                description,
            });
        }
    }
    out
}

/// Builds a discovered spec from a `/api/tags` entry and its `/api/show`
/// body. `None` when the model has nothing the studio can use (embeddings).
fn spec_from_show(tag: &Value, show: Option<&Value>) -> Option<ModelSpec> {
    let name = tag
        .get("name")
        .or_else(|| tag.get("model"))
        .and_then(Value::as_str)?;
    let reported: Option<Vec<&str>> = show
        .and_then(|s| s.get("capabilities"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect());
    let capabilities = match &reported {
        Some(caps) => map_capabilities(name, caps),
        // Servers too old to report capabilities: assume a chat model.
        None => map_capabilities(name, &["completion"]),
    };
    if capabilities.is_empty() {
        return None;
    }
    let param_size = tag
        .pointer("/details/parameter_size")
        .or_else(|| show.and_then(|s| s.pointer("/details/parameter_size")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let display = match param_size {
        Some(p) => format!("{name} ({p})"),
        None => name.to_string(),
    };
    let mut constraints = ModelConstraints::default();
    if capabilities.contains(&Capability::Speech) {
        constraints.max_input_chars = Some(SPEECH_MAX_CHARS as u32);
        constraints.voices = show.map(voices_from_show).unwrap_or_default();
    }
    let note = if is_cloud_model(name) {
        "Ollama Cloud model (runs on Ollama's servers)"
    } else if reported.is_none() {
        "Downloaded in Ollama (capabilities not reported; assumed a writing model)"
    } else {
        "Downloaded in Ollama; runs privately on this computer"
    };
    Some(ModelSpec {
        capabilities,
        constraints,
        pricing: Pricing::Free,
        note: note.to_string(),
        source: "discovered".to_string(),
        ..ModelSpec::new(PROVIDER_ID, name, &display)
    })
}

fn not_reachable(ctx: &ProviderCtx, err: &CoreError) -> VerifyResult {
    let msg = err.to_string();
    let kind = failure_kind_of(&msg).unwrap_or(ProviderFailureKind::Network);
    let message = match kind {
        ProviderFailureKind::Auth => {
            "Ollama rejected the API key. Check the key in your Ollama account settings."
                .to_string()
        }
        ProviderFailureKind::Network | ProviderFailureKind::Upstream
            if is_loopback(&ctx.base_url) =>
        {
            NOT_RUNNING.to_string()
        }
        _ => format!("Could not reach Ollama at {}. ({msg})", ctx.base_url),
    };
    VerifyResult {
        ok: false,
        message,
        models: Vec::new(),
        failure: Some(kind),
    }
}

/// Checks the server is running and discovers downloaded models with their
/// real capabilities. Succeeds (ok) with zero models, telling the user to
/// download one. Only downloaded models are returned; recommendations live in
/// [`catalog`] / [`recommended_models`].
pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    let version = match version(ctx).await {
        Ok(v) => Some(v),
        Err(e) => {
            // Ollama Cloud may not expose /api/version; only a network-level
            // failure means "not running".
            let kind = failure_kind_of(&e.to_string());
            if matches!(
                kind,
                Some(ProviderFailureKind::Network | ProviderFailureKind::Upstream) | None
            ) {
                return Ok(not_reachable(ctx, &e));
            }
            None
        }
    };
    let tags = match send_json(ctx, with_auth(ctx, ctx.http.get(ctx.url("api/tags")))).await {
        Ok(t) => t,
        Err(e) => return Ok(not_reachable(ctx, &e)),
    };
    let entries: Vec<Value> = tags
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut models = Vec::new();
    for tag in entries.iter().take(MAX_DISCOVERED) {
        let Some(name) = tag
            .get("name")
            .or_else(|| tag.get("model"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let show = send_json(
            ctx,
            with_auth(
                ctx,
                ctx.http
                    .post(ctx.url("api/show"))
                    .json(&json!({ "model": name })),
            ),
        )
        .await
        .ok();
        if let Some(spec) = spec_from_show(tag, show.as_ref()) {
            models.push(spec);
        }
    }

    let label = match version.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => format!("Ollama {v}"),
        None => "Ollama".to_string(),
    };
    let mut message = match models.len() {
        0 if entries.is_empty() => format!(
            "{label} is running, but no models are downloaded yet. Download a recommended model to start."
        ),
        0 => format!(
            "{label} is running, but none of its models can write or speak. Download a recommended model to start."
        ),
        1 => format!("{label} is running with 1 model."),
        n => format!("{label} is running with {n} models."),
    };
    if entries.len() > MAX_DISCOVERED {
        message.push_str(&format!(" Showing the first {MAX_DISCOVERED}."));
    }
    if !models.is_empty() && !models.iter().any(|m| m.has(Capability::ImageGenerate)) {
        message.push_str(
            " Ollama can't generate images in current versions, so connect another service for storyboard stills.",
        );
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

/// Removes inline `<think>…</think>` reasoning some servers leave in content.
fn strip_think(text: &str) -> String {
    let mut out = text.to_string();
    while let Some(start) = out.find("<think>") {
        match out[start..].find("</think>") {
            Some(end) => out.replace_range(start..start + end + "</think>".len(), ""),
            None => break,
        }
    }
    out.trim().to_string()
}

fn chat_body(spec: &ModelSpec, req: &TextRequest) -> Value {
    let mut messages = Vec::new();
    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        messages.push(json!({"role": "system", "content": sys}));
    }
    let mut prompt = req.prompt.clone();
    if req.json_schema.is_some() {
        // Ollama recommends grounding `format` in the prompt too.
        prompt.push_str("\n\nRespond only with JSON matching the provided schema.");
    }
    let mut user = json!({"role": "user", "content": prompt});
    if !req.images.is_empty() {
        user["images"] = Value::Array(req.images.iter().map(|i| json!(i.base64())).collect());
    }
    messages.push(user);
    let mut body = json!({
        "model": spec.model_id,
        "stream": false,
        "messages": messages,
    });
    if let Some(schema) = &req.json_schema {
        body["format"] = schema.clone();
    }
    let mut options = serde_json::Map::new();
    if !is_cloud_model(&spec.model_id) {
        options.insert("num_ctx".into(), json!(NUM_CTX));
    }
    if req.max_output_tokens > 0 {
        options.insert("num_predict".into(), json!(req.max_output_tokens));
    }
    if !options.is_empty() {
        body["options"] = Value::Object(options);
    }
    body
}

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let body = chat_body(spec, req);
    let resp = send_json(
        ctx,
        with_auth(ctx, ctx.http.post(ctx.url("api/chat")).json(&body)),
    )
    .await?;
    if let Some(err) = resp.get("error").and_then(Value::as_str) {
        return Err(upstream(ctx.redact(err)));
    }
    let content = resp
        .pointer("/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream("Ollama response had no message content"))?;
    let text = strip_think(content);
    if text.is_empty() {
        return Err(upstream(format!(
            "{} returned an empty reply (done_reason: {}).",
            spec.display_name,
            resp.get("done_reason")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    let count = |k: &str| {
        resp.get(k)
            .and_then(Value::as_u64)
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
    };
    Ok(TextOutput {
        text,
        model: resp
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&spec.model_id)
            .to_string(),
        usage: Usage {
            input_tokens: count("prompt_eval_count"),
            output_tokens: count("eval_count"),
        },
        cost_usd: Some(0.0),
    })
}

// ---------------------------------------------------------------------------
// Images (Ollama ≤ 0.32.5 experimental; future-proof)
// ---------------------------------------------------------------------------

/// Width × height for an aspect ratio and long edge, multiples of 16.
fn image_dims(aspect: &str, long_edge_px: u32) -> (u32, u32) {
    let long = if long_edge_px == 0 {
        1024
    } else {
        long_edge_px.clamp(256, 2048)
    };
    let (a, b) = aspect
        .split_once(':')
        .and_then(|(a, b)| Some((a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?)))
        .filter(|(a, b)| *a > 0.0 && *b > 0.0)
        .unwrap_or((16.0, 9.0));
    let round16 = |v: f64| ((v / 16.0).round() as u32).max(1) * 16;
    let long_f = f64::from(long);
    if a >= b {
        (round16(long_f), round16(long_f * b / a))
    } else {
        (round16(long_f * a / b), round16(long_f))
    }
}

fn image_mime(bytes: &[u8]) -> (&'static str, &'static str) {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ("image/jpeg", "jpg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ("image/webp", "webp")
    } else {
        ("image/png", "png")
    }
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    let (width, height) = image_dims(&req.aspect_ratio, req.long_edge_px);
    let mut prompt = req.prompt.clone();
    if let Some(neg) = req
        .negative_prompt
        .as_deref()
        .filter(|n| !n.trim().is_empty())
    {
        prompt.push_str(&format!("\nAvoid: {}", neg.trim()));
    }
    let body = json!({
        "model": spec.model_id,
        "prompt": prompt,
        "width": width,
        "height": height,
        "stream": false,
    });
    let resp = send_json(
        ctx,
        with_auth(ctx, ctx.http.post(ctx.url("api/generate")).json(&body)),
    )
    .await?;
    if let Some(err) = resp.get("error").and_then(Value::as_str) {
        return Err(upstream(ctx.redact(err)));
    }
    let b64 = resp
        .get("image")
        .and_then(Value::as_str)
        .or_else(|| resp.pointer("/images/0").and_then(Value::as_str))
        .ok_or_else(|| {
            upstream(format!(
                "{} returned no image. This Ollama version may not support image generation.",
                spec.display_name
            ))
        })?;
    let bytes = decode_b64(b64)?;
    let (mime, ext) = image_mime(&bytes);
    Ok(MediaOutput {
        bytes,
        mime_type: mime.to_string(),
        ext: ext.to_string(),
        model: spec.model_id.clone(),
        cost_usd: Some(0.0),
    })
}

// ---------------------------------------------------------------------------
// Speech
// ---------------------------------------------------------------------------

/// Splits text into pieces of at most `max` chars at whitespace.
fn split_text(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > max {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            let head: String = word.chars().take(max).collect();
            word = word.chars().skip(max).collect();
            out.push(head);
        }
        let extra = usize::from(!cur.is_empty());
        if cur.chars().count() + extra + word.chars().count() > max {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `(fmt chunk body, data chunk body)` of a RIFF/WAVE file.
fn wav_parts(b: &[u8]) -> Option<(&[u8], &[u8])> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut fmt = None;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let size = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().ok()?) as usize;
        let start = pos + 8;
        // Streamed WAVs may carry a placeholder size; clamp to what arrived.
        let end = start.saturating_add(size).min(b.len());
        match id {
            b"fmt " => fmt = Some(&b[start..end]),
            b"data" => return Some((fmt?, &b[start..end])),
            _ => {}
        }
        pos = end + (size & 1);
    }
    None
}

fn build_wav(fmt: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + fmt.len() + 28);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + 8 + fmt.len() + 8 + data.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    out.extend_from_slice(fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// Bytes of silence for the pause between lines, from an untrusted `fmt`
/// chunk. Only plain PCM with sane parameters is accepted, and the gap is
/// capped at one second of audio, so a hostile header cannot force a huge
/// allocation.
fn gap_bytes(fmt: &[u8]) -> Result<usize, CoreError> {
    let bad = || upstream("Ollama speech returned a WAV header with unsupported parameters");
    if fmt.len() < 16 {
        return Err(bad());
    }
    let u16_at = |i: usize| u16::from_le_bytes([fmt[i], fmt[i + 1]]);
    let format = u16_at(0);
    let channels = u16_at(2);
    let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
    let bits = u16_at(14);
    if format != 1
        || !(1..=8).contains(&channels)
        || !(8_000..=192_000).contains(&rate)
        || !matches!(bits, 8 | 16 | 24 | 32)
    {
        return Err(bad());
    }
    let align = usize::from(channels) * usize::from(bits / 8);
    let one_second = (rate as usize).checked_mul(align).ok_or_else(bad)?;
    let frames = (f64::from(rate) * LINE_GAP_S) as usize;
    Ok(frames.saturating_mul(align).min(one_second))
}

/// Joins WAV segments (same format) with a short pause between them.
fn concat_wavs(segments: &[Vec<u8>]) -> Result<Vec<u8>, CoreError> {
    if segments.len() == 1 {
        return Ok(segments[0].clone());
    }
    let mut fmt0: Option<&[u8]> = None;
    let mut data = Vec::new();
    for (i, seg) in segments.iter().enumerate() {
        let (fmt, pcm) = wav_parts(seg)
            .ok_or_else(|| upstream("Ollama speech returned audio that is not WAV"))?;
        match fmt0 {
            None => fmt0 = Some(fmt),
            Some(f) if f != fmt => {
                return Err(upstream(
                    "Ollama speech returned WAV segments in different formats",
                ));
            }
            Some(_) => {}
        }
        if i > 0 {
            let gap = gap_bytes(fmt)?;
            data.resize(data.len().saturating_add(gap), 0);
        }
        data.extend_from_slice(pcm);
    }
    Ok(build_wav(fmt0.unwrap_or_default(), &data))
}

/// Speaks every line (one request per ≤4096-char piece, each with the line's
/// voice) and joins the results into one WAV. With no cast voice the model's
/// first advertised voice is used, else the server default.
pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    let mut segments = Vec::new();
    for line in &req.lines {
        let voice = spec.voice_for(line.voice_id.as_deref())?;
        for piece in split_text(&line.text, SPEECH_MAX_CHARS) {
            let mut body = json!({
                "model": spec.model_id,
                "input": piece,
                "response_format": "wav",
            });
            if let Some(v) = &voice {
                body["voice"] = json!(v);
            }
            let resp = send(
                ctx,
                with_auth(ctx, ctx.http.post(ctx.url("v1/audio/speech")).json(&body)),
            )
            .await?;
            if resp.is_json() || resp.bytes.is_empty() {
                return Err(upstream(format!(
                    "Ollama speech returned no audio: {}",
                    ctx.redact(&extract_error_message(&resp.bytes))
                )));
            }
            segments.push(resp.bytes);
        }
    }
    if segments.is_empty() {
        return Err(CoreError::InvalidInput("speech request has no text".into()));
    }
    Ok(Submission::Done(MediaOutput {
        bytes: concat_wavs(&segments)?,
        mime_type: "audio/wav".to_string(),
        ext: "wav".to_string(),
        model: spec.model_id.clone(),
        cost_usd: Some(0.0),
    }))
}

// ---------------------------------------------------------------------------
// Pull (one-click download from onboarding)
// ---------------------------------------------------------------------------

/// Download progress for [`pull`], summed across every layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct PullProgress {
    /// Ollama's status line ("pulling manifest", "pulling 6a0746a1ec1a",
    /// "verifying sha256 digest", "writing manifest", "success").
    pub status: String,
    /// Bytes as f64: exact below 2^53 and representable in TypeScript.
    pub completed_bytes: f64,
    pub total_bytes: f64,
}

#[derive(Default)]
struct PullState {
    /// digest → (completed, total)
    layers: BTreeMap<String, (u64, u64)>,
    success: bool,
}

impl PullState {
    /// Applies one NDJSON line; returns progress to report.
    fn apply(&mut self, line: &Value) -> Result<PullProgress, String> {
        if let Some(err) = line.get("error").and_then(Value::as_str) {
            return Err(err.to_string());
        }
        let status = line
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(digest) = line.get("digest").and_then(Value::as_str) {
            let entry = self.layers.entry(digest.to_string()).or_default();
            if let Some(t) = line.get("total").and_then(Value::as_u64) {
                entry.1 = t;
            }
            if let Some(c) = line.get("completed").and_then(Value::as_u64) {
                entry.0 = entry.0.max(c);
            }
        }
        if status == "success" {
            self.success = true;
            for l in self.layers.values_mut() {
                l.0 = l.1.max(l.0);
            }
        }
        Ok(PullProgress {
            status,
            completed_bytes: self.layers.values().map(|l| l.0).sum::<u64>() as f64,
            total_bytes: self.layers.values().map(|l| l.1).sum::<u64>() as f64,
        })
    }
}

fn pull_failure(ctx: &ProviderCtx, model: &str, msg: &str) -> CoreError {
    let lower = msg.to_ascii_lowercase();
    let kind = if lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("manifest unknown")
    {
        ProviderFailureKind::ModelUnavailable
    } else {
        ProviderFailureKind::Upstream
    };
    ProviderFailure::new(
        kind,
        ctx.redact(&format!("Could not download {model}: {msg}")),
    )
    .into()
}

fn pull_network(ctx: &ProviderCtx, e: &reqwest::Error) -> CoreError {
    ProviderFailure::new(
        ProviderFailureKind::Network,
        ctx.redact(&format!("could not reach Ollama: {e}")),
    )
    .into()
}

/// Downloads `model` into Ollama, streaming progress. Returns once Ollama
/// reports `success`. The download continues server-side if the app quits;
/// calling again resumes it.
pub async fn pull(
    ctx: &ProviderCtx,
    model: &str,
    mut on_progress: impl FnMut(PullProgress),
) -> Result<(), CoreError> {
    validate_model_name(model)?;
    let req = with_auth(
        ctx,
        ctx.http
            .post(ctx.url("api/pull"))
            .json(&json!({"model": model, "stream": true})),
    )
    .timeout(PULL_TOTAL_TIMEOUT);
    let mut resp = req.send().await.map_err(|e| pull_network(ctx, &e))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = resp.bytes().await.unwrap_or_default();
        let msg = ctx.redact(&extract_error_message(&body));
        let mut failure = ProviderFailure::from_http(status, &msg);
        failure.message = ctx.redact(&format!("Could not download {model}: {}", failure.message));
        return Err(failure.into());
    }

    let mut state = PullState::default();
    let mut buf: Vec<u8> = Vec::new();
    /// Longest progress line accepted; protects against a stream without newlines.
    const MAX_PENDING_LINE: usize = 1 << 20;
    let mut handle_line = |raw: &[u8], state: &mut PullState| -> Result<(), CoreError> {
        let text = String::from_utf8_lossy(raw);
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        let v: Value = serde_json::from_str(text)
            .map_err(|e| upstream(format!("Ollama sent an unreadable progress line: {e}")))?;
        let p = state.apply(&v).map_err(|m| pull_failure(ctx, model, &m))?;
        on_progress(p);
        Ok(())
    };
    loop {
        let chunk = tokio::time::timeout(PULL_IDLE_TIMEOUT, resp.chunk())
            .await
            .map_err(|_| {
                upstream(format!(
                    "Downloading {model} stalled: Ollama sent nothing for {} seconds.",
                    PULL_IDLE_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| pull_network(ctx, &e))?;
        let Some(chunk) = chunk else { break };
        buf.extend_from_slice(&chunk);
        while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            handle_line(&line, &mut state)?;
        }
        if buf.len() > MAX_PENDING_LINE {
            return Err(upstream(format!(
                "Ollama sent a progress line longer than {} KiB while downloading {model}.",
                MAX_PENDING_LINE / 1024
            )));
        }
    }
    handle_line(&buf, &mut state)?;
    if state.success {
        Ok(())
    } else {
        Err(upstream(format!(
            "Downloading {model} ended before Ollama reported success. Try again to resume."
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};

    fn ctx(base: &str, key: Option<&str>) -> ProviderCtx {
        ProviderCtx {
            provider_id: "ollama".into(),
            base_url: base.to_string(),
            api_key: key.map(str::to_string),
            http: reqwest::Client::new(),
        }
    }

    fn tag(name: &str, params: &str) -> Value {
        json!({"name": name, "model": name, "size": 1, "digest": "d",
               "details": {"family": "gemma", "parameter_size": params, "quantization_level": "Q4_K_M"}})
    }

    fn wav(samples: &[i16]) -> Vec<u8> {
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1u16.to_le_bytes()); // PCM
        fmt.extend_from_slice(&1u16.to_le_bytes()); // mono
        fmt.extend_from_slice(&24_000u32.to_le_bytes());
        fmt.extend_from_slice(&48_000u32.to_le_bytes());
        fmt.extend_from_slice(&2u16.to_le_bytes());
        fmt.extend_from_slice(&16u16.to_le_bytes());
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        build_wav(&fmt, &data)
    }

    #[test]
    fn catalog_and_recommendations_are_free_local_models() {
        let cat = catalog();
        assert_eq!(cat.len(), 4);
        assert!(cat.iter().all(|m| m.pricing == Pricing::Free
            && m.provider_id == "ollama"
            && m.source == "catalog"));
        let e4b = cat.iter().find(|m| m.model_id == "gemma4:e4b").unwrap();
        assert!(e4b.has(Capability::TextStructured) && e4b.has(Capability::VisionImage));
        assert!(e4b.note.contains("6.6 GB") && e4b.note.contains("16 GB"));
        assert!(
            cat.iter()
                .any(|m| m.model_id == "phonon" && m.has(Capability::Speech))
        );
        let rec = recommended_models();
        assert_eq!(rec[0].name, "gemma4:e4b");
        assert!(rec.iter().all(|r| validate_model_name(&r.name).is_ok()));
        assert!(rec.iter().all(|r| cat.iter().any(|m| m.model_id == r.name)));
    }

    #[test]
    fn validates_model_names() {
        assert!(validate_model_name("gemma4:e4b").is_ok());
        assert!(validate_model_name("hf.co/org/Model-GGUF:Q4_K_M").is_ok());
        assert!(validate_model_name("").is_err());
        assert!(validate_model_name("x; rm -rf /").is_err());
        assert!(validate_model_name("../../etc?x=1").is_err());
        assert!(validate_model_name(&"a".repeat(129)).is_err());
        assert!(validate_model_name(".").is_err());
        assert!(validate_model_name("..").is_err());
        assert!(validate_model_name("org/../x").is_err());
    }

    #[test]
    fn loopback_detection_parses_the_host() {
        assert!(is_loopback("http://127.0.0.1:11434"));
        assert!(is_loopback("http://localhost:11434/"));
        assert!(is_loopback("http://[::1]:11434"));
        assert!(!is_loopback("http://localhost.evil.com:11434"));
        assert!(!is_loopback("http://127.0.0.1.nip.io"));
        assert!(!is_loopback("http://10.0.0.5:11434"));
        assert!(!is_loopback("not a url"));
    }

    #[test]
    fn maps_capabilities_and_cloud_models() {
        use Capability as C;
        assert_eq!(
            map_capabilities("gemma4:12b", &["completion", "vision", "tools", "thinking"]),
            vec![C::TextWrite, C::TextStructured, C::VisionImage]
        );
        assert_eq!(
            map_capabilities("gpt-oss:120b-cloud", &["completion", "tools"]),
            vec![C::TextWrite]
        );
        assert_eq!(
            map_capabilities("qwen3-vl:235b-cloud", &["completion", "vision"]),
            vec![C::TextWrite, C::VisionImage]
        );
        assert!(map_capabilities("nomic-embed-text", &["embedding"]).is_empty());
        assert_eq!(
            map_capabilities("x/z-image-turbo", &["image"]),
            vec![C::ImageGenerate]
        );
        assert_eq!(map_capabilities("phonon", &["speech"]), vec![C::Speech]);
    }

    #[test]
    fn helpers_strip_think_split_text_and_size_images() {
        assert_eq!(strip_think("<think>hmm</think>\nFADE IN."), "FADE IN.");
        assert_eq!(strip_think("plain"), "plain");
        let parts = split_text("aaa bbb ccc dddddddd", 7);
        assert_eq!(parts, vec!["aaa bbb", "ccc", "ddddddd", "d"]);
        assert!(parts.iter().all(|p| p.chars().count() <= 7));
        assert_eq!(image_dims("16:9", 1024), (1024, 576));
        assert_eq!(image_dims("9:16", 0), (576, 1024));
        assert_eq!(image_dims("1:1", 5000), (2048, 2048));
        assert_eq!(image_dims("junk", 1024), (1024, 576));
    }

    #[test]
    fn concatenates_wav_segments_with_a_pause() {
        let joined = concat_wavs(&[wav(&[1, 2]), wav(&[3])]).unwrap();
        let (fmt, data) = wav_parts(&joined).unwrap();
        assert_eq!(fmt.len(), 16);
        let gap = (24_000.0 * LINE_GAP_S) as usize * 2;
        assert_eq!(data.len(), 4 + gap + 2);
        assert_eq!(&data[..4], &[1, 0, 2, 0]);
        assert_eq!(&data[data.len() - 2..], &[3, 0]);
        assert!(concat_wavs(&[wav(&[1]), b"not a wav".to_vec()]).is_err());
    }

    #[test]
    fn rejects_hostile_wav_headers_instead_of_allocating() {
        let hostile = |format: u16, channels: u16, rate: u32, bits: u16| {
            let mut fmt = Vec::new();
            fmt.extend_from_slice(&format.to_le_bytes());
            fmt.extend_from_slice(&channels.to_le_bytes());
            fmt.extend_from_slice(&rate.to_le_bytes());
            fmt.extend_from_slice(&u32::MAX.to_le_bytes());
            fmt.extend_from_slice(&u16::MAX.to_le_bytes()); // block align
            fmt.extend_from_slice(&bits.to_le_bytes());
            build_wav(&fmt, &[0, 0])
        };
        for seg in [
            hostile(1, 1, u32::MAX, 16),
            hostile(1, u16::MAX, 24_000, 16),
            hostile(1, 1, 24_000, 12),
            hostile(3, 1, 24_000, 32),
            hostile(1, 1, 100, 16),
        ] {
            assert!(concat_wavs(&[seg.clone(), seg]).is_err());
        }
        // Max sane parameters: gap stays bounded (0.3 s of 192 kHz 8ch 32-bit).
        let big = hostile(1, 8, 192_000, 32);
        let joined = concat_wavs(&[big.clone(), big]).unwrap();
        let (_, data) = wav_parts(&joined).unwrap();
        assert_eq!(data.len(), 4 + (192_000.0 * LINE_GAP_S) as usize * 32);
    }

    #[test]
    fn reads_voices_from_show_in_any_shape() {
        let show = json!({"model_info": {"phonon.voices": ["Zoey", {"name": "Max", "description": "gravelly"}]},
                          "voices": ["Zoey"]});
        let v = voices_from_show(&show);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].id, "Zoey");
        assert_eq!(v[1].description, "gravelly");
        assert!(voices_from_show(&json!({})).is_empty());
    }

    #[tokio::test]
    async fn verify_discovers_models_with_real_capabilities() {
        let mock = MockProvider::start(vec![
            MockRoute::json("GET", "/api/version", 200, json!({"version": "0.40.22"})),
            MockRoute::json(
                "GET",
                "/api/tags",
                200,
                json!({"models": [tag("gemma4:12b", "12B"), tag("nomic-embed-text:latest", "137M"),
                                  tag("gpt-oss:120b-cloud", "116.8B"), tag("phonon:latest", "")]}),
            ),
            MockRoute::json(
                "POST",
                "/api/show",
                200,
                json!({"capabilities": ["completion", "vision", "tools", "thinking"],
                       "model_info": {"gemma4.context_length": 262144}}),
            )
            .times(1),
            MockRoute::json("POST", "/api/show", 200, json!({"capabilities": ["embedding"]}))
                .times(1),
            MockRoute::json("POST", "/api/show", 200, json!({"capabilities": ["completion", "tools"]}))
                .times(1),
            MockRoute::json(
                "POST",
                "/api/show",
                200,
                json!({"capabilities": ["speech"], "model_info": {"phonon.voices": ["Zoey", "Max"]}}),
            )
            .times(1),
        ])
        .await;
        let v = verify(&ctx(&mock.base_url, None)).await.unwrap();
        assert!(v.ok, "{}", v.message);
        assert_eq!(v.failure, None);
        assert!(
            v.message
                .starts_with("Ollama 0.40.22 is running with 3 models."),
            "{}",
            v.message
        );
        assert!(v.message.contains("can't generate images"));
        let ids: Vec<&str> = v.models.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["gemma4:12b", "gpt-oss:120b-cloud", "phonon:latest"]
        );
        let g = &v.models[0];
        assert_eq!(g.display_name, "gemma4:12b (12B)");
        assert_eq!(g.source, "discovered");
        assert_eq!(g.pricing, Pricing::Free);
        assert!(g.has(Capability::TextStructured) && g.has(Capability::VisionImage));
        assert!(!v.models[1].has(Capability::TextStructured));
        assert_eq!(v.models[2].display_name, "phonon:latest");
        assert_eq!(v.models[2].constraints.voices.len(), 2);
        let shows = mock.requests_to("/api/show");
        assert_eq!(shows.len(), 4);
        assert_eq!(shows[0].json()["model"], "gemma4:12b");
        assert!(
            mock.requests()
                .iter()
                .all(|r| r.header("authorization").is_none())
        );
    }

    #[tokio::test]
    async fn verify_with_no_models_is_ok_and_says_to_download() {
        let mock = MockProvider::start(vec![
            MockRoute::json("GET", "/api/version", 200, json!({"version": "0.40.22"})),
            MockRoute::json("GET", "/api/tags", 200, json!({"models": []})),
        ])
        .await;
        let v = verify(&ctx(&mock.base_url, None)).await.unwrap();
        assert!(v.ok);
        assert!(v.models.is_empty());
        assert!(
            v.message.contains("no models are downloaded"),
            "{}",
            v.message
        );
        assert!(!v.message.contains("can't generate images"));
    }

    #[tokio::test]
    async fn verify_reports_not_running_and_detect_returns_none() {
        let c = ctx("http://127.0.0.1:9", None);
        let v = verify(&c).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.message, NOT_RUNNING);
        assert_eq!(v.failure, Some(ProviderFailureKind::Network));
        assert_eq!(detect(&c).await, None);
    }

    #[tokio::test]
    async fn verify_reports_bad_cloud_key_and_sends_bearer() {
        let mock = MockProvider::start(vec![
            MockRoute::json("GET", "/api/version", 401, json!({"error": "unauthorized"})),
            MockRoute::json("GET", "/api/tags", 401, json!({"error": "unauthorized"})),
        ])
        .await;
        let v = verify(&ctx(&mock.base_url, Some("ollama-key-123")))
            .await
            .unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
        assert!(v.message.contains("API key"));
        assert_eq!(
            mock.requests()[0].header("authorization"),
            Some("Bearer ollama-key-123")
        );
    }

    #[tokio::test]
    async fn detect_returns_version() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/api/version",
            200,
            json!({"version": "0.40.22"}),
        )])
        .await;
        assert_eq!(
            detect(&ctx(&mock.base_url, None)).await.as_deref(),
            Some("0.40.22")
        );
    }

    #[tokio::test]
    async fn text_sends_native_chat_with_schema_images_and_options() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/api/chat",
            200,
            json!({"model": "gemma4:12b", "message": {"role": "assistant", "content": "{\"ok\":true}",
                   "thinking": "reasoning"}, "done": true, "done_reason": "stop",
                   "prompt_eval_count": 42, "eval_count": 7}),
        )])
        .await;
        let c = ctx(&mock.base_url, Some("ollama-key-123"));
        let spec = catalog().remove(1);
        let out = text(
            &c,
            &spec,
            &TextRequest {
                system: Some("You review stills.".into()),
                prompt: "Is this consistent?".into(),
                images: vec![ImageInput {
                    mime_type: "image/png".into(),
                    bytes: Arc::new(vec![1, 2]),
                    role: RefRole::Character,
                    label: "Mara".into(),
                }],
                json_schema: Some(json!({"type": "object"})),
                max_output_tokens: 500,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "{\"ok\":true}");
        assert_eq!(
            out.usage,
            Usage {
                input_tokens: 42,
                output_tokens: 7
            }
        );
        assert_eq!(out.cost_usd, Some(0.0));
        let r = &mock.requests_to("/api/chat")[0];
        assert_eq!(r.header("authorization"), Some("Bearer ollama-key-123"));
        let b = r.json();
        assert_eq!(b["model"], "gemma4:12b");
        assert_eq!(b["stream"], false);
        assert!(b.get("think").is_none());
        assert_eq!(b["messages"][0]["role"], "system");
        assert_eq!(b["messages"][1]["images"][0], "AQI=");
        assert_eq!(b["format"], json!({"type": "object"}));
        assert_eq!(b["options"]["num_ctx"], NUM_CTX);
        assert_eq!(b["options"]["num_predict"], 500);
    }

    #[tokio::test]
    async fn text_maps_missing_model_and_cloud_has_no_num_ctx() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/chat",
                404,
                json!({"error": "model 'gemma4:26b' not found"}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/chat",
                200,
                json!({"message": {"content": "FADE IN."}, "done": true}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url, None);
        let err = text(&c, &catalog().remove(2), &TextRequest::default())
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            failure_kind_of(&err),
            Some(ProviderFailureKind::ModelUnavailable)
        );
        assert!(err.contains("not found"));

        let cloud = ModelSpec::new("ollama", "gpt-oss:120b-cloud", "gpt-oss");
        let out = text(
            &c,
            &cloud,
            &TextRequest {
                prompt: "Write".into(),
                ..TextRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "FADE IN.");
        assert_eq!(out.model, "gpt-oss:120b-cloud");
        assert!(
            mock.requests_to("/api/chat")[1]
                .json()
                .get("options")
                .is_none()
        );
    }

    #[tokio::test]
    async fn image_uses_generate_and_decodes_png() {
        use base64::Engine as _;
        let png = b"\x89PNG\r\n\x1a\nfake".to_vec();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/api/generate",
            200,
            json!({"model": "x/z-image-turbo", "image": b64, "done": true}),
        )])
        .await;
        let spec = ModelSpec {
            capabilities: vec![Capability::ImageGenerate],
            ..ModelSpec::new("ollama", "x/z-image-turbo", "Z-Image")
        };
        let out = image(
            &ctx(&mock.base_url, None),
            &spec,
            &ImageRequest {
                prompt: "Harbor at night".into(),
                negative_prompt: Some("text".into()),
                aspect_ratio: "16:9".into(),
                long_edge_px: 1280,
                ..ImageRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.bytes, png);
        assert_eq!(out.ext, "png");
        let b = mock.requests_to("/api/generate")[0].json();
        assert_eq!(b["width"], 1280);
        assert_eq!(b["height"], 720);
        assert_eq!(b["stream"], false);
        assert!(b["prompt"].as_str().unwrap().ends_with("Avoid: text"));
    }

    #[tokio::test]
    async fn speech_speaks_each_line_with_its_voice_and_joins_wav() {
        let mock = MockProvider::start(vec![
            MockRoute::bytes("POST", "/v1/audio/speech", "audio/wav", wav(&[5, 6])).times(1),
            MockRoute::bytes("POST", "/v1/audio/speech", "audio/wav", wav(&[7])),
        ])
        .await;
        let mut spec = catalog().remove(3);
        spec.constraints.voices = ["Zoey", "Max"]
            .map(|id| VoiceOption {
                id: id.into(),
                label: id.into(),
                description: String::new(),
            })
            .to_vec();
        let line = |text: &str, voice: Option<&str>| SpeechLine {
            speaker: "MARA".into(),
            text: text.into(),
            voice_id: voice.map(str::to_string),
            style: String::new(),
        };
        // A voice the model does not list is an error, never its first voice.
        let err = speech(
            &ctx(&mock.base_url, None),
            &spec,
            &SpeechRequest {
                lines: vec![line("We're late.", Some("Nobody"))],
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Nobody"), "{err}");
        let sub = speech(
            &ctx(&mock.base_url, None),
            &spec,
            &SpeechRequest {
                lines: vec![line("We're late.", Some("Max")), line("Run.", None)],
            },
        )
        .await
        .unwrap();
        let Submission::Done(out) = sub else {
            panic!("expected Done")
        };
        assert_eq!(out.mime_type, "audio/wav");
        let (_, data) = wav_parts(&out.bytes).unwrap();
        assert_eq!(&data[..4], &[5, 0, 6, 0]);
        assert_eq!(&data[data.len() - 2..], &[7, 0]);
        let reqs = mock.requests_to("/v1/audio/speech");
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].json()["voice"], "Max");
        assert_eq!(reqs[0].json()["input"], "We're late.");
        assert_eq!(reqs[0].json()["response_format"], "wav");
        assert_eq!(reqs[1].json()["voice"], "Zoey");
    }

    #[tokio::test]
    async fn pull_streams_summed_progress_until_success() {
        let ndjson = [
            json!({"status": "pulling manifest"}),
            json!({"status": "pulling aaa", "digest": "sha256:aaa", "total": 100}),
            json!({"status": "pulling aaa", "digest": "sha256:aaa", "total": 100, "completed": 40}),
            json!({"status": "pulling bbb", "digest": "sha256:bbb", "total": 50, "completed": 50}),
            json!({"status": "pulling aaa", "digest": "sha256:aaa", "total": 100, "completed": 100}),
            json!({"status": "verifying sha256 digest"}),
            json!({"status": "writing manifest"}),
            json!({"status": "success"}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let mock = MockProvider::start(vec![MockRoute::bytes(
            "POST",
            "/api/pull",
            "application/x-ndjson",
            ndjson.into_bytes(),
        )])
        .await;
        let mut seen = Vec::new();
        pull(&ctx(&mock.base_url, None), "gemma4:e4b", |p| seen.push(p))
            .await
            .unwrap();
        assert_eq!(seen.len(), 8);
        assert_eq!(seen[0].total_bytes, 0.0);
        assert_eq!(
            (seen[2].completed_bytes, seen[2].total_bytes),
            (40.0, 100.0)
        );
        assert_eq!(
            (seen[3].completed_bytes, seen[3].total_bytes),
            (90.0, 150.0)
        );
        assert_eq!(seen[7].status, "success");
        assert_eq!(seen[7].completed_bytes, 150.0);
        assert_eq!(
            mock.requests_to("/api/pull")[0].json(),
            json!({"model": "gemma4:e4b", "stream": true})
        );
    }

    #[tokio::test]
    async fn pull_surfaces_errors_and_rejects_bad_names() {
        let mock = MockProvider::start(vec![
            MockRoute::bytes(
                "POST",
                "/api/pull",
                "application/x-ndjson",
                b"{\"status\":\"pulling manifest\"}\n{\"error\":\"pull model manifest: file does not exist\"}\n".to_vec(),
            )
            .times(1),
            MockRoute::bytes(
                "POST",
                "/api/pull",
                "application/x-ndjson",
                b"{\"status\":\"pulling manifest\"}\n".to_vec(),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url, None);
        let err = pull(&c, "nope:1b", |_| {}).await.unwrap_err().to_string();
        assert_eq!(
            failure_kind_of(&err),
            Some(ProviderFailureKind::ModelUnavailable)
        );
        assert!(err.contains("file does not exist"));

        let err = pull(&c, "gemma4:e4b", |_| {})
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("before Ollama reported success"), "{err}");

        let before = mock.requests().len();
        assert!(matches!(
            pull(&c, "bad name!", |_| {}).await,
            Err(CoreError::InvalidInput(_))
        ));
        assert_eq!(mock.requests().len(), before);
    }
}
