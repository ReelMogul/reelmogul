// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Google adapter. STUB: to be implemented per `docs/ai-services.md`.

#![allow(unused_variables)]

use crate::CoreError;
use crate::ai::request::*;
use crate::ai::spec::ModelSpec;

pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";

/// Researched baseline catalog.
pub fn catalog() -> Vec<ModelSpec> {
    Vec::new()
}

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    Err(CoreError::Provider(
        "Google verify is not implemented yet".into(),
    ))
}

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    Err(CoreError::Provider(
        "Google text is not implemented yet".into(),
    ))
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    Err(CoreError::Provider(
        "Google image is not implemented yet".into(),
    ))
}

pub async fn video(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Submission, CoreError> {
    Err(CoreError::Provider(
        "Google video is not implemented yet".into(),
    ))
}

pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    Err(CoreError::Provider(
        "Google speech is not implemented yet".into(),
    ))
}

pub async fn music(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &MusicRequest,
) -> Result<Submission, CoreError> {
    Err(CoreError::Provider(
        "Google music is not implemented yet".into(),
    ))
}

pub async fn poll(ctx: &ProviderCtx, job: &RemoteJob) -> Result<PollResult, CoreError> {
    Err(CoreError::Provider(
        "Google poll is not implemented yet".into(),
    ))
}
