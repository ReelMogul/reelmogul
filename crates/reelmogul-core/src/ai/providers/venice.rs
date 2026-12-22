// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Venice adapter (`https://api.venice.ai/api/v1`).
//!
//! Venice sells every category the studio needs and renames models often, so
//! model specs are built at runtime from `GET /models?type=…` in [`verify`].
//! [`catalog`] parses a trimmed snapshot of the same listing (taken
//! 2026-12-12) with the same code, so the baseline and live discovery can
//! never disagree about how a listing entry maps to capabilities.
//!
//! Mapping rules:
//! - **Text**: every chat model writes; `supportsResponseSchema` adds
//!   structured output and `supportsVision` adds image review. Calls go to the
//!   OpenAI-compatible `/chat/completions`; the response's `cost.usd` is the
//!   exact charge.
//! - **Image**: `/image/generate`. A model with an `<id>-edit` sibling in the
//!   `inpaint` listing also gets `ImageReference`; reference-conditioned calls
//!   go to `/image/multi-edit` with the edit model (references described in
//!   the prompt with [`reference_legend`]).
//! - **Video**: Venice lists one id per input shape (`…-text-to-video`,
//!   `…-image-to-video`, `…-reference-to-video`, `…-first-last-frame-to-video`).
//!   Each family becomes one [`ModelSpec`] whose variants map the input-shape
//!   capability to the upstream id. Sound comes from the listing's
//!   `audio`/`audio_configurable` constraints. Lip sync is never claimed
//!   because the listing does not state it. Jobs are queued and polled.
//!   A take with cast references uses the reference shape when the family
//!   has one, the storyboard still leading the references as the layout:
//!   image-to-video carries no cast references, so faces drift.
//! - **Speech**: `/audio/speech` returns audio directly. All lines of a
//!   request are joined into one input spoken with the first line's voice
//!   (Venice TTS has no multi-speaker mode).
//! - **Music / SFX**: the `music` listing, queued through `/audio/queue` and
//!   polled through `/audio/retrieve`. Speech-like entries in that listing
//!   (voice changer, ElevenLabs TTS) are skipped.
//! - **Transcription**: the `asr` listing, `POST /audio/transcriptions`
//!   (multipart) with `timestamps=true`; see [`transcribe`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::CoreError;
use crate::ai::http::{RawResponse, ext_for_mime, send, send_json};
use crate::ai::providers::openai::{Multipart, per_second_cost, timed_items, upload_filename};
use crate::ai::request::*;
use crate::ai::spec::{
    Capability, Lifecycle, ModelConstraints, ModelSpec, ModelVariant, NativeAudio, Pricing,
    ServiceCategory, VoiceOption,
};

pub const DEFAULT_BASE_URL: &str = "https://api.venice.ai/api/v1";

const PROVIDER: &str = "venice";
const NAME: &str = "Venice";
/// Listing types fetched by [`verify`], in request order.
const LISTING_TYPES: [&str; 7] = ["text", "image", "inpaint", "video", "tts", "music", "asr"];
const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Venice accepts up to 50 `reference_image_urls`, but per-model limits are
/// not listed; stay well inside what reference-to-video models honor.
const MAX_VIDEO_REFERENCES: u32 = 4;
/// Multi-edit default when a model does not list `maxInputImages`.
const DEFAULT_EDIT_IMAGES: u32 = 3;
const TTS_MAX_CHARS: u32 = 4096;
const TTS_STYLE_MAX_CHARS: usize = 500;

/// Researched baseline catalog: a trimmed `/models` snapshot (2026-12-12),
/// parsed exactly like a live listing.
pub fn catalog() -> Vec<ModelSpec> {
    let entries: Vec<Value> = BASELINE
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    specs_from_listing(&entries, "catalog")
}

// ---------------------------------------------------------------------------
// Listing → ModelSpec
// ---------------------------------------------------------------------------

/// Builds specs from `/models` entries (each carrying `id`, `type`,
/// `model_spec`). Offline and end-to-end-encrypted models are skipped (E2EE
/// models need client-side encryption the studio does not do).
fn specs_from_listing(entries: &[Value], source: &str) -> Vec<ModelSpec> {
    let usable: Vec<&Value> = entries
        .iter()
        .filter(|m| {
            let id = m["id"].as_str().unwrap_or("");
            !id.is_empty()
                && !id.starts_with("e2ee-")
                && m["model_spec"]["offline"].as_bool() != Some(true)
        })
        .collect();
    let of_type = |t: &str| -> Vec<&Value> {
        usable
            .iter()
            .copied()
            .filter(|m| m["type"].as_str() == Some(t))
            .collect()
    };
    let edits: BTreeMap<&str, &Value> = of_type("inpaint")
        .into_iter()
        .filter_map(|m| Some((m["id"].as_str()?, m)))
        .collect();

    let mut out = Vec::new();
    out.extend(of_type("text").into_iter().filter_map(text_spec));
    out.extend(
        of_type("image")
            .into_iter()
            .filter_map(|m| image_spec(m, &edits)),
    );
    out.extend(video_specs(&of_type("video")));
    out.extend(of_type("tts").into_iter().filter_map(tts_spec));
    out.extend(of_type("music").into_iter().filter_map(audio_spec));
    out.extend(of_type("asr").into_iter().filter_map(asr_spec));
    for s in &mut out {
        s.source = source.to_string();
    }
    out
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn aspect_list(v: &Value) -> Vec<String> {
    str_list(v)
        .into_iter()
        .filter(|a| a.contains(':'))
        .collect()
}

fn lifecycle_of(s: &Value) -> Lifecycle {
    let dep = &s["deprecation"];
    if dep.is_object() {
        let date = dep["removesAt"]
            .as_str()
            .or_else(|| dep["date"].as_str())
            .map(|d| d.chars().take(10).collect());
        Lifecycle::Deprecated { retires_at: date }
    } else if s["betaModel"].as_bool() == Some(true) {
        Lifecycle::Preview
    } else {
        Lifecycle::Active
    }
}

fn name_of(m: &Value, id: &str) -> String {
    m["model_spec"]["name"]
        .as_str()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(id)
        .to_string()
}

fn trait_note(s: &Value) -> Option<&'static str> {
    let traits = str_list(&s["traits"]);
    let has = |t: &str| traits.iter().any(|x| x == t);
    if has("most_intelligent") {
        Some("Venice's most capable model.")
    } else if has("default_reasoning") {
        Some("Venice's default reasoning model.")
    } else if has("default_vision") {
        Some("Venice's default vision model.")
    } else if has("default") {
        Some("Venice's default model.")
    } else if has("fastest") {
        Some("Venice's fastest model.")
    } else {
        None
    }
}

fn text_spec(m: &Value) -> Option<ModelSpec> {
    let id = m["id"].as_str()?;
    let s = &m["model_spec"];
    let c = &s["capabilities"];
    let mut caps = vec![Capability::TextWrite];
    let structured = c["supportsResponseSchema"].as_bool() == Some(true);
    let vision = c["supportsVision"].as_bool() == Some(true);
    if structured {
        caps.push(Capability::TextStructured);
    }
    if vision {
        caps.push(Capability::VisionImage);
    }
    let pricing = match (
        s.pointer("/pricing/input/usd").and_then(Value::as_f64),
        s.pointer("/pricing/output/usd").and_then(Value::as_f64),
    ) {
        (Some(input_usd), Some(output_usd)) => Pricing::PerMillionTokens {
            input_usd,
            output_usd,
        },
        _ => Pricing::Unknown,
    };
    let what = match (structured, vision) {
        (true, true) => "Writing, structured notes and image review.",
        (true, false) => "Writing and structured notes.",
        (false, true) => "Writing and image review.",
        (false, false) => "Writing only.",
    };
    let note = match trait_note(s) {
        Some(t) => format!("{t} {what}"),
        None => what.to_string(),
    };
    Some(ModelSpec {
        capabilities: caps,
        pricing,
        lifecycle: lifecycle_of(s),
        note,
        ..ModelSpec::new(PROVIDER, id, &name_of(m, id))
    })
}

/// Highest listed price of one image (flat, per resolution tier or per edit).
fn image_price(s: &Value) -> Option<f64> {
    let p = &s["pricing"];
    let mut best: Option<f64> = None;
    let mut take = |v: Option<f64>| {
        if let Some(v) = v {
            best = Some(best.map_or(v, |b: f64| b.max(v)));
        }
    };
    take(p.pointer("/generation/usd").and_then(Value::as_f64));
    take(p.pointer("/inpaint/usd").and_then(Value::as_f64));
    if let Some(tiers) = p["resolutions"].as_object() {
        for t in tiers.values() {
            take(t["usd"].as_f64());
        }
    }
    best
}

fn image_spec(m: &Value, edits: &BTreeMap<&str, &Value>) -> Option<ModelSpec> {
    let id = m["id"].as_str()?;
    let s = &m["model_spec"];
    let c = &s["constraints"];
    let mut caps = vec![Capability::ImageGenerate];
    let mut variants = Vec::new();
    let mut max_refs = 0;
    let mut price = image_price(s);
    let edit_id = format!("{id}-edit");
    if let Some(edit) = edits.get(edit_id.as_str()) {
        caps.push(Capability::ImageReference);
        variants.push(ModelVariant {
            capability: Capability::ImageReference,
            model_id: edit_id.clone(),
        });
        max_refs = edit["model_spec"]["constraints"]["maxInputImages"]
            .as_u64()
            .map_or(DEFAULT_EDIT_IMAGES, |n| n as u32);
        // Budget for the dearer of the two endpoints.
        if let Some(e) = image_price(&edit["model_spec"]) {
            price = Some(price.map_or(e, |p| p.max(e)));
        }
    }
    let note = format!(
        "{}{}",
        trait_note(s).map(|t| format!("{t} ")).unwrap_or_default(),
        if max_refs > 0 {
            "Stills, and stills that keep cast and locations consistent from references."
        } else {
            "Stills from text."
        }
    );
    Some(ModelSpec {
        capabilities: caps,
        constraints: ModelConstraints {
            aspect_ratios: aspect_list(&c["aspectRatios"]),
            resolutions: str_list(&c["resolutions"]),
            max_reference_images: max_refs,
            max_input_chars: c["promptCharacterLimit"].as_u64().map(|n| n as u32),
            ..ModelConstraints::default()
        },
        pricing: price.map_or(Pricing::Unknown, |usd| Pricing::PerImage { usd }),
        lifecycle: lifecycle_of(s),
        variants,
        note,
        ..ModelSpec::new(PROVIDER, id, &name_of(m, id))
    })
}

/// Splits a Venice video id into (family id, input-shape capability).
/// `seedance-2-0-image-to-video-basic` → (`seedance-2-0`, `VideoImage`).
fn video_shape(id: &str) -> Option<(String, Capability)> {
    const SHAPES: [(&str, Capability); 4] = [
        ("-first-last-frame-to-video", Capability::VideoFirstLast),
        ("-reference-to-video", Capability::VideoReference),
        ("-image-to-video", Capability::VideoImage),
        ("-text-to-video", Capability::VideoText),
    ];
    SHAPES.iter().find_map(|(marker, cap)| {
        let pos = id.find(marker)?;
        let prefix = &id[..pos];
        let suffix = id[pos + marker.len()..].trim_start_matches('-');
        let family = if suffix.is_empty() || suffix == "basic" || suffix == "private" {
            prefix.to_string()
        } else {
            format!("{prefix}-{suffix}")
        };
        (!prefix.is_empty()).then_some((family, *cap))
    })
}

fn parse_seconds(raw: &str) -> Option<f32> {
    raw.trim()
        .trim_end_matches(['s', 'S'])
        .parse::<f32>()
        .ok()
        .filter(|s| *s > 0.0)
}

fn video_specs(entries: &[&Value]) -> Vec<ModelSpec> {
    // Families in listing order; first id wins per input shape.
    let mut order: Vec<String> = Vec::new();
    let mut families: BTreeMap<String, Vec<(Capability, &Value)>> = BTreeMap::new();
    for m in entries {
        let Some(id) = m["id"].as_str() else { continue };
        if m["model_spec"]["constraints"]["model_type"].as_str() == Some("video") {
            continue; // video-to-video / edit / upscale
        }
        let Some((family, cap)) = video_shape(id) else {
            continue;
        };
        let members = families.entry(family.clone()).or_insert_with(|| {
            order.push(family.clone());
            Vec::new()
        });
        if !members.iter().any(|(c, _)| *c == cap) {
            members.push((cap, *m));
        }
    }
    order
        .iter()
        .filter_map(|family| video_family_spec(family, &families[family]))
        .collect()
}

fn video_family_spec(family: &str, members: &[(Capability, &Value)]) -> Option<ModelSpec> {
    let find = |cap: Capability| members.iter().find(|(c, _)| *c == cap).map(|(_, m)| *m);
    // Text-to-video or image-to-video is required for the dispatcher to route.
    let primary = find(Capability::VideoText).or_else(|| find(Capability::VideoImage))?;
    let ps = &primary["model_spec"];
    let pc = &ps["constraints"];
    let native_audio = match (
        pc["audio"].as_bool() == Some(true),
        pc["audio_configurable"].as_bool() == Some(true),
    ) {
        (true, true) => NativeAudio::Optional,
        (true, false) => NativeAudio::Always,
        _ => NativeAudio::None,
    };
    let mut caps: Vec<Capability> = members.iter().map(|(c, _)| *c).collect();
    caps.sort();
    if native_audio != NativeAudio::None {
        caps.push(Capability::VideoNativeAudio);
    }
    let aspect_ratios = [
        Capability::VideoText,
        Capability::VideoReference,
        Capability::VideoImage,
    ]
    .into_iter()
    .filter_map(find)
    .map(|m| aspect_list(&m["model_spec"]["constraints"]["aspect_ratios"]))
    .find(|a| !a.is_empty())
    .unwrap_or_default();
    let has_refs = caps.contains(&Capability::VideoReference);
    let mut inputs = Vec::new();
    if caps.contains(&Capability::VideoText) {
        inputs.push("text");
    }
    if caps.contains(&Capability::VideoImage) {
        inputs.push("a start frame");
    }
    if caps.contains(&Capability::VideoFirstLast) {
        inputs.push("first and last frames");
    }
    if has_refs {
        inputs.push("cast references");
    }
    let sound = match native_audio {
        NativeAudio::Optional => " Sound on request.",
        NativeAudio::Always => " Always generates sound.",
        NativeAudio::None => " Silent.",
    };
    let display = name_of(primary, family)
        .trim_end_matches(" R2V")
        .to_string();
    Some(ModelSpec {
        capabilities: caps,
        native_audio,
        constraints: ModelConstraints {
            durations_s: str_list(&pc["durations"])
                .iter()
                .filter_map(|d| parse_seconds(d))
                .collect(),
            aspect_ratios,
            resolutions: str_list(&pc["resolutions"]),
            max_reference_images: if has_refs { MAX_VIDEO_REFERENCES } else { 0 },
            ..ModelConstraints::default()
        },
        pricing: Pricing::Quote,
        lifecycle: lifecycle_of(ps),
        variants: members
            .iter()
            .map(|(c, m)| ModelVariant {
                capability: *c,
                model_id: m["id"].as_str().unwrap_or(family).to_string(),
            })
            .collect(),
        note: format!("Video from {}.{sound}", inputs.join(", ")),
        ..ModelSpec::new(PROVIDER, family, &display)
    })
}

/// Kokoro voice ids encode language and gender (`af_bella` = American
/// English, female).
fn voice_option(id: &str) -> VoiceOption {
    let (prefix, name) = id.split_once('_').unwrap_or(("", id));
    let mut chars = prefix.chars();
    let lang = match chars.next() {
        Some('a') => "American English",
        Some('b') => "British English",
        Some('e') => "Spanish",
        Some('f') => "French",
        Some('h') => "Hindi",
        Some('i') => "Italian",
        Some('j') => "Japanese",
        Some('p') => "Brazilian Portuguese",
        Some('z') => "Mandarin",
        _ => "",
    };
    let gender = match chars.next() {
        Some('f') => "female",
        Some('m') => "male",
        _ => "",
    };
    let description = if prefix.len() == 2 && !lang.is_empty() && !gender.is_empty() {
        format!("{lang}, {gender}")
    } else {
        String::new()
    };
    let mut label: String = name.to_string();
    if let Some(first) = label.get(..1) {
        label = format!("{}{}", first.to_uppercase(), &label[1..]);
    }
    VoiceOption {
        id: id.to_string(),
        label,
        description,
    }
}

/// Venice documents the TTS `prompt` (style) field for Qwen 3 TTS only.
fn tts_supports_style(id: &str) -> bool {
    id.starts_with("tts-qwen3")
}

fn tts_spec(m: &Value) -> Option<ModelSpec> {
    let id = m["id"].as_str()?;
    let s = &m["model_spec"];
    let mut caps = vec![Capability::Speech];
    if tts_supports_style(id) {
        caps.push(Capability::SpeechStyle);
    }
    let voices: Vec<VoiceOption> = str_list(&s["voices"])
        .iter()
        .map(|v| voice_option(v))
        .collect();
    let n = voices.len();
    Some(ModelSpec {
        capabilities: caps,
        constraints: ModelConstraints {
            max_input_chars: Some(TTS_MAX_CHARS),
            voices,
            ..ModelConstraints::default()
        },
        pricing: s
            .pointer("/pricing/input/usd")
            .and_then(Value::as_f64)
            .map_or(Pricing::Unknown, |usd| Pricing::PerMillionChars { usd }),
        // Venice marks its speech endpoint beta.
        lifecycle: match lifecycle_of(s) {
            Lifecycle::Active => Lifecycle::Preview,
            other => other,
        },
        note: format!("Dialogue in {n} voices."),
        ..ModelSpec::new(PROVIDER, id, &name_of(m, id))
    })
}

/// Classifies a `type=music` entry: music, sound effects, or neither
/// (speech-like entries that belong to other endpoints).
fn audio_kind(id: &str, s: &Value) -> Option<Capability> {
    if id.contains("tts") || s.get("default_voice").is_some() || s.get("voice_changer").is_some() {
        None
    } else if id.contains("sound-effects") || id.contains("text-to-audio") {
        Some(Capability::Sfx)
    } else {
        Some(Capability::Music)
    }
}

fn audio_pricing(s: &Value) -> Pricing {
    let p = &s["pricing"];
    if let Some(usd) = p.pointer("/per_second/usd").and_then(Value::as_f64) {
        return Pricing::PerSecond { usd };
    }
    if let Some(buckets) = p["durations"].as_object() {
        // Duration buckets ($0.69 up to 60 s …): budget at the steepest rate.
        let rate = buckets
            .values()
            .filter_map(|b| Some(b["usd"].as_f64()? / b["max_seconds"].as_f64()?.max(1.0)))
            .fold(0.0_f64, f64::max);
        if rate > 0.0 {
            return Pricing::PerSecond { usd: rate };
        }
    }
    if let Some(usd) = p.pointer("/generation/usd").and_then(Value::as_f64) {
        return Pricing::PerItem { usd };
    }
    Pricing::Unknown
}

fn audio_spec(m: &Value) -> Option<ModelSpec> {
    let id = m["id"].as_str()?;
    let s = &m["model_spec"];
    let cap = audio_kind(id, s)?;
    let note = match cap {
        Capability::Sfx => "Sound effects from a description.",
        _ if supports_force_instrumental(id) => "Score cues, instrumental or with vocals.",
        _ => "Score cues from a description.",
    };
    Some(ModelSpec {
        capabilities: vec![cap],
        constraints: ModelConstraints {
            durations_s: s["duration_options"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|d| d.as_f64().map(|d| d as f32))
                        .collect()
                })
                .unwrap_or_default(),
            min_duration_s: s["min_duration"].as_f64().map(|d| d as f32),
            max_duration_s: s["max_duration"].as_f64().map(|d| d as f32),
            ..ModelConstraints::default()
        },
        pricing: audio_pricing(s),
        lifecycle: lifecycle_of(s),
        note: note.to_string(),
        ..ModelSpec::new(PROVIDER, id, &name_of(m, id))
    })
}

/// `supports_force_instrumental` per the 2026-12 listing (ModelSpec has no
/// slot for it, so it is keyed by id family).
fn supports_force_instrumental(id: &str) -> bool {
    id.starts_with("elevenlabs-music") || id == "minimax-music-v25" || id == "minimax-music-v26"
}

/// `supports_lyrics` per the 2026-12 listing.
fn supports_lyrics(id: &str) -> bool {
    id.starts_with("minimax-music") || id.starts_with("ace-step")
}

fn asr_spec(m: &Value) -> Option<ModelSpec> {
    let id = m["id"].as_str()?;
    let s = &m["model_spec"];
    Some(ModelSpec {
        capabilities: vec![Capability::Transcribe],
        pricing: s
            .pointer("/pricing/per_audio_second/usd")
            .and_then(Value::as_f64)
            .map_or(Pricing::Unknown, |usd| Pricing::PerSecond { usd }),
        lifecycle: lifecycle_of(s),
        note: "Speech to text; word timings when the model returns them.".to_string(),
        ..ModelSpec::new(PROVIDER, id, &name_of(m, id))
    })
}

// ---------------------------------------------------------------------------
// Shared call plumbing
// ---------------------------------------------------------------------------

fn authed(
    ctx: &ProviderCtx,
    req: reqwest::RequestBuilder,
) -> Result<reqwest::RequestBuilder, CoreError> {
    Ok(req.bearer_auth(ctx.require_key(NAME)?))
}

fn upstream(msg: impl Into<String>) -> CoreError {
    ProviderFailure::new(ProviderFailureKind::Upstream, msg).into()
}

/// Recovers the classified failure from an error produced by `http::send`.
fn failure_of(err: &CoreError) -> Option<ProviderFailure> {
    let text = err.to_string();
    let kind = failure_kind_of(&text)?;
    let message = text.split_once("] ").map_or(text.as_str(), |(_, m)| m);
    Some(ProviderFailure::new(kind, message))
}

/// Media bytes from a binary response, with a fallback type when the server
/// sent none or a generic one.
fn media_from(raw: RawResponse, model: &str, fallback_mime: &str) -> MediaOutput {
    let ct = raw
        .content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let mime = if ct.is_empty() || ct == "application/octet-stream" || ext_for_mime(&ct) == "bin" {
        fallback_mime.to_string()
    } else {
        ct
    };
    MediaOutput {
        bytes: raw.bytes,
        ext: ext_for_mime(&mime).to_string(),
        mime_type: mime,
        model: model.to_string(),
        cost_usd: None,
    }
}

/// Error for a JSON body where media was expected.
fn expected_media(raw: &RawResponse, what: &str) -> CoreError {
    let msg = crate::ai::http::extract_error_message(&raw.bytes);
    upstream(format!("Venice returned JSON instead of {what}: {msg}"))
}

fn join_prompt(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ---------------------------------------------------------------------------
// Verify
// ---------------------------------------------------------------------------

fn not_ok(message: String, failure: Option<ProviderFailureKind>) -> VerifyResult {
    VerifyResult {
        ok: false,
        message,
        models: Vec::new(),
        failure,
    }
}

/// Which listing a spec came from (for falling back to the baseline).
fn listing_type_of(spec: &ModelSpec) -> &'static str {
    if spec.has(Capability::Speech) {
        "tts"
    } else if spec.has(Capability::Transcribe) {
        "asr"
    } else if spec.has(Capability::Music) || spec.has(Capability::Sfx) {
        "music"
    } else {
        match spec.categories().first() {
            Some(ServiceCategory::Image) => "image",
            Some(ServiceCategory::Video) => "video",
            _ => "text",
        }
    }
}

/// Summarizes `/api_keys/rate_limits` `data` (works with ordinary inference
/// keys; `/billing/balance` needs an admin key, verified live 2026-12).
fn balance_note(d: &Value) -> String {
    let b = &d["balances"];
    let mut parts = Vec::new();
    if let Some(usd) = b["USD"].as_f64() {
        parts.push(format!("${usd:.2}"));
    }
    if let Some(diem) = b["DIEM"].as_f64().filter(|v| *v != 0.0) {
        parts.push(format!("{diem:.2} DIEM"));
    }
    if let Some(credits) = b["BUNDLED_CREDITS"].as_f64().filter(|v| *v != 0.0) {
        parts.push(format!("{credits:.2} bundled credits"));
    }
    let mut out = String::new();
    if !parts.is_empty() {
        out.push_str(&format!(" Balance: {}.", parts.join(", ")));
    }
    let usd = b["USD"].as_f64().unwrap_or(0.0);
    let diem = b["DIEM"].as_f64().unwrap_or(0.0);
    if d["accessPermitted"].as_bool() == Some(false) || (b.is_object() && usd <= 0.0 && diem <= 0.0)
    {
        out.push_str(" Add credit or stake DIEM before generating paid media.");
    }
    out
}

pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    if ctx.require_key(NAME).is_err() {
        return Ok(not_ok(
            "No Venice API key is connected.".into(),
            Some(ProviderFailureKind::Auth),
        ));
    }
    // `/models` is public, so an authenticated call must prove the key.
    // `/api_keys/rate_limits` accepts ordinary inference keys (the billing
    // endpoints require admin keys) and reports access and balances.
    let limits = match send_json(
        ctx,
        authed(ctx, ctx.http.get(ctx.url("api_keys/rate_limits")))?,
    )
    .await
    {
        Ok(v) => Some(v),
        Err(e) => match failure_of(&e) {
            Some(f) if f.kind == ProviderFailureKind::Auth => {
                return Ok(not_ok(
                    format!(
                        "Venice rejected this API key. Check it in Venice settings → API. ({})",
                        ctx.redact(&f.message)
                    ),
                    Some(ProviderFailureKind::Auth),
                ));
            }
            _ => None, // best-effort; the listing below still has to work
        },
    };
    let balance = limits.as_ref().map(|v| v["data"].clone());

    let mut entries = Vec::new();
    let mut failed_types = Vec::new();
    for t in LISTING_TYPES {
        // `t` is one of our fixed listing types, so it needs no URL escaping.
        let req = authed(ctx, ctx.http.get(ctx.url(&format!("models?type={t}"))))?;
        match send_json(ctx, req).await {
            Ok(body) => {
                for m in body["data"].as_array().into_iter().flatten() {
                    let mut m = m.clone();
                    m["type"] = json!(t);
                    entries.push(m);
                }
            }
            Err(e) if t == "text" => {
                let f = failure_of(&e);
                return Ok(not_ok(
                    format!(
                        "Could not list Venice models: {}",
                        ctx.redact(&f.as_ref().map_or(e.to_string(), |f| f.message.clone()))
                    ),
                    f.map(|f| f.kind).or(Some(ProviderFailureKind::Network)),
                ));
            }
            Err(_) => failed_types.push(t),
        }
    }

    let baseline = catalog();
    let mut models = specs_from_listing(&entries, "discovered");
    for m in &mut models {
        if let Some(b) = baseline.iter().find(|b| b.model_id == m.model_id)
            && !b.note.is_empty()
        {
            m.note = b.note.clone();
        }
    }
    for b in baseline {
        if models.iter().any(|m| m.model_id == b.model_id) {
            continue;
        }
        let mut b = b;
        if failed_types.contains(&listing_type_of(&b)) {
            // Listing unavailable: keep the researched baseline.
        } else {
            b.lifecycle = Lifecycle::Retired;
            b.note = "No longer listed by Venice.".into();
        }
        models.push(b);
    }

    let count = |f: &dyn Fn(&ModelSpec) -> bool| {
        models
            .iter()
            .filter(|m| m.lifecycle.is_callable() && f(m))
            .count()
    };
    let text = count(&|m| m.has(Capability::TextWrite));
    let image = count(&|m| m.has(Capability::ImageGenerate));
    let video = count(&|m| m.has(Capability::VideoText) || m.has(Capability::VideoImage));
    let voice = count(&|m| m.has(Capability::Speech));
    let audio = count(&|m| m.has(Capability::Music) || m.has(Capability::Sfx));
    let mut message = format!(
        "Connected to Venice: {text} writing, {image} image, {video} video, {voice} voice and {audio} music/sound models."
    );
    if let Some(b) = &balance {
        message.push_str(&balance_note(b));
    }
    if !failed_types.is_empty() {
        message.push_str(&format!(
            " Could not refresh: {}; using the researched list.",
            failed_types.join(", ")
        ));
    }
    Ok(VerifyResult {
        ok: text > 0,
        message: ctx.redact(&message),
        models,
        failure: None,
    })
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

pub async fn text(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let mut messages = Vec::new();
    if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        messages.push(json!({"role": "system", "content": sys}));
    }
    if req.images.is_empty() {
        messages.push(json!({"role": "user", "content": req.prompt}));
    } else {
        let mut content = vec![json!({"type": "text", "text": req.prompt})];
        content.extend(
            req.images
                .iter()
                .map(|i| json!({"type": "image_url", "image_url": {"url": i.data_url()}})),
        );
        messages.push(json!({"role": "user", "content": content}));
    }
    let mut body = json!({
        "model": spec.model_id,
        "messages": messages,
        "stream": false,
        "venice_parameters": {
            "include_venice_system_prompt": false,
            "enable_web_search": "off",
            "strip_thinking_response": true
        }
    });
    if req.max_output_tokens > 0 {
        body["max_tokens"] = json!(req.max_output_tokens);
    }
    if let Some(schema) = &req.json_schema {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {"name": "output", "strict": true, "schema": schema}
        });
    }
    let resp = send_json(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("chat/completions")).json(&body))?,
    )
    .await?;
    let text = resp
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| {
            let reason = resp
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .unwrap_or("none");
            upstream(format!(
                "Venice returned no text (finish reason: {reason})."
            ))
        })?
        .to_string();
    let tokens = |p: &str| resp.pointer(p).and_then(Value::as_u64).unwrap_or(0) as u32;
    Ok(TextOutput {
        text,
        model: resp["model"].as_str().unwrap_or(&spec.model_id).to_string(),
        usage: Usage {
            input_tokens: tokens("/usage/prompt_tokens"),
            output_tokens: tokens("/usage/completion_tokens"),
        },
        cost_usd: resp.pointer("/cost/usd").and_then(Value::as_f64),
    })
}

// ---------------------------------------------------------------------------
// Image
// ---------------------------------------------------------------------------

fn tier_px(tier: &str) -> Option<u32> {
    let t = tier.trim().to_ascii_uppercase();
    let k: f32 = t.strip_suffix('K')?.parse().ok()?;
    Some((k * 1024.0).round() as u32)
}

/// Smallest resolution tier covering the requested long edge, else the largest.
fn pick_image_tier(tiers: &[String], long_edge_px: u32) -> Option<String> {
    let want = if long_edge_px == 0 {
        1024
    } else {
        long_edge_px
    };
    let mut sized: Vec<(u32, &String)> = tiers
        .iter()
        .filter_map(|t| Some((tier_px(t)?, t)))
        .collect();
    sized.sort_by_key(|(px, _)| *px);
    sized
        .iter()
        .find(|(px, _)| *px >= want)
        .or(sized.last())
        .map(|(_, t)| (*t).clone())
}

fn parse_aspect(aspect: &str) -> (f64, f64) {
    aspect
        .split_once(':')
        .and_then(|(w, h)| Some((w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?)))
        .filter(|(w, h)| *w > 0.0 && *h > 0.0)
        .unwrap_or((16.0, 9.0))
}

/// Width/height for pixel-sized models: long edge per request (≤ 4096),
/// both sides multiples of 16 (satisfies every listed divisor).
fn pixel_size(aspect: &str, long_edge_px: u32) -> (u32, u32) {
    let long = if long_edge_px == 0 {
        1024
    } else {
        long_edge_px
    }
    .clamp(256, 4096) as f64;
    let (w, h) = parse_aspect(aspect);
    let (fw, fh) = if w >= h {
        (long, long * h / w)
    } else {
        (long * w / h, long)
    };
    let snap = |v: f64| (((v / 16.0).round() as u32) * 16).clamp(16, 4096);
    (snap(fw), snap(fh))
}

fn requested_aspect(req: &ImageRequest) -> &str {
    let a = req.aspect_ratio.trim();
    if a.is_empty() { "16:9" } else { a }
}

pub async fn image(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    if !req.references.is_empty() && spec.has(Capability::ImageReference) {
        return multi_edit(ctx, spec, req).await;
    }
    let mut body = json!({
        "model": spec.model_id,
        "prompt": req.prompt,
        "format": "png",
        "variants": 1,
        "safe_mode": false,
        "hide_watermark": true,
        "return_binary": false
    });
    if let Some(neg) = req
        .negative_prompt
        .as_deref()
        .filter(|n| !n.trim().is_empty())
    {
        body["negative_prompt"] = json!(neg);
    }
    let aspect = requested_aspect(req);
    if spec.constraints.aspect_ratios.is_empty() {
        let (w, h) = pixel_size(aspect, req.long_edge_px);
        body["width"] = json!(w);
        body["height"] = json!(h);
    } else {
        body["aspect_ratio"] = json!(spec.fit_aspect(aspect));
        if let Some(tier) = pick_image_tier(&spec.constraints.resolutions, req.long_edge_px) {
            body["resolution"] = json!(tier);
        }
    }
    let resp = send_json(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("image/generate")).json(&body))?,
    )
    .await?;
    let Some(b64) = resp.pointer("/images/0").and_then(Value::as_str) else {
        if resp["content_policy_violation_count"].as_u64().unwrap_or(0) > 0 {
            return Err(ProviderFailure::new(
                ProviderFailureKind::Safety,
                "Venice's provider declined this image under its content policy.",
            )
            .into());
        }
        return Err(upstream("Venice image response had no images."));
    };
    Ok(MediaOutput {
        bytes: crate::ai::http::decode_b64(b64)?,
        mime_type: "image/png".into(),
        ext: "png".into(),
        model: spec.model_id.clone(),
        cost_usd: None,
    })
}

/// Reference-conditioned still via `/image/multi-edit` (binary response).
/// The first image is the edit base; the legend tells the model what each
/// reference is so it composes a new shot rather than retouching image 1.
async fn multi_edit(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    let edit_model = spec.upstream_id_for(Capability::ImageReference).to_string();
    let max = spec.constraints.max_reference_images.max(1) as usize;
    let refs = &req.references[..req.references.len().min(max)];
    let avoid = req
        .negative_prompt
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(|n| format!("Avoid: {}.", n.trim()))
        .unwrap_or_default();
    let prompt = join_prompt(&[
        &req.prompt,
        &reference_legend(refs, 1),
        "Compose a new image using these references for identity and look.",
        &avoid,
    ]);
    let mut body = json!({
        "modelId": edit_model,
        "prompt": prompt,
        "images": refs.iter().map(ImageInput::data_url).collect::<Vec<_>>(),
        "output_format": "png",
        "safe_mode": false
    });
    if !spec.constraints.aspect_ratios.is_empty() {
        body["aspect_ratio"] = json!(spec.fit_aspect(requested_aspect(req)));
    }
    if let Some(tier) = pick_image_tier(&spec.constraints.resolutions, req.long_edge_px) {
        body["resolution"] = json!(tier);
    }
    let raw = send(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("image/multi-edit")).json(&body))?,
    )
    .await?;
    if raw.is_json() {
        return Err(expected_media(&raw, "an image"));
    }
    Ok(media_from(raw, &edit_model, "image/png"))
}

// ---------------------------------------------------------------------------
// Video
// ---------------------------------------------------------------------------

/// Vertical lines of a resolution label (`720p`, `768P`, `2k`, `4k`).
fn res_lines(r: &str) -> Option<u32> {
    let l = r.trim().to_ascii_lowercase();
    match l.as_str() {
        "4k" => Some(2160),
        "2k" => Some(1440),
        _ => l.strip_suffix('p')?.parse().ok(),
    }
}

/// Requested resolution when allowed, else the smallest ≥ 720 lines.
fn pick_video_resolution(allowed: &[String], requested: &str) -> Option<String> {
    if allowed.is_empty() {
        let r = requested.trim();
        return (!r.is_empty()).then(|| r.to_string());
    }
    if let Some(hit) = allowed
        .iter()
        .find(|a| a.eq_ignore_ascii_case(requested.trim()))
    {
        return Some(hit.clone());
    }
    let mut sized: Vec<(u32, &String)> = allowed
        .iter()
        .filter_map(|a| Some((res_lines(a)?, a)))
        .collect();
    sized.sort_by_key(|(l, _)| *l);
    sized
        .iter()
        .find(|(l, _)| *l >= 720)
        .or(sized.last())
        .map(|(_, a)| (*a).clone())
        .or_else(|| allowed.first().cloned())
}

/// Input shape, upstream id and the fields shared by quote and queue.
struct VideoPlan {
    shape: Capability,
    model: String,
    body: Value,
}

/// Picks the input shape for a take.
///
/// A shot with cast in it goes reference-to-video when the family has that
/// shape, even with a storyboard still: image-to-video carries no cast
/// references, so faces drift from the still's small figures. The still then
/// leads the references as the layout (see [`video_references`]).
fn plan_video(spec: &ModelSpec, req: &VideoRequest) -> Result<VideoPlan, CoreError> {
    plan_video_as(spec, req, true)
}

/// [`plan_video`], with reference-to-video ruled out when `references` is
/// false (see [`video`] for when it is).
fn plan_video_as(
    spec: &ModelSpec,
    req: &VideoRequest,
    references: bool,
) -> Result<VideoPlan, CoreError> {
    let can_reference = references && spec.has(Capability::VideoReference);
    let has_cast = req.references.iter().any(|r| r.role == RefRole::Character);
    let shape = if req.start_frame.is_some() {
        if req.end_frame.is_some() && spec.has(Capability::VideoFirstLast) {
            Capability::VideoFirstLast
        } else if has_cast && can_reference && req.end_frame.is_none() {
            Capability::VideoReference
        } else {
            Capability::VideoImage
        }
    } else if !req.references.is_empty() && can_reference {
        Capability::VideoReference
    } else {
        Capability::VideoText
    };
    // The dispatcher already rejects an end frame on a family without
    // `VideoFirstLast`; this also covers an end frame sent without a start
    // frame, which no Venice input shape can carry. Never drop it silently.
    if req.end_frame.is_some() && shape != Capability::VideoFirstLast {
        return Err(CoreError::InvalidInput(format!(
            "{} needs a start frame to use an end frame (first-and-last-frame video)",
            spec.display_name
        )));
    }
    let model = spec.upstream_id_for(shape).to_string();
    let seconds = spec.fit_duration(req.duration_s).round().max(1.0) as u32;
    let mut body = json!({"model": model, "duration": format!("{seconds}s")});
    if let Some(res) = pick_video_resolution(&spec.constraints.resolutions, &req.resolution) {
        body["resolution"] = json!(res);
    }
    // With a start frame the picture's shape comes from the image.
    if matches!(shape, Capability::VideoText | Capability::VideoReference)
        && !spec.constraints.aspect_ratios.is_empty()
    {
        let a = req.aspect_ratio.trim();
        body["aspect_ratio"] = json!(spec.fit_aspect(if a.is_empty() { "16:9" } else { a }));
    }
    if spec.native_audio == NativeAudio::Optional {
        body["audio"] = json!(req.audio.wants_audio());
    }
    Ok(VideoPlan { shape, model, body })
}

/// Images for a reference-to-video take, in the order sent, and the prompt
/// text that says what each is. The storyboard still (when there is one and
/// room for it beside a reference) leads as the layout. When the model takes
/// fewer images than the shot has, faces are kept before anything else.
fn video_references(spec: &ModelSpec, req: &VideoRequest) -> (Vec<ImageInput>, String) {
    let max = spec.constraints.max_reference_images.max(1) as usize;
    let layout = req.start_frame.as_ref().filter(|_| max >= 2);
    let room = max - usize::from(layout.is_some());
    let (cast, rest): (Vec<&ImageInput>, Vec<&ImageInput>) = req
        .references
        .iter()
        .partition(|r| r.role == RefRole::Character);
    let subjects: Vec<ImageInput> = cast.into_iter().chain(rest).take(room).cloned().collect();
    let mut images = Vec::with_capacity(subjects.len() + 1);
    let mut legend = String::new();
    if let Some(still) = layout {
        images.push(still.clone());
        legend.push_str(
            "Image 1 is the storyboard frame for this shot: match its composition, \
             framing and setting.",
        );
    }
    let subject_legend = reference_legend(&subjects, images.len() + 1);
    if !legend.is_empty() && !subject_legend.is_empty() {
        legend.push(' ');
    }
    legend.push_str(&subject_legend);
    images.extend(subjects);
    (images, legend)
}

pub async fn video(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Submission, CoreError> {
    let plan = plan_video(spec, req)?;
    let with_references = plan.shape == Capability::VideoReference;
    match queue_video(ctx, spec, req, plan).await {
        // A video model's moderation refuses some reference pictures (a
        // lifelike face it takes for a real person's) that it accepts as
        // the opening frame. The storyboard still already has the cast in
        // it, so the take is shot from the still alone, once, and says so.
        Err(err)
            if with_references
                && req.start_frame.is_some()
                && failure_kind_of(&err.to_string()) == Some(ProviderFailureKind::Safety) =>
        {
            let plain = plan_video_as(spec, req, false)?;
            if plain.shape != Capability::VideoImage {
                return Err(err);
            }
            match queue_video(ctx, spec, req, plain).await? {
                Submission::Pending(mut job) => {
                    job.state["note"] = json!(format!(
                        "{} refused the cast's reference pictures, so this take was shot \
                         from the storyboard frame alone. Check the faces.",
                        spec.display_name
                    ));
                    Ok(Submission::Pending(job))
                }
                done => Ok(done),
            }
        }
        other => other,
    }
}

/// Queues one take in the shape `plan` chose.
async fn queue_video(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
    plan: VideoPlan,
) -> Result<Submission, CoreError> {
    let VideoPlan {
        shape,
        model,
        mut body,
    } = plan;
    let (refs, legend) = if shape == Capability::VideoReference {
        video_references(spec, req)
    } else {
        (Vec::new(), String::new())
    };
    let sound = if spec.native_audio == NativeAudio::None {
        String::new()
    } else {
        req.audio.prompt_clause()
    };
    body["prompt"] = json!(join_prompt(&[&req.prompt, &legend, &sound]));
    if let Some(neg) = req
        .negative_prompt
        .as_deref()
        .filter(|n| !n.trim().is_empty())
    {
        body["negative_prompt"] = json!(neg);
    }
    if shape != Capability::VideoReference
        && let Some(start) = &req.start_frame
    {
        body["image_url"] = json!(start.data_url());
    }
    if shape == Capability::VideoFirstLast
        && let Some(end) = &req.end_frame
    {
        body["end_image_url"] = json!(end.data_url());
    }
    if !refs.is_empty() {
        body["reference_image_urls"] =
            json!(refs.iter().map(ImageInput::data_url).collect::<Vec<_>>());
    }
    let resp = send_json(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("video/queue")).json(&body))?,
    )
    .await?;
    let queue_id = resp["queue_id"]
        .as_str()
        .filter(|q| !q.is_empty())
        .ok_or_else(|| upstream("Venice video queue response had no queue_id."))?;
    let mut state = json!({"kind": "video", "model": resp["model"].as_str().unwrap_or(&model)});
    // Only a link on a trusted host is kept; anything else is ignored and the
    // job completes through `video/retrieve`.
    if let Some(url) = resp["download_url"]
        .as_str()
        .filter(|u| trusted_download_url(ctx, u))
    {
        state["download_url"] = json!(url);
    }
    Ok(Submission::Pending(RemoteJob {
        provider_id: PROVIDER.into(),
        model_id: spec.model_id.clone(),
        remote_id: queue_id.to_string(),
        state,
    }))
}

pub async fn quote(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Option<f64>, CoreError> {
    let plan = plan_video(spec, req)?;
    let resp = send_json(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("video/quote")).json(&plan.body))?,
    )
    .await?;
    Ok(resp["quote"].as_f64())
}

// ---------------------------------------------------------------------------
// Speech, music, sound effects
// ---------------------------------------------------------------------------

pub async fn speech(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    let spoken: Vec<&SpeechLine> = req
        .lines
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .collect();
    let Some(first) = spoken.first() else {
        return Err(CoreError::InvalidInput("speech request has no text".into()));
    };
    // One voice per request: Venice TTS has no multi-speaker mode.
    let input = spoken
        .iter()
        .map(|l| l.text.trim())
        .collect::<Vec<_>>()
        .join("\n");
    let max = spec.constraints.max_input_chars.unwrap_or(TTS_MAX_CHARS) as usize;
    if input.chars().count() > max {
        return Err(CoreError::InvalidInput(format!(
            "speech text is {} characters; {} accepts at most {max}",
            input.chars().count(),
            spec.display_name
        )));
    }
    let voice = spec.voice_for(first.voice_id.as_deref())?;
    let mut body = json!({
        "model": spec.model_id,
        "input": input,
        "speed": 1,
        "streaming": false
    });
    if let Some(v) = voice {
        body["voice"] = json!(v);
    }
    let style = first.style.trim();
    if spec.has(Capability::SpeechStyle) && !style.is_empty() {
        body["prompt"] = json!(style.chars().take(TTS_STYLE_MAX_CHARS).collect::<String>());
    }
    let raw = send(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("audio/speech")).json(&body))?,
    )
    .await?;
    if raw.is_json() {
        return Err(expected_media(&raw, "speech audio"));
    }
    Ok(Submission::Done(media_from(
        raw,
        &spec.model_id,
        "audio/mpeg",
    )))
}

/// `duration_seconds` for models whose listing exposes duration metadata.
fn audio_duration(spec: &ModelSpec, requested_s: f32) -> Option<u32> {
    let c = &spec.constraints;
    if c.durations_s.is_empty() && c.min_duration_s.is_none() && c.max_duration_s.is_none() {
        return None;
    }
    Some(spec.fit_duration(requested_s).round().max(1.0) as u32)
}

async fn queue_audio(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    body: Value,
) -> Result<Submission, CoreError> {
    let resp = send_json(
        ctx,
        authed(ctx, ctx.http.post(ctx.url("audio/queue")).json(&body))?,
    )
    .await?;
    let queue_id = resp["queue_id"]
        .as_str()
        .filter(|q| !q.is_empty())
        .ok_or_else(|| upstream("Venice audio queue response had no queue_id."))?;
    Ok(Submission::Pending(RemoteJob {
        provider_id: PROVIDER.into(),
        model_id: spec.model_id.clone(),
        remote_id: queue_id.to_string(),
        state: json!({"kind": "audio", "model": spec.model_id}),
    }))
}

pub async fn music(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &MusicRequest,
) -> Result<Submission, CoreError> {
    let id = spec.model_id.as_str();
    let mut prompt = req.prompt.trim().to_string();
    let mut body = json!({"model": id});
    if req.instrumental {
        if supports_force_instrumental(id) {
            body["force_instrumental"] = json!(true);
        } else {
            prompt.push_str("\n\nInstrumental only, no vocals.");
        }
    } else if let Some(lyrics) = req.lyrics.as_deref().filter(|l| !l.trim().is_empty()) {
        if supports_lyrics(id) {
            body["lyrics_prompt"] = json!(lyrics.trim());
        } else {
            prompt.push_str(&format!("\n\nLyrics:\n{}", lyrics.trim()));
        }
    }
    body["prompt"] = json!(prompt);
    if let Some(d) = audio_duration(spec, req.duration_s) {
        body["duration_seconds"] = json!(d);
    }
    queue_audio(ctx, spec, body).await
}

pub async fn sfx(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SfxRequest,
) -> Result<Submission, CoreError> {
    let mut body = json!({"model": spec.model_id, "prompt": req.prompt.trim()});
    if let Some(d) = audio_duration(spec, req.duration_s) {
        body["duration_seconds"] = json!(d);
    }
    queue_audio(ctx, spec, body).await
}

// ---------------------------------------------------------------------------
// Poll
// ---------------------------------------------------------------------------

/// Failures that definitely end a job, reported as [`PollResult::Failed`].
/// Every other failure is returned as `Err` and the engine decides by kind:
/// retryable kinds (rate limit, upstream, network) are polled again, while
/// non-retryable ones such as auth or billing are treated as terminal by the
/// engine (this adapter does not retry them itself).
fn ends_job(kind: ProviderFailureKind) -> bool {
    matches!(
        kind,
        ProviderFailureKind::Safety
            | ProviderFailureKind::BadRequest
            | ProviderFailureKind::ModelUnavailable
    )
}

/// Statuses (upper-cased) that mean "still working"; any other non-empty,
/// non-`COMPLETED` status ends the job.
const PENDING_STATUSES: [&str; 6] = [
    "QUEUED",
    "PROCESSING",
    "PENDING",
    "IN_PROGRESS",
    "RUNNING",
    "STARTING",
];

/// Venice's production download host suffix.
const DOWNLOAD_DOMAIN: &str = "venice.ai";

/// Whether a provider-supplied download link may be fetched (SSRF guard):
/// `https` on port 443 to `venice.ai` or a subdomain, with no credentials, or
/// the exact origin of `ctx.base_url` (which the user configured; tests point
/// it at a local mock). IP literals and other hosts are refused.
fn trusted_download_url(ctx: &ProviderCtx, raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if let Ok(base) = reqwest::Url::parse(&ctx.base_url)
        && base.host().is_some()
        && url.origin() == base.origin()
    {
        return true;
    }
    // `domain()` is `None` for IP literals.
    let Some(host) = url.domain() else {
        return false; // IP literals (including loopback / metadata) refused
    };
    let host = host.to_ascii_lowercase();
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && (host == DOWNLOAD_DOMAIN || host.ends_with(&format!(".{DOWNLOAD_DOMAIN}")))
}

pub async fn poll(ctx: &ProviderCtx, job: &RemoteJob) -> Result<PollResult, CoreError> {
    let kind = job.state["kind"].as_str().unwrap_or("video");
    let model = job.state["model"]
        .as_str()
        .unwrap_or(&job.model_id)
        .to_string();
    let (path, body, fallback_mime) = match kind {
        "video" => (
            "video/retrieve",
            json!({"queue_id": job.remote_id, "delete_media_on_completion": false}),
            "video/mp4",
        ),
        "audio" => (
            "audio/retrieve",
            json!({"queue_id": job.remote_id, "model": model, "delete_media_on_completion": false}),
            "audio/mpeg",
        ),
        other => {
            return Err(CoreError::InvalidInput(format!(
                "unknown Venice job kind: {other}"
            )));
        }
    };
    let raw = match send(ctx, authed(ctx, ctx.http.post(ctx.url(path)).json(&body))?).await {
        Ok(r) => r,
        Err(e) => {
            return match failure_of(&e) {
                Some(failure) if ends_job(failure.kind) => Ok(PollResult::Failed { failure }),
                _ => Err(e),
            };
        }
    };
    if !raw.is_json() {
        let out = media_from(raw, &model, fallback_mime);
        if kind == "audio" {
            // Best-effort cleanup of the stored media; the bytes are ours now.
            if let Ok(req) = authed(
                ctx,
                ctx.http
                    .post(ctx.url("audio/complete"))
                    .json(&json!({"queue_id": job.remote_id, "model": model})),
            ) {
                let _ = send(ctx, req).await;
            }
        }
        return Ok(PollResult::Done(out));
    }

    let v = raw.json()?;
    let status = v["status"].as_str().unwrap_or("").to_ascii_uppercase();
    if status == "COMPLETED" {
        // Links on untrusted hosts are ignored (SSRF guard), whether they come
        // from this response or were stored at submit by an older build.
        let url = [
            v["download_url"].as_str(),
            job.state["download_url"].as_str(),
        ]
        .into_iter()
        .flatten()
        .find(|u| trusted_download_url(ctx, u));
        let Some(url) = url else {
            return Ok(PollResult::Failed {
                failure: ProviderFailure::new(
                    ProviderFailureKind::Upstream,
                    "Venice reported the job complete but returned no usable media link.",
                ),
            });
        };
        // Signed download link: fetched without the API key.
        let raw = send(ctx, ctx.http.get(url)).await?;
        return Ok(PollResult::Done(media_from(raw, &model, fallback_mime)));
    }
    let error = ["/error", "/error/message", "/message", "/detail"]
        .into_iter()
        .filter_map(|p| v.pointer(p).and_then(Value::as_str))
        .map(str::trim)
        .find(|m| !m.is_empty());
    let pending = status.is_empty() || PENDING_STATUSES.contains(&status.as_str());
    if !pending || (status.is_empty() && error.is_some()) {
        let msg = error.map_or_else(
            || format!("Venice reported the job {status}."),
            str::to_string,
        );
        // Borrow the keyword rules (safety, billing…) without a status-based
        // kind; an unmatched message is a provider-side failure.
        let msg = ctx.redact(&msg);
        let kind = match ProviderFailure::from_http(400, &msg).kind {
            ProviderFailureKind::BadRequest => ProviderFailureKind::Upstream,
            k => k,
        };
        return Ok(PollResult::Failed {
            failure: ProviderFailure::new(kind, msg),
        });
    }
    let progress = match (
        v["execution_duration"].as_f64(),
        v["average_execution_time"].as_f64(),
    ) {
        (Some(done), Some(avg)) if avg > 0.0 => Some((done / avg).clamp(0.0, 0.99) as f32),
        _ => None,
    };
    Ok(PollResult::Pending {
        progress,
        retry_after: POLL_INTERVAL,
    })
}

// ---------------------------------------------------------------------------
// Transcription
// ---------------------------------------------------------------------------

/// Default Venice speech-to-text model.
pub const DEFAULT_ASR_MODEL: &str = "nvidia/parakeet-tdt-0.6b-v3";

/// Builds the `/audio/transcriptions` form: `file`, `model`,
/// `response_format=json`, `timestamps=true` and an ISO-639-1 `language`
/// hint when given. Venice rejects unknown fields, so the request's
/// vocabulary `prompt` is not sent.
fn transcribe_form(spec: &ModelSpec, req: &TranscribeRequest) -> (String, Vec<u8>) {
    let mut form = Multipart::new();
    let model = if spec.model_id.trim().is_empty() {
        DEFAULT_ASR_MODEL
    } else {
        spec.model_id.as_str()
    };
    form.text("model", model);
    form.text("response_format", "json");
    form.text("timestamps", "true");
    if let Some(lang) = req
        .language
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        let primary = lang.split(['-', '_']).next().unwrap_or(lang);
        form.text("language", &primary.to_ascii_lowercase());
    }
    form.file("file", &upload_filename(req), &req.mime_type, &req.audio);
    form.finish()
}

/// Approximates word timings from segments by splitting each segment's text
/// on whitespace and dividing its time span evenly between the words. Used
/// only when Venice returns segment but not word timestamps, so these
/// timings are estimates (accurate to the segment, not to the word).
fn words_from_segments(segments: &[TranscriptWord]) -> Vec<TranscriptWord> {
    let mut out = Vec::new();
    for seg in segments {
        let words: Vec<&str> = seg.word.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let span = (seg.end_s - seg.start_s).max(0.0);
        let step = span / words.len() as f32;
        for (i, w) in words.iter().enumerate() {
            let start = seg.start_s + step * i as f32;
            out.push(TranscriptWord {
                word: (*w).to_string(),
                start_s: start,
                end_s: if i + 1 == words.len() {
                    seg.start_s + span
                } else {
                    start + step
                },
            });
        }
    }
    out
}

/// Parses `{text, duration, timestamps?: {word: [{word,start,end}],
/// segment: [{text,start,end}], char: [...]}}`. Word timings are used as
/// given; with only segments, they are approximated (see
/// [`words_from_segments`]); with neither, `words` is empty.
fn parse_transcription(spec: &ModelSpec, resp: &Value) -> Result<TranscribeOutput, CoreError> {
    let text = resp["text"]
        .as_str()
        .ok_or_else(|| upstream("Venice transcription response had no text"))?
        .trim()
        .to_string();
    let ts = &resp["timestamps"];
    let mut words = timed_items(ts.get("word"), "word");
    if words.is_empty() {
        words = words_from_segments(&timed_items(ts.get("segment"), "text"));
    }
    Ok(TranscribeOutput {
        text,
        words,
        model: spec.model_id.clone(),
        cost_usd: per_second_cost(spec, resp["duration"].as_f64()),
    })
}

/// Speech-to-text via `POST /audio/transcriptions` (multipart). Timestamps
/// are always requested; whether word, segment or no timings come back
/// depends on the model.
pub async fn transcribe(
    ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TranscribeRequest,
) -> Result<TranscribeOutput, CoreError> {
    let (content_type, body) = transcribe_form(spec, req);
    let http = ctx
        .http
        .post(ctx.url("audio/transcriptions"))
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(body);
    let resp = send_json(ctx, authed(ctx, http)?).await?;
    parse_transcription(spec, &resp)
}

// ---------------------------------------------------------------------------
// Baseline snapshot (GET /models, 2026-12-12; trimmed to the fields used)
// ---------------------------------------------------------------------------

const BASELINE: &str = r#"
{"id":"grok-4-7","type":"text","model_spec":{"name":"Grok 4.7","pricing":{"input":{"usd":2.27,"diem":2.27},"output":{"usd":6.8,"diem":6.8}},"capabilities":{"supportsVision":true,"supportsResponseSchema":true},"traits":["most_intelligent"]}}
{"id":"kimi-k3","type":"text","model_spec":{"name":"Kimi K3","pricing":{"input":{"usd":3.75,"diem":3.75},"output":{"usd":18.75,"diem":18.75}},"capabilities":{"supportsVision":true,"supportsResponseSchema":true},"traits":["default_reasoning"]}}
{"id":"qwen-3-8-27b","type":"text","model_spec":{"name":"Qwen 3.8 27B","pricing":{"input":{"usd":0.45,"diem":0.45},"output":{"usd":3.2,"diem":3.2}},"capabilities":{"supportsVision":true,"supportsResponseSchema":true},"traits":["default_vision"],"betaModel":true}}
{"id":"claude-sonnet-5-5","type":"text","model_spec":{"name":"Claude Sonnet 5.5","pricing":{"input":{"usd":2,"diem":2},"output":{"usd":10,"diem":10}},"capabilities":{"supportsVision":true,"supportsResponseSchema":true},"traits":[]}}
{"id":"deepseek-v4-1-flash-1017","type":"text","model_spec":{"name":"DeepSeek v4.1 Flash (1017)","pricing":{"input":{"usd":0.3,"diem":0.3},"output":{"usd":1.2,"diem":1.2}},"capabilities":{"supportsVision":true,"supportsResponseSchema":true},"traits":[]}}
{"id":"z-image-turbo","type":"image","model_spec":{"name":"Z-Image Turbo","pricing":{"generation":{"usd":0.01,"diem":0.01}},"constraints":{"promptCharacterLimit":7500},"traits":["default","fastest"]}}
{"id":"flux-2-pro","type":"image","model_spec":{"name":"Flux 2 Pro","pricing":{"generation":{"usd":0.03,"diem":0.03}},"constraints":{"aspectRatios":["1:1","3:2","16:9","21:9","9:16","2:3","3:4","4:5"],"promptCharacterLimit":3000},"traits":[]}}
{"id":"seedream-v5-pro","type":"image","model_spec":{"name":"Seedream V5 Pro","pricing":{"resolutions":{"1K":{"usd":0.06,"diem":0.06},"2K":{"usd":0.11,"diem":0.11}}},"constraints":{"aspectRatios":["1:1","5:4","4:3","3:2","16:9","21:9","4:5","3:4","2:3","9:16","9:21"],"resolutions":["1K","2K"],"promptCharacterLimit":10000},"traits":[]}}
{"id":"nano-banana-pro","type":"image","model_spec":{"name":"Nano Banana Pro","pricing":{"resolutions":{"1K":{"usd":0.18,"diem":0.18},"2K":{"usd":0.23,"diem":0.23},"4K":{"usd":0.35,"diem":0.35}}},"constraints":{"aspectRatios":["1:1","5:4","4:3","3:2","16:9","21:9","4:1","8:1","4:5","3:4","2:3","9:16","1:4","1:8"],"resolutions":["1K","2K","4K"],"promptCharacterLimit":32768},"traits":[]}}
{"id":"gpt-image-2","type":"image","model_spec":{"name":"GPT Image 2","pricing":{"resolutions":{"1K":{"usd":0.27,"diem":0.27},"2K":{"usd":0.51,"diem":0.51},"4K":{"usd":0.84,"diem":0.84}}},"constraints":{"aspectRatios":["1:1","5:4","4:3","3:2","16:9","21:9","4:5","3:4","2:3","9:16","9:21"],"resolutions":["1K","2K","4K"],"promptCharacterLimit":10000},"traits":[]}}
{"id":"seedream-v5-pro-edit","type":"inpaint","model_spec":{"name":"Seedream V5 Pro","pricing":{"inpaint":{"usd":0.06,"diem":0.06},"resolutions":{"1K":{"usd":0.06,"diem":0.06},"2K":{"usd":0.11,"diem":0.11}},"inputImages":{"included":1,"additional":{"usd":0.0034500000000000004,"diem":0.0034500000000000004}}},"constraints":{"aspectRatios":["auto","1:1","5:4","4:3","3:2","16:9","21:9","4:5","3:4","2:3","9:16","9:21"],"resolutions":["1K","2K"],"maxInputImages":10,"promptCharacterLimit":10000},"traits":[]}}
{"id":"nano-banana-pro-edit","type":"inpaint","model_spec":{"name":"Nano Banana Pro","pricing":{"inpaint":{"usd":0.18,"diem":0.18},"resolutions":{"1K":{"usd":0.18,"diem":0.18},"2K":{"usd":0.23,"diem":0.23},"4K":{"usd":0.35,"diem":0.35}}},"constraints":{"aspectRatios":["auto","1:1","5:4","4:3","3:2","16:9","21:9","4:1","8:1","4:5","3:4","2:3","9:16","1:4","1:8"],"resolutions":["1K","2K","4K"],"maxInputImages":14,"promptCharacterLimit":32768},"traits":[]}}
{"id":"gpt-image-2-edit","type":"inpaint","model_spec":{"name":"GPT Image 2","pricing":{"inpaint":{"usd":0.34,"diem":0.34},"resolutions":{"1K":{"usd":0.34,"diem":0.34},"2K":{"usd":0.52,"diem":0.52},"4K":{"usd":0.84,"diem":0.84}},"inputImages":{"included":1,"additional":{"usd":0.009200000000000002,"diem":0.009200000000000002}}},"constraints":{"aspectRatios":["1:1","5:4","4:3","3:2","16:9","21:9","4:5","3:4","2:3","9:16","9:21"],"resolutions":["1K","2K","4K"],"maxInputImages":16,"promptCharacterLimit":10000},"traits":[]}}
{"id":"tts-kokoro","type":"tts","model_spec":{"name":"Kokoro Text to Speech","pricing":{"input":{"usd":3.5,"diem":3.5}},"traits":[],"voices":["af_alloy","af_aoede","af_bella","af_heart","af_jadzia","af_jessica","af_kore","af_nicole","af_nova","af_river","af_sarah","af_sky","am_adam","am_echo","am_eric","am_fenrir","am_liam","am_michael","am_onyx","am_puck","am_santa","bf_alice","bf_emma","bf_lily","bm_daniel","bm_fable","bm_george","bm_lewis","ef_dora","em_alex","em_santa","ff_siwis","hf_alpha","hf_beta","hm_omega","hm_psi","if_sara","im_nicola","jf_alpha","jf_gongitsune","jf_nezumi","jf_tebukuro","jm_kumo","pf_dora","pm_alex","pm_santa","zf_xiaobei","zf_xiaoni","zf_xiaoxiao","zf_xiaoyi","zm_yunjian","zm_yunxi","zm_yunxia","zm_yunyang"]}}
{"id":"tts-qwen3-1-7b","type":"tts","model_spec":{"name":"Qwen 3 TTS 1.7B","pricing":{"input":{"usd":112.5,"diem":112.5}},"traits":[],"voices":["Aiden","Dylan","Eric","Ono_Anna","Ryan","Serena","Sohee","Uncle_Fu","Vivian"]}}
{"id":"tts-elevenlabs-turbo-v2-5","type":"tts","model_spec":{"name":"ElevenLabs Turbo v2.5","pricing":{"input":{"usd":62.5,"diem":62.5}},"traits":[],"voices":["Alice","Aria","Bill","Brian","Callum","Charlie","Charlotte","Chris","Daniel","Eric","George","Jessica","Laura","Liam","Lily","Matilda","Rachel","River","Roger","Sarah","Will"]}}
{"id":"tts-gemini-3-1-flash","type":"tts","model_spec":{"name":"Gemini 3.1 Flash TTS","pricing":{"input":{"usd":187.5,"diem":187.5}},"traits":[],"voices":["Achernar","Achird","Algenib","Algieba","Alnilam","Aoede","Autonoe","Callirrhoe","Charon","Despina","Enceladus","Erinome","Fenrir","Gacrux","Iapetus","Kore","Laomedeia","Leda","Orus","Puck","Pulcherrima","Rasalgethi","Sadachbia","Sadaltager","Schedar","Sulafat","Umbriel","Vindemiatrix","Zephyr","Zubenelgenubi"]}}
{"id":"elevenlabs-music-v2-5","type":"music","model_spec":{"name":"ElevenLabs Music v2.5","pricing":{"durations":{"60":{"usd":0.69,"diem":0.69,"min_seconds":3,"max_seconds":60},"120":{"usd":1.38,"diem":1.38,"min_seconds":61,"max_seconds":120},"180":{"usd":2.08,"diem":2.08,"min_seconds":121,"max_seconds":180},"240":{"usd":2.76,"diem":2.76,"min_seconds":181,"max_seconds":240},"300":{"usd":3.45,"diem":3.45,"min_seconds":241,"max_seconds":300},"360":{"usd":4.15,"diem":4.15,"min_seconds":301,"max_seconds":360},"420":{"usd":4.84,"diem":4.84,"min_seconds":361,"max_seconds":420},"480":{"usd":5.52,"diem":5.52,"min_seconds":421,"max_seconds":480},"540":{"usd":6.22,"diem":6.22,"min_seconds":481,"max_seconds":540},"600":{"usd":6.9,"diem":6.9,"min_seconds":541,"max_seconds":600}}},"traits":[],"supports_force_instrumental":true,"supports_lyrics":false,"min_duration":3,"max_duration":600}}
{"id":"lyria-3-pro","type":"music","model_spec":{"name":"Lyria 3 Pro","pricing":{"generation":{"usd":0.1,"diem":0.1}},"traits":[],"supports_force_instrumental":false,"supports_lyrics":false}}
{"id":"minimax-music-v26","type":"music","model_spec":{"name":"MiniMax Music 2.6","pricing":{"generation":{"usd":0.18,"diem":0.18}},"traits":[],"supports_force_instrumental":true,"supports_lyrics":true}}
{"id":"elevenlabs-sound-effects-v2","type":"music","model_spec":{"name":"ElevenLabs Sound Effects","pricing":{"per_second":{"usd":0.0023000000000000004,"diem":0.0023000000000000004}},"traits":[],"supports_force_instrumental":false,"supports_lyrics":false,"min_duration":1,"max_duration":22}}
{"id":"mmaudio-v2-text-to-audio","type":"music","model_spec":{"name":"MMAudio V2","pricing":{"per_second":{"usd":0.0009200000000000001,"diem":0.0009200000000000001}},"traits":[],"supports_force_instrumental":false,"supports_lyrics":false,"min_duration":1,"max_duration":30}}
{"id":"seedance-2-0-text-to-video-basic","type":"video","model_spec":{"name":"Seedance 2.0","constraints":{"model_type":"text-to-video","aspect_ratios":["21:9","16:9","4:3","1:1","3:4","9:16"],"resolutions":["4k","1080p","720p","480p"],"durations":["4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"seedance-2-0-image-to-video-basic","type":"video","model_spec":{"name":"Seedance 2.0","constraints":{"model_type":"image-to-video","aspect_ratios":[],"resolutions":["4k","1080p","720p","480p"],"durations":["4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"seedance-2-0-reference-to-video-basic","type":"video","model_spec":{"name":"Seedance 2.0 R2V","constraints":{"model_type":"image-to-video","aspect_ratios":["21:9","16:9","4:3","1:1","3:4","9:16"],"resolutions":["4k","1080p","720p","480p"],"durations":["4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"seedance-2-0-fast-text-to-video-basic","type":"video","model_spec":{"name":"Seedance 2.0 Fast","constraints":{"model_type":"text-to-video","aspect_ratios":["21:9","16:9","4:3","1:1","3:4","9:16"],"resolutions":["720p","480p"],"durations":["4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"seedance-2-0-fast-image-to-video-basic","type":"video","model_spec":{"name":"Seedance 2.0 Fast","constraints":{"model_type":"image-to-video","aspect_ratios":[],"resolutions":["720p","480p"],"durations":["4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"seedance-2-0-fast-reference-to-video-basic","type":"video","model_spec":{"name":"Seedance 2.0 Fast R2V","constraints":{"model_type":"image-to-video","aspect_ratios":["21:9","16:9","4:3","1:1","3:4","9:16"],"resolutions":["720p","480p"],"durations":["4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"wan-3-0-text-to-video","type":"video","model_spec":{"name":"Wan 3.0","constraints":{"model_type":"text-to-video","aspect_ratios":["16:9","9:16","1:1","4:3","3:4"],"resolutions":["1080p","720p","480p"],"durations":["2s","5s","10s","15s","20s","25s","30s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"wan-3-0-image-to-video","type":"video","model_spec":{"name":"Wan 3.0","constraints":{"model_type":"image-to-video","aspect_ratios":["adaptive","16:9","9:16","1:1","4:3","3:4"],"resolutions":["1080p","720p","480p"],"durations":["2s","5s","10s","15s","20s","25s","30s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"wan-3-0-reference-to-video","type":"video","model_spec":{"name":"Wan 3.0 Reference","constraints":{"model_type":"image-to-video","aspect_ratios":["adaptive","16:9","9:16","1:1","4:3","3:4"],"resolutions":["1080p","720p","480p"],"durations":["2s","5s","10s","15s","20s","25s","30s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"ltx-2-5-pro-image-to-video","type":"video","model_spec":{"name":"LTX Video 2.5 Pro","constraints":{"model_type":"image-to-video","aspect_ratios":["auto","16:9","9:16"],"resolutions":["720p","1080p"],"durations":["6s","8s","10s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"ltx-2-5-pro-text-to-video","type":"video","model_spec":{"name":"LTX Video 2.5 Pro","constraints":{"model_type":"text-to-video","aspect_ratios":["16:9","9:16"],"resolutions":["720p","1080p"],"durations":["6s","8s","10s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"kling-v3-pro-text-to-video","type":"video","model_spec":{"name":"Kling V3 Pro","constraints":{"model_type":"text-to-video","aspect_ratios":["16:9","9:16","1:1"],"resolutions":[],"durations":["3s","4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"kling-v3-pro-image-to-video","type":"video","model_spec":{"name":"Kling V3 Pro","constraints":{"model_type":"image-to-video","aspect_ratios":[],"resolutions":[],"durations":["3s","4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"kling-v4-text-to-video","type":"video","model_spec":{"name":"Kling 4.0","constraints":{"model_type":"text-to-video","aspect_ratios":["16:9","9:16","1:1","21:9"],"resolutions":["720p","1080p","4k"],"durations":["3s","4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s","16s","17s","18s","19s","20s","21s","22s","23s","24s","25s","26s","27s","28s","29s","30s"],"audio":true,"audio_configurable":false},"traits":[]}}
{"id":"kling-v4-image-to-video","type":"video","model_spec":{"name":"Kling 4.0","constraints":{"model_type":"image-to-video","aspect_ratios":[],"resolutions":["720p","1080p","4k"],"durations":["3s","4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s","16s","17s","18s","19s","20s","21s","22s","23s","24s","25s","26s","27s","28s","29s","30s"],"audio":true,"audio_configurable":false},"traits":[]}}
{"id":"kling-v4-reference-to-video","type":"video","model_spec":{"name":"Kling 4.0 R2V","constraints":{"model_type":"image-to-video","aspect_ratios":["auto","16:9","9:16","1:1","21:9"],"resolutions":["720p","1080p","4k"],"durations":["3s","4s","5s","6s","7s","8s","9s","10s","11s","12s","13s","14s","15s","16s","17s","18s","19s","20s","21s","22s","23s","24s","25s","26s","27s","28s","29s","30s"],"audio":true,"audio_configurable":false},"traits":[]}}
{"id":"veo3.1-fast-text-to-video","type":"video","model_spec":{"name":"Veo 3.1 Fast","constraints":{"model_type":"text-to-video","aspect_ratios":["16:9","9:16"],"resolutions":["720p","1080p","4k"],"durations":["4s","6s","8s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"veo3.1-fast-image-to-video","type":"video","model_spec":{"name":"Veo 3.1 Fast","constraints":{"model_type":"image-to-video","aspect_ratios":[],"resolutions":["720p","1080p","4k"],"durations":["4s","6s","8s"],"audio":true,"audio_configurable":true},"traits":[]}}
{"id":"flux-3-text-to-video","type":"video","model_spec":{"name":"Flux 3","constraints":{"model_type":"text-to-video","aspect_ratios":["auto","21:9","16:9","4:3","1:1","3:4","9:16","9:21"],"resolutions":["720p","1080p","1440p","2160p"],"durations":["5s","10s","15s","20s"],"audio":true,"audio_configurable":false},"traits":[]}}
{"id":"flux-3-image-to-video","type":"video","model_spec":{"name":"Flux 3","constraints":{"model_type":"image-to-video","aspect_ratios":["auto","21:9","16:9","4:3","1:1","3:4","9:16","9:21"],"resolutions":["720p","1080p","1440p","2160p"],"durations":["5s","10s","15s","20s"],"audio":true,"audio_configurable":false},"traits":[]}}
{"id":"flux-3-first-last-frame-to-video","type":"video","model_spec":{"name":"Flux 3 First Last Frame","constraints":{"model_type":"image-to-video","aspect_ratios":["auto","21:9","16:9","4:3","1:1","3:4","9:16","9:21"],"resolutions":["720p","1080p","1440p","2160p"],"durations":["5s","10s","15s","20s"],"audio":true,"audio_configurable":false},"traits":[]}}
{"id":"nvidia/parakeet-tdt-0.6b-v3","type":"asr","model_spec":{"name":"Parakeet ASR","pricing":{"per_audio_second":{"usd":0.0001,"diem":0.0001}},"traits":[]}}
{"id":"openai/whisper-large-v3","type":"asr","model_spec":{"name":"Whisper Large V3","pricing":{"per_audio_second":{"usd":0.0001,"diem":0.0001}},"traits":[]}}
{"id":"fal-ai/wizper","type":"asr","model_spec":{"name":"Wizper (Whisper v3)","pricing":{"per_audio_second":{"usd":0.0001,"diem":0.0001}},"traits":[]}}
{"id":"elevenlabs/scribe-v2","type":"asr","model_spec":{"name":"ElevenLabs Scribe V2","pricing":{"per_audio_second":{"usd":0.000167,"diem":0.000167}},"traits":[]}}
{"id":"stt-xai-v1","type":"asr","model_spec":{"name":"xAI Speech to Text v1","pricing":{"per_audio_second":{"usd":0.00003148,"diem":0.00003148}},"traits":[]}}
"#;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ai::mock::{MockProvider, MockRoute};

    const KEY: &str = "vn-test-key-123456";

    fn ctx(base: &str) -> ProviderCtx {
        ProviderCtx {
            provider_id: "venice".into(),
            base_url: format!("{base}/api/v1"),
            api_key: Some(KEY.into()),
            http: reqwest::Client::new(),
        }
    }

    fn spec(id: &str) -> ModelSpec {
        catalog()
            .into_iter()
            .find(|m| m.model_id == id)
            .unwrap_or_else(|| panic!("{id} not in catalog"))
    }

    fn img(role: RefRole, label: &str) -> ImageInput {
        ImageInput {
            mime_type: "image/png".into(),
            bytes: Arc::new(vec![1, 2, 3]),
            role,
            label: label.into(),
        }
    }

    fn kind_of(e: &CoreError) -> Option<ProviderFailureKind> {
        failure_kind_of(&e.to_string())
    }

    fn assert_bearer_only(mock: &MockProvider) {
        for r in mock.requests() {
            assert!(!r.query.contains(KEY), "key leaked into URL {}", r.path);
            if !r.path.starts_with("/dl/") {
                assert_eq!(r.header("authorization"), Some(&*format!("Bearer {KEY}")));
            }
        }
    }

    #[test]
    fn catalog_maps_listing_to_capabilities() {
        let all = catalog();
        assert!(
            all.iter()
                .all(|m| m.provider_id == "venice" && m.source == "catalog")
        );

        let grok = spec("grok-4-7");
        assert!(grok.has(Capability::TextStructured) && grok.has(Capability::VisionImage));
        assert_eq!(
            grok.pricing,
            Pricing::PerMillionTokens {
                input_usd: 2.27,
                output_usd: 6.8
            }
        );
        assert!(grok.note.contains("most capable"), "{}", grok.note);

        let nano = spec("nano-banana-pro");
        assert!(nano.has(Capability::ImageReference));
        assert_eq!(
            nano.upstream_id_for(Capability::ImageReference),
            "nano-banana-pro-edit"
        );
        assert_eq!(nano.constraints.max_reference_images, 14);
        assert_eq!(nano.pricing, Pricing::PerImage { usd: 0.35 });
        let z = spec("z-image-turbo");
        assert!(!z.has(Capability::ImageReference));
        assert!(z.constraints.aspect_ratios.is_empty());
        assert!(!spec("flux-2-pro").has(Capability::ImageReference));

        let sd = spec("seedance-2-0");
        assert_eq!(sd.variants.len(), 3);
        assert_eq!(
            sd.upstream_id_for(Capability::VideoImage),
            "seedance-2-0-image-to-video-basic"
        );
        assert_eq!(
            sd.upstream_id_for(Capability::VideoReference),
            "seedance-2-0-reference-to-video-basic"
        );
        assert_eq!(sd.native_audio, NativeAudio::Optional);
        assert!(sd.has(Capability::VideoNativeAudio) && !sd.has(Capability::VideoLipSync));
        assert_eq!(sd.fit_duration(4.5), 5.0);
        assert!(sd.constraints.aspect_ratios.contains(&"16:9".to_string()));
        assert_eq!(sd.pricing, Pricing::Quote);
        assert!(all.iter().any(|m| m.model_id == "seedance-2-0-fast"));

        let flux = spec("flux-3");
        assert!(flux.has(Capability::VideoFirstLast));
        assert_eq!(flux.native_audio, NativeAudio::Always);
        assert!(!flux.constraints.aspect_ratios.contains(&"auto".to_string()));
        assert!(!spec("kling-v3-pro").has(Capability::VideoReference));

        let kokoro = spec("tts-kokoro");
        assert!(kokoro.has(Capability::Speech) && !kokoro.has(Capability::SpeechStyle));
        assert_eq!(kokoro.constraints.voices.len(), 54);
        let bella = kokoro
            .constraints
            .voices
            .iter()
            .find(|v| v.id == "af_bella")
            .unwrap();
        assert_eq!(bella.label, "Bella");
        assert_eq!(bella.description, "American English, female");
        assert_eq!(kokoro.pricing, Pricing::PerMillionChars { usd: 3.5 });
        assert!(spec("tts-qwen3-1-7b").has(Capability::SpeechStyle));

        let music = spec("elevenlabs-music-v2-5");
        assert!(music.has(Capability::Music));
        match music.pricing {
            // Steepest bucket rate: $2.08 / 180 s.
            Pricing::PerSecond { usd } => assert!((usd - 2.08 / 180.0).abs() < 1e-9, "{usd}"),
            ref p => panic!("{p:?}"),
        }
        assert_eq!(music.constraints.max_duration_s, Some(600.0));
        assert_eq!(spec("lyria-3-pro").pricing, Pricing::PerItem { usd: 0.1 });
        let sfx = spec("elevenlabs-sound-effects-v2");
        assert!(sfx.has(Capability::Sfx) && !sfx.has(Capability::Music));
        assert!(spec("mmaudio-v2-text-to-audio").has(Capability::Sfx));

        let asr: Vec<&str> = all
            .iter()
            .filter(|m| m.has(Capability::Transcribe))
            .map(|m| m.model_id.as_str())
            .collect();
        assert_eq!(asr.len(), 5);
        assert_eq!(asr[0], DEFAULT_ASR_MODEL);
        assert_eq!(
            spec(DEFAULT_ASR_MODEL).pricing,
            Pricing::PerSecond { usd: 0.0001 }
        );
        assert_eq!(listing_type_of(&spec("stt-xai-v1")), "asr");
    }

    #[test]
    fn splits_video_ids_into_families() {
        assert_eq!(
            video_shape("seedance-2-0-reference-to-video-basic"),
            Some(("seedance-2-0".into(), Capability::VideoReference))
        );
        assert_eq!(
            video_shape("grok-imagine-1-5-text-to-video-private"),
            Some(("grok-imagine-1-5".into(), Capability::VideoText))
        );
        assert_eq!(
            video_shape("flux-3-first-last-frame-to-video"),
            Some(("flux-3".into(), Capability::VideoFirstLast))
        );
        assert_eq!(video_shape("runway-gen4-5"), None);
        assert_eq!(
            pick_video_resolution(&["480P".into(), "768P".into(), "1080P".into()], ""),
            Some("768P".into())
        );
        assert_eq!(
            pick_video_resolution(&["4k".into(), "1080p".into(), "720p".into()], "1080P"),
            Some("1080p".into())
        );
        assert_eq!(
            pick_image_tier(&["1K".into(), "2K".into(), "4K".into()], 1920),
            Some("2K".into())
        );
        assert_eq!(pixel_size("16:9", 1024), (1024, 576));
        assert_eq!(pixel_size("9:16", 0), (576, 1024));
    }

    fn listing(models: Value) -> MockRoute {
        MockRoute::json("GET", "/api/v1/models", 200, json!({"data": models})).times(1)
    }

    #[tokio::test]
    async fn verify_discovers_models_and_reports_balance() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "GET",
                "/api/v1/api_keys/rate_limits",
                200,
                json!({"data": {"accessPermitted": true, "apiTier": {"id": "paid", "isCharged": true},
                       "balances": {"USD": 25.0, "DIEM": 90.5, "BUNDLED_CREDITS": 0}}}),
            ),
            listing(json!([
                {"id": "grok-4-7", "type": "text", "model_spec": {"name": "Grok 4.7",
                  "capabilities": {"supportsResponseSchema": true, "supportsVision": false},
                  "pricing": {"input": {"usd": 2.0}, "output": {"usd": 6.0}}}},
                {"id": "old-model", "type": "text", "model_spec": {"name": "Old",
                  "deprecation": {"date": "2027-01-14T00:00:00.000Z"}}},
                {"id": "e2ee-secret", "type": "text", "model_spec": {}},
                {"id": "gone", "type": "text", "model_spec": {"offline": true}}
            ])),
            listing(
                json!([{"id": "nano-banana-pro", "type": "image", "model_spec": {
                "constraints": {"aspectRatios": ["1:1", "16:9"], "resolutions": ["1K", "2K"]},
                "pricing": {"resolutions": {"1K": {"usd": 0.18}, "2K": {"usd": 0.23}}}}}]),
            ),
            listing(
                json!([{"id": "nano-banana-pro-edit", "type": "inpaint", "model_spec": {
                "constraints": {"maxInputImages": 6}}}]),
            ),
            listing(json!([
                {"id": "wan-9-text-to-video", "type": "video", "model_spec": {"name": "Wan 9",
                  "constraints": {"model_type": "text-to-video", "aspect_ratios": ["16:9"],
                    "resolutions": ["720p"], "durations": ["5s", "10s"],
                    "audio": true, "audio_configurable": true}}},
                {"id": "wan-9-image-to-video", "type": "video", "model_spec": {"name": "Wan 9",
                  "constraints": {"model_type": "image-to-video", "aspect_ratios": [],
                    "resolutions": ["720p"], "durations": ["5s", "10s"],
                    "audio": true, "audio_configurable": true}}},
                {"id": "wan-9-video-to-video", "type": "video", "model_spec": {
                  "constraints": {"model_type": "video"}}}
            ])),
            listing(json!([{"id": "tts-kokoro", "type": "tts", "model_spec": {
                "voices": ["af_bella", "bm_george"], "pricing": {"input": {"usd": 3.5}}}}])),
            listing(json!([
                {"id": "elevenlabs-music-v2-5", "type": "music", "model_spec": {
                  "min_duration": 3, "max_duration": 600,
                  "pricing": {"durations": {"60": {"usd": 0.69, "max_seconds": 60}}}}},
                {"id": "elevenlabs-tts-v4", "type": "music", "model_spec": {"default_voice": "x"}}
            ])),
            listing(json!([{"id": "nvidia/parakeet-tdt-0.6b-v3", "type": "asr", "model_spec": {
                "name": "Parakeet ASR", "pricing": {"per_audio_second": {"usd": 0.0002}}}}])),
        ])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(v.ok, "{}", v.message);
        assert!(v.message.contains("$25.00"), "{}", v.message);
        assert!(v.message.contains("90.50 DIEM"), "{}", v.message);

        let find = |id: &str| v.models.iter().find(|m| m.model_id == id);
        let grok = find("grok-4-7").unwrap();
        assert_eq!(grok.source, "discovered");
        assert!(grok.has(Capability::TextStructured) && !grok.has(Capability::VisionImage));
        assert!(grok.note.contains("most capable"), "catalog note kept");
        assert_eq!(
            find("old-model").unwrap().lifecycle,
            Lifecycle::Deprecated {
                retires_at: Some("2027-01-14".into())
            }
        );
        assert!(find("e2ee-secret").is_none() && find("gone").is_none());
        let nano = find("nano-banana-pro").unwrap();
        assert_eq!(nano.constraints.max_reference_images, 6);
        let wan = find("wan-9").unwrap();
        assert_eq!(wan.variants.len(), 2);
        assert!(wan.has(Capability::VideoText) && wan.has(Capability::VideoImage));
        assert!(find("wan-9-video-to-video").is_none());
        assert_eq!(find("tts-kokoro").unwrap().constraints.voices.len(), 2);
        assert!(find("elevenlabs-tts-v4").is_none());
        let parakeet = find("nvidia/parakeet-tdt-0.6b-v3").unwrap();
        assert!(parakeet.has(Capability::Transcribe));
        assert_eq!(parakeet.source, "discovered");
        assert_eq!(parakeet.pricing, Pricing::PerSecond { usd: 0.0002 });
        assert_eq!(find("stt-xai-v1").unwrap().lifecycle, Lifecycle::Retired);
        // Baseline models missing from the live listing are flagged retired.
        assert_eq!(find("kimi-k3").unwrap().lifecycle, Lifecycle::Retired);

        let queries: Vec<String> = mock
            .requests_to("/api/v1/models")
            .iter()
            .map(|r| r.query.clone())
            .collect();
        assert_eq!(
            queries,
            ["text", "image", "inpaint", "video", "tts", "music", "asr"]
                .map(|t| format!("type={t}"))
        );
        assert_bearer_only(&mock);
    }

    #[tokio::test]
    async fn verify_reports_bad_key_missing_key_and_outage_without_erroring() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/api/v1/api_keys/rate_limits",
            401,
            json!({"error": format!("Authentication failed for {KEY}")}),
        )])
        .await;
        let v = verify(&ctx(&mock.base_url)).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));
        assert!(!v.message.contains(KEY), "{}", v.message);

        let no_key = ProviderCtx {
            api_key: None,
            ..ctx(&mock.base_url)
        };
        let v = verify(&no_key).await.unwrap();
        assert_eq!(v.failure, Some(ProviderFailureKind::Auth));

        let down = MockProvider::start(vec![MockRoute::json(
            "GET",
            "/api/v1/models",
            503,
            json!({"error": "at capacity"}),
        )])
        .await;
        // Balance route missing (404) is ignored; the listing outage is reported.
        let v = verify(&ctx(&down.base_url)).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Upstream));

        let v = verify(&ctx("http://127.0.0.1:9")).await.unwrap();
        assert!(!v.ok);
        assert_eq!(v.failure, Some(ProviderFailureKind::Network));
    }

    #[tokio::test]
    async fn text_sends_openai_shape_and_reads_cost() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/api/v1/chat/completions",
            200,
            json!({"model": "grok-4-7",
                   "choices": [{"message": {"content": "{\"ok\":true}"}, "finish_reason": "stop"}],
                   "usage": {"prompt_tokens": 120, "completion_tokens": 8},
                   "cost": {"usd": 0.0012, "diem": 0.0012}}),
        )])
        .await;
        let out = text(
            &ctx(&mock.base_url),
            &spec("grok-4-7"),
            &TextRequest {
                system: Some("You review continuity.".into()),
                prompt: "Does the coat match?".into(),
                images: vec![img(RefRole::Character, "Mara")],
                json_schema: Some(json!({"type": "object"})),
                max_output_tokens: 500,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.text, "{\"ok\":true}");
        assert_eq!(out.usage.input_tokens, 120);
        assert_eq!(out.cost_usd, Some(0.0012));
        let sent = mock.requests_to("/api/v1/chat/completions")[0].json();
        assert_eq!(sent["model"], "grok-4-7");
        assert_eq!(sent["messages"][0]["role"], "system");
        assert_eq!(sent["messages"][1]["content"][0]["type"], "text");
        assert_eq!(
            sent["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AQID"
        );
        assert_eq!(sent["max_tokens"], 500);
        assert_eq!(sent["response_format"]["type"], "json_schema");
        assert_eq!(sent["response_format"]["json_schema"]["strict"], true);
        assert_eq!(
            sent["venice_parameters"]["include_venice_system_prompt"],
            false
        );
        assert_bearer_only(&mock);
    }

    #[tokio::test]
    async fn image_generate_sizes_by_model_and_multi_edit_carries_references() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/image/generate",
                200,
                json!({"id": "g1", "images": ["aGk="], "timing": {}}),
            ),
            MockRoute::bytes(
                "POST",
                "/api/v1/image/multi-edit",
                "image/png",
                vec![0x89, b'P', b'N', b'G'],
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let base = ImageRequest {
            prompt: "Harbor at dusk".into(),
            negative_prompt: Some("text".into()),
            aspect_ratio: "16:9".into(),
            long_edge_px: 1920,
            ..ImageRequest::default()
        };
        let out = image(&c, &spec("nano-banana-pro"), &base).await.unwrap();
        assert_eq!(out.bytes, b"hi");
        assert_eq!(out.ext, "png");
        let out = image(
            &c,
            &spec("z-image-turbo"),
            &ImageRequest {
                long_edge_px: 1024,
                ..base.clone()
            },
        )
        .await
        .unwrap();
        assert_eq!(out.model, "z-image-turbo");
        let gens = mock.requests_to("/api/v1/image/generate");
        let tiered = gens[0].json();
        assert_eq!(tiered["aspect_ratio"], "16:9");
        assert_eq!(tiered["resolution"], "2K");
        assert!(tiered.get("width").is_none());
        assert_eq!(tiered["negative_prompt"], "text");
        assert_eq!(tiered["format"], "png");
        assert_eq!(tiered["return_binary"], false);
        let pixel = gens[1].json();
        assert_eq!(
            (pixel["width"].clone(), pixel["height"].clone()),
            (json!(1024), json!(576))
        );
        assert!(pixel.get("aspect_ratio").is_none());

        let refs = ImageRequest {
            references: vec![
                img(RefRole::Character, "Mara"),
                img(RefRole::Location, "Harbor"),
            ],
            ..base
        };
        let out = image(&c, &spec("nano-banana-pro"), &refs).await.unwrap();
        assert_eq!(out.mime_type, "image/png");
        assert_eq!(out.model, "nano-banana-pro-edit");
        let sent = mock.requests_to("/api/v1/image/multi-edit")[0].json();
        assert_eq!(sent["modelId"], "nano-banana-pro-edit");
        assert!(sent.get("model").is_none());
        assert_eq!(sent["images"].as_array().unwrap().len(), 2);
        assert_eq!(sent["images"][0], "data:image/png;base64,AQID");
        let prompt = sent["prompt"].as_str().unwrap();
        assert!(
            prompt.contains("Image 1 is the character Mara."),
            "{prompt}"
        );
        assert!(
            prompt.contains("Image 2 is the location Harbor, for the setting only"),
            "{prompt}"
        );
        assert!(prompt.contains("Avoid: text."), "{prompt}");
        assert_eq!(sent["resolution"], "2K");
        assert_bearer_only(&mock);
    }

    #[tokio::test]
    async fn video_start_frame_queues_i2v_and_polls_to_mp4() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/video/queue",
                200,
                json!({"model": "seedance-2-0-image-to-video-basic", "queue_id": "q1"}),
            ),
            MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                200,
                json!({"status": "PROCESSING", "average_execution_time": 100000,
                       "execution_duration": 50000}),
            )
            .times(2),
            MockRoute::bytes(
                "POST",
                "/api/v1/video/retrieve",
                "video/mp4",
                b"MP4DATA".to_vec(),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let req = VideoRequest {
            prompt: "Mara turns to the sea.".into(),
            start_frame: Some(img(RefRole::Style, "")),
            // No cast in the shot: the still alone drives the take.
            references: vec![img(RefRole::Location, "Harbor office")],
            duration_s: 4.5,
            aspect_ratio: "16:9".into(),
            audio: AudioIntent::Dialogue {
                lines: vec![DialogueLine {
                    speaker: "Mara".into(),
                    text: "We're late.".into(),
                    voice_description: String::new(),
                    delivery: String::new(),
                }],
                ambience: String::new(),
            },
            ..VideoRequest::default()
        };
        let Submission::Pending(job) = video(&c, &spec("seedance-2-0"), &req).await.unwrap() else {
            panic!("expected a queued job");
        };
        assert_eq!(job.remote_id, "q1");
        assert_eq!(job.model_id, "seedance-2-0");
        assert_eq!(job.state["kind"], "video");

        let sent = mock.requests_to("/api/v1/video/queue")[0].json();
        assert_eq!(sent["model"], "seedance-2-0-image-to-video-basic");
        assert_eq!(sent["image_url"], "data:image/png;base64,AQID");
        assert_eq!(sent["duration"], "5s");
        assert_eq!(sent["resolution"], "720p");
        assert_eq!(sent["audio"], true);
        assert!(sent.get("aspect_ratio").is_none());
        assert!(sent.get("reference_image_urls").is_none());
        assert!(
            sent["prompt"]
                .as_str()
                .unwrap()
                .contains("MARA: \"We're late.\"")
        );

        for _ in 0..2 {
            match poll(&c, &job).await.unwrap() {
                PollResult::Pending {
                    progress,
                    retry_after,
                } => {
                    assert_eq!(progress, Some(0.5));
                    assert_eq!(retry_after, POLL_INTERVAL);
                }
                other => panic!("{other:?}"),
            }
        }
        let PollResult::Done(out) = poll(&c, &job).await.unwrap() else {
            panic!("expected media");
        };
        assert_eq!(out.bytes, b"MP4DATA");
        assert_eq!(out.ext, "mp4");
        assert_eq!(out.model, "seedance-2-0-image-to-video-basic");
        assert_eq!(out.cost_usd, None);
        let retrieve = mock.requests_to("/api/v1/video/retrieve")[0].json();
        assert_eq!(retrieve["queue_id"], "q1");
        assert_eq!(retrieve["delete_media_on_completion"], false);
        assert!(retrieve.get("model").is_none());
        assert_bearer_only(&mock);
    }

    /// Live baseline 2026-12-22, shots 7 to 11: once an old man's face was
    /// among the references, the video model's moderation refused every
    /// reference-to-video request (HTTP 422, "blocked by content
    /// moderation") and each shot was left a still. A request refused for
    /// what it carries is shot again from the storyboard still alone, which
    /// already has the cast's faces in it, and the job says so.
    #[tokio::test]
    async fn video_refused_for_its_references_is_shot_from_the_still_alone() {
        let refusal = || {
            MockRoute::json(
                "POST",
                "/api/v1/video/queue",
                422,
                json!({"error": "Your input was blocked by content moderation."}),
            )
        };
        let mock = MockProvider::start(vec![
            refusal().times(1),
            MockRoute::json(
                "POST",
                "/api/v1/video/queue",
                200,
                json!({"model": "seedance-2-0-image-to-video-basic", "queue_id": "q9"}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let sd = spec("seedance-2-0");
        let still = ImageInput {
            mime_type: "image/png".into(),
            bytes: Arc::new(vec![9, 9, 9]),
            role: RefRole::Style,
            label: String::new(),
        };
        let req = VideoRequest {
            prompt: "Jonas stares at the letters.".into(),
            start_frame: Some(still),
            references: vec![
                img(RefRole::Character, "Mara"),
                img(RefRole::Character, "Jonas"),
            ],
            duration_s: 5.0,
            aspect_ratio: "16:9".into(),
            ..VideoRequest::default()
        };
        let Submission::Pending(job) = video(&c, &sd, &req).await.expect("shot from the still")
        else {
            panic!("a queued take");
        };
        assert_eq!(job.remote_id, "q9");
        let note = job.state["note"]
            .as_str()
            .expect("the job says what happened");
        assert!(
            note.contains("refused the cast's reference pictures"),
            "{note}"
        );

        let sent = mock.requests_to("/api/v1/video/queue");
        assert_eq!(sent.len(), 2);
        let (first, second) = (sent[0].json(), sent[1].json());
        assert_eq!(first["model"], "seedance-2-0-reference-to-video-basic");
        assert_eq!(first["reference_image_urls"].as_array().unwrap().len(), 3);
        assert_eq!(second["model"], "seedance-2-0-image-to-video-basic");
        assert_eq!(second["image_url"], "data:image/png;base64,CQkJ");
        assert!(second.get("reference_image_urls").is_none());
        let prompt = second["prompt"].as_str().unwrap();
        assert!(
            prompt.starts_with("Jonas stares at the letters."),
            "{prompt}"
        );
        assert!(
            !prompt.contains("Image 1"),
            "no legend without references: {prompt}"
        );

        // With no still there is nothing to fall back to: the refusal stands.
        let mock = MockProvider::start(vec![refusal()]).await;
        let c = ctx(&mock.base_url);
        let err = video(
            &c,
            &sd,
            &VideoRequest {
                start_frame: None,
                ..req.clone()
            },
        )
        .await
        .expect_err("refused");
        assert!(err.to_string().contains("content moderation"), "{err}");
        assert_eq!(mock.requests_to("/api/v1/video/queue").len(), 1);

        // A refusal of the still itself is not asked a third time.
        let mock = MockProvider::start(vec![refusal()]).await;
        let c = ctx(&mock.base_url);
        let err = video(&c, &sd, &req).await.expect_err("refused twice");
        assert!(err.to_string().contains("content moderation"), "{err}");
        assert_eq!(mock.requests_to("/api/v1/video/queue").len(), 2);
    }

    /// Film-loop regression (iter-001, shots 7 and 8): a shot with a
    /// storyboard still was sent image-to-video, which carries no cast
    /// references, so the lead came out as a different woman. A shot with
    /// cast in it goes reference-to-video, the still leading as the layout.
    #[tokio::test]
    async fn video_with_cast_keeps_faces_by_sending_references() {
        let mock = MockProvider::start(vec![
            MockRoute::json("POST", "/api/v1/video/quote", 200, json!({"quote": 2.5})),
            MockRoute::json(
                "POST",
                "/api/v1/video/queue",
                200,
                json!({"model": "seedance-2-0-reference-to-video-basic", "queue_id": "q3"}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let sd = spec("seedance-2-0");
        let still = ImageInput {
            mime_type: "image/png".into(),
            bytes: Arc::new(vec![9, 9, 9]),
            role: RefRole::Style,
            label: String::new(),
        };
        let req = VideoRequest {
            prompt: "Mara turns to the sea.".into(),
            start_frame: Some(still),
            references: vec![
                img(RefRole::Location, "Harbor office"),
                img(RefRole::Character, "Mara"),
                img(RefRole::Character, "Jonas"),
                img(RefRole::Character, "Ilya"),
                img(RefRole::Character, "Tomas"),
            ],
            duration_s: 5.0,
            aspect_ratio: "16:9".into(),
            ..VideoRequest::default()
        };
        // The quote prices the same model the take will use.
        assert_eq!(quote(&c, &sd, &req).await.unwrap(), Some(2.5));
        assert_eq!(
            mock.requests_to("/api/v1/video/quote")[0].json()["model"],
            "seedance-2-0-reference-to-video-basic"
        );

        video(&c, &sd, &req).await.unwrap();
        let sent = mock.requests_to("/api/v1/video/queue")[0].json();
        assert_eq!(sent["model"], "seedance-2-0-reference-to-video-basic");
        assert!(sent.get("image_url").is_none(), "not image-to-video");
        assert_eq!(sent["aspect_ratio"], "16:9");
        let urls = sent["reference_image_urls"].as_array().unwrap();
        // The model takes four images: the still, then faces before places.
        assert_eq!(urls.len(), 4);
        assert_eq!(urls[0], "data:image/png;base64,CQkJ");
        let prompt = sent["prompt"].as_str().unwrap();
        assert!(
            prompt.contains("Image 1 is the storyboard frame"),
            "{prompt}"
        );
        assert!(
            prompt.contains("Image 2 is the character Mara."),
            "{prompt}"
        );
        assert!(
            prompt.contains("Image 4 is the character Ilya."),
            "{prompt}"
        );
        assert!(!prompt.contains("Harbor office"), "{prompt}");
        assert!(!prompt.contains("Tomas"), "{prompt}");

        // A model with no reference-to-video shape still animates the still.
        let plan = plan_video(&spec("veo3.1-fast"), &req).unwrap();
        assert_eq!(plan.shape, Capability::VideoImage);
    }

    #[tokio::test]
    async fn video_references_route_to_r2v_and_quote_matches() {
        let mock = MockProvider::start(vec![
            MockRoute::json("POST", "/api/v1/video/quote", 200, json!({"quote": 1.25})),
            MockRoute::json(
                "POST",
                "/api/v1/video/queue",
                200,
                json!({"model": "seedance-2-0-reference-to-video-basic", "queue_id": "q2"}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let sd = spec("seedance-2-0");
        let req = VideoRequest {
            prompt: "Two figures on the pier.".into(),
            references: vec![
                img(RefRole::Character, "Mara"),
                img(RefRole::Object, "Lantern"),
            ],
            duration_s: 8.0,
            aspect_ratio: "9:16".into(),
            resolution: "1080p".into(),
            audio: AudioIntent::Silent,
            ..VideoRequest::default()
        };
        assert_eq!(quote(&c, &sd, &req).await.unwrap(), Some(1.25));
        video(&c, &sd, &req).await.unwrap();
        let q = mock.requests_to("/api/v1/video/quote")[0].json();
        assert_eq!(
            q,
            json!({"model": "seedance-2-0-reference-to-video-basic", "duration": "8s",
                   "resolution": "1080p", "aspect_ratio": "9:16", "audio": false})
        );
        let sent = mock.requests_to("/api/v1/video/queue")[0].json();
        assert_eq!(sent["model"], "seedance-2-0-reference-to-video-basic");
        assert_eq!(sent["reference_image_urls"].as_array().unwrap().len(), 2);
        assert!(sent.get("image_url").is_none());
        let prompt = sent["prompt"].as_str().unwrap();
        assert!(
            prompt.contains("Image 1 is the character Mara."),
            "{prompt}"
        );
        assert!(prompt.contains("Sound: none."), "{prompt}");
    }

    #[test]
    fn download_links_only_reach_venice_or_the_configured_origin() {
        let c = ctx("http://127.0.0.1:4321");
        for ok in [
            "https://venice.ai/dl/x.mp4",
            "https://media.venice.ai/dl/x.mp4?sig=1",
            "https://MEDIA.Venice.AI:443/x",
            "http://127.0.0.1:4321/dl/x.mp4",
        ] {
            assert!(trusted_download_url(&c, ok), "{ok}");
        }
        for bad in [
            "http://venice.ai/x",
            "https://venice.ai:8443/x",
            "https://venice.ai.evil.com/x",
            "https://evilvenice.ai/x",
            "https://user:pw@venice.ai/x",
            "http://169.254.169.254/latest/meta-data/",
            "https://169.254.169.254/x",
            "http://localhost:4321/x",
            "http://127.0.0.1:80/x",
            "http://127.0.0.1:4322/x",
            "https://[::1]/x",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(!trusted_download_url(&c, bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn untrusted_download_links_are_ignored_at_submit_and_poll() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/video/queue",
                200,
                json!({"queue_id": "q5", "download_url": "http://169.254.169.254/latest/meta-data/"}),
            ),
            MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                200,
                json!({"status": "COMPLETED", "download_url": "http://127.0.0.1:1/steal"}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let req = VideoRequest {
            prompt: "Harbor at dawn.".into(),
            ..VideoRequest::default()
        };
        let Submission::Pending(mut job) = video(&c, &spec("seedance-2-0"), &req).await.unwrap()
        else {
            panic!("expected a queued job");
        };
        assert!(job.state.get("download_url").is_none(), "{}", job.state);
        // Even a link stored by an older build is re-checked at poll time.
        job.state["download_url"] = json!("http://169.254.169.254/latest/meta-data/");
        let PollResult::Failed { failure } = poll(&c, &job).await.unwrap() else {
            panic!("an unusable link must not be fetched");
        };
        assert_eq!(failure.kind, ProviderFailureKind::Upstream);
        assert_eq!(
            mock.requests().len(),
            2,
            "no request beyond queue + retrieve"
        );
    }

    #[tokio::test]
    async fn terminal_statuses_without_error_fail_and_pending_ones_wait() {
        let job = RemoteJob {
            provider_id: "venice".into(),
            model_id: "seedance-2-0".into(),
            remote_id: "q7".into(),
            state: json!({"kind": "video", "model": "seedance-2-0-text-to-video-basic"}),
        };
        let cases = [
            (json!({"status": "FAILED"}), Some("FAILED")),
            (json!({"status": "cancelled"}), Some("CANCELLED")),
            (
                json!({"status": "ERROR", "message": "GPU fell over"}),
                Some("GPU fell over"),
            ),
            (
                json!({"status": "FAILED", "detail": "content policy violation"}),
                Some("content policy"),
            ),
            (json!({"status": "in_progress"}), None),
            (json!({"status": "Starting"}), None),
            (json!({"status": "QUEUED", "error": "transient"}), None),
            (
                json!({"error": "Rejected by content policy"}),
                Some("content policy"),
            ),
            (json!({}), None),
        ];
        for (body, want) in cases {
            let mock = MockProvider::start(vec![MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                200,
                body.clone(),
            )])
            .await;
            let got = poll(&ctx(&mock.base_url), &job).await.unwrap();
            match (want, got) {
                (Some(text), PollResult::Failed { failure }) => {
                    assert!(
                        failure.message.contains(text),
                        "{body}: {}",
                        failure.message
                    );
                    if text == "content policy" {
                        assert_eq!(failure.kind, ProviderFailureKind::Safety, "{body}");
                    }
                }
                (None, PollResult::Pending { .. }) => {}
                (want, got) => panic!("{body}: wanted {want:?}, got {got:?}"),
            }
        }
    }

    #[tokio::test]
    async fn end_frame_without_a_usable_shape_is_rejected() {
        let c = ctx("http://127.0.0.1:9");
        let req = VideoRequest {
            prompt: "x".into(),
            end_frame: Some(img(RefRole::Style, "")),
            ..VideoRequest::default()
        };
        // Flux 3 has first/last, but an end frame alone has no input shape.
        let err = video(&c, &spec("flux-3"), &req).await.unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)), "{err}");
        // Seedance has no first/last variant at all.
        let req = VideoRequest {
            start_frame: Some(img(RefRole::Style, "")),
            ..req
        };
        let err = video(&c, &spec("seedance-2-0"), &req).await.unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)), "{err}");
        // R2V is only claimed by families listing a reference-to-video id.
        assert!(!spec("flux-3").has(Capability::VideoReference));
        assert!(spec("seedance-2-0").has(Capability::VideoReference));
    }

    #[tokio::test]
    async fn poll_maps_failures_and_follows_download_links() {
        let job = |kind: &str| RemoteJob {
            provider_id: "venice".into(),
            model_id: "seedance-2-0".into(),
            remote_id: "q9".into(),
            state: json!({"kind": kind, "model": "seedance-2-0-text-to-video-basic"}),
        };
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                422,
                json!({"error": {"type": "provider_content_policy",
                       "message": "Rejected by content policy", "credits_refunded": true}}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                404,
                json!({"error": "Media could not be found."}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                503,
                json!({"error": "busy"}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/v1/video/retrieve",
                200,
                json!({"status": "COMPLETED"}),
            ),
            MockRoute::bytes("GET", "/dl/clip.mp4", "video/mp4", b"VPS".to_vec()),
        ])
        .await;
        let c = ctx(&mock.base_url);
        match poll(&c, &job("video")).await.unwrap() {
            PollResult::Failed { failure } => assert_eq!(failure.kind, ProviderFailureKind::Safety),
            other => panic!("{other:?}"),
        }
        match poll(&c, &job("video")).await.unwrap() {
            PollResult::Failed { failure } => {
                assert_eq!(failure.kind, ProviderFailureKind::ModelUnavailable);
            }
            other => panic!("{other:?}"),
        }
        let err = poll(&c, &job("video")).await.unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Upstream));

        let mut vps = job("video");
        vps.state["download_url"] = json!(format!("{}/dl/clip.mp4", mock.base_url));
        let PollResult::Done(out) = poll(&c, &vps).await.unwrap() else {
            panic!("expected media");
        };
        assert_eq!(out.bytes, b"VPS");
        let dl = &mock.requests_to("/dl/")[0];
        assert!(
            dl.header("authorization").is_none(),
            "key sent to download host"
        );

        let err = poll(&c, &job("bogus")).await.unwrap_err();
        assert!(err.to_string().contains("unknown Venice job kind"));
    }

    #[tokio::test]
    async fn speech_joins_lines_in_the_first_lines_voice() {
        let mock = MockProvider::start(vec![MockRoute::bytes(
            "POST",
            "/api/v1/audio/speech",
            "audio/wav",
            b"RIFF".to_vec(),
        )])
        .await;
        let c = ctx(&mock.base_url);
        let line = |text: &str, voice: Option<&str>| SpeechLine {
            speaker: "Mara".into(),
            text: text.into(),
            voice_id: voice.map(str::to_string),
            style: "whispered".into(),
        };
        let req = SpeechRequest {
            lines: vec![
                line("We're late.", Some("af_bella")),
                line("Run.", Some("am_adam")),
            ],
        };
        let Submission::Done(out) = speech(&c, &spec("tts-kokoro"), &req).await.unwrap() else {
            panic!("speech is synchronous");
        };
        assert_eq!(out.ext, "wav");
        assert_eq!(out.bytes, b"RIFF");
        // A voice the model does not offer is an error, never its first
        // voice: that is how every character once spoke as one.
        let unknown_voice = SpeechRequest {
            lines: vec![line("Hello.", Some("nope"))],
        };
        for model in ["tts-kokoro", "tts-qwen3-1-7b"] {
            let err = speech(&c, &spec(model), &unknown_voice).await.unwrap_err();
            assert!(matches!(err, CoreError::InvalidInput(_)), "{err}");
            assert!(err.to_string().contains("nope"), "{err}");
        }
        // An uncast line takes the model's default voice.
        let uncast = SpeechRequest {
            lines: vec![line("Hello.", None)],
        };
        speech(&c, &spec("tts-kokoro"), &uncast).await.unwrap();
        speech(&c, &spec("tts-qwen3-1-7b"), &uncast).await.unwrap();

        let sent = mock.requests_to("/api/v1/audio/speech");
        let first = sent[0].json();
        assert_eq!(first["model"], "tts-kokoro");
        assert_eq!(first["input"], "We're late.\nRun.");
        assert_eq!(first["voice"], "af_bella");
        assert_eq!(first["streaming"], false);
        assert!(
            first.get("prompt").is_none(),
            "Kokoro takes no style prompt"
        );
        assert_eq!(sent[1].json()["voice"], "af_alloy");
        assert_eq!(sent[2].json()["prompt"], "whispered");

        let long = SpeechRequest {
            lines: vec![line(&"a".repeat(5000), None)],
        };
        let err = speech(&c, &spec("tts-kokoro"), &long).await.unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)), "{err}");
    }

    #[tokio::test]
    async fn music_and_sfx_queue_then_poll_audio_and_clean_up() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/audio/queue",
                200,
                json!({"model": "elevenlabs-music-v2-5", "queue_id": "a1", "status": "QUEUED"}),
            ),
            MockRoute::json(
                "POST",
                "/api/v1/audio/retrieve",
                200,
                json!({"status": "PROCESSING", "average_execution_time": 0,
                       "execution_duration": 10}),
            )
            .times(1),
            MockRoute::bytes(
                "POST",
                "/api/v1/audio/retrieve",
                "audio/mpeg",
                b"ID3".to_vec(),
            ),
            MockRoute::json(
                "POST",
                "/api/v1/audio/complete",
                200,
                json!({"success": true}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let score = MusicRequest {
            prompt: "Slow strings, rising tension.".into(),
            duration_s: 30.0,
            instrumental: true,
            lyrics: None,
        };
        let Submission::Pending(job) = music(&c, &spec("elevenlabs-music-v2-5"), &score)
            .await
            .unwrap()
        else {
            panic!("music is queued");
        };
        assert_eq!(
            job.state,
            json!({"kind": "audio", "model": "elevenlabs-music-v2-5"})
        );
        music(&c, &spec("lyria-3-pro"), &score).await.unwrap();
        sfx(
            &c,
            &spec("elevenlabs-sound-effects-v2"),
            &SfxRequest {
                prompt: "Door slam".into(),
                duration_s: 40.0,
            },
        )
        .await
        .unwrap();
        let queued = mock.requests_to("/api/v1/audio/queue");
        let eleven = queued[0].json();
        assert_eq!(eleven["force_instrumental"], true);
        assert_eq!(eleven["duration_seconds"], 30);
        let lyria = queued[1].json();
        assert!(lyria.get("force_instrumental").is_none());
        assert!(lyria.get("duration_seconds").is_none());
        assert!(
            lyria["prompt"]
                .as_str()
                .unwrap()
                .contains("Instrumental only")
        );
        assert_eq!(queued[2].json()["duration_seconds"], 22, "clamped to max");

        assert!(matches!(
            poll(&c, &job).await.unwrap(),
            PollResult::Pending { progress: None, .. }
        ));
        let PollResult::Done(out) = poll(&c, &job).await.unwrap() else {
            panic!("expected audio");
        };
        assert_eq!(out.ext, "mp3");
        assert_eq!(out.bytes, b"ID3");
        let retrieve = mock.requests_to("/api/v1/audio/retrieve")[0].json();
        assert_eq!(retrieve["model"], "elevenlabs-music-v2-5");
        assert_eq!(retrieve["queue_id"], "a1");
        let complete = mock.requests_to("/api/v1/audio/complete");
        assert_eq!(complete.len(), 1);
        assert_eq!(complete[0].json()["queue_id"], "a1");
        assert_bearer_only(&mock);
    }

    #[tokio::test]
    async fn insufficient_balance_maps_to_billing_without_leaking_key() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/api/v1/video/queue",
            402,
            json!({"error": format!("Insufficient USD or Diem balance for key {KEY}")}),
        )])
        .await;
        let req = VideoRequest {
            prompt: "x".into(),
            duration_s: 5.0,
            ..VideoRequest::default()
        };
        let err = video(&ctx(&mock.base_url), &spec("wan-3-0"), &req)
            .await
            .unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Billing));
        assert!(!err.to_string().contains(KEY));

        let no_key = ProviderCtx {
            api_key: None,
            ..ctx(&mock.base_url)
        };
        let err = video(&no_key, &spec("wan-3-0"), &req).await.unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Auth));
    }

    fn transcribe_req() -> TranscribeRequest {
        TranscribeRequest {
            audio: b"ID3\x00\xffmp3-bytes".to_vec(),
            mime_type: "audio/mpeg".into(),
            filename: "line.mp3".into(),
            language: Some("fr-CA".into()),
            prompt: Some("Mara".into()),
        }
    }

    fn field(name: &str, value: &str) -> String {
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
    }

    #[tokio::test]
    async fn transcribe_sends_multipart_and_reads_word_timestamps() {
        let mock = MockProvider::start(vec![MockRoute::json(
            "POST",
            "/api/v1/audio/transcriptions",
            200,
            json!({"text": "Bonjour Mara.", "duration": 3.0, "timestamps": {
                "word": [{"word": "Bonjour", "start": 0.0, "end": 0.5},
                         {"word": "Mara.", "start": 0.6, "end": 1.0}],
                "segment": [{"text": "Bonjour Mara.", "start": 0.0, "end": 1.0}],
                "char": []}}),
        )])
        .await;
        let out = transcribe(
            &ctx(&mock.base_url),
            &spec(DEFAULT_ASR_MODEL),
            &transcribe_req(),
        )
        .await
        .unwrap();
        assert_eq!(out.text, "Bonjour Mara.");
        assert_eq!(out.words.len(), 2);
        assert_eq!(
            out.words[1],
            TranscriptWord {
                word: "Mara.".into(),
                start_s: 0.6,
                end_s: 1.0
            }
        );
        assert_eq!(out.model, DEFAULT_ASR_MODEL);
        assert!((out.cost_usd.unwrap() - 0.0003).abs() < 1e-12);

        let r = &mock.requests_to("/api/v1/audio/transcriptions")[0];
        let ct = r.header("content-type").unwrap();
        assert!(ct.starts_with("multipart/form-data; boundary="), "{ct}");
        let b = String::from_utf8_lossy(&r.body).into_owned();
        assert!(b.contains(&field("model", DEFAULT_ASR_MODEL)), "{b}");
        assert!(b.contains(&field("response_format", "json")));
        assert!(b.contains(&field("timestamps", "true")));
        assert!(b.contains(&field("language", "fr")));
        assert!(
            !b.contains("name=\"prompt\""),
            "Venice rejects unknown fields"
        );
        assert!(
            r.body
                .windows(b"ID3\x00\xffmp3-bytes".len())
                .any(|w| w == b"ID3\x00\xffmp3-bytes")
        );
        assert!(
            b.contains("name=\"file\"; filename=\"line.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\n")
        );
        assert_bearer_only(&mock);
    }

    #[tokio::test]
    async fn transcribe_splits_segments_when_no_word_timings() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/audio/transcriptions",
                200,
                json!({"text": "We are late. Run.", "timestamps": {
                    "segment": [{"text": " We are late.", "start": 1.0, "end": 2.5},
                                {"text": "Run.", "start": 3.0, "end": 3.4}]}}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/v1/audio/transcriptions",
                200,
                json!({"text": "No timings."}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let s = spec("fal-ai/wizper");
        let out = transcribe(&c, &s, &transcribe_req()).await.unwrap();
        let got: Vec<(&str, f32, f32)> = out
            .words
            .iter()
            .map(|w| (w.word.as_str(), w.start_s, w.end_s))
            .collect();
        assert_eq!(
            got,
            vec![
                ("We", 1.0, 1.5),
                ("are", 1.5, 2.0),
                ("late.", 2.0, 2.5),
                ("Run.", 3.0, 3.4)
            ]
        );
        assert_eq!(out.cost_usd, None, "no duration, no cost");

        let out = transcribe(&c, &s, &transcribe_req()).await.unwrap();
        assert_eq!(out.text, "No timings.");
        assert!(out.words.is_empty());
    }

    #[tokio::test]
    async fn transcribe_maps_auth_and_http_failures() {
        let mock = MockProvider::start(vec![
            MockRoute::json(
                "POST",
                "/api/v1/audio/transcriptions",
                401,
                json!({"error": format!("Authentication failed for {KEY}")}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/v1/audio/transcriptions",
                402,
                json!({"error": "Insufficient USD or Diem balance"}),
            )
            .times(1),
            MockRoute::json(
                "POST",
                "/api/v1/audio/transcriptions",
                200,
                json!({"duration": 1.0}),
            ),
        ])
        .await;
        let c = ctx(&mock.base_url);
        let s = spec(DEFAULT_ASR_MODEL);
        let err = transcribe(&c, &s, &transcribe_req()).await.unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Auth));
        assert!(!err.to_string().contains(KEY), "{err}");
        let err = transcribe(&c, &s, &transcribe_req()).await.unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Billing));
        let err = transcribe(&c, &s, &transcribe_req()).await.unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Upstream));

        let no_key = ProviderCtx {
            api_key: None,
            ..ctx(&mock.base_url)
        };
        let err = transcribe(&no_key, &s, &transcribe_req())
            .await
            .unwrap_err();
        assert_eq!(kind_of(&err), Some(ProviderFailureKind::Auth));
        assert_eq!(mock.requests().len(), 3);
    }
}
