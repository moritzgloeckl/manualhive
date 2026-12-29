//! Smart import and structured extraction against the real router,
//! a real SQLite file, real generated PDFs processed by the real pipeline
//! (PDFium) and a local fake OpenAI-compatible provider with scripted JSON
//! answers (no real model is contacted).
//!
//! The fake reads what it is sent: an Inbox document gets brand, model and
//! device type (a model that is in its text, or one that is not), a
//! nameplate the model printed on it and an invented serial number. For a
//! page it lists every code row it sees, plus an item quoted from nowhere
//! and one spliced from two rows; a part with its number. The checks must
//! keep what stands on the page and drop the rest; the rules' own cards win
//! and are never overwritten; readers see nothing until an editor accepts.
//! Skips (with a message) when PDFium is missing, unless
//! MANUALHIVE_REQUIRE_PDFIUM=1 (set in CI).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role as UserRole};
use manualhive_db::Database;
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_ingest::pdf;
use manualhive_ingest::pdfwrite::{Document, Page};
use manualhive_server::ai::{Ai, Tuning};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

fn pdfium_or_skip(test: &str) -> bool {
    if pdf::available() {
        return true;
    }
    if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
        panic!("{test}: PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
    }
    eprintln!("SKIPPED {test}: PDFium not found (run scripts/dev-setup.sh)");
    false
}

// ------------------------------------------------------------ fake --

/// One chat call: the schema name, the text sent and whether a picture
/// went along.
type Call = (String, String, bool);

#[derive(Clone, Default)]
struct Fake {
    calls: Arc<Mutex<Vec<Call>>>,
    /// Set: the first extraction call retypes this document to a receipt
    /// before its answer goes back (a retype while the model answers).
    retype: Arc<Mutex<Option<(Database, i64)>>>,
}

impl Fake {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

/// The two-column error-code table: `(code, meaning, remedy)`, the left
/// column first.
const TABLE: &[(&str, &str, &str)] = &[
    ("E01", "No water supply.", "Open the tap."),
    ("E02", "Drain pump blocked.", "Clean the filter."),
    ("E03", "Heater fault.", "Call customer service."),
    ("E04", "Water leak.", "Unplug the appliance."),
    ("E05", "Too much foam.", "Use less detergent."),
    ("E06", "Sensor fault.", "Restart the programme."),
    ("E07", "Door open.", "Close the door."),
    ("E08", "Motor overload.", "Reduce the load."),
    ("E09", "Low pressure.", "Check the hose."),
    ("E10", "Lid sensor fault.", "Call customer service."),
    ("E11", "Supply hose kinked.", "Straighten the hose."),
    ("E12", "Drum blocked.", "Remove the item."),
];

fn is_code(t: &str) -> bool {
    t.len() == 3 && t.starts_with('E') && t[1..].chars().all(|c| c.is_ascii_digit())
}

/// The page text inside the data block.
fn data_of(text: &str) -> &str {
    let start = text.find("<<<DATA-").map_or(0, |i| {
        text[i..].find('\n').map_or(text.len(), |j| i + j + 1)
    });
    let end = text[start..]
        .find("\nDATA-")
        .map_or(text.len(), |i| start + i);
    &text[start..end]
}

/// Code items for every code row seen (each from its code to the next
/// code of the line), except E11, which is spliced from two rows; an item
/// from nowhere; the part with its number.
fn items_for(page: &str) -> Value {
    let mut codes = Vec::new();
    let mut parts = Vec::new();
    for line in page.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        let starts: Vec<usize> = (0..toks.len()).filter(|&i| is_code(toks[i])).collect();
        for (k, &i) in starts.iter().enumerate() {
            let end = starts.get(k + 1).copied().unwrap_or(toks.len());
            let quote = toks[i..end].join(" ");
            let code = toks[i];
            if code == "E11" {
                continue;
            }
            let rest = toks[i + 1..end].join(" ");
            let (meaning, remedy) = rest.split_once(". ").unwrap_or((rest.as_str(), ""));
            codes.push(json!({"code": code, "meaning": meaning, "remedy": remedy, "quote": quote}));
        }
        if line.contains("Part no.") {
            parts.push(
                json!({"name": "Filter set", "part_number": "00 611 857", "quote": line.trim()}),
            );
        }
    }
    if page.contains("E11") {
        // Spliced: E11's code with E07's remedy.
        codes.push(
            json!({"code": "E11", "meaning": "Supply hose kinked", "remedy": "Close the door",
                          "quote": "E11 Supply hose kinked. Close the door."}),
        );
        // Not on the page at all.
        codes.push(
            json!({"code": "E77", "meaning": "Heater broken", "remedy": "Replace the heater",
                          "quote": "E77 Heater broken. Replace the heater."}),
        );
    }
    json!({"codes": codes, "tasks": [], "parts": parts})
}

async fn chat(State(f): State<Fake>, Json(b): Json<Value>) -> Response {
    let model = b["model"].as_str().unwrap_or_default().to_owned();
    let schema = b["response_format"]["json_schema"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let user = b["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .cloned()
        .unwrap_or(Value::Null);
    let (text, picture) = match &user["content"] {
        Value::String(s) => (s.clone(), false),
        Value::Array(parts) => (
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            parts.iter().any(|p| p["type"] == "image_url"),
        ),
        _ => (String::new(), false),
    };
    f.calls
        .lock()
        .unwrap()
        .push((schema.clone(), text.clone(), picture));
    let content = match schema.as_str() {
        "document_fields" => {
            if text.contains("CN 4315") {
                json!({"brand": "Liebherr", "model": "CN 4315", "device_type": "Fridge-freezer",
                       "doc_type": "manual"})
            } else {
                // A model number the document does not have.
                json!({"brand": "Liebherr", "model": "KGN 39VL 45", "device_type": "Fridge-freezer",
                       "doc_type": "manual"})
            }
        }
        "nameplate_fields" => json!({"brand": "Bosch", "model": "XQ 4417 B",
                                     "serial": "FD 1234 5678", "device_type": "Dishwasher"}),
        "structured_items" => {
            if let Some((db, doc)) = f.retype.lock().unwrap().take() {
                db.connect()
                    .unwrap()
                    .execute(
                        "UPDATE documents SET doc_type = 'receipt' WHERE id = ?1",
                        [doc],
                    )
                    .unwrap();
            }
            items_for(data_of(&text))
        }
        _ => json!({}),
    }
    .to_string();
    Json(json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": model,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70}
    }))
    .into_response()
}

async fn start_fake() -> (SocketAddr, Fake) {
    let fake = Fake::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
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
    provider: i64,
    fake: Fake,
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
        retries: 0,
        retry_base: Duration::from_millis(10),
        max_retry_wait: Duration::from_millis(50),
        chat_timeout: Duration::from_secs(10),
        job_backoff: vec![Duration::from_millis(1)],
        idle_wait: Duration::from_millis(200),
        ..Tuning::default()
    }
}

/// AI with a chat model `chat-a` and a vision model `vision-a`, with the
/// given features on. The server's own queue worker is stopped: tests run
/// the queue themselves.
async fn app(features: Value) -> App {
    let (addr, fake) = start_fake().await;
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    state.ai.set_tuning(fast());
    let mut a = App {
        router: router(state.clone()),
        state,
        admin: token(&db, "admin", UserRole::Admin),
        editor: token(&db, "ed", UserRole::Editor),
        reader: token(&db, "rd", UserRole::Reader),
        db,
        _dir: dir,
        provider: 0,
        fake,
    };
    let p = a
        .ok(
            Method::POST,
            "/api/ai/providers",
            Some(json!({"kind": "openai", "name": "Local", "base_url": format!("http://{addr}")})),
        )
        .await;
    a.provider = p["id"].as_i64().unwrap();
    a.settings(json!({
        "enabled": true,
        "features": features,
        "vision_max_px": 512,
        "roles": {
            "chat": {"provider_id": a.provider, "model": "chat-a"},
            "vision": {"provider_id": a.provider, "model": "vision-a"}
        }
    }))
    .await;
    a
}

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<(String, Vec<u8>)>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "192.168.1.10:8080")
            .header(CSRF_HEADER, "1");
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let body = match body {
            Some((ct, b)) => {
                req = req.header(header::CONTENT_TYPE, ct);
                Body::from(b)
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            "127.0.0.1".parse().unwrap(),
            40000,
        )));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let body = body.map(|v| ("application/json".to_owned(), v.to_string().into_bytes()));
        self.send(method, path, Some(token), body).await
    }

    async fn as_user(&self, token: &str, method: Method, path: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(token, method, path, body).await;
        assert!(s.is_success(), "{path}: {s} {v}");
        v
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        self.as_user(&self.admin.clone(), method, path, body).await
    }

    async fn settings(&self, body: Value) {
        self.ok(Method::PUT, "/api/settings/ai", Some(body)).await;
        self.state.ai.shutdown();
    }

    async fn multipart(&self, path: &str, name: &str, bytes: &[u8]) -> Value {
        let boundary = "----mh-suggest-test";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let (s, v) = self
            .send(
                Method::POST,
                path,
                Some(&self.editor.clone()),
                Some((format!("multipart/form-data; boundary={boundary}"), body)),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v
    }

    /// Uploads a PDF and processes it with the real pipeline.
    async fn upload(&self, name: &str, bytes: &[u8]) -> i64 {
        let v = self.multipart("/api/documents", name, bytes).await;
        let id = v["documents"][0]["id"].as_i64().unwrap();
        let ingest = self.state.ingest.clone();
        tokio::task::spawn_blocking(move || ingest.run_until_idle().unwrap())
            .await
            .unwrap();
        id
    }

    /// Runs the queue (planning first) with a handle of its own that knows
    /// the pipeline.
    async fn run_queue(&self) -> usize {
        let ai = Ai::new(self.db.clone());
        ai.attach_ingest(self.state.ingest.clone());
        ai.set_tuning(fast());
        ai.run_pending().await
    }

    fn device_with(&self, name: &str, doc: i64) -> i64 {
        let conn = self.db.connect().unwrap();
        let d = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap();
        manualhive_db::documents::link(&conn, d.id, doc).unwrap();
        d.id
    }

    async fn inbox_item(&self, token: &str, doc: i64) -> Value {
        let v = self
            .as_user(token, Method::GET, "/api/inbox?limit=100", None)
            .await;
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"].as_i64() == Some(doc))
            .cloned()
            .expect("the document is in the Inbox")
    }
}

fn manual_pdf(lines: &[&str]) -> Vec<u8> {
    let mut p = Page::a4();
    for (i, l) in lines.iter().enumerate() {
        p = p.text(72.0, 760.0 - 18.0 * i as f32, 12.0, l);
    }
    Document {
        pages: vec![p],
        ..Default::default()
    }
    .to_bytes()
}

/// Page 1: prose; page 2: [`TABLE`] in two columns side by side (codes at
/// 50 pt and 310 pt), then a part line.
fn two_column_pdf() -> Vec<u8> {
    let p1 = Page::a4()
        .heading(72.0, 770.0, 20.0, "Washer WX-7")
        .text(
            72.0,
            735.0,
            12.0,
            "Read these instructions before using the appliance.",
        )
        .text(
            72.0,
            717.0,
            12.0,
            "The display shows a code when something is wrong.",
        );
    let mut p2 = Page::a4().heading(50.0, 780.0, 18.0, "Error codes");
    let half = TABLE.len() / 2;
    for (i, (left, right)) in TABLE[..half].iter().zip(&TABLE[half..]).enumerate() {
        let y = 740.0 - 22.0 * i as f32;
        p2 = p2
            .text(50.0, y, 10.0, left.0)
            .text(80.0, y, 10.0, &format!("{} {}", left.1, left.2))
            .text(310.0, y, 10.0, right.0)
            .text(340.0, y, 10.0, &format!("{} {}", right.1, right.2));
    }
    p2 = p2.text(50.0, 560.0, 10.0, "Filter set  Part no. 00 611 857");
    Document {
        pages: vec![p1, p2],
        ..Default::default()
    }
    .to_bytes()
}

/// [`two_column_pdf`] as a scan's text layer gives it: each line of the
/// table one run of words with single spaces, so nothing marks where the
/// right-hand table starts. The rules read the left codes with the right
/// row glued to their remedy ("E01 … Open the tap. E07 Door open. …") and
/// miss the right column.
fn messy_table_pdf() -> Vec<u8> {
    let mut p2 = Page::a4().heading(50.0, 780.0, 18.0, "Error codes");
    let half = TABLE.len() / 2;
    for (i, (l, r)) in TABLE[..half].iter().zip(&TABLE[half..]).enumerate() {
        let y = 740.0 - 22.0 * i as f32;
        let line = format!("{} {} {} {} {} {}", l.0, l.1, l.2, r.0, r.1, r.2);
        p2 = p2.text(50.0, y, 10.0, &line);
    }
    p2 = p2.text(50.0, 560.0, 10.0, "Filter set  Part no. 00 611 857");
    let p1 = Page::a4().heading(72.0, 770.0, 20.0, "Washer WX-7").text(
        72.0,
        735.0,
        12.0,
        "Read these instructions before using the appliance.",
    );
    Document {
        pages: vec![p1, p2],
        ..Default::default()
    }
    .to_bytes()
}

/// A signed-in editor's session cookie.
async fn editor_session(a: &App) -> String {
    {
        let conn = a.db.connect().unwrap();
        let hash = manualhive_server::auth::hash_password("editor password 1").unwrap();
        manualhive_db::users::create(&conn, "ed2", None, &hash, UserRole::Editor).unwrap();
    }
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::HOST, "192.168.1.10:8080")
        .header(header::CONTENT_TYPE, "application/json")
        .header(CSRF_HEADER, "1")
        .body(Body::from(
            json!({"username": "ed2", "password": "editor password 1"}).to_string(),
        ))
        .unwrap();
    req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        "127.0.0.1".parse().unwrap(),
        40000,
    )));
    let res = a.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with("mh_session="))
        .expect("a session cookie");
    cookie.split(';').next().unwrap().to_owned()
}

/// A POST with a cookie session, with or without the CSRF header.
async fn post_with_cookie(
    a: &App,
    path: &str,
    cookie: &str,
    csrf: bool,
    body: Value,
) -> StatusCode {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, "192.168.1.10:8080")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json");
    if csrf {
        req = req.header(CSRF_HEADER, "1");
    }
    let mut req = req.body(Body::from(body.to_string())).unwrap();
    req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        "127.0.0.1".parse().unwrap(),
        40000,
    )));
    a.router.clone().oneshot(req).await.unwrap().status()
}

// ----------------------------------------------------------- tests --

/// The AI reads an Inbox document and a nameplate photo; a field the rules
/// missed is offered as a fill (labelled AI), a number the text does not
/// have is flagged and never offered; the rules win; readers see nothing;
/// accepting with the AI value files the document.
#[tokio::test(flavor = "multi_thread")]
async fn smart_import_fills_what_the_rules_missed_and_flags_invented_numbers() {
    if !pdfium_or_skip("smart_import_fills_what_the_rules_missed_and_flags_invented_numbers") {
        return;
    }
    let a = app(json!({"smart_import": true})).await;
    let good = a
        .upload(
            "scan_0042.pdf",
            &manual_pdf(&[
                "Instructions for use",
                "Thank you for choosing Liebherr.",
                "Valid for: CN 4315 Index 20",
                "Read carefully before use.",
            ]),
        )
        .await;
    let invented = a
        .upload(
            "scan_0043.pdf",
            &manual_pdf(&[
                "Instructions for use",
                "Thank you for choosing Liebherr.",
                "Read carefully before use.",
            ]),
        )
        .await;
    // A nameplate whose OCR text the rules read only partly.
    let photo = manualhive_ingest::fixtures::sample_image_bytes(900, 600, image::ImageFormat::Jpeg);
    let up = a.multipart("/api/nameplates", "plate.jpg", &photo).await;
    let plate = up["drafts"][0]["id"].as_i64().unwrap();
    let ocr = "BOSCH\nGeschirrspueler\nProduct code: XQ 4417 B\nMade in Germany";
    {
        let conn = a.db.connect().unwrap();
        let fields = manualhive_core::nameplate::parse(ocr, &[]);
        assert_eq!(fields.model, None, "the rules must miss the model");
        assert_eq!(fields.serial, None);
        manualhive_db::nameplates::set_ocr_result(
            &conn,
            plate,
            &manualhive_db::nameplates::OcrResult {
                text: ocr.into(),
                rotation: 0,
                fields,
            },
        )
        .unwrap();
    }

    let editor = a.editor.clone();
    // Nothing yet: no AI box before the AI ran.
    assert!(a.inbox_item(&editor, good).await["ai"].is_null());
    a.run_queue().await;
    let calls = a.fake.calls();
    let docs: Vec<&Call> = calls.iter().filter(|c| c.0 == "document_fields").collect();
    assert_eq!(docs.len(), 2, "{calls:?}");
    // The document text goes as untrusted data.
    assert!(docs.iter().all(|c| c.1.contains("<<<DATA-")), "{docs:?}");
    let plates: Vec<&Call> = calls.iter().filter(|c| c.0 == "nameplate_fields").collect();
    assert_eq!(plates.len(), 1);
    assert!(plates[0].2, "the vision model gets the photo");
    assert!(plates[0].1.contains("XQ 4417 B"), "and its OCR text");

    // The document the rules could not read a model from.
    let item = a.inbox_item(&editor, good).await;
    assert_eq!(item["suggestions"]["model"], Value::Null, "{item}");
    let ai = &item["ai"];
    assert_eq!(ai["source"], "ai");
    assert_eq!(ai["model"]["value"], "CN 4315");
    assert_eq!(ai["model"]["status"], "fill", "{ai}");
    // The rules found the brand too: same value, the rules' stays.
    assert_eq!(ai["brand"]["status"], "same", "{ai}");
    assert_eq!(ai["model_id"], format!("{}/chat-a", a.provider));
    // An invented model number is flagged, never offered.
    let other = a.inbox_item(&editor, invented).await;
    assert_eq!(other["ai"]["model"]["value"], "KGN 39VL 45");
    assert_eq!(other["ai"]["model"]["status"], "unverified", "{other}");

    // The nameplate: the model is a fill, the invented serial is flagged.
    let draft = a
        .as_user(
            &editor,
            Method::GET,
            &format!("/api/nameplates/{plate}"),
            None,
        )
        .await;
    assert_eq!(draft["model"], Value::Null);
    assert_eq!(draft["ai"]["model"]["value"], "XQ 4417 B");
    assert_eq!(draft["ai"]["model"]["status"], "fill", "{draft}");
    assert_eq!(draft["ai"]["serial"]["status"], "unverified", "{draft}");
    assert_eq!(draft["ai"]["device_type"]["status"], "fill", "{draft}");
    // Nothing was applied by itself.
    assert_eq!(draft["serial"], Value::Null);

    // Readers see no AI suggestion.
    let reader = a.reader.clone();
    assert!(a.inbox_item(&reader, good).await["ai"].is_null());
    let r = a
        .as_user(
            &reader,
            Method::GET,
            &format!("/api/nameplates/{plate}"),
            None,
        )
        .await;
    assert!(r["ai"].is_null(), "{r}");

    // Accepting with the AI's model files the document.
    let v = a
        .as_user(
            &editor,
            Method::POST,
            &format!("/api/inbox/{good}/accept"),
            Some(json!({"model": "CN 4315", "device_type": "Fridge-freezer"})),
        )
        .await;
    let device = v["device"]["id"].as_i64().unwrap();
    let d = a
        .as_user(
            &editor,
            Method::GET,
            &format!("/api/devices/{device}"),
            None,
        )
        .await;
    assert_eq!(d["model"], "CN 4315", "{d}");
    // The queue does not read it again (nothing new), nor filed ones.
    let before = a.fake.calls().len();
    a.run_queue().await;
    assert_eq!(a.fake.calls().len(), before);

    // AI switched off (globally, or the feature): the stored suggestions
    // are not shown.
    for off in [
        json!({"enabled": false}),
        json!({"features": {"smart_import": false}}),
    ] {
        a.settings(off).await;
        assert!(a.inbox_item(&editor, invented).await["ai"].is_null());
        let r = a
            .as_user(
                &editor,
                Method::GET,
                &format!("/api/nameplates/{plate}"),
                None,
            )
            .await;
        assert!(r["ai"].is_null(), "{r}");
        a.settings(json!({"enabled": true, "features": {"smart_import": true}}))
            .await;
        assert!(!a.inbox_item(&editor, invented).await["ai"].is_null());
    }
}

/// The rules read a two-column code table (two tables side by side): every code on its page, each with its own row.
#[tokio::test(flavor = "multi_thread")]
async fn the_rules_read_two_tables_side_by_side() {
    if !pdfium_or_skip("the_rules_read_two_tables_side_by_side") {
        return;
    }
    let a = app(json!({})).await;
    let doc = a.upload("washer.pdf", &two_column_pdf()).await;
    let conn = a.db.connect().unwrap();
    let cards = manualhive_db::code_cards::for_document(&conn, doc).unwrap();
    let got: Vec<(String, String, String, Option<i64>)> = cards
        .iter()
        .map(|c| {
            (
                c.code.clone(),
                c.meaning.clone(),
                c.remedy.clone(),
                c.page_no,
            )
        })
        .collect();
    assert_eq!(got.len(), TABLE.len(), "{got:#?}");
    for (code, meaning, remedy) in TABLE {
        let c = got
            .iter()
            .find(|g| g.0 == *code)
            .unwrap_or_else(|| panic!("{code} is missing: {got:#?}"));
        assert_eq!(c.1, meaning.trim_end_matches('.'), "{c:?}");
        assert_eq!(c.2, *remedy, "{c:?}");
        assert_eq!(c.3, Some(2));
    }
    let e05 = got.iter().find(|g| g.0 == "E05").unwrap();
    assert!(!e05.2.contains("E11"), "{e05:?}");
}

/// An Inbox document retyped to a receipt loses its smart
/// import suggestion; retyped back, it is read again by itself, under a job
/// key that carries the retype counter (`|r1`).
#[tokio::test(flavor = "multi_thread")]
async fn smart_import_reads_a_document_again_after_a_retype_round_trip() {
    if !pdfium_or_skip("smart_import_reads_a_document_again_after_a_retype_round_trip") {
        return;
    }
    let a = app(json!({"smart_import": true})).await;
    let doc = a
        .upload(
            "scan_0042.pdf",
            &manual_pdf(&[
                "Instructions for use",
                "Thank you for choosing Liebherr.",
                "Valid for: CN 4315 Index 20",
            ]),
        )
        .await;
    a.run_queue().await;
    let reads = |a: &App| {
        a.fake
            .calls()
            .iter()
            .filter(|c| c.0 == "document_fields")
            .count()
    };
    assert_eq!(reads(&a), 1);
    let editor = a.editor.clone();
    assert!(!a.inbox_item(&editor, doc).await["ai"].is_null());
    let keys = |a: &App| -> Vec<String> {
        let conn = a.db.connect().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT dedupe_key FROM ai_jobs
                 WHERE feature = 'smart_import'
                   AND json_extract(payload, '$.document_id') = ?1
                 ORDER BY id",
            )
            .unwrap();
        stmt.query_map([doc], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let first = keys(&a);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(
        !first[0].contains("|r"),
        "no suffix before a retype: {first:?}"
    );

    for t in ["receipt", "manual"] {
        a.as_user(
            &editor,
            Method::PUT,
            &format!("/api/documents/{doc}"),
            Some(json!({"title": "Liebherr", "doc_type": t})),
        )
        .await;
        if t == "receipt" {
            assert!(a.inbox_item(&editor, doc).await["ai"].is_null());
        }
    }
    a.run_queue().await;
    assert_eq!(reads(&a), 2, "read again after the round trip");
    let after = keys(&a);
    assert_eq!(after.len(), 2, "{after:?}");
    assert!(after[1].ends_with("|r1"), "{after:?}");
    assert!(!a.inbox_item(&editor, doc).await["ai"].is_null());
    // Nothing more after that.
    a.run_queue().await;
    assert_eq!(reads(&a), 2);
}

/// With AI, the feature or the model off, nothing leaves the server and no
/// suggestion is shown.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_leaves_the_server_while_the_features_are_off() {
    if !pdfium_or_skip("nothing_leaves_the_server_while_the_features_are_off") {
        return;
    }
    let a = app(json!({"smart_import": false, "extraction": false})).await;
    let doc = a.upload("scan.pdf", &two_column_pdf()).await;
    a.run_queue().await;
    assert!(a.fake.calls().is_empty(), "{:?}", a.fake.calls());
    let editor = a.editor.clone();
    assert!(a.inbox_item(&editor, doc).await["ai"].is_null());
    let device = a.device_with("Washer", doc);
    let v = a
        .as_user(
            &editor,
            Method::GET,
            &format!("/api/devices/{device}/ai/extractions"),
            None,
        )
        .await;
    assert_eq!(v["enabled"], false);
    assert_eq!(v["items"], json!([]));
}

/// A two-column code table the rules mis-read (the left half, with the
/// right row glued on) and miss (the right half): the AI's rows become
/// suggestions on the right page (≥ 90 % of the table with the confirmed
/// card), new codes as new cards and the mis-read ones as replacements of
/// the rules' untouched cards, never of the confirmed one; items quoted
/// from nowhere or spliced from two rows are dropped. Readers see nothing;
/// an editor accepts (with edits) or dismisses; existing cards are never
/// overwritten; a replaced rule card does not come back; a new run keeps
/// every decision.
#[tokio::test(flavor = "multi_thread")]
async fn extraction_suggests_checked_items_and_never_overwrites_cards() {
    if !pdfium_or_skip("extraction_suggests_checked_items_and_never_overwrites_cards") {
        return;
    }
    let a = app(json!({"extraction": true})).await;
    let doc = a.upload("washer.pdf", &messy_table_pdf()).await;
    let device = a.device_with("Washer", doc);
    let rule_codes: Vec<String> = {
        let conn = a.db.connect().unwrap();
        manualhive_db::code_cards::for_document(&conn, doc)
            .unwrap()
            .into_iter()
            .map(|c| c.code_key)
            .collect()
    };
    // The rules miss most of the right column.
    assert!(
        rule_codes.len() <= TABLE.len() / 2 + 1,
        "the fixture is meant to be one the rules miss: {rule_codes:?}"
    );
    // An editor confirmed one of the rules' cards with their own words.
    let editor = a.editor.clone();
    let cards = a
        .as_user(
            &editor,
            Method::GET,
            &format!("/api/devices/{device}/codes"),
            None,
        )
        .await;
    let e01 = cards
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code_key"] == "E1")
        .cloned();
    assert!(e01.is_some(), "the rules read E01 (wrongly)");
    if let Some(c) = &e01 {
        a.as_user(
            &editor,
            Method::PATCH,
            &format!("/api/code-cards/{}", c["id"]),
            Some(json!({"meaning": "Our own words", "status": "confirmed"})),
        )
        .await;
    }

    a.run_queue().await;
    let pages: Vec<String> = a
        .fake
        .calls()
        .iter()
        .filter(|c| c.0 == "structured_items")
        .map(|c| c.1.clone())
        .collect();
    assert!(!pages.is_empty());

    let list = a
        .as_user(
            &editor,
            Method::GET,
            &format!("/api/devices/{device}/ai/extractions"),
            None,
        )
        .await;
    assert_eq!(list["enabled"], true);
    let items = list["items"].as_array().unwrap().clone();
    let codes: Vec<String> = items
        .iter()
        .filter(|i| i["kind"] == "code")
        .map(|i| manualhive_core::normalize_code(i["fields"]["code"].as_str().unwrap()))
        .collect();
    // Every item is labelled, on the table's page, with the page's words.
    for i in &items {
        assert_eq!(i["source"], "ai");
        assert_eq!(i["page_no"], 2, "{i}");
        assert_eq!(i["model_id"], format!("{}/chat-a", a.provider));
        assert!(!i["quote"].as_str().unwrap().is_empty());
    }
    // No duplicates of the rules' cards: a code the rules have is offered
    // only as the replacement of its untouched, mis-read card; the
    // confirmed E01 is not offered at all.
    assert!(!codes.contains(&"E1".to_owned()), "{codes:?}");
    for i in items.iter().filter(|i| i["kind"] == "code") {
        let c = manualhive_core::normalize_code(i["fields"]["code"].as_str().unwrap());
        if rule_codes.contains(&c) {
            assert!(
                i["replaces"]["id"].is_i64(),
                "{c} duplicates a rule card: {i}"
            );
            assert!(
                i["replaces"]["remedy"].as_str().unwrap().contains('E'),
                "the rules' card is the mis-read one: {i}"
            );
        } else {
            assert!(i["replaces"].is_null(), "{i}");
        }
    }
    // Rules and AI together cover at least 90 % of the table.
    let covered = TABLE
        .iter()
        .map(|(c, ..)| manualhive_core::normalize_code(c))
        .filter(|c| (e01.is_some() && c == "E1") || codes.contains(c))
        .count();
    assert!(
        covered * 10 >= TABLE.len() * 9,
        "covered {covered} of {}: rules {rule_codes:?}, AI {codes:?}",
        TABLE.len()
    );
    // Quoted from nowhere, or spliced from two rows: dropped.
    assert!(!codes.contains(&"E77".to_owned()), "{codes:?}");
    assert!(!codes.contains(&"E11".to_owned()), "{codes:?}");
    assert!(codes.len() >= 5, "{codes:?}");
    // The meaning and remedy are the page's words.
    let e08 = items
        .iter()
        .find(|i| i["fields"]["code"] == "E08")
        .expect("E08 is suggested");
    assert_eq!(e08["fields"]["meaning"], "Motor overload");
    assert_eq!(e08["fields"]["remedy"], "Reduce the load");
    let part = items
        .iter()
        .find(|i| i["kind"] == "part")
        .expect("the part is suggested");
    assert_eq!(part["fields"]["part_number"], "00 611 857");

    // Readers see none of it, nor do anonymous callers.
    let reader = a.reader.clone();
    let path = format!("/api/devices/{device}/ai/extractions");
    assert_eq!(
        a.call(&reader, Method::GET, &path, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        a.send(Method::GET, &path, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let reader_cards = a
        .as_user(
            &reader,
            Method::GET,
            &format!("/api/devices/{device}/codes"),
            None,
        )
        .await;
    assert!(
        !reader_cards
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["code_key"] == "E8"),
        "{reader_cards}"
    );
    let accept = format!("/api/ai/extractions/{}/accept", e08["id"]);
    let (s, _) = a
        .call(
            &reader,
            Method::POST,
            &accept,
            Some(json!({"generated_at": e08["generated_at"]})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // An old `generated_at`: 409.
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &accept,
            Some(json!({"generated_at": 1})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // The editor accepts E08 with their own remedy: readers see exactly that.
    let v = a
        .as_user(
            &editor,
            Method::POST,
            &accept,
            Some(json!({"generated_at": e08["generated_at"], "remedy": "Take out some laundry."})),
        )
        .await;
    assert_eq!(v["kind"], "code");
    let reader_cards = a
        .as_user(
            &reader,
            Method::GET,
            &format!("/api/devices/{device}/codes"),
            None,
        )
        .await;
    let card = reader_cards
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code_key"] == "E8")
        .expect("readers see the accepted card");
    assert_eq!(card["meaning"], "Motor overload");
    assert_eq!(card["remedy"], "Take out some laundry.");
    assert_eq!(card["status"], "confirmed");
    assert_eq!(card["page_no"], 2);
    // Twice: 409.
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &accept,
            Some(json!({"generated_at": e08["generated_at"]})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // The part goes to the device as a consumable.
    let v = a
        .as_user(
            &editor,
            Method::POST,
            &format!("/api/ai/extractions/{}/accept", part["id"]),
            Some(json!({"generated_at": part["generated_at"], "device_id": device})),
        )
        .await;
    assert_eq!(v["kind"], "part");
    let parts = a
        .as_user(
            &reader,
            Method::GET,
            &format!("/api/devices/{device}/consumables"),
            None,
        )
        .await
        .to_string();
    assert!(parts.contains("00 611 857"), "{parts}");

    // A user card for E09 on the device hides the AI's E09; and accepting
    // an AI code the manual already has a card for is refused.
    a.as_user(
        &editor,
        Method::POST,
        &format!("/api/devices/{device}/codes"),
        Some(json!({"code": "E09", "meaning": "Mine"})),
    )
    .await;
    let e10 = items
        .iter()
        .find(|i| i["fields"]["code"] == "E10")
        .expect("E10 is suggested")
        .clone();
    {
        let conn = a.db.connect().unwrap();
        manualhive_db::code_cards::create_accepted(
            &conn,
            doc,
            2,
            "E10",
            "An editor's card",
            "",
            "ai:test",
        )
        .unwrap();
    }
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &format!("/api/ai/extractions/{}/accept", e10["id"]),
            Some(json!({"generated_at": e10["generated_at"]})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let list = a
        .as_user(&editor, Method::GET, &path, None)
        .await
        .to_string();
    for gone in ["\"E08\"", "\"E09\"", "\"E10\"", "00 611 857"] {
        assert!(!list.contains(gone), "{gone} is still offered: {list}");
    }

    // A cookie session needs the CSRF header.
    let e07 = items
        .iter()
        .find(|i| i["fields"]["code"] == "E07")
        .expect("E07 is suggested")
        .clone();
    let cookie = editor_session(&a).await;
    let body = json!({"generated_at": e07["generated_at"]});
    let e07_accept = format!("/api/ai/extractions/{}/accept", e07["id"]);
    assert_eq!(
        post_with_cookie(&a, &e07_accept, &cookie, false, body.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_with_cookie(&a, &e07_accept, &cookie, true, body).await,
        StatusCode::CREATED
    );

    // E05: the rules glued E11's row onto its remedy; the AI's E05 is
    // offered as the replacement. Accepting it without naming the card it
    // replaces is refused (the card is never overwritten silently).
    let e05 = items
        .iter()
        .find(|i| i["fields"]["code"] == "E05")
        .expect("E05 is suggested as a replacement")
        .clone();
    let rule_e05 = e05["replaces"]["id"]
        .as_i64()
        .expect("it names the rules' card");
    assert!(
        e05["replaces"]["remedy"].as_str().unwrap().contains("E11"),
        "{e05}"
    );
    let e05_accept = format!("/api/ai/extractions/{}/accept", e05["id"]);
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &e05_accept,
            Some(json!({"generated_at": e05["generated_at"]})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    // Readers cannot, and a cookie session needs the CSRF header.
    let body = json!({"generated_at": e05["generated_at"], "replaces": rule_e05});
    let (s, _) = a
        .call(&reader, Method::POST, &e05_accept, Some(body.clone()))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(
        post_with_cookie(&a, &e05_accept, &cookie, false, body.clone()).await,
        StatusCode::FORBIDDEN
    );
    // An old `generated_at`: 409.
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &e05_accept,
            Some(json!({"generated_at": 1, "replaces": rule_e05})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        post_with_cookie(&a, &e05_accept, &cookie, true, body).await,
        StatusCode::CREATED
    );
    let reader_cards = a
        .as_user(
            &reader,
            Method::GET,
            &format!("/api/devices/{device}/codes"),
            None,
        )
        .await;
    let e5: Vec<&Value> = reader_cards
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["code_key"] == "E5" && c["status"] != "hidden")
        .collect();
    assert_eq!(e5.len(), 1, "{reader_cards}");
    assert_eq!(e5[0]["meaning"], "Too much foam");
    assert_eq!(e5[0]["remedy"], "Use less detergent");
    assert_eq!(e5[0]["status"], "confirmed");
    // Restoring the superseded rule card while the AI card is
    // visible would show E05 twice: 409 with a clear message.
    let (s, v) = a
        .call(
            &editor,
            Method::PATCH,
            &format!("/api/code-cards/{rule_e05}"),
            Some(json!({"status": "suggested"})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v.to_string().contains("replaced"), "{v}");
    // A `replaces` card that is gone (the manual was processed
    // again) is a conflict, not "not found".
    if let Some(other) = items
        .iter()
        .find(|i| i["replaces"]["id"].is_i64() && i["fields"]["code"] != "E05")
    {
        let (s, v) = a
            .call(
                &editor,
                Method::POST,
                &format!("/api/ai/extractions/{}/accept", other["id"]),
                Some(json!({"generated_at": other["generated_at"], "replaces": 999_999})),
            )
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
    } else {
        panic!("another replacement is offered");
    }
    // The rules' card is superseded (hidden) and stays so when the rules
    // run again.
    {
        let mut conn = a.db.connect().unwrap();
        let old = manualhive_db::code_cards::get(&conn, rule_e05).unwrap();
        assert_eq!(old.status, manualhive_db::code_cards::CardStatus::Hidden);
        manualhive_db::settings::delete(&conn, manualhive_db::settings::CODE_CARD_RULES_VERSION)
            .unwrap();
        manualhive_ingest::pipeline::refresh_code_rules(&mut conn).unwrap();
        let visible: Vec<_> = manualhive_db::code_cards::for_document(&conn, doc)
            .unwrap()
            .into_iter()
            .filter(|c| {
                c.code_key == "E5" && c.status != manualhive_db::code_cards::CardStatus::Hidden
            })
            .map(|c| c.remedy)
            .collect();
        assert_eq!(visible, ["Use less detergent"]);
    }

    // Dismissing E12.
    let e12 = items
        .iter()
        .find(|i| i["fields"]["code"] == "E12")
        .expect("E12 is suggested")
        .clone();
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &format!("/api/ai/extractions/{}/dismiss", e12["id"]),
            Some(json!({"generated_at": e12["generated_at"]})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // A new run (the document read again) keeps every decision and every
    // card: confirmed rule cards, accepted AI cards, the user's card.
    {
        let conn = a.db.connect().unwrap();
        conn.execute("DELETE FROM ai_jobs", []).unwrap();
    }
    a.run_queue().await;
    let list = a
        .as_user(&editor, Method::GET, &path, None)
        .await
        .to_string();
    assert!(
        !list.contains("\"E12\""),
        "dismissed stays dismissed: {list}"
    );
    assert!(!list.contains("\"E08\""), "accepted stays accepted: {list}");
    let conn = a.db.connect().unwrap();
    let all = manualhive_db::code_cards::for_device(&conn, device).unwrap();
    let e08_cards: Vec<_> = all.iter().filter(|c| c.code_key == "E8").collect();
    assert_eq!(e08_cards.len(), 1);
    assert_eq!(e08_cards[0].remedy, "Take out some laundry.");
    if e01.is_some() {
        let mine = all.iter().find(|c| c.code_key == "E1").unwrap();
        assert_eq!(mine.meaning, "Our own words");
    }
    assert_eq!(
        all.iter()
            .filter(|c| c.code_key == "E10")
            .map(|c| c.meaning.as_str())
            .collect::<Vec<_>>(),
        ["An editor's card"]
    );

    // A part without a number is the same part when its name is: not
    // offered, and accepting it is refused.
    let generated_at = {
        let prov = manualhive_db::ai_text::Provenance {
            model: format!("{}/chat-a", a.provider),
            prompt_version: 1,
            generated_at: manualhive_db::now_ms(),
        };
        let item = manualhive_db::ai_suggest::NewExtraction {
            kind: manualhive_db::ai_suggest::ExtractKind::Part,
            key: "part:name:filter set".into(),
            fields: json!({"name": "filter  SET", "part_number": null}),
            quote: "Filter set Part".into(),
        };
        manualhive_db::ai_suggest::store_page(&conn, doc, 2, &[item], &prov).unwrap();
        prov.generated_at
    };
    let id: i64 = conn
        .query_row(
            "SELECT id FROM ai_extractions WHERE key = 'part:name:filter set'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    let list = a.as_user(&editor, Method::GET, &path, None).await;
    assert!(!list.to_string().contains("part:name:filter set"), "{list}");
    let (s, _) = a
        .call(
            &editor,
            Method::POST,
            &format!("/api/ai/extractions/{id}/accept"),
            Some(json!({"generated_at": generated_at, "device_id": device})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

/// A document retyped to a receipt while extraction works
/// on it keeps no suggestion: the answer on its way is dropped, no further
/// page is sent and the job ends cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn extraction_stops_when_the_document_is_retyped_to_a_receipt() {
    if !pdfium_or_skip("extraction_stops_when_the_document_is_retyped_to_a_receipt") {
        return;
    }
    let a = app(json!({"extraction": true})).await;
    let table = |codes: &[(&str, &str, &str)]| {
        let mut p = Page::a4().heading(50.0, 780.0, 18.0, "Error codes");
        for (i, (c, m, r)) in codes.iter().enumerate() {
            p = p.text(50.0, 740.0 - 22.0 * i as f32, 10.0, &format!("{c} {m} {r}"));
        }
        p
    };
    let pdf = Document {
        pages: vec![table(&TABLE[..6]), table(&TABLE[6..])],
        ..Default::default()
    }
    .to_bytes();
    let doc = a.upload("slip.pdf", &pdf).await;
    a.device_with("Washer", doc);
    *a.fake.retype.lock().unwrap() = Some((a.db.clone(), doc));
    a.run_queue().await;
    let sent = a
        .fake
        .calls()
        .iter()
        .filter(|c| c.0 == "structured_items")
        .count();
    assert_eq!(sent, 1, "one page went out, no more");
    let conn = a.db.connect().unwrap();
    let kept: i64 = conn
        .query_row(
            "SELECT count(*) FROM ai_extractions WHERE document_id = ?1",
            [doc],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 0);
    let (state, result): (String, Option<String>) = conn
        .query_row(
            "SELECT state, result FROM ai_jobs WHERE kind = ?1 ORDER BY id DESC LIMIT 1",
            [manualhive_server::ai::extract::KIND],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "done", "{result:?}");
    assert!(result.unwrap_or_default().contains("skipped"));
    a.run_queue().await;
    let again = a
        .fake
        .calls()
        .iter()
        .filter(|c| c.0 == "structured_items")
        .count();
    assert_eq!(again, 1);

    // Retyped back to a manual, it is read again by itself.
    a.ok(
        Method::PUT,
        &format!("/api/documents/{doc}"),
        Some(json!({"title": "Washer manual", "doc_type": "manual"})),
    )
    .await;
    a.run_queue().await;
    let back = a
        .fake
        .calls()
        .iter()
        .filter(|c| c.0 == "structured_items")
        .count();
    assert_eq!(back, 3, "both pages are read");
    let (state, result): (String, Option<String>) = conn
        .query_row(
            "SELECT state, result FROM ai_jobs WHERE kind = ?1 ORDER BY id DESC LIMIT 1",
            [manualhive_server::ai::extract::KIND],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "done", "{result:?}");
    // Every item is on the device's code cards already (read from the
    // table without AI): found again, counted as duplicates.
    let result: Value = serde_json::from_str(&result.unwrap()).unwrap();
    assert_eq!(result["pages"], 2, "{result}");
    assert!(result.get("skipped").is_none(), "{result}");
    assert!(result["duplicates"].as_i64().unwrap() > 0, "{result}");
}
