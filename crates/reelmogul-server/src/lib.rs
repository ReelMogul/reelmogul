// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Unified local HTTP API and Range-capable media server for ReelMogul Studio.
//!
//! Runs either embedded in-process inside `reelmogul-desktop` (ephemeral loopback
//! port, per-launch 256-bit capability token) or as a standalone headless binary
//! (`reelmogul-server`) for automated tests, CLI workflows, and future MCP access.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};
use axum::middleware::{self, Next};
use axum::routing::{get, post};
use axum::{Json, response::IntoResponse};
use base64::Engine as _;
use reelmogul_core::{
    AssemblyConfig, BlobSlice, CoreError, CreateElementRequest, CreateVideoRequest, DirectionScope,
    ElementKind, ElementLifecycle, GenerationJobResult, MediaAsset, Modality, ParsedRange,
    ProposedChange, SecretStore, StudioSettings, StudioStore, SubmitJobRequest,
    UpdateAssemblyRequest, UpdateElementRequest, UpdateShotRequest, UpsertCreativeDirectionRequest,
    UpsertProjectBibleRequest, parse_byte_range_rfc9110, read_blob_range, style_presets,
    test_provider_connection,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use tokio_util::io::ReaderStream;
use tower_http::cors::{AllowOrigin, CorsLayer};

/// Explicit maximum JSON API body size (64 MiB — accommodates base64 uploads up to 48 MiB).
const MAX_API_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Connection descriptor returned to the desktop WebView (via Tauri IPC) or
/// test harness so the frontend can authenticate against the local server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ServerConnection {
    /// Loopback server base URL, e.g. `http://127.0.0.1:54321`.
    pub base_url: String,
    /// Per-session 256-bit Bearer token required on `/api/*`.
    pub token: String,
    /// Authenticated media base URL (`{base_url}/m/{token}`) for `<img>/<video>/<audio>`.
    pub media_base_url: String,
}

#[derive(Clone)]
struct AppServerState {
    store: Arc<StudioStore>,
    secrets: Arc<SecretStore>,
    token: String,
    media_base_url: String,
    allowed_hosts: Arc<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectArgs {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSettingsArgs {
    settings: StudioSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ImportMediaFileArgs {
    path: String,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ImportMediaBase64Args {
    filename: String,
    data_base64: String,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct CreateDemoVideoArgs {
    #[serde(default)]
    project_id: Option<String>,
    label: String,
    color_hex: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ListMediaAssetsArgs {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct SetProviderSecretArgs {
    provider_id: String,
    api_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ProviderIdArgs {
    provider_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct UpdateProviderConfigArgs {
    provider_id: String,
    base_url: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct UpdateModalityRouteArgs {
    modality: Modality,
    provider_id: String,
    model_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct TestProviderArgs {
    provider_id: String,
    #[serde(default)]
    base_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct UpdateBudgetLimitArgs {
    limit_cents: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct EstimateJobCostArgs {
    modality: Modality,
    #[serde(default = "default_item_count")]
    item_count: u32,
    #[serde(default = "default_duration_secs")]
    duration_secs: f32,
    #[serde(default)]
    provider_override: Option<String>,
}

fn default_item_count() -> u32 {
    1
}

fn default_duration_secs() -> f32 {
    2.0
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ListJobsArgs {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default = "default_jobs_limit")]
    limit: u32,
}

fn default_jobs_limit() -> u32 {
    50
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct RetryJobArgs {
    job_id: String,
    #[serde(default)]
    confirm_paid: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct JobIdArgs {
    job_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ListElementsArgs {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default = "default_true")]
    include_attachments: bool,
    #[serde(default)]
    kind: Option<ElementKind>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct GetElementArgs {
    element_id: String,
    #[serde(default)]
    revision: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct SetElementLifecycleArgs {
    element_id: String,
    lifecycle: ElementLifecycle,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct AddElementAssetArgs {
    element_id: String,
    asset_id: String,
    #[serde(default)]
    angle_label: String,
    #[serde(default)]
    make_cover: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct SetElementCoverArgs {
    element_id: String,
    element_asset_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct CreateCollectionArgs {
    #[serde(default)]
    project_id: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ListCollectionsArgs {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default = "default_true")]
    include_attachments: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct CollectionItemArgs {
    collection_id: String,
    item_type: String,
    item_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ProjectAttachmentArgs {
    project_id: String,
    target_type: String,
    target_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ProjectIdOnlyArgs {
    project_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct GetCreativeDirectionArgs {
    project_id: String,
    scope_kind: DirectionScope,
    scope_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct GetEffectiveDirectionArgs {
    project_id: String,
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    scene_id: Option<String>,
    #[serde(default)]
    shot_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct VideoIdOnlyArgs {
    video_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct UpdateVideoScriptArgs {
    video_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    synopsis: Option<String>,
    script_text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct AnalyzeVideoScriptArgs {
    video_id: String,
    #[serde(default = "default_true")]
    auto_create_elements: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct CreateShotArgs {
    scene_id: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_shot_dur")]
    duration_ms: u32,
}

fn default_shot_dur() -> u32 {
    2500
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct SetShotStillArgs {
    shot_id: String,
    asset_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct GenerateShotStillArgs {
    shot_id: String,
    #[serde(default)]
    confirm_paid: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ShotIdOnlyArgs {
    shot_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct TakeIdOnlyArgs {
    take_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct CreateTakeArgs {
    shot_id: String,
    modality: String,
    asset_id: String,
    #[serde(default)]
    notes: String,
    #[serde(default = "default_true")]
    auto_select: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct UpdateTakeTrimArgs {
    take_id: String,
    trim_in_ms: u32,
    #[serde(default)]
    trim_out_ms: Option<u32>,
    #[serde(default)]
    notes: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct GenerateShotTakeArgs {
    shot_id: String,
    modality: String,
    #[serde(default)]
    confirm_paid: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct GenerateVideoAudioArgs {
    video_id: String,
    modality: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    confirm_paid: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ProposeDirectorArgs {
    project_id: String,
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    selected_shot_id: Option<String>,
    note: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ApplyDirectorArgs {
    project_id: String,
    changes: Vec<ProposedChange>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ImportArchiveBase64Args {
    data_base64: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
struct ExportLibraryArgs {
    #[serde(default)]
    element_ids: Vec<String>,
    #[serde(default)]
    collection_ids: Vec<String>,
}

/// Combined response when assembling a Master Cut MP4.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AssembleMasterResult {
    pub asset: MediaAsset,
    pub assembly: AssemblyConfig,
}

/// Combined response when generating a Music or SFX track for an Assembly.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AssemblyTrackResult {
    pub assembly: AssemblyConfig,
    pub job_result: GenerationJobResult,
}

/// Downloadable base64-encoded `.rmproject` or `.rmlibrary` archive payload.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ExportArchiveResult {
    pub filename: String,
    pub byte_size: String,
    pub data_base64: String,
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// Blocks DNS-rebinding attacks by failing closed unless `Host` is present,
/// valid ASCII, and matches the bound loopback address (`127.0.0.1:<port>` or
/// `localhost:<port>`).
async fn verify_host(
    State(state): State<AppServerState>,
    req: Request,
    next: Next,
) -> Response<Body> {
    let valid = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|host| {
            state
                .allowed_hosts
                .iter()
                .any(|h| h.eq_ignore_ascii_case(host))
        });

    if !valid {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from("invalid host header"))
            .expect("403 response");
    }
    next.run(req).await
}

/// Enforces `Authorization: Bearer <token>` on `/api/*` endpoints.
async fn verify_bearer(
    State(state): State<AppServerState>,
    req: Request,
    next: Next,
) -> Response<Body> {
    if req.method() == Method::OPTIONS {
        return next.run(req).await;
    }
    let auth = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    match auth {
        Some(provided) if constant_time_eq(provided, &state.token) => next.run(req).await,
        _ => Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"err":"unauthorized"}"#))
            .expect("401 response"),
    }
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

fn safe_content_type(mime_type: &str) -> HeaderValue {
    match mime_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => HeaderValue::from_static("image/png"),
        "image/jpeg" => HeaderValue::from_static("image/jpeg"),
        "image/webp" => HeaderValue::from_static("image/webp"),
        "image/gif" => HeaderValue::from_static("image/gif"),
        "video/mp4" => HeaderValue::from_static("video/mp4"),
        "video/webm" => HeaderValue::from_static("video/webm"),
        "video/quicktime" => HeaderValue::from_static("video/quicktime"),
        "audio/wav" | "audio/x-wav" => HeaderValue::from_static("audio/wav"),
        "audio/mpeg" => HeaderValue::from_static("audio/mpeg"),
        "audio/mp4" => HeaderValue::from_static("audio/mp4"),
        "audio/ogg" => HeaderValue::from_static("audio/ogg"),
        "audio/flac" => HeaderValue::from_static("audio/flac"),
        "audio/webm" => HeaderValue::from_static("audio/webm"),
        _ => HeaderValue::from_static("application/octet-stream"),
    }
}

const MEDIA_CSP_SANDBOX: &str = "default-src 'none'; sandbox";

async fn serve_media(
    State(state): State<AppServerState>,
    method: Method,
    Path((token, sha256)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response<Body> {
    if !constant_time_eq(&token, &state.token) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Body::from("forbidden"))
            .expect("403 response");
    }

    let store = Arc::clone(&state.store);
    let sha_lookup = sha256.clone();
    let resolved = tokio::task::spawn_blocking(move || store.resolve_blob(&sha_lookup)).await;
    let (blob_path, mime_type) = match resolved {
        Ok(Ok(found)) => found,
        Ok(Err(_)) => {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("media blob not found"))
                .expect("404 response");
        }
        Err(_) => {
            return Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Body::from("media worker error"))
                .expect("500 response");
        }
    };

    let content_type = safe_content_type(&mime_type);
    let Ok(meta) = tokio::fs::metadata(&blob_path).await else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from("media blob not found"))
            .expect("404 response");
    };
    let total_size = meta.len();

    // Short-circuit HEAD requests with headers only (zero file bytes read).
    if method == Method::HEAD {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, total_size.to_string())
            .header(
                header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            )
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CONTENT_SECURITY_POLICY, MEDIA_CSP_SANDBOX)
            .body(Body::empty())
            .expect("HEAD response");
    }

    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if let Some(ref hdr) = range_hdr {
        match parse_byte_range_rfc9110(hdr, total_size) {
            ParsedRange::Unsatisfiable => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total_size}"))
                    .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                    .body(Body::empty())
                    .expect("416 response");
            }
            ParsedRange::Satisfiable { .. } => {
                let path_for_read = blob_path.clone();
                let hdr_owned = hdr.clone();
                let slice = tokio::task::spawn_blocking(move || {
                    read_blob_range(&path_for_read, Some(&hdr_owned))
                })
                .await;
                return match slice {
                    Ok(Ok(BlobSlice::Partial {
                        bytes,
                        start,
                        end,
                        total_size,
                    })) => Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, content_type)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{total_size}"),
                        )
                        .header(header::CONTENT_LENGTH, bytes.len().to_string())
                        .header(
                            header::CACHE_CONTROL,
                            "private, max-age=31536000, immutable",
                        )
                        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                        .header(header::CONTENT_SECURITY_POLICY, MEDIA_CSP_SANDBOX)
                        .body(Body::from(bytes))
                        .expect("206 response"),
                    Ok(Ok(BlobSlice::RangeNotSatisfiable { total_size })) => Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .header(header::CONTENT_RANGE, format!("bytes */{total_size}"))
                        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                        .body(Body::empty())
                        .expect("416 response"),
                    _ => Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(Body::from("failed to read media range"))
                        .expect("500 response"),
                };
            }
            ParsedRange::Ignore => {
                // Fall through to streaming 200 OK per RFC 9110 §14.1.1 / §14.2.
            }
        }
    }

    // Stream full 200 OK response directly from disk so multi-GB media never buffers in RAM.
    let Ok(file) = tokio::fs::File::open(&blob_path).await else {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from("failed to open media blob"))
            .expect("500 response");
    };
    let stream = ReaderStream::new(file);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total_size.to_string())
        .header(
            header::CACHE_CONTROL,
            "private, max-age=31536000, immutable",
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, MEDIA_CSP_SANDBOX)
        .body(Body::from_stream(stream))
        .expect("200 streaming response")
}

async fn dispatch_api(
    State(state): State<AppServerState>,
    Path(cmd): Path<String>,
    Json(args): Json<Value>,
) -> impl IntoResponse {
    let store = Arc::clone(&state.store);
    match cmd.as_str() {
        "ping" => {
            let media_base_url = state.media_base_url.clone();
            run_blocking(move || {
                let mut info = store.ping()?;
                info.media_base_url = media_base_url;
                Ok::<_, CoreError>(info)
            })
            .await
        }
        "get_settings" => run_blocking(move || store.get_settings()).await,
        "update_settings" => match serde_json::from_value::<UpdateSettingsArgs>(args) {
            Ok(parsed) => run_blocking(move || store.update_settings(parsed.settings)).await,
            Err(err) => bad_args(err),
        },
        "list_projects" => run_blocking(move || store.list_projects()).await,
        "create_project" => match serde_json::from_value::<CreateProjectArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.create_project_with_description(
                        &parsed.name,
                        parsed.description.as_deref().unwrap_or(""),
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "import_media_file" => match serde_json::from_value::<ImportMediaFileArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.import_media_file(
                        &parsed.path,
                        parsed.project_id.as_deref(),
                        "uploaded",
                        "{}",
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "import_media_base64" => match serde_json::from_value::<ImportMediaBase64Args>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.import_media_base64(
                        &parsed.filename,
                        &parsed.data_base64,
                        parsed.project_id.as_deref(),
                        "uploaded",
                        "{}",
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "create_demo_video" => match serde_json::from_value::<CreateDemoVideoArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.create_demo_video_asset(
                        parsed.project_id.as_deref(),
                        &parsed.label,
                        &parsed.color_hex,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "list_media_assets" => match serde_json::from_value::<ListMediaAssetsArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.list_media_assets(parsed.project_id.as_deref())).await
            }
            Err(err) => bad_args(err),
        },
        "get_provider_overview" => {
            let secrets = Arc::clone(&state.secrets);
            run_blocking(move || store.get_provider_overview(&secrets)).await
        }
        "set_provider_secret" => match serde_json::from_value::<SetProviderSecretArgs>(args) {
            Ok(parsed) => {
                let secrets = Arc::clone(&state.secrets);
                run_blocking(move || secrets.set_secret(&parsed.provider_id, &parsed.api_key)).await
            }
            Err(err) => bad_args(err),
        },
        "delete_provider_secret" => match serde_json::from_value::<ProviderIdArgs>(args) {
            Ok(parsed) => {
                let secrets = Arc::clone(&state.secrets);
                run_blocking(move || secrets.delete_secret(&parsed.provider_id)).await
            }
            Err(err) => bad_args(err),
        },
        "update_provider_config" => {
            match serde_json::from_value::<UpdateProviderConfigArgs>(args) {
                Ok(parsed) => {
                    run_blocking(move || {
                        store.update_provider_config(
                            &parsed.provider_id,
                            &parsed.base_url,
                            parsed.enabled,
                        )
                    })
                    .await
                }
                Err(err) => bad_args(err),
            }
        }
        "update_modality_route" => match serde_json::from_value::<UpdateModalityRouteArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.update_modality_route(
                        parsed.modality,
                        &parsed.provider_id,
                        &parsed.model_id,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "apply_provider_preset_routes" => match serde_json::from_value::<ProviderIdArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.apply_provider_preset_routes(&parsed.provider_id)).await
            }
            Err(err) => bad_args(err),
        },
        "test_provider_connection" => match serde_json::from_value::<TestProviderArgs>(args) {
            Ok(parsed) => {
                let store_lookup = Arc::clone(&store);
                let secrets_lookup = Arc::clone(&state.secrets);
                let pid = parsed.provider_id.clone();
                let override_url = parsed.base_url.clone();
                let prep = tokio::task::spawn_blocking(move || {
                    let saved_cfg = store_lookup.get_provider_config(&pid)?;
                    let effective_url = override_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&saved_cfg.base_url)
                        .to_string();
                    let allow_key = pid == "gemini"
                        || effective_url == saved_cfg.base_url
                        || effective_url.starts_with("https://");
                    let api_key = if pid == "demo" || !allow_key {
                        None
                    } else {
                        secrets_lookup.get_secret(&pid)?
                    };
                    Ok::<_, CoreError>((effective_url, api_key))
                })
                .await;

                match prep {
                    Ok(Ok((base_url, api_key))) => api_result(
                        test_provider_connection(
                            &parsed.provider_id,
                            &base_url,
                            api_key.as_deref(),
                        )
                        .await,
                    ),
                    Ok(Err(err)) => api_result::<(), _>(Err(err)),
                    Err(err) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "err": format!("task join error: {err}") })),
                    ),
                }
            }
            Err(err) => bad_args(err),
        },
        "get_budget_summary" => run_blocking(move || store.get_budget_summary()).await,
        "update_budget_limit" => match serde_json::from_value::<UpdateBudgetLimitArgs>(args) {
            Ok(parsed) => run_blocking(move || store.update_budget_limit(parsed.limit_cents)).await,
            Err(err) => bad_args(err),
        },
        "estimate_job_cost" => match serde_json::from_value::<EstimateJobCostArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.estimate_job_cost(
                        parsed.modality,
                        parsed.item_count,
                        parsed.duration_secs,
                        parsed.provider_override.as_deref(),
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "list_jobs" => match serde_json::from_value::<ListJobsArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.list_jobs(parsed.project_id.as_deref(), parsed.limit))
                    .await
            }
            Err(err) => bad_args(err),
        },
        "submit_generation_job" => match serde_json::from_value::<SubmitJobRequest>(args) {
            Ok(parsed) => api_result(store.run_generation_job(&state.secrets, parsed).await),
            Err(err) => bad_args(err),
        },
        "retry_job" => match serde_json::from_value::<RetryJobArgs>(args) {
            Ok(parsed) => api_result(
                store
                    .retry_job(&state.secrets, &parsed.job_id, parsed.confirm_paid)
                    .await,
            ),
            Err(err) => bad_args(err),
        },
        "cancel_job" => match serde_json::from_value::<JobIdArgs>(args) {
            Ok(parsed) => run_blocking(move || store.cancel_job(&parsed.job_id)).await,
            Err(err) => bad_args(err),
        },
        "create_library_element" => match serde_json::from_value::<CreateElementRequest>(args) {
            Ok(parsed) => run_blocking(move || store.create_library_element(parsed)).await,
            Err(err) => bad_args(err),
        },
        "list_library_elements" => match serde_json::from_value::<ListElementsArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.list_library_elements(
                        parsed.project_id.as_deref(),
                        parsed.include_attachments,
                        parsed.kind,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "get_library_element" => match serde_json::from_value::<GetElementArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || match parsed.revision {
                    Some(rev) => store.get_library_element_revision(&parsed.element_id, rev),
                    None => store.get_library_element(&parsed.element_id),
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "update_library_element" => match serde_json::from_value::<UpdateElementRequest>(args) {
            Ok(parsed) => run_blocking(move || store.update_library_element(parsed)).await,
            Err(err) => bad_args(err),
        },
        "set_element_lifecycle" => match serde_json::from_value::<SetElementLifecycleArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.set_element_lifecycle(&parsed.element_id, parsed.lifecycle)
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "add_element_asset" => match serde_json::from_value::<AddElementAssetArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.add_element_asset(
                        &parsed.element_id,
                        &parsed.asset_id,
                        &parsed.angle_label,
                        parsed.make_cover,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "set_element_cover" => match serde_json::from_value::<SetElementCoverArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.set_element_cover(&parsed.element_id, &parsed.element_asset_id)
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "create_collection" => match serde_json::from_value::<CreateCollectionArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.create_collection(
                        parsed.project_id.as_deref(),
                        &parsed.name,
                        &parsed.description,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "list_collections" => match serde_json::from_value::<ListCollectionsArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.list_collections(parsed.project_id.as_deref(), parsed.include_attachments)
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "add_collection_item" => match serde_json::from_value::<CollectionItemArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.add_collection_item(
                        &parsed.collection_id,
                        &parsed.item_type,
                        &parsed.item_id,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "remove_collection_item" => match serde_json::from_value::<CollectionItemArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.remove_collection_item(
                        &parsed.collection_id,
                        &parsed.item_type,
                        &parsed.item_id,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "attach_to_project" => match serde_json::from_value::<ProjectAttachmentArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.attach_to_project(
                        &parsed.project_id,
                        &parsed.target_type,
                        &parsed.target_id,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "list_project_attachments" => match serde_json::from_value::<ProjectIdOnlyArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.list_project_attachments(&parsed.project_id)).await
            }
            Err(err) => bad_args(err),
        },
        "detach_from_project" => match serde_json::from_value::<ProjectAttachmentArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.detach_from_project(
                        &parsed.project_id,
                        &parsed.target_type,
                        &parsed.target_id,
                    )?;
                    Ok::<_, CoreError>(true)
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "list_style_presets" => (StatusCode::OK, Json(json!({ "ok": style_presets() }))),
        "get_creative_direction" => {
            match serde_json::from_value::<GetCreativeDirectionArgs>(args) {
                Ok(parsed) => {
                    run_blocking(move || {
                        store.get_creative_direction(
                            &parsed.project_id,
                            parsed.scope_kind,
                            &parsed.scope_id,
                        )
                    })
                    .await
                }
                Err(err) => bad_args(err),
            }
        }
        "upsert_creative_direction" => {
            match serde_json::from_value::<UpsertCreativeDirectionRequest>(args) {
                Ok(parsed) => run_blocking(move || store.upsert_creative_direction(parsed)).await,
                Err(err) => bad_args(err),
            }
        }
        "get_effective_direction" => {
            match serde_json::from_value::<GetEffectiveDirectionArgs>(args) {
                Ok(parsed) => {
                    run_blocking(move || {
                        store.get_effective_direction(
                            &parsed.project_id,
                            parsed.video_id.as_deref(),
                            parsed.scene_id.as_deref(),
                            parsed.shot_id.as_deref(),
                        )
                    })
                    .await
                }
                Err(err) => bad_args(err),
            }
        }
        "get_project_bible" => match serde_json::from_value::<ProjectIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.get_project_bible(&parsed.project_id)).await,
            Err(err) => bad_args(err),
        },
        "upsert_project_bible" => match serde_json::from_value::<UpsertProjectBibleRequest>(args) {
            Ok(parsed) => run_blocking(move || store.upsert_project_bible(parsed)).await,
            Err(err) => bad_args(err),
        },
        "create_video" => match serde_json::from_value::<CreateVideoRequest>(args) {
            Ok(parsed) => run_blocking(move || store.create_video(parsed)).await,
            Err(err) => bad_args(err),
        },
        "list_videos" => match serde_json::from_value::<ProjectIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.list_videos(&parsed.project_id)).await,
            Err(err) => bad_args(err),
        },
        "get_video_detail" => match serde_json::from_value::<VideoIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.get_video_detail(&parsed.video_id)).await,
            Err(err) => bad_args(err),
        },
        "update_video_script" => match serde_json::from_value::<UpdateVideoScriptArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.update_video_script(
                        &parsed.video_id,
                        parsed.title.as_deref(),
                        parsed.synopsis.as_deref(),
                        &parsed.script_text,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "analyze_video_script" => match serde_json::from_value::<AnalyzeVideoScriptArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.analyze_and_populate_video(&parsed.video_id, parsed.auto_create_elements)
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "create_shot" => match serde_json::from_value::<CreateShotArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.create_shot(
                        &parsed.scene_id,
                        &parsed.title,
                        &parsed.description,
                        parsed.duration_ms,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "update_shot" => match serde_json::from_value::<UpdateShotRequest>(args) {
            Ok(parsed) => run_blocking(move || store.update_shot(parsed)).await,
            Err(err) => bad_args(err),
        },
        "set_shot_still" => match serde_json::from_value::<SetShotStillArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.set_shot_still(&parsed.shot_id, &parsed.asset_id)).await
            }
            Err(err) => bad_args(err),
        },
        "generate_shot_still" => match serde_json::from_value::<GenerateShotStillArgs>(args) {
            Ok(parsed) => {
                let store_ctx = Arc::clone(&store);
                let shot_id = parsed.shot_id.clone();
                let ctx_res = tokio::task::spawn_blocking(move || {
                    store_ctx.build_shot_generation_context(&shot_id)
                })
                .await;
                match ctx_res {
                    Ok(Ok((project_id, prompt, negative_prompt, reference_asset_ids))) => {
                        let job_res = store
                            .run_generation_job(
                                &state.secrets,
                                SubmitJobRequest {
                                    project_id: Some(project_id),
                                    target_kind: "storyboard_still".to_string(),
                                    target_id: Some(parsed.shot_id.clone()),
                                    modality: Modality::Image,
                                    prompt,
                                    negative_prompt,
                                    reference_asset_ids,
                                    provider_override: None,
                                    model_override: None,
                                    duration_secs: None,
                                    color_hex: None,
                                    confirm_paid: parsed.confirm_paid,
                                },
                            )
                            .await;
                        match job_res {
                            Ok(res) => {
                                if let Some(asset) = res.output_asset {
                                    let shot_id2 = parsed.shot_id.clone();
                                    let asset_id = asset.id.clone();
                                    run_blocking(move || store.set_shot_still(&shot_id2, &asset_id))
                                        .await
                                } else {
                                    api_result::<(), _>(Err(CoreError::Provider(
                                        res.job.error_message.unwrap_or_else(|| {
                                            "storyboard still generation did not produce an image"
                                                .to_string()
                                        }),
                                    )))
                                }
                            }
                            Err(err) => api_result::<(), _>(Err(err)),
                        }
                    }
                    Ok(Err(err)) => api_result::<(), _>(Err(err)),
                    Err(err) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "err": format!("task join error: {err}") })),
                    ),
                }
            }
            Err(err) => bad_args(err),
        },
        "render_video_animatic" => match serde_json::from_value::<VideoIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.render_video_animatic(&parsed.video_id)).await,
            Err(err) => bad_args(err),
        },
        "get_production_guide" => match serde_json::from_value::<ProjectIdOnlyArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.get_production_guide(&parsed.project_id)).await
            }
            Err(err) => bad_args(err),
        },
        "list_video_takes" => match serde_json::from_value::<VideoIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.list_video_takes(&parsed.video_id)).await,
            Err(err) => bad_args(err),
        },
        "list_shot_takes" => match serde_json::from_value::<ShotIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.list_shot_takes(&parsed.shot_id)).await,
            Err(err) => bad_args(err),
        },
        "create_take" => match serde_json::from_value::<CreateTakeArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.create_take(
                        &parsed.shot_id,
                        &parsed.modality,
                        &parsed.asset_id,
                        None,
                        &parsed.notes,
                        parsed.auto_select,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "select_take" => match serde_json::from_value::<TakeIdOnlyArgs>(args) {
            Ok(parsed) => run_blocking(move || store.select_take(&parsed.take_id)).await,
            Err(err) => bad_args(err),
        },
        "update_take_trim" => match serde_json::from_value::<UpdateTakeTrimArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.update_take_trim(
                        &parsed.take_id,
                        parsed.trim_in_ms,
                        parsed.trim_out_ms,
                        &parsed.notes,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "generate_shot_take" => match serde_json::from_value::<GenerateShotTakeArgs>(args) {
            Ok(parsed) => api_result(
                store
                    .generate_shot_take(
                        &state.secrets,
                        &parsed.shot_id,
                        &parsed.modality,
                        parsed.confirm_paid,
                    )
                    .await,
            ),
            Err(err) => bad_args(err),
        },
        "get_assembly" => match serde_json::from_value::<VideoIdOnlyArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || store.get_or_create_assembly(&parsed.video_id)).await
            }
            Err(err) => bad_args(err),
        },
        "update_assembly" => match serde_json::from_value::<UpdateAssemblyRequest>(args) {
            Ok(parsed) => run_blocking(move || store.update_assembly(parsed)).await,
            Err(err) => bad_args(err),
        },
        "generate_video_audio_track" => {
            match serde_json::from_value::<GenerateVideoAudioArgs>(args) {
                Ok(parsed) => {
                    let res = store
                        .generate_video_audio_track(
                            &state.secrets,
                            &parsed.video_id,
                            &parsed.modality,
                            &parsed.prompt,
                            parsed.confirm_paid,
                        )
                        .await
                        .map(|(assembly, job_result)| AssemblyTrackResult {
                            assembly,
                            job_result,
                        });
                    api_result(res)
                }
                Err(err) => bad_args(err),
            }
        }
        "assemble_video_master" => match serde_json::from_value::<VideoIdOnlyArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    let (asset, assembly) = store.assemble_video_master(&parsed.video_id)?;
                    Ok::<_, CoreError>(AssembleMasterResult { asset, assembly })
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "propose_director_changes" => match serde_json::from_value::<ProposeDirectorArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.propose_director_changes(
                        &parsed.project_id,
                        parsed.video_id.as_deref(),
                        parsed.selected_shot_id.as_deref(),
                        &parsed.note,
                    )
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "apply_director_proposal" => match serde_json::from_value::<ApplyDirectorArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    store.apply_director_proposal(&parsed.project_id, &parsed.changes)
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "export_rmproject_base64" => match serde_json::from_value::<ProjectIdOnlyArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    let proj = store
                        .list_projects()?
                        .into_iter()
                        .find(|p| p.id == parsed.project_id)
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("project {}", parsed.project_id))
                        })?;
                    let bytes = store.export_rmproject_bytes(&parsed.project_id)?;
                    let slug: String = proj
                        .name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_lowercase()
                            } else {
                                '-'
                            }
                        })
                        .collect();
                    let clean = slug.trim_matches('-');
                    let filename = if clean.is_empty() {
                        "project.rmproject".to_string()
                    } else {
                        format!("{clean}.rmproject")
                    };
                    Ok::<_, CoreError>(ExportArchiveResult {
                        filename,
                        byte_size: bytes.len().to_string(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                    })
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "import_rmproject_base64" => {
            match serde_json::from_value::<ImportArchiveBase64Args>(args) {
                Ok(parsed) => {
                    run_blocking(move || {
                        let trimmed = parsed.data_base64.trim();
                        if trimmed.len()
                            > reelmogul_core::storage::MAX_BASE64_UPLOAD_BYTES * 4 / 3 + 16
                        {
                            return Err(CoreError::InvalidInput(
                                "archive upload exceeds maximum allowed size (48 MiB)".to_string(),
                            ));
                        }
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(trimmed)
                            .map_err(|e| CoreError::InvalidInput(format!("invalid base64: {e}")))?;
                        if bytes.len() > reelmogul_core::storage::MAX_BASE64_UPLOAD_BYTES {
                            return Err(CoreError::InvalidInput(
                                "decoded archive exceeds maximum allowed size (48 MiB)".to_string(),
                            ));
                        }
                        store.import_rmproject_bytes(&bytes)
                    })
                    .await
                }
                Err(err) => bad_args(err),
            }
        }
        "export_rmlibrary_base64" => match serde_json::from_value::<ExportLibraryArgs>(args) {
            Ok(parsed) => {
                run_blocking(move || {
                    let bytes = store
                        .export_rmlibrary_bytes(&parsed.element_ids, &parsed.collection_ids)?;
                    Ok::<_, CoreError>(ExportArchiveResult {
                        filename: "reelmogul-library.rmlibrary".to_string(),
                        byte_size: bytes.len().to_string(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                    })
                })
                .await
            }
            Err(err) => bad_args(err),
        },
        "import_rmlibrary_base64" => {
            match serde_json::from_value::<ImportArchiveBase64Args>(args) {
                Ok(parsed) => {
                    run_blocking(move || {
                        let trimmed = parsed.data_base64.trim();
                        if trimmed.len()
                            > reelmogul_core::storage::MAX_BASE64_UPLOAD_BYTES * 4 / 3 + 16
                        {
                            return Err(CoreError::InvalidInput(
                                "archive upload exceeds maximum allowed size (48 MiB)".to_string(),
                            ));
                        }
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(trimmed)
                            .map_err(|e| CoreError::InvalidInput(format!("invalid base64: {e}")))?;
                        if bytes.len() > reelmogul_core::storage::MAX_BASE64_UPLOAD_BYTES {
                            return Err(CoreError::InvalidInput(
                                "decoded archive exceeds maximum allowed size (48 MiB)".to_string(),
                            ));
                        }
                        store.import_rmlibrary_bytes(&bytes)
                    })
                    .await
                }
                Err(err) => bad_args(err),
            }
        }
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "err": format!("unknown API command: {other}") })),
        ),
    }
}

fn api_result<T, E>(res: Result<T, E>) -> (StatusCode, Json<Value>)
where
    T: serde::Serialize,
    E: std::fmt::Display,
{
    match res {
        Ok(value) => (StatusCode::OK, Json(json!({ "ok": value }))),
        Err(err) => (StatusCode::OK, Json(json!({ "err": err.to_string() }))),
    }
}

fn bad_args(err: serde_json::Error) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "err": format!("invalid arguments: {err}") })),
    )
}

async fn run_blocking<T, E, F>(f: F) -> (StatusCode, Json<Value>)
where
    T: serde::Serialize + Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(value)) => (StatusCode::OK, Json(json!({ "ok": value }))),
        Ok(Err(err)) => (StatusCode::OK, Json(json!({ "err": err.to_string() }))),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "err": format!("task join error: {err}") })),
        ),
    }
}

fn build_cors(extra_origin: Option<&str>) -> CorsLayer {
    let mut allowed: Vec<HeaderValue> = vec![
        HeaderValue::from_static("tauri://localhost"),
        HeaderValue::from_static("http://tauri.localhost"),
        HeaderValue::from_static("https://tauri.localhost"),
    ];
    #[cfg(debug_assertions)]
    {
        allowed.push(HeaderValue::from_static("http://127.0.0.1:1420"));
        allowed.push(HeaderValue::from_static("http://localhost:1420"));
    }
    if let Some(origin) = extra_origin
        && let Ok(val) = HeaderValue::from_str(origin.trim())
    {
        allowed.push(val);
    }

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed))
        .allow_methods([Method::GET, Method::POST, Method::HEAD, Method::OPTIONS])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::RANGE])
        .expose_headers([
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
            header::CONTENT_LENGTH,
        ])
}

/// Builds the Axum router bound to `addr` with the given capability `token`.
pub fn build_router(
    store: Arc<StudioStore>,
    addr: SocketAddr,
    token: String,
    extra_origin: Option<&str>,
) -> Router {
    let media_base_url = format!("http://{addr}/m/{token}");
    let allowed_hosts = Arc::new(vec![
        format!("127.0.0.1:{}", addr.port()),
        format!("localhost:{}", addr.port()),
    ]);
    let state = AppServerState {
        store,
        secrets: Arc::new(SecretStore::open_default()),
        token,
        media_base_url,
        allowed_hosts,
    };

    let api_routes = Router::new()
        .route("/api/{cmd}", post(dispatch_api))
        .layer(DefaultBodyLimit::max(MAX_API_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), verify_bearer));

    Router::new()
        .route("/health", get(health))
        .route("/m/{token}/{sha256}", get(serve_media))
        .merge(api_routes)
        .layer(build_cors(extra_origin))
        .layer(middleware::from_fn_with_state(state.clone(), verify_host))
        .with_state(state)
}

/// Binds synchronously on `127.0.0.1:<port>` (pass `0` for an ephemeral OS port)
/// and returns `(std_listener, ServerConnection, Router)` ready to serve on any
/// Tokio runtime (including `tauri::async_runtime::spawn`).
pub fn bind_loopback(
    store: Arc<StudioStore>,
    port: u16,
    token_override: Option<String>,
    extra_origin: Option<&str>,
) -> Result<(std::net::TcpListener, ServerConnection, Router), CoreError> {
    let token = match token_override {
        Some(t) if !t.trim().is_empty() => {
            let trimmed = t.trim();
            if !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(CoreError::InvalidInput(
                    "server token override must contain only ASCII letters, digits, '-' or '_'"
                        .to_string(),
                ));
            }
            trimmed.to_string()
        }
        _ => store.random_hex_token(32)?,
    };

    let listener = std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;

    let conn = ServerConnection {
        base_url: format!("http://{addr}"),
        media_base_url: format!("http://{addr}/m/{token}"),
        token: token.clone(),
    };
    let router = build_router(store, addr, token, extra_origin);
    Ok((listener, conn, router))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use reelmogul_core::{
        ApplyDirectorProposalResult, BudgetSummary, Collection, CollectionItem, CostEstimate,
        CreativeDirection, DirectorProposal, EffectiveDirection, ElementAsset, ElementRevision,
        GeneratedTakeResult, GenerationJob, GenerationJobResult, GuideStep, ImportLibraryResult,
        ImportProjectResult, JobStatus, LibraryElement, MediaAsset, MediaKind, ModalityRoute,
        PingInfo, ProductionGuide, Project, ProjectAttachment, ProjectBible, ProviderCapabilities,
        ProviderConfig, ProviderModelInfo, ProviderOverview, ProviderStatus, ProviderTestResult,
        Scene, ScriptBreakdownResult, SecretStatus, Shot, StudioSettings, StylePreset, Take, Video,
        VideoDetail,
    };
    use specta::Types;
    use specta_typescript::Typescript;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    async fn send_http(addr: SocketAddr, raw_req: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream.write_all(raw_req.as_bytes()).await.expect("write");
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.expect("read");
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn enforces_bearer_auth_host_check_and_range_media() {
        let dir = TempDir::new().expect("temp dir");
        let store = Arc::new(StudioStore::open_in_dir(dir.path()).expect("open store"));
        let clip = store
            .create_demo_video_asset(None, "Auth Test", "#f59e0b")
            .expect("demo clip");

        let (std_listener, conn, router) =
            bind_loopback(Arc::clone(&store), 0, None, None).expect("bind");
        let addr = std_listener.local_addr().expect("addr");
        let tokio_listener = tokio::net::TcpListener::from_std(std_listener).expect("tokio");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(tokio_listener, router).await;
        });

        // 1. Missing Bearer token -> 401
        let unauth = send_http(
            addr,
            &format!(
                "POST /api/ping HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                addr.port()
            ),
        )
        .await;
        assert!(unauth.starts_with("HTTP/1.1 401"), "got: {unauth}");

        // 2. DNS-rebinding Host header -> 403, and missing Host header -> 403 (fail closed)
        let bad_host = send_http(
            addr,
            "GET /health HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(bad_host.starts_with("HTTP/1.1 403"), "got: {bad_host}");

        let missing_host = send_http(addr, "GET /health HTTP/1.0\r\n\r\n").await;
        assert!(
            missing_host.starts_with("HTTP/1.0 403") || missing_host.starts_with("HTTP/1.1 403"),
            "missing host must fail closed: {missing_host}"
        );

        // 3. Valid Bearer token -> 200 OK with media_base_url
        let ok = send_http(
            addr,
            &format!(
                "POST /api/ping HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                addr.port(),
                conn.token
            ),
        )
        .await;
        assert!(ok.starts_with("HTTP/1.1 200"), "got: {ok}");
        assert!(ok.contains(&conn.media_base_url));

        // 4. Wrong media token -> 403
        let bad_media = send_http(
            addr,
            &format!(
                "GET /m/wrongtoken/{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                clip.blob_sha256,
                addr.port()
            ),
        )
        .await;
        assert!(bad_media.starts_with("HTTP/1.1 403"), "got: {bad_media}");

        // 5. Valid media token + Range header -> 206 Partial Content
        let range_ok = send_http(
            addr,
            &format!(
                "GET /m/{}/{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nRange: bytes=0-63\r\nConnection: close\r\n\r\n",
                conn.token,
                clip.blob_sha256,
                addr.port()
            ),
        )
        .await;
        assert!(range_ok.starts_with("HTTP/1.1 206"), "got: {range_ok}");
        assert!(range_ok.to_lowercase().contains("content-length: 64"));
        assert!(
            range_ok
                .to_lowercase()
                .contains("x-content-type-options: nosniff")
        );

        // 6. HEAD request returns 200 OK with Content-Length and empty body
        let head_ok = send_http(
            addr,
            &format!(
                "HEAD /m/{}/{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                conn.token,
                clip.blob_sha256,
                addr.port()
            ),
        )
        .await;
        assert!(head_ok.starts_with("HTTP/1.1 200"), "got: {head_ok}");
        assert!(
            head_ok
                .to_lowercase()
                .contains(&format!("content-length: {}", clip.byte_size))
        );
        assert!(head_ok.ends_with("\r\n\r\n"), "HEAD must have empty body");

        // 7. Unsupported multi-range header -> ignored (200 OK per RFC 9110)
        let multi_range = send_http(
            addr,
            &format!(
                "GET /m/{}/{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nRange: bytes=0-10, 20-30\r\nConnection: close\r\n\r\n",
                conn.token,
                clip.blob_sha256,
                addr.port()
            ),
        )
        .await;
        assert!(
            multi_range.starts_with("HTTP/1.1 200"),
            "multi-range must fall back to 200 OK: {}",
            &multi_range[..multi_range.len().min(200)]
        );

        server_task.abort();
    }

    #[test]
    fn typescript_api_types_are_up_to_date() {
        let types = Types::default()
            .register::<ServerConnection>()
            .register::<PingInfo>()
            .register::<Project>()
            .register::<MediaAsset>()
            .register::<MediaKind>()
            .register::<StudioSettings>()
            .register::<Modality>()
            .register::<ProviderModelInfo>()
            .register::<ProviderCapabilities>()
            .register::<ProviderConfig>()
            .register::<ModalityRoute>()
            .register::<SecretStatus>()
            .register::<ProviderStatus>()
            .register::<ProviderOverview>()
            .register::<ProviderTestResult>()
            .register::<BudgetSummary>()
            .register::<CostEstimate>()
            .register::<JobStatus>()
            .register::<GenerationJob>()
            .register::<SubmitJobRequest>()
            .register::<GenerationJobResult>()
            .register::<ElementKind>()
            .register::<ElementLifecycle>()
            .register::<ElementRevision>()
            .register::<ElementAsset>()
            .register::<LibraryElement>()
            .register::<CollectionItem>()
            .register::<Collection>()
            .register::<ProjectAttachment>()
            .register::<CreateElementRequest>()
            .register::<UpdateElementRequest>()
            .register::<DirectionScope>()
            .register::<StylePreset>()
            .register::<CreativeDirection>()
            .register::<UpsertCreativeDirectionRequest>()
            .register::<EffectiveDirection>()
            .register::<ProjectBible>()
            .register::<UpsertProjectBibleRequest>()
            .register::<Video>()
            .register::<Scene>()
            .register::<Shot>()
            .register::<VideoDetail>()
            .register::<ScriptBreakdownResult>()
            .register::<GuideStep>()
            .register::<ProductionGuide>()
            .register::<CreateVideoRequest>()
            .register::<UpdateShotRequest>()
            .register::<Take>()
            .register::<AssemblyConfig>()
            .register::<UpdateAssemblyRequest>()
            .register::<GeneratedTakeResult>()
            .register::<AssembleMasterResult>()
            .register::<AssemblyTrackResult>()
            .register::<ProposedChange>()
            .register::<DirectorProposal>()
            .register::<ApplyDirectorProposalResult>()
            .register::<ImportProjectResult>()
            .register::<ImportLibraryResult>()
            .register::<ExportArchiveResult>();

        let body = Typescript::default()
            .export(&types, specta_serde::Format)
            .expect("export typescript types");
        let generated = format!(
            "// Copyright 2026 Bloq Inc.\n// SPDX-License-Identifier: GPL-3.0-only\n// Auto-generated by reelmogul-server via specta. Do not edit manually.\n\n{body}"
        );

        let committed_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../frontend/src/api/types.ts");
        if std::env::var("REELMOGUL_UPDATE_BINDINGS").as_deref() == Ok("1") {
            if let Some(parent) = committed_path.parent() {
                std::fs::create_dir_all(parent).expect("create frontend/src/api");
            }
            std::fs::write(&committed_path, &generated).expect("write api/types.ts");
        }

        let committed = std::fs::read_to_string(&committed_path).unwrap_or_else(|e| {
            panic!(
                "missing {}: {e} (run REELMOGUL_UPDATE_BINDINGS=1 cargo test -p reelmogul-server)",
                committed_path.display()
            )
        });
        assert_eq!(
            committed, generated,
            "frontend/src/api/types.ts is out of date; run REELMOGUL_UPDATE_BINDINGS=1 cargo test -p reelmogul-server typescript_api_types_are_up_to_date"
        );
    }

    #[test]
    fn api_args_reject_unknown_fields() {
        let ok = serde_json::json!({ "name": "Frontier Station" });
        assert!(serde_json::from_value::<CreateProjectArgs>(ok).is_ok());

        let extra = serde_json::json!({ "name": "Frontier Station", "isAdmin": true });
        let err = serde_json::from_value::<CreateProjectArgs>(extra)
            .err()
            .expect("unknown field must be rejected");
        assert!(err.to_string().contains("unknown field"));
    }
}
