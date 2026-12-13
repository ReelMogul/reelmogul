// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Ollama adapter. STUB: to be implemented per `docs/ai-services.md`.

#![allow(unused_variables)]

use crate::CoreError;
use crate::ai::request::*;
use crate::ai::spec::ModelSpec;

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";

/// Researched baseline catalog.
pub fn catalog() -> Vec<ModelSpec> {
    Vec::new()
}

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    Err(CoreError::Provider(
        "Ollama verify is not implemented yet".into(),
    ))
}

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    Err(CoreError::Provider(
        "Ollama text is not implemented yet".into(),
    ))
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    Err(CoreError::Provider(
        "Ollama image is not implemented yet".into(),
    ))
}

pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    Err(CoreError::Provider(
        "Ollama speech is not implemented yet".into(),
    ))
}
