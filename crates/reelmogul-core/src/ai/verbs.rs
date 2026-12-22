// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Verbs: what the studio asks a service to do.
//!
//! A verb is a contract: what goes in, what comes out, and what a model must
//! declare to be asked. Needs (the filmmaker's words) map to tasks, tasks to
//! verbs, verbs to models. A vendor, an aggregator, a local server and
//! ReelMogul Cloud are all the same thing to the studio: something that does
//! some of these verbs. `docs/verbs.md` is this file in prose, and a test
//! keeps the two in step.

use serde::{Deserialize, Serialize};
use specta::Type;

use super::routing::ProductionTask;
use super::spec::{Capability, ModelSpec};

/// One thing the studio asks a service to do.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    /// Text (and pictures) in, prose out: a screenplay, a logline.
    Write,
    /// Text (and pictures) in, JSON to a schema out: a scene plan, a critique.
    Structure,
    /// Something to look at in, one of a few listed answers out, with a
    /// reason: is this the same person? which take is best?
    Decide,
    /// Words in, a picture out.
    Picture,
    /// Pictures and words in, a picture out: the same face in a new frame.
    Repicture,
    /// Words, an opening frame and references in, a moving shot out.
    Shoot,
    /// A shot and a spoken line in, the shot with the lips moving to it out.
    LipSync,
    /// A line and a voice in, the line spoken out.
    Speak,
    /// A scene's lines and their voices in, one recording with each line's
    /// time out.
    Converse,
    /// A description or a sample in, a voice that can be cast out.
    MakeVoice,
    /// Words in, music out.
    Score,
    /// Words (or a shot) in, sound effects out.
    Sound,
    /// Audio in, the words spoken and when out.
    Transcribe,
}

/// How far the studio can ask for a verb today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum VerbStatus {
    /// Asked for by a production task, budgeted and on the ledger.
    Built,
    /// Asked for in part: see the verb's note in `docs/verbs.md`.
    Partial,
    /// Described so services can be compared, but nothing asks for it yet.
    Planned,
}

impl Verb {
    pub const ALL: [Self; 13] = [
        Self::Write,
        Self::Structure,
        Self::Decide,
        Self::Picture,
        Self::Repicture,
        Self::Shoot,
        Self::LipSync,
        Self::Speak,
        Self::Converse,
        Self::MakeVoice,
        Self::Score,
        Self::Sound,
        Self::Transcribe,
    ];

    /// Wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Structure => "structure",
            Self::Decide => "decide",
            Self::Picture => "picture",
            Self::Repicture => "repicture",
            Self::Shoot => "shoot",
            Self::LipSync => "lip_sync",
            Self::Speak => "speak",
            Self::Converse => "converse",
            Self::MakeVoice => "make_voice",
            Self::Score => "score",
            Self::Sound => "sound",
            Self::Transcribe => "transcribe",
        }
    }

    /// What goes in.
    pub const fn takes(self) -> &'static str {
        match self {
            Self::Write | Self::Structure => "text, pictures",
            Self::Decide => "a question, its choices, pictures",
            Self::Picture => "text",
            Self::Repicture => "pictures, text",
            Self::Shoot => "text, an opening frame, reference pictures",
            Self::LipSync => "a shot or a still, a spoken line",
            Self::Speak => "a line, a voice, a delivery",
            Self::Converse => "a scene's lines, a voice for each speaker",
            Self::MakeVoice => "a description or a sample",
            Self::Score => "text",
            Self::Sound => "text",
            Self::Transcribe => "audio",
        }
    }

    /// What comes out.
    pub const fn gives(self) -> &'static str {
        match self {
            Self::Write => "text",
            Self::Structure => "JSON to a schema",
            Self::Decide => "one of the choices, with a reason",
            Self::Picture | Self::Repicture => "a picture",
            Self::Shoot => "a video, with sound if the model makes it",
            Self::LipSync => "a video",
            Self::Speak => "audio",
            Self::Converse => "audio, with each line's time",
            Self::MakeVoice => "a voice",
            Self::Score => "music",
            Self::Sound => "sound effects",
            Self::Transcribe => "text, with each word's time",
        }
    }

    /// What a model must declare to be asked: every group needs one of its
    /// capabilities. A verb no capability describes yet has an empty group,
    /// which nothing satisfies.
    pub const fn requires(self) -> &'static [&'static [Capability]] {
        use Capability as C;
        match self {
            Self::Write => &[&[C::TextWrite]],
            Self::Structure => &[&[C::TextStructured]],
            Self::Decide => &[&[C::VisionImage], &[C::TextStructured]],
            Self::Picture => &[&[C::ImageGenerate]],
            Self::Repicture => &[&[C::ImageReference]],
            Self::Shoot => &[&[C::VideoText, C::VideoImage]],
            Self::LipSync => &[&[C::VideoLipSync]],
            Self::Speak => &[&[C::Speech]],
            Self::Converse => &[&[C::SpeechMultiSpeaker]],
            Self::MakeVoice => &[&[]],
            Self::Score => &[&[C::Music]],
            Self::Sound => &[&[C::Sfx]],
            Self::Transcribe => &[&[C::Transcribe]],
        }
    }

    pub const fn status(self) -> VerbStatus {
        match self {
            // Pictures only: nothing asks it about audio or video yet.
            Self::Decide => VerbStatus::Partial,
            // Models are asked for several speakers at once where they can,
            // but no line times come back.
            Self::Converse => VerbStatus::Partial,
            Self::LipSync | Self::MakeVoice => VerbStatus::Planned,
            _ => VerbStatus::Built,
        }
    }

    /// Whether `model` declares what the verb requires.
    pub fn offered_by(self, model: &ModelSpec) -> bool {
        self.requires()
            .iter()
            .all(|group| group.iter().any(|c| model.has(*c)))
    }

    /// The tasks that ask for this verb.
    pub fn tasks(self) -> Vec<ProductionTask> {
        ProductionTask::ALL
            .into_iter()
            .filter(|t| t.verbs().contains(&self))
            .collect()
    }
}

impl ProductionTask {
    /// The verbs this task can be done with, the one it would rather use
    /// first. A model that qualifies for the task offers at least one.
    pub const fn verbs(self) -> &'static [Verb] {
        match self {
            Self::Screenplay => &[Verb::Write],
            Self::DirectorNotes | Self::Breakdown | Self::ContinuityReview => &[Verb::Structure],
            Self::Decide => &[Verb::Decide],
            Self::DesignReference => &[Verb::Picture],
            Self::StoryboardStill => &[Verb::Repicture, Verb::Picture],
            Self::ShotTake => &[Verb::Shoot],
            Self::Dialogue => &[Verb::Speak, Verb::Converse],
            Self::Score => &[Verb::Score],
            Self::Sound => &[Verb::Sound],
            Self::Transcribe => &[Verb::Transcribe],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{evaluate_fit, full_catalog};

    /// Tasks and verbs are two views of the same requirement: a model the
    /// router would give a task can do one of that task's verbs.
    #[test]
    fn a_model_that_qualifies_for_a_task_offers_one_of_its_verbs() {
        let catalog = full_catalog();
        assert!(!catalog.is_empty());
        for task in ProductionTask::ALL {
            assert!(!task.verbs().is_empty(), "{task:?} asks for no verb");
            for model in &catalog {
                if evaluate_fit(model, task).qualifies {
                    assert!(
                        task.verbs().iter().any(|v| v.offered_by(model)),
                        "{}/{} qualifies for {task:?} but offers none of {:?}",
                        model.provider_id,
                        model.model_id,
                        task.verbs()
                    );
                }
            }
        }
    }

    #[test]
    fn a_built_verb_is_asked_for_and_a_planned_one_is_not() {
        for verb in Verb::ALL {
            match verb.status() {
                VerbStatus::Built => assert!(!verb.tasks().is_empty(), "{verb:?}"),
                VerbStatus::Planned => assert!(verb.tasks().is_empty(), "{verb:?}"),
                VerbStatus::Partial => {}
            }
        }
        // Wire names are unique and round-trip through serde.
        let names: std::collections::BTreeSet<&str> =
            Verb::ALL.iter().map(|v| v.as_str()).collect();
        assert_eq!(names.len(), Verb::ALL.len());
        for verb in Verb::ALL {
            assert_eq!(
                serde_json::to_string(&verb).unwrap(),
                format!("\"{}\"", verb.as_str())
            );
        }
        // Nothing can make a voice yet, whatever it declares.
        assert!(
            full_catalog()
                .iter()
                .all(|m| !Verb::MakeVoice.offered_by(m))
        );
    }

    /// `docs/verbs.md` has a row for every verb, saying what this file says.
    #[test]
    fn the_verbs_doc_matches_the_code() {
        let doc = include_str!("../../../../docs/verbs.md");
        for verb in Verb::ALL {
            let status = match verb.status() {
                VerbStatus::Built => "built",
                VerbStatus::Partial => "partial",
                VerbStatus::Planned => "planned",
            };
            let tasks = verb
                .tasks()
                .iter()
                .map(|t| format!("`{}`", t.as_str()))
                .collect::<Vec<_>>()
                .join(", ");
            let row = format!(
                "| `{}` | {} | {} | {} | {} |",
                verb.as_str(),
                verb.takes(),
                verb.gives(),
                if tasks.is_empty() { "none" } else { &tasks },
                status
            );
            assert!(doc.contains(&row), "docs/verbs.md lacks the row:\n{row}");
        }
    }
}
