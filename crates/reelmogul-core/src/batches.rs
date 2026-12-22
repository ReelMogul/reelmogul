// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Render batches: storyboard stills or shot takes for a set of shots, run
//! by the engine in the background so they survive leaving the room.
//!
//! A batch keeps one model for every shot, so the film keeps one look. When
//! the provider's account can't be used (out of credits, key revoked) the
//! batch is **held**, not failed and not silently switched: finished shots
//! are kept, nothing is retried against a dead account, and the user
//! chooses to add credits and resume, finish with another connected model
//! (remaining shots only, or all of them for a consistent look), or stop.
//! A project can opt in to switching automatically next time.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ai::{self, ModelSpec, ProductionTask, ProviderFailureKind};
use crate::error::CoreError;
use crate::generation::{Modality, account_problem_words, is_account_failure, units_for};
use crate::secrets::SecretStore;
use crate::storage::{StudioStore, next_id, unix_millis};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Running,
    /// Waiting on the user: the provider's account can't be used.
    Held,
    Completed,
    Stopped,
    Failed,
}

impl BatchStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Held => "held",
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Result<Self, CoreError> {
        Ok(match raw {
            "running" => Self::Running,
            "held" => Self::Held,
            "completed" => Self::Completed,
            "stopped" => Self::Stopped,
            "failed" => Self::Failed,
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "unknown batch status: {other}"
                )));
            }
        })
    }
}

/// What the user chose for a held batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum BatchAction {
    /// Try the same model again (after adding credits or fixing the key).
    Resume,
    /// Finish the shots that are left with the offered fallback model.
    SwitchRemaining,
    /// Redo every shot with the fallback model, for one consistent look.
    SwitchAll,
    Stop,
}

/// Another connected model that can finish the batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct BatchFallback {
    pub provider_id: String,
    pub provider_name: String,
    pub model_id: String,
    pub model_name: String,
    /// Estimated cost of the shots that are left.
    pub remaining_estimate_cents: u32,
    /// Estimated cost of redoing every shot in the batch.
    pub all_estimate_cents: u32,
}

/// Why a batch is held, and the ways forward.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct BatchHold {
    pub kind: ProviderFailureKind,
    pub provider_id: String,
    pub provider_name: String,
    pub model_id: String,
    pub model_name: String,
    /// The provider's own words (redacted).
    pub message: String,
    /// Where to add credit / fix billing; empty when unknown.
    pub billing_url: String,
    pub done_count: u32,
    pub remaining_count: u32,
    /// Remaining shots on the held model.
    pub remaining_estimate_cents: u32,
    pub fallback: Option<BatchFallback>,
    pub held_at_ms: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct RenderBatch {
    pub id: String,
    pub project_id: String,
    pub video_id: String,
    pub video_title: String,
    pub task: ProductionTask,
    /// "Storyboard stills" / "Shot takes".
    pub label: String,
    pub status: BatchStatus,
    pub shot_ids: Vec<String>,
    pub done_shot_ids: Vec<String>,
    pub current_shot_id: Option<String>,
    /// The model every shot uses (pinned at start, changed only by a switch).
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub hold: Option<BatchHold>,
    /// What changed along the way (e.g. switched provider).
    pub note: Option<String>,
    pub error_message: Option<String>,
    pub created_at_ms: String,
    pub updated_at_ms: String,
}

const BATCH_COLUMNS: &str =
    "b.id, b.project_id, b.video_id, COALESCE(v.title, ''), b.task, b.status,
    b.shot_ids_json, b.done_ids_json, b.current_shot_id, b.provider_id, b.model_id, b.hold_json,
    b.note, b.error_message, b.created_at_ms, b.updated_at_ms";

fn label_for(task: ProductionTask) -> &'static str {
    match task {
        ProductionTask::StoryboardStill => "Storyboard stills",
        _ => "Shot takes",
    }
}

fn provider_name(id: &str) -> String {
    ai::providers::provider_info(id).map_or_else(|| id.to_string(), |i| i.display_name)
}

fn map_batch(row: &rusqlite::Row<'_>) -> rusqlite::Result<(RenderBatch, String, String)> {
    let task: String = row.get(4)?;
    let status: String = row.get(5)?;
    let shot_ids: String = row.get(6)?;
    let done: String = row.get(7)?;
    let hold: Option<String> = row.get(11)?;
    Ok((
        RenderBatch {
            id: row.get(0)?,
            project_id: row.get(1)?,
            video_id: row.get(2)?,
            video_title: row.get(3)?,
            task: ProductionTask::parse(&task).unwrap_or(ProductionTask::ShotTake),
            label: label_for(ProductionTask::parse(&task).unwrap_or(ProductionTask::ShotTake))
                .to_string(),
            status: BatchStatus::Running,
            shot_ids: serde_json::from_str(&shot_ids).unwrap_or_default(),
            done_shot_ids: serde_json::from_str(&done).unwrap_or_default(),
            current_shot_id: row.get(8)?,
            provider_id: row.get(9)?,
            model_id: row.get(10)?,
            hold: hold.and_then(|h| serde_json::from_str(&h).ok()),
            note: row.get(12)?,
            error_message: row.get(13)?,
            created_at_ms: row.get(14)?,
            updated_at_ms: row.get(15)?,
        },
        status,
        task,
    ))
}

/// One runner per batch: dropping the guard frees the slot.
struct RunnerGuard<'a> {
    store: &'a StudioStore,
    id: String,
}

impl<'a> RunnerGuard<'a> {
    fn claim(store: &'a StudioStore, id: &str) -> Result<Option<Self>, CoreError> {
        let mut active = store
            .active_batches
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?;
        Ok(active.insert(id.to_string()).then(|| Self {
            store,
            id: id.to_string(),
        }))
    }
}

impl Drop for RunnerGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.store.active_batches.lock() {
            active.remove(&self.id);
        }
    }
}

impl StudioStore {
    /// Starts a batch of stills or takes for `shot_ids` (in that order). The
    /// caller runs it with [`Self::run_render_batch`].
    pub fn start_render_batch(
        &self,
        secrets: &SecretStore,
        video_id: &str,
        task: ProductionTask,
        shot_ids: &[String],
        confirm_paid: bool,
    ) -> Result<RenderBatch, CoreError> {
        if !matches!(
            task,
            ProductionTask::StoryboardStill | ProductionTask::ShotTake
        ) {
            return Err(CoreError::InvalidInput(format!(
                "render batches make storyboard stills or shot takes, not {}",
                task.as_str()
            )));
        }
        let detail = self.get_video_detail(video_id)?;
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();
        for id in shot_ids {
            if !detail.shots.iter().any(|s| &s.id == id) {
                return Err(CoreError::InvalidInput(format!(
                    "shot {id} is not in this video"
                )));
            }
            if seen.insert(id.clone()) {
                ordered.push(id.clone());
            }
        }
        if ordered.is_empty() {
            return Err(CoreError::InvalidInput("no shots to render".into()));
        }
        if self
            .list_render_batches(true)?
            .iter()
            .any(|b| b.video_id == video_id && b.task == task)
        {
            return Err(CoreError::InvalidInput(format!(
                "{} for this video are already rendering or waiting on you",
                label_for(task).to_lowercase()
            )));
        }
        // Pin one model for the whole batch so every shot shares a look.
        let spec = self.route_for(secrets, task)?;
        let now_ms = unix_millis();
        let now = now_ms.to_string();
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let id = next_id(&conn, "batch", now_ms)?;
        conn.execute(
            "INSERT INTO render_batches (id, project_id, video_id, task, status, shot_ids_json,
                 provider_id, model_id, confirm_paid, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7, ?8, ?9, ?9)",
            params![
                id,
                detail.video.project_id,
                video_id,
                task.as_str(),
                serde_json::to_string(&ordered)?,
                spec.provider_id,
                spec.model_id,
                i64::from(confirm_paid),
                now
            ],
        )?;
        drop(conn);
        self.get_render_batch(&id)
    }

    pub fn get_render_batch(&self, batch_id: &str) -> Result<RenderBatch, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let row = conn
            .query_row(
                &format!(
                    "SELECT {BATCH_COLUMNS} FROM render_batches b
                     LEFT JOIN videos v ON v.id = b.video_id WHERE b.id = ?1"
                ),
                params![batch_id],
                map_batch,
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("render batch {batch_id}")))?;
        finish_row(row)
    }

    /// Running and held batches (`active_only`), or the 20 most recent.
    pub fn list_render_batches(&self, active_only: bool) -> Result<Vec<RenderBatch>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let sql = format!(
            "SELECT {BATCH_COLUMNS} FROM render_batches b
             LEFT JOIN videos v ON v.id = b.video_id {}
             ORDER BY b.rowid DESC LIMIT 20",
            if active_only {
                "WHERE b.status IN ('running', 'held')"
            } else {
                ""
            }
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map([], map_batch)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(finish_row).collect()
    }

    /// Batches that should be running but have no live runner (after a
    /// restart). Held batches wait for the user.
    pub fn list_orphaned_render_batches(&self) -> Result<Vec<String>, CoreError> {
        let active = self
            .active_batches
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?
            .clone();
        Ok(self
            .list_render_batches(true)?
            .into_iter()
            .filter(|b| b.status == BatchStatus::Running && !active.contains(&b.id))
            .map(|b| b.id)
            .collect())
    }

    fn batch_confirm_paid(&self, batch_id: &str) -> Result<bool, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        Ok(conn.query_row(
            "SELECT confirm_paid FROM render_batches WHERE id = ?1",
            params![batch_id],
            |r| r.get::<_, i64>(0),
        )? != 0)
    }

    fn update_batch(
        &self,
        batch_id: &str,
        f: impl FnOnce(&mut RenderBatch),
    ) -> Result<RenderBatch, CoreError> {
        let mut b = self.get_render_batch(batch_id)?;
        f(&mut b);
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "UPDATE render_batches SET status = ?2, done_ids_json = ?3, current_shot_id = ?4,
                 provider_id = ?5, model_id = ?6, hold_json = ?7, note = ?8, error_message = ?9,
                 updated_at_ms = ?10
             WHERE id = ?1",
            params![
                batch_id,
                b.status.as_str(),
                serde_json::to_string(&b.done_shot_ids)?,
                b.current_shot_id,
                b.provider_id,
                b.model_id,
                b.hold.as_ref().map(serde_json::to_string).transpose()?,
                b.note,
                b.error_message,
                unix_millis().to_string()
            ],
        )?;
        drop(conn);
        self.get_render_batch(batch_id)
    }

    /// Whether this project switches to the fallback model on its own when a
    /// provider can't be paid (the "don't ask again" choice).
    pub fn project_auto_switch(&self, project_id: &str) -> Result<bool, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        Ok(conn
            .query_row(
                "SELECT auto_switch FROM project_switch_policy WHERE project_id = ?1",
                params![project_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0)
            != 0)
    }

    pub fn set_project_auto_switch(&self, project_id: &str, on: bool) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO project_switch_policy (project_id, auto_switch) VALUES (?1, ?2)
             ON CONFLICT(project_id) DO UPDATE SET auto_switch = excluded.auto_switch",
            params![project_id, i64::from(on)],
        )?;
        Ok(())
    }

    /// Estimated cost of `shot_ids` on `spec`.
    fn estimate_shots(
        &self,
        spec: &ModelSpec,
        task: ProductionTask,
        video_id: &str,
        shot_ids: &[String],
    ) -> Result<u32, CoreError> {
        let detail = self.get_video_detail(video_id)?;
        let mut total = 0u32;
        for id in shot_ids {
            let Some(shot) = detail.shots.iter().find(|s| &s.id == id) else {
                continue;
            };
            let (modality, secs) = match task {
                ProductionTask::StoryboardStill => (Modality::Image, 0.0),
                _ => {
                    // A take is shot to the line as voiced, once it has been.
                    let voiced_ms = self
                        .list_shot_takes(&shot.id)?
                        .iter()
                        .find(|t| t.modality == "speech" && t.is_selected)
                        .map(|t| t.duration_ms);
                    let want_ms = crate::assembly::effective_shot_timing(
                        shot.duration_ms,
                        None,
                        voiced_ms.filter(|_| shot.sync_strategy != "joint"),
                    )
                    .duration_ms;
                    (
                        Modality::Video,
                        ((want_ms as f32) / 1000.0).clamp(1.0, 15.0),
                    )
                }
            };
            total = total.saturating_add(ai::estimate_cents(
                spec,
                units_for(spec, modality, "", secs, 0),
            ));
        }
        Ok(total)
    }

    fn remaining(b: &RenderBatch) -> Vec<String> {
        b.shot_ids
            .iter()
            .filter(|id| !b.done_shot_ids.contains(id))
            .cloned()
            .collect()
    }

    /// The best model from another usable provider that can do this batch.
    fn batch_fallback(
        &self,
        secrets: &SecretStore,
        b: &RenderBatch,
        held_provider: &str,
    ) -> Result<Option<BatchFallback>, CoreError> {
        let mut exclude = self.alerted_providers()?;
        exclude.push(held_provider.to_string());
        let Ok(spec) = self.route_excluding(secrets, b.task, &exclude) else {
            return Ok(None);
        };
        Ok(Some(BatchFallback {
            provider_name: provider_name(&spec.provider_id),
            model_name: spec.display_name.clone(),
            remaining_estimate_cents: self.estimate_shots(
                &spec,
                b.task,
                &b.video_id,
                &Self::remaining(b),
            )?,
            all_estimate_cents: self.estimate_shots(&spec, b.task, &b.video_id, &b.shot_ids)?,
            provider_id: spec.provider_id,
            model_id: spec.model_id,
        }))
    }

    fn build_hold(
        &self,
        secrets: &SecretStore,
        b: &RenderBatch,
        kind: ProviderFailureKind,
        message: &str,
    ) -> Result<BatchHold, CoreError> {
        let provider_id = b.provider_id.clone().unwrap_or_default();
        let model_id = b.model_id.clone().unwrap_or_default();
        let held_spec = self
            .route_pinned(secrets, b.task, Some((&provider_id, &model_id)))
            .ok();
        let remaining = Self::remaining(b);
        Ok(BatchHold {
            kind,
            provider_name: provider_name(&provider_id),
            model_name: held_spec
                .as_ref()
                .map_or_else(|| model_id.clone(), |s| s.display_name.clone()),
            billing_url: ai::providers::provider_info(&provider_id)
                .map(|i| i.billing_url)
                .unwrap_or_default(),
            message: message.to_string(),
            done_count: b.done_shot_ids.len() as u32,
            remaining_count: remaining.len() as u32,
            remaining_estimate_cents: match &held_spec {
                Some(s) => self.estimate_shots(s, b.task, &b.video_id, &remaining)?,
                None => 0,
            },
            fallback: self.batch_fallback(secrets, b, &provider_id)?,
            provider_id,
            model_id,
            held_at_ms: unix_millis().to_string(),
        })
    }

    /// Applies the user's choice for a held batch (Stop also stops a running
    /// one). Returns the batch; when it is `running` again the caller runs it.
    pub fn resolve_render_batch(
        &self,
        secrets: &SecretStore,
        batch_id: &str,
        action: BatchAction,
        remember: bool,
    ) -> Result<RenderBatch, CoreError> {
        let b = self.get_render_batch(batch_id)?;
        let allowed = match action {
            BatchAction::Stop => matches!(b.status, BatchStatus::Running | BatchStatus::Held),
            _ => b.status == BatchStatus::Held,
        };
        if !allowed {
            return Err(CoreError::InvalidInput(format!(
                "this batch is {}, not waiting on you",
                b.status.as_str()
            )));
        }
        match action {
            BatchAction::Stop => self.update_batch(batch_id, |b| {
                b.status = BatchStatus::Stopped;
                b.current_shot_id = None;
            }),
            BatchAction::Resume => self.update_batch(batch_id, |b| {
                b.status = BatchStatus::Running;
                b.hold = None;
            }),
            BatchAction::SwitchRemaining | BatchAction::SwitchAll => {
                let held = b.provider_id.clone().unwrap_or_default();
                let fallback = self.batch_fallback(secrets, &b, &held)?.ok_or_else(|| {
                    CoreError::InvalidInput(
                        "no other connected service can finish this batch".into(),
                    )
                })?;
                if remember {
                    self.set_project_auto_switch(&b.project_id, true)?;
                }
                let why = b
                    .hold
                    .as_ref()
                    .map_or("can't be used right now", |h| account_problem_words(h.kind));
                let redo_all = action == BatchAction::SwitchAll;
                self.update_batch(batch_id, |b| {
                    b.note = Some(switch_note(&held, why, &fallback, b, redo_all));
                    b.provider_id = Some(fallback.provider_id.clone());
                    b.model_id = Some(fallback.model_id.clone());
                    if redo_all {
                        b.done_shot_ids.clear();
                    }
                    b.status = BatchStatus::Running;
                    b.hold = None;
                })
            }
        }
    }

    /// Runs a batch until it completes, is held, stops or fails. Safe to call
    /// for a batch that already has a runner (returns at once).
    pub async fn run_render_batch(
        &self,
        secrets: &SecretStore,
        batch_id: &str,
    ) -> Result<RenderBatch, CoreError> {
        let Some(_guard) = RunnerGuard::claim(self, batch_id)? else {
            return self.get_render_batch(batch_id);
        };
        let confirm_paid = self.batch_confirm_paid(batch_id)?;
        loop {
            let b = self.get_render_batch(batch_id)?;
            if b.status != BatchStatus::Running {
                return Ok(b);
            }
            let Some(shot_id) = Self::remaining(&b).into_iter().next() else {
                return self.update_batch(batch_id, |b| {
                    b.status = BatchStatus::Completed;
                    b.current_shot_id = None;
                });
            };
            self.update_batch(batch_id, |b| b.current_shot_id = Some(shot_id.clone()))?;
            let pinned = b.provider_id.as_deref().zip(b.model_id.as_deref());
            let outcome = match b.task {
                ProductionTask::StoryboardStill => self
                    .generate_shot_still_on(secrets, &shot_id, confirm_paid, pinned)
                    .await
                    .map(|_| ()),
                _ => self
                    .generate_shot_take_on(secrets, &shot_id, "video", confirm_paid, pinned)
                    .await
                    .map(|_| ()),
            };
            // The user may have stopped the batch while this shot rendered.
            if self.get_render_batch(batch_id)?.status != BatchStatus::Running {
                return self.get_render_batch(batch_id);
            }
            match outcome {
                Ok(()) => {
                    self.update_batch(batch_id, |b| b.done_shot_ids.push(shot_id.clone()))?;
                }
                Err(CoreError::NotFound(_)) => {
                    // Shot deleted meanwhile: nothing to render.
                    self.update_batch(batch_id, |b| b.done_shot_ids.push(shot_id.clone()))?;
                }
                Err(err) => {
                    let msg = err.to_string();
                    let account = ai::failure_kind_of(&msg).filter(|k| is_account_failure(*k));
                    let Some(kind) = account else {
                        return self.update_batch(batch_id, |b| {
                            b.status = BatchStatus::Failed;
                            b.current_shot_id = None;
                            b.error_message = Some(msg.clone());
                        });
                    };
                    let b = self.get_render_batch(batch_id)?;
                    let hold = self.build_hold(secrets, &b, kind, &msg)?;
                    if hold.fallback.is_some() && self.project_auto_switch(&b.project_id)? {
                        self.update_batch(batch_id, |b| {
                            b.status = BatchStatus::Held;
                            b.hold = Some(hold);
                        })?;
                        self.resolve_render_batch(
                            secrets,
                            batch_id,
                            BatchAction::SwitchRemaining,
                            false,
                        )?;
                        continue;
                    }
                    return self.update_batch(batch_id, |b| {
                        b.status = BatchStatus::Held;
                        b.current_shot_id = None;
                        b.hold = Some(hold);
                    });
                }
            }
        }
    }
}

fn finish_row(
    (mut b, status, _task): (RenderBatch, String, String),
) -> Result<RenderBatch, CoreError> {
    b.status = BatchStatus::parse(&status)?;
    Ok(b)
}

fn switch_note(
    held_provider: &str,
    why: &str,
    to: &BatchFallback,
    b: &RenderBatch,
    redo_all: bool,
) -> String {
    let held = provider_name(held_provider);
    if redo_all {
        format!(
            "Redoing all {} shots with {} ({}) because {held} {why}.",
            b.shot_ids.len(),
            to.provider_name,
            to.model_name
        )
    } else {
        format!(
            "Finishing with {} ({}) because {held} {why}. {} earlier shot{} used {held}.",
            to.provider_name,
            to.model_name,
            b.done_shot_ids.len(),
            if b.done_shot_ids.len() == 1 { "" } else { "s" }
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};
    use crate::generation::tests::{
        anthropic_mock, b64, google_listing, interaction, media_bytes, open_store,
    };
    use crate::generation::{JobStatus, SubmitJobRequest};
    use crate::media;
    use crate::production::CreateVideoRequest;

    const OUT_OF_CREDITS: &str = "Your prepayment credits are depleted. Add credits to continue.";

    struct Rig {
        _dir: TempDir,
        store: StudioStore,
        secrets: SecretStore,
        google: MockProvider,
        openai: MockProvider,
        _anthropic: MockProvider,
        video_id: String,
        shot_ids: Vec<String>,
    }

    fn png(dir: &std::path::Path) -> Vec<u8> {
        media_bytes(dir, "s.png", |p| {
            media::generate_demo_image(p, "#f59e0b", 640, 360)
        })
    }

    fn google_still(png: &[u8]) -> MockRoute {
        MockRoute::json(
            "POST",
            "/v1beta/interactions",
            200,
            interaction(
                "int_img",
                "completed",
                json!([{"type": "image", "mime_type": "image/png", "data": b64(png)}]),
            ),
        )
    }

    fn google_broke() -> MockRoute {
        MockRoute::json(
            "POST",
            "/v1beta/interactions",
            429,
            json!({"error": {"code": 429, "message": OUT_OF_CREDITS, "status": "RESOURCE_EXHAUSTED"}}),
        )
    }

    /// Google (preferred for stills) renders `google_ok` stills, then runs
    /// out of credits. OpenAI is connected and can take over.
    async fn rig(google_ok: usize, with_openai: bool) -> Rig {
        rig_with(google_ok, None, with_openai).await
    }

    /// `broke_times`: how many requests get the 429 (`None` = all).
    async fn rig_with(google_ok: usize, broke_times: Option<usize>, with_openai: bool) -> Rig {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(&dir.path().join("studio"));
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let png = png(dir.path());
        let anthropic = anthropic_mock("A keeper hears the sea answer.").await;
        let mut routes = vec![google_listing()];
        if google_ok > 0 {
            routes.push(google_still(&png).times(google_ok));
        }
        routes.push(match broke_times {
            Some(n) => google_broke().times(n),
            None => google_broke(),
        });
        let google = MockProvider::start(routes).await;
        let openai = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"object": "list", "data": [
                    {"id": "gpt-image-2.6-sunburst", "object": "model", "owned_by": "openai"},
                    {"id": "gpt-6.2-sol", "object": "model", "owned_by": "openai"}
                ]}),
            ),
            MockRoute::json(
                "POST",
                "/v1/images/*",
                200,
                json!({"created": 1, "data": [{"b64_json": b64(&png)}], "output_format": "png"}),
            ),
        ])
        .await;
        for (id, mock) in [("anthropic", &anthropic), ("google", &google)] {
            store.set_base_url_override(id, &mock.base_url).unwrap();
        }
        store
            .set_base_url_override("openai", &format!("{}/v1", openai.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();
        store
            .connect_key(&secrets, "AIzaTestKey123456", None)
            .await
            .unwrap();
        if with_openai {
            store
                .connect_key(&secrets, "sk-proj-test-key", None)
                .await
                .unwrap();
        }
        let proj = store.create_project("Harbor").unwrap();
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nRain streaks the glass.\n\n\
                              The radar sweeps an empty scope.\n\n\
                              EXT. LIGHTHOUSE - NIGHT\n\nThe beam cuts out."
                    .into(),
            })
            .unwrap();
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .unwrap()
            .detail;
        let shot_ids: Vec<String> = detail.shots.iter().map(|s| s.id.clone()).take(3).collect();
        assert_eq!(shot_ids.len(), 3, "fixture needs three shots");
        Rig {
            _dir: dir,
            store,
            secrets,
            google,
            openai,
            _anthropic: anthropic,
            video_id: video.id,
            shot_ids,
        }
    }

    async fn run_stills(r: &Rig) -> RenderBatch {
        let b = r
            .store
            .start_render_batch(
                &r.secrets,
                &r.video_id,
                ProductionTask::StoryboardStill,
                &r.shot_ids,
                true,
            )
            .unwrap();
        assert_eq!(b.provider_id.as_deref(), Some("google"));
        r.store.run_render_batch(&r.secrets, &b.id).await.unwrap()
    }

    fn still_count(r: &Rig) -> usize {
        r.store
            .get_video_detail(&r.video_id)
            .unwrap()
            .shots
            .iter()
            .filter(|s| s.still_asset_id.is_some())
            .count()
    }

    #[tokio::test]
    async fn out_of_credits_holds_the_batch_and_never_switches_on_its_own() {
        let r = rig(2, true).await;
        let b = run_stills(&r).await;

        assert_eq!(b.status, BatchStatus::Held);
        assert_eq!(b.done_shot_ids.len(), 2, "finished shots are kept");
        assert_eq!(still_count(&r), 2);
        let hold = b.hold.expect("hold");
        assert_eq!(hold.kind, ProviderFailureKind::Billing);
        assert_eq!(hold.provider_id, "google");
        assert_eq!((hold.done_count, hold.remaining_count), (2, 1));
        assert!(hold.billing_url.starts_with("https://"));
        let fb = hold.fallback.expect("OpenAI can finish");
        assert_eq!(fb.provider_id, "openai");
        assert!(fb.all_estimate_cents >= fb.remaining_estimate_cents);
        // One failed request, no retries against an empty account, and
        // nothing was sent to OpenAI without the user's say-so.
        assert_eq!(r.google.requests_to("/v1beta/interactions").len(), 3);
        assert!(r.openai.requests_to("/v1/images").is_empty());
        let alert = r.store.provider_alert("google").unwrap().expect("alert");
        assert_eq!(alert.kind, ProviderFailureKind::Billing);
        assert_eq!(r.store.list_render_batches(true).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn finishing_with_the_fallback_renders_only_what_is_left() {
        let r = rig(2, true).await;
        let b = run_stills(&r).await;
        let b = r
            .store
            .resolve_render_batch(&r.secrets, &b.id, BatchAction::SwitchRemaining, false)
            .unwrap();
        assert_eq!(b.status, BatchStatus::Running);
        assert_eq!(b.provider_id.as_deref(), Some("openai"));
        let b = r.store.run_render_batch(&r.secrets, &b.id).await.unwrap();
        assert_eq!(b.status, BatchStatus::Completed);
        assert_eq!(r.openai.requests_to("/v1/images").len(), 1);
        assert_eq!(still_count(&r), 3);
        let note = b.note.expect("note");
        assert!(note.contains("Finishing with OpenAI"), "{note}");
        assert!(note.contains("Google is out of credits"), "{note}");
        assert!(note.contains("2 earlier shots used Google"), "{note}");
        assert!(r.store.list_render_batches(true).unwrap().is_empty());
        // Not remembered unless asked.
        assert!(!r.store.project_auto_switch(&b.project_id).unwrap());
    }

    #[tokio::test]
    async fn redo_all_reshoots_every_shot_for_one_look() {
        let r = rig(2, true).await;
        let b = run_stills(&r).await;
        r.store
            .resolve_render_batch(&r.secrets, &b.id, BatchAction::SwitchAll, false)
            .unwrap();
        let b = r.store.run_render_batch(&r.secrets, &b.id).await.unwrap();
        assert_eq!(b.status, BatchStatus::Completed);
        assert_eq!(r.openai.requests_to("/v1/images").len(), 3);
        assert!(
            b.note
                .unwrap()
                .starts_with("Redoing all 3 shots with OpenAI")
        );
    }

    #[tokio::test]
    async fn resume_tries_the_same_model_and_holds_again_if_still_empty() {
        let r = rig_with(2, Some(2), true).await;
        let b = run_stills(&r).await;
        r.store
            .resolve_render_batch(&r.secrets, &b.id, BatchAction::Resume, false)
            .unwrap();
        let b = r.store.run_render_batch(&r.secrets, &b.id).await.unwrap();
        assert_eq!(b.status, BatchStatus::Held, "still empty: held again");
        assert_eq!(r.google.requests_to("/v1beta/interactions").len(), 4);

        // Credits added: the same model finishes the batch.
        r.google.push_route(google_still(&png(r._dir.path())));
        r.store
            .resolve_render_batch(&r.secrets, &b.id, BatchAction::Resume, false)
            .unwrap();
        let b = r.store.run_render_batch(&r.secrets, &b.id).await.unwrap();
        assert_eq!(b.status, BatchStatus::Completed);
        assert_eq!(b.provider_id.as_deref(), Some("google"));
        assert!(b.note.is_none(), "no switch happened");
        assert!(r.openai.requests_to("/v1/images").is_empty());
        assert_eq!(still_count(&r), 3);
        assert!(
            r.store.provider_alert("google").unwrap().is_none(),
            "a paid success clears the alert"
        );
    }

    #[tokio::test]
    async fn remembered_choice_switches_without_asking() {
        let r = rig(2, true).await;
        let pid = r.store.list_projects().unwrap()[0].id.clone();
        r.store.set_project_auto_switch(&pid, true).unwrap();
        let b = run_stills(&r).await;
        assert_eq!(b.status, BatchStatus::Completed);
        assert!(b.hold.is_none());
        assert!(b.note.unwrap().contains("Finishing with OpenAI"));
        assert_eq!(still_count(&r), 3);
    }

    #[tokio::test]
    async fn with_nothing_to_switch_to_the_only_ways_are_resume_or_stop() {
        let r = rig(1, false).await;
        let b = run_stills(&r).await;
        assert_eq!(b.status, BatchStatus::Held);
        assert!(b.hold.as_ref().unwrap().fallback.is_none());
        assert!(
            r.store
                .resolve_render_batch(&r.secrets, &b.id, BatchAction::SwitchRemaining, false)
                .is_err()
        );
        let b = r
            .store
            .resolve_render_batch(&r.secrets, &b.id, BatchAction::Stop, false)
            .unwrap();
        assert_eq!(b.status, BatchStatus::Stopped);
        // A stopped batch can't be resumed or switched.
        assert!(
            r.store
                .resolve_render_batch(&r.secrets, &b.id, BatchAction::Resume, false)
                .is_err()
        );
        let again = r.store.run_render_batch(&r.secrets, &b.id).await.unwrap();
        assert_eq!(again.status, BatchStatus::Stopped);
        assert_eq!(still_count(&r), 1);
    }

    #[tokio::test]
    async fn one_active_batch_per_video_and_task() {
        let r = rig(0, true).await;
        let b = run_stills(&r).await;
        assert_eq!(b.status, BatchStatus::Held);
        let err = r
            .store
            .start_render_batch(
                &r.secrets,
                &r.video_id,
                ProductionTask::StoryboardStill,
                &r.shot_ids,
                true,
            )
            .unwrap_err();
        assert!(err.to_string().contains("waiting on you"), "{err}");
    }

    #[tokio::test]
    async fn interchangeable_work_falls_back_and_says_so() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(&dir.path().join("studio"));
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let anthropic = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model",
                                 "display_name": "Claude Opus 5.5"}], "has_more": false}),
            ),
            MockRoute::json(
                "POST",
                "/v1/messages",
                400,
                json!({"type": "error", "error": {"type": "invalid_request_error",
                       "message": "Your credit balance is too low to access the Anthropic API."}}),
            ),
        ])
        .await;
        let openai = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"object": "list", "data": [
                    {"id": "gpt-6.2-sol", "object": "model", "owned_by": "openai"}]}),
            ),
            MockRoute::json(
                "POST",
                "/v1/responses",
                200,
                json!({"id": "r1", "status": "completed", "model": "gpt-6.2-sol",
                       "output": [{"type": "message", "content": [
                           {"type": "output_text", "text": "A keeper hears the sea answer."}]}],
                       "usage": {"input_tokens": 10, "output_tokens": 8}}),
            ),
        ])
        .await;
        store
            .set_base_url_override("anthropic", &anthropic.base_url)
            .unwrap();
        store
            .set_base_url_override("openai", &format!("{}/v1", openai.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();
        store
            .connect_key(&secrets, "sk-proj-test-key", None)
            .await
            .unwrap();
        let req = || SubmitJobRequest::new(ProductionTask::Screenplay, "Write a logline.");

        let out = store.run_generation_job(&secrets, req()).await.unwrap();
        assert_eq!(out.job.status, JobStatus::Completed);
        assert_eq!(out.job.provider_id, "openai");
        let note = out.job.note.expect("fallback is noted on the job");
        assert!(
            note.contains("because Anthropic is out of credits"),
            "{note}"
        );
        assert_eq!(anthropic.requests_to("/v1/messages").len(), 1);
        // The failed attempt stays in the history, honestly at $0.
        let failed = store
            .list_jobs(None, 10)
            .unwrap()
            .into_iter()
            .find(|j| j.provider_id == "anthropic")
            .unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.actual_cost_cents, Some(0));

        // Next time the known-empty account is skipped without a request.
        let again = store.run_generation_job(&secrets, req()).await.unwrap();
        assert_eq!(again.job.provider_id, "openai");
        assert!(again.job.note.is_some());
        assert_eq!(anthropic.requests_to("/v1/messages").len(), 1);
        let overview = store.get_provider_overview(&secrets).unwrap();
        let a = overview
            .providers
            .iter()
            .find(|p| p.info.provider_id == "anthropic")
            .unwrap();
        assert_eq!(
            a.alert.as_ref().map(|x| x.kind),
            Some(ProviderFailureKind::Billing)
        );
    }
}
