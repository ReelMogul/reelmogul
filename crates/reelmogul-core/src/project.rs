// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Project hierarchy, studio settings, and media asset models.

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::media::MediaKind;

/// Summary of a persisted ReelMogul project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Project {
    /// Stable project identifier.
    pub id: String,
    /// Human-readable project name.
    pub name: String,
    /// Short premise / logline for the production universe.
    pub description: String,
    /// Optional poster/cover media asset ID.
    pub cover_asset_id: Option<String>,
    /// Creation timestamp (Unix milliseconds as string for lossless JS/TS interop).
    pub created_at_ms: String,
}

/// Logical media object referencing an immutable SHA-256 blob in the CAS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MediaAsset {
    /// Stable logical asset identifier.
    pub id: String,
    /// Optional owning project ID (`None` = Global Studio Library).
    pub project_id: Option<String>,
    /// Immutable SHA-256 digest of the original media bytes.
    pub blob_sha256: String,
    /// Optional SHA-256 digest of a generated preview thumbnail (JPEG).
    pub thumbnail_sha256: Option<String>,
    /// High-level media type (`image`, `video`, `audio`).
    pub kind: MediaKind,
    /// MIME type used when serving via the local authenticated media server.
    pub mime_type: String,
    /// Original or display filename.
    pub filename: String,
    /// File size in bytes (string for lossless JS/TS interop on multi-GB media).
    pub byte_size: String,
    /// Pixel width for images/videos.
    pub width: Option<u32>,
    /// Pixel height for images/videos.
    pub height: Option<u32>,
    /// Duration in milliseconds for videos/audio.
    pub duration_ms: Option<u32>,
    /// Provenance origin (`uploaded`, `generated`, `assembled`, `demo`).
    pub source: String,
    /// Creation timestamp (Unix milliseconds as string).
    pub created_at_ms: String,
}

/// User-facing studio preferences persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StudioSettings {
    /// Visual theme (`"dark"` or `"light"`).
    pub theme: String,
    /// Preferred AI workflow mode (`"demo"`, `"gemini"`, `"openai_compat"`, `"none"`).
    pub ai_mode: String,
    /// Whether the user has completed or dismissed the first-run Welcome Sheet.
    pub onboarding_completed: bool,
}

impl Default for StudioSettings {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            ai_mode: "demo".to_string(),
            onboarding_completed: false,
        }
    }
}

/// Health and storage status returned by the studio engine `ping` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PingInfo {
    /// Engine health status string (always `"ok"` when healthy).
    pub status: String,
    /// Crate version string.
    pub version: String,
    /// Resolved storage root directory path.
    pub data_dir: String,
    /// Current number of persisted projects.
    pub project_count: u32,
    /// Current number of persisted media assets across studio & projects.
    pub asset_count: u32,
    /// Authenticated local base URL for streaming CAS media blobs (`{media_base_url}/{sha256}`).
    pub media_base_url: String,
}
