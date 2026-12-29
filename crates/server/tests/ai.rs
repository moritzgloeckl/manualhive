//! The AI provider layer and queue against the real router, a real
//! SQLite file and a local fake provider that speaks the three wire
//! protocols (OpenAI-compatible `/v1`, native Ollama `/api`, Anthropic
//! `/v1/messages` with `anthropic-version: 2026-10-21`) with scripted
//! answers chosen by model name. No real provider or model is contacted.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role as UserRole};
use manualhive_db::Database;
use manualhive_db::ai::{self as store, JobState, NewJob, Role};
use manualhive_server::ai::queue::{Handler, JobCtx, TEST_KIND};
use manualhive_server::ai::{
    Ai, AiError, ChatRequest, Image, JsonSchema, Scope, Tuning, anthropic, probe,
};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tower::ServiceExt;

const OPENAI_KEY: &str = "sk-openai-test-4c1d9e";
const ANTHROPIC_KEY: &str = "sk-ant-test-77b2a0";
/// A 1×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

// ------------------------------------------------------------ fake --

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    flaky: Arc<AtomicUsize>,
    /// Streamed calls of `flakypaced-…` models so far (the first fails).
    flaky_stream: Arc<AtomicUsize>,
    elsewhere: Arc<AtomicUsize>,
}

impl Fake {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn headers_map(h: &HeaderMap) -> HashMap<String, String> {
    h.iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
        .collect()
}

fn summary() -> Value {
    json!({"summary": "Descale every month", "codes": ["E24"]})
}

fn schema() -> JsonSchema {
    JsonSchema {
        name: "page_summary".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "summary": {"type": "string", "minLength": 1},
                "codes": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["summary", "codes"],
            "additionalProperties": false
        }),
    }
}

fn sse(events: &[(Option<&str>, Value)]) -> Response {
    let mut out = String::new();
    for (event, data) in events {
        if let Some(e) = event {
            out.push_str(&format!("event: {e}\n"));
        }
        out.push_str(&format!("data: {data}\n\n"));
    }
    ([(header::CONTENT_TYPE, "text/event-stream")], out).into_response()
}

async fn openai_chat(State(f): State<Fake>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    f.seen.lock().unwrap().push(Seen {
        path: "/v1/chat/completions".into(),
        headers: headers_map(&h),
        body: b.clone(),
    });
    let auth = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != format!("Bearer {OPENAI_KEY}") {
        // Echoes what it got, as some servers do: the key must be scrubbed.
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": format!("invalid key {auth}")}})),
        )
            .into_response();
    }
    let model = b["model"].as_str().unwrap_or("");
    let schema = b.get("response_format").is_some();
    if let Some(rest) = model.strip_prefix("paced-")
        && b["stream"] == true
    {
        return paced(model, rest);
    }
    if let Some(rest) = model.strip_prefix("flakypaced-")
        && b["stream"] == true
    {
        if f.flaky_stream.fetch_add(1, Ordering::SeqCst) == 0 {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"message": "overloaded"}})),
            )
                .into_response();
        }
        return paced(model, rest);
    }
    match model {
        "missing" => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": {"message": "model 'missing' not found"}})),
            )
                .into_response();
        }
        "redirect" => {
            return (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "http://127.0.0.1:9/steal")],
            )
                .into_response();
        }
        "flaky" if f.flaky.fetch_add(1, Ordering::SeqCst) == 0 => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": {"message": "overloaded"}})),
            )
                .into_response();
        }
        "slow" => tokio::time::sleep(Duration::from_secs(10)).await,
        "no-schema" if schema => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "response_format is not supported"}})),
            )
                .into_response();
        }
        "bad-body" => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": "invalid JSON body"}})),
            )
                .into_response();
        }
        _ => {}
    }
    let content = match model {
        "bad-json" => "Sure! The page is about descaling.".to_owned(),
        "no-schema" => format!("Here it is:\n```json\n{}\n```", summary()),
        _ if schema => summary().to_string(),
        _ => {
            let parts = b["messages"].as_array().unwrap().last().unwrap()["content"].clone();
            let image = parts
                .as_array()
                .and_then(|p| p.iter().find(|x| x["type"] == "image_url"))
                .and_then(|x| x["image_url"]["url"].as_str())
                .is_some_and(|u| u.starts_with("data:image/png;base64,"));
            if image {
                "A red square.".into()
            } else {
                "OK".into()
            }
        }
    };
    if b["stream"] == true {
        let mut events: Vec<(Option<&str>, Value)> = content
            .split_inclusive(' ')
            .map(|piece| {
                (
                    None,
                    json!({"model": model, "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": null}]}),
                )
            })
            .collect();
        events.push((
            None,
            json!({"model": model, "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        ));
        events.push((
            None,
            json!({"model": model, "choices": [], "usage": {"prompt_tokens": 12, "completion_tokens": 4}}),
        ));
        let mut r = sse(&events);
        let body = format!(
            "{}data: [DONE]\n\n",
            String::from_utf8(r.body_mut().collect().await.unwrap().to_bytes().to_vec()).unwrap()
        );
        return ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response();
    }
    Json(json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": model,
        "system_fingerprint": "fp_x",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content, "refusal": null}, "finish_reason": "stop", "logprobs": null}],
        "usage": {"prompt_tokens": 12, "completion_tokens": 4, "total_tokens": 16}
    }))
    .into_response()
}

/// A streamed answer with scripted latency: model
/// `paced-{first_ms}-{gap_ms}-{prompt_tokens}-{pieces}-{size}` waits
/// `first_ms` before the first piece (reading the prompt) and `gap_ms`
/// between pieces (generating), one token per piece.
fn paced(model: &str, rest: &str) -> Response {
    let n: Vec<u64> = rest.split('-').filter_map(|x| x.parse().ok()).collect();
    let (first, gap, prompt, pieces) = (n[0], n[1], n[2], n[3]);
    let model = model.to_owned();
    let stream = futures_util::stream::unfold(0u64, move |i| {
        let model = model.clone();
        async move {
            if i > pieces + 2 {
                return None;
            }
            let wait = match i {
                0 => first,
                i if i < pieces => gap,
                _ => 0,
            };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let data = if i < pieces {
                json!({"model": model, "choices": [{"index": 0, "delta": {"content": format!("w{i} ")}, "finish_reason": null}]}).to_string()
            } else if i == pieces {
                json!({"model": model, "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}).to_string()
            } else if i == pieces + 1 {
                json!({"model": model, "choices": [], "usage": {"prompt_tokens": prompt, "completion_tokens": pieces}}).to_string()
            } else {
                "[DONE]".to_owned()
            };
            Some((
                Ok::<_, std::convert::Infallible>(format!("data: {data}\n\n")),
                i + 1,
            ))
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

fn vector(text: &str) -> Vec<f32> {
    vec![text.len() as f32, 1.0, 0.5]
}

async fn openai_embed(State(f): State<Fake>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    f.seen.lock().unwrap().push(Seen {
        path: "/v1/embeddings".into(),
        headers: headers_map(&h),
        body: b.clone(),
    });
    let inputs: Vec<String> = serde_json::from_value(b["input"].clone()).unwrap();
    // Out of order on purpose: `index` decides.
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .rev()
        .map(|(i, t)| json!({"object": "embedding", "index": i, "embedding": vector(t)}))
        .collect();
    Json(json!({"object": "list", "model": b["model"], "data": data, "usage": {"prompt_tokens": 7, "total_tokens": 7}}))
        .into_response()
}

async fn ollama_chat(State(f): State<Fake>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    f.seen.lock().unwrap().push(Seen {
        path: "/api/chat".into(),
        headers: headers_map(&h),
        body: b.clone(),
    });
    let model = b["model"].as_str().unwrap_or("");
    let last = b["messages"].as_array().unwrap().last().unwrap().clone();
    let content = if b.get("format").is_some() {
        summary().to_string()
    } else if last["images"].as_array().is_some_and(|i| !i.is_empty()) {
        "A red square.".into()
    } else {
        "OK".into()
    };
    if b["stream"] == true {
        let mut lines = String::new();
        for piece in content.split_inclusive(' ') {
            lines.push_str(
                &json!({"model": model, "message": {"role": "assistant", "content": piece}, "done": false})
                    .to_string(),
            );
            lines.push('\n');
        }
        lines.push_str(
            &json!({"model": model, "message": {"role": "assistant", "content": ""}, "done": true, "done_reason": "stop", "prompt_eval_count": 9, "eval_count": 2})
                .to_string(),
        );
        lines.push('\n');
        return ([(header::CONTENT_TYPE, "application/x-ndjson")], lines).into_response();
    }
    Json(json!({
        "model": model, "created_at": "2026-12-11T10:00:00Z",
        "message": {"role": "assistant", "content": content},
        "done": true, "done_reason": "stop", "total_duration": 1, "prompt_eval_count": 9, "eval_count": 2
    }))
    .into_response()
}

async fn ollama_embed(State(f): State<Fake>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    f.seen.lock().unwrap().push(Seen {
        path: "/api/embed".into(),
        headers: headers_map(&h),
        body: b.clone(),
    });
    let inputs: Vec<String> = serde_json::from_value(b["input"].clone()).unwrap();
    Json(json!({
        "model": b["model"],
        "embeddings": inputs.iter().map(|t| vector(t)).collect::<Vec<_>>(),
        "prompt_eval_count": 5
    }))
    .into_response()
}

async fn anthropic_messages(State(f): State<Fake>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    f.seen.lock().unwrap().push(Seen {
        path: "/v1/messages".into(),
        headers: headers_map(&h),
        body: b.clone(),
    });
    let hv = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    if hv("x-api-key") != ANTHROPIC_KEY {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}})),
        )
            .into_response();
    }
    // What API version 2026-10-21 refuses.
    let refused = hv("anthropic-version") != "2026-10-21"
        || !hv("content-type").starts_with("application/json")
        || ["temperature", "top_p", "top_k", "thinking"]
            .iter()
            .any(|k| b.get(*k).is_some())
        || b["messages"].as_array().unwrap().last().unwrap()["role"] != "user";
    if refused {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"type": "error", "error": {"type": "invalid_request_error", "message": "rejected"}})),
        )
            .into_response();
    }
    let model = b["model"].as_str().unwrap_or("");
    let content = b["messages"].as_array().unwrap().last().unwrap()["content"].clone();
    let image_first = content[0]["type"] == "image"
        && content[0]["source"]["type"] == "base64"
        && content[0]["source"]["media_type"] == "image/png";
    let schema = b["output_config"]["format"]["type"] == "json_schema";
    let (stop, details, text) = match model {
        "refuse" => (
            "refusal",
            json!({"type": "refusal", "category": "cyber", "explanation": "declined"}),
            String::new(),
        ),
        "cutoff" => ("max_tokens", Value::Null, "The answer is cut".into()),
        _ if schema => ("end_turn", Value::Null, summary().to_string()),
        _ if image_first => ("end_turn", Value::Null, "A red square.".into()),
        _ => ("end_turn", Value::Null, "OK".into()),
    };
    if b["stream"] == true {
        let mut events = vec![
            (
                Some("message_start"),
                json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": model, "content": [], "stop_reason": null, "usage": {"input_tokens": 21, "output_tokens": 1}}}),
            ),
            (Some("ping"), json!({"type": "ping"})),
            (
                Some("content_block_start"),
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            ),
            (
                Some("content_block_stop"),
                json!({"type": "content_block_stop", "index": 0}),
            ),
        ];
        for piece in text.split_inclusive(' ') {
            events.push((
                Some("content_block_delta"),
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": piece}}),
            ));
        }
        events.push((
            Some("message_delta"),
            json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_details": details}, "usage": {"output_tokens": 6}}),
        ));
        events.push((Some("message_stop"), json!({"type": "message_stop"})));
        return sse(&events);
    }
    Json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": model,
        "content": [{"type": "thinking", "thinking": "", "signature": "x"}, {"type": "text", "text": text}],
        "stop_reason": stop, "stop_sequence": null, "stop_details": details,
        "usage": {"input_tokens": 21, "cache_read_input_tokens": 0, "output_tokens": 6, "service_tier": "standard"},
        "unknown_future_field": {"x": 1}
    }))
    .into_response()
}

async fn start_fake() -> (SocketAddr, Fake) {
    let fake = Fake::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(openai_chat))
        .route("/v1/embeddings", post(openai_embed))
        .route("/v1/messages", post(anthropic_messages))
        .route(
            "/v1/models",
            get(|h: HeaderMap| async move {
                if h.contains_key("x-api-key") {
                    Json(json!({"data": [{"type": "model", "id": "claude-opus-5-5", "display_name": "Claude Opus 5.5"}], "has_more": false}))
                } else {
                    Json(json!({"object": "list", "data": [{"id": "good", "object": "model"}, {"id": "embed", "object": "model"}]}))
                }
            }),
        )
        .route("/api/chat", post(ollama_chat))
        .route("/api/embed", post(ollama_embed))
        .route(
            "/api/tags",
            get(|| async { Json(json!({"models": [{"name": "llama3.2:3b", "size": 1, "details": {"parameter_size": "3.2B"}}]})) }),
        )
        .route(
            "/steal",
            get({
                let f = fake.clone();
                move || async move {
                    f.elsewhere.fetch_add(1, Ordering::SeqCst);
                    "stolen"
                }
            }),
        )
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, fake)
}

// ------------------------------------------------------------- app --

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    admin: String,
    editor: String,
    reader: String,
}

struct Reply {
    status: StatusCode,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

fn token(db: &Database, name: &str, role: UserRole) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn fast() -> Tuning {
    Tuning {
        retries: 2,
        retry_base: Duration::from_millis(20),
        max_retry_wait: Duration::from_millis(100),
        chat_timeout: Duration::from_secs(3),
        stream_timeout: Duration::from_secs(3),
        embed_timeout: Duration::from_secs(3),
        models_timeout: Duration::from_secs(3),
        job_backoff: vec![Duration::from_millis(1)],
        idle_wait: Duration::from_millis(200),
        ..Tuning::default()
    }
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    state.ai.set_tuning(fast());
    App {
        router: router(state.clone()),
        state,
        admin: token(&db, "admin", UserRole::Admin),
        editor: token(&db, "ed", UserRole::Editor),
        reader: token(&db, "rd", UserRole::Reader),
        db,
        _dir: dir,
    }
}

impl App {
    async fn call(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        if !token.is_empty() {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply { status, bytes }
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let r = self.call(method, path, &self.admin, body).await;
        assert!(r.status.is_success(), "{path}: {} {}", r.status, r.text());
        r.json()
    }

    async fn provider(&self, kind: &str, addr: SocketAddr, key: Option<&str>) -> i64 {
        let mut body = json!({"kind": kind, "base_url": format!("http://{addr}"), "name": kind});
        if let Some(k) = key {
            body["api_key"] = json!(k);
        }
        let v = self.ok(Method::POST, "/api/ai/providers", Some(body)).await;
        assert_eq!(v["key_set"], key.is_some());
        v["id"].as_i64().unwrap()
    }

    async fn roles(&self, role: &str, provider: i64, model: &str) {
        self.ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"roles": {role: {"provider_id": provider, "model": model}}})),
        )
        .await;
    }

    async fn switch(&self, enabled: bool, features: Value) {
        self.ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"enabled": enabled, "features": features})),
        )
        .await;
    }

    fn usage(&self) -> Vec<store::Usage> {
        store::recent_usage(&self.db.connect().unwrap(), 500).unwrap()
    }

    fn ledger(&self) -> Vec<manualhive_db::outbound::OutboundRequest> {
        manualhive_db::outbound::list(&self.db.connect().unwrap(), 500, None, Some("ai")).unwrap()
    }
}

/// An app with AI and the `ingest` feature on, and providers of the three
/// kinds on the fake.
async fn ready() -> (App, Fake, [i64; 3]) {
    let (addr, fake) = start_fake().await;
    let a = app();
    let openai = a.provider("openai", addr, Some(OPENAI_KEY)).await;
    let ollama = a.provider("ollama", addr, None).await;
    let anth = a.provider("anthropic", addr, Some(ANTHROPIC_KEY)).await;
    a.switch(true, json!({"ingest": true})).await;
    (a, fake, [openai, ollama, anth])
}

async fn client(a: &App, provider: i64, model: &str) -> manualhive_server::ai::Client {
    a.state
        .ai
        .provider_client(provider, model.into(), Scope::new("ingest"))
        .await
        .unwrap()
}

fn image() -> Image {
    Image {
        media_type: "image/png".into(),
        data: PNG.to_vec(),
    }
}

// ------------------------------------------------------------ tests --

#[tokio::test]
async fn three_adapters_chat_stream_vision_and_embeddings() {
    let (a, fake, [openai, ollama, anth]) = ready().await;
    for (id, model) in [
        (openai, "good"),
        (ollama, "llama3.2:3b"),
        (anth, anthropic::DEFAULT_MODEL),
    ] {
        let c = client(&a, id, model).await;
        // Non-streaming.
        let r = c.chat(&ChatRequest::user("Say OK", 64)).await.unwrap();
        assert_eq!(r.text, "OK", "{model}");
        assert!(
            r.usage.input > 0 && r.usage.output > 0,
            "{model}: {:?}",
            r.usage
        );
        // Streaming: the pieces arrive through the channel.
        let (tx, mut rx) = mpsc::channel(64);
        let req = ChatRequest::user("Describe descaling", 64);
        let r = c.chat_stream(&req, tx).await.unwrap();
        let mut pieces = Vec::new();
        while let Ok(p) = rx.try_recv() {
            pieces.push(p);
        }
        assert_eq!(pieces.concat(), r.text, "{model}");
        assert_eq!(r.text, "OK", "{model}");
        assert!(
            r.usage.input > 0 && r.usage.output > 0,
            "{model}: {:?}",
            r.usage
        );
        // Vision: an image goes with the prompt.
        let r = c.vision(vec![image()], "What is this?", 64).await.unwrap();
        assert_eq!(r.text, "A red square.", "{model}");
    }
    // Wire details per protocol.
    let seen = fake.seen();
    let anth_req = seen.iter().find(|s| s.path == "/v1/messages").unwrap();
    assert_eq!(anth_req.headers["anthropic-version"], "2026-10-21");
    assert_eq!(anth_req.headers["x-api-key"], ANTHROPIC_KEY);
    assert!(anth_req.headers["content-type"].starts_with("application/json"));
    assert_eq!(anth_req.body["model"], "claude-opus-5-5");
    assert_eq!(anth_req.body["output_config"]["effort"], "medium");
    for k in ["temperature", "top_p", "top_k", "thinking"] {
        assert!(anth_req.body.get(k).is_none(), "{k} sent");
    }
    let anth_img = seen
        .iter()
        .filter(|s| s.path == "/v1/messages")
        .find(|s| s.body["messages"][0]["content"][0]["type"] == "image")
        .unwrap();
    assert_eq!(anth_img.body["messages"][0]["content"][1]["type"], "text");
    let ol = seen.iter().find(|s| s.path == "/api/chat").unwrap();
    assert_eq!(
        ol.body["stream"], false,
        "Ollama streams unless told not to"
    );
    assert_eq!(ol.body["options"]["num_predict"], 64);
    assert!(!ol.headers.contains_key("authorization"));
    let oa = seen
        .iter()
        .find(|s| s.path == "/v1/chat/completions" && s.body["stream"] == true)
        .unwrap();
    assert_eq!(oa.body["stream_options"]["include_usage"], true);

    // Embeddings: OpenAI-compatible and Ollama, in input order.
    let inputs = vec!["a".to_owned(), "bbb".to_owned()];
    for (id, model) in [(openai, "embed"), (ollama, "nomic-embed-text")] {
        let e = client(&a, id, model).await.embed(&inputs).await.unwrap();
        assert_eq!(
            e.vectors,
            vec![vec![1.0, 1.0, 0.5], vec![3.0, 1.0, 0.5]],
            "{model}"
        );
        assert!(e.usage.input > 0);
    }
    // Anthropic has none.
    let err = client(&a, anth, "claude-opus-5-5")
        .await
        .embed(&inputs)
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::NotSupported(_)), "{err}");
    assert!(err.to_string().contains("no embeddings"), "{err}");

    // Every call is in both ledgers: HTTP under `ai`, tokens in ai_usage.
    let usage = a.usage();
    assert_eq!(usage.len(), 3 * 3 + 3);
    assert!(
        usage
            .iter()
            .filter(|u| u.outcome == store::Outcome::Ok)
            .all(|u| u.tokens_in > 0 && u.duration_ms >= 0 && u.feature == "ingest")
    );
    assert!(
        usage
            .iter()
            .any(|u| u.operation == "vision" && u.provider_kind == "anthropic")
    );
    assert_eq!(
        a.ledger().len(),
        3 * 3 + 2,
        "the Anthropic embedding never left"
    );
}

#[tokio::test]
async fn json_output_is_validated_and_invalid_answers_are_rejected() {
    let (a, fake, [openai, ollama, anth]) = ready().await;
    let req = ChatRequest {
        system: Some("Summarise the page.".into()),
        ..ChatRequest::user(
            "Page text: Descale every month. E24 means blocked pump.",
            256,
        )
    };
    for (id, model) in [
        (openai, "good"),
        (ollama, "llama3.2:3b"),
        (anth, "claude-opus-5-5"),
    ] {
        let r = client(&a, id, model)
            .await
            .chat_json(&req, &schema())
            .await
            .unwrap();
        assert_eq!(r.json, Some(summary()), "{model}");
    }
    let seen = fake.seen();
    assert!(
        seen.iter()
            .any(|s| s.body["response_format"]["json_schema"]["strict"] == true)
    );
    assert!(
        seen.iter()
            .any(|s| s.path == "/api/chat" && s.body["format"]["type"] == "object")
    );
    assert!(
        seen.iter()
            .any(|s| s.body["output_config"]["format"]["type"] == "json_schema")
    );

    // Not JSON: rejected and recorded as invalid output.
    let err = client(&a, openai, "bad-json")
        .await
        .chat_json(&req, &schema())
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::InvalidOutput(_)), "{err}");
    assert!(
        a.usage()
            .iter()
            .any(|u| u.outcome == store::Outcome::InvalidOutput)
    );

    // JSON of the wrong shape: rejected too.
    let wrong = JsonSchema {
        name: "x".into(),
        schema: json!({"type": "object", "required": ["title"], "properties": {"title": {"type": "string"}}}),
    };
    let err = client(&a, openai, "good")
        .await
        .chat_json(&req, &wrong)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("missing \"title\""), "{err}");

    // A server that refuses `response_format`: the schema goes into the
    // prompt and the fenced answer is extracted and validated.
    let r = client(&a, openai, "no-schema")
        .await
        .chat_json(&req, &schema())
        .await
        .unwrap();
    assert_eq!(r.json, Some(summary()));
    let last = fake
        .seen()
        .into_iter()
        .rfind(|s| s.body["model"] == "no-schema")
        .unwrap();
    assert!(last.body.get("response_format").is_none());
    assert!(
        last.body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("JSON schema")
    );
    // The refusal is remembered: the next call puts the schema into the
    // prompt at once (one request, not two).
    let before = fake.seen().len();
    client(&a, openai, "no-schema")
        .await
        .chat_json(&req, &schema())
        .await
        .unwrap();
    let after = fake.seen();
    assert_eq!(after.len(), before + 1);
    assert!(after.last().unwrap().body.get("response_format").is_none());
    // An error that is not about the schema (a missing model) is returned
    // as it is, without a second try.
    let before = fake.seen().len();
    let err = client(&a, openai, "missing")
        .await
        .chat_json(&req, &schema())
        .await
        .unwrap_err();
    assert!(
        matches!(err, AiError::Provider { status: 404, .. }),
        "{err}"
    );
    assert_eq!(fake.seen().len(), before + 1);
    // A generic "invalid JSON body" 400 is not about the schema: no second
    // try, and nothing is remembered (the next call asks for the schema
    // again).
    for _ in 0..2 {
        let before = fake.seen().len();
        let err = client(&a, openai, "bad-body")
            .await
            .chat_json(&req, &schema())
            .await
            .unwrap_err();
        assert!(
            matches!(err, AiError::Provider { status: 400, .. }),
            "{err}"
        );
        let seen = fake.seen();
        assert_eq!(seen.len(), before + 1);
        assert!(seen.last().unwrap().body.get("response_format").is_some());
    }
}

#[tokio::test]
async fn anthropic_refusals_and_cut_off_answers_are_clear_errors() {
    let (a, _fake, [_, _, anth]) = ready().await;
    let req = ChatRequest::user("Something", 128);
    for stream in [false, true] {
        let c = client(&a, anth, "refuse").await;
        let err = if stream {
            let (tx, _rx) = mpsc::channel(64);
            c.chat_stream(&req, tx).await.unwrap_err()
        } else {
            c.chat(&req).await.unwrap_err()
        };
        assert!(
            matches!(&err, AiError::Refused { category: Some(c) } if c == "cyber"),
            "{err:?}"
        );
        assert_eq!(
            err.to_string(),
            "the model declined to answer (refusal, category: cyber)"
        );
        let c = client(&a, anth, "cutoff").await;
        let err = if stream {
            let (tx, _rx) = mpsc::channel(64);
            c.chat_stream(&req, tx).await.unwrap_err()
        } else {
            c.chat(&req).await.unwrap_err()
        };
        assert!(matches!(err, AiError::Truncated), "{err:?}");
    }
    let usage = a.usage();
    assert_eq!(
        usage
            .iter()
            .filter(|u| u.outcome == store::Outcome::Refused)
            .count(),
        2
    );
    assert_eq!(
        usage
            .iter()
            .filter(|u| u.outcome == store::Outcome::Truncated)
            .count(),
        2
    );
    // Tokens are counted even for a refusal (they are billed).
    assert!(usage.iter().all(|u| u.tokens_in > 0));

    // No assistant prefill is ever sent.
    let mut prefill = req.clone();
    prefill
        .messages
        .push(manualhive_server::ai::Message::assistant("{"));
    let err = client(&a, anth, "claude-opus-5-5")
        .await
        .chat(&prefill)
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::Invalid(_)), "{err}");
}

#[tokio::test]
async fn keys_never_appear_in_errors_ledgers_or_answers() {
    let (addr, _fake) = start_fake().await;
    let a = app();
    a.switch(true, json!({})).await;
    // A wrong key: the fake echoes it back in its error.
    let wrong = "sk-wrong-key-0a9f8e7d";
    let id = a.provider("openai", addr, Some(wrong)).await;
    let err = client(&a, id, "good")
        .await
        .chat(&ChatRequest::user("x", 8))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("401") && msg.contains("invalid key Bearer …"),
        "{msg}"
    );
    assert!(!msg.contains(wrong), "{msg}");
    let test = a
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{id}/test"),
            Some(json!({"model": "good"})),
        )
        .await;
    assert_eq!(test["ok"], false);
    assert_eq!(test["leaves_home_network"], false);
    for (path, body) in [
        ("/api/settings/ai", None),
        ("/api/ai/usage", None),
        ("/api/ai/queue", None),
        ("/api/outbound?feature=ai", None),
    ] {
        let r = a.call(Method::GET, path, &a.admin, body).await;
        assert!(r.status.is_success(), "{path}");
        assert!(
            !r.text().contains(wrong),
            "{path} leaks the key: {}",
            r.text()
        );
    }
    assert!(!test.to_string().contains(wrong));
    for u in a.usage() {
        assert!(!format!("{u:?}").contains(wrong));
    }
    for l in a.ledger() {
        assert!(!format!("{l:?}").contains(wrong));
    }
    assert!(!format!("{:?}", client(&a, id, "good").await).contains(wrong));

    // Write-only: the view says only that one is set; a new address needs
    // the key again.
    let view = a.ok(Method::GET, "/api/settings/ai", None).await;
    assert_eq!(view["providers"][0]["key_set"], true);
    let r = a
        .call(
            Method::PUT,
            &format!("/api/ai/providers/{id}"),
            &a.admin,
            Some(json!({"base_url": "http://other.lan:8080"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let v = a
        .ok(
            Method::PUT,
            &format!("/api/ai/providers/{id}"),
            Some(json!({"base_url": "http://other.lan:8080", "api_key": ""})),
        )
        .await;
    assert_eq!(v["key_set"], false);
}

#[tokio::test]
async fn a_redirect_from_a_key_bearing_request_is_refused() {
    let (a, fake, [openai, ..]) = ready().await;
    let err = client(&a, openai, "redirect")
        .await
        .chat(&ChatRequest::user("x", 8))
        .await
        .unwrap_err();
    assert!(
        matches!(err, AiError::Provider { status: 307, .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("never followed"), "{err}");
    assert_eq!(
        fake.elsewhere.load(Ordering::SeqCst),
        0,
        "the key travelled"
    );
    let l = a.ledger();
    assert_eq!(l.len(), 1, "one hop, no retry, no follow");
    assert_eq!(l[0].status, Some(307));
}

#[tokio::test]
async fn retries_with_backoff_timeouts_and_cancellation() {
    let (a, fake, [openai, ..]) = ready().await;
    // 503 once, then fine.
    let r = client(&a, openai, "flaky")
        .await
        .chat(&ChatRequest::user("x", 8))
        .await
        .unwrap();
    assert_eq!(r.text, "OK");
    assert_eq!(fake.flaky.load(Ordering::SeqCst), 2);
    let statuses: Vec<Option<i64>> = a.ledger().iter().map(|l| l.status).collect();
    assert_eq!(statuses, vec![Some(200), Some(503)]);

    // A slow provider times out (each try), within the configured time.
    let started = std::time::Instant::now();
    let mut t = fast();
    t.chat_timeout = Duration::from_millis(300);
    t.retries = 1;
    a.state.ai.set_tuning(t);
    let err = client(&a, openai, "slow")
        .await
        .chat(&ChatRequest::user("x", 8))
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::Timeout), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
    a.state.ai.set_tuning(fast());

    // Cancellation stops a call while it waits.
    let scope = Scope::new("ingest");
    let cancel = scope.cancel.clone();
    let c = a
        .state
        .ai
        .provider_client(openai, "slow".into(), scope)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let call = tokio::spawn(async move { c.chat(&ChatRequest::user("x", 8)).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    cancel.cancel();
    let err = call.await.unwrap().unwrap_err();
    assert!(matches!(err, AiError::Cancelled), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(a.usage()[0].outcome, store::Outcome::Cancelled);
    assert_eq!(a.ledger()[0].error.as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn settings_are_admin_only_and_validated() {
    let (addr, _fake) = start_fake().await;
    let a = app();
    for (method, path) in [
        (Method::GET, "/api/settings/ai"),
        (Method::GET, "/api/ai/queue"),
        (Method::GET, "/api/ai/usage"),
        (Method::POST, "/api/ai/queue/pause"),
    ] {
        for t in [&a.reader, &a.editor] {
            let r = a.call(method.clone(), path, t, None).await;
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}");
        }
        // Anonymous: refused (a POST without a session fails the CSRF check
        // first).
        let anon = a.call(method.clone(), path, "", None).await.status;
        assert!(
            matches!(anon, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            "{path}: {anon}"
        );
    }
    // Off by default, every feature off.
    let v = a.ok(Method::GET, "/api/settings/ai", None).await;
    assert_eq!(v["enabled"], false);
    assert!(
        v["features"]
            .as_object()
            .unwrap()
            .values()
            .all(|f| f == false)
    );
    assert_eq!(v["features"].as_object().unwrap().len(), 6);
    assert_eq!(v["defaults"]["anthropic_model"], "claude-opus-5-5");

    let anth = a.provider("anthropic", addr, Some(ANTHROPIC_KEY)).await;
    let r = a
        .call(
            Method::PUT,
            "/api/settings/ai",
            &a.admin,
            Some(json!({"roles": {"embedding": {"provider_id": anth, "model": "x"}}})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.text().contains("no embeddings"));
    for bad in [
        json!({"features": {"teleport": true}}),
        json!({"budget": {"concurrency": 9}}),
        json!({"roles": {"chat": {"provider_id": 999, "model": "x"}}}),
        json!({"roles": {"chat": {"provider_id": anth, "model": " "}}}),
    ] {
        let r = a
            .call(Method::PUT, "/api/settings/ai", &a.admin, Some(bad.clone()))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    for bad in [
        json!({"kind": "skynet", "base_url": "http://x"}),
        json!({"kind": "openai", "base_url": "ftp://x"}),
        json!({"kind": "anthropic", "base_url": "https://api.anthropic.com", "effort": "max"}),
    ] {
        let r = a
            .call(
                Method::POST,
                "/api/ai/providers",
                &a.admin,
                Some(bad.clone()),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
    // A cloud provider is flagged.
    let cloud = a
        .ok(
            Method::POST,
            "/api/ai/providers",
            Some(json!({"kind": "anthropic", "base_url": "https://api.anthropic.com", "effort": "low"})),
        )
        .await;
    assert_eq!(cloud["leaves_home_network"], true);
    assert_eq!(cloud["name"], "Anthropic");
    assert_eq!(cloud["options"]["effort"], "low");
    a.roles("chat", anth, "claude-opus-5-5").await;
    // Deleting a provider clears the roles using it.
    let r = a
        .call(
            Method::DELETE,
            &format!("/api/ai/providers/{anth}"),
            &a.admin,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let v = a.ok(Method::GET, "/api/settings/ai", None).await;
    assert_eq!(v["roles"]["chat"], Value::Null);
    // Test connection needs AI on.
    let r = a
        .call(
            Method::POST,
            &format!("/api/ai/providers/{}/test", cloud["id"]),
            &a.admin,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["error"], "feature_disabled");
    // The probe needs AI on too.
    let r = a
        .call(
            Method::POST,
            &format!("/api/ai/providers/{}/probe", cloud["id"]),
            &a.admin,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["error"], "feature_disabled");
    for t in [&a.reader, &a.editor] {
        let r = a
            .call(
                Method::POST,
                &format!("/api/ai/providers/{}/probe", cloud["id"]),
                t,
                Some(json!({})),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = a.call(Method::GET, "/api/ai/hardware", t, None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    // The routes are in the OpenAPI document.
    let spec = manualhive_server::api::spec::openapi_json();
    for p in [
        "/api/settings/ai",
        "/api/ai/providers/{id}/test",
        "/api/ai/providers/{id}/probe",
        "/api/ai/hardware",
        "/api/ai/queue/test",
    ] {
        assert!(spec.contains(p), "{p}");
    }
}

#[tokio::test]
async fn test_connection_lists_models_and_runs_a_tiny_call() {
    let (a, _fake, [openai, ollama, anth]) = ready().await;
    a.roles("chat", anth, "claude-opus-5-5").await;
    a.roles("embedding", ollama, "nomic-embed-text").await;
    let t = a
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{anth}/test"),
            Some(json!({})),
        )
        .await;
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(t["models"], json!(["claude-opus-5-5"]));
    assert_eq!(t["chat"]["reply"], "OK");
    assert_eq!(t["chat"]["model"], "claude-opus-5-5");
    let t = a
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{ollama}/test"),
            Some(json!({})),
        )
        .await;
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(t["models"], json!(["llama3.2:3b"]));
    assert_eq!(t["embed"]["dimensions"], 3);
    let t = a
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{openai}/test"),
            Some(json!({"model": "good"})),
        )
        .await;
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(t["models"], json!(["good", "embed"]));
    let usage = a.ok(Method::GET, "/api/ai/usage", None).await;
    assert!(
        usage["recent"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["feature"] == "test")
    );
    assert!(usage["today"]["requests"].as_i64().unwrap() >= 3);
    assert_eq!(usage["today_jobs"]["requests"], 0);
}

// ------------------------------------------------------------ queue --

fn job(kind: &str, key: &str, feature: &str, priority: i64) -> NewJob {
    NewJob {
        kind: kind.into(),
        feature: feature.into(),
        dedupe_key: key.into(),
        payload: json!({"key": key}),
        priority,
        max_attempts: 3,
    }
}

/// A handler that records the keys it ran.
fn recorder(log: Arc<Mutex<Vec<String>>>) -> Handler {
    Arc::new(move |ctx: JobCtx| {
        let log = log.clone();
        Box::pin(async move {
            log.lock()
                .unwrap()
                .push(ctx.job.payload["key"].as_str().unwrap_or("").to_owned());
            Ok(json!({"ran": true}))
        })
    })
}

#[tokio::test]
async fn queue_runs_by_priority_and_respects_pause_and_resume() {
    let a = app();
    a.switch(true, json!({"ingest": true, "ask": true})).await;
    let log = Arc::new(Mutex::new(Vec::new()));
    a.state.ai.register("rec", recorder(log.clone()));
    // Pause before queuing, so the worker (AI is on) waits.
    a.ok(Method::POST, "/api/ai/queue/pause", None).await;
    for (key, feature, prio) in [
        ("low", "ingest", 0),
        ("high", "ask", 10),
        ("mid", "ingest", 5),
        ("mid2", "ingest", 5),
    ] {
        a.state
            .ai
            .enqueue(job("rec", key, feature, prio))
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(a.state.ai.run_pending().await, 0, "paused");
    let q = a.ok(Method::GET, "/api/ai/queue", None).await;
    assert_eq!(q["paused"], true);
    assert_eq!(q["counts"]["queued"], 4);
    assert_eq!(q["per_feature"]["ingest"]["queued"], 3);
    a.state.ai.shutdown();
    a.ok(Method::POST, "/api/ai/queue/resume", None).await;
    // The worker is stopped (shutdown); run them here in order.
    let st = manualhive_server::ai::Ai::new(a.db.clone());
    st.set_tuning(fast());
    st.register("rec", recorder(log.clone()));
    assert_eq!(st.run_pending().await, 4);
    assert_eq!(*log.lock().unwrap(), ["high", "mid", "mid2", "low"]);
    let q = a.ok(Method::GET, "/api/ai/queue", None).await;
    assert_eq!(q["counts"]["done"], 4);
    assert_eq!(q["recent"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn the_daily_budget_stops_the_queue() {
    let (a, _fake, [openai, ..]) = ready().await;
    a.roles("chat", openai, "good").await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"budget": {"daily_requests": 2}})),
    )
    .await;
    a.ok(Method::POST, "/api/ai/queue/pause", None).await;
    for _ in 0..4 {
        let r = a
            .call(
                Method::POST,
                "/api/ai/queue/test",
                &a.admin,
                Some(json!({"prompt": "Say OK"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
    a.state.ai.shutdown();
    a.ok(Method::POST, "/api/ai/queue/resume", None).await;
    let ai = Ai::new(a.db.clone());
    ai.set_tuning(fast());
    assert_eq!(ai.run_pending().await, 2);
    let q = a.ok(Method::GET, "/api/ai/queue", None).await;
    assert_eq!(q["counts"]["done"], 2);
    assert_eq!(q["counts"]["queued"], 2);
    assert_eq!(q["budget"]["exhausted"], true);
    assert_eq!(q["budget"]["requests_today"], 2);
    // Calls outside the queue do not count against it.
    client(&a, openai, "good")
        .await
        .chat(&ChatRequest::user("x", 8))
        .await
        .unwrap();
    let u = a.ok(Method::GET, "/api/ai/usage", None).await;
    assert_eq!(
        (
            u["today"]["requests"].as_i64(),
            u["today_jobs"]["requests"].as_i64()
        ),
        (Some(3), Some(2))
    );
    // Raising the budget lets the rest run.
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"budget": {"daily_requests": 0}})),
    )
    .await;
    a.state.ai.shutdown();
    assert_eq!(ai.run_pending().await, 2);
    // The test job stored what the model said.
    let conn = a.db.connect().unwrap();
    let jobs = store::recent_jobs(&conn, 10).unwrap();
    assert!(jobs.iter().all(|j| j.state == JobState::Done));
    assert_eq!(jobs[0].result.as_ref().unwrap()["reply"], "OK");
    assert_eq!(jobs[0].kind, TEST_KIND);
}

#[tokio::test]
async fn restarts_recover_interrupted_jobs_without_running_any_twice() {
    let a = app();
    a.switch(true, json!({"ingest": true})).await;
    a.state.ai.shutdown();
    let log = Arc::new(Mutex::new(Vec::new()));
    let first = Ai::new(a.db.clone());
    first.register("rec", recorder(log.clone()));
    for k in ["a", "b", "c"] {
        first
            .enqueue(job("rec", k, "ingest", 0))
            .await
            .unwrap()
            .unwrap();
    }
    // "a" runs to the end.
    {
        let mut conn = a.db.connect().unwrap();
        let j = store::claim(&mut conn, &["ingest"], manualhive_db::now_ms())
            .unwrap()
            .unwrap();
        assert_eq!(j.payload["key"], "a");
        store::complete(&conn, j.id, &json!({})).unwrap();
        // "b" was running when the process died.
        let j = store::claim(&mut conn, &["ingest"], manualhive_db::now_ms())
            .unwrap()
            .unwrap();
        assert_eq!(j.payload["key"], "b");
    }
    // Restart: a new queue handle on the same database.
    let second = Ai::new(a.db.clone());
    second.register("rec", recorder(log.clone()));
    second.start().await;
    second.shutdown();
    let resumed = Ai::new(a.db.clone());
    resumed.register("rec", recorder(log.clone()));
    assert_eq!(resumed.run_pending().await, 2);
    assert_eq!(*log.lock().unwrap(), ["b", "c"]);
    // Done work is never queued again by its key; nothing left to run.
    assert_eq!(
        resumed.enqueue(job("rec", "a", "ingest", 0)).await.unwrap(),
        None
    );
    assert_eq!(resumed.run_pending().await, 0);
    let b = store::recent_jobs(&a.db.connect().unwrap(), 10)
        .unwrap()
        .into_iter()
        .find(|j| j.payload["key"] == "b")
        .unwrap();
    assert_eq!((b.state, b.attempts), (JobState::Done, 2));

    // Two workers on one database never share a job.
    for i in 0..20 {
        resumed
            .enqueue(job("rec", &format!("p{i}"), "ingest", 0))
            .await
            .unwrap();
    }
    log.lock().unwrap().clear();
    let other = Ai::new(a.db.clone());
    other.register("rec", recorder(log.clone()));
    let (x, y) = tokio::join!(resumed.run_pending(), other.run_pending());
    assert_eq!(x + y, 20);
    let mut ran = log.lock().unwrap().clone();
    ran.sort();
    ran.dedup();
    assert_eq!(ran.len(), 20, "a job ran twice");
}

/// Polls the job states (by dedupe key) until `done` holds.
async fn wait_jobs(
    a: &App,
    done: impl Fn(&HashMap<String, (JobState, i64)>) -> bool,
) -> HashMap<String, (JobState, i64)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let conn = a.db.connect().unwrap();
        let jobs: HashMap<String, (JobState, i64)> = store::recent_jobs(&conn, 20)
            .unwrap()
            .into_iter()
            .map(|j| (j.dedupe_key.clone(), (j.state, j.attempts)))
            .collect();
        if done(&jobs) {
            return jobs;
        }
        assert!(std::time::Instant::now() < deadline, "{jobs:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The server's own worker runs the jobs; switching a feature off through
/// `PUT /api/settings/ai` alone cancels its queued and running jobs.
#[tokio::test]
async fn switching_a_feature_off_cancels_its_jobs() {
    let a = app();
    let started = Arc::new(tokio::sync::Notify::new());
    {
        let started = started.clone();
        a.state.ai.register(
            "wait",
            Arc::new(move |ctx: JobCtx| {
                let started = started.clone();
                Box::pin(async move {
                    started.notify_one();
                    ctx.cancel.cancelled().await;
                    Err(AiError::Cancelled)
                })
            }),
        );
    }
    a.switch(true, json!({"ingest": true, "ask": true})).await;
    assert!(a.state.ai.worker_running());
    a.ok(Method::POST, "/api/ai/queue/pause", None).await;
    for (key, feature, prio) in [
        ("running", "ingest", 9),
        ("queued", "ingest", 0),
        ("other", "ask", 0),
    ] {
        a.state
            .ai
            .enqueue(job("wait", key, feature, prio))
            .await
            .unwrap()
            .unwrap();
    }
    a.ok(Method::POST, "/api/ai/queue/resume", None).await;
    // The worker runs the first job (it blocks until cancelled).
    started.notified().await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"features": {"ingest": false}})),
    )
    .await;
    let jobs = wait_jobs(&a, |j| {
        j["running"].0 == JobState::Cancelled && j["other"].0 == JobState::Running
    })
    .await;
    assert_eq!(jobs["queued"].0, JobState::Cancelled);
    // "other" (ask, still on) runs now and blocks; switching AI off stops
    // it from outside: back in the queue, the attempt not charged.
    started.notified().await;
    a.switch(false, json!({})).await;
    let jobs = wait_jobs(&a, |j| j["other"].0 == JobState::Queued).await;
    assert_eq!(jobs["other"], (JobState::Queued, 0));
    assert_eq!(jobs["running"].0, JobState::Cancelled);
    // Switching the feature on again does not revive cancelled jobs by
    // itself; queuing them again does.
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"features": {"ingest": true}})),
    )
    .await;
    assert!(
        a.state
            .ai
            .enqueue(job("wait", "queued", "ingest", 0))
            .await
            .unwrap()
            .is_some()
    );
}

/// The switches, pause and budget are read inside the claim's own
/// transaction. A feature switched off while a claim waits for the
/// database leaves its job queued: it is never claimed and then failed
/// as disabled.
#[tokio::test]
async fn a_feature_switched_off_just_before_the_claim_is_seen_by_the_claim() {
    let a = app();
    a.switch(true, json!({"ingest": true})).await;
    a.state.ai.shutdown();
    let id = store::enqueue(&a.db.connect().unwrap(), &job("rec", "k", "ingest", 0))
        .unwrap()
        .unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let st = manualhive_server::ai::Ai::new(a.db.clone());
    st.set_tuning(fast());
    st.register("rec", recorder(log.clone()));

    // Another writer holds the database; the claim has to wait for it.
    let mut conn = a.db.connect().unwrap();
    let tx = conn
        .transaction_with_behavior(manualhive_db::rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let claimer = tokio::spawn(async move { st.run_pending().await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!claimer.is_finished(), "the claim waits for the lock");
    // That writer switches the feature off (without the API's cancelling)
    // and commits: the waiting claim must see it.
    let mut s = store::get_settings(&tx).unwrap();
    s.features.insert("ingest".into(), false);
    store::set_settings(&tx, &s).unwrap();
    tx.commit().unwrap();
    assert_eq!(claimer.await.unwrap(), 0, "nothing claimed");
    assert!(log.lock().unwrap().is_empty());
    let j = store::job(&a.db.connect().unwrap(), id).unwrap();
    assert_eq!((j.state, j.attempts, j.error), (JobState::Queued, 0, None));
}

/// A handler that panics (while building its future or while
/// running) fails its job; the worker slot is given back, so the next job
/// still runs (concurrency 1).
#[tokio::test]
async fn a_panicking_handler_fails_its_job_and_frees_the_slot() {
    let a = app();
    let log = Arc::new(Mutex::new(Vec::new()));
    a.state.ai.register("rec", recorder(log.clone()));
    a.state.ai.register(
        "boom",
        Arc::new(|_ctx: JobCtx| Box::pin(async { panic!("handler bug (expected in this test)") })),
    );
    a.state.ai.register(
        "boom-early",
        Arc::new(
            |_ctx: JobCtx| -> futures_util::future::BoxFuture<'static, Result<Value, AiError>> {
                panic!("handler bug before its future (expected in this test)")
            },
        ),
    );
    a.ok(Method::POST, "/api/ai/queue/pause", None).await;
    a.switch(true, json!({"ingest": true})).await;
    for (kind, key, prio) in [
        ("boom", "b1", 9),
        ("boom-early", "b2", 8),
        ("rec", "after", 0),
    ] {
        a.state
            .ai
            .enqueue(job(kind, key, "ingest", prio))
            .await
            .unwrap()
            .unwrap();
    }
    a.ok(Method::POST, "/api/ai/queue/resume", None).await;
    let jobs = wait_jobs(&a, |j| j["after"].0 == JobState::Done).await;
    assert_eq!(jobs["b1"], (JobState::Failed, 1));
    assert_eq!(jobs["b2"], (JobState::Failed, 1));
    assert_eq!(*log.lock().unwrap(), ["after"]);
    let conn = a.db.connect().unwrap();
    let failed = store::recent_jobs(&conn, 10).unwrap();
    assert!(
        failed
            .iter()
            .filter(|j| j.state == JobState::Failed)
            .all(|j| j.error.as_deref().is_some_and(|e| e.contains("panic")))
    );
    a.state.ai.wait_idle(Duration::from_secs(2)).await;
    let q = a.ok(Method::GET, "/api/ai/queue", None).await;
    assert_eq!(q["counts"]["running"], 0);
}

/// A streamed answer whose listener stopped reading is still
/// cancelled at once (the send waits for room, or for the cancellation).
#[tokio::test]
async fn a_stuck_stream_listener_does_not_block_cancellation() {
    let (a, _fake, [openai, ..]) = ready().await;
    let scope = Scope::new("ingest");
    let cancel = scope.cancel.clone();
    let c = a
        .state
        .ai
        .provider_client(openai, "paced-0-0-10-200-1".into(), scope)
        .await
        .unwrap();
    // Room for one piece, and nobody reads.
    let (tx, _rx) = mpsc::channel(1);
    let call = tokio::spawn(async move { c.chat_stream(&ChatRequest::user("go", 400), tx).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("the cancelled call returns at once")
        .unwrap();
    assert!(matches!(res, Err(AiError::Cancelled)), "{res:?}");
    let u = a.usage();
    assert_eq!(u[0].outcome, store::Outcome::Cancelled);
}

#[tokio::test]
async fn with_ai_off_nothing_runs_and_no_client_is_built() {
    let (addr, _fake) = start_fake().await;
    let a = app();
    let id = a.provider("openai", addr, Some(OPENAI_KEY)).await;
    a.roles("chat", id, "good").await;
    a.ok(
        Method::PUT,
        "/api/settings/ai",
        Some(json!({"features": {"ingest": true}})),
    )
    .await;
    a.state.ai.start().await;
    assert!(!a.state.ai.worker_running());
    let r = a
        .call(
            Method::POST,
            "/api/ai/queue/test",
            &a.admin,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    a.state.ai.sync().await;
    assert_eq!(a.state.ai.run_pending().await, 0);
    let err = a
        .state
        .ai
        .client(Role::Chat, Scope::new("ingest"))
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::Disabled(_)), "{err}");
    assert!(!a.state.ai.worker_running());
    assert_eq!(a.state.ai.clients_built(), 0);
    assert!(a.ledger().is_empty() && a.usage().is_empty());

    // On (through the outbound switch, as Settings › Internet access does):
    // the worker starts and runs the queued job by itself.
    a.ok(
        Method::PUT,
        "/api/settings/outbound",
        Some(json!({"features": {"ai": true}})),
    )
    .await;
    assert!(a.state.ai.worker_running());
    let done = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let q = a.ok(Method::GET, "/api/ai/queue", None).await;
            if q["counts"]["done"] == 1 {
                return q;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["worker_running"], true);
    assert!(a.state.ai.clients_built() >= 1);

    // Off again: the worker ends.
    a.switch(false, json!({})).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while a.state.ai.worker_running() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn failed_jobs_are_retried_then_given_up() {
    let a = app();
    a.switch(true, json!({"ingest": true})).await;
    a.state.ai.shutdown();
    let ai = Ai::new(a.db.clone());
    ai.set_tuning(fast());
    let tries = Arc::new(AtomicUsize::new(0));
    {
        let tries = tries.clone();
        ai.register(
            "boom",
            Arc::new(move |ctx: JobCtx| {
                let tries = tries.clone();
                Box::pin(async move {
                    tries.fetch_add(1, Ordering::SeqCst);
                    if ctx.job.payload["key"] == "busy" {
                        Err(AiError::Provider {
                            status: 429,
                            message: "slow down".into(),
                            retry_after: None,
                        })
                    } else {
                        Err(AiError::Refused { category: None })
                    }
                })
            }),
        );
    }
    ai.enqueue(job("boom", "busy", "ingest", 0)).await.unwrap();
    ai.enqueue(job("boom", "no", "ingest", 0)).await.unwrap();
    for _ in 0..10 {
        ai.run_pending().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 3 attempts for the retryable one, 1 for the refusal.
    assert_eq!(tries.load(Ordering::SeqCst), 4);
    let conn = a.db.connect().unwrap();
    let jobs = store::recent_jobs(&conn, 10).unwrap();
    assert!(jobs.iter().all(|j| j.state == JobState::Failed));
    assert!(
        jobs.iter()
            .any(|j| j.error.as_deref() == Some("the AI provider answered 429: slow down"))
    );
}

// ------------------------------------------------------------ setup --

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hardware")
        .join(name)
}

#[tokio::test]
async fn hardware_is_detected_and_classified_with_ai_off() {
    let a = app();
    for (dir, arch, tier, cores) in [
        ("pi5", "aarch64", "pi", 4),
        ("n100", "x86_64", "mini_pc", 4),
        ("nvidia", "x86_64", "gpu", 16),
        ("ampere-vm", "aarch64", "mini_pc", 4),
        ("container-2g", "x86_64", "pi", 8),
    ] {
        a.state.ai.set_tuning(Tuning {
            hardware_root: fixture(dir),
            hardware_arch: arch.into(),
            ..fast()
        });
        let v = a.ok(Method::GET, "/api/ai/hardware", None).await;
        assert_eq!(v["tier"], tier, "{dir}: {v}");
        assert_eq!(v["hardware"]["cores"], cores, "{dir}");
        assert_eq!(v["hardware"]["arch"], arch);
        // The detected tier's recommendation comes first, then the others.
        let recs = v["recommendations"].as_array().unwrap();
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[0]["tier"], tier);
        assert_eq!(recs[0]["ask_pages_only"], tier == "pi");
        assert!(
            recs.iter()
                .flat_map(|r| r["models"].as_array().unwrap())
                .all(|m| m["license"] == "Apache-2.0")
        );
        assert_eq!(v["thresholds"]["min_answer_params_b"], 3.0);
    }
    // Nothing to read: still an answer (the smallest tier), never an error.
    a.state.ai.set_tuning(Tuning {
        hardware_root: "/nonexistent/manualhive".into(),
        ..fast()
    });
    let v = a.ok(Method::GET, "/api/ai/hardware", None).await;
    assert_eq!(v["tier"], "pi");
    assert_eq!(v["reason"], "unknown");
    // Read locally: no AI call, no client, nothing in the ledger.
    assert_eq!(a.state.ai.clients_built(), 0);
    assert!(a.ledger().is_empty());
}

#[tokio::test]
async fn the_probe_measures_speed_and_follows_the_thresholds() {
    let (a, _fake, [openai, ollama, _]) = ready().await;
    a.state.ai.set_tuning(Tuning {
        chat_timeout: Duration::from_secs(10),
        stream_timeout: Duration::from_secs(10),
        ..fast()
    });
    let probe = |model: &str| {
        let body = json!({"model": model});
        let path = format!("/api/ai/providers/{openai}/probe");
        let a = &a;
        async move { a.ok(Method::POST, &path, Some(body)).await }
    };
    // Fast prompt reading (400 tokens before the first piece after 50 ms)
    // and fast generation (a token every 10 ms): answers are generated.
    let v = probe("paced-50-10-400-20-4b").await;
    assert_eq!(v["answers"], "generate", "{v}");
    assert_eq!(v["warnings"], json!([]), "{v}");
    assert_eq!(v["params_b"], 4.0);
    assert_eq!(v["speed"]["prompt_tokens"], 400);
    assert_eq!(v["speed"]["output_tokens"], 20);
    assert!(v["speed"]["first_token_ms"].as_u64().unwrap() >= 50, "{v}");
    assert!(v["speed"]["prompt_tps"].as_f64().unwrap() > 44.5, "{v}");
    assert!(v["speed"]["generation_tps"].as_f64().unwrap() > 4.0, "{v}");
    assert_eq!(v["models"][0]["name"], "good");
    assert_eq!(v["leaves_home_network"], false);

    // A small model: generated, with a warning.
    let v = probe("paced-50-10-400-20-2b").await;
    assert_eq!(v["answers"], "generate", "{v}");
    assert_eq!(v["warnings"], json!(["small_model"]));

    // Slow prompt reading (30 tokens in 1.2 s: 25 a second, like a Pi 5):
    // pages only.
    let v = probe("paced-1200-10-30-20-4b").await;
    assert_eq!(v["answers"], "pages_only", "{v}");
    assert_eq!(v["warnings"], json!(["slow_prompt"]));
    assert!(v["speed"]["prompt_tps"].as_f64().unwrap() <= 25.0, "{v}");
    assert!(v["speed"]["first_token_ms"].as_u64().unwrap() >= 1200);

    // Slow generation (a token every 400 ms): pages only.
    let v = probe("paced-50-400-400-5-8b").await;
    assert_eq!(v["answers"], "pages_only", "{v}");
    assert_eq!(v["warnings"], json!(["slow_generation"]));
    assert!(v["speed"]["generation_tps"].as_f64().unwrap() < 4.0, "{v}");

    // The chat model chosen with the provider is the default; a failing
    // one reports why and is not measured.
    a.roles("chat", openai, "missing").await;
    let v = a
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{openai}/probe"),
            Some(json!({})),
        )
        .await;
    assert_eq!(v["model"], "missing");
    assert_eq!(v["answers"], "unknown");
    assert!(v["error"].as_str().unwrap().contains("404"), "{v}");
    assert_eq!(v["warnings"], json!(["size_unknown", "not_measured"]));

    // Only listing: Ollama's list says how big a model is.
    let v = a
        .ok(
            Method::POST,
            &format!("/api/ai/providers/{ollama}/probe"),
            Some(json!({"model": "llama3.2:3b", "measure": false})),
        )
        .await;
    assert_eq!(
        v["models"],
        json!([{"name": "llama3.2:3b", "params_b": 3.2}])
    );
    assert_eq!(v["params_b"], 3.2);
    assert_eq!(v["speed"], Value::Null);

    // Every call went through the AI client: in the ledger and the usage
    // ledger under the feature "probe" (warm-up, measured call, models).
    let usage = a.usage();
    let probes: Vec<_> = usage.iter().filter(|u| u.feature == "probe").collect();
    // Four measured models (list, warm-up, stream), the failing one (list,
    // warm-up) and the Ollama list.
    assert_eq!(probes.len(), 4 * 3 + 2 + 1, "{probes:?}");
    assert!(
        probes
            .iter()
            .any(|u| u.model == "paced-50-10-400-20-4b" && u.tokens_in == 400)
    );
    assert_eq!(a.ledger().len(), probes.len());
}

#[tokio::test]
async fn the_probe_is_capped_stops_early_and_does_not_time_retry_waits() {
    let (a, fake, [openai, _, _]) = ready().await;
    let tuning = Tuning {
        chat_timeout: Duration::from_secs(20),
        stream_timeout: Duration::from_secs(200),
        retry_base: Duration::from_millis(1500),
        max_retry_wait: Duration::from_secs(2),
        ..fast()
    };
    a.state.ai.set_tuning(tuning.clone());
    let path = format!("/api/ai/providers/{openai}/probe");
    let probe = |model: &str| {
        let body = json!({"model": model});
        let (a, path) = (&a, &path);
        async move { a.ok(Method::POST, path, Some(body)).await }
    };

    // The measured call fails once (503) and is retried after 1.5 s: the
    // wait is not reading time.
    let t = std::time::Instant::now();
    let v = probe("flakypaced-50-10-400-20-4b").await;
    assert!(t.elapsed() >= Duration::from_millis(1500));
    assert_eq!(v["answers"], "generate", "{v}");
    let first = v["speed"]["first_token_ms"].as_u64().unwrap();
    assert!((50..1000).contains(&first), "{v}");
    assert!(v["speed"]["prompt_tps"].as_f64().unwrap() > 400.0, "{v}");
    assert_eq!(v["speed"]["cut"], Value::Null);
    assert_eq!(fake.flaky_stream.load(Ordering::SeqCst), 2);

    // A token a second (100 to come): clearly below 4 a second, so the
    // measurement stops after about 3 s instead of waiting 100 s.
    let t = std::time::Instant::now();
    let v = probe("paced-50-1000-400-100-8b").await;
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(v["answers"], "pages_only", "{v}");
    assert_eq!(v["warnings"], json!(["slow_generation"]));
    assert_eq!(v["speed"]["cut"], "slow_generation");
    assert!(v["speed"]["generation_tps"].as_f64().unwrap() < 2.0, "{v}");
    // The cancelled call is still in the ledgers.
    assert!(
        a.usage().iter().any(
            |u| u.model == "paced-50-1000-400-100-8b" && u.outcome == store::Outcome::Cancelled
        ),
    );

    // The whole probe has a time cap (shortened here): no word within it
    // means reading is too slow.
    a.state.ai.set_tuning(Tuning {
        probe_cap: Duration::from_secs(2),
        ..tuning.clone()
    });
    let t = std::time::Instant::now();
    let v = probe("paced-6000-10-400-20-8b").await;
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    assert_eq!(v["answers"], "pages_only", "{v}");
    assert_eq!(v["warnings"], json!(["slow_prompt"]));
    assert_eq!(v["speed"]["cut"], "time_cap");
    assert_eq!(v["speed"]["output_tokens"], 0);
    // A warm-up that does not end within the cap: too long, not measured.
    let t = std::time::Instant::now();
    let v = probe("slow").await;
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    assert_eq!(v["answers"], "unknown", "{v}");
    assert!(v["error"].as_str().unwrap().contains("too long"), "{v}");
    assert_eq!(probe::MAX_PROBE_TIME, Duration::from_secs(120));
    assert_eq!(Tuning::default().probe_cap, probe::MAX_PROBE_TIME);

    // A model name over 200 bytes is refused, not ignored.
    let r = a
        .call(
            Method::POST,
            &path,
            &a.admin,
            Some(json!({"model": "m".repeat(201)})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = a
        .call(
            Method::POST,
            &format!("/api/ai/providers/{openai}/test"),
            &a.admin,
            Some(json!({"model": "m".repeat(201)})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn keys_are_not_sent_unencrypted_outside_the_home_network() {
    let (addr, _fake) = start_fake().await;
    let a = app();
    let add = |body: Value| a.call(Method::POST, "/api/ai/providers", &a.admin, Some(body));
    let r =
        add(json!({"kind": "openai", "base_url": "http://llm.example.org", "api_key": "sk-x-1"}))
            .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "insecure_key");
    // Without a key, over https, or at home: fine.
    for ok in [
        json!({"kind": "openai", "base_url": "http://llm.example.org"}),
        json!({"kind": "openai", "base_url": "https://llm.example.org", "api_key": "sk-x-1"}),
        json!({"kind": "openai", "base_url": "http://192.168.1.20:8080", "api_key": "sk-x-1"}),
    ] {
        let r = add(ok.clone()).await;
        assert_eq!(r.status, StatusCode::CREATED, "{ok}: {}", r.text());
    }
    // Explicitly allowed.
    let r = add(json!({"kind": "openai", "base_url": "http://llm.example.org", "api_key": "sk-x-1", "allow_insecure_http": true})).await;
    assert_eq!(r.status, StatusCode::CREATED);
    // Moving a keyed provider to a plain-http public address, or adding a
    // key to one: refused unless allowed.
    let home = a.provider("openai", addr, Some(OPENAI_KEY)).await;
    let path = format!("/api/ai/providers/{home}");
    let r = a
        .call(
            Method::PUT,
            &path,
            &a.admin,
            Some(json!({"base_url": "http://8.8.8.8:8080", "api_key": "sk-x-2"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "insecure_key");
    let open = a.provider("openai", addr, None).await;
    a.ok(
        Method::PUT,
        &format!("/api/ai/providers/{open}"),
        Some(json!({"base_url": "http://8.8.8.8:8080"})),
    )
    .await;
    let r = a
        .call(
            Method::PUT,
            &format!("/api/ai/providers/{open}"),
            &a.admin,
            Some(json!({"api_key": "sk-x-3"})),
        )
        .await;
    assert_eq!(r.json()["error"], "insecure_key");
    a.ok(
        Method::PUT,
        &format!("/api/ai/providers/{open}"),
        Some(json!({"api_key": "sk-x-3", "allow_insecure_http": true})),
    )
    .await;
    // Renaming touches neither: fine.
    a.ok(
        Method::PUT,
        &format!("/api/ai/providers/{open}"),
        Some(json!({"name": "Renamed"})),
    )
    .await;

    // A provider saved before the rule (a key over plain http:// to a
    // public host, never allowed) is refused when a client is built, and
    // shown as blocked until an admin edits it.
    a.switch(true, json!({"ingest": true})).await;
    let legacy = store::create_provider(
        &a.db.connect().unwrap(),
        &store::NewProvider {
            name: "Old".into(),
            kind: store::ProviderKind::Openai,
            base_url: "http://8.8.4.4:8080".into(),
            api_key: Some("sk-old-1".into()),
            options: store::ProviderOptions::default(),
        },
    )
    .unwrap()
    .id;
    let built = a.state.ai.clients_built();
    let err = a
        .state
        .ai
        .provider_client(legacy, "m".into(), Scope::new("ingest"))
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::InsecureKey(_)), "{err:?}");
    assert!(err.to_string().contains("edit the provider"), "{err}");
    a.roles("chat", legacy, "m").await;
    let err = a
        .state
        .ai
        .client(Role::Chat, Scope::new("ingest"))
        .await
        .unwrap_err();
    assert!(matches!(err, AiError::InsecureKey(_)), "{err:?}");
    assert_eq!(a.state.ai.clients_built(), built);
    let r = a
        .call(
            Method::POST,
            &format!("/api/ai/providers/{legacy}/probe"),
            &a.admin,
            Some(json!({"measure": false})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"], "insecure_key");
    let blocked = |v: &Value, id: i64| {
        v["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()["key_blocked"]
            .clone()
    };
    let v = a.ok(Method::GET, "/api/settings/ai", None).await;
    assert_eq!(blocked(&v, legacy), true);
    assert_eq!(blocked(&v, open), false);
    // The admin allows it explicitly: stored, and calls may go ahead.
    a.ok(
        Method::PUT,
        &format!("/api/ai/providers/{legacy}"),
        Some(json!({"allow_insecure_http": true})),
    )
    .await;
    let v = a.ok(Method::GET, "/api/settings/ai", None).await;
    assert_eq!(blocked(&v, legacy), false);
    a.state
        .ai
        .provider_client(legacy, "m".into(), Scope::new("ingest"))
        .await
        .unwrap();
    // So may the one allowed when it got its key.
    a.state
        .ai
        .provider_client(open, "m".into(), Scope::new("ingest"))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_wizard_saves_tier_and_ask_mode() {
    let a = app();
    let v = a.ok(Method::GET, "/api/settings/ai", None).await;
    assert_eq!(v["tier"], Value::Null);
    assert_eq!(v["ask_pages_only"], false);
    let v = a
        .ok(
            Method::PUT,
            "/api/settings/ai",
            Some(json!({"tier": "pi", "ask_pages_only": true, "features": {"embeddings": true}})),
        )
        .await;
    assert_eq!(v["tier"], "pi");
    assert_eq!(v["ask_pages_only"], true);
    let r = a
        .call(
            Method::PUT,
            "/api/settings/ai",
            &a.admin,
            Some(json!({"tier": "mainframe"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let v = a
        .ok(Method::PUT, "/api/settings/ai", Some(json!({"tier": null})))
        .await;
    assert_eq!(v["tier"], Value::Null);
    assert_eq!(v["ask_pages_only"], true);
}

/// "Delete all AI data" deletes nothing while a job's database write is
/// still under way after its cancellation (the job's future is dropped,
/// the blocking write is not), answering "still stopping", so a late job
/// cannot write AI data after the wipe; once the
/// write has finished the delete goes through and takes it too.
#[tokio::test]
async fn deleting_all_ai_data_waits_for_a_job_that_ignores_cancellation() {
    let a = app();
    let started = Arc::new(tokio::sync::Notify::new());
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    {
        let (started, release_rx) = (started.clone(), release_rx.clone());
        a.state.ai.register(
            "stubborn",
            Arc::new(move |ctx: JobCtx| {
                let (started, release_rx) = (started.clone(), release_rx.clone());
                Box::pin(async move {
                    ctx.ai
                        .db_task("test", move |conn| {
                            started.notify_one();
                            // Blocks without looking at any cancellation.
                            release_rx.lock().unwrap().recv().unwrap();
                            conn.execute(
                                "INSERT INTO ai_usage (feature, operation, provider_kind, host,
                                     model, outcome, error)
                                 VALUES ('ingest', 'models', 'openai', 'h', 'm', 'ok', 'late')",
                                [],
                            )?;
                            Ok(())
                        })
                        .await?;
                    Ok(json!({"late": true}))
                })
            }),
        );
    }
    a.switch(true, json!({"ingest": true})).await;
    a.state
        .ai
        .enqueue(job("stubborn", "s", "ingest", 0))
        .await
        .unwrap()
        .unwrap();
    started.notified().await;
    let err = a
        .state
        .ai
        .delete_all_data(Duration::from_millis(300))
        .await
        .unwrap_err();
    assert!(
        matches!(err, manualhive_server::ai::WipeError::StillStopping),
        "{err}"
    );
    assert!(!a.state.ai.wiping(), "the wipe flag is released");
    let count = |a: &App, sql: &str| -> i64 {
        a.db.connect()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(
        count(&a, "SELECT count(*) FROM ai_jobs"),
        1,
        "nothing was deleted"
    );
    // The write finishes; the delete waits for it and then takes it too.
    let wipe = {
        let ai = a.state.ai.clone();
        tokio::spawn(async move { ai.delete_all_data(Duration::from_secs(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    release_tx.send(()).unwrap();
    let d = wipe.await.unwrap().unwrap();
    assert_eq!(d.tables["ai_jobs"], 1);
    assert_eq!(
        count(&a, "SELECT count(*) FROM ai_usage WHERE error = 'late'"),
        0,
        "the late write did not survive the wipe"
    );
    assert_eq!(count(&a, "SELECT count(*) FROM ai_jobs"), 0);
}
