// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Thin Tauri 2 desktop shell for ReelMogul Studio.
//!
//! Embeds `reelmogul-server` in-process on an ephemeral loopback port with a
//! per-launch 256-bit capability token and exposes `bootstrap_connection` so
//! the WebView talks to the exact same API as headless CLI, tests, and MCP.

#[cfg(all(feature = "test-webdriver", not(debug_assertions)))]
compile_error!("`test-webdriver` feature must not be enabled in release builds");

use std::sync::Arc;

use reelmogul_core::StudioStore;
use reelmogul_server::{ServerConnection, bind_loopback};

/// Managed connection metadata for the in-process local studio server.
pub struct ShellState {
    pub connection: ServerConnection,
}

#[tauri::command]
fn bootstrap_connection(state: tauri::State<'_, ShellState>) -> ServerConnection {
    state.connection.clone()
}

/// Launches the ReelMogul Studio desktop application.
pub fn run() {
    let store = Arc::new(StudioStore::open_default().expect("failed to initialize studio storage"));
    let (std_listener, connection, router) =
        bind_loopback(store, 0, None, None).expect("failed to start local studio server");

    tauri::async_runtime::spawn(async move {
        let listener =
            tokio::net::TcpListener::from_std(std_listener).expect("tokio server listener");
        let _ = axum::serve(listener, router).await;
    });

    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default()
        .manage(ShellState { connection })
        .invoke_handler(tauri::generate_handler![bootstrap_connection]);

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
    use serde_json::json;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
    use tauri::webview::InvokeRequest;

    use super::*;

    #[test]
    fn ipc_bootstrap_connection_returns_server_descriptor() {
        let expected = ServerConnection {
            base_url: "http://127.0.0.1:54321".to_string(),
            token: "0".repeat(64),
            media_base_url: format!("http://127.0.0.1:54321/m/{}", "0".repeat(64)),
        };

        let app = mock_builder()
            .manage(ShellState {
                connection: expected.clone(),
            })
            .invoke_handler(tauri::generate_handler![bootstrap_connection])
            // `mock_context` rather than a second `generate_context!()`: on macOS the
            // macro embeds an `_EMBED_INFO_PLIST` symbol, so expanding it twice in one
            // crate (here and in `run`) fails to compile.
            .build(mock_context(noop_assets()))
            .expect("build mock app");

        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("build mock webview");

        let request = InvokeRequest {
            cmd: "bootstrap_connection".to_string(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(any(windows, target_os = "android")) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .expect("valid url"),
            body: InvokeBody::Json(json!({})),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        };

        let actual: ServerConnection = get_ipc_response(&webview, request)
            .expect("bootstrap_connection ok")
            .deserialize()
            .expect("deserialize connection");
        assert_eq!(actual, expected);
    }
}
