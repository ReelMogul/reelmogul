// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Category-based AI services. See `docs/ai-services.md`.
//!
//! The engine asks for a *category* operation (text, image, video, speech,
//! music, sfx) against a [`ModelSpec`]; this module checks the model really has
//! the capability and dispatches to the provider adapter.

pub mod http;
#[cfg(any(test, feature = "test-support"))]
pub mod mock;
pub mod providers;
pub mod request;
pub mod routing;
pub mod spec;
pub mod verbs;

use crate::CoreError;
pub use request::{
    AudioIntent, DialogueLine, ImageInput, ImageRequest, MediaOutput, MusicRequest, PollResult,
    ProviderCtx, ProviderFailure, ProviderFailureKind, RefRole, RemoteJob, SfxRequest, SpeechLine,
    SpeechRequest, Submission, TextOutput, TextRequest, TranscribeOutput, TranscribeRequest,
    TranscriptWord, Usage, VerifyResult, VideoRequest, failure_kind_of, reference_legend,
};
pub use routing::{
    ConnectSuggestion, NeedCoverage, ProductionTask, StudioNeed, TaskFit, best_model_for, coverage,
    evaluate_fit, ranked_for, suggest_connections, suggest_connections_for,
};
pub use spec::{
    Capability, EstimateUnits, Lifecycle, ModelConstraints, ModelSpec, ModelVariant, NativeAudio,
    PROVIDER_IDS, Pricing, ServiceCategory, VendorMark, VoiceOption, canonical_provider_id,
    estimate_cents, published_usd,
};
pub use verbs::{Verb, VerbStatus};

/// Researched baseline catalog for one provider (no network).
pub fn catalog_for(provider_id: &str) -> Vec<ModelSpec> {
    match provider_id {
        "demo" => providers::demo::catalog(),
        "ollama" => providers::ollama::catalog(),
        "openai_compat" => providers::local::catalog(),
        "anthropic" => providers::anthropic::catalog(),
        "openai" => providers::openai::catalog(),
        "google" => providers::google::catalog(),
        "venice" => providers::venice::catalog(),
        _ => Vec::new(),
    }
}

/// Baseline catalog across every provider.
pub fn full_catalog() -> Vec<ModelSpec> {
    PROVIDER_IDS.iter().flat_map(|p| catalog_for(p)).collect()
}

/// Default base URL per provider.
pub fn default_base_url(provider_id: &str) -> &'static str {
    match provider_id {
        "ollama" => providers::ollama::DEFAULT_BASE_URL,
        "openai_compat" => providers::local::DEFAULT_BASE_URL,
        "anthropic" => providers::anthropic::DEFAULT_BASE_URL,
        "openai" => providers::openai::DEFAULT_BASE_URL,
        "google" => providers::google::DEFAULT_BASE_URL,
        "venice" => providers::venice::DEFAULT_BASE_URL,
        _ => "",
    }
}

/// Environment override for a provider's base URL (tests and self-hosted
/// gateways): `REELMOGUL_<PROVIDER>_BASE_URL`, e.g. `REELMOGUL_VENICE_BASE_URL`.
pub fn base_url_env_var(provider_id: &str) -> String {
    format!("REELMOGUL_{}_BASE_URL", provider_id.to_ascii_uppercase())
}

/// Verifies credentials / reachability and discovers models.
pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::verify(ctx).await,
        "ollama" => providers::ollama::verify(ctx).await,
        "openai_compat" => providers::local::verify(ctx).await,
        "anthropic" => providers::anthropic::verify(ctx).await,
        "openai" => providers::openai::verify(ctx).await,
        "google" => providers::google::verify(ctx).await,
        "venice" => providers::venice::verify(ctx).await,
        other => Err(CoreError::InvalidInput(format!(
            "unknown provider id: {other}"
        ))),
    }
}

fn not_offered(spec: &ModelSpec, what: &str) -> CoreError {
    ProviderFailure::new(
        ProviderFailureKind::ModelUnavailable,
        format!(
            "{} ({}) does not offer {what}.",
            spec.display_name, spec.provider_id
        ),
    )
    .into()
}

fn require_any(spec: &ModelSpec, caps: &[Capability], what: &str) -> Result<(), CoreError> {
    if !spec.lifecycle.is_callable() {
        return Err(ProviderFailure::new(
            ProviderFailureKind::ModelUnavailable,
            format!(
                "{} has been retired by {}.",
                spec.display_name, spec.provider_id
            ),
        )
        .into());
    }
    if caps.iter().any(|c| spec.has(*c)) {
        Ok(())
    } else {
        Err(not_offered(spec, what))
    }
}

/// Text generation. Structured output requires `TextStructured`; images
/// require `VisionImage`.
pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    require_any(
        spec,
        &[Capability::TextWrite, Capability::TextStructured],
        "text generation",
    )?;
    if req.json_schema.is_some() {
        require_any(
            spec,
            &[Capability::TextStructured],
            "structured (JSON schema) output",
        )?;
    }
    if !req.images.is_empty() {
        require_any(spec, &[Capability::VisionImage], "image understanding")?;
    }
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::text(ctx, spec, req).await,
        "ollama" => providers::ollama::text(ctx, spec, req).await,
        "openai_compat" => providers::local::text(ctx, spec, req).await,
        "anthropic" => providers::anthropic::text(ctx, spec, req).await,
        "openai" => providers::openai::text(ctx, spec, req).await,
        "google" => providers::google::text(ctx, spec, req).await,
        "venice" => providers::venice::text(ctx, spec, req).await,
        _ => Err(not_offered(spec, "text generation")),
    }
}

/// Image generation (with references when the model has `ImageReference`;
/// otherwise references are dropped and the caller is told via the fit).
pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    require_any(
        spec,
        &[Capability::ImageGenerate, Capability::ImageReference],
        "image generation",
    )?;
    let trimmed;
    let req = if !req.references.is_empty() && !spec.has(Capability::ImageReference) {
        trimmed = ImageRequest {
            references: Vec::new(),
            ..req.clone()
        };
        &trimmed
    } else {
        req
    };
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::image(ctx, spec, req).await,
        "ollama" => providers::ollama::image(ctx, spec, req).await,
        "openai_compat" => providers::local::image(ctx, spec, req).await,
        "openai" => providers::openai::image(ctx, spec, req).await,
        "google" => providers::google::image(ctx, spec, req).await,
        "venice" => providers::venice::image(ctx, spec, req).await,
        _ => Err(not_offered(spec, "image generation")),
    }
}

/// Video generation. A start frame requires `VideoImage` (else it is
/// rejected, never silently dropped, because the take would not match its
/// storyboard); text-only requests require `VideoText`.
pub async fn video(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Submission, CoreError> {
    if req.start_frame.is_some() {
        require_any(
            spec,
            &[Capability::VideoImage],
            "image-to-video (start frame)",
        )?;
    } else {
        require_any(
            spec,
            &[Capability::VideoText],
            "text-to-video (this model needs a storyboard still)",
        )?;
    }
    if req.end_frame.is_some() {
        require_any(
            spec,
            &[Capability::VideoFirstLast],
            "first-and-last-frame video",
        )?;
    }
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::video(ctx, spec, req).await,
        "google" => providers::google::video(ctx, spec, req).await,
        "venice" => providers::venice::video(ctx, spec, req).await,
        _ => Err(not_offered(spec, "video generation")),
    }
}

pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    require_any(spec, &[Capability::Speech], "speech")?;
    if req.lines.is_empty() || req.lines.iter().all(|l| l.text.trim().is_empty()) {
        return Err(CoreError::InvalidInput("speech request has no text".into()));
    }
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::speech(ctx, spec, req).await,
        "ollama" => providers::ollama::speech(ctx, spec, req).await,
        "openai" => providers::openai::speech(ctx, spec, req).await,
        "google" => providers::google::speech(ctx, spec, req).await,
        "venice" => providers::venice::speech(ctx, spec, req).await,
        _ => Err(not_offered(spec, "speech")),
    }
}

pub async fn music(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &MusicRequest,
) -> Result<Submission, CoreError> {
    require_any(spec, &[Capability::Music], "music")?;
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::music(ctx, spec, req).await,
        "google" => providers::google::music(ctx, spec, req).await,
        "venice" => providers::venice::music(ctx, spec, req).await,
        _ => Err(not_offered(spec, "music")),
    }
}

pub async fn sfx(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SfxRequest,
) -> Result<Submission, CoreError> {
    require_any(spec, &[Capability::Sfx], "sound effects")?;
    match ctx.provider_id.as_str() {
        "demo" => providers::demo::sfx(ctx, spec, req).await,
        "venice" => providers::venice::sfx(ctx, spec, req).await,
        _ => Err(not_offered(spec, "sound effects")),
    }
}

/// Speech-to-text, preferring models that return word timings.
pub async fn transcribe(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TranscribeRequest,
) -> Result<TranscribeOutput, CoreError> {
    require_any(spec, &[Capability::Transcribe], "transcription")?;
    if req.audio.is_empty() {
        return Err(CoreError::InvalidInput(
            "transcription audio is empty".into(),
        ));
    }
    match ctx.provider_id.as_str() {
        "openai" => providers::openai::transcribe(ctx, spec, req).await,
        "venice" => providers::venice::transcribe(ctx, spec, req).await,
        _ => Err(not_offered(spec, "transcription")),
    }
}

/// Polls long-running work started by `video`/`speech`/`music`/`sfx`.
pub async fn poll(ctx: &ProviderCtx, job: &RemoteJob) -> Result<PollResult, CoreError> {
    match ctx.provider_id.as_str() {
        "google" => providers::google::poll(ctx, job).await,
        "venice" => providers::venice::poll(ctx, job).await,
        other => Err(CoreError::InvalidInput(format!(
            "provider {other} has no remote jobs to poll"
        ))),
    }
}

/// Exact pre-spend price in USD when the provider offers quotes.
pub async fn quote(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Option<f64>, CoreError> {
    match ctx.provider_id.as_str() {
        "venice" => providers::venice::quote(ctx, spec, req).await,
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(provider: &str) -> ProviderCtx {
        ProviderCtx {
            provider_id: provider.into(),
            base_url: "http://127.0.0.1:9".into(),
            api_key: None,
            http: reqwest::Client::new(),
        }
    }

    #[tokio::test]
    async fn dispatcher_refuses_capabilities_a_model_lacks() {
        let writer = ModelSpec {
            capabilities: vec![Capability::TextWrite],
            ..ModelSpec::new("anthropic", "claude", "Claude")
        };
        let req = VideoRequest {
            prompt: "x".into(),
            ..VideoRequest::default()
        };
        let err = video(&ctx("anthropic"), &writer, &req)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            failure_kind_of(&err),
            Some(ProviderFailureKind::ModelUnavailable)
        );

        let schema = TextRequest {
            prompt: "x".into(),
            json_schema: Some(serde_json::json!({"type":"object"})),
            ..TextRequest::default()
        };
        assert!(text(&ctx("anthropic"), &writer, &schema).await.is_err());

        // An i2v-only model must not silently run text-to-video.
        let i2v = ModelSpec {
            capabilities: vec![Capability::VideoImage],
            ..ModelSpec::new("venice", "seedance", "Seedance")
        };
        let err = video(&ctx("venice"), &i2v, &req)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("storyboard still"), "{err}");

        let mut retired = writer.clone();
        retired.lifecycle = Lifecycle::Retired;
        let plain = TextRequest {
            prompt: "x".into(),
            ..TextRequest::default()
        };
        let err = text(&ctx("anthropic"), &retired, &plain)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("retired"), "{err}");
    }

    #[test]
    fn catalogs_are_consistent() {
        let all = full_catalog();
        for m in &all {
            assert!(
                PROVIDER_IDS.contains(&m.provider_id.as_str()),
                "{}",
                m.model_id
            );
            assert!(
                !m.capabilities.is_empty(),
                "{} has no capabilities",
                m.model_id
            );
            if m.native_audio != NativeAudio::None {
                assert!(m.has(Capability::VideoNativeAudio), "{}", m.model_id);
            }
            if m.has(Capability::VideoLipSync) {
                assert!(m.has(Capability::VideoNativeAudio), "{}", m.model_id);
            }
        }
        // No duplicate (provider, model) pairs.
        let mut keys: Vec<(String, String)> = all
            .iter()
            .map(|m| (m.provider_id.clone(), m.model_id.clone()))
            .collect();
        let n = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), n);
    }

    #[test]
    fn base_url_env_var_names() {
        assert_eq!(base_url_env_var("venice"), "REELMOGUL_VENICE_BASE_URL");
        assert_eq!(
            base_url_env_var("openai_compat"),
            "REELMOGUL_OPENAI_COMPAT_BASE_URL"
        );
    }
}
