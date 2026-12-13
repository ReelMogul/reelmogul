// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Portable native studio engine for ReelMogul.
//!
//! `reelmogul-core` is intentionally independent of any desktop shell or UI
//! framework so it can back the Tauri desktop app, future CLIs, headless
//! servers, or agent interfaces.

pub mod ai;
pub mod assembly;
pub mod cas;
pub mod direction;
pub mod director;
pub mod error;
pub mod export;
pub mod generation;
pub mod library;
pub mod media;
pub mod production;
pub mod project;
pub mod providers;
pub mod secrets;
pub mod storage;
pub mod takes;

pub use assembly::{
    AnimaticShotInput, MasterAssemblyPlan, MasterShotInput, compile_animatic_mp4,
    compile_master_mp4, validate_animatic_plan,
};
pub use cas::{
    BlobSlice, CasStore, ParsedRange, StoredBlob, parse_byte_range, parse_byte_range_rfc9110,
    read_blob_range, validate_sha256,
};
pub use direction::{
    CreativeDirection, DirectionScope, EffectiveDirection, ProjectBible, StylePreset,
    UpsertCreativeDirectionRequest, UpsertProjectBibleRequest, compute_stale_targets,
    resolve_effective_direction, style_presets,
};
pub use director::{ApplyDirectorProposalResult, DirectorProposal, ProposedChange};
pub use error::CoreError;
pub use export::{
    ARCHIVE_FORMAT_VERSION, ImportLibraryResult, ImportProjectResult, MAX_ARCHIVE_ENTRIES,
    MAX_ARCHIVE_UNCOMPRESSED_BYTES,
};
pub use generation::{
    BudgetSummary, CONFIRM_PAID_THRESHOLD_CENTS, CostEstimate, DEFAULT_BUDGET_LIMIT_CENTS,
    GenerationJob, GenerationJobResult, JobStatus, ModalityRoute, ProviderConfig, ProviderOverview,
    ProviderStatus, SubmitJobRequest, evaluate_batch_budget,
};
pub use library::{
    Collection, CollectionItem, CreateElementRequest, ElementAsset, ElementKind, ElementLifecycle,
    ElementRevision, LibraryElement, ProjectAttachment, UpdateElementRequest,
};
pub use media::{MediaKind, MediaProbe};
pub use production::{
    CreateVideoRequest, GuideStep, ParsedScene, ParsedScreenplay, ParsedShot, ProductionGuide,
    ProjectReadinessSnapshot, Scene, ScriptBreakdownResult, Shot, UpdateShotRequest, Video,
    VideoDetail, evaluate_production_guide, parse_screenplay,
};
pub use project::{MediaAsset, PingInfo, Project, StudioSettings};
pub use providers::{
    GeneratedOutput, GenerationRequest, Modality, ProviderCapabilities, ProviderModelInfo,
    ProviderTestResult, ReferenceImageInput, default_model_for, estimate_generation_cost_cents,
    execute_generation, provider_catalog, test_provider_connection, validate_provider_id,
    wrap_pcm_s16le_to_wav,
};
pub use secrets::{SECRETS_FILE_ENV, SecretStatus, SecretStore};
pub use storage::{DATA_DIR_ENV, StudioStore};
pub use takes::{AssemblyConfig, GeneratedTakeResult, Take, UpdateAssemblyRequest};

/// Returns the crate version string.
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }
}
