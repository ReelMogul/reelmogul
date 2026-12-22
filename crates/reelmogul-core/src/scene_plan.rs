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
//! And it does not know where anyone is. Nothing says that the console is
//! under the window, that JONAS stands at MARA's right shoulder, or that she
//! looks at the screen and he at her, so each shot is drawn in a room of its
//! own with its subject looking into the lens.
//!
//! [`StudioStore::plan_scenes`] asks a text model, scene by scene, to lay out
//! the scene's set once and then, for each shot, who is on screen, how the
//! line is delivered, what the camera sees, and the blocking: where the
//! camera and each person are in that set and what each looks at. The answer
//! is written onto the scene and its shots, with the eyelines made to agree
//! from shot to shot ([`settle_eyelines`]). The parser's result is the
//! fallback: with no text service, an answer that does not parse, or the
//! offline demo, the shots are left exactly as the parser made them.

use std::collections::HashMap;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

use crate::ai::ProductionTask;
use crate::blocking::{
    BlockedSubject, Blocking, FrameSide, Gaze, MAX_STAGING_CHARS, clean_text, settle_eyelines,
};
use crate::error::CoreError;
use crate::generation::{GenerationJob, JobExtras, JobStatus, SubmitJobRequest};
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
the cast, the location and the scene's shots in order, each with its framing, what the script \
says happens, and any line spoken. \
Before the shots, lay out the set once for the whole scene (`set`): the place with nobody in it, \
where its fixed things are relative to each other (the desk, the window, the door, what is seen \
through the window), in two to four plain sentences. People are not part of the set: it is given \
to every shot of the scene, including the shots they are not in, so name nobody in it; where \
each person is goes in each shot's `place`. Take the set from the script and the location; \
where they are silent, choose one sensible arrangement. Every shot of the scene is drawn inside \
this one set, so nothing you say later may contradict it. If you are given a set that is already \
laid out, keep it and return it unchanged. If you are told how the same place was laid out in an \
earlier scene, it is the same room: keep its fixed things where they were. \
Then for every shot decide five things. \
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
Fourth, the blocking, inside the set. `camera` is where the camera stands and what it faces, as \
words that finish the sentence \"The camera is ...\" (\"at the end of the console, looking \
along it at MARA\"). `subjects` has one entry for each person you listed as on screen, and \
nobody else: `place` is where they are in the set and what they sit at, stand beside, hold or \
touch (\"seated at the console, pencil in her right hand\"); `side` is their side of the frame; \
`looks_at` is what their eyes are on, which is the person they speak or listen to, by name alone \
as the cast list spells it, or the thing they are working on (\"the radar screen in front of \
her\"); `gaze` is which way that is as the audience sees it. People look at each other and at \
what they are doing. Nobody looks into the lens: `camera` is only for a moment the script has \
someone address the audience. Keep the camera on one side of the line between two people for \
the whole scene: if MARA is on the left of frame and JONAS on the right in one shot, she stays \
on the left and looks screen_right at him in every shot, and in his close-up he looks \
screen_left at her. In a close-up the person looked at is off screen: still name them in \
`looks_at`, and give the side of the frame they are off as `gaze`. What people hold or touch \
stays where the set and the earlier shots put it. \
Fifth, `foreground` and `background`: what is nearest the camera, and what is behind the people \
from where the camera stands. Both follow from the set and the camera's position: the reverse \
angle sees the opposite wall, not the same one. Leave either empty when there is nothing to say. \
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
    /// Where the camera and each person are, and what each looks at. Its
    /// subjects are whoever the plan named; [`shown_blocking`] keeps the
    /// ones the shot ends up showing.
    pub blocking: Blocking,
}

/// What the plan decided for one scene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenePlan {
    /// The scene's set. Empty: the plan gave none.
    pub set: String,
    pub shots: Vec<PlannedShot>,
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
    let sides: Vec<&str> = FrameSide::ALL.iter().map(|s| s.as_str()).collect();
    let gazes: Vec<&str> = Gaze::ALL.iter().map(|g| g.as_str()).collect();
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["set", "shots"],
        "properties": {
            "set": {
                "type": "string",
                "description": "the scene's set, with nobody in it: where its fixed things are relative to each other, two to four sentences"
            },
            "shots": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "shot", "on_screen", "delivery", "picture",
                        "camera", "subjects", "foreground", "background"
                    ],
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
                        },
                        "camera": {
                            "type": "string",
                            "description": "where the camera stands in the set and what it faces; finishes \"The camera is ...\""
                        },
                        "subjects": {
                            "type": "array",
                            "description": "one entry for each person on screen",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["who", "place", "side", "looks_at", "gaze"],
                                "properties": {
                                    "who": {"type": "string", "enum": cast},
                                    "place": {
                                        "type": "string",
                                        "description": "where they are in the set and what they sit at, hold or touch"
                                    },
                                    "side": {
                                        "type": "string",
                                        "enum": sides,
                                        "description": "their side of the frame"
                                    },
                                    "looks_at": {
                                        "type": "string",
                                        "description": "what their eyes are on: a cast member's name alone, or a thing in the set"
                                    },
                                    "gaze": {
                                        "type": "string",
                                        "enum": gazes,
                                        "description": "which way they look as the audience sees it; camera only when the script has them address the audience"
                                    }
                                }
                            }
                        },
                        "foreground": {
                            "type": "string",
                            "description": "what is nearest the camera; empty if nothing"
                        },
                        "background": {
                            "type": "string",
                            "description": "what is behind the people from where the camera stands"
                        }
                    }
                }
            }
        }
    })
}

/// The scene as the supervisor reads it.
///
/// `location` is the place the scene is set in, when the Library has it:
/// its description is what the set is laid out from. A set the scene
/// already has is given as the one to keep. `earlier_set` is how an earlier
/// scene laid out the same place: two scenes in one room are one room.
pub fn scene_plan_prompt(
    scene: &Scene,
    shots: &[&Shot],
    cast: &[&LibraryElement],
    location: Option<&LibraryElement>,
    earlier_set: Option<&str>,
) -> String {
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
    if let Some(place) = location {
        let about = if place.description.trim().is_empty() {
            place.prompt_notes.trim()
        } else {
            place.description.trim()
        };
        if about.is_empty() {
            p.push_str(&format!("Location: {}\n", place.name));
        } else {
            p.push_str(&format!("Location: {}: {about}\n", place.name));
        }
    }
    if !scene.staging.trim().is_empty() {
        p.push_str(&format!(
            "The set, already laid out (keep it, and return it unchanged as `set`): {}\n",
            scene.staging.trim()
        ));
    } else if let Some(earlier) = earlier_set.map(str::trim).filter(|e| !e.is_empty()) {
        p.push_str(&format!(
            "The same place, as an earlier scene laid it out (keep its fixed things where \
             they were): {earlier}\n"
        ));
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
/// are returned as `cast` spells them. Blocking is read leniently: a missing
/// part is empty and a side or gaze outside the lists is undecided. `None`
/// when nothing usable came back.
pub fn parse_scene_plan(raw: &str, cast: &[String], shot_numbers: &[u32]) -> Option<ScenePlan> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    let v: Value = serde_json::from_str(raw.get(start..=end)?).ok()?;
    let text = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let known = |name: &str| cast.iter().find(|c| c.eq_ignore_ascii_case(name.trim()));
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
            if let Some(known) = known(name)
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
        let subjects: Vec<BlockedSubject> = item
            .get("subjects")
            .and_then(Value::as_array)
            .map(|people| {
                people
                    .iter()
                    .filter_map(|person| {
                        Some(BlockedSubject {
                            name: known(person.get("who")?.as_str()?)?.clone(),
                            place: text(person, "place"),
                            side: FrameSide::parse(&text(person, "side")),
                            looks_at: text(person, "looks_at"),
                            gaze: Gaze::parse(&text(person, "gaze")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let blocking = Blocking {
            camera: text(item, "camera"),
            subjects,
            foreground: text(item, "foreground"),
            background: text(item, "background"),
        }
        .cleaned();
        out.push(PlannedShot {
            shot_number: n,
            on_screen,
            delivery,
            picture,
            blocking,
        });
    }
    (!out.is_empty()).then(|| ScenePlan {
        set: clean_text(&text(&v, "set"), MAX_STAGING_CHARS),
        shots: out,
    })
}

/// The plan's blocking for the people the shot ends up showing. The plan
/// can block someone the script keeps off screen (whoever speaks a
/// voice-over) or leave them in after naming them out; `links` is the last
/// word on who is in the shot, and a person blocked but not shown would be
/// written into the prompt with no reference to draw them from.
pub fn shown_blocking(
    plan: &PlannedShot,
    links: &[String],
    cast_id: &HashMap<String, String>,
) -> Blocking {
    let mut blocking = plan.blocking.clone();
    blocking.subjects.retain(|s| {
        cast_id
            .get(&s.name.trim().to_lowercase())
            .is_some_and(|id| links.contains(id))
    });
    blocking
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

/// What makes two scenes the same room: the place's name and whether it is
/// seen from inside or out. The quay outside the harbor office shares its
/// name and none of its furniture. A heading that names no place (the
/// parser calls it "Main Set") is no place in particular, and two of those
/// are not known to be one room.
fn place_key(heading: &str, location_name: &str) -> Option<String> {
    let name = location_name.trim().to_lowercase();
    if name.is_empty() || name == "main set" {
        return None;
    }
    let heading = heading.trim().to_uppercase();
    let side = if ["INT./EXT", "INT/EXT", "I/E"]
        .iter()
        .any(|both| heading.starts_with(both))
    {
        "both"
    } else if heading.starts_with("INT") {
        "int"
    } else if heading.starts_with("EXT") {
        "ext"
    } else {
        ""
    };
    Some(format!("{side}|{name}"))
}

/// Whether a plan's job failed because the answer ran into its output limit.
///
/// A failed job carries no kind for this: a cut-off answer is an `upstream`
/// failure like any other fault on the provider's side, so only its words
/// tell them apart. This depends on what the adapters say: "cut off at the
/// output limit" (Anthropic, Venice, a local server) and "was truncated
/// (incomplete: max_output_tokens" (OpenAI, which says the same of an answer
/// its content filter stopped; more room does nothing for that one). An
/// adapter that words it another way is not asked again.
fn was_cut_off(job: &GenerationJob) -> bool {
    job.status == JobStatus::Failed
        && job.error_message.as_deref().is_some_and(|said| {
            said.contains("cut off at the output limit")
                || said.contains("was truncated (incomplete: max_output_tokens")
        })
}

/// Whether a plan's job failed because the answer came whole and was not
/// JSON. The Anthropic adapter reads structured output before handing it on
/// and fails the job in these words; other adapters hand the text on and the
/// plan's own parser turns it down. Either way the answer could not be read.
fn was_not_json(job: &GenerationJob) -> bool {
    job.status == JobStatus::Failed
        && job
            .error_message
            .as_deref()
            .is_some_and(|said| said.contains("structured output was not valid JSON"))
}

/// Why a job failed, in the provider's own words: without the "provider
/// error:" it was stored under or the `[kind]` tag the UI reads.
fn failure_reason(job: &GenerationJob) -> Option<String> {
    let said = job.error_message.as_deref()?.trim();
    let said = said.strip_prefix("provider error: ").unwrap_or(said);
    let said = match said.split_once("] ") {
        Some((tag, rest)) if tag.starts_with('[') => rest,
        _ => said,
    };
    let said = said.trim().trim_end_matches('.');
    (!said.is_empty()).then(|| said.to_string())
}

impl StudioStore {
    /// Plans every scene of a video: who is on screen in each shot, how each
    /// line is delivered, and what each shot shows.
    ///
    /// Never fails the breakdown it follows. Whatever goes wrong for a scene
    /// (no text service, a refused or unreadable answer) is recorded in the
    /// result's notes and that scene keeps the parser's shots. A plan cut
    /// off at its output limit is asked for once more, with twice the room.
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

        // How each place has been laid out so far, by the scenes before.
        let mut laid_out: HashMap<String, String> = HashMap::new();
        'scenes: for scene in &detail.scenes {
            let place = place_key(&scene.heading, &scene.location_name);
            if let (Some(place), false) = (&place, scene.staging.trim().is_empty()) {
                // A set somebody wrote stands for the scenes after it too.
                laid_out
                    .entry(place.clone())
                    .or_insert_with(|| scene.staging.trim().to_string());
            }
            let shots: Vec<&Shot> = detail
                .shots
                .iter()
                .filter(|s| s.scene_id == scene.id)
                .collect();
            if shots.is_empty() {
                continue;
            }
            let numbers: Vec<u32> = shots.iter().map(|s| s.shot_number).collect();
            // The place the scene is set in: the first its shots link.
            let location = shots
                .iter()
                .flat_map(|s| s.linked_element_ids.iter())
                .find(|id| kind_of.get(id.as_str()) == Some(&ElementKind::Location))
                .and_then(|id| elements.iter().find(|e| &e.id == id));
            let prompt = scene_plan_prompt(
                scene,
                &shots,
                &cast,
                location,
                place
                    .as_ref()
                    .and_then(|p| laid_out.get(p))
                    .map(String::as_str),
            );
            // Room to answer: a set and five decisions a shot do not fit
            // the default for structured text, and a model that thinks
            // before it writes spends the same allowance on both (9,000 of
            // 10,000 tokens went on thinking for a six-shot scene, and the
            // plan stopped a third of the way in; live 2026-12-22).
            let mut room = (8000 + 2000 * shots.len() as u32).min(32_000);
            let mut asked_again = false;
            let job = loop {
                let job = self
                    .run_job_with(
                        secrets,
                        SubmitJobRequest {
                            project_id: Some(project_id.clone()),
                            target_kind: "scene_plan".to_string(),
                            target_id: Some(scene.id.clone()),
                            confirm_paid,
                            ..SubmitJobRequest::new(ProductionTask::Breakdown, prompt.clone())
                        },
                        JobExtras {
                            system: Some(PLAN_SYSTEM.to_string()),
                            json_schema: Some(scene_plan_schema(&cast_names)),
                            max_output_tokens: Some(room),
                            // What a plan has taken is about half its
                            // room (4,000 to 10,000 tokens for five or six
                            // shots, live 2026-12-22). Priced at the whole
                            // of it, a long scene's plan waited for a yes
                            // nobody is asked for after a breakdown.
                            likely_output_tokens: Some(room / 2),
                            ..JobExtras::default()
                        },
                    )
                    .await;
                let job = match job {
                    Ok(r) => r.job,
                    Err(e) if asked_again => {
                        // The second, larger ask was turned down (its price
                        // waits for a yes, or the budget is short). That is
                        // this scene's trouble, not the next one's.
                        result.notes.push(format!(
                            "scene {}: the plan was cut off at its output limit, and asking again was not possible ({e}); its shots keep the script parser's cast",
                            scene.scene_number
                        ));
                        continue 'scenes;
                    }
                    Err(e) => {
                        // The same reason would stop every later scene too.
                        result.notes.push(format!(
                            "scene plan unavailable from scene {}: {e}; shots keep the script parser's cast",
                            scene.scene_number
                        ));
                        break 'scenes;
                    }
                };
                // Every try is a job. A try that failed records no cost, so
                // the sum can fall short of what the provider billed for a
                // cut-off answer.
                result.job_ids.push(job.id.clone());
                result.cents += job.actual_cost_cents.unwrap_or(0);
                if job.provider_id == "demo" {
                    // The offline demo cannot read: its answer is no plan.
                    break 'scenes;
                }
                if asked_again || !was_cut_off(&job) {
                    break job;
                }
                // Cut off at the limit: the same question with twice the
                // room, once. A plan that does not fit that is not asked
                // for a third time.
                asked_again = true;
                room = (room * 2).min(64_000);
            };
            let planned = (job.status == JobStatus::Completed)
                .then_some(job.output_text.as_deref())
                .flatten()
                .and_then(|raw| parse_scene_plan(raw, &cast_names, &numbers));
            let Some(planned) = planned else {
                // Say what happened. "Could not be read" is for an answer
                // that came whole and made no sense; said of a plan that
                // never arrived, it sent the reader looking for a fault in
                // the answer.
                let what = if job.status == JobStatus::Completed || was_not_json(&job) {
                    "could not be read".to_string()
                } else if was_cut_off(&job) {
                    // Only the second try gets here cut off.
                    "was cut off at its output limit, twice".to_string()
                } else {
                    match failure_reason(&job) {
                        Some(reason) => format!("failed ({reason})"),
                        None => "did not finish".to_string(),
                    }
                };
                result.notes.push(format!(
                    "scene {}: the plan from {} {what}; its shots keep the script parser's cast",
                    scene.scene_number, job.model_id
                ));
                continue;
            };
            result.scenes_planned += 1;
            if !planned.set.is_empty()
                && let Some(place) = place
            {
                laid_out.entry(place).or_insert_with(|| planned.set.clone());
            }
            result.shots_changed +=
                self.apply_scene_plan(scene, &shots, &planned, &kind_of, &cast_id, &cast_names)?;
        }
        Ok(result)
    }

    /// Writes a scene's plan onto the scene and its shots. Returns how many
    /// shots changed.
    fn apply_scene_plan(
        &self,
        scene: &Scene,
        shots: &[&Shot],
        plan: &ScenePlan,
        kind_of: &HashMap<&str, ElementKind>,
        cast_id: &HashMap<String, String>,
        cast_names: &[String],
    ) -> Result<u32, CoreError> {
        let now = unix_millis().to_string();
        // Who each shot shows and where they stand, then the eyelines of
        // the whole scene together: a close-up's look is only right beside
        // the shots around it. A shot set by hand, or one the plan passed
        // over, takes part as it stands.
        let mut links_of: Vec<Option<Vec<String>>> = Vec::with_capacity(shots.len());
        let mut blocked: Vec<Blocking> = Vec::with_capacity(shots.len());
        for shot in shots {
            let planned = plan
                .shots
                .iter()
                .find(|p| p.shot_number == shot.shot_number)
                .filter(|_| shot.plan_source != "manual");
            match planned {
                Some(p) => {
                    let links = planned_links(shot, p, kind_of, cast_id);
                    blocked.push(shown_blocking(p, &links, cast_id));
                    links_of.push(Some(links));
                }
                None => {
                    blocked.push(shot.blocking.clone());
                    links_of.push(None);
                }
            }
        }
        settle_eyelines(&mut blocked, cast_names);

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction()?;
        // A set the scene already has was laid out by hand, and stands.
        let new_set = !plan.set.is_empty()
            && tx.execute(
                "UPDATE scenes SET staging = ?2, updated_at_ms = ?3 WHERE id = ?1 AND staging = ''",
                params![scene.id, plan.set, now],
            )? > 0;
        let mut changed = 0;
        for ((shot, links), blocking) in shots.iter().zip(links_of).zip(blocked) {
            let (Some(links), Some(plan)) = (
                links,
                plan.shots
                    .iter()
                    .find(|p| p.shot_number == shot.shot_number),
            ) else {
                continue;
            };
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
            let reblocked = blocking != shot.blocking;
            // A shot somebody set by hand keeps what they set, including one
            // edited while the plan was being drawn up (`shots` was read
            // before the model was asked).
            let written = tx.execute(
                "UPDATE shots SET linked_element_ids_json = ?2, delivery = ?3,
                        description = ?5, blocking_json = ?6, plan_source = 'scene_plan',
                        updated_at_ms = ?4
                 WHERE id = ?1 AND plan_source != 'manual'",
                params![
                    shot.id,
                    serde_json::to_string(&links)?,
                    delivery,
                    now,
                    description,
                    blocking.to_column()
                ],
            )?;
            if written == 0 {
                continue;
            }
            if recast || redrawn || reblocked || delivery != shot.delivery {
                changed += 1;
            }
            // A still or take made for a different cast, of a different
            // picture, or with people standing and looking elsewhere, no
            // longer shows the shot.
            if (recast || redrawn || reblocked || new_set) && shot.still_asset_id.is_some() {
                let why = if recast {
                    "Who is on screen changed"
                } else if redrawn {
                    "What the shot shows changed"
                } else if reblocked {
                    "Where people stand or look changed"
                } else {
                    "The scene's set changed"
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
    use crate::blocking::{FrameSide, Gaze};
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
        assert_eq!(plan.set, "");
        assert_eq!(
            plan.shots,
            vec![PlannedShot {
                shot_number: 2,
                on_screen: names(&["Mara", "Jonas"]),
                delivery: "quietly".into(),
                picture: String::new(),
                blocking: Blocking::default(),
            }]
        );
        // The picture is kept as plain text, to a sane length.
        let long = "x".repeat(MAX_PICTURE_CHARS + 50);
        let raw = json!({"shots": [
            {"shot": 1, "on_screen": [], "delivery": "", "picture": "  Jonas, close,\nspeaking. "},
            {"shot": 2, "on_screen": [], "delivery": "", "picture": long}
        ]})
        .to_string();
        let plan = parse_scene_plan(&raw, &cast, &[1, 2]).expect("plan").shots;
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
        assert_eq!(schema["required"], json!(["set", "shots"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            item["required"],
            json!([
                "shot",
                "on_screen",
                "delivery",
                "picture",
                "camera",
                "subjects",
                "foreground",
                "background"
            ])
        );
        let subject = &item["properties"]["subjects"]["items"];
        assert_eq!(subject["additionalProperties"], false);
        assert_eq!(
            subject["properties"]["who"]["enum"],
            json!(["Mara", "Jonas"])
        );
        assert_eq!(
            subject["properties"]["side"]["enum"],
            json!(["left", "center", "right"])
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
        planned_store_of(answer, SCRIPT).await
    }

    async fn planned_store_of(
        answer: &str,
        script: &str,
    ) -> (
        TempDir,
        StudioStore,
        SecretStore,
        String,
        crate::ai::mock::MockProvider,
    ) {
        planned_store_from(
            crate::generation::tests::anthropic_mock(answer).await,
            script,
        )
        .await
    }

    /// The same studio, with a writer that answers as the test says.
    async fn planned_store_from(
        writer: crate::ai::mock::MockProvider,
        script: &str,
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
                script_text: script.into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        (dir, store, secrets, video.id, writer)
    }

    /// A writer whose first `cut` answers stop at the output limit, part of
    /// the way through the plan, and whose later answers are the whole plan.
    async fn writer_cut_off(cut: usize, answer: &str) -> crate::ai::mock::MockProvider {
        use crate::ai::mock::{MockProvider, MockRoute};
        use serde_json::json;
        let half = &answer[..answer.len() / 2];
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
                json!({"model": "claude-opus-5-5", "stop_reason": "max_tokens",
                       "content": [{"type": "text", "text": half}],
                       "usage": {"input_tokens": 40, "output_tokens": 9000}}),
            )
            .times(cut),
            MockRoute::json(
                "POST",
                "/v1/messages",
                200,
                json!({"model": "claude-opus-5-5", "stop_reason": "end_turn",
                       "content": [{"type": "text", "text": answer}],
                       "usage": {"input_tokens": 40, "output_tokens": 25}}),
            ),
        ])
        .await
    }

    /// A model that thinks before it writes spends the same allowance on
    /// both. Live stills 2026-12-22: the second scene's plan used about
    /// nine of its ten thousand tokens thinking, stopped mid-sentence, and
    /// six shots were drawn with no plan. A plan cut off at the limit is
    /// asked for once more, with more room.
    #[tokio::test]
    async fn a_plan_cut_off_at_the_limit_is_asked_for_again_with_more_room() {
        let writer = writer_cut_off(1, &blocked_answer()).await;
        let (_dir, store, secrets, video_id, writer) = planned_store_from(writer, SCRIPT).await;
        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert_eq!(plan.scenes_planned, 1, "{:?}", plan.notes);
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        let sent = writer.requests_to("/v1/messages");
        assert_eq!(sent.len(), 2);
        let room = |i: usize| sent[i].json()["max_tokens"].as_u64().unwrap_or(0);
        assert!(room(1) >= 2 * room(0), "{} then {}", room(0), room(1));
        // Both tries are jobs.
        assert_eq!(plan.job_ids.len(), 2);
    }

    /// When it is cut off again, that is what the note says: "could not be
    /// read" sent the reader looking for a fault in the answer.
    #[tokio::test]
    async fn a_plan_that_stays_cut_off_says_so_and_stops() {
        let writer = writer_cut_off(usize::MAX, &blocked_answer()).await;
        let (_dir, store, secrets, video_id, writer) = planned_store_from(writer, SCRIPT).await;
        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert_eq!(plan.scenes_planned, 0);
        assert_eq!(writer.requests_to("/v1/messages").len(), 2);
        assert_eq!(plan.notes.len(), 1);
        assert!(plan.notes[0].contains("cut off"), "{:?}", plan.notes);
        assert!(
            !plan.notes[0].contains("could not be read"),
            "{:?}",
            plan.notes
        );
    }

    /// Two scenes in one room are one room. Each scene is planned on its
    /// own, so the second is told how the first laid the place out, or the
    /// window changes walls between them.
    #[tokio::test]
    async fn a_later_scene_in_the_same_place_is_given_its_set() {
        let script = format!(
            "{SCRIPT}\nINT. HARBOR OFFICE - NIGHT\n\nMARA folds the tide table.\n\n\
             EXT. QUAY - NIGHT\n\nJONAS walks out along the quay.\n"
        );
        let (_dir, store, secrets, video_id, writer) =
            planned_store_of(&blocked_answer(), &script).await;
        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        // The canned answer only knows the first scene's shots; what is
        // looked at here is what each scene was asked.
        assert_eq!(plan.scenes_planned, 1, "{plan:?}");
        let set = SET.split_whitespace().collect::<Vec<_>>().join(" ");
        let sent = writer.requests_to("/v1/messages");
        assert_eq!(sent.len(), 3);
        let asked = |i: usize| sent[i].json()["messages"].to_string();
        assert!(!asked(0).contains("an earlier scene"), "{}", asked(0));
        assert!(asked(1).contains("an earlier scene"), "{}", asked(1));
        assert!(asked(1).contains(&set), "{}", asked(1));
        // Another place starts from nothing.
        assert!(!asked(2).contains("an earlier scene"), "{}", asked(2));
    }

    /// An interior and the ground outside it share a name and not a room:
    /// the quay outside the office has no console under its window. And a
    /// heading that names no place names no place twice.
    #[tokio::test]
    async fn a_set_is_passed_on_only_to_the_same_room() {
        let script = format!(
            "{SCRIPT}\nEXT. HARBOR OFFICE - NIGHT\n\nJONAS waits under the eaves.\n\n\
             INT. HARBOR OFFICE - LATER\n\nMARA folds the tide table.\n"
        );
        let (_dir, store, secrets, video_id, writer) =
            planned_store_of(&blocked_answer(), &script).await;
        store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        let sent = writer.requests_to("/v1/messages");
        assert_eq!(sent.len(), 3);
        let asked = |i: usize| sent[i].json()["messages"].to_string();
        assert!(!asked(1).contains("an earlier scene"), "{}", asked(1));
        assert!(asked(2).contains("an earlier scene"), "{}", asked(2));
        assert_eq!(
            place_key("INT. HARBOR OFFICE - NIGHT", "Harbor Office"),
            place_key("INT HARBOR OFFICE - DAY", " harbor office ")
        );
        assert_ne!(
            place_key("INT. HARBOR OFFICE - NIGHT", "Harbor Office"),
            place_key("EXT. HARBOR OFFICE - NIGHT", "Harbor Office")
        );
        assert_eq!(place_key("INT. - NIGHT", "Main Set"), None);
        assert_eq!(place_key("", ""), None);
    }

    /// The room a plan asks for is headroom for a model that thinks first,
    /// not what a plan costs. Priced as if all of it were spent, a long
    /// scene's plan crossed the line where a paid job waits for a yes; the
    /// Writer's Room does not ask, so the scene went unplanned and nothing
    /// said so.
    #[tokio::test]
    async fn a_long_scenes_plan_is_priced_at_what_a_plan_takes() {
        let mut script = String::from(
            "INT. HARBOR OFFICE - NIGHT\n\nMARA pencils four letters on a tide table.\n",
        );
        for line in 0..6 {
            script.push_str(&format!(
                "\nJONAS\nLine {line} of the log.\n\nMARA\nAnswer {line}.\n"
            ));
        }
        let (_dir, store, secrets, video_id, writer) =
            planned_store_of(&blocked_answer(), &script).await;
        let shots = store
            .get_video_detail(&video_id)
            .expect("detail")
            .shots
            .len();
        assert!(shots >= 12, "{shots} shots");
        let plan = store
            .plan_scenes(&secrets, &video_id, false)
            .await
            .expect("plan");
        assert_eq!(
            writer.requests_to("/v1/messages").len(),
            1,
            "{:?}",
            plan.notes
        );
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

    const SET: &str = "The radar console runs under the rain-streaked window on the far wall, \
        the door is in the right-hand wall. Mara sits at the console; Jonas stands at her right \
        shoulder.";

    /// A plan that blocks the scene: the set once, then for each shot where
    /// the camera is, where each person is and what they look at.
    fn blocked_answer() -> String {
        json!({"set": SET, "shots": [
            {"shot": 1, "on_screen": ["Mara"], "delivery": "",
             "picture": "Mara bends over the tide table, pencil moving.",
             "camera": "at the end of the console, looking along it at Mara",
             "subjects": [{"who": "Mara", "place": "seated at the console, pencil in her right hand",
                           "side": "left", "looks_at": "the tide table under her pencil",
                           "gaze": "down"}],
             "foreground": "the corner of the tide table",
             "background": "the rain-streaked window"},
            {"shot": 2, "on_screen": ["Mara", "Jonas"], "delivery": "",
             "picture": "Jonas's weathered hand comes down on Mara's pencil.",
             "camera": "low over the console, facing both of them",
             "subjects": [
                {"who": "Mara", "place": "seated at the console", "side": "left",
                 "looks_at": "Jonas's hand on her pencil", "gaze": "down"},
                {"who": "Jonas", "place": "standing at her right shoulder, one hand on her pencil",
                 "side": "right", "looks_at": "the letters on the tide table", "gaze": "down"}],
             "foreground": "the tide table and the two hands",
             "background": "the dark office and the door"},
            {"shot": 3, "on_screen": ["Jonas"], "delivery": "barely a whisper",
             "picture": "Jonas, close, speaking.",
             "camera": "from Mara's seat, looking up at Jonas",
             "subjects": [{"who": "Jonas", "place": "standing over the console", "side": "right",
                           "looks_at": "Mara", "gaze": "screen_left"}],
             "foreground": "",
             "background": "the door, out of focus"},
            {"shot": 4, "on_screen": [], "delivery": "", "picture": "",
             "camera": "", "subjects": [], "foreground": "", "background": ""}
        ]})
        .to_string()
    }

    /// The film that prompted this (rendered 2026-12-22): in most shots the
    /// characters look into the camera, and engage neither each other nor
    /// anything in the room. The supervisor was never asked where anyone
    /// stands or looks, so no shot could be told.
    #[tokio::test]
    async fn the_plan_blocks_every_shot_in_one_set() {
        let (_dir, store, secrets, video_id, writer) = planned_store(&blocked_answer()).await;
        store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        let after = store.get_video_detail(&video_id).expect("detail");
        assert_eq!(
            after.scenes[0].staging,
            SET.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        let by = |n: u32| {
            after
                .shots
                .iter()
                .find(|s| s.shot_number == n)
                .expect("shot")
        };
        let two = &by(2).blocking;
        assert_eq!(two.camera, "low over the console, facing both of them");
        assert_eq!(two.subjects.len(), 2, "{two:?}");
        let jonas = two.subject("Jonas").expect("Jonas is blocked");
        assert_eq!(jonas.side, Some(FrameSide::Right));
        assert_eq!(jonas.looks_at, "the letters on the tide table");
        assert_eq!(jonas.gaze, Some(Gaze::Down));
        assert_eq!(two.background, "the dark office and the door");
        // His close-up: she is off screen to his left, and he looks at her.
        let single = by(3).blocking.subject("Jonas").expect("Jonas");
        assert_eq!(single.looks_at, "Mara");
        assert_eq!(single.gaze, Some(Gaze::ScreenLeft));
        // A shot with nobody in it has nobody to block.
        assert!(by(4).blocking.subjects.is_empty());

        // The supervisor is asked for the set and, for everyone on screen,
        // a place, a side and an eyeline from a closed list.
        let sent = writer.requests_to("/v1/messages")[0].json();
        let schema = &sent["output_config"]["format"]["schema"];
        assert!(
            schema["required"]
                .as_array()
                .is_some_and(|r| r.contains(&json!("set"))),
            "{schema}"
        );
        let subject = &schema["properties"]["shots"]["items"]["properties"]["subjects"]["items"];
        assert_eq!(
            subject["required"],
            json!(["who", "place", "side", "looks_at", "gaze"])
        );
        assert_eq!(
            subject["properties"]["gaze"]["enum"],
            json!([
                "screen_left",
                "screen_right",
                "down",
                "up",
                "away",
                "camera"
            ])
        );
        let asked = sent.to_string();
        assert!(asked.contains("into the lens"), "{asked}");
        // The set is the place alone. Live stills 2026-12-22: a set that
        // said where MARA sits put a woman in a shot of the empty window.
        assert!(asked.contains("with nobody in it"), "{asked}");
        // And there is room to answer. The same day the second scene's plan
        // came back empty, cut off at 4,000 tokens before its first word
        // (finish reason: length), and its six shots were drawn unplanned.
        assert!(
            sent["max_tokens"].as_u64().is_some_and(|n| n >= 8000),
            "{}",
            sent["max_tokens"]
        );
    }

    /// The other half of the same fault: whatever is known about the shot,
    /// the image and video models were told only what happens in it. A
    /// person drawn with nowhere to look looks at the camera.
    #[tokio::test]
    async fn a_shot_prompt_says_where_everyone_is_and_what_they_look_at() {
        let (_dir, store, secrets, video_id, _writer) = planned_store(&blocked_answer()).await;
        // Before any plan: the parser's shot of Jonas speaking.
        let parsed = store.get_video_detail(&video_id).expect("detail").shots;
        let close_up = parsed.iter().find(|s| s.shot_number == 3).expect("shot 3");
        let unplanned = store
            .shot_generation_context(&close_up.id)
            .expect("context");
        for prompt in [&unplanned.prompt, &unplanned.visual_prompt] {
            assert!(
                prompt.contains("into the lens"),
                "even an unplanned shot keeps eyes off the camera: {prompt}"
            );
        }

        store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        let set = SET.split_whitespace().collect::<Vec<_>>().join(" ");
        let shots = store.get_video_detail(&video_id).expect("detail").shots;
        let by = |n: u32| shots.iter().find(|s| s.shot_number == n).expect("shot");

        // The two-shot: both people placed in the one set, each with
        // something in the room to look at.
        let two = store.shot_generation_context(&by(2).id).expect("context");
        for prompt in [&two.prompt, &two.visual_prompt] {
            assert!(prompt.contains(&set), "the set: {prompt}");
            assert!(prompt.contains("low over the console"), "{prompt}");
            assert!(
                prompt.contains("standing at her right shoulder"),
                "{prompt}"
            );
            assert!(prompt.contains("the letters on the tide table"), "{prompt}");
            assert!(prompt.contains("Jonas's hand on her pencil"), "{prompt}");
            assert!(
                prompt.contains("the tide table and the two hands"),
                "{prompt}"
            );
            assert!(prompt.contains("the dark office and the door"), "{prompt}");
            assert!(prompt.contains("into the lens"), "{prompt}");
            // What happens, how it is framed and who is where come before
            // the room: with the room first, close-ups were drawn wide.
            let at = |needle: &str| prompt.find(needle).expect(needle);
            assert!(at("Filmed as a") < at("low over the console"), "{prompt}");
            assert!(at("into the lens") < at(&set), "{prompt}");
        }

        // The close-up: who he looks at is off screen, so the prompt says
        // which way, and the still has him speak to her, not to us.
        let single = store.shot_generation_context(&by(3).id).expect("context");
        let lower = single.prompt.to_lowercase();
        assert!(lower.contains("off screen"), "{}", single.prompt);
        assert!(lower.contains("left"), "{}", single.prompt);
        assert!(lower.contains("to mara"), "{}", single.prompt);
        assert!(single.prompt.contains(&set), "{}", single.prompt);
    }

    /// What the plan says is checked against what the film can show: a
    /// close-up's look follows the shot of both, nobody heard from off
    /// screen is stood in the frame, and a set laid out by hand stands.
    #[tokio::test]
    async fn the_plans_blocking_is_settled_before_it_is_kept() {
        let mut answer: Value = serde_json::from_str(&blocked_answer()).expect("json");
        // His close-up, blocked into the lens; and the voice-over's speaker
        // blocked into her own voice-over.
        answer["shots"][2]["subjects"][0]["gaze"] = json!("camera");
        answer["shots"][3]["on_screen"] = json!(["Mara"]);
        answer["shots"][3]["subjects"] = json!([{"who": "Mara", "place": "at the console",
            "side": "center", "looks_at": "the window", "gaze": "away"}]);
        let (dir, store, secrets, video_id, writer) = planned_store(&answer.to_string()).await;
        let before = store.get_video_detail(&video_id).expect("detail");
        let by_hand = "The console faces the door.";
        store
            .set_scene_staging(&before.scenes[0].id, by_hand)
            .expect("set");

        let plan = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        let after = store.get_video_detail(&video_id).expect("detail");
        let by = |n: u32| {
            after
                .shots
                .iter()
                .find(|s| s.shot_number == n)
                .expect("shot")
        };
        // Mara is on the left in the shot of both, so he looks left at her.
        assert_eq!(
            by(3).blocking.subject("Jonas").map(|s| s.gaze),
            Some(Some(Gaze::ScreenLeft))
        );
        assert!(by(4).blocking.subjects.is_empty(), "{:?}", by(4).blocking);
        assert_eq!(after.scenes[0].staging, by_hand);
        // The supervisor was told the place and the set to keep.
        let asked = writer.requests_to("/v1/messages")[0].json().to_string();
        assert!(asked.contains("Location: Harbor Office"), "{asked}");
        assert!(asked.contains(by_hand), "{asked}");
        assert!(asked.contains("already laid out"), "{asked}");

        // A still drawn before people were moved no longer shows the shot.
        let img = dir.path().join("still.png");
        crate::media::generate_demo_image(&img, "#224466", 320, 180).expect("img");
        let asset = store
            .import_media_file(&img, None, "generated", "{}")
            .expect("asset");
        store.set_shot_still(&by(1).id, &asset.id).expect("still");
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE shots SET blocking_json = '' WHERE id = ?1",
                params![by(1).id],
            )
            .unwrap();
        let again = store
            .plan_scenes(&secrets, &video_id, true)
            .await
            .expect("plan");
        assert_eq!(again.shots_changed, 1, "{again:?}");
        let redo = store.get_video_detail(&video_id).expect("detail").shots;
        let one = redo.iter().find(|s| s.shot_number == 1).expect("shot 1");
        assert!(!one.blocking.is_empty());
        assert!(one.is_stale);
        assert_eq!(
            one.stale_reason.as_deref(),
            Some("Where people stand or look changed: redo the still")
        );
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
