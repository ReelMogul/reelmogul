// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Dev/test-only loopback HTTP IPC & media harness for Tier 2 headless Playwright E2E.
//!
//! Exposes the exact same `reelmogul-core` operations as `reelmogul-desktop`
//! over `POST http://127.0.0.1:<port>/ipc/{cmd}` and Range-capable media over
//! `GET http://127.0.0.1:<port>/media/{sha256}`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use reelmogul_core::{BlobSlice, StudioSettings, StudioStore, read_blob_range};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_http::cors::CorsLayer;

const PORT_ENV: &str = "REELMOGUL_HARNESS_PORT";
const ORIGIN_ENV: &str = "REELMOGUL_ALLOWED_ORIGIN";
const DEFAULT_PORT: u16 = 1421;
const DEFAULT_ORIGIN: &str = "http://127.0.0.1:1420";

#[derive(Clone)]
struct HarnessState {
    store: Arc<StudioStore>,
    media_base_url: String,
}

#[derive(Deserialize)]
struct CreateProjectArgs {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize)]
struct UpdateSettingsArgs {
    settings: StudioSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportMediaFileArgs {
    path: String,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportMediaBase64Args {
    filename: String,
    data_base64: String,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateDemoVideoArgs {
    #[serde(default)]
    project_id: Option<String>,
    label: String,
    color_hex: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListMediaAssetsArgs {
    #[serde(default)]
    project_id: Option<String>,
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn serve_media(
    State(state): State<HarnessState>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
) -> Response<Body> {
    let store = Arc::clone(&state.store);
    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let result = tokio::task::spawn_blocking(move || {
        let (path, mime) = store.resolve_blob(&sha256)?;
        let slice = read_blob_range(&path, range_hdr.as_deref())?;
        Ok::<_, reelmogul_core::CoreError>((mime, slice))
    })
    .await;

    match result {
        Ok(Ok((mime, BlobSlice::Full { bytes, total_size }))) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, total_size.to_string())
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(Body::from(bytes))
            .expect("200 response"),
        Ok(Ok((
            mime,
            BlobSlice::Partial {
                bytes,
                start,
                end,
                total_size,
            },
        ))) => Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total_size}"),
            )
            .header(header::CONTENT_LENGTH, bytes.len().to_string())
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(Body::from(bytes))
            .expect("206 response"),
        Ok(Ok((_, BlobSlice::RangeNotSatisfiable { total_size }))) => Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_size}"))
            .body(Body::empty())
            .expect("416 response"),
        _ => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("media blob not found"))
            .expect("404 response"),
    }
}

async fn dispatch_ipc(
    State(state): State<HarnessState>,
    Path(cmd): Path<String>,
    Json(args): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let store = Arc::clone(&state.store);
    match cmd.as_str() {
        "ping" => {
            let media_base_url = state.media_base_url.clone();
            run_blocking(move || {
                let mut info = store.ping()?;
                info.media_base_url = media_base_url;
                Ok::<_, reelmogul_core::CoreError>(info)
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
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "err": format!("unknown IPC command: {other}") })),
        ),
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
        Ok(res) => to_ipc_response(res),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "err": format!("task join error: {err}") })),
        ),
    }
}

fn to_ipc_response<T: serde::Serialize, E: std::fmt::Display>(
    result: Result<T, E>,
) -> (StatusCode, Json<Value>) {
    match result {
        Ok(value) => (StatusCode::OK, Json(json!({ "ok": value }))),
        Err(err) => (StatusCode::OK, Json(json!({ "err": err.to_string() }))),
    }
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var(PORT_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);

    let allowed_origin = std::env::var(ORIGIN_ENV).unwrap_or_else(|_| DEFAULT_ORIGIN.to_string());
    let origin_header = HeaderValue::from_str(&allowed_origin)
        .expect("REELMOGUL_ALLOWED_ORIGIN must be a valid HTTP header value");

    let store = StudioStore::open_default().expect("failed to initialize studio storage");
    let data_dir = store.data_dir().display().to_string();

    let cors = CorsLayer::new()
        .allow_origin(origin_header)
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE, header::RANGE])
        .expose_headers([
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
            header::CONTENT_LENGTH,
        ]);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let media_base_url = format!("http://{addr}/media");

    let app = Router::new()
        .route("/health", get(health))
        .route("/ipc/{cmd}", post(dispatch_ipc))
        .route("/media/{sha256}", get(serve_media))
        .layer(cors)
        .with_state(HarnessState {
            store: Arc::new(store),
            media_base_url,
        });

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind test harness port");

    println!("reelmogul-test-harness listening on http://{addr} (data_dir={data_dir})");

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("test harness server error");
}
