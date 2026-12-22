// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! The scene plan: a script supervisor's pass over each scene.
//!
//! The screenplay parser knows who speaks a line and which names an action
//! paragraph spells out. It does not know that "she" is MARA, that JONAS is
//! still in the room two shots after he walked in, or that a line is
//! whispered. A shot the parser links nobody to is generated with no
//! reference for whoever is in it, and that is the shot where a stranger
//! turns up.
//!
//! Nor does it know what each shot shows: every shot it cuts from one
//! paragraph of action carries the whole paragraph, so a close-up of the
//! speaker is drawn as whatever happened just before.
//!
//! [`StudioStore::plan_scenes`] asks a text model, scene by scene, who is on
//! screen in each shot, how each line is delivered and what the camera sees,
//! and writes the answer onto the shots. The parser's result is the fallback: with no text
//! service, an answer that does not parse, or the offline demo, the shots
//! are left exactly as the parser made them.

use std::collections::HashMap;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

use crate::ai::ProductionTask;
use crate::error::CoreError;
use crate::generation::{JobExtras, JobStatus, SubmitJobRequest};
use crate::library::{ElementKind, LibraryElement};
use crate::production::{Scene, Shot};
use crate::secrets::SecretStore;
use crate::storage::{StudioStore, unix_millis};
use crate::takes::{clean_speaker, is_off_screen_speaker};

/// Longest delivery note kept for a line.
pub const MAX_DELIVERY_CHARS: usize = 120;
/// Longest description of what a shot shows.
pub const MAX_PICTURE_CHARS: usize = 400;

const PLAN_SYSTEM: &str = "You are the script supervisor on a film. For one scene you are given \
the cast and the scene's shots in order, each with its framing, what the script says happens, \
and any line spoken. For every shot decide three things. \
First, who is visible on screen in that shot as framed. Use the script: a character referred to \
by a pronoun or a role (\"she\", \"the captain\", \"a weathered hand\") is that character; a \
character who entered earlier in the scene and has not left is still there. A close-up or single \
shows only its subject. A wide or establishing shot shows everyone present at that moment. Do not \
add anyone the scene does not place there. A voice-over or off-screen speaker is not on screen. \
Second, how the line is delivered, in a few plain words (\"quietly, to herself\"), taken from the \
script's parenthetical or the moment. Leave delivery empty when the shot has no line or nothing \
marks how it is said. \
Third, what the camera sees in this shot, in one or two plain sentences a photographer could \
shoot from. Several shots are often cut from one paragraph of the script and arrive carrying \
all of it: give each shot its own moment, as framed. A close-up of someone speaking shows \
their face as they speak, not the action that came before it. An establishing shot shows the \
place and who is in it. Say only what the script supports, name only the people you listed as \
on screen, and keep the details the script gives (clothes, props, light, weather). Do not \
mention the camera, the lens or the shot number, and do not quote the line. \
Name characters exactly as the cast list spells them. Answer with JSON only, matching the \
schema.";

/// What the plan decided for one shot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedShot {
    pub shot_number: u32,
    /// Cast names, spelled as the cast list spells them.
    pub on_screen: Vec<String>,
    pub delivery: String,
    /// What the camera sees in this shot. Empty: the script's words stand.
    pub picture: String,
}

/// What planning a film's scenes did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ScenePlanResult {
    pub scenes_planned: u32,
    /// Shots whose on-screen cast, delivery or picture changed.
    pub shots_changed: u32,
    pub cents: u32,
    pub job_ids: Vec<String>,
    /// Why a scene (or the whole film) kept the parser's result.
    pub notes: Vec<String>,
}

/// Strict JSON schema for one scene's plan over `cast`.
pub fn scene_plan_schema(cast: &[String]) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["shots"],
        "properties": {
            "shots": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["shot", "on_screen", "delivery", "picture"],
                    "properties": {
                        "shot": {"type": "integer", "description": "the shot's number"},
                        "on_screen": {
                            "type": "array",
                            "items": {"type": "string", "enum": cast},
                            "description": "cast visible in this shot as framed"
                        },
                        "delivery": {
                            "type": "string",
                            "description": "how the line is said, a few words; empty if no line"
                        },
                        "picture": {
                            "type": "string",
                            "description": "what the camera sees in this shot, one or two sentences"
                        }
                    }
                }
            }
        }
    })
}

/// The scene as the supervisor reads it.
pub fn scene_plan_prompt(scene: &Scene, shots: &[&Shot], cast: &[&LibraryElement]) -> String {
    let mut p = String::from("Cast:\n");
    for c in cast {
        let about = if c.description.trim().is_empty() {
            c.prompt_notes.trim()
        } else {
            c.description.trim()
        };
        if about.is_empty() {
            p.push_str(&format!("- {}\n", c.name));
        } else {
            p.push_str(&format!("- {}: {about}\n", c.name));
        }
    }
    p.push_str(&format!(
        "\nScene {}: {}\n",
        scene.scene_number, scene.heading
    ));
    if !scene.summary.trim().is_empty() {
        p.push_str(&format!("{}\n", scene.summary.trim()));
    }
    p.push_str("\nShots:\n");
    for s in shots {
        p.push_str(&format!(
            "{}. [{}] {}\n   Script: {}\n",
            s.shot_number,
            s.framing,
            s.title.trim(),
            s.description.trim()
        ));
        if !s.dialogue_line.trim().is_empty() {
            p.push_str(&format!(
                "   Line, {}: \"{}\"\n",
                s.dialogue_speaker.trim(),
                s.dialogue_line.trim()
            ));
        }
    }
    p
}

/// Parses a scene's plan, tolerating code fences and prose around the JSON.
/// Names outside `cast` and shots outside `shot_numbers` are dropped; names
/// are returned as `cast` spells them. `None` when nothing usable came back.
pub fn parse_scene_plan(
    raw: &str,
    cast: &[String],
    shot_numbers: &[u32],
) -> Option<Vec<PlannedShot>> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    let v: Value = serde_json::from_str(raw.get(start..=end)?).ok()?;
    let mut out: Vec<PlannedShot> = Vec::new();
    for item in v.get("shots")?.as_array()? {
        let Some(n) = item
            .get("shot")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
        else {
            continue;
        };
        if !shot_numbers.contains(&n) || out.iter().any(|p| p.shot_number == n) {
            continue;
        }
        // A shot with no usable cast list is left to the parser.
        let Some(names) = item.get("on_screen").and_then(Value::as_array) else {
            continue;
        };
        let mut on_screen: Vec<String> = Vec::new();
        for name in names.iter().filter_map(Value::as_str) {
            if let Some(known) = cast.iter().find(|c| c.eq_ignore_ascii_case(name.trim()))
                && !on_screen.contains(known)
            {
                on_screen.push(known.clone());
            }
        }
        let delivery = item
            .get("delivery")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .trim_matches(|c| c == '(' || c == ')')
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_DELIVERY_CHARS)
            .collect();
        let picture: String = item
            .get("picture")
            .and_then(Value::as_str)
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_PICTURE_CHARS)
            .collect();
        out.push(PlannedShot {
            shot_number: n,
            on_screen,
            delivery,
            picture,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// The shot's links once the plan is applied: everything that is not a
/// character stays as it was, then the characters the plan puts on screen.
///
/// Two things the script settles outrank the plan. Whoever speaks the line
/// on screen is in the shot. Whoever speaks it from off screen is not.
pub fn planned_links(
    shot: &Shot,
    plan: &PlannedShot,
    kind_of: &HashMap<&str, ElementKind>,
    cast_id: &HashMap<String, String>,
) -> Vec<String> {
    let mut links: Vec<String> = shot
        .linked_element_ids
        .iter()
        .filter(|id| kind_of.get(id.as_str()) != Some(&ElementKind::Character))
        .cloned()
        .collect();
    let speaker = clean_speaker(&shot.dialogue_speaker).to_lowercase();
    let has_line = !shot.dialogue_line.trim().is_empty();
    let off_screen = has_line && is_off_screen_speaker(&shot.dialogue_speaker);
    let mut names: Vec<String> = Vec::new();
    if has_line && !off_screen && !speaker.is_empty() {
        names.push(speaker.clone());
    }
    for n in &plan.on_screen {
        let n = n.to_lowercase();
        if !(off_screen && n == speaker) && !names.contains(&n) {
            names.push(n);
        }
    }
    for n in names {
        if let Some(id) = cast_id.get(&n)
            && !links.contains(id)
        {
            links.push(id.clone());
        }
    }
    links
}

impl StudioStore {
    /// Plans every scene of a video: who is on screen in each shot, how each
    /// line is delivered, and what each shot shows.
    ///
    /// Never fails the breakdown it follows. Whatever goes wrong for a scene
    /// (no text service, a refused or unreadable answer) is recorded in the
    /// result's notes and that scene keeps the parser's shots.
    pub async fn plan_scenes(
        &self,
        secrets: &SecretStore,
        video_id: &str,
        confirm_paid: bool,
    ) -> Result<ScenePlanResult, CoreError> {
        let detail = self.get_video_detail(video_id)?;
        let project_id = detail.video.project_id.clone();
        let elements = self.list_library_elements(Some(&project_id), true, None)?;
        let kind_of: HashMap<&str, ElementKind> =
            elements.iter().map(|e| (e.id.as_str(), e.kind)).collect();
        let cast: Vec<&LibraryElement> = elements
            .iter()
            .filter(|e| e.kind == ElementKind::Character)
            .collect();
        let mut result = ScenePlanResult::default();
        if cast.is_empty() {
            result
                .notes
                .push("no characters in the Library yet; nobody to place on screen".into());
            return Ok(result);
        }
        let cast_names: Vec<String> = cast.iter().map(|c| c.name.clone()).collect();
        let cast_id: HashMap<String, String> = cast
            .iter()
            .map(|c| (c.name.trim().to_lowercase(), c.id.clone()))
            .collect();

        for scene in &detail.scenes {
            let shots: Vec<&Shot> = detail
                .shots
                .iter()
                .filter(|s| s.scene_id == scene.id)
                .collect();
            if shots.is_empty() {
                continue;
            }
            let numbers: Vec<u32> = shots.iter().map(|s| s.shot_number).collect();
            let job = self
                .run_job_with(
                    secrets,
                    SubmitJobRequest {
                        project_id: Some(project_id.clone()),
                        target_kind: "scene_plan".to_string(),
                        target_id: Some(scene.id.clone()),
                        confirm_paid,
                        ..SubmitJobRequest::new(
                            ProductionTask::Breakdown,
                            scene_plan_prompt(scene, &shots, &cast),
                        )
                    },
                    JobExtras {
                        system: Some(PLAN_SYSTEM.to_string()),
                        json_schema: Some(scene_plan_schema(&cast_names)),
                        ..JobExtras::default()
                    },
                )
                .await;
            let job = match job {
                Ok(r) => r.job,
                Err(e) => {
                    // The same reason would stop every later scene too.
                    result.notes.push(format!(
                        "scene plan unavailable from scene {}: {e}; shots keep the script parser's cast",
                        scene.scene_number
                    ));
                    break;
                }
            };
            result.job_ids.push(job.id.clone());
            result.cents += job.actual_cost_cents.unwrap_or(0);
            if job.provider_id == "demo" {
                // The offline demo cannot read: its answer is no plan.
                break;
            }
            let planned = (job.status == JobStatus::Completed)
                .then_some(job.output_text.as_deref())
                .flatten()
                .and_then(|raw| parse_scene_plan(raw, &cast_names, &numbers));
            let Some(planned) = planned else {
                result.notes.push(format!(
                    "scene {}: the plan from {} could not be read; its shots keep the script parser's cast",
                    scene.scene_number, job.model_id
                ));
                continue;
            };
            result.scenes_planned += 1;
            result.shots_changed += self.apply_scene_plan(&shots, &planned, &kind_of, &cast_id)?;
        }
        Ok(result)
    }

    /// Writes a scene's plan onto its shots. Returns how many changed.
    fn apply_scene_plan(
        &self,
        shots: &[&Shot],
        planned: &[PlannedShot],
        kind_of: &HashMap<&str, ElementKind>,
        cast_id: &HashMap<String, String>,
    ) -> Result<u32, CoreError> {
        let now = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction()?;
        let mut changed = 0;
        for shot in shots {
            let Some(plan) = planned.iter().find(|p| p.shot_number == shot.shot_number) else {
                continue;
            };
            let links = planned_links(shot, plan, kind_of, cast_id);
            let delivery = if shot.dialogue_line.trim().is_empty() {
                String::new()
            } else if plan.delivery.is_empty() {
                // Nothing new from the plan: keep the script's parenthetical.
                shot.delivery.clone()
            } else {
                plan.delivery.clone()
            };
            // The same cast in another order is the same cast.
            let as_set = |ids: &[String]| {
                let mut ids = ids.to_vec();
                ids.sort();
                ids
            };
            let recast = as_set(&links) != as_set(&shot.linked_element_ids);
            // What the shot shows, in the plan's words; the script's stand
            // when it had none.
            // A picture that shows whoever speaks from off screen breaks
            // the same rule the links keep: heard, not seen.
            let shows_the_voice = !shot.dialogue_line.trim().is_empty()
                && is_off_screen_speaker(&shot.dialogue_speaker)
                && crate::production::mentions_name(
                    &plan.picture,
                    &clean_speaker(&shot.dialogue_speaker),
                );
            let description = if plan.picture.is_empty() || shows_the_voice {
                shot.description.clone()
            } else {
                plan.picture.clone()
            };
            let redrawn = description != shot.description;
            // A shot somebody set by hand keeps what they set, including one
            // edited while the plan was being drawn up (`shots` was read
            // before the model was asked).
            let written = tx.execute(
                "UPDATE shots SET linked_element_ids_json = ?2, delivery = ?3,
                        description = ?5, plan_source = 'scene_plan', updated_at_ms = ?4
                 WHERE id = ?1 AND plan_source != 'manual'",
                params![
                    shot.id,
                    serde_json::to_string(&links)?,
                    delivery,
                    now,
                    description
                ],
            )?;
            if written == 0 {
                continue;
            }
            if recast || redrawn || delivery != shot.delivery {
                changed += 1;
            }
            // A still or take made for a different cast, or of a different
            // picture, no longer shows the shot.
            if (recast || redrawn) && shot.still_asset_id.is_some() {
                let why = if recast {
                    "Who is on screen changed"
                } else {
                    "What the shot shows changed"
                };
                tx.execute(
                    "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE id = ?1",
                    params![shot.id, format!("{why}: redo the still")],
                )?;
                crate::takes::mark_shot_downstream_stale(&tx, &shot.id, &shot.video_id, why, &now)?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::production::CreateVideoRequest;
    use tempfile::TempDir;

    const SCRIPT: &str = "INT. HARBOR OFFICE - NIGHT\n\nMARA pencils four letters on a tide table.\n\nA weathered hand stops her pencil.\n\nJONAS\n(barely a whisper)\nThat's the call sign of the Ellen May.\n\nMARA (V.O.)\nI should have known then.\n";

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn plan_parsing_keeps_only_what_it_can_use() {
        let cast = names(&["Mara", "Jonas"]);
        let raw = "Here you go:\n```json\n{\"shots\": [\
            {\"shot\": 2, \"on_screen\": [\"MARA\", \"jonas\", \"Mara\", \"A stranger\"], \"delivery\": \"(quietly)\"},\
            {\"shot\": 9, \"on_screen\": [\"Mara\"], \"delivery\": \"\"},\
            {\"shot\": 3, \"delivery\": \"flat\"},\
            {\"shot\": 2, \"on_screen\": [], \"delivery\": \"\"}]}\n```";
        let plan = parse_scene_plan(raw, &cast, &[1, 2, 3]).expect("plan");
        assert_eq!(
            plan,
            vec![PlannedShot {
                shot_number: 2,
                on_screen: names(&["Mara", "Jonas"]),
                delivery: "quietly".into(),
                picture: String::new(),
            }]
        );
        // The picture is kept as plain text, to a sane length.
        let long = "x".repeat(MAX_PICTURE_CHARS + 50);
        let raw = json!({"shots": [
            {"shot": 1, "on_screen": [], "delivery": "", "picture": "  Jonas, close,\nspeaking. "},
            {"shot": 2, "on_screen": [], "delivery": "", "picture": long}
        ]})
        .to_string();
        let plan = parse_scene_plan(&raw, &cast, &[1, 2]).expect("plan");
        assert_eq!(plan[0].picture, "Jonas, close, speaking.");
        assert_eq!(plan[1].picture.chars().count(), MAX_PICTURE_CHARS);
        assert_eq!(parse_scene_plan("no json here", &cast, &[1]), None);
        assert_eq!(parse_scene_plan("{\"shots\": []}", &cast, &[1]), None);
    }

    #[test]
    fn schema_is_strict_and_closed_over_the_cast() {
        let schema = scene_plan_schema(&names(&["Mara", "Jonas"]));
        let item = &schema["properties"]["shots"]["items"];
        assert_eq!(item["additionalProperties"], false);
        assert_eq!(
            item["required"],
            json!(["shot", "on_screen", "delivery", "picture"])
        );
        assert_eq!(
            item["properties"]["on_screen"]["items"]["enum"],
            json!(["Mara", "Jonas"])
        );
    }

    async fn planned_store(
        answer: &str,
    ) -> (
        TempDir,
        StudioStore,
        SecretStore,
        String,
        crate::ai::mock::MockProvider,
    ) {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let writer = crate::generation::tests::anthropic_mock(answer).await;
        store
            .set_base_url_override("anthropic", &writer.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("writer connects");
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: SCRIPT.into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        (dir, store, secrets, video.id, writer)
    }

    fn linked_names(store: &StudioStore, shot: &Shot) -> Vec<String> {
        shot.linked_element_ids
            .iter()
            .map(|id| store.get_library_element(id).expect("element"))
            .filter(|e| e.kind == ElementKind::Character)
            .map(|e| e.name)
            .collect()
    }

    /// Live render 2026-12-22: the parser gives every shot cut from one
    /// paragraph of action that whole paragraph, so Jonas's close-up was
    /// drawn as the hand on the pencil, like the two shots before it. The
    /// plan says what each shot shows.
    #[tokio::test]
    async fn the_plan_gives_each_shot_its_own_picture() {
        let answer = json!({"shots": [
            {"shot": 1, "on_screen": ["Mara"], "delivery": "",
             "picture": "Mara bends over the tide table, pencil moving."},
            {"shot": 2, "on_screen": ["Mara", "Jonas"], "delivery": "",
             "picture": "Jonas's weathered hand comes down on Mara's pencil."},
            {"shot": 3, "on_screen": ["Jonas"], "delivery": "barely a whisper",
             "picture": "Jonas, close, speaking, his eyes on the letters."},
            {"shot": 4, "on_screen": [], "delivery": "", "picture": ""}
        ]})
        .to_string();
        let (_dir, store, secrets, video_id, writer) = planned_store(&answer).await;
        let before = store.get_video_detail(&video_id).expect("detail").shots;
        // One shot is set by hand before the plan lands.
        let by_hand = before.iter().find(|s| s.shot_number == 1).expect("shot 1");
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE shots SET plan_source = 'manual' WHERE id = ?1",
                params![by_hand.id],
            )
            .unwrap();

        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        let after = store.get_video_detail(&video_id).expect("detail").shots;
        let by = |n: u32| after.iter().find(|s| s.shot_number == n).expect("shot");
        let was = |n: u32| before.iter().find(|s| s.shot_number == n).expect("shot");
        assert_eq!(
            by(2).description,
            "Jonas's weathered hand comes down on Mara's pencil."
        );
        assert_eq!(
            by(3).description,
            "Jonas, close, speaking, his eyes on the letters."
        );
        // A shot set by hand keeps its words, and so does one the plan had
        // nothing to say about.
        assert_eq!(by(1).description, was(1).description);
        assert_eq!(by(4).description, was(4).description);
        assert_eq!(plan.shots_changed, 2, "{plan:?}");

        // The supervisor is asked for it.
        let sent = writer.requests_to("/v1/messages")[0].json().to_string();
        assert!(sent.contains("what the camera sees"), "{sent}");
    }

    /// A voice-over is heard, not seen. A picture that puts the speaker in
    /// frame would be drawn with no reference for them, so it is not used.
    /// And a shot is "set by hand" once what it shows is edited, not when
    /// its length is nudged.
    #[tokio::test]
    async fn the_picture_keeps_a_voice_over_off_screen() {
        let answer = json!({"shots": [
            {"shot": 1, "on_screen": ["Mara"], "delivery": "",
             "picture": "Mara bends over the tide table, pencil moving."},
            {"shot": 4, "on_screen": ["Mara"], "delivery": "",
             "picture": "MARA, close, speaking to herself."}
        ]})
        .to_string();
        let (_dir, store, secrets, video_id, _writer) = planned_store(&answer).await;
        let before = store.get_video_detail(&video_id).expect("detail").shots;
        let vo_before = before
            .iter()
            .find(|s| is_off_screen_speaker(&s.dialogue_speaker))
            .expect("the voice-over")
            .clone();
        assert_eq!(vo_before.shot_number, 4);
        store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        let after = store.get_video_detail(&video_id).expect("detail").shots;
        let by = |n: u32| after.iter().find(|s| s.shot_number == n).expect("shot");
        assert_eq!(by(4).description, vo_before.description);
        assert!(linked_names(&store, by(4)).is_empty());

        let edit = |shot: &Shot| crate::production::UpdateShotRequest {
            shot_id: shot.id.clone(),
            title: shot.title.clone(),
            description: shot.description.clone(),
            dialogue_speaker: shot.dialogue_speaker.clone(),
            dialogue_line: shot.dialogue_line.clone(),
            framing: shot.framing.clone(),
            camera_movement: shot.camera_movement.clone(),
            lens_mm: shot.lens_mm,
            lighting_note: shot.lighting_note.clone(),
            duration_ms: shot.duration_ms,
            linked_element_ids: shot.linked_element_ids.clone(),
            linked_collection_ids: shot.linked_collection_ids.clone(),
            sync_strategy: None,
            blocking: None,
        };
        let mut longer = edit(by(1));
        longer.duration_ms += 500;
        let nudged = store.update_shot(longer).expect("update");
        assert_eq!(nudged.plan_source, "scene_plan");
        let mut redrawn = edit(by(1));
        redrawn.description = "Mara looks up from the tide table.".into();
        let set = store.update_shot(redrawn).expect("update");
        assert_eq!(set.plan_source, "manual");
    }

    /// "A weathered hand stops her pencil": the parser sees no name, so the
    /// shot is generated with no reference for either of them.
    #[tokio::test]
    async fn the_plan_places_characters_the_script_only_implies() {
        let answer = json!({"shots": [
            {"shot": 1, "on_screen": ["Mara"], "delivery": ""},
            {"shot": 2, "on_screen": ["Mara", "Jonas"], "delivery": ""},
            {"shot": 3, "on_screen": [], "delivery": "barely a whisper"},
            {"shot": 4, "on_screen": ["Mara"], "delivery": "looking back, tired"}
        ]})
        .to_string();
        let (_dir, store, secrets, video_id, writer) = planned_store(&answer).await;
        let before = store.get_video_detail(&video_id).expect("detail").shots;
        assert_eq!(before.len(), 4);
        let hand = before
            .iter()
            .find(|s| s.description.contains("weathered hand"))
            .expect("the hand shot");
        assert!(
            linked_names(&store, hand).is_empty(),
            "the parser links nobody to it"
        );

        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert_eq!(plan.scenes_planned, 1);
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        assert_eq!(plan.job_ids.len(), 1);

        let after = store.get_video_detail(&video_id).expect("detail").shots;
        let by = |n: u32| after.iter().find(|s| s.shot_number == n).expect("shot");
        assert_eq!(
            linked_names(&store, by(hand.shot_number)),
            ["Mara", "Jonas"]
        );
        assert!(after.iter().all(|s| s.plan_source == "scene_plan"));
        // The location link is untouched.
        assert!(after.iter().all(|s| {
            s.linked_element_ids
                .iter()
                .any(|id| store.get_library_element(id).unwrap().kind == ElementKind::Location)
        }));
        // The plan left JONAS out of his own close-up; the script outranks it.
        let jonas = after
            .iter()
            .find(|s| s.dialogue_speaker.eq_ignore_ascii_case("Jonas"))
            .expect("JONAS's line");
        assert_eq!(linked_names(&store, jonas), ["Jonas"]);
        assert_eq!(jonas.delivery, "barely a whisper");
        // And it put MARA on screen for her own voice-over; the script
        // outranks that too.
        let vo = after
            .iter()
            .find(|s| is_off_screen_speaker(&s.dialogue_speaker))
            .expect("the voice-over");
        assert!(linked_names(&store, vo).is_empty());
        assert_eq!(vo.delivery, "looking back, tired");

        // The model was given the cast, the framing and the script's words,
        // and a schema closed over the cast.
        let sent = writer.requests_to("/v1/messages")[0].json();
        let body = sent.to_string();
        assert!(
            body.contains("A weathered hand stops her pencil."),
            "{body}"
        );
        assert!(body.contains("[Close-Up]"), "{body}");
        let cast = &sent["output_config"]["format"]["schema"]["properties"]["shots"]["items"]["properties"]
            ["on_screen"]["items"]["enum"];
        assert_eq!(cast.as_array().map(Vec::len), Some(2), "{cast}");
        let job = store.get_job(&plan.job_ids[0]).expect("job");
        assert_eq!(job.task, Some(ProductionTask::Breakdown));
    }

    /// Review of phase 1: the plan overwrote who is on screen in a shot the
    /// filmmaker had set by hand.
    #[tokio::test]
    async fn a_shot_set_by_hand_keeps_what_was_set() {
        let answer = json!({"shots": [
            {"shot": 1, "on_screen": ["Mara", "Jonas"], "delivery": ""},
            {"shot": 2, "on_screen": ["Mara", "Jonas"], "delivery": ""},
            {"shot": 3, "on_screen": ["Jonas"], "delivery": ""},
            {"shot": 4, "on_screen": [], "delivery": ""}
        ]})
        .to_string();
        let (_dir, store, secrets, video_id, _writer) = planned_store(&answer).await;
        let before = store.get_video_detail(&video_id).expect("detail").shots;
        let hand = before
            .iter()
            .find(|s| s.description.contains("weathered hand"))
            .expect("the hand shot");
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE shots SET plan_source = 'manual' WHERE id = ?1",
                rusqlite::params![hand.id],
            )
            .unwrap();
        }
        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        let after = store.get_video_detail(&video_id).expect("detail").shots;
        let kept = after.iter().find(|s| s.id == hand.id).expect("shot");
        assert_eq!(kept.plan_source, "manual");
        assert_eq!(kept.linked_element_ids, hand.linked_element_ids);
        // Shot 1 gained JONAS; the hand shot is not counted as changed.
        assert_eq!(plan.shots_changed, 1, "{plan:?}");
    }

    #[tokio::test]
    async fn an_unreadable_plan_leaves_the_parsers_shots_alone() {
        let (_dir, store, secrets, video_id, _writer) =
            planned_store("I would rather not answer in JSON.").await;
        let before = store.get_video_detail(&video_id).expect("detail").shots;
        // The parser already kept the script's own parenthetical.
        let jonas = before
            .iter()
            .find(|s| s.dialogue_speaker.eq_ignore_ascii_case("Jonas"))
            .expect("JONAS's line");
        assert_eq!(jonas.delivery, "barely a whisper");
        assert_eq!(jonas.plan_source, "parser");
        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert_eq!((plan.scenes_planned, plan.shots_changed), (0, 0));
        assert_eq!(plan.notes.len(), 1);
        assert!(
            plan.notes[0].contains("could not be read"),
            "{:?}",
            plan.notes
        );
        let after = store.get_video_detail(&video_id).expect("detail").shots;
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn with_no_text_service_or_only_the_demo_the_parser_stands() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: SCRIPT.into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        let before = store.get_video_detail(&video.id).expect("detail").shots;

        // Nothing connected.
        let plan = store
            .plan_scenes(&secrets, &video.id, true)
            .await
            .expect("plan");
        assert_eq!(plan.scenes_planned, 0);
        assert_eq!(plan.notes.len(), 1);
        assert!(
            plan.notes[0].contains("scene plan unavailable"),
            "{:?}",
            plan.notes
        );

        // The offline demo answers, but it cannot read.
        store.set_demo_providers(true);
        let plan = store
            .plan_scenes(&secrets, &video.id, true)
            .await
            .expect("plan");
        assert_eq!((plan.scenes_planned, plan.shots_changed), (0, 0));
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        let after = store.get_video_detail(&video.id).expect("detail").shots;
        assert_eq!(before, after);
    }
}
