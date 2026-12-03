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
use reelmogul_core::{
    BlobSlice, CoreError, ParsedRange, StudioSettings, StudioStore, parse_byte_range_rfc9110,
    read_blob_range,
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
    token: String,
    media_base_url: String,
    allowed_hosts: Arc<Vec<String>>,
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
    HeaderValue::from_str(mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
}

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
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "err": format!("unknown API command: {other}") })),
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

    use reelmogul_core::{MediaAsset, MediaKind, PingInfo, Project, StudioSettings};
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
            .register::<StudioSettings>();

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
}
