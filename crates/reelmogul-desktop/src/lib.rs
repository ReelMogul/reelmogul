// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Thin Tauri 2 desktop adapter for ReelMogul Studio.
//!
//! All domain logic and SQLite persistence live in `reelmogul-core`.

#[cfg(all(feature = "test-webdriver", not(debug_assertions)))]
compile_error!("`test-webdriver` feature must not be enabled in release builds");

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::http::{HeaderMap, Response, StatusCode, header};
use axum::routing::get;
use reelmogul_core::{
    BlobSlice, MediaAsset, PingInfo, Project, StudioSettings, StudioStore, read_blob_range,
};
use tauri_specta::{Builder, collect_commands};

/// Managed application state shared across Tauri IPC commands.
pub struct AppState {
    pub store: Arc<StudioStore>,
    pub media_base_url: String,
}

#[derive(Clone)]
struct MediaServerState {
    store: Arc<StudioStore>,
    token: String,
}

#[tauri::command]
#[specta::specta]
async fn ping(state: tauri::State<'_, AppState>) -> Result<PingInfo, String> {
    let store = Arc::clone(&state.store);
    let media_base_url = state.media_base_url.clone();
    let mut info =
        tauri::async_runtime::spawn_blocking(move || store.ping().map_err(|e| e.to_string()))
            .await
            .map_err(|e| format!("task join error: {e}"))??;
    info.media_base_url = media_base_url;
    Ok(info)
}

#[tauri::command]
#[specta::specta]
async fn get_settings(state: tauri::State<'_, AppState>) -> Result<StudioSettings, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || store.get_settings().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn update_settings(
    settings: StudioSettings,
    state: tauri::State<'_, AppState>,
) -> Result<StudioSettings, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store.update_settings(settings).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn create_project(
    name: String,
    description: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Project, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .create_project_with_description(&name, description.as_deref().unwrap_or(""))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn list_projects(state: tauri::State<'_, AppState>) -> Result<Vec<Project>, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || store.list_projects().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn import_media_file(
    path: String,
    project_id: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<MediaAsset, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .import_media_file(&path, project_id.as_deref(), "uploaded", "{}")
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn import_media_base64(
    filename: String,
    data_base64: String,
    project_id: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<MediaAsset, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .import_media_base64(
                &filename,
                &data_base64,
                project_id.as_deref(),
                "uploaded",
                "{}",
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn create_demo_video(
    project_id: Option<String>,
    label: String,
    color_hex: String,
    state: tauri::State<'_, AppState>,
) -> Result<MediaAsset, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .create_demo_video_asset(project_id.as_deref(), &label, &color_hex)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("task join error: {e}"))?
}

#[tauri::command]
#[specta::specta]
async fn list_media_assets(
    project_id: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<MediaAsset>, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .list_media_assets(project_id.as_deref())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("task join error: {e}"))?
}

/// Builds the `tauri-specta` command registry shared by runtime and tests.
pub fn specta_builder<R: tauri::Runtime>() -> Builder<R> {
    Builder::<R>::new().commands(collect_commands![
        ping,
        get_settings,
        update_settings,
        create_project,
        list_projects,
        import_media_file,
        import_media_base64,
        create_demo_video,
        list_media_assets
    ])
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn build_blob_response(
    store: &StudioStore,
    sha256: &str,
    range_header: Option<&str>,
) -> Response<Body> {
    let (blob_path, mime_type) = match store.resolve_blob(sha256) {
        Ok(found) => found,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("media blob not found"))
                .expect("404 response");
        }
    };

    match read_blob_range(&blob_path, range_header) {
        Ok(BlobSlice::Full { bytes, total_size }) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, total_size.to_string())
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(Body::from(bytes))
            .expect("200 response"),
        Ok(BlobSlice::Partial {
            bytes,
            start,
            end,
            total_size,
        }) => Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, mime_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total_size}"),
            )
            .header(header::CONTENT_LENGTH, bytes.len().to_string())
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(Body::from(bytes))
            .expect("206 response"),
        Ok(BlobSlice::RangeNotSatisfiable { total_size }) => Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_size}"))
            .body(Body::empty())
            .expect("416 response"),
        Err(_) => Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from("failed to read media blob"))
            .expect("500 response"),
    }
}

async fn serve_authenticated_media(
    AxumState(state): AxumState<MediaServerState>,
    AxumPath((token, sha256)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response<Body> {
    if !constant_time_eq(&token, &state.token) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Body::from("forbidden"))
            .expect("403 response");
    }

    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let store = Arc::clone(&state.store);

    match tokio::task::spawn_blocking(move || {
        build_blob_response(&store, &sha256, range_hdr.as_deref())
    })
    .await
    {
        Ok(resp) => resp,
        Err(_) => Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from("media worker error"))
            .expect("500 response"),
    }
}

/// Starts a loopback-only, capability-token-authenticated HTTP Range media
/// server (`http://127.0.0.1:<ephemeral>/m/<256-bit-token>`) so `<video>` and
/// `<audio>` seeking works natively across WebKitGTK, WKWebView, and WebView2.
fn start_media_server(store: Arc<StudioStore>) -> String {
    let token = store
        .random_hex_token(32)
        .expect("failed to generate media session token");
    let std_listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("failed to bind local media port");
    std_listener
        .set_nonblocking(true)
        .expect("failed to set nonblocking listener");
    let addr = std_listener.local_addr().expect("media local_addr");
    let base_url = format!("http://{addr}/m/{token}");

    let state = MediaServerState { store, token };
    let router = Router::new()
        .route("/m/{token}/{sha256}", get(serve_authenticated_media))
        .with_state(state);

    tauri::async_runtime::spawn(async move {
        let listener =
            tokio::net::TcpListener::from_std(std_listener).expect("tokio media listener");
        let _ = axum::serve(listener, router).await;
    });

    base_url
}

/// Launches the ReelMogul Studio desktop application.
pub fn run() {
    let store = Arc::new(StudioStore::open_default().expect("failed to initialize studio storage"));
    let media_base_url = start_media_server(Arc::clone(&store));
    let specta = specta_builder::<tauri::Wry>();

    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default()
        .manage(AppState {
            store,
            media_base_url,
        })
        .invoke_handler(specta.invoke_handler());

    #[cfg(feature = "test-webdriver")]
    {
        use tauri::Manager as _;
        use tauri::ipc::CapabilityBuilder;

        builder = builder
            .plugin(tauri_plugin_wdio::init())
            .plugin(tauri_plugin_wdio_webdriver::init())
            .setup(|app| {
                app.add_capability(
                    CapabilityBuilder::new("wdio-test")
                        .window("main")
                        .permission("wdio:default"),
                )?;
                Ok(())
            });
    }

    builder
        .run(tauri::generate_context!())
        .expect("error while running ReelMogul Studio");
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;
    use specta_typescript::Typescript;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder};
    use tauri::webview::InvokeRequest;
    use tempfile::TempDir;

    use super::*;

    fn invoke_json(
        webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
        cmd: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, serde_json::Value> {
        let request = InvokeRequest {
            cmd: cmd.to_string(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(any(windows, target_os = "android")) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .expect("valid url"),
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        };

        get_ipc_response(webview, request)
            .map(|r| r.deserialize::<serde_json::Value>().expect("json ok"))
    }

    #[test]
    fn ipc_ping_create_settings_and_demo_media() {
        let dir = TempDir::new().expect("temp dir");
        let store = Arc::new(StudioStore::open_in_dir(dir.path()).expect("open store"));
        let specta = specta_builder::<tauri::test::MockRuntime>();

        let app = mock_builder()
            .manage(AppState {
                store: Arc::clone(&store),
                media_base_url: "http://127.0.0.1:9999/m/testtoken".to_string(),
            })
            .invoke_handler(specta.invoke_handler())
            .build(tauri::generate_context!())
            .expect("build mock app");

        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("build mock webview");

        let ping_before: PingInfo =
            serde_json::from_value(invoke_json(&webview, "ping", json!({})).expect("ping ok"))
                .expect("deserialize ping");
        assert_eq!(ping_before.status, "ok");
        assert_eq!(ping_before.project_count, 0);
        assert_eq!(
            ping_before.media_base_url,
            "http://127.0.0.1:9999/m/testtoken"
        );

        let created: Project = serde_json::from_value(
            invoke_json(
                &webview,
                "create_project",
                json!({ "name": "Orbit Zero", "description": "Sci-fi pilot" }),
            )
            .expect("create ok"),
        )
        .expect("deserialize project");
        assert_eq!(created.name, "Orbit Zero");
        assert_eq!(created.description, "Sci-fi pilot");

        let err = invoke_json(&webview, "create_project", json!({ "name": "   " }))
            .expect_err("blank name must error");
        assert!(err.as_str().unwrap_or_default().contains("empty"));

        let listed: Vec<Project> = serde_json::from_value(
            invoke_json(&webview, "list_projects", json!({})).expect("list ok"),
        )
        .expect("deserialize list");
        assert_eq!(listed, vec![created.clone()]);

        let updated_settings: StudioSettings = serde_json::from_value(
            invoke_json(
                &webview,
                "update_settings",
                json!({
                    "settings": {
                        "theme": "light",
                        "ai_mode": "demo",
                        "onboarding_completed": true
                    }
                }),
            )
            .expect("update settings ok"),
        )
        .expect("deserialize settings");
        assert_eq!(updated_settings.theme, "light");

        let clip: MediaAsset = serde_json::from_value(
            invoke_json(
                &webview,
                "create_demo_video",
                json!({
                    "projectId": created.id,
                    "label": "Opening Slate",
                    "colorHex": "#f59e0b"
                }),
            )
            .expect("demo video ok"),
        )
        .expect("deserialize media asset");

        // Verify Range 206 Partial Content response directly
        let resp = build_blob_response(&store, &clip.blob_sha256, Some("bytes=0-127"));
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("video/mp4")
        );
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some("128")
        );
    }

    #[test]
    fn typescript_bindings_are_up_to_date() {
        let tmp = TempDir::new().expect("temp dir");
        let generated_path = tmp.path().join("bindings.ts");
        specta_builder::<tauri::Wry>()
            .export(Typescript::default(), &generated_path)
            .expect("export bindings");
        let generated = std::fs::read_to_string(&generated_path).expect("read generated");

        let committed_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../frontend/src/bindings.ts");

        if std::env::var("REELMOGUL_UPDATE_BINDINGS").as_deref() == Ok("1") {
            if let Some(parent) = committed_path.parent() {
                std::fs::create_dir_all(parent).expect("create frontend/src");
            }
            std::fs::write(&committed_path, &generated).expect("write bindings.ts");
        }

        let committed = std::fs::read_to_string(&committed_path).unwrap_or_else(|e| {
            panic!(
                "missing {}: {e} (run with REELMOGUL_UPDATE_BINDINGS=1 to regenerate)",
                committed_path.display()
            )
        });
        assert_eq!(
            committed, generated,
            "frontend/src/bindings.ts is out of date; re-run `REELMOGUL_UPDATE_BINDINGS=1 cargo test -p reelmogul-desktop typescript_bindings_are_up_to_date`"
        );
    }
}
