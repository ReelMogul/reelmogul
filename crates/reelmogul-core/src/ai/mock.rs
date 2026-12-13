// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Scriptable local HTTP server standing in for AI providers in tests.
//!
//! Routes are matched in order by method + path (exact, or prefix when the
//! pattern ends in `*`). A route with `times: Some(n)` is used n times and then
//! skipped, so a poll loop can see "pending, pending, done". Every request is
//! recorded for assertions (method, path, query, headers, body).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};

/// One scripted response.
#[derive(Debug, Clone)]
pub struct MockRoute {
    pub method: String,
    /// Exact path, or prefix when ending with `*`.
    pub path: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    /// Remaining uses; `None` = unlimited.
    pub times: Option<usize>,
}

impl MockRoute {
    pub fn json(method: &str, path: &str, status: u16, body: serde_json::Value) -> Self {
        Self {
            method: method.to_ascii_uppercase(),
            path: path.to_string(),
            status,
            content_type: "application/json".to_string(),
            body: body.to_string().into_bytes(),
            times: None,
        }
    }

    pub fn bytes(method: &str, path: &str, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            method: method.to_ascii_uppercase(),
            path: path.to_string(),
            status: 200,
            content_type: content_type.to_string(),
            body,
            times: None,
        }
    }

    /// Limits this route to `n` uses.
    #[must_use]
    pub fn times(mut self, n: usize) -> Self {
        self.times = Some(n);
        self
    }

    fn matches(&self, method: &str, path: &str) -> bool {
        if self.method != method || self.times == Some(0) {
            return false;
        }
        match self.path.strip_suffix('*') {
            Some(prefix) => path.starts_with(prefix),
            None => self.path == path,
        }
    }
}

/// A request the mock received.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Lower-cased header names.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[derive(Default)]
struct Shared {
    routes: Vec<MockRoute>,
    requests: Vec<RecordedRequest>,
}

/// Running mock provider; shuts down when dropped.
pub struct MockProvider {
    pub base_url: String,
    shared: Arc<Mutex<Shared>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockProvider {
    /// Starts a mock on an ephemeral loopback port.
    pub async fn start(routes: Vec<MockRoute>) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            routes,
            requests: Vec::new(),
        }));
        let app = Router::new()
            .fallback(handle)
            .with_state(Arc::clone(&shared));
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind mock provider");
        let addr = listener.local_addr().expect("mock addr");
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            base_url: format!("http://{addr}"),
            shared,
            shutdown: Some(tx),
        }
    }

    /// Appends more routes (matched after existing ones).
    pub fn push_route(&self, route: MockRoute) {
        self.shared.lock().expect("mock lock").routes.push(route);
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.lock().expect("mock lock").requests.clone()
    }

    /// Requests whose path starts with `prefix`.
    pub fn requests_to(&self, prefix: &str) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.path.starts_with(prefix))
            .collect()
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle(
    State(shared): State<Arc<Mutex<Shared>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let path = uri.path().to_string();
    let mut guard = shared.lock().expect("mock lock");
    guard.requests.push(RecordedRequest {
        method: method.as_str().to_string(),
        path: path.clone(),
        query: uri.query().unwrap_or("").to_string(),
        headers: headers
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    v.to_str().unwrap_or("").to_string(),
                )
            })
            .collect(),
        body: body.to_vec(),
    });
    let found = guard
        .routes
        .iter_mut()
        .find(|r| r.matches(method.as_str(), &path));
    match found {
        Some(route) => {
            if let Some(n) = route.times.as_mut() {
                *n -= 1;
            }
            Response::builder()
                .status(StatusCode::from_u16(route.status).unwrap_or(StatusCode::OK))
                .header("content-type", route.content_type.clone())
                .body(Body::from(route.body.clone()))
                .expect("mock response")
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({ "error": { "message": format!("mock: no route for {method} {path}") } })
                    .to_string(),
            ))
            .expect("mock 404"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_scripted_sequences_and_records_requests() {
        let mock = MockProvider::start(vec![
            MockRoute::json("GET", "/poll/*", 200, serde_json::json!({"done": false})).times(2),
            MockRoute::json("GET", "/poll/*", 200, serde_json::json!({"done": true})),
        ])
        .await;
        let client = reqwest::Client::new();
        let mut seen = Vec::new();
        for _ in 0..3 {
            let v: serde_json::Value = client
                .get(format!("{}/poll/abc?x=1", mock.base_url))
                .header("x-api-key", "k")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            seen.push(v["done"].as_bool().unwrap());
        }
        assert_eq!(seen, vec![false, false, true]);
        let reqs = mock.requests_to("/poll/");
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].query, "x=1");
        assert_eq!(reqs[0].header("X-API-Key"), Some("k"));

        let miss = client
            .post(format!("{}/nope", mock.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(miss.status().as_u16(), 404);
    }
}
