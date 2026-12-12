// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Durable generation job queue, provider routing, budget authorization,
//! and crash-recovery reconciliation.

use std::fs;

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::error::CoreError;
use crate::project::MediaAsset;
use crate::providers::{
    DEFAULT_GEMINI_BASE_URL, DEFAULT_OPENAI_COMPAT_BASE_URL, GeneratedOutput, GenerationRequest,
    Modality, ProviderCapabilities, ReferenceImageInput, default_model_for,
    estimate_generation_cost_cents, execute_generation, provider_catalog, sanitize_base_url,
    validate_provider_id,
};
use crate::secrets::{SecretStatus, SecretStore};
use crate::storage::{StudioStore, next_id, next_staging_path, unix_millis};

/// Default monthly studio budget cap in US cents ($50.00).
pub const DEFAULT_BUDGET_LIMIT_CENTS: u32 = 5_000;
/// Paid single-job or batch threshold above which explicit user confirmation is required ($0.50).
pub const CONFIRM_PAID_THRESHOLD_CENTS: u32 = 50;

/// Persisted configuration for a provider backend (non-secret fields only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderConfig {
    pub provider_id: String,
    pub base_url: String,
    pub enabled: bool,
    pub updated_at_ms: String,
}

/// Active provider + model routing assignment for a single generation modality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ModalityRoute {
    pub modality: Modality,
    pub provider_id: String,
    pub model_id: String,
    pub updated_at_ms: String,
}

/// Combined provider capabilities, persisted non-secret config, and masked key status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderStatus {
    pub capabilities: ProviderCapabilities,
    pub config: ProviderConfig,
    pub secret: SecretStatus,
}

/// Full provider & modality routing overview rendered in Production Office.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderOverview {
    pub providers: Vec<ProviderStatus>,
    pub routes: Vec<ModalityRoute>,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct GenerationJob {
    pub id: String,
    pub project_id: Option<String>,
    pub target_kind: String,
    pub target_id: Option<String>,
    pub modality: Modality,
    pub provider_id: String,
    pub model_id: String,
    pub prompt: String,
    pub status: JobStatus,
    pub estimated_cost_cents: u32,
    pub actual_cost_cents: Option<u32>,
    pub output_asset_id: Option<String>,
    pub output_text: Option<String>,
    pub error_message: Option<String>,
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

/// Combined outcome of executing a generation job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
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
            "Estimated cost (${:.2}) exceeds remaining studio budget (${:.2}). Increase the cap in Production Office or switch to Built-in Demo.",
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
}

impl StudioStore {
    /// Returns provider capabilities, persisted configs, masked secret status,
    /// and active per-modality routing.
    pub fn get_provider_overview(
        &self,
        secrets: &SecretStore,
    ) -> Result<ProviderOverview, CoreError> {
        let catalog = provider_catalog();
        let mut providers = Vec::with_capacity(catalog.len());
        for caps in catalog {
            let config = self.get_provider_config(&caps.provider_id)?;
            let secret = if caps.provider_id == "demo" {
                SecretStatus {
                    has_key: false,
                    masked_preview: None,
                    source: "none".to_string(),
                }
            } else {
                secrets.status(&caps.provider_id)?
            };
            providers.push(ProviderStatus {
                capabilities: caps,
                config,
                secret,
            });
        }
        let routes = self.list_modality_routes()?;
        Ok(ProviderOverview { providers, routes })
    }

    /// Reads persisted non-secret config for a single provider, falling back to defaults.
    pub fn get_provider_config(&self, provider_id: &str) -> Result<ProviderConfig, CoreError> {
        let provider_id = validate_provider_id(provider_id)?;
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let found: Option<(String, i64, String)> = conn
            .query_row(
                "SELECT base_url, enabled, updated_at_ms FROM provider_configs WHERE provider_id = ?1",
                params![provider_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        if let Some((base_url, enabled, updated_at_ms)) = found {
            return Ok(ProviderConfig {
                provider_id: provider_id.to_string(),
                base_url,
                enabled: enabled != 0,
                updated_at_ms,
            });
        }

        let default_url = match provider_id {
            "gemini" => DEFAULT_GEMINI_BASE_URL,
            "openai_compat" => DEFAULT_OPENAI_COMPAT_BASE_URL,
            _ => "",
        };
        Ok(ProviderConfig {
            provider_id: provider_id.to_string(),
            base_url: default_url.to_string(),
            enabled: true,
            updated_at_ms: String::new(),
        })
    }

    /// Updates a provider's non-secret configuration (`base_url`, `enabled`).
    pub fn update_provider_config(
        &self,
        provider_id: &str,
        base_url: &str,
        enabled: bool,
    ) -> Result<ProviderConfig, CoreError> {
        let provider_id = validate_provider_id(provider_id)?;
        let clean_url = if provider_id == "openai_compat" {
            sanitize_base_url(base_url, DEFAULT_OPENAI_COMPAT_BASE_URL)?
        } else if provider_id == "gemini" {
            DEFAULT_GEMINI_BASE_URL.to_string()
        } else {
            String::new()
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
        Ok(ProviderConfig {
            provider_id: provider_id.to_string(),
            base_url: clean_url,
            enabled,
            updated_at_ms,
        })
    }

    /// Lists active routing for all 6 modalities, filling defaults where unset.
    pub fn list_modality_routes(&self) -> Result<Vec<ModalityRoute>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut routes = Vec::with_capacity(Modality::ALL.len());
        for modality in Modality::ALL {
            let row: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT provider_id, model_id, updated_at_ms FROM modality_routes WHERE modality = ?1",
                    params![modality.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((provider_id, model_id, updated_at_ms)) = row {
                routes.push(ModalityRoute {
                    modality,
                    provider_id,
                    model_id,
                    updated_at_ms,
                });
            } else {
                routes.push(ModalityRoute {
                    modality,
                    provider_id: "demo".to_string(),
                    model_id: default_model_for("demo", modality).to_string(),
                    updated_at_ms: String::new(),
                });
            }
        }
        Ok(routes)
    }

    /// Updates the provider + model route for a single generation modality.
    pub fn update_modality_route(
        &self,
        modality: Modality,
        provider_id: &str,
        model_id: &str,
    ) -> Result<ModalityRoute, CoreError> {
        let provider_id = validate_provider_id(provider_id)?;
        let supported = provider_catalog()
            .into_iter()
            .find(|p| p.provider_id == provider_id)
            .is_some_and(|p| p.supported_modalities.contains(&modality));
        if !supported {
            return Err(CoreError::InvalidInput(format!(
                "provider '{provider_id}' does not support modality '{}'",
                modality.as_str()
            )));
        }
        let clean_model = if model_id.trim().is_empty() {
            default_model_for(provider_id, modality).to_string()
        } else {
            model_id.trim().to_string()
        };
        let updated_at_ms = unix_millis().to_string();
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO modality_routes (modality, provider_id, model_id, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(modality) DO UPDATE SET
                 provider_id = excluded.provider_id,
                 model_id = excluded.model_id,
                 updated_at_ms = excluded.updated_at_ms",
            params![modality.as_str(), provider_id, clean_model, updated_at_ms],
        )?;
        Ok(ModalityRoute {
            modality,
            provider_id: provider_id.to_string(),
            model_id: clean_model,
            updated_at_ms,
        })
    }

    /// Routes all modalities supported by `provider_id` to its recommended defaults.
    pub fn apply_provider_preset_routes(
        &self,
        provider_id: &str,
    ) -> Result<Vec<ModalityRoute>, CoreError> {
        let provider_id = validate_provider_id(provider_id)?;
        let supported = provider_catalog()
            .into_iter()
            .find(|p| p.provider_id == provider_id)
            .map(|p| p.supported_modalities)
            .unwrap_or_default();
        for modality in supported {
            let model = default_model_for(provider_id, modality);
            self.update_modality_route(modality, provider_id, model)?;
        }
        self.list_modality_routes()
    }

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

    /// Estimates cost & checks studio budget for `item_count` generations of `modality`.
    pub fn estimate_job_cost(
        &self,
        modality: Modality,
        item_count: u32,
        duration_secs: f32,
        provider_override: Option<&str>,
    ) -> Result<CostEstimate, CoreError> {
        let (provider_id, _model) = self.resolve_route(modality, provider_override, None)?;
        let config = self.get_provider_config(&provider_id)?;
        let per_item =
            estimate_generation_cost_cents(&provider_id, &config.base_url, modality, duration_secs);
        let budget = self.get_budget_summary()?;
        Ok(evaluate_batch_budget(
            item_count,
            per_item,
            &budget,
            CONFIRM_PAID_THRESHOLD_CENTS,
        ))
    }

    /// Lists recent generation jobs, optionally filtered to a single project.
    pub fn list_jobs(
        &self,
        project_id: Option<&str>,
        limit: u32,
    ) -> Result<Vec<GenerationJob>, CoreError> {
        let cap = i64::from(limit.clamp(1, 200));
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut jobs = Vec::new();
        if let Some(pid) = project_id {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, target_kind, target_id, modality, provider_id, model_id,
                        prompt, status, estimated_cost_cents, actual_cost_cents, output_asset_id,
                        output_text, error_message, created_at_ms, started_at_ms, completed_at_ms
                 FROM generation_jobs WHERE project_id = ?1 ORDER BY rowid DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![pid, cap], map_job_row)?;
            for r in rows {
                jobs.push(r??);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, target_kind, target_id, modality, provider_id, model_id,
                        prompt, status, estimated_cost_cents, actual_cost_cents, output_asset_id,
                        output_text, error_message, created_at_ms, started_at_ms, completed_at_ms
                 FROM generation_jobs ORDER BY rowid DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![cap], map_job_row)?;
            for r in rows {
                jobs.push(r??);
            }
        }
        Ok(jobs)
    }

    /// Fetches a single generation job by ID.
    pub fn get_job(&self, job_id: &str) -> Result<GenerationJob, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.query_row(
            "SELECT id, project_id, target_kind, target_id, modality, provider_id, model_id,
                    prompt, status, estimated_cost_cents, actual_cost_cents, output_asset_id,
                    output_text, error_message, created_at_ms, started_at_ms, completed_at_ms
             FROM generation_jobs WHERE id = ?1",
            params![job_id],
            map_job_row,
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("generation job {job_id}")))?
    }

    /// Marks a queued or running job as cancelled.
    pub fn cancel_job(&self, job_id: &str) -> Result<GenerationJob, CoreError> {
        let completed_at_ms = unix_millis().to_string();
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let updated = conn.execute(
                "UPDATE generation_jobs
                 SET status = 'cancelled', completed_at_ms = ?2, error_message = 'Cancelled by user'
                 WHERE id = ?1 AND status IN ('queued', 'running')",
                params![job_id, completed_at_ms],
            )?;
            if updated == 0 {
                // Verify existence to return accurate error vs idempotent state.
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

    /// Durably persists, executes, and finalizes a generation job.
    pub async fn run_generation_job(
        &self,
        secrets: &SecretStore,
        req: SubmitJobRequest,
    ) -> Result<GenerationJobResult, CoreError> {
        let prompt = req.prompt.trim().to_string();
        if prompt.is_empty() {
            return Err(CoreError::InvalidInput(
                "generation prompt must not be empty".to_string(),
            ));
        }

        let (provider_id, model_id) = self.resolve_route(
            req.modality,
            req.provider_override.as_deref(),
            req.model_override.as_deref(),
        )?;
        let config = self.get_provider_config(&provider_id)?;
        if !config.enabled {
            return Err(CoreError::Provider(format!(
                "provider '{provider_id}' is currently disabled in Production Office"
            )));
        }
        let dur = req.duration_secs.unwrap_or(2.0);
        let per_item_cents =
            estimate_generation_cost_cents(&provider_id, &config.base_url, req.modality, dur);

        let stored_params = StoredJobParams {
            negative_prompt: req.negative_prompt.clone(),
            reference_asset_ids: req.reference_asset_ids.clone(),
            duration_secs: req.duration_secs,
            color_hex: req.color_hex.clone(),
        };
        let params_json = serde_json::to_string(&stored_params)?;

        // Atomically verify budget cap and insert the 'running' job inside a single
        // IMMEDIATE SQLite transaction so concurrent paid jobs cannot overspend.
        let job_id = {
            let now_ms = unix_millis();
            let now_str = now_ms.to_string();
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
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
                    prompt, params_json, status, estimated_cost_cents, created_at_ms, started_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'running', ?10, ?11, ?11)",
                params![
                    id,
                    req.project_id,
                    req.target_kind,
                    req.target_id,
                    req.modality.as_str(),
                    provider_id,
                    model_id,
                    prompt,
                    params_json,
                    i64::from(per_item_cents),
                    now_str,
                ],
            )?;
            tx.commit()?;
            id
        };

        let ref_images = self.resolve_reference_images(&req.reference_asset_ids)?;
        let api_key = if provider_id == "demo" {
            None
        } else {
            let secrets_clone = secrets.clone();
            let pid_clone = provider_id.clone();
            tokio::task::spawn_blocking(move || secrets_clone.get_secret(&pid_clone))
                .await
                .map_err(|e| CoreError::Provider(format!("secret lookup failed: {e}")))??
        };

        let provider_req = GenerationRequest {
            modality: req.modality,
            prompt: prompt.clone(),
            negative_prompt: req.negative_prompt.clone(),
            reference_images: ref_images,
            width: None,
            height: None,
            duration_secs: req.duration_secs,
            color_hex: req.color_hex.clone(),
            model_id: model_id.clone(),
        };

        let staging_dir = self.data_dir.join("staging");
        let exec_res = execute_generation(
            &provider_id,
            &config.base_url,
            api_key.as_deref(),
            &self.cas,
            &staging_dir,
            &provider_req,
        )
        .await;

        // If user cancelled the job while generation was in-flight, respect cancellation
        // and avoid importing unwanted media or overwriting status back to completed/failed.
        if self.get_job(&job_id)?.status != JobStatus::Running {
            return Ok(GenerationJobResult {
                job: self.get_job(&job_id)?,
                output_asset: None,
            });
        }

        let completed_at_ms = unix_millis().to_string();
        match exec_res {
            Ok(GeneratedOutput::Text { text, model }) => {
                let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                conn.execute(
                    "UPDATE generation_jobs
                     SET status = 'completed', model_id = ?2, actual_cost_cents = ?3,
                         output_text = ?4, error_message = NULL, completed_at_ms = ?5
                     WHERE id = ?1 AND status = 'running'",
                    params![
                        job_id,
                        model,
                        i64::from(per_item_cents),
                        text,
                        completed_at_ms
                    ],
                )?;
                drop(conn);
                Ok(GenerationJobResult {
                    job: self.get_job(&job_id)?,
                    output_asset: None,
                })
            }
            Ok(GeneratedOutput::MediaBytes {
                bytes,
                filename,
                mime_type: _,
                model,
            }) => {
                let ext = std::path::Path::new(&filename)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("bin");
                let staging_file = next_staging_path(&self.data_dir, "genout", ext);
                let write_res = fs::write(&staging_file, &bytes);
                let provenance = serde_json::json!({
                    "job_id": job_id,
                    "provider_id": provider_id,
                    "model_id": model,
                    "modality": req.modality.as_str(),
                    "prompt": prompt,
                })
                .to_string();
                let asset_res = write_res.map_err(CoreError::Io).and_then(|()| {
                    self.import_media_file_as(
                        &staging_file,
                        &filename,
                        req.project_id.as_deref(),
                        "generated",
                        &provenance,
                    )
                });
                let _ = fs::remove_file(&staging_file);

                match asset_res {
                    Ok(asset) => {
                        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                        let updated = conn.execute(
                            "UPDATE generation_jobs
                             SET status = 'completed', model_id = ?2, actual_cost_cents = ?3,
                                 output_asset_id = ?4, error_message = NULL, completed_at_ms = ?5
                             WHERE id = ?1 AND status = 'running'",
                            params![
                                job_id,
                                model,
                                i64::from(per_item_cents),
                                asset.id,
                                completed_at_ms
                            ],
                        )?;
                        drop(conn);
                        Ok(GenerationJobResult {
                            job: self.get_job(&job_id)?,
                            output_asset: if updated > 0 { Some(asset) } else { None },
                        })
                    }
                    Err(err) => {
                        let safe_err = sanitize_error_message(&err.to_string(), api_key.as_deref());
                        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                        conn.execute(
                            "UPDATE generation_jobs
                             SET status = 'failed', actual_cost_cents = 0,
                                 error_message = ?2, completed_at_ms = ?3
                             WHERE id = ?1 AND status = 'running'",
                            params![job_id, safe_err, completed_at_ms],
                        )?;
                        drop(conn);
                        Ok(GenerationJobResult {
                            job: self.get_job(&job_id)?,
                            output_asset: None,
                        })
                    }
                }
            }
            Err(err) => {
                let safe_err = sanitize_error_message(&err.to_string(), api_key.as_deref());
                let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                conn.execute(
                    "UPDATE generation_jobs
                     SET status = 'failed', actual_cost_cents = 0,
                         error_message = ?2, completed_at_ms = ?3
                     WHERE id = ?1 AND status = 'running'",
                    params![job_id, safe_err, completed_at_ms],
                )?;
                drop(conn);
                Ok(GenerationJobResult {
                    job: self.get_job(&job_id)?,
                    output_asset: None,
                })
            }
        }
    }

    /// Re-submits a failed or cancelled job as a fresh durable job record.
    pub async fn retry_job(
        &self,
        secrets: &SecretStore,
        job_id: &str,
        confirm_paid: bool,
    ) -> Result<GenerationJobResult, CoreError> {
        let (job, params_json): (GenerationJob, String) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let row = conn
                .query_row(
                    "SELECT id, project_id, target_kind, target_id, modality, provider_id, model_id,
                            prompt, status, estimated_cost_cents, actual_cost_cents, output_asset_id,
                            output_text, error_message, created_at_ms, started_at_ms, completed_at_ms,
                            params_json
                     FROM generation_jobs WHERE id = ?1",
                    params![job_id],
                    |r| Ok((map_job_row(r)?, r.get::<_, String>(17)?)),
                )
                .optional()?
                .ok_or_else(|| CoreError::NotFound(format!("generation job {job_id}")))?;
            (row.0?, row.1)
        };

        let parsed_params: StoredJobParams = serde_json::from_str(&params_json).unwrap_or_default();
        self.run_generation_job(
            secrets,
            SubmitJobRequest {
                project_id: job.project_id,
                target_kind: job.target_kind,
                target_id: job.target_id,
                modality: job.modality,
                prompt: job.prompt,
                negative_prompt: parsed_params.negative_prompt,
                reference_asset_ids: parsed_params.reference_asset_ids,
                provider_override: Some(job.provider_id),
                model_override: Some(job.model_id),
                duration_secs: parsed_params.duration_secs,
                color_hex: parsed_params.color_hex,
                confirm_paid,
            },
        )
        .await
    }

    fn resolve_route(
        &self,
        modality: Modality,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<(String, String), CoreError> {
        if let Some(prov) = provider_override.map(str::trim).filter(|s| !s.is_empty()) {
            let prov = validate_provider_id(prov)?;
            let model = model_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_model_for(prov, modality));
            return Ok((prov.to_string(), model.to_string()));
        }

        let routes = self.list_modality_routes()?;
        let route = routes
            .into_iter()
            .find(|r| r.modality == modality)
            .unwrap_or(ModalityRoute {
                modality,
                provider_id: "demo".to_string(),
                model_id: default_model_for("demo", modality).to_string(),
                updated_at_ms: String::new(),
            });
        let model = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(route.model_id);
        Ok((route.provider_id, model))
    }

    fn resolve_reference_images(
        &self,
        asset_ids: &[String],
    ) -> Result<Vec<ReferenceImageInput>, CoreError> {
        if asset_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut refs = Vec::new();
        for id in asset_ids.iter().take(6) {
            let found: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT blob_sha256, mime_type, kind FROM media_assets WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((sha256, mime_type, kind)) = found
                && kind == "image"
            {
                refs.push(ReferenceImageInput { sha256, mime_type });
            }
        }
        Ok(refs)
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

    let total_spent: i64 = conn.query_row(
        "SELECT COALESCE(SUM(actual_cost_cents), 0) FROM generation_jobs WHERE status = 'completed'",
        [],
        |r| r.get(0),
    )?;
    let pending_est: i64 = conn.query_row(
        "SELECT COALESCE(SUM(estimated_cost_cents), 0) FROM generation_jobs WHERE status IN ('queued', 'running')",
        [],
        |r| r.get(0),
    )?;
    let completed_jobs: i64 = conn.query_row(
        "SELECT COUNT(*) FROM generation_jobs WHERE status = 'completed'",
        [],
        |r| r.get(0),
    )?;
    let failed_jobs: i64 = conn.query_row(
        "SELECT COUNT(*) FROM generation_jobs WHERE status = 'failed'",
        [],
        |r| r.get(0),
    )?;
    let active_jobs: i64 = conn.query_row(
        "SELECT COUNT(*) FROM generation_jobs WHERE status IN ('queued', 'running')",
        [],
        |r| r.get(0),
    )?;

    let total_spent_cents = u32::try_from(total_spent.max(0)).unwrap_or(u32::MAX);
    let pending_estimated_cents = u32::try_from(pending_est.max(0)).unwrap_or(u32::MAX);
    let remaining_cents = limit_cents
        .saturating_sub(total_spent_cents)
        .saturating_sub(pending_estimated_cents);

    Ok(BudgetSummary {
        limit_cents,
        total_spent_cents,
        pending_estimated_cents,
        remaining_cents,
        completed_jobs: u32::try_from(completed_jobs.max(0)).unwrap_or(u32::MAX),
        failed_jobs: u32::try_from(failed_jobs.max(0)).unwrap_or(u32::MAX),
        active_jobs: u32::try_from(active_jobs.max(0)).unwrap_or(u32::MAX),
    })
}

fn sanitize_error_message(msg: &str, secret: Option<&str>) -> String {
    let mut cleaned = msg.to_string();
    if let Some(s) = secret.map(str::trim).filter(|s| s.len() >= 6) {
        cleaned = cleaned.replace(s, "[REDACTED]");
    }
    cleaned
}

fn map_job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<GenerationJob, CoreError>> {
    let id: String = row.get(0)?;
    let project_id: Option<String> = row.get(1)?;
    let target_kind: String = row.get(2)?;
    let target_id: Option<String> = row.get(3)?;
    let modality_str: String = row.get(4)?;
    let provider_id: String = row.get(5)?;
    let model_id: String = row.get(6)?;
    let prompt: String = row.get(7)?;
    let status_str: String = row.get(8)?;
    let estimated_cost_cents: i64 = row.get(9)?;
    let actual_cost_cents: Option<i64> = row.get(10)?;
    let output_asset_id: Option<String> = row.get(11)?;
    let output_text: Option<String> = row.get(12)?;
    let error_message: Option<String> = row.get(13)?;
    let created_at_ms: String = row.get(14)?;
    let started_at_ms: Option<String> = row.get(15)?;
    let completed_at_ms: Option<String> = row.get(16)?;

    Ok((|| {
        let modality = Modality::parse(&modality_str)?;
        let status = JobStatus::parse(&status_str)?;
        Ok(GenerationJob {
            id,
            project_id,
            target_kind,
            target_id,
            modality,
            provider_id,
            model_id,
            prompt,
            status,
            estimated_cost_cents: u32::try_from(estimated_cost_cents.max(0)).unwrap_or(u32::MAX),
            actual_cost_cents: actual_cost_cents
                .map(|v| u32::try_from(v.max(0)).unwrap_or(u32::MAX)),
            output_asset_id,
            output_text,
            error_message,
            created_at_ms,
            started_at_ms,
            completed_at_ms,
        })
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    #[test]
    fn budget_guard_enforces_free_confirm_and_cap() {
        let budget = BudgetSummary {
            limit_cents: 100,
            total_spent_cents: 20,
            pending_estimated_cents: 0,
            remaining_cents: 80,
            completed_jobs: 1,
            failed_jobs: 0,
            active_jobs: 0,
        };

        let free = evaluate_batch_budget(10, 0, &budget, 50);
        assert!(free.within_budget);
        assert!(!free.requires_confirmation);
        assert!(free.warning.is_none());

        let confirm = evaluate_batch_budget(1, 60, &budget, 50);
        assert!(confirm.within_budget);
        assert!(confirm.requires_confirmation);
        assert!(confirm.warning.is_some());

        let over = evaluate_batch_budget(2, 60, &budget, 50);
        assert!(!over.within_budget);
        assert!(over.warning.is_some());
    }

    #[tokio::test]
    async fn durable_job_lifecycle_persists_and_reconciles_crashed_jobs() {
        let dir = TempDir::new().expect("temp dir");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        let proj = store.create_project("Orbital").expect("project");

        // 1. Run a Demo image generation job -> completes & creates CAS MediaAsset
        let res = store
            .run_generation_job(
                &secrets,
                SubmitJobRequest {
                    project_id: Some(proj.id.clone()),
                    target_kind: "library".to_string(),
                    target_id: None,
                    modality: Modality::Image,
                    prompt: "Portrait of Captain Mara in 1970s amber spacesuit".to_string(),
                    negative_prompt: None,
                    reference_asset_ids: Vec::new(),
                    provider_override: Some("demo".to_string()),
                    model_override: None,
                    duration_secs: None,
                    color_hex: None,
                    confirm_paid: false,
                },
            )
            .await
            .expect("run demo image job");

        assert_eq!(res.job.status, JobStatus::Completed);
        assert!(res.output_asset.is_some());
        assert_eq!(
            res.job.output_asset_id.as_deref(),
            res.output_asset.as_ref().map(|a| a.id.as_str())
        );

        // 2. Simulate an ungracefully crashed job left in 'running' state in SQLite
        {
            let conn = store.conn.lock().expect("lock");
            conn.execute(
                "INSERT INTO generation_jobs (
                    id, project_id, target_kind, modality, provider_id, model_id,
                    prompt, params_json, status, estimated_cost_cents, created_at_ms, started_at_ms
                 ) VALUES ('job-crashed-1', ?1, 'shot', 'video', 'demo', 'demo-video-v1',
                           'Interrupted shot', '{}', 'running', 0, '1000', '1001')",
                params![proj.id],
            )
            .expect("insert crashed job");
        }
        drop(store);

        // 3. Reopening StudioStore must reconcile 'running' jobs into 'failed' (recoverable!)
        let reopened = StudioStore::open_in_dir(dir.path()).expect("reopen store");
        let crashed = reopened.get_job("job-crashed-1").expect("get crashed job");
        assert_eq!(crashed.status, JobStatus::Failed);
        assert!(
            crashed
                .error_message
                .as_deref()
                .unwrap_or("")
                .contains("restart")
        );

        // 4. Retry reconciles into a new completed job!
        let retried = reopened
            .retry_job(&secrets, "job-crashed-1", false)
            .await
            .expect("retry job");
        assert_eq!(retried.job.status, JobStatus::Completed);
        assert!(retried.output_asset.is_some());
    }

    #[tokio::test]
    async fn enforces_budget_cap_before_launching_paid_job() {
        let dir = TempDir::new().expect("temp dir");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.update_budget_limit(2).expect("set tiny 2c budget");

        // Gemini image estimates 4 cents -> blocked by 2c budget BEFORE any network call!
        let err = store
            .run_generation_job(
                &secrets,
                SubmitJobRequest {
                    project_id: None,
                    target_kind: "standalone".to_string(),
                    target_id: None,
                    modality: Modality::Image,
                    prompt: "Expensive frame".to_string(),
                    negative_prompt: None,
                    reference_asset_ids: Vec::new(),
                    provider_override: Some("gemini".to_string()),
                    model_override: None,
                    duration_secs: None,
                    color_hex: None,
                    confirm_paid: true,
                },
            )
            .await
            .expect_err("must reject over-budget job");
        assert!(matches!(err, CoreError::BudgetExceeded(_)));
    }

    #[test]
    fn upgrades_v2_database_cleanly_to_v3() {
        let dir = TempDir::new().expect("temp dir");
        let db_path = dir.path().join("studio.sqlite");
        {
            let conn = Connection::open(&db_path).expect("raw sqlite");
            conn.execute_batch(
                "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', cover_asset_id TEXT, created_at_ms TEXT NOT NULL, updated_at_ms TEXT NOT NULL DEFAULT '');
                 CREATE TABLE studio_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE media_assets (id TEXT PRIMARY KEY, project_id TEXT, blob_sha256 TEXT NOT NULL, thumbnail_sha256 TEXT, kind TEXT NOT NULL, mime_type TEXT NOT NULL, filename TEXT NOT NULL, byte_size INTEGER NOT NULL, width INTEGER, height INTEGER, duration_ms INTEGER, source TEXT NOT NULL, provenance_json TEXT NOT NULL DEFAULT '{}', created_at_ms TEXT NOT NULL);
                 INSERT INTO projects (id, name, created_at_ms) VALUES ('p1', 'V2 Film', '1000');
                 PRAGMA user_version = 2;",
            )
            .expect("seed v2");
        }
        let store = StudioStore::open_in_dir(dir.path()).expect("migrate v2->v3");
        assert_eq!(store.list_projects().expect("projects").len(), 1);
        assert_eq!(store.list_modality_routes().expect("routes").len(), 6);
        assert_eq!(
            store.get_budget_summary().expect("budget").limit_cents,
            DEFAULT_BUDGET_LIMIT_CENTS
        );
    }
}
