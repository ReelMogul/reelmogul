// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Generic OpenAI-compatible endpoint (LM Studio, vLLM, llama.cpp server…).
//! Ollama has its own richer adapter (`ollama.rs`).
//!
//! These servers do not report capabilities, so discovered models are
//! classified conservatively by id: text writing by default, image generation
//! only for obviously image-named models. Structured output is not claimed.

use serde_json::{Value, json};

use crate::CoreError;
use crate::ai::http::{decode_b64, send_json};
use crate::ai::request::*;
use crate::ai::spec::{Capability, ModelSpec, Pricing};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:1234/v1";

pub fn catalog() -> Vec<ModelSpec> {
    Vec::new()
}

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

/// Classifies a model id from `/models`.
pub fn spec_from_id(id: &str) -> ModelSpec {
    let lower = id.to_ascii_lowercase();
    let is_image = [
        "image",
        "dall",
        "flux",
        "sdxl",
        "stable-diffusion",
        "z-image",
    ]
    .iter()
    .any(|k| lower.contains(k));
    let caps = if is_image {
        vec![Capability::ImageGenerate]
    } else {
        vec![Capability::TextWrite]
    };
    ModelSpec {
        capabilities: caps,
        pricing: Pricing::Free,
        note: "Discovered on your local server".to_string(),
        source: "discovered".to_string(),
        ..ModelSpec::new("openai_compat", id, id)
    }
}

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    let body = match send_json(ctx, with_auth(ctx, ctx.http.get(ctx.url("models")))).await {
        Ok(b) => b,
        Err(e) => {
            let msg = e.to_string();
            return Ok(VerifyResult {
                ok: false,
                message: format!(
                    "Could not reach {}. Is the server running? ({msg})",
                    ctx.base_url
                ),
                models: Vec::new(),
                failure: failure_kind_of(&msg),
            });
        }
    };
    let models: Vec<ModelSpec> = body
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str))
                .take(100)
                .map(spec_from_id)
                .collect()
        })
        .unwrap_or_default();
    Ok(VerifyResult {
        ok: !models.is_empty(),
        message: if models.is_empty() {
            format!("{} is running but serves no models.", ctx.base_url)
        } else {
            format!(
                "Connected to {} with {} models.",
                ctx.base_url,
                models.len()
            )
        },
        models,
        failure: None,
    })
}

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let mut messages = Vec::new();
    if let Some(sys) = &req.system {
        messages.push(json!({"role": "system", "content": sys}));
    }
    messages.push(json!({"role": "user", "content": req.prompt}));
    let mut body = json!({"model": spec.model_id, "messages": messages, "stream": false});
    if req.max_output_tokens > 0 {
        body["max_tokens"] = json!(req.max_output_tokens);
    }
    let resp = send_json(
        ctx,
        with_auth(ctx, ctx.http.post(ctx.url("chat/completions")).json(&body)),
    )
    .await?;
    let text = resp
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::from(ProviderFailure::new(
                ProviderFailureKind::Upstream,
                "local server response had no message content",
            ))
        })?
        .to_string();
    let usage = Usage {
        input_tokens: resp
            .pointer("/usage/prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
        output_tokens: resp
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
    };
    if resp
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        == Some("length")
    {
        // A caller that set its own limit on free text may want the partial
        // answer; structured output is unusable once cut off.
        let caller_limited = req.max_output_tokens > 0 && req.json_schema.is_none();
        if !caller_limited || text.trim().is_empty() {
            return Err(ProviderFailure::new(
                ProviderFailureKind::Upstream,
                format!(
                    "The local server's response was cut off at the output limit ({} tokens).",
                    usage.output_tokens
                ),
            )
            .into());
        }
    }
    Ok(TextOutput {
        text,
        model: spec.model_id.clone(),
        usage,
        cost_usd: Some(0.0),
    })
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    let size = match req.aspect_ratio.as_str() {
        "9:16" => "1024x1792",
        "1:1" => "1024x1024",
        _ => "1792x1024",
    };
    let body = json!({
        "model": spec.model_id,
        "prompt": req.prompt,
        "size": size,
        "response_format": "b64_json",
        "n": 1
    });
    let resp = send_json(
        ctx,
        with_auth(
            ctx,
            ctx.http.post(ctx.url("images/generations")).json(&body),
        ),
    )
    .await?;
    let b64 = resp
        .pointer("/data/0/b64_json")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::from(ProviderFailure::new(
                ProviderFailureKind::Upstream,
                "local server image response had no data[0].b64_json",
            ))
        })?;
    Ok(MediaOutput {
        bytes: decode_b64(b64)?,
        mime_type: "image/png".to_string(),
        ext: "png".to_string(),
        model: spec.model_id.clone(),
        cost_usd: Some(0.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};

    fn ctx(base: &str) -> ProviderCtx {
        ProviderCtx {
            provider_id: "openai_compat".into(),
            base_url: format!("{base}/v1"),
            api_key: None,
            http: reqwest::Client::new(),
        }
    }

    #[tokio::test]
    async fn verifies_classifies_and_generates_text() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "qwen3-14b"}, {"id": "flux-schnell"}]}),
            ),
            MockRoute::json(
                "POST",
                "/v1/chat/completions",
                200,
                json!({"choices": [{"message": {"content": "INT. HARBOR - NIGHT"}}],
                       "usage": {"prompt_tokens": 12, "completion_tokens": 5}}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let v = verify(&c).await.unwrap();
        assert!(v.ok);
        assert!(v.models[0].has(Capability::TextWrite));
        assert!(v.models[1].has(Capability::ImageGenerate));

        let out = text(
            &c,
            &v.models[0],
            &TextRequest {
                system: Some("You write screenplays.".into()),
                prompt: "Open on the harbor.".into(),
                ..TextRequest::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "INT. HARBOR - NIGHT");
        assert_eq!(out.usage.output_tokens, 5);
        let sent = mock.requests_to("/v1/chat/completions")[0].json();
        assert_eq!(sent["messages"][0]["role"], "system");
        assert_eq!(sent["model"], "qwen3-14b");
        assert!(mock.requests()[0].header("authorization").is_none());
    }

    #[tokio::test]
    async fn unreachable_server_reports_not_ok_instead_of_erroring() {
        let c = ctx("http://127.0.0.1:9");
        let v = verify(&c).await.unwrap();
        assert!(!v.ok);
        assert!(v.message.contains("Is the server running"));
    }
}
