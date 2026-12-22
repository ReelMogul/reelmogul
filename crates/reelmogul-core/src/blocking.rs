// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Blocking: where everyone stands in a shot and what they look at.
//!
//! A shot's description says what happens. It does not say that MARA sits at
//! the console with the window behind her, that JONAS stands at her right
//! shoulder, or that her eyes are on the screen and his on her. An image
//! model left to decide draws the subject square to the camera, looking into
//! the lens, in front of whatever wall it likes: correct alone, wrong beside
//! the shot before it.
//!
//! Two things carry the geometry. A scene has a set ([`Scene::staging`]):
//! where its fixed things are, once, for every shot drawn in it. A shot has
//! its [`Blocking`]: where the camera stands in that set, each person's
//! place, side of frame and eyeline, and what is in front of and behind them.
//!
//! [`Scene::staging`]: crate::production::Scene::staging

use serde::{Deserialize, Serialize};
use specta::Type;

/// Longest description of a scene's set.
pub const MAX_STAGING_CHARS: usize = 600;
/// Longest free-text part of a shot's blocking (a place, an eyeline, the
/// camera position, the foreground or background).
pub const MAX_BLOCKING_TEXT_CHARS: usize = 200;
/// Most people blocked in one shot.
pub const MAX_BLOCKED_SUBJECTS: usize = 8;

/// The side of the frame a person is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FrameSide {
    Left,
    Center,
    Right,
}

impl FrameSide {
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match raw.as_str() {
            "centre" | "middle" => Some(Self::Center),
            other => Self::ALL.into_iter().find(|s| s.as_str() == other),
        }
    }
}

/// Which way a person's eyes go, as the audience sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Gaze {
    /// Toward the left edge of the frame.
    ScreenLeft,
    /// Toward the right edge of the frame.
    ScreenRight,
    Down,
    Up,
    /// Turned away from the camera, toward the back of the set.
    Away,
    /// Into the lens. Only when the script has them address the audience.
    Camera,
}

impl Gaze {
    pub const ALL: [Self; 6] = [
        Self::ScreenLeft,
        Self::ScreenRight,
        Self::Down,
        Self::Up,
        Self::Away,
        Self::Camera,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ScreenLeft => "screen_left",
            Self::ScreenRight => "screen_right",
            Self::Down => "down",
            Self::Up => "up",
            Self::Away => "away",
            Self::Camera => "camera",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match raw.as_str() {
            "left" => Some(Self::ScreenLeft),
            "right" => Some(Self::ScreenRight),
            "lens" | "into_the_lens" => Some(Self::Camera),
            other => Self::ALL.into_iter().find(|g| g.as_str() == other),
        }
    }

    /// The same look from the other side of the frame: what the person
    /// being looked at does when they look back.
    pub const fn reversed(self) -> Self {
        match self {
            Self::ScreenLeft => Self::ScreenRight,
            Self::ScreenRight => Self::ScreenLeft,
            other => other,
        }
    }
}

/// One person in a shot: where they are and what they look at.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
pub struct BlockedSubject {
    /// The character's name, as the cast list spells it.
    pub name: String,
    /// Where they are in the set and what they are at, on or holding
    /// ("seated at the radar console, pencil in her right hand").
    #[serde(default)]
    pub place: String,
    /// Their side of the frame. `None`: not decided.
    #[serde(default)]
    pub side: Option<FrameSide>,
    /// What their eyes are on: a person by name, or a thing in the set
    /// ("the radar screen in front of her").
    #[serde(default)]
    pub looks_at: String,
    /// Which way that is on screen. `None`: not decided.
    #[serde(default)]
    pub gaze: Option<Gaze>,
}

/// Where the camera and everyone in a shot stand, inside the scene's set.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
pub struct Blocking {
    /// Where the camera stands in the set and what it faces.
    #[serde(default)]
    pub camera: String,
    #[serde(default)]
    pub subjects: Vec<BlockedSubject>,
    /// What is nearest the camera.
    #[serde(default)]
    pub foreground: String,
    /// What is behind the subjects from where the camera stands.
    #[serde(default)]
    pub background: String,
}

/// One line of plain text, cut to `max` characters.
pub fn clean_text(raw: &str, max: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

impl Blocking {
    /// Nothing was decided: the shot is drawn from its description alone.
    pub fn is_empty(&self) -> bool {
        self.camera.is_empty()
            && self.subjects.is_empty()
            && self.foreground.is_empty()
            && self.background.is_empty()
    }

    /// The blocking as it is kept: text on one line and to length, nobody
    /// listed twice or without a name, and no more people than a frame holds.
    pub fn cleaned(&self) -> Self {
        let text = |s: &str| clean_text(s, MAX_BLOCKING_TEXT_CHARS);
        let mut subjects: Vec<BlockedSubject> = Vec::new();
        for s in &self.subjects {
            let name = text(&s.name);
            if name.is_empty()
                || subjects.iter().any(|k| k.name.eq_ignore_ascii_case(&name))
                || subjects.len() == MAX_BLOCKED_SUBJECTS
            {
                continue;
            }
            subjects.push(BlockedSubject {
                name,
                place: text(&s.place),
                side: s.side,
                looks_at: text(&s.looks_at),
                gaze: s.gaze,
            });
        }
        Self {
            camera: text(&self.camera),
            subjects,
            foreground: text(&self.foreground),
            background: text(&self.background),
        }
    }

    /// The person blocked under `name`, if any.
    pub fn subject(&self, name: &str) -> Option<&BlockedSubject> {
        let name = name.trim();
        self.subjects
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// The column value: empty text for no blocking.
    pub fn to_column(&self) -> String {
        if self.is_empty() {
            String::new()
        } else {
            serde_json::to_string(self).unwrap_or_default()
        }
    }

    /// Reads the column back; anything unreadable is no blocking.
    pub fn from_column(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_is_kept_clean_and_round_trips() {
        let raw = Blocking {
            camera: "  across the console,\nfacing the window ".into(),
            subjects: vec![
                BlockedSubject {
                    name: "Mara".into(),
                    place: "seated at the console".into(),
                    side: Some(FrameSide::Left),
                    looks_at: "the radar screen".into(),
                    gaze: Some(Gaze::Down),
                },
                BlockedSubject {
                    name: "MARA".into(),
                    ..BlockedSubject::default()
                },
                BlockedSubject::default(),
            ],
            foreground: String::new(),
            background: "x".repeat(MAX_BLOCKING_TEXT_CHARS + 40),
        };
        let kept = raw.cleaned();
        assert_eq!(kept.camera, "across the console, facing the window");
        assert_eq!(kept.subjects.len(), 1);
        assert_eq!(kept.background.chars().count(), MAX_BLOCKING_TEXT_CHARS);
        assert_eq!(kept.subject("mara").map(|s| s.gaze), Some(Some(Gaze::Down)));
        assert_eq!(Blocking::from_column(&kept.to_column()), kept);

        assert!(Blocking::default().is_empty());
        assert_eq!(Blocking::default().to_column(), "");
        assert_eq!(Blocking::from_column(""), Blocking::default());
        assert_eq!(Blocking::from_column("not json"), Blocking::default());
    }

    #[test]
    fn sides_and_gazes_read_the_words_a_model_uses() {
        assert_eq!(FrameSide::parse("Centre"), Some(FrameSide::Center));
        assert_eq!(FrameSide::parse(" right "), Some(FrameSide::Right));
        assert_eq!(FrameSide::parse("upstage"), None);
        assert_eq!(Gaze::parse("screen-left"), Some(Gaze::ScreenLeft));
        assert_eq!(Gaze::parse("Right"), Some(Gaze::ScreenRight));
        assert_eq!(Gaze::parse("into the lens"), Some(Gaze::Camera));
        assert_eq!(Gaze::parse(""), None);
        assert_eq!(Gaze::ScreenLeft.reversed(), Gaze::ScreenRight);
        assert_eq!(Gaze::Down.reversed(), Gaze::Down);
    }
}
