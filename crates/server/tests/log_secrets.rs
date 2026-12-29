//! No secret reaches the log, even at `trace`: the
//! production log set-up ([`manualhive_server::logging::init`], with the
//! `log` → `tracing` bridge) at `RUST_LOG=trace` — naming the wire crates
//! explicitly — while Manual Hive signs in to a fake Home Assistant over
//! WebSocket and sends its Paperless-ngx token to a fake Paperless-ngx.
//! tungstenite logs every frame at trace, hyper/reqwest log requests; the
//! cap in `logging` keeps them at warn.
//!
//! An AI provider call carries its API key the same way.
//!
//! One test per process: the subscriber is global.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use manualhive_server::logging::{self, Format};
use serde_json::json;

mod ha_common;
use ha_common::*;

const PAPERLESS_TOKEN: &str = "pl-secret-token-91be7c";
const AI_KEY: &str = "sk-ai-secret-key-3f6d2a";

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn fake_paperless() -> SocketAddr {
    let want = format!("Token {PAPERLESS_TOKEN}");
    let app = Router::new().route(
        "/api/documents/",
        get(move |h: HeaderMap| async move {
            let ok = h.get("authorization").and_then(|v| v.to_str().ok()) == Some(want.as_str());
            if !ok {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"detail": "Invalid token."})),
                )
                    .into_response();
            }
            Json(json!({"count": 0, "next": null, "previous": null, "results": []})).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// An OpenAI-compatible provider that echoes a wrong key in its error, as
/// some servers do.
async fn fake_ai() -> SocketAddr {
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(|h: HeaderMap| async move {
                let auth = h
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                if auth != format!("Bearer {AI_KEY}") {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": {"message": format!("bad key {auth}")}})),
                    )
                        .into_response();
                }
                Json(json!({
                    "model": "m",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 1}
                }))
                .into_response()
            }),
        )
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "m"}]})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_stay_out_of_the_log_at_trace() {
    let sink = Sink::default();
    let writer = sink.clone();
    let warning = logging::init(
        Some("trace,tungstenite=trace,tokio_tungstenite=trace,hyper=trace,hyper_util=trace,reqwest=trace,rustls=trace,h2=trace"),
        Format::Text,
        move || writer.clone(),
    )
    .expect("the global subscriber is installed once");
    assert_eq!(warning, None);

    // The bridge is live, our own targets pass at trace, wire crates are
    // capped even though RUST_LOG names them.
    log::trace!(target: "manualhive_server::probe", "own-trace-probe");
    log::warn!(target: "tungstenite::probe", "wire-warn-probe");
    log::trace!(target: "tungstenite::protocol", "wire-trace-probe {HA_TOKEN}");
    tracing::trace!(target: "manualhive_server::probe", "own-tracing-probe");

    let app = app_with(None);

    // Home Assistant: the `auth` frame carries the access token.
    let url = Fake::new().start().await;
    app.connect(&url).await;
    let cov = app
        .ok(
            Method::GET,
            "/api/home-assistant/coverage",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(cov["total"], 4);

    // Paperless-ngx: the token goes in the Authorization header.
    let addr = fake_paperless().await;
    app.ok(
        Method::PUT,
        "/api/settings/paperless",
        &app.admin,
        Some(json!({"url": format!("http://{addr}/"), "token": PAPERLESS_TOKEN})),
    )
    .await;
    app.ok(
        Method::GET,
        "/api/paperless/documents?query=dishwasher",
        &app.editor,
        None,
    )
    .await;

    // AI provider: the key goes in the Authorization header; a provider
    // that echoes it back in an error must not get it into the log.
    let addr = fake_ai().await;
    app.ok(
        Method::PUT,
        "/api/settings/ai",
        &app.admin,
        Some(json!({"enabled": true})),
    )
    .await;
    let p = app
        .ok(
            Method::POST,
            "/api/ai/providers",
            &app.admin,
            Some(
                json!({"kind": "openai", "base_url": format!("http://{addr}"), "api_key": AI_KEY}),
            ),
        )
        .await;
    let id = p["id"].as_i64().unwrap();
    let t = app
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{id}/test"),
            &app.admin,
            Some(json!({"model": "m"})),
        )
        .await;
    assert_eq!(t["ok"], true, "{t}");
    let wrong = format!("{AI_KEY}-wrong");
    app.ok(
        Method::PUT,
        &format!("/api/ai/providers/{id}"),
        &app.admin,
        Some(json!({"api_key": wrong})),
    )
    .await;
    let t = app
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{id}/test"),
            &app.admin,
            Some(json!({"model": "m"})),
        )
        .await;
    assert_eq!(t["ok"], false, "{t}");

    let text = String::from_utf8_lossy(&sink.0.lock().unwrap()).into_owned();
    assert!(
        text.contains("own-trace-probe"),
        "bridge or trace level missing:\n{text}"
    );
    assert!(text.contains("own-tracing-probe"), "{text}");
    assert!(text.contains("wire-warn-probe"), "{text}");
    assert!(
        !text.contains("wire-trace-probe"),
        "a wire crate logged at trace"
    );
    assert!(
        text.contains("the AI provider answered 401"),
        "the AI error was not logged:\n{text}"
    );
    assert!(
        text.contains("Home Assistant device registry read"),
        "the HA read was not logged:\n{text}"
    );
    for secret in [HA_TOKEN, PAPERLESS_TOKEN] {
        assert!(!text.contains(secret), "{secret} is in the log:\n{text}");
    }
    // Nothing below warn from any wire crate made it through.
    for line in text.lines() {
        for c in logging::WIRE_CRATES {
            for level in ["TRACE", "DEBUG", " INFO"] {
                assert!(
                    !(line.contains(level) && line.contains(&format!(" {c}"))),
                    "{line}"
                );
            }
        }
    }
}
