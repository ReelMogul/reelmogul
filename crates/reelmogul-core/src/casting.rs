// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Character Studio: the path a production takes from a name in a script to
//! a cast character with a face and a voice that every shot can hold to.
//!
//! A character stays a Library element, and its face stays the element's
//! reference images. This module adds what casting needs around it:
//!
//! - the **sheet**: the brief, as structured traits, and how far casting
//!   has got;
//! - the **sides**: the character's own lines, to read against;
//! - **casting rounds**: a handful of headshots for one role, kept, rejected,
//!   called back with a note, and one of them cast;
//! - **identity views**: the cast face from other angles and at full length,
//!   so a wide shot and a profile have a reference too;
//! - **voice auditions**: a line of the character's read in a voice, and the
//!   voice cast for that speech model;
//! - the **cast list** and **cast warnings**: what each character still
//!   lacks, and which shots that will hurt.
//!
//! Every picture and reading is a job (`run_job_with`), so budget, ledger and
//! replay apply, and results land through `finalize_job`: a job that finishes
//! after a restart still fills its place on the sheet.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ai::{Capability, ProductionTask, RefRole, SpeechLine};
use crate::error::CoreError;
use crate::generation::{GenerationJob, JobExtras, JobStatus, LabeledRef, SubmitJobRequest};
use crate::library::{
    CreateElementRequest, ElementKind, ElementLifecycle, LibraryElement, ProviderVoice,
};
use crate::media::MediaKind;
use crate::refpack::ViewRole;
use crate::secrets::SecretStore;
use crate::storage::{StudioStore, next_id, unix_millis};
use crate::takes::{clean_speaker, is_off_screen_speaker, speech_style};

/// Longest text kept for one trait.
pub const MAX_TRAIT_CHARS: usize = 400;

/// The brief: who the character is to look at and listen to. Free text per
/// trait, drawn from the script and Bible and edited by the filmmaker. Empty
/// traits are left out of prompts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default)]
pub struct CharacterTraits {
    /// Apparent age ("early 40s").
    pub age: String,
    /// How they present ("woman", "man", "boy of ten").
    pub presents_as: String,
    /// Height and frame ("tall, wiry").
    pub build: String,
    /// Face: shape, skin, eyes, anything that marks it.
    pub face: String,
    /// Hair: colour, length, style; facial hair.
    pub hair: String,
    /// What they usually wear.
    pub wardrobe: String,
    /// How they carry themselves and speak.
    pub manner: String,
    /// How they sound ("low, warm, slightly hoarse").
    pub voice: String,
}

impl CharacterTraits {
    /// The traits with each trimmed and cut to [`MAX_TRAIT_CHARS`].
    pub fn clamped(&self) -> Self {
        let c = |s: &str| s.trim().chars().take(MAX_TRAIT_CHARS).collect::<String>();
        Self {
            age: c(&self.age),
            presents_as: c(&self.presents_as),
            build: c(&self.build),
            face: c(&self.face),
            hair: c(&self.hair),
            wardrobe: c(&self.wardrobe),
            manner: c(&self.manner),
            voice: c(&self.voice),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What a camera would see, as one sentence for an image prompt. Leaves
    /// out manner and voice, which a still cannot show.
    pub fn appearance(&self) -> String {
        let who = [self.presents_as.trim(), self.age.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        [
            who.as_str(),
            self.build.trim(),
            self.face.trim(),
            self.hair.trim(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
    }
}

/// How far a character's casting has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CastState {
    /// No face chosen. Shots generate this character from words alone.
    #[default]
    Uncast,
    /// The studio picked a face and voice so that every shot has references.
    /// Nobody has looked at them yet.
    Provisional,
    /// The filmmaker chose this face.
    Cast,
}

impl CastState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Uncast => "uncast",
            Self::Provisional => "provisional",
            Self::Cast => "cast",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "provisional" => Self::Provisional,
            "cast" => Self::Cast,
            _ => Self::Uncast,
        }
    }
}

/// A character's brief and cast state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CharacterSheet {
    pub element_id: String,
    pub traits: CharacterTraits,
    pub cast_state: CastState,
    /// Empty until the sheet is first written.
    pub updated_at_ms: String,
}

impl StudioStore {
    /// A character's sheet. A character nobody has briefed has an empty one.
    pub fn character_sheet(&self, element_id: &str) -> Result<CharacterSheet, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT traits_json, cast_state, updated_at_ms FROM character_sheets
                 WHERE element_id = ?1",
                params![element_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(match row {
            Some((traits, state, updated_at_ms)) => CharacterSheet {
                element_id: element_id.to_string(),
                traits: serde_json::from_str(&traits).unwrap_or_default(),
                cast_state: CastState::parse(&state),
                updated_at_ms,
            },
            None => CharacterSheet {
                element_id: element_id.to_string(),
                ..CharacterSheet::default()
            },
        })
    }

    /// Writes a character's brief.
    pub fn set_character_traits(
        &self,
        element_id: &str,
        traits: &CharacterTraits,
    ) -> Result<CharacterSheet, CoreError> {
        self.require_character(element_id)?;
        let json = serde_json::to_string(&traits.clamped())?;
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "INSERT INTO character_sheets (element_id, traits_json, updated_at_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(element_id) DO UPDATE SET
                     traits_json = excluded.traits_json,
                     updated_at_ms = excluded.updated_at_ms",
                params![element_id, json, unix_millis().to_string()],
            )?;
        }
        self.character_sheet(element_id)
    }

    /// Records how far casting has got.
    pub fn set_cast_state(&self, element_id: &str, state: CastState) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO character_sheets (element_id, cast_state, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(element_id) DO UPDATE SET
                 cast_state = excluded.cast_state,
                 updated_at_ms = excluded.updated_at_ms",
            params![element_id, state.as_str(), unix_millis().to_string()],
        )?;
        Ok(())
    }

    /// Casting applies to Character elements.
    pub(crate) fn require_character(&self, element_id: &str) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM library_elements WHERE id = ?1",
                params![element_id],
                |r| r.get(0),
            )
            .optional()?;
        match kind.as_deref() {
            Some("character") => Ok(()),
            Some(_) => Err(CoreError::InvalidInput(
                "casting applies to characters".into(),
            )),
            None => Err(CoreError::NotFound(format!("library element {element_id}"))),
        }
    }
}

/// Headshots in a casting round unless asked otherwise.
pub const ROUND_SIZE: u32 = 6;
/// Most headshots one round may ask for.
pub const MAX_ROUND_SIZE: u32 = 12;
/// A candidate or audition with no job after this long never started.
const NEVER_STARTED_MS: u128 = 15 * 60 * 1000;

const BACKDROP: &str = "Even soft studio light on a plain mid-grey seamless backdrop";
const ONE_PERSON: &str = "One person only; no text, borders or watermarks";
const PHOTOREAL: &str = "Photorealistic, natural skin texture, photographed on an 85mm lens";

/// Faces a round spreads its candidates across, so six headshots are six
/// people and not one person six times. Each stays inside the brief.
pub(crate) const FACES: [&str; 12] = [
    "a lean, angular face",
    "a soft, rounded face",
    "a long face with a high forehead",
    "a broad face with a strong jaw",
    "a narrow face with prominent cheekbones",
    "a square face with heavy brows",
    "an oval face with deep-set eyes",
    "a heart-shaped face with a pointed chin",
    "an open face with wide-set eyes",
    "a guarded face with a firm mouth",
    "a full face with a prominent nose",
    "a fine-boned face with a sharp nose",
];

/// How a called-back face is photographed again.
const POSES: [&str; 6] = [
    "facing the camera, neutral expression",
    "head turned slightly to the left, neutral expression",
    "head turned slightly to the right, neutral expression",
    "facing the camera, chin slightly raised",
    "facing the camera, a relaxed, unguarded look",
    "facing the camera, a serious, searching look",
];

/// The views filed beside the cast face.
pub const IDENTITY_VIEWS: [ViewRole; 3] = [
    ViewRole::FaceThreeQuarter,
    ViewRole::FaceProfile,
    ViewRole::FullBody,
];

/// Where a headshot or a reading stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CandidateState {
    /// Being made.
    Pending,
    /// Made, not yet judged.
    Ready,
    Kept,
    Rejected,
    /// The one chosen.
    Cast,
    Failed,
}

impl CandidateState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Kept => "kept",
            Self::Rejected => "rejected",
            Self::Cast => "cast",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "ready" => Self::Ready,
            "kept" => Self::Kept,
            "rejected" => Self::Rejected,
            "cast" => Self::Cast,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

/// One headshot in a casting round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CastingCandidate {
    pub id: String,
    pub round_id: String,
    pub element_id: String,
    pub slot: u32,
    pub job_id: Option<String>,
    pub asset_id: Option<String>,
    pub blob_sha256: Option<String>,
    /// The earlier face this one was called back from.
    pub reference_asset_id: Option<String>,
    pub state: CandidateState,
    /// Why it failed.
    pub error: String,
}

/// One round of headshots for a role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CastingRound {
    pub id: String,
    pub element_id: String,
    pub round_number: u32,
    /// The direction given for the round.
    pub note: String,
    pub candidates: Vec<CastingCandidate>,
    pub created_at_ms: String,
}

/// A line the character speaks, to read against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SideLine {
    pub video_id: String,
    pub video_title: String,
    pub scene_heading: String,
    pub shot_number: u32,
    /// Heard, not seen: voice-over or off screen.
    pub off_screen: bool,
    pub line: String,
    pub delivery: String,
}

/// A voice a connected speech model offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VoiceChoice {
    pub provider_id: String,
    pub model_id: String,
    pub model_name: String,
    pub voice_id: String,
    pub label: String,
    pub description: String,
    /// Other characters already cast in this voice on this model.
    pub taken_by: Vec<String>,
}

/// One voice of one speech model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct VoicePick {
    pub provider_id: String,
    pub model_id: String,
    pub voice_id: String,
}

impl VoicePick {
    pub fn new(provider_id: &str, model_id: &str, voice_id: &str) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            voice_id: voice_id.to_string(),
        }
    }
}

/// A line read in a voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VoiceAudition {
    pub id: String,
    pub element_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub voice_id: String,
    pub line: String,
    pub job_id: Option<String>,
    pub asset_id: Option<String>,
    pub blob_sha256: Option<String>,
    pub state: CandidateState,
    pub error: String,
    pub created_at_ms: String,
}

/// One character on the cast list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CastMember {
    pub element_id: String,
    pub name: String,
    pub cover_blob_sha256: Option<String>,
    pub lifecycle: ElementLifecycle,
    pub cast_state: CastState,
    pub has_face: bool,
    /// Identity views on file (face front, three-quarter, profile, full body).
    pub views: Vec<ViewRole>,
    pub has_voice: bool,
    /// Lines this character speaks in the project's scripts.
    pub line_count: u32,
    /// Shots this character is on screen in.
    pub shot_count: u32,
    /// What shooting still lacks ("a face", "a voice"). Empty when ready.
    pub missing: Vec<String>,
    /// The studio is casting this character's film right now.
    pub studio_casting: bool,
}

/// A character a film is about to shoot without everything it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CastWarning {
    pub element_id: String,
    pub name: String,
    /// Shots of this film the character is seen or heard in.
    pub shot_numbers: Vec<u32>,
    /// What will go wrong, in plain words.
    pub problems: Vec<String>,
}

/// Everything Character Studio shows for one character.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CharacterCasting {
    pub element: LibraryElement,
    pub sheet: CharacterSheet,
    pub member: CastMember,
    pub sides: Vec<SideLine>,
    pub rounds: Vec<CastingRound>,
    pub auditions: Vec<VoiceAudition>,
    /// The voice cast for each speech model.
    pub voices: Vec<ProviderVoice>,
    /// The identity set: front, three-quarter, profile, full body, each
    /// with the picture that fills it.
    pub identity: Vec<IdentityFrame>,
}

/// One view of the identity set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct IdentityFrame {
    pub view: ViewRole,
    pub asset_id: Option<String>,
    pub blob_sha256: Option<String>,
    /// Being shot right now.
    pub in_flight: bool,
}

/// Who the camera is looking for: the brief, else whatever the Library says.
pub fn casting_brief(element: &LibraryElement, traits: &CharacterTraits) -> String {
    let seen = traits.appearance();
    let mut parts: Vec<&str> = Vec::new();
    if seen.is_empty() {
        parts.push(element.description.trim());
    } else {
        parts.push(&seen);
    }
    parts.push(element.prompt_notes.trim());
    let mut said: Vec<&str> = parts.into_iter().filter(|s| !s.is_empty()).collect();
    said.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if said.is_empty() {
        format!("a film character named {}", element.name.trim())
    } else {
        said.join(". ")
    }
}

/// Prompt for one new face in a round. `variety` is the round's spread
/// ([`FACES`]); `note` is the filmmaker's direction for the round.
pub fn headshot_prompt(brief: &str, variety: &str, look: &str, note: &str) -> String {
    let mut p = format!(
        "Casting headshot of one actor for a film role: {brief}. Within that brief, this actor \
         has {variety}. Head and shoulders, facing the camera, neutral expression, eyes to the \
         lens. {BACKDROP}. {look}. {ONE_PERSON}."
    );
    if !note.trim().is_empty() {
        p.push_str(&format!(" Direction for this round: {}.", note.trim()));
    }
    p
}

/// Prompt for seeing a kept face again, changed only as the note says.
pub fn callback_prompt(pose: &str, look: &str, note: &str) -> String {
    let change = if note.trim().is_empty() {
        "A new photograph of them".to_string()
    } else {
        format!("Change only this: {}", note.trim())
    };
    format!(
        "The same person as in the reference image: same face, age, hair and build. {change}. \
         Head and shoulders, {pose}. {BACKDROP}. {look}. {ONE_PERSON}."
    )
}

/// Prompt for another view of the cast face.
pub fn identity_view_prompt(view: ViewRole, wardrobe: &str, look: &str) -> String {
    let framing = match view {
        ViewRole::FaceThreeQuarter => {
            "Head and shoulders, head turned three-quarters to the left".to_string()
        }
        ViewRole::FaceProfile => "Head and shoulders in full profile, facing left".to_string(),
        ViewRole::FullBody => {
            let wearing = if wardrobe.trim().is_empty() {
                String::new()
            } else {
                format!(", wearing {}", wardrobe.trim())
            };
            format!(
                "Standing, the whole figure from head to toe in frame, arms relaxed, facing the \
                 camera{wearing}"
            )
        }
        ViewRole::FaceFront | ViewRole::Other => {
            "Head and shoulders, facing the camera".to_string()
        }
    };
    format!(
        "The same person as in the reference image: same face, age, hair and build. {framing}. \
         Neutral expression. {BACKDROP}. {look}. {ONE_PERSON}."
    )
}

/// The image a character's other pictures are made from: the front face,
/// else the cover, else the first image on file.
fn face_asset(element: &LibraryElement) -> Option<&str> {
    let images = || {
        element
            .assets
            .iter()
            .filter(|a| a.asset.kind == MediaKind::Image)
    };
    images()
        .find(|a| ViewRole::of(&a.angle_label) == ViewRole::FaceFront)
        .or_else(|| images().find(|a| a.is_cover))
        .or_else(|| images().next())
        .map(|a| a.asset_id.as_str())
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

type ShotRow = (String, u32, Vec<String>, String, String);

impl StudioStore {
    // ---- Sides and the cast list ----

    /// The character's own lines across the project's scripts, in order.
    pub fn character_sides(&self, element_id: &str) -> Result<Vec<SideLine>, CoreError> {
        self.require_character(element_id)?;
        let element = self.get_library_element(element_id)?;
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT v.id, v.title, sc.heading, s.shot_number, s.dialogue_speaker,
                    s.dialogue_line, s.delivery
             FROM shots s
             JOIN videos v ON v.id = s.video_id
             JOIN scenes sc ON sc.id = s.scene_id
             WHERE s.dialogue_line <> '' AND (?1 IS NULL OR v.project_id = ?1)
             ORDER BY v.rowid, s.shot_number",
        )?;
        let rows = stmt
            .query_map(params![element.project_id], |r| {
                Ok((
                    r.get::<_, String>(4)?,
                    SideLine {
                        video_id: r.get(0)?,
                        video_title: r.get(1)?,
                        scene_heading: r.get(2)?,
                        shot_number: r.get(3)?,
                        off_screen: false,
                        line: r.get(5)?,
                        delivery: r.get(6)?,
                    },
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter(|(speaker, _)| same_name(&clean_speaker(speaker), &element.name))
            .map(|(speaker, line)| SideLine {
                off_screen: is_off_screen_speaker(&speaker),
                ..line
            })
            .collect())
    }

    /// Every shot of a project (or of one video): video id, number, links,
    /// speaker, line.
    fn shot_rows(
        &self,
        project_id: Option<&str>,
        video_id: Option<&str>,
    ) -> Result<Vec<ShotRow>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT s.video_id, s.shot_number, s.linked_element_ids_json, s.dialogue_speaker,
                    s.dialogue_line
             FROM shots s JOIN videos v ON v.id = s.video_id
             WHERE (?1 IS NULL OR v.project_id = ?1) AND (?2 IS NULL OR v.id = ?2)
             ORDER BY v.rowid, s.shot_number",
        )?;
        let rows = stmt
            .query_map(params![project_id, video_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(v, n, links, speaker, line)| {
                (
                    v,
                    n,
                    serde_json::from_str(&links).unwrap_or_default(),
                    speaker,
                    line,
                )
            })
            .collect())
    }

    /// The voice cast for each speech model, for a character.
    fn character_voices(&self, element_id: &str) -> Result<Vec<ProviderVoice>, CoreError> {
        let voice_element: Option<String> = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT voice_element_id FROM character_voices WHERE character_element_id = ?1",
                params![element_id],
                |r| r.get(0),
            )
            .optional()?
        };
        match voice_element {
            Some(v) => Ok(self.get_voice_casting(&v)?.provider_voices),
            None => Ok(Vec::new()),
        }
    }

    fn cast_member(
        &self,
        element: &LibraryElement,
        shots: &[ShotRow],
    ) -> Result<CastMember, CoreError> {
        let views: Vec<ViewRole> = {
            let mut seen = Vec::new();
            for a in element
                .assets
                .iter()
                .filter(|a| a.asset.kind == MediaKind::Image)
            {
                let v = ViewRole::of(&a.angle_label);
                if v != ViewRole::Other && !seen.contains(&v) {
                    seen.push(v);
                }
            }
            seen
        };
        let has_face = face_asset(element).is_some();
        let has_voice = !self.character_voices(&element.id)?.is_empty();
        let speaks = |speaker: &str, line: &str| {
            !line.trim().is_empty() && same_name(&clean_speaker(speaker), &element.name)
        };
        let line_count = shots.iter().filter(|s| speaks(&s.3, &s.4)).count() as u32;
        let shot_count = shots.iter().filter(|s| s.2.contains(&element.id)).count() as u32;
        // Someone only heard (a narrator, a voice on the radio) needs no
        // face: nobody will see it.
        let heard_only = shot_count == 0 && line_count > 0;
        let mut missing = Vec::new();
        if !has_face && !heard_only {
            missing.push("a face".to_string());
        }
        if line_count > 0 && !has_voice {
            missing.push("a voice".to_string());
        }
        // The studio's own pick stays marked as such for as long as any of
        // it is there. Otherwise a face somebody filed by hand is a cast
        // face (for someone only heard, a voice is), and a recorded state
        // with nothing left behind it is not.
        let is_cast = has_face || (heard_only && has_voice);
        let cast_state = match self.character_sheet(&element.id)?.cast_state {
            CastState::Provisional if has_face || has_voice => CastState::Provisional,
            _ if !is_cast => CastState::Uncast,
            CastState::Uncast | CastState::Provisional => CastState::Cast,
            state => state,
        };
        let studio_casting = element
            .project_id
            .as_deref()
            .is_some_and(|p| self.in_hand(&format!("auto_cast:{p}")));
        Ok(CastMember {
            element_id: element.id.clone(),
            name: element.name.clone(),
            cover_blob_sha256: element.cover_blob_sha256.clone(),
            lifecycle: element.lifecycle,
            cast_state,
            has_face,
            views,
            has_voice,
            line_count,
            shot_count,
            missing,
            studio_casting,
        })
    }

    /// A project's characters and what each still lacks, most seen first.
    pub fn cast_list(&self, project_id: &str) -> Result<Vec<CastMember>, CoreError> {
        let elements =
            self.list_library_elements(Some(project_id), true, Some(ElementKind::Character))?;
        let shots = self.shot_rows(Some(project_id), None)?;
        let mut cast = elements
            .iter()
            .map(|e| self.cast_member(e, &shots))
            .collect::<Result<Vec<_>, _>>()?;
        cast.sort_by(|a, b| {
            (b.shot_count + b.line_count)
                .cmp(&(a.shot_count + a.line_count))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(cast)
    }

    /// Characters a film is about to shoot without a face or a voice, or
    /// with ones nobody has looked at. Advice, never a gate.
    pub fn cast_warnings(&self, video_id: &str) -> Result<Vec<CastWarning>, CoreError> {
        let project_id = self.get_video_detail(video_id)?.video.project_id;
        let elements =
            self.list_library_elements(Some(&project_id), true, Some(ElementKind::Character))?;
        let all = self.shot_rows(Some(&project_id), None)?;
        let here: Vec<&ShotRow> = all.iter().filter(|s| s.0 == video_id).collect();
        let mut out = Vec::new();
        for e in &elements {
            let speaks =
                |s: &ShotRow| !s.4.trim().is_empty() && same_name(&clean_speaker(&s.3), &e.name);
            let shot_numbers: Vec<u32> = here
                .iter()
                .filter(|s| s.2.contains(&e.id) || speaks(s))
                .map(|s| s.1)
                .collect();
            if shot_numbers.is_empty() {
                continue;
            }
            let seen = here.iter().any(|s| s.2.contains(&e.id));
            let heard = here.iter().any(|s| speaks(s));
            let m = self.cast_member(e, &all)?;
            let mut problems = Vec::new();
            if seen && !m.has_face {
                problems.push("No face yet, so each shot will invent one.".to_string());
            }
            if heard && !m.has_voice {
                problems.push(
                    "No voice cast, so lines fall to the speech service's default voice."
                        .to_string(),
                );
            }
            if problems.is_empty() && m.cast_state == CastState::Provisional {
                problems.push(
                    "Cast by the studio so shooting could start. Nobody has reviewed the choice."
                        .to_string(),
                );
            }
            if !problems.is_empty() {
                out.push(CastWarning {
                    element_id: e.id.clone(),
                    name: e.name.clone(),
                    shot_numbers,
                    problems,
                });
            }
        }
        Ok(out)
    }

    /// Everything Character Studio shows for one character.
    pub fn character_casting(&self, element_id: &str) -> Result<CharacterCasting, CoreError> {
        self.require_character(element_id)?;
        let element = self.get_library_element(element_id)?;
        let shots = self.shot_rows(element.project_id.as_deref(), None)?;
        let member = self.cast_member(&element, &shots)?;
        let sheet = CharacterSheet {
            cast_state: member.cast_state,
            ..self.character_sheet(element_id)?
        };
        let identity = [ViewRole::FaceFront]
            .into_iter()
            .chain(IDENTITY_VIEWS)
            .map(|view| {
                let filed = identity_picture(&element, view);
                IdentityFrame {
                    view,
                    asset_id: filed.map(|a| a.asset_id.clone()),
                    blob_sha256: filed.map(|a| a.asset.blob_sha256.clone()),
                    in_flight: self.in_hand(&format!("view:{element_id}:{}", view.as_str())),
                }
            })
            .collect();
        Ok(CharacterCasting {
            identity,
            sides: self.character_sides(element_id)?,
            rounds: self.casting_rounds(element_id)?,
            auditions: self.voice_auditions(element_id)?,
            voices: self.character_voices(element_id)?,
            element,
            sheet,
            member,
        })
    }

    /// The film's look, as one line for a casting picture.
    fn casting_look(&self, project_id: Option<&str>) -> String {
        project_id
            .and_then(|p| self.get_effective_direction(p, None, None, None).ok())
            .map(|d| d.visual_style.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| PHOTOREAL.to_string())
    }

    /// The image model to pin so a picture can be made from a reference
    /// face: `None` when the usual one takes references.
    fn face_holding_model(
        &self,
        secrets: &SecretStore,
    ) -> Result<Option<(String, String)>, CoreError> {
        let task = ProductionTask::DesignReference;
        let usual = self.route_pinned(secrets, task, None)?;
        if usual.has(Capability::ImageReference) {
            return Ok(None);
        }
        self.connected_models(secrets)?
            .into_iter()
            .filter(|m| m.has(Capability::ImageReference))
            .map(|m| (crate::ai::evaluate_fit(&m, task), m))
            .filter(|(fit, _)| fit.qualifies)
            .max_by_key(|(fit, _)| (fit.quality, fit.score))
            .map(|(_, m)| Some((m.provider_id, m.model_id)))
            .ok_or_else(|| {
                CoreError::InvalidInput(
                    "None of the connected image services can keep a face from a reference \
                     picture. Connect one that can in the Production Office."
                        .into(),
                )
            })
    }

    // ---- Casting rounds ----

    /// A character's casting rounds, first round first.
    pub fn casting_rounds(&self, element_id: &str) -> Result<Vec<CastingRound>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, round_number, note, created_at_ms FROM casting_rounds
             WHERE element_id = ?1 ORDER BY round_number",
        )?;
        let mut rounds = stmt
            .query_map(params![element_id], |r| {
                Ok(CastingRound {
                    id: r.get(0)?,
                    element_id: element_id.to_string(),
                    round_number: r.get(1)?,
                    note: r.get(2)?,
                    candidates: Vec::new(),
                    created_at_ms: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = conn.prepare(&format!(
            "{CANDIDATE_SELECT} WHERE c.element_id = ?1 ORDER BY c.slot"
        ))?;
        let candidates = stmt
            .query_map(params![element_id], candidate_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        for c in candidates {
            if let Some(round) = rounds.iter_mut().find(|r| r.id == c.round_id) {
                round.candidates.push(c);
            }
        }
        Ok(rounds)
    }

    fn casting_candidate(&self, candidate_id: &str) -> Result<CastingCandidate, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.query_row(
            &format!("{CANDIDATE_SELECT} WHERE c.id = ?1"),
            params![candidate_id],
            candidate_from_row,
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("casting candidate {candidate_id}")))
    }

    /// Opens a round of `count` headshots, not yet made. `call_back` names
    /// earlier candidates to see again: the new headshots are of those
    /// faces, changed as `note` says, instead of new people.
    pub fn open_casting_round(
        &self,
        element_id: &str,
        note: &str,
        count: u32,
        call_back: &[String],
    ) -> Result<CastingRound, CoreError> {
        self.require_character(element_id)?;
        if call_back.len() > MAX_ROUND_SIZE as usize {
            return Err(CoreError::InvalidInput(format!(
                "Call back at most {MAX_ROUND_SIZE} faces at a time."
            )));
        }
        // Everyone called back is photographed again at least once.
        let count = count.max(call_back.len() as u32).clamp(1, MAX_ROUND_SIZE);
        let note: String = note.trim().chars().take(MAX_TRAIT_CHARS).collect();
        let mut faces: Vec<String> = Vec::new();
        for id in call_back {
            let c = self.casting_candidate(id)?;
            match c.asset_id {
                Some(asset) if c.element_id == element_id => faces.push(asset),
                _ => {
                    return Err(CoreError::InvalidInput(
                        "only this character's finished headshots can be called back".into(),
                    ));
                }
            }
        }
        let now_ms = unix_millis();
        let now = now_ms.to_string();
        let round_id = {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction()?;
            let number: u32 = tx.query_row(
                "SELECT COALESCE(MAX(round_number), 0) + 1 FROM casting_rounds
                 WHERE element_id = ?1",
                params![element_id],
                |r| r.get(0),
            )?;
            let round_id = next_id(&tx, "round", now_ms)?;
            tx.execute(
                "INSERT INTO casting_rounds (id, element_id, round_number, note, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![round_id, element_id, number, note, now],
            )?;
            for slot in 0..count {
                let id = next_id(&tx, "cand", now_ms)?;
                let face = (!faces.is_empty()).then(|| &faces[slot as usize % faces.len()]);
                tx.execute(
                    "INSERT INTO casting_candidates
                        (id, round_id, element_id, slot, reference_asset_id, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, round_id, element_id, slot, face, now],
                )?;
            }
            tx.commit()?;
            round_id
        };
        self.casting_rounds(element_id)?
            .into_iter()
            .find(|r| r.id == round_id)
            .ok_or_else(|| CoreError::NotFound(format!("casting round {round_id}")))
    }

    /// Makes one headshot of an open round. A failure is recorded on the
    /// candidate (and returned in it), so the rest of the round goes on.
    pub async fn shoot_candidate(
        &self,
        secrets: &SecretStore,
        candidate_id: &str,
        confirm_paid: bool,
    ) -> Result<CastingCandidate, CoreError> {
        let candidate = self.casting_candidate(candidate_id)?;
        if candidate.asset_id.is_some() {
            return Ok(candidate);
        }
        // Already being shot (the round's own shoot, or an earlier click).
        let Some(_shooting) = self.take_in_hand(format!("candidate:{candidate_id}")) else {
            return Ok(candidate);
        };
        let element = self.get_library_element(&candidate.element_id)?;
        let (round_number, note, size): (u32, String, u32) = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT r.round_number, r.note,
                        (SELECT COUNT(*) FROM casting_candidates WHERE round_id = r.id)
                 FROM casting_rounds r WHERE r.id = ?1",
                params![candidate.round_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
        };
        let look = self.casting_look(element.project_id.as_deref());
        let made = async {
            let mut extras = JobExtras {
                aspect_ratio: Some("3:4".to_string()),
                ..JobExtras::default()
            };
            let mut pin = None;
            let prompt = match &candidate.reference_asset_id {
                Some(face) => {
                    pin = self.face_holding_model(secrets)?;
                    extras.references = vec![LabeledRef {
                        asset_id: face.clone(),
                        role: RefRole::Character,
                        label: element.name.clone(),
                    }];
                    callback_prompt(POSES[candidate.slot as usize % POSES.len()], &look, &note)
                }
                None => {
                    let traits = self.character_sheet(&element.id)?.traits;
                    // Later rounds move on through the spread of faces, and
                    // each character of a film starts somewhere else in it,
                    // so a cast does not come out as siblings.
                    let n = (round_number.saturating_sub(1) * size + candidate.slot) as usize
                        + self.place_in_cast(&element);
                    headshot_prompt(
                        &casting_brief(&element, &traits),
                        FACES[n % FACES.len()],
                        &look,
                        &note,
                    )
                }
            };
            self.run_job_with(
                secrets,
                SubmitJobRequest {
                    project_id: element.project_id.clone(),
                    target_kind: "casting_candidate".to_string(),
                    target_id: Some(candidate.id.clone()),
                    provider_override: pin.as_ref().map(|(p, _)| p.clone()),
                    model_override: pin.as_ref().map(|(_, m)| m.clone()),
                    confirm_paid,
                    ..SubmitJobRequest::new(ProductionTask::DesignReference, prompt)
                },
                extras,
            )
            .await
        }
        .await;
        self.record_outcome("casting_candidates", &candidate.id, made.map(|r| r.job))?;
        self.casting_candidate(&candidate.id)
    }

    /// Where a character stands among its project's characters, oldest
    /// first. 0 for one that belongs to no project.
    fn place_in_cast(&self, element: &LibraryElement) -> usize {
        let Some(project_id) = element.project_id.as_deref() else {
            return 0;
        };
        let mut ids: Vec<String> = self
            .list_library_elements(Some(project_id), true, Some(ElementKind::Character))
            .map(|all| all.into_iter().map(|e| e.id).collect())
            .unwrap_or_default();
        ids.sort();
        ids.iter().position(|id| *id == element.id).unwrap_or(0)
    }

    /// What became of the job behind a candidate or an audition. A finished
    /// job has already landed through `finalize_job`.
    fn record_outcome(
        &self,
        table: &str,
        id: &str,
        made: Result<GenerationJob, CoreError>,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        match made {
            Ok(job) if job.status == JobStatus::Completed => {}
            Ok(job) if matches!(job.status, JobStatus::Failed | JobStatus::Cancelled) => {
                conn.execute(
                    &format!(
                        "UPDATE {table} SET job_id = ?2, state = 'failed', error = ?3
                         WHERE id = ?1 AND asset_id IS NULL"
                    ),
                    params![
                        id,
                        job.id,
                        job.error_message
                            .unwrap_or_else(|| "It did not finish.".into())
                    ],
                )?;
            }
            // Still running at the service: it lands when it finishes.
            Ok(job) => {
                conn.execute(
                    &format!("UPDATE {table} SET job_id = ?2 WHERE id = ?1 AND asset_id IS NULL"),
                    params![id, job.id],
                )?;
            }
            Err(e) => {
                conn.execute(
                    &format!(
                        "UPDATE {table} SET state = 'failed', error = ?2
                         WHERE id = ?1 AND asset_id IS NULL"
                    ),
                    params![id, e.to_string()],
                )?;
            }
        }
        Ok(())
    }

    /// Opens a round and makes its headshots one after another.
    pub async fn run_casting_round(
        &self,
        secrets: &SecretStore,
        element_id: &str,
        note: &str,
        count: u32,
        call_back: &[String],
        confirm_paid: bool,
    ) -> Result<CastingRound, CoreError> {
        let round = self.open_casting_round(element_id, note, count, call_back)?;
        for c in &round.candidates {
            self.shoot_candidate(secrets, &c.id, confirm_paid).await?;
        }
        self.casting_rounds(element_id)?
            .into_iter()
            .find(|r| r.id == round.id)
            .ok_or_else(|| CoreError::NotFound(format!("casting round {}", round.id)))
    }

    /// A finished headshot takes its place on the sheet (`finalize_job`).
    pub(crate) fn land_candidate(
        &self,
        candidate_id: &str,
        job_id: &str,
        asset_id: &str,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "UPDATE casting_candidates SET job_id = ?2, asset_id = ?3, state = 'ready', error = ''
             WHERE id = ?1 AND state IN ('pending', 'failed')",
            params![candidate_id, job_id, asset_id],
        )?;
        Ok(())
    }

    /// Keeps a headshot, rejects it, or puts it back undecided.
    pub fn mark_candidate(
        &self,
        candidate_id: &str,
        state: CandidateState,
    ) -> Result<CastingCandidate, CoreError> {
        if !matches!(
            state,
            CandidateState::Ready | CandidateState::Kept | CandidateState::Rejected
        ) {
            return Err(CoreError::InvalidInput(
                "a headshot can be kept, rejected or left undecided".into(),
            ));
        }
        let c = self.casting_candidate(candidate_id)?;
        if c.asset_id.is_none() {
            return Err(CoreError::InvalidInput(
                "this headshot is not finished".into(),
            ));
        }
        if c.state == CandidateState::Cast {
            return Err(CoreError::InvalidInput(
                "this is the cast face; cast another to change it".into(),
            ));
        }
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.execute(
                "UPDATE casting_candidates SET state = ?2 WHERE id = ?1",
                params![candidate_id, state.as_str()],
            )?;
        }
        self.casting_candidate(candidate_id)
    }

    /// Casts a headshot: it becomes the character's face, the reference
    /// every shot is made from.
    ///
    /// The character's earlier reference pictures are another face, so they
    /// come off the character (they stay in the project's media), and stills
    /// and takes that show the character are marked to redo.
    pub fn cast_candidate(&self, candidate_id: &str) -> Result<CharacterCasting, CoreError> {
        // One at a time: the steps below read, then write.
        let _one_at_a_time = self
            .casting_gate
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?;
        let c = self.casting_candidate(candidate_id)?;
        let Some(asset_id) = c.asset_id.clone() else {
            return Err(CoreError::InvalidInput(
                "this headshot is not finished".into(),
            ));
        };
        if c.state == CandidateState::Cast
            && face_asset(&self.get_library_element(&c.element_id)?) == Some(asset_id.as_str())
        {
            return self.character_casting(&c.element_id);
        }
        // Somebody's own choice of face clears the studio's mark, unless a
        // voice the studio picked is still waiting to be heard.
        let before = self.character_casting(&c.element_id)?.member;
        let keep_mark = before.cast_state == CastState::Provisional && before.has_voice;
        // Forks a new draft when the character is locked.
        let element =
            self.add_element_asset(&c.element_id, &asset_id, ViewRole::FaceFront.label(), true)?;
        let other_pictures: Vec<&str> = element
            .assets
            .iter()
            .filter(|a| a.asset.kind == MediaKind::Image && a.asset_id != asset_id)
            .map(|a| a.id.as_str())
            .collect();
        {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction()?;
            for id in other_pictures {
                tx.execute("DELETE FROM element_assets WHERE id = ?1", params![id])?;
            }
            tx.execute(
                "UPDATE casting_candidates SET state = 'kept'
                 WHERE element_id = ?1 AND state = 'cast'",
                params![c.element_id],
            )?;
            tx.execute(
                "UPDATE casting_candidates SET state = 'cast' WHERE id = ?1",
                params![c.id],
            )?;
            tx.commit()?;
        }
        if !keep_mark {
            self.set_cast_state(&c.element_id, CastState::Cast)?;
        }
        self.mark_character_shots_stale(&element, false, "Recast: redo to show the new face")?;
        self.character_casting(&c.element_id)
    }

    /// Marks what was made with a character's earlier face (or, with
    /// `spoken_only`, earlier voice) to redo.
    fn mark_character_shots_stale(
        &self,
        element: &LibraryElement,
        spoken_only: bool,
        reason: &str,
    ) -> Result<(), CoreError> {
        let now = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction()?;
        let shots: Vec<(String, String, String, String, String, bool)> = {
            let mut stmt = tx.prepare(
                "SELECT s.id, s.video_id, s.linked_element_ids_json, s.dialogue_speaker,
                        s.dialogue_line, s.still_asset_id IS NOT NULL
                 FROM shots s JOIN videos v ON v.id = s.video_id
                 WHERE ?1 IS NULL OR v.project_id = ?1",
            )?;
            stmt.query_map(params![element.project_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for (shot_id, video_id, links, speaker, line, has_still) in shots {
            let speaks =
                !line.trim().is_empty() && same_name(&clean_speaker(&speaker), &element.name);
            let seen = serde_json::from_str::<Vec<String>>(&links)
                .unwrap_or_default()
                .contains(&element.id);
            if spoken_only && !speaks || !spoken_only && !seen {
                continue;
            }
            if !spoken_only && has_still {
                tx.execute(
                    "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE id = ?1",
                    params![shot_id, reason],
                )?;
            }
            crate::takes::mark_shot_downstream_stale(&tx, &shot_id, &video_id, reason, &now)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Accepts the face and voice the studio picked.
    pub fn confirm_cast(&self, element_id: &str) -> Result<CharacterCasting, CoreError> {
        let casting = self.character_casting(element_id)?;
        if casting.member.cast_state == CastState::Uncast {
            return Err(CoreError::InvalidInput(
                "cast a face first: there is nothing to confirm".into(),
            ));
        }
        self.set_cast_state(element_id, CastState::Cast)?;
        self.character_casting(element_id)
    }

    /// Locks the cast character: its face and brief stop changing, and
    /// every project that uses it pins this version.
    pub fn lock_cast(&self, element_id: &str) -> Result<CharacterCasting, CoreError> {
        self.confirm_cast(element_id)?;
        self.set_element_lifecycle(element_id, ElementLifecycle::Locked)?;
        self.character_casting(element_id)
    }

    // ---- Identity views ----

    /// Makes one more view of the cast face (three-quarter, profile or full
    /// body) from the face itself. It is filed on the character when done.
    pub async fn generate_identity_view(
        &self,
        secrets: &SecretStore,
        element_id: &str,
        view: ViewRole,
        confirm_paid: bool,
    ) -> Result<GenerationJob, CoreError> {
        self.require_character(element_id)?;
        if !IDENTITY_VIEWS.contains(&view) {
            return Err(CoreError::InvalidInput(
                "identity views are three-quarter, profile and full body".into(),
            ));
        }
        let element = self.get_library_element(element_id)?;
        let Some(face) = face_asset(&element) else {
            return Err(CoreError::InvalidInput(format!(
                "Cast a face for {} first. The other views are made from it.",
                element.name
            )));
        };
        let Some(_shooting) = self.take_in_hand(format!("view:{element_id}:{}", view.as_str()))
        else {
            return Err(CoreError::InvalidInput(
                "That view is already being shot.".into(),
            ));
        };
        let pin = self.face_holding_model(secrets)?;
        let traits = self.character_sheet(element_id)?.traits;
        let look = self.casting_look(element.project_id.as_deref());
        let result = self
            .run_job_with(
                secrets,
                SubmitJobRequest {
                    project_id: element.project_id.clone(),
                    target_kind: format!("identity_view.{}", view.as_str()),
                    target_id: Some(element.id.clone()),
                    provider_override: pin.as_ref().map(|(p, _)| p.clone()),
                    model_override: pin.as_ref().map(|(_, m)| m.clone()),
                    confirm_paid,
                    ..SubmitJobRequest::new(
                        ProductionTask::DesignReference,
                        identity_view_prompt(view, &traits.wardrobe, &look),
                    )
                },
                JobExtras {
                    references: vec![LabeledRef {
                        asset_id: face.to_string(),
                        role: RefRole::Character,
                        label: element.name.clone(),
                    }],
                    aspect_ratio: Some(
                        if view == ViewRole::FullBody {
                            "9:16"
                        } else {
                            "3:4"
                        }
                        .to_string(),
                    ),
                    ..JobExtras::default()
                },
            )
            .await?;
        Ok(result.job)
    }

    /// Makes whichever identity views the character does not have yet.
    pub async fn generate_identity_views(
        &self,
        secrets: &SecretStore,
        element_id: &str,
        confirm_paid: bool,
    ) -> Result<Vec<GenerationJob>, CoreError> {
        let have = self.character_casting(element_id)?.member.views;
        let mut jobs = Vec::new();
        for view in IDENTITY_VIEWS {
            if !have.contains(&view) {
                jobs.push(
                    self.generate_identity_view(secrets, element_id, view, confirm_paid)
                        .await?,
                );
            }
        }
        Ok(jobs)
    }

    /// A finished identity view is filed on the character, in place of the
    /// studio's earlier one of the same view (`finalize_job`). Pictures
    /// somebody filed by hand stay, whatever their label reads as.
    ///
    /// `made_from` is the face the view was made from. When the character
    /// has been recast since, the view shows somebody else and is not
    /// filed; `false` says so.
    pub(crate) fn land_identity_view(
        &self,
        element_id: &str,
        view: ViewRole,
        asset_id: &str,
        made_from: Option<&str>,
    ) -> Result<bool, CoreError> {
        let _one_at_a_time = self
            .casting_gate
            .lock()
            .map_err(|_| CoreError::LockPoisoned)?;
        if let Some(face) = made_from
            && face_asset(&self.get_library_element(element_id)?) != Some(face)
        {
            return Ok(false);
        }
        let element = self.add_element_asset(element_id, asset_id, view.label(), false)?;
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        for old in element.assets.iter().filter(|a| {
            a.asset.kind == MediaKind::Image
                && a.asset_id != asset_id
                && a.angle_label == view.label()
        }) {
            conn.execute("DELETE FROM element_assets WHERE id = ?1", params![old.id])?;
        }
        Ok(true)
    }

    // ---- Voice ----

    /// The voices connected speech models offer this character, best model
    /// first, each marked with who else already speaks in it.
    pub fn voice_choices(
        &self,
        secrets: &SecretStore,
        element_id: &str,
    ) -> Result<Vec<VoiceChoice>, CoreError> {
        self.require_character(element_id)?;
        let element = self.get_library_element(element_id)?;
        let others = self.list_library_elements(
            element.project_id.as_deref(),
            true,
            Some(ElementKind::Character),
        )?;
        // (service, model or "" for any, voice) -> who speaks in it.
        let mut taken: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
        for other in others.iter().filter(|o| o.id != element.id) {
            for pv in self.character_voices(&other.id)? {
                taken
                    .entry((pv.provider_id, pv.model_id, pv.voice_id.to_lowercase()))
                    .or_default()
                    .push(other.name.clone());
            }
        }
        let mut models: Vec<_> = self
            .connected_models(secrets)?
            .into_iter()
            .map(|m| (crate::ai::evaluate_fit(&m, ProductionTask::Dialogue), m))
            .filter(|(fit, m)| fit.qualifies && !m.constraints.voices.is_empty())
            .collect();
        models.sort_by_key(|(fit, _)| std::cmp::Reverse((fit.quality, fit.score)));
        let mut out = Vec::new();
        for (_, m) in models {
            for v in &m.constraints.voices {
                let who = |model: &str| {
                    taken
                        .get(&(
                            m.provider_id.clone(),
                            model.to_string(),
                            v.id.to_lowercase(),
                        ))
                        .cloned()
                        .unwrap_or_default()
                };
                let mut taken_by = who(&m.model_id);
                taken_by.extend(who(""));
                out.push(VoiceChoice {
                    provider_id: m.provider_id.clone(),
                    model_id: m.model_id.clone(),
                    model_name: m.display_name.clone(),
                    voice_id: v.id.clone(),
                    label: v.label.clone(),
                    description: v.description.clone(),
                    taken_by,
                });
            }
        }
        Ok(out)
    }

    /// A character's auditions, latest first.
    pub fn voice_auditions(&self, element_id: &str) -> Result<Vec<VoiceAudition>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(&format!(
            "{AUDITION_SELECT} WHERE u.element_id = ?1 ORDER BY u.rowid DESC"
        ))?;
        let rows = stmt
            .query_map(params![element_id], audition_from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn voice_audition(&self, audition_id: &str) -> Result<VoiceAudition, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.query_row(
            &format!("{AUDITION_SELECT} WHERE u.id = ?1"),
            params![audition_id],
            audition_from_row,
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("voice audition {audition_id}")))
    }

    /// Reads a line in one of a speech model's voices. With no `line`, the
    /// character's first line in the script. A reading already on file for
    /// the same voice and line is returned as it is.
    pub async fn audition_voice(
        &self,
        secrets: &SecretStore,
        element_id: &str,
        voice: &VoicePick,
        line: Option<&str>,
        confirm_paid: bool,
    ) -> Result<VoiceAudition, CoreError> {
        self.require_character(element_id)?;
        let element = self.get_library_element(element_id)?;
        let provider_id = crate::ai::canonical_provider_id(&voice.provider_id)?;
        let (model_id, voice_id) = (voice.model_id.as_str(), voice.voice_id.as_str());
        self.require_voice(provider_id, model_id, voice_id)?;
        let sides = self.character_sides(element_id)?;
        let asked = line.map(str::trim).filter(|l| !l.is_empty());
        let (text, delivery) = match asked {
            Some(l) => (
                l.chars().take(MAX_TRAIT_CHARS).collect::<String>(),
                sides
                    .iter()
                    .find(|s| s.line.trim() == l)
                    .map(|s| s.delivery.clone())
                    .unwrap_or_default(),
            ),
            None => match sides.first() {
                Some(s) => (s.line.trim().to_string(), s.delivery.clone()),
                None => (
                    format!("My name is {}. This is how I sound.", element.name.trim()),
                    String::new(),
                ),
            },
        };
        if let Some(heard) = self.voice_auditions(element_id)?.into_iter().find(|a| {
            a.asset_id.is_some()
                && a.provider_id == provider_id
                && a.model_id == model_id
                && a.voice_id == voice_id
                && a.line == text
        }) {
            return Ok(heard);
        }
        let now_ms = unix_millis();
        let id = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let id = next_id(&conn, "aud", now_ms)?;
            conn.execute(
                "INSERT INTO voice_auditions
                    (id, element_id, provider_id, model_id, voice_id, line, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    element_id,
                    provider_id,
                    model_id,
                    voice_id,
                    text,
                    now_ms.to_string()
                ],
            )?;
            id
        };
        let traits = self.character_sheet(element_id)?.traits;
        let made = self
            .run_job_with(
                secrets,
                SubmitJobRequest {
                    project_id: element.project_id.clone(),
                    target_kind: "voice_audition".to_string(),
                    target_id: Some(id.clone()),
                    provider_override: Some(provider_id.to_string()),
                    model_override: Some(model_id.to_string()),
                    confirm_paid,
                    ..SubmitJobRequest::new(ProductionTask::Dialogue, text.clone())
                },
                JobExtras {
                    speech_lines: vec![SpeechLine {
                        speaker: element.name.clone(),
                        text,
                        voice_id: Some(voice_id.to_string()),
                        style: speech_style(&traits.voice, &delivery),
                    }],
                    ..JobExtras::default()
                },
            )
            .await;
        self.record_outcome("voice_auditions", &id, made.map(|r| r.job))?;
        self.voice_audition(&id)
    }

    /// A finished reading takes its place (`finalize_job`).
    pub(crate) fn land_audition(
        &self,
        audition_id: &str,
        job_id: &str,
        asset_id: &str,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "UPDATE voice_auditions SET job_id = ?2, asset_id = ?3, state = 'ready', error = ''
             WHERE id = ?1 AND state IN ('pending', 'failed')",
            params![audition_id, job_id, asset_id],
        )?;
        Ok(())
    }

    /// The model must exist and, when it lists its voices, offer this one.
    fn require_voice(
        &self,
        provider_id: &str,
        model_id: &str,
        voice_id: &str,
    ) -> Result<(), CoreError> {
        let models = self.provider_models(provider_id)?;
        let Some(model) = models.iter().find(|m| m.model_id == model_id) else {
            return Err(CoreError::NotFound(format!("speech model {model_id}")));
        };
        if voice_id.trim().is_empty()
            || (!model.constraints.voices.is_empty() && !model.offers_voice(voice_id))
        {
            return Err(CoreError::InvalidInput(format!(
                "{} has no voice \"{voice_id}\"",
                model.display_name
            )));
        }
        Ok(())
    }

    /// Casts a voice: the character speaks in it on that speech model from
    /// now on, and lines already voiced are marked to redo.
    ///
    /// The voice is kept on a Voice element of the character's own, made
    /// here when the character has none or shares one.
    pub fn cast_voice(
        &self,
        element_id: &str,
        voice: &VoicePick,
    ) -> Result<CharacterCasting, CoreError> {
        self.require_character(element_id)?;
        let provider_id = crate::ai::canonical_provider_id(&voice.provider_id)?;
        let (model_id, voice_id) = (voice.model_id.as_str(), voice.voice_id.as_str());
        self.require_voice(provider_id, model_id, voice_id)?;
        let element = self.get_library_element(element_id)?;
        let own_voice: Option<String> = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT cv.voice_element_id FROM character_voices cv
                 WHERE cv.character_element_id = ?1
                   AND (SELECT COUNT(*) FROM character_voices o
                        WHERE o.voice_element_id = cv.voice_element_id) = 1",
                params![element_id],
                |r| r.get(0),
            )
            .optional()?
        };
        let before = self.character_voices(element_id)?;
        let voice_element = match own_voice {
            Some(v) => v,
            None => {
                let sound = self.character_sheet(element_id)?.traits.voice;
                let v = self.create_library_element(CreateElementRequest {
                    project_id: element.project_id.clone(),
                    kind: ElementKind::Voice,
                    name: format!("{}'s voice", element.name.trim()),
                    description: sound.clone(),
                    prompt_notes: sound,
                    initial_asset_ids: Vec::new(),
                })?;
                self.cast_character_voice(element_id, Some(&v.id))?;
                v.id
            }
        };
        self.set_voice_casting(&voice_element, provider_id, model_id, voice_id)?;
        self.mark_cast_audition(element_id, provider_id, model_id, voice_id)?;
        if before != self.character_voices(element_id)? {
            self.mark_character_shots_stale(&element, true, "Voice recast: redo the line")?;
        }
        self.character_casting(element_id)
    }
}

impl StudioStore {
    /// Does again the casting work behind a failed job: the same headshot,
    /// view or reading, asked for the way it was the first time (the ledger
    /// keeps neither the voice nor the picture's shape). `None` when the
    /// job is not casting work.
    pub(crate) async fn retry_casting_job(
        &self,
        secrets: &SecretStore,
        job: &GenerationJob,
        confirm_paid: bool,
    ) -> Result<Option<GenerationJob>, CoreError> {
        let Some(target) = job.target_id.as_deref().filter(|t| !t.is_empty()) else {
            return Ok(None);
        };
        let done = |job_id: Option<String>, error: String| -> Result<GenerationJob, CoreError> {
            match job_id {
                Some(id) => self.get_job(&id),
                None => Err(CoreError::Provider(error)),
            }
        };
        match job.target_kind.as_str() {
            "casting_candidate" => {
                let shot = self.shoot_candidate(secrets, target, confirm_paid).await?;
                done(shot.job_id, shot.error).map(Some)
            }
            "voice_audition" => {
                let a = self.voice_audition(target)?;
                let heard = self
                    .audition_voice(
                        secrets,
                        &a.element_id,
                        &VoicePick::new(&a.provider_id, &a.model_id, &a.voice_id),
                        Some(&a.line),
                        confirm_paid,
                    )
                    .await?;
                done(heard.job_id, heard.error).map(Some)
            }
            kind => match kind
                .strip_prefix("identity_view.")
                .and_then(ViewRole::parse)
            {
                Some(view) => self
                    .generate_identity_view(secrets, target, view, confirm_paid)
                    .await
                    .map(Some),
                None => Ok(None),
            },
        }
    }

    /// Marks the audition of the voice just cast. A character has one cast
    /// voice per speech model, so only that model's earlier mark is cleared.
    pub(crate) fn mark_cast_audition(
        &self,
        element_id: &str,
        provider_id: &str,
        model_id: &str,
        voice_id: &str,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "UPDATE voice_auditions SET state = 'ready'
             WHERE element_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND state = 'cast'",
            params![element_id, provider_id, model_id],
        )?;
        conn.execute(
            "UPDATE voice_auditions SET state = 'cast'
             WHERE element_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND voice_id = ?4
               AND asset_id IS NOT NULL",
            params![element_id, provider_id, model_id, voice_id],
        )?;
        Ok(())
    }
}

/// The picture that fills one view of the identity set: the face for the
/// front, else the studio's own view, else whatever was filed by hand under
/// a label that reads as that view.
fn identity_picture(
    element: &LibraryElement,
    view: ViewRole,
) -> Option<&crate::library::ElementAsset> {
    let pictures = || {
        element
            .assets
            .iter()
            .filter(|a| a.asset.kind == MediaKind::Image)
    };
    if view == ViewRole::FaceFront {
        let face = face_asset(element)?;
        return pictures().find(|a| a.asset_id == face);
    }
    pictures()
        .find(|a| a.angle_label == view.label())
        .or_else(|| pictures().find(|a| ViewRole::of(&a.angle_label) == view))
}

const CANDIDATE_SELECT: &str = "SELECT c.id, c.round_id, c.element_id, c.slot, c.job_id,
        c.asset_id, a.blob_sha256, c.reference_asset_id, c.state, c.error, c.created_at_ms,
        j.status, j.error_message
    FROM casting_candidates c
    LEFT JOIN media_assets a ON a.id = c.asset_id
    LEFT JOIN generation_jobs j ON j.id = c.job_id";

const AUDITION_SELECT: &str = "SELECT u.id, u.element_id, u.provider_id, u.model_id, u.voice_id,
        u.line, u.job_id, u.asset_id, a.blob_sha256, u.state, u.error, u.created_at_ms,
        j.status, j.error_message
    FROM voice_auditions u
    LEFT JOIN media_assets a ON a.id = u.asset_id
    LEFT JOIN generation_jobs j ON j.id = u.job_id";

/// The state to show: a recorded `pending` whose job has since failed, or
/// that never got a job at all, is a failure.
fn shown_state(
    state: &str,
    error: String,
    has_job: bool,
    created_at_ms: &str,
    job_status: Option<String>,
    job_error: Option<String>,
) -> (CandidateState, String) {
    let state = CandidateState::parse(state);
    if state != CandidateState::Pending {
        return (state, error);
    }
    if matches!(job_status.as_deref(), Some("failed" | "cancelled")) {
        return (
            CandidateState::Failed,
            job_error.unwrap_or_else(|| "It did not finish.".into()),
        );
    }
    let age = unix_millis().saturating_sub(created_at_ms.parse().unwrap_or(0));
    if !has_job && age > NEVER_STARTED_MS {
        return (CandidateState::Failed, "It never started.".into());
    }
    (state, error)
}

fn candidate_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CastingCandidate> {
    let job_id: Option<String> = r.get(4)?;
    let created: String = r.get(10)?;
    let (state, error) = shown_state(
        &r.get::<_, String>(8)?,
        r.get(9)?,
        job_id.is_some(),
        &created,
        r.get(11)?,
        r.get(12)?,
    );
    Ok(CastingCandidate {
        id: r.get(0)?,
        round_id: r.get(1)?,
        element_id: r.get(2)?,
        slot: r.get(3)?,
        job_id,
        asset_id: r.get(5)?,
        blob_sha256: r.get(6)?,
        reference_asset_id: r.get(7)?,
        state,
        error,
    })
}

fn audition_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VoiceAudition> {
    let job_id: Option<String> = r.get(6)?;
    let created_at_ms: String = r.get(11)?;
    let (state, error) = shown_state(
        &r.get::<_, String>(9)?,
        r.get(10)?,
        job_id.is_some(),
        &created_at_ms,
        r.get(12)?,
        r.get(13)?,
    );
    Ok(VoiceAudition {
        id: r.get(0)?,
        element_id: r.get(1)?,
        provider_id: r.get(2)?,
        model_id: r.get(3)?,
        voice_id: r.get(4)?,
        line: r.get(5)?,
        job_id,
        asset_id: r.get(7)?,
        blob_sha256: r.get(8)?,
        state,
        error,
        created_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_sheet_keeps_the_brief_and_the_cast_state() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        let proj = store.create_project("Harbor Light").expect("project");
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
                .expect("element")
        };
        let mara = element(ElementKind::Character, "MARA");

        let blank = store.character_sheet(&mara.id).expect("sheet");
        assert!(blank.traits.is_empty());
        assert_eq!(blank.cast_state, CastState::Uncast);

        let traits = CharacterTraits {
            age: "  early 40s ".into(),
            presents_as: "woman".into(),
            hair: "cropped grey".into(),
            voice: "low, warm, slightly hoarse".into(),
            manner: "x".repeat(MAX_TRAIT_CHARS + 50),
            ..CharacterTraits::default()
        };
        let sheet = store
            .set_character_traits(&mara.id, &traits)
            .expect("brief");
        assert_eq!(sheet.traits.age, "early 40s");
        assert_eq!(sheet.traits.manner.chars().count(), MAX_TRAIT_CHARS);
        // Only what a camera sees goes into a picture prompt.
        assert_eq!(sheet.traits.appearance(), "woman, early 40s; cropped grey");

        store
            .set_cast_state(&mara.id, CastState::Provisional)
            .expect("state");
        let sheet = store.character_sheet(&mara.id).expect("sheet");
        assert_eq!(sheet.cast_state, CastState::Provisional);
        assert_eq!(sheet.traits.hair, "cropped grey", "the brief survives");

        // Only characters are cast.
        let office = element(ElementKind::Location, "HARBOR OFFICE");
        assert!(store.set_character_traits(&office.id, &traits).is_err());
        assert!(store.set_character_traits("nope", &traits).is_err());
    }

    const SCRIPT: &str = "INT. HARBOR OFFICE - NIGHT\n\nMARA pencils four letters on a tide table. JONAS watches from the door.\n\nMARA\n(not looking up)\nYou kept the log.\n\nJONAS\nEvery night.\n\nMARA (V.O.)\nI should have known then.\n";

    /// A studio on the offline demo, with Harbor Light broken down.
    fn harbor() -> (TempDir, StudioStore, SecretStore, String, String) {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store.set_demo_providers(true);
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(crate::production::CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: SCRIPT.into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        (dir, store, secrets, proj.id, video.id)
    }

    fn character(store: &StudioStore, project_id: &str, name: &str) -> LibraryElement {
        store
            .list_library_elements(Some(project_id), true, Some(ElementKind::Character))
            .expect("elements")
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .expect("character")
    }

    /// A picture somebody brought in themselves.
    fn picture(store: &StudioStore, name: &str) -> crate::project::MediaAsset {
        let path = store.data_dir.join(name.replace('/', "-"));
        crate::media::generate_demo_image(&path, "#445566", 320, 180).expect("demo image");
        let asset = store
            .import_media_file(&path, None, "test", "{}")
            .expect("import");
        let _ = std::fs::remove_file(&path);
        asset
    }

    fn blank_character(name: &str) -> LibraryElement {
        LibraryElement {
            id: "el-1".into(),
            scope: "project".into(),
            project_id: None,
            kind: ElementKind::Character,
            name: name.into(),
            description: String::new(),
            prompt_notes: String::new(),
            current_revision: 1,
            lifecycle: ElementLifecycle::Draft,
            cover_blob_sha256: None,
            assets: Vec::new(),
            revisions: Vec::new(),
            created_at_ms: String::new(),
            updated_at_ms: String::new(),
        }
    }

    fn pictures(e: &LibraryElement) -> Vec<(String, bool)> {
        e.assets
            .iter()
            .map(|a| (a.angle_label.clone(), a.is_cover))
            .collect()
    }

    #[test]
    fn sides_are_the_characters_own_lines() {
        let (_dir, store, _secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let sides = store.character_sides(&mara.id).expect("sides");
        let lines: Vec<(&str, &str, bool)> = sides
            .iter()
            .map(|s| (s.line.as_str(), s.delivery.as_str(), s.off_screen))
            .collect();
        assert_eq!(
            lines,
            [
                ("You kept the log.", "not looking up", false),
                ("I should have known then.", "", true),
            ]
        );
        assert!(sides[0].scene_heading.contains("HARBOR OFFICE"));
    }

    #[test]
    fn prompts_say_who_how_and_where() {
        let p = headshot_prompt(
            "woman, early 40s; cropped grey",
            FACES[0],
            PHOTOREAL,
            "tired",
        );
        assert!(p.contains("woman, early 40s; cropped grey"), "{p}");
        assert!(
            p.contains(FACES[0]) && p.contains("mid-grey seamless"),
            "{p}"
        );
        assert!(p.ends_with("Direction for this round: tired."), "{p}");
        assert!(!headshot_prompt("x", FACES[0], PHOTOREAL, " ").contains("Direction"));

        // A description filed twice is said once.
        let twice = LibraryElement {
            description: "radar operator in her 40s".into(),
            prompt_notes: "Radar operator in her 40s".into(),
            ..blank_character("MARA")
        };
        assert_eq!(
            casting_brief(&twice, &CharacterTraits::default()),
            "radar operator in her 40s"
        );
        assert_eq!(
            casting_brief(&blank_character("MARA"), &CharacterTraits::default()),
            "a film character named MARA"
        );

        let again = callback_prompt(POSES[1], PHOTOREAL, "shorter hair");
        assert!(again.starts_with("The same person as in the reference image"));
        assert!(again.contains("Change only this: shorter hair."), "{again}");
        assert!(callback_prompt(POSES[0], PHOTOREAL, "").contains("A new photograph of them"));

        let body = identity_view_prompt(ViewRole::FullBody, "an oilskin coat", PHOTOREAL);
        assert!(body.contains("head to toe") && body.contains("wearing an oilskin coat"));
        assert!(identity_view_prompt(ViewRole::FaceProfile, "coat", PHOTOREAL).contains("profile"));
        assert!(!identity_view_prompt(ViewRole::FaceProfile, "coat", PHOTOREAL).contains("coat"));
    }

    #[tokio::test]
    async fn a_round_is_shot_judged_called_back_and_cast() {
        let (_dir, store, secrets, project_id, video_id) = harbor();
        let mara = character(&store, &project_id, "Mara");
        store
            .set_character_traits(
                &mara.id,
                &CharacterTraits {
                    presents_as: "woman".into(),
                    age: "early 40s".into(),
                    hair: "cropped grey".into(),
                    ..CharacterTraits::default()
                },
            )
            .expect("brief");
        // A still made before casting: it will show the wrong face.
        let shot = store
            .get_video_detail(&video_id)
            .expect("detail")
            .shots
            .into_iter()
            .find(|s| s.linked_element_ids.contains(&mara.id))
            .expect("a shot with MARA");
        store
            .generate_shot_still(&secrets, &shot.id, false)
            .await
            .expect("still");

        let round = store
            .run_casting_round(&secrets, &mara.id, "", 3, &[], false)
            .await
            .expect("round");
        assert_eq!(round.round_number, 1);
        assert_eq!(round.candidates.len(), 3);
        assert!(
            round
                .candidates
                .iter()
                .all(|c| c.state == CandidateState::Ready && c.blob_sha256.is_some()),
            "{:?}",
            round.candidates
        );
        // Three briefs for three different people, all on the brief.
        let prompts: Vec<String> = round
            .candidates
            .iter()
            .map(|c| store.get_job(c.job_id.as_deref().unwrap()).unwrap().prompt)
            .collect();
        assert!(
            prompts
                .iter()
                .all(|p| p.contains("woman, early 40s; cropped grey"))
        );
        assert!(prompts[0] != prompts[1] && prompts[1] != prompts[2]);

        let [a, b, c] = &round.candidates[..] else {
            panic!("three candidates")
        };
        let kept = store
            .mark_candidate(&a.id, CandidateState::Kept)
            .expect("keep");
        assert_eq!(kept.state, CandidateState::Kept);
        store
            .mark_candidate(&b.id, CandidateState::Rejected)
            .expect("reject");
        assert!(store.mark_candidate(&c.id, CandidateState::Cast).is_err());

        // Call the keeper back with a note: the same face, seen again.
        let second = store
            .run_casting_round(
                &secrets,
                &mara.id,
                "more weathered",
                2,
                std::slice::from_ref(&a.id),
                false,
            )
            .await
            .expect("callback");
        assert_eq!(second.round_number, 2);
        assert_eq!(second.note, "more weathered");
        for cand in &second.candidates {
            assert_eq!(cand.reference_asset_id, a.asset_id);
            let job = store.get_job(cand.job_id.as_deref().unwrap()).unwrap();
            assert!(
                job.prompt.contains("Change only this: more weathered"),
                "{}",
                job.prompt
            );
        }
        // Somebody else's headshot cannot be called back for MARA.
        let jonas = character(&store, &project_id, "Jonas");
        assert!(
            store
                .open_casting_round(&jonas.id, "", 2, std::slice::from_ref(&a.id))
                .is_err()
        );

        // Cast one. It is the character's face, and the only one.
        let cast = store.cast_candidate(&a.id).expect("cast");
        assert_eq!(cast.sheet.cast_state, CastState::Cast);
        assert_eq!(
            pictures(&cast.element),
            [(ViewRole::FaceFront.label().to_string(), true)]
        );
        assert_eq!(cast.element.assets[0].asset_id, a.asset_id.clone().unwrap());
        assert_eq!(cast.member.views, [ViewRole::FaceFront]);
        assert_eq!(cast.rounds[0].candidates[0].state, CandidateState::Cast);
        assert!(
            store
                .mark_candidate(&a.id, CandidateState::Rejected)
                .is_err()
        );
        // The still made before shows somebody else now.
        let shot = store
            .get_video_detail(&video_id)
            .expect("detail")
            .shots
            .into_iter()
            .find(|s| s.id == shot.id)
            .unwrap();
        assert!(shot.is_stale, "the earlier still is marked to redo");

        // Recast: the first choice steps back to kept, its picture comes off.
        let recast = store
            .cast_candidate(&second.candidates[0].id)
            .expect("recast");
        assert_eq!(recast.rounds[0].candidates[0].state, CandidateState::Kept);
        assert_eq!(recast.rounds[1].candidates[0].state, CandidateState::Cast);
        assert_eq!(recast.element.assets.len(), 1);
        assert_eq!(
            Some(&recast.element.assets[0].asset_id),
            second.candidates[0].asset_id.as_ref()
        );
    }

    #[tokio::test]
    async fn identity_views_are_made_from_the_face_and_filed_by_view() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        // No face, nothing to make them from.
        let err = store
            .generate_identity_views(&secrets, &mara.id, false)
            .await
            .expect_err("needs a face");
        assert!(err.to_string().contains("Cast a face for"), "{err}");

        let round = store
            .run_casting_round(&secrets, &mara.id, "", 1, &[], false)
            .await
            .expect("round");
        store.cast_candidate(&round.candidates[0].id).expect("cast");
        let jobs = store
            .generate_identity_views(&secrets, &mara.id, false)
            .await
            .expect("views");
        assert_eq!(jobs.len(), 3);
        assert!(jobs.iter().all(|j| j.status == JobStatus::Completed));
        let casting = store.character_casting(&mara.id).expect("casting");
        assert_eq!(
            pictures(&casting.element),
            [
                ("Face, front".to_string(), true),
                ("Face, three-quarter".to_string(), false),
                ("Face, profile".to_string(), false),
                ("Full body".to_string(), false),
            ]
        );
        assert_eq!(casting.member.views.len(), 4);
        // Nothing left to make.
        assert!(
            store
                .generate_identity_views(&secrets, &mara.id, false)
                .await
                .expect("views")
                .is_empty()
        );
        // Redoing one view replaces it.
        let before = casting.element.assets[2].asset_id.clone();
        store
            .generate_identity_view(&secrets, &mara.id, ViewRole::FaceProfile, false)
            .await
            .expect("profile again");
        let after = store.get_library_element(&mara.id).expect("element");
        assert_eq!(after.assets.len(), 4);
        let profile = after
            .assets
            .iter()
            .find(|a| a.angle_label == "Face, profile")
            .expect("profile");
        assert_ne!(profile.asset_id, before);
        // The face is not one of the views to generate.
        assert!(
            store
                .generate_identity_view(&secrets, &mara.id, ViewRole::FaceFront, false)
                .await
                .is_err()
        );
    }

    /// Review of phase 1: a view still rendering when the character was
    /// recast landed on the new face, so wide shots led with one person's
    /// body beside another's face.
    #[tokio::test]
    async fn a_view_of_an_earlier_face_is_not_filed_on_a_recast_character() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let round = store
            .run_casting_round(&secrets, &mara.id, "", 2, &[], false)
            .await
            .expect("round");
        let (first, second) = (&round.candidates[0], &round.candidates[1]);
        store.cast_candidate(&first.id).expect("cast the first");
        // A view of the first face, made but not yet landed...
        let late = store
            .run_generation_job(
                &secrets,
                SubmitJobRequest::new(ProductionTask::DesignReference, "full length".to_string()),
            )
            .await
            .expect("a picture")
            .output_asset
            .expect("asset");
        // ...when the second is cast.
        store.cast_candidate(&second.id).expect("recast");
        let old_face = first.asset_id.as_deref();
        assert!(
            !store
                .land_identity_view(&mara.id, ViewRole::FullBody, &late.id, old_face)
                .expect("land")
        );
        let after = store.character_casting(&mara.id).expect("casting");
        assert_eq!(after.member.views, [ViewRole::FaceFront]);
        // Made from the face the character has now, it is filed.
        let new_face = second.asset_id.as_deref();
        assert!(
            store
                .land_identity_view(&mara.id, ViewRole::FullBody, &late.id, new_face)
                .expect("land")
        );

        // Casting the face that is already cast changes nothing.
        let before = store.character_casting(&mara.id).expect("casting");
        let again = store.cast_candidate(&second.id).expect("cast again");
        assert_eq!(pictures(&again.element), pictures(&before.element));
        assert_eq!(
            again.element.current_revision,
            before.element.current_revision
        );
    }

    /// Review of phase 1: landing a view removed any picture whose label
    /// read as the same view, so a hand-filed "Wardrobe" picture vanished
    /// when the full-length view was made; and the app read labels its own
    /// way, offering to pay for a view the character already had.
    #[tokio::test]
    async fn pictures_filed_by_hand_stay_and_fill_their_frame() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let round = store
            .run_casting_round(&secrets, &mara.id, "", 1, &[], false)
            .await
            .expect("round");
        store.cast_candidate(&round.candidates[0].id).expect("cast");
        let by_hand = |label: &str| {
            let asset = picture(&store, &format!("{label}.png"));
            store
                .add_element_asset(&mara.id, &asset.id, label, false)
                .expect("filed");
            asset.id
        };
        let wardrobe = by_hand("Wardrobe");
        let turn = by_hand("3/4 Turn");

        let frame = |c: &CharacterCasting, view: ViewRole| {
            c.identity
                .iter()
                .find(|f| f.view == view)
                .cloned()
                .expect("a frame per view")
        };
        let casting = store.character_casting(&mara.id).expect("casting");
        assert_eq!(casting.identity.len(), 4);
        assert_eq!(
            frame(&casting, ViewRole::FaceThreeQuarter)
                .asset_id
                .as_deref(),
            Some(turn.as_str())
        );
        assert_eq!(
            frame(&casting, ViewRole::FullBody).asset_id.as_deref(),
            Some(wardrobe.as_str())
        );
        assert!(frame(&casting, ViewRole::FaceProfile).asset_id.is_none());
        // Only the profile is missing, so only the profile is made.
        let made = store
            .generate_identity_views(&secrets, &mara.id, false)
            .await
            .expect("views");
        assert_eq!(made.len(), 1);

        // Shooting the studio's own full-length view leaves the wardrobe
        // picture on file, and the frame shows the studio's.
        store
            .generate_identity_view(&secrets, &mara.id, ViewRole::FullBody, false)
            .await
            .expect("full body");
        let casting = store.character_casting(&mara.id).expect("casting");
        let labels: Vec<String> = pictures(&casting.element)
            .into_iter()
            .map(|p| p.0)
            .collect();
        assert!(labels.contains(&"Wardrobe".to_string()), "{labels:?}");
        assert!(labels.contains(&"Full body".to_string()), "{labels:?}");
        assert_ne!(
            frame(&casting, ViewRole::FullBody).asset_id.as_deref(),
            Some(wardrobe.as_str())
        );
    }

    /// Review of phase 1: leaving the desk and coming back re-armed the
    /// paid buttons, because only the page knew a picture was being shot.
    #[tokio::test]
    async fn a_picture_in_hand_is_not_started_twice() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let round = store
            .open_casting_round(&mara.id, "", 1, &[])
            .expect("round");
        let headshot = &round.candidates[0];
        let jobs = |store: &StudioStore| -> u32 {
            let conn = store.conn.lock().unwrap();
            conn.query_row("SELECT COUNT(*) FROM generation_jobs", [], |r| r.get(0))
                .unwrap()
        };
        {
            let _shooting = store
                .take_in_hand(format!("candidate:{}", headshot.id))
                .expect("in hand");
            let same = store
                .shoot_candidate(&secrets, &headshot.id, false)
                .await
                .expect("already being shot");
            assert_eq!(same.state, CandidateState::Pending);
            assert_eq!(jobs(&store), 0);
        }
        let shot = store
            .shoot_candidate(&secrets, &headshot.id, false)
            .await
            .expect("shot");
        assert_eq!(shot.state, CandidateState::Ready);
        store.cast_candidate(&shot.id).expect("cast");

        let before = jobs(&store);
        let _shooting = store
            .take_in_hand(format!("view:{}:full_body", mara.id))
            .expect("in hand");
        let casting = store.character_casting(&mara.id).expect("casting");
        let in_flight: Vec<ViewRole> = casting
            .identity
            .iter()
            .filter(|f| f.in_flight)
            .map(|f| f.view)
            .collect();
        assert_eq!(in_flight, [ViewRole::FullBody]);
        let err = store
            .generate_identity_view(&secrets, &mara.id, ViewRole::FullBody, false)
            .await
            .expect_err("already being shot");
        assert!(err.to_string().contains("already being shot"), "{err}");
        assert_eq!(jobs(&store), before);
    }

    /// Review of phase 1: a headshot whose shoot died with the app stayed
    /// "still being shot" for a quarter of an hour, with the desk locked.
    #[tokio::test]
    async fn pictures_cut_short_by_a_restart_can_be_shot_again_at_once() {
        let dir = TempDir::new().expect("temp dir");
        let data = dir.path().join("studio");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let (mara_id, headshot_id) = {
            let store = StudioStore::open_in_dir(&data).expect("store");
            let proj = store.create_project("Harbor Light").expect("project");
            let mara = store
                .create_library_element(CreateElementRequest {
                    project_id: Some(proj.id.clone()),
                    kind: ElementKind::Character,
                    name: "Mara".into(),
                    description: String::new(),
                    prompt_notes: String::new(),
                    initial_asset_ids: Vec::new(),
                })
                .expect("character");
            let round = store
                .open_casting_round(&mara.id, "", 1, &[])
                .expect("round");
            assert_eq!(round.candidates[0].state, CandidateState::Pending);
            (mara.id, round.candidates[0].id.clone())
        };
        let store = StudioStore::open_in_dir(&data).expect("reopened");
        store.set_demo_providers(true);
        let rounds = store.casting_rounds(&mara_id).expect("rounds");
        let cut_short = &rounds[0].candidates[0];
        assert_eq!(cut_short.state, CandidateState::Failed);
        assert!(
            cut_short.error.contains("closed before"),
            "{}",
            cut_short.error
        );
        let shot = store
            .shoot_candidate(&secrets, &headshot_id, false)
            .await
            .expect("shot again");
        assert_eq!(shot.state, CandidateState::Ready);
    }

    /// Review of phase 1: Retry on a failed casting job re-ran it from what
    /// the ledger kept, which has neither the voice nor the picture's
    /// shape. A retried reading came back in the model's default voice,
    /// filed under the voice that was asked for.
    #[tokio::test]
    async fn retrying_a_failed_casting_job_does_the_same_work_again() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let heard = store
            .audition_voice(
                &secrets,
                &mara.id,
                &VoicePick::new("demo", "demo-audio-v1", "demo-high"),
                None,
                false,
            )
            .await
            .expect("audition");
        let job_id = heard.job_id.clone().expect("job");
        // As if the reading had failed at the service.
        let fail = |job_id: &str, table: &str, row: &str| {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE generation_jobs SET status = 'failed', error_message = 'timed out',
                        output_asset_id = NULL WHERE id = ?1",
                params![job_id],
            )
            .unwrap();
            conn.execute(
                &format!(
                    "UPDATE {table} SET state = 'failed', asset_id = NULL, error = 'timed out'
                     WHERE id = ?1"
                ),
                params![row],
            )
            .unwrap();
        };
        fail(&job_id, "voice_auditions", &heard.id);
        let again = store
            .retry_job(&secrets, &job_id, false)
            .await
            .expect("retry");
        assert_eq!(again.job.status, JobStatus::Completed);
        assert!(again.output_asset.is_some());
        let voices: String = {
            let conn = store.conn.lock().unwrap();
            conn.query_row(
                "SELECT params_json FROM generation_jobs WHERE id = ?1",
                params![again.job.id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(voices.contains("demo-high"), "the same voice: {voices}");
        let readings = store.voice_auditions(&mara.id).expect("auditions");
        let landed = readings
            .iter()
            .find(|a| a.job_id.as_deref() == Some(again.job.id.as_str()))
            .expect("the new reading is on file");
        assert_eq!(landed.voice_id, "demo-high");
        assert_eq!(landed.state, CandidateState::Ready);

        // A headshot is shot again as a headshot, on the same frame.
        let round = store
            .run_casting_round(&secrets, &mara.id, "", 1, &[], false)
            .await
            .expect("round");
        let shot = &round.candidates[0];
        let shot_job = shot.job_id.clone().expect("job");
        fail(&shot_job, "casting_candidates", &shot.id);
        let again = store
            .retry_job(&secrets, &shot_job, false)
            .await
            .expect("retry");
        assert_eq!(again.job.target_kind, "casting_candidate");
        let frame = &store.casting_rounds(&mara.id).expect("rounds")[0].candidates[0];
        assert_eq!(frame.state, CandidateState::Ready);
        assert_eq!(frame.job_id.as_deref(), Some(again.job.id.as_str()));
        assert!(again.output_asset.is_some());

        // Work that was one step of something larger says where to run it.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE generation_jobs SET status = 'failed', target_kind = 'scene_plan'
                 WHERE id = ?1",
                params![shot_job],
            )
            .unwrap();
        }
        let err = store
            .retry_job(&secrets, &shot_job, false)
            .await
            .expect_err("not retried on its own");
        assert!(err.to_string().contains("Writer's Room"), "{err}");
    }

    /// Review of phase 1: voices are cast per speech model, but casting one
    /// cleared the cast mark on every model's audition.
    #[test]
    fn casting_a_voice_leaves_other_models_auditions_marked() {
        let (_dir, store, _secrets, project_id, _video) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let asset = picture(&store, "a.png");
        let audition = |id: &str, model: &str, voice: &str, state: &str| {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO voice_auditions
                    (id, element_id, provider_id, model_id, voice_id, asset_id, state, created_at_ms)
                 VALUES (?1, ?2, 'venice', ?3, ?4, ?5, ?6, '1')",
                params![id, mara.id, model, voice, asset.id, state],
            )
            .unwrap();
        };
        audition("a1", "tts-kokoro", "af_bella", "cast");
        audition("a2", "tts-kokoro", "af_sky", "ready");
        audition("a3", "tts-eleven", "Rachel", "cast");
        store
            .mark_cast_audition(&mara.id, "venice", "tts-kokoro", "af_sky")
            .expect("mark");
        let states: Vec<(String, String)> = {
            let conn = store.conn.lock().unwrap();
            let mut q = conn
                .prepare("SELECT id, state FROM voice_auditions ORDER BY id")
                .unwrap();
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let want = [("a1", "ready"), ("a2", "cast"), ("a3", "cast")];
        assert_eq!(
            states,
            want.map(|(a, b)| (a.to_string(), b.to_string())).to_vec()
        );
    }

    #[tokio::test]
    async fn a_voice_is_auditioned_cast_and_marked_taken() {
        let (_dir, store, secrets, project_id, video_id) = harbor();
        let mara = character(&store, &project_id, "Mara");
        let jonas = character(&store, &project_id, "Jonas");
        let choices = store.voice_choices(&secrets, &mara.id).expect("choices");
        assert_eq!(
            choices
                .iter()
                .map(|c| c.voice_id.as_str())
                .collect::<Vec<_>>(),
            ["demo-low", "demo-mid", "demo-high"]
        );
        assert!(choices.iter().all(|c| c.taken_by.is_empty()));
        let (p, m) = ("demo", "demo-audio-v1");

        // With no line given she reads her first line, as the script marks it.
        let heard = store
            .audition_voice(
                &secrets,
                &mara.id,
                &VoicePick::new(p, m, "demo-low"),
                None,
                false,
            )
            .await
            .expect("audition");
        assert_eq!(heard.state, CandidateState::Ready, "{}", heard.error);
        assert_eq!(heard.line, "You kept the log.");
        assert!(heard.blob_sha256.is_some());
        // The same reading is not paid for twice.
        let again = store
            .audition_voice(
                &secrets,
                &mara.id,
                &VoicePick::new(p, m, "demo-low"),
                None,
                false,
            )
            .await
            .expect("audition");
        assert_eq!(again.id, heard.id);
        let high = store
            .audition_voice(
                &secrets,
                &mara.id,
                &VoicePick::new(p, m, "demo-high"),
                Some("Every night."),
                false,
            )
            .await
            .expect("audition");
        assert_ne!(
            high.blob_sha256, heard.blob_sha256,
            "two voices, two sounds"
        );
        assert_eq!(store.voice_auditions(&mara.id).expect("list").len(), 2);
        // A voice the model does not have is refused before any spend.
        assert!(
            store
                .audition_voice(
                    &secrets,
                    &mara.id,
                    &VoicePick::new(p, m, "nobody"),
                    None,
                    false
                )
                .await
                .is_err()
        );

        let cast = store
            .cast_voice(&mara.id, &VoicePick::new(p, m, "demo-low"))
            .expect("cast");
        assert!(cast.member.has_voice);
        assert_eq!(cast.voices.len(), 1);
        assert_eq!(cast.voices[0].voice_id, "demo-low");
        let states: Vec<_> = cast
            .auditions
            .iter()
            .map(|a| (a.voice_id.as_str(), a.state))
            .collect();
        assert_eq!(
            states,
            [
                ("demo-high", CandidateState::Ready),
                ("demo-low", CandidateState::Cast)
            ]
        );
        // Shots speak in it.
        let spoken = store
            .cast_voice_for(&project_id, "MARA (V.O.)", Some((p, m)))
            .expect("voice");
        assert_eq!(spoken.voice_id.as_deref(), Some("demo-low"));
        // JONAS is shown who already has it.
        let for_jonas = store.voice_choices(&secrets, &jonas.id).expect("choices");
        let low = for_jonas.iter().find(|c| c.voice_id == "demo-low").unwrap();
        assert_eq!(low.taken_by, ["Mara"]);
        assert!(
            for_jonas
                .iter()
                .filter(|c| c.voice_id != "demo-low")
                .all(|c| c.taken_by.is_empty())
        );

        // Recasting keeps one voice element and marks her voiced lines to redo.
        let shot = store
            .get_video_detail(&video_id)
            .expect("detail")
            .shots
            .into_iter()
            .find(|s| s.dialogue_line == "You kept the log.")
            .expect("her line");
        let take = store
            .generate_shot_take(&secrets, &shot.id, "speech", false)
            .await
            .expect("speech take");
        assert!(!take.take.expect("a take").is_stale);
        let recast = store
            .cast_voice(&mara.id, &VoicePick::new(p, m, "demo-high"))
            .expect("recast");
        assert_eq!(recast.voices.len(), 1);
        assert_eq!(recast.voices[0].voice_id, "demo-high");
        let voices = store
            .list_library_elements(Some(&project_id), true, Some(ElementKind::Voice))
            .expect("voices");
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].name, "Mara's voice");
        let takes = store.list_shot_takes(&shot.id).expect("takes");
        assert!(
            takes.iter().all(|t| t.is_stale),
            "voiced with the old voice"
        );
    }

    #[tokio::test]
    async fn the_cast_list_and_warnings_say_what_is_missing() {
        let (_dir, store, secrets, project_id, video_id) = harbor();
        let cast = store.cast_list(&project_id).expect("cast");
        assert_eq!(cast.len(), 2);
        // Most seen first.
        assert_eq!(cast[0].name, "Mara");
        assert_eq!((cast[0].line_count, cast[1].line_count), (2, 1));
        for m in &cast {
            assert_eq!(m.cast_state, CastState::Uncast);
            assert_eq!(m.missing, ["a face", "a voice"]);
        }
        let warnings = store.cast_warnings(&video_id).expect("warnings");
        assert_eq!(warnings.len(), 2);
        let mara = warnings.iter().find(|w| w.name == "Mara").expect("MARA");
        assert_eq!(mara.problems.len(), 2);
        assert!(mara.problems[0].starts_with("No face yet"));
        assert!(mara.shot_numbers.len() >= 2, "{:?}", mara.shot_numbers);

        // The studio casts her provisionally: shootable, but not reviewed.
        let round = store
            .run_casting_round(&secrets, &mara.element_id, "", 1, &[], false)
            .await
            .expect("round");
        store.cast_candidate(&round.candidates[0].id).expect("cast");
        store
            .cast_voice(
                &mara.element_id,
                &VoicePick::new("demo", "demo-audio-v1", "demo-mid"),
            )
            .expect("voice");
        store
            .set_cast_state(&mara.element_id, CastState::Provisional)
            .expect("provisional");
        let warnings = store.cast_warnings(&video_id).expect("warnings");
        let mara_w = warnings.iter().find(|w| w.name == "Mara").expect("MARA");
        assert_eq!(mara_w.problems.len(), 1);
        assert!(mara_w.problems[0].starts_with("Cast by the studio"));
        assert!(store.cast_list(&project_id).unwrap()[0].missing.is_empty());

        // Confirmed, she is off the list. Locked, she stays cast.
        let confirmed = store.confirm_cast(&mara.element_id).expect("confirm");
        assert_eq!(confirmed.sheet.cast_state, CastState::Cast);
        let warnings = store.cast_warnings(&video_id).expect("warnings");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].name, "Jonas");
        let locked = store.lock_cast(&mara.element_id).expect("lock");
        assert_eq!(locked.element.lifecycle, ElementLifecycle::Locked);
        // Nothing to confirm for a character with no face.
        assert!(store.confirm_cast(&warnings[0].element_id).is_err());
    }

    #[test]
    fn a_candidate_whose_job_failed_or_never_started_shows_as_failed() {
        let now = unix_millis().to_string();
        let old = (unix_millis() - NEVER_STARTED_MS - 1).to_string();
        let shown = |state: &str, has_job, created: &str, job: Option<&str>| {
            shown_state(
                state,
                String::new(),
                has_job,
                created,
                job.map(str::to_string),
                Some("out of credits".to_string()),
            )
        };
        assert_eq!(
            shown("pending", false, &now, None).0,
            CandidateState::Pending
        );
        assert_eq!(
            shown("pending", true, &old, Some("running")).0,
            CandidateState::Pending
        );
        assert_eq!(
            shown("pending", true, &now, Some("failed")),
            (CandidateState::Failed, "out of credits".to_string())
        );
        assert_eq!(
            shown("pending", false, &old, None).0,
            CandidateState::Failed
        );
        // A judged candidate is what it was judged.
        assert_eq!(
            shown("kept", true, &old, Some("failed")).0,
            CandidateState::Kept
        );
    }
}
