// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Dev/test-only loopback HTTP IPC harness for Tier 2 headless Playwright E2E.
//!
//! Exposes the exact same `reelmogul-core` operations as `reelmogul-desktop`
//! over `POST http://127.0.0.1:<port>/ipc/{cmd}` so Headless Chromium can drive
//! the real React frontend + real Rust core + real SQLite storage.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use reelmogul_core::StudioStore;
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
}

#[derive(Deserialize)]
struct CreateProjectArgs {
    name: String,
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn dispatch_ipc(
    State(state): State<HarnessState>,
    Path(cmd): Path<String>,
    Json(args): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let store = Arc::clone(&state.store);
    match cmd.as_str() {
        "ping" => run_blocking(move || store.ping()).await,
        "list_projects" => run_blocking(move || store.list_projects()).await,
        "create_project" => match serde_json::from_value::<CreateProjectArgs>(args) {
            Ok(parsed) => run_blocking(move || store.create_project(&parsed.name)).await,
            Err(err) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "err": format!("invalid arguments: {err}") })),
            ),
        },
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "err": format!("unknown IPC command: {other}") })),
        ),
    }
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
    // Return HTTP 200 for both Ok and domain Err envelopes (matching Tauri IPC
    // semantics so expected domain validation errors do not emit bogus HTTP 400
    // network noise in headless browser console checks).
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
        .allow_headers([header::CONTENT_TYPE]);

    let app = Router::new()
        .route("/health", get(health))
        .route("/ipc/{cmd}", post(dispatch_ipc))
        .layer(cors)
        .with_state(HarnessState {
            store: Arc::new(store),
        });

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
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
