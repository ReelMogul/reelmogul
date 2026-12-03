// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Project hierarchy, creative direction, narrative bible, videos, scenes, and shots.

use serde::{Deserialize, Serialize};
use specta::Type;

/// Summary of a persisted ReelMogul project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Project {
    /// Stable project identifier.
    pub id: String,
    /// Human-readable project name.
    pub name: String,
    /// Creation timestamp (Unix milliseconds as string for lossless JS/TS interop).
    pub created_at_ms: String,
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
}
