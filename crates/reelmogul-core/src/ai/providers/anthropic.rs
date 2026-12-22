// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Anthropic (Claude) adapter: text writing, structured JSON output and image
//! understanding over the Messages API. Anthropic sells no image, video or
//! audio generation, so only `catalog`, `verify` and `text` exist here.
//!
//! Wire notes (API version [`API_VERSION`]):
//! - The key travels only in the `x-api-key` header.
//! - `temperature`, `top_p` and `top_k` were removed in this API version and
//!   are rejected with HTTP 400, so they are never sent.
//! - Requests asking for more than [`STREAM_ABOVE_TOKENS`] output tokens are
//!   streamed (SSE) so long generations are not cut by HTTP idle timeouts; the
//!   whole event stream is read and accumulated before returning.
//! - A refusal arrives as HTTP 200 with `stop_reason: "refusal"`.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::CoreError;
use crate::ai::http::{RawResponse, send, send_json};
use crate::ai::request::*;
use crate::ai::spec::{Capability, Lifecycle, ModelSpec, Pricing};

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// `anthropic-version` header value.
pub const API_VERSION: &str = "2026-10-21";

/// `max_tokens` used when the caller does not set one.
const DEFAULT_MAX_TOKENS: u32 = 16_000;
/// Hard output ceiling of every current Claude model.
const MAX_OUTPUT_TOKENS: u32 = 128_000;
/// Above this many output tokens the request is streamed.
const STREAM_ABOVE_TOKENS: u32 = 16_000;
/// Largest image the Messages API accepts.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Safety bound on `/v1/models` pagination.
const MAX_MODEL_PAGES: usize = 10;

const PROVIDER: &str = "anthropic";
const NAME: &str = "Anthropic";

fn text_caps() -> Vec<Capability> {
    vec![
        Capability::TextWrite,
        Capability::TextStructured,
        Capability::VisionImage,
    ]
}

/// Researched baseline catalog (2026-12). Order matters: routing keeps catalog
/// order on ties, so Anthropic's balanced default comes first.
pub fn catalog() -> Vec<ModelSpec> {
    let model = |id: &str, name: &str, input_usd: f64, output_usd: f64, note: &str| ModelSpec {
        capabilities: text_caps(),
        pricing: Pricing::PerMillionTokens {
            input_usd,
            output_usd,
        },
        note: note.to_string(),
        ..ModelSpec::new(PROVIDER, id, name)
    };
    vec![
        model(
            "claude-opus-5-5",
            "Claude Opus 5.5",
            4.0,
            20.0,
            "Balanced default for screenplays, director notes and continuity review.",
        ),
        model(
            "claude-fable-5-2",
            "Claude Fable 5.2",
            8.0,
            40.0,
            "Anthropic's strongest writer; always thinks before answering, so slower and pricier.",
        ),
        model(
            "claude-sonnet-5-5",
            "Claude Sonnet 5.5",
            2.0,
            10.0,
            "Fast, capable writing at half Opus's price.",
        ),
        model(
            "claude-haiku-5-5",
            "Claude Haiku 5.5",
            0.10,
            0.50,
            "Cheapest Claude for quick drafts and checks (price shown is for prompts up to 100K tokens).",
        ),
    ]
}

/// Adds the Anthropic auth/version headers. The key goes only here.
fn authed(req: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
    req.header("x-api-key", key)
        .header("anthropic-version", API_VERSION)
}

fn failure(kind: ProviderFailureKind, message: impl Into<String>) -> CoreError {
    ProviderFailure::new(kind, message).into()
}

// ---------------------------------------------------------------------------
// verify
// ---------------------------------------------------------------------------

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    let key = match ctx.require_key(NAME) {
        Ok(k) => k.to_string(),
        Err(_) => {
            // No key at all is a setup step, not a rejected key.
            return Ok(VerifyResult {
                ok: false,
                message: "Paste an Anthropic API key to connect.".to_string(),
                models: Vec::new(),
                failure: Some(ProviderFailureKind::Auth),
            });
        }
    };
    let mut listed: Vec<Value> = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_MODEL_PAGES {
        let mut path = "v1/models?limit=1000".to_string();
        if let Some(a) = &after {
            path.push_str("&after_id=");
            path.push_str(&query_escape(a));
        }
        let req = authed(ctx.http.get(ctx.url(&path)), &key);
        let body = match send_json(ctx, req).await {
            Ok(b) => b,
            Err(e) => return Ok(not_ok(ctx, &e.to_string())),
        };
        if let Some(arr) = body.get("data").and_then(Value::as_array) {
            listed.extend(arr.iter().cloned());
        }
        let more = body
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let last = body
            .get("last_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (more, last) {
            (true, Some(l)) if after.as_deref() != Some(l.as_str()) => after = Some(l),
            _ => break,
        }
    }
    let today = today_iso();
    let models = specs_from_listing(&listed, &today);
    let (models, message) = if models.is_empty() {
        (
            catalog(),
            "Anthropic key works, but the model list was empty; showing the standard Claude models."
                .to_string(),
        )
    } else {
        let n = models.len();
        (
            models,
            format!(
                "Connected to Anthropic with {n} Claude model{}.",
                if n == 1 { "" } else { "s" }
            ),
        )
    };
    Ok(VerifyResult {
        ok: true,
        message,
        models,
        failure: None,
    })
}

/// Percent-encodes a query value (RFC 3986 unreserved characters pass).
fn query_escape(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn not_ok(ctx: &ProviderCtx, err: &str) -> VerifyResult {
    let kind = failure_kind_of(err);
    let detail = ctx.redact(err);
    let message = match kind {
        Some(ProviderFailureKind::Auth) => format!(
            "Anthropic did not accept this key. Check it was copied in full from the Claude Console. ({detail})"
        ),
        Some(ProviderFailureKind::Billing) => {
            format!("Anthropic needs a payment method or credit on this account. ({detail})")
        }
        Some(ProviderFailureKind::Network) => {
            format!("Could not reach Anthropic. Check your internet connection. ({detail})")
        }
        _ => format!("Anthropic could not be verified. ({detail})"),
    };
    VerifyResult {
        ok: false,
        message,
        models: Vec::new(),
        failure: kind,
    }
}

/// Builds specs for listed models: catalog spec when known (keeps researched
/// pricing and notes), else a discovered spec from the advertised
/// capabilities. Retired models are omitted.
fn specs_from_listing(listed: &[Value], today: &str) -> Vec<ModelSpec> {
    let known = catalog();
    let mut out: Vec<ModelSpec> = Vec::new();
    for m in listed {
        let Some(id) = m
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if out.iter().any(|s| s.model_id == id) {
            continue;
        }
        let lifecycle = lifecycle_of(m, today);
        if lifecycle == Lifecycle::Retired {
            continue;
        }
        let mut spec = match known.iter().find(|s| s.model_id == id) {
            Some(s) => s.clone(),
            None => discovered_spec(id, m),
        };
        spec.lifecycle = lifecycle;
        out.push(spec);
    }
    // Keep catalog order first (routing ties prefer it), then discoveries.
    out.sort_by_key(|s| {
        known
            .iter()
            .position(|k| k.model_id == s.model_id)
            .unwrap_or(usize::MAX)
    });
    out
}

fn discovered_spec(id: &str, m: &Value) -> ModelSpec {
    let supported = |cap: &str| {
        m.pointer(&format!("/capabilities/{cap}/supported"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let mut caps = vec![Capability::TextWrite];
    if supported("structured_outputs") {
        caps.push(Capability::TextStructured);
    }
    if supported("image_input") {
        caps.push(Capability::VisionImage);
    }
    let name = m
        .get("display_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(id);
    ModelSpec {
        capabilities: caps,
        pricing: Pricing::Unknown,
        note: "Discovered on your Anthropic account".to_string(),
        source: "discovered".to_string(),
        ..ModelSpec::new(PROVIDER, id, name)
    }
}

/// Lifecycle from the listing's `lifecycle` / `deprecated_at` / `retires_at`.
fn lifecycle_of(m: &Value, today: &str) -> Lifecycle {
    let date = |k: &str| {
        m.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(10).collect::<String>())
    };
    let retires_at = date("retires_at");
    let deprecated_at = date("deprecated_at");
    let state = m
        .get("lifecycle")
        .and_then(|l| {
            l.as_str()
                .or_else(|| l.get("state").and_then(Value::as_str))
        })
        .unwrap_or("")
        .to_ascii_lowercase();
    if state == "retired" || retires_at.as_deref().is_some_and(|r| r <= today) {
        return Lifecycle::Retired;
    }
    if state == "deprecated"
        || retires_at.is_some()
        || deprecated_at.as_deref().is_some_and(|d| d <= today)
    {
        return Lifecycle::Deprecated { retires_at };
    }
    if matches!(state.as_str(), "preview" | "beta") {
        return Lifecycle::Preview;
    }
    Lifecycle::Active
}

/// Today's UTC date as `YYYY-MM-DD`.
fn today_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    iso_date_from_days((secs / 86_400) as i64)
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn iso_date_from_days(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

// ---------------------------------------------------------------------------
// text
// ---------------------------------------------------------------------------

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let key = ctx.require_key(NAME)?.to_string();
    let model = spec.upstream_id_for(Capability::TextWrite).to_string();
    let body = build_body(&model, req)?;
    let stream = body.get("stream").and_then(Value::as_bool) == Some(true);
    let http_req = authed(ctx.http.post(ctx.url("v1/messages")), &key).json(&body);
    let raw = send(ctx, http_req).await?;
    let parsed = if stream && !raw.is_json() {
        parse_sse(ctx, &raw)?
    } else {
        parse_message(&raw.json()?)
    };
    finish(ctx, parsed, &model, req)
}

/// Builds the `/v1/messages` body. Never includes sampling parameters.
fn build_body(model: &str, req: &TextRequest) -> Result<Value, CoreError> {
    let max_tokens = if req.max_output_tokens == 0 {
        DEFAULT_MAX_TOKENS
    } else {
        req.max_output_tokens.min(MAX_OUTPUT_TOKENS)
    };
    let mut content: Vec<Value> = Vec::with_capacity(req.images.len() + 1);
    for (i, img) in req.images.iter().enumerate() {
        let media_type = image_media_type(&img.mime_type).ok_or_else(|| {
            failure(
                ProviderFailureKind::BadRequest,
                format!(
                    "Image {} is {}; Claude accepts JPEG, PNG, GIF or WebP.",
                    i + 1,
                    if img.mime_type.trim().is_empty() {
                        "of unknown type"
                    } else {
                        img.mime_type.trim()
                    }
                ),
            )
        })?;
        if img.bytes.len() > MAX_IMAGE_BYTES {
            return Err(failure(
                ProviderFailureKind::BadRequest,
                format!(
                    "Image {} is {:.1} MB; Claude accepts images up to 10 MB.",
                    i + 1,
                    img.bytes.len() as f64 / (1024.0 * 1024.0)
                ),
            ));
        }
        content.push(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": media_type, "data": img.base64()}
        }));
    }
    let prompt = if req.images.is_empty() {
        req.prompt.clone()
    } else {
        format!("{}\n\n{}", reference_legend(&req.images, 1), req.prompt)
    };
    content.push(json!({"type": "text", "text": prompt}));

    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": [{"role": "user", "content": content}],
    });
    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        body["system"] = json!(sys);
    }
    if let Some(schema) = &req.json_schema {
        body["output_config"] = json!({"format": {"type": "json_schema", "schema": schema}});
    }
    if max_tokens > STREAM_ABOVE_TOKENS {
        body["stream"] = json!(true);
    }
    Ok(body)
}

fn image_media_type(mime: &str) -> Option<&'static str> {
    let m = mime.trim().to_ascii_lowercase();
    let m = m.split(';').next().unwrap_or("").trim();
    match m {
        "image/jpeg" | "image/jpg" | "image/pjpeg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

/// Provider-neutral view of a finished message (streamed or not).
#[derive(Debug, Default)]
struct Parsed {
    text: String,
    model: Option<String>,
    stop_reason: Option<String>,
    usage: Usage,
}

fn u32_at(v: &Value, ptr: &str) -> Option<u32> {
    v.pointer(ptr)
        .and_then(Value::as_u64)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// Parses a non-streamed Messages response. Only `text` blocks are kept
/// (thinking blocks are skipped).
fn parse_message(v: &Value) -> Parsed {
    let text = v
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default();
    Parsed {
        text,
        model: v.get("model").and_then(Value::as_str).map(str::to_string),
        stop_reason: v
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        usage: Usage {
            input_tokens: u32_at(v, "/usage/input_tokens").unwrap_or(0),
            output_tokens: u32_at(v, "/usage/output_tokens").unwrap_or(0),
        },
    }
}

/// Accumulates a whole SSE body into a [`Parsed`] message.
fn parse_sse(ctx: &ProviderCtx, raw: &RawResponse) -> Result<Parsed, CoreError> {
    let body = String::from_utf8_lossy(&raw.bytes);
    let mut out = Parsed::default();
    let mut event = String::new();
    let mut data = String::new();
    // Trailing empty line flushes the last event even without a final newline.
    for line in body.lines().chain(std::iter::once("")) {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                apply_sse_event(ctx, &event, &data, &mut out)?;
            }
            event.clear();
            data.clear();
        } else if let Some(rest) = line.strip_prefix("event:") {
            event = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
        // Comments (`:`) and unknown fields are ignored per the SSE spec.
    }
    if out.stop_reason.is_none() {
        return Err(failure(
            ProviderFailureKind::Upstream,
            "Anthropic's response stream ended before the message finished.",
        ));
    }
    Ok(out)
}

fn apply_sse_event(
    ctx: &ProviderCtx,
    event: &str,
    data: &str,
    out: &mut Parsed,
) -> Result<(), CoreError> {
    let v: Value = serde_json::from_str(data).map_err(|e| {
        failure(
            ProviderFailureKind::Upstream,
            format!("Anthropic sent an unreadable stream event: {e}"),
        )
    })?;
    let kind = v
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or(event)
        .to_string();
    match kind.as_str() {
        "message_start" => {
            if let Some(m) = v.pointer("/message/model").and_then(Value::as_str) {
                out.model = Some(m.to_string());
            }
            if let Some(n) = u32_at(&v, "/message/usage/input_tokens") {
                out.usage.input_tokens = n;
            }
            if let Some(n) = u32_at(&v, "/message/usage/output_tokens") {
                out.usage.output_tokens = n;
            }
        }
        "content_block_delta" => {
            if v.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                && let Some(t) = v.pointer("/delta/text").and_then(Value::as_str)
            {
                out.text.push_str(t);
            }
        }
        "message_delta" => {
            if let Some(r) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                out.stop_reason = Some(r.to_string());
            }
            // Usage here is cumulative.
            if let Some(n) = u32_at(&v, "/usage/output_tokens") {
                out.usage.output_tokens = n;
            }
            if let Some(n) = u32_at(&v, "/usage/input_tokens") {
                out.usage.input_tokens = n;
            }
        }
        "error" => return Err(stream_error(ctx, &v)),
        _ => {} // ping, content_block_start/stop, message_stop
    }
    Ok(())
}

/// Maps an in-stream `error` event (`{"error":{"type","message"}}`).
fn stream_error(ctx: &ProviderCtx, v: &Value) -> CoreError {
    let etype = v
        .pointer("/error/type")
        .and_then(Value::as_str)
        .unwrap_or("api_error");
    let msg = v
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("stream error");
    let kind = match etype {
        "authentication_error" | "permission_error" => ProviderFailureKind::Auth,
        "billing_error" => ProviderFailureKind::Billing,
        "rate_limit_error" => ProviderFailureKind::RateLimit,
        "not_found_error" => ProviderFailureKind::ModelUnavailable,
        "invalid_request_error" | "request_too_large" => ProviderFailureKind::BadRequest,
        _ => ProviderFailureKind::Upstream, // overloaded_error, api_error, timeouts
    };
    failure(
        kind,
        ctx.redact(&format!("Anthropic stream error ({etype}): {msg}")),
    )
}

/// Applies stop-reason policy and builds the output.
fn finish(
    ctx: &ProviderCtx,
    p: Parsed,
    model: &str,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    match p.stop_reason.as_deref() {
        Some("refusal") => {
            return Err(failure(
                ProviderFailureKind::Safety,
                "Claude declined this request under Anthropic's usage policy.",
            ));
        }
        Some("max_tokens" | "model_context_window_exceeded") => {
            // A caller that set its own limit on free text may want the partial
            // answer; structured output is unusable once truncated.
            let caller_limited = req.max_output_tokens > 0 && req.json_schema.is_none();
            if !caller_limited || p.text.trim().is_empty() {
                return Err(failure(
                    ProviderFailureKind::Upstream,
                    format!(
                        "Claude's response was cut off at the output limit ({} tokens).",
                        p.usage.output_tokens
                    ),
                ));
            }
        }
        _ => {}
    }
    if p.text.trim().is_empty() {
        return Err(failure(
            ProviderFailureKind::Upstream,
            format!(
                "Anthropic returned no text (stop reason: {}).",
                ctx.redact(p.stop_reason.as_deref().unwrap_or("none"))
            ),
        ));
    }
    if req.json_schema.is_some() && serde_json::from_str::<Value>(p.text.trim()).is_err() {
        return Err(failure(
            ProviderFailureKind::Upstream,
            "Claude's structured output was not valid JSON.",
        ));
    }
    Ok(TextOutput {
        text: p.text,
        model: p.model.unwrap_or_else(|| model.to_string()),
        usage: p.usage,
        cost_usd: None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};

    const KEY: &str = "sk-ant-test-key-123456";

    fn ctx(base: &str) -> ProviderCtx {
        ProviderCtx {
            provider_id: PROVIDER.into(),
            base_url: base.to_string(),
            api_key: Some(KEY.into()),
            http: reqwest::Client::new(),
        }
    }

    fn opus() -> ModelSpec {
        catalog().remove(0)
    }

    fn ok_message(text: &str) -> Value {
        json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-opus-5-5",
            "content": [
                {"type": "thinking", "thinking": "hmm", "signature": "x"},
                {"type": "text", "text": text}
            ],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 21, "output_tokens": 7}
        })
    }

    fn sse(events: &[(&str, Value)]) -> Vec<u8> {
        let mut s = String::new();
        for (name, data) in events {
            s.push_str(&format!("event: {name}\ndata: {data}\n\n"));
        }
        s.into_bytes()
    }

    fn assert_headers(r: &crate::ai::mock::RecordedRequest) {
        assert_eq!(r.header("x-api-key"), Some(KEY));
        assert_eq!(r.header("anthropic-version"), Some(API_VERSION));
        assert!(r.header("authorization").is_none());
        assert!(!r.query.contains(KEY));
    }

    #[test]
    fn catalog_lists_four_text_vision_models_default_first() {
        let c = catalog();
        let ids: Vec<&str> = c.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "claude-opus-5-5",
                "claude-fable-5-2",
                "claude-sonnet-5-5",
                "claude-haiku-5-5"
            ]
        );
        for m in &c {
            assert!(m.has(Capability::TextWrite));
            assert!(m.has(Capability::TextStructured));
            assert!(m.has(Capability::VisionImage));
            assert!(!m.has(Capability::VisionVideo));
            assert!(matches!(m.pricing, Pricing::PerMillionTokens { .. }));
        }
        assert_eq!(
            c[1].pricing,
            Pricing::PerMillionTokens {
                input_usd: 8.0,
                output_usd: 40.0
            }
        );
    }

    #[tokio::test]
    async fn sends_headers_and_body_and_parses_text_blocks_only() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/messages",
            200,
            ok_message("INT. HARBOR - NIGHT"),
        )])
        .await;
        let c = ctx(&mock.base_url);
        let out = text(
            &c,
            &opus(),
            &TextRequest {
                system: Some("You write screenplays.".into()),
                prompt: "Open on the harbor.".into(),
                ..TextRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "INT. HARBOR - NIGHT");
        assert_eq!(out.model, "claude-opus-5-5");
        assert_eq!(
            out.usage,
            Usage {
                input_tokens: 21,
                output_tokens: 7
            }
        );
        assert_eq!(out.cost_usd, None);

        let r = &mock.requests_to("/v1/messages")[0];
        assert_headers(r);
        assert!(
            r.header("content-type")
                .unwrap()
                .starts_with("application/json")
        );
        let b = r.json();
        assert_eq!(b["model"], "claude-opus-5-5");
        assert_eq!(b["max_tokens"], DEFAULT_MAX_TOKENS);
        assert_eq!(b["system"], "You write screenplays.");
        assert_eq!(b["messages"][0]["role"], "user");
        assert_eq!(b["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            b["messages"][0]["content"][0]["text"],
            "Open on the harbor."
        );
        for banned in ["temperature", "top_p", "top_k", "stream", "output_config"] {
            assert!(b.get(banned).is_none(), "{banned} must not be sent");
        }
    }

    #[tokio::test]
    async fn structured_output_and_images_shape_the_request() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/v1/messages",
            200,
            ok_message(r#"{"ok":true}"#),
        )])
        .await;
        let c = ctx(&mock.base_url);
        let schema = json!({"type":"object","properties":{"ok":{"type":"boolean"}},
                            "required":["ok"],"additionalProperties":false});
        let img = |mime: &str, label: &str| ImageInput {
            mime_type: mime.into(),
            bytes: Arc::new(vec![1, 2]),
            role: RefRole::Character,
            label: label.into(),
        };
        let out = text(
            &c,
            &opus(),
            &TextRequest {
                prompt: "Does the still match?".into(),
                images: vec![img("image/png", "Mara"), img("image/jpg", "")],
                json_schema: Some(schema.clone()),
                max_output_tokens: 2000,
                ..TextRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, r#"{"ok":true}"#);
        let b = mock.requests()[0].json();
        assert_eq!(b["max_tokens"], 2000);
        assert_eq!(b["output_config"]["format"]["type"], "json_schema");
        assert_eq!(b["output_config"]["format"]["schema"], schema);
        assert!(b.get("system").is_none());
        let content = b["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[0]["source"]["data"], "AQI=");
        assert_eq!(content[1]["source"]["media_type"], "image/jpeg");
        let t = content[2]["text"].as_str().unwrap();
        assert!(
            t.starts_with("Image 1 is the character Mara, for their face and build only"),
            "{t}"
        );
        assert!(t.ends_with("Does the still match?"), "{t}");
    }

    #[tokio::test]
    async fn rejects_unsupported_or_oversized_images_locally() {
        let c = ctx("http://127.0.0.1:9");
        let mk = |mime: &str, len: usize| TextRequest {
            prompt: "x".into(),
            images: vec![ImageInput {
                mime_type: mime.into(),
                bytes: Arc::new(vec![0; len]),
                role: RefRole::Style,
                label: String::new(),
            }],
            ..TextRequest::default()
        };
        for req in [mk("image/tiff", 4), mk("image/png", MAX_IMAGE_BYTES + 1)] {
            let err = text(&c, &opus(), &req).await.unwrap_err().to_string();
            assert_eq!(
                failure_kind_of(&err),
                Some(ProviderFailureKind::BadRequest),
                "{err}"
            );
        }
    }

    #[tokio::test]
    async fn maps_refusal_cutoff_and_http_failures() {
        let mut refusal = ok_message("");
        refusal["stop_reason"] = json!("refusal");
        let mut cut = ok_message("{\"ok\":");
        cut["stop_reason"] = json!("max_tokens");
        let mock = MockProvider::start(vec![
            MockRoute::json("POST", "/v1/messages", 200, refusal).times(1),
            MockRoute::json("POST", "/v1/messages", 200, cut.clone()).times(3),
            MockRoute::json(
                "POST",
                "/v1/messages",
                401,
                json!({"type":"error","error":{"type":"authentication_error",
                       "message": format!("invalid x-api-key {KEY}")}}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/v1/messages",
                529,
                json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
            )
            .times(1),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let plain = TextRequest {
            prompt: "x".into(),
            ..TextRequest::default()
        };
        let kind = |e: CoreError| failure_kind_of(&e.to_string());

        let e = text(&c, &opus(), &plain).await.unwrap_err();
        assert_eq!(kind(e), Some(ProviderFailureKind::Safety));

        // Default limit: cut off is an error.
        let e = text(&c, &opus(), &plain).await.unwrap_err();
        assert!(e.to_string().contains("cut off"), "{e}");
        assert_eq!(kind(e), Some(ProviderFailureKind::Upstream));
        // Caller-chosen small limit on free text: partial text is returned.
        let small = TextRequest {
            max_output_tokens: 5,
            ..plain.clone()
        };
        assert_eq!(text(&c, &opus(), &small).await.unwrap().text, "{\"ok\":");
        // ...but never for structured output.
        let small_structured = TextRequest {
            json_schema: Some(json!({"type":"object"})),
            ..small.clone()
        };
        let e = text(&c, &opus(), &small_structured).await.unwrap_err();
        assert_eq!(kind(e), Some(ProviderFailureKind::Upstream));

        let e = text(&c, &opus(), &plain).await.unwrap_err();
        let msg = e.to_string();
        assert!(!msg.contains(KEY), "{msg}");
        assert_eq!(kind(e), Some(ProviderFailureKind::Auth));

        let e = text(&c, &opus(), &plain).await.unwrap_err();
        assert_eq!(kind(e), Some(ProviderFailureKind::Upstream));
    }

    #[tokio::test]
    async fn missing_key_is_auth_failure_without_network() {
        let c = ProviderCtx {
            api_key: None,
            ..ctx("http://127.0.0.1:9")
        };
        let e = text(&c, &opus(), &TextRequest::default())
            .await
            .unwrap_err();
        assert_eq!(
            failure_kind_of(&e.to_string()),
            Some(ProviderFailureKind::Auth)
        );
        let v = verify(&c).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
    }

    #[tokio::test]
    async fn large_requests_stream_and_accumulate_sse() {
        let body = sse(&[
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"m","type":"message",
                       "model":"claude-fable-5-2","content":[],"stop_reason":null,
                       "usage":{"input_tokens":30,"output_tokens":1}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,
                       "content_block":{"type":"thinking","thinking":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,
                       "delta":{"type":"thinking_delta","thinking":"plan"}}),
            ),
            ("ping", json!({"type":"ping"})),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,
                       "delta":{"type":"text_delta","text":"FADE IN:"}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,
                       "delta":{"type":"text_delta","text":"\nINT. HARBOR"}}),
            ),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
                       "usage":{"output_tokens":42}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        let mock = MockProvider::start(vec![MockRoute::bytes(
            "POST",
            "/v1/messages",
            "text/event-stream",
            body,
        )])
        .await;
        let c = ctx(&mock.base_url);
        let fable = catalog().remove(1);
        let out = text(
            &c,
            &fable,
            &TextRequest {
                prompt: "Write the whole feature.".into(),
                max_output_tokens: 200_000,
                ..TextRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "FADE IN:\nINT. HARBOR");
        assert_eq!(out.model, "claude-fable-5-2");
        assert_eq!(
            out.usage,
            Usage {
                input_tokens: 30,
                output_tokens: 42
            }
        );
        let r = &mock.requests()[0];
        assert_headers(r);
        let b = r.json();
        assert_eq!(b["stream"], true);
        assert_eq!(b["max_tokens"], MAX_OUTPUT_TOKENS);
    }

    #[tokio::test]
    async fn stream_error_and_truncated_stream_are_failures() {
        let overloaded = sse(&[
            (
                "message_start",
                json!({"type":"message_start","message":{"usage":{"input_tokens":3}}}),
            ),
            (
                "error",
                json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
            ),
        ]);
        let truncated = sse(&[(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,
                   "delta":{"type":"text_delta","text":"half"}}),
        )]);
        let refused = sse(&[(
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"refusal"},
                   "usage":{"output_tokens":0}}),
        )]);
        let mock = MockProvider::start(vec![
            MockRoute::bytes("POST", "/v1/messages", "text/event-stream", overloaded).times(1),
            MockRoute::bytes("POST", "/v1/messages", "text/event-stream", truncated).times(1),
            MockRoute::bytes("POST", "/v1/messages", "text/event-stream", refused).times(1),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let big = TextRequest {
            prompt: "x".into(),
            max_output_tokens: 64_000,
            ..TextRequest::default()
        };
        let kind = |e: CoreError| failure_kind_of(&e.to_string());
        let e = text(&c, &opus(), &big).await.unwrap_err();
        assert!(e.to_string().contains("overloaded_error"), "{e}");
        assert_eq!(kind(e), Some(ProviderFailureKind::Upstream));
        let e = text(&c, &opus(), &big).await.unwrap_err();
        assert!(e.to_string().contains("ended before"), "{e}");
        let e = text(&c, &opus(), &big).await.unwrap_err();
        assert_eq!(kind(e), Some(ProviderFailureKind::Safety));
    }

    #[tokio::test]
    async fn verify_lists_models_merging_catalog_and_discoveries() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1/models",
            200,
            json!({
                "data": [
                    {"id":"claude-haiku-5-5","type":"model","display_name":"Claude Haiku 5.5",
                     "created_at":"2026-08-01T00:00:00Z","max_input_tokens":1000000,"max_tokens":128000,
                     "capabilities":{"image_input":{"supported":true},"structured_outputs":{"supported":true}}},
                    {"id":"claude-opus-5-5","type":"model","display_name":"Claude Opus 5.5",
                     "retires_at":"2099-06-01T00:00:00Z"},
                    {"id":"claude-mystery-6","type":"model","display_name":"Claude Mystery 6",
                     "capabilities":{"image_input":{"supported":false},"structured_outputs":{"supported":true}}},
                    {"id":"claude-bare","type":"model"},
                    {"id":"claude-old-3","type":"model","retires_at":"2020-01-01T00:00:00Z"},
                    {"id":"claude-gone-4","type":"model","lifecycle":"retired"}
                ],
                "has_more": false,
                "last_id": "claude-gone-4"
            }),
        )])
        .await;
        let c = ctx(&mock.base_url);
        let v = verify(&c).await.unwrap();
        assert!(v.ok, "{}", v.message);
        assert_eq!(v.failure, None);
        let ids: Vec<&str> = v.models.iter().map(|m| m.model_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "claude-opus-5-5",
                "claude-haiku-5-5",
                "claude-mystery-6",
                "claude-bare"
            ]
        );
        let opus = &v.models[0];
        assert_eq!(opus.source, "catalog");
        assert!(matches!(opus.pricing, Pricing::PerMillionTokens { .. }));
        assert_eq!(
            opus.lifecycle,
            Lifecycle::Deprecated {
                retires_at: Some("2099-06-01".into())
            }
        );
        assert_eq!(v.models[1].lifecycle, Lifecycle::Active);
        let mystery = &v.models[2];
        assert_eq!(mystery.source, "discovered");
        assert_eq!(mystery.display_name, "Claude Mystery 6");
        assert_eq!(mystery.pricing, Pricing::Unknown);
        assert!(mystery.has(Capability::TextStructured));
        assert!(!mystery.has(Capability::VisionImage));
        assert_eq!(v.models[3].capabilities, vec![Capability::TextWrite]);

        let r = &mock.requests()[0];
        assert_headers(r);
        assert_eq!(r.query, "limit=1000");
    }

    #[tokio::test]
    async fn verify_follows_pagination() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data":[{"id":"claude-opus-5-5"}],"has_more":true,"last_id":"claude-opus-5-5"}),
            )
            .times(1),
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data":[{"id":"claude-sonnet-5-5"}],"has_more":false}),
            ),
        ])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert_eq!(v.models.len(), 2);
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[1].query.contains("after_id=claude-opus-5-5"));
    }

    #[tokio::test]
    async fn verify_reports_bad_key_and_network_as_not_ok() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1/models",
            401,
            json!({"type":"error","error":{"type":"authentication_error",
                   "message": format!("invalid x-api-key {KEY}")}}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
        assert!(v.models.is_empty());
        assert!(!v.message.contains(KEY), "{}", v.message);

        let v = verify(&ctx("http://127.0.0.1:9")).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Network));
    }

    #[test]
    fn lifecycle_and_dates() {
        assert_eq!(iso_date_from_days(0), "1970-01-01");
        assert_eq!(iso_date_from_days(20_799), "2026-12-12");
        assert_eq!(iso_date_from_days(11_016), "2000-02-29");
        let today = "2026-12-12";
        assert_eq!(lifecycle_of(&json!({}), today), Lifecycle::Active);
        assert_eq!(
            lifecycle_of(&json!({"deprecated_at":"2026-11-01T00:00:00Z"}), today),
            Lifecycle::Deprecated { retires_at: None }
        );
        assert_eq!(
            lifecycle_of(&json!({"deprecated_at":"2027-02-01"}), today),
            Lifecycle::Active
        );
        assert_eq!(
            lifecycle_of(&json!({"retires_at":"2026-12-12T00:00:00Z"}), today),
            Lifecycle::Retired
        );
        assert_eq!(
            lifecycle_of(&json!({"lifecycle":{"state":"preview"}}), today),
            Lifecycle::Preview
        );
    }
}
