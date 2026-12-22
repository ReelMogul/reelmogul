// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! The Decide verb: a judgement call with a closed set of answers.
//!
//! A caller asks a question, lists two to eight choices (yes/no, A-D, shot
//! numbers…) and may attach images. The model must pick exactly one choice
//! and give a one-sentence reason. Decisions are small, interchangeable and
//! never define the film's look, so they run through the normal job engine
//! (budget, ledger, replay cache, provider fallback) on
//! [`ProductionTask::Decide`].

use serde_json::{Value, json};

use crate::ai::ProductionTask;
use crate::error::CoreError;
use crate::generation::{JobExtras, JobStatus, LabeledRef, SubmitJobRequest};
use crate::secrets::SecretStore;
use crate::storage::StudioStore;

/// Fewest and most choices a decision may offer.
pub const MIN_CHOICES: usize = 2;
pub const MAX_CHOICES: usize = 8;

const DECIDE_SYSTEM: &str = "You are a careful judge on a film production. \
Answer the question by choosing exactly one of the listed choices, copied exactly as written. \
Judge only from what you are given: the text and any images. Do not guess beyond the evidence. \
Give the reason in one plain sentence. Answer with JSON only, matching the schema.";

/// One question with a closed set of answers.
#[derive(Debug, Clone, Default)]
pub struct DecideRequest {
    pub project_id: Option<String>,
    /// What is being asked, in plain words.
    pub question: String,
    /// The only answers allowed, in the order they are offered.
    pub choices: Vec<String>,
    /// Background the judge needs (script line, who should be on screen…).
    pub context: String,
    /// Images to judge, each with its role and label.
    pub images: Vec<LabeledRef>,
    /// What the decision is about, recorded on the job.
    pub target_kind: String,
    pub target_id: Option<String>,
    pub confirm_paid: bool,
}

impl DecideRequest {
    /// A yes-or-no question.
    pub fn yes_no(question: impl Into<String>) -> Self {
        Self::among(question, ["yes", "no"])
    }

    /// A question with the given choices.
    pub fn among<I, S>(question: impl Into<String>, choices: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            question: question.into(),
            choices: choices.into_iter().map(Into::into).collect(),
            target_kind: "decision".into(),
            ..Self::default()
        }
    }
}

/// The judge's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Position of the chosen answer in the request's `choices`.
    pub choice_index: usize,
    pub choice: String,
    pub reason: String,
    pub job_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub cents: u32,
    /// True when the offline demo answered: the choice carries no judgement.
    pub placeholder: bool,
}

impl Decision {
    /// For yes/no questions: whether the answer was the first choice.
    pub fn is_first(&self) -> bool {
        self.choice_index == 0
    }
}

fn validated_choices(choices: &[String]) -> Result<Vec<String>, CoreError> {
    let cleaned: Vec<String> = choices.iter().map(|c| c.trim().to_string()).collect();
    if !(MIN_CHOICES..=MAX_CHOICES).contains(&cleaned.len()) {
        return Err(CoreError::InvalidInput(format!(
            "a decision needs {MIN_CHOICES} to {MAX_CHOICES} choices, got {}",
            cleaned.len()
        )));
    }
    for (i, c) in cleaned.iter().enumerate() {
        if c.is_empty() {
            return Err(CoreError::InvalidInput(
                "a decision choice is empty".to_string(),
            ));
        }
        if cleaned[..i].iter().any(|p| p.eq_ignore_ascii_case(c)) {
            return Err(CoreError::InvalidInput(format!(
                "decision choice \"{c}\" is listed twice"
            )));
        }
    }
    Ok(cleaned)
}

/// Strict JSON schema for a decision over `choices` (object closed, every
/// property required).
pub fn decide_schema(choices: &[String]) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["choice", "reason"],
        "properties": {
            "choice": {"type": "string", "enum": choices},
            "reason": {"type": "string", "description": "one plain sentence"}
        }
    })
}

/// Parses the judge's output, tolerating code fences and prose around the
/// JSON object and differences in letter case. `None` when the choice is not
/// one of `choices`.
pub fn parse_decision(raw: &str, choices: &[String]) -> Option<(usize, String)> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    let v: Value = serde_json::from_str(&raw[start..=end]).ok()?;
    let picked = v.get("choice")?.as_str()?.trim();
    let index = choices
        .iter()
        .position(|c| c.eq_ignore_ascii_case(picked))?;
    let reason = v
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some((index, reason))
}

fn decide_prompt(req: &DecideRequest, choices: &[String]) -> String {
    let mut p = String::new();
    let context = req.context.trim();
    if !context.is_empty() {
        p.push_str(context);
        p.push_str("\n\n");
    }
    p.push_str("Question: ");
    p.push_str(req.question.trim());
    p.push_str("\nChoices: ");
    p.push_str(
        &choices
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", "),
    );
    p
}

impl StudioStore {
    /// Asks a connected model to choose one of the request's choices.
    ///
    /// Fails when no service can judge, the budget refuses the call, or the
    /// model's answer is not one of the choices: a decision is never guessed.
    pub async fn decide(
        &self,
        secrets: &SecretStore,
        req: DecideRequest,
    ) -> Result<Decision, CoreError> {
        if req.question.trim().is_empty() {
            return Err(CoreError::InvalidInput(
                "a decision needs a question".to_string(),
            ));
        }
        let choices = validated_choices(&req.choices)?;
        let job_req = SubmitJobRequest {
            project_id: req.project_id.clone(),
            target_kind: if req.target_kind.trim().is_empty() {
                "decision".to_string()
            } else {
                req.target_kind.clone()
            },
            target_id: req.target_id.clone(),
            confirm_paid: req.confirm_paid,
            ..SubmitJobRequest::new(ProductionTask::Decide, decide_prompt(&req, &choices))
        };
        let res = self
            .run_job_with(
                secrets,
                job_req,
                JobExtras {
                    references: req.images,
                    system: Some(DECIDE_SYSTEM.to_string()),
                    json_schema: Some(decide_schema(&choices)),
                    ..JobExtras::default()
                },
            )
            .await?;
        let job = res.job;
        if job.status != JobStatus::Completed {
            return Err(crate::generation::job_failure(
                job.error_message.as_deref(),
                "the decision did not complete",
            ));
        }
        let (choice_index, reason) = job
            .output_text
            .as_deref()
            .and_then(|raw| parse_decision(raw, &choices))
            .ok_or_else(|| {
                CoreError::Provider(format!(
                    "{} answered outside the listed choices",
                    job.model_id
                ))
            })?;
        Ok(Decision {
            choice: choices[choice_index].clone(),
            choice_index,
            reason,
            placeholder: job.provider_id == "demo",
            cents: job.actual_cost_cents.unwrap_or(0),
            provider_id: job.provider_id,
            model_id: job.model_id,
            job_id: job.id,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};
    use crate::generation::tests::open_store;

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn schema_is_closed_and_lists_the_choices() {
        let schema = decide_schema(&strs(&["yes", "no"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["choice", "reason"]));
        assert_eq!(schema["properties"]["choice"]["enum"], json!(["yes", "no"]));
    }

    #[test]
    fn parses_only_listed_choices() {
        let choices = strs(&["yes", "no"]);
        assert_eq!(
            parse_decision(r#"{"choice":"no","reason":"Different hair."}"#, &choices),
            Some((1, "Different hair.".to_string()))
        );
        // Code fences, prose and letter case are tolerated.
        assert_eq!(
            parse_decision(
                "Sure:\n```json\n{\"choice\": \"YES\", \"reason\": \" Same face. \"}\n```",
                &choices
            ),
            Some((0, "Same face.".to_string()))
        );
        // Anything outside the list is not a decision.
        assert_eq!(
            parse_decision(r#"{"choice":"maybe","reason":"Unsure."}"#, &choices),
            None
        );
        assert_eq!(parse_decision("no", &choices), None);
        assert_eq!(parse_decision(r#"{"reason":"x"}"#, &choices), None);
    }

    #[test]
    fn rejects_bad_choice_lists() {
        assert!(validated_choices(&strs(&["only"])).is_err());
        assert!(validated_choices(&strs(&["a", " "])).is_err());
        assert!(validated_choices(&strs(&["Yes", "yes"])).is_err());
        assert!(validated_choices(&strs(&["1", "2", "3", "4", "5", "6", "7", "8", "9"])).is_err());
        assert_eq!(
            validated_choices(&strs(&[" A ", "B"])).unwrap(),
            strs(&["A", "B"])
        );
    }

    async fn judge(answer: &str) -> MockProvider {
        MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model", "display_name": "Claude Opus 5.5",
                                 "capabilities": {"structured_outputs": {"supported": true},
                                                  "image_input": {"supported": true}}}],
                       "has_more": false}),
            ),
            MockRoute::json(
                "POST",
                "/v1/messages",
                200,
                json!({"model": "claude-opus-5-5", "stop_reason": "end_turn",
                       "content": [{"type": "text", "text": answer}],
                       "usage": {"input_tokens": 60, "output_tokens": 20}}),
            ),
        ])
        .await
    }

    #[tokio::test]
    async fn decides_through_the_job_engine_with_a_closed_schema() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let mock =
            judge(r#"{"choice":"no","reason":"The hair is darker in the second frame."}"#).await;
        store
            .set_base_url_override("anthropic", &mock.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();

        let decision = store
            .decide(
                &secrets,
                DecideRequest {
                    context: "Shot 7 should show MARA only.".into(),
                    target_kind: "review_identity".into(),
                    target_id: Some("shot-7".into()),
                    ..DecideRequest::yes_no("Is this the same woman in both frames?")
                },
            )
            .await
            .expect("decision");
        assert_eq!(decision.choice, "no");
        assert_eq!(decision.choice_index, 1);
        assert!(!decision.is_first());
        assert_eq!(decision.reason, "The hair is darker in the second frame.");
        assert_eq!(decision.provider_id, "anthropic");
        assert!(!decision.placeholder);

        // The question, context and choices reach the model with a closed schema.
        let sent = mock.requests_to("/v1/messages")[0].json();
        let body = sent.to_string();
        assert!(body.contains("Is this the same woman in both frames?"));
        assert!(body.contains("Shot 7 should show MARA only."));
        assert_eq!(
            sent["output_config"]["format"]["schema"]["properties"]["choice"]["enum"],
            json!(["yes", "no"])
        );

        // It is an ordinary ledgered job on the Decide task.
        let job = store.get_job(&decision.job_id).expect("job");
        assert_eq!(job.task, Some(ProductionTask::Decide));
        assert_eq!(job.target_kind, "review_identity");
        assert_eq!(job.target_id.as_deref(), Some("shot-7"));
    }

    #[tokio::test]
    async fn an_answer_outside_the_choices_is_an_error() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let mock = judge(r#"{"choice":"probably","reason":"Hard to tell."}"#).await;
        store
            .set_base_url_override("anthropic", &mock.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();
        let err = store
            .decide(&secrets, DecideRequest::among("Which take?", ["A", "B"]))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("outside the listed choices"), "{err}");
    }

    /// A failed job's message already reads "provider error: ..."; handing
    /// it back used to say so twice.
    #[tokio::test]
    async fn a_refused_decision_is_reported_once() {
        let dir = TempDir::new().expect("tmp");
        let store = open_store(dir.path());
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/v1/models",
                200,
                json!({"data": [{"id": "claude-opus-5-5", "type": "model", "display_name": "Claude Opus 5.5",
                                 "capabilities": {"structured_outputs": {"supported": true},
                                                  "image_input": {"supported": true}}}],
                       "has_more": false}),
            ),
            MockRoute::json(
                "POST",
                "/v1/messages",
                400,
                json!({"type": "error", "error": {"type": "invalid_request_error",
                                                  "message": "That request cannot be read."}}),
            ),
        ])
        .await;
        store
            .set_base_url_override("anthropic", &mock.base_url)
            .unwrap();
        store
            .connect_key(&secrets, "sk-ant-api03-test-key", None)
            .await
            .unwrap();
        let err = store
            .decide(&secrets, DecideRequest::among("Which take?", ["A", "B"]))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot be read"), "{err}");
        assert_eq!(err.matches("provider error").count(), 1, "{err}");
    }

    #[tokio::test]
    async fn the_offline_demo_answers_as_a_placeholder() {
        let dir = TempDir::new().expect("tmp");
        let store = StudioStore::open_in_dir(dir.path()).expect("store");
        store.set_demo_providers(true);
        let secrets = SecretStore::isolated_file(dir.path().join("secrets.env"));
        let decision = store
            .decide(&secrets, DecideRequest::among("Which take?", ["A", "B"]))
            .await
            .expect("decision");
        assert!(decision.placeholder);
        assert_eq!(decision.choice, "A");
        assert_eq!(decision.cents, 0);
    }
}
