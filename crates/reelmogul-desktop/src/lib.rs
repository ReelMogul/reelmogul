//! Thin Tauri 2 desktop adapter for ReelMogul Studio.
//!
//! All domain logic and SQLite persistence live in `reelmogul-core`.

use std::path::Path;
use std::sync::Arc;

use reelmogul_core::{PingInfo, Project, StudioStore};
use specta_typescript::Typescript;
use tauri_specta::{Builder, collect_commands};

/// Managed application state shared across Tauri IPC commands.
pub struct AppState {
    pub store: Arc<StudioStore>,
}

#[tauri::command]
#[specta::specta]
fn ping(state: tauri::State<'_, AppState>) -> Result<PingInfo, String> {
    state.store.ping().map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn create_project(name: String, state: tauri::State<'_, AppState>) -> Result<Project, String> {
    state.store.create_project(&name).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
fn list_projects(state: tauri::State<'_, AppState>) -> Result<Vec<Project>, String> {
    state.store.list_projects().map_err(|e| e.to_string())
}

/// Builds the `tauri-specta` command registry shared by runtime and tests.
pub fn specta_builder<R: tauri::Runtime>() -> Builder<R> {
    Builder::<R>::new().commands(collect_commands![ping, create_project, list_projects])
}

/// Exports TypeScript bindings for all registered IPC commands to `output_path`.
pub fn export_bindings(output_path: &Path) -> Result<(), String> {
    specta_builder::<tauri::Wry>()
        .export(Typescript::default(), output_path)
        .map_err(|e| e.to_string())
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

        let ping_before: PingInfo = serde_json::from_value(
            invoke_json(&webview, "ping", json!({})).expect("ping ok"),
        )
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
    fn exports_typescript_bindings() {
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../frontend/src/bindings.ts");
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).expect("create frontend/src");
        }
        export_bindings(&out).expect("export bindings");
        let content = std::fs::read_to_string(&out).expect("read bindings.ts");
        assert!(content.contains("createProject"));
        assert!(content.contains("listProjects"));
        assert!(content.contains("ping"));
    }
}
