// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Thin Tauri 2 desktop adapter for ReelMogul Studio.
//!
//! All domain logic and SQLite persistence live in `reelmogul-core`.

#[cfg(all(feature = "test-webdriver", not(debug_assertions)))]
compile_error!("`test-webdriver` feature must not be enabled in release builds");

use std::sync::Arc;

use reelmogul_core::{PingInfo, Project, StudioStore};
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
async fn create_project(
    name: String,
    state: tauri::State<'_, AppState>,
) -> Result<Project, String> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store.create_project(&name).map_err(|e| e.to_string())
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

/// Builds the `tauri-specta` command registry shared by runtime and tests.
pub fn specta_builder<R: tauri::Runtime>() -> Builder<R> {
    Builder::<R>::new().commands(collect_commands![ping, create_project, list_projects])
}

/// Launches the ReelMogul Studio desktop application.
pub fn run() {
    let store = StudioStore::open_default().expect("failed to initialize studio storage");
    let specta = specta_builder::<tauri::Wry>();

    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default()
        .manage(AppState {
            store: Arc::new(store),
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
    fn ipc_ping_create_and_list_projects() {
        let dir = TempDir::new().expect("temp dir");
        let store = StudioStore::open_in_dir(dir.path()).expect("open store");
        let specta = specta_builder::<tauri::test::MockRuntime>();

        let app = mock_builder()
            .manage(AppState {
                store: Arc::new(store),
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
            invoke_json(&webview, "create_project", json!({ "name": "Orbit Zero" }))
                .expect("create ok"),
        )
        .expect("deserialize project");
        assert_eq!(created.name, "Orbit Zero");

        let err = invoke_json(&webview, "create_project", json!({ "name": "   " }))
            .expect_err("blank name must error");
        assert!(err.as_str().unwrap_or_default().contains("empty"));

        let listed: Vec<Project> = serde_json::from_value(
            invoke_json(&webview, "list_projects", json!({})).expect("list ok"),
        )
        .expect("deserialize list");
        assert_eq!(listed, vec![created]);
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
