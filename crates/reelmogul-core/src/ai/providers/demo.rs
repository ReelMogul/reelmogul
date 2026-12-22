// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Offline demo provider: deterministic placeholder media via FFmpeg, $0, no
//! network. Used by automated tests and as an explicit "try without AI" mode.
//! It never satisfies the onboarding gate (see `generation::onboarding`).

use std::sync::atomic::{AtomicU64, Ordering};

use crate::CoreError;
use crate::ai::request::*;
use crate::ai::spec::{Capability, ModelConstraints, ModelSpec, NativeAudio, Pricing, VoiceOption};
use crate::media;

static DEMO_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

const PALETTE: [&str; 6] = [
    "#f59e0b", "#0ea5e9", "#8b5cf6", "#10b981", "#ec4899", "#ef4444",
];

fn demo_spec(id: &str, name: &str, caps: &[Capability], note: &str) -> ModelSpec {
    ModelSpec {
        capabilities: caps.to_vec(),
        pricing: Pricing::Free,
        note: note.to_string(),
        ..ModelSpec::new("demo", id, name)
    }
}

pub fn catalog() -> Vec<ModelSpec> {
    use Capability as C;
    vec![
        demo_spec(
            "demo-text-v1",
            "Demo writer",
            &[C::TextWrite, C::TextStructured, C::VisionImage],
            "Deterministic placeholder text",
        ),
        demo_spec(
            "demo-image-v1",
            "Demo stills",
            &[C::ImageGenerate, C::ImageReference],
            "Solid-color placeholder frames",
        ),
        ModelSpec {
            native_audio: NativeAudio::Optional,
            constraints: ModelConstraints {
                min_duration_s: Some(0.5),
                max_duration_s: Some(10.0),
                ..ModelConstraints::default()
            },
            ..demo_spec(
                "demo-video-v1",
                "Demo motion",
                &[C::VideoText, C::VideoImage, C::VideoNativeAudio],
                "Placeholder H.264 clips with a tone track",
            )
        },
        ModelSpec {
            constraints: ModelConstraints {
                voices: [
                    ("demo-low", "Low tone", "low"),
                    ("demo-mid", "Middle tone", "even"),
                    ("demo-high", "High tone", "bright"),
                ]
                .into_iter()
                .map(|(id, label, description)| VoiceOption {
                    id: id.to_string(),
                    label: label.to_string(),
                    description: description.to_string(),
                })
                .collect(),
                ..ModelConstraints::default()
            },
            ..demo_spec(
                "demo-audio-v1",
                "Demo audio",
                &[C::Speech, C::Music, C::Sfx],
                "Placeholder tones",
            )
        },
    ]
}

pub async fn verify(_ctx: &ProviderCtx) -> Result<VerifyResult, CoreError> {
    Ok(VerifyResult {
        ok: true,
        message: "Offline demo is ready. It makes placeholder media, not real generations."
            .to_string(),
        models: catalog(),
        failure: None,
    })
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn staging_file(prefix: &str, ext: &str, hash: u64) -> std::path::PathBuf {
    let seq = DEMO_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "reelmogul-{prefix}-{}-{seq}-{hash:08x}.{ext}",
        std::process::id()
    ))
}

/// Runs a blocking FFmpeg generator into a temp file and returns its bytes,
/// always removing the temp file.
async fn render<F>(
    prefix: &'static str,
    ext: &'static str,
    hash: u64,
    f: F,
) -> Result<Vec<u8>, CoreError>
where
    F: FnOnce(&std::path::Path) -> Result<(), CoreError> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let tmp = staging_file(prefix, ext, hash);
        let res = f(&tmp).and_then(|()| Ok(std::fs::read(&tmp)?));
        let _ = std::fs::remove_file(&tmp);
        res
    })
    .await
    .map_err(|e| CoreError::Provider(format!("demo worker failed: {e}")))?
}

fn media_out(bytes: Vec<u8>, mime: &str, ext: &str, spec: &ModelSpec) -> MediaOutput {
    MediaOutput {
        bytes,
        mime_type: mime.to_string(),
        ext: ext.to_string(),
        model: spec.model_id.clone(),
        cost_usd: Some(0.0),
    }
}

pub async fn text(
    _ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &TextRequest,
) -> Result<TextOutput, CoreError> {
    let snippet = req.prompt.trim();
    let text = if let Some(schema) = &req.json_schema {
        demo_json_for_schema(schema).to_string()
    } else if req
        .system
        .as_deref()
        .is_some_and(|s| s.contains("Fountain"))
    {
        demo_screenplay(snippet)
    } else {
        format!(
            "STUDIO SYNTHESIS ({})\n\nDirectorial Beat:\n{snippet}\n\nVisual Notes:\n- Framing: 35mm anamorphic medium-wide, subtle atmospheric haze\n- Lighting: Warm amber practicals against deep indigo shadow fill\n- Continuity: Preserve locked cast wardrobe and location geometry",
            spec.model_id
        )
    };
    Ok(TextOutput {
        text,
        model: spec.model_id.clone(),
        usage: Usage::default(),
        cost_usd: Some(0.0),
    })
}

/// Placeholder two-scene screenplay in the Fountain subset the parser reads,
/// using the first named character from the brief when there is one.
fn demo_screenplay(brief: &str) -> String {
    let speaker = brief
        .lines()
        .find_map(|l| l.strip_prefix("Characters: "))
        .and_then(|c| c.split([';', '(']).next())
        .map(|n| n.trim().to_uppercase())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "MARA".to_string());
    format!(
        "INT. STUDIO SOUNDSTAGE - NIGHT\n\nA single work light hums over an empty set.\n\n{speaker}\nPlaces, everyone.\n\nEXT. BACKLOT - DAWN\n\nFog lifts off the painted city.\n\n{speaker}\nAnd that's a wrap."
    )
}

/// Minimal valid instance of a JSON schema (objects, arrays, strings, numbers,
/// booleans, enums) so structured-output callers can run offline.
fn demo_json_for_schema(schema: &serde_json::Value) -> serde_json::Value {
    use serde_json::{Value, json};
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        return first.clone();
    }
    let ty = schema.get("type").and_then(|t| {
        t.as_str()
            .map(str::to_string)
            .or_else(|| t.as_array()?.first()?.as_str().map(str::to_string))
    });
    match ty.as_deref() {
        Some("object") => {
            let mut obj = serde_json::Map::new();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (k, v) in props {
                    obj.insert(k.clone(), demo_json_for_schema(v));
                }
            }
            Value::Object(obj)
        }
        Some("array") => json!([]),
        Some("number") | Some("integer") => json!(0),
        Some("boolean") => json!(false),
        Some("null") => Value::Null,
        _ => json!("demo"),
    }
}

pub async fn image(
    _ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &ImageRequest,
) -> Result<MediaOutput, CoreError> {
    let hash = fnv1a(req.prompt.as_bytes());
    let color = PALETTE[(hash as usize) % PALETTE.len()];
    let (w, h) = match req.aspect_ratio.as_str() {
        "9:16" => (360, 640),
        "1:1" => (512, 512),
        _ => (640, 360),
    };
    let bytes = render("img", "png", hash, move |p| {
        media::generate_demo_image(p, color, w, h)
    })
    .await?;
    Ok(media_out(bytes, "image/png", "png", spec))
}

pub async fn video(
    _ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &VideoRequest,
) -> Result<Submission, CoreError> {
    let hash = fnv1a(req.prompt.as_bytes());
    let color = PALETTE[(hash as usize) % PALETTE.len()];
    let dur = spec.fit_duration(req.duration_s);
    let freq = 260 + (hash % 400) as u32;
    let bytes = render("vid", "mp4", hash, move |p| {
        media::generate_demo_video(p, color, dur, freq)
    })
    .await?;
    Ok(Submission::Done(media_out(bytes, "video/mp4", "mp4", spec)))
}

async fn tone(
    spec: &ModelSpec,
    seed: &str,
    base_freq: u32,
    dur: f32,
) -> Result<Submission, CoreError> {
    let hash = fnv1a(seed.as_bytes());
    let freq = base_freq + (hash % 180) as u32;
    let dur = dur.clamp(0.5, 10.0);
    let bytes = render("aud", "wav", hash, move |p| {
        media::generate_demo_audio(p, freq, dur)
    })
    .await?;
    Ok(Submission::Done(media_out(bytes, "audio/wav", "wav", spec)))
}

pub async fn speech(
    _ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SpeechRequest,
) -> Result<Submission, CoreError> {
    let text: String = req
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    // ~14 characters per second of speech.
    let dur = (text.chars().count() as f32 / 14.0).max(1.0);
    // Each demo voice is a different pitch, so auditions can be told apart.
    let voice = req.lines.first().and_then(|l| l.voice_id.as_deref());
    let hz = match voice {
        Some("demo-low") => 220,
        Some("demo-high") => 494,
        _ => 330,
    };
    tone(spec, &text, hz, dur).await
}

pub async fn music(
    _ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &MusicRequest,
) -> Result<Submission, CoreError> {
    tone(spec, &req.prompt, 440, req.duration_s).await
}

pub async fn sfx(
    _ctx: &ProviderCtx,
    spec: &ModelSpec,
    req: &SfxRequest,
) -> Result<Submission, CoreError> {
    tone(spec, &req.prompt, 620, req.duration_s).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn demo_screenplay_parses_into_scenes() {
        let s = demo_screenplay("Project: X\nCharacters: JUNO (pilot); MARA");
        let parsed = crate::production::parse_screenplay(&s);
        assert_eq!(parsed.scenes.len(), 2);
        assert!(s.contains("JUNO\nPlaces"));
    }

    #[test]
    fn demo_json_satisfies_schema_shape() {
        let schema = json!({
            "type": "object",
            "properties": {
                "changes": {"type": "array", "items": {"type": "object"}},
                "summary": {"type": "string"},
                "kind": {"type": "string", "enum": ["timing", "mix"]},
                "ok": {"type": ["boolean", "null"]}
            }
        });
        let v = demo_json_for_schema(&schema);
        assert_eq!(
            v,
            json!({"changes": [], "summary": "demo", "kind": "timing", "ok": false})
        );
    }
}
