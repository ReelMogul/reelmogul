// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Verbs: what the studio asks a service to do.
//!
//! A verb is a contract: what goes in, what comes out, and what a model must
//! declare to be asked. Needs (the filmmaker's words) map to tasks, tasks to
//! verbs, verbs to models. A vendor, an aggregator, a local server and
//! ReelMogul Cloud are all the same thing to the studio: something that does
//! some of these verbs. `docs/verbs.md` is this file in prose and
//! `specs/rmverbs.schema.json` is the verbs as documents on the wire. Tests
//! keep all three in step.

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

    /// Every capability, first to last. The match stops compiling when one
    /// is added, so the wire form cannot fall behind unnoticed.
    fn every_capability() -> Vec<Capability> {
        use Capability as C;
        let next = |c: &Capability| match c {
            C::TextWrite => Some(C::TextStructured),
            C::TextStructured => Some(C::VisionImage),
            C::VisionImage => Some(C::VisionVideo),
            C::VisionVideo => Some(C::ImageGenerate),
            C::ImageGenerate => Some(C::ImageReference),
            C::ImageReference => Some(C::VideoText),
            C::VideoText => Some(C::VideoImage),
            C::VideoImage => Some(C::VideoFirstLast),
            C::VideoFirstLast => Some(C::VideoReference),
            C::VideoReference => Some(C::VideoExtend),
            C::VideoExtend => Some(C::VideoNativeAudio),
            C::VideoNativeAudio => Some(C::VideoLipSync),
            C::VideoLipSync => Some(C::Speech),
            C::Speech => Some(C::SpeechMultiSpeaker),
            C::SpeechMultiSpeaker => Some(C::SpeechStyle),
            C::SpeechStyle => Some(C::Music),
            C::Music => Some(C::Sfx),
            C::Sfx => Some(C::Transcribe),
            C::Transcribe => Some(C::TranscribeWordTimes),
            C::TranscribeWordTimes => None,
        };
        std::iter::successors(Some(C::TextWrite), next).collect()
    }

    fn wire_name(capability: Capability) -> String {
        serde_json::to_value(capability)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    }

    /// What a verb's input says in the wire form about the flags a model
    /// must declare: `Verb::requires` as a sentence.
    fn must_declare(verb: Verb) -> String {
        let groups: Vec<String> = verb
            .requires()
            .iter()
            .map(|group| {
                group
                    .iter()
                    .map(|c| format!("`{}`", wire_name(*c)))
                    .collect::<Vec<_>>()
                    .join(" or ")
            })
            .collect();
        if groups.iter().any(String::is_empty) {
            "No capability describes this verb yet, so no model qualifies.".to_string()
        } else {
            format!("A model must declare {}.", groups.join(" and "))
        }
    }

    /// Gathers a schema's prose and every name it defines: properties,
    /// `$defs` entries, and `enum` and `const` values.
    fn prose_and_names(
        node: &serde_json::Value,
        prose: &mut Vec<String>,
        names: &mut std::collections::BTreeSet<String>,
    ) {
        use serde_json::Value;
        match node {
            Value::Object(map) => {
                for (key, value) in map {
                    match (key.as_str(), value) {
                        ("description" | "title", Value::String(text)) => prose.push(text.clone()),
                        ("properties" | "$defs", Value::Object(children)) => {
                            names.extend(children.keys().cloned());
                        }
                        ("enum", Value::Array(values)) => {
                            names
                                .extend(values.iter().filter_map(|v| v.as_str().map(String::from)));
                        }
                        ("const", Value::String(name)) => {
                            names.insert(name.clone());
                        }
                        _ => {}
                    }
                    prose_and_names(value, prose, names);
                }
            }
            Value::Array(values) => {
                for value in values {
                    prose_and_names(value, prose, names);
                }
            }
            _ => {}
        }
    }

    /// `specs/rmverbs.schema.json` is the verbs as documents. It names the
    /// same verbs and capabilities as the code, gives every verb a closed
    /// input and output, and says of each verb what this file says.
    #[test]
    fn the_wire_form_matches_the_code() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../../specs/rmverbs.schema.json"))
                .expect("specs/rmverbs.schema.json is JSON");
        let defs = &schema["$defs"];
        let strings = |node: &serde_json::Value| -> Vec<String> {
            node.as_array()
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };

        // The same verbs, in the same order.
        let verbs: Vec<String> = Verb::ALL.iter().map(|v| v.as_str().to_string()).collect();
        assert_eq!(strings(&defs["verb"]["enum"]), verbs, "$defs/verb");

        // The same capabilities, in the same order.
        let capabilities: Vec<String> = every_capability().into_iter().map(wire_name).collect();
        assert_eq!(
            strings(&defs["capability"]["enum"]),
            capabilities,
            "$defs/capability"
        );

        // The same job states as the studio's own jobs.
        let states = strings(&defs["job_state"]["enum"]);
        let known: std::collections::BTreeSet<&str> = states
            .iter()
            .map(|s| {
                crate::JobStatus::parse(s)
                    .unwrap_or_else(|_| panic!("$defs/job_state: {s} is not a job status"))
                    .as_str()
            })
            .collect();
        assert_eq!((states.len(), known.len()), (5, 5), "$defs/job_state");

        for (i, verb) in Verb::ALL.into_iter().enumerate() {
            let name = verb.as_str();
            for side in ["input", "output"] {
                let def = &defs[format!("{name}_{side}")];
                assert!(def.is_object(), "$defs/{name}_{side} is missing");
                assert_eq!(def["type"], "object", "$defs/{name}_{side}");
                assert_eq!(
                    def["additionalProperties"], false,
                    "$defs/{name}_{side} is not closed"
                );
                // A request's input and a result's output are tied to the verb.
                let rules = match side {
                    "input" => &defs["request"]["allOf"],
                    _ => &defs["output_for_verb"]["allOf"],
                };
                assert_eq!(rules.as_array().map(Vec::len), Some(Verb::ALL.len()));
                assert_eq!(
                    rules[i]["if"]["properties"]["verb"]["const"], name,
                    "{side} rule {i}"
                );
                assert_eq!(
                    rules[i]["then"]["properties"][side]["$ref"],
                    format!("#/$defs/{name}_{side}"),
                    "{side} rule {i}"
                );
            }

            // The input says what a model must declare and how far the
            // studio asks for the verb.
            let said = defs[format!("{name}_input")]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(
                said.contains(&must_declare(verb)),
                "$defs/{name}_input lacks: {}",
                must_declare(verb)
            );
            let planned = said.contains("The studio does not ask for this verb yet.");
            let partial = said.contains("The studio asks for this verb only in part:");
            let expected = match verb.status() {
                VerbStatus::Built => (false, false),
                VerbStatus::Partial => (false, true),
                VerbStatus::Planned => (true, false),
            };
            assert_eq!((planned, partial), expected, "$defs/{name}_input status");
        }

        // Every name the prose puts in backticks is one the schema defines,
        // so a capability or a field cannot be named that does not exist.
        let mut prose = Vec::new();
        let mut names = std::collections::BTreeSet::new();
        prose_and_names(&schema, &mut prose, &mut names);
        assert!(prose.len() > Verb::ALL.len() * 2);
        for text in &prose {
            let parts: Vec<&str> = text.split('`').collect();
            assert!(parts.len() % 2 == 1, "unpaired backtick in: {text}");
            for quoted in parts.iter().skip(1).step_by(2) {
                assert!(
                    names.contains(*quoted),
                    "the wire form names `{quoted}`, which it does not define, in: {text}"
                );
            }
        }
    }
}
