// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Script-first production structure (`Video` / Episode -> `Scene` -> `Shot`),
//! deterministic `.txt`/`.md`/`.fountain` screenplay parser, and the guided
//! "Next Step" Production Readiness evaluator.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ai::RefRole;
use crate::blocking::{Blocking, MAX_STAGING_CHARS, clean_text};
use crate::error::CoreError;
use crate::generation::LabeledRef;
use crate::library::{CreateElementRequest, ElementKind};
use crate::media::MediaKind;
use crate::refpack::{PackElement, PackView, ViewRole, build_pack};
use crate::storage::{StudioStore, next_id, unix_millis};

/// Maximum screenplay text size accepted by Writer's Room (2 MiB).
pub const MAX_SCRIPT_BYTES: usize = 2 * 1024 * 1024;

/// A single episode, short film, or video inside a ReelMogul Project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Video {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub episode_number: u32,
    pub synopsis: String,
    pub script_text: String,
    pub fps_num: u32,
    pub fps_den: u32,
    pub width: u32,
    pub height: u32,
    pub animatic_asset_id: Option<String>,
    pub animatic_blob_sha256: Option<String>,
    pub scene_count: u32,
    pub shot_count: u32,
    pub storyboarded_shot_count: u32,
    pub created_at_ms: String,
    pub updated_at_ms: String,
}

/// A screenplay scene inside a `Video`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Scene {
    pub id: String,
    pub video_id: String,
    pub scene_number: u32,
    pub heading: String,
    pub location_name: String,
    pub time_of_day: String,
    pub summary: String,
    /// The set: where the scene's fixed things are (the desk, the window,
    /// the door), with nobody in it, so every shot of the scene is drawn in
    /// the same room. From the scene plan or set by hand.
    #[serde(default)]
    pub staging: String,
    pub created_at_ms: String,
    pub updated_at_ms: String,
}

/// An individual storyboarded & shootable shot inside a `Scene`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Shot {
    pub id: String,
    pub scene_id: String,
    pub video_id: String,
    pub shot_number: u32,
    pub title: String,
    pub description: String,
    pub dialogue_speaker: String,
    pub dialogue_line: String,
    pub framing: String,
    pub camera_movement: String,
    pub lens_mm: u32,
    pub lighting_note: String,
    pub duration_ms: u32,
    pub still_asset_id: Option<String>,
    pub still_blob_sha256: Option<String>,
    pub linked_element_ids: Vec<String>,
    pub linked_collection_ids: Vec<String>,
    pub is_stale: bool,
    pub stale_reason: Option<String>,
    pub created_at_ms: String,
    pub updated_at_ms: String,
    /// Audio/video sync: `auto`, `joint` (the video model speaks the line
    /// lip-synced) or `split` (silent/ambient picture + cast-voice TTS).
    #[serde(default = "default_sync_strategy")]
    pub sync_strategy: String,
    /// How the line is delivered ("quietly", "over the radio"), from the
    /// script's parenthetical or the scene plan. Directs the speech take.
    #[serde(default)]
    pub delivery: String,
    /// Who decided what this shot shows: `parser` (the screenplay parser),
    /// `scene_plan` (the script supervisor pass) or `manual` (edited by hand).
    #[serde(default = "default_plan_source")]
    pub plan_source: String,
    /// Where the camera and each person stand in the scene's set, and what
    /// each looks at. Empty: the shot is drawn from its description alone.
    #[serde(default)]
    pub blocking: Blocking,
}

fn default_sync_strategy() -> String {
    "auto".to_string()
}

fn default_plan_source() -> String {
    "parser".to_string()
}

/// Generation inputs for one shot (see `StudioStore::shot_generation_context`).
#[derive(Debug, Clone)]
pub struct ShotGenContext {
    pub project_id: String,
    pub shot: Shot,
    /// Full prompt for stills (includes the dialogue line as action).
    pub prompt: String,
    /// Picture-only prompt for video takes (dialogue goes via audio intent).
    pub visual_prompt: String,
    pub negative_prompt: Option<String>,
    pub references: Vec<LabeledRef>,
    pub audio_mood: String,
}

/// Reference role for a Library element kind.
pub fn ref_role_for(kind: ElementKind) -> RefRole {
    match kind {
        ElementKind::Character | ElementKind::Creature | ElementKind::Costume => RefRole::Character,
        ElementKind::Location => RefRole::Location,
        ElementKind::Style => RefRole::Style,
        _ => RefRole::Object,
    }
}

/// Complete scene-and-shot breakdown returned for Writer's Room / Storyboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VideoDetail {
    pub video: Video,
    pub scenes: Vec<Scene>,
    pub shots: Vec<Shot>,
}

/// Summary returned after parsing & extracting a script into scenes, shots, and cast/locations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ScriptBreakdownResult {
    pub detail: VideoDetail,
    pub extracted_characters: Vec<String>,
    pub extracted_locations: Vec<String>,
    pub created_element_count: u32,
    pub reused_element_count: u32,
    /// What the scene plan did, when the breakdown ran one
    /// ([`StudioStore::breakdown_video`]).
    #[serde(default)]
    pub scene_plan: Option<crate::scene_plan::ScenePlanResult>,
}

/// Individual step inside the guided Production Flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct GuideStep {
    pub id: String,
    pub label: String,
    pub room_id: String,
    /// `"complete"`, `"current"`, or `"upcoming"`.
    pub status: String,
    pub summary: String,
}

/// Collapsible Apple-style "Next Step" Production Guide payload so users are never lost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProductionGuide {
    pub project_id: String,
    pub completed_count: u32,
    pub total_count: u32,
    pub next_step_title: String,
    pub next_step_detail: String,
    pub next_step_room: String,
    pub next_step_cta: String,
    pub steps: Vec<GuideStep>,
}

/// Request payload for creating a new Video / Episode inside a Project.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct CreateVideoRequest {
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub synopsis: String,
    #[serde(default)]
    pub script_text: String,
}

/// Request payload for updating a Shot's camera, timing, dialogue, or linked references.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct UpdateShotRequest {
    pub shot_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub dialogue_speaker: String,
    #[serde(default)]
    pub dialogue_line: String,
    #[serde(default = "default_framing")]
    pub framing: String,
    #[serde(default = "default_camera")]
    pub camera_movement: String,
    #[serde(default = "default_lens")]
    pub lens_mm: u32,
    #[serde(default)]
    pub lighting_note: String,
    #[serde(default = "default_duration_ms")]
    pub duration_ms: u32,
    #[serde(default)]
    pub linked_element_ids: Vec<String>,
    #[serde(default)]
    pub linked_collection_ids: Vec<String>,
    /// `auto`, `joint` or `split`; omitted = unchanged.
    #[serde(default)]
    pub sync_strategy: Option<String>,
    /// Where everyone stands and looks; omitted = unchanged.
    #[serde(default)]
    pub blocking: Option<Blocking>,
}

fn default_framing() -> String {
    "Medium".to_string()
}

fn default_camera() -> String {
    "Static".to_string()
}

fn default_lens() -> u32 {
    35
}

fn default_duration_ms() -> u32 {
    2500
}

/// Pure-function parsed representation of a `.txt`/`.md`/`.fountain` screenplay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScreenplay {
    pub characters: Vec<String>,
    pub locations: Vec<String>,
    pub scenes: Vec<ParsedScene>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScene {
    pub heading: String,
    pub location_name: String,
    pub time_of_day: String,
    pub summary: String,
    pub shots: Vec<ParsedShot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShot {
    pub title: String,
    pub description: String,
    pub dialogue_speaker: String,
    pub dialogue_line: String,
    pub framing: String,
    pub camera_movement: String,
    pub lens_mm: u32,
    pub duration_ms: u32,
    pub character_names: Vec<String>,
    /// The cue's parenthetical ("whispering"), if any.
    pub delivery: String,
}

/// Appended to every shot prompt: one continuous, clean film frame.
pub const CLEAN_FRAME: &str = "One continuous cinematic shot filling the whole frame: no on-screen text, captions, subtitles, labels, slates, timecodes, watermarks, split screens or panels";

/// Whether `text` names `name` as a whole word (case-insensitive; matches
/// possessives like "JONAS'S" and names followed by punctuation).
pub fn mentions_name(text: &str, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    if name.is_empty() {
        return false;
    }
    let hay = text.to_lowercase();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(pos) = hay[from..].find(&name) {
        let start = from + pos;
        let end = start + name.len();
        let before_ok = hay[..start].chars().next_back().is_none_or(|c| !is_word(c));
        let after_ok = hay[end..].chars().next().is_none_or(|c| !is_word(c));
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

/// Deterministically parses `.txt`, `.md`, or `.fountain` screenplays into
/// structured Scenes, Shots, Characters, and Locations with zero AI latency or cost.
pub fn parse_screenplay(raw_script: &str) -> ParsedScreenplay {
    let lines: Vec<&str> = raw_script.lines().collect();
    let mut scenes: Vec<ParsedScene> = Vec::new();
    let mut char_set: BTreeSet<String> = BTreeSet::new();
    let mut loc_set: BTreeSet<String> = BTreeSet::new();

    let mut current_heading: Option<String> = None;
    let mut current_loc = String::new();
    let mut current_tod = String::new();
    let mut current_lines: Vec<String> = Vec::new();

    let flush_scene = |heading: String,
                       loc: String,
                       tod: String,
                       body: &[String],
                       scenes: &mut Vec<ParsedScene>,
                       char_set: &mut BTreeSet<String>| {
        let parsed_shots = parse_scene_body_into_shots(&heading, &loc, body, char_set);
        let summary = parsed_shots
            .first()
            .map(|s| s.description.clone())
            .unwrap_or_default();
        scenes.push(ParsedScene {
            heading,
            location_name: loc,
            time_of_day: tod,
            summary,
            shots: parsed_shots,
        });
    };

    for raw_line in lines {
        let trimmed = raw_line.trim();
        if let Some((heading, loc, tod)) = parse_scene_heading(trimmed) {
            if let Some(prev_heading) = current_heading.take() {
                flush_scene(
                    prev_heading,
                    std::mem::take(&mut current_loc),
                    std::mem::take(&mut current_tod),
                    &current_lines,
                    &mut scenes,
                    &mut char_set,
                );
                current_lines.clear();
            }
            if !loc.is_empty() {
                loc_set.insert(loc.clone());
            }
            current_heading = Some(heading);
            current_loc = loc;
            current_tod = tod;
        } else {
            current_lines.push(trimmed.to_string());
        }
    }

    if let Some(last_heading) = current_heading.take() {
        flush_scene(
            last_heading,
            current_loc,
            current_tod,
            &current_lines,
            &mut scenes,
            &mut char_set,
        );
    } else {
        // Plain prose fallback: no explicit INT./EXT. headers — create Scene 1 from paragraphs.
        let non_empty: Vec<String> = current_lines
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        if !non_empty.is_empty() {
            let loc = "Main Set".to_string();
            loc_set.insert(loc.clone());
            flush_scene(
                "INT. MAIN SET - DAY".to_string(),
                loc,
                "DAY".to_string(),
                &non_empty,
                &mut scenes,
                &mut char_set,
            );
        }
    }

    ParsedScreenplay {
        characters: char_set.into_iter().collect(),
        locations: loc_set.into_iter().collect(),
        scenes,
    }
}

fn parse_scene_heading(line: &str) -> Option<(String, String, String)> {
    let clean = line.trim_start_matches('#').trim();
    if clean.is_empty() {
        return None;
    }
    let upper = clean.to_ascii_uppercase();
    let prefixes = ["INT./EXT.", "INT/EXT.", "I/E.", "INT.", "EXT.", "SCENE "];
    let matched = prefixes.iter().find(|p| upper.starts_with(*p))?;

    let remainder = clean[matched.len()..].trim();
    let (raw_loc, tod) = if let Some((l, r)) = remainder.rsplit_once(" - ") {
        (l.trim(), r.trim().to_ascii_uppercase())
    } else if let Some((l, r)) = remainder.rsplit_once(" — ") {
        (l.trim(), r.trim().to_ascii_uppercase())
    } else if let Some(r) = remainder
        .strip_prefix("- ")
        .or_else(|| remainder.strip_prefix("— "))
    {
        ("", r.trim().to_ascii_uppercase())
    } else {
        (remainder, "DAY".to_string())
    };
    let loc = title_case_phrase(raw_loc);
    let loc = if loc.is_empty() {
        "Main Set".to_string()
    } else {
        loc
    };
    Some((clean.to_string(), loc, tod))
}

/// A screenplay character cue.
struct Cue {
    /// Who speaks, in title case ("Captain Mara").
    name: String,
    /// The extension that marks the line as heard but not seen: `(V.O.)`,
    /// `(O.S.)` or `(O.C.)`.
    off_screen: Option<&'static str>,
}

impl Cue {
    /// The speaker as stored on the shot, off-screen extension kept.
    fn speaker(&self) -> String {
        match self.off_screen {
            Some(tag) => format!("{} {tag}", self.name),
            None => self.name.clone(),
        }
    }
}

/// The off-screen extension among a cue's parentheticals, if any. Others
/// (`(CONT'D)`) say nothing about who is on screen and are dropped.
fn off_screen_extension(cue_line: &str) -> Option<&'static str> {
    cue_line.split('(').skip(1).find_map(|part| {
        let tag: String = part
            .chars()
            .take_while(|c| *c != ')')
            .filter(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .to_ascii_uppercase();
        match tag.as_str() {
            "VO" => Some("(V.O.)"),
            "OS" => Some("(O.S.)"),
            "OC" => Some("(O.C.)"),
            _ => None,
        }
    })
}

fn character_cue(line: &str) -> Option<Cue> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > 42 {
        return None;
    }
    if trimmed.starts_with('(')
        || trimmed.ends_with(':')
        || trimmed.ends_with('.')
        || trimmed.starts_with("FADE ")
        || trimmed.starts_with("CUT ")
        || trimmed.starts_with("DISSOLVE ")
    {
        return None;
    }
    // The name is what precedes Fountain extensions like "(V.O.)", "(CONT'D)".
    let base = trimmed.split('(').next().unwrap_or(trimmed).trim();
    if base.len() < 2 {
        return None;
    }
    let has_alpha = base.chars().any(|c| c.is_ascii_alphabetic());
    let all_upper_cue = base.chars().all(|c| {
        c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, ' ' | '-' | '\'' | '.')
    });
    if has_alpha && all_upper_cue {
        Some(Cue {
            name: title_case_phrase(base),
            off_screen: off_screen_extension(trimmed),
        })
    } else {
        None
    }
}

fn parse_scene_body_into_shots(
    heading: &str,
    location: &str,
    lines: &[String],
    char_set: &mut BTreeSet<String>,
) -> Vec<ParsedShot> {
    let mut shots: Vec<ParsedShot> = Vec::new();
    // Most recent action paragraph: what the camera sees while a line is said.
    let mut last_action = String::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].trim();
        if line.is_empty() {
            i += 1;
            continue;
        }

        if let Some(cue) = character_cue(line) {
            let speaker = cue.name.clone();
            let cue_start = i;
            i += 1;
            // Skip optional parenthetical like "(whispering)"
            let mut paren_note = String::new();
            while i < lines.len()
                && lines[i].trim().starts_with('(')
                && lines[i].trim().ends_with(')')
            {
                paren_note = lines[i]
                    .trim()
                    .trim_matches(|c| c == '(' || c == ')')
                    .to_string();
                i += 1;
            }
            let mut dialogue_parts = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() {
                if character_cue(&lines[i]).is_some() {
                    break;
                }
                dialogue_parts.push(lines[i].trim().to_string());
                i += 1;
            }
            let dialogue = dialogue_parts.join(" ");
            if !dialogue.is_empty() {
                char_set.insert(speaker.clone());
                let words = dialogue.split_whitespace().count() as u32;
                let dur = (1500 + words.saturating_mul(320)).clamp(2000, 6000);
                if let Some(tag) = cue.off_screen {
                    // Heard, not seen: the camera stays on the last action,
                    // and the speaker is neither named in the frame nor
                    // linked to the shot as visible cast.
                    shots.push(ParsedShot {
                        title: if tag == "(V.O.)" {
                            format!("Voice-over — {location}")
                        } else {
                            format!("Off-screen line — {location}")
                        },
                        description: if last_action.is_empty() {
                            format!("{location}.")
                        } else {
                            last_action.clone()
                        },
                        dialogue_speaker: cue.speaker(),
                        dialogue_line: dialogue,
                        framing: "Medium".to_string(),
                        camera_movement: "Static".to_string(),
                        lens_mm: 35,
                        duration_ms: dur,
                        character_names: Vec::new(),
                        delivery: paren_note.clone(),
                    });
                    continue;
                }
                let how = if paren_note.is_empty() {
                    String::new()
                } else {
                    format!(" ({paren_note})")
                };
                let desc = if last_action.is_empty() {
                    format!("{speaker} speaks{how} in {location}.")
                } else {
                    format!("{speaker} speaks{how}. {last_action}")
                };
                shots.push(ParsedShot {
                    title: format!("{speaker} Close-Up"),
                    description: desc,
                    dialogue_speaker: speaker.clone(),
                    dialogue_line: dialogue,
                    framing: "Close-Up".to_string(),
                    camera_movement: "Slow Dolly In".to_string(),
                    lens_mm: 50,
                    duration_ms: dur,
                    character_names: vec![speaker],
                    delivery: paren_note.clone(),
                });
                continue;
            }
            // Standalone ALL-CAPS marker (e.g., "ACT ONE", "MONTAGE") with no dialogue:
            // keep only the consumed cue lines as an action beat and do NOT skip the next cue!
            let action = lines[cue_start..i]
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !action.is_empty() {
                let is_first = shots.is_empty();
                shots.push(ParsedShot {
                    title: if is_first {
                        format!("Establishing — {location}")
                    } else {
                        format!("Action Beat — {location}")
                    },
                    description: action,
                    dialogue_speaker: String::new(),
                    dialogue_line: String::new(),
                    framing: if is_first {
                        "Wide".to_string()
                    } else {
                        "Medium".to_string()
                    },
                    camera_movement: if is_first {
                        "Slow Pan".to_string()
                    } else {
                        "Static".to_string()
                    },
                    lens_mm: if is_first { 24 } else { 35 },
                    duration_ms: 2000,
                    character_names: Vec::new(),
                    delivery: String::new(),
                });
            }
            continue;
        }

        // Action beat paragraph
        let mut action_parts = vec![line.to_string()];
        i += 1;
        while i < lines.len() && !lines[i].trim().is_empty() {
            if character_cue(&lines[i]).is_some() {
                break;
            }
            action_parts.push(lines[i].trim().to_string());
            i += 1;
        }
        let action = action_parts.join(" ");
        last_action = action.clone();
        let is_first = shots.is_empty();
        shots.push(ParsedShot {
            title: if is_first {
                format!("Establishing — {location}")
            } else {
                format!("Action Beat — {location}")
            },
            description: action,
            dialogue_speaker: String::new(),
            dialogue_line: String::new(),
            framing: if is_first {
                "Wide".to_string()
            } else {
                "Medium".to_string()
            },
            camera_movement: if is_first {
                "Slow Pan".to_string()
            } else {
                "Handheld".to_string()
            },
            lens_mm: if is_first { 24 } else { 35 },
            duration_ms: if is_first { 2500 } else { 2000 },
            character_names: Vec::new(),
            delivery: String::new(),
        });
    }

    if shots.is_empty() {
        shots.push(ParsedShot {
            title: format!("Establishing — {location}"),
            description: format!("Opening frame for {heading}."),
            dialogue_speaker: String::new(),
            dialogue_line: String::new(),
            framing: "Wide".to_string(),
            camera_movement: "Static".to_string(),
            lens_mm: 24,
            duration_ms: 2500,
            character_names: Vec::new(),
            delivery: String::new(),
        });
    }

    shots
}

fn title_case_phrase(input: &str) -> String {
    input
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(&chars.as_str().to_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pure-function snapshot used to compute the Next-Step Production Guide.
#[derive(Debug, Clone, Default)]
pub struct ProjectReadinessSnapshot {
    pub project_id: String,
    pub has_script_and_shots: bool,
    pub has_creative_direction: bool,
    pub total_elements: u32,
    pub locked_elements: u32,
    pub total_shots: u32,
    pub storyboarded_shots: u32,
    pub has_animatic: bool,
    pub selected_takes: u32,
    pub has_master_export: bool,
}

/// Pure-function evaluator for the collapsible Apple-style "Next Step" Production Guide.
pub fn evaluate_production_guide(s: &ProjectReadinessSnapshot) -> ProductionGuide {
    let raw_steps = [
        (
            "script",
            "Script & Breakdown",
            "writers-room",
            s.has_script_and_shots,
            if s.has_script_and_shots {
                format!("{} shots extracted", s.total_shots)
            } else {
                "Upload or draft a script and extract scenes & shots".to_string()
            },
            "Upload or draft your screenplay",
            "Head to Writer's Room to upload a .fountain/.txt script (or load a starter) and extract scenes, cast, and shots in one click.",
            "Open Writer's Room",
        ),
        (
            "direction",
            "Creative Direction",
            "creative-direction",
            s.has_creative_direction,
            if s.has_creative_direction {
                "Look & lens grammar locked in".to_string()
            } else {
                "Pick a visual style preset & lighting look".to_string()
            },
            "Choose your directorial look & feel",
            "Pick a curated Style Preset in Creative Direction so every storyboard still and video take shares consistent lighting and lens grammar.",
            "Choose Look & Style",
        ),
        (
            "cast",
            "Cast & World",
            "character-studio",
            s.locked_elements > 0,
            if s.locked_elements > 0 {
                format!("{} locked in Library", s.locked_elements)
            } else if s.total_elements > 0 {
                format!("{} draft elements — lock your hero cast", s.total_elements)
            } else {
                "Create or lock key characters & locations".to_string()
            },
            "Cast & lock your hero characters and locations",
            "Open Character Studio to give each character a face and a voice, then lock them so every shot holds to the same people. Locations are locked in the Library.",
            "Open Character Studio",
        ),
        (
            "storyboard",
            "Storyboard Stills",
            "storyboard",
            s.total_shots > 0 && s.storyboarded_shots >= s.total_shots,
            format!(
                "{}/{} shots storyboarded",
                s.storyboarded_shots, s.total_shots
            ),
            "Generate storyboard stills for your shots",
            "In Storyboard, review camera framing and generate or upload reference-aware stills for each shot before spending on motion video.",
            "Open Storyboard",
        ),
        (
            "animatic",
            "Timed Animatic",
            "storyboard",
            s.has_animatic,
            if s.has_animatic {
                "Playable animatic rendered".to_string()
            } else {
                "Compile stills into a timed preview reel".to_string()
            },
            "Render & watch your timed Animatic",
            "Compile your storyboard frames into an instant FFmpeg animatic MP4 to check pacing and rhythm before shooting video takes.",
            "Render Animatic",
        ),
        (
            "shoot",
            "Director's Takes",
            "directors-room",
            s.total_shots > 0 && s.selected_takes >= s.total_shots,
            format!(
                "{}/{} shots have selected takes",
                s.selected_takes, s.total_shots
            ),
            "Shoot & pick winning takes in Director's Room",
            "Review upfront cost estimates, generate motion & audio takes, compare side-by-side, and star the winning take for each shot.",
            "Open Director's Room",
        ),
        (
            "screen",
            "Screen & Export",
            "screening-room",
            s.has_master_export,
            if s.has_master_export {
                "Master MP4 assembled".to_string()
            } else {
                "Mix audio and export unwatermarked MP4".to_string()
            },
            "Assemble & export your finished film",
            "Open Screening Room to balance dialogue/music/SFX levels, give final directorial notes, and export a clean unwatermarked MP4.",
            "Open Screening Room",
        ),
    ];

    let mut found_current = false;
    let mut next_title = "Production complete — ready to screen!".to_string();
    let mut next_detail =
        "Every stage is ready. Watch your master cut in Screening Room or start Episode 2 using your locked cast.".to_string();
    let mut next_room = "screening-room".to_string();
    let mut next_cta = "Open Screening Room".to_string();
    let mut completed_count = 0u32;

    let mut steps = Vec::with_capacity(raw_steps.len());
    for (id, label, room, done, summary, title, detail, cta) in raw_steps {
        let status = if done {
            completed_count += 1;
            "complete"
        } else if !found_current {
            found_current = true;
            next_title = title.to_string();
            next_detail = detail.to_string();
            next_room = room.to_string();
            next_cta = cta.to_string();
            "current"
        } else {
            "upcoming"
        };
        steps.push(GuideStep {
            id: id.to_string(),
            label: label.to_string(),
            room_id: room.to_string(),
            status: status.to_string(),
            summary,
        });
    }

    ProductionGuide {
        project_id: s.project_id.clone(),
        completed_count,
        total_count: steps.len() as u32,
        next_step_title: next_title,
        next_step_detail: next_detail,
        next_step_room: next_room,
        next_step_cta: next_cta,
        steps,
    }
}

impl StudioStore {
    /// Creates a new Video / Episode inside `req.project_id`.
    pub fn create_video(&self, req: CreateVideoRequest) -> Result<Video, CoreError> {
        let title = req.title.trim().to_string();
        if title.is_empty() {
            return Err(CoreError::InvalidInput(
                "video title must not be empty".to_string(),
            ));
        }
        if req.script_text.len() > MAX_SCRIPT_BYTES {
            return Err(CoreError::InvalidInput(
                "script text exceeds 2 MiB limit".to_string(),
            ));
        }
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next_ep: i64 = tx.query_row(
            "SELECT COALESCE(MAX(episode_number) + 1, 1) FROM videos WHERE project_id = ?1",
            params![req.project_id],
            |r| r.get(0),
        )?;
        let id = next_id(&tx, "vid", now_ms)?;
        tx.execute(
            "INSERT INTO videos (
                id, project_id, title, episode_number, synopsis, script_text,
                fps_num, fps_den, width, height, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 24, 1, 1280, 720, ?7, ?7)",
            params![
                id,
                req.project_id,
                title,
                next_ep,
                req.synopsis.trim(),
                req.script_text,
                now_str,
            ],
        )?;
        let video = load_video(&tx, &id)?;
        tx.commit()?;
        Ok(video)
    }

    /// Lists all Videos / Episodes inside a Project ordered by `episode_number`.
    pub fn list_videos(&self, project_id: &str) -> Result<Vec<Video>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id FROM videos WHERE project_id = ?1 ORDER BY episode_number ASC, rowid ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![project_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(load_video(&conn, &id)?);
        }
        Ok(out)
    }

    /// Returns a Video together with all ordered Scenes and Shots.
    pub fn get_video_detail(&self, video_id: &str) -> Result<VideoDetail, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        load_video_detail(&conn, video_id)
    }

    /// Updates a Video's title, synopsis, and raw script text.
    pub fn update_video_script(
        &self,
        video_id: &str,
        title: Option<&str>,
        synopsis: Option<&str>,
        script_text: &str,
    ) -> Result<Video, CoreError> {
        if script_text.len() > MAX_SCRIPT_BYTES {
            return Err(CoreError::InvalidInput(
                "script text exceeds 2 MiB limit".to_string(),
            ));
        }
        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE videos
             SET title = COALESCE(?2, title),
                 synopsis = COALESCE(?3, synopsis),
                 script_text = ?4,
                 updated_at_ms = ?5
             WHERE id = ?1",
            params![
                video_id,
                title.map(str::trim).filter(|s| !s.is_empty()),
                synopsis.map(str::trim),
                script_text,
                now_str,
            ],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!("video {video_id}")));
        }
        let video = load_video(&tx, video_id)?;
        tx.commit()?;
        Ok(video)
    }

    /// Parses a Video's script into Scenes & Shots, automatically matching or
    /// creating Cast (`Character`) and `Location` Library elements (reusing
    /// existing Project or Smart-Linked Global elements across episodes!).
    pub fn analyze_and_populate_video(
        &self,
        video_id: &str,
        auto_create_elements: bool,
    ) -> Result<ScriptBreakdownResult, CoreError> {
        let (project_id, script_text): (String, String) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT project_id, script_text FROM videos WHERE id = ?1",
                params![video_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("video {video_id}")))?
        };

        if script_text.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "script text is empty; write or upload a script first".to_string(),
            ));
        }

        let parsed = parse_screenplay(&script_text);
        if parsed.scenes.is_empty() {
            return Err(CoreError::InvalidInput(
                "could not extract any scenes from script".to_string(),
            ));
        }

        // Index existing elements available to this project (case-insensitive name -> id)
        // so Episode 2 automatically reuses Episode 1's locked Cast & Locations!
        let existing_elems = self.list_library_elements(Some(&project_id), true, None)?;
        let mut elem_by_key: BTreeMap<(ElementKind, String), String> = BTreeMap::new();
        for e in &existing_elems {
            elem_by_key.insert((e.kind, e.name.to_ascii_lowercase()), e.id.clone());
        }
        // Also check Global Library for exact name matches to Smart-Link instead of duplicating!
        let global_elems = self.list_library_elements(None, false, None)?;
        let mut global_by_key: BTreeMap<(ElementKind, String), String> = BTreeMap::new();
        for e in &global_elems {
            global_by_key.insert((e.kind, e.name.to_ascii_lowercase()), e.id.clone());
        }

        let mut created_element_count = 0u32;
        let mut reused_element_count = 0u32;

        let mut ensure_elem = |kind: ElementKind, name: &str| -> Result<String, CoreError> {
            let key = (kind, name.to_ascii_lowercase());
            if let Some(id) = elem_by_key.get(&key) {
                reused_element_count += 1;
                return Ok(id.clone());
            }
            if let Some(gid) = global_by_key.get(&key) {
                let _ = self.attach_to_project(&project_id, "element", gid)?;
                elem_by_key.insert(key, gid.clone());
                reused_element_count += 1;
                return Ok(gid.clone());
            }
            if !auto_create_elements {
                return Ok(String::new());
            }
            let created = self.create_library_element(CreateElementRequest {
                project_id: Some(project_id.clone()),
                kind,
                name: name.to_string(),
                description: format!("Extracted from script ({})", kind.as_str()),
                prompt_notes: String::new(),
                initial_asset_ids: Vec::new(),
            })?;
            elem_by_key.insert(key, created.id.clone());
            created_element_count += 1;
            Ok(created.id)
        };

        for ch in &parsed.characters {
            let _ = ensure_elem(ElementKind::Character, ch)?;
        }
        for loc in &parsed.locations {
            let _ = ensure_elem(ElementKind::Location, loc)?;
        }

        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let detail = {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

            // Replace existing breakdown for this video cleanly
            tx.execute("DELETE FROM scenes WHERE video_id = ?1", params![video_id])?;

            let mut global_shot_num = 1i64;
            for (s_idx, sc) in parsed.scenes.iter().enumerate() {
                let scene_id = next_id(&tx, "scn", now_ms)?;
                tx.execute(
                    "INSERT INTO scenes (
                        id, video_id, scene_number, heading, location_name, time_of_day,
                        summary, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    params![
                        scene_id,
                        video_id,
                        (s_idx + 1) as i64,
                        sc.heading,
                        sc.location_name,
                        sc.time_of_day,
                        sc.summary,
                        now_str,
                    ],
                )?;

                let loc_elem_id = elem_by_key
                    .get(&(ElementKind::Location, sc.location_name.to_ascii_lowercase()));

                for sh in &sc.shots {
                    let mut linked_ids: Vec<String> = Vec::new();
                    if let Some(lid) = loc_elem_id {
                        linked_ids.push(lid.clone());
                    }
                    // Speakers, plus every known character the action text
                    // names: a shot that shows MARA must carry MARA's
                    // reference sheet even when she has no line in it.
                    let mut names: Vec<String> = sh.character_names.clone();
                    for (kind, key) in elem_by_key.keys() {
                        if *kind == ElementKind::Character
                            && mentions_name(&format!("{} {}", sh.title, sh.description), key)
                            && !names.iter().any(|n| n.eq_ignore_ascii_case(key))
                        {
                            names.push(key.clone());
                        }
                    }
                    for ch_name in &names {
                        if let Some(cid) =
                            elem_by_key.get(&(ElementKind::Character, ch_name.to_ascii_lowercase()))
                            && !linked_ids.contains(cid)
                        {
                            linked_ids.push(cid.clone());
                        }
                    }

                    let shot_id = next_id(&tx, "shot", now_ms)?;
                    let linked_json = serde_json::to_string(&linked_ids)?;
                    tx.execute(
                        "INSERT INTO shots (
                            id, scene_id, video_id, shot_number, title, description,
                            dialogue_speaker, dialogue_line, framing, camera_movement, lens_mm,
                            lighting_note, duration_ms, linked_element_ids_json,
                            linked_collection_ids_json, is_stale, created_at_ms, updated_at_ms,
                            delivery
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '', ?12, ?13, '[]', 0, ?14, ?14, ?15)",
                        params![
                            shot_id,
                            scene_id,
                            video_id,
                            global_shot_num,
                            sh.title,
                            sh.description,
                            sh.dialogue_speaker,
                            sh.dialogue_line,
                            sh.framing,
                            sh.camera_movement,
                            i64::from(sh.lens_mm),
                            i64::from(sh.duration_ms),
                            linked_json,
                            now_str,
                            sh.delivery,
                        ],
                    )?;
                    global_shot_num += 1;
                }
            }

            tx.execute(
                "UPDATE videos SET animatic_asset_id = NULL, updated_at_ms = ?2 WHERE id = ?1",
                params![video_id, now_str],
            )?;
            crate::takes::mark_video_assembly_stale(
                &tx,
                video_id,
                "Script re-analyzed — re-assemble master cut",
                &now_str,
            )?;
            let detail = load_video_detail(&tx, video_id)?;
            tx.commit()?;
            detail
        };

        Ok(ScriptBreakdownResult {
            detail,
            extracted_characters: parsed.characters,
            extracted_locations: parsed.locations,
            created_element_count,
            reused_element_count,
            scene_plan: None,
        })
    }

    /// Breaks a script down into scenes and shots, then plans each scene:
    /// who is on screen in every shot and how each line is delivered
    /// ([`StudioStore::plan_scenes`]). The plan costs a text call per scene.
    /// When it is unavailable the parser's breakdown stands, and the
    /// result's `scene_plan` notes say why.
    pub async fn breakdown_video(
        &self,
        secrets: &crate::secrets::SecretStore,
        video_id: &str,
        auto_create_elements: bool,
        confirm_paid: bool,
    ) -> Result<ScriptBreakdownResult, CoreError> {
        let mut result = self.analyze_and_populate_video(video_id, auto_create_elements)?;
        let plan = self.plan_scenes(secrets, video_id, confirm_paid).await?;
        if plan.shots_changed > 0 {
            result.detail = self.get_video_detail(video_id)?;
        }
        result.scene_plan = Some(plan);
        Ok(result)
    }

    /// Updates a Shot's framing, timing, dialogue, description, or linked references.
    pub fn update_shot(&self, req: UpdateShotRequest) -> Result<Shot, CoreError> {
        let title = req.title.trim();
        if title.is_empty() {
            return Err(CoreError::InvalidInput(
                "shot title must not be empty".to_string(),
            ));
        }
        let duration_ms = req.duration_ms.clamp(500, 30_000);
        let lens_mm = req.lens_mm.clamp(12, 200);
        let linked_elems = serde_json::to_string(&req.linked_element_ids)?;
        let linked_colls = serde_json::to_string(&req.linked_collection_ids)?;
        let now_str = unix_millis().to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = load_shot(&tx, &req.shot_id).ok();
        let updated = tx.execute(
            "UPDATE shots
             SET title = ?2, description = ?3, dialogue_speaker = ?4, dialogue_line = ?5,
                 framing = ?6, camera_movement = ?7, lens_mm = ?8, lighting_note = ?9,
                 duration_ms = ?10, linked_element_ids_json = ?11, linked_collection_ids_json = ?12,
                 updated_at_ms = ?13
             WHERE id = ?1",
            params![
                req.shot_id,
                title,
                req.description.trim(),
                req.dialogue_speaker.trim(),
                req.dialogue_line.trim(),
                req.framing.trim(),
                req.camera_movement.trim(),
                i64::from(lens_mm),
                req.lighting_note.trim(),
                i64::from(duration_ms),
                linked_elems,
                linked_colls,
                now_str,
            ],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!("shot {}", req.shot_id)));
        }
        if let Some(strategy) = req.sync_strategy.as_deref().map(str::trim) {
            if !matches!(strategy, "auto" | "joint" | "split") {
                return Err(CoreError::InvalidInput(format!(
                    "sync strategy must be auto, joint or split (got '{strategy}')"
                )));
            }
            tx.execute(
                "UPDATE shots SET sync_strategy = ?2 WHERE id = ?1",
                params![req.shot_id, strategy],
            )?;
        }
        if let Some(blocking) = &req.blocking {
            tx.execute(
                "UPDATE shots SET blocking_json = ?2 WHERE id = ?1",
                params![req.shot_id, blocking.cleaned().to_column()],
            )?;
        }
        // Once the filmmaker edits what the shot shows (its picture, its
        // line, who is in it, where they stand and look), their edit stands
        // for it. A change of length or lens leaves the plan's word on that
        // as it was.
        let mut shot = load_shot(&tx, &req.shot_id)?;
        let shows_the_same = before.as_ref().is_some_and(|was| {
            let cast = |ids: &[String]| {
                let mut ids = ids.to_vec();
                ids.sort();
                ids
            };
            was.description == shot.description
                && was.dialogue_speaker == shot.dialogue_speaker
                && was.dialogue_line == shot.dialogue_line
                && was.blocking == shot.blocking
                && cast(&was.linked_element_ids) == cast(&shot.linked_element_ids)
        });
        if !shows_the_same {
            tx.execute(
                "UPDATE shots SET plan_source = 'manual' WHERE id = ?1",
                params![req.shot_id],
            )?;
            shot.plan_source = "manual".to_string();
        }
        // Where people stand or look changed: the still shows them where
        // they were. (The plan does the same when it moves someone.)
        let moved = before.is_some_and(|was| was.blocking != shot.blocking);
        if moved && shot.still_asset_id.is_some() {
            let why = "Where people stand or look changed: redo the still";
            tx.execute(
                "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE id = ?1",
                params![req.shot_id, why],
            )?;
            shot.is_stale = true;
            shot.stale_reason = Some(why.to_string());
        }
        // Selective staleness: editing this shot invalidates ONLY this shot's takes
        // and its parent video's master assembly — untouched shots stay fresh!
        crate::takes::mark_shot_downstream_stale(
            &tx,
            &shot.id,
            &shot.video_id,
            "Shot specs or dialogue edited",
            &now_str,
        )?;
        tx.commit()?;
        Ok(shot)
    }

    /// Sets a scene's set by hand: where its fixed things are, with nobody
    /// in it. Every shot of the scene is drawn in it, so the
    /// stills and takes already made for them no longer show the scene.
    pub fn set_scene_staging(&self, scene_id: &str, staging: &str) -> Result<Scene, CoreError> {
        let staging = clean_text(staging, MAX_STAGING_CHARS);
        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: Option<(String, String)> = tx
            .query_row(
                "SELECT video_id, staging FROM scenes WHERE id = ?1",
                params![scene_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((video_id, was)) = found else {
            return Err(CoreError::NotFound(format!("scene {scene_id}")));
        };
        if was != staging {
            tx.execute(
                "UPDATE scenes SET staging = ?2, updated_at_ms = ?3 WHERE id = ?1",
                params![scene_id, staging, now_str],
            )?;
            let why = "The scene's set changed";
            let shot_ids: Vec<String> = tx
                .prepare("SELECT id FROM shots WHERE scene_id = ?1 AND still_asset_id IS NOT NULL")?
                .query_map(params![scene_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for shot_id in shot_ids {
                tx.execute(
                    "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE id = ?1",
                    params![shot_id, format!("{why}: redo the still")],
                )?;
                crate::takes::mark_shot_downstream_stale(&tx, &shot_id, &video_id, why, &now_str)?;
            }
        }
        let detail = load_video_detail(&tx, &video_id)?;
        tx.commit()?;
        detail
            .scenes
            .into_iter()
            .find(|sc| sc.id == scene_id)
            .ok_or_else(|| CoreError::NotFound(format!("scene {scene_id}")))
    }

    /// Appends a new shot inside an existing scene.
    pub fn create_shot(
        &self,
        scene_id: &str,
        title: &str,
        description: &str,
        duration_ms: u32,
    ) -> Result<Shot, CoreError> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "shot title must not be empty".to_string(),
            ));
        }
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let video_id: String = tx
            .query_row(
                "SELECT video_id FROM scenes WHERE id = ?1",
                params![scene_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("scene {scene_id}")))?;
        let next_num: i64 = tx.query_row(
            "SELECT COALESCE(MAX(shot_number) + 1, 1) FROM shots WHERE video_id = ?1",
            params![video_id],
            |r| r.get(0),
        )?;
        let id = next_id(&tx, "shot", now_ms)?;
        tx.execute(
            "INSERT INTO shots (
                id, scene_id, video_id, shot_number, title, description,
                duration_ms, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                id,
                scene_id,
                video_id,
                next_num,
                trimmed,
                description.trim(),
                i64::from(duration_ms.clamp(500, 30_000)),
                now_str,
            ],
        )?;
        let shot = load_shot(&tx, &id)?;
        crate::takes::mark_video_assembly_stale(
            &tx,
            &video_id,
            "New shot added — re-assemble master cut (free)",
            &now_str,
        )?;
        tx.commit()?;
        Ok(shot)
    }

    /// Assigns an image storyboard still `MediaAsset` to a Shot and clears its stale flag.
    /// Loads one shot.
    pub fn get_shot(&self, shot_id: &str) -> Result<Shot, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        load_shot(&conn, shot_id)
    }

    pub fn set_shot_still(&self, shot_id: &str, asset_id: &str) -> Result<Shot, CoreError> {
        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let kind: Option<String> = tx
            .query_row(
                "SELECT kind FROM media_assets WHERE id = ?1",
                params![asset_id],
                |r| r.get(0),
            )
            .optional()?;
        match kind.as_deref() {
            Some("image") => {}
            Some(other) => {
                return Err(CoreError::InvalidInput(format!(
                    "storyboard still must be an image asset (got {other})"
                )));
            }
            None => {
                return Err(CoreError::NotFound(format!("media asset {asset_id}")));
            }
        }
        let updated = tx.execute(
            "UPDATE shots
             SET still_asset_id = ?2, is_stale = 0, stale_reason = NULL, updated_at_ms = ?3
             WHERE id = ?1",
            params![shot_id, asset_id, now_str],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!("shot {shot_id}")));
        }
        let shot = load_shot(&tx, shot_id)?;
        crate::takes::mark_video_assembly_stale(
            &tx,
            &shot.video_id,
            "Storyboard still updated — re-assemble master cut (free)",
            &now_str,
        )?;
        tx.commit()?;
        Ok(shot)
    }

    /// Builds the reference-aware prompt & reference asset IDs for a Shot
    /// (kept for callers that only need ids; see [`Self::shot_generation_context`]).
    pub fn build_shot_generation_context(
        &self,
        shot_id: &str,
    ) -> Result<(String, String, Option<String>, Vec<String>), CoreError> {
        let ctx = self.shot_generation_context(shot_id)?;
        Ok((
            ctx.project_id,
            ctx.prompt,
            ctx.negative_prompt,
            ctx.references.into_iter().map(|r| r.asset_id).collect(),
        ))
    }

    /// Everything needed to generate media for a Shot: Effective Creative
    /// Direction, linked locked cast/location references (labeled with their
    /// role so models know who is who), and the shot specs.
    pub fn shot_generation_context(&self, shot_id: &str) -> Result<ShotGenContext, CoreError> {
        let (shot, project_id, staging): (Shot, String, String) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let shot = load_shot(&conn, shot_id)?;
            let pid: String = conn.query_row(
                "SELECT project_id FROM videos WHERE id = ?1",
                params![shot.video_id],
                |r| r.get(0),
            )?;
            // The set every shot of the scene is drawn in.
            let staging: String = conn
                .query_row(
                    "SELECT staging FROM scenes WHERE id = ?1",
                    params![shot.scene_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default();
            (shot, pid, staging)
        };

        let eff = self.get_effective_direction(
            &project_id,
            Some(&shot.video_id),
            Some(&shot.scene_id),
            Some(&shot.id),
        )?;

        // More than any one model takes: the engine cuts the pack to the
        // routed model's slots, keeping a face for every character.
        const MAX_REFS: usize = 8;
        let push_ref = |refs: &mut Vec<LabeledRef>, asset_id: &str, role: RefRole, label: &str| {
            if refs.len() < MAX_REFS && !refs.iter().any(|r| r.asset_id == asset_id) {
                refs.push(LabeledRef {
                    asset_id: asset_id.to_string(),
                    role,
                    label: label.to_string(),
                });
            }
        };
        let mut cast_notes: Vec<String> = Vec::new();

        // Linked Library elements: their images are chosen and ordered for
        // this shot by what each shows (`refpack::build_pack`).
        let project_elements = self.list_library_elements(Some(&project_id), true, None)?;
        let speaker = if shot.dialogue_line.trim().is_empty()
            || crate::takes::is_off_screen_speaker(&shot.dialogue_speaker)
        {
            String::new()
        } else {
            crate::takes::clean_speaker(&shot.dialogue_speaker).to_lowercase()
        };
        let mut pack: Vec<PackElement> = Vec::new();
        for elem_id in &shot.linked_element_ids {
            if let Some(elem) = project_elements.iter().find(|e| &e.id == elem_id) {
                let mut desc = format!("{} ({})", elem.name, elem.kind.as_str());
                if !elem.prompt_notes.is_empty() {
                    desc.push_str(&format!(": {}", elem.prompt_notes));
                }
                cast_notes.push(desc);
                pack.push(PackElement {
                    name: elem.name.clone(),
                    role: ref_role_for(elem.kind),
                    speaks: elem.kind == ElementKind::Character
                        && !speaker.is_empty()
                        && elem.name.trim().to_lowercase() == speaker,
                    views: elem
                        .assets
                        .iter()
                        .filter(|ea| ea.asset.kind == MediaKind::Image)
                        .map(|ea| PackView {
                            asset_id: ea.asset_id.clone(),
                            view: ViewRole::of(&ea.angle_label),
                        })
                        .collect(),
                });
            }
        }
        let mut refs: Vec<LabeledRef> = build_pack(&shot.framing, &pack, MAX_REFS);

        // Linked Collections.
        if !shot.linked_collection_ids.is_empty() && refs.len() < MAX_REFS {
            let collections = self.list_collections(Some(&project_id), true)?;
            for coll_id in &shot.linked_collection_ids {
                if let Some(coll) = collections.iter().find(|c| &c.id == coll_id) {
                    for item in &coll.items {
                        if item.item_type == "asset" {
                            push_ref(&mut refs, &item.item_id, RefRole::Object, "");
                        } else if item.item_type == "element"
                            && let Some(elem) =
                                project_elements.iter().find(|e| e.id == item.item_id)
                            && let Some(img) = elem
                                .assets
                                .iter()
                                .find(|ea| ea.asset.kind == MediaKind::Image)
                        {
                            push_ref(
                                &mut refs,
                                &img.asset_id,
                                ref_role_for(elem.kind),
                                &elem.name,
                            );
                        }
                    }
                }
            }
        }

        let mut visual = Vec::new();
        if !eff.compiled_prompt_prefix.is_empty() {
            visual.push(eff.compiled_prompt_prefix.clone());
        }
        // Describe the picture, then the camera as an instruction. Labels
        // like "Shot 6: Establishing (24mm lens)" get drawn into the frame
        // as slates and captions by image/video models (seen in the first
        // real film review), so no shot numbers or headers go in.
        // (Parts are joined with a full stop, so one that ends in its own
        // is trimmed.)
        let what_happens = if shot.description.is_empty() {
            &shot.title
        } else {
            &shot.description
        };
        visual.push(what_happens.trim().trim_end_matches('.').to_string());
        // Then how it is framed, before anything about the room: with the
        // room described ahead of the framing, close-ups were drawn as
        // medium shots (live stills 2026-12-22).
        visual.push(format!(
            "Filmed as a {} shot on a {}mm lens, camera {}",
            shot.framing.to_lowercase(),
            shot.lens_mm,
            match shot.camera_movement.to_lowercase().as_str() {
                "static" => "locked off".to_string(),
                other => other.to_string(),
            }
        ));
        // Then where it happens: where the camera and each person are, what
        // each looks at, and last the scene's set. Told only what happens,
        // a model draws its subject square to the camera, looking into the
        // lens, in a room of its own (the film rendered 2026-12-22).
        let people =
            |kind: ElementKind| matches!(kind, ElementKind::Character | ElementKind::Creature);
        let cast: Vec<String> = project_elements
            .iter()
            .filter(|e| people(e.kind))
            .map(|e| e.name.clone())
            .collect();
        let on_screen: Vec<String> = shot
            .linked_element_ids
            .iter()
            .filter_map(|id| project_elements.iter().find(|e| &e.id == id))
            .filter(|e| people(e.kind))
            .map(|e| e.name.clone())
            .collect();
        visual.extend(crate::blocking::prompt_sentences(
            &staging,
            &shot.blocking,
            &on_screen,
            &cast,
        ));
        if !shot.lighting_note.is_empty() {
            visual.push(format!("Lighting note: {}", shot.lighting_note));
        }
        if !cast_notes.is_empty() {
            visual.push(format!("Continuity references: {}", cast_notes.join("; ")));
        }
        visual.push(CLEAN_FRAME.to_string());
        let visual_prompt = visual.join(". ");
        // Stills benefit from knowing the line (expression, gesture); video
        // takes carry dialogue only through their audio intent. A line heard
        // from off screen is left out, or the still draws someone saying it.
        // The line is said to whoever the speaker looks at: a line with
        // nobody to say it to is said to the audience.
        let prompt = if shot.dialogue_line.is_empty()
            || crate::takes::is_off_screen_speaker(&shot.dialogue_speaker)
        {
            visual_prompt.clone()
        } else {
            let who = crate::takes::clean_speaker(&shot.dialogue_speaker);
            let to = crate::blocking::spoken_to(&shot.blocking, &who, &cast)
                .map(|listener| format!(" to {listener}"))
                .unwrap_or_default();
            format!(
                "{visual_prompt}. {who} is mid-sentence, saying{to}: \"{}\"",
                shot.dialogue_line
            )
        };
        let negative_prompt = if eff.negative_prompt.is_empty() {
            None
        } else {
            Some(eff.negative_prompt.clone())
        };
        Ok(ShotGenContext {
            project_id,
            prompt,
            visual_prompt,
            negative_prompt,
            references: refs,
            audio_mood: eff.audio_mood.clone(),
            shot,
        })
    }

    /// Computes the live "Next Step" Production Guide for a Project.
    pub fn get_production_guide(&self, project_id: &str) -> Result<ProductionGuide, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;

        let total_shots: i64 = conn.query_row(
            "SELECT COUNT(*) FROM shots s JOIN videos v ON v.id = s.video_id WHERE v.project_id = ?1",
            params![project_id],
            |r| r.get(0),
        )?;
        let storyboarded_shots: i64 = conn.query_row(
            "SELECT COUNT(*) FROM shots s JOIN videos v ON v.id = s.video_id
             WHERE v.project_id = ?1 AND s.still_asset_id IS NOT NULL",
            params![project_id],
            |r| r.get(0),
        )?;
        let has_animatic: i64 = conn.query_row(
            "SELECT COUNT(*) FROM videos WHERE project_id = ?1 AND animatic_asset_id IS NOT NULL",
            params![project_id],
            |r| r.get(0),
        )?;
        let has_direction: i64 = conn.query_row(
            "SELECT COUNT(*) FROM creative_directions
             WHERE project_id = ?1 AND (visual_style != '' OR lighting != '' OR preset_id IS NOT NULL)",
            params![project_id],
            |r| r.get(0),
        )?;
        let total_elements: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_elements e
             LEFT JOIN project_attachments pa
               ON pa.project_id = ?1 AND pa.target_type = 'element' AND pa.target_id = e.id
             WHERE e.project_id = ?1 OR pa.id IS NOT NULL",
            params![project_id],
            |r| r.get(0),
        )?;
        let locked_elements: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_elements e
             LEFT JOIN project_attachments pa
               ON pa.project_id = ?1 AND pa.target_type = 'element' AND pa.target_id = e.id
             WHERE (e.project_id = ?1 AND e.lifecycle = 'locked')
                OR (pa.id IS NOT NULL AND (pa.pinned_revision IS NOT NULL OR e.lifecycle = 'locked'))",
            params![project_id],
            |r| r.get(0),
        )?;

        let selected_takes: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT t.shot_id)
             FROM takes t
             JOIN videos v ON v.id = t.video_id
             WHERE v.project_id = ?1 AND t.modality = 'video' AND t.is_selected = 1",
            params![project_id],
            |r| r.get(0),
        )?;
        let master_exports: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM assemblies a
             JOIN videos v ON v.id = a.video_id
             WHERE v.project_id = ?1 AND a.master_asset_id IS NOT NULL",
            params![project_id],
            |r| r.get(0),
        )?;

        let snapshot = ProjectReadinessSnapshot {
            project_id: project_id.to_string(),
            has_script_and_shots: total_shots > 0,
            has_creative_direction: has_direction > 0,
            total_elements: u32::try_from(total_elements.max(0)).unwrap_or(0),
            locked_elements: u32::try_from(locked_elements.max(0)).unwrap_or(0),
            total_shots: u32::try_from(total_shots.max(0)).unwrap_or(0),
            storyboarded_shots: u32::try_from(storyboarded_shots.max(0)).unwrap_or(0),
            has_animatic: has_animatic > 0,
            selected_takes: u32::try_from(selected_takes.max(0)).unwrap_or(0),
            has_master_export: master_exports > 0,
        };
        Ok(evaluate_production_guide(&snapshot))
    }
}

pub(crate) fn load_video(conn: &Connection, video_id: &str) -> Result<Video, CoreError> {
    struct RawVideo {
        id: String,
        project_id: String,
        title: String,
        episode_number: i64,
        synopsis: String,
        script_text: String,
        fps_num: i64,
        fps_den: i64,
        width: i64,
        height: i64,
        animatic_asset_id: Option<String>,
        animatic_blob_sha256: Option<String>,
        created_at_ms: String,
        updated_at_ms: String,
    }

    let RawVideo {
        id,
        project_id,
        title,
        episode_number,
        synopsis,
        script_text,
        fps_num,
        fps_den,
        width,
        height,
        animatic_asset_id,
        animatic_blob_sha256,
        created_at_ms,
        updated_at_ms,
    } = conn
        .query_row(
            "SELECT v.id, v.project_id, v.title, v.episode_number, v.synopsis, v.script_text,
                    v.fps_num, v.fps_den, v.width, v.height, v.animatic_asset_id,
                    m.blob_sha256, v.created_at_ms, v.updated_at_ms
             FROM videos v
             LEFT JOIN media_assets m ON m.id = v.animatic_asset_id
             WHERE v.id = ?1",
            params![video_id],
            |r| {
                Ok(RawVideo {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    title: r.get(2)?,
                    episode_number: r.get(3)?,
                    synopsis: r.get(4)?,
                    script_text: r.get(5)?,
                    fps_num: r.get(6)?,
                    fps_den: r.get(7)?,
                    width: r.get(8)?,
                    height: r.get(9)?,
                    animatic_asset_id: r.get(10)?,
                    animatic_blob_sha256: r.get(11)?,
                    created_at_ms: r.get(12)?,
                    updated_at_ms: r.get(13)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("video {video_id}")))?;

    let scene_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM scenes WHERE video_id = ?1",
        params![video_id],
        |r| r.get(0),
    )?;
    let shot_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM shots WHERE video_id = ?1",
        params![video_id],
        |r| r.get(0),
    )?;
    let storyboarded_shot_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM shots WHERE video_id = ?1 AND still_asset_id IS NOT NULL",
        params![video_id],
        |r| r.get(0),
    )?;

    Ok(Video {
        id,
        project_id,
        title,
        episode_number: u32::try_from(episode_number.max(1)).unwrap_or(1),
        synopsis,
        script_text,
        fps_num: u32::try_from(fps_num.max(1)).unwrap_or(24),
        fps_den: u32::try_from(fps_den.max(1)).unwrap_or(1),
        width: u32::try_from(width.max(160)).unwrap_or(640),
        height: u32::try_from(height.max(90)).unwrap_or(360),
        animatic_asset_id,
        animatic_blob_sha256,
        scene_count: u32::try_from(scene_count.max(0)).unwrap_or(0),
        shot_count: u32::try_from(shot_count.max(0)).unwrap_or(0),
        storyboarded_shot_count: u32::try_from(storyboarded_shot_count.max(0)).unwrap_or(0),
        created_at_ms,
        updated_at_ms,
    })
}

pub(crate) fn load_video_detail(
    conn: &Connection,
    video_id: &str,
) -> Result<VideoDetail, CoreError> {
    let video = load_video(conn, video_id)?;
    let mut s_stmt = conn.prepare(
        "SELECT id, video_id, scene_number, heading, location_name, time_of_day, summary, created_at_ms, updated_at_ms, staging
         FROM scenes WHERE video_id = ?1 ORDER BY scene_number ASC, rowid ASC",
    )?;
    let scenes: Vec<Scene> = s_stmt
        .query_map(params![video_id], |r| {
            Ok(Scene {
                id: r.get(0)?,
                video_id: r.get(1)?,
                scene_number: u32::try_from(r.get::<_, i64>(2)?.max(1)).unwrap_or(1),
                heading: r.get(3)?,
                location_name: r.get(4)?,
                time_of_day: r.get(5)?,
                summary: r.get(6)?,
                staging: r.get(9)?,
                created_at_ms: r.get(7)?,
                updated_at_ms: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut sh_stmt = conn
        .prepare("SELECT id FROM shots WHERE video_id = ?1 ORDER BY shot_number ASC, rowid ASC")?;
    let shot_ids: Vec<String> = sh_stmt
        .query_map(params![video_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut shots = Vec::with_capacity(shot_ids.len());
    for sid in shot_ids {
        shots.push(load_shot(conn, &sid)?);
    }

    Ok(VideoDetail {
        video,
        scenes,
        shots,
    })
}

pub(crate) fn load_shot(conn: &Connection, shot_id: &str) -> Result<Shot, CoreError> {
    struct RawShot {
        id: String,
        scene_id: String,
        video_id: String,
        shot_number: i64,
        title: String,
        description: String,
        dialogue_speaker: String,
        dialogue_line: String,
        framing: String,
        camera_movement: String,
        lens_mm: i64,
        lighting_note: String,
        duration_ms: i64,
        still_asset_id: Option<String>,
        still_blob_sha256: Option<String>,
        linked_elems_json: String,
        linked_colls_json: String,
        is_stale: i64,
        stale_reason: Option<String>,
        created_at_ms: String,
        updated_at_ms: String,
        sync_strategy: String,
        delivery: String,
        plan_source: String,
        blocking_json: String,
    }

    let raw = conn
        .query_row(
            "SELECT s.id, s.scene_id, s.video_id, s.shot_number, s.title, s.description,
                    s.dialogue_speaker, s.dialogue_line, s.framing, s.camera_movement, s.lens_mm,
                    s.lighting_note, s.duration_ms, s.still_asset_id, m.blob_sha256,
                    s.linked_element_ids_json, s.linked_collection_ids_json, s.is_stale,
                    s.stale_reason, s.created_at_ms, s.updated_at_ms, s.sync_strategy,
                    s.delivery, s.plan_source, s.blocking_json
             FROM shots s
             LEFT JOIN media_assets m ON m.id = s.still_asset_id
             WHERE s.id = ?1",
            params![shot_id],
            |r| {
                Ok(RawShot {
                    id: r.get(0)?,
                    scene_id: r.get(1)?,
                    video_id: r.get(2)?,
                    shot_number: r.get(3)?,
                    title: r.get(4)?,
                    description: r.get(5)?,
                    dialogue_speaker: r.get(6)?,
                    dialogue_line: r.get(7)?,
                    framing: r.get(8)?,
                    camera_movement: r.get(9)?,
                    lens_mm: r.get(10)?,
                    lighting_note: r.get(11)?,
                    duration_ms: r.get(12)?,
                    still_asset_id: r.get(13)?,
                    still_blob_sha256: r.get(14)?,
                    linked_elems_json: r.get(15)?,
                    linked_colls_json: r.get(16)?,
                    is_stale: r.get(17)?,
                    stale_reason: r.get(18)?,
                    created_at_ms: r.get(19)?,
                    updated_at_ms: r.get(20)?,
                    sync_strategy: r.get(21)?,
                    delivery: r.get(22)?,
                    plan_source: r.get(23)?,
                    blocking_json: r.get(24)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("shot {shot_id}")))?;

    Ok(Shot {
        id: raw.id,
        scene_id: raw.scene_id,
        video_id: raw.video_id,
        shot_number: u32::try_from(raw.shot_number.max(1)).unwrap_or(1),
        title: raw.title,
        description: raw.description,
        dialogue_speaker: raw.dialogue_speaker,
        dialogue_line: raw.dialogue_line,
        framing: raw.framing,
        camera_movement: raw.camera_movement,
        lens_mm: u32::try_from(raw.lens_mm.max(12)).unwrap_or(35),
        lighting_note: raw.lighting_note,
        duration_ms: u32::try_from(raw.duration_ms.max(500)).unwrap_or(2500),
        still_asset_id: raw.still_asset_id,
        still_blob_sha256: raw.still_blob_sha256,
        linked_element_ids: serde_json::from_str(&raw.linked_elems_json).unwrap_or_default(),
        linked_collection_ids: serde_json::from_str(&raw.linked_colls_json).unwrap_or_default(),
        is_stale: raw.is_stale != 0,
        stale_reason: raw.stale_reason,
        created_at_ms: raw.created_at_ms,
        updated_at_ms: raw.updated_at_ms,
        sync_strategy: raw.sync_strategy,
        delivery: raw.delivery,
        plan_source: raw.plan_source,
        blocking: Blocking::from_column(&raw.blocking_json),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_match_whole_words_and_possessives_only() {
        assert!(mentions_name(
            "Green radar light washes over MARA, 40s.",
            "mara"
        ));
        assert!(mentions_name("the beam crosses JONAS'S face", "jonas"));
        assert!(!mentions_name("A MARATHON of static.", "mara"));
        assert!(!mentions_name("", "mara"));
    }

    #[test]
    fn dialogue_shots_carry_the_action_the_camera_sees() {
        let p = parse_screenplay(
            "INT. HARBOR OFFICE - NIGHT\n\nMARA leans close to the radar scope.\n\nMARA\nNothing out there.\n",
        );
        let shots = &p.scenes[0].shots;
        assert_eq!(shots.len(), 2);
        assert_eq!(
            shots[1].description,
            "Mara speaks. MARA leans close to the radar scope."
        );
        assert!(!shots[1].description.contains("delivers line"));
    }

    use super::*;
    use tempfile::TempDir;

    const SAMPLE_FOUNTAIN: &str = "\
INT. ORBITAL LIGHTHOUSE BRIDGE - NIGHT

Amber radar sweep illuminates dust motes across curved CRT monitors.

CAPTAIN MARA
(leaning over the console)
Twelve seconds of signal lag. That beacon came from Dock Four.

DIRECTOR VANCE (V.O.)
Do not open the airlock until sunrise.

EXT. DOCK FOUR AIRLOCK - NIGHT

Frost crawls across the circular steel hatch as the beacon pulses amber.
";

    #[test]
    fn parses_fountain_screenplay_into_scenes_cast_locations_and_shots() {
        let parsed = parse_screenplay(SAMPLE_FOUNTAIN);
        assert_eq!(parsed.scenes.len(), 2);
        assert_eq!(parsed.locations.len(), 2);
        assert!(parsed.characters.contains(&"Captain Mara".to_string()));
        assert!(parsed.characters.contains(&"Director Vance".to_string()));
        assert_eq!(parsed.scenes[0].shots.len(), 3);
        assert_eq!(parsed.scenes[0].shots[1].dialogue_speaker, "Captain Mara");
        assert_eq!(parsed.scenes[1].shots.len(), 1);

        // Standalone ALL-CAPS markers (ACT ONE) and consecutive cues without dialogue
        // must NOT pollute cast list or drop the subsequent speaker!
        let tricky = "INT. - NIGHT\n\nACT ONE\n\nMARA\nVANCE\nCopy that, standing by.\n";
        let p2 = parse_screenplay(tricky);
        assert_eq!(p2.scenes[0].location_name, "Main Set");
        assert!(!p2.characters.contains(&"Act One".to_string()));
        assert!(!p2.characters.contains(&"Mara".to_string()));
        assert!(p2.characters.contains(&"Vance".to_string()));
        assert!(
            p2.scenes[0]
                .shots
                .iter()
                .any(|s| s.dialogue_speaker == "Vance" && s.dialogue_line.contains("Copy that"))
        );
    }

    /// Film-loop regression: the parser dropped "(V.O.)" and "(O.S.)" from
    /// the cue, so a narrator became an on-screen close-up, was linked to the
    /// shot as visible cast and could be lip-synced.
    #[test]
    fn off_screen_lines_stay_off_screen() {
        let parsed = parse_screenplay(SAMPLE_FOUNTAIN);
        // The character still exists (they need a voice)...
        assert!(parsed.characters.contains(&"Director Vance".to_string()));
        let vo = &parsed.scenes[0].shots[2];
        // ...but the line is marked off screen and the camera is not on them.
        assert_eq!(vo.dialogue_speaker, "Director Vance (V.O.)");
        assert!(vo.character_names.is_empty(), "{:?}", vo.character_names);
        assert!(!mentions_name(&vo.title, "Director Vance"), "{}", vo.title);
        assert!(!vo.description.contains("speaks"), "{}", vo.description);
        assert_ne!(vo.framing, "Close-Up");
        // The camera stays on what the last action showed.
        assert!(vo.description.contains("radar sweep"), "{}", vo.description);

        let p = parse_screenplay(
            "INT. PIER - NIGHT\n\nJONAS (O.S.)\nMara?\n\nMARA (CONT'D)\nHere.\n\nMARA (V.O.) (CONT'D)\nI was always here.\n",
        );
        let speakers: Vec<&str> = p.scenes[0]
            .shots
            .iter()
            .map(|s| s.dialogue_speaker.as_str())
            .collect();
        assert_eq!(speakers, vec!["Jonas (O.S.)", "Mara", "Mara (V.O.)"]);
        assert_eq!(p.characters, vec!["Jonas".to_string(), "Mara".to_string()]);

        // Through analysis: the narrator is not linked to the shot as visible
        // cast, and is never lip-synced even when the shot asks for joint sync.
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Orbital Lighthouse").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Ep 1".into(),
                synopsis: String::new(),
                script_text: SAMPLE_FOUNTAIN.into(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let vance = store
            .list_library_elements(Some(&proj.id), true, None)
            .expect("elements")
            .into_iter()
            .find(|e| e.name == "Director Vance")
            .expect("Vance is in the cast");
        let mut shot = detail
            .shots
            .iter()
            .find(|s| s.dialogue_line.contains("airlock"))
            .expect("narrated shot")
            .clone();
        assert!(!shot.linked_element_ids.contains(&vance.id));
        let mut omni = crate::ai::ModelSpec::new("google", "omni", "Omni");
        omni.capabilities = vec![
            crate::ai::Capability::VideoImage,
            crate::ai::Capability::VideoNativeAudio,
            crate::ai::Capability::VideoLipSync,
        ];
        shot.sync_strategy = "joint".into();
        assert!(!crate::takes::plan_shot_sync(&shot, &omni).unwrap().joint);
        // The still is not asked to draw the unseen speaker saying the line.
        let ctx = store.shot_generation_context(&shot.id).expect("context");
        assert!(!ctx.prompt.contains("mid-sentence"), "{}", ctx.prompt);
    }

    #[test]
    fn analyzes_two_episodes_and_reuses_cast_and_locations() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Frontier Station").expect("project");

        // Episode 1 creates Captain Mara, Director Vance, and 2 Locations
        let ep1 = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Episode 1: The Signal".to_string(),
                synopsis: "A phantom SOS arrives.".to_string(),
                script_text: SAMPLE_FOUNTAIN.to_string(),
            })
            .expect("ep1");
        let bd1 = store
            .analyze_and_populate_video(&ep1.id, true)
            .expect("analyze ep1");
        assert_eq!(bd1.detail.scenes.len(), 2);
        assert_eq!(bd1.detail.shots.len(), 4);
        assert_eq!(bd1.created_element_count, 4);
        assert_eq!(bd1.reused_element_count, 0);

        // Episode 2 reuses the exact same Cast & Location with ZERO duplicates!
        let ep2 = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Episode 2: Dock Breach".to_string(),
                synopsis: "Mara inspects Dock Four.".to_string(),
                script_text: "INT. ORBITAL LIGHTHOUSE BRIDGE - NIGHT\n\nCAPTAIN MARA\nSwitching to manual override.".to_string(),
            })
            .expect("ep2");
        let bd2 = store
            .analyze_and_populate_video(&ep2.id, true)
            .expect("analyze ep2");
        assert_eq!(bd2.created_element_count, 0);
        assert_eq!(bd2.reused_element_count, 2);
        assert!(!bd2.detail.shots[0].linked_element_ids.is_empty());
    }

    /// Blocking set by hand is an edit of what the shot shows, and a new
    /// set for the scene outdates the stills drawn in the old one.
    #[test]
    fn blocking_and_the_set_are_kept_and_count_as_edits() {
        use crate::blocking::{BlockedSubject, FrameSide, Gaze};
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Frontier Station").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "The Signal".to_string(),
                synopsis: String::new(),
                script_text: SAMPLE_FOUNTAIN.to_string(),
            })
            .expect("video");
        let detail = store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze")
            .detail;
        let shot = &detail.shots[0];
        assert!(shot.blocking.is_empty());
        assert_eq!(detail.scenes[0].staging, "");

        let edit = |blocking: Option<Blocking>| UpdateShotRequest {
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
            blocking,
        };
        // Leaving the blocking out leaves it, and the plan's say, alone.
        let same = store.update_shot(edit(None)).expect("update");
        assert_eq!(same.plan_source, "parser");
        let blocking = Blocking {
            camera: "from the hatch,\n facing the scope".into(),
            subjects: vec![BlockedSubject {
                name: "Captain Mara".into(),
                place: "seated at the scope".into(),
                side: Some(FrameSide::Left),
                looks_at: "the scope's screen".into(),
                gaze: Some(Gaze::Down),
            }],
            ..Blocking::default()
        };
        let set = store
            .update_shot(edit(Some(blocking.clone())))
            .expect("update");
        assert_eq!(set.blocking, blocking.cleaned());
        assert_eq!(set.blocking.camera, "from the hatch, facing the scope");
        assert_eq!(set.plan_source, "manual");
        assert_eq!(
            store.get_video_detail(&video.id).expect("detail").shots[0].blocking,
            set.blocking
        );

        // The set: kept on the scene, and it outdates the stills in it.
        let img = dir.path().join("still.png");
        crate::media::generate_demo_image(&img, "#224466", 320, 180).expect("img");
        let asset = store
            .import_media_file(&img, Some(&proj.id), "generated", "{}")
            .expect("asset");
        store.set_shot_still(&shot.id, &asset.id).expect("still");
        let scene = store
            .set_scene_staging(&shot.scene_id, "  The scope faces\nthe long window. ")
            .expect("set");
        assert_eq!(scene.staging, "The scope faces the long window.");
        let after = store.get_video_detail(&video.id).expect("detail");
        assert_eq!(after.scenes[0].staging, scene.staging);
        let redo = after.shots.iter().find(|s| s.id == shot.id).expect("shot");
        assert!(redo.is_stale, "{redo:?}");
        assert!(
            redo.stale_reason.as_deref().unwrap_or("").contains("set"),
            "{redo:?}"
        );
        assert!(store.set_scene_staging("nope", "x").is_err());

        // So does moving someone by hand: the still shows them where they
        // were.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE shots SET is_stale = 0, stale_reason = NULL WHERE id = ?1",
                params![shot.id],
            )
            .unwrap();
        }
        let same = store
            .update_shot(edit(Some(blocking.clone())))
            .expect("update");
        assert!(!same.is_stale, "{same:?}");
        let mut moved = blocking.clone();
        moved.subjects[0].side = Some(FrameSide::Right);
        let redo = store.update_shot(edit(Some(moved))).expect("update");
        assert!(redo.is_stale, "{redo:?}");
        assert!(
            redo.stale_reason.as_deref().unwrap_or("").contains("still"),
            "{redo:?}"
        );
    }

    #[test]
    fn evaluates_production_guide_across_all_stages() {
        let mut snap = ProjectReadinessSnapshot {
            project_id: "p1".to_string(),
            ..Default::default()
        };
        let g0 = evaluate_production_guide(&snap);
        assert_eq!(g0.next_step_room, "writers-room");
        assert_eq!(g0.completed_count, 0);

        snap.has_script_and_shots = true;
        snap.total_shots = 3;
        let g1 = evaluate_production_guide(&snap);
        assert_eq!(g1.next_step_room, "creative-direction");

        snap.has_creative_direction = true;
        let g2 = evaluate_production_guide(&snap);
        assert_eq!(g2.next_step_room, "character-studio");

        snap.locked_elements = 2;
        let g3 = evaluate_production_guide(&snap);
        assert_eq!(g3.next_step_room, "storyboard");

        snap.storyboarded_shots = 3;
        let g4 = evaluate_production_guide(&snap);
        assert_eq!(g4.next_step_cta, "Render Animatic");

        snap.has_animatic = true;
        let g5 = evaluate_production_guide(&snap);
        assert_eq!(g5.next_step_room, "directors-room");

        snap.selected_takes = 3;
        let g6 = evaluate_production_guide(&snap);
        assert_eq!(g6.next_step_room, "screening-room");

        snap.has_master_export = true;
        let g7 = evaluate_production_guide(&snap);
        assert_eq!(g7.completed_count, g7.total_count);
    }
}
