// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Writer's Room drafting: screenplay generation grounded in the project's
//! Bible, Creative Direction and locked cast, constrained to the Fountain
//! subset the deterministic screenplay parser understands.

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ai::ProductionTask;
use crate::error::CoreError;
use crate::generation::{GenerationJobResult, JobExtras, JobStatus, Modality, SubmitJobRequest};
use crate::library::ElementKind;
use crate::production::parse_screenplay;
use crate::secrets::SecretStore;
use crate::storage::StudioStore;

/// A drafted screenplay ready to paste into the Writer's Room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ScreenplayDraft {
    pub text: String,
    pub scene_count: u32,
    pub job: GenerationJobResult,
}

const SCREENWRITER_SYSTEM: &str = "You are a professional screenwriter for short films and micro-dramas. \
Write in Fountain screenplay format and nothing else: no title page, no markdown, no commentary.\n\
Rules:\n\
- Scene headings on their own line: INT. or EXT., the location in capitals, a dash, and the time of day (e.g. INT. HARBOR OFFICE - NIGHT).\n\
- Action in short present-tense paragraphs that describe what the camera sees. Each paragraph becomes one shot, so keep each to one visual beat.\n\
- Dialogue: the character's name in capitals on its own line, then the line beneath it. Use (V.O.) or (O.S.) after the name for lines spoken off screen.\n\
- Use the established characters and locations by their exact names. Do not invent new speaking characters unless the brief asks for them.\n\
- Keep dialogue lines short and speakable; one or two sentences each.";

/// Strips Markdown code fences and leading prose a model may add.
pub fn clean_screenplay_output(raw: &str) -> String {
    let mut text = raw.trim().to_string();
    if text.starts_with("```") {
        text = text
            .lines()
            .skip(1)
            .take_while(|l| !l.trim_start().starts_with("```"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    // Drop anything before the first scene heading.
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| {
            let t = l.trim_start().to_ascii_uppercase();
            t.starts_with("INT.") || t.starts_with("EXT.") || t.starts_with("INT/EXT")
        })
        .unwrap_or(0);
    lines[start..].join("\n").trim().to_string()
}

impl StudioStore {
    /// Drafts a screenplay for a project from a brief.
    pub async fn draft_screenplay(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        video_id: Option<&str>,
        brief: &str,
        target_minutes: f32,
        confirm_paid: bool,
    ) -> Result<ScreenplayDraft, CoreError> {
        let project = self
            .list_projects()?
            .into_iter()
            .find(|p| p.id == project_id)
            .ok_or_else(|| CoreError::NotFound(format!("project {project_id}")))?;
        let bible = self.get_project_bible(project_id)?;
        let eff = self.get_effective_direction(project_id, video_id, None, None)?;
        let elements = self.list_library_elements(Some(project_id), true, None)?;

        let mut sections = vec![format!("Project: {}", project.name)];
        if !project.description.trim().is_empty() {
            sections.push(format!("Premise: {}", project.description.trim()));
        }
        for (label, value) in [
            ("Logline", &bible.logline),
            ("World rules", &bible.world_rules),
            ("Relationships", &bible.character_relationships),
            ("Continuity", &bible.continuity_notes),
            ("Episode arc", &bible.episode_arc),
            ("Visual style", &eff.visual_style),
            ("Pacing", &eff.pacing),
            ("Sound and mood", &eff.audio_mood),
        ] {
            if !value.trim().is_empty() {
                sections.push(format!("{label}: {}", value.trim()));
            }
        }
        let describe = |kind: ElementKind| -> Vec<String> {
            elements
                .iter()
                .filter(|e| e.kind == kind)
                .map(|e| {
                    let d = if e.description.trim().is_empty() {
                        e.prompt_notes.trim()
                    } else {
                        e.description.trim()
                    };
                    if d.is_empty() {
                        e.name.clone()
                    } else {
                        format!("{} ({d})", e.name)
                    }
                })
                .collect()
        };
        let cast = describe(ElementKind::Character);
        let places = describe(ElementKind::Location);
        if !cast.is_empty() {
            sections.push(format!("Characters: {}", cast.join("; ")));
        }
        if !places.is_empty() {
            sections.push(format!("Locations: {}", places.join("; ")));
        }
        let minutes = if target_minutes.is_finite() {
            target_minutes.clamp(0.5, 15.0)
        } else {
            2.0
        };
        let brief = brief.trim();
        sections.push(format!(
            "Write about {minutes:.1} minutes of screen time (roughly {} scenes).",
            ((minutes * 1.5).round() as u32).max(1)
        ));
        sections.push(if brief.is_empty() {
            "Brief: write the next episode in this world.".to_string()
        } else {
            format!("Brief: {brief}")
        });

        let mut req = SubmitJobRequest::new(ProductionTask::Screenplay, sections.join("\n"));
        req.modality = Modality::Text;
        req.project_id = Some(project_id.to_string());
        req.target_kind = "script_draft".to_string();
        req.target_id = video_id.map(str::to_string);
        req.confirm_paid = confirm_paid;
        let job = self
            .run_job_with(
                secrets,
                req,
                JobExtras {
                    system: Some(SCREENWRITER_SYSTEM.to_string()),
                    ..JobExtras::default()
                },
            )
            .await?;
        if job.job.status != JobStatus::Completed {
            return Err(CoreError::Provider(
                job.job
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "screenplay drafting failed".to_string()),
            ));
        }
        let text = clean_screenplay_output(job.job.output_text.as_deref().unwrap_or(""));
        let parsed = parse_screenplay(&text);
        if parsed.scenes.is_empty() {
            return Err(CoreError::Provider(
                "The writing model didn't return a screenplay with scene headings. Try again or pick another writing model.".to_string(),
            ));
        }
        Ok(ScreenplayDraft {
            scene_count: parsed.scenes.len() as u32,
            text,
            job,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_fences_and_preamble() {
        let raw = "```fountain\nSure! Here's your script:\n\nINT. HARBOR - NIGHT\n\nRain.\n```";
        assert_eq!(clean_screenplay_output(raw), "INT. HARBOR - NIGHT\n\nRain.");
        let plain = "Here you go.\nEXT. PIER - DAY\nGulls.";
        assert_eq!(clean_screenplay_output(plain), "EXT. PIER - DAY\nGulls.");
    }

    #[tokio::test]
    async fn drafts_parseable_screenplay_grounded_in_the_project() {
        use crate::ai::mock::{MockProvider, MockRoute};
        use crate::library::CreateElementRequest;
        use serde_json::json;

        let dir = tempfile::TempDir::new().unwrap();
        let store = StudioStore::open_in_dir(dir.path()).unwrap();
        let secrets = SecretStore::isolated_file(dir.path().join("s.env"));
        let script = "```\nINT. HARBOR OFFICE - NIGHT\n\nMara studies the radar.\n\nMARA\nThey're answering.\n```";
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "capabilities": {}}], "has_more": false}),
            ),
            MockRoute::json(
                "POST",
                "/v1/messages",
                200,
                json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": script}],
                       "usage": {"input_tokens": 300, "output_tokens": 60}}),
            ),
        ])
        .await;
        store
            .set_base_url_override("anthropic", &mock.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-test-key", None)
            .await
            .unwrap();
        let proj = store.create_project("Lighthouse").unwrap();
        store
            .create_library_element(CreateElementRequest {
                project_id: Some(proj.id.clone()),
                kind: ElementKind::Character,
                name: "MARA".into(),
                description: "harbor radar operator, 40s".into(),
                prompt_notes: String::new(),
                initial_asset_ids: Vec::new(),
            })
            .unwrap();

        let draft = store
            .draft_screenplay(
                &secrets,
                &proj.id,
                None,
                "She hears the ship again.",
                1.0,
                false,
            )
            .await
            .unwrap();
        assert_eq!(draft.scene_count, 1);
        assert!(draft.text.starts_with("INT. HARBOR OFFICE - NIGHT"));

        let sent = mock.requests_to("/v1/messages")[0].json();
        assert!(sent["system"].as_str().unwrap().contains("Fountain"));
        let user = sent["messages"][0].to_string();
        assert!(user.contains("MARA (harbor radar operator, 40s)"), "{user}");
        assert!(user.contains("She hears the ship again."));
    }
}
