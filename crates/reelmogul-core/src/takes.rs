// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Director's Room takes, selective take selection, timeline assembly configuration,
//! and automatic selective downstream staleness propagation.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::ai::{
    AudioIntent, Capability, DialogueLine, ModelSpec, NativeAudio, ProductionTask, SpeechLine,
};
use crate::error::CoreError;
use crate::generation::{GenerationJobResult, JobExtras, JobStatus, Modality, SubmitJobRequest};
use crate::library::CastVoice;
use crate::media::MediaKind;
use crate::production::Shot;
use crate::secrets::SecretStore;
use crate::storage::{StudioStore, next_id, unix_millis};

/// The target kind of a video take's generation job.
const VIDEO_TAKE_JOB: &str = "shot_take_video";

/// A shot whose latest video take did not come out. The film holds on the
/// shot's storyboard frame (or an earlier take), and the shot says why, so
/// nobody finds it out from the cut.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct TakeProblem {
    pub shot_id: String,
    /// The job that failed.
    pub job_id: String,
    /// The model's moderation refused the take for what it would show.
    pub refused: bool,
    /// It was refused with the cast's reference pictures, then again from
    /// the storyboard frame alone.
    pub tried_still_alone: bool,
    /// Who was asked.
    pub provider_name: String,
    pub model_id: String,
    /// What the service said, as the job recorded it.
    pub said: String,
    /// The shot has no video take at all, so the film holds on its
    /// storyboard frame. False when an earlier take is still in the cut.
    pub holds_frame: bool,
    pub at_ms: String,
}

/// A single generated or uploaded candidate take for a Shot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct Take {
    pub id: String,
    pub shot_id: String,
    pub video_id: String,
    /// `"video"`, `"speech"`, `"music"`, or `"sfx"`.
    pub modality: String,
    pub take_number: u32,
    pub asset_id: String,
    pub blob_sha256: String,
    pub thumbnail_sha256: Option<String>,
    pub mime_type: String,
    pub job_id: Option<String>,
    pub is_selected: bool,
    pub is_stale: bool,
    pub stale_reason: Option<String>,
    pub duration_ms: u32,
    pub trim_in_ms: u32,
    pub trim_out_ms: Option<u32>,
    pub notes: String,
    pub created_at_ms: String,
    /// The take's file carries an audio stream (video takes from AV models).
    #[serde(default)]
    pub has_audio: bool,
    /// `none`, `ambient` (effects/ambience) or `dialogue` (lip-synced line).
    #[serde(default = "default_audio_role")]
    pub audio_role: String,
    /// Mix the take's own audio into the cut.
    #[serde(default = "default_true")]
    pub use_take_audio: bool,
}

fn default_audio_role() -> String {
    "none".to_string()
}

const fn default_true() -> bool {
    true
}

/// Timeline assembly & audio mix configuration for a Video.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct AssemblyConfig {
    pub id: String,
    pub video_id: String,
    /// `"cut"` or `"crossfade"`.
    pub transition_kind: String,
    pub transition_ms: u32,
    pub dialogue_gain_db: f64,
    pub music_gain_db: f64,
    pub sfx_gain_db: f64,
    pub music_asset_id: Option<String>,
    pub music_blob_sha256: Option<String>,
    pub sfx_asset_id: Option<String>,
    pub sfx_blob_sha256: Option<String>,
    pub master_asset_id: Option<String>,
    pub master_blob_sha256: Option<String>,
    pub is_stale: bool,
    pub stale_reason: Option<String>,
    pub updated_at_ms: String,
}

/// Request to update a Video's Screening Room assembly settings and audio mix.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
#[serde(deny_unknown_fields)]
pub struct UpdateAssemblyRequest {
    pub video_id: String,
    pub transition_kind: String,
    pub transition_ms: u32,
    pub dialogue_gain_db: f64,
    pub music_gain_db: f64,
    pub sfx_gain_db: f64,
    pub music_asset_id: Option<String>,
    pub sfx_asset_id: Option<String>,
}

/// Combined result of generating a new Take for a Shot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct GeneratedTakeResult {
    /// `None` while the job is still running at the provider (it will be
    /// created when the job finishes, even after a restart).
    pub take: Option<Take>,
    pub job_result: GenerationJobResult,
}

/// Validates a take modality string and returns its required `MediaKind`.
pub(crate) fn expected_media_kind_for_take(modality: &str) -> Result<MediaKind, CoreError> {
    match modality {
        "video" => Ok(MediaKind::Video),
        "speech" | "music" | "sfx" => Ok(MediaKind::Audio),
        other => Err(CoreError::InvalidInput(format!(
            "unsupported take modality '{other}' (expected video, speech, music, or sfx)"
        ))),
    }
}

/// Validates transition kind.
pub(crate) fn normalize_transition_kind(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cut" => Ok("cut"),
        "crossfade" | "dissolve" => Ok("crossfade"),
        other => Err(CoreError::InvalidInput(format!(
            "unsupported transition kind '{other}' (expected cut or crossfade)"
        ))),
    }
}

impl StudioStore {
    /// Registers an existing media asset as a numbered Take on a Shot.
    ///
    /// If `auto_select` is true (or no take is currently selected for `(shot_id, modality)`),
    /// the new take becomes the selected winner and the video's assembly is flagged stale
    /// so the user knows to re-assemble (free, zero re-generation).
    pub fn create_take(
        &self,
        shot_id: &str,
        modality: &str,
        asset_id: &str,
        job_id: Option<&str>,
        notes: &str,
        auto_select: bool,
    ) -> Result<Take, CoreError> {
        self.create_take_with_audio(
            shot_id,
            modality,
            asset_id,
            job_id,
            notes,
            auto_select,
            false,
            "none",
        )
    }

    /// [`Self::create_take`] that also records the take's audio in the same
    /// transaction, so a crash can't leave a speaking take marked silent.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_take_with_audio(
        &self,
        shot_id: &str,
        modality: &str,
        asset_id: &str,
        job_id: Option<&str>,
        notes: &str,
        auto_select: bool,
        has_audio: bool,
        audio_role: &str,
    ) -> Result<Take, CoreError> {
        let expected_kind = expected_media_kind_for_take(modality)?;
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let (video_id, shot_duration_ms): (String, i64) = tx
            .query_row(
                "SELECT video_id, duration_ms FROM shots WHERE id = ?1",
                params![shot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("shot {shot_id}")))?;

        let (asset_kind_str, asset_dur_ms): (String, Option<i64>) = tx
            .query_row(
                "SELECT kind, duration_ms FROM media_assets WHERE id = ?1",
                params![asset_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("media asset {asset_id}")))?;

        let actual_kind = MediaKind::parse(&asset_kind_str)?;
        if actual_kind != expected_kind {
            return Err(CoreError::InvalidInput(format!(
                "take modality '{modality}' requires a {} asset (got {})",
                expected_kind.as_str(),
                asset_kind_str
            )));
        }

        let next_num: i64 = tx.query_row(
            "SELECT COALESCE(MAX(take_number) + 1, 1)
             FROM takes WHERE shot_id = ?1 AND modality = ?2",
            params![shot_id, modality],
            |r| r.get(0),
        )?;

        let existing_selected: i64 = tx.query_row(
            "SELECT COUNT(*) FROM takes WHERE shot_id = ?1 AND modality = ?2 AND is_selected = 1",
            params![shot_id, modality],
            |r| r.get(0),
        )?;

        let will_select = auto_select || existing_selected == 0;
        if will_select {
            tx.execute(
                "UPDATE takes SET is_selected = 0 WHERE shot_id = ?1 AND modality = ?2",
                params![shot_id, modality],
            )?;
        }

        let duration_ms = asset_dur_ms
            .filter(|&d| d >= 200)
            .unwrap_or(shot_duration_ms)
            .clamp(200, 60_000);

        let id = next_id(&tx, "take", now_ms)?;
        tx.execute(
            "INSERT INTO takes (
                id, shot_id, video_id, modality, take_number, asset_id, job_id,
                is_selected, is_stale, stale_reason, duration_ms, trim_in_ms, trim_out_ms,
                notes, created_at_ms, has_audio, audio_role
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, NULL, ?9, 0, NULL, ?10, ?11, ?12, ?13)",
            params![
                id,
                shot_id,
                video_id,
                modality,
                next_num,
                asset_id,
                job_id,
                i64::from(will_select),
                duration_ms,
                notes.trim(),
                now_str,
                i64::from(has_audio),
                audio_role,
            ],
        )?;

        if will_select {
            if modality == "video" {
                tx.execute(
                    "UPDATE shots SET is_stale = 0, stale_reason = NULL, updated_at_ms = ?2 WHERE id = ?1",
                    params![shot_id, now_str],
                )?;
            }
            mark_video_assembly_stale(
                &tx,
                &video_id,
                "New take selected — re-assemble master cut (free)",
                &now_str,
            )?;
        }

        let take = load_take(&tx, &id)?;
        tx.commit()?;
        Ok(take)
    }

    /// Lists all Takes belonging to a Video, ordered by shot, modality, and take number.
    pub fn list_video_takes(&self, video_id: &str) -> Result<Vec<Take>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT t.id
             FROM takes t
             JOIN shots s ON s.id = t.shot_id
             WHERE t.video_id = ?1
             ORDER BY s.shot_number ASC, t.modality ASC, t.take_number ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![video_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(load_take(&conn, &id)?);
        }
        Ok(out)
    }

    /// The shots of a video whose latest video take did not come out, in
    /// shot order. A shot leaves the list when a take is shot, uploaded or
    /// finishes after the failure.
    pub fn list_take_problems(&self, video_id: &str) -> Result<Vec<TakeProblem>, CoreError> {
        // Each shot's most recent video take job.
        let latest: Vec<(String, String)> = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let mut stmt = conn.prepare(
                "SELECT s.id,
                        (SELECT j.id FROM generation_jobs j
                         WHERE j.target_kind = ?2 AND j.target_id = s.id
                         ORDER BY j.rowid DESC LIMIT 1)
                 FROM shots s
                 WHERE s.video_id = ?1
                 ORDER BY s.shot_number ASC",
            )?;
            stmt.query_map(params![video_id, VIDEO_TAKE_JOB], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter_map(|(shot, job)| Some((shot, job?)))
            .collect()
        };
        let mut out = Vec::new();
        for (shot_id, job_id) in latest {
            let job = self.get_job(&job_id)?;
            if job.status != JobStatus::Failed {
                continue;
            }
            let failed_at = job
                .completed_at_ms
                .as_deref()
                .unwrap_or(&job.created_at_ms)
                .parse::<i64>()
                .unwrap_or(0);
            let (since, selected): (i64, i64) = {
                let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                conn.query_row(
                    "SELECT COALESCE(SUM(CAST(created_at_ms AS INTEGER) >= ?2), 0),
                            COALESCE(SUM(is_selected), 0)
                     FROM takes WHERE shot_id = ?1 AND modality = 'video'",
                    params![shot_id, failed_at],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
            };
            if since > 0 {
                continue;
            }
            let refused = job.failure_kind == Some(crate::ai::ProviderFailureKind::Safety);
            out.push(TakeProblem {
                shot_id,
                refused,
                tried_still_alone: refused
                    && job
                        .note
                        .as_deref()
                        .is_some_and(|n| n.contains(crate::generation::SHOT_FROM_THE_STILL_ALONE)),
                provider_name: crate::generation::provider_name(&job.provider_id),
                model_id: job.model_id,
                said: job.error_message.unwrap_or_default(),
                holds_frame: selected == 0,
                at_ms: job.completed_at_ms.unwrap_or(job.created_at_ms),
                job_id: job.id,
            });
        }
        Ok(out)
    }

    /// Lists all Takes belonging to a single Shot.
    pub fn list_shot_takes(&self, shot_id: &str) -> Result<Vec<Take>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id FROM takes WHERE shot_id = ?1 ORDER BY modality ASC, take_number ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![shot_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(load_take(&conn, &id)?);
        }
        Ok(out)
    }

    /// Atomically stars a Take as the winning take for its `(shot_id, modality)`.
    /// Marks ONLY the parent video's assembly stale so all other shots' takes remain fresh.
    pub fn select_take(&self, take_id: &str) -> Result<Take, CoreError> {
        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let (shot_id, video_id, modality): (String, String, String) = tx
            .query_row(
                "SELECT shot_id, video_id, modality FROM takes WHERE id = ?1",
                params![take_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("take {take_id}")))?;

        tx.execute(
            "UPDATE takes SET is_selected = 0 WHERE shot_id = ?1 AND modality = ?2",
            params![shot_id, modality],
        )?;
        tx.execute(
            "UPDATE takes SET is_selected = 1 WHERE id = ?1",
            params![take_id],
        )?;
        mark_video_assembly_stale(
            &tx,
            &video_id,
            "Selected take changed — re-assemble master cut (free)",
            &now_str,
        )?;

        let take = load_take(&tx, take_id)?;
        tx.commit()?;
        Ok(take)
    }

    /// Updates trim in/out markers or director notes on a Take, marking only the video's assembly stale.
    pub fn update_take_trim(
        &self,
        take_id: &str,
        trim_in_ms: u32,
        trim_out_ms: Option<u32>,
        notes: &str,
    ) -> Result<Take, CoreError> {
        if let Some(out) = trim_out_ms
            && out < trim_in_ms.saturating_add(200)
        {
            return Err(CoreError::InvalidInput(
                "trim_out_ms must be at least 200ms after trim_in_ms".to_string(),
            ));
        }

        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let (video_id, duration_ms, is_selected): (String, i64, i64) = tx
            .query_row(
                "SELECT video_id, duration_ms, is_selected FROM takes WHERE id = ?1",
                params![take_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("take {take_id}")))?;

        let max_dur = u32::try_from(duration_ms.max(200)).unwrap_or(60_000);
        let safe_in = trim_in_ms.min(max_dur.saturating_sub(200));
        let safe_out = trim_out_ms.map(|o| o.clamp(safe_in.saturating_add(200), max_dur));

        tx.execute(
            "UPDATE takes SET trim_in_ms = ?2, trim_out_ms = ?3, notes = ?4 WHERE id = ?1",
            params![
                take_id,
                i64::from(safe_in),
                safe_out.map(i64::from),
                notes.trim(),
            ],
        )?;
        if is_selected != 0 {
            mark_video_assembly_stale(
                &tx,
                &video_id,
                "Take trim adjusted — re-assemble master cut (free)",
                &now_str,
            )?;
        }

        let take = load_take(&tx, take_id)?;
        tx.commit()?;
        Ok(take)
    }

    /// Loads or initializes the Screening Room `AssemblyConfig` for a Video.
    pub fn get_or_create_assembly(&self, video_id: &str) -> Result<AssemblyConfig, CoreError> {
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let video_exists: bool = tx
            .query_row(
                "SELECT 1 FROM videos WHERE id = ?1",
                params![video_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !video_exists {
            return Err(CoreError::NotFound(format!("video {video_id}")));
        }

        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM assemblies WHERE video_id = ?1",
                params![video_id],
                |r| r.get(0),
            )
            .optional()?;

        if existing_id.is_none() {
            let id = next_id(&tx, "asm", now_ms)?;
            tx.execute(
                "INSERT INTO assemblies (id, video_id, updated_at_ms) VALUES (?1, ?2, ?3)",
                params![id, video_id, now_str],
            )?;
        }

        let cfg = load_assembly(&tx, video_id)?;
        tx.commit()?;
        Ok(cfg)
    }

    /// Updates Screening Room transition settings, audio mix gains, and background music/SFX tracks.
    pub fn update_assembly(&self, req: UpdateAssemblyRequest) -> Result<AssemblyConfig, CoreError> {
        let transition_kind = normalize_transition_kind(&req.transition_kind)?;
        if !req.dialogue_gain_db.is_finite()
            || !req.music_gain_db.is_finite()
            || !req.sfx_gain_db.is_finite()
        {
            return Err(CoreError::InvalidInput(
                "audio mix dB gains must be finite numbers".to_string(),
            ));
        }
        let transition_ms = req.transition_ms.clamp(100, 1500);
        let dialogue_gain_db = req.dialogue_gain_db.clamp(-40.0, 12.0);
        let music_gain_db = req.music_gain_db.clamp(-40.0, 12.0);
        let sfx_gain_db = req.sfx_gain_db.clamp(-40.0, 12.0);
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let video_exists: bool = tx
            .query_row(
                "SELECT 1 FROM videos WHERE id = ?1",
                params![req.video_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !video_exists {
            return Err(CoreError::NotFound(format!("video {}", req.video_id)));
        }

        for (label, maybe_asset) in [
            ("music", req.music_asset_id.as_deref()),
            ("sfx", req.sfx_asset_id.as_deref()),
        ] {
            if let Some(aid) = maybe_asset {
                let kind: Option<String> = tx
                    .query_row(
                        "SELECT kind FROM media_assets WHERE id = ?1",
                        params![aid],
                        |r| r.get(0),
                    )
                    .optional()?;
                match kind.as_deref() {
                    Some("audio") => {}
                    Some(other) => {
                        return Err(CoreError::InvalidInput(format!(
                            "{label} track must be an audio asset (got {other})"
                        )));
                    }
                    None => {
                        return Err(CoreError::NotFound(format!("media asset {aid}")));
                    }
                }
            }
        }

        let id = next_id(&tx, "asm", now_ms)?;
        tx.execute(
            "INSERT INTO assemblies (
                id, video_id, transition_kind, transition_ms,
                dialogue_gain_db, music_gain_db, sfx_gain_db,
                music_asset_id, sfx_asset_id, is_stale, stale_reason, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, NULL, ?10)
             ON CONFLICT(video_id) DO UPDATE SET
                transition_kind = excluded.transition_kind,
                transition_ms = excluded.transition_ms,
                dialogue_gain_db = excluded.dialogue_gain_db,
                music_gain_db = excluded.music_gain_db,
                sfx_gain_db = excluded.sfx_gain_db,
                music_asset_id = excluded.music_asset_id,
                sfx_asset_id = excluded.sfx_asset_id,
                is_stale = CASE WHEN assemblies.master_asset_id IS NOT NULL THEN 1 ELSE 0 END,
                stale_reason = CASE WHEN assemblies.master_asset_id IS NOT NULL
                    THEN 'Mix or transition updated — re-assemble master cut (free)' ELSE NULL END,
                updated_at_ms = excluded.updated_at_ms",
            params![
                id,
                req.video_id,
                transition_kind,
                i64::from(transition_ms),
                dialogue_gain_db,
                music_gain_db,
                sfx_gain_db,
                req.music_asset_id,
                req.sfx_asset_id,
                now_str,
            ],
        )?;

        let cfg = load_assembly(&tx, &req.video_id)?;
        tx.commit()?;
        Ok(cfg)
    }

    /// Generates a new `"video"` or `"speech"` Take for a Shot through the
    /// durable job engine. Video takes open on the shot's storyboard still,
    /// carry locked cast/location references, and follow the shot's sync
    /// strategy (joint: the clip speaks the line lip-synced; split: ambience
    /// only, and the line is voiced in the cast voice first if it has not
    /// been, so the take can be shot to its length). The take is
    /// created by the job finalizer, so work resumed after a restart lands
    /// the same way.
    pub async fn generate_shot_take(
        &self,
        secrets: &SecretStore,
        shot_id: &str,
        modality: &str,
        confirm_paid: bool,
    ) -> Result<GeneratedTakeResult, CoreError> {
        self.generate_shot_take_on(secrets, shot_id, modality, confirm_paid, None)
            .await
    }

    /// [`Self::generate_shot_take`] on a pinned `(provider, model)` (render
    /// batches keep one model for the whole batch).
    pub async fn generate_shot_take_on(
        &self,
        secrets: &SecretStore,
        shot_id: &str,
        modality: &str,
        confirm_paid: bool,
        pinned: Option<(&str, &str)>,
    ) -> Result<GeneratedTakeResult, CoreError> {
        let gen_modality = match modality {
            "video" => Modality::Video,
            "speech" => Modality::Speech,
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "generate_shot_take supports 'video' or 'speech' (got '{other}')"
                )));
            }
        };
        let ctx = self.shot_generation_context(shot_id)?;
        let shot = &ctx.shot;
        let mut extras = JobExtras {
            references: ctx.references.clone(),
            ..JobExtras::default()
        };

        // Speech only: a model chosen because the routed one lacks the cast
        // voice; generated on as if pinned.
        let mut switched: Option<(String, String)> = None;
        let (task, prompt, duration_secs, target_kind) = match gen_modality {
            Modality::Video => {
                let spec = self.route_pinned(secrets, ProductionTask::ShotTake, pinned)?;
                let plan = plan_shot_sync(shot, &spec)?;
                let voice = if plan.joint {
                    self.cast_voice_for(&ctx.project_id, &shot.dialogue_speaker, None)?
                } else {
                    CastVoice::default()
                };
                extras.start_frame_asset_id = shot.still_asset_id.clone();
                extras.audio = if plan.joint {
                    AudioIntent::Dialogue {
                        lines: vec![DialogueLine {
                            speaker: clean_speaker(&shot.dialogue_speaker),
                            text: shot.dialogue_line.trim().to_string(),
                            voice_description: voice.description,
                            delivery: shot.delivery.trim().to_string(),
                        }],
                        ambience: ctx.audio_mood.clone(),
                    }
                } else if spec.native_audio != NativeAudio::None {
                    AudioIntent::Ambient {
                        description: ctx.audio_mood.clone(),
                    }
                } else {
                    AudioIntent::Silent
                };
                extras.audio_role =
                    Some(if plan.joint { "dialogue" } else { "ambient" }.to_string());
                // The line is voiced first, in the cast voice, and the take
                // is shot long enough to cover it as spoken (the cut runs the
                // line plus its handles), not the word-count guess.
                let voiced_ms = if plan.joint {
                    None
                } else {
                    self.voiced_line_ms(secrets, shot, confirm_paid).await?
                };
                let want_ms =
                    crate::assembly::effective_shot_timing(shot.duration_ms, None, voiced_ms)
                        .duration_ms;
                let secs = ((want_ms as f32) / 1000.0).clamp(1.0, 15.0);
                (
                    ProductionTask::ShotTake,
                    ctx.visual_prompt.clone(),
                    Some(secs),
                    VIDEO_TAKE_JOB,
                )
            }
            _ => {
                let speaker = clean_speaker(&shot.dialogue_speaker);
                let text = if shot.dialogue_line.trim().is_empty() {
                    format!("{}. {}", shot.title.trim(), shot.description.trim())
                } else {
                    shot.dialogue_line.trim().to_string()
                };
                let spec = self.route_pinned(secrets, ProductionTask::Dialogue, pinned)?;
                let mut voice = self.cast_voice_for(
                    &ctx.project_id,
                    &shot.dialogue_speaker,
                    Some((&spec.provider_id, &spec.model_id)),
                )?;
                let mut speaking = spec.clone();
                if pinned.is_none()
                    && let Some((alt, alt_voice)) = self.model_offering_cast_voice(
                        secrets,
                        &ctx.project_id,
                        &shot.dialogue_speaker,
                        &spec,
                        &voice,
                    )?
                {
                    extras.note = Some(format!(
                        "Spoke with {} because {} doesn't offer {}'s cast voice {}.",
                        alt.display_name,
                        spec.display_name,
                        speaker,
                        alt_voice.voice_id.as_deref().unwrap_or_default()
                    ));
                    switched = Some((alt.provider_id.clone(), alt.model_id.clone()));
                    voice = alt_voice;
                    speaking = alt;
                }
                // A cast voice the model cannot speak is an error, never
                // another voice: that is how two characters came to share one.
                match voice.voice_id.as_deref() {
                    Some(id)
                        if !speaking.constraints.voices.is_empty()
                            && !speaking.offers_voice(id) =>
                    {
                        return Err(CoreError::InvalidInput(format!(
                            "{speaker}'s cast voice \"{id}\" isn't offered by {}. Pick a voice \
                             for that model on {speaker}'s Voice in the Library, or route \
                             dialogue to a model that offers it.",
                            speaking.display_name
                        )));
                    }
                    // Cast, but on other models only: the model's own first
                    // voice is nobody's choice.
                    None if voice.is_cast => {
                        return Err(CoreError::InvalidInput(format!(
                            "{speaker} has a cast voice, but none picked for {}. Pick one for \
                             that model on {speaker}'s Voice in the Library, or route dialogue \
                             to a model {speaker} is cast on.",
                            speaking.display_name
                        )));
                    }
                    _ => {}
                }
                extras.references.clear();
                extras.speech_lines = vec![SpeechLine {
                    speaker,
                    text: text.clone(),
                    voice_id: voice.voice_id,
                    style: speech_style(&voice.description, &shot.delivery),
                }];
                let secs = ((shot.duration_ms as f32) / 1000.0).clamp(1.0, 15.0);
                (
                    ProductionTask::Dialogue,
                    text,
                    Some(secs),
                    "shot_take_speech",
                )
            }
        };

        let job_result = self
            .run_job_with(
                secrets,
                SubmitJobRequest {
                    project_id: Some(ctx.project_id.clone()),
                    task: Some(task),
                    target_kind: target_kind.to_string(),
                    target_id: Some(shot.id.clone()),
                    modality: gen_modality,
                    prompt,
                    negative_prompt: ctx.negative_prompt.clone(),
                    reference_asset_ids: Vec::new(),
                    provider_override: pinned
                        .map(|(p, _)| p.to_string())
                        .or_else(|| switched.as_ref().map(|(p, _)| p.clone())),
                    model_override: pinned
                        .map(|(_, m)| m.to_string())
                        .or_else(|| switched.as_ref().map(|(_, m)| m.clone())),
                    duration_secs,
                    color_hex: None,
                    confirm_paid,
                },
                extras,
            )
            .await?;

        let take = self.take_for_job(&job_result.job.id)?;
        if take.is_none() && job_result.job.status != JobStatus::Running {
            return Err(crate::generation::job_failure(
                job_result.job.error_message.as_deref(),
                "take generation produced no media",
            ));
        }
        Ok(GeneratedTakeResult { take, job_result })
    }

    /// How long the shot's line runs as voiced, voicing it now if it has not
    /// been (or the line changed since). `None` for a shot with no line, and
    /// when no speech service is connected: the picture is still shot.
    async fn voiced_line_ms(
        &self,
        secrets: &SecretStore,
        shot: &Shot,
        confirm_paid: bool,
    ) -> Result<Option<u32>, CoreError> {
        if shot.dialogue_line.trim().is_empty() {
            return Ok(None);
        }
        let voiced = self
            .list_shot_takes(&shot.id)?
            .into_iter()
            .find(|t| t.modality == "speech" && t.is_selected && !t.is_stale);
        if let Some(take) = voiced {
            return Ok(Some(take.duration_ms));
        }
        let spoken =
            Box::pin(self.generate_shot_take_on(secrets, &shot.id, "speech", confirm_paid, None))
                .await;
        match spoken {
            Ok(r) => Ok(r.take.map(|t| t.duration_ms)),
            Err(e)
                if crate::ai::failure_kind_of(&e.to_string())
                    == Some(crate::ai::ProviderFailureKind::NotConnected) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// When `routed` cannot speak in the speaker's cast voice (it lists its
    /// voices and the cast one is not among them, or the speaker is cast on
    /// other models only), the best connected Dialogue model that offers the
    /// voice cast for it, preferring `routed`'s provider. Returns the model
    /// and the speaker's voice for it; `None` keeps `routed`.
    fn model_offering_cast_voice(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        speaker: &str,
        routed: &ModelSpec,
        voice: &CastVoice,
    ) -> Result<Option<(ModelSpec, CastVoice)>, CoreError> {
        let offers = |spec: &ModelSpec, id: &str| spec.offers_voice(id);
        let routed_can_speak = match voice.voice_id.as_deref() {
            Some(id) => routed.constraints.voices.is_empty() || offers(routed, id),
            // Not cast anywhere: the routed model speaks as it comes.
            None => !voice.is_cast,
        };
        if routed_can_speak {
            return Ok(None);
        }
        let mut best: Option<((bool, u32), ModelSpec, CastVoice)> = None;
        for spec in self.connected_models(secrets)? {
            let fit = crate::ai::evaluate_fit(&spec, ProductionTask::Dialogue);
            if !fit.qualifies {
                continue;
            }
            let cast = self.cast_voice_for(
                project_id,
                speaker,
                Some((&spec.provider_id, &spec.model_id)),
            )?;
            if !cast.voice_id.as_deref().is_some_and(|id| offers(&spec, id)) {
                continue;
            }
            let rank = (spec.provider_id == routed.provider_id, fit.score);
            if best.as_ref().is_none_or(|(r, _, _)| rank > *r) {
                best = Some((rank, spec, cast));
            }
        }
        Ok(best.map(|(_, spec, cast)| (spec, cast)))
    }

    /// Generates a `"music"` or `"sfx"` track and attaches it to the Video's
    /// Assembly (attachment happens in the job finalizer).
    pub async fn generate_video_audio_track(
        &self,
        secrets: &SecretStore,
        video_id: &str,
        modality: &str,
        prompt: &str,
        confirm_paid: bool,
    ) -> Result<(AssemblyConfig, GenerationJobResult), CoreError> {
        let (gen_modality, task) = match modality {
            "music" => (Modality::Music, ProductionTask::Score),
            "sfx" => (Modality::Sfx, ProductionTask::Sound),
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "generate_video_audio_track supports 'music' or 'sfx' (got '{other}')"
                )));
            }
        };

        let detail = self.get_video_detail(video_id)?;
        let eff =
            self.get_effective_direction(&detail.video.project_id, Some(video_id), None, None)?;
        let total_ms: u64 = detail
            .shots
            .iter()
            .map(|s| u64::from(s.duration_ms))
            .sum::<u64>()
            .max(2000);
        let dur_secs = ((total_ms as f32) / 1000.0).clamp(2.0, 180.0);

        let clean_prompt = if prompt.trim().is_empty() {
            let mood = if eff.audio_mood.is_empty() {
                "cinematic, understated".to_string()
            } else {
                eff.audio_mood.clone()
            };
            if gen_modality == Modality::Music {
                format!(
                    "Instrumental film score for \"{}\", about {} seconds. Mood: {mood}. No vocals.",
                    detail.video.title,
                    dur_secs.round()
                )
            } else {
                format!(
                    "Ambient sound bed for \"{}\", about {} seconds: {mood}. No music, no speech.",
                    detail.video.title,
                    dur_secs.round()
                )
            }
        } else {
            prompt.trim().to_string()
        };

        let job_result = self
            .run_generation_job(
                secrets,
                SubmitJobRequest {
                    project_id: Some(detail.video.project_id),
                    task: Some(task),
                    target_kind: format!("assembly_{modality}"),
                    target_id: Some(video_id.to_string()),
                    modality: gen_modality,
                    prompt: clean_prompt,
                    negative_prompt: None,
                    reference_asset_ids: Vec::new(),
                    provider_override: None,
                    model_override: None,
                    duration_secs: Some(dur_secs),
                    color_hex: None,
                    confirm_paid,
                },
            )
            .await?;

        if job_result.output_asset.is_none() && job_result.job.status != JobStatus::Running {
            return Err(crate::generation::job_failure(
                job_result.job.error_message.as_deref(),
                "audio track generation produced no asset",
            ));
        }
        let cfg = self.get_or_create_assembly(video_id)?;
        Ok((cfg, job_result))
    }

    /// Generates a storyboard still for a shot (set by the job finalizer).
    pub async fn generate_shot_still(
        &self,
        secrets: &SecretStore,
        shot_id: &str,
        confirm_paid: bool,
    ) -> Result<GenerationJobResult, CoreError> {
        self.generate_shot_still_on(secrets, shot_id, confirm_paid, None)
            .await
    }

    /// [`Self::generate_shot_still`] on a pinned `(provider, model)`.
    pub async fn generate_shot_still_on(
        &self,
        secrets: &SecretStore,
        shot_id: &str,
        confirm_paid: bool,
        pinned: Option<(&str, &str)>,
    ) -> Result<GenerationJobResult, CoreError> {
        let ctx = self.shot_generation_context(shot_id)?;
        let result = self
            .run_job_with(
                secrets,
                SubmitJobRequest {
                    project_id: Some(ctx.project_id.clone()),
                    task: Some(ProductionTask::StoryboardStill),
                    target_kind: "storyboard_still".to_string(),
                    target_id: Some(shot_id.to_string()),
                    modality: Modality::Image,
                    prompt: ctx.prompt.clone(),
                    negative_prompt: ctx.negative_prompt.clone(),
                    reference_asset_ids: Vec::new(),
                    provider_override: pinned.map(|(p, _)| p.to_string()),
                    model_override: pinned.map(|(_, m)| m.to_string()),
                    duration_secs: None,
                    color_hex: None,
                    confirm_paid,
                },
                JobExtras {
                    references: ctx.references,
                    ..JobExtras::default()
                },
            )
            .await?;
        if result.output_asset.is_none() && result.job.status != JobStatus::Running {
            return Err(crate::generation::job_failure(
                result.job.error_message.as_deref(),
                "storyboard still generation did not produce an image",
            ));
        }
        Ok(result)
    }

    /// The take a job created, if any.
    pub fn take_for_job(&self, job_id: &str) -> Result<Option<Take>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM takes WHERE job_id = ?1 ORDER BY rowid DESC LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => Ok(Some(load_take(&conn, &id)?)),
            None => Ok(None),
        }
    }

    /// Toggles whether a take's own audio is mixed into the cut.
    pub fn set_take_use_audio(&self, take_id: &str, use_audio: bool) -> Result<Take, CoreError> {
        let now_str = unix_millis().to_string();
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let video_id: String = conn
            .query_row(
                "SELECT video_id FROM takes WHERE id = ?1",
                params![take_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("take {take_id}")))?;
        conn.execute(
            "UPDATE takes SET use_take_audio = ?2 WHERE id = ?1",
            params![take_id, i64::from(use_audio)],
        )?;
        mark_video_assembly_stale(
            &conn,
            &video_id,
            "Take audio changed — re-assemble master cut (free)",
            &now_str,
        )?;
        load_take(&conn, take_id)
    }

    /// Attaches a generated music or SFX asset to a video's assembly.
    pub(crate) fn attach_assembly_track(
        &self,
        video_id: &str,
        modality: &str,
        asset_id: &str,
    ) -> Result<AssemblyConfig, CoreError> {
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let asm_id = next_id(&tx, "asm", now_ms)?;
        tx.execute(
            "INSERT OR IGNORE INTO assemblies (id, video_id, updated_at_ms) VALUES (?1, ?2, ?3)",
            params![asm_id, video_id, now_str],
        )?;
        let (column, label) = if modality == "music" {
            ("music_asset_id", "Music")
        } else {
            ("sfx_asset_id", "SFX")
        };
        tx.execute(
            &format!(
                "UPDATE assemblies
                 SET {column} = ?2,
                     is_stale = CASE WHEN master_asset_id IS NOT NULL THEN 1 ELSE 0 END,
                     stale_reason = CASE WHEN master_asset_id IS NOT NULL
                         THEN '{label} track updated — re-assemble master cut (free)' ELSE NULL END,
                     updated_at_ms = ?3
                 WHERE video_id = ?1"
            ),
            params![video_id, asset_id, now_str],
        )?;
        let cfg = load_assembly(&tx, video_id)?;
        tx.commit()?;
        Ok(cfg)
    }
}

/// Resolved audio/video sync plan for one shot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncPlan {
    /// The video model speaks the line in-picture.
    pub joint: bool,
}

/// Whether a speaker tag marks an off-screen line (`V.O.`, `O.S.`, `O.C.`).
pub fn is_off_screen_speaker(speaker: &str) -> bool {
    let up = speaker.to_ascii_uppercase().replace(' ', "");
    ["(V.O.)", "(O.S.)", "(O.C.)", "(VO)", "(OS)", "V.O.", "O.S."]
        .iter()
        .any(|t| up.contains(t))
}

/// Speaker name without screenplay extensions ("MARA (V.O.)" -> "MARA").
pub fn clean_speaker(speaker: &str) -> String {
    speaker.split('(').next().unwrap_or("").trim().to_string()
}

/// Direction for a speech model: what the voice is like, then how this
/// line is said.
pub fn speech_style(voice_description: &str, delivery: &str) -> String {
    match (voice_description.trim(), delivery.trim()) {
        (voice, "") => voice.to_string(),
        ("", how) => format!("Delivery: {how}"),
        (voice, how) => format!("{voice}. Delivery: {how}"),
    }
}

/// Decides joint vs split sync for a shot given the routed video model.
///
/// `auto` is split: the line comes from the character's cast voice, so the
/// character sounds the same in every shot. A video model that speaks
/// in-picture picks its own voice each take, so joint is used only when the
/// shot asks for it.
pub fn plan_shot_sync(shot: &Shot, spec: &ModelSpec) -> Result<SyncPlan, CoreError> {
    let can_joint = spec.has(Capability::VideoNativeAudio) && spec.has(Capability::VideoLipSync);
    let has_line = !shot.dialogue_line.trim().is_empty();
    // A line heard from off screen has no lips to sync.
    let on_screen = has_line && !is_off_screen_speaker(&shot.dialogue_speaker);
    match shot.sync_strategy.as_str() {
        "joint" if !can_joint => Err(CoreError::InvalidInput(format!(
            "{} can't speak dialogue in-picture. Switch this shot to split sync or route video to a model with lip-synced audio.",
            spec.display_name
        ))),
        "joint" => Ok(SyncPlan { joint: on_screen }),
        _ => Ok(SyncPlan { joint: false }),
    }
}

/// Marks a video's assembly stale if it already has a master export.
pub(crate) fn mark_video_assembly_stale(
    conn: &Connection,
    video_id: &str,
    reason: &str,
    now_str: &str,
) -> Result<(), CoreError> {
    conn.execute(
        "UPDATE assemblies
         SET is_stale = 1, stale_reason = ?2, updated_at_ms = ?3
         WHERE video_id = ?1 AND master_asset_id IS NOT NULL",
        params![video_id, reason, now_str],
    )?;
    Ok(())
}

/// Marks ONLY a specific shot's existing takes + its parent video's assembly stale.
pub(crate) fn mark_shot_downstream_stale(
    conn: &Connection,
    shot_id: &str,
    video_id: &str,
    reason: &str,
    now_str: &str,
) -> Result<(), CoreError> {
    conn.execute(
        "UPDATE takes SET is_stale = 1, stale_reason = ?2 WHERE shot_id = ?1",
        params![shot_id, reason],
    )?;
    mark_video_assembly_stale(conn, video_id, reason, now_str)?;
    Ok(())
}

pub(crate) fn load_take(conn: &Connection, take_id: &str) -> Result<Take, CoreError> {
    struct RawTake {
        id: String,
        shot_id: String,
        video_id: String,
        modality: String,
        take_number: i64,
        asset_id: String,
        blob_sha256: String,
        thumbnail_sha256: Option<String>,
        mime_type: String,
        job_id: Option<String>,
        is_selected: i64,
        is_stale: i64,
        stale_reason: Option<String>,
        duration_ms: i64,
        trim_in_ms: i64,
        trim_out_ms: Option<i64>,
        notes: String,
        created_at_ms: String,
        has_audio: i64,
        audio_role: String,
        use_take_audio: i64,
    }

    let raw = conn
        .query_row(
            "SELECT t.id, t.shot_id, t.video_id, t.modality, t.take_number, t.asset_id,
                    m.blob_sha256, m.thumbnail_sha256, m.mime_type, t.job_id,
                    t.is_selected, t.is_stale, t.stale_reason, t.duration_ms,
                    t.trim_in_ms, t.trim_out_ms, t.notes, t.created_at_ms,
                    t.has_audio, t.audio_role, t.use_take_audio
             FROM takes t
             JOIN media_assets m ON m.id = t.asset_id
             WHERE t.id = ?1",
            params![take_id],
            |r| {
                Ok(RawTake {
                    id: r.get(0)?,
                    shot_id: r.get(1)?,
                    video_id: r.get(2)?,
                    modality: r.get(3)?,
                    take_number: r.get(4)?,
                    asset_id: r.get(5)?,
                    blob_sha256: r.get(6)?,
                    thumbnail_sha256: r.get(7)?,
                    mime_type: r.get(8)?,
                    job_id: r.get(9)?,
                    is_selected: r.get(10)?,
                    is_stale: r.get(11)?,
                    stale_reason: r.get(12)?,
                    duration_ms: r.get(13)?,
                    trim_in_ms: r.get(14)?,
                    trim_out_ms: r.get(15)?,
                    notes: r.get(16)?,
                    created_at_ms: r.get(17)?,
                    has_audio: r.get(18)?,
                    audio_role: r.get(19)?,
                    use_take_audio: r.get(20)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("take {take_id}")))?;

    Ok(Take {
        id: raw.id,
        shot_id: raw.shot_id,
        video_id: raw.video_id,
        modality: raw.modality,
        take_number: u32::try_from(raw.take_number.max(1)).unwrap_or(1),
        asset_id: raw.asset_id,
        blob_sha256: raw.blob_sha256,
        thumbnail_sha256: raw.thumbnail_sha256,
        mime_type: raw.mime_type,
        job_id: raw.job_id,
        is_selected: raw.is_selected != 0,
        is_stale: raw.is_stale != 0,
        stale_reason: raw.stale_reason,
        duration_ms: u32::try_from(raw.duration_ms.max(200)).unwrap_or(2500),
        trim_in_ms: u32::try_from(raw.trim_in_ms.max(0)).unwrap_or(0),
        trim_out_ms: raw.trim_out_ms.and_then(|v| u32::try_from(v).ok()),
        notes: raw.notes,
        created_at_ms: raw.created_at_ms,
        has_audio: raw.has_audio != 0,
        audio_role: raw.audio_role,
        use_take_audio: raw.use_take_audio != 0,
    })
}

pub(crate) fn load_assembly(
    conn: &Connection,
    video_id: &str,
) -> Result<AssemblyConfig, CoreError> {
    struct RawAsm {
        id: String,
        video_id: String,
        transition_kind: String,
        transition_ms: i64,
        dialogue_gain_db: f64,
        music_gain_db: f64,
        sfx_gain_db: f64,
        music_asset_id: Option<String>,
        music_blob_sha256: Option<String>,
        sfx_asset_id: Option<String>,
        sfx_blob_sha256: Option<String>,
        master_asset_id: Option<String>,
        master_blob_sha256: Option<String>,
        is_stale: i64,
        stale_reason: Option<String>,
        updated_at_ms: String,
    }

    let raw = conn
        .query_row(
            "SELECT a.id, a.video_id, a.transition_kind, a.transition_ms,
                    a.dialogue_gain_db, a.music_gain_db, a.sfx_gain_db,
                    a.music_asset_id, mm.blob_sha256,
                    a.sfx_asset_id, ms.blob_sha256,
                    a.master_asset_id, mv.blob_sha256,
                    a.is_stale, a.stale_reason, a.updated_at_ms
             FROM assemblies a
             LEFT JOIN media_assets mm ON mm.id = a.music_asset_id
             LEFT JOIN media_assets ms ON ms.id = a.sfx_asset_id
             LEFT JOIN media_assets mv ON mv.id = a.master_asset_id
             WHERE a.video_id = ?1",
            params![video_id],
            |r| {
                Ok(RawAsm {
                    id: r.get(0)?,
                    video_id: r.get(1)?,
                    transition_kind: r.get(2)?,
                    transition_ms: r.get(3)?,
                    dialogue_gain_db: r.get(4)?,
                    music_gain_db: r.get(5)?,
                    sfx_gain_db: r.get(6)?,
                    music_asset_id: r.get(7)?,
                    music_blob_sha256: r.get(8)?,
                    sfx_asset_id: r.get(9)?,
                    sfx_blob_sha256: r.get(10)?,
                    master_asset_id: r.get(11)?,
                    master_blob_sha256: r.get(12)?,
                    is_stale: r.get(13)?,
                    stale_reason: r.get(14)?,
                    updated_at_ms: r.get(15)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("assembly for video {video_id}")))?;

    Ok(AssemblyConfig {
        id: raw.id,
        video_id: raw.video_id,
        transition_kind: raw.transition_kind,
        transition_ms: u32::try_from(raw.transition_ms.clamp(100, 1500)).unwrap_or(300),
        dialogue_gain_db: raw.dialogue_gain_db,
        music_gain_db: raw.music_gain_db,
        sfx_gain_db: raw.sfx_gain_db,
        music_asset_id: raw.music_asset_id,
        music_blob_sha256: raw.music_blob_sha256,
        sfx_asset_id: raw.sfx_asset_id,
        sfx_blob_sha256: raw.sfx_blob_sha256,
        master_asset_id: raw.master_asset_id,
        master_blob_sha256: raw.master_blob_sha256,
        is_stale: raw.is_stale != 0,
        stale_reason: raw.stale_reason,
        updated_at_ms: raw.updated_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::production::{CreateVideoRequest, UpdateShotRequest};
    use tempfile::TempDir;

    /// Benchmark film, 2026-12-22: the video model's moderation refused shot
    /// 7 with the cast's reference pictures and again from the storyboard
    /// frame alone. The film held on the frame and nothing on the shot said
    /// why. A shot whose last take did not come out has to say so, until a
    /// take is made.
    #[test]
    fn a_shot_whose_last_take_was_refused_says_so_until_a_take_is_made() {
        use crate::ai::{ProviderFailure, ProviderFailureKind};
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let project = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: project.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA pencils four letters on a tide \
                              table.\n\nJONAS watches from the door.\n"
                    .into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        let shots = store.get_video_detail(&video.id).expect("detail").shots;
        assert!(shots.len() >= 2, "{}", shots.len());
        let seedance = ModelSpec::new("venice", "seedance-2-0", "Seedance 2.0");
        // A video take job for a shot that ends in `failure`.
        let fail = |shot: &Shot, failure: ProviderFailure, note: Option<&str>| -> String {
            let mut req = SubmitJobRequest::new(ProductionTask::ShotTake, "the shot".to_string());
            req.project_id = Some(project.id.clone());
            req.target_kind = VIDEO_TAKE_JOB.to_string();
            req.target_id = Some(shot.id.clone());
            req.modality = Modality::Video;
            let id = store
                .begin_ledgered_job(&req, ProductionTask::ShotTake, &seedance, 0)
                .expect("job");
            let err: CoreError = failure.into();
            store
                .finish_ledgered_job(&id, Err(&err), None)
                .expect("failed job");
            if let Some(note) = note {
                store
                    .conn
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE generation_jobs SET note = ?2 WHERE id = ?1",
                        params![id, note],
                    )
                    .unwrap();
            }
            id
        };
        let blocked = || {
            ProviderFailure::new(
                ProviderFailureKind::Safety,
                "HTTP 422: Your input was blocked by content moderation.",
            )
        };
        assert!(store.list_take_problems(&video.id).unwrap().is_empty());

        // Shot 1: refused with the references, then from the still alone.
        fail(&shots[0], blocked(), None);
        let second = fail(
            &shots[0],
            blocked(),
            Some(crate::generation::SHOT_FROM_THE_STILL_ALONE),
        );
        // Shot 2: the account ran dry. Not a refusal, but no take either.
        fail(
            &shots[1],
            ProviderFailure::new(
                ProviderFailureKind::Billing,
                "HTTP 402: Insufficient balance.",
            ),
            None,
        );
        let problems = store.list_take_problems(&video.id).expect("problems");
        assert_eq!(problems.len(), 2, "{problems:?}");
        let refused = &problems[0];
        assert_eq!(refused.shot_id, shots[0].id);
        assert_eq!(
            refused.job_id, second,
            "the latest attempt is the one reported"
        );
        assert!(refused.refused && refused.tried_still_alone);
        assert!(refused.holds_frame, "no take: the film holds on the frame");
        assert_eq!(refused.provider_name, "Venice");
        assert_eq!(refused.model_id, "seedance-2-0");
        assert!(
            refused.said.contains("blocked by content moderation"),
            "{}",
            refused.said
        );
        let broke = &problems[1];
        assert_eq!(broke.shot_id, shots[1].id);
        assert!(!broke.refused && !broke.tried_still_alone);

        // A take for shot 1 (uploaded, or shot again): it has nothing left
        // to say. Shot 2 still does.
        let clip = dir.path().join("take.mp4");
        crate::media::generate_demo_video(&clip, "#10b981", 2.0, 440).expect("demo video");
        let asset = store
            .import_media_file(&clip, Some(&project.id), "test", "{}")
            .expect("import");
        store
            .create_take(&shots[0].id, "video", &asset.id, None, "", true)
            .expect("take");
        let problems = store.list_take_problems(&video.id).expect("problems");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].shot_id, shots[1].id);

        // A later refusal of shot 1 is reported again, and says the earlier
        // take is still in the cut.
        std::thread::sleep(std::time::Duration::from_millis(5));
        fail(&shots[0], blocked(), None);
        let problems = store.list_take_problems(&video.id).expect("problems");
        assert_eq!(problems.len(), 2);
        assert!(problems[0].refused && !problems[0].tried_still_alone);
        assert!(!problems[0].holds_frame);
    }

    /// Venice lists two speech models with disjoint voices: Qwen3 (Aiden,
    /// Vivian) and Kokoro (af_bella, am_adam).
    async fn venice_with_two_tts_models(wav: Vec<u8>) -> crate::ai::mock::MockProvider {
        use serde_json::json;
        venice_with_tts_models(
            json!([
                {"id": "tts-qwen3-1-7b", "type": "tts", "model_spec": {"name": "Qwen 3 TTS 1.7B",
                    "voices": ["Aiden", "Vivian"]}},
                {"id": "tts-kokoro", "type": "tts", "model_spec": {"name": "Kokoro Text to Speech",
                    "voices": ["af_bella", "am_adam"]}}
            ]),
            wav,
        )
        .await
    }

    /// Venice with the given speech models listed.
    async fn venice_with_tts_models(
        tts: serde_json::Value,
        wav: Vec<u8>,
    ) -> crate::ai::mock::MockProvider {
        use crate::ai::mock::MockRoute;
        use serde_json::json;
        let listing = |models: serde_json::Value| {
            MockRoute::json("GET", "/api/v1/models", 200, json!({ "data": models })).times(1)
        };
        // One listing per type, in the order `verify` asks for them.
        crate::ai::mock::MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/api/v1/api_keys/rate_limits",
                200,
                json!({"data": {"accessPermitted": true}}),
            ),
            listing(json!([{"id": "qwen-3-8-27b", "type": "text",
                "model_spec": {"name": "Qwen 3.8", "capabilities": {"supportsResponseSchema": true}}}])),
            listing(json!([])),
            listing(json!([])),
            listing(json!([])),
            listing(tts),
            listing(json!([])),
            listing(json!([])),
            MockRoute::bytes("POST", "/api/v1/audio/speech", "audio/wav", wav),
        ])
        .await
    }

    /// Film-loop regression (iter-001): MARA was cast as Venice `af_bella`
    /// (a Kokoro voice) but dialogue was routed to Qwen3 TTS, which has no
    /// such voice, so the adapter fell back to its first voice and every
    /// character spoke as "Aiden". A speech take must use a model that
    /// offers the speaker's cast voice.
    #[tokio::test]
    async fn speech_take_uses_a_model_that_offers_the_cast_voice() {
        use crate::library::{CreateElementRequest, ElementKind};
        let dir = TempDir::new().expect("temp dir");
        let wav_path = dir.path().join("line.wav");
        crate::media::generate_demo_audio(&wav_path, 330, 1.0).expect("demo audio");
        let venice = venice_with_two_tts_models(std::fs::read(&wav_path).unwrap()).await;

        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .set_base_url_override("venice", &format!("{}/api/v1", venice.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");
        // The route the film loop ended up with.
        store
            .update_task_route(
                &secrets,
                ProductionTask::Dialogue,
                "venice",
                "tts-qwen3-1-7b",
            )
            .expect("route dialogue to Qwen3");

        let proj = store.create_project("Harbor Light").unwrap();
        let element = |kind, name: &str| {
            store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap()
        };
        let mara = element(ElementKind::Character, "MARA");
        let voice = element(ElementKind::Voice, "MARA voice");
        store
            .cast_character_voice(&mara.id, Some(&voice.id))
            .unwrap();
        store
            .set_voice_casting(&voice.id, "venice", "", "af_bella")
            .unwrap();

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there, Jonas.\n"
                    .into(),
            })
            .unwrap();
        let detail = store
            .analyze_and_populate_video(&video.id, false)
            .unwrap()
            .detail;
        let shot = detail
            .shots
            .iter()
            .find(|s| !s.dialogue_line.is_empty())
            .expect("dialogue shot");

        let out = store
            .generate_shot_take(&secrets, &shot.id, "speech", true)
            .await
            .expect("speech take");
        assert!(out.take.is_some(), "a speech take is created");

        let sent = venice.requests_to("/api/v1/audio/speech");
        assert_eq!(sent.len(), 1);
        let body = sent[0].json();
        assert_eq!(
            body["voice"], "af_bella",
            "MARA speaks in her cast voice: {body}"
        );
        assert_eq!(body["model"], "tts-kokoro", "{body}");
        assert_eq!(out.job_result.job.model_id, "tts-kokoro");
        let note = out.job_result.job.note.clone().unwrap_or_default();
        assert!(note.contains("af_bella"), "the switch is explained: {note}");
    }

    /// Film-loop regression (iter-001), second half: when no connected model
    /// offers a character's cast voice, the line used to be spoken in the
    /// model's first voice, so MARA and JONAS both came out as "Aiden". A
    /// cast voice that cannot be honoured is an error, never someone else's
    /// voice.
    #[tokio::test]
    async fn a_cast_voice_no_model_offers_is_an_error_not_another_voice() {
        use crate::library::{CreateElementRequest, ElementKind};
        use serde_json::json;
        let dir = TempDir::new().expect("temp dir");
        let wav_path = dir.path().join("line.wav");
        crate::media::generate_demo_audio(&wav_path, 330, 1.0).expect("demo audio");
        let venice = venice_with_tts_models(
            json!([{"id": "tts-qwen3-1-7b", "type": "tts", "model_spec": {"name": "Qwen 3 TTS 1.7B",
                "voices": ["Aiden", "Vivian"]}}]),
            std::fs::read(&wav_path).unwrap(),
        )
        .await;
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .set_base_url_override("venice", &format!("{}/api/v1", venice.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");

        let proj = store.create_project("Harbor Light").unwrap();
        let element = |kind, name: &str| {
            store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap()
        };
        for (name, voice_id) in [("MARA", "af_bella"), ("JONAS", "am_adam")] {
            let who = element(ElementKind::Character, name);
            let voice = element(ElementKind::Voice, &format!("{name} voice"));
            store
                .cast_character_voice(&who.id, Some(&voice.id))
                .unwrap();
            store
                .set_voice_casting(&voice.id, "venice", "", voice_id)
                .unwrap();
        }
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there, Jonas.\n\nJONAS\nLook again.\n"
                    .into(),
            })
            .unwrap();
        let detail = store
            .analyze_and_populate_video(&video.id, false)
            .unwrap()
            .detail;
        for shot in detail.shots.iter().filter(|s| !s.dialogue_line.is_empty()) {
            let err = store
                .generate_shot_take(&secrets, &shot.id, "speech", true)
                .await
                .expect_err("no connected model offers the cast voice")
                .to_string();
            assert!(err.contains("cast voice"), "{err}");
        }
        assert!(
            venice.requests_to("/api/v1/audio/speech").is_empty(),
            "nothing is spoken in another voice"
        );
    }

    /// A voice cast for one model is used on that model, even when the same
    /// service's other models have their own casting.
    #[tokio::test]
    async fn speech_take_uses_the_voice_cast_for_the_routed_model() {
        use crate::library::{CreateElementRequest, ElementKind};
        let dir = TempDir::new().expect("temp dir");
        let wav_path = dir.path().join("line.wav");
        crate::media::generate_demo_audio(&wav_path, 330, 1.0).expect("demo audio");
        let venice = venice_with_two_tts_models(std::fs::read(&wav_path).unwrap()).await;
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .set_base_url_override("venice", &format!("{}/api/v1", venice.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");
        store
            .update_task_route(
                &secrets,
                ProductionTask::Dialogue,
                "venice",
                "tts-qwen3-1-7b",
            )
            .expect("route dialogue to Qwen3");

        let proj = store.create_project("Harbor Light").unwrap();
        let element = |kind, name: &str| {
            store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap()
        };
        let mara = element(ElementKind::Character, "MARA");
        let voice = element(ElementKind::Voice, "MARA voice");
        store
            .cast_character_voice(&mara.id, Some(&voice.id))
            .unwrap();
        store
            .set_voice_casting(&voice.id, "venice", "tts-kokoro", "af_bella")
            .unwrap();
        let casting = store
            .set_voice_casting(&voice.id, "venice", "tts-qwen3-1-7b", "Vivian")
            .unwrap();
        assert_eq!(casting.provider_voices.len(), 2, "one voice per model");

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there, Jonas.\n"
                    .into(),
            })
            .unwrap();
        let detail = store
            .analyze_and_populate_video(&video.id, false)
            .unwrap()
            .detail;
        let shot = detail
            .shots
            .iter()
            .find(|s| !s.dialogue_line.is_empty())
            .expect("dialogue shot");
        let out = store
            .generate_shot_take(&secrets, &shot.id, "speech", true)
            .await
            .expect("speech take");
        let body = venice.requests_to("/api/v1/audio/speech")[0].json();
        assert_eq!(body["model"], "tts-qwen3-1-7b", "{body}");
        assert_eq!(body["voice"], "Vivian", "{body}");
        assert!(out.job_result.job.note.is_none(), "no switch was needed");
    }

    /// A character whose voice was picked for one speech model only is
    /// spoken on that model when dialogue is routed elsewhere. They are never
    /// given the routed model's first voice: that is how every character
    /// came to share one.
    #[tokio::test]
    async fn a_character_cast_on_another_model_is_spoken_there() {
        use crate::library::{CreateElementRequest, ElementKind};
        let dir = TempDir::new().expect("temp dir");
        let wav_path = dir.path().join("line.wav");
        crate::media::generate_demo_audio(&wav_path, 330, 1.0).expect("demo audio");
        let venice = venice_with_two_tts_models(std::fs::read(&wav_path).unwrap()).await;
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .set_base_url_override("venice", &format!("{}/api/v1", venice.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");
        store
            .update_task_route(
                &secrets,
                ProductionTask::Dialogue,
                "venice",
                "tts-qwen3-1-7b",
            )
            .expect("route dialogue to Qwen3");

        let proj = store.create_project("Harbor Light").unwrap();
        let element = |kind, name: &str| {
            store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap()
        };
        let mara = element(ElementKind::Character, "MARA");
        let voice = element(ElementKind::Voice, "MARA voice");
        store
            .cast_character_voice(&mara.id, Some(&voice.id))
            .unwrap();
        // Cast on Kokoro only; nothing picked for Qwen3.
        store
            .set_voice_casting(&voice.id, "venice", "tts-kokoro", "af_bella")
            .unwrap();
        // JONAS has no voice at all: he takes the routed model as it comes.
        element(ElementKind::Character, "JONAS");

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there, Jonas.\n\nJONAS\nLook again.\n"
                    .into(),
            })
            .unwrap();
        let detail = store
            .analyze_and_populate_video(&video.id, false)
            .unwrap()
            .detail;
        let line = |who: &str| {
            detail
                .shots
                .iter()
                .find(|s| s.dialogue_speaker.eq_ignore_ascii_case(who))
                .expect("dialogue shot")
        };
        let out = store
            .generate_shot_take(&secrets, &line("MARA").id, "speech", true)
            .await
            .expect("speech take");
        let body = venice.requests_to("/api/v1/audio/speech")[0].json();
        assert_eq!(body["model"], "tts-kokoro", "{body}");
        assert_eq!(body["voice"], "af_bella", "{body}");
        let note = out.job_result.job.note.unwrap_or_default();
        assert!(note.contains("af_bella"), "the switch is explained: {note}");

        // Held to Qwen3, where nobody picked her a voice: refused, not
        // spoken as "Aiden".
        let err = store
            .generate_shot_take_on(
                &secrets,
                &line("MARA").id,
                "speech",
                true,
                Some(("venice", "tts-qwen3-1-7b")),
            )
            .await
            .expect_err("no voice picked for this model")
            .to_string();
        assert!(err.contains("cast voice"), "{err}");
        assert_eq!(venice.requests_to("/api/v1/audio/speech").len(), 1);

        // An uncast character still speaks, on the routed model.
        store
            .generate_shot_take(&secrets, &line("JONAS").id, "speech", true)
            .await
            .expect("uncast speaker");
        let body = venice.requests_to("/api/v1/audio/speech")[1].json();
        assert_eq!(body["model"], "tts-qwen3-1-7b", "{body}");
    }

    /// A voice cast by an older version applies to every model of a service
    /// that offers it. Clearing or changing it for one model must take
    /// effect there and leave the service's other models as they were.
    #[tokio::test]
    async fn clearing_one_models_voice_works_on_a_service_wide_cast() {
        use crate::library::{CreateElementRequest, ElementKind};
        use serde_json::json;
        let dir = TempDir::new().expect("temp dir");
        let venice = venice_with_tts_models(
            json!([
                {"id": "tts-qwen3-1-7b", "type": "tts", "model_spec": {"name": "Qwen 3 TTS 1.7B",
                    "voices": ["Aiden", "Eric"]}},
                {"id": "tts-kokoro", "type": "tts", "model_spec": {"name": "Kokoro Text to Speech",
                    "voices": ["af_bella", "Eric"]}}
            ]),
            Vec::new(),
        )
        .await;
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .set_base_url_override("venice", &format!("{}/api/v1", venice.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");
        let proj = store.create_project("Harbor Light").unwrap();
        let element = |kind, name: &str| {
            store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap()
        };
        let mara = element(ElementKind::Character, "MARA");
        let voice = element(ElementKind::Voice, "MARA voice");
        store
            .cast_character_voice(&mara.id, Some(&voice.id))
            .unwrap();
        store
            .set_voice_casting(&voice.id, "venice", "", "Eric")
            .unwrap();
        let on = |model: &str| {
            store
                .cast_voice_for(&proj.id, "MARA", Some(("venice", model)))
                .unwrap()
                .voice_id
        };
        assert_eq!(on("tts-kokoro").as_deref(), Some("Eric"));

        // "Not cast" on Kokoro.
        let casting = store
            .set_voice_casting(&voice.id, "venice", "tts-kokoro", "")
            .unwrap();
        assert_eq!(on("tts-kokoro"), None, "{casting:?}");
        assert_eq!(on("tts-qwen3-1-7b").as_deref(), Some("Eric"), "{casting:?}");
        assert!(
            casting
                .provider_voices
                .iter()
                .all(|v| !v.model_id.is_empty()),
            "{casting:?}"
        );
    }

    /// An explicitly pinned speech model is never swapped for one that
    /// offers the cast voice; when it cannot speak that voice the take is
    /// refused rather than spoken in another.
    #[tokio::test]
    async fn pinned_speech_take_keeps_its_model() {
        use crate::library::{CreateElementRequest, ElementKind};
        let dir = TempDir::new().expect("temp dir");
        let wav_path = dir.path().join("line.wav");
        crate::media::generate_demo_audio(&wav_path, 330, 1.0).expect("demo audio");
        let venice = venice_with_two_tts_models(std::fs::read(&wav_path).unwrap()).await;
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store
            .set_base_url_override("venice", &format!("{}/api/v1", venice.base_url))
            .unwrap();
        store
            .connect_key(&secrets, "venice-test-key", Some("venice"))
            .await
            .expect("venice connects");

        let proj = store.create_project("Harbor Light").unwrap();
        let element = |kind, name: &str| {
            store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind,
                    name: name.into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .unwrap()
        };
        let mara = element(ElementKind::Character, "MARA");
        let voice = element(ElementKind::Voice, "MARA voice");
        store
            .cast_character_voice(&mara.id, Some(&voice.id))
            .unwrap();
        store
            .set_voice_casting(&voice.id, "venice", "", "af_bella")
            .unwrap();
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA\nNothing out there, Jonas.\n"
                    .into(),
            })
            .unwrap();
        let detail = store
            .analyze_and_populate_video(&video.id, false)
            .unwrap()
            .detail;
        let shot = detail
            .shots
            .iter()
            .find(|s| !s.dialogue_line.is_empty())
            .expect("dialogue shot");

        let pinned = Some(("venice", "tts-qwen3-1-7b"));
        let err = store
            .generate_shot_take_on(&secrets, &shot.id, "speech", true, pinned)
            .await
            .expect_err("Qwen3 has no af_bella")
            .to_string();
        assert!(err.contains("af_bella") && err.contains("Qwen 3"), "{err}");
        assert!(venice.requests_to("/api/v1/audio/speech").is_empty());

        // Cast a voice for the pinned model and it speaks, on that model.
        store
            .set_voice_casting(&voice.id, "venice", "tts-qwen3-1-7b", "Vivian")
            .unwrap();
        let out = store
            .generate_shot_take_on(&secrets, &shot.id, "speech", true, pinned)
            .await
            .expect("speech take");
        let sent = venice.requests_to("/api/v1/audio/speech");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].json()["model"], "tts-qwen3-1-7b");
        assert_eq!(sent[0].json()["voice"], "Vivian");
        assert_eq!(out.job_result.job.model_id, "tts-qwen3-1-7b");
        assert!(out.job_result.job.note.is_none());
    }

    #[test]
    fn speech_direction_is_the_voice_then_the_delivery() {
        assert_eq!(speech_style("low, warm alto", ""), "low, warm alto");
        assert_eq!(
            speech_style("", " barely a whisper "),
            "Delivery: barely a whisper"
        );
        assert_eq!(
            speech_style("low, warm alto", "barely a whisper"),
            "low, warm alto. Delivery: barely a whisper"
        );
        assert_eq!(speech_style("", ""), "");
    }

    /// Lines are voiced in the cast voice, not by the video model, so
    /// shooting a shot has to voice its line too. Otherwise "shoot all"
    /// leaves a film with no dialogue until each line is voiced by hand.
    #[tokio::test]
    async fn shooting_a_shot_voices_its_line_first() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Ep 1".to_string(),
                synopsis: String::new(),
                script_text:
                    "INT. BRIDGE - NIGHT\n\nAmber consoles glow.\n\nMARA\nHold the door.\n"
                        .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let silent = detail
            .shots
            .iter()
            .find(|s| s.dialogue_line.is_empty())
            .expect("action shot");
        let spoken = detail
            .shots
            .iter()
            .find(|s| !s.dialogue_line.is_empty())
            .expect("dialogue shot");
        let speech_takes = |shot_id: &str| -> Vec<Take> {
            store
                .list_shot_takes(shot_id)
                .unwrap()
                .into_iter()
                .filter(|t| t.modality == "speech")
                .collect()
        };

        store
            .generate_shot_take(&secrets, &silent.id, "video", false)
            .await
            .expect("action take");
        assert!(speech_takes(&silent.id).is_empty(), "nothing to voice");

        let shot = store
            .generate_shot_take(&secrets, &spoken.id, "video", false)
            .await
            .expect("dialogue take")
            .take
            .expect("take created");
        assert_eq!(shot.modality, "video");
        let voiced = speech_takes(&spoken.id);
        assert_eq!(voiced.len(), 1, "the line was voiced");
        assert!(voiced[0].is_selected);

        // A second take reuses the line already voiced.
        store
            .generate_shot_take(&secrets, &spoken.id, "video", false)
            .await
            .expect("second take");
        assert_eq!(speech_takes(&spoken.id).len(), 1);
    }

    #[tokio::test]
    async fn take_selection_and_selective_staleness_never_invalidate_untouched_shots() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store
            .create_project("Selective Staleness")
            .expect("project");

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Ep 1".to_string(),
                synopsis: String::new(),
                script_text: "INT. BRIDGE - NIGHT\n\nAmber consoles glow.\n\nMARA\nHold the door.\n\nEXT. AIRLOCK - NIGHT\n\nSteel hatch shudders.".to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        assert!(detail.shots.len() >= 2);
        let shot1 = &detail.shots[0];
        let shot2 = &detail.shots[1];

        // Generate 2 video takes for Shot 1 and 1 video take for Shot 2 (Demo $0)
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let t1a = store
            .generate_shot_take(&secrets, &shot1.id, "video", false)
            .await
            .expect("shot1 take 1")
            .take
            .expect("take created");
        let t1b = store
            .generate_shot_take(&secrets, &shot1.id, "video", false)
            .await
            .expect("shot1 take 2")
            .take
            .expect("take created");
        let t2a = store
            .generate_shot_take(&secrets, &shot2.id, "video", false)
            .await
            .expect("shot2 take 1")
            .take
            .expect("take created");

        assert_eq!(t1a.take_number, 1);
        assert_eq!(t1b.take_number, 2);
        assert!(t1b.is_selected);

        // Swap back to Take 1 on Shot 1
        let swapped = store.select_take(&t1a.id).expect("select take 1");
        assert!(swapped.is_selected);

        // Assemble master cut so assembly exists and is fresh
        let (_master, asm) = store
            .assemble_video_master(&video.id)
            .expect("assemble master");
        assert!(!asm.is_stale);
        assert!(asm.master_asset_id.is_some());

        // Now edit ONLY Shot 1's dialogue -> ONLY Shot 1's takes & assembly go stale; Shot 2 stays fresh!
        store
            .update_shot(UpdateShotRequest {
                sync_strategy: None,
                blocking: None,
                shot_id: shot1.id.clone(),
                title: shot1.title.clone(),
                description: shot1.description.clone(),
                dialogue_speaker: "Mara".to_string(),
                dialogue_line: "Seal the outer hatch immediately!".to_string(),
                framing: shot1.framing.clone(),
                camera_movement: shot1.camera_movement.clone(),
                lens_mm: shot1.lens_mm,
                lighting_note: shot1.lighting_note.clone(),
                duration_ms: shot1.duration_ms,
                linked_element_ids: shot1.linked_element_ids.clone(),
                linked_collection_ids: shot1.linked_collection_ids.clone(),
            })
            .expect("update shot 1");

        let shot1_takes = store.list_shot_takes(&shot1.id).expect("shot1 takes");
        assert!(shot1_takes.iter().all(|t| t.is_stale));
        // Shot 2 has its video take and the line voiced for it.
        let shot2_takes = store.list_shot_takes(&shot2.id).expect("shot2 takes");
        let shot2_video: Vec<&Take> = shot2_takes
            .iter()
            .filter(|t| t.modality == "video")
            .collect();
        assert_eq!(shot2_video.len(), 1);
        assert_eq!(shot2_video[0].id, t2a.id);
        assert_eq!(shot2_takes.len(), 2, "video take and voiced line");
        assert!(
            shot2_takes.iter().all(|t| !t.is_stale),
            "untouched Shot 2 takes must NOT be marked stale!"
        );

        let asm_after = store.get_or_create_assembly(&video.id).expect("assembly");
        assert!(asm_after.is_stale);

        // Verify Production Guide sees partial takes (2 of 3) + master export, then complete once all shots have takes!
        let guide = store.get_production_guide(&proj.id).expect("guide");
        assert!(
            guide
                .steps
                .iter()
                .any(|s| s.id == "shoot" && s.status != "complete" && s.summary.contains("2/"))
        );
        assert!(
            guide
                .steps
                .iter()
                .any(|s| s.id == "screen" && s.status == "complete")
        );

        for remaining in detail.shots.iter().skip(2) {
            store
                .generate_shot_take(&secrets, &remaining.id, "video", false)
                .await
                .expect("remaining shot take");
        }
        let guide2 = store.get_production_guide(&proj.id).expect("guide 2");
        assert!(
            guide2
                .steps
                .iter()
                .any(|s| s.id == "shoot" && s.status == "complete")
        );
    }
}
