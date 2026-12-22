// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Reference packs: which reference images a shot sends, in what order, and
//! which of them a model gets when it cannot take them all.
//!
//! A shot links more images than most models accept (a location with two
//! views, three characters with several each). Taking "the first two of each"
//! and cutting the list where it happens to end sends a full-body view for a
//! close-up and drops whoever was linked last, and a character with no
//! reference is the one whose face changes. So both choices are made by what
//! each image is for: [`build_pack`] picks and orders, [`fit_to_slots`] cuts.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::ai::RefRole;
use crate::generation::LabeledRef;

/// What a reference image of a character shows, read from the label it was
/// filed under ("Face, front", "Full body", "Headshot").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ViewRole {
    FaceFront,
    FaceThreeQuarter,
    FaceProfile,
    FullBody,
    /// Anything else: an unlabelled upload, a mood frame.
    Other,
}

impl ViewRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FaceFront => "face_front",
            Self::FaceThreeQuarter => "face_three_quarter",
            Self::FaceProfile => "face_profile",
            Self::FullBody => "full_body",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [
            Self::FaceFront,
            Self::FaceThreeQuarter,
            Self::FaceProfile,
            Self::FullBody,
            Self::Other,
        ]
        .into_iter()
        .find(|v| v.as_str() == raw)
    }

    /// The labels Character Studio files identity views under.
    pub const fn label(self) -> &'static str {
        match self {
            Self::FaceFront => "Face, front",
            Self::FaceThreeQuarter => "Face, three-quarter",
            Self::FaceProfile => "Face, profile",
            Self::FullBody => "Full body",
            Self::Other => "Reference",
        }
    }

    /// Reads a view from a free-text label.
    pub fn of(label: &str) -> Self {
        let l = label.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
        if has(&[
            "full body",
            "full-body",
            "fullbody",
            "full length",
            "head to toe",
        ]) {
            Self::FullBody
        } else if has(&["profile", "side"]) {
            Self::FaceProfile
        } else if has(&["three-quarter", "three quarter", "3/4", "quarter"]) {
            Self::FaceThreeQuarter
        } else if has(&["front", "face", "head", "portrait", "close"]) {
            Self::FaceFront
        } else if has(&["body", "wardrobe", "costume"]) {
            Self::FullBody
        } else {
            Self::Other
        }
    }

    const fn is_face(self) -> bool {
        matches!(
            self,
            Self::FaceFront | Self::FaceThreeQuarter | Self::FaceProfile
        )
    }
}

/// One of an element's reference images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackView {
    pub asset_id: String,
    pub view: ViewRole,
}

/// A Library element a shot links, with its images in filed order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackElement {
    pub name: String,
    pub role: RefRole,
    /// Speaks the shot's line on screen: the face the shot is about.
    pub speaks: bool,
    pub views: Vec<PackView>,
}

/// Whether a framing shows the whole figure, so that build and wardrobe
/// matter more than the detail of a face.
fn is_wide(framing: &str) -> bool {
    let f = framing.to_lowercase();
    ["wide", "establishing", "long", "full", "aerial", "master"]
        .iter()
        .any(|w| f.contains(w))
}

/// A character's views, best first for this framing. A face comes first
/// unless the shot is wide, where the full figure does; then the other of
/// the two; then further angles.
fn ordered_views(views: &[PackView], wide: bool) -> Vec<&PackView> {
    let rank = |v: ViewRole| -> u8 {
        let face = match v {
            ViewRole::FaceFront => 0,
            ViewRole::FaceThreeQuarter => 1,
            ViewRole::FaceProfile => 2,
            ViewRole::Other => 3,
            ViewRole::FullBody => 4,
        };
        if wide && v == ViewRole::FullBody {
            0
        } else if wide {
            face + 1
        } else {
            face
        }
    };
    let mut first: Vec<&PackView> = views.iter().collect();
    first.sort_by_key(|v| rank(v.view));
    let Some(lead) = first.first().copied() else {
        return first;
    };
    // Second: the best view of the other kind (a body for a face, a face
    // for a body), so the pack covers both before repeating either.
    let other = first
        .iter()
        .skip(1)
        .position(|v| v.view.is_face() != lead.view.is_face())
        .map(|i| first.remove(i + 1));
    if let Some(other) = other {
        first.insert(1, other);
    }
    first
}

/// The references a shot sends, most useful first, at most `cap`.
///
/// 1. The face of whoever speaks on screen.
/// 2. One view of every other character, chosen for the framing.
/// 3. One view of everything else the shot links (location, style, props).
/// 4. Second views: characters first, then the rest.
///
/// Characters are always generated from their own filed references, never
/// from another shot's output: copies of copies drift.
pub fn build_pack(framing: &str, elements: &[PackElement], cap: usize) -> Vec<LabeledRef> {
    let wide = is_wide(framing);
    let mut cast: Vec<(&PackElement, Vec<&PackView>)> = Vec::new();
    let mut rest: Vec<(&PackElement, Vec<&PackView>)> = Vec::new();
    for e in elements {
        if e.role == RefRole::Character {
            cast.push((e, ordered_views(&e.views, wide)));
        } else {
            rest.push((e, e.views.iter().collect()));
        }
    }
    // The speaker leads; link order otherwise.
    cast.sort_by_key(|(e, _)| !e.speaks);

    let mut out: Vec<LabeledRef> = Vec::new();
    let mut add = |e: &PackElement, v: &PackView| {
        if out.len() < cap && !out.iter().any(|r| r.asset_id == v.asset_id) {
            out.push(LabeledRef {
                asset_id: v.asset_id.clone(),
                role: e.role,
                label: e.name.clone(),
            });
        }
    };
    for depth in 0.. {
        let mut any = false;
        for (e, views) in cast.iter().chain(rest.iter()) {
            if let Some(v) = views.get(depth) {
                add(e, v);
                any = true;
            }
        }
        if !any {
            break;
        }
    }
    out
}

/// The `slots` references most worth sending, in their original order.
///
/// Kept first: one image of each character. Then one image of everything
/// else the shot links (location, style, props). Then second views, in the
/// order given. A list that already fits is returned unchanged.
pub fn fit_to_slots(refs: &[LabeledRef], slots: usize) -> Vec<LabeledRef> {
    if refs.len() <= slots {
        return refs.to_vec();
    }
    // An element's images share its role and label.
    let mut seen: HashSet<(RefRole, &str)> = HashSet::new();
    let first_view: Vec<bool> = refs
        .iter()
        .map(|r| seen.insert((r.role, r.label.as_str())))
        .collect();
    let rank = |i: usize| match (first_view[i], refs[i].role == RefRole::Character) {
        (true, true) => 0,
        (true, false) => 1,
        (false, _) => 2,
    };
    let mut order: Vec<usize> = (0..refs.len()).collect();
    order.sort_by_key(|&i| (rank(i), i));
    let mut keep: Vec<usize> = order.into_iter().take(slots).collect();
    keep.sort_unstable();
    keep.into_iter().map(|i| refs[i].clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(role: RefRole, label: &str, n: u32) -> LabeledRef {
        LabeledRef {
            asset_id: format!("{label}-{n}"),
            role,
            label: label.into(),
        }
    }

    fn ids(refs: &[LabeledRef]) -> Vec<&str> {
        refs.iter().map(|r| r.asset_id.as_str()).collect()
    }

    /// The case from the review of the first render: location first with two
    /// views, then three characters, into four slots. The third character
    /// used to be dropped while the location kept both views.
    #[test]
    fn every_character_keeps_a_face_before_anything_gets_a_second_view() {
        let refs = [
            r(RefRole::Location, "Harbor office", 1),
            r(RefRole::Location, "Harbor office", 2),
            r(RefRole::Character, "Mara", 1),
            r(RefRole::Character, "Jonas", 1),
            r(RefRole::Character, "Ilya", 1),
        ];
        assert_eq!(
            ids(&fit_to_slots(&refs, 4)),
            ["Harbor office-1", "Mara-1", "Jonas-1", "Ilya-1"]
        );
        // Tighter still: faces outrank the place.
        assert_eq!(
            ids(&fit_to_slots(&refs, 3)),
            ["Mara-1", "Jonas-1", "Ilya-1"]
        );
        // More characters than slots: the first linked are kept.
        assert_eq!(ids(&fit_to_slots(&refs, 2)), ["Mara-1", "Jonas-1"]);
    }

    #[test]
    fn second_views_fill_what_is_left_in_order() {
        let refs = [
            r(RefRole::Character, "Mara", 1),
            r(RefRole::Character, "Mara", 2),
            r(RefRole::Location, "Harbor office", 1),
            r(RefRole::Object, "Tide table", 1),
            r(RefRole::Character, "Jonas", 1),
            r(RefRole::Character, "Jonas", 2),
        ];
        assert_eq!(
            ids(&fit_to_slots(&refs, 5)),
            [
                "Mara-1",
                "Mara-2",
                "Harbor office-1",
                "Tide table-1",
                "Jonas-1"
            ]
        );
    }

    #[test]
    fn views_are_read_from_their_labels() {
        for (label, want) in [
            ("Face, front", ViewRole::FaceFront),
            ("front", ViewRole::FaceFront),
            ("Headshot", ViewRole::FaceFront),
            ("Front Hero", ViewRole::FaceFront),
            ("Face, three-quarter", ViewRole::FaceThreeQuarter),
            ("3/4 left", ViewRole::FaceThreeQuarter),
            ("Face, profile", ViewRole::FaceProfile),
            ("Side", ViewRole::FaceProfile),
            ("Full body", ViewRole::FullBody),
            ("Full body, front", ViewRole::FullBody),
            ("Wardrobe", ViewRole::FullBody),
            ("Reference", ViewRole::Other),
            ("", ViewRole::Other),
        ] {
            assert_eq!(ViewRole::of(label), want, "{label}");
        }
        // The Studio's own labels read back as themselves.
        for v in [
            ViewRole::FaceFront,
            ViewRole::FaceThreeQuarter,
            ViewRole::FaceProfile,
            ViewRole::FullBody,
        ] {
            assert_eq!(ViewRole::of(v.label()), v);
        }
    }

    fn character(name: &str, speaks: bool, views: &[(&str, ViewRole)]) -> PackElement {
        PackElement {
            name: name.into(),
            role: RefRole::Character,
            speaks,
            views: views
                .iter()
                .map(|(id, view)| PackView {
                    asset_id: format!("{name}-{id}"),
                    view: *view,
                })
                .collect(),
        }
    }

    fn office() -> PackElement {
        PackElement {
            name: "Harbor office".into(),
            role: RefRole::Location,
            speaks: false,
            views: vec![
                PackView {
                    asset_id: "office-1".into(),
                    view: ViewRole::Other,
                },
                PackView {
                    asset_id: "office-2".into(),
                    view: ViewRole::Other,
                },
            ],
        }
    }

    /// Filed order puts the full-body sheet first, as an upload often does.
    const SHEET: [(&str, ViewRole); 4] = [
        ("body", ViewRole::FullBody),
        ("profile", ViewRole::FaceProfile),
        ("front", ViewRole::FaceFront),
        ("34", ViewRole::FaceThreeQuarter),
    ];

    #[test]
    fn a_close_up_leads_with_the_speakers_face() {
        let elements = [
            office(),
            character("Mara", false, &SHEET),
            character("Jonas", true, &SHEET),
        ];
        let pack = build_pack("Close-Up", &elements, 8);
        assert_eq!(
            ids(&pack),
            [
                // The speaker's face, then everyone else's, then the place.
                "Jonas-front",
                "Mara-front",
                "office-1",
                // Second views: the figure, having sent the face.
                "Jonas-body",
                "Mara-body",
                "office-2",
                // Then further angles of the faces.
                "Jonas-34",
                "Mara-34",
            ]
        );
        assert!(pack.iter().take(2).all(|r| r.role == RefRole::Character));
        assert_eq!(pack[0].label, "Jonas");
    }

    #[test]
    fn a_wide_shot_leads_with_the_whole_figure() {
        let elements = [office(), character("Mara", false, &SHEET)];
        assert_eq!(
            ids(&build_pack("Wide", &elements, 4)),
            ["Mara-body", "office-1", "Mara-front", "office-2"]
        );
        assert_eq!(
            ids(&build_pack("Establishing Wide", &elements, 2)),
            ["Mara-body", "office-1"]
        );
    }

    #[test]
    fn the_pack_survives_missing_views_and_duplicates() {
        // One unlabelled image each, as the first films had.
        let plain = |name: &str| character(name, false, &[("only", ViewRole::Other)]);
        let elements = [office(), plain("Mara"), plain("Jonas")];
        assert_eq!(
            ids(&build_pack("Medium", &elements, 8)),
            ["Mara-only", "Jonas-only", "office-1", "office-2"]
        );
        // A character with no image contributes nothing and breaks nothing.
        let none = character("Ilya", true, &[]);
        assert_eq!(
            ids(&build_pack("Medium", &[none, plain("Mara")], 8)),
            ["Mara-only"]
        );
        assert!(build_pack("Medium", &[], 8).is_empty());
        // The cut that follows still keeps one face each.
        let pack = build_pack("Close-Up", &elements, 8);
        assert_eq!(ids(&fit_to_slots(&pack, 2)), ["Mara-only", "Jonas-only"]);
    }

    #[test]
    fn a_list_that_fits_is_left_alone() {
        let refs = [
            r(RefRole::Location, "Harbor office", 1),
            r(RefRole::Character, "Mara", 1),
        ];
        assert_eq!(fit_to_slots(&refs, 6), refs.to_vec());
        assert_eq!(fit_to_slots(&refs, 2), refs.to_vec());
        assert!(fit_to_slots(&refs, 0).is_empty());
        assert!(fit_to_slots(&[], 4).is_empty());
    }
}
