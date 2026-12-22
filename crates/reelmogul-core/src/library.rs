// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Day-0 Studio Library: typed multi-asset Elements (`Character`, `Location`,
//! `Prop`, etc.) with immutable `draft -> approved -> locked` revisions,
//! Apple Photos-style Collections, and Smart Link & Auto-Pin project attachments.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::error::CoreError;
use crate::media::MediaKind;
use crate::project::MediaAsset;
use crate::storage::{StudioStore, next_id, unix_millis};

/// Canonical typed Library element categories from the studio domain model.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    Character,
    Voice,
    Costume,
    Location,
    Prop,
    Vehicle,
    Creature,
    Style,
    Music,
    Sound,
    Reference,
}

impl ElementKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Character => "character",
            Self::Voice => "voice",
            Self::Costume => "costume",
            Self::Location => "location",
            Self::Prop => "prop",
            Self::Vehicle => "vehicle",
            Self::Creature => "creature",
            Self::Style => "style",
            Self::Music => "music",
            Self::Sound => "sound",
            Self::Reference => "reference",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "character" => Ok(Self::Character),
            "voice" => Ok(Self::Voice),
            "costume" => Ok(Self::Costume),
            "location" => Ok(Self::Location),
            "prop" => Ok(Self::Prop),
            "vehicle" => Ok(Self::Vehicle),
            "creature" => Ok(Self::Creature),
            "style" => Ok(Self::Style),
            "music" => Ok(Self::Music),
            "sound" => Ok(Self::Sound),
            "reference" => Ok(Self::Reference),
            other => Err(CoreError::InvalidInput(format!(
                "unknown library element kind: {other}"
            ))),
        }
    }
}

/// Element revision lifecycle state. Locked revisions are immutable; editing a
/// locked element automatically creates `v(N+1)` as a fresh Draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ElementLifecycle {
    Draft,
    Approved,
    Locked,
}

impl ElementLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Approved => "approved",
            Self::Locked => "locked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "draft" => Ok(Self::Draft),
            "approved" => Ok(Self::Approved),
            "locked" => Ok(Self::Locked),
            other => Err(CoreError::InvalidInput(format!(
                "unknown element lifecycle: {other}"
            ))),
        }
    }
}

/// Immutable revision snapshot for a Library element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ElementRevision {
    pub id: String,
    pub element_id: String,
    pub revision_number: u32,
    pub lifecycle: ElementLifecycle,
    pub name: String,
    pub description: String,
    pub prompt_notes: String,
    pub created_at_ms: String,
}

/// Multi-angle reference asset attached to a specific revision of a Library element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ElementAsset {
    pub id: String,
    pub element_id: String,
    pub revision_number: u32,
    pub asset_id: String,
    pub angle_label: String,
    pub is_cover: bool,
    pub sort_order: u32,
    pub asset: MediaAsset,
}

/// Full Library element with its active revision gallery and revision history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct LibraryElement {
    pub id: String,
    /// `"global"` (shared across all projects) or `"project"` (scoped to `project_id`).
    pub scope: String,
    pub project_id: Option<String>,
    pub kind: ElementKind,
    pub name: String,
    pub description: String,
    pub prompt_notes: String,
    pub current_revision: u32,
    pub lifecycle: ElementLifecycle,
    pub cover_blob_sha256: Option<String>,
    pub assets: Vec<ElementAsset>,
    pub revisions: Vec<ElementRevision>,
    pub created_at_ms: String,
    pub updated_at_ms: String,
}

/// Single entry inside a Day-0 Collection album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CollectionItem {
    pub id: String,
    pub collection_id: String,
    /// `"asset"` or `"element"`.
    pub item_type: String,
    pub item_id: String,
    pub sort_order: u32,
    pub display_name: String,
    pub preview_sha256: Option<String>,
}

/// Apple Photos-style Collection grouping any mix of Media Assets and/or Library Elements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Collection {
    pub id: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub name: String,
    pub description: String,
    pub item_count: u32,
    /// Up to 4 SHA-256 digests for rendering a 2x2 album mosaic cover.
    pub mosaic_shas: Vec<String>,
    pub items: Vec<CollectionItem>,
    pub created_at_ms: String,
    pub updated_at_ms: String,
}

/// Smart Link attaching a Global asset, element, or collection into a Project
/// with zero blob duplication and optional immutable revision pinning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProjectAttachment {
    pub id: String,
    pub project_id: String,
    /// `"asset"`, `"element"`, or `"collection"`.
    pub target_type: String,
    pub target_id: String,
    /// Automatically pinned when attaching a Locked element; `None` live-tracks Drafts.
    pub pinned_revision: Option<u32>,
    pub target_name: String,
    pub target_kind: Option<String>,
    pub preview_sha256: Option<String>,
    pub created_at_ms: String,
}

/// Request payload for creating a new typed Library element.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct CreateElementRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    pub kind: ElementKind,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub prompt_notes: String,
    #[serde(default)]
    pub initial_asset_ids: Vec<String>,
}

/// Request payload for updating a Library element (auto-forks `v(N+1)` if locked).
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct UpdateElementRequest {
    pub element_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub prompt_notes: String,
}

/// Voice resolved for a speaker: casting description (used to direct
/// joint-AV video models and TTS style) and the voice id cast for the model
/// asked about, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CastVoice {
    pub description: String,
    pub voice_id: Option<String>,
    /// A voice has been picked for this speaker on at least one model,
    /// whether or not on the model asked about.
    pub is_cast: bool,
}

/// One character's voice casting, for the Library UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VoiceCasting {
    pub voice_element_id: String,
    /// The concrete voice picked for each speech model.
    pub provider_voices: Vec<ProviderVoice>,
    /// Characters cast with this voice.
    pub character_element_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderVoice {
    pub provider_id: String,
    /// The speech model this voice belongs to. Empty means any model of the
    /// service that offers the voice (casting made before voices were kept
    /// per model).
    pub model_id: String,
    pub voice_id: String,
}

impl StudioStore {
    /// Casts a Character element with a Voice element (or clears it with `None`).
    pub fn cast_character_voice(
        &self,
        character_element_id: &str,
        voice_element_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let kind_of = |id: &str| -> Result<String, CoreError> {
            conn.query_row(
                "SELECT kind FROM library_elements WHERE id = ?1",
                params![id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("library element {id}")))
        };
        if kind_of(character_element_id)? != "character" {
            return Err(CoreError::InvalidInput(
                "only characters can be cast with a voice".into(),
            ));
        }
        match voice_element_id {
            Some(v) => {
                if kind_of(v)? != "voice" {
                    return Err(CoreError::InvalidInput("cast a Voice element".into()));
                }
                conn.execute(
                    "INSERT INTO character_voices (character_element_id, voice_element_id) VALUES (?1, ?2)
                     ON CONFLICT(character_element_id) DO UPDATE SET voice_element_id = excluded.voice_element_id",
                    params![character_element_id, v],
                )?;
            }
            None => {
                conn.execute(
                    "DELETE FROM character_voices WHERE character_element_id = ?1",
                    params![character_element_id],
                )?;
            }
        }
        Ok(())
    }

    /// Sets (or clears with an empty voice id) the voice a Voice element uses
    /// on one speech model. An empty `model_id` casts for any model of the
    /// service that offers the voice.
    pub fn set_voice_casting(
        &self,
        voice_element_id: &str,
        provider_id: &str,
        model_id: &str,
        voice_id: &str,
    ) -> Result<VoiceCasting, CoreError> {
        let provider_id = crate::ai::canonical_provider_id(provider_id)?;
        let model_id = model_id.trim();
        if model_id.len() > 200 || model_id.chars().any(char::is_control) {
            return Err(CoreError::InvalidInput("invalid model id".into()));
        }
        if !model_id.is_empty() {
            self.settle_service_wide_voice(voice_element_id, provider_id)?;
        }
        {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let kind: String = conn
                .query_row(
                    "SELECT kind FROM library_elements WHERE id = ?1",
                    params![voice_element_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("library element {voice_element_id}"))
                })?;
            if kind != "voice" {
                return Err(CoreError::InvalidInput(
                    "voice casting applies to Voice elements".into(),
                ));
            }
            let v = voice_id.trim();
            if v.is_empty() {
                conn.execute(
                    "DELETE FROM voice_castings
                     WHERE voice_element_id = ?1 AND provider_id = ?2 AND model_id = ?3",
                    params![voice_element_id, provider_id, model_id],
                )?;
            } else {
                if v.len() > 128 || v.chars().any(char::is_control) {
                    return Err(CoreError::InvalidInput("invalid voice id".into()));
                }
                conn.execute(
                    "INSERT INTO voice_castings (voice_element_id, provider_id, model_id, voice_id)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(voice_element_id, provider_id, model_id)
                     DO UPDATE SET voice_id = excluded.voice_id",
                    params![voice_element_id, provider_id, model_id, v],
                )?;
            }
        }
        self.get_voice_casting(voice_element_id)
    }

    /// Turns a voice cast for "any model of the service" (casting made
    /// before voices were kept per model) into one row per model that offers
    /// it. Done the first time a model of that service is cast on its own:
    /// otherwise the service-wide row would keep answering for the model the
    /// filmmaker just changed or cleared.
    fn settle_service_wide_voice(
        &self,
        voice_element_id: &str,
        provider_id: &str,
    ) -> Result<(), CoreError> {
        let wide: Option<String> = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT voice_id FROM voice_castings
                 WHERE voice_element_id = ?1 AND provider_id = ?2 AND model_id = ''",
                params![voice_element_id, provider_id],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(wide) = wide else {
            return Ok(());
        };
        let models: Vec<String> = self
            .provider_models(provider_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.offers_voice(&wide))
            .map(|m| m.model_id)
            .collect();
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        for model_id in models {
            conn.execute(
                "INSERT OR IGNORE INTO voice_castings
                     (voice_element_id, provider_id, model_id, voice_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![voice_element_id, provider_id, model_id, wide],
            )?;
        }
        conn.execute(
            "DELETE FROM voice_castings
             WHERE voice_element_id = ?1 AND provider_id = ?2 AND model_id = ''",
            params![voice_element_id, provider_id],
        )?;
        Ok(())
    }

    /// Reads a Voice element's casting.
    pub fn get_voice_casting(&self, voice_element_id: &str) -> Result<VoiceCasting, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT provider_id, model_id, voice_id FROM voice_castings
             WHERE voice_element_id = ?1 ORDER BY provider_id, model_id",
        )?;
        let provider_voices = stmt
            .query_map(params![voice_element_id], |r| {
                Ok(ProviderVoice {
                    provider_id: r.get(0)?,
                    model_id: r.get(1)?,
                    voice_id: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = conn.prepare(
            "SELECT character_element_id FROM character_voices WHERE voice_element_id = ?1",
        )?;
        let character_element_ids = stmt
            .query_map(params![voice_element_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(VoiceCasting {
            voice_element_id: voice_element_id.to_string(),
            provider_voices,
            character_element_ids,
        })
    }

    /// Voice for a screenplay speaker in a project: finds the Character
    /// element by name (ignoring extensions like "(V.O.)"), follows its cast
    /// Voice element, and returns the voice description plus the voice id
    /// cast for `model` (`(provider id, model id)`): the voice picked for
    /// that model, else the one picked for any model of its service.
    /// Unknown speakers get an empty voice.
    pub fn cast_voice_for(
        &self,
        project_id: &str,
        speaker: &str,
        model: Option<(&str, &str)>,
    ) -> Result<CastVoice, CoreError> {
        let name = speaker
            .split('(')
            .next()
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if name.is_empty() {
            return Ok(CastVoice::default());
        }
        let elements = self.list_library_elements(Some(project_id), true, None)?;
        let Some(character) = elements
            .iter()
            .find(|e| e.kind == ElementKind::Character && e.name.trim().to_lowercase() == name)
        else {
            return Ok(CastVoice::default());
        };
        let voice_elem_id: Option<String> = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            conn.query_row(
                "SELECT voice_element_id FROM character_voices WHERE character_element_id = ?1",
                params![character.id],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(voice_elem_id) = voice_elem_id else {
            return Ok(CastVoice::default());
        };
        let voice_elem = elements.iter().find(|e| e.id == voice_elem_id);
        let description = voice_elem
            .map(|v| {
                if v.prompt_notes.trim().is_empty() {
                    v.description.trim().to_string()
                } else {
                    v.prompt_notes.trim().to_string()
                }
            })
            .unwrap_or_default();
        let cast = self.get_voice_casting(&voice_elem_id)?.provider_voices;
        let voice_id = match model {
            Some((provider, model_id)) => {
                let pick = |m: &str| {
                    cast.iter()
                        .find(|pv| pv.provider_id == provider && pv.model_id == m)
                        .map(|pv| pv.voice_id.clone())
                };
                pick(model_id).or_else(|| pick(""))
            }
            None => None,
        };
        Ok(CastVoice {
            description,
            voice_id,
            is_cast: !cast.is_empty(),
        })
    }

    /// Creates a new Global (`project_id: None`) or Project-scoped Library element at `v1 (draft)`.
    pub fn create_library_element(
        &self,
        req: CreateElementRequest,
    ) -> Result<LibraryElement, CoreError> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(CoreError::InvalidInput(
                "element name must not be empty".to_string(),
            ));
        }
        let scope = if req.project_id.is_some() {
            "project"
        } else {
            "global"
        };
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let element_id = {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = next_id(&tx, "elem", now_ms)?;
            let rev_id = next_id(&tx, "erev", now_ms)?;

            tx.execute(
                "INSERT INTO library_elements (
                    id, scope, project_id, kind, name, description, prompt_notes,
                    current_revision, lifecycle, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 'draft', ?8, ?8)",
                params![
                    id,
                    scope,
                    req.project_id,
                    req.kind.as_str(),
                    name,
                    req.description.trim(),
                    req.prompt_notes.trim(),
                    now_str,
                ],
            )?;

            tx.execute(
                "INSERT INTO element_revisions (
                    id, element_id, revision_number, lifecycle, name, description, prompt_notes, created_at_ms
                 ) VALUES (?1, ?2, 1, 'draft', ?3, ?4, ?5, ?6)",
                params![
                    rev_id,
                    id,
                    name,
                    req.description.trim(),
                    req.prompt_notes.trim(),
                    now_str,
                ],
            )?;

            for (idx, asset_id) in req.initial_asset_ids.iter().enumerate() {
                let ea_id = next_id(&tx, "ea", now_ms)?;
                tx.execute(
                    "INSERT INTO element_assets (
                        id, element_id, revision_number, asset_id, angle_label, is_cover, sort_order, created_at_ms
                     ) VALUES (?1, ?2, 1, ?3, 'Primary', ?4, ?5, ?6)",
                    params![
                        ea_id,
                        id,
                        asset_id,
                        i64::from(idx == 0),
                        idx as i64,
                        now_str,
                    ],
                )?;
            }

            tx.commit()?;
            id
        };

        self.get_library_element(&element_id)
    }

    /// Lists Library elements for `"global"` (`project_id = None`), a specific
    /// project (`Some(pid)` — includes Project-owned AND Smart-Linked Global elements!),
    /// or filtered by optional `kind`.
    pub fn list_library_elements(
        &self,
        project_id: Option<&str>,
        include_attachments: bool,
        kind: Option<ElementKind>,
    ) -> Result<Vec<LibraryElement>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut targets: Vec<(String, Option<u32>)> = Vec::new();
        match (project_id, include_attachments) {
            (None, _) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM library_elements
                     WHERE scope = 'global' AND (?1 IS NULL OR kind = ?1)
                     ORDER BY rowid DESC",
                )?;
                let rows = stmt.query_map(params![kind.map(ElementKind::as_str)], |r| {
                    r.get::<_, String>(0)
                })?;
                for r in rows {
                    targets.push((r?, None));
                }
            }
            (Some(pid), false) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM library_elements
                     WHERE project_id = ?1 AND (?2 IS NULL OR kind = ?2)
                     ORDER BY rowid DESC",
                )?;
                let rows = stmt.query_map(params![pid, kind.map(ElementKind::as_str)], |r| {
                    r.get::<_, String>(0)
                })?;
                for r in rows {
                    targets.push((r?, None));
                }
            }
            (Some(pid), true) => {
                let mut stmt = conn.prepare(
                    "SELECT e.id, pa.pinned_revision
                     FROM library_elements e
                     LEFT JOIN project_attachments pa
                       ON pa.project_id = ?1
                      AND pa.target_type = 'element'
                      AND pa.target_id = e.id
                     WHERE (e.project_id = ?1 OR pa.id IS NOT NULL)
                       AND (?2 IS NULL OR e.kind = ?2)
                     ORDER BY e.rowid DESC",
                )?;
                let rows = stmt.query_map(params![pid, kind.map(ElementKind::as_str)], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
                })?;
                for r in rows {
                    let (id, pinned) = r?;
                    targets.push((id, pinned.map(|v| u32::try_from(v.max(1)).unwrap_or(1))));
                }
            }
        }

        let mut elements = Vec::with_capacity(targets.len());
        for (id, pinned_rev) in targets {
            elements.push(load_library_element(&conn, &id, pinned_rev)?);
        }
        Ok(elements)
    }

    /// Fetches a single Library element with its active revision gallery and revision history.
    pub fn get_library_element(&self, element_id: &str) -> Result<LibraryElement, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        load_library_element(&conn, element_id, None)
    }

    /// Fetches a specific immutable revision snapshot of a Library element (e.g. a pinned `v1`).
    pub fn get_library_element_revision(
        &self,
        element_id: &str,
        revision_number: u32,
    ) -> Result<LibraryElement, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        load_library_element(&conn, element_id, Some(revision_number))
    }

    /// Updates a Library element's name, description, or prompt notes.
    ///
    /// **Immutability guarantee:** If the current revision is `Locked`, this
    /// automatically creates a fresh `v(N+1)` `Draft` revision (cloning the
    /// asset gallery forward) so `vN` remains completely untouched for pinned projects.
    pub fn update_library_element(
        &self,
        req: UpdateElementRequest,
    ) -> Result<LibraryElement, CoreError> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(CoreError::InvalidInput(
                "element name must not be empty".to_string(),
            ));
        }
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (cur_rev, lifecycle_str): (i64, String) = tx
                .query_row(
                    "SELECT current_revision, lifecycle FROM library_elements WHERE id = ?1",
                    params![req.element_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("library element {}", req.element_id))
                })?;
            let lifecycle = ElementLifecycle::parse(&lifecycle_str)?;

            if lifecycle == ElementLifecycle::Locked {
                let next_rev = cur_rev + 1;
                fork_revision(
                    &tx,
                    &req.element_id,
                    cur_rev,
                    next_rev,
                    &name,
                    req.description.trim(),
                    req.prompt_notes.trim(),
                    now_ms,
                    &now_str,
                )?;
            } else {
                tx.execute(
                    "UPDATE library_elements
                     SET name = ?2, description = ?3, prompt_notes = ?4, updated_at_ms = ?5
                     WHERE id = ?1",
                    params![
                        req.element_id,
                        name,
                        req.description.trim(),
                        req.prompt_notes.trim(),
                        now_str,
                    ],
                )?;
                tx.execute(
                    "UPDATE element_revisions
                     SET name = ?3, description = ?4, prompt_notes = ?5
                     WHERE element_id = ?1 AND revision_number = ?2",
                    params![
                        req.element_id,
                        cur_rev,
                        name,
                        req.description.trim(),
                        req.prompt_notes.trim(),
                    ],
                )?;
            }
            tx.commit()?;
        }

        self.get_library_element(&req.element_id)
    }

    /// Transitions an element's current revision (`draft -> approved -> locked`).
    /// Also auto-pins any live-tracking project attachments when transitioning to `locked`.
    pub fn set_element_lifecycle(
        &self,
        element_id: &str,
        next_state: ElementLifecycle,
    ) -> Result<LibraryElement, CoreError> {
        let now_str = unix_millis().to_string();
        {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (cur_rev, cur_life_str): (i64, String) = tx
                .query_row(
                    "SELECT current_revision, lifecycle FROM library_elements WHERE id = ?1",
                    params![element_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| CoreError::NotFound(format!("library element {element_id}")))?;
            let cur_life = ElementLifecycle::parse(&cur_life_str)?;

            if cur_life == ElementLifecycle::Locked && next_state != ElementLifecycle::Locked {
                return Err(CoreError::InvalidInput(
                    "locked revisions are immutable; edit the element to start a new draft revision"
                        .to_string(),
                ));
            }

            tx.execute(
                "UPDATE library_elements SET lifecycle = ?2, updated_at_ms = ?3 WHERE id = ?1",
                params![element_id, next_state.as_str(), now_str],
            )?;
            tx.execute(
                "UPDATE element_revisions SET lifecycle = ?3 WHERE element_id = ?1 AND revision_number = ?2",
                params![element_id, cur_rev, next_state.as_str()],
            )?;

            // Auto-pin any project attachments that were tracking drafts when locking.
            if next_state == ElementLifecycle::Locked {
                tx.execute(
                    "UPDATE project_attachments
                     SET pinned_revision = ?2
                     WHERE target_type = 'element' AND target_id = ?1 AND pinned_revision IS NULL",
                    params![element_id, cur_rev],
                )?;
            }

            tx.commit()?;
        }
        self.get_library_element(element_id)
    }

    /// Adds a tagged reference asset (e.g., `Front`, `Profile`, `Wide`) to an
    /// element's active revision (auto-forking `v(N+1)` if the current revision is Locked).
    pub fn add_element_asset(
        &self,
        element_id: &str,
        asset_id: &str,
        angle_label: &str,
        make_cover: bool,
    ) -> Result<LibraryElement, CoreError> {
        let label = if angle_label.trim().is_empty() {
            "Reference".to_string()
        } else {
            angle_label.trim().to_string()
        };
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (cur_rev, lifecycle_str, name, desc, notes): (i64, String, String, String, String) =
                tx.query_row(
                    "SELECT current_revision, lifecycle, name, description, prompt_notes
                     FROM library_elements WHERE id = ?1",
                    params![element_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?
                .ok_or_else(|| CoreError::NotFound(format!("library element {element_id}")))?;

            let target_rev = if ElementLifecycle::parse(&lifecycle_str)? == ElementLifecycle::Locked
            {
                let next_rev = cur_rev + 1;
                fork_revision(
                    &tx, element_id, cur_rev, next_rev, &name, &desc, &notes, now_ms, &now_str,
                )?;
                next_rev
            } else {
                cur_rev
            };

            let existing_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM element_assets WHERE element_id = ?1 AND revision_number = ?2",
                params![element_id, target_rev],
                |r| r.get(0),
            )?;
            let is_cover = make_cover || existing_count == 0;
            if is_cover {
                tx.execute(
                    "UPDATE element_assets SET is_cover = 0 WHERE element_id = ?1 AND revision_number = ?2",
                    params![element_id, target_rev],
                )?;
            }

            let ea_id = next_id(&tx, "ea", now_ms)?;
            tx.execute(
                "INSERT INTO element_assets (
                    id, element_id, revision_number, asset_id, angle_label, is_cover, sort_order, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    ea_id,
                    element_id,
                    target_rev,
                    asset_id,
                    label,
                    i64::from(is_cover),
                    existing_count,
                    now_str,
                ],
            )?;
            tx.execute(
                "UPDATE library_elements SET updated_at_ms = ?2 WHERE id = ?1",
                params![element_id, now_str],
            )?;
            tx.commit()?;
        }

        self.get_library_element(element_id)
    }

    /// Sets the starred cover image for an element's current (unlocked) revision.
    pub fn set_element_cover(
        &self,
        element_id: &str,
        element_asset_id: &str,
    ) -> Result<LibraryElement, CoreError> {
        let now_str = unix_millis().to_string();
        {
            let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (cur_rev, lifecycle_str): (i64, String) = tx
                .query_row(
                    "SELECT current_revision, lifecycle FROM library_elements WHERE id = ?1",
                    params![element_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| CoreError::NotFound(format!("library element {element_id}")))?;
            if ElementLifecycle::parse(&lifecycle_str)? == ElementLifecycle::Locked {
                return Err(CoreError::InvalidInput(
                    "cannot change cover on a locked revision; edit to create a new draft"
                        .to_string(),
                ));
            }
            tx.execute(
                "UPDATE element_assets SET is_cover = 0 WHERE element_id = ?1 AND revision_number = ?2",
                params![element_id, cur_rev],
            )?;
            let updated = tx.execute(
                "UPDATE element_assets SET is_cover = 1
                 WHERE id = ?1 AND element_id = ?2 AND revision_number = ?3",
                params![element_asset_id, element_id, cur_rev],
            )?;
            if updated == 0 {
                return Err(CoreError::NotFound(format!(
                    "element asset {element_asset_id}"
                )));
            }
            tx.execute(
                "UPDATE library_elements SET updated_at_ms = ?2 WHERE id = ?1",
                params![element_id, now_str],
            )?;
            tx.commit()?;
        }
        self.get_library_element(element_id)
    }

    /// Creates a Day-0 Apple Photos-style Collection (Global or Project-scoped).
    pub fn create_collection(
        &self,
        project_id: Option<&str>,
        name: &str,
        description: &str,
    ) -> Result<Collection, CoreError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidInput(
                "collection name must not be empty".to_string(),
            ));
        }
        let scope = if project_id.is_some() {
            "project"
        } else {
            "global"
        };
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let id = {
            let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
            let id = next_id(&conn, "coll", now_ms)?;
            conn.execute(
                "INSERT INTO collections (id, scope, project_id, name, description, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![id, scope, project_id, trimmed, description.trim(), now_str],
            )?;
            id
        };
        self.get_collection(&id)
    }

    /// Lists Collections for Global (`None`) or a specific Project (`Some(pid)`).
    pub fn list_collections(
        &self,
        project_id: Option<&str>,
        include_attachments: bool,
    ) -> Result<Vec<Collection>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut ids = Vec::new();
        match (project_id, include_attachments) {
            (None, _) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM collections WHERE scope = 'global' ORDER BY rowid DESC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                for r in rows {
                    ids.push(r?);
                }
            }
            (Some(pid), false) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM collections WHERE project_id = ?1 ORDER BY rowid DESC",
                )?;
                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                for r in rows {
                    ids.push(r?);
                }
            }
            (Some(pid), true) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM collections
                     WHERE project_id = ?1
                        OR id IN (
                            SELECT target_id FROM project_attachments
                            WHERE project_id = ?1 AND target_type = 'collection'
                        )
                     ORDER BY rowid DESC",
                )?;
                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                for r in rows {
                    ids.push(r?);
                }
            }
        }

        let mut collections = Vec::with_capacity(ids.len());
        for id in ids {
            collections.push(load_collection(&conn, &id)?);
        }
        Ok(collections)
    }

    /// Fetches a single Collection with its resolved items and up to 4 mosaic cover SHAs.
    pub fn get_collection(&self, collection_id: &str) -> Result<Collection, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        load_collection(&conn, collection_id)
    }

    /// Adds a Media Asset or Library Element to a Collection (idempotent, validated).
    pub fn add_collection_item(
        &self,
        collection_id: &str,
        item_type: &str,
        item_id: &str,
    ) -> Result<Collection, CoreError> {
        let item_type = match item_type.trim() {
            "asset" => "asset",
            "element" => "element",
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "invalid collection item type: {other}"
                )));
            }
        };
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_target_exists(&tx, "collection", collection_id)?;
        ensure_target_exists(&tx, item_type, item_id)?;

        let next_order: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM collection_items WHERE collection_id = ?1",
            params![collection_id],
            |r| r.get(0),
        )?;
        let id = next_id(&tx, "citem", now_ms)?;
        tx.execute(
            "INSERT INTO collection_items (id, collection_id, item_type, item_id, sort_order, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(collection_id, item_type, item_id) DO NOTHING",
            params![id, collection_id, item_type, item_id, next_order, now_str],
        )?;
        tx.execute(
            "UPDATE collections SET updated_at_ms = ?2 WHERE id = ?1",
            params![collection_id, now_str],
        )?;
        tx.commit()?;
        load_collection(&conn, collection_id)
    }

    /// Removes an item from a Collection.
    pub fn remove_collection_item(
        &self,
        collection_id: &str,
        item_type: &str,
        item_id: &str,
    ) -> Result<Collection, CoreError> {
        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM collection_items
             WHERE collection_id = ?1 AND item_type = ?2 AND item_id = ?3",
            params![collection_id, item_type, item_id],
        )?;
        tx.execute(
            "UPDATE collections SET updated_at_ms = ?2 WHERE id = ?1",
            params![collection_id, now_str],
        )?;
        tx.commit()?;
        load_collection(&conn, collection_id)
    }

    /// **Smart Link & Auto-Pin:** Attaches a Global asset, element, or collection
    /// to a Project with zero duplication. Locked elements are automatically
    /// pinned to their current immutable revision; Draft elements live-track until locked.
    pub fn attach_to_project(
        &self,
        project_id: &str,
        target_type: &str,
        target_id: &str,
    ) -> Result<ProjectAttachment, CoreError> {
        let target_type = match target_type.trim() {
            "asset" => "asset",
            "element" => "element",
            "collection" => "collection",
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "invalid attachment target type: {other}"
                )));
            }
        };
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_target_exists(&tx, target_type, target_id)?;

        let pinned_revision: Option<i64> = if target_type == "element" {
            let (cur_rev, life): (i64, String) = tx
                .query_row(
                    "SELECT current_revision, lifecycle FROM library_elements WHERE id = ?1",
                    params![target_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| CoreError::NotFound(format!("library element {target_id}")))?;
            if ElementLifecycle::parse(&life)? == ElementLifecycle::Locked {
                Some(cur_rev)
            } else {
                None
            }
        } else {
            None
        };

        let id = next_id(&tx, "att", now_ms)?;
        tx.execute(
            "INSERT INTO project_attachments (id, project_id, target_type, target_id, pinned_revision, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(project_id, target_type, target_id) DO UPDATE SET
                 pinned_revision = COALESCE(project_attachments.pinned_revision, excluded.pinned_revision)",
            params![id, project_id, target_type, target_id, pinned_revision, now_str],
        )?;

        let row: (String, Option<i64>, String) = tx.query_row(
            "SELECT id, pinned_revision, created_at_ms FROM project_attachments
             WHERE project_id = ?1 AND target_type = ?2 AND target_id = ?3",
            params![project_id, target_type, target_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;

        let resolved_pinned = row.1.map(|v| u32::try_from(v.max(1)).unwrap_or(1));
        let (target_name, preview_sha256) =
            resolve_target_preview(&tx, target_type, target_id, resolved_pinned)?;
        let target_kind = if target_type == "element" {
            tx.query_row(
                "SELECT kind FROM library_elements WHERE id = ?1",
                params![target_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        } else {
            None
        };
        tx.commit()?;

        Ok(ProjectAttachment {
            id: row.0,
            project_id: project_id.to_string(),
            target_type: target_type.to_string(),
            target_id: target_id.to_string(),
            pinned_revision: resolved_pinned,
            target_name,
            target_kind,
            preview_sha256,
            created_at_ms: row.2,
        })
    }

    /// Lists all Smart Link attachments for a Project.
    pub fn list_project_attachments(
        &self,
        project_id: &str,
    ) -> Result<Vec<ProjectAttachment>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, target_type, target_id, pinned_revision, created_at_ms
             FROM project_attachments WHERE project_id = ?1 ORDER BY rowid DESC",
        )?;
        let raw: Vec<(String, String, String, Option<i64>, String)> = stmt
            .query_map(params![project_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(raw.len());
        for (id, target_type, target_id, pinned_revision, created_at_ms) in raw {
            let resolved_pinned = pinned_revision.map(|v| u32::try_from(v.max(1)).unwrap_or(1));
            let (target_name, preview_sha256) =
                resolve_target_preview(&conn, &target_type, &target_id, resolved_pinned)?;
            let target_kind = if target_type == "element" {
                conn.query_row(
                    "SELECT kind FROM library_elements WHERE id = ?1",
                    params![target_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            } else {
                None
            };
            out.push(ProjectAttachment {
                id,
                project_id: project_id.to_string(),
                target_type,
                target_id,
                pinned_revision: resolved_pinned,
                target_name,
                target_kind,
                preview_sha256,
                created_at_ms,
            });
        }
        Ok(out)
    }

    /// Detaches a Smart Link from a Project (never deletes the underlying Global asset/element).
    pub fn detach_from_project(
        &self,
        project_id: &str,
        target_type: &str,
        target_id: &str,
    ) -> Result<(), CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        conn.execute(
            "DELETE FROM project_attachments
             WHERE project_id = ?1 AND target_type = ?2 AND target_id = ?3",
            params![project_id, target_type, target_id],
        )?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn fork_revision(
    tx: &rusqlite::Transaction<'_>,
    element_id: &str,
    from_rev: i64,
    next_rev: i64,
    name: &str,
    description: &str,
    prompt_notes: &str,
    now_ms: u128,
    now_str: &str,
) -> Result<(), CoreError> {
    let rev_id = next_id(tx, "erev", now_ms)?;
    tx.execute(
        "INSERT INTO element_revisions (
            id, element_id, revision_number, lifecycle, name, description, prompt_notes, created_at_ms
         ) VALUES (?1, ?2, ?3, 'draft', ?4, ?5, ?6, ?7)",
        params![rev_id, element_id, next_rev, name, description, prompt_notes, now_str],
    )?;

    // Clone previous revision's multi-angle assets forward into v(N+1) so the user refines cleanly.
    let mut stmt = tx.prepare(
        "SELECT asset_id, angle_label, is_cover, sort_order
         FROM element_assets WHERE element_id = ?1 AND revision_number = ?2 ORDER BY sort_order ASC",
    )?;
    let prev_assets: Vec<(String, String, i64, i64)> = stmt
        .query_map(params![element_id, from_rev], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (asset_id, angle_label, is_cover, sort_order) in prev_assets {
        let ea_id = next_id(tx, "ea", now_ms)?;
        tx.execute(
            "INSERT INTO element_assets (
                id, element_id, revision_number, asset_id, angle_label, is_cover, sort_order, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                ea_id,
                element_id,
                next_rev,
                asset_id,
                angle_label,
                is_cover,
                sort_order,
                now_str,
            ],
        )?;
    }

    tx.execute(
        "UPDATE library_elements
         SET current_revision = ?2, lifecycle = 'draft', name = ?3, description = ?4,
             prompt_notes = ?5, updated_at_ms = ?6
         WHERE id = ?1",
        params![
            element_id,
            next_rev,
            name,
            description,
            prompt_notes,
            now_str
        ],
    )?;
    Ok(())
}

struct RawElementRow {
    id: String,
    scope: String,
    project_id: Option<String>,
    kind_str: String,
    name: String,
    description: String,
    prompt_notes: String,
    cur_rev_i64: i64,
    lifecycle_str: String,
    created_at_ms: String,
    updated_at_ms: String,
}

fn load_library_element(
    conn: &Connection,
    element_id: &str,
    specific_revision: Option<u32>,
) -> Result<LibraryElement, CoreError> {
    let RawElementRow {
        id,
        scope,
        project_id,
        kind_str,
        mut name,
        mut description,
        mut prompt_notes,
        cur_rev_i64,
        mut lifecycle_str,
        created_at_ms,
        updated_at_ms,
    } = conn
        .query_row(
            "SELECT id, scope, project_id, kind, name, description, prompt_notes,
                    current_revision, lifecycle, created_at_ms, updated_at_ms
             FROM library_elements WHERE id = ?1",
            params![element_id],
            |r| {
                Ok(RawElementRow {
                    id: r.get(0)?,
                    scope: r.get(1)?,
                    project_id: r.get(2)?,
                    kind_str: r.get(3)?,
                    name: r.get(4)?,
                    description: r.get(5)?,
                    prompt_notes: r.get(6)?,
                    cur_rev_i64: r.get(7)?,
                    lifecycle_str: r.get(8)?,
                    created_at_ms: r.get(9)?,
                    updated_at_ms: r.get(10)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("library element {element_id}")))?;

    let kind = ElementKind::parse(&kind_str)?;
    let target_rev = specific_revision.map_or(cur_rev_i64, i64::from);

    let mut rev_stmt = conn.prepare(
        "SELECT id, element_id, revision_number, lifecycle, name, description, prompt_notes, created_at_ms
         FROM element_revisions WHERE element_id = ?1 ORDER BY revision_number DESC",
    )?;
    let revisions: Vec<ElementRevision> = rev_stmt
        .query_map(params![element_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?
        .map(|row| {
            let (rid, eid, rnum, lstr, rname, rdesc, rnotes, rts) = row?;
            Ok::<_, CoreError>(ElementRevision {
                id: rid,
                element_id: eid,
                revision_number: u32::try_from(rnum.max(1)).unwrap_or(1),
                lifecycle: ElementLifecycle::parse(&lstr)?,
                name: rname,
                description: rdesc,
                prompt_notes: rnotes,
                created_at_ms: rts,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    if let Some(req_rev) = specific_revision {
        let snap = revisions
            .iter()
            .find(|r| r.revision_number == req_rev)
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "revision v{req_rev} of library element {element_id}"
                ))
            })?;
        name = snap.name.clone();
        description = snap.description.clone();
        prompt_notes = snap.prompt_notes.clone();
        lifecycle_str = snap.lifecycle.as_str().to_string();
    }

    let mut asset_stmt = conn.prepare(
        "SELECT ea.id, ea.element_id, ea.revision_number, ea.asset_id, ea.angle_label, ea.is_cover, ea.sort_order,
                m.id, m.project_id, m.blob_sha256, m.thumbnail_sha256, m.kind, m.mime_type,
                m.filename, m.byte_size, m.width, m.height, m.duration_ms, m.source, m.created_at_ms
         FROM element_assets ea
         JOIN media_assets m ON m.id = ea.asset_id
         WHERE ea.element_id = ?1 AND ea.revision_number = ?2
         ORDER BY ea.is_cover DESC, ea.sort_order ASC, ea.rowid ASC",
    )?;

    let assets: Vec<ElementAsset> = asset_stmt
        .query_map(params![element_id, target_rev], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, i64>(14)?,
                r.get::<_, Option<u32>>(15)?,
                r.get::<_, Option<u32>>(16)?,
                r.get::<_, Option<u32>>(17)?,
                r.get::<_, String>(18)?,
                r.get::<_, String>(19)?,
            ))
        })?
        .map(|row| {
            let (
                ea_id,
                ea_eid,
                ea_rev,
                ea_aid,
                angle_label,
                is_cover,
                sort_order,
                mid,
                mpid,
                msha,
                mthumb,
                mkind,
                mmime,
                mfile,
                mbytes,
                mw,
                mh,
                mdur,
                msrc,
                mts,
            ) = row?;
            let asset = MediaAsset {
                id: mid,
                project_id: mpid,
                blob_sha256: msha,
                thumbnail_sha256: mthumb,
                kind: MediaKind::parse(&mkind)?,
                mime_type: mmime,
                filename: mfile,
                byte_size: mbytes.max(0).to_string(),
                width: mw,
                height: mh,
                duration_ms: mdur,
                source: msrc,
                created_at_ms: mts,
            };
            Ok::<_, CoreError>(ElementAsset {
                id: ea_id,
                element_id: ea_eid,
                revision_number: u32::try_from(ea_rev.max(1)).unwrap_or(1),
                asset_id: ea_aid,
                angle_label,
                is_cover: is_cover != 0,
                sort_order: u32::try_from(sort_order.max(0)).unwrap_or(0),
                asset,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let cover_blob_sha256 = assets
        .iter()
        .find(|a| a.is_cover)
        .or_else(|| assets.first())
        .map(|a| {
            a.asset
                .thumbnail_sha256
                .clone()
                .unwrap_or_else(|| a.asset.blob_sha256.clone())
        });

    Ok(LibraryElement {
        id,
        scope,
        project_id,
        kind,
        name,
        description,
        prompt_notes,
        current_revision: u32::try_from(target_rev.max(1)).unwrap_or(1),
        lifecycle: ElementLifecycle::parse(&lifecycle_str)?,
        cover_blob_sha256,
        assets,
        revisions,
        created_at_ms,
        updated_at_ms,
    })
}

fn ensure_target_exists(
    conn: &Connection,
    target_type: &str,
    target_id: &str,
) -> Result<(), CoreError> {
    let sql = match target_type {
        "asset" => "SELECT 1 FROM media_assets WHERE id = ?1",
        "element" => "SELECT 1 FROM library_elements WHERE id = ?1",
        "collection" => "SELECT 1 FROM collections WHERE id = ?1",
        other => {
            return Err(CoreError::InvalidInput(format!(
                "unknown target type: {other}"
            )));
        }
    };
    let exists: Option<i64> = conn
        .query_row(sql, params![target_id], |r| r.get(0))
        .optional()?;
    if exists.is_none() {
        return Err(CoreError::NotFound(format!("{target_type} {target_id}")));
    }
    Ok(())
}

fn load_collection(conn: &Connection, collection_id: &str) -> Result<Collection, CoreError> {
    let (id, scope, project_id, name, description, created_at_ms, updated_at_ms): (
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT id, scope, project_id, name, description, created_at_ms, updated_at_ms
             FROM collections WHERE id = ?1",
            params![collection_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("collection {collection_id}")))?;

    let mut stmt = conn.prepare(
        "SELECT id, item_type, item_id, sort_order
         FROM collection_items WHERE collection_id = ?1 ORDER BY sort_order ASC, rowid ASC",
    )?;
    let raw_items: Vec<(String, String, String, i64)> = stmt
        .query_map(params![collection_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut items = Vec::with_capacity(raw_items.len());
    let mut mosaic_shas = Vec::new();
    for (item_row_id, item_type, item_id, sort_order) in raw_items {
        let (display_name, preview_sha256) =
            resolve_target_preview(conn, &item_type, &item_id, None)?;
        if let Some(ref sha) = preview_sha256
            && mosaic_shas.len() < 4
            && !mosaic_shas.contains(sha)
        {
            mosaic_shas.push(sha.clone());
        }
        items.push(CollectionItem {
            id: item_row_id,
            collection_id: id.clone(),
            item_type,
            item_id,
            sort_order: u32::try_from(sort_order.max(0)).unwrap_or(0),
            display_name,
            preview_sha256,
        });
    }

    let item_count = u32::try_from(items.len()).unwrap_or(u32::MAX);
    Ok(Collection {
        id,
        scope,
        project_id,
        name,
        description,
        item_count,
        mosaic_shas,
        items,
        created_at_ms,
        updated_at_ms,
    })
}

fn resolve_target_preview(
    conn: &Connection,
    target_type: &str,
    target_id: &str,
    pinned_revision: Option<u32>,
) -> Result<(String, Option<String>), CoreError> {
    match target_type {
        "asset" => {
            let found: Option<(String, String, Option<String>)> = conn
                .query_row(
                    "SELECT filename, blob_sha256, thumbnail_sha256 FROM media_assets WHERE id = ?1",
                    params![target_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(match found {
                Some((fname, sha, thumb)) => (fname, Some(thumb.unwrap_or(sha))),
                None => (target_id.to_string(), None),
            })
        }
        "element" => {
            let (name, target_rev): (String, i64) = if let Some(pin) = pinned_revision {
                let snap: Option<String> = conn
                    .query_row(
                        "SELECT name FROM element_revisions WHERE element_id = ?1 AND revision_number = ?2",
                        params![target_id, i64::from(pin)],
                        |r| r.get(0),
                    )
                    .optional()?;
                match snap {
                    Some(n) => (n, i64::from(pin)),
                    None => return Ok((target_id.to_string(), None)),
                }
            } else {
                let found: Option<(String, i64)> = conn
                    .query_row(
                        "SELECT name, current_revision FROM library_elements WHERE id = ?1",
                        params![target_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                match found {
                    Some(pair) => pair,
                    None => return Ok((target_id.to_string(), None)),
                }
            };
            let sha: Option<String> = conn
                .query_row(
                    "SELECT COALESCE(m.thumbnail_sha256, m.blob_sha256)
                     FROM element_assets ea
                     JOIN media_assets m ON m.id = ea.asset_id
                     WHERE ea.element_id = ?1 AND ea.revision_number = ?2
                     ORDER BY ea.is_cover DESC, ea.sort_order ASC LIMIT 1",
                    params![target_id, target_rev],
                    |r| r.get(0),
                )
                .optional()?;
            Ok((name, sha))
        }
        "collection" => {
            let name: Option<String> = conn
                .query_row(
                    "SELECT name FROM collections WHERE id = ?1",
                    params![target_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok((name.unwrap_or_else(|| target_id.to_string()), None))
        }
        _ => Ok((target_id.to_string(), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media;
    use tempfile::TempDir;

    fn make_test_image(store: &StudioStore, color: &str, name: &str) -> MediaAsset {
        let p = store.data_dir().join("staging").join(name);
        media::generate_demo_image(&p, color, 320, 180).expect("demo image");
        let asset = store
            .import_media_file(&p, None, "uploaded", "{}")
            .expect("import");
        let _ = std::fs::remove_file(&p);
        asset
    }

    #[test]
    fn immutable_lock_and_smart_link_auto_pin_preserve_v1_on_v2_edit() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        store.set_demo_providers(true);
        let proj = store.create_project("Frontier Station").expect("project");

        // 1. Day-0 Global media upload (no project needed)
        let front = make_test_image(&store, "#f59e0b", "mara-front.png");
        let profile = make_test_image(&store, "#0ea5e9", "mara-profile.png");

        // 2. Create Global Character with multi-angle gallery
        let mara = store
            .create_library_element(CreateElementRequest {
                project_id: None,
                kind: ElementKind::Character,
                name: "Captain Mara".to_string(),
                description: "Seasoned orbital lighthouse keeper".to_string(),
                prompt_notes: "1970s weathered amber flight jacket".to_string(),
                initial_asset_ids: vec![front.id.clone()],
            })
            .expect("create mara");
        assert_eq!(mara.scope, "global");
        assert_eq!(mara.current_revision, 1);
        assert_eq!(mara.lifecycle, ElementLifecycle::Draft);

        let mara = store
            .add_element_asset(&mara.id, &profile.id, "Profile", false)
            .expect("add profile angle");
        assert_eq!(mara.assets.len(), 2);
        assert!(mara.assets[0].is_cover);

        // 3. Lock v1 -> attach to Project -> auto-pins v1!
        let mara = store
            .set_element_lifecycle(&mara.id, ElementLifecycle::Locked)
            .expect("lock v1");
        assert_eq!(mara.lifecycle, ElementLifecycle::Locked);

        let att = store
            .attach_to_project(&proj.id, "element", &mara.id)
            .expect("smart link attach");
        assert_eq!(att.pinned_revision, Some(1));

        // 4. Editing locked Captain Mara forks v2 (draft) without mutating immutable v1!
        let mara_v2 = store
            .update_library_element(UpdateElementRequest {
                element_id: mara.id.clone(),
                name: "Captain Mara (EVA Suit)".to_string(),
                description: "Equipped for spacewalk".to_string(),
                prompt_notes: "White pressurized EVA helmet".to_string(),
            })
            .expect("edit locked creates v2");
        assert_eq!(mara_v2.current_revision, 2);
        assert_eq!(mara_v2.lifecycle, ElementLifecycle::Draft);
        assert_eq!(mara_v2.assets.len(), 2); // angles cloned forward!
        assert_eq!(mara_v2.revisions.len(), 2);

        // 5. v1 snapshot remains completely intact and Project view returns pinned v1!
        let mara_v1 = store
            .get_library_element_revision(&mara.id, 1)
            .expect("fetch immutable v1");
        assert_eq!(mara_v1.name, "Captain Mara");
        assert_eq!(mara_v1.lifecycle, ElementLifecycle::Locked);
        let atts = store.list_project_attachments(&proj.id).expect("atts");
        assert_eq!(atts[0].pinned_revision, Some(1));
        assert_eq!(atts[0].target_name, "Captain Mara");

        let proj_elems = store
            .list_library_elements(Some(&proj.id), true, None)
            .expect("project elements");
        assert_eq!(proj_elems.len(), 1);
        assert_eq!(proj_elems[0].current_revision, 1);
        assert_eq!(proj_elems[0].lifecycle, ElementLifecycle::Locked);
        assert_eq!(proj_elems[0].name, "Captain Mara");

        assert!(
            store
                .attach_to_project(&proj.id, "asset", "missing-id")
                .is_err()
        );
        assert!(
            store
                .attach_to_project(&proj.id, "collection", "missing-id")
                .is_err()
        );

        // 6. Collection mosaic groups Global asset + element and attaches to Project
        let coll = store
            .create_collection(None, "Bridge References", "Key visuals for Ep 1")
            .expect("create collection");
        let coll = store
            .add_collection_item(&coll.id, "asset", &front.id)
            .expect("add asset");
        let coll = store
            .add_collection_item(&coll.id, "element", &mara.id)
            .expect("add element");
        assert_eq!(coll.item_count, 2);
        assert!(!coll.mosaic_shas.is_empty());

        let coll_att = store
            .attach_to_project(&proj.id, "collection", &coll.id)
            .expect("attach collection");
        assert_eq!(coll_att.target_name, "Bridge References");
    }
}
