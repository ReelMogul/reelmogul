// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Standalone headless binary for ReelMogul Studio's local API & media server.

use std::sync::Arc;

use reelmogul_core::StudioStore;
use reelmogul_server::bind_loopback;

const PORT_ENV: &str = "REELMOGUL_SERVER_PORT";
const TOKEN_ENV: &str = "REELMOGUL_SERVER_TOKEN";
const ORIGIN_ENV: &str = "REELMOGUL_ALLOWED_ORIGIN";
const DEFAULT_PORT: u16 = 1421;

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var(PORT_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let token_override = std::env::var(TOKEN_ENV).ok();
    let extra_origin = std::env::var(ORIGIN_ENV).ok();

    let store = Arc::new(StudioStore::open_default().expect("failed to initialize studio storage"));
    let data_dir = store.data_dir().display().to_string();

    let (std_listener, conn, router) =
        bind_loopback(store, port, token_override, extra_origin.as_deref())
            .expect("failed to bind reelmogul-server");

    let listener =
        tokio::net::TcpListener::from_std(std_listener).expect("failed to convert tokio listener");

    println!(
        "reelmogul-server listening on {} (data_dir={data_dir})",
        conn.base_url
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("reelmogul-server error");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
