// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Shared HTTP plumbing for provider adapters: client construction, JSON/binary
//! calls with failure classification, and secret redaction.

use std::time::Duration;

use serde_json::Value;

use crate::CoreError;
use crate::ai::request::{ProviderCtx, ProviderFailure, ProviderFailureKind};

/// Builds the shared client. Redirects are disabled so keys sent in headers can
/// never follow a redirect to another host; adapters that must follow a
/// download redirect do so explicitly without the key.
pub fn build_client(timeout: Duration) -> Result<reqwest::Client, CoreError> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!("ReelMogulStudio/{}", crate::version()))
        .build()
        .map_err(|e| CoreError::Provider(format!("failed to create HTTP client: {e}")))
}

/// Raw successful response.
#[derive(Debug)]
pub struct RawResponse {
    pub status: u16,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

impl RawResponse {
    pub fn json(&self) -> Result<Value, CoreError> {
        serde_json::from_slice(&self.bytes).map_err(|e| {
            ProviderFailure::new(
                ProviderFailureKind::Upstream,
                format!("provider returned invalid JSON: {e}"),
            )
            .into()
        })
    }

    pub fn is_json(&self) -> bool {
        self.content_type.contains("json")
    }
}

/// Sends `req`, returning the body on 2xx and a classified failure otherwise.
/// The provider error message is redacted with `ctx` before it is surfaced.
pub async fn send(
    ctx: &ProviderCtx,
    req: reqwest::RequestBuilder,
) -> Result<RawResponse, CoreError> {
    let resp = req.send().await.map_err(|e| network_failure(ctx, &e))?;
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| network_failure(ctx, &e))?
        .to_vec();
    if (200..300).contains(&status) {
        return Ok(RawResponse {
            status,
            content_type,
            bytes,
        });
    }
    let message = extract_error_message(&bytes);
    let mut failure = ProviderFailure::from_http(status, &ctx.redact(&message));
    failure.message = ctx.redact(&failure.message);
    Err(failure.into())
}

/// Sends and parses a JSON body.
pub async fn send_json(
    ctx: &ProviderCtx,
    req: reqwest::RequestBuilder,
) -> Result<Value, CoreError> {
    send(ctx, req).await?.json()
}

fn network_failure(ctx: &ProviderCtx, e: &reqwest::Error) -> CoreError {
    let kind = if e.is_timeout() {
        ProviderFailureKind::Upstream
    } else {
        ProviderFailureKind::Network
    };
    // reqwest errors include the URL; keys never appear in URLs, but redact anyway.
    ProviderFailure::new(kind, ctx.redact(&format!("could not reach provider: {e}"))).into()
}

/// Pulls a human message out of the common provider error envelopes:
/// `{error:{message}}` (OpenAI, Anthropic, Google, Venice), `{error:"..."}`
/// (Ollama), `{message}` / `{detail}` / `{details}`.
pub fn extract_error_message(body: &[u8]) -> String {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return String::from_utf8_lossy(body).chars().take(400).collect();
    };
    for ptr in [
        "/error/message",
        "/error",
        "/message",
        "/detail",
        "/details",
        "/errors/0/message",
    ] {
        if let Some(s) = v.pointer(ptr).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return s.to_string();
        }
    }
    v.to_string().chars().take(400).collect()
}

/// Decodes standard base64 (tolerating a `data:*;base64,` prefix).
pub fn decode_b64(data: &str) -> Result<Vec<u8>, CoreError> {
    use base64::Engine as _;
    let raw = data.split_once(";base64,").map_or(data, |(_, b)| b);
    base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|e| {
            ProviderFailure::new(
                ProviderFailureKind::Upstream,
                format!("provider returned invalid base64 media: {e}"),
            )
            .into()
        })
}

/// Maps a MIME type to a file extension the CAS importer understands.
pub fn ext_for_mime(mime: &str) -> &'static str {
    let m = mime.to_ascii_lowercase();
    match () {
        _ if m.contains("png") => "png",
        _ if m.contains("jpeg") || m.contains("jpg") => "jpg",
        _ if m.contains("webp") => "webp",
        _ if m.contains("mp4") => "mp4",
        _ if m.contains("webm") => "webm",
        _ if m.contains("quicktime") => "mov",
        _ if m.contains("wav") || m.contains("wave") => "wav",
        _ if m.contains("mpeg") || m.contains("mp3") => "mp3",
        _ if m.contains("flac") => "flac",
        _ if m.contains("ogg") || m.contains("opus") => "ogg",
        _ if m.contains("aac") => "aac",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_messages_from_provider_error_envelopes() {
        assert_eq!(
            extract_error_message(br#"{"error":{"message":"bad key","type":"x"}}"#),
            "bad key"
        );
        assert_eq!(
            extract_error_message(br#"{"error":"model not found"}"#),
            "model not found"
        );
        assert_eq!(extract_error_message(br#"{"detail":"nope"}"#), "nope");
        assert_eq!(extract_error_message(b"plain text"), "plain text");
    }

    #[test]
    fn decodes_base64_with_or_without_data_url_prefix() {
        assert_eq!(decode_b64("aGk=").unwrap(), b"hi");
        assert_eq!(decode_b64("data:image/png;base64,aGk=").unwrap(), b"hi");
        assert!(decode_b64("!!").is_err());
    }

    #[test]
    fn maps_mime_to_extension() {
        assert_eq!(ext_for_mime("image/png"), "png");
        assert_eq!(ext_for_mime("audio/mpeg"), "mp3");
        assert_eq!(ext_for_mime("video/mp4"), "mp4");
        assert_eq!(ext_for_mime("audio/wav"), "wav");
    }
}
