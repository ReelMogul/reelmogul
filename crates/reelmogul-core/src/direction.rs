// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Inherited Creative Direction (Project -> Video -> Scene -> Shot), curated
//! visual Style Presets, Project Bible, and pure-function dependency/staleness
//! graph evaluation.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::error::CoreError;
use crate::storage::{StudioStore, next_id, unix_millis};

/// Inheritance hierarchy level for a Creative Direction record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum DirectionScope {
    Project,
    Video,
    Scene,
    Shot,
}

impl DirectionScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Video => "video",
            Self::Scene => "scene",
            Self::Shot => "shot",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" => Ok(Self::Project),
            "video" => Ok(Self::Video),
            "scene" => Ok(Self::Scene),
            "shot" => Ok(Self::Shot),
            other => Err(CoreError::InvalidInput(format!(
                "unknown creative direction scope: {other}"
            ))),
        }
    }
}

/// Curated one-click visual & directorial style preset for non-technical creatives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StylePreset {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub swatch_hex: String,
    pub visual_style: String,
    pub lighting: String,
    pub color_palette: String,
    pub camera_grammar: String,
    pub lens_language: String,
    pub pacing: String,
    pub audio_mood: String,
    pub negative_prompt: String,
}

/// Persisted Creative Direction layer at a specific scope (`project`, `video`, `scene`, or `shot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CreativeDirection {
    pub id: String,
    pub project_id: String,
    pub scope_kind: DirectionScope,
    pub scope_id: String,
    pub preset_id: Option<String>,
    pub visual_style: String,
    pub lighting: String,
    pub color_palette: String,
    pub camera_grammar: String,
    pub lens_language: String,
    pub pacing: String,
    pub audio_mood: String,
    pub negative_prompt: String,
    pub revision: u32,
    pub updated_at_ms: String,
}

/// Request payload to create or update a Creative Direction layer.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct UpsertCreativeDirectionRequest {
    pub project_id: String,
    pub scope_kind: DirectionScope,
    pub scope_id: String,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub visual_style: String,
    #[serde(default)]
    pub lighting: String,
    #[serde(default)]
    pub color_palette: String,
    #[serde(default)]
    pub camera_grammar: String,
    #[serde(default)]
    pub lens_language: String,
    #[serde(default)]
    pub pacing: String,
    #[serde(default)]
    pub audio_mood: String,
    #[serde(default)]
    pub negative_prompt: String,
}

/// Merged effective direction resolved from Project -> Video -> Scene -> Shot,
/// along with a compiled prompt prefix for consistent generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct EffectiveDirection {
    pub visual_style: String,
    pub lighting: String,
    pub color_palette: String,
    pub camera_grammar: String,
    pub lens_language: String,
    pub pacing: String,
    pub audio_mood: String,
    pub negative_prompt: String,
    pub compiled_prompt_prefix: String,
}

/// Persistent narrative Bible for a production universe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProjectBible {
    pub project_id: String,
    pub logline: String,
    pub world_rules: String,
    pub character_relationships: String,
    pub continuity_notes: String,
    pub episode_arc: String,
    pub updated_at_ms: String,
}

/// Request payload to save a Project Bible.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct UpsertProjectBibleRequest {
    pub project_id: String,
    #[serde(default)]
    pub logline: String,
    #[serde(default)]
    pub world_rules: String,
    #[serde(default)]
    pub character_relationships: String,
    #[serde(default)]
    pub continuity_notes: String,
    #[serde(default)]
    pub episode_arc: String,
}

/// Returns the built-in curated gallery of Apple-friendly Style Presets.
pub fn style_presets() -> Vec<StylePreset> {
    vec![
        StylePreset {
            id: "retro-scifi-70s".to_string(),
            name: "1970s Sci-Fi Analog".to_string(),
            tagline: "Tactile switches, warm amber CRT glow, subtle 35mm film grain".to_string(),
            swatch_hex: "#f59e0b".to_string(),
            visual_style: "1970s analog science-fiction cinema, practical miniatures, subtle 35mm film grain".to_string(),
            lighting: "Warm tungsten and amber instrument glow against deep cobalt shadows".to_string(),
            color_palette: "Burnt amber, weathered ivory, deep space indigo, muted brushed steel".to_string(),
            camera_grammar: "Measured slow dolly pushes, symmetrical corridor compositions, locked tripod vistas".to_string(),
            lens_language: "35mm anamorphic prime, gentle halation on highlights, shallow foreground depth".to_string(),
            pacing: "Deliberate, atmospheric tension with lingering reaction beats".to_string(),
            audio_mood: "Warm analog synth drones, distant hull creaks, tactile relay clicks".to_string(),
            negative_prompt: "glossy modern neon CGI, oversaturated digital look, cartoonish proportions".to_string(),
        },
        StylePreset {
            id: "neo-noir-rain".to_string(),
            name: "Neo-Noir Rain".to_string(),
            tagline: "Wet asphalt reflections, sodium streetlights, Venetian shadows".to_string(),
            swatch_hex: "#0ea5e9".to_string(),
            visual_style: "High-contrast neo-noir detective thriller shot on nocturnal 35mm film".to_string(),
            lighting: "Hard side-key streetlights cutting through rain mist, silhouettes and rim light".to_string(),
            color_palette: "Wet slate charcoal, sodium-vapor gold, teal neon reflections".to_string(),
            camera_grammar: "Low-angle tracking shots, over-the-shoulder eavesdropping, dutch tilts on reveals".to_string(),
            lens_language: "50mm vintage spherical prime, wet lens bokeh, rich dark blacks".to_string(),
            pacing: "Brooding, elliptical cuts punctuated by sudden sharp close-ups".to_string(),
            audio_mood: "Steady rainfall on concrete, distant sirens, sparse solo muted trumpet".to_string(),
            negative_prompt: "flat daylight lighting, cheerful pastel colors, plastic skin".to_string(),
        },
        StylePreset {
            id: "golden-hour-indie".to_string(),
            name: "Golden Hour Indie".to_string(),
            tagline: "Naturalistic sunlight, intimate handheld warmth, organic texture".to_string(),
            swatch_hex: "#fb923c".to_string(),
            visual_style: "Intimate A24-inspired naturalistic indie drama with authentic lived-in locations".to_string(),
            lighting: "Low late-afternoon golden sun flaring through window curtains, soft bounce fill".to_string(),
            color_palette: "Honey gold, faded denim blue, warm terracotta, soft sage".to_string(),
            camera_grammar: "Gentle breathing handheld close-ups, candid environmental wides".to_string(),
            lens_language: "40mm vintage Cooke prime, soft creamy bokeh, organic skin tones".to_string(),
            pacing: "Human, unhurried rhythm allowing quiet emotional beats to land".to_string(),
            audio_mood: "Natural room tone, acoustic guitar harmonics, quiet breeze".to_string(),
            negative_prompt: "over-lit studio commercial lighting, sterile CGI surfaces".to_string(),
        },
        StylePreset {
            id: "painterly-anime".to_string(),
            name: "Painterly Anime Feature".to_string(),
            tagline: "Hand-painted gouache skies, crisp linework, luminous atmospheric depth".to_string(),
            swatch_hex: "#8b5cf6".to_string(),
            visual_style: "Theatrical hand-painted Japanese animated feature with rich gouache backgrounds".to_string(),
            lighting: "Luminous sunlit clouds, dappled leaf shadows, crisp backlit character rim light".to_string(),
            color_palette: "Cerulean sky, sakura rose, sunlit emerald, twilight violet".to_string(),
            camera_grammar: "Sweeping crane reveals, expressive eye close-ups, parallax multiplane pans".to_string(),
            lens_language: "Crisp cinematic 2.39:1 animated framing with atmospheric perspective".to_string(),
            pacing: "Lyrical alternation between stillness and kinetic motion bursts".to_string(),
            audio_mood: "Expressive solo piano, swelling chamber strings, crisp environmental foley".to_string(),
            negative_prompt: "3D plastic CGI render, muddy outlines, photographic stock look".to_string(),
        },
        StylePreset {
            id: "prestige-thriller".to_string(),
            name: "Prestige Thriller".to_string(),
            tagline: "Crisp architectural framing, cool slate grading, surgical precision".to_string(),
            swatch_hex: "#10b981".to_string(),
            visual_style: "Modern prestige television thriller with disciplined architectural composition".to_string(),
            lighting: "Controlled overcast daylight and cool practical fluorescents with deep contrast".to_string(),
            color_palette: "Cool slate, muted emerald shadows, crisp white highlights, charcoal".to_string(),
            camera_grammar: "Smooth Steadicam follows, precise locked-off two-shots, slow creeping zooms".to_string(),
            lens_language: "35mm & 85mm cinema primes, razor-sharp focus plane, clean distortion-free verticals".to_string(),
            pacing: "Taut, rhythmic cross-cutting escalating toward clean decisive beats".to_string(),
            audio_mood: "Subtle low pulse percussion, crisp footsteps, minimalist cello tension".to_string(),
            negative_prompt: "shaky amateur video, excessive lens flare, garish saturation".to_string(),
        },
        StylePreset {
            id: "documentary-verite".to_string(),
            name: "Documentary Verite".to_string(),
            tagline: "Raw observational realism, available light, immediate presence".to_string(),
            swatch_hex: "#ec4899".to_string(),
            visual_style: "Observational cinema verite documentary with authentic textures and unscripted energy".to_string(),
            lighting: "100% available natural and practical location lighting".to_string(),
            color_palette: "True-to-life neutral tones with slight filmic contrast".to_string(),
            camera_grammar: "Responsive shoulder-mounted tracking, reactive whip-pans, intimate medium shots".to_string(),
            lens_language: "24-70mm cinema zoom, natural depth of field, honest framing".to_string(),
            pacing: "Energetic, authentic edit rhythm driven by real speech and movement".to_string(),
            audio_mood: "Authentic location ambience, close lavalier dialogue clarity".to_string(),
            negative_prompt: "staged Hollywood glamour lighting, fantasy VFX, artificial perfection".to_string(),
        },
    ]
}

/// Pure-function inheritance merger: folds ordered layers (`Project -> Video -> Scene -> Shot`)
/// so any non-empty lower-scope field overrides higher scopes cleanly.
pub fn resolve_effective_direction(layers: &[CreativeDirection]) -> EffectiveDirection {
    let mut visual_style = String::new();
    let mut lighting = String::new();
    let mut color_palette = String::new();
    let mut camera_grammar = String::new();
    let mut lens_language = String::new();
    let mut pacing = String::new();
    let mut audio_mood = String::new();
    let mut negative_prompt = String::new();

    for layer in layers {
        if !layer.visual_style.trim().is_empty() {
            visual_style = layer.visual_style.trim().to_string();
        }
        if !layer.lighting.trim().is_empty() {
            lighting = layer.lighting.trim().to_string();
        }
        if !layer.color_palette.trim().is_empty() {
            color_palette = layer.color_palette.trim().to_string();
        }
        if !layer.camera_grammar.trim().is_empty() {
            camera_grammar = layer.camera_grammar.trim().to_string();
        }
        if !layer.lens_language.trim().is_empty() {
            lens_language = layer.lens_language.trim().to_string();
        }
        if !layer.pacing.trim().is_empty() {
            pacing = layer.pacing.trim().to_string();
        }
        if !layer.audio_mood.trim().is_empty() {
            audio_mood = layer.audio_mood.trim().to_string();
        }
        if !layer.negative_prompt.trim().is_empty() {
            negative_prompt = layer.negative_prompt.trim().to_string();
        }
    }

    let mut parts = Vec::new();
    if !visual_style.is_empty() {
        parts.push(format!("Style: {visual_style}"));
    }
    if !lighting.is_empty() {
        parts.push(format!("Lighting: {lighting}"));
    }
    if !color_palette.is_empty() {
        parts.push(format!("Palette: {color_palette}"));
    }
    if !camera_grammar.is_empty() {
        parts.push(format!("Camera: {camera_grammar}"));
    }
    if !lens_language.is_empty() {
        parts.push(format!("Lens: {lens_language}"));
    }
    let compiled_prompt_prefix = parts.join(". ");

    EffectiveDirection {
        visual_style,
        lighting,
        color_palette,
        camera_grammar,
        lens_language,
        pacing,
        audio_mood,
        negative_prompt,
        compiled_prompt_prefix,
    }
}

/// Pure-function directed dependency graph helper for computing downstream
/// stale shots, takes, and assemblies whenever an upstream Element, Creative
/// Direction, or Shot changes (so untouched paid work is NEVER re-generated).
pub fn compute_stale_targets(
    edges: &[(String, String)],
    changed_nodes: &[String],
) -> BTreeSet<String> {
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (upstream, downstream) in edges {
        adj.entry(upstream.as_str())
            .or_default()
            .push(downstream.as_str());
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<&str> = changed_nodes.iter().map(String::as_str).collect();
    let mut stale: BTreeSet<String> = BTreeSet::new();

    while let Some(node) = stack.pop() {
        if let Some(children) = adj.get(node) {
            for &child in children {
                if visited.insert(child.to_string()) {
                    stale.insert(child.to_string());
                    stack.push(child);
                }
            }
        }
    }
    stale
}

impl StudioStore {
    /// Creates or updates a Creative Direction layer for `(project_id, scope_kind, scope_id)`.
    pub fn upsert_creative_direction(
        &self,
        req: UpsertCreativeDirectionRequest,
    ) -> Result<CreativeDirection, CoreError> {
        let scope_id = match req.scope_kind {
            DirectionScope::Project => req.project_id.clone(),
            _ => {
                let trimmed = req.scope_id.trim();
                if trimmed.is_empty() {
                    return Err(CoreError::InvalidInput(format!(
                        "scope_id is required for {} creative direction",
                        req.scope_kind.as_str()
                    )));
                }
                trimmed.to_string()
            }
        };
        let now_ms = unix_millis();
        let now_str = now_ms.to_string();

        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = next_id(&tx, "dir", now_ms)?;
        tx.execute(
            "INSERT INTO creative_directions (
                id, project_id, scope_kind, scope_id, preset_id, visual_style, lighting,
                color_palette, camera_grammar, lens_language, pacing, audio_mood,
                negative_prompt, revision, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1, ?14)
             ON CONFLICT(project_id, scope_kind, scope_id) DO UPDATE SET
                preset_id = excluded.preset_id,
                visual_style = excluded.visual_style,
                lighting = excluded.lighting,
                color_palette = excluded.color_palette,
                camera_grammar = excluded.camera_grammar,
                lens_language = excluded.lens_language,
                pacing = excluded.pacing,
                audio_mood = excluded.audio_mood,
                negative_prompt = excluded.negative_prompt,
                revision = creative_directions.revision + 1,
                updated_at_ms = excluded.updated_at_ms",
            params![
                id,
                req.project_id,
                req.scope_kind.as_str(),
                scope_id,
                req.preset_id,
                req.visual_style.trim(),
                req.lighting.trim(),
                req.color_palette.trim(),
                req.camera_grammar.trim(),
                req.lens_language.trim(),
                req.pacing.trim(),
                req.audio_mood.trim(),
                req.negative_prompt.trim(),
                now_str,
            ],
        )?;
        let saved = query_creative_direction(&tx, &req.project_id, req.scope_kind, &scope_id)?
            .ok_or_else(|| CoreError::NotFound("creative direction".to_string()))?;

        // Selective downstream staleness when an existing Creative Direction layer is edited
        // OR when a child-scope override (Video/Scene/Shot) is introduced over existing shots/takes.
        // Every UPDATE strictly scopes by `req.project_id` so cross-project IDs can never be touched.
        if saved.revision > 1 || req.scope_kind != DirectionScope::Project {
            let reason = format!(
                "{} Creative Direction updated (rev {})",
                req.scope_kind.as_str(),
                saved.revision
            );
            match req.scope_kind {
                DirectionScope::Project => {
                    tx.execute(
                        "UPDATE shots SET is_stale = 1, stale_reason = ?2
                         WHERE video_id IN (SELECT id FROM videos WHERE project_id = ?1)",
                        params![req.project_id, reason],
                    )?;
                    tx.execute(
                        "UPDATE takes SET is_stale = 1, stale_reason = ?2
                         WHERE video_id IN (SELECT id FROM videos WHERE project_id = ?1)",
                        params![req.project_id, reason],
                    )?;
                    tx.execute(
                        "UPDATE assemblies SET is_stale = 1, stale_reason = ?2, updated_at_ms = ?3
                         WHERE master_asset_id IS NOT NULL
                           AND video_id IN (SELECT id FROM videos WHERE project_id = ?1)",
                        params![req.project_id, reason, now_str],
                    )?;
                }
                DirectionScope::Video => {
                    let owns_video: bool = tx.query_row(
                        "SELECT COUNT(*) FROM videos WHERE id = ?1 AND project_id = ?2",
                        params![scope_id, req.project_id],
                        |r| r.get::<_, i64>(0),
                    )? > 0;
                    if owns_video {
                        tx.execute(
                            "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE video_id = ?1",
                            params![scope_id, reason],
                        )?;
                        tx.execute(
                            "UPDATE takes SET is_stale = 1, stale_reason = ?2 WHERE video_id = ?1",
                            params![scope_id, reason],
                        )?;
                        crate::takes::mark_video_assembly_stale(&tx, &scope_id, &reason, &now_str)?;
                    }
                }
                DirectionScope::Scene => {
                    if let Some(vid) = tx
                        .query_row(
                            "SELECT sc.video_id FROM scenes sc
                             JOIN videos v ON v.id = sc.video_id
                             WHERE sc.id = ?1 AND v.project_id = ?2",
                            params![scope_id, req.project_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                    {
                        tx.execute(
                            "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE scene_id = ?1",
                            params![scope_id, reason],
                        )?;
                        tx.execute(
                            "UPDATE takes SET is_stale = 1, stale_reason = ?2
                             WHERE shot_id IN (SELECT id FROM shots WHERE scene_id = ?1)",
                            params![scope_id, reason],
                        )?;
                        crate::takes::mark_video_assembly_stale(&tx, &vid, &reason, &now_str)?;
                    }
                }
                DirectionScope::Shot => {
                    if let Some(vid) = tx
                        .query_row(
                            "SELECT sh.video_id FROM shots sh
                             JOIN videos v ON v.id = sh.video_id
                             WHERE sh.id = ?1 AND v.project_id = ?2",
                            params![scope_id, req.project_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                    {
                        tx.execute(
                            "UPDATE shots SET is_stale = 1, stale_reason = ?2 WHERE id = ?1",
                            params![scope_id, reason],
                        )?;
                        crate::takes::mark_shot_downstream_stale(
                            &tx, &scope_id, &vid, &reason, &now_str,
                        )?;
                    }
                }
            }
        }

        tx.commit()?;
        Ok(saved)
    }

    /// Fetches a specific Creative Direction layer if saved.
    pub fn get_creative_direction(
        &self,
        project_id: &str,
        scope_kind: DirectionScope,
        scope_id: &str,
    ) -> Result<Option<CreativeDirection>, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        query_creative_direction(&conn, project_id, scope_kind, scope_id)
    }

    /// Resolves the inherited Effective Direction across Project -> optional Video -> Scene -> Shot
    /// inside a single consistent SQLite lock.
    pub fn get_effective_direction(
        &self,
        project_id: &str,
        video_id: Option<&str>,
        scene_id: Option<&str>,
        shot_id: Option<&str>,
    ) -> Result<EffectiveDirection, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let mut layers = Vec::new();
        if let Some(d) =
            query_creative_direction(&conn, project_id, DirectionScope::Project, project_id)?
        {
            layers.push(d);
        }
        if let Some(vid) = video_id
            && let Some(d) =
                query_creative_direction(&conn, project_id, DirectionScope::Video, vid)?
        {
            layers.push(d);
        }
        if let Some(sid) = scene_id
            && let Some(d) =
                query_creative_direction(&conn, project_id, DirectionScope::Scene, sid)?
        {
            layers.push(d);
        }
        if let Some(shid) = shot_id
            && let Some(d) =
                query_creative_direction(&conn, project_id, DirectionScope::Shot, shid)?
        {
            layers.push(d);
        }
        Ok(resolve_effective_direction(&layers))
    }

    /// Reads the Project Bible, returning an empty template if not yet written.
    pub fn get_project_bible(&self, project_id: &str) -> Result<ProjectBible, CoreError> {
        let conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        query_project_bible(&conn, project_id)
    }

    /// Saves or updates the Project Bible atomically.
    pub fn upsert_project_bible(
        &self,
        req: UpsertProjectBibleRequest,
    ) -> Result<ProjectBible, CoreError> {
        let now_str = unix_millis().to_string();
        let mut conn = self.conn.lock().map_err(|_| CoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO project_bibles (
                project_id, logline, world_rules, character_relationships,
                continuity_notes, episode_arc, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(project_id) DO UPDATE SET
                logline = excluded.logline,
                world_rules = excluded.world_rules,
                character_relationships = excluded.character_relationships,
                continuity_notes = excluded.continuity_notes,
                episode_arc = excluded.episode_arc,
                updated_at_ms = excluded.updated_at_ms",
            params![
                req.project_id,
                req.logline.trim(),
                req.world_rules.trim(),
                req.character_relationships.trim(),
                req.continuity_notes.trim(),
                req.episode_arc.trim(),
                now_str,
            ],
        )?;
        let saved = query_project_bible(&tx, &req.project_id)?;
        tx.commit()?;
        Ok(saved)
    }
}

fn query_creative_direction(
    conn: &Connection,
    project_id: &str,
    scope_kind: DirectionScope,
    scope_id: &str,
) -> Result<Option<CreativeDirection>, CoreError> {
    let row = conn
        .query_row(
            "SELECT id, project_id, scope_kind, scope_id, preset_id, visual_style, lighting,
                    color_palette, camera_grammar, lens_language, pacing, audio_mood,
                    negative_prompt, revision, updated_at_ms
             FROM creative_directions
             WHERE project_id = ?1 AND scope_kind = ?2 AND scope_id = ?3",
            params![project_id, scope_kind.as_str(), scope_id],
            map_direction_row,
        )
        .optional()?;
    match row {
        Some(Ok(dir)) => Ok(Some(dir)),
        Some(Err(err)) => Err(err),
        None => Ok(None),
    }
}

fn query_project_bible(conn: &Connection, project_id: &str) -> Result<ProjectBible, CoreError> {
    let found: Option<ProjectBible> = conn
        .query_row(
            "SELECT project_id, logline, world_rules, character_relationships,
                    continuity_notes, episode_arc, updated_at_ms
             FROM project_bibles WHERE project_id = ?1",
            params![project_id],
            |r| {
                Ok(ProjectBible {
                    project_id: r.get(0)?,
                    logline: r.get(1)?,
                    world_rules: r.get(2)?,
                    character_relationships: r.get(3)?,
                    continuity_notes: r.get(4)?,
                    episode_arc: r.get(5)?,
                    updated_at_ms: r.get(6)?,
                })
            },
        )
        .optional()?;
    Ok(found.unwrap_or_else(|| ProjectBible {
        project_id: project_id.to_string(),
        logline: String::new(),
        world_rules: String::new(),
        character_relationships: String::new(),
        continuity_notes: String::new(),
        episode_arc: String::new(),
        updated_at_ms: String::new(),
    }))
}

fn map_direction_row(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<CreativeDirection, CoreError>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let scope_str: String = r.get(2)?;
    let scope_id: String = r.get(3)?;
    let preset_id: Option<String> = r.get(4)?;
    let visual_style: String = r.get(5)?;
    let lighting: String = r.get(6)?;
    let color_palette: String = r.get(7)?;
    let camera_grammar: String = r.get(8)?;
    let lens_language: String = r.get(9)?;
    let pacing: String = r.get(10)?;
    let audio_mood: String = r.get(11)?;
    let negative_prompt: String = r.get(12)?;
    let revision: i64 = r.get(13)?;
    let updated_at_ms: String = r.get(14)?;

    Ok(
        DirectionScope::parse(&scope_str).map(|scope_kind| CreativeDirection {
            id,
            project_id,
            scope_kind,
            scope_id,
            preset_id,
            visual_style,
            lighting,
            color_palette,
            camera_grammar,
            lens_language,
            pacing,
            audio_mood,
            negative_prompt,
            revision: u32::try_from(revision.max(1)).unwrap_or(1),
            updated_at_ms,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn inherits_creative_direction_across_project_scene_and_shot() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Frontier Station").expect("project");

        let preset = &style_presets()[0];
        let p_dir = store
            .upsert_creative_direction(UpsertCreativeDirectionRequest {
                project_id: proj.id.clone(),
                scope_kind: DirectionScope::Project,
                scope_id: proj.id.clone(),
                preset_id: Some(preset.id.clone()),
                visual_style: preset.visual_style.clone(),
                lighting: preset.lighting.clone(),
                color_palette: preset.color_palette.clone(),
                camera_grammar: preset.camera_grammar.clone(),
                lens_language: preset.lens_language.clone(),
                pacing: preset.pacing.clone(),
                audio_mood: preset.audio_mood.clone(),
                negative_prompt: preset.negative_prompt.clone(),
            })
            .expect("save project direction");
        assert_eq!(p_dir.revision, 1);

        // Scene overrides ONLY lighting; inherits visual_style, palette, lens from Project
        store
            .upsert_creative_direction(UpsertCreativeDirectionRequest {
                project_id: proj.id.clone(),
                scope_kind: DirectionScope::Scene,
                scope_id: "scene-airlock".to_string(),
                preset_id: None,
                visual_style: String::new(),
                lighting: "Flashing red emergency strobe".to_string(),
                color_palette: String::new(),
                camera_grammar: String::new(),
                lens_language: String::new(),
                pacing: String::new(),
                audio_mood: String::new(),
                negative_prompt: String::new(),
            })
            .expect("save scene override");

        let effective = store
            .get_effective_direction(&proj.id, None, Some("scene-airlock"), None)
            .expect("effective");
        assert_eq!(effective.visual_style, preset.visual_style);
        assert_eq!(effective.lighting, "Flashing red emergency strobe");
        assert!(
            effective
                .compiled_prompt_prefix
                .contains("emergency strobe")
        );
        assert!(effective.compiled_prompt_prefix.contains("1970s analog"));
    }

    #[test]
    fn persists_project_bible_and_computes_selective_staleness() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let proj = store.create_project("Noir Rain").expect("project");

        let saved = store
            .upsert_project_bible(UpsertProjectBibleRequest {
                project_id: proj.id.clone(),
                logline: "A retired beacon keeper intercepts a phantom distress call.".to_string(),
                world_rules: "Radio waves lag by 12 seconds across the belt.".to_string(),
                character_relationships: "Mara distrusts Director Vance.".to_string(),
                continuity_notes: "Mara wears a cracked brass compass.".to_string(),
                episode_arc: "Ep 1: Signal -> Ep 2: Dock Breach".to_string(),
            })
            .expect("save bible");
        assert!(saved.world_rules.contains("12 seconds"));

        // Selective dependency graph: editing char:mara flags ONLY shot:1 & assembly:ep1, NOT shot:2
        let edges = vec![
            ("char:mara".to_string(), "shot:1".to_string()),
            ("char:vance".to_string(), "shot:2".to_string()),
            ("shot:1".to_string(), "take:1a".to_string()),
            ("take:1a".to_string(), "assembly:ep1".to_string()),
            ("shot:2".to_string(), "take:2a".to_string()),
        ];
        let stale = compute_stale_targets(&edges, &["char:mara".to_string()]);
        assert!(stale.contains("shot:1"));
        assert!(stale.contains("take:1a"));
        assert!(stale.contains("assembly:ep1"));
        assert!(!stale.contains("shot:2"));
        assert!(!stale.contains("take:2a"));
    }
}
