// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Anthropic adapter. STUB: to be implemented per `docs/ai-services.md`.

#![allow(unused_variables)]

use crate::CoreError;
use crate::ai::request::*;
use crate::ai::spec::ModelSpec;

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// Researched baseline catalog.
pub fn catalog() -> Vec<ModelSpec> {
    Vec::new()
}

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    Err(CoreError::Provider(
        "Anthropic verify is not implemented yet".into(),
    ))
}

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    Err(CoreError::Provider(
        "Anthropic text is not implemented yet".into(),
    ))
}
