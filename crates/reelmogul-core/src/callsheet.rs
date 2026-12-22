// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! The call sheet for the film in hand: for each studio need, what this
//! project asks of it, who is on it, whether that has been seen to work, and
//! the fewest connections that would close what is still open.
//!
//! Proof comes from the ledger: a need is proven when the model routed for
//! it has finished a job of that kind. A model list proves nothing, and a
//! real job proves more than a probe, so every still, take and line a film
//! makes is also its proof. [`StudioStore::test_need`] makes one small job
//! for a need nothing has exercised yet.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::CoreError;
use crate::ai::providers::ProviderKind;
use crate::ai::{self, ConnectSuggestion, Pricing, ProductionTask, StudioNeed};
use crate::generation::{GenerationJobResult, SubmitJobRequest, need_words};
use crate::secrets::SecretStore;
use crate::storage::StudioStore;

/// Whether a need has been seen to work on the model routed for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ProofState {
    /// No connected service can do it.
    Nobody,
    /// Someone is on it, and nothing has been asked of them yet.
    Untested,
    /// The last job of this kind on this model finished.
    Proven,
    /// The last job of this kind on this model failed.
    Failed,
}

/// One need on the film's call sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct NeedLine {
    pub need: StudioNeed,
    /// Whether the film in hand asks for this need at all.
    pub in_use: bool,
    /// What the film asks of it, in plain words ("11 frames to board").
    /// Empty when `in_use` is false.
    pub uses: String,
    /// The need's main task and who is routed for it (empty when nobody).
    pub task: ProductionTask,
    pub provider_id: String,
    pub model_id: String,
    pub model_name: String,
    /// What one unit costs on that model.
    pub pricing: Option<Pricing>,
    pub proof: ProofState,
    /// "Worked 12 times." or why the last job failed.
    pub proof_note: String,
}

/// Needs the film uses that nobody is on, and the fewest connections that
/// would cover them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct GapLine {
    pub needs: Vec<StudioNeed>,
    /// In the order to connect them. May not cover every need when no
    /// service that can be connected offers it.
    pub connect: Vec<ConnectSuggestion>,
}

/// The call sheet for one project (or for the studio, with no project).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct FilmCallSheet {
    pub project_id: Option<String>,
    pub lines: Vec<NeedLine>,
    pub gap: Option<GapLine>,
}

/// What a project holds, counted once.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FilmCounts {
    films: u32,
    shots: u32,
    spoken: u32,
    /// Characters the shots use who have no face yet.
    faces_to_cast: u32,
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What the film asks of `need`, or `None` when it asks nothing.
fn uses_of(need: StudioNeed, c: FilmCounts) -> Option<String> {
    if c.shots == 0 {
        return None;
    }
    Some(match need {
        StudioNeed::Writing => format!(
            "{} and {}",
            plural(c.films, "script", "scripts"),
            plural(c.films, "scene plan", "scene plans")
        ),
        StudioNeed::Images => {
            let frames = plural(c.shots, "frame to board", "frames to board");
            if c.faces_to_cast > 0 {
                format!(
                    "{frames}, {}",
                    plural(c.faces_to_cast, "face to cast", "faces to cast")
                )
            } else {
                frames
            }
        }
        StudioNeed::Video => plural(c.shots, "take to shoot", "takes to shoot"),
        StudioNeed::Voices => {
            if c.spoken == 0 {
                return None;
            }
            plural(c.spoken, "line to speak", "lines to speak")
        }
        StudioNeed::Music => plural(c.films, "score", "scores"),
        StudioNeed::Sound => format!("Effects under {}", plural(c.shots, "shot", "shots")),
        StudioNeed::Judging => format!("A review of {}", plural(c.films, "cut", "cuts")),
    })
}

impl StudioStore {
    fn film_counts(&self, project_id: &str) -> Result<FilmCounts, CoreError> {
        let (films, shots, spoken) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT COUNT(DISTINCT s.video_id), COUNT(*),
                        COALESCE(SUM(CASE WHEN TRIM(s.dialogue_line) <> '' THEN 1 ELSE 0 END), 0)
                 FROM shots s JOIN videos v ON v.id = s.video_id
                 WHERE v.project_id = ?1",
                params![project_id],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, u32>(2)?,
                    ))
                },
            )?
        };
        let faces_to_cast = self
            .cast_list(project_id)?
            .iter()
            .filter(|m| m.shot_count > 0 && !m.has_face)
            .count() as u32;
        Ok(FilmCounts {
            films,
            shots,
            spoken,
            faces_to_cast,
        })
    }

    /// The last finished job of one of `tasks` on this model, and how many
    /// have completed: `(completed, last_ok, last_error)`.
    fn proof_of(
        &self,
        provider_id: &str,
        model_id: &str,
        tasks: &[ProductionTask],
    ) -> Result<(u32, Option<bool>, String), CoreError> {
        let names: Vec<String> = tasks.iter().map(|t| format!("'{}'", t.as_str())).collect();
        let among = names.join(", ");
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let completed: u32 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM generation_jobs
                 WHERE provider_id = ?1 AND model_id = ?2 AND status = 'completed'
                   AND task IN ({among})"
            ),
            params![provider_id, model_id],
            |r| r.get(0),
        )?;
        let last: Option<(String, Option<String>)> = conn
            .query_row(
                &format!(
                    "SELECT status, error_message FROM generation_jobs
                     WHERE provider_id = ?1 AND model_id = ?2
                       AND status IN ('completed', 'failed') AND task IN ({among})
                     ORDER BY rowid DESC LIMIT 1"
                ),
                params![provider_id, model_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match last {
            None => (completed, None, String::new()),
            Some((status, error)) => (
                completed,
                Some(status == "completed"),
                error.unwrap_or_default(),
            ),
        })
    }

    /// The call sheet for `project_id`: every need, what the film asks of
    /// it, who is on it and whether that has been seen to work. With no
    /// project, the same without the film's counts.
    pub fn film_call_sheet(
        &self,
        secrets: &SecretStore,
        project_id: Option<&str>,
    ) -> Result<FilmCallSheet, CoreError> {
        let counts = match project_id {
            Some(id) => self.film_counts(id)?,
            None => FilmCounts::default(),
        };
        let routes = self.list_task_routes(secrets)?;
        let mut lines = Vec::new();
        for need in StudioNeed::ALL {
            let task = need.primary_task();
            let route = routes
                .iter()
                .find(|r| r.task == task)
                .filter(|r| !r.provider_id.is_empty());
            let uses = uses_of(need, counts);
            let tasks: Vec<ProductionTask> = ProductionTask::ALL
                .into_iter()
                .filter(|t| t.need() == need)
                .collect();
            let (proof, proof_note) = match route {
                None => (ProofState::Nobody, String::new()),
                // The offline demo answers with placeholders. That proves
                // the plumbing in a test studio and nothing in a real one.
                Some(r) if r.provider_id == "demo" && !self.demo_enabled() => (
                    ProofState::Untested,
                    "The offline demo makes placeholders only.".to_string(),
                ),
                Some(r) => match self.proof_of(&r.provider_id, &r.model_id, &tasks)? {
                    (_, None, _) => (ProofState::Untested, String::new()),
                    (n, Some(true), _) => (
                        ProofState::Proven,
                        format!("Worked {}.", plural(n, "time", "times")),
                    ),
                    (_, Some(false), why) => (ProofState::Failed, why),
                },
            };
            lines.push(NeedLine {
                need,
                in_use: uses.is_some(),
                uses: uses.unwrap_or_default(),
                task,
                provider_id: route.map(|r| r.provider_id.clone()).unwrap_or_default(),
                model_id: route.map(|r| r.model_id.clone()).unwrap_or_default(),
                model_name: route.map(|r| r.model_name.clone()).unwrap_or_default(),
                pricing: route.and_then(|r| {
                    r.alternatives
                        .iter()
                        .find(|a| a.provider_id == r.provider_id && a.model_id == r.model_id)
                        .map(|a| a.pricing.clone())
                }),
                proof,
                proof_note,
            });
        }

        // The gap: what the film uses that nobody is on.
        let open: Vec<StudioNeed> = lines
            .iter()
            .filter(|l| l.in_use && l.proof == ProofState::Nobody)
            .map(|l| l.need)
            .collect();
        let gap = if open.is_empty() {
            None
        } else {
            let overview = self.get_provider_overview(secrets)?;
            let connected: Vec<String> = overview
                .providers
                .iter()
                .filter(|p| p.connected)
                .map(|p| p.info.provider_id.clone())
                .collect();
            let candidates: Vec<String> = overview
                .providers
                .iter()
                .filter(|p| matches!(p.info.kind, ProviderKind::ApiKey | ProviderKind::Local))
                .map(|p| p.info.provider_id.clone())
                .collect();
            Some(GapLine {
                connect: ai::suggest_connections_for(
                    &ai::full_catalog(),
                    &connected,
                    &candidates,
                    &open,
                ),
                needs: open,
            })
        };
        Ok(FilmCallSheet {
            project_id: project_id.map(str::to_string),
            lines,
            gap,
        })
    }

    /// Makes one small real job for `need` on the model routed for it, so
    /// the call sheet has something to go on. It is priced, budgeted and
    /// recorded like any job, and what it makes can be looked at or heard.
    pub async fn test_need(
        &self,
        secrets: &SecretStore,
        need: StudioNeed,
        confirm_paid: bool,
    ) -> Result<GenerationJobResult, CoreError> {
        let task = need.primary_task();
        let prompt = match need {
            StudioNeed::Writing => {
                "Write one vivid logline (one sentence, under 30 words) for an original short film. Reply with the logline only."
            }
            StudioNeed::Images => {
                "A lighthouse keeper at a rain-streaked window at night, lamp light on her face. Widescreen film still, natural light, no text."
            }
            StudioNeed::Video => {
                "A lighthouse beam sweeps slowly across a dark sea at night. Locked-off wide shot, light rain."
            }
            StudioNeed::Voices => "Nothing out there tonight. Look again.",
            StudioNeed::Music => "A quiet, uneasy score for strings and piano. Slow, sparse, cold.",
            StudioNeed::Sound => "Rain on a window, a distant foghorn.",
            StudioNeed::Judging => "Answer in one word, yes or no: is a lighthouse a building?",
        };
        let mut req = SubmitJobRequest::new(task, prompt.to_string());
        req.target_kind = "need_test".to_string();
        req.target_id = Some(need_words(need).to_string());
        req.confirm_paid = confirm_paid;
        if matches!(
            need,
            StudioNeed::Video | StudioNeed::Music | StudioNeed::Sound
        ) {
            // As short as the model allows.
            req.duration_secs = Some(4.0);
        }
        self.run_generation_job(secrets, req).await
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::production::CreateVideoRequest;

    const SCRIPT: &str = "INT. HARBOR OFFICE - NIGHT\n\nRain on the glass. MARA watches the water.\n\nMARA\nNothing out there.\n\nJONAS\nLook again.\n";

    fn line(sheet: &FilmCallSheet, need: StudioNeed) -> &NeedLine {
        sheet.lines.iter().find(|l| l.need == need).expect("line")
    }

    /// With the offline demo standing in for every service, a film's call
    /// sheet says what the film asks of each need, and a need is proven by
    /// a job, not by being connected.
    #[tokio::test]
    async fn the_call_sheet_counts_the_film_and_takes_proof_from_the_ledger() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store.fill_routes(&secrets).expect("routes");

        // No film: every need has someone on it, and nothing is asked.
        let bare = store.film_call_sheet(&secrets, None).expect("sheet");
        assert_eq!(bare.lines.len(), StudioNeed::ALL.len());
        assert!(bare.lines.iter().all(|l| !l.in_use && l.uses.is_empty()));
        assert!(bare.lines.iter().all(|l| l.proof == ProofState::Untested));
        assert!(bare.gap.is_none());

        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: SCRIPT.to_string(),
            })
            .expect("video");
        let shots = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail
            .shots
            .len() as u32;
        assert_eq!(shots, 3);

        let sheet = store
            .film_call_sheet(&secrets, Some(&proj.id))
            .expect("sheet");
        assert_eq!(
            line(&sheet, StudioNeed::Writing).uses,
            "1 script and 1 scene plan"
        );
        assert_eq!(
            line(&sheet, StudioNeed::Images).uses,
            "3 frames to board, 2 faces to cast"
        );
        assert_eq!(line(&sheet, StudioNeed::Video).uses, "3 takes to shoot");
        assert_eq!(line(&sheet, StudioNeed::Voices).uses, "2 lines to speak");
        assert_eq!(line(&sheet, StudioNeed::Music).uses, "1 score");
        assert_eq!(
            line(&sheet, StudioNeed::Sound).uses,
            "Effects under 3 shots"
        );
        assert_eq!(line(&sheet, StudioNeed::Judging).uses, "A review of 1 cut");
        let images = line(&sheet, StudioNeed::Images);
        assert_eq!(images.task, ProductionTask::StoryboardStill);
        assert_eq!(images.provider_id, "demo");
        assert!(images.pricing.is_some());
        assert_eq!(images.proof, ProofState::Untested);

        // Testing a need makes a real job, and the job is the proof.
        let tested = store
            .test_need(&secrets, StudioNeed::Images, false)
            .await
            .expect("test");
        assert_eq!(tested.job.target_kind, "need_test");
        assert!(tested.output_asset.is_some(), "a frame to look at");
        store
            .test_need(&secrets, StudioNeed::Voices, false)
            .await
            .expect("test");
        let sheet = store
            .film_call_sheet(&secrets, Some(&proj.id))
            .expect("sheet");
        let images = line(&sheet, StudioNeed::Images);
        assert_eq!(images.proof, ProofState::Proven);
        assert_eq!(images.proof_note, "Worked 1 time.");
        assert_eq!(line(&sheet, StudioNeed::Voices).proof, ProofState::Proven);
        assert_eq!(line(&sheet, StudioNeed::Video).proof, ProofState::Untested);
    }

    /// A film with lines to speak and nobody to speak them: the sheet names
    /// the needs left open and the fewest connections that close them.
    #[tokio::test]
    async fn the_gap_names_the_fewest_connections_for_what_the_film_uses() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        store.set_demo_providers(false);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let proj = store.create_project("Harbor Light").expect("project");

        // Nothing connected and no film: nothing is asked, so no gap.
        let sheet = store
            .film_call_sheet(&secrets, Some(&proj.id))
            .expect("sheet");
        assert!(sheet.lines.iter().all(|l| l.proof == ProofState::Nobody));
        assert!(sheet.gap.is_none());

        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".to_string(),
                synopsis: String::new(),
                script_text: SCRIPT.to_string(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        let sheet = store
            .film_call_sheet(&secrets, Some(&proj.id))
            .expect("sheet");
        let gap = sheet.gap.expect("a gap");
        assert_eq!(gap.needs, StudioNeed::ALL.to_vec());
        // Every need the gap lists is closed by the connections it names,
        // and no connection is named that adds nothing.
        let closed: Vec<StudioNeed> = gap.connect.iter().flat_map(|c| c.adds.clone()).collect();
        for need in &gap.needs {
            assert!(
                closed.contains(need),
                "{need:?} left open by {:?}",
                gap.connect
            );
        }
        assert!(gap.connect.iter().all(|c| !c.adds.is_empty()));
        assert!(
            gap.connect.len() <= 2,
            "one or two services cover a whole film: {:?}",
            gap.connect
        );

        // A silent film asks for no voices, so none are missing.
        let other = store.create_project("Silent").expect("project");
        let moved = store
            .create_video(CreateVideoRequest {
                project_id: other.id.clone(),
                title: "Silent".to_string(),
                synopsis: String::new(),
                script_text: "EXT. HARBOR - NIGHT\n\nRain on the water.\n".to_string(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&moved.id, true)
            .expect("analyze");
        let sheet = store
            .film_call_sheet(&secrets, Some(&other.id))
            .expect("sheet");
        assert!(!line(&sheet, StudioNeed::Voices).in_use);
        assert!(
            !sheet
                .gap
                .expect("a gap")
                .needs
                .contains(&StudioNeed::Voices)
        );
    }
}
