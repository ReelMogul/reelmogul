// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Provisional casting: so that a film can be shot the moment its script is
//! broken down, the studio gives every character in it who lacks one a face
//! and a voice of their own.
//!
//! A character with no face is drawn afresh in every shot, and characters
//! with no cast voice all speak in the speech service's default. Both are
//! what makes a film fall apart when its shots are cut together, and both
//! happen exactly when nobody has got round to casting yet.
//!
//! [`StudioStore::auto_cast`] works through the characters a project's shots
//! use: a brief drafted from the script, one headshot cast as the face, a
//! voice no other character has, and a full-length view. Whatever it picks is
//! marked [`CastState::Provisional`]: good enough to shoot with, waiting for
//! the filmmaker to look. It never touches a face or voice already chosen.
//!
//! It never spends without being told it may. [`StudioStore::auto_cast_plan`]
//! says what a pass would do and about what it would cost; the filmmaker is
//! shown that and says yes, and the pass is given the amount they said yes
//! to. A pass given less than its plan's estimate does nothing. Where every
//! service it would use is free there is nothing to ask.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

use crate::ai::ProductionTask;
use crate::casting::{
    CandidateState, CastMember, CastState, CharacterTraits, VoiceChoice, VoicePick,
};
use crate::error::CoreError;
use crate::generation::{JobExtras, JobStatus, Modality, SubmitJobRequest};
use crate::refpack::ViewRole;
use crate::secrets::SecretStore;
use crate::storage::StudioStore;

/// Script text sent with a brief request.
const MAX_SCRIPT_CHARS: usize = 24_000;

const BRIEF_SYSTEM: &str = "You are a casting director writing the brief for each role in a \
film. For every character listed, describe them as a camera and a microphone would find them. \
Use what the script and notes say. Where they are silent, choose specifics that fit the story, \
and keep the characters easy to tell apart from one another (age, build, hair, the colour of \
what they wear). Each field is a short phrase, not a sentence. These are invented people: never \
name or describe a real person. Answer with JSON only, matching the schema.";

const VOICE_SYSTEM: &str = "You are casting the voice of a film character from a list of \
voices a speech service offers. Choose the one that best fits how the brief says the character \
sounds, their age and how they present. Answer with JSON only, matching the schema.";

/// How far an auto-cast may go. The default approves no spending.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoCastOptions {
    /// What the filmmaker said yes to, after seeing the plan's estimate.
    /// The pass does nothing when its plan is estimated above this, and
    /// stops starting paid work once this much has been spent. Zero is
    /// enough only where every service it would use is free.
    pub approved_cents: u32,
    /// Whether a single job above the confirmation threshold may run.
    pub confirm_paid: bool,
    /// Cast even when the only image service is the offline demo, whose
    /// pictures are placeholders. Off unless the filmmaker asked: a colour
    /// card is not a face worth casting on their behalf.
    pub allow_placeholder: bool,
}

/// What an auto-cast did, by character name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AutoCastResult {
    /// Given a brief drafted from the script.
    pub briefs: Vec<String>,
    /// Given a face.
    pub faces: Vec<String>,
    /// Given a voice.
    pub voices: Vec<String>,
    /// Given a full-length view.
    pub views: Vec<String>,
    pub cents: u32,
    /// What was left undone, and why.
    pub notes: Vec<String>,
}

/// What an auto-cast would do and about what it would cost, worked out
/// before any of it is done, so the filmmaker can be asked first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AutoCastPlan {
    /// Who would be given something, by name. Empty when there is nothing
    /// to do.
    pub characters: Vec<String>,
    /// How many would be given a brief drafted from the script.
    pub briefs: u32,
    /// How many would be given a face.
    pub faces: u32,
    /// How many would be given a voice.
    pub voices: u32,
    /// How many would be given a full-length view.
    pub views: u32,
    /// About what all of it would cost. Zero when every service it would
    /// use is free.
    pub estimated_cents: u32,
}

impl AutoCastResult {
    pub fn did_nothing(&self) -> bool {
        self.briefs.is_empty()
            && self.faces.is_empty()
            && self.voices.is_empty()
            && self.views.is_empty()
    }
}

fn brief_schema(names: &[String]) -> Value {
    let phrase = |what: &str| json!({"type": "string", "description": what});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["characters"],
        "properties": {
            "characters": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "age", "presents_as", "build", "face", "hair",
                                 "wardrobe", "manner", "voice"],
                    "properties": {
                        "name": {"type": "string", "enum": names},
                        "age": phrase("apparent age, e.g. early 40s"),
                        "presents_as": phrase("e.g. woman, man, boy of ten"),
                        "build": phrase("height and frame"),
                        "face": phrase("shape, skin, eyes, anything that marks it"),
                        "hair": phrase("colour, length, style; facial hair"),
                        "wardrobe": phrase("what they wear in this story"),
                        "manner": phrase("how they carry themselves"),
                        "voice": phrase("how they sound: pitch, texture, pace")
                    }
                }
            }
        }
    })
}

/// Reads drafted briefs, tolerating prose around the JSON. Names outside
/// `names` are dropped; each is returned as `names` spells it.
pub fn parse_briefs(raw: &str, names: &[String]) -> Vec<(String, CharacterTraits)> {
    let parsed = raw
        .find('{')
        .zip(raw.rfind('}'))
        .and_then(|(a, b)| raw.get(a..=b))
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let Some(list) = parsed
        .as_ref()
        .and_then(|v| v.get("characters"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out: Vec<(String, CharacterTraits)> = Vec::new();
    for item in list {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .and_then(|n| names.iter().find(|k| k.eq_ignore_ascii_case(n.trim())))
        else {
            continue;
        };
        if out.iter().any(|(n, _)| n == name) {
            continue;
        }
        let field = |k: &str| {
            item.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let traits = CharacterTraits {
            age: field("age"),
            presents_as: field("presents_as"),
            build: field("build"),
            face: field("face"),
            hair: field("hair"),
            wardrobe: field("wardrobe"),
            manner: field("manner"),
            voice: field("voice"),
        }
        .clamped();
        if !traits.is_empty() {
            out.push((name.clone(), traits));
        }
    }
    out
}

/// Whether a description reads as a woman's (`Some(true)`), a man's
/// (`Some(false)`), or does not say.
fn reads_as_woman(text: &str) -> Option<bool> {
    let t = text.to_lowercase();
    let has = |words: &[&str]| {
        t.split(|c: char| !c.is_alphanumeric())
            .any(|w| words.contains(&w))
    };
    if has(&["woman", "female", "girl", "she", "her", "feminine"]) {
        Some(true)
    } else if has(&["man", "male", "boy", "he", "his", "masculine"]) {
        Some(false)
    } else {
        None
    }
}

/// The voice to fall back on when nobody can listen: the first free voice
/// that presents as the character does, else the first free voice.
pub fn voice_by_description<'a>(
    traits: &CharacterTraits,
    free: &'a [VoiceChoice],
) -> Option<&'a VoiceChoice> {
    let want = reads_as_woman(&traits.presents_as).or_else(|| reads_as_woman(&traits.voice));
    want.and_then(|w| {
        free.iter()
            .find(|v| reads_as_woman(&format!("{} {}", v.label, v.description)) == Some(w))
    })
    .or_else(|| free.first())
}

/// The voices the studio casts from: those of the model dialogue is routed
/// to, so lines stay on the model the filmmaker chose, else those of the
/// first model that lists any (`choices` has the studio's default first).
pub fn voices_to_cast_from(
    choices: &[VoiceChoice],
    routed: Option<(&str, &str)>,
) -> Vec<VoiceChoice> {
    let on = |provider: &str, model: &str| -> Vec<VoiceChoice> {
        choices
            .iter()
            .filter(|c| c.provider_id == provider && c.model_id == model)
            .cloned()
            .collect()
    };
    let routed = routed.map(|(p, m)| on(p, m)).unwrap_or_default();
    match (routed.is_empty(), choices.first()) {
        (false, _) => routed,
        (true, Some(best)) => on(&best.provider_id, &best.model_id),
        (true, None) => Vec::new(),
    }
}

impl StudioStore {
    /// Drafts briefs for characters from the project's scripts and Bible.
    /// Nothing is saved. Returns each character's element id with its
    /// traits, and what the call cost. The offline demo drafts nothing.
    pub async fn draft_briefs(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        element_ids: &[String],
        confirm_paid: bool,
    ) -> Result<(Vec<(String, CharacterTraits)>, u32), CoreError> {
        let mut cast = Vec::new();
        for id in element_ids {
            self.require_character(id)?;
            cast.push(self.get_library_element(id)?);
        }
        if cast.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let names: Vec<String> = cast.iter().map(|c| c.name.clone()).collect();
        let mut prompt = String::from("Characters to brief:\n");
        for c in &cast {
            let mut known = [c.description.trim(), c.prompt_notes.trim()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            known.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            if known.is_empty() {
                prompt.push_str(&format!("- {}\n", c.name));
            } else {
                prompt.push_str(&format!("- {}: {}\n", c.name, known.join("; ")));
            }
        }
        if let Ok(bible) = self.get_project_bible(project_id) {
            for (label, text) in [
                ("Logline", &bible.logline),
                ("World", &bible.world_rules),
                ("Relationships", &bible.character_relationships),
                ("Continuity", &bible.continuity_notes),
            ] {
                if !text.trim().is_empty() {
                    prompt.push_str(&format!("\n{label}: {}\n", text.trim()));
                }
            }
        }
        let look = self
            .get_effective_direction(project_id, None, None, None)
            .map(|d| d.visual_style)
            .unwrap_or_default();
        if !look.trim().is_empty() {
            prompt.push_str(&format!("\nThe film's look: {}\n", look.trim()));
        }
        let mut script = String::new();
        for video in self.list_videos(project_id)? {
            script.push_str(video.script_text.trim());
            script.push_str("\n\n");
        }
        let script: String = script.chars().take(MAX_SCRIPT_CHARS).collect();
        if !script.trim().is_empty() {
            prompt.push_str(&format!("\nScript:\n{}\n", script.trim()));
        }
        let job = self
            .run_job_with(
                secrets,
                SubmitJobRequest {
                    project_id: Some(project_id.to_string()),
                    target_kind: "character_brief".to_string(),
                    confirm_paid,
                    ..SubmitJobRequest::new(ProductionTask::Breakdown, prompt)
                },
                JobExtras {
                    system: Some(BRIEF_SYSTEM.to_string()),
                    json_schema: Some(brief_schema(&names)),
                    ..JobExtras::default()
                },
            )
            .await?
            .job;
        let cents = job.actual_cost_cents.unwrap_or(0);
        if job.provider_id == "demo" {
            return Ok((Vec::new(), cents));
        }
        if job.status != JobStatus::Completed {
            return Err(crate::generation::job_failure(
                job.error_message.as_deref(),
                "the brief did not finish",
            ));
        }
        let briefs = parse_briefs(job.output_text.as_deref().unwrap_or(""), &names)
            .into_iter()
            .filter_map(|(name, traits)| {
                cast.iter()
                    .find(|c| c.name == name)
                    .map(|c| (c.id.clone(), traits))
            })
            .collect();
        Ok((briefs, cents))
    }

    /// Drafts one character's brief from the script, for the filmmaker to
    /// edit. Nothing is saved.
    pub async fn draft_brief(
        &self,
        secrets: &SecretStore,
        element_id: &str,
        confirm_paid: bool,
    ) -> Result<CharacterTraits, CoreError> {
        self.require_character(element_id)?;
        let element = self.get_library_element(element_id)?;
        let Some(project_id) = element.project_id.as_deref() else {
            return Err(CoreError::InvalidInput(
                "A brief is drafted from a project's script. This character belongs to no \
                 project yet."
                    .into(),
            ));
        };
        let (briefs, _) = self
            .draft_briefs(secrets, project_id, &[element_id.to_string()], confirm_paid)
            .await?;
        briefs
            .into_iter()
            .next()
            .map(|(_, traits)| traits)
            .ok_or_else(|| {
                CoreError::Provider(
                    "No brief came back. Write one by hand, or try again with a writing \
                     service connected."
                        .into(),
                )
            })
    }

    /// Picks a voice for a character that nobody else speaks in, from the
    /// model dialogue is routed to (see [`voices_to_cast_from`]). `None`
    /// when no connected speech model lists its voices. Also returns what
    /// choosing cost.
    async fn pick_free_voice(
        &self,
        secrets: &SecretStore,
        member: &CastMember,
        traits: &CharacterTraits,
        may_ask: bool,
        notes: &mut Vec<String>,
    ) -> Result<Option<(VoiceChoice, u32)>, CoreError> {
        let choices = self.voice_choices(secrets, &member.element_id)?;
        let routed = self.route_for(secrets, ProductionTask::Dialogue).ok();
        let on_model = voices_to_cast_from(
            &choices,
            routed
                .as_ref()
                .map(|m| (m.provider_id.as_str(), m.model_id.as_str())),
        );
        let Some(first) = on_model.first().cloned() else {
            return Ok(None);
        };
        let mut free: Vec<VoiceChoice> = on_model
            .iter()
            .filter(|c| c.taken_by.is_empty())
            .cloned()
            .collect();
        if free.is_empty() {
            notes.push(format!(
                "Every voice of {} is taken, so {} shares one.",
                first.model_name, member.name
            ));
            free = on_model;
        }
        if free.len() == 1 || !may_ask || traits.is_empty() {
            return Ok(voice_by_description(traits, &free).cloned().map(|v| (v, 0)));
        }
        // A judgement call over a closed list: which of these voices is theirs.
        let ids: Vec<&str> = free.iter().map(|v| v.voice_id.as_str()).collect();
        let mut prompt = format!(
            "Character: {}\nSounds: {}\nPresents as: {}\nAge: {}\nManner: {}\n\nVoices:\n",
            member.name, traits.voice, traits.presents_as, traits.age, traits.manner
        );
        for v in &free {
            prompt.push_str(&format!(
                "- {}: {} {}\n",
                v.voice_id, v.label, v.description
            ));
        }
        let asked = self
            .run_job_with(
                secrets,
                SubmitJobRequest {
                    target_kind: "voice_pick".to_string(),
                    target_id: Some(member.element_id.clone()),
                    ..SubmitJobRequest::new(ProductionTask::Decide, prompt)
                },
                JobExtras {
                    system: Some(VOICE_SYSTEM.to_string()),
                    json_schema: Some(json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["voice", "reason"],
                        "properties": {
                            "voice": {"type": "string", "enum": ids},
                            "reason": {"type": "string"}
                        }
                    })),
                    ..JobExtras::default()
                },
            )
            .await;
        let (picked, cents) = match asked {
            Ok(r) if r.job.status == JobStatus::Completed && r.job.provider_id != "demo" => {
                let raw = r.job.output_text.unwrap_or_default();
                let voice = raw
                    .find('{')
                    .zip(raw.rfind('}'))
                    .and_then(|(a, b)| raw.get(a..=b))
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.get("voice").and_then(Value::as_str).map(str::to_string));
                (
                    voice.and_then(|id| free.iter().find(|v| v.voice_id.eq_ignore_ascii_case(&id))),
                    r.job.actual_cost_cents.unwrap_or(0),
                )
            }
            Ok(r) => (None, r.job.actual_cost_cents.unwrap_or(0)),
            Err(_) => (None, 0),
        };
        Ok(picked
            .or_else(|| voice_by_description(traits, &free))
            .cloned()
            .map(|v| (v, cents)))
    }

    /// The characters a project's shots use who still lack a face or a
    /// voice.
    fn uncast(&self, project_id: &str) -> Result<Vec<CastMember>, CoreError> {
        Ok(self
            .cast_list(project_id)?
            .into_iter()
            .filter(|m| m.shot_count + m.line_count > 0 && !m.missing.is_empty())
            .collect())
    }

    /// Whether the only service that can draw a face is the offline demo.
    fn only_placeholder_faces(&self, secrets: &SecretStore) -> bool {
        self.route_pinned(secrets, ProductionTask::DesignReference, None)
            .is_ok_and(|m| m.provider_id == "demo")
    }

    /// What [`StudioStore::auto_cast`] would do for this project now, and
    /// about what it would cost. Nothing is made and nothing is spent.
    pub fn auto_cast_plan(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        allow_placeholder: bool,
    ) -> Result<AutoCastPlan, CoreError> {
        let needy = self.uncast(project_id)?;
        if needy.is_empty() || (self.only_placeholder_faces(secrets) && !allow_placeholder) {
            return Ok(AutoCastPlan::default());
        }
        let count = |f: &dyn Fn(&CastMember) -> bool| needy.iter().filter(|m| f(m)).count() as u32;
        let briefs = count(&|m| {
            self.character_sheet(&m.element_id)
                .is_ok_and(|s| s.traits.is_empty())
        });
        let faces = count(&|m| !m.has_face && m.shot_count > 0);
        let voices = count(&|m| m.line_count > 0 && !m.has_voice);
        // A service that cannot be priced because nothing is routed to it
        // will not be used either: that step is skipped with a note.
        let cost = |modality, task, items: u32| {
            if items == 0 {
                return 0;
            }
            self.estimate_job_cost(secrets, modality, Some(task), items, 0.0, None)
                .map_or(0, |e| e.estimated_cost_cents)
        };
        Ok(AutoCastPlan {
            characters: needy.iter().map(|m| m.name.clone()).collect(),
            briefs,
            faces,
            voices,
            // Whoever is given a face is given a full-length view of it.
            views: faces,
            // Briefs are drafted in one call; each voice is chosen in one.
            estimated_cents: cost(Modality::Text, ProductionTask::Breakdown, briefs.min(1))
                + cost(Modality::Image, ProductionTask::DesignReference, faces * 2)
                + cost(Modality::Text, ProductionTask::Decide, voices),
        })
    }

    /// Gives every character the project's shots use a face and a voice of
    /// their own, where they lack one. See the module notes.
    ///
    /// Never fails for a reason that leaves a film unshootable in a new
    /// way: what could not be done is in the result's notes.
    pub async fn auto_cast(
        &self,
        secrets: &SecretStore,
        project_id: &str,
        opts: AutoCastOptions,
    ) -> Result<AutoCastResult, CoreError> {
        let mut out = AutoCastResult::default();
        // One pass at a time over a film: two would each spend up to the
        // limit and shoot the same faces.
        let Some(_casting) = self.take_in_hand(format!("auto_cast:{project_id}")) else {
            out.notes
                .push("The studio is already casting this film.".to_string());
            return Ok(out);
        };
        // What somebody did by hand while this pass was busy is theirs: each
        // step looks again before it touches a character.
        let now =
            |id: &str| -> Result<CastMember, CoreError> { Ok(self.character_casting(id)?.member) };
        let needy = self.uncast(project_id)?;
        if needy.is_empty() {
            return Ok(out);
        }
        if self.only_placeholder_faces(secrets) && !opts.allow_placeholder {
            return Ok(out);
        }
        // Nothing is spent that the filmmaker has not said yes to.
        let plan = self.auto_cast_plan(secrets, project_id, opts.allow_placeholder)?;
        if plan.estimated_cents > opts.approved_cents {
            out.notes.push(format!(
                "Nothing was cast: it is estimated at ${:.2}, and ${:.2} was approved.",
                f64::from(plan.estimated_cents) / 100.0,
                f64::from(opts.approved_cents) / 100.0
            ));
            return Ok(out);
        }
        let cost = |store: &Self, job_id: Option<&str>| -> u32 {
            job_id
                .and_then(|id| store.get_job(id).ok())
                .and_then(|j| j.actual_cost_cents)
                .unwrap_or(0)
        };
        // Free work has no limit to reach.
        let over =
            |out: &AutoCastResult| opts.approved_cents > 0 && out.cents >= opts.approved_cents;
        let limit_note = |left: usize| {
            format!(
                "Stopped at the ${:.2} you approved with {left} still to do. Cast the rest \
                 in Character Studio.",
                f64::from(opts.approved_cents) / 100.0
            )
        };

        // 1. A brief for whoever has none, in one call.
        let unbriefed: Vec<String> = needy
            .iter()
            .filter(|m| {
                self.character_sheet(&m.element_id)
                    .is_ok_and(|s| s.traits.is_empty())
            })
            .map(|m| m.element_id.clone())
            .collect();
        if !unbriefed.is_empty() && !over(&out) {
            match self
                .draft_briefs(secrets, project_id, &unbriefed, opts.confirm_paid)
                .await
            {
                Ok((briefs, cents)) => {
                    out.cents += cents;
                    for (id, traits) in briefs {
                        if !self.character_sheet(&id)?.traits.is_empty() {
                            continue;
                        }
                        self.set_character_traits(&id, &traits)?;
                        if let Some(m) = needy.iter().find(|m| m.element_id == id) {
                            out.briefs.push(m.name.clone());
                        }
                    }
                }
                Err(e) => out
                    .notes
                    .push(format!("No briefs drafted from the script: {e}")),
            }
        }

        // 2. A face.
        //    Not for someone only heard: nobody will see it.
        let faceless: Vec<&CastMember> = needy
            .iter()
            .filter(|m| !m.has_face && m.shot_count > 0)
            .collect();
        for (i, m) in faceless.iter().enumerate() {
            if now(&m.element_id)?.has_face {
                continue;
            }
            if over(&out) {
                out.notes.push(limit_note(faceless.len() - i));
                break;
            }
            let round = self.open_casting_round(&m.element_id, "", 1, &[])?;
            let shot = self
                .shoot_candidate(secrets, &round.candidates[0].id, opts.confirm_paid)
                .await?;
            out.cents += cost(self, shot.job_id.as_deref());
            if shot.state != CandidateState::Ready {
                // The same reason would stop everyone after them.
                out.notes
                    .push(format!("No face for {}: {}", m.name, shot.error));
                break;
            }
            if now(&m.element_id)?.has_face {
                // Cast by hand while this one was being shot: theirs stands.
                continue;
            }
            self.cast_candidate(&shot.id)?;
            self.set_cast_state(&m.element_id, CastState::Provisional)?;
            out.faces.push(m.name.clone());
        }

        // 3. A voice nobody else has.
        let mut no_voices_noted = false;
        for m in needy.iter().filter(|m| m.line_count > 0 && !m.has_voice) {
            if now(&m.element_id)?.has_voice {
                continue;
            }
            let traits = self.character_sheet(&m.element_id)?.traits;
            let picked = self
                .pick_free_voice(secrets, m, &traits, !over(&out), &mut out.notes)
                .await?;
            if now(&m.element_id)?.has_voice {
                continue;
            }
            let Some((voice, cents)) = picked else {
                if !no_voices_noted {
                    out.notes.push(
                        "No connected speech service lists its voices, so no voices were cast."
                            .to_string(),
                    );
                    no_voices_noted = true;
                }
                continue;
            };
            out.cents += cents;
            self.cast_voice(
                &m.element_id,
                &VoicePick::new(&voice.provider_id, &voice.model_id, &voice.voice_id),
            )?;
            self.set_cast_state(&m.element_id, CastState::Provisional)?;
            out.voices.push(m.name.clone());
        }

        // 4. A full-length view, for wide shots, of the faces cast here.
        let cast_here: Vec<&CastMember> = needy
            .iter()
            .filter(|m| out.faces.contains(&m.name))
            .collect();
        for (i, m) in cast_here.iter().enumerate() {
            if over(&out) {
                out.notes.push(limit_note(cast_here.len() - i));
                break;
            }
            match self
                .generate_identity_view(
                    secrets,
                    &m.element_id,
                    ViewRole::FullBody,
                    opts.confirm_paid,
                )
                .await
            {
                Ok(job) if job.status == JobStatus::Completed => {
                    out.cents += job.actual_cost_cents.unwrap_or(0);
                    out.views.push(m.name.clone());
                }
                // What it cost is not known for sure, and the same reason
                // would likely stop the rest: nothing more is started.
                Ok(job) => {
                    out.cents += job.actual_cost_cents.unwrap_or(0);
                    out.notes.push(format!(
                        "No full-length view of {}: {}",
                        m.name,
                        job.error_message
                            .unwrap_or_else(|| "not finished yet".into())
                    ));
                    break;
                }
                Err(e) => {
                    out.notes.push(format!("No full-length views: {e}"));
                    break;
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::ElementKind;
    use crate::production::CreateVideoRequest;
    use tempfile::TempDir;

    const SCRIPT: &str = "INT. HARBOR OFFICE - NIGHT\n\nMARA pencils four letters on a tide table. JONAS watches from the door.\n\nMARA\nYou kept the log.\n\nJONAS\nEvery night.\n";

    fn harbor() -> (TempDir, StudioStore, SecretStore, String, String) {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store.set_demo_providers(true);
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: SCRIPT.into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        (dir, store, secrets, proj.id, video.id)
    }

    /// The tests cast with the offline demo's placeholder pictures.
    fn demo_cast() -> AutoCastOptions {
        AutoCastOptions {
            allow_placeholder: true,
            ..AutoCastOptions::default()
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    fn voice(id: &str, label: &str, description: &str, taken_by: &[&str]) -> VoiceChoice {
        VoiceChoice {
            provider_id: "venice".into(),
            model_id: "tts".into(),
            model_name: "TTS".into(),
            voice_id: id.into(),
            label: label.into(),
            description: description.into(),
            taken_by: names(taken_by),
        }
    }

    #[test]
    fn briefs_are_read_for_the_characters_asked_about() {
        let raw = r#"Sure. {"characters": [
            {"name": "MARA", "age": "early 40s", "presents_as": "woman", "build": "wiry",
             "face": "", "hair": "cropped grey", "wardrobe": "yellow raincoat",
             "manner": "steady", "voice": "low, warm"},
            {"name": "A stranger", "age": "30s"},
            {"name": "Jonas"},
            {"name": "mara", "age": "20s"}]}"#;
        let briefs = parse_briefs(raw, &names(&["Jonas", "Mara"]));
        assert_eq!(briefs.len(), 1, "{briefs:?}");
        assert_eq!(briefs[0].0, "Mara");
        assert_eq!(
            briefs[0].1.appearance(),
            "woman, early 40s; wiry; cropped grey"
        );
        assert!(parse_briefs("no json", &names(&["Mara"])).is_empty());
    }

    #[test]
    fn with_nobody_to_listen_a_voice_is_chosen_by_its_description() {
        let free = [
            voice("am_adam", "Adam", "American English, male", &[]),
            voice("af_bella", "Bella", "American English, female", &[]),
        ];
        let woman = CharacterTraits {
            presents_as: "woman".into(),
            ..CharacterTraits::default()
        };
        let man = CharacterTraits {
            voice: "a deep baritone, he speaks slowly".into(),
            ..CharacterTraits::default()
        };
        assert_eq!(
            voice_by_description(&woman, &free).unwrap().voice_id,
            "af_bella"
        );
        assert_eq!(
            voice_by_description(&man, &free).unwrap().voice_id,
            "am_adam"
        );
        // Nothing to go on: the first free voice.
        let blank = CharacterTraits::default();
        assert_eq!(
            voice_by_description(&blank, &free).unwrap().voice_id,
            "am_adam"
        );
        assert!(voice_by_description(&blank, &[]).is_none());
        // "woman" is not read as "man".
        assert_eq!(reads_as_woman("a woman in her 40s"), Some(true));
        assert_eq!(reads_as_woman("old man"), Some(false));
        assert_eq!(reads_as_woman("a human"), None);
    }

    #[tokio::test]
    async fn every_character_in_the_film_gets_a_face_and_a_voice_of_their_own() {
        let (_dir, store, secrets, project_id, video_id) = harbor();
        assert_eq!(store.cast_warnings(&video_id).unwrap().len(), 2);

        let done = store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        // Equally seen, so in name order.
        assert_eq!(done.faces, ["Jonas", "Mara"]);
        assert_eq!(done.voices, ["Jonas", "Mara"]);
        assert_eq!(done.views, ["Jonas", "Mara"]);
        assert!(done.briefs.is_empty(), "the offline demo writes no brief");
        assert!(done.notes.is_empty(), "{:?}", done.notes);

        let cast = store.cast_list(&project_id).expect("cast");
        let mut voices = Vec::new();
        for m in &cast {
            assert_eq!(m.cast_state, CastState::Provisional, "{}", m.name);
            assert!(m.missing.is_empty(), "{}: {:?}", m.name, m.missing);
            assert_eq!(m.views, [ViewRole::FaceFront, ViewRole::FullBody]);
            let casting = store.character_casting(&m.element_id).expect("casting");
            voices.push(casting.voices[0].voice_id.clone());
        }
        assert_ne!(voices[0], voices[1], "one voice per character");
        // Shootable, but flagged for the filmmaker to look at.
        let warnings = store.cast_warnings(&video_id).expect("warnings");
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings
                .iter()
                .all(|w| w.problems.len() == 1 && w.problems[0].starts_with("Cast by the studio"))
        );

        // (Unasked, the studio would not have cast placeholders at all.)
        let (_d2, fresh, fresh_secrets, fresh_project, _v2) = harbor();
        let unasked = fresh
            .auto_cast(&fresh_secrets, &fresh_project, AutoCastOptions::default())
            .await
            .expect("auto-cast");
        assert!(
            unasked.did_nothing() && unasked.notes.is_empty(),
            "{unasked:?}"
        );

        // A second pass finds nothing to do and changes nothing.
        let again = store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        assert!(again.did_nothing() && again.notes.is_empty(), "{again:?}");
        assert_eq!(store.cast_list(&project_id).expect("cast"), cast);
    }

    /// Review of phase 1: a narrator who is only heard was bought a face and
    /// a full-length view before anyone on screen, out of the same limit.
    #[tokio::test]
    async fn someone_only_heard_gets_a_voice_and_no_face() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path().join("studio")).expect("store");
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        store.set_demo_providers(true);
        let proj = store.create_project("Harbor Light").expect("project");
        let video = store
            .create_video(CreateVideoRequest {
                project_id: proj.id.clone(),
                title: "Harbor Light".into(),
                synopsis: String::new(),
                script_text: "INT. HARBOR OFFICE - NIGHT\n\nMARA pencils four letters on a \
                              tide table.\n\nNARRATOR (V.O.)\nNobody had heard that call sign \
                              in forty years.\n\nNARRATOR (V.O.)\nNobody but her.\n\nMARA\n\
                              You kept the log.\n"
                    .into(),
            })
            .expect("video");
        store
            .analyze_and_populate_video(&video.id, true)
            .expect("analyze");
        let narrator = |store: &StudioStore| {
            store
                .cast_list(&proj.id)
                .expect("cast")
                .into_iter()
                .find(|m| m.name.eq_ignore_ascii_case("narrator"))
                .expect("the narrator is on the cast list")
        };
        let before = narrator(&store);
        assert_eq!((before.shot_count, before.line_count), (0, 2));
        assert_eq!(before.missing, ["a voice"], "nobody sees them");

        let done = store
            .auto_cast(&secrets, &proj.id, demo_cast())
            .await
            .expect("auto-cast");
        assert_eq!(done.faces, ["Mara"]);
        assert_eq!(done.views, ["Mara"]);
        assert_eq!(done.voices.len(), 2, "{:?}", done.voices);
        let after = narrator(&store);
        assert!(!after.has_face && after.has_voice);
        assert!(after.missing.is_empty());
        // The studio's pick of a voice is still a pick somebody should hear.
        assert_eq!(after.cast_state, CastState::Provisional);
        let warned = store.cast_warnings(&video.id).expect("warnings");
        assert!(
            warned.iter().any(|w| w.element_id == after.element_id
                && w.problems[0].starts_with("Cast by the studio")),
            "{warned:?}"
        );
        let confirmed = store.confirm_cast(&after.element_id).expect("confirm");
        assert_eq!(confirmed.member.cast_state, CastState::Cast);
    }

    /// Review of phase 1: every auto-cast character was asked for the same
    /// kind of face, so a film's cast came out as siblings.
    #[tokio::test]
    async fn each_character_is_asked_for_a_different_kind_of_face() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        let prompts: Vec<String> = {
            let conn = store.conn.lock().unwrap();
            let mut q = conn
                .prepare(
                    "SELECT prompt FROM generation_jobs WHERE target_kind = 'casting_candidate'
                     ORDER BY created_at_ms, id",
                )
                .unwrap();
            q.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(prompts.len(), 2);
        let kind = |p: &str| {
            crate::casting::FACES
                .iter()
                .position(|f| p.contains(f))
                .expect("a face hint")
        };
        assert_ne!(kind(&prompts[0]), kind(&prompts[1]), "{prompts:?}");
    }

    /// Review of phase 1: the studio cast voices on the best-rated speech
    /// model it could find, and every line then moved to that model, away
    /// from the one the filmmaker had routed dialogue to.
    #[test]
    fn voices_are_cast_on_the_model_dialogue_is_routed_to() {
        let on = |provider: &str, model: &str, id: &str| VoiceChoice {
            provider_id: provider.into(),
            model_id: model.into(),
            ..voice(id, id, "", &[])
        };
        // Best model first, as `voice_choices` lists them.
        let choices = [
            on("google", "gemini-tts", "Kore"),
            on("venice", "tts-kokoro", "af_bella"),
            on("venice", "tts-kokoro", "am_adam"),
        ];
        let ids =
            |v: Vec<VoiceChoice>| -> Vec<String> { v.into_iter().map(|c| c.voice_id).collect() };
        assert_eq!(
            ids(voices_to_cast_from(
                &choices,
                Some(("venice", "tts-kokoro"))
            )),
            ["af_bella", "am_adam"]
        );
        // Routed to a model that lists no voices: the best that does.
        assert_eq!(
            ids(voices_to_cast_from(&choices, Some(("openai", "tts-2")))),
            ["Kore"]
        );
        assert_eq!(ids(voices_to_cast_from(&choices, None)), ["Kore"]);
        assert!(voices_to_cast_from(&[], None).is_empty());
    }

    /// Review of phase 1: nothing stopped two casting passes over one film,
    /// each with its own spending limit and each shooting the same faces.
    #[tokio::test]
    async fn a_film_is_cast_by_one_pass_at_a_time() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let running = store
            .take_in_hand(format!("auto_cast:{project_id}"))
            .expect("nothing in hand yet");
        assert!(
            store
                .cast_list(&project_id)
                .unwrap()
                .iter()
                .all(|m| m.studio_casting)
        );
        let second = store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        assert!(second.did_nothing(), "{second:?}");
        assert_eq!(second.notes, ["The studio is already casting this film."]);
        drop(running);
        assert!(
            store
                .cast_list(&project_id)
                .unwrap()
                .iter()
                .all(|m| !m.studio_casting)
        );
        let done = store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        assert_eq!(done.faces, ["Jonas", "Mara"]);
    }

    #[tokio::test]
    async fn a_chosen_face_is_left_alone() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let mara = store
            .list_library_elements(Some(&project_id), true, Some(ElementKind::Character))
            .unwrap()
            .into_iter()
            .find(|e| e.name == "Mara")
            .unwrap();
        // The filmmaker cast MARA's face themselves.
        let round = store
            .run_casting_round(&secrets, &mara.id, "", 1, &[], false)
            .await
            .expect("round");
        let chosen = store.cast_candidate(&round.candidates[0].id).expect("cast");
        let face = chosen.element.assets[0].asset_id.clone();

        // The plan counts only what is still missing.
        let plan = store
            .auto_cast_plan(&secrets, &project_id, true)
            .expect("plan");
        assert_eq!(plan.characters, ["Jonas", "Mara"]);
        assert_eq!((plan.faces, plan.views, plan.voices), (1, 1, 2));
        assert_eq!(plan.estimated_cents, 0, "the offline demo is free");

        let done = store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        assert_eq!(done.faces, ["Jonas"]);
        assert_eq!(done.views, ["Jonas"]);
        assert_eq!(done.voices, ["Jonas", "Mara"]);
        let mara = store.get_library_element(&mara.id).expect("element");
        assert_eq!(mara.assets.len(), 1);
        assert_eq!(
            mara.assets[0].asset_id, face,
            "her chosen face is untouched"
        );
    }

    #[tokio::test]
    async fn briefs_are_drafted_from_the_script_and_keep_what_was_written() {
        let (_dir, store, secrets, project_id, _video) = harbor();
        let answer = json!({"characters": [
            {"name": "Mara", "age": "early 40s", "presents_as": "woman", "build": "wiry",
             "face": "weathered", "hair": "cropped grey", "wardrobe": "yellow raincoat",
             "manner": "steady", "voice": "low, warm"},
            {"name": "Jonas", "age": "70s", "presents_as": "man", "build": "broad",
             "face": "lined", "hair": "white beard", "wardrobe": "navy wool coat",
             "manner": "slow", "voice": "gravelly baritone"}
        ]})
        .to_string();
        let writer = crate::generation::tests::anthropic_mock(&answer).await;
        store
            .set_base_url_override("anthropic", &writer.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .expect("writer connects");
        let cast = store.cast_list(&project_id).expect("cast");
        let id = |name: &str| {
            cast.iter()
                .find(|m| m.name == name)
                .map(|m| m.element_id.clone())
                .unwrap()
        };
        // JONAS already has a brief the filmmaker wrote.
        let written = CharacterTraits {
            hair: "bald".into(),
            ..CharacterTraits::default()
        };
        store
            .set_character_traits(&id("Jonas"), &written)
            .expect("brief");

        let one = store
            .draft_brief(&secrets, &id("Mara"), true)
            .await
            .expect("draft");
        assert_eq!(one.wardrobe, "yellow raincoat");
        assert!(
            store
                .character_sheet(&id("Mara"))
                .unwrap()
                .traits
                .is_empty(),
            "a draft is not saved until the filmmaker says so"
        );
        let sent = writer.requests_to("/v1/messages")[0].json().to_string();
        assert!(sent.contains("MARA pencils four letters"), "{sent}");

        // The writer charges, so the pass has a price, and the studio does
        // not pay it unasked: nothing is drafted, drawn or cast.
        let plan = store
            .auto_cast_plan(&secrets, &project_id, true)
            .expect("plan");
        assert_eq!((plan.briefs, plan.faces, plan.voices), (1, 2, 2));
        assert!(plan.estimated_cents > 0);
        let asked = writer.requests_to("/v1/messages").len();
        let unasked = store
            .auto_cast(&secrets, &project_id, demo_cast())
            .await
            .expect("auto-cast");
        assert!(unasked.did_nothing(), "{unasked:?}");
        assert_eq!(unasked.cents, 0);
        assert!(
            unasked.notes[0].starts_with("Nothing was cast: it is estimated at $"),
            "{:?}",
            unasked.notes
        );
        assert_eq!(writer.requests_to("/v1/messages").len(), asked);
        // A yes to less than the estimate is not a yes to the plan.
        let short = store
            .auto_cast(
                &secrets,
                &project_id,
                AutoCastOptions {
                    approved_cents: plan.estimated_cents - 1,
                    ..demo_cast()
                },
            )
            .await
            .expect("auto-cast");
        assert!(short.did_nothing(), "{short:?}");

        // Told it may spend what the plan estimated, it does the work.
        let done = store
            .auto_cast(
                &secrets,
                &project_id,
                AutoCastOptions {
                    approved_cents: plan.estimated_cents,
                    confirm_paid: true,
                    ..demo_cast()
                },
            )
            .await
            .expect("auto-cast");
        assert_eq!(done.briefs, ["Mara"]);
        assert_eq!(
            store.character_sheet(&id("Mara")).unwrap().traits.hair,
            "cropped grey"
        );
        assert_eq!(store.character_sheet(&id("Jonas")).unwrap().traits, written);
        // Her headshot was asked for by her brief.
        let casting = store.character_casting(&id("Mara")).expect("casting");
        let job = casting.rounds[0].candidates[0].job_id.clone().unwrap();
        assert!(
            store
                .get_job(&job)
                .unwrap()
                .prompt
                .contains("woman, early 40s; wiry; weathered; cropped grey")
        );
    }
}
