// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Thin Tauri 2 desktop adapter for ReelMogul Studio.
//!
//! All domain logic and SQLite persistence live in `reelmogul-core`.

#[cfg(all(feature = "test-webdriver", not(debug_assertions)))]
compile_error!("`test-webdriver` feature must not be enabled in release builds");

use std::sync::Arc;

use reelmogul_core::{
    BlobSlice, MediaAsset, PingInfo, Project, StudioSettings, StudioStore, read_blob_range,
};
use tauri::http::{Response, StatusCode, header};
use tauri_specta::{Builder, collect_commands};

/// Managed application state shared across Tauri IPC commands.
pub struct AppState {
    pub store: Arc<StudioStore>,
}

#[tauri::command]
#[specta::specta]
async fn ping(state: tauri::State<'_, AppState>) -> Result<PingInfo, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || store.ping().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("task join error: {e}"))?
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

/// Serves an immutable CAS blob over the custom `media://` protocol with full
/// RFC 9110 `Range` / `206 Partial Content` support for smooth HTML5 video seeking.
fn handle_media_request(
    store: &StudioStore,
    uri_path: &str,
    range_header: Option<&str>,
) -> Response<Vec<u8>> {
    let sha256 = uri_path
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("");
    let (blob_path, mime_type) = match store.resolve_blob(sha256) {
        Ok(found) => found,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, "text/plain")
                .body(b"media blob not found".to_vec())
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
            .body(bytes)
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
            .body(bytes)
            .expect("206 response"),
        Ok(BlobSlice::RangeNotSatisfiable { total_size }) => Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_size}"))
            .body(Vec::new())
            .expect("416 response"),
        Err(_) => Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(b"failed to read media blob".to_vec())
            .expect("500 response"),
    }
}

/// Launches the ReelMogul Studio desktop application.
pub fn run() {
    let store = Arc::new(StudioStore::open_default().expect("failed to initialize studio storage"));
    let media_store = Arc::clone(&store);
    let specta = specta_builder::<tauri::Wry>();

    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default()
        .manage(AppState { store })
        .register_asynchronous_uri_scheme_protocol("media", move |_ctx, request, responder| {
            let store = Arc::clone(&media_store);
            let uri_path = request.uri().path().to_string();
            let range_header = request
                .headers()
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);

            tauri::async_runtime::spawn_blocking(move || {
                let resp = handle_media_request(&store, &uri_path, range_header.as_deref());
                responder.respond(resp);
            });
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

        // Verify Range 206 Partial Content handler directly
        let resp = handle_media_request(
            &store,
            &format!("/{}", clip.blob_sha256),
            Some("bytes=0-127"),
        );
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.body().len(), 128);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("video/mp4")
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
