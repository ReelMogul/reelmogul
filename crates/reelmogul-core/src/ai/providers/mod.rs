// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Provider registry: onboarding metadata and per-provider adapter modules.

use serde::{Deserialize, Serialize};
use specta::Type;

pub mod anthropic;
pub mod demo;
pub mod google;
pub mod local;
pub mod ollama;
pub mod openai;
pub mod venice;

/// How a provider is reached and paid for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Built into the app (offline demo).
    Builtin,
    /// Runs on this machine; no key, no charges.
    Local,
    /// User's own API key, billed by the provider.
    ApiKey,
    /// Future ReelMogul Cloud: one account, billed by ReelMogul.
    Managed,
}

/// Static, user-facing facts about a provider used by onboarding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProviderInfo {
    pub provider_id: String,
    pub display_name: String,
    pub kind: ProviderKind,
    /// One line on what this provider is good for, in studio terms.
    pub pitch: String,
    pub requires_key: bool,
    pub default_base_url: String,
    pub configurable_base_url: bool,
    /// Key prefixes used to recognize a pasted key (empty = can't detect).
    pub key_prefixes: Vec<String>,
    /// Where the user creates a key / installs the runtime.
    pub setup_url: String,
    /// Short ordered steps shown next to the key field.
    pub setup_steps: Vec<String>,
    /// Caveat worth knowing before connecting (billing, verification…).
    pub caveat: String,
    /// Where the user adds credit or fixes billing (empty = not billed).
    pub billing_url: String,
}

fn billing_url_for(id: &str) -> &'static str {
    match id {
        "google" => "https://console.cloud.google.com/billing",
        "venice" => "https://venice.ai/settings/api",
        "anthropic" => "https://console.anthropic.com/settings/billing",
        "openai" => "https://platform.openai.com/settings/organization/billing/overview",
        _ => "",
    }
}

#[allow(clippy::too_many_arguments)] // flat table rows read best positionally
fn info(
    id: &str,
    name: &str,
    kind: ProviderKind,
    pitch: &str,
    base: &str,
    prefixes: &[&str],
    url: &str,
    steps: &[&str],
    caveat: &str,
) -> ProviderInfo {
    ProviderInfo {
        provider_id: id.to_string(),
        display_name: name.to_string(),
        kind,
        pitch: pitch.to_string(),
        requires_key: kind == ProviderKind::ApiKey,
        default_base_url: base.to_string(),
        configurable_base_url: matches!(kind, ProviderKind::Local),
        key_prefixes: prefixes.iter().map(|s| s.to_string()).collect(),
        setup_url: url.to_string(),
        setup_steps: steps.iter().map(|s| s.to_string()).collect(),
        caveat: caveat.to_string(),
        billing_url: billing_url_for(id).to_string(),
    }
}

/// All providers in onboarding display order (demo last).
pub fn provider_infos() -> Vec<ProviderInfo> {
    vec![
        info(
            "google",
            "Google",
            ProviderKind::ApiKey,
            "One key for writing, images, video with sound, voices and music.",
            google::DEFAULT_BASE_URL,
            &["AIza"],
            "https://aistudio.google.com/apikey",
            &[
                "Open Google AI Studio and sign in.",
                "Create an API key.",
                "Turn on billing for the key's project (images, video and music are paid-only).",
                "Paste the key here.",
            ],
            "A Gemini app subscription does not include API access.",
        ),
        info(
            "venice",
            "Venice",
            ProviderKind::ApiKey,
            "The widest menu: many video models, images, voices, music and sound effects.",
            venice::DEFAULT_BASE_URL,
            &[],
            "https://venice.ai/settings/api",
            &[
                "Open Venice settings → API.",
                "Generate an API key.",
                "Add credit or stake DIEM so paid models can run.",
                "Paste the key here.",
            ],
            "Video and music are billed per generation from your Venice balance.",
        ),
        info(
            "anthropic",
            "Anthropic",
            ProviderKind::ApiKey,
            "Claude for screenplays, director notes and continuity review.",
            anthropic::DEFAULT_BASE_URL,
            &["sk-ant-"],
            "https://console.anthropic.com/settings/keys",
            &[
                "Open the Claude Console and sign in.",
                "Add a payment method under Billing.",
                "Create an API key.",
                "Paste the key here.",
            ],
            "A Claude Pro or Max subscription does not include API access. Writing only.",
        ),
        info(
            "openai",
            "OpenAI",
            ProviderKind::ApiKey,
            "GPT for writing and GPT Image for reference-faithful stills.",
            openai::DEFAULT_BASE_URL,
            &["sk-proj-", "sk-svcacct-", "sk-"],
            "https://platform.openai.com/api-keys",
            &[
                "Open the OpenAI Platform and sign in.",
                "Add credit under Billing.",
                "Verify your organization (needed for image generation).",
                "Create an API key and paste it here.",
            ],
            "A ChatGPT subscription does not include API access. No video since Sora's API shut down.",
        ),
        info(
            "ollama",
            "Ollama",
            ProviderKind::Local,
            "Free, private models running on this computer.",
            ollama::DEFAULT_BASE_URL,
            &[],
            "https://ollama.com/download",
            &[
                "Install Ollama and open it.",
                "Download a recommended model from this screen.",
            ],
            "Speed depends on this computer's memory and GPU.",
        ),
        info(
            "openai_compat",
            "Other local server",
            ProviderKind::Local,
            "LM Studio, vLLM or any OpenAI-compatible endpoint you run.",
            local::DEFAULT_BASE_URL,
            &[],
            "",
            &["Start your server.", "Enter its base URL (ending in /v1)."],
            "",
        ),
        info(
            "demo",
            "Offline demo",
            ProviderKind::Builtin,
            "Placeholder media for trying the studio without AI.",
            "",
            &[],
            "",
            &[],
            "Produces placeholder frames and tones, not real generations.",
        ),
    ]
}

/// Looks up a provider's info.
pub fn provider_info(provider_id: &str) -> Option<ProviderInfo> {
    provider_infos()
        .into_iter()
        .find(|p| p.provider_id == provider_id)
}

/// Recognizes which provider a pasted key belongs to from its prefix.
/// Longest matching prefix wins (`sk-ant-` beats `sk-`). Returns `None` when
/// unrecognizable; the UI then asks. Keys are never probed against several
/// providers, which would leak them to the wrong vendor.
pub fn detect_key_provider(key: &str) -> Option<String> {
    let key = key.trim();
    provider_infos()
        .into_iter()
        .flat_map(|p| {
            p.key_prefixes
                .clone()
                .into_iter()
                .map(move |pre| (p.provider_id.clone(), pre))
        })
        .filter(|(_, pre)| key.starts_with(pre.as_str()))
        .max_by_key(|(_, pre)| pre.len())
        .map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_key_provider_by_longest_prefix() {
        assert_eq!(
            detect_key_provider("sk-ant-api03-xyz").as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            detect_key_provider("sk-proj-abc").as_deref(),
            Some("openai")
        );
        assert_eq!(detect_key_provider(" sk-abc ").as_deref(), Some("openai"));
        assert_eq!(detect_key_provider("AIzaSyD").as_deref(), Some("google"));
        assert_eq!(detect_key_provider("q8Zt3kVb"), None);
    }

    #[test]
    fn registry_covers_every_provider_id_once() {
        let infos = provider_infos();
        for id in crate::ai::spec::PROVIDER_IDS {
            assert_eq!(
                infos.iter().filter(|p| p.provider_id == id).count(),
                1,
                "{id}"
            );
        }
        assert!(
            infos
                .iter()
                .all(|p| p.requires_key == (p.kind == ProviderKind::ApiKey))
        );
    }
}
