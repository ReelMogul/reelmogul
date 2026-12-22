// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Generation engine: provider connections, task routing, durable jobs with
//! remote polling and restart resume, budget authorization, and the
//! first-run onboarding gate. See `docs/ai-services.md`.

use std::fs;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ai::providers::{ProviderInfo, ProviderKind, detect_key_provider, provider_infos};
use crate::ai::{
    self, AudioIntent, Capability, ConnectSuggestion, EstimateUnits, ImageInput, ImageRequest,
    MediaOutput, ModelSpec, MusicRequest, NeedCoverage, PollResult, Pricing, ProductionTask,
    ProviderCtx, ProviderFailure, ProviderFailureKind, RefRole, RemoteJob, SfxRequest, SpeechLine,
    SpeechRequest, StudioNeed, Submission, TaskFit, TextRequest, VideoRequest,
};
use crate::error::CoreError;
use crate::media;
use crate::project::MediaAsset;
use crate::secrets::{SecretStatus, SecretStore};
use crate::storage::{StudioStore, next_id, next_staging_path, unix_millis};

/// Default monthly studio budget cap in US cents ($50.00).
pub const DEFAULT_BUDGET_LIMIT_CENTS: u32 = 5_000;
/// Paid single-job or batch threshold above which explicit user confirmation is required ($0.50).
pub const CONFIRM_PAID_THRESHOLD_CENTS: u32 = 50;
/// Environment flag letting the offline demo provider count as connected and
/// satisfy the onboarding gate. For automated tests and development only.
pub const DEMO_PROVIDERS_ENV: &str = "REELMOGUL_DEMO_PROVIDERS";
/// Longest a foreground request waits on remote work before handing the job
/// to the background poller (20 minutes).
pub const DEFAULT_FOREGROUND_WAIT_MS: u64 = 20 * 60 * 1000;
/// How long accepted remote work may keep erroring on poll before it is
/// failed (with its cost counted as unknown).
const POLL_ERROR_PATIENCE: Duration = Duration::from_secs(30 * 60);

/// Marks a job as being polled by this process; released on drop.
struct PollGuard<'a> {
    store: &'a StudioStore,
    job_id: String,
}

impl<'a> PollGuard<'a> {
    fn claim(store: &'a StudioStore, job_id: &str) -> Result<Option<Self>, CoreError> {
        let mut active = store
            .active_polls
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?;
        if !active.insert(job_id.to_string()) {
            return Ok(None);
        }
        Ok(Some(Self {
            store,
            job_id: job_id.to_string(),
        }))
    }
}

impl Drop for PollGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.store.active_polls.lock() {
            active.remove(&self.job_id);
        }
    }
}

/// What kind of output a job produces (the UI's media vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    Video,
    Speech,
    Music,
    Sfx,
}

impl Modality {
    pub const ALL: [Self; 6] = [
        Self::Text,
        Self::Image,
        Self::Video,
        Self::Speech,
        Self::Music,
        Self::Sfx,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Video => "video",
            Self::Speech => "speech",
            Self::Music => "music",
            Self::Sfx => "sfx",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str() == raw.trim().to_ascii_lowercase())
            .ok_or_else(|| CoreError::InvalidInput(format!("unknown generation modality: {raw}")))
    }

    /// Modality a production task outputs.
    pub const fn of_task(task: ProductionTask) -> Self {
        match task {
            ProductionTask::Screenplay
            | ProductionTask::DirectorNotes
            | ProductionTask::ContinuityReview
            | ProductionTask::Decide
            | ProductionTask::Breakdown
            | ProductionTask::Transcribe => Self::Text,
            ProductionTask::DesignReference | ProductionTask::StoryboardStill => Self::Image,
            ProductionTask::ShotTake => Self::Video,
            ProductionTask::Dialogue => Self::Speech,
            ProductionTask::Score => Self::Music,
            ProductionTask::Sound => Self::Sfx,
        }
    }

    /// Default task for a bare modality request.
    pub const fn default_task(self, target_kind: &str) -> ProductionTask {
        match self {
            Self::Text => ProductionTask::Screenplay,
            Self::Image => {
                if matches!(target_kind.as_bytes(), b"storyboard_still") {
                    ProductionTask::StoryboardStill
                } else {
                    ProductionTask::DesignReference
                }
            }
            Self::Video => ProductionTask::ShotTake,
            Self::Speech => ProductionTask::Dialogue,
            Self::Music => ProductionTask::Score,
            Self::Sfx => ProductionTask::Sound,
        }
    }
}

/// Persisted configuration for a provider backend (non-secret fields only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderConfig {
    pub provider_id: String,
    pub base_url: String,
    pub enabled: bool,
    pub updated_at_ms: String,
}

/// Last verification outcome for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ConnectionCheck {
    pub ok: bool,
    pub message: String,
    pub failure_kind: Option<ProviderFailureKind>,
    pub checked_at_ms: String,
}

/// One provider as the setup board shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ProviderStatus {
    pub info: ProviderInfo,
    pub config: ProviderConfig,
    pub secret: SecretStatus,
    /// `None` until first verified.
    pub check: Option<ConnectionCheck>,
    /// Whether this provider currently counts as connected for routing.
    pub connected: bool,
    /// Needs this provider could cover (from its catalog, before connecting).
    pub offers: Vec<StudioNeed>,
    /// Models usable now (discovered, or catalog until first verified).
    pub models: Vec<ModelSpec>,
    /// Set when real work failed because the account can't be used (out of
    /// credits, key revoked); cleared by the next paid success.
    pub alert: Option<ProviderAlert>,
}

/// A provider account problem found by real work, not by a connection test
/// (e.g. OpenAI's key lists models fine but has no credits left).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderAlert {
    pub kind: ProviderFailureKind,
    pub message: String,
    pub at_ms: String,
}

/// Failure kinds that mean the account itself can't be used until the user
/// fixes it, as opposed to one request failing.
pub const fn is_account_failure(kind: ProviderFailureKind) -> bool {
    matches!(
        kind,
        ProviderFailureKind::Billing
            | ProviderFailureKind::Auth
            | ProviderFailureKind::Verification
    )
}

/// Active route for a production task, with how well it fits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct TaskRoute {
    pub task: ProductionTask,
    pub need: StudioNeed,
    /// Empty when no connected service can do the task.
    pub provider_id: String,
    pub model_id: String,
    pub model_name: String,
    pub fit: Option<TaskFit>,
    /// Every connected model that qualifies, the studio's default first.
    pub alternatives: Vec<RouteOption>,
    /// The filmmaker picked this model. When false the studio chose it, as
    /// its default at the time.
    pub picked: bool,
    pub updated_at_ms: String,
}

/// A qualifying model for a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct RouteOption {
    pub provider_id: String,
    pub model_id: String,
    pub model_name: String,
    pub fit: TaskFit,
    pub pricing: Pricing,
}

/// One gate item of first-run setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct GateItem {
    pub task: ProductionTask,
    pub need: StudioNeed,
    /// A connected model can do it.
    pub routed: bool,
    /// A real generation succeeded.
    pub proven: bool,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub message: String,
    /// Output of the last successful probe (logline text, or frame asset id).
    pub sample_text: Option<String>,
    pub sample_asset_id: Option<String>,
}

/// First-run setup status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct OnboardingStatus {
    pub complete: bool,
    /// All gate items proven: setup may be finished.
    pub can_finish: bool,
    pub gate: Vec<GateItem>,
}

/// Everything the setup board and Production Office render.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ProviderOverview {
    pub providers: Vec<ProviderStatus>,
    pub routes: Vec<TaskRoute>,
    pub coverage: Vec<NeedCoverage>,
    pub suggestions: Vec<ConnectSuggestion>,
    pub onboarding: OnboardingStatus,
}

/// Result of pasting a key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ConnectKeyResult {
    pub provider_id: String,
    pub status: ProviderStatus,
    /// Needs this connection newly covers.
    pub newly_covered: Vec<StudioNeed>,
}

/// Lifecycle state of a durable generation job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw.trim() {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(CoreError::InvalidInput(format!(
                "unknown job status: {other}"
            ))),
        }
    }
}

/// Persisted durable generation job record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct GenerationJob {
    pub id: String,
    pub project_id: Option<String>,
    pub task: Option<ProductionTask>,
    pub target_kind: String,
    pub target_id: Option<String>,
    pub modality: Modality,
    pub provider_id: String,
    pub model_id: String,
    pub prompt: String,
    pub status: JobStatus,
    pub estimated_cost_cents: u32,
    pub actual_cost_cents: Option<u32>,
    /// The provider may have charged but did not say how much.
    pub cost_unknown: bool,
    /// Work is running at the provider (resumable after restart).
    pub is_remote: bool,
    /// 0.0–1.0 when the provider reports progress.
    pub progress: Option<f32>,
    pub output_asset_id: Option<String>,
    pub output_text: Option<String>,
    pub error_message: Option<String>,
    /// Parsed from `error_message` for UI directions.
    pub failure_kind: Option<ProviderFailureKind>,
    /// Why the engine routed this job where it did, when that differs from
    /// the user's route (e.g. a fallback after a provider ran out of credits).
    pub note: Option<String>,
    pub created_at_ms: String,
    pub started_at_ms: Option<String>,
    pub completed_at_ms: Option<String>,
}

/// Studio spend & budget ledger summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct BudgetSummary {
    pub limit_cents: u32,
    pub total_spent_cents: u32,
    pub pending_estimated_cents: u32,
    pub remaining_cents: u32,
    pub completed_jobs: u32,
    pub failed_jobs: u32,
    pub active_jobs: u32,
}

/// Upfront cost & budget authorization check for a single job or batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CostEstimate {
    pub item_count: u32,
    pub estimated_cost_cents: u32,
    pub remaining_budget_cents: u32,
    pub within_budget: bool,
    pub requires_confirmation: bool,
    pub warning: Option<String>,
}

/// Parameters accepted when submitting a new generation job.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct SubmitJobRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    /// Production task; derived from `modality` + `target_kind` when absent.
    #[serde(default)]
    pub task: Option<ProductionTask>,
    #[serde(default = "default_target_kind")]
    pub target_kind: String,
    #[serde(default)]
    pub target_id: Option<String>,
    pub modality: Modality,
    pub prompt: String,
    #[serde(default)]
    pub negative_prompt: Option<String>,
    #[serde(default)]
    pub reference_asset_ids: Vec<String>,
    #[serde(default)]
    pub provider_override: Option<String>,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<f32>,
    #[serde(default)]
    pub color_hex: Option<String>,
    #[serde(default)]
    pub confirm_paid: bool,
}

fn default_target_kind() -> String {
    "standalone".to_string()
}

impl SubmitJobRequest {
    /// Convenience constructor for engine-internal jobs.
    pub fn new(task: ProductionTask, prompt: impl Into<String>) -> Self {
        Self {
            project_id: None,
            task: Some(task),
            target_kind: default_target_kind(),
            target_id: None,
            modality: Modality::of_task(task),
            prompt: prompt.into(),
            negative_prompt: None,
            reference_asset_ids: Vec::new(),
            provider_override: None,
            model_override: None,
            duration_secs: None,
            color_hex: None,
            confirm_paid: false,
        }
    }

    fn resolved_task(&self) -> ProductionTask {
        self.task
            .unwrap_or_else(|| self.modality.default_task(&self.target_kind))
    }
}

/// Engine-internal extras a caller can attach to a job (not part of the
/// public request schema).
#[derive(Debug, Clone, Default)]
pub struct JobExtras {
    /// Labeled references (cast, location…) used instead of bare ids.
    pub references: Vec<LabeledRef>,
    /// Storyboard still used as the video's opening frame.
    pub start_frame_asset_id: Option<String>,
    pub audio: AudioIntent,
    pub speech_lines: Vec<SpeechLine>,
    pub system: Option<String>,
    pub json_schema: Option<serde_json::Value>,
    /// A longer answer than the default allows, for a text job that needs
    /// the room (a scene plan grows with its shots). `None`: the default.
    pub max_output_tokens: Option<u32>,
    /// What the answer is likely to take, when `max_output_tokens` is
    /// headroom (for a model that thinks before it writes) and not what is
    /// expected to be spent. The job is priced on this. `None`: priced on
    /// the whole allowance.
    pub likely_output_tokens: Option<u32>,
    pub aspect_ratio: Option<String>,
    /// For video takes: what the embedded audio is for (`dialogue` when the
    /// clip speaks the line, `ambient` otherwise). Stored with the job so a
    /// take finalized after a restart gets the same role.
    pub audio_role: Option<String>,
    /// Plain-English note recorded on the job (e.g. why a different model
    /// was chosen). A provider-fallback note takes precedence.
    pub note: Option<String>,
}

/// A reference asset with its role in the shot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabeledRef {
    pub asset_id: String,
    pub role: RefRole,
    pub label: String,
}

/// Combined outcome of executing a generation job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct GenerationJobResult {
    pub job: GenerationJob,
    pub output_asset: Option<MediaAsset>,
}

/// Pure-function budget authorization evaluator used before launching paid work.
pub fn evaluate_batch_budget(
    item_count: u32,
    per_item_cents: u32,
    budget: &BudgetSummary,
    confirm_threshold_cents: u32,
) -> CostEstimate {
    let estimated_cost_cents = item_count.saturating_mul(per_item_cents);
    let within_budget = estimated_cost_cents == 0 || estimated_cost_cents <= budget.remaining_cents;
    let requires_confirmation =
        estimated_cost_cents > 0 && estimated_cost_cents >= confirm_threshold_cents;

    let warning = if !within_budget {
        Some(format!(
            "Estimated cost (${:.2}) exceeds remaining studio budget (${:.2}). Raise the cap in Production Office.",
            f64::from(estimated_cost_cents) / 100.0,
            f64::from(budget.remaining_cents) / 100.0
        ))
    } else if requires_confirmation {
        Some(format!(
            "This generation is estimated at ${:.2}. Confirm to authorize spend.",
            f64::from(estimated_cost_cents) / 100.0
        ))
    } else {
        None
    };

    CostEstimate {
        item_count,
        estimated_cost_cents,
        remaining_budget_cents: budget.remaining_cents,
        within_budget,
        requires_confirmation,
        warning,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredJobParams {
    #[serde(default)]
    negative_prompt: Option<String>,
    #[serde(default)]
    reference_asset_ids: Vec<String>,
    #[serde(default)]
    duration_secs: Option<f32>,
    #[serde(default)]
    color_hex: Option<String>,
    #[serde(default)]
    audio_role: Option<String>,
    /// Engine extras needed to re-run a generic job faithfully.
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    json_schema: Option<serde_json::Value>,
    /// The longer answer a job asked for, so a re-run is not cut short
    /// where the first run was not.
    #[serde(default)]
    max_output_tokens: Option<u32>,
    #[serde(default)]
    labeled_refs: Vec<StoredRef>,
    /// Replay-cache key when the generation cache is enabled.
    #[serde(default)]
    cache_key: Option<String>,
    /// The voice asked for on each spoken line of a speech job (`None` on a
    /// line means the model's default voice). Absent on jobs recorded
    /// before voices were kept.
    #[serde(default)]
    speech_voices: Option<Vec<Option<String>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRef {
    asset_id: String,
    role: RefRole,
    label: String,
}

/// Whether `REELMOGUL_DEMO_PROVIDERS=1` is set (tests/dev only).
pub fn demo_providers_enabled() -> bool {
    std::env::var(DEMO_PROVIDERS_ENV).is_ok_and(|v| v.trim() == "1")
}

/// Shared HTTP client for providers (long timeout: media calls can be slow).
fn http_client() -> Result<reqwest::Client, CoreError> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let c = ai::http::build_client(Duration::from_secs(15 * 60))?;
    Ok(CLIENT.get_or_init(|| c).clone())
}

fn kind_of(provider_id: &str) -> ProviderKind {
    crate::ai::providers::provider_info(provider_id).map_or(ProviderKind::ApiKey, |i| i.kind)
}

pub(crate) fn provider_name(provider_id: &str) -> String {
    crate::ai::providers::provider_info(provider_id)
        .map_or_else(|| provider_id.to_string(), |i| i.display_name)
}

/// Plain words for why an account can't be used ("is out of credits").
pub fn account_problem_words(kind: ProviderFailureKind) -> &'static str {
    match kind {
        ProviderFailureKind::Billing => "is out of credits",
        ProviderFailureKind::Auth => "rejected its key",
        ProviderFailureKind::Verification => "needs organization verification",
        _ => "can't be used right now",
    }
}

/// The error a job that did not finish stands for. Its message was written
/// as an error already ("provider error: ..."), so it is not announced twice.
pub fn job_failure(message: Option<&str>, otherwise: &str) -> CoreError {
    let said = message.map(str::trim).filter(|m| !m.is_empty());
    let said = said.unwrap_or(otherwise);
    CoreError::Provider(
        said.strip_prefix("provider error: ")
            .unwrap_or(said)
            .to_string(),
    )
}

/// The note on a take's job when it was shot a second time without the
/// cast's reference pictures (see [`from_the_still_alone`]).
pub(crate) const SHOT_FROM_THE_STILL_ALONE: &str = "The video model refused the cast's \
    reference pictures, so this take was shot from the storyboard frame alone. Check the faces.";

/// What to shoot again when a take was refused for what it showed.
///
/// A video model's moderation refuses some reference pictures (a lifelike
/// face it takes for a real person's) that it accepts inside an opening
/// frame. The refusal can come when the request is queued or, as on Venice,
/// on the first poll after it was accepted. The storyboard still already
/// has the cast in it, so the take is shot from the still alone, once, and
/// its job says so. `None` when there is nothing to drop or no still.
fn from_the_still_alone(failed: &GenerationJob, extras: &JobExtras) -> Option<JobExtras> {
    let refused = failed.status == JobStatus::Failed
        && failed.failure_kind == Some(ProviderFailureKind::Safety);
    let had_faces = extras
        .references
        .iter()
        .any(|r| r.role == RefRole::Character);
    if !(refused
        && failed.modality == Modality::Video
        && extras.start_frame_asset_id.is_some()
        && had_faces)
    {
        return None;
    }
    let said = SHOT_FROM_THE_STILL_ALONE;
    Some(JobExtras {
        references: Vec::new(),
        note: Some(match extras.note.as_deref().filter(|n| !n.is_empty()) {
            Some(n) => format!("{n} {said}"),
            None => said.to_string(),
        }),
        ..extras.clone()
    })
}

fn fallback_note(from: &str, kind: ProviderFailureKind, to: &ModelSpec) -> String {
    format!(
        "Ran on {} ({}) because {} {}.",
        provider_name(&to.provider_id),
        to.display_name,
        provider_name(from),
        account_problem_words(kind)
    )
}

fn failure_msg(kind: ProviderFailureKind, msg: impl Into<String>) -> CoreError {
    ProviderFailure::new(kind, msg).into()
}

impl StudioStore {
    /// Lets the offline demo count as a connected provider (tests/dev).
    pub fn set_demo_providers(&self, enabled: bool) {
        self.demo_providers
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Points a provider at another base URL for this store only (tests and
    /// self-hosted gateways). Takes precedence over config and environment.
    pub fn set_base_url_override(
        &self,
        provider_id: &str,
        base_url: &str,
    ) -> Result<(), CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        let clean = sanitize_base_url(base_url, ai::default_base_url(provider_id))?;
        self.base_url_overrides
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?
            .insert(provider_id.to_string(), clean);
        Ok(())
    }

    /// Sets how long a foreground request waits for remote work before
    /// leaving it to the background poller.
    pub fn set_foreground_wait(&self, wait: Duration) {
        self.foreground_wait_ms.store(
            u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    fn foreground_wait(&self) -> Duration {
        Duration::from_millis(
            self.foreground_wait_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Enables the replay cache for identical generation requests in `dir`
    /// (the film test loop). Never enabled by the app: a normal "shoot
    /// again" must always make a new take.
    pub fn set_generation_cache(&self, dir: Option<&std::path::Path>) -> Result<(), CoreError> {
        if let Some(d) = dir {
            fs::create_dir_all(d)?;
        }
        *self
            .generation_cache
            .lock()
            .map_err(|_| CoreError::LockPoisoned)? = dir.map(std::path::Path::to_path_buf);
        Ok(())
    }

    fn generation_cache_dir(&self) -> Result<Option<std::path::PathBuf>, CoreError> {
        Ok(self
            .generation_cache
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?
            .clone())
    }

    fn cache_load(&self, key: &str) -> Result<Option<Executed>, CoreError> {
        let Some(dir) = self.generation_cache_dir()? else {
            return Ok(None);
        };
        let Ok(meta) = fs::read_to_string(dir.join(format!("{key}.json"))) else {
            return Ok(None);
        };
        let Ok(entry) = serde_json::from_str::<CachedOutput>(&meta) else {
            return Ok(None);
        };
        Ok(match entry {
            CachedOutput::Text { text, model } => Some(Executed::Text(ai::TextOutput {
                text,
                model,
                usage: ai::Usage::default(),
                cost_usd: Some(0.0),
            })),
            CachedOutput::Media {
                mime_type,
                ext,
                model,
            } => match fs::read(dir.join(format!("{key}.bin"))) {
                Ok(bytes) => Some(Executed::Media(MediaOutput {
                    bytes,
                    mime_type,
                    ext,
                    model,
                    cost_usd: Some(0.0),
                })),
                Err(_) => None,
            },
        })
    }

    fn cache_store_for_job(
        &self,
        job_id: &str,
        entry: &CachedOutput,
        bytes: Option<&[u8]>,
    ) -> Result<(), CoreError> {
        let Some(dir) = self.generation_cache_dir()? else {
            return Ok(());
        };
        let params_json: String = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT params_json FROM generation_jobs WHERE id = ?1",
                params![job_id],
                |r| r.get(0),
            )?
        };
        let Some(key) = serde_json::from_str::<StoredJobParams>(&params_json)
            .ok()
            .and_then(|p| p.cache_key)
        else {
            return Ok(());
        };
        if let Some(b) = bytes {
            fs::write(dir.join(format!("{key}.bin")), b)?;
        }
        fs::write(
            dir.join(format!("{key}.json")),
            serde_json::to_string(entry)?,
        )?;
        Ok(())
    }

    pub(crate) fn demo_enabled(&self) -> bool {
        self.demo_providers
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    // ------------------------------------------------------------------
    // Provider configuration & connection state
    // ------------------------------------------------------------------

    /// Reads persisted non-secret config for a provider, with defaults.
    pub fn get_provider_config(&self, provider_id: &str) -> Result<ProviderConfig, CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let found: Option<(String, i64, String)> = conn
            .query_row(
                "SELECT base_url, enabled, updated_at_ms FROM provider_configs WHERE provider_id = ?1",
                params![provider_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(match found {
            Some((base_url, enabled, updated_at_ms)) => ProviderConfig {
                provider_id: provider_id.to_string(),
                base_url,
                enabled: enabled != 0,
                updated_at_ms,
            },
            None => ProviderConfig {
                provider_id: provider_id.to_string(),
                base_url: ai::default_base_url(provider_id).to_string(),
                enabled: true,
                updated_at_ms: String::new(),
            },
        })
    }

    /// Updates a provider's non-secret configuration. Only local providers
    /// accept a custom base URL; cloud providers always use their default.
    pub fn update_provider_config(
        &self,
        provider_id: &str,
        base_url: &str,
        enabled: bool,
    ) -> Result<ProviderConfig, CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        let default_url = ai::default_base_url(provider_id);
        let clean_url = if kind_of(provider_id) == ProviderKind::Local {
            sanitize_base_url(base_url, default_url)?
        } else {
            default_url.to_string()
        };
        let updated_at_ms = unix_millis().to_string();
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO provider_configs (provider_id, base_url, enabled, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(provider_id) DO UPDATE SET
                 base_url = excluded.base_url,
                 enabled = excluded.enabled,
                 updated_at_ms = excluded.updated_at_ms",
            params![provider_id, clean_url, i64::from(enabled), updated_at_ms],
        )?;
        if kind_of(provider_id) == ProviderKind::Local {
            // A new endpoint invalidates what we discovered on the old one.
            conn.execute(
                "DELETE FROM provider_models WHERE provider_id = ?1",
                params![provider_id],
            )?;
            conn.execute(
                "DELETE FROM provider_checks WHERE provider_id = ?1",
                params![provider_id],
            )?;
        }
        Ok(ProviderConfig {
            provider_id: provider_id.to_string(),
            base_url: clean_url,
            enabled,
            updated_at_ms,
        })
    }

    /// The open account alert for a provider, if any.
    pub fn provider_alert(&self, provider_id: &str) -> Result<Option<ProviderAlert>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT kind, message, at_ms FROM provider_alerts WHERE provider_id = ?1",
                params![provider_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(kind, message, at_ms)| {
            ai::failure_kind_of(&format!("[{kind}]")).map(|kind| ProviderAlert {
                kind,
                message,
                at_ms,
            })
        }))
    }

    /// Providers with an open account alert.
    pub(crate) fn alerted_providers(&self) -> Result<Vec<String>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare("SELECT provider_id FROM provider_alerts")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    pub(crate) fn record_provider_alert(
        &self,
        provider_id: &str,
        kind: ProviderFailureKind,
        message: &str,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO provider_alerts (provider_id, kind, message, at_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(provider_id) DO UPDATE SET kind = excluded.kind,
                 message = excluded.message, at_ms = excluded.at_ms",
            params![provider_id, kind.as_str(), message, unix_millis().to_string()],
        )?;
        Ok(())
    }

    /// Clears a provider's alert (all kinds, or only `kind`).
    pub(crate) fn clear_provider_alert(
        &self,
        provider_id: &str,
        kind: Option<ProviderFailureKind>,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        match kind {
            Some(k) => conn.execute(
                "DELETE FROM provider_alerts WHERE provider_id = ?1 AND kind = ?2",
                params![provider_id, k.as_str()],
            )?,
            None => conn.execute(
                "DELETE FROM provider_alerts WHERE provider_id = ?1",
                params![provider_id],
            )?,
        };
        Ok(())
    }

    fn get_check(&self, provider_id: &str) -> Result<Option<ConnectionCheck>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let row: Option<(i64, String, Option<String>, String)> = conn
            .query_row(
                "SELECT ok, message, failure_kind, checked_at_ms FROM provider_checks WHERE provider_id = ?1",
                params![provider_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        Ok(row.map(|(ok, message, kind, at)| ConnectionCheck {
            ok: ok != 0,
            message,
            failure_kind: kind
                .as_deref()
                .and_then(|k| ai::failure_kind_of(&format!("[{k}]"))),
            checked_at_ms: at,
        }))
    }

    fn cached_models(&self, provider_id: &str) -> Result<Vec<ModelSpec>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT spec_json FROM provider_models WHERE provider_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![provider_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(spec) = serde_json::from_str::<ModelSpec>(&r?) {
                out.push(spec);
            }
        }
        Ok(out)
    }

    /// Whether `provider_id` counts as connected for routing.
    fn is_connected(&self, provider_id: &str, secrets: &SecretStore) -> Result<bool, CoreError> {
        if !self.get_provider_config(provider_id)?.enabled {
            return Ok(false);
        }
        let check = self.get_check(provider_id)?;
        Ok(match kind_of(provider_id) {
            ProviderKind::Builtin => self.demo_enabled(),
            // Local servers count only once seen running.
            ProviderKind::Local => check.is_some_and(|c| c.ok),
            // Keys count when present and not known-bad.
            ProviderKind::ApiKey => {
                secrets.status(provider_id)?.has_key && check.is_none_or(|c| c.ok)
            }
            ProviderKind::Managed => false,
        })
    }

    /// Models usable for routing from one provider.
    pub(crate) fn provider_models(&self, provider_id: &str) -> Result<Vec<ModelSpec>, CoreError> {
        let cached = self.cached_models(provider_id)?;
        if kind_of(provider_id) == ProviderKind::Builtin {
            return Ok(ai::catalog_for(provider_id));
        }
        if !cached.is_empty() || kind_of(provider_id) != ProviderKind::ApiKey {
            // Local servers: only what is actually installed (their catalog
            // lists recommended downloads, which must never be routed to).
            return Ok(cached);
        }
        // Unverified key: optimistic catalog until the first check refines it.
        Ok(ai::catalog_for(provider_id))
    }

    /// The voice asked for on each line of a speech job: `Some(None)` per
    /// line when the model's default voice spoke. `None` when the job did
    /// not record its voices (it predates that) or is not a speech job.
    pub(crate) fn job_speech_voices(
        &self,
        job_id: &str,
    ) -> Result<Option<Vec<Option<String>>>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let params_json: Option<String> = conn
            .query_row(
                "SELECT params_json FROM generation_jobs WHERE id = ?1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(params_json
            .and_then(|p| serde_json::from_str::<StoredJobParams>(&p).ok())
            .and_then(|p| p.speech_voices))
    }

    /// All models from connected providers.
    pub fn connected_models(&self, secrets: &SecretStore) -> Result<Vec<ModelSpec>, CoreError> {
        let mut out = Vec::new();
        for id in ai::PROVIDER_IDS {
            if self.is_connected(id, secrets)? {
                out.extend(self.provider_models(id)?);
            }
        }
        Ok(out)
    }

    /// Builds the adapter context for a provider.
    pub fn provider_ctx(
        &self,
        provider_id: &str,
        secrets: &SecretStore,
    ) -> Result<ProviderCtx, CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        let config = self.get_provider_config(provider_id)?;
        let override_url = self
            .base_url_overrides
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?
            .get(provider_id)
            .cloned();
        let env_url = override_url.or_else(|| {
            std::env::var(ai::base_url_env_var(provider_id))
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
        let base_url = match env_url {
            Some(u) => sanitize_base_url(&u, ai::default_base_url(provider_id))?,
            None if config.base_url.trim().is_empty() => {
                ai::default_base_url(provider_id).to_string()
            }
            None => config.base_url,
        };
        let api_key = match kind_of(provider_id) {
            ProviderKind::Builtin | ProviderKind::Managed => None,
            _ => secrets.get_secret(provider_id)?,
        };
        Ok(ProviderCtx {
            provider_id: provider_id.to_string(),
            base_url,
            api_key,
            http: http_client()?,
        })
    }

    /// Verifies a provider, caches its live model list and connection state,
    /// then fills any unrouted tasks it can now cover.
    pub async fn verify_provider(
        &self,
        provider_id: &str,
        secrets: &SecretStore,
    ) -> Result<ProviderStatus, CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        let ctx = self.provider_ctx(provider_id, secrets)?;
        let result = match ai::verify(&ctx).await {
            Ok(r) => r,
            Err(e) => {
                let msg = ctx.redact(&e.to_string());
                ai::VerifyResult {
                    ok: false,
                    failure: ai::failure_kind_of(&msg),
                    message: msg,
                    models: Vec::new(),
                }
            }
        };
        let now = unix_millis().to_string();
        {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO provider_checks (provider_id, ok, message, failure_kind, checked_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(provider_id) DO UPDATE SET ok = excluded.ok, message = excluded.message,
                     failure_kind = excluded.failure_kind, checked_at_ms = excluded.checked_at_ms",
                params![
                    provider_id,
                    i64::from(result.ok),
                    result.message,
                    result.failure.map(|k| k.as_str()),
                    now
                ],
            )?;
            if result.ok {
                tx.execute(
                    "DELETE FROM provider_models WHERE provider_id = ?1",
                    params![provider_id],
                )?;
                for spec in &result.models {
                    tx.execute(
                        "INSERT OR REPLACE INTO provider_models (provider_id, model_id, spec_json, refreshed_at_ms)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![provider_id, spec.model_id, serde_json::to_string(spec)?, now],
                    )?;
                }
            }
            tx.commit()?;
        }
        if result.ok {
            // A working key settles a revoked-key alert; credits can't be
            // seen from a connection test, so a billing alert stays.
            self.clear_provider_alert(provider_id, Some(ProviderFailureKind::Auth))?;
        }
        self.fill_routes(secrets)?;
        self.provider_status(provider_id, secrets)
    }

    /// Saves a pasted key (provider detected from its prefix unless given),
    /// verifies it and routes newly covered tasks.
    pub async fn connect_key(
        &self,
        secrets: &SecretStore,
        api_key: &str,
        provider_hint: Option<&str>,
    ) -> Result<ConnectKeyResult, CoreError> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err(CoreError::InvalidInput("Paste an API key first.".into()));
        }
        let provider_id = match provider_hint.map(str::trim).filter(|s| !s.is_empty()) {
            Some(h) => ai::canonical_provider_id(h)?.to_string(),
            None => detect_key_provider(key).ok_or_else(|| {
                CoreError::InvalidInput(
                    "This key's format isn't recognized. Choose which service it belongs to."
                        .into(),
                )
            })?,
        };
        if kind_of(&provider_id) != ProviderKind::ApiKey && provider_id != "ollama" {
            return Err(CoreError::InvalidInput(format!(
                "{provider_id} does not use API keys"
            )));
        }
        let before = self.covered_needs(secrets)?;
        {
            let (s, p, k) = (secrets.clone(), provider_id.clone(), key.to_string());
            tokio::task::spawn_blocking(move || s.set_secret(&p, &k))
                .await
                .map_err(|e| CoreError::Provider(format!("keychain worker failed: {e}")))??;
        }
        let status = self.verify_provider(&provider_id, secrets).await?;
        let after = self.covered_needs(secrets)?;
        Ok(ConnectKeyResult {
            provider_id,
            status,
            newly_covered: after.into_iter().filter(|n| !before.contains(n)).collect(),
        })
    }

    /// Removes a provider's key and its discovered state.
    pub fn disconnect_provider(
        &self,
        provider_id: &str,
        secrets: &SecretStore,
    ) -> Result<ProviderStatus, CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        if kind_of(provider_id) == ProviderKind::ApiKey || provider_id == "ollama" {
            secrets.delete_secret(provider_id)?;
        }
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "DELETE FROM provider_models WHERE provider_id = ?1",
                params![provider_id],
            )?;
            conn.execute(
                "DELETE FROM provider_checks WHERE provider_id = ?1",
                params![provider_id],
            )?;
        }
        self.fill_routes(secrets)?;
        self.provider_status(provider_id, secrets)
    }

    fn provider_status(
        &self,
        provider_id: &str,
        secrets: &SecretStore,
    ) -> Result<ProviderStatus, CoreError> {
        let info = crate::ai::providers::provider_info(provider_id).ok_or_else(|| {
            CoreError::InvalidInput(format!("unknown provider id: {provider_id}"))
        })?;
        let secret = if matches!(info.kind, ProviderKind::ApiKey) || provider_id == "ollama" {
            secrets.status(provider_id)?
        } else {
            SecretStatus {
                has_key: false,
                masked_preview: None,
                source: "none".to_string(),
            }
        };
        let catalog = ai::catalog_for(provider_id);
        let offers = StudioNeed::ALL
            .into_iter()
            .filter(|n| {
                catalog
                    .iter()
                    .any(|m| ai::evaluate_fit(m, n.primary_task()).qualifies)
            })
            .collect();
        let connected = self.is_connected(provider_id, secrets)?;
        Ok(ProviderStatus {
            config: self.get_provider_config(provider_id)?,
            secret,
            check: self.get_check(provider_id)?,
            connected,
            offers,
            models: if connected {
                self.provider_models(provider_id)?
            } else {
                Vec::new()
            },
            alert: self.provider_alert(provider_id)?,
            info,
        })
    }

    fn covered_needs(&self, secrets: &SecretStore) -> Result<Vec<StudioNeed>, CoreError> {
        Ok(ai::coverage(&self.connected_models(secrets)?)
            .into_iter()
            .filter(|c| !c.covered_by.is_empty())
            .map(|c| c.need)
            .collect())
    }

    // ------------------------------------------------------------------
    // Task routing
    // ------------------------------------------------------------------

    pub(crate) fn stored_route(
        &self,
        task: ProductionTask,
    ) -> Result<Option<(String, String, String)>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        Ok(conn
            .query_row(
                "SELECT provider_id, model_id, updated_at_ms FROM task_routes WHERE task = ?1",
                params![task.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    /// Whether the filmmaker picked the stored route for `task`.
    fn route_is_picked(&self, task: ProductionTask) -> Result<bool, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        Ok(conn
            .query_row(
                "SELECT picked FROM task_routes WHERE task = ?1",
                params![task.as_str()],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some_and(|p| p != 0))
    }

    /// Stores a route. `picked` says the filmmaker chose it.
    fn write_route(
        &self,
        task: ProductionTask,
        provider_id: &str,
        model_id: &str,
        picked: bool,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO task_routes (task, provider_id, model_id, updated_at_ms, picked)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(task) DO UPDATE SET provider_id = excluded.provider_id,
                 model_id = excluded.model_id, updated_at_ms = excluded.updated_at_ms,
                 picked = excluded.picked",
            params![
                task.as_str(),
                provider_id,
                model_id,
                unix_millis().to_string(),
                i64::from(picked)
            ],
        )?;
        Ok(())
    }

    /// Qualifying connected models for a task, the studio's default first
    /// ([`ai::ranked_for`]: capabilities, the vendor's own marks, price).
    fn ranked_options(task: ProductionTask, connected: &[ModelSpec]) -> Vec<(ModelSpec, TaskFit)> {
        ai::ranked_for(connected, task)
    }

    /// Routes every task whose route is missing, disconnected or no longer
    /// qualifying to the studio's default among the connected models. A
    /// route that still qualifies is kept, the filmmaker's pick or not:
    /// swapping a model under a film in progress would change its look.
    pub fn fill_routes(&self, secrets: &SecretStore) -> Result<(), CoreError> {
        let connected = self.connected_models(secrets)?;
        for task in ProductionTask::ALL {
            let current = self.stored_route(task)?;
            let still_good = current.as_ref().is_some_and(|(p, m, _)| {
                connected.iter().any(|s| {
                    &s.provider_id == p && &s.model_id == m && ai::evaluate_fit(s, task).qualifies
                })
            });
            // Replace a demo route as soon as a real provider qualifies.
            let on_demo = current.as_ref().is_some_and(|(p, _, _)| p == "demo");
            if still_good && !on_demo {
                continue;
            }
            let ranked = Self::ranked_options(task, &connected);
            if let Some((best, _)) = ranked.first()
                && (!still_good || best.provider_id != "demo")
            {
                self.write_route(task, &best.provider_id, &best.model_id, false)?;
            }
        }
        Ok(())
    }

    /// Lists every task route with fit and alternatives.
    pub fn list_task_routes(&self, secrets: &SecretStore) -> Result<Vec<TaskRoute>, CoreError> {
        let connected = self.connected_models(secrets)?;
        let mut out = Vec::new();
        for task in ProductionTask::ALL {
            let alternatives: Vec<RouteOption> = Self::ranked_options(task, &connected)
                .into_iter()
                .map(|(m, fit)| RouteOption {
                    provider_id: m.provider_id.clone(),
                    model_id: m.model_id.clone(),
                    model_name: m.display_name.clone(),
                    pricing: m.pricing.clone(),
                    fit,
                })
                .collect();
            // Show the effective route: the stored choice while it is still
            // connected, else what a job would actually use right now.
            let stored = self.stored_route(task)?;
            let (provider_id, model_id, updated) = stored.unwrap_or_default();
            let stored_is_live = connected
                .iter()
                .any(|s| s.provider_id == provider_id && s.model_id == model_id);
            let picked = stored_is_live && self.route_is_picked(task)?;
            let spec = connected
                .iter()
                .find(|s| s.provider_id == provider_id && s.model_id == model_id)
                .or_else(|| {
                    alternatives.first().and_then(|a| {
                        connected
                            .iter()
                            .find(|s| s.provider_id == a.provider_id && s.model_id == a.model_id)
                    })
                });
            let (provider_id, model_id) = spec
                .map(|s| (s.provider_id.clone(), s.model_id.clone()))
                .unwrap_or_default();
            out.push(TaskRoute {
                task,
                need: task.need(),
                model_name: spec.map(|s| s.display_name.clone()).unwrap_or_default(),
                fit: spec.map(|s| ai::evaluate_fit(s, task)),
                provider_id: if spec.is_some() {
                    provider_id
                } else {
                    String::new()
                },
                model_id: if spec.is_some() {
                    model_id
                } else {
                    String::new()
                },
                alternatives,
                picked,
                updated_at_ms: updated,
            });
        }
        Ok(out)
    }

    /// Sets a task route; the model must be connected and qualify.
    pub fn update_task_route(
        &self,
        secrets: &SecretStore,
        task: ProductionTask,
        provider_id: &str,
        model_id: &str,
    ) -> Result<TaskRoute, CoreError> {
        let provider_id = ai::canonical_provider_id(provider_id)?;
        let connected = self.connected_models(secrets)?;
        let spec = connected
            .iter()
            .find(|s| s.provider_id == provider_id && s.model_id == model_id.trim())
            .ok_or_else(|| {
                failure_msg(
                    ProviderFailureKind::NotConnected,
                    format!("{model_id} from {provider_id} isn't connected."),
                )
            })?;
        let fit = ai::evaluate_fit(spec, task);
        if !fit.qualifies {
            return Err(CoreError::InvalidInput(format!(
                "{} can't do this task (missing: {}).",
                spec.display_name,
                fit.missing_required
                    .iter()
                    .map(|c| format!("{c:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        self.write_route(task, provider_id, &spec.model_id, true)?;
        self.list_task_routes(secrets)?
            .into_iter()
            .find(|r| r.task == task)
            .ok_or_else(|| CoreError::NotFound("route".into()))
    }

    /// Model currently routed for a task (for planning, e.g. sync strategy).
    pub fn route_for(
        &self,
        secrets: &SecretStore,
        task: ProductionTask,
    ) -> Result<ModelSpec, CoreError> {
        self.resolve_job_route(secrets, task, None, None, &[])
    }

    /// The route for `task`, or exactly `pinned` `(provider, model)`.
    pub fn route_pinned(
        &self,
        secrets: &SecretStore,
        task: ProductionTask,
        pinned: Option<(&str, &str)>,
    ) -> Result<ModelSpec, CoreError> {
        match pinned {
            Some((p, m)) => self.resolve_job_route(secrets, task, Some(p), Some(m), &[]),
            None => self.route_for(secrets, task),
        }
    }

    /// The best connected model for `task` from any provider not in
    /// `exclude` (fallback offers when a provider can't be used).
    pub fn route_excluding(
        &self,
        secrets: &SecretStore,
        task: ProductionTask,
        exclude: &[String],
    ) -> Result<ModelSpec, CoreError> {
        self.resolve_job_route(secrets, task, None, None, exclude)
    }

    /// Resolves the provider + model spec for a job. `exclude` drops
    /// providers from automatic routing (explicit overrides ignore it).
    fn resolve_job_route(
        &self,
        secrets: &SecretStore,
        task: ProductionTask,
        provider_override: Option<&str>,
        model_override: Option<&str>,
        exclude: &[String],
    ) -> Result<ModelSpec, CoreError> {
        let mut connected = self.connected_models(secrets)?;
        let wanted_provider = match provider_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => Some(ai::canonical_provider_id(p)?.to_string()),
            None => None,
        };
        let wanted_model = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Explicit override (retry pins the original provider/model).
        if let Some(p) = &wanted_provider {
            let pool: Vec<ModelSpec> = connected
                .iter()
                .filter(|s| &s.provider_id == p)
                .cloned()
                .collect();
            if pool.is_empty() {
                return Err(failure_msg(
                    ProviderFailureKind::NotConnected,
                    format!("{p} isn't connected."),
                ));
            }
            if let Some(m) = &wanted_model {
                return pool.into_iter().find(|s| &s.model_id == m).ok_or_else(|| {
                    failure_msg(
                        ProviderFailureKind::ModelUnavailable,
                        format!("{m} is no longer available from {p}."),
                    )
                });
            }
            return Self::ranked_options(task, &pool)
                .into_iter()
                .next()
                .map(|(m, _)| m)
                .ok_or_else(|| {
                    failure_msg(
                        ProviderFailureKind::NotConnected,
                        format!("{p} can't do {}.", task.as_str()),
                    )
                });
        }

        connected.retain(|s| !exclude.contains(&s.provider_id));
        if let Some((p, m, _)) = self.stored_route(task)?
            && let Some(spec) = connected
                .iter()
                .find(|s| s.provider_id == p && s.model_id == m)
        {
            return Ok(spec.clone());
        }
        Self::ranked_options(task, &connected)
            .into_iter()
            .next()
            .map(|(m, _)| m)
            .ok_or_else(|| {
                failure_msg(
                    ProviderFailureKind::NotConnected,
                    format!(
                        "No connected service can do {} yet. Connect one in Setup.",
                        need_words(task.need())
                    ),
                )
            })
    }

    /// Setup board / Production Office overview.
    pub fn get_provider_overview(
        &self,
        secrets: &SecretStore,
    ) -> Result<ProviderOverview, CoreError> {
        let mut providers = Vec::new();
        for info in provider_infos() {
            providers.push(self.provider_status(&info.provider_id, secrets)?);
        }
        let connected_models = self.connected_models(secrets)?;
        let connected_ids: Vec<String> = providers
            .iter()
            .filter(|p| p.connected)
            .map(|p| p.info.provider_id.clone())
            .collect();
        let candidates: Vec<String> = providers
            .iter()
            .filter(|p| matches!(p.info.kind, ProviderKind::ApiKey | ProviderKind::Local))
            .map(|p| p.info.provider_id.clone())
            .collect();
        let suggestions = ai::suggest_connections(&ai::full_catalog(), &connected_ids, &candidates);
        Ok(ProviderOverview {
            routes: self.list_task_routes(secrets)?,
            coverage: ai::coverage(&connected_models),
            suggestions,
            onboarding: self.onboarding_status(secrets)?,
            providers,
        })
    }

    // ------------------------------------------------------------------
    // Budget
    // ------------------------------------------------------------------

    /// Returns studio spend, pending estimated spend, budget limit, and job counts.
    pub fn get_budget_summary(&self) -> Result<BudgetSummary, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        query_budget_summary(&conn)
    }

    /// Updates the studio spending cap in US cents.
    pub fn update_budget_limit(&self, limit_cents: u32) -> Result<BudgetSummary, CoreError> {
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "INSERT INTO studio_settings (key, value) VALUES ('budget_limit_cents', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![limit_cents.to_string()],
            )?;
        }
        self.get_budget_summary()
    }

    /// Estimates cost & checks studio budget for `item_count` generations.
    pub fn estimate_job_cost(
        &self,
        secrets: &SecretStore,
        modality: Modality,
        task: Option<ProductionTask>,
        item_count: u32,
        duration_secs: f32,
        provider_override: Option<&str>,
    ) -> Result<CostEstimate, CoreError> {
        let task = task.unwrap_or_else(|| modality.default_task(""));
        let spec = self.resolve_job_route(secrets, task, provider_override, None, &[])?;
        let per_item =
            ai::estimate_cents(&spec, units_for(&spec, modality, "", duration_secs, 1200));
        let budget = self.get_budget_summary()?;
        Ok(evaluate_batch_budget(
            item_count,
            per_item,
            &budget,
            CONFIRM_PAID_THRESHOLD_CENTS,
        ))
    }

    // ------------------------------------------------------------------
    // Jobs
    // ------------------------------------------------------------------

    /// Lists recent generation jobs, optionally filtered to a single project.
    pub fn list_jobs(
        &self,
        project_id: Option<&str>,
        limit: u32,
    ) -> Result<Vec<GenerationJob>, CoreError> {
        let cap = i64::from(limit.clamp(1, 200));
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut jobs = Vec::new();
        let sql = format!(
            "SELECT {JOB_COLUMNS} FROM generation_jobs {} ORDER BY rowid DESC LIMIT ?{}",
            if project_id.is_some() {
                "WHERE project_id = ?1"
            } else {
                ""
            },
            if project_id.is_some() { 2 } else { 1 }
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = match project_id {
            Some(pid) => stmt
                .query_map(params![pid, cap], map_job_row)?
                .collect::<Vec<_>>(),
            None => stmt
                .query_map(params![cap], map_job_row)?
                .collect::<Vec<_>>(),
        };
        for r in rows {
            jobs.push(r??);
        }
        Ok(jobs)
    }

    /// Fetches a single generation job by ID.
    pub fn get_job(&self, job_id: &str) -> Result<GenerationJob, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.query_row(
            &format!("SELECT {JOB_COLUMNS} FROM generation_jobs WHERE id = ?1"),
            params![job_id],
            map_job_row,
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("generation job {job_id}")))?
    }

    /// Marks a queued or running job as cancelled. Remote work may continue
    /// (and be billed) at the provider; its result is discarded.
    pub fn cancel_job(&self, job_id: &str) -> Result<GenerationJob, CoreError> {
        let completed_at_ms = unix_millis().to_string();
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let updated = conn.execute(
                "UPDATE generation_jobs
                 SET status = 'cancelled', completed_at_ms = ?2, error_message = 'Cancelled by user',
                     cost_unknown = CASE WHEN estimated_cost_cents > 0 THEN 1 ELSE cost_unknown END
                 WHERE id = ?1 AND status IN ('queued', 'running')",
                params![job_id, completed_at_ms],
            )?;
            if updated == 0 {
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT id FROM generation_jobs WHERE id = ?1",
                        params![job_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if exists.is_none() {
                    return Err(CoreError::NotFound(format!("generation job {job_id}")));
                }
            }
        }
        self.get_job(job_id)
    }

    /// Durably persists, executes and finalizes a generation job.
    pub async fn run_generation_job(
        &self,
        secrets: &SecretStore,
        req: SubmitJobRequest,
    ) -> Result<GenerationJobResult, CoreError> {
        self.run_job_with(secrets, req, JobExtras::default()).await
    }

    /// [`Self::run_generation_job`] with engine-internal extras.
    ///
    /// Interchangeable work (writing, review, score, sound) falls back to the
    /// next connected service when a provider's account can't be used (out
    /// of credits, key revoked), and notes it on the job. Look-defining work
    /// (stills, takes, designs, voices) never switches here: a render batch
    /// holds and asks instead (see `batches.rs`).
    pub async fn run_job_with(
        &self,
        secrets: &SecretStore,
        req: SubmitJobRequest,
        extras: JobExtras,
    ) -> Result<GenerationJobResult, CoreError> {
        let task = req.resolved_task();
        let pinned = req
            .provider_override
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        if task.look_defining() || pinned || req.target_kind == "onboarding_probe" {
            let result = self
                .run_job_once(secrets, req.clone(), extras.clone(), &[], None)
                .await?;
            let Some(plain) = from_the_still_alone(&result.job, &extras) else {
                return Ok(result);
            };
            let mut req = req;
            req.reference_asset_ids.clear();
            return self.run_job_once(secrets, req, plain, &[], None).await;
        }
        // Skip providers already known to be unusable, when another can do it.
        let mut exclude = self.alerted_providers()?;
        let mut fell_back: Option<(String, ProviderFailureKind)> = None;
        if !exclude.is_empty() {
            let usual = self.resolve_job_route(secrets, task, None, None, &[]).ok();
            if self
                .resolve_job_route(secrets, task, None, None, &exclude)
                .is_err()
            {
                exclude.clear();
            } else if let Some(u) = usual
                && exclude.contains(&u.provider_id)
            {
                let kind = self
                    .provider_alert(&u.provider_id)?
                    .map_or(ProviderFailureKind::Billing, |a| a.kind);
                fell_back = Some((u.provider_id, kind));
            }
        }
        loop {
            let result = self
                .run_job_once(
                    secrets,
                    req.clone(),
                    extras.clone(),
                    &exclude,
                    fell_back.as_ref(),
                )
                .await?;
            let account_failure = (result.job.status == JobStatus::Failed)
                .then_some(result.job.failure_kind)
                .flatten()
                .filter(|k| is_account_failure(*k));
            let Some(kind) = account_failure else {
                return Ok(result);
            };
            exclude.push(result.job.provider_id.clone());
            if self
                .resolve_job_route(secrets, task, None, None, &exclude)
                .is_err()
            {
                return Ok(result);
            }
            fell_back = Some((result.job.provider_id.clone(), kind));
        }
    }

    async fn run_job_once(
        &self,
        secrets: &SecretStore,
        req: SubmitJobRequest,
        extras: JobExtras,
        exclude: &[String],
        fell_back: Option<&(String, ProviderFailureKind)>,
    ) -> Result<GenerationJobResult, CoreError> {
        let prompt = req.prompt.trim().to_string();
        let has_lines = extras
            .speech_lines
            .iter()
            .any(|l| !l.text.trim().is_empty());
        if prompt.is_empty() && !has_lines {
            return Err(CoreError::InvalidInput(
                "generation prompt must not be empty".to_string(),
            ));
        }
        let task = req.resolved_task();
        if Modality::of_task(task) != req.modality {
            return Err(CoreError::InvalidInput(format!(
                "task {} produces {}, not {}",
                task.as_str(),
                Modality::of_task(task).as_str(),
                req.modality.as_str()
            )));
        }
        let spec = self.resolve_job_route(
            secrets,
            task,
            req.provider_override.as_deref(),
            req.model_override.as_deref(),
            exclude,
        )?;
        let note = fell_back
            .map(|(from, kind)| fallback_note(from, *kind, &spec))
            .or_else(|| extras.note.clone());
        let ctx = self.provider_ctx(&spec.provider_id, secrets)?;
        let op = self.build_operation(&req, &extras, &prompt, &spec)?;

        // Film-loop replay cache: an identical request replays its stored
        // result for free instead of calling (and paying) the provider.
        let cache_key = self
            .generation_cache_dir()?
            .map(|_| operation_cache_key(&spec, &op));
        let cached = match &cache_key {
            Some(k) => self.cache_load(k)?,
            None => None,
        };

        // Price: exact quote when offered, else catalog estimate.
        let quoted_cents = match (&spec.pricing, &op) {
            _ if cached.is_some() => Some(0),
            (Pricing::Quote, Operation::Video(v)) => ai::quote(&ctx, &spec, v)
                .await
                .ok()
                .flatten()
                .map(usd_to_cents),
            _ => None,
        };
        let per_item_cents = quoted_cents.unwrap_or_else(|| {
            ai::estimate_cents(
                &spec,
                units_for(
                    &spec,
                    req.modality,
                    &prompt,
                    op.duration(),
                    extras
                        .likely_output_tokens
                        .unwrap_or_else(|| op.max_output_tokens()),
                ),
            )
        });

        let stored_params = StoredJobParams {
            negative_prompt: req.negative_prompt.clone(),
            reference_asset_ids: if extras.references.is_empty() {
                req.reference_asset_ids.clone()
            } else {
                extras
                    .references
                    .iter()
                    .map(|r| r.asset_id.clone())
                    .collect()
            },
            duration_secs: req.duration_secs,
            color_hex: req.color_hex.clone(),
            audio_role: extras.audio_role.clone(),
            system: extras.system.clone(),
            json_schema: extras.json_schema.clone(),
            max_output_tokens: extras.max_output_tokens,
            speech_voices: (!extras.speech_lines.is_empty()).then(|| {
                extras
                    .speech_lines
                    .iter()
                    .map(|l| l.voice_id.clone().filter(|v| !v.trim().is_empty()))
                    .collect()
            }),
            labeled_refs: extras
                .references
                .iter()
                .map(|r| StoredRef {
                    asset_id: r.asset_id.clone(),
                    role: r.role,
                    label: r.label.clone(),
                })
                .collect(),
            cache_key: cache_key.clone(),
        };
        let job_id =
            self.insert_running_job(&req, task, &spec, &prompt, &stored_params, per_item_cents)?;
        if let Some(note) = &note {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "UPDATE generation_jobs SET note = ?2 WHERE id = ?1",
                params![job_id, note],
            )?;
        }

        let exec = match cached {
            Some(hit) => Ok(hit),
            None => self.execute_operation(&ctx, &spec, &op).await,
        };
        match exec {
            Ok(Executed::Text(out)) => self.complete_text_job(&job_id, &spec, out, per_item_cents),
            Ok(Executed::Media(out)) => self.complete_media_job(&job_id, out, per_item_cents),
            Ok(Executed::Remote(remote)) => {
                self.store_remote(&job_id, &remote)?;
                self.poll_remote_job(
                    &ctx,
                    &job_id,
                    remote,
                    per_item_cents,
                    self.foreground_wait(),
                )
                .await
            }
            Err(err) => {
                // A timeout or dropped connection on a paid submit may still
                // have been accepted and billed; a rejection was not.
                let maybe_charged = matches!(
                    ai::failure_kind_of(&err.to_string()),
                    Some(ProviderFailureKind::Network | ProviderFailureKind::Upstream)
                );
                self.fail_job(&job_id, &err, ctx.api_key.as_deref(), maybe_charged)
            }
        }
    }

    /// Opens a job for work that does not go through [`Self::run_job_with`]
    /// because what it sends is not a prompt (a transcript is made from the
    /// film's audio). The budget check, the confirmation rule and the ledger
    /// are the same as for any job. Returns the job id; close it with
    /// [`Self::finish_ledgered_job`].
    pub(crate) fn begin_ledgered_job(
        &self,
        req: &SubmitJobRequest,
        task: ProductionTask,
        spec: &ModelSpec,
        estimated_cents: u32,
    ) -> Result<String, CoreError> {
        self.insert_running_job(
            req,
            task,
            spec,
            &req.prompt,
            &StoredJobParams::default(),
            estimated_cents,
        )
    }

    /// Closes a job opened with [`Self::begin_ledgered_job`]: `Ok` carries
    /// its text, what it cost in cents and whether that cost is a guess.
    pub(crate) fn finish_ledgered_job(
        &self,
        job_id: &str,
        outcome: Result<(&str, u32, bool), &CoreError>,
        secret: Option<&str>,
    ) -> Result<GenerationJob, CoreError> {
        match outcome {
            Ok((text, cents, cost_unknown)) => {
                let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                conn.execute(
                    "UPDATE generation_jobs
                     SET status = 'completed', actual_cost_cents = ?2, output_text = ?3,
                         error_message = NULL, completed_at_ms = ?4, progress = 1.0,
                         cost_unknown = ?5
                     WHERE id = ?1 AND status = 'running'",
                    params![
                        job_id,
                        i64::from(cents),
                        text,
                        unix_millis().to_string(),
                        cost_unknown
                    ],
                )?;
            }
            Err(err) => {
                let maybe_charged = matches!(
                    ai::failure_kind_of(&err.to_string()),
                    Some(ProviderFailureKind::Network | ProviderFailureKind::Upstream)
                );
                self.fail_job(job_id, err, secret, maybe_charged)?;
            }
        }
        self.get_job(job_id)
    }

    fn insert_running_job(
        &self,
        req: &SubmitJobRequest,
        task: ProductionTask,
        spec: &ModelSpec,
        prompt: &str,
        params: &StoredJobParams,
        per_item_cents: u32,
    ) -> Result<String, CoreError> {
        let params_json = serde_json::to_string(params)?;
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        // Budget check and insert in one IMMEDIATE transaction so concurrent
        // paid jobs cannot overspend.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let budget = query_budget_summary(&tx)?;
        let estimate =
            evaluate_batch_budget(1, per_item_cents, &budget, CONFIRM_PAID_THRESHOLD_CENTS);
        if !estimate.within_budget {
            return Err(CoreError::BudgetExceeded(
                estimate
                    .warning
                    .unwrap_or_else(|| "studio budget exceeded".to_string()),
            ));
        }
        if estimate.requires_confirmation && !req.confirm_paid {
            return Err(CoreError::BudgetExceeded(estimate.warning.unwrap_or_else(
                || "explicit confirmation required for paid job".to_string(),
            )));
        }
        let id = next_id(&tx, "job", now_ms)?;
        tx.execute(
            "INSERT INTO generation_jobs (
                id, project_id, target_kind, target_id, modality, provider_id, model_id,
                prompt, params_json, status, estimated_cost_cents, created_at_ms, started_at_ms, task,
                cost_unknown
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'running', ?10, ?11, ?11, ?12, ?13)",
            params![
                id,
                req.project_id,
                req.target_kind,
                req.target_id,
                req.modality.as_str(),
                spec.provider_id,
                spec.model_id,
                prompt,
                params_json,
                i64::from(per_item_cents),
                now_str,
                task.as_str(),
                i64::from(matches!(spec.pricing, Pricing::Unknown)),
            ],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Loads image bytes for references from CAS, in a size a request can
    /// carry (see [`crate::media::fit_image_for_request`]).
    fn load_image(
        &self,
        asset_id: &str,
        role: RefRole,
        label: &str,
    ) -> Result<Option<ImageInput>, CoreError> {
        let found: Option<(String, String, String)> = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT blob_sha256, mime_type, kind FROM media_assets WHERE id = ?1",
                params![asset_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        let Some((sha, mime, kind)) = found else {
            return Ok(None);
        };
        if kind != "image" {
            return Ok(None);
        }
        let bytes = fs::read(self.cas.blob_path(&sha)?)?;
        let (bytes, mime) = match crate::media::fit_image_for_request(&bytes) {
            Ok(Some(small)) => (small, "image/jpeg".to_string()),
            // It fits, or it could not be shrunk: it goes as it is.
            Ok(None) | Err(_) => (bytes, mime),
        };
        Ok(Some(ImageInput {
            mime_type: mime,
            bytes: Arc::new(bytes),
            role,
            label: label.to_string(),
        }))
    }

    /// A take's opening frame, in the shot's shape: image-to-video models
    /// follow the frame's. Cropping writes a PNG, which can be over the size
    /// a request carries even when what it was cut from was not, so the
    /// crop is fitted again.
    fn opening_frame(&self, asset_id: &str, aspect: &str) -> Result<Option<ImageInput>, CoreError> {
        let Some(mut img) = self.load_image(asset_id, RefRole::Object, "opening frame")? else {
            return Ok(None);
        };
        if let Ok(Some(png)) = media::crop_image_to_aspect(&img.bytes, aspect) {
            match media::fit_image_for_request(&png) {
                Ok(Some(jpeg)) => {
                    img.bytes = Arc::new(jpeg);
                    img.mime_type = "image/jpeg".to_string();
                }
                _ => {
                    img.bytes = Arc::new(png);
                    img.mime_type = "image/png".to_string();
                }
            }
        }
        Ok(Some(img))
    }

    fn build_operation(
        &self,
        req: &SubmitJobRequest,
        extras: &JobExtras,
        prompt: &str,
        spec: &ModelSpec,
    ) -> Result<Operation, CoreError> {
        let refs_meta: Vec<LabeledRef> = if extras.references.is_empty() {
            req.reference_asset_ids
                .iter()
                .map(|id| LabeledRef {
                    asset_id: id.clone(),
                    role: RefRole::Object,
                    label: String::new(),
                })
                .collect()
        } else {
            extras.references.clone()
        };
        let max_refs = match spec.constraints.max_reference_images {
            0 => 6,
            n => n as usize,
        };
        // Only images can be sent, and the start frame goes in its own slot.
        // When what is left does not fit, the cut is by what each image is
        // for, never by where the list happens to end.
        let mut usable: Vec<(LabeledRef, ImageInput)> = Vec::new();
        for r in refs_meta
            .iter()
            .filter(|r| Some(&r.asset_id) != extras.start_frame_asset_id.as_ref())
        {
            if let Some(img) = self.load_image(&r.asset_id, r.role, &r.label)? {
                usable.push((r.clone(), img));
            }
        }
        let labels: Vec<LabeledRef> = usable.iter().map(|(r, _)| r.clone()).collect();
        let kept = crate::refpack::fit_to_slots(&labels, max_refs);
        let mut kept = kept.iter().peekable();
        let mut references = Vec::with_capacity(max_refs.min(usable.len()));
        for (r, img) in usable {
            if kept.peek().is_some_and(|k| **k == r) {
                kept.next();
                references.push(img);
            }
        }
        let aspect = spec.fit_aspect(extras.aspect_ratio.as_deref().unwrap_or("16:9"));
        Ok(match req.modality {
            Modality::Text => Operation::Text(TextRequest {
                system: extras.system.clone(),
                prompt: prompt.to_string(),
                images: references,
                json_schema: extras.json_schema.clone(),
                max_output_tokens: extras.max_output_tokens.unwrap_or(
                    if extras.json_schema.is_some() {
                        4000
                    } else {
                        8000
                    },
                ),
            }),
            Modality::Image => Operation::Image(ImageRequest {
                prompt: prompt.to_string(),
                negative_prompt: req.negative_prompt.clone(),
                references,
                aspect_ratio: aspect,
                long_edge_px: 1920,
            }),
            Modality::Video => {
                let start_frame = match &extras.start_frame_asset_id {
                    Some(id) if spec.has(Capability::VideoImage) => {
                        self.opening_frame(id, &aspect)?
                    }
                    _ => None,
                };
                let references = if spec.has(Capability::VideoReference) {
                    references
                } else {
                    Vec::new()
                };
                Operation::Video(VideoRequest {
                    prompt: prompt.to_string(),
                    negative_prompt: req.negative_prompt.clone(),
                    start_frame,
                    end_frame: None,
                    references,
                    duration_s: spec.fit_duration(req.duration_secs.unwrap_or(4.0)),
                    aspect_ratio: aspect,
                    resolution: String::new(),
                    audio: extras.audio.clone(),
                })
            }
            Modality::Speech => Operation::Speech(SpeechRequest {
                lines: if extras.speech_lines.is_empty() {
                    vec![SpeechLine {
                        speaker: String::new(),
                        text: prompt.to_string(),
                        voice_id: None,
                        style: String::new(),
                    }]
                } else {
                    extras.speech_lines.clone()
                },
            }),
            Modality::Music => Operation::Music(MusicRequest {
                prompt: prompt.to_string(),
                duration_s: req.duration_secs.unwrap_or(30.0),
                instrumental: true,
                lyrics: None,
            }),
            Modality::Sfx => Operation::Sfx(SfxRequest {
                prompt: prompt.to_string(),
                duration_s: req.duration_secs.unwrap_or(5.0),
            }),
        })
    }

    async fn execute_operation(
        &self,
        ctx: &ProviderCtx,
        spec: &ModelSpec,
        op: &Operation,
    ) -> Result<Executed, CoreError> {
        let sub = match op {
            Operation::Text(r) => return ai::text(ctx, spec, r).await.map(Executed::Text),
            Operation::Image(r) => return ai::image(ctx, spec, r).await.map(Executed::Media),
            Operation::Video(r) => ai::video(ctx, spec, r).await?,
            Operation::Speech(r) => ai::speech(ctx, spec, r).await?,
            Operation::Music(r) => ai::music(ctx, spec, r).await?,
            Operation::Sfx(r) => ai::sfx(ctx, spec, r).await?,
        };
        Ok(match sub {
            Submission::Done(m) => Executed::Media(m),
            Submission::Pending(r) => Executed::Remote(r),
        })
    }

    /// The labeled references a job was submitted with, in order.
    fn job_references(&self, job_id: &str) -> Result<Vec<String>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let raw: String = conn.query_row(
            "SELECT params_json FROM generation_jobs WHERE id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        let p: StoredJobParams = serde_json::from_str(&raw).unwrap_or_default();
        Ok(p.labeled_refs.into_iter().map(|r| r.asset_id).collect())
    }

    fn store_remote(&self, job_id: &str, remote: &RemoteJob) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "UPDATE generation_jobs SET remote_json = ?2 WHERE id = ?1",
            params![job_id, serde_json::to_string(remote)?],
        )?;
        Ok(())
    }

    /// Polls remote work until done, failed, cancelled, or `max_wait`
    /// elapses (then the job stays running for the background sweep). Only
    /// one poller per job runs at a time in this process.
    async fn poll_remote_job(
        &self,
        ctx: &ProviderCtx,
        job_id: &str,
        remote: RemoteJob,
        per_item_cents: u32,
        max_wait: Duration,
    ) -> Result<GenerationJobResult, CoreError> {
        let Some(_owner) = PollGuard::claim(self, job_id)? else {
            // Another poller (foreground or sweep) already owns this job.
            return Ok(GenerationJobResult {
                job: self.get_job(job_id)?,
                output_asset: None,
            });
        };
        let started = Instant::now();
        let mut errors_since: Option<Instant> = None;
        let mut transient_errors = 0u32;
        loop {
            if self.get_job(job_id)?.status != JobStatus::Running {
                return Ok(GenerationJobResult {
                    job: self.get_job(job_id)?,
                    output_asset: None,
                });
            }
            match ai::poll(ctx, &remote).await {
                Ok(PollResult::Done(out)) => {
                    return self.complete_media_job(job_id, out, per_item_cents);
                }
                Ok(PollResult::Failed { failure }) => {
                    // The provider itself reports the work failed.
                    return self.fail_job(job_id, &failure.into(), ctx.api_key.as_deref(), false);
                }
                Ok(PollResult::Pending {
                    progress,
                    retry_after,
                }) => {
                    transient_errors = 0;
                    errors_since = None;
                    if let Some(p) = progress {
                        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                        conn.execute(
                            "UPDATE generation_jobs SET progress = ?2 WHERE id = ?1",
                            params![job_id, f64::from(p.clamp(0.0, 1.0))],
                        )?;
                    }
                    if started.elapsed() >= max_wait {
                        return Ok(GenerationJobResult {
                            job: self.get_job(job_id)?,
                            output_asset: None,
                        });
                    }
                    let wait =
                        retry_after.clamp(Duration::from_millis(50), Duration::from_secs(30));
                    tokio::time::sleep(wait).await;
                }
                Err(err) => {
                    // The provider accepted this (paid) work, so stay patient
                    // through outages, rate limits and even a temporarily
                    // broken key; give up only on a definitive rejection or
                    // after a long run of errors, and then count the charge
                    // as unknown rather than free.
                    let kind = ai::failure_kind_of(&err.to_string());
                    let definitive = matches!(
                        kind,
                        Some(
                            ProviderFailureKind::BadRequest
                                | ProviderFailureKind::ModelUnavailable
                                | ProviderFailureKind::Safety
                        )
                    );
                    let since = *errors_since.get_or_insert_with(Instant::now);
                    transient_errors += 1;
                    if definitive || since.elapsed() >= POLL_ERROR_PATIENCE {
                        return self.fail_job(job_id, &err, ctx.api_key.as_deref(), true);
                    }
                    if started.elapsed() >= max_wait {
                        return Ok(GenerationJobResult {
                            job: self.get_job(job_id)?,
                            output_asset: None,
                        });
                    }
                    let backoff = Duration::from_secs(u64::from(transient_errors.min(12)) * 5);
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }

    /// Job ids of remote work to resume after a restart.
    pub fn list_resumable_jobs(&self) -> Result<Vec<String>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id FROM generation_jobs WHERE status = 'running' AND remote_json IS NOT NULL",
        )?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    /// Resumes polling a remote job (after restart) until it finishes.
    pub async fn resume_remote_job(
        &self,
        secrets: &SecretStore,
        job_id: &str,
    ) -> Result<GenerationJobResult, CoreError> {
        let (remote_json, est): (Option<String>, i64) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT remote_json, estimated_cost_cents FROM generation_jobs WHERE id = ?1",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        };
        let remote: RemoteJob = serde_json::from_str(
            remote_json
                .as_deref()
                .ok_or_else(|| CoreError::InvalidInput("job has no remote work".into()))?,
        )?;
        let ctx = self.provider_ctx(&remote.provider_id, secrets)?;
        self.poll_remote_job(
            &ctx,
            job_id,
            remote,
            est.max(0) as u32,
            Duration::from_secs(6 * 3600),
        )
        .await
    }

    fn complete_text_job(
        &self,
        job_id: &str,
        spec: &ModelSpec,
        out: ai::TextOutput,
        estimated_cents: u32,
    ) -> Result<GenerationJobResult, CoreError> {
        self.cache_store_for_job(
            job_id,
            &CachedOutput::Text {
                text: out.text.clone(),
                model: out.model.clone(),
            },
            None,
        )?;
        let cents = match out.cost_usd {
            Some(usd) => usd_to_cents(usd),
            None if out.usage.input_tokens + out.usage.output_tokens > 0 => ai::estimate_cents(
                spec,
                EstimateUnits {
                    input_tokens: out.usage.input_tokens,
                    output_tokens: out.usage.output_tokens,
                    ..EstimateUnits::default()
                },
            ),
            None => estimated_cents,
        };
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "UPDATE generation_jobs
                 SET status = 'completed', model_id = model_id, actual_cost_cents = ?2,
                     output_text = ?3, error_message = NULL, completed_at_ms = ?4, progress = 1.0
                 WHERE id = ?1 AND status = 'running'",
                params![
                    job_id,
                    i64::from(cents),
                    out.text,
                    unix_millis().to_string()
                ],
            )?;
        }
        let job = self.get_job(job_id)?;
        if job.status == JobStatus::Completed {
            self.finalize_or_note(&job, None)?;
        }
        Ok(GenerationJobResult {
            job: self.get_job(job_id)?,
            output_asset: None,
        })
    }

    fn complete_media_job(
        &self,
        job_id: &str,
        out: MediaOutput,
        estimated_cents: u32,
    ) -> Result<GenerationJobResult, CoreError> {
        let job = self.get_job(job_id)?;
        if job.status != JobStatus::Running {
            // Cancelled while in flight: discard the output.
            return Ok(GenerationJobResult {
                job,
                output_asset: None,
            });
        }
        self.cache_store_for_job(
            job_id,
            &CachedOutput::Media {
                mime_type: out.mime_type.clone(),
                ext: out.ext.clone(),
                model: out.model.clone(),
            },
            Some(&out.bytes),
        )?;
        let staging = next_staging_path(&self.data_dir, "genout", &out.ext);
        if let Some(parent) = staging.parent() {
            fs::create_dir_all(parent)?;
        }
        let provenance = serde_json::json!({
            "job_id": job_id,
            "provider_id": job.provider_id,
            "model_id": out.model,
            "task": job.task.map(ProductionTask::as_str),
            "modality": job.modality.as_str(),
            "prompt": job.prompt,
        })
        .to_string();
        let filename = format!(
            "{}-{}.{}",
            job.modality.as_str(),
            &job_id[job_id.len().saturating_sub(8)..],
            out.ext
        );
        let written = fs::write(&staging, &out.bytes).map_err(CoreError::Io);
        // The provider was reached (and may have billed), but what came back
        // must actually be the kind of media the job asked for before it is
        // kept or counted as a success (e.g. not junk or audio labeled PNG).
        if written.is_ok()
            && let Err(why) = check_generated_media(job.modality, &staging, &filename)
        {
            let _ = fs::remove_file(&staging);
            return self.fail_job(
                job_id,
                &failure_msg(ProviderFailureKind::Upstream, why),
                None,
                true,
            );
        }
        let imported = written.and_then(|()| {
            self.import_media_file_as(
                &staging,
                &filename,
                job.project_id.as_deref(),
                "generated",
                &provenance,
            )
        });
        let _ = fs::remove_file(&staging);
        let asset = match imported {
            Ok(a) => a,
            Err(err) => {
                // Generation succeeded and was likely billed; the local copy failed.
                let msg = format!("Generated, but saving the result failed: {err}");
                let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                conn.execute(
                    "UPDATE generation_jobs SET status = 'failed', error_message = ?2,
                         actual_cost_cents = ?3, completed_at_ms = ?4
                     WHERE id = ?1 AND status = 'running'",
                    params![
                        job_id,
                        msg,
                        i64::from(estimated_cents),
                        unix_millis().to_string()
                    ],
                )?;
                drop(conn);
                let job = self.get_job(job_id)?;
                if job.target_kind == "onboarding_probe" {
                    self.record_probe(&job, false, &msg, None, None)?;
                }
                return Ok(GenerationJobResult {
                    job,
                    output_asset: None,
                });
            }
        };
        let cents = out.cost_usd.map_or(estimated_cents, usd_to_cents);
        let updated = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "UPDATE generation_jobs
                 SET status = 'completed', model_id = ?2, actual_cost_cents = ?3,
                     output_asset_id = ?4, error_message = NULL, completed_at_ms = ?5, progress = 1.0,
                     cost_unknown = CASE WHEN ?6 THEN 0 ELSE cost_unknown END
                 WHERE id = ?1 AND status = 'running'",
                params![
                    job_id,
                    job.model_id,
                    i64::from(cents),
                    asset.id,
                    unix_millis().to_string(),
                    out.cost_usd.is_some()
                ],
            )?
        };
        let job = self.get_job(job_id)?;
        if updated > 0 {
            self.finalize_or_note(&job, Some(&asset))?;
        }
        Ok(GenerationJobResult {
            job: self.get_job(job_id)?,
            output_asset: (updated > 0).then_some(asset),
        })
    }

    /// Fails a running job. `maybe_charged` is set when the provider may have
    /// accepted (and billed) the work even though we have no result: the
    /// estimate then stays counted against the budget as an unknown charge.
    fn fail_job(
        &self,
        job_id: &str,
        err: &CoreError,
        secret: Option<&str>,
        maybe_charged: bool,
    ) -> Result<GenerationJobResult, CoreError> {
        let safe = sanitize_error_message(&err.to_string(), secret);
        let updated = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "UPDATE generation_jobs
                 SET status = 'failed', actual_cost_cents = 0, error_message = ?2, completed_at_ms = ?3,
                     cost_unknown = CASE WHEN ?4 AND estimated_cost_cents > 0 THEN 1 ELSE cost_unknown END
                 WHERE id = ?1 AND status = 'running'",
                params![job_id, safe, unix_millis().to_string(), maybe_charged],
            )?
        };
        let job = self.get_job(job_id)?;
        if updated > 0
            && let Some(kind) = job.failure_kind
            && is_account_failure(kind)
        {
            self.record_provider_alert(&job.provider_id, kind, &safe)?;
        }
        // Only the poller that actually failed the job records the probe, so a
        // late loser of a race can't overwrite a successful screen test.
        if updated > 0 && job.target_kind == "onboarding_probe" {
            self.record_probe(&job, false, &safe, None, None)?;
        }
        Ok(GenerationJobResult {
            job,
            output_asset: None,
        })
    }

    /// Runs [`Self::finalize_job`]; if applying the result fails (e.g. the
    /// shot was deleted meanwhile), the job stays completed with its output
    /// asset and a note explaining what couldn't be applied.
    fn finalize_or_note(
        &self,
        job: &GenerationJob,
        asset: Option<&MediaAsset>,
    ) -> Result<(), CoreError> {
        // Real paid work succeeded, so the account works again. Free replays
        // (cache hits) prove nothing about the account.
        if job.actual_cost_cents.is_some_and(|c| c > 0) {
            self.clear_provider_alert(&job.provider_id, None)?;
        }
        if let Err(err) = self.finalize_job(job, asset) {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "UPDATE generation_jobs SET error_message = ?2 WHERE id = ?1",
                params![
                    job.id,
                    format!(
                        "Generated, but applying it to {} failed: {err}",
                        job.target_kind
                    )
                ],
            )?;
        }
        Ok(())
    }

    /// Applies a completed job's effect on its target. Runs identically for
    /// foreground jobs and jobs resumed after a restart.
    fn finalize_job(
        &self,
        job: &GenerationJob,
        asset: Option<&MediaAsset>,
    ) -> Result<(), CoreError> {
        let target = job.target_id.as_deref();
        match (job.target_kind.as_str(), target, asset) {
            ("storyboard_still", Some(shot_id), Some(a)) => {
                self.set_shot_still(shot_id, &a.id)?;
            }
            ("shot_take_video", Some(shot_id), Some(a)) => {
                let has_audio = self
                    .cas
                    .blob_path(&a.blob_sha256)
                    .ok()
                    .and_then(|p| media::probe_media(&p, &a.filename).ok())
                    .is_some_and(|p| p.has_audio);
                let role = self.intended_audio_role(job)?;
                self.create_take_with_audio(
                    shot_id,
                    "video",
                    &a.id,
                    Some(&job.id),
                    &format!("Generated via {} ({})", job.model_id, job.provider_id),
                    true,
                    has_audio,
                    if has_audio { &role } else { "none" },
                )?;
            }
            ("shot_take_speech", Some(shot_id), Some(a)) => {
                self.create_take(
                    shot_id,
                    "speech",
                    &a.id,
                    Some(&job.id),
                    &format!("Generated via {} ({})", job.model_id, job.provider_id),
                    true,
                )?;
            }
            ("assembly_music", Some(video_id), Some(a)) => {
                self.attach_assembly_track(video_id, "music", &a.id)?;
            }
            ("assembly_sfx", Some(video_id), Some(a)) => {
                self.attach_assembly_track(video_id, "sfx", &a.id)?;
            }
            ("casting_candidate", Some(candidate_id), Some(a)) => {
                self.land_candidate(candidate_id, &job.id, &a.id)?;
            }
            ("voice_audition", Some(audition_id), Some(a)) => {
                self.land_audition(audition_id, &job.id, &a.id)?;
            }
            (kind, Some(element_id), Some(a)) if kind.starts_with("identity_view.") => {
                if let Some(view) = kind
                    .strip_prefix("identity_view.")
                    .and_then(crate::refpack::ViewRole::parse)
                {
                    // The face it was made from is the job's one reference.
                    let made_from = self.job_references(&job.id)?.into_iter().next();
                    self.land_identity_view(element_id, view, &a.id, made_from.as_deref())?;
                }
            }
            ("onboarding_probe", _, _) => {
                self.record_probe(
                    job,
                    true,
                    "Generated successfully.",
                    job.output_text.as_deref(),
                    asset.map(|a| a.id.as_str()),
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Audio role a video job was generated for (stored in its params).
    fn intended_audio_role(&self, job: &GenerationJob) -> Result<String, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let raw: String = conn.query_row(
            "SELECT params_json FROM generation_jobs WHERE id = ?1",
            params![job.id],
            |r| r.get(0),
        )?;
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        Ok(v.get("audio_role")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("ambient")
            .to_string())
    }

    /// Re-submits a failed or cancelled job as a fresh durable job record.
    /// Shot, still and assembly-track jobs re-run through their owning
    /// generator so the opening frame, audio intent and cast voice are rebuilt
    /// from the shot's current state; other jobs keep their stored prompt,
    /// system prompt, schema and labeled references.
    pub async fn retry_job(
        &self,
        secrets: &SecretStore,
        job_id: &str,
        confirm_paid: bool,
    ) -> Result<GenerationJobResult, CoreError> {
        let job = self.get_job(job_id)?;
        if !matches!(job.status, JobStatus::Failed | JobStatus::Cancelled) {
            return Err(CoreError::InvalidInput(format!(
                "only failed or cancelled jobs can be retried (this one is {})",
                job.status.as_str()
            )));
        }
        let target = job.target_id.clone().unwrap_or_default();
        match job.target_kind.as_str() {
            "shot_take_video" | "shot_take_speech" if !target.is_empty() => {
                let modality = if job.target_kind == "shot_take_video" {
                    "video"
                } else {
                    "speech"
                };
                return Ok(self
                    .generate_shot_take(secrets, &target, modality, confirm_paid)
                    .await?
                    .job_result);
            }
            "storyboard_still" if !target.is_empty() => {
                return self
                    .generate_shot_still(secrets, &target, confirm_paid)
                    .await;
            }
            "assembly_music" | "assembly_sfx" if !target.is_empty() => {
                let modality = job.target_kind.trim_start_matches("assembly_").to_string();
                return Ok(self
                    .generate_video_audio_track(
                        secrets,
                        &target,
                        &modality,
                        &job.prompt,
                        confirm_paid,
                    )
                    .await?
                    .1);
            }
            // One step of something larger: its answer is only used by
            // the step that asked, so it is run again from there.
            "scene_plan" | "character_brief" | "voice_pick" | "review_transcript" => {
                let whence = match job.target_kind.as_str() {
                    "scene_plan" => "Analyze the script again in the Writer's Room.",
                    "review_transcript" => "Run the review again.",
                    "character_brief" => "Draft the brief again in Character Studio.",
                    _ => "Let the studio cast again in Character Studio.",
                };
                return Err(CoreError::InvalidInput(format!(
                    "This job was one step of a larger one and cannot be retried on its \
                     own. {whence}"
                )));
            }
            _ => {}
        }
        if let Some(job) = self.retry_casting_job(secrets, &job, confirm_paid).await? {
            let output_asset = match job.output_asset_id.as_deref() {
                Some(id) => self.media_asset(id)?,
                None => None,
            };
            return Ok(GenerationJobResult { job, output_asset });
        }
        let params_json: String = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT params_json FROM generation_jobs WHERE id = ?1",
                params![job_id],
                |r| r.get(0),
            )?
        };
        let p: StoredJobParams = serde_json::from_str(&params_json).unwrap_or_default();
        let extras = JobExtras {
            references: p
                .labeled_refs
                .iter()
                .map(|r| LabeledRef {
                    asset_id: r.asset_id.clone(),
                    role: r.role,
                    label: r.label.clone(),
                })
                .collect(),
            system: p.system.clone(),
            json_schema: p.json_schema.clone(),
            max_output_tokens: p.max_output_tokens,
            audio_role: p.audio_role.clone(),
            ..JobExtras::default()
        };
        self.run_job_with(
            secrets,
            SubmitJobRequest {
                project_id: job.project_id,
                task: job.task,
                target_kind: job.target_kind,
                target_id: job.target_id,
                modality: job.modality,
                prompt: job.prompt,
                negative_prompt: p.negative_prompt,
                reference_asset_ids: p.reference_asset_ids,
                provider_override: Some(job.provider_id),
                model_override: Some(job.model_id),
                duration_secs: p.duration_secs,
                color_hex: p.color_hex,
                confirm_paid,
            },
            extras,
        )
        .await
    }

    // ------------------------------------------------------------------
    // Onboarding gate
    // ------------------------------------------------------------------

    fn record_probe(
        &self,
        job: &GenerationJob,
        ok: bool,
        message: &str,
        text: Option<&str>,
        asset_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let Some(task) = job.task else {
            return Ok(());
        };
        let msg = match (ok, text, asset_id) {
            (true, Some(t), _) => format!("text:{t}"),
            (true, None, Some(a)) => format!("asset:{a}"),
            _ => message.to_string(),
        };
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO onboarding_probes (task, provider_id, model_id, job_id, ok, message, at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(task) DO UPDATE SET provider_id = excluded.provider_id,
                 model_id = excluded.model_id, job_id = excluded.job_id, ok = excluded.ok,
                 message = excluded.message, at_ms = excluded.at_ms",
            params![
                task.as_str(),
                job.provider_id,
                job.model_id,
                job.id,
                i64::from(ok),
                msg,
                unix_millis().to_string()
            ],
        )?;
        Ok(())
    }

    /// Current first-run gate state. A probe only counts while its provider
    /// is still connected and (outside test mode) is not the offline demo.
    pub fn onboarding_status(&self, secrets: &SecretStore) -> Result<OnboardingStatus, CoreError> {
        let routes = self.list_task_routes(secrets)?;
        let mut gate = Vec::new();
        for task in ProductionTask::ONBOARDING_GATE {
            let route = routes.iter().find(|r| r.task == task);
            let routed = route.is_some_and(|r| !r.provider_id.is_empty());
            let probe: Option<(String, String, i64, String)> = {
                let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                conn.query_row(
                    "SELECT provider_id, model_id, ok, message FROM onboarding_probes WHERE task = ?1",
                    params![task.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
            };
            let (proven, provider_id, model_id, message, sample_text, sample_asset_id) = match probe
            {
                Some((p, m, ok, msg)) => {
                    let real = p != "demo" || self.demo_enabled();
                    let still_connected = self.is_connected(&p, secrets)?;
                    let proven = ok != 0 && real && still_connected;
                    let (text, asset) = if ok != 0 {
                        (
                            msg.strip_prefix("text:").map(str::to_string),
                            msg.strip_prefix("asset:").map(str::to_string),
                        )
                    } else {
                        (None, None)
                    };
                    let message = if proven {
                        "Proven working.".to_string()
                    } else if ok == 0 {
                        msg
                    } else if !still_connected {
                        format!("{p} was disconnected. Run the test again.")
                    } else {
                        "The offline demo doesn't count. Connect a real service.".to_string()
                    };
                    (proven, Some(p), Some(m), message, text, asset)
                }
                None => (
                    false,
                    route.filter(|_| routed).map(|r| r.provider_id.clone()),
                    route.filter(|_| routed).map(|r| r.model_id.clone()),
                    if routed {
                        "Ready to test.".to_string()
                    } else {
                        format!("Connect a service that can do {}.", need_words(task.need()))
                    },
                    None,
                    None,
                ),
            };
            gate.push(GateItem {
                task,
                need: task.need(),
                routed,
                proven,
                provider_id,
                model_id,
                message,
                sample_text,
                sample_asset_id,
            });
        }
        let can_finish = gate.iter().all(|g| g.proven);
        let complete = self.get_settings()?.onboarding_completed;
        Ok(OnboardingStatus {
            complete,
            can_finish,
            gate,
        })
    }

    /// Runs the real test generation for a gate task ("screen test").
    pub async fn run_onboarding_probe(
        &self,
        secrets: &SecretStore,
        task: ProductionTask,
        confirm_paid: bool,
    ) -> Result<OnboardingStatus, CoreError> {
        if !ProductionTask::ONBOARDING_GATE.contains(&task) {
            return Err(CoreError::InvalidInput(format!(
                "{} is not part of first-run setup",
                task.as_str()
            )));
        }
        // Later screen tests build on a proven writing test (and must not
        // spend money before it): refuse before any job is created.
        if task != ProductionTask::Screenplay
            && !self
                .onboarding_status(secrets)?
                .gate
                .iter()
                .any(|g| g.task == ProductionTask::Screenplay && g.proven)
        {
            return Err(CoreError::InvalidInput(
                "Run the writing test first.".to_string(),
            ));
        }
        let prompt = match task {
            ProductionTask::Screenplay => {
                "Write one vivid logline (one sentence, under 30 words) for an original short film. Reply with the logline only.".to_string()
            }
            _ => {
                let logline = self
                    .onboarding_status(secrets)?
                    .gate
                    .iter()
                    .find(|g| g.task == ProductionTask::Screenplay)
                    .and_then(|g| g.sample_text.clone())
                    .unwrap_or_else(|| {
                        "A lighthouse keeper discovers the beam is signalling to someone at sea."
                            .to_string()
                    });
                format!(
                    "Cinematic establishing shot for this film: {}. Widescreen film still, natural light, no text.",
                    logline.trim().trim_end_matches('.')
                )
            }
        };
        let mut req = SubmitJobRequest::new(task, prompt);
        req.target_kind = "onboarding_probe".to_string();
        req.confirm_paid = confirm_paid;
        // Errors before the job exists (not connected, budget) surface directly.
        let result = self.run_generation_job(secrets, req).await?;
        if result.job.status == JobStatus::Failed {
            // fail_job already recorded the failed probe.
        }
        self.onboarding_status(secrets)
    }

    /// Finishes first-run setup; refused until every gate item is proven.
    pub fn complete_onboarding(
        &self,
        secrets: &SecretStore,
    ) -> Result<OnboardingStatus, CoreError> {
        let status = self.onboarding_status(secrets)?;
        if !status.can_finish {
            let missing: Vec<&str> = status
                .gate
                .iter()
                .filter(|g| !g.proven)
                .map(|g| need_words(g.need))
                .collect();
            return Err(CoreError::InvalidInput(format!(
                "Setup isn't finished: {} must be proven working first.",
                missing.join(" and ")
            )));
        }
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "INSERT INTO studio_settings (key, value) VALUES ('onboarding_completed', 'true')
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [],
            )?;
        }
        self.onboarding_status(secrets)
    }
}

/// Checks that a provider's media output decodes as what `modality` asked
/// for. Returns a plain, user-facing reason when it doesn't.
fn check_generated_media(
    modality: Modality,
    path: &std::path::Path,
    filename: &str,
) -> Result<(), String> {
    let (expected, what) = match modality {
        Modality::Image => (media::MediaKind::Image, "an image"),
        Modality::Video => (media::MediaKind::Video, "a video"),
        Modality::Speech | Modality::Music | Modality::Sfx => (media::MediaKind::Audio, "audio"),
        Modality::Text => return Err("The service returned media for a text job.".to_string()),
    };
    let wrong = || format!("The service returned something that isn't {what}.");
    let probe = media::probe_media(path, filename).map_err(|_| wrong())?;
    let has_picture = probe.width.is_some_and(|w| w > 0) && probe.height.is_some_and(|h| h > 0);
    if probe.kind != expected || (expected != media::MediaKind::Audio && !has_picture) {
        return Err(wrong());
    }
    Ok(())
}

/// Plain words for a need, used in messages.
pub const fn need_words(need: StudioNeed) -> &'static str {
    match need {
        StudioNeed::Writing => "writing",
        StudioNeed::Images => "images",
        StudioNeed::Video => "video",
        StudioNeed::Voices => "voices",
        StudioNeed::Music => "music",
        StudioNeed::Sound => "sound effects",
        StudioNeed::Judging => "judging",
    }
}

/// Typed operation built from a job request.
enum Operation {
    Text(TextRequest),
    Image(ImageRequest),
    Video(VideoRequest),
    Speech(SpeechRequest),
    Music(MusicRequest),
    Sfx(SfxRequest),
}

impl Operation {
    fn duration(&self) -> f32 {
        match self {
            Self::Video(v) => v.duration_s,
            Self::Music(m) => m.duration_s,
            Self::Sfx(s) => s.duration_s,
            _ => 0.0,
        }
    }

    fn max_output_tokens(&self) -> u32 {
        match self {
            Self::Text(t) => t.max_output_tokens,
            _ => 0,
        }
    }
}

/// What the replay cache stores per request (media bytes live beside it).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CachedOutput {
    Text {
        text: String,
        model: String,
    },
    Media {
        mime_type: String,
        ext: String,
        model: String,
    },
}

/// Stable hash of everything that determines a generation's output: the
/// model and the full typed request, including reference image bytes.
fn operation_cache_key(spec: &ModelSpec, op: &Operation) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut put = |s: &str| {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    };
    put("v1");
    put(&spec.provider_id);
    put(&spec.model_id);
    let images = |imgs: &[ImageInput]| -> String {
        imgs.iter()
            .map(|i| {
                let d = Sha256::digest(i.bytes.as_slice());
                format!(
                    "{}:{:?}:{}:{}",
                    hex::encode(d),
                    i.role,
                    i.label,
                    i.mime_type
                )
            })
            .collect::<Vec<_>>()
            .join("|")
    };
    let text = match op {
        Operation::Text(r) => format!(
            "text|{:?}|{}|{}|{:?}|{}",
            r.system,
            r.prompt,
            images(&r.images),
            r.json_schema.as_ref().map(|v| v.to_string()),
            r.max_output_tokens
        ),
        Operation::Image(r) => format!(
            "image|{}|{:?}|{}|{}|{}",
            r.prompt,
            r.negative_prompt,
            images(&r.references),
            r.aspect_ratio,
            r.long_edge_px
        ),
        Operation::Video(r) => format!(
            "video|{}|{:?}|{}|{}|{}|{}|{}|{}|{:?}",
            r.prompt,
            r.negative_prompt,
            images(r.start_frame.as_slice()),
            images(r.end_frame.as_slice()),
            images(&r.references),
            r.duration_s,
            r.aspect_ratio,
            r.resolution,
            r.audio
        ),
        Operation::Speech(r) => format!("speech|{:?}", r.lines),
        Operation::Music(r) => format!(
            "music|{}|{}|{}|{:?}",
            r.prompt, r.duration_s, r.instrumental, r.lyrics
        ),
        Operation::Sfx(r) => format!("sfx|{}|{}", r.prompt, r.duration_s),
    };
    put(&text);
    hex::encode(h.finalize())
}

enum Executed {
    Text(ai::TextOutput),
    Media(MediaOutput),
    Remote(RemoteJob),
}

fn usd_to_cents(usd: f64) -> u32 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    ((usd * 100.0) - 1e-6).ceil().max(1.0) as u32
}

/// Estimate units for a job of `modality`.
pub(crate) fn units_for(
    spec: &ModelSpec,
    modality: Modality,
    prompt: &str,
    duration_s: f32,
    max_output_tokens: u32,
) -> EstimateUnits {
    let chars = prompt.chars().count() as u32;
    match modality {
        Modality::Text => EstimateUnits {
            // ~4 chars/token plus system/context overhead; assume most of the
            // output budget is used (conservative).
            input_tokens: chars / 4 + 1500,
            output_tokens: max_output_tokens.max(1000),
            ..EstimateUnits::default()
        },
        Modality::Image => EstimateUnits {
            items: 1,
            input_tokens: chars / 4,
            output_tokens: 6000,
            ..EstimateUnits::default()
        },
        Modality::Video | Modality::Music | Modality::Sfx => EstimateUnits {
            seconds: if duration_s > 0.0 {
                duration_s
            } else {
                spec.fit_duration(4.0)
            },
            items: 1,
            ..EstimateUnits::default()
        },
        Modality::Speech => EstimateUnits {
            chars: chars.max(1),
            input_tokens: chars / 4,
            output_tokens: chars * 3,
            seconds: (chars as f32 / 14.0).max(1.0),
            items: 1,
        },
    }
}

/// Validates and normalizes a local provider base URL.
pub fn sanitize_base_url(input: &str, default_url: &str) -> Result<String, CoreError> {
    let candidate = if input.trim().is_empty() {
        default_url
    } else {
        input.trim()
    };
    let parsed = reqwest::Url::parse(candidate)
        .map_err(|_| CoreError::InvalidInput("invalid provider base URL".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::InvalidInput(
            "provider base URL must start with http:// or https://".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::InvalidInput(
            "provider base URL must include a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::InvalidInput(
            "provider base URL must not contain embedded credentials".to_string(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CoreError::InvalidInput(
            "provider base URL must not contain query parameters or fragments".to_string(),
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Strictly validates whether `url` points to a loopback host.
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.host_str() {
        Some(host) if host.eq_ignore_ascii_case("localhost") => true,
        Some(host) => host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

fn query_budget_summary(conn: &rusqlite::Connection) -> Result<BudgetSummary, CoreError> {
    let limit_cents: u32 = conn
        .query_row(
            "SELECT value FROM studio_settings WHERE key = 'budget_limit_cents'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(DEFAULT_BUDGET_LIMIT_CENTS);

    let (spent, pending, completed, failed, active): (i64, i64, i64, i64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN status = 'completed' THEN COALESCE(actual_cost_cents, estimated_cost_cents)
                              WHEN status IN ('failed', 'cancelled') AND cost_unknown = 1
                                  THEN MAX(COALESCE(actual_cost_cents, 0), estimated_cost_cents)
                              WHEN status IN ('failed', 'cancelled') THEN COALESCE(actual_cost_cents, 0) ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status IN ('queued', 'running') THEN estimated_cost_cents ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status IN ('queued', 'running') THEN 1 ELSE 0 END), 0)
         FROM generation_jobs",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let spent = u32::try_from(spent.max(0)).unwrap_or(u32::MAX);
    let pending = u32::try_from(pending.max(0)).unwrap_or(u32::MAX);
    Ok(BudgetSummary {
        limit_cents,
        total_spent_cents: spent,
        pending_estimated_cents: pending,
        remaining_cents: limit_cents.saturating_sub(spent.saturating_add(pending)),
        completed_jobs: u32::try_from(completed.max(0)).unwrap_or(0),
        failed_jobs: u32::try_from(failed.max(0)).unwrap_or(0),
        active_jobs: u32::try_from(active.max(0)).unwrap_or(0),
    })
}

fn sanitize_error_message(msg: &str, secret: Option<&str>) -> String {
    let redacted = match secret.map(str::trim).filter(|s| s.len() >= 6) {
        Some(s) => msg.replace(s, "[redacted]"),
        None => msg.to_string(),
    };
    redacted.chars().take(800).collect()
}

const JOB_COLUMNS: &str = "id, project_id, target_kind, target_id, modality, provider_id, model_id,
    prompt, status, estimated_cost_cents, actual_cost_cents, output_asset_id,
    output_text, error_message, created_at_ms, started_at_ms, completed_at_ms,
    task, remote_json IS NOT NULL, progress, cost_unknown, note";

fn map_job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<GenerationJob, CoreError>> {
    let modality_str: String = row.get(4)?;
    let status_str: String = row.get(8)?;
    let task_str: String = row.get(17)?;
    let error_message: Option<String> = row.get(13)?;
    let est: i64 = row.get(9)?;
    let actual: Option<i64> = row.get(10)?;
    let progress: Option<f64> = row.get(19)?;
    let build = || -> Result<GenerationJob, CoreError> {
        Ok(GenerationJob {
            id: row.get(0)?,
            project_id: row.get(1)?,
            target_kind: row.get(2)?,
            target_id: row.get(3)?,
            modality: Modality::parse(&modality_str)?,
            provider_id: row.get(5)?,
            model_id: row.get(6)?,
            prompt: row.get(7)?,
            status: JobStatus::parse(&status_str)?,
            estimated_cost_cents: u32::try_from(est.max(0)).unwrap_or(0),
            actual_cost_cents: actual.map(|a| u32::try_from(a.max(0)).unwrap_or(0)),
            output_asset_id: row.get(11)?,
            output_text: row.get(12)?,
            failure_kind: error_message.as_deref().and_then(ai::failure_kind_of),
            error_message,
            created_at_ms: row.get(14)?,
            started_at_ms: row.get(15)?,
            completed_at_ms: row.get(16)?,
            task: ProductionTask::parse(&task_str).ok(),
            is_remote: row.get::<_, i64>(18)? != 0,
            progress: progress.map(|p| p as f32),
            cost_unknown: row.get::<_, i64>(20)? != 0,
            note: row.get(21)?,
        })
    };
    Ok(build())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};
    use crate::library::CreateElementRequest;
    use crate::library::ElementKind;
    use crate::production::CreateVideoRequest;

    pub(crate) fn media_bytes(
        dir: &Path,
        name: &str,
        make: impl FnOnce(&Path) -> Result<(), CoreError>,
    ) -> Vec<u8> {
        let p = dir.join(name);
        make(&p).expect("render fixture");
        let bytes = fs::read(&p).expect("read fixture");
        let _ = fs::remove_file(&p);
        bytes
    }

    pub(crate) fn b64(bytes: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    pub(crate) fn interaction(id: &str, status: &str, content: Value) -> Value {
        json!({"id": id, "status": status, "object": "interaction",
               "steps": [{"type": "model_output", "content": content}]})
    }

    pub(crate) async fn anthropic_mock(logline: &str) -> MockProvider {
        MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model", "display_name": "Claude Opus 5.5",
                                 "capabilities": {"structured_outputs": {"supported": true},
                                                  "image_input": {"supported": true}}}],
                       "has_more": false}),
            ),
            MockRoute::json(
                "POST",
                "/v1/messages",
                200,
                json!({"model": "claude-opus-5-5", "stop_reason": "end_turn",
                       "content": [{"type": "text", "text": logline}],
                       "usage": {"input_tokens": 40, "output_tokens": 25}}),
            ),
        ])
        .await
    }

    pub(crate) fn google_listing() -> MockRoute {
        MockRoute::json(
            "GET",
            "/v1beta/models",
            200,
            json!({"models": [{"name": "models/gemini-nano-banana-3"},
                              {"name": "models/gemini-omni-1.2-flash"},
                              {"name": "models/gemini-3.8-flash-tts"}]}),
        )
    }

    pub(crate) fn open_store(dir: &Path) -> StudioStore {
        let store = StudioStore::open_in_dir(dir).expect("open store");
        store.set_demo_providers(false);
        store
    }

    /// Every picture sent to a service goes through `load_image`, so this is
    /// where a nine-megabyte reference becomes something a request can carry.
    #[test]
    fn a_huge_reference_goes_out_as_a_small_jpeg() {
        let dir = TempDir::new().expect("temp dir");
        let store = open_store(&dir.path().join("studio"));
        let big = dir.path().join("mara.png");
        crate::media::tests::huge_png(&big);
        let asset = store
            .import_media_file(&big, None, "test", "{}")
            .expect("import");
        let sent = store
            .load_image(&asset.id, RefRole::Character, "Mara")
            .expect("load")
            .expect("an image");
        assert_eq!(sent.mime_type, "image/jpeg");
        assert!(
            sent.bytes.len() <= crate::media::WIRE_IMAGE_MAX_BYTES,
            "{} bytes",
            sent.bytes.len()
        );
        assert_eq!(sent.label, "Mara");

        // Review of phase 1: an opening frame cropped to the shot's shape
        // was written out again as a PNG, back over the limit.
        let frame = store
            .opening_frame(&asset.id, "1:1")
            .expect("load")
            .expect("an image");
        assert!(
            frame.bytes.len() <= crate::media::WIRE_IMAGE_MAX_BYTES,
            "{} bytes as {}",
            frame.bytes.len(),
            frame.mime_type
        );

        // A picture that fits goes out exactly as it is stored.
        let fine = dir.path().join("fine.png");
        crate::media::generate_demo_image(&fine, "#336699", 640, 360).expect("demo image");
        let asset = store
            .import_media_file(&fine, None, "test", "{}")
            .expect("import");
        let sent = store
            .load_image(&asset.id, RefRole::Location, "Office")
            .expect("load")
            .expect("an image");
        assert_eq!(sent.mime_type, "image/png");
        assert_eq!(sent.bytes.as_slice(), std::fs::read(&fine).expect("read"));
    }

    #[test]
    fn a_failed_job_is_reported_once() {
        let refused = "provider error: [safety] HTTP 422: Your input was blocked.";
        assert_eq!(job_failure(Some(refused), "no take").to_string(), refused);
        assert_eq!(
            job_failure(Some("  "), "no take").to_string(),
            "provider error: no take"
        );
        assert_eq!(
            job_failure(None, "no take").to_string(),
            "provider error: no take"
        );
    }

    /// Live baseline 2026-12-22, shots 7 to 11: with an old man's face among
    /// the references, the video model's moderation refused every take. The
    /// queue accepted each request and the refusal came back on the first
    /// poll (HTTP 422, "blocked by content moderation"), so each shot was
    /// left a held still. Such a take is shot once more from the storyboard
    /// still alone, which already has the cast in it, and its job says so.
    #[tokio::test]
    async fn a_take_refused_with_its_references_is_shot_from_the_still_alone() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(&dir.path().join("studio"));
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let mp4 = media_bytes(dir.path(), "t.mp4", |p| {
            media::generate_demo_video(p, "#10b981", 2.0, 440)
        });
        let listing = |models: Value| {
            MockRoute::json("GET", "/api/v1/models", 200, json!({ "data": models })).times(1)
        };
        let shape = |id: &str, kind: &str| {
            json!({"id": id, "type": "video", "model_spec": {"name": "Seedance 2.0",
                "constraints": {"model_type": kind, "aspect_ratios": ["16:9"],
                    "resolutions": ["720p"], "durations": ["4s", "5s"],
                    "audio": true, "audio_configurable": true}, "traits": []}})
        };
        let refusal = json!({"error": "Your input was blocked by content moderation."});
        let venice = |refusals: usize| {
            let mp4 = mp4.clone();
            let refusal = refusal.clone();
            async move {
                MockProvider::start(vec![
                    MockRoute::json(
                        "GET",
                        "/api/v1/api_keys/rate_limits",
                        200,
                        json!({"data": {"accessPermitted": true}}),
                    ),
                    listing(json!([{"id": "qwen-3-8-27b", "type": "text",
                        "model_spec": {"name": "Qwen 3.8",
                            "capabilities": {"supportsResponseSchema": true}}}])),
                    listing(json!([])),
                    listing(json!([])),
                    listing(json!([
                        shape("seedance-2-0-text-to-video-basic", "text-to-video"),
                        shape("seedance-2-0-image-to-video-basic", "image-to-video"),
                        shape("seedance-2-0-reference-to-video-basic", "image-to-video"),
                    ])),
                    listing(json!([])),
                    listing(json!([])),
                    listing(json!([])),
                    MockRoute::json("POST", "/api/v1/video/quote", 200, json!({"quote": 0.4})),
                    MockRoute::json("POST", "/api/v1/video/queue", 200, json!({"queue_id": "q"})),
                    MockRoute::json("POST", "/api/v1/video/retrieve", 422, refusal).times(refusals),
                    MockRoute::bytes("POST", "/api/v1/video/retrieve", "video/mp4", mp4),
                ])
                .await
            }
        };
        let mock = venice(1).await;
        store
            .set_base_url_override("venice", &format!("{}/api/v1", mock.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");
        let picture = |name: &str, color: &str| {
            let p = dir.path().join(name);
            media::generate_demo_image(&p, color, 640, 360).expect("demo image");
            store
                .import_media_file(&p, None, "test", "{}")
                .expect("import")
        };
        let still = picture("still.png", "#334455");
        let face = picture("jonas.png", "#aa8866");
        let take = || {
            let mut req = SubmitJobRequest::new(
                ProductionTask::ShotTake,
                "Jonas stares at the letters.".to_string(),
            );
            req.confirm_paid = true;
            req.duration_secs = Some(5.0);
            let extras = JobExtras {
                start_frame_asset_id: Some(still.id.clone()),
                references: vec![LabeledRef {
                    asset_id: face.id.clone(),
                    role: RefRole::Character,
                    label: "Jonas".into(),
                }],
                ..JobExtras::default()
            };
            (req, extras)
        };

        let (req, extras) = take();
        let done = store.run_job_with(&secrets, req, extras).await.unwrap();
        assert_eq!(done.job.status, JobStatus::Completed, "{:?}", done.job);
        let note = done
            .job
            .note
            .as_deref()
            .expect("the job says what happened");
        assert!(
            note.contains("refused the cast's reference pictures"),
            "{note}"
        );
        assert!(done.output_asset.is_some());
        let sent = mock.requests_to("/api/v1/video/queue");
        assert_eq!(sent.len(), 2);
        let (first, second) = (sent[0].json(), sent[1].json());
        assert_eq!(first["model"], "seedance-2-0-reference-to-video-basic");
        assert_eq!(first["reference_image_urls"].as_array().unwrap().len(), 2);
        assert_eq!(second["model"], "seedance-2-0-image-to-video-basic");
        assert!(second["image_url"].as_str().is_some());
        assert!(second.get("reference_image_urls").is_none());
        assert!(
            !second["prompt"].as_str().unwrap().contains("Image 1"),
            "no legend without references"
        );

        // A still refused too is not asked a third time: the refusal stands.
        let mock = venice(5).await;
        store
            .set_base_url_override("venice", &format!("{}/api/v1", mock.base_url))
            .unwrap();
        let (mut req, extras) = take();
        req.prompt = "Jonas looks up from the letters.".into();
        let refused = store.run_job_with(&secrets, req, extras).await.unwrap();
        assert_eq!(refused.job.status, JobStatus::Failed);
        assert_eq!(refused.job.failure_kind, Some(ProviderFailureKind::Safety));
        assert_eq!(mock.requests_to("/api/v1/video/queue").len(), 2);

        // A take with no cast references has nothing to drop: one request.
        let mock = venice(5).await;
        store
            .set_base_url_override("venice", &format!("{}/api/v1", mock.base_url))
            .unwrap();
        let (mut req, mut extras) = take();
        req.prompt = "The beam sweeps the empty desk.".into();
        extras.references.clear();
        let refused = store.run_job_with(&secrets, req, extras).await.unwrap();
        assert_eq!(refused.job.status, JobStatus::Failed);
        assert_eq!(mock.requests_to("/api/v1/video/queue").len(), 1);
    }

    /// With no pick from the filmmaker, a vendor's models are tried
    /// cheapest first for every kind of work, whatever they are called.
    #[test]
    fn the_default_among_one_vendors_models_is_the_cheapest() {
        for provider in ["anthropic", "openai", "google"] {
            let catalog = ai::catalog_for(provider);
            for task in ProductionTask::ALL {
                let ranked = StudioStore::ranked_options(task, &catalog);
                // Among models that declare as much and that nobody is
                // retiring, no dearer one comes before a cheaper one.
                let same = |a: &(ModelSpec, TaskFit), b: &(ModelSpec, TaskFit)| {
                    a.1.score == b.1.score
                        && a.1.vendor_default == b.1.vendor_default
                        && a.0.lifecycle == b.0.lifecycle
                };
                for pair in ranked.windows(2).filter(|p| same(&p[0], &p[1])) {
                    let price = |f: &TaskFit| f.typical_usd.unwrap_or(f64::INFINITY);
                    assert!(
                        price(&pair[0].1) <= price(&pair[1].1),
                        "{provider} {task:?}: {} before {}",
                        pair[0].0.model_id,
                        pair[1].0.model_id
                    );
                }
            }
        }
    }

    #[test]
    fn budget_guard_enforces_free_confirm_and_cap() {
        let budget = BudgetSummary {
            limit_cents: 1000,
            total_spent_cents: 900,
            pending_estimated_cents: 0,
            remaining_cents: 100,
            completed_jobs: 0,
            failed_jobs: 0,
            active_jobs: 0,
        };
        let free = evaluate_batch_budget(10, 0, &budget, CONFIRM_PAID_THRESHOLD_CENTS);
        assert!(free.within_budget && !free.requires_confirmation);
        let cheap = evaluate_batch_budget(1, 10, &budget, CONFIRM_PAID_THRESHOLD_CENTS);
        assert!(cheap.within_budget && !cheap.requires_confirmation);
        let pricey = evaluate_batch_budget(1, 60, &budget, CONFIRM_PAID_THRESHOLD_CENTS);
        assert!(pricey.within_budget && pricey.requires_confirmation);
        let over = evaluate_batch_budget(3, 60, &budget, CONFIRM_PAID_THRESHOLD_CENTS);
        assert!(!over.within_budget);
    }

    #[tokio::test]
    async fn real_providers_route_by_capability_and_gate_onboarding() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let logline =
            "A lighthouse keeper learns the beam has been answering a ship lost for fifty years.";
        let anthropic = anthropic_mock(logline).await;
        let png = media_bytes(dir.path(), "f.png", |p| {
            media::generate_demo_image(p, "#0ea5e9", 640, 360)
        });
        let google = MockProvider::start(vec![
            google_listing(),
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                interaction(
                    "int_img",
                    "completed",
                    json!([{"type": "image", "mime_type": "image/png", "data": b64(&png)}]),
                ),
            ),
        ])
        .await;
        store
            .set_base_url_override("anthropic", &anthropic.base_url)
            .unwrap();
        store
            .set_base_url_override("google", &google.base_url)
            .unwrap();

        // Nothing connected: the gate is closed and nothing is routable.
        let st = store.onboarding_status(&secrets).unwrap();
        assert!(!st.can_finish && st.gate.iter().all(|g| !g.routed));
        assert!(store.complete_onboarding(&secrets).is_err());
        let err = store
            .run_onboarding_probe(&secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            ai::failure_kind_of(&err),
            Some(ProviderFailureKind::NotConnected)
        );

        // Paste keys; providers are detected from the key prefix.
        let a = store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();
        assert_eq!(a.provider_id, "anthropic");
        assert_eq!(
            a.newly_covered,
            vec![StudioNeed::Writing, StudioNeed::Judging]
        );
        assert_eq!(
            anthropic.requests_to("/v1/models")[0].header("x-api-key"),
            Some("sk-ant-api03-test-key")
        );
        let g = store
            .connect_key(&secrets, "AIzaTestKey123456", None)
            .await
            .unwrap();
        assert_eq!(g.provider_id, "google");
        assert!(g.newly_covered.contains(&StudioNeed::Images));
        assert!(g.newly_covered.contains(&StudioNeed::Video));
        assert!(
            !g.newly_covered.contains(&StudioNeed::Writing),
            "already covered"
        );

        // Routing follows what the models declare, never who sells them.
        let ov = store.get_provider_overview(&secrets).unwrap();
        let route = |t| ov.routes.iter().find(|r| r.task == t).unwrap().clone();
        assert_eq!(
            route(ProductionTask::Screenplay).model_id,
            "claude-opus-5-5"
        );
        assert_eq!(
            route(ProductionTask::StoryboardStill).model_id,
            "gemini-nano-banana-3"
        );
        assert_eq!(
            route(ProductionTask::ShotTake).model_id,
            "gemini-omni-1.2-flash"
        );
        assert_eq!(
            route(ProductionTask::Sound).provider_id,
            "",
            "no connected SFX service"
        );
        let sound = ov
            .coverage
            .iter()
            .find(|c| c.need == StudioNeed::Sound)
            .unwrap();
        assert!(sound.covered_by.is_empty());
        assert!(
            ov.suggestions
                .iter()
                .any(|s| s.provider_id == "venice" && s.adds.contains(&StudioNeed::Sound))
        );
        // A text-only model can't be routed to video.
        assert!(
            store
                .update_task_route(
                    &secrets,
                    ProductionTask::ShotTake,
                    "anthropic",
                    "claude-opus-5-5"
                )
                .is_err()
        );
        // Every route so far is the studio's choice. A pick is the
        // filmmaker's, even of the model the studio had chosen: it is
        // marked as theirs, and filling routes leaves it alone.
        assert!(ov.routes.iter().all(|r| !r.picked));
        let picked = store
            .update_task_route(
                &secrets,
                ProductionTask::Screenplay,
                "anthropic",
                "claude-opus-5-5",
            )
            .unwrap();
        assert!(picked.picked);
        store.fill_routes(&secrets).unwrap();
        let after = store.list_task_routes(&secrets).unwrap();
        let picked: Vec<_> = after.iter().filter(|r| r.picked).map(|r| r.task).collect();
        assert_eq!(picked, [ProductionTask::Screenplay]);

        // Screen test: real logline, then a frame painted from it.
        let st = store
            .run_onboarding_probe(&secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap();
        let writing = &st.gate[0];
        assert!(writing.proven, "{}", writing.message);
        assert_eq!(writing.sample_text.as_deref(), Some(logline));
        assert!(!st.can_finish);
        let st = store
            .run_onboarding_probe(&secrets, ProductionTask::StoryboardStill, true)
            .await
            .unwrap();
        assert!(st.gate[1].proven, "{}", st.gate[1].message);
        assert!(st.gate[1].sample_asset_id.is_some());
        let img_req = google.requests_to("/v1beta/interactions")[0]
            .json()
            .to_string();
        assert!(
            img_req.contains("lighthouse keeper"),
            "frame is painted from the logline"
        );

        // Setup can finish only now, and only through complete_onboarding.
        assert!(store.complete_onboarding(&secrets).unwrap().complete);
        assert!(store.get_settings().unwrap().onboarding_completed);

        // Disconnecting the image provider un-proves the gate.
        store.disconnect_provider("google", &secrets).unwrap();
        let st = store.onboarding_status(&secrets).unwrap();
        assert!(!st.gate[1].proven && !st.can_finish);
    }

    /// Pressure tests: setup must finish only after a real text generation
    /// and then a real image generation both succeed.
    struct GateRig {
        _dir: TempDir,
        store: StudioStore,
        secrets: SecretStore,
        google: MockProvider,
        _anthropic: MockProvider,
    }

    async fn gate_rig(logline: &str, image_routes: Vec<MockRoute>) -> GateRig {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let anthropic = anthropic_mock(logline).await;
        let mut routes = vec![google_listing()];
        routes.extend(image_routes);
        let google = MockProvider::start(routes).await;
        store
            .set_base_url_override("anthropic", &anthropic.base_url)
            .unwrap();
        store
            .set_base_url_override("google", &google.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();
        store
            .connect_key(&secrets, "AIzaTestKey123456", None)
            .await
            .unwrap();
        GateRig {
            _dir: dir,
            store,
            secrets,
            google,
            _anthropic: anthropic,
        }
    }

    fn png_route(dir: &Path) -> MockRoute {
        let png = media_bytes(dir, "g.png", |p| {
            media::generate_demo_image(p, "#0ea5e9", 640, 360)
        });
        MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "int_img",
                "completed",
                json!([{"type": "image", "mime_type": "image/png", "data": b64(&png)}]),
            ),
        )
    }

    fn assert_locked(rig: &GateRig, why: &str) {
        let st = rig.store.onboarding_status(&rig.secrets).unwrap();
        assert!(!st.can_finish, "{why}: gate must stay closed");
        assert!(
            rig.store.complete_onboarding(&rig.secrets).is_err(),
            "{why}: finish must be refused"
        );
        assert!(
            !rig.store.get_settings().unwrap().onboarding_completed,
            "{why}"
        );
    }

    #[tokio::test]
    async fn gate_pressure_text_alone_never_opens_the_studio() {
        let tmp = TempDir::new().unwrap();
        let rig = gate_rig(
            "A keeper hears the sea answer.",
            vec![png_route(tmp.path())],
        )
        .await;
        assert_locked(&rig, "nothing proven");
        let st = rig
            .store
            .run_onboarding_probe(&rig.secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap();
        assert!(st.gate[0].proven);
        assert_locked(&rig, "text only");
    }

    #[tokio::test]
    async fn gate_pressure_image_test_requires_text_first() {
        let tmp = TempDir::new().unwrap();
        let rig = gate_rig(
            "A keeper hears the sea answer.",
            vec![png_route(tmp.path())],
        )
        .await;
        let res = rig
            .store
            .run_onboarding_probe(&rig.secrets, ProductionTask::StoryboardStill, true)
            .await;
        assert!(
            res.is_err(),
            "image test before a proven text test must be refused"
        );
        assert!(
            rig.google.requests_to("/v1beta/interactions").is_empty(),
            "no spend"
        );
        assert_locked(&rig, "image attempted first");
    }

    #[tokio::test]
    async fn gate_pressure_failed_image_keeps_the_gate_closed() {
        let rig = gate_rig(
            "A keeper hears the sea answer.",
            vec![MockRoute::json(
                "POST",
                "/v1beta/interactions",
                400,
                json!({"error": {"message": "Image generation requires billing to be enabled."}}),
            )],
        )
        .await;
        rig.store
            .run_onboarding_probe(&rig.secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap();
        let st = rig
            .store
            .run_onboarding_probe(&rig.secrets, ProductionTask::StoryboardStill, true)
            .await
            .unwrap();
        assert!(!st.gate[1].proven);
        assert_eq!(
            ai::failure_kind_of(&st.gate[1].message),
            Some(ProviderFailureKind::Billing),
            "{}",
            st.gate[1].message
        );
        assert_locked(&rig, "image failed");
    }

    #[tokio::test]
    async fn gate_pressure_non_image_output_is_not_an_image() {
        let tmp = TempDir::new().unwrap();
        let wav = media_bytes(tmp.path(), "a.wav", |p| {
            media::generate_demo_audio(p, 440, 1.0)
        });
        for (label, bytes) in [
            ("garbage bytes", b"definitely not a png".to_vec()),
            ("valid audio", wav),
        ] {
            let rig = gate_rig(
                "A keeper hears the sea answer.",
                vec![MockRoute::json(
                    "POST",
                    "/v1beta/interactions",
                    200,
                    interaction(
                        "int_img",
                        "completed",
                        json!([{"type": "image", "mime_type": "image/png", "data": b64(&bytes)}]),
                    ),
                )],
            )
            .await;
            rig.store
                .run_onboarding_probe(&rig.secrets, ProductionTask::Screenplay, false)
                .await
                .unwrap();
            let st = rig
                .store
                .run_onboarding_probe(&rig.secrets, ProductionTask::StoryboardStill, true)
                .await
                .unwrap();
            assert!(
                !st.gate[1].proven,
                "{label} must not prove image generation"
            );
            assert_locked(&rig, label);
        }
    }

    #[tokio::test]
    async fn gate_pressure_bogus_image_fails_the_job_as_maybe_charged() {
        let rig = gate_rig(
            "A keeper hears the sea answer.",
            vec![MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                interaction(
                    "int_img",
                    "completed",
                    json!([{"type": "image", "mime_type": "image/png", "data": b64(b"definitely not a png")}]),
                ),
            )],
        )
        .await;
        rig.store
            .run_onboarding_probe(&rig.secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap();
        let st = rig
            .store
            .run_onboarding_probe(&rig.secrets, ProductionTask::StoryboardStill, true)
            .await
            .unwrap();
        let item = &st.gate[1];
        assert!(!item.proven);
        assert!(item.message.contains("isn't an image"), "{}", item.message);
        assert_eq!(
            ai::failure_kind_of(&item.message),
            Some(ProviderFailureKind::Upstream)
        );
        let job = rig
            .store
            .list_jobs(None, 10)
            .unwrap()
            .into_iter()
            .find(|j| j.modality == Modality::Image)
            .expect("image job");
        assert_eq!(job.status, JobStatus::Failed);
        assert!(job.output_asset_id.is_none());
        assert!(
            job.estimated_cost_cents > 0 && job.cost_unknown,
            "reached the provider: counted as maybe charged"
        );
        let generated: i64 = rig
            .store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM media_assets WHERE source = 'generated'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(generated, 0, "the bogus output is not kept");
    }

    #[test]
    fn generated_media_must_match_what_the_job_asked_for() {
        let dir = TempDir::new().unwrap();
        let png = dir.path().join("x.png");
        media::generate_demo_image(&png, "#0ea5e9", 320, 180).unwrap();
        let mp4 = dir.path().join("x.mp4");
        media::generate_demo_video(&mp4, "#0ea5e9", 1.0, 440).unwrap();
        let wav = dir.path().join("x.wav");
        media::generate_demo_audio(&wav, 440, 0.5).unwrap();
        let junk = dir.path().join("junk.png");
        fs::write(&junk, b"definitely not a png").unwrap();

        // (modality, file, name it was saved under, ok?)
        let cases = [
            (Modality::Image, &png, "image-1.png", true),
            (Modality::Video, &mp4, "video-1.mp4", true),
            (Modality::Speech, &wav, "speech-1.wav", true),
            (Modality::Music, &wav, "music-1.wav", true),
            (Modality::Sfx, &wav, "sfx-1.wav", true),
            // A video job that receives a still image (labeled as video).
            (Modality::Video, &png, "video-1.mp4", false),
            (Modality::Video, &wav, "video-1.mp4", false),
            (Modality::Image, &mp4, "image-1.png", false),
            (Modality::Image, &wav, "image-1.png", false),
            (Modality::Image, &junk, "image-1.png", false),
            (Modality::Speech, &png, "speech-1.wav", false),
            (Modality::Music, &junk, "music-1.wav", false),
        ];
        for (modality, path, name, ok) in cases {
            let res = check_generated_media(modality, path, name);
            assert_eq!(
                res.is_ok(),
                ok,
                "{modality:?} given {name} from {path:?}: {res:?}"
            );
        }
        assert_eq!(
            check_generated_media(Modality::Video, &png, "video-1.mp4").unwrap_err(),
            "The service returned something that isn't a video."
        );
    }

    #[tokio::test]
    async fn gate_pressure_blank_text_is_not_writing() {
        let tmp = TempDir::new().unwrap();
        for blank in ["", "   \n  "] {
            let rig = gate_rig(blank, vec![png_route(tmp.path())]).await;
            let st = rig
                .store
                .run_onboarding_probe(&rig.secrets, ProductionTask::Screenplay, false)
                .await
                .unwrap();
            assert!(
                !st.gate[0].proven,
                "blank text {blank:?} must not prove writing"
            );
            assert_locked(&rig, "blank text");
        }
    }

    #[tokio::test]
    async fn gate_pressure_proof_lapses_when_a_key_goes_bad() {
        let tmp = TempDir::new().unwrap();
        let rig = gate_rig(
            "A keeper hears the sea answer.",
            vec![png_route(tmp.path())],
        )
        .await;
        rig.store
            .run_onboarding_probe(&rig.secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap();
        rig.store
            .run_onboarding_probe(&rig.secrets, ProductionTask::StoryboardStill, true)
            .await
            .unwrap();
        assert!(
            rig.store
                .onboarding_status(&rig.secrets)
                .unwrap()
                .can_finish
        );
        // The image key is replaced by one the provider refuses.
        rig.google.push_route(MockRoute::json(
            "GET",
            "/v1beta/models",
            403,
            json!({"error": {"message": "API key not valid"}}),
        ));
        let refused = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/v1beta/models",
            400,
            json!({"error": {"message": "API key not valid. Please pass a valid API key."}}),
        )])
        .await;
        rig.store
            .set_base_url_override("google", &refused.base_url)
            .unwrap();
        rig.store
            .connect_key(&rig.secrets, "AIzaRevokedKey99999", None)
            .await
            .unwrap();
        assert_locked(&rig, "image key went bad after the test");
    }

    #[tokio::test]
    async fn demo_never_passes_the_gate_outside_test_mode() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store.set_demo_providers(true);
        store
            .run_onboarding_probe(&secrets, ProductionTask::Screenplay, false)
            .await
            .unwrap();
        assert!(store.onboarding_status(&secrets).unwrap().gate[0].proven);
        store.set_demo_providers(false);
        let st = store.onboarding_status(&secrets).unwrap();
        assert!(!st.gate[0].proven);
    }

    #[tokio::test]
    async fn joint_av_take_resumes_after_restart_and_mixes_its_dialogue() {
        let dir = TempDir::new().expect("tmp");
        let data = dir.path().join("studio");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let png = media_bytes(dir.path(), "s.png", |p| {
            media::generate_demo_image(p, "#f59e0b", 640, 360)
        });
        let mp4 = media_bytes(dir.path(), "t.mp4", |p| {
            media::generate_demo_video(p, "#10b981", 3.0, 440)
        });
        let google = MockProvider::start(vec![
            google_listing(),
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                interaction(
                    "int_img",
                    "completed",
                    json!([{"type": "image", "mime_type": "image/png", "data": b64(&png)}]),
                ),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/v1beta/interactions",
                200,
                json!({"id": "int_vid", "status": "in_progress", "object": "interaction"}),
            ),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_vid",
                200,
                json!({"id": "int_vid", "status": "in_progress"}),
            )
            .times(1),
            MockRoute::json(
                "GET",
                "/v1beta/interactions/int_vid",
                200,
                interaction(
                    "int_vid",
                    "completed",
                    json!([{"type": "video", "mime_type": "video/mp4", "data": b64(&mp4)}]),
                ),
            ),
        ])
        .await;

        let (video_id, shot_id, job_id) = {
            let store = open_store(&data);
            store
                .set_base_url_override("google", &google.base_url)
                .unwrap();
            store
                .connect_key(&secrets, "AIzaTestKey123456", None)
                .await
                .unwrap();
            let proj = store.create_project("Harbor").unwrap();
            let video = store
                .create_video(CreateVideoRequest {
                    project_id: proj.id.clone(),
                    title: "Ep 1".into(),
                    synopsis: String::new(),
                    script_text:
                        "INT. HARBOR OFFICE - NIGHT\n\nRain streaks the glass.\n\nMARA\nWe're late."
                            .into(),
                })
                .unwrap();
            let detail = store
                .analyze_and_populate_video(&video.id, true)
                .unwrap()
                .detail;
            let shot = detail
                .shots
                .iter()
                .find(|s| !s.dialogue_line.is_empty())
                .expect("dialogue shot")
                .clone();

            // Joint sync is opt-in per shot.
            store
                .conn
                .lock()
                .unwrap()
                .execute(
                    "UPDATE shots SET sync_strategy = 'joint' WHERE id = ?1",
                    rusqlite::params![shot.id],
                )
                .unwrap();

            // Cast MARA with a voice so the video model is directed to it.
            let elements = store
                .list_library_elements(Some(&proj.id), true, None)
                .unwrap();
            let mara = match elements
                .iter()
                .find(|e| e.kind == ElementKind::Character && e.name.eq_ignore_ascii_case("mara"))
            {
                Some(e) => e.clone(),
                None => store
                    .create_library_element(CreateElementRequest {
                        project_id: Some(proj.id.clone()),
                        kind: ElementKind::Character,
                        name: "MARA".into(),
                        description: String::new(),
                        prompt_notes: String::new(),
                        initial_asset_ids: Vec::new(),
                    })
                    .unwrap(),
            };
            let voice = store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind: ElementKind::Voice,
                    name: "Mara's voice".into(),
                    description: String::new(),
                    prompt_notes: "low, warm, slight rasp".into(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap();
            store
                .cast_character_voice(&mara.id, Some(&voice.id))
                .unwrap();

            store
                .generate_shot_still(&secrets, &shot.id, false)
                .await
                .unwrap();
            assert!(store.get_shot(&shot.id).unwrap().still_asset_id.is_some());

            // Hand remote work to the background immediately, as if the app quit.
            store.set_foreground_wait(Duration::ZERO);
            let res = store
                .generate_shot_take(&secrets, &shot.id, "video", true)
                .await
                .unwrap();
            assert!(res.take.is_none());
            assert_eq!(res.job_result.job.status, JobStatus::Running);
            assert!(res.job_result.job.is_remote);

            let sent = google.requests_to("/v1beta/interactions")[1].json();
            let body = sent.to_string();
            assert!(body.contains("MARA (low, warm, slight rasp)"), "{body}");
            assert!(body.contains("Image 1 is the opening frame"), "{body}");
            assert!(
                !body.contains("mid-sentence"),
                "dialogue only via the audio intent"
            );
            assert_eq!(
                sent["input"][0]["type"], "image",
                "storyboard still opens the clip"
            );
            (video.id, shot.id, res.job_result.job.id)
        };

        // "Restart": a fresh store finds and resumes the provider-side job.
        let store = open_store(&data);
        store
            .set_base_url_override("google", &google.base_url)
            .unwrap();
        assert_eq!(store.list_resumable_jobs().unwrap(), vec![job_id.clone()]);
        let done = store.resume_remote_job(&secrets, &job_id).await.unwrap();
        assert_eq!(
            done.job.status,
            JobStatus::Completed,
            "{:?}",
            done.job.error_message
        );
        let take = store
            .take_for_job(&job_id)
            .unwrap()
            .expect("take created by finalizer");
        assert_eq!(take.shot_id, shot_id);
        assert!(take.has_audio);
        assert_eq!(take.audio_role, "dialogue");
        assert!(take.is_selected);

        // The master cut carries the take's own (lip-synced) audio.
        let (master, _) = store.assemble_video_master(&video_id).unwrap();
        let path = store.cas.blob_path(&master.blob_sha256).unwrap();
        assert!(
            max_volume_db(&path) > -40.0,
            "take audio must be mixed, not discarded"
        );

        // Muting the take's audio leaves only the silent bed.
        store.set_take_use_audio(&take.id, false).unwrap();
        let (master2, _) = store.assemble_video_master(&video_id).unwrap();
        let path2 = store.cas.blob_path(&master2.blob_sha256).unwrap();
        assert!(max_volume_db(&path2) < -60.0);
    }

    fn max_volume_db(path: &Path) -> f64 {
        let out = std::process::Command::new(media::resolve_ffmpeg())
            .args(["-hide_banner", "-nostats", "-i"])
            .arg(path)
            .args(["-af", "volumedetect", "-f", "null", "-"])
            .output()
            .expect("ffmpeg");
        let log = String::from_utf8_lossy(&out.stderr);
        log.lines()
            .find_map(|l| l.split("max_volume:").nth(1))
            .and_then(|v| v.trim().trim_end_matches(" dB").parse::<f64>().ok())
            .unwrap_or(-91.0)
    }

    #[test]
    fn crash_before_provider_confirmation_fails_with_unknown_cost() {
        let dir = TempDir::new().expect("tmp");
        {
            let store = open_store(dir.path());
            let conn = store.conn.lock().unwrap();
            for (id, est, remote) in [
                ("job-a", 30, None::<&str>),
                ("job-b", 0, None),
                (
                    "job-c",
                    90,
                    Some(r#"{"provider_id":"google","model_id":"m","remote_id":"r","state":{}}"#),
                ),
            ] {
                conn.execute(
                    "INSERT INTO generation_jobs (id, target_kind, modality, provider_id, model_id, prompt,
                        status, estimated_cost_cents, created_at_ms, remote_json)
                     VALUES (?1, 'standalone', 'video', 'google', 'm', 'p', 'running', ?2, '1', ?3)",
                    params![id, est, remote],
                )
                .unwrap();
            }
        }
        let store = open_store(dir.path());
        let a = store.get_job("job-a").unwrap();
        assert_eq!(a.status, JobStatus::Failed);
        assert!(a.cost_unknown, "paid submit may have been charged");
        let b = store.get_job("job-b").unwrap();
        assert!(b.status == JobStatus::Failed && !b.cost_unknown);
        let c = store.get_job("job-c").unwrap();
        assert_eq!(
            c.status,
            JobStatus::Running,
            "confirmed remote work is resumed, not failed"
        );
        assert_eq!(
            store.list_resumable_jobs().unwrap(),
            vec!["job-c".to_string()]
        );
    }

    #[tokio::test]
    async fn cancelled_or_abandoned_paid_work_still_counts_against_the_cap() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        {
            let conn = store.conn.lock().unwrap();
            for (id, status, est, remote, unknown) in [
                ("paid-cancelled", "running", 500, Some("{}"), 0),
                ("free-cancelled", "running", 0, None::<&str>, 0),
                ("gave-up", "failed", 300, Some("{}"), 1),
                ("rejected", "failed", 200, None, 0),
            ] {
                conn.execute(
                    "INSERT INTO generation_jobs (id, target_kind, modality, provider_id, model_id, prompt,
                        status, estimated_cost_cents, created_at_ms, remote_json, cost_unknown)
                     VALUES (?1, 'standalone', 'video', 'google', 'm', 'p', ?2, ?3, '1', ?4, ?5)",
                    params![id, status, est, remote, unknown],
                )
                .unwrap();
            }
        }
        store.cancel_job("paid-cancelled").unwrap();
        store.cancel_job("free-cancelled").unwrap();
        let b = store.get_budget_summary().unwrap();
        // 500 (cancelled after acceptance) + 300 (abandoned) count; the
        // provider-rejected job and the free one don't.
        assert_eq!(b.total_spent_cents, 800);
        assert_eq!(b.pending_estimated_cents, 0);

        // Retry is only for failed/cancelled work.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO generation_jobs (id, target_kind, modality, provider_id, model_id, prompt,
                    status, estimated_cost_cents, created_at_ms) VALUES
                    ('live', 'standalone', 'video', 'google', 'm', 'p', 'running', 0, '1')",
                [],
            )
            .unwrap();
        }
        let err = store.retry_job(&secrets, "live", false).await.unwrap_err();
        assert!(
            err.to_string().contains("only failed or cancelled"),
            "{err}"
        );
    }

    #[test]
    fn stale_settings_saves_never_change_setup_completion() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO studio_settings (key, value) VALUES ('onboarding_completed', 'true')",
                [],
            )
            .unwrap();
        }
        // A UI that loaded settings before setup finished saves a theme change.
        let saved = store
            .update_settings(crate::project::StudioSettings {
                theme: "light".into(),
                ai_mode: "keys".into(),
                onboarding_completed: false,
            })
            .unwrap();
        assert!(saved.onboarding_completed);
        assert!(store.get_settings().unwrap().onboarding_completed);
        assert_eq!(store.get_settings().unwrap().theme, "light");
    }

    #[tokio::test]
    async fn generation_cache_replays_identical_requests_for_free() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let anthropic = anthropic_mock("A keeper hears the sea answer.").await;
        store
            .set_base_url_override("anthropic", &anthropic.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();

        // Off by default: every run calls the provider.
        let req = || SubmitJobRequest::new(ProductionTask::Screenplay, "Write a logline.");
        store.run_generation_job(&secrets, req()).await.unwrap();
        store.run_generation_job(&secrets, req()).await.unwrap();
        assert_eq!(anthropic.requests_to("/v1/messages").len(), 2);

        store
            .set_generation_cache(Some(&dir.path().join("cache")))
            .unwrap();
        let first = store.run_generation_job(&secrets, req()).await.unwrap();
        assert_eq!(
            anthropic.requests_to("/v1/messages").len(),
            3,
            "miss calls the provider"
        );
        let replay = store.run_generation_job(&secrets, req()).await.unwrap();
        assert_eq!(
            anthropic.requests_to("/v1/messages").len(),
            3,
            "hit must not call it"
        );
        assert_eq!(replay.job.output_text, first.job.output_text);
        assert_eq!(replay.job.actual_cost_cents, Some(0));
        assert_eq!(replay.job.status, JobStatus::Completed);

        // Any change to the request is a miss.
        store
            .run_generation_job(
                &secrets,
                SubmitJobRequest::new(ProductionTask::Screenplay, "Write a different logline."),
            )
            .await
            .unwrap();
        assert_eq!(anthropic.requests_to("/v1/messages").len(), 4);
    }

    #[test]
    fn sync_plan_keeps_the_cast_voice_unless_the_shot_asks_for_joint() {
        use crate::takes::plan_shot_sync;
        let mut omni = ModelSpec::new("google", "omni", "Omni");
        omni.capabilities = vec![
            Capability::VideoImage,
            Capability::VideoNativeAudio,
            Capability::VideoLipSync,
        ];
        let mut silent = ModelSpec::new("venice", "wan", "Wan");
        silent.capabilities = vec![Capability::VideoImage];
        let mut shot = crate::production::Shot {
            id: "s".into(),
            scene_id: "sc".into(),
            video_id: "v".into(),
            shot_number: 1,
            title: "t".into(),
            description: String::new(),
            dialogue_speaker: "MARA".into(),
            dialogue_line: "We're late.".into(),
            framing: "Medium".into(),
            camera_movement: "Static".into(),
            lens_mm: 35,
            lighting_note: String::new(),
            duration_ms: 3000,
            still_asset_id: None,
            still_blob_sha256: None,
            linked_element_ids: Vec::new(),
            linked_collection_ids: Vec::new(),
            is_stale: false,
            stale_reason: None,
            created_at_ms: String::new(),
            updated_at_ms: String::new(),
            sync_strategy: "auto".into(),
            delivery: String::new(),
            plan_source: "parser".into(),
            blocking: crate::blocking::Blocking::default(),
        };
        // Auto never lets the video model pick the voice, even when it could.
        assert!(!plan_shot_sync(&shot, &omni).unwrap().joint);
        assert!(!plan_shot_sync(&shot, &silent).unwrap().joint);
        shot.sync_strategy = "split".into();
        assert!(!plan_shot_sync(&shot, &omni).unwrap().joint);
        shot.sync_strategy = "joint".into();
        assert!(plan_shot_sync(&shot, &omni).unwrap().joint);
        shot.dialogue_line = String::new();
        assert!(
            !plan_shot_sync(&shot, &omni).unwrap().joint,
            "nothing to speak"
        );
        shot.dialogue_line = "We're late.".into();
        assert!(
            plan_shot_sync(&shot, &silent).is_err(),
            "can't force joint on a silent model"
        );
    }
}
