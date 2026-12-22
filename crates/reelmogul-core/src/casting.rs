// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Character Studio: the path a production takes from a name in a script to
//! a cast character with a face and a voice that every shot can hold to.
//!
//! A character stays a Library element. This module adds what casting needs
//! around it: the **sheet** (the brief, as structured traits, and how far
//! casting has got), and later the casting rounds, identity views and voice
//! auditions that fill it in.

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::error::CoreError;
use crate::storage::{StudioStore, unix_millis};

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
    #[serde(default)]
    pub traits: CharacterTraits,
    #[serde(default)]
    pub cast_state: CastState,
    /// Empty until the sheet is first written.
    #[serde(default)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{CreateElementRequest, ElementKind};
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
}
