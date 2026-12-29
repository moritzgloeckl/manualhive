//! Cheat sheets against the real router, a real SQLite file, real
//! generated PDFs processed by the real pipeline (PDFium) and, for the AI
//! key functions, a local fake OpenAI-compatible provider with scripted
//! JSON answers (no real model is contacted).
//!
//! The fixture device has a manual with controls (page 1), an error-code
//! table (page 2) and maintenance and a part (page 3). Every line of its
//! sheet must name a page that exists in its manuals; a code on no page,
//! a task and a part named nowhere are left out; the PDF is one page whose
//! QR code opens the device; AI-written text reaches readers, their PDF and
//! the binder only once an editor approved it, and LAN guests never.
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
use manualhive_db::ai_figures::{self, FigureBox, FigureContent, FigureKind, LegendEntry};
use manualhive_db::ai_text::{Provenance, TextStatus, Write};
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_ingest::pdf;
use manualhive_ingest::pdfwrite::{Document, Page};
use manualhive_server::ai::{Ai, Tuning};
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const BASE: &str = "https://manuals.example.com";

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

#[derive(Clone, Default)]
struct Fake {
    /// (schema name, text sent) of every chat call.
    calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl Fake {
    fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().unwrap().clone()
    }
}

/// Key functions: one checked item (Eco), one with a number the page does
/// not have, one quoted from nowhere.
fn functions_answer() -> Value {
    json!({"functions": [
        {"name": "Eco", "description": "Saves energy by washing at 40 degrees.", "source": 1,
         "quote": "Press Eco to save energy at 40 degrees."},
        {"name": "Turbo", "description": "Shortens the cycle by 30 minutes.", "source": 1,
         "quote": "The Turbo button shortens the cycle."},
        {"name": "Steam", "description": "Removes creases.", "source": 1,
         "quote": "Press Steam to remove creases."}
    ]})
}

async fn chat(State(f): State<Fake>, Json(b): Json<Value>) -> Response {
    let model = b["model"].as_str().unwrap_or_default().to_owned();
    let schema = b["response_format"]["json_schema"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let text = b["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    f.calls.lock().unwrap().push((schema.clone(), text));
    let content = match schema.as_str() {
        "cheat_sheet_functions" => functions_answer(),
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

/// A server with a provider for the fake; AI on with the given features
/// (`None`: AI off).
async fn app(features: Option<Value>) -> App {
    let (addr, fake) = start_fake().await;
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    state.ai.set_tuning(fast());
    let a = App {
        router: router(state.clone()),
        state,
        admin: token(&db, "admin", UserRole::Admin),
        editor: token(&db, "ed", UserRole::Editor),
        reader: token(&db, "rd", UserRole::Reader),
        db,
        _dir: dir,
        fake,
    };
    a.ok(
        Method::PUT,
        "/api/settings/public-url",
        Some(json!({ "public_base_url": BASE })),
    )
    .await;
    let p = a
        .ok(
            Method::POST,
            "/api/ai/providers",
            Some(json!({"kind": "openai", "name": "Local", "base_url": format!("http://{addr}")})),
        )
        .await;
    let provider = p["id"].as_i64().unwrap();
    if let Some(features) = features {
        a.settings(json!({
            "enabled": true,
            "features": features,
            "roles": {"chat": {"provider_id": provider, "model": "chat-a"}}
        }))
        .await;
    }
    a
}

struct Reply {
    status: StatusCode,
    content_type: String,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
}

impl App {
    /// A request from `ip` (no token: a LAN guest when the range is on).
    async fn raw(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        cookie: Option<(&str, bool)>,
        body: Option<Value>,
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "192.168.1.10:8080");
        if let Some(t) = token {
            req = req
                .header(header::AUTHORIZATION, format!("Bearer {t}"))
                .header(CSRF_HEADER, "1");
        }
        if let Some((c, csrf)) = cookie {
            req = req.header(header::COOKIE, c);
            if csrf {
                req = req.header(CSRF_HEADER, "1");
            }
        }
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            "192.168.1.5".parse().unwrap(),
            40000,
        )));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let content_type = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            content_type,
            bytes,
        }
    }

    async fn call(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let r = self.raw(method, path, Some(token), None, body).await;
        (r.status, r.json())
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

    async fn upload(&self, name: &str, bytes: &[u8]) -> i64 {
        let boundary = "----mh-cheat-test";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/documents")
            .header(header::HOST, "192.168.1.10:8080")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.editor))
            .header(CSRF_HEADER, "1")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            "127.0.0.1".parse().unwrap(),
            40000,
        )));
        let res = self.router.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let v: Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let id = v["documents"][0]["id"].as_i64().unwrap();
        let ingest = self.state.ingest.clone();
        tokio::task::spawn_blocking(move || ingest.run_until_idle().unwrap())
            .await
            .unwrap();
        id
    }

    async fn run_queue(&self) -> usize {
        let ai = Ai::new(self.db.clone());
        ai.attach_ingest(self.state.ingest.clone());
        ai.set_tuning(fast());
        ai.run_pending().await
    }

    async fn sheet(&self, token: &str, device: i64, query: &str) -> Value {
        self.as_user(
            token,
            Method::GET,
            &format!("/api/devices/{device}/cheat-sheet{query}"),
            None,
        )
        .await
    }

    async fn pdf_bytes(&self, token: Option<&str>, device: i64, paper: &str) -> Vec<u8> {
        let r = self
            .raw(
                Method::GET,
                &format!("/api/devices/{device}/cheat-sheet.pdf?paper={paper}"),
                token,
                None,
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.json());
        assert_eq!(r.content_type, "application/pdf");
        r.bytes
    }

    async fn binder(&self, cheat_sheets: bool) -> Vec<u8> {
        self.binder_with(cheat_sheets, false).await
    }

    async fn binder_with(&self, cheat_sheets: bool, redact: bool) -> Vec<u8> {
        let (s, v) = self
            .call(
                &self.editor.clone(),
                Method::POST,
                "/api/handover/jobs",
                Some(json!({"kind": "binder", "cheat_sheets": cheat_sheets, "redact": redact})),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        let id = v["id"].as_str().unwrap().to_owned();
        for _ in 0..600 {
            let (_, st) = self
                .call(
                    &self.editor.clone(),
                    Method::GET,
                    &format!("/api/handover/jobs/{id}"),
                    None,
                )
                .await;
            if st["state"] == "done" {
                let r = self
                    .raw(
                        Method::GET,
                        &format!("/api/handover/jobs/{id}/file"),
                        Some(&self.editor.clone()),
                        None,
                        None,
                    )
                    .await;
                assert_eq!(r.status, StatusCode::OK);
                return r.bytes;
            }
            assert_eq!(st["state"], "running", "{st}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the binder did not finish");
    }
}

/// The fixture manual: controls (page 1), an error-code table (page 2),
/// maintenance and a part (page 3).
fn fixture_pdf() -> Vec<u8> {
    let p1 = Page::a4()
        .heading(72.0, 770.0, 20.0, "Washer WX-7")
        .heading(72.0, 740.0, 14.0, "Control panel")
        .text(72.0, 715.0, 11.0, "Press Eco to save energy at 40 degrees.")
        .text(72.0, 697.0, 11.0, "The Turbo button shortens the cycle.")
        .text(72.0, 679.0, 11.0, "Do not open the door during a cycle.");
    let mut p2 = Page::a4()
        .heading(72.0, 770.0, 20.0, "Error codes")
        .heading(72.0, 745.0, 11.0, "Code")
        .heading(130.0, 745.0, 11.0, "Meaning")
        .heading(300.0, 745.0, 11.0, "Remedy");
    let rows = [
        ("E01", "No water supply", "Open the tap."),
        ("E02", "Drain pump blocked", "Clean the filter."),
        ("E03", "Heater fault", "Call customer service."),
        ("E04", "Water leak", "Unplug the appliance."),
        ("E05", "Too much foam", "Use less detergent."),
        ("E06", "Sensor fault", "Restart the programme."),
    ];
    for (i, (c, m, r)) in rows.iter().enumerate() {
        let y = 722.0 - 20.0 * i as f32;
        p2 = p2
            .text(72.0, y, 11.0, c)
            .text(130.0, y, 11.0, m)
            .text(300.0, y, 11.0, r);
    }
    let p3 = Page::a4()
        .heading(72.0, 770.0, 20.0, "Care and maintenance")
        .text(72.0, 740.0, 11.0, "Clean the filter every month.")
        .text(72.0, 722.0, 11.0, "Descale the appliance every 3 months.")
        .text(72.0, 704.0, 11.0, "Filter set  Part no. 00 611 857");
    Document {
        pages: vec![p1, p2, p3],
        info: vec![("Title".into(), "WX-7 Manual".into())],
        ..Default::default()
    }
    .to_bytes()
}

/// The fixture device: the manual linked, tasks, parts and cards (some
/// named on no page of the manual).
async fn fixture_device(a: &App) -> (i64, i64) {
    let doc = a.upload("wx7.pdf", &fixture_pdf()).await;
    let device = {
        let conn = a.db.connect().unwrap();
        let d = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: "Washer".into(),
                model: Some("WX-7".into()),
                ..Default::default()
            },
        )
        .unwrap();
        manualhive_db::documents::link(&conn, d.id, doc).unwrap();
        d.id
    };
    for task in [
        json!({"title": "Clean the filter", "every": 1, "unit": "month",
               "document_id": doc, "page_no": 3}),
        // No page given: found on page 3 by its words.
        json!({"title": "Descale the appliance", "every": 3, "unit": "month"}),
        // Named nowhere: left out.
        json!({"title": "Polish the chrome", "every": 1, "unit": "year"}),
    ] {
        a.as_user(
            &a.editor,
            Method::POST,
            &format!("/api/devices/{device}/tasks"),
            Some(task),
        )
        .await;
    }
    for part in [
        json!({"name": "Filter set", "part_number": "00611857"}),
        json!({"name": "Mystery widget"}),
    ] {
        a.as_user(
            &a.editor,
            Method::POST,
            &format!("/api/devices/{device}/consumables"),
            Some(part),
        )
        .await;
    }
    // A user card for a code on no page of the manual.
    a.as_user(
        &a.editor,
        Method::POST,
        &format!("/api/devices/{device}/codes"),
        Some(json!({"code": "E99", "meaning": "Moon phase wrong"})),
    )
    .await;
    // Cards as readers see them: E01 confirmed, E06 hidden.
    let cards = a
        .as_user(
            &a.editor,
            Method::GET,
            &format!("/api/devices/{device}/codes"),
            None,
        )
        .await;
    for (code, status) in [("E01", "confirmed"), ("E06", "hidden")] {
        let id = cards
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["code"] == code)
            .unwrap_or_else(|| panic!("{code} card: {cards}"))["id"]
            .as_i64()
            .unwrap();
        a.as_user(
            &a.editor,
            Method::PATCH,
            &format!("/api/code-cards/{id}"),
            Some(json!({ "status": status })),
        )
        .await;
    }
    (device, doc)
}

fn lines(sheet: &Value, section: &str) -> Vec<Value> {
    sheet["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == section)
        .unwrap()["lines"]
        .as_array()
        .unwrap()
        .clone()
}

fn labels(sheet: &Value, section: &str) -> Vec<String> {
    lines(sheet, section)
        .iter()
        .map(|l| l["label"].as_str().unwrap().to_owned())
        .collect()
}

fn all_lines(sheet: &Value) -> Vec<Value> {
    ["functions", "codes", "maintenance", "consumables"]
        .iter()
        .flat_map(|s| lines(sheet, s))
        .collect()
}

fn pdf_text(bytes: &[u8]) -> Vec<String> {
    let doc = pdf::engine().unwrap().open_bytes(bytes.to_vec()).unwrap();
    (0..doc.page_count())
        .map(|i| doc.extract_page(i).unwrap().text)
        .collect()
}

fn decode_all(img: &image::GrayImage) -> Vec<String> {
    let mut prepared = rqrr::PreparedImage::prepare(img.clone());
    prepared
        .detect_grids()
        .into_iter()
        .filter_map(|g| g.decode().ok().map(|(_, content)| content))
        .collect()
}

/// Every line names a page of a manual linked to the device that exists.
fn every_line_has_its_page(a: &App, sheet: &Value, device: i64) {
    let conn = a.db.connect().unwrap();
    let all = all_lines(sheet);
    assert!(!all.is_empty());
    for l in all {
        let doc = l["document_id"].as_i64().unwrap();
        let page = l["page_no"].as_i64().unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pages p JOIN device_documents dd \
                 ON dd.document_id = p.document_id \
                 WHERE dd.device_id = ?1 AND p.document_id = ?2 AND p.page_no = ?3",
                [device, doc, page],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{l}");
    }
}

fn key_of(sheet: &Value, section: &str, label: &str) -> String {
    lines(sheet, section)
        .into_iter()
        .find(|l| l["label"] == label)
        .unwrap_or_else(|| panic!("{label} in {sheet}"))["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

// ----------------------------------------------------------- tests --

/// With AI off: a reduced sheet from confirmed (reader-visible) data only;
/// every line has its page; codes, tasks and parts named on no page are
/// left out; the PDF is one page (A4 and Letter) whose QR code opens the
/// device; editors' edits survive source changes and are marked stale;
/// readers cannot edit; a cookie session needs the CSRF header; the binder
/// takes the sheet as an option. Nothing leaves the server.
#[tokio::test(flavor = "multi_thread")]
async fn without_ai_the_sheet_holds_confirmed_data_with_its_pages() {
    if !pdfium_or_skip("without_ai_the_sheet_holds_confirmed_data_with_its_pages") {
        return;
    }
    let a = app(None).await;
    let (device, _) = fixture_device(&a).await;
    let reader = a.reader.clone();
    let editor = a.editor.clone();
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(sheet["editor"], false);
    assert!(sheet["ai"].is_null());
    // The rules' cards as readers see them (E06 hidden), not E99.
    assert_eq!(
        labels(&sheet, "codes"),
        ["E01", "E02", "E03", "E04", "E05"],
        "{sheet}"
    );
    let e01 = &lines(&sheet, "codes")[0];
    assert_eq!(e01["text"], "No water supply — Open the tap.");
    assert_eq!(e01["page_no"], 2);
    assert!(e01["review"].is_null(), "readers get no review state");
    assert_eq!(
        labels(&sheet, "maintenance"),
        ["Clean the filter", "Descale the appliance"]
    );
    assert!(
        lines(&sheet, "maintenance")
            .iter()
            .all(|l| l["page_no"] == 3)
    );
    assert_eq!(labels(&sheet, "consumables"), ["Filter set"]);
    assert_eq!(lines(&sheet, "consumables")[0]["page_no"], 3);
    assert!(labels(&sheet, "functions").is_empty());
    every_line_has_its_page(&a, &sheet, device);

    // Editors see the review state; the AI is off.
    let ed = a.sheet(&editor, device, "").await;
    assert_eq!(ed["editor"], true);
    assert_eq!(ed["ai"]["enabled"], false);
    let k2 = key_of(&ed, "codes", "E02");
    let k3 = key_of(&ed, "codes", "E03");
    every_line_has_its_page(&a, &ed, device);
    let e02 = lines(&ed, "codes")
        .into_iter()
        .find(|l| l["label"] == "E02")
        .unwrap();
    assert_eq!(e02["review"]["unconfirmed"], true);
    let (s, v) = a
        .call(
            &editor,
            Method::POST,
            &format!("/api/devices/{device}/cheat-sheet/ai"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "ai_off");

    // The PDF: one page, every line with its page, the QR code opens the
    // device.
    for (paper, size) in [("a4", "595 842"), ("letter", "612 792")] {
        let bytes = a.pdf_bytes(Some(&reader), device, paper).await;
        let raw = String::from_utf8_lossy(&bytes);
        assert_eq!(raw.matches("/Type /Page ").count(), 1, "{paper}");
        assert!(raw.contains(&format!("/MediaBox [0 0 {size}]")), "{paper}");
        let text = pdf_text(&bytes).join("\n");
        for want in [
            "Cheat sheet",
            "Washer",
            "E01",
            "No water supply",
            "(p. 2)",
            "Clean the filter",
            "Part no. 00611857",
            "(p. 3)",
        ] {
            assert!(text.contains(want), "{want} missing in {paper}: {text}");
        }
        for gone in [
            "E99",
            "Moon phase",
            "Polish the chrome",
            "Mystery widget",
            "E06",
        ] {
            assert!(!text.contains(gone), "{gone} in {paper}");
        }
        let doc = pdf::engine().unwrap().open_bytes(bytes.clone()).unwrap();
        let img = doc.render_gray(0, 150.0).unwrap();
        assert_eq!(decode_all(&img), vec![format!("{BASE}/device/{device}")]);
    }
    let (s, _) = a
        .call(
            &reader,
            Method::GET,
            &format!("/api/devices/{device}/cheat-sheet.pdf?paper=a3"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Edits: readers cannot; an editor's wording reaches readers and stays
    // (marked stale) when the source changes; a hidden line is left out.
    let path = format!("/api/devices/{device}/cheat-sheet/lines");
    let (s, _) = a
        .call(
            &reader,
            Method::PATCH,
            &path,
            Some(json!({"key": k2, "text": "x"})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let r = a
        .raw(
            Method::PATCH,
            &path,
            None,
            Some(("mh_session=nonsense", false)),
            Some(json!({"key": k2, "text": "x"})),
        )
        .await;
    assert!(
        r.status == StatusCode::FORBIDDEN || r.status == StatusCode::UNAUTHORIZED,
        "{}",
        r.status
    );
    let ed = a
        .as_user(
            &editor,
            Method::PATCH,
            &path,
            Some(json!({"key": k2, "text": "Pump blocked: clean the filter (p. 2)."})),
        )
        .await;
    let e02 = lines(&ed, "codes")
        .into_iter()
        .find(|l| l["label"] == "E02")
        .unwrap();
    assert_eq!(e02["review"]["edited"], true);
    assert_eq!(e02["review"]["stale"], false);
    a.as_user(
        &editor,
        Method::PATCH,
        &path,
        Some(json!({"key": k3, "hidden": true})),
    )
    .await;
    let (s, _) = a
        .call(
            &editor,
            Method::PATCH,
            &path,
            Some(json!({"key": "code:E99", "text": "x"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "a line that is not on the sheet");
    // Discarding an edit: alone only, readers cannot, and only
    // an edit that exists.
    for (token, body, want) in [
        (
            &reader,
            json!({"key": k3, "discard": true}),
            StatusCode::FORBIDDEN,
        ),
        (
            &editor,
            json!({"key": k3, "discard": true, "hidden": false}),
            StatusCode::BAD_REQUEST,
        ),
        (
            &editor,
            json!({"key": "code:E99", "discard": true}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (s, v) = a.call(token, Method::PATCH, &path, Some(body)).await;
        assert_eq!(s, want, "{v}");
    }
    let (s, _) = a
        .call(
            &editor,
            Method::PATCH,
            &path,
            Some(json!({"key": k2, "approved": true, "seen": "x"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "no approval for non-AI text");
    // The card changes: the edit stays, marked stale.
    let cards = a
        .as_user(
            &editor,
            Method::GET,
            &format!("/api/devices/{device}/codes"),
            None,
        )
        .await;
    let e02_card = cards
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code"] == "E02")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    a.as_user(
        &editor,
        Method::PATCH,
        &format!("/api/code-cards/{e02_card}"),
        Some(json!({"meaning": "Drain pump jammed"})),
    )
    .await;
    let ed = a.sheet(&editor, device, "").await;
    let e02 = lines(&ed, "codes")
        .into_iter()
        .find(|l| l["label"] == "E02")
        .unwrap();
    assert_eq!(e02["review"]["stale"], true, "{e02}");
    assert_eq!(e02["text"], "Pump blocked: clean the filter (p. 2).");
    assert!(
        e02["review"]["generated"]
            .as_str()
            .unwrap()
            .contains("jammed")
    );
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(labels(&sheet, "codes"), ["E01", "E02", "E04", "E05"]);
    assert_eq!(
        lines(&sheet, "codes")[1]["text"],
        "Pump blocked: clean the filter (p. 2)."
    );
    // The editor's reader view is the reader's sheet.
    let preview = a.sheet(&editor, device, "?view=reader").await;
    assert_eq!(preview["editor"], false);
    assert_eq!(preview["sections"], sheet["sections"]);

    // The binder takes the sheets as an option: one more page per device.
    let plain = a.binder(false).await;
    let with = a.binder(true).await;
    let pages = |b: &[u8]| String::from_utf8_lossy(b).matches("/Type /Page ").count();
    assert_eq!(pages(&with), pages(&plain) + 1);
    let text = pdf_text(&with).join("\n");
    assert!(text.contains("Cheat sheet") && text.contains("Pump blocked: clean the filter"));
    assert!(!pdf_text(&plain).join("\n").contains("Cheat sheet"));

    // A redacted binder: the sheet's subtitle (brand and model) loses an
    // amount like every other redacted value; the device name is kept, on
    // the sheet as on the device's own page (redact.rs: device names are
    // kept).
    {
        let conn = a.db.connect().unwrap();
        conn.execute(
            "UPDATE devices SET name = 'Washer for 99 EUR', model = 'WX-7 paid 199 EUR' \
             WHERE id = ?1",
            [device],
        )
        .unwrap();
    }
    let pages = pdf_text(&a.binder_with(true, true).await);
    let sheet_page = pages
        .iter()
        .find(|p| p.contains("Cheat sheet"))
        .expect("the cheat sheet page");
    assert!(sheet_page.contains("[redacted]"), "{sheet_page}");
    assert!(!sheet_page.contains("199"), "{sheet_page}");
    assert!(sheet_page.contains("Washer for 99 EUR"), "{sheet_page}");
    assert!(
        pages
            .iter()
            .any(|p| !p.contains("Cheat sheet") && p.contains("Washer for 99 EUR")),
        "the device page keeps the same name"
    );
    assert!(sheet_page.contains("No water supply"));

    // Discarded: the hidden line is back for readers.
    a.as_user(
        &editor,
        Method::PATCH,
        &path,
        Some(json!({"key": k3, "discard": true})),
    )
    .await;
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(labels(&sheet, "codes"), ["E01", "E02", "E03", "E04", "E05"]);

    assert!(a.fake.calls().is_empty(), "{:?}", a.fake.calls());
}

/// With a fake provider: the AI's key functions are checked (quote on the
/// page, name in the quote, numbers grounded), queued and logged like
/// every AI job; readers, their PDF, the binder and LAN guests never get
/// one until an editor approved exactly that text (guests not even then);
/// nothing is sent while the feature is off.
#[tokio::test(flavor = "multi_thread")]
async fn ai_key_functions_reach_readers_only_once_approved() {
    if !pdfium_or_skip("ai_key_functions_reach_readers_only_once_approved") {
        return;
    }
    let a = app(Some(json!({"cheat_sheets": true}))).await;
    let (device, doc) = fixture_device(&a).await;
    let reader = a.reader.clone();
    let editor = a.editor.clone();
    // Background planning queues nothing: cheat sheets are on demand.
    a.run_queue().await;
    assert!(a.fake.calls().is_empty());

    let path = format!("/api/devices/{device}/cheat-sheet/ai");
    let (s, _) = a.call(&reader, Method::POST, &path, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, v) = a.call(&editor, Method::POST, &path, None).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    assert_eq!(v["result"], "queued");
    assert_eq!(v["ai"]["running"], true);
    a.run_queue().await;
    let calls = a.fake.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "cheat_sheet_functions");
    assert!(calls[0].1.contains("Press Eco to save energy"));
    // The page is data inside the markers.
    assert!(calls[0].1.contains("<<<DATA-"));
    {
        let conn = a.db.connect().unwrap();
        let usage: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ai_usage WHERE feature = 'cheat_sheets'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(usage, 1, "every call is in the AI ledger");
        let ledger: i64 = conn
            .query_row("SELECT COUNT(*) FROM outbound_requests", [], |r| r.get(0))
            .unwrap();
        assert!(ledger >= 1, "and in the outbound ledger");
    }
    // The same pages again: nothing is asked twice.
    let (s, v) = a.call(&editor, Method::POST, &path, None).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert_eq!(v["result"], "up_to_date");
    a.run_queue().await;
    assert_eq!(a.fake.calls().len(), 1);

    // Editors see the one checked function, waiting for approval.
    let ed = a.sheet(&editor, device, "").await;
    let f = lines(&ed, "functions");
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0]["label"], "Eco");
    assert_eq!(f[0]["ai"], true);
    assert_eq!(f[0]["page_no"], 1);
    assert_eq!(f[0]["document_id"], doc);
    assert_eq!(f[0]["review"]["needs_approval"], true);
    assert_eq!(f[0]["review"]["reader_visible"], false);
    assert!(ed["ai"]["generated_at"].as_i64().unwrap() > 0);
    every_line_has_its_page(&a, &ed, device);
    let ai_text = "Saves energy by washing at 40 degrees.";

    // Readers: not on their sheet, PDF or the binder; the editor's print
    // preview neither.
    let sheet = a.sheet(&reader, device, "").await;
    assert!(labels(&sheet, "functions").is_empty(), "{sheet}");
    let preview = a.sheet(&editor, device, "?view=reader").await;
    assert!(labels(&preview, "functions").is_empty());
    for token in [&reader, &editor] {
        let text = pdf_text(&a.pdf_bytes(Some(token), device, "a4").await).join("\n");
        assert!(!text.contains("Saves energy"), "{text}");
    }
    assert!(
        !pdf_text(&a.binder(true).await)
            .join("\n")
            .contains("Saves energy")
    );

    // Approving needs the text the editor saw.
    let lines_path = format!("/api/devices/{device}/cheat-sheet/lines");
    let (s, _) = a
        .call(
            &editor,
            Method::PATCH,
            &lines_path,
            Some(json!({"key": "fn:eco", "approved": true, "seen": "Saves energy."})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = a
        .call(
            &reader,
            Method::PATCH,
            &lines_path,
            Some(json!({"key": "fn:eco", "approved": true, "seen": ai_text})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let ed = a
        .as_user(
            &editor,
            Method::PATCH,
            &lines_path,
            Some(json!({"key": "fn:eco", "approved": true, "seen": ai_text})),
        )
        .await;
    assert_eq!(lines(&ed, "functions")[0]["review"]["approved"], true);
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(labels(&sheet, "functions"), ["Eco"]);
    assert_eq!(lines(&sheet, "functions")[0]["text"], ai_text);
    assert_eq!(lines(&sheet, "functions")[0]["ai"], true);
    let text = pdf_text(&a.pdf_bytes(Some(&reader), device, "a4").await).join("\n");
    assert!(text.contains("Saves energy"), "{text}");
    assert!(text.contains("Eco"));

    // A new AI run writes other text B for Eco: the approval of A does not
    // carry over, not even when an editor saves the line without changes
    // (text: null, re-basing it on B).
    let new_text = "Washes at 40 degrees to save energy.";
    {
        let conn = a.db.connect().unwrap();
        let n = conn
            .execute(
                "UPDATE ai_cheat_functions SET description = ?1 WHERE device_id = ?2",
                (new_text, device),
            )
            .unwrap();
        assert_eq!(n, 1);
    }
    let sheet = a.sheet(&reader, device, "").await;
    assert!(labels(&sheet, "functions").is_empty(), "{sheet}");
    let ed = a
        .as_user(
            &editor,
            Method::PATCH,
            &lines_path,
            Some(json!({"key": "fn:eco", "text": null})),
        )
        .await;
    let eco = &lines(&ed, "functions")[0];
    assert_eq!(eco["review"]["approved"], false, "{eco}");
    assert_eq!(eco["review"]["needs_approval"], true);
    let sheet = a.sheet(&reader, device, "").await;
    assert!(labels(&sheet, "functions").is_empty(), "{sheet}");
    let text = pdf_text(&a.pdf_bytes(Some(&reader), device, "a4").await).join("\n");
    assert!(!text.contains("Washes at 40"), "{text}");
    // Approving B needs B as seen.
    let (s, _) = a
        .call(
            &editor,
            Method::PATCH,
            &lines_path,
            Some(json!({"key": "fn:eco", "text": null, "approved": true, "seen": ai_text})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    a.as_user(
        &editor,
        Method::PATCH,
        &lines_path,
        Some(json!({"key": "fn:eco", "approved": true, "seen": new_text})),
    )
    .await;
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(lines(&sheet, "functions")[0]["text"], new_text);

    // A code card from a document hidden from LAN guests (a receipt):
    // readers get it (on the manual page with the code), guests not at all
    // (as on `/codes`), not even moved to another page.
    let receipt = a
        .upload(
            "receipt.pdf",
            &Document {
                pages: vec![Page::a4().text(72.0, 770.0, 11.0, "Invoice WX-7 E04")],
                ..Default::default()
            }
            .to_bytes(),
        )
        .await;
    {
        let conn = a.db.connect().unwrap();
        conn.execute(
            "UPDATE documents SET doc_type = 'receipt' WHERE id = ?1",
            [receipt],
        )
        .unwrap();
        manualhive_db::documents::link(&conn, device, receipt).unwrap();
    }
    a.as_user(
        &editor,
        Method::POST,
        &format!("/api/devices/{device}/codes"),
        Some(json!({"code": "E04", "meaning": "Noted on the receipt",
                    "document_id": receipt, "page_no": 1})),
    )
    .await;
    let sheet = a.sheet(&reader, device, "").await;
    let e04 = lines(&sheet, "codes")
        .into_iter()
        .find(|l| l["label"] == "E04")
        .unwrap();
    assert_eq!(e04["text"], "Noted on the receipt", "{e04}");
    assert_eq!(e04["document_id"], doc);

    // LAN guests: the sheet and its PDF without any AI-derived line.
    a.ok(
        Method::PUT,
        "/api/settings/lan-reader",
        Some(json!({"enabled": true, "ranges": ["192.168.0.0/16"]})),
    )
    .await;
    let g = a
        .raw(
            Method::GET,
            &format!("/api/devices/{device}/cheat-sheet"),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(g.status, StatusCode::OK, "{}", g.json());
    let g = g.json();
    assert_eq!(g["guest"], true);
    assert!(labels(&g, "functions").is_empty(), "{g}");
    assert_eq!(labels(&g, "codes"), ["E01", "E02", "E03", "E04", "E05"]);
    let e04 = lines(&g, "codes")
        .into_iter()
        .find(|l| l["label"] == "E04")
        .unwrap();
    assert_eq!(e04["text"], "Water leak — Unplug the appliance.", "{e04}");
    assert!(!g.to_string().contains("receipt"), "{g}");
    let text = pdf_text(&a.pdf_bytes(None, device, "a4").await).join("\n");
    assert!(!text.contains("Noted on the receipt"));
    assert!(!text.contains("Saves energy"));
    assert!(text.contains("No water supply"));
    let g = a
        .raw(
            Method::PATCH,
            &lines_path,
            None,
            None,
            Some(json!({"key": "fn:eco", "hidden": true})),
        )
        .await;
    assert!(g.status == StatusCode::UNAUTHORIZED || g.status == StatusCode::FORBIDDEN);

    // An approved figure legend is reader-visible already; an
    // unreviewed one is not on any sheet.
    {
        let conn = a.db.connect().unwrap();
        let page_id: i64 = conn
            .query_row(
                "SELECT id FROM pages WHERE document_id = ?1 AND page_no = 1",
                [doc],
                |r| r.get(0),
            )
            .unwrap();
        let b = |y: f64| FigureBox {
            x0: 0.1,
            y0: y,
            x1: 0.4,
            y1: y + 0.1,
        };
        ai_figures::record_scan(
            &conn,
            page_id,
            &[
                ai_figures::NewFigure {
                    kind: FigureKind::Image,
                    bbox: b(0.5),
                },
                ai_figures::NewFigure {
                    kind: FigureKind::Image,
                    bbox: b(0.7),
                },
            ],
        )
        .unwrap();
        let figs = ai_figures::figures(&conn, doc).unwrap();
        for (f, legend) in [
            (
                &figs[0],
                vec![("Flame", "Heats the water"), ("Leaf", "Eco programme")],
            ),
            (&figs[1], vec![("Lightning", "Turbo wash")]),
        ] {
            ai_figures::store_figure(
                &conn,
                f.id,
                "en",
                &FigureContent {
                    description: String::new(),
                    labels: vec![],
                    legend: legend
                        .iter()
                        .map(|(symbol, meaning)| LegendEntry {
                            symbol: (*symbol).into(),
                            meaning: (*meaning).into(),
                        })
                        .collect(),
                },
                &Provenance {
                    model: "1/vision-a".into(),
                    prompt_version: 1,
                    generated_at: 1000,
                },
                0,
                Write::Background,
            )
            .unwrap();
        }
        let seen = ai_figures::figure(&conn, figs[0].id).unwrap().generated_at;
        ai_figures::set_figure_status(&conn, figs[0].id, TextStatus::Approved, seen).unwrap();
    }
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(
        labels(&sheet, "functions"),
        ["Flame", "Leaf", "Eco"],
        "{sheet}"
    );
    // Legend lines are keyed by their symbol: an edit stays with it when
    // an entry before it goes.
    let leaf = key_of(&sheet, "functions", "Leaf");
    let fig0 = {
        let conn = a.db.connect().unwrap();
        ai_figures::figures(&conn, doc).unwrap()[0].id
    };
    assert_eq!(leaf, format!("fig:{fig0}:leaf"));
    a.as_user(
        &editor,
        Method::PATCH,
        &lines_path,
        Some(json!({"key": leaf, "text": "Eco: lower temperature"})),
    )
    .await;
    {
        let conn = a.db.connect().unwrap();
        conn.execute(
            "UPDATE ai_figures SET legend = ?1 WHERE id = ?2",
            (
                json!([{"symbol": "Leaf", "meaning": "Eco programme"}]).to_string(),
                fig0,
            ),
        )
        .unwrap();
    }
    let sheet = a.sheet(&reader, device, "").await;
    let f = lines(&sheet, "functions");
    assert_eq!(labels(&sheet, "functions"), ["Leaf", "Eco"], "{sheet}");
    assert_eq!(f[0]["text"], "Eco: lower temperature");
    let g = a
        .raw(
            Method::GET,
            &format!("/api/devices/{device}/cheat-sheet"),
            None,
            None,
            None,
        )
        .await
        .json();
    assert!(labels(&g, "functions").is_empty(), "guests: {g}");

    // The feature off: nothing is queued or sent.
    a.settings(json!({"enabled": true, "features": {"cheat_sheets": false}}))
        .await;
    // Off: the sheet holds confirmed data only, for editors too;
    // the approvals and edits stay for when it is on again.
    for token in [&reader, &editor] {
        let sheet = a.sheet(token, device, "").await;
        assert!(labels(&sheet, "functions").is_empty(), "{sheet}");
        assert_eq!(labels(&sheet, "codes").len(), 5);
    }
    let text = pdf_text(&a.pdf_bytes(Some(&reader), device, "a4").await).join("\n");
    assert!(!text.contains("Washes at 40") && !text.contains("Eco: lower"));
    assert!(
        !pdf_text(&a.binder(true).await)
            .join("\n")
            .contains("Washes at 40")
    );
    {
        let conn = a.db.connect().unwrap();
        conn.execute("DELETE FROM ai_jobs", []).unwrap();
    }
    let (s, v) = a.call(&editor, Method::POST, &path, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    a.run_queue().await;
    assert_eq!(a.fake.calls().len(), 1);

    // On again: the approved lines are back; AI as a whole off: gone.
    a.settings(json!({"enabled": true, "features": {"cheat_sheets": true}}))
        .await;
    let sheet = a.sheet(&reader, device, "").await;
    assert_eq!(labels(&sheet, "functions"), ["Leaf", "Eco"], "{sheet}");
    a.settings(json!({"enabled": false, "features": {"cheat_sheets": true}}))
        .await;
    let sheet = a.sheet(&reader, device, "").await;
    assert!(labels(&sheet, "functions").is_empty(), "{sheet}");
}

/// The AI text an approval or edit of a
/// key function keeps (`base_text`) goes when its document is retyped to
/// a receipt; retyped back, the same pages are read again on request and
/// the function waits for a new approval. Edits stored before migration
/// 0030 get their source document at the next start.
#[tokio::test(flavor = "multi_thread")]
async fn ai_text_of_approvals_goes_when_the_document_is_retyped() {
    if !pdfium_or_skip("ai_text_of_approvals_goes_when_the_document_is_retyped") {
        return;
    }
    let a = app(Some(json!({"cheat_sheets": true}))).await;
    let (device, doc) = fixture_device(&a).await;
    let editor = a.editor.clone();
    let path = format!("/api/devices/{device}/cheat-sheet/ai");
    a.as_user(&editor, Method::POST, &path, None).await;
    a.run_queue().await;
    assert_eq!(a.fake.calls().len(), 1);
    let ai_text = "Saves energy by washing at 40 degrees.";
    let lines_path = format!("/api/devices/{device}/cheat-sheet/lines");
    a.as_user(
        &editor,
        Method::PATCH,
        &lines_path,
        Some(json!({"key": "fn:eco", "approved": true, "seen": ai_text})),
    )
    .await;
    let row = |a: &App| -> Option<(String, bool, Option<i64>)> {
        a.db.connect()
            .unwrap()
            .query_row(
                "SELECT base_text, approved, source_document_id FROM cheat_sheet_edits
                 WHERE device_id = ?1 AND line_key = 'fn:eco'",
                [device],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok()
    };
    assert_eq!(row(&a), Some((ai_text.to_owned(), true, Some(doc))));

    // Before migration 0030 no source was stored: the next start finds it
    // (the function's name folded as on the sheet).
    {
        let conn = a.db.connect().unwrap();
        conn.execute("UPDATE cheat_sheet_edits SET source_document_id = NULL", [])
            .unwrap();
        assert_eq!(
            manualhive_server::cheat::backfill_edit_sources(&conn).unwrap(),
            manualhive_server::cheat::Backfilled {
                sourced: 1,
                cleared: 0
            }
        );
        assert_eq!(
            manualhive_server::cheat::backfill_edit_sources(&conn).unwrap(),
            manualhive_server::cheat::Backfilled::default()
        );
    }
    assert_eq!(row(&a), Some((ai_text.to_owned(), true, Some(doc))));

    // Retyped to a receipt: the approval and its AI text go.
    a.ok(
        Method::PUT,
        &format!("/api/documents/{doc}"),
        Some(json!({"title": "Washer receipt", "doc_type": "receipt"})),
    )
    .await;
    assert_eq!(row(&a), None, "an approval alone leaves nothing");
    // Back to a manual: the same pages are read again on request, and the
    // function waits for a new approval.
    a.ok(
        Method::PUT,
        &format!("/api/documents/{doc}"),
        Some(json!({"title": "Washer manual", "doc_type": "manual"})),
    )
    .await;
    let v = a.as_user(&editor, Method::POST, &path, None).await;
    assert_eq!(v["result"], "queued", "{v}");
    a.run_queue().await;
    assert_eq!(a.fake.calls().len(), 2);
    let ed = a.sheet(&editor, device, "").await;
    let f = lines(&ed, "functions");
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0]["review"]["needs_approval"], true);

    // A stored edit whose function is gone (no source to be found) loses
    // its AI text at the next start; the editor's own words stay.
    {
        let conn = a.db.connect().unwrap();
        conn.execute(
            "INSERT INTO cheat_sheet_edits (device_id, line_key, user_text, approved, base_text,
                 edited_at)
             VALUES (?1, 'fn:gone', 'My words', 1, 'Old AI text', 1)",
            [device],
        )
        .unwrap();
        assert_eq!(
            manualhive_server::cheat::backfill_edit_sources(&conn).unwrap(),
            manualhive_server::cheat::Backfilled {
                sourced: 0,
                cleared: 1
            }
        );
        let (base, approved, words): (String, bool, Option<String>) = conn
            .query_row(
                "SELECT base_text, approved, user_text FROM cheat_sheet_edits
                 WHERE line_key = 'fn:gone'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (base.as_str(), approved, words.as_deref()),
            ("", false, Some("My words"))
        );
    }
}
