// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Reference packs: which of a shot's reference images a model gets when it
//! cannot take them all.
//!
//! A shot links more images than most models accept (a location with two
//! views, three characters with two each). Cutting the list where it happens
//! to end drops whoever was linked last, and a character with no reference
//! is the one whose face changes. So the cut is by what each image is for.

use std::collections::HashSet;

use crate::ai::RefRole;
use crate::generation::LabeledRef;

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
