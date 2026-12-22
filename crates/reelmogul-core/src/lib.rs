// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Portable native studio engine for ReelMogul.
//!
//! `reelmogul-core` is intentionally independent of any desktop shell or UI
//! framework so it can back the Tauri desktop app, future CLIs, headless
//! servers, or agent interfaces.

pub mod ai;
pub mod assembly;
pub mod auto_cast;
pub mod batches;
pub mod blocking;
pub mod callsheet;
pub mod cas;
pub mod casting;
pub mod decide;
pub mod direction;
pub mod director;
pub mod error;
pub mod export;
pub mod generation;
pub mod library;
pub mod media;
pub mod production;
pub mod project;
pub mod refpack;
pub mod review;
pub mod scene_plan;
pub mod secrets;
pub mod storage;
pub mod takes;
pub mod writing;

pub use assembly::{
    AnimaticShotInput, MasterAssemblyPlan, MasterShotInput, compile_animatic_mp4,
    compile_master_mp4, validate_animatic_plan,
};
pub use auto_cast::{AutoCastOptions, AutoCastPlan, AutoCastResult};
pub use batches::{BatchAction, BatchFallback, BatchHold, BatchStatus, RenderBatch};
pub use blocking::{BlockedSubject, Blocking, FrameSide, Gaze};
pub use callsheet::{FilmCallSheet, GapLine, NeedLine, ProofState};
pub use cas::{
    BlobSlice, CasStore, ParsedRange, StoredBlob, parse_byte_range, parse_byte_range_rfc9110,
    read_blob_range, validate_sha256,
};
pub use casting::{
    CandidateState, CastMember, CastState, CastWarning, CastingCandidate, CastingRound,
    CharacterCasting, CharacterSheet, CharacterTraits, SideLine, VoiceAudition, VoiceChoice,
    VoicePick,
};
pub use decide::{DecideRequest, Decision};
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
    BudgetSummary, CONFIRM_PAID_THRESHOLD_CENTS, ConnectKeyResult, ConnectionCheck, CostEstimate,
    DEFAULT_BUDGET_LIMIT_CENTS, DEMO_PROVIDERS_ENV, GateItem, GenerationJob, GenerationJobResult,
    JobExtras, JobStatus, LabeledRef, Modality, OnboardingStatus, ProviderAlert, ProviderConfig,
    ProviderOverview, ProviderStatus, RouteOption, SubmitJobRequest, TaskRoute,
    demo_providers_enabled, evaluate_batch_budget, is_loopback_url, sanitize_base_url,
};
pub use library::{
    CastVoice, Collection, CollectionItem, CreateElementRequest, ElementAsset, ElementKind,
    ElementLifecycle, ElementRevision, LibraryElement, ProjectAttachment, ProviderVoice,
    UpdateElementRequest, VoiceCasting,
};
pub use media::{MediaKind, MediaProbe};
pub use production::{
    CreateVideoRequest, GuideStep, ParsedScene, ParsedScreenplay, ParsedShot, ProductionGuide,
    ProjectReadinessSnapshot, Scene, ScriptBreakdownResult, Shot, ShotGenContext,
    UpdateShotRequest, Video, VideoDetail, evaluate_production_guide, parse_screenplay,
};
pub use project::{MediaAsset, PingInfo, Project, StudioSettings};
pub use refpack::ViewRole;
pub use review::{
    DialogueCheck, DialogueVerdict, FilmMetrics, FilmReview, FilmScores, IssueCategory,
    IssueSource, ReviewCost, ReviewIssue, ReviewOptions, Segment, Severity, ShotReview, ShotSource,
    TranscriptInfo, VisionCritique, VisionScores,
};
pub use secrets::{SECRETS_FILE_ENV, SecretStatus, SecretStore};
pub use storage::{DATA_DIR_ENV, StudioStore};
pub use takes::{
    AssemblyConfig, GeneratedTakeResult, SyncPlan, Take, TakeProblem, UpdateAssemblyRequest,
    clean_speaker, is_off_screen_speaker, plan_shot_sync,
};
pub use writing::{ScreenplayDraft, clean_screenplay_output};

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
