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

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::production::mentions_name;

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

// ---------------------------------------------------------------------------
// The line: eyelines that agree from shot to shot
// ---------------------------------------------------------------------------

/// Who stands on which side of whom, as the audience sees it, for each pair
/// of people in a scene. Keys are lower-case names, smaller first; the value
/// is whether the first is on the left of the second.
#[derive(Debug, Default, Clone)]
struct ScreenOrder(HashMap<(String, String), bool>);

impl ScreenOrder {
    fn key(a: &str, b: &str) -> ((String, String), bool) {
        let (a, b) = (a.trim().to_lowercase(), b.trim().to_lowercase());
        if a <= b {
            ((a, b), false)
        } else {
            ((b, a), true)
        }
    }

    /// Whether `a` is on the left of `b`, if that has been settled.
    fn left_of(&self, a: &str, b: &str) -> Option<bool> {
        let (key, swapped) = Self::key(a, b);
        self.0.get(&key).map(|left| *left != swapped)
    }

    fn set(&mut self, a: &str, b: &str, a_is_left: bool) {
        let (key, swapped) = Self::key(a, b);
        self.0.insert(key, a_is_left != swapped);
    }

    /// As [`Self::set`], but an order already there stands.
    fn set_if_new(&mut self, a: &str, b: &str, a_is_left: bool) {
        let (key, swapped) = Self::key(a, b);
        self.0.entry(key).or_insert(a_is_left != swapped);
    }
}

/// The look from someone toward a person on their right or left.
const fn toward(looker_is_left: bool) -> Gaze {
    if looker_is_left {
        Gaze::ScreenRight
    } else {
        Gaze::ScreenLeft
    }
}

/// The cast member `text` names, other than `me`: the first in cast order.
fn cast_named<'a>(text: &str, me: &str, cast: &'a [String]) -> Option<&'a str> {
    cast.iter()
        .map(String::as_str)
        .find(|c| !c.trim().eq_ignore_ascii_case(me.trim()) && mentions_name(text, c))
}

/// Whether the line between two people has a say over this look. A look
/// down at a hand or up at someone standing is the model's to give; a look
/// across the frame, into the lens, or not given at all is the line's.
const fn follows_the_line(gaze: Option<Gaze>) -> bool {
    matches!(
        gaze,
        None | Some(Gaze::ScreenLeft | Gaze::ScreenRight | Gaze::Camera)
    )
}

/// The pairs of people a shot shows on different sides of the frame, and
/// whether the first of each pair is on the left.
fn shared_frames(shot: &Blocking) -> Vec<(String, String, bool)> {
    let rank = |s: FrameSide| match s {
        FrameSide::Left => 0,
        FrameSide::Center => 1,
        FrameSide::Right => 2,
    };
    let mut out = Vec::new();
    for (i, a) in shot.subjects.iter().enumerate() {
        for b in &shot.subjects[i + 1..] {
            if let (Some(sa), Some(sb)) = (a.side, b.side)
                && rank(sa) != rank(sb)
            {
                out.push((a.name.clone(), b.name.clone(), rank(sa) < rank(sb)));
            }
        }
    }
    out
}

/// Makes a scene's eyelines agree from shot to shot (the 180-degree rule).
///
/// `shots` is one scene's blocking in shot order; `cast` is every name a
/// look can be at. When two people share a frame on different sides, that
/// is their order on screen, and a look from one at the other goes that
/// way. In a close-up of one of them the other is off screen on the same
/// side as before, so she still looks right at him and, in his close-up,
/// he looks left at her. A close-up that comes before any shot of both
/// follows the first shot of both; when the scene never shows them
/// together, the first close-up's look decides and the reverse angle
/// answers it.
///
/// Only looks across the frame are touched: a look down at a hand, up at
/// someone standing, or at a thing in the room is left as it was given. A
/// look at a person is never into the lens.
pub fn settle_eyelines(shots: &mut [Blocking], cast: &[String]) {
    // What the scene's shots of two people settle, so a close-up that
    // comes before one can still follow it.
    let mut ahead = ScreenOrder::default();
    for shot in shots.iter() {
        for (a, b, a_is_left) in shared_frames(shot) {
            ahead.set_if_new(&a, &b, a_is_left);
        }
    }
    let mut order = ScreenOrder::default();
    for shot in shots.iter_mut() {
        // The latest shot of both wins: people do cross a room.
        for (a, b, a_is_left) in shared_frames(shot) {
            order.set(&a, &b, a_is_left);
        }
        let on_screen: Vec<String> = shot.subjects.iter().map(|s| s.name.clone()).collect();
        for s in &mut shot.subjects {
            let Some(target) = cast_named(&s.looks_at, &s.name, cast) else {
                continue;
            };
            if !follows_the_line(s.gaze) {
                continue;
            }
            let known = order
                .left_of(&s.name, target)
                .or_else(|| ahead.left_of(&s.name, target));
            if let Some(looker_is_left) = known {
                s.gaze = Some(toward(looker_is_left));
                continue;
            }
            // Nothing says which side the other person is on. In a
            // close-up this look says it, and the reverse angle answers.
            let in_frame = on_screen.iter().any(|n| n.eq_ignore_ascii_case(target));
            let looker_is_left = match (s.gaze, s.side) {
                _ if in_frame => None,
                (Some(Gaze::ScreenRight), _) => Some(true),
                (Some(Gaze::ScreenLeft), _) => Some(false),
                // Looking at someone is not looking at the audience: framed
                // to one side, they look across the frame.
                (Some(Gaze::Camera), Some(FrameSide::Left)) => Some(true),
                (Some(Gaze::Camera), Some(FrameSide::Right)) => Some(false),
                _ => None,
            };
            match looker_is_left {
                Some(left) => {
                    order.set(&s.name, target, left);
                    s.gaze = Some(toward(left));
                }
                // No direction is made up, but the lens is not kept.
                None if s.gaze == Some(Gaze::Camera) => s.gaze = None,
                None => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Prompt wording
// ---------------------------------------------------------------------------

/// Said of every shot with people in it, planned or not. A person drawn
/// with nowhere to look looks at the camera.
pub const EYES_OFF_LENS: &str =
    "Everyone's eyes stay on who they speak to or what they are doing; nobody looks into the lens";

/// [`EYES_OFF_LENS`] for a shot where somebody is meant to.
const OTHERS_EYES_OFF_LENS: &str = "Nobody else looks into the lens";

fn list_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A sentence's worth of text: no full stop of its own to double up when
/// sentences are joined.
fn phrase(raw: &str) -> &str {
    raw.trim().trim_end_matches(['.', ' '])
}

/// "Jonas is standing at her right shoulder, on the right of frame, looking
/// down at the letters on the tide table."
fn subject_sentence(s: &BlockedSubject, on_screen: &[String], cast: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let place = phrase(&s.place);
    parts.push(if place.is_empty() {
        s.name.clone()
    } else {
        format!("{} is {place}", s.name)
    });
    match s.side {
        Some(FrameSide::Left) => parts.push("on the left of frame".into()),
        Some(FrameSide::Right) => parts.push("on the right of frame".into()),
        Some(FrameSide::Center) => parts.push("in the centre of frame".into()),
        None => {}
    }
    let at = phrase(&s.looks_at);
    let target = cast_named(at, &s.name, cast);
    let out_of_frame =
        target.is_some_and(|t| !on_screen.iter().any(|n| n.trim().eq_ignore_ascii_case(t)));
    // "who is out of frame" when the look is at the person, not at their
    // hand or their chair.
    let absent = match target {
        Some(t) if out_of_frame && at.eq_ignore_ascii_case(t.trim()) => ", who is out of frame",
        Some(_) if out_of_frame => ", out of frame",
        _ => "",
    };
    let look = match (s.gaze, at.is_empty()) {
        (Some(Gaze::Camera), _) => "looking straight into the lens".to_string(),
        (None, true) => String::new(),
        (Some(Gaze::ScreenLeft), true) => "looking toward the left of frame".into(),
        (Some(Gaze::ScreenRight), true) => "looking toward the right of frame".into(),
        (Some(Gaze::Down), true) => "looking down".into(),
        (Some(Gaze::Up), true) => "looking up".into(),
        (Some(Gaze::Away), true) => "turned away from the camera".into(),
        (Some(Gaze::Away), false) => format!("turned away from the camera, facing {at}{absent}"),
        (Some(Gaze::Down), false) => format!("looking down at {at}{absent}"),
        (Some(Gaze::Up), false) => format!("looking up at {at}{absent}"),
        (gaze, false) if out_of_frame => match gaze {
            Some(Gaze::ScreenLeft) => format!("looking off screen to the left at {at}{absent}"),
            Some(Gaze::ScreenRight) => format!("looking off screen to the right at {at}{absent}"),
            _ => format!("looking off screen at {at}{absent}"),
        },
        // Someone in the same frame: their sides already say which way.
        (_, false) if target.is_some() => format!("looking at {at}"),
        (Some(Gaze::ScreenLeft), false) => format!("looking toward the left of frame at {at}"),
        (Some(Gaze::ScreenRight), false) => format!("looking toward the right of frame at {at}"),
        (None, false) => format!("eyes on {at}"),
    };
    if !look.is_empty() {
        parts.push(look);
    }
    parts.join(", ")
}

/// What a shot's prompt says about where things are: the camera's place,
/// each person's place and eyeline, what is in front of and behind them,
/// that nobody looks at the audience, and last the scene's set.
///
/// The set comes last and is worded as what the framing shows of it: who
/// is where in the frame is the shot, and the room is what shows around
/// them. With the room first, a close-up was drawn wide enough to fit it.
/// The set is given to every shot of its scene, so when it names someone
/// this shot does not show, the prompt says they are not in it, or they
/// are drawn in where the set puts them.
///
/// `on_screen` is who the shot shows and `cast` everyone a look can be at
/// (someone looked at who is not on screen is out of frame, and the prompt
/// says so, or they are drawn in). Sentences come without a final full
/// stop, to be joined like the rest of the prompt. A shot with no blocking
/// still gets the eyes-off-the-lens sentence when it shows anyone: a person
/// drawn with nowhere to look looks into the lens.
pub fn prompt_sentences(
    staging: &str,
    blocking: &Blocking,
    on_screen: &[String],
    cast: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let camera = phrase(&blocking.camera);
    if !camera.is_empty() {
        out.push(format!("The camera is {camera}"));
    }
    let shown: Vec<&BlockedSubject> = blocking
        .subjects
        .iter()
        .filter(|s| {
            on_screen
                .iter()
                .any(|n| n.trim().eq_ignore_ascii_case(s.name.trim()))
        })
        .collect();
    for s in &shown {
        out.push(subject_sentence(s, on_screen, cast));
    }
    let foreground = phrase(&blocking.foreground);
    if !foreground.is_empty() {
        out.push(format!("In the foreground, {foreground}"));
    }
    let background = phrase(&blocking.background);
    if !background.is_empty() {
        out.push(format!("In the background, {background}"));
    }
    if !on_screen.is_empty() {
        let to_camera = shown
            .iter()
            .filter(|s| s.gaze == Some(Gaze::Camera))
            .count();
        if to_camera == 0 {
            out.push(EYES_OFF_LENS.to_string());
        } else if to_camera < on_screen.len() {
            out.push(OTHERS_EYES_OFF_LENS.to_string());
        }
    }
    let staging = phrase(staging);
    if !staging.is_empty() {
        out.push(format!(
            "The place, as far as this framing shows it: {staging}"
        ));
        // A set is meant to be the place alone, but one written by hand or
        // by a model may say where somebody sits. Whoever it names and this
        // shot does not show must not be drawn in where it puts them.
        let shown_here = |name: &str| {
            on_screen
                .iter()
                .any(|n| n.trim().eq_ignore_ascii_case(name.trim()))
        };
        let names_someone_absent = cast
            .iter()
            .any(|c| mentions_name(staging, c) && !shown_here(c));
        if names_someone_absent {
            let names: Vec<&str> = on_screen.iter().map(String::as_str).collect();
            out.push(match names.as_slice() {
                [] => "Nobody named there is in this shot".to_string(),
                [one] => format!("Of the people named there, only {one} is in this shot"),
                many => format!(
                    "Of the people named there, only {} are in this shot",
                    list_names(many)
                ),
            });
        }
    }
    out
}

/// Who `speaker` is talking to in a shot: the cast member their eyes are on.
pub fn spoken_to<'a>(blocking: &Blocking, speaker: &str, cast: &'a [String]) -> Option<&'a str> {
    let s = blocking.subject(speaker)?;
    cast_named(&s.looks_at, &s.name, cast)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    fn person(
        name: &str,
        side: Option<FrameSide>,
        looks_at: &str,
        gaze: Option<Gaze>,
    ) -> BlockedSubject {
        BlockedSubject {
            name: name.into(),
            place: String::new(),
            side,
            looks_at: looks_at.into(),
            gaze,
        }
    }

    fn shot(subjects: Vec<BlockedSubject>) -> Blocking {
        Blocking {
            subjects,
            ..Blocking::default()
        }
    }

    fn gaze_of(b: &Blocking, name: &str) -> Option<Gaze> {
        b.subject(name).expect("subject").gaze
    }

    /// Shot and reverse shot: whatever the model said, two people who look
    /// at each other look opposite ways, and keep to it for the scene.
    #[test]
    fn a_shot_of_both_sets_the_line_and_the_close_ups_keep_it() {
        use FrameSide::{Left, Right};
        use Gaze::{Camera, Down, ScreenLeft, ScreenRight};
        let cast = names(&["Mara", "Jonas"]);
        let mut scene = vec![
            // A close-up before the shot of both: the model has her look
            // the wrong way. The two-shot that follows decides.
            shot(vec![person("Mara", None, "Jonas", Some(ScreenLeft))]),
            // Both: she is on the left. Her look at him was given wrong;
            // his, down at her hand, is not the line's business.
            shot(vec![
                person("Mara", Some(Left), "Jonas", Some(ScreenLeft)),
                person(
                    "Jonas",
                    Some(Right),
                    "Mara's hand on the pencil",
                    Some(Down),
                ),
            ]),
            // His close-up, given the same way as hers: it must answer.
            shot(vec![person(
                "Jonas",
                Some(Right),
                "MARA",
                Some(ScreenRight),
            )]),
            // Hers, given into the lens: a look at a person never is.
            shot(vec![person("Mara", Some(Left), "Jonas", Some(Camera))]),
            // A look at a thing is left alone, whichever way it goes.
            shot(vec![person(
                "Mara",
                Some(Left),
                "the radar screen",
                Some(ScreenLeft),
            )]),
            // A look with no direction given gets one from the line.
            shot(vec![person("Jonas", None, "Mara", None)]),
        ];
        settle_eyelines(&mut scene, &cast);
        assert_eq!(gaze_of(&scene[0], "Mara"), Some(ScreenRight));
        assert_eq!(gaze_of(&scene[1], "Mara"), Some(ScreenRight));
        assert_eq!(gaze_of(&scene[1], "Jonas"), Some(Down));
        assert_eq!(gaze_of(&scene[2], "Jonas"), Some(ScreenLeft));
        assert_eq!(gaze_of(&scene[3], "Mara"), Some(ScreenRight));
        assert_eq!(gaze_of(&scene[4], "Mara"), Some(ScreenLeft));
        assert_eq!(gaze_of(&scene[5], "Jonas"), Some(ScreenLeft));
    }

    #[test]
    fn with_no_shot_of_both_the_first_close_up_sets_the_line() {
        use Gaze::{Camera, ScreenLeft, ScreenRight};
        let cast = names(&["Mara", "Jonas"]);
        let mut scene = vec![
            shot(vec![person("Jonas", None, "Mara", Some(ScreenLeft))]),
            shot(vec![person("Mara", None, "Jonas", Some(ScreenLeft))]),
            shot(vec![person("Jonas", None, "Mara", Some(Camera))]),
        ];
        settle_eyelines(&mut scene, &cast);
        assert_eq!(gaze_of(&scene[0], "Jonas"), Some(ScreenLeft));
        assert_eq!(gaze_of(&scene[1], "Mara"), Some(ScreenRight));
        assert_eq!(gaze_of(&scene[2], "Jonas"), Some(ScreenLeft));

        // People cross a room: a later shot of both, the other way round,
        // is the line from then on.
        let mut scene = vec![
            shot(vec![
                person("Mara", Some(FrameSide::Left), "Jonas", None),
                person("Jonas", Some(FrameSide::Right), "Mara", None),
            ]),
            shot(vec![person("Mara", None, "Jonas", None)]),
            shot(vec![
                person("Mara", Some(FrameSide::Right), "Jonas", None),
                person("Jonas", Some(FrameSide::Left), "Mara", None),
            ]),
            shot(vec![person("Mara", None, "Jonas", None)]),
        ];
        settle_eyelines(&mut scene, &cast);
        assert_eq!(gaze_of(&scene[0], "Mara"), Some(ScreenRight));
        assert_eq!(gaze_of(&scene[0], "Jonas"), Some(ScreenLeft));
        assert_eq!(gaze_of(&scene[1], "Mara"), Some(ScreenRight));
        assert_eq!(gaze_of(&scene[2], "Mara"), Some(ScreenLeft));
        assert_eq!(gaze_of(&scene[3], "Mara"), Some(ScreenLeft));
    }

    /// With nothing to go on, no direction is made up; but a look at a
    /// person is still not a look at the audience.
    #[test]
    fn a_look_nothing_settles_is_left_undirected_never_into_the_lens() {
        let cast = names(&["Mara", "Jonas"]);
        let mut scene = vec![
            shot(vec![person("Mara", None, "Jonas", None)]),
            shot(vec![person("Mara", None, "Jonas", Some(Gaze::Camera))]),
            // To the audience, with nobody named: the script's to say.
            shot(vec![person("Mara", None, "", Some(Gaze::Camera))]),
        ];
        settle_eyelines(&mut scene, &cast);
        assert_eq!(gaze_of(&scene[0], "Mara"), None);
        assert_eq!(gaze_of(&scene[1], "Mara"), None);
        assert_eq!(gaze_of(&scene[2], "Mara"), Some(Gaze::Camera));

        // Framed on one side, she looks across the frame.
        let mut scene = vec![shot(vec![person(
            "Mara",
            Some(FrameSide::Left),
            "Jonas",
            Some(Gaze::Camera),
        )])];
        settle_eyelines(&mut scene, &cast);
        assert_eq!(gaze_of(&scene[0], "Mara"), Some(Gaze::ScreenRight));
    }

    #[test]
    fn a_blocked_shot_is_put_into_words_a_camera_can_follow() {
        let cast = names(&["Mara", "Jonas"]);
        let two = Blocking {
            camera: "low over the console, facing both of them.".into(),
            subjects: vec![
                BlockedSubject {
                    name: "Mara".into(),
                    place: "seated at the console".into(),
                    side: Some(FrameSide::Left),
                    looks_at: "Jonas".into(),
                    gaze: Some(Gaze::ScreenRight),
                },
                BlockedSubject {
                    name: "Jonas".into(),
                    place: "standing at her right shoulder".into(),
                    side: Some(FrameSide::Right),
                    looks_at: "the letters on the tide table".into(),
                    gaze: Some(Gaze::Down),
                },
            ],
            foreground: "the tide table".into(),
            background: "the door".into(),
        };
        assert_eq!(
            prompt_sentences("The console is under the window.", &two, &cast, &cast),
            [
                "The camera is low over the console, facing both of them",
                "Mara is seated at the console, on the left of frame, looking at Jonas",
                "Jonas is standing at her right shoulder, on the right of frame, looking down at \
                 the letters on the tide table",
                "In the foreground, the tide table",
                "In the background, the door",
                EYES_OFF_LENS,
                // The place comes last: who is where in the frame is the
                // shot; the room is what shows around them.
                "The place, as far as this framing shows it: The console is under the window",
            ]
        );

        // Her close-up: he is out of frame, and the words say which side.
        let single = Blocking {
            subjects: vec![two.subjects[0].clone()],
            ..Blocking::default()
        };
        assert_eq!(
            prompt_sentences("", &single, &names(&["Mara"]), &cast),
            [
                "Mara is seated at the console, on the left of frame, looking off screen to the \
                 right at Jonas, who is out of frame",
                EYES_OFF_LENS,
            ]
        );
        // Someone blocked but no longer in the shot is not written in.
        assert_eq!(
            prompt_sentences("", &single, &names(&["Jonas"]), &cast),
            [EYES_OFF_LENS]
        );
    }

    /// Live stills 2026-12-22: the set said where MARA sits, and a shot of
    /// the window with nobody in it drew a woman at the console, with no
    /// reference for her and somebody else's hair.
    #[test]
    fn a_set_that_names_someone_absent_says_they_are_not_in_the_shot() {
        let cast = names(&["Mara", "Jonas"]);
        let set = "The console is under the window. Mara sits at it.";
        let place = "The place, as far as this framing shows it: The console is under the window. Mara \
             sits at it";
        assert_eq!(
            prompt_sentences(set, &Blocking::default(), &[], &cast),
            [place, "Nobody named there is in this shot"]
        );
        assert_eq!(
            prompt_sentences(set, &Blocking::default(), &names(&["Jonas"]), &cast),
            [
                EYES_OFF_LENS,
                place,
                "Of the people named there, only Jonas is in this shot"
            ]
        );
        // Everyone the set names is in the shot: nothing to rule out.
        assert_eq!(
            prompt_sentences(set, &Blocking::default(), &names(&["Mara"]), &cast),
            [EYES_OFF_LENS, place]
        );
    }

    #[test]
    fn the_lens_is_kept_for_whoever_the_script_gives_it_to() {
        let cast = names(&["Mara", "Jonas"]);
        // Nothing planned: people still have somewhere to look.
        assert_eq!(
            prompt_sentences("", &Blocking::default(), &names(&["Mara"]), &cast),
            [EYES_OFF_LENS]
        );
        // Nobody on screen: nobody to tell.
        assert!(prompt_sentences("", &Blocking::default(), &[], &cast).is_empty());
        assert!(EYES_OFF_LENS.contains("into the lens"));

        let aside = Blocking {
            subjects: vec![
                person("Mara", None, "", Some(Gaze::Camera)),
                person("Jonas", None, "the door", Some(Gaze::Away)),
                person("Ilse", None, "the floor", None),
            ],
            ..Blocking::default()
        };
        assert_eq!(
            prompt_sentences("", &aside, &names(&["Mara", "Jonas", "Ilse"]), &cast),
            [
                "Mara, looking straight into the lens",
                "Jonas, turned away from the camera, facing the door",
                "Ilse, eyes on the floor",
                "Nobody else looks into the lens",
            ]
        );
        assert_eq!(
            prompt_sentences(
                "",
                &shot(vec![aside.subjects[0].clone()]),
                &names(&["Mara"]),
                &cast
            ),
            ["Mara, looking straight into the lens"]
        );

        assert_eq!(spoken_to(&aside, "MARA", &cast), None);
        let line = shot(vec![person(
            "Jonas",
            None,
            "Mara's face",
            Some(Gaze::ScreenLeft),
        )]);
        assert_eq!(spoken_to(&line, "jonas", &cast), Some("Mara"));
        assert_eq!(spoken_to(&line, "Mara", &cast), None);
    }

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
