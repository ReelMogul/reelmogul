// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Contextual Director Bar: translates plain-language directorial notes into
//! reviewable, scoped before/after change proposals (never mutating blindly).

use serde::{Deserialize, Serialize};

use crate::direction::{DirectionScope, UpsertCreativeDirectionRequest};
use crate::error::CoreError;
use crate::production::UpdateShotRequest;
use crate::storage::StudioStore;
use crate::takes::UpdateAssemblyRequest;

/// A single atomic, reviewable change proposed by the Contextual Director Bar.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct ProposedChange {
    pub id: String,
    /// `"shot_duration"`, `"shot_lighting"`, `"shot_framing"`, `"add_reaction_shot"`,
    /// `"assembly_mix"`, `"assembly_transition"`, or `"direction_mood"`.
    pub kind: String,
    pub target_id: String,
    pub label: String,
    pub before_summary: String,
    pub after_summary: String,
    pub payload_json: String,
    /// Indicates whether applying this change marks existing shot takes stale.
    pub invalidates_takes: bool,
}

/// Complete proposal returned for user review before any mutation is applied.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct DirectorProposal {
    pub note: String,
    pub summary: String,
    pub changes: Vec<ProposedChange>,
}

/// Summary returned after applying approved Director Bar changes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct ApplyDirectorProposalResult {
    pub applied_count: u32,
    pub summary: String,
}

/// Extracts an optional positive float seconds value like `"2s"`, `"1.5 sec"`, or `"2 seconds"`.
fn extract_seconds_hint(lower: &str) -> Option<f64> {
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|t| !t.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some(num_part) = tok.strip_suffix('s')
            && let Ok(v) = num_part.parse::<f64>()
            && v > 0.0
            && v <= 15.0
        {
            return Some(v);
        }
        if let Ok(v) = tok.parse::<f64>()
            && v > 0.0
            && v <= 15.0
            && let Some(next) = tokens.get(idx + 1)
            && matches!(*next, "s" | "sec" | "secs" | "second" | "seconds")
        {
            return Some(v);
        }
    }
    None
}

impl StudioStore {
    /// Generates a reviewable `DirectorProposal` from a plain-language directorial note.
    /// Does NOT mutate any database state; the user reviews and confirms before calling
    /// `apply_director_proposal`.
    pub fn propose_director_changes(
        &self,
        project_id: &str,
        video_id: Option<&str>,
        selected_shot_id: Option<&str>,
        note: &str,
    ) -> Result<DirectorProposal, CoreError> {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "director note must not be empty".to_string(),
            ));
        }
        if trimmed.len() > 2000 {
            return Err(CoreError::InvalidInput(
                "director note exceeds 2000 character limit".to_string(),
            ));
        }

        // Resolve video & shot context
        let resolved_video_id = if let Some(vid) = video_id {
            Some(vid.to_string())
        } else {
            self.list_videos(project_id)?
                .into_iter()
                .next()
                .map(|v| v.id)
        };

        let detail = match resolved_video_id.as_deref() {
            Some(vid) => {
                let d = self.get_video_detail(vid)?;
                if d.video.project_id != project_id {
                    return Err(CoreError::InvalidInput(
                        "video does not belong to active project".to_string(),
                    ));
                }
                Some(d)
            }
            None => None,
        };

        let target_shot = detail.as_ref().and_then(|d| {
            selected_shot_id
                .and_then(|sid| d.shots.iter().find(|s| s.id == sid))
                .or_else(|| d.shots.first())
                .cloned()
        });

        let lower = trimmed.to_ascii_lowercase();
        let mut changes: Vec<ProposedChange> = Vec::new();
        let mut idx: usize = 1;
        let mut next_change_id = || {
            let cid = format!("chg-{idx}");
            idx += 1;
            cid
        };

        // 1. Shot duration timing adjustments ("hold 2s longer", "shorter", "tighter")
        if let Some(ref shot) = target_shot {
            let wants_longer = lower.contains("longer")
                || lower.contains("hold")
                || lower.contains("slower")
                || lower.contains("extend");
            let wants_shorter = lower.contains("shorter")
                || lower.contains("tighter")
                || lower.contains("faster")
                || lower.contains("trim");
            if wants_longer || wants_shorter {
                let delta_ms = extract_seconds_hint(&lower)
                    .map(|s| (s * 1000.0).round() as i64)
                    .unwrap_or(if wants_longer { 1500 } else { 750 });
                let next_ms = if wants_longer {
                    (i64::from(shot.duration_ms) + delta_ms).clamp(500, 30_000) as u32
                } else {
                    (i64::from(shot.duration_ms) - delta_ms).clamp(500, 30_000) as u32
                };
                if next_ms != shot.duration_ms {
                    changes.push(ProposedChange {
                        id: next_change_id(),
                        kind: "shot_duration".to_string(),
                        target_id: shot.id.clone(),
                        label: format!("Adjust Shot #{} timing ({})", shot.shot_number, shot.title),
                        before_summary: format!("{:.1}s", f64::from(shot.duration_ms) / 1000.0),
                        after_summary: format!("{:.1}s", f64::from(next_ms) / 1000.0),
                        payload_json: serde_json::json!({ "duration_ms": next_ms }).to_string(),
                        invalidates_takes: true,
                    });
                }
            }
        }

        // 2. Audio mix adjustments (clause-scoped so "boost music and lower dialogue" never cross-talks!)
        if let Some(ref d) = detail {
            let asm = self.get_or_create_assembly(&d.video.id)?;
            let mut next_dlg = asm.dialogue_gain_db;
            let mut next_mus = asm.music_gain_db;
            let mut next_sfx = asm.sfx_gain_db;
            let mut mix_changed = false;

            let clauses: Vec<String> = lower
                .replace(" and ", ",")
                .replace(" then ", ",")
                .split([',', ';', '.'])
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect();

            for cl in &clauses {
                if cl.contains("music") || cl.contains("score") {
                    if cl.contains("lower")
                        || cl.contains("quieter")
                        || cl.contains("duck")
                        || cl.contains("softer")
                        || cl.contains("down")
                    {
                        next_mus = (next_mus - 4.0).clamp(-40.0, 12.0);
                        mix_changed = true;
                    } else if cl.contains("louder")
                        || cl.contains("raise")
                        || cl.contains("boost")
                        || cl.contains("up")
                    {
                        next_mus = (next_mus + 3.0).clamp(-40.0, 12.0);
                        mix_changed = true;
                    }
                }
                if cl.contains("dialogue") || cl.contains("voice") || cl.contains("speech") {
                    if cl.contains("boost")
                        || cl.contains("louder")
                        || cl.contains("clearer")
                        || cl.contains("raise")
                        || cl.contains("up")
                    {
                        next_dlg = (next_dlg + 3.0).clamp(-40.0, 12.0);
                        mix_changed = true;
                    } else if cl.contains("lower") || cl.contains("quieter") || cl.contains("down")
                    {
                        next_dlg = (next_dlg - 3.0).clamp(-40.0, 12.0);
                        mix_changed = true;
                    }
                }
                if cl.contains("sfx") || cl.contains("sound effects") {
                    if cl.contains("mute") {
                        next_sfx = -36.0;
                        mix_changed = true;
                    } else if cl.contains("lower") || cl.contains("quieter") || cl.contains("down")
                    {
                        next_sfx = (next_sfx - 4.0).clamp(-40.0, 12.0);
                        mix_changed = true;
                    } else if cl.contains("boost")
                        || cl.contains("louder")
                        || cl.contains("raise")
                        || cl.contains("up")
                    {
                        next_sfx = (next_sfx + 3.0).clamp(-40.0, 12.0);
                        mix_changed = true;
                    }
                }
            }

            if mix_changed {
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "assembly_mix".to_string(),
                    target_id: d.video.id.clone(),
                    label: format!("Rebalance audio mix for {}", d.video.title),
                    before_summary: format!(
                        "Dialogue {:+.1} dB · Music {:+.1} dB · SFX {:+.1} dB",
                        asm.dialogue_gain_db, asm.music_gain_db, asm.sfx_gain_db
                    ),
                    after_summary: format!(
                        "Dialogue {:+.1} dB · Music {:+.1} dB · SFX {:+.1} dB",
                        next_dlg, next_mus, next_sfx
                    ),
                    payload_json: serde_json::json!({
                        "dialogue_gain_db": next_dlg,
                        "music_gain_db": next_mus,
                        "sfx_gain_db": next_sfx,
                    })
                    .to_string(),
                    invalidates_takes: false,
                });
            }

            // 3. Transitions (cut vs crossfade — also free re-assembly!)
            let wants_crossfade = lower.contains("crossfade") || lower.contains("dissolve");
            let wants_cut = lower.contains("hard cut")
                || lower.contains("straight cut")
                || lower.contains("sharp cut");
            if wants_crossfade || wants_cut {
                let next_kind = if wants_crossfade { "crossfade" } else { "cut" };
                let next_ms = if wants_crossfade { 400 } else { 300 };
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "assembly_transition".to_string(),
                    target_id: d.video.id.clone(),
                    label: format!("Switch edit transitions on {}", d.video.title),
                    before_summary: format!("{} ({}ms)", asm.transition_kind, asm.transition_ms),
                    after_summary: format!("{next_kind} ({next_ms}ms)"),
                    payload_json: serde_json::json!({
                        "transition_kind": next_kind,
                        "transition_ms": next_ms,
                    })
                    .to_string(),
                    invalidates_takes: false,
                });
            }
        }

        // 4. Camera / framing adjustments on selected shot
        if let Some(ref shot) = target_shot {
            let mut next_framing = shot.framing.clone();
            let mut next_motion = shot.camera_movement.clone();
            let mut cam_changed = false;

            if lower.contains("close-up")
                || lower.contains("close up")
                || lower.contains("tighter framing")
            {
                next_framing = "Close-Up".to_string();
                cam_changed = true;
            } else if lower.contains("wide shot") || lower.contains("wider") {
                next_framing = "Wide".to_string();
                cam_changed = true;
            }
            if lower.contains("dolly") || lower.contains("push in") {
                next_motion = "Slow Dolly In".to_string();
                cam_changed = true;
            } else if lower.contains("handheld") {
                next_motion = "Handheld".to_string();
                cam_changed = true;
            }

            if cam_changed {
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "shot_framing".to_string(),
                    target_id: shot.id.clone(),
                    label: format!("Reframe Shot #{} camera grammar", shot.shot_number),
                    before_summary: format!("{} · {}", shot.framing, shot.camera_movement),
                    after_summary: format!("{next_framing} · {next_motion}"),
                    payload_json: serde_json::json!({
                        "framing": next_framing,
                        "camera_movement": next_motion,
                    })
                    .to_string(),
                    invalidates_takes: true,
                });
            }
        }

        // 5. Add reaction shot
        if (lower.contains("reaction shot") || lower.contains("insert reaction"))
            && let Some(ref d) = detail
            && let Some(scene) = target_shot
                .as_ref()
                .and_then(|sh| d.scenes.iter().find(|sc| sc.id == sh.scene_id))
                .or_else(|| d.scenes.first())
        {
            changes.push(ProposedChange {
                id: next_change_id(),
                kind: "add_reaction_shot".to_string(),
                target_id: scene.id.clone(),
                label: format!("Insert Reaction Shot in Scene {}", scene.scene_number),
                before_summary: format!("{} total shots in episode", d.shots.len()),
                after_summary: format!(
                    "{} shots (+1.8s Close-Up Reaction Shot)",
                    d.shots.len() + 1
                ),
                payload_json: serde_json::json!({
                    "title": "Reaction Close-Up",
                    "description": format!("Silent beat holding on character reaction ({trimmed})"),
                    "duration_ms": 1800,
                })
                .to_string(),
                invalidates_takes: false,
            });
        }

        // 6. Lighting / mood look note
        let mood_addition = if lower.contains("suspense") || lower.contains("tense") {
            Some("Deep chiaroscuro shadows, tense single practical key light, subtle haze")
        } else if lower.contains("dramatic") || lower.contains("noir") {
            Some("High-contrast dramatic rim lighting with hard shadow falloff")
        } else if lower.contains("warm") || lower.contains("golden") {
            Some("Warm golden-hour tungsten key light with soft amber highlights")
        } else if lower.contains("cool") || lower.contains("cold") || lower.contains("bleak") {
            Some("Cool desaturated steel-blue moonlight with crisp shadow separation")
        } else {
            None
        };

        if let Some(addition) = mood_addition {
            if let Some(ref shot) = target_shot {
                let next_note = if shot.lighting_note.is_empty() {
                    addition.to_string()
                } else {
                    format!("{}; {addition}", shot.lighting_note)
                };
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "shot_lighting".to_string(),
                    target_id: shot.id.clone(),
                    label: format!("Update Shot #{} lighting mood", shot.shot_number),
                    before_summary: if shot.lighting_note.is_empty() {
                        "(inherits Creative Direction)".to_string()
                    } else {
                        shot.lighting_note.clone()
                    },
                    after_summary: next_note.clone(),
                    payload_json: serde_json::json!({ "lighting_note": next_note }).to_string(),
                    invalidates_takes: true,
                });
            } else {
                let eff = self.get_effective_direction(project_id, None, None, None)?;
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "direction_mood".to_string(),
                    target_id: project_id.to_string(),
                    label: "Update Project Creative Direction lighting".to_string(),
                    before_summary: if eff.lighting.is_empty() {
                        "(unset)".to_string()
                    } else {
                        eff.lighting
                    },
                    after_summary: addition.to_string(),
                    payload_json: serde_json::json!({ "lighting": addition }).to_string(),
                    invalidates_takes: true,
                });
            }
        }

        // Fallback if a freeform note didn't hit a structured rule: attach it safely as a scoped note
        if changes.is_empty() {
            if let Some(ref shot) = target_shot {
                let next_note = if shot.lighting_note.is_empty() {
                    trimmed.to_string()
                } else {
                    format!("{}; {trimmed}", shot.lighting_note)
                };
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "shot_lighting".to_string(),
                    target_id: shot.id.clone(),
                    label: format!("Add director note to Shot #{}", shot.shot_number),
                    before_summary: if shot.lighting_note.is_empty() {
                        "(no shot note)".to_string()
                    } else {
                        shot.lighting_note.clone()
                    },
                    after_summary: next_note.clone(),
                    payload_json: serde_json::json!({ "lighting_note": next_note }).to_string(),
                    invalidates_takes: true,
                });
            } else {
                let eff = self.get_effective_direction(project_id, None, None, None)?;
                changes.push(ProposedChange {
                    id: next_change_id(),
                    kind: "direction_mood".to_string(),
                    target_id: project_id.to_string(),
                    label: "Apply director note to Project Creative Direction".to_string(),
                    before_summary: if eff.lighting.is_empty() {
                        "(unset)".to_string()
                    } else {
                        eff.lighting
                    },
                    after_summary: trimmed.to_string(),
                    payload_json: serde_json::json!({ "lighting": trimmed }).to_string(),
                    invalidates_takes: true,
                });
            }
        }

        let summary = format!(
            "Proposed {} scoped change(s) for \"{}\"",
            changes.len(),
            trimmed
        );
        Ok(DirectorProposal {
            note: trimmed.to_string(),
            summary,
            changes,
        })
    }

    /// Applies user-approved `ProposedChange` items cleanly, validating every target
    /// belongs to `project_id` and preserving selective downstream staleness.
    pub fn apply_director_proposal(
        &self,
        project_id: &str,
        changes: &[ProposedChange],
    ) -> Result<ApplyDirectorProposalResult, CoreError> {
        if changes.is_empty() {
            return Err(CoreError::InvalidInput(
                "no proposed changes selected to apply".to_string(),
            ));
        }

        // Pre-validate every change's JSON payload, kind, and project ownership BEFORE mutating anything
        let mut parsed_changes: Vec<(&ProposedChange, serde_json::Value)> =
            Vec::with_capacity(changes.len());
        for ch in changes {
            let payload: serde_json::Value = serde_json::from_str(&ch.payload_json)?;
            match ch.kind.as_str() {
                "shot_duration" | "shot_lighting" | "shot_framing" => {
                    let _ = self.load_project_shot(project_id, &ch.target_id)?;
                }
                "add_reaction_shot" => {
                    let belongs: bool = {
                        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
                        conn.query_row(
                            "SELECT COUNT(*) FROM scenes sc
                             JOIN videos v ON v.id = sc.video_id
                             WHERE sc.id = ?1 AND v.project_id = ?2",
                            rusqlite::params![ch.target_id, project_id],
                            |r| r.get::<_, i64>(0),
                        )? > 0
                    };
                    if !belongs {
                        return Err(CoreError::InvalidInput(format!(
                            "scene {} does not belong to project {project_id}",
                            ch.target_id
                        )));
                    }
                }
                "assembly_mix" | "assembly_transition" => {
                    let detail = self.get_video_detail(&ch.target_id)?;
                    if detail.video.project_id != project_id {
                        return Err(CoreError::InvalidInput(format!(
                            "video {} does not belong to project {project_id}",
                            ch.target_id
                        )));
                    }
                }
                "direction_mood" => {
                    if ch.target_id != project_id {
                        return Err(CoreError::InvalidInput(format!(
                            "direction target {} does not match project {project_id}",
                            ch.target_id
                        )));
                    }
                    if payload.get("lighting").and_then(|v| v.as_str()).is_none() {
                        return Err(CoreError::InvalidInput(
                            "direction_mood payload requires string field 'lighting'".to_string(),
                        ));
                    }
                }
                other => {
                    return Err(CoreError::InvalidInput(format!(
                        "unsupported proposed change kind '{other}'"
                    )));
                }
            }
            parsed_changes.push((ch, payload));
        }

        let mut applied_count: u32 = 0;

        for (ch, payload) in parsed_changes {
            match ch.kind.as_str() {
                "shot_duration" => {
                    let shot = self.load_project_shot(project_id, &ch.target_id)?;
                    let duration_ms = payload
                        .get("duration_ms")
                        .and_then(|v| v.as_u64())
                        .map(|v| v.clamp(500, 30_000) as u32)
                        .unwrap_or(shot.duration_ms);
                    self.update_shot(UpdateShotRequest {
                        sync_strategy: None,
                        blocking: None,
                        shot_id: shot.id,
                        title: shot.title,
                        description: shot.description,
                        dialogue_speaker: shot.dialogue_speaker,
                        dialogue_line: shot.dialogue_line,
                        framing: shot.framing,
                        camera_movement: shot.camera_movement,
                        lens_mm: shot.lens_mm,
                        lighting_note: shot.lighting_note,
                        duration_ms,
                        linked_element_ids: shot.linked_element_ids,
                        linked_collection_ids: shot.linked_collection_ids,
                    })?;
                    applied_count += 1;
                }
                "shot_lighting" => {
                    let shot = self.load_project_shot(project_id, &ch.target_id)?;
                    let lighting_note = payload
                        .get("lighting_note")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or(shot.lighting_note);
                    self.update_shot(UpdateShotRequest {
                        sync_strategy: None,
                        blocking: None,
                        shot_id: shot.id,
                        title: shot.title,
                        description: shot.description,
                        dialogue_speaker: shot.dialogue_speaker,
                        dialogue_line: shot.dialogue_line,
                        framing: shot.framing,
                        camera_movement: shot.camera_movement,
                        lens_mm: shot.lens_mm,
                        lighting_note,
                        duration_ms: shot.duration_ms,
                        linked_element_ids: shot.linked_element_ids,
                        linked_collection_ids: shot.linked_collection_ids,
                    })?;
                    applied_count += 1;
                }
                "shot_framing" => {
                    let shot = self.load_project_shot(project_id, &ch.target_id)?;
                    let framing = payload
                        .get("framing")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or(shot.framing);
                    let camera_movement = payload
                        .get("camera_movement")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or(shot.camera_movement);
                    self.update_shot(UpdateShotRequest {
                        sync_strategy: None,
                        blocking: None,
                        shot_id: shot.id,
                        title: shot.title,
                        description: shot.description,
                        dialogue_speaker: shot.dialogue_speaker,
                        dialogue_line: shot.dialogue_line,
                        framing,
                        camera_movement,
                        lens_mm: shot.lens_mm,
                        lighting_note: shot.lighting_note,
                        duration_ms: shot.duration_ms,
                        linked_element_ids: shot.linked_element_ids,
                        linked_collection_ids: shot.linked_collection_ids,
                    })?;
                    applied_count += 1;
                }
                "add_reaction_shot" => {
                    let title = payload
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Reaction Close-Up");
                    let description = payload
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Character reaction beat");
                    let duration_ms = payload
                        .get("duration_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1800)
                        .clamp(500, 30_000) as u32;
                    self.create_shot(&ch.target_id, title, description, duration_ms)?;
                    applied_count += 1;
                }
                "assembly_mix" | "assembly_transition" => {
                    let asm = self.get_or_create_assembly(&ch.target_id)?;
                    let dialogue_gain_db = payload
                        .get("dialogue_gain_db")
                        .and_then(|v| v.as_f64())
                        .filter(|v| v.is_finite())
                        .unwrap_or(asm.dialogue_gain_db);
                    let music_gain_db = payload
                        .get("music_gain_db")
                        .and_then(|v| v.as_f64())
                        .filter(|v| v.is_finite())
                        .unwrap_or(asm.music_gain_db);
                    let sfx_gain_db = payload
                        .get("sfx_gain_db")
                        .and_then(|v| v.as_f64())
                        .filter(|v| v.is_finite())
                        .unwrap_or(asm.sfx_gain_db);
                    let transition_kind = payload
                        .get("transition_kind")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or(asm.transition_kind);
                    let transition_ms = payload
                        .get("transition_ms")
                        .and_then(|v| v.as_u64())
                        .map(|v| v.clamp(100, 1500) as u32)
                        .unwrap_or(asm.transition_ms);

                    self.update_assembly(UpdateAssemblyRequest {
                        video_id: ch.target_id.clone(),
                        transition_kind,
                        transition_ms,
                        dialogue_gain_db,
                        music_gain_db,
                        sfx_gain_db,
                        music_asset_id: asm.music_asset_id,
                        sfx_asset_id: asm.sfx_asset_id,
                    })?;
                    applied_count += 1;
                }
                "direction_mood" => {
                    let existing = self.get_creative_direction(
                        project_id,
                        DirectionScope::Project,
                        project_id,
                    )?;
                    let next_lighting = payload
                        .get("lighting")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            CoreError::InvalidInput("missing lighting string".to_string())
                        })?
                        .to_string();
                    let cur = existing.unwrap_or(crate::direction::CreativeDirection {
                        id: String::new(),
                        project_id: project_id.to_string(),
                        scope_kind: DirectionScope::Project,
                        scope_id: project_id.to_string(),
                        preset_id: None,
                        visual_style: String::new(),
                        lighting: String::new(),
                        color_palette: String::new(),
                        camera_grammar: String::new(),
                        lens_language: String::new(),
                        pacing: String::new(),
                        audio_mood: String::new(),
                        negative_prompt: String::new(),
                        revision: 0,
                        updated_at_ms: String::new(),
                    });
                    self.upsert_creative_direction(UpsertCreativeDirectionRequest {
                        project_id: project_id.to_string(),
                        scope_kind: DirectionScope::Project,
                        scope_id: project_id.to_string(),
                        preset_id: cur.preset_id,
                        visual_style: cur.visual_style,
                        lighting: next_lighting,
                        color_palette: cur.color_palette,
                        camera_grammar: cur.camera_grammar,
                        lens_language: cur.lens_language,
                        pacing: cur.pacing,
                        audio_mood: cur.audio_mood,
                        negative_prompt: cur.negative_prompt,
                    })?;
                    applied_count += 1;
                }
                _ => unreachable!(),
            }
        }

        Ok(ApplyDirectorProposalResult {
            applied_count,
            summary: format!("Applied {applied_count} directorial change(s)."),
        })
    }

    fn load_project_shot(
        &self,
        project_id: &str,
        shot_id: &str,
    ) -> Result<crate::production::Shot, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let shot = crate::production::load_shot(&conn, shot_id)?;
        let vid_proj: String = conn.query_row(
            "SELECT project_id FROM videos WHERE id = ?1",
            rusqlite::params![shot.video_id],
            |r| r.get(0),
        )?;
        if vid_proj != project_id {
            return Err(CoreError::InvalidInput(format!(
                "shot {shot_id} does not belong to project {project_id}"
            )));
        }
        Ok(shot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::production::CreateVideoRequest;
    use tempfile::TempDir;

    #[test]
    fn director_bar_proposes_and_applies_timing_mix_transition_and_mood() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Director Bar Test").expect("project");

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Ep 1".to_string(),
                synopsis: String::new(),
                script_text: "INT. BRIDGE - NIGHT\n\nConsoles glow.\n\nMARA\nHold steady."
                    .to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let shot1 = &detail.shots[0];
        let orig_ms = shot1.duration_ms;

        let proposal = store
            .propose_director_changes(
                &proj.id,
                Some(&video.id),
                Some(&shot1.id),
                "Hold this shot 2s longer, lower the music, boost dialogue, and switch to crossfade with more suspenseful lighting",
            )
            .expect("propose");
        assert!(proposal.changes.len() >= 4);
        assert!(proposal.changes.iter().any(|c| c.kind == "shot_duration"));
        assert!(proposal.changes.iter().any(|c| c.kind == "assembly_mix"));
        assert!(
            proposal
                .changes
                .iter()
                .any(|c| c.kind == "assembly_transition")
        );
        assert!(proposal.changes.iter().any(|c| c.kind == "shot_lighting"));

        // Confirm database has NOT mutated before apply!
        let before_detail = store.get_video_detail(&video.id).expect("before");
        assert_eq!(before_detail.shots[0].duration_ms, orig_ms);

        // Apply approved proposal
        let res = store
            .apply_director_proposal(&proj.id, &proposal.changes)
            .expect("apply");
        assert_eq!(res.applied_count as usize, proposal.changes.len());

        let after_detail = store.get_video_detail(&video.id).expect("after");
        assert_eq!(after_detail.shots[0].duration_ms, orig_ms + 2000);
        assert!(
            after_detail.shots[0]
                .lighting_note
                .to_ascii_lowercase()
                .contains("chiaroscuro")
        );

        let asm = store.get_or_create_assembly(&video.id).expect("asm");
        assert_eq!(asm.transition_kind, "crossfade");
        assert!(asm.music_gain_db < -14.0);
        assert!(asm.dialogue_gain_db > 0.0);
    }
}
