//! Paperless-ngx and Homebox against the real router, a real SQLite
//! file, store and Tantivy index, and local fake servers that answer with
//! the JSON shapes of the published APIs (Paperless-ngx REST API with token
//! authentication; Homebox `/api/v1` with sign-in): search, import (one
//! stored copy per hash), link (no stored file, text indexed, the file
//! proxied and cached, sign-in required), link → import, Homebox items →
//! device drafts → devices (locations created, purchase facts, receipts),
//! the write-only secrets, the outbound ledger and the switch, refused
//! redirects.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::pdfwrite;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PAPERLESS_TOKEN: &str = "pl-token-6f2b9d1e";
const HOMEBOX_USER: &str = "admin@example.com";
const HOMEBOX_PASSWORD: &str = "hb-password-93ad";
const HOMEBOX_SESSION: &str = "Bearer hb-session-0c7e";
const ITEM: &str = "7f1c2a9e-1111-4c4c-9e9e-123456789abc";
const ITEM2: &str = "0a0b0c0d-2222-4c4c-9e9e-abcdefabcdef";

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    admin: String,
    editor: String,
    reader: String,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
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

fn token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    App {
        router: router(state.clone()),
        state,
        admin: token(&db, "admin", Role::Admin),
        editor: token(&db, "ed", Role::Editor),
        reader: token(&db, "rd", Role::Reader),
        db,
        dir,
    }
}

impl App {
    async fn raw(&self, req: Request<Body>) -> Reply {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            headers,
            bytes,
        }
    }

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
        self.raw(req.body(body).unwrap()).await
    }

    async fn ok(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
        let r = self.call(method, path, token, body).await;
        assert!(r.status.is_success(), "{path}: {} {}", r.status, r.text());
        r.json()
    }

    async fn switch(&self, on: bool) {
        self.ok(
            Method::PUT,
            "/api/settings/outbound",
            &self.admin,
            Some(json!({"features": {"integrations": on}})),
        )
        .await;
    }

    fn ledger(&self) -> Vec<manualhive_db::outbound::OutboundRequest> {
        manualhive_db::outbound::list(&self.db.connect().unwrap(), 1000, None, None).unwrap()
    }

    fn store_files(&self) -> usize {
        fn walk(p: &std::path::Path) -> usize {
            std::fs::read_dir(p).map_or(0, |rd| {
                rd.flatten()
                    .map(|e| {
                        if e.path().is_dir() {
                            walk(&e.path())
                        } else {
                            1
                        }
                    })
                    .sum()
            })
        }
        walk(&self.dir.path().join("store"))
    }
}

fn pdf(text: &str) -> Vec<u8> {
    pdfwrite::Document {
        pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, text)],
        ..Default::default()
    }
    .to_bytes()
}

// ------------------------------------------------------ fake Paperless --

/// What a fake server saw: (method, path?query, Authorization).
#[derive(Default)]
struct Seen {
    requests: Mutex<Vec<(String, String, String)>>,
}

impl Seen {
    fn log(&self, method: &str, path: &str, query: Option<&str>, h: &HeaderMap) {
        let auth = h
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let full = match query {
            Some(q) if !q.is_empty() => format!("{path}?{q}"),
            _ => path.to_owned(),
        };
        self.requests
            .lock()
            .unwrap()
            .push((method.to_owned(), full, auth));
    }
    fn count(&self, needle: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.1.contains(needle))
            .count()
    }
    fn all(&self) -> Vec<(String, String, String)> {
        self.requests.lock().unwrap().clone()
    }
}

#[derive(Clone)]
struct Fake {
    seen: Arc<Seen>,
    /// Where `?query=redirect` is sent.
    elsewhere: Arc<Mutex<String>>,
}

fn paperless_doc(id: i64) -> Option<Value> {
    // The Paperless-ngx document serializer (API v5+): types, tags and
    // correspondents are ids; dates as ISO strings.
    let (title, ty, tags, content, file) = match id {
        12 => (
            "Bosch dishwasher manual",
            1,
            vec![1],
            "Bosch SMV4HCX48E\nDescale the dishwasher every month.\u{c}Error E24: the drain is blocked.\u{c}",
            "SMV4HCX48E.pdf",
        ),
        13 => (
            "Elektro Markt dishwasher",
            2,
            vec![1],
            "Elektro Markt\nDishwasher SMV4HCX48E\nKaufpreis 4711,99 €",
            "scan_2023-05-02.pdf",
        ),
        15 => (
            "Coffee grinder guide",
            1,
            vec![],
            "Coffee machine\nClean the grinder weekly.\u{c}Error E07: grinder jammed.",
            "grinder.pdf",
        ),
        _ => return None,
    };
    Some(json!({
        "id": id,
        "correspondent": null,
        "document_type": ty,
        "storage_path": null,
        "title": title,
        "content": content,
        "tags": tags,
        "created": "2023-05-02",
        "created_date": "2023-05-02",
        "modified": "2024-01-10T09:12:00.123456+01:00",
        "added": "2023-05-02T12:00:00+02:00",
        "deleted_at": null,
        "archive_serial_number": null,
        "original_file_name": file,
        "archived_file_name": format!("2023-05-02 {title}.pdf"),
        "owner": 1,
        "user_can_change": true,
        "is_shared_by_requester": false,
        "notes": [],
        "custom_fields": [],
        "page_count": 2,
        "mime_type": "application/pdf"
    }))
}

fn page(results: Vec<Value>) -> Value {
    let ids: Vec<Value> = results.iter().map(|r| r["id"].clone()).collect();
    json!({"count": results.len(), "next": null, "previous": null, "all": ids, "results": results})
}

fn authorized(h: &HeaderMap, expected: &str) -> bool {
    h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(expected)
}

fn denied() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"detail": "Invalid token."})),
    )
        .into_response()
}

async fn fake_paperless() -> (SocketAddr, Fake) {
    let fake = Fake {
        seen: Arc::default(),
        elsewhere: Arc::default(),
    };
    let token = format!("Token {PAPERLESS_TOKEN}");
    let t1 = token.clone();
    let t2 = token.clone();
    let t3 = token.clone();
    let t4 = token.clone();
    let app = Router::new()
        .route(
            "/api/documents/",
            get(
                move |State(f): State<Fake>,
                      Query(q): Query<std::collections::HashMap<String, String>>,
                      uri: axum::http::Uri,
                      h: HeaderMap| async move {
                    f.seen.log("GET", "/api/documents/", uri.query(), &h);
                    if !authorized(&h, &t1) {
                        return denied();
                    }
                    let query = q.get("query").cloned().unwrap_or_default().to_lowercase();
                    if query == "redirect" {
                        let to = f.elsewhere.lock().unwrap().clone();
                        return Redirect::temporary(&to).into_response();
                    }
                    let mut hits = Vec::new();
                    for id in [12, 13, 15] {
                        let d = paperless_doc(id).unwrap();
                        let hay = format!("{} {}", d["title"], d["content"]).to_lowercase();
                        if query.is_empty() || hay.contains(&query) {
                            let mut d = d;
                            if !query.is_empty() {
                                d["__search_hit__"] = json!({
                                    "score": 1.0,
                                    "highlights": format!("the <span class=\"match\">{query}</span> …"),
                                    "note_highlights": "",
                                    "rank": 0
                                });
                            }
                            hits.push(d);
                        }
                    }
                    Json(page(hits)).into_response()
                },
            ),
        )
        .route(
            "/api/documents/{id}/",
            get(
                move |State(f): State<Fake>, Path(id): Path<i64>, h: HeaderMap| async move {
                    f.seen.log("GET", &format!("/api/documents/{id}/"), None, &h);
                    if !authorized(&h, &t2) {
                        return denied();
                    }
                    match paperless_doc(id) {
                        Some(d) => Json(d).into_response(),
                        None => (StatusCode::NOT_FOUND, Json(json!({"detail": "No Document matches the given query."}))).into_response(),
                    }
                },
            ),
        )
        .route(
            "/api/document_types/",
            get(move |State(f): State<Fake>, uri: axum::http::Uri, h: HeaderMap| async move {
                f.seen.log("GET", "/api/document_types/", uri.query(), &h);
                if !authorized(&h, &t3) {
                    return denied();
                }
                Json(page(vec![
                    json!({"id": 1, "slug": "manual", "name": "Manual", "match": "", "matching_algorithm": 6, "is_insensitive": true, "document_count": 2, "owner": 1, "user_can_change": true}),
                    json!({"id": 2, "slug": "invoice", "name": "Invoice", "match": "", "matching_algorithm": 6, "is_insensitive": true, "document_count": 1, "owner": 1, "user_can_change": true}),
                ]))
                .into_response()
            }),
        )
        .route(
            "/api/tags/",
            get(move |State(f): State<Fake>, uri: axum::http::Uri, h: HeaderMap| async move {
                f.seen.log("GET", "/api/tags/", uri.query(), &h);
                if !authorized(&h, &t4) {
                    return denied();
                }
                Json(page(vec![json!({"id": 1, "slug": "kitchen", "name": "Kitchen", "color": "#a6cee3", "text_color": "#000000", "match": "", "matching_algorithm": 1, "is_insensitive": true, "is_inbox_tag": false, "document_count": 2, "owner": 1, "user_can_change": true})]))
                .into_response()
            }),
        )
        .route(
            "/api/documents/{id}/download/",
            get(
                move |State(f): State<Fake>,
                      Path(id): Path<i64>,
                      uri: axum::http::Uri,
                      h: HeaderMap| async move {
                    f.seen
                        .log("GET", &format!("/api/documents/{id}/download/"), uri.query(), &h);
                    if !authorized(&h, &token) {
                        return denied();
                    }
                    let Some(d) = paperless_doc(id) else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    let original = uri.query().is_some_and(|q| q.contains("original=true"));
                    let body = pdf(&format!(
                        "{} ({})",
                        d["title"].as_str().unwrap(),
                        if original { "original" } else { "archived" }
                    ));
                    (
                        [
                            (header::CONTENT_TYPE, "application/pdf".to_owned()),
                            (
                                header::CONTENT_DISPOSITION,
                                format!("attachment; filename=\"{}\"", d["original_file_name"].as_str().unwrap()),
                            ),
                        ],
                        body,
                    )
                        .into_response()
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = app.with_state(fake.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, fake)
}

/// A server that only counts hits (the target of a refused redirect).
async fn counting_server() -> (SocketAddr, Arc<Seen>) {
    let seen: Arc<Seen> = Arc::default();
    let s = seen.clone();
    let app = Router::new().fallback(move |uri: axum::http::Uri, h: HeaderMap| {
        let s = s.clone();
        async move {
            s.log("GET", uri.path(), uri.query(), &h);
            Json(page(vec![]))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, seen)
}

async fn paperless_app() -> (App, SocketAddr, Fake) {
    let app = app();
    let (addr, fake) = fake_paperless().await;
    let v = app
        .ok(
            Method::PUT,
            "/api/settings/paperless",
            &app.admin,
            Some(json!({"url": format!("http://{addr}/"), "token": PAPERLESS_TOKEN})),
        )
        .await;
    assert_eq!(v["token_set"], true);
    assert!(!v.to_string().contains(PAPERLESS_TOKEN));
    (app, addr, fake)
}

/// No response, ledger entry or log line carries `secret`.
fn assert_no_secret(app: &App, secret: &str, replies: &[&Reply]) {
    for r in replies {
        assert!(!r.text().contains(secret), "a response carries the secret");
        assert!(
            !format!("{:?}", r.headers).contains(secret),
            "a header carries the secret"
        );
    }
    for e in app.ledger() {
        let line = format!("{e:?}");
        assert!(!line.contains(secret), "ledger: {line}");
    }
}

/// Collects log output of the test's thread.
#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

#[tokio::test]
async fn paperless_search_import_link_view_convert() {
    let logs = LogBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (app, addr, fake) = paperless_app().await;
    let mut replies = Vec::new();

    // The switch is off by default: nothing is asked.
    let r = app
        .call(
            Method::GET,
            "/api/paperless/documents?query=dishwasher",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["error"], "feature_disabled");
    assert!(fake.seen.all().is_empty());
    let status = app
        .ok(Method::GET, "/api/integrations", &app.editor, None)
        .await;
    assert_eq!(
        status,
        json!({"enabled": false, "paperless": true, "homebox": false, "home_assistant": false})
    );
    app.switch(true).await;

    // Readers may not search or import.
    let r = app
        .call(
            Method::GET,
            "/api/paperless/documents?query=x",
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Search: the manual and the invoice, mapped; the token went as
    // "Authorization: Token …".
    let r = app
        .call(
            Method::GET,
            "/api/paperless/documents?query=dishwasher",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let found = r.json();
    let results = found["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{found}");
    assert_eq!(results[0]["id"], 12);
    assert_eq!(results[0]["doc_type"], "manual");
    assert_eq!(results[0]["document_type"], "Manual");
    assert_eq!(results[0]["tags"], json!(["Kitchen"]));
    assert_eq!(results[0]["snippet"], "the dishwasher …");
    assert_eq!(results[1]["doc_type"], "receipt", "an invoice is a receipt");
    assert!(results[0].get("content").is_none());
    assert!(
        fake.seen
            .all()
            .iter()
            .all(|r| r.2 == format!("Token {PAPERLESS_TOKEN}"))
    );
    assert!(fake.seen.count("query=dishwasher") == 1);
    replies.push(r);

    // Import: the original file through the normal pipeline, stored once.
    let before = app.store_files();
    let r = app
        .call(
            Method::POST,
            "/api/paperless/documents/12/import",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let doc = r.json()["document"].clone();
    let imported = doc["id"].as_i64().unwrap();
    assert_eq!(doc["kind"], "file");
    assert_eq!(doc["title"], "Bosch dishwasher manual");
    assert_eq!(doc["doc_type"], "manual");
    assert_eq!(doc["external_ref"], "paperless:12");
    assert_eq!(doc["import"]["source"], "paperless");
    assert_eq!(doc["original_filename"], "SMV4HCX48E.pdf");
    assert_eq!(app.store_files(), before + 1);
    assert_eq!(
        fake.seen.count("/api/documents/12/download/?original=true"),
        1
    );
    replies.push(r);
    let r = app
        .call(
            Method::POST,
            "/api/paperless/documents/12/import",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["document"]["id"], imported);
    assert_eq!(r.json()["created"], false);
    assert_eq!(
        app.store_files(),
        before + 1,
        "the same file is stored once"
    );
    // The search now says it is in the library.
    let found = app
        .ok(
            Method::GET,
            "/api/paperless/documents?query=dishwasher",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(found["results"][0]["in_library"], imported);
    assert_eq!(found["results"][0]["linked"], false);

    // Link: no stored file; Paperless's text is the pages.
    let files = app.store_files();
    let downloads = fake.seen.count("/download/");
    let r = app
        .call(
            Method::POST,
            "/api/paperless/documents/15/link",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let linked = r.json()["document"].clone();
    let id = linked["id"].as_i64().unwrap();
    assert_eq!(linked["kind"], "paperless");
    assert_eq!(linked["paperless"]["paperless_id"], 15);
    assert_eq!(linked["paperless"]["origin"], format!("http://{addr}"));
    assert_eq!(linked["page_count"], 2);
    assert_eq!(linked["status"], "ready");
    assert_eq!(app.store_files(), files, "a link stores no file");
    assert_eq!(
        fake.seen.count("/download/"),
        downloads,
        "linking downloads nothing"
    );
    let r = app
        .call(
            Method::POST,
            "/api/paperless/documents/15/link",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["document"]["id"], id);
    let page2 = app
        .ok(
            Method::GET,
            &format!("/api/documents/{id}/pages/2"),
            &app.reader,
            None,
        )
        .await;
    assert!(page2["text"].as_str().unwrap().contains("E07"), "{page2}");
    app.state.search.sync().unwrap();
    let hits = app
        .ok(Method::GET, "/api/search?q=grinder", &app.reader, None)
        .await;
    assert!(
        hits["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["document"]["id"] == id),
        "{hits}"
    );

    // The viewer: the file is streamed from Paperless (archived version),
    // then served from the cache, with byte ranges; only when signed in.
    let file = format!("/api/documents/{id}/paperless/file");
    let r = app.call(Method::GET, &file, "", None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = app.call(Method::GET, &file, &app.reader, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/pdf");
    assert!(r.bytes.starts_with(b"%PDF"));
    assert_eq!(r.bytes, pdf("Coffee grinder guide (archived)"));
    assert_eq!(fake.seen.count("/api/documents/15/download/"), 1);
    assert!(
        app.dir
            .path()
            .join("cache/paperless")
            .read_dir()
            .unwrap()
            .count()
            == 1
    );
    let ranged = app
        .raw(
            Request::builder()
                .uri(&file)
                .header(header::AUTHORIZATION, format!("Bearer {}", app.reader))
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.bytes, b"%PDF");
    assert_eq!(fake.seen.count("/api/documents/15/download/"), 1, "cached");
    // A Paperless document has no stored file.
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}/file"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["error"], "no_file");
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{imported}/paperless/file"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // The cached copy is served even with the switch off; a fresh fetch is not.
    app.switch(false).await;
    let r = app.call(Method::GET, &file, &app.reader, None).await;
    assert_eq!(r.status, StatusCode::OK);
    app.switch(true).await;

    // Linking the invoice makes a receipt (hidden from guests).
    let r = app
        .call(
            Method::POST,
            "/api/paperless/documents/13/link",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.json()["document"]["doc_type"], "receipt");

    // Link → import: the same document becomes a stored file.
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/paperless/import"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let converted = r.json();
    assert_eq!(converted["id"], id);
    assert_eq!(converted["kind"], "file");
    assert_eq!(converted["status"], "pending");
    assert_eq!(converted["external_ref"], "paperless:15");
    assert!(converted.get("paperless").is_none());
    assert_eq!(app.store_files(), files + 1);
    assert_eq!(
        fake.seen.count("/api/documents/15/download/?original=true"),
        1
    );
    assert!(
        app.dir
            .path()
            .join("cache/paperless")
            .read_dir()
            .unwrap()
            .count()
            == 0
    );
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}/file"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, pdf("Coffee grinder guide (original)"));
    replies.push(r);

    // Every request is in the ledger under the integrations feature,
    // without the token.
    let ledger = app.ledger();
    assert!(ledger.iter().all(|e| e.feature == "integrations"));
    assert!(
        ledger.len() >= fake.seen.all().len(),
        "{} vs {}",
        ledger.len(),
        fake.seen.all().len()
    );
    let view = app
        .call(Method::GET, "/api/settings/paperless", &app.admin, None)
        .await;
    replies.push(view);
    assert_no_secret(&app, PAPERLESS_TOKEN, &replies.iter().collect::<Vec<_>>());
    let log = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(
        log.contains("Paperless-ngx document imported"),
        "logging works"
    );
    assert!(!log.contains(PAPERLESS_TOKEN), "the token is never logged");
}

#[tokio::test]
async fn paperless_settings_secrets_and_roles() {
    let (app, addr, _fake) = paperless_app().await;
    for t in [&app.editor, &app.reader] {
        let r = app
            .call(Method::GET, "/api/settings/paperless", t, None)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = app
            .call(
                Method::PUT,
                "/api/settings/paperless",
                t,
                Some(json!({"url": ""})),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    // A new address needs the token again.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/paperless",
            &app.admin,
            Some(json!({"url": "http://other.lan:8000"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // The same origin with a path change keeps it.
    let v = app
        .ok(
            Method::PUT,
            "/api/settings/paperless",
            &app.admin,
            Some(json!({"url": format!("http://{addr}")})),
        )
        .await;
    assert_eq!(v["token_set"], true);
    let v = app
        .ok(
            Method::PUT,
            "/api/settings/paperless",
            &app.admin,
            Some(json!({"url": "http://other.lan:8000", "token": ""})),
        )
        .await;
    assert_eq!(
        v,
        json!({"url": "http://other.lan:8000", "token_set": false})
    );
    let r = app
        .call(
            Method::PUT,
            "/api/settings/paperless",
            &app.admin,
            Some(json!({"url": "ftp://x"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Without a token the integration is not set up.
    app.switch(true).await;
    let r = app
        .call(Method::GET, "/api/paperless/documents", &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["error"], "not_configured");
}

#[tokio::test]
async fn a_redirect_from_the_admin_host_is_refused() {
    let (app, _addr, fake) = paperless_app().await;
    let (other, other_seen) = counting_server().await;
    // Another host (a loopback name the URL import rules refuse too).
    *fake.elsewhere.lock().unwrap() = format!("http://localhost:{}/api/documents/", other.port());
    app.switch(true).await;
    let r = app
        .call(
            Method::GET,
            "/api/paperless/documents?query=redirect",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text());
    assert!(r.text().contains("redirect"), "{}", r.text());
    assert!(other_seen.all().is_empty(), "the token never travelled");
    let ledger = app.ledger();
    let hop = ledger
        .iter()
        .find(|e| e.status == Some(307))
        .expect("the redirect answer is in the ledger");
    assert!(
        hop.error.as_deref().unwrap_or("").contains("not followed"),
        "{hop:?}"
    );
    assert!(
        !hop.url.as_deref().unwrap_or("").contains("redirect"),
        "no query in the ledger"
    );
    assert_no_secret(&app, PAPERLESS_TOKEN, &[&r]);
}

// --------------------------------------------------------- fake Homebox --

fn homebox_item(id: &str) -> Option<Value> {
    // Homebox `repo.ItemOut`.
    match id {
        ITEM => Some(json!({
            "id": ITEM,
            "assetId": "000-001",
            "name": "Dishwasher",
            "description": "Kitchen dishwasher",
            "quantity": 1,
            "insured": false,
            "archived": false,
            "createdAt": "2023-05-02T12:00:00Z",
            "updatedAt": "2024-01-10T09:12:00Z",
            "purchasePrice": 4711.99,
            "location": {"id": "loc-garage", "name": "Garage", "description": "", "createdAt": "2023-01-01T00:00:00Z", "updatedAt": "2023-01-01T00:00:00Z"},
            "labels": [],
            "imageId": null,
            "serialNumber": "FD 1234 567",
            "modelNumber": "SMV4HCX48E",
            "manufacturer": "Bosch",
            "lifetimeWarranty": false,
            "warrantyExpires": "2026-05-02T00:00:00Z",
            "warrantyDetails": "Kaufpreis 4711,99 € – extended warranty",
            "purchaseTime": "2023-05-02T00:00:00Z",
            "purchaseFrom": "Elektro Markt",
            "soldTime": "0001-01-01T00:00:00Z",
            "soldTo": "",
            "soldPrice": 0,
            "soldNotes": "",
            "notes": "Kaufpreis 4711,99 €",
            "attachments": [
                {"id": "att-receipt", "type": "receipt", "primary": false, "title": "Receipt.pdf", "mimeType": "application/pdf", "createdAt": "2023-05-02T12:00:00Z", "updatedAt": "2023-05-02T12:00:00Z"},
                {"id": "att-photo", "type": "photo", "primary": true, "title": "front.jpg", "mimeType": "image/jpeg"},
                {"id": "att-manual", "type": "manual", "primary": false, "document": {"id": "doc-1", "title": "Manual.pdf"}}
            ],
            "fields": [],
            "parent": null,
            "children": []
        })),
        ITEM2 => Some(json!({
            "id": ITEM2,
            "name": "Fridge",
            "purchasePrice": 0,
            "location": {"id": "loc-kitchen", "name": "kitchen"},
            "manufacturer": "",
            "modelNumber": "",
            "serialNumber": "",
            "purchaseTime": "0001-01-01T00:00:00Z",
            "warrantyExpires": "0001-01-01T00:00:00Z",
            "attachments": []
        })),
        _ => None,
    }
}

async fn fake_homebox() -> (SocketAddr, Arc<Seen>) {
    let seen: Arc<Seen> = Arc::default();
    let app = Router::new()
        .route(
            "/api/v1/users/login",
            post(|State(s): State<Arc<Seen>>, h: HeaderMap, Json(body): Json<Value>| async move {
                s.log("POST", "/api/v1/users/login", None, &h);
                if body["username"] == HOMEBOX_USER && body["password"] == HOMEBOX_PASSWORD {
                    Json(json!({
                        "token": HOMEBOX_SESSION,
                        "expiresAt": "2030-01-01T00:00:00Z",
                        "attachmentToken": "att-token"
                    }))
                    .into_response()
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({"error": "authentication failed"}))).into_response()
                }
            }),
        )
        .route(
            "/api/v1/items",
            get(|State(s): State<Arc<Seen>>, uri: axum::http::Uri, h: HeaderMap| async move {
                s.log("GET", "/api/v1/items", uri.query(), &h);
                if !authorized(&h, HOMEBOX_SESSION) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                let summary = |v: Value| {
                    json!({
                        "id": v["id"], "name": v["name"], "description": v.get("description").cloned().unwrap_or(json!("")),
                        "quantity": 1, "insured": false, "archived": false,
                        "createdAt": "2023-05-02T12:00:00Z", "updatedAt": "2024-01-10T09:12:00Z",
                        "purchasePrice": v["purchasePrice"], "location": v["location"], "labels": [], "imageId": null
                    })
                };
                Json(json!({
                    "page": 1, "pageSize": 50, "total": 2,
                    "items": [summary(homebox_item(ITEM).unwrap()), summary(homebox_item(ITEM2).unwrap())]
                }))
                .into_response()
            }),
        )
        .route(
            "/api/v1/items/{id}",
            get(|State(s): State<Arc<Seen>>, Path(id): Path<String>, h: HeaderMap| async move {
                s.log("GET", &format!("/api/v1/items/{id}"), None, &h);
                if !authorized(&h, HOMEBOX_SESSION) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                match homebox_item(&id) {
                    Some(v) => Json(v).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        )
        .route(
            "/api/v1/groups",
            get(|State(s): State<Arc<Seen>>, h: HeaderMap| async move {
                s.log("GET", "/api/v1/groups", None, &h);
                if !authorized(&h, HOMEBOX_SESSION) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({"id": "g1", "name": "Home", "currency": "eur", "createdAt": "2023-01-01T00:00:00Z", "updatedAt": "2023-01-01T00:00:00Z"})).into_response()
            }),
        )
        .route(
            "/api/v1/items/{id}/attachments/{att}",
            get(|State(s): State<Arc<Seen>>, Path((id, att)): Path<(String, String)>, h: HeaderMap| async move {
                s.log("GET", &format!("/api/v1/items/{id}/attachments/{att}"), None, &h);
                if !authorized(&h, HOMEBOX_SESSION) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                (
                    [(header::CONTENT_TYPE, "application/pdf")],
                    pdf(&format!("Homebox {att}")),
                )
                    .into_response()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = app.with_state(seen.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, seen)
}

#[tokio::test]
async fn homebox_items_become_devices() {
    let app = app();
    let (addr, seen) = fake_homebox().await;
    let v = app
        .ok(
            Method::PUT,
            "/api/settings/homebox",
            &app.admin,
            Some(json!({"url": format!("http://{addr}"), "username": HOMEBOX_USER, "password": HOMEBOX_PASSWORD})),
        )
        .await;
    assert_eq!(v["password_set"], true);
    assert_eq!(v["token_set"], false);
    assert!(!v.to_string().contains(HOMEBOX_PASSWORD));
    let mut replies = Vec::new();

    let r = app
        .call(Method::GET, "/api/homebox/items", &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(seen.all().is_empty());
    app.switch(true).await;

    // An existing location matches without case ("Kitchen" ~ "kitchen").
    let kitchen = app
        .ok(
            Method::POST,
            "/api/locations",
            &app.editor,
            Some(json!({"name": "Kitchen"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();

    let r = app
        .call(Method::GET, "/api/homebox/items?q=dish", &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let items = r.json();
    assert_eq!(items["total"], 2);
    assert_eq!(items["items"][0]["id"], ITEM);
    assert_eq!(items["items"][0]["location"], "Garage");
    assert_eq!(items["items"][0]["device_id"], Value::Null);
    assert!(seen.count("q=dish") == 1);
    assert!(
        seen.all()
            .iter()
            .filter(|r| r.1 != "/api/v1/users/login")
            .all(|r| r.2 == HOMEBOX_SESSION)
    );
    replies.push(r);

    // The preview: drafts, nothing created.
    let r = app
        .call(
            Method::POST,
            "/api/homebox/preview",
            &app.editor,
            Some(json!({"item_ids": [ITEM, ITEM2]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let preview = r.json();
    let d = &preview["drafts"][0];
    assert_eq!(d["homebox_id"], ITEM);
    assert_eq!(d["name"], "Dishwasher");
    assert_eq!(d["brand"], "Bosch");
    assert_eq!(d["model"], "SMV4HCX48E");
    assert_eq!(d["serial"], "FD 1234 567");
    assert_eq!(d["purchase_date"], "2023-05-02");
    assert_eq!(d["price_cents"], 471_199);
    assert_eq!(d["currency"], "EUR");
    assert_eq!(d["seller"], "Elektro Markt");
    assert_eq!(d["warranty_end"], "2026-05-02");
    assert_eq!(d["location"], "Garage");
    assert_eq!(d["new_location"], true);
    assert_eq!(d["homebox_url"], format!("http://{addr}/item/{ITEM}"));
    let atts: Vec<_> = d["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["id"].as_str().unwrap(), a["doc_type"].as_str().unwrap()))
        .collect();
    assert_eq!(
        atts,
        vec![("att-receipt", "receipt"), ("att-manual", "manual")]
    );
    let d2 = &preview["drafts"][1];
    assert_eq!(d2["location_id"], kitchen);
    assert_eq!(d2["new_location"], false);
    assert_eq!(d2["price_cents"], Value::Null);
    assert_eq!(d2["currency"], Value::Null);
    assert_eq!(d2["purchase_date"], Value::Null);
    let devices = app.ok(Method::GET, "/api/devices", &app.reader, None).await;
    assert_eq!(
        devices.as_array().unwrap().len(),
        0,
        "a preview creates nothing"
    );
    replies.push(r);

    // Readers may not create.
    let r = app
        .call(
            Method::POST,
            "/api/homebox/import",
            &app.reader,
            Some(json!({"items": []})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // An item id Homebox does not know is refused before anything is
    // stored: it would block the real item's import later.
    let ghost = "99999999-9999-4999-9999-999999999999";
    let r = app
        .call(
            Method::POST,
            "/api/homebox/import",
            &app.editor,
            Some(json!({"items": [{"homebox_id": ghost, "name": "Ghost"}]})),
        )
        .await;
    assert!(
        r.status.is_client_error() || r.status.is_server_error(),
        "{} {}",
        r.status,
        r.text()
    );
    let devices = app.ok(Method::GET, "/api/devices", &app.reader, None).await;
    assert_eq!(devices.as_array().unwrap().len(), 0, "nothing stored");

    // Confirm (the user renamed the fridge).
    let mut first = d.clone();
    let obj = first.as_object_mut().unwrap();
    for k in ["homebox_url", "location_id", "new_location", "device_id"] {
        obj.remove(k);
    }
    obj.insert("attachments".into(), json!(["att-receipt", "att-manual"]));
    let second = json!({"homebox_id": ITEM2, "name": "Kitchen fridge", "location": "kitchen"});
    let r = app
        .call(
            Method::POST,
            "/api/homebox/import",
            &app.editor,
            Some(json!({"items": [first, second]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let out = r.json();
    assert_eq!(out["locations_created"], json!(["Garage"]));
    let created = out["created"].as_array().unwrap();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0]["errors"], json!([]), "{out}");
    assert_eq!(created[0]["documents"].as_array().unwrap().len(), 2);
    let dev = created[0]["device_id"].as_i64().unwrap();
    let device = app
        .ok(
            Method::GET,
            &format!("/api/devices/{dev}"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(device["name"], "Dishwasher");
    assert_eq!(device["brand"], "Bosch");
    assert_eq!(device["model"], "SMV4HCX48E");
    assert_eq!(device["price_cents"], 471_199);
    assert_eq!(device["currency"], "EUR");
    assert_eq!(device["seller"], "Elektro Markt");
    assert_eq!(device["homebox"]["item_id"], ITEM);
    assert_eq!(
        device["homebox"]["url"],
        format!("http://{addr}/item/{ITEM}")
    );
    let garage = device["location_id"].as_i64().unwrap();
    let loc = app
        .ok(
            Method::GET,
            &format!("/api/locations/{garage}"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(loc["name"], "Garage");
    let types: Vec<_> = device["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["doc_type"].as_str().unwrap().to_owned(),
                d["import"]["source"].clone(),
            )
        })
        .collect();
    assert!(
        types.contains(&("receipt".into(), json!("homebox"))),
        "{types:?}"
    );
    assert!(
        types.contains(&("manual".into(), json!("homebox"))),
        "{types:?}"
    );
    let fridge = app
        .ok(
            Method::GET,
            &format!("/api/devices/{}", created[1]["device_id"]),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(fridge["name"], "Kitchen fridge");
    assert_eq!(fridge["location_id"], kitchen);
    replies.push(r);

    // Again: skipped, nothing duplicated; the items list knows the devices.
    let r = app
        .call(
            Method::POST,
            "/api/homebox/import",
            &app.editor,
            Some(json!({"items": [{"homebox_id": ITEM, "name": "Dishwasher"}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(r.json()["skipped"][0]["device_id"], dev);
    let items = app
        .ok(Method::GET, "/api/homebox/items", &app.editor, None)
        .await;
    assert_eq!(items["items"][0]["device_id"], dev);

    // One attachment later (already stored: same document).
    let r = app
        .call(
            Method::POST,
            &format!("/api/homebox/items/{ITEM}/attachments/att-manual/import"),
            &app.editor,
            Some(json!({"device_id": dev})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["created"], false);
    let r = app
        .call(
            Method::POST,
            &format!("/api/homebox/items/{ITEM}/attachments/att-photo/import"),
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "photos are not documents");

    // The password went only into the sign-in body; never back out.
    let v = app
        .call(Method::GET, "/api/settings/homebox", &app.admin, None)
        .await;
    replies.push(v);
    assert_no_secret(&app, HOMEBOX_PASSWORD, &replies.iter().collect::<Vec<_>>());
    assert!(app.ledger().iter().all(|e| e.feature == "integrations"));

    // A new address needs the password again.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/homebox",
            &app.admin,
            Some(json!({"url": "http://hb.lan"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A wrong password: Homebox's refusal, no secret in it.
    app.ok(
        Method::PUT,
        "/api/settings/homebox",
        &app.admin,
        Some(json!({"password": "wrong-pass-123"})),
    )
    .await;
    let r = app
        .call(Method::GET, "/api/homebox/items", &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert!(!r.text().contains("wrong-pass-123"));
}

#[tokio::test]
async fn homebox_token_is_used_without_signing_in() {
    let app = app();
    let (addr, seen) = fake_homebox().await;
    app.ok(
        Method::PUT,
        "/api/settings/homebox",
        &app.admin,
        Some(json!({"url": format!("http://{addr}"), "token": "hb-session-0c7e"})),
    )
    .await;
    app.switch(true).await;
    let items = app
        .ok(Method::GET, "/api/homebox/items", &app.editor, None)
        .await;
    assert_eq!(items["total"], 2);
    assert_eq!(seen.count("/login"), 0);
    let status = app
        .ok(Method::GET, "/api/integrations", &app.editor, None)
        .await;
    assert_eq!(status["homebox"], true);

    // Moving to another server with only a new password drops the token
    // saved for the old one (it would otherwise be sent to the new host).
    let r = app
        .call(
            Method::PUT,
            "/api/settings/homebox",
            &app.admin,
            Some(json!({"url": "http://other.lan:7745"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let v = app
        .ok(
            Method::PUT,
            "/api/settings/homebox",
            &app.admin,
            Some(json!({"url": "http://other.lan:7745", "username": "u@example.org", "password": "pw-new-1"})),
        )
        .await;
    assert_eq!(v["password_set"], true);
    assert_eq!(v["token_set"], false);
}

/// "Keep a copy" of a linked document whose file is
/// already another document answers 409 with that document; the cache is
/// keyed by Paperless id and server, its ETag follows the content, and a
/// deleted link takes its cached file along.
#[tokio::test]
async fn paperless_convert_conflict_and_cache_keys() {
    use sha2::Digest;
    let (app, addr, fake) = paperless_app().await;
    app.switch(true).await;
    let r = app
        .call(
            Method::POST,
            "/api/paperless/documents/15/link",
            &app.editor,
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let id = r.json()["document"]["id"].as_i64().unwrap();

    // The view: cached under "<paperless id>-<server hash>.<sha start>.pdf".
    let file = format!("/api/documents/{id}/paperless/file");
    let r = app.call(Method::GET, &file, &app.reader, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let archived = pdf("Coffee grinder guide (archived)");
    let sha = hex(&sha2::Sha256::digest(&archived));
    let key = manualhive_server::integrations::cache::key(15, &format!("http://{addr}"));
    let names: Vec<String> = app
        .dir
        .path()
        .join("cache/paperless")
        .read_dir()
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![format!("{key}.{}.pdf", &sha[..16])]);
    let etag = r.headers[header::ETAG].to_str().unwrap().to_owned();
    assert!(etag.contains(&sha[..16]), "{etag}");
    assert!(
        app.state.paperless_fill.is_empty(),
        "fill locks are dropped"
    );
    let again = app
        .raw(
            Request::builder()
                .uri(&file)
                .header(header::AUTHORIZATION, format!("Bearer {}", app.reader))
                .header(header::IF_NONE_MATCH, &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);

    // The original is already in the library as another document.
    let original = pdf("Coffee grinder guide (original)");
    let conn = app.db.connect().unwrap();
    let (other, _) = manualhive_db::documents::insert_or_get(
        &conn,
        &manualhive_db::documents::NewDocument {
            space_id: 1,
            sha256: hex(&sha2::Sha256::digest(&original)),
            size: original.len() as i64,
            mime: "application/pdf".into(),
            original_filename: "grinder.pdf".into(),
            title: None,
            doc_type: manualhive_core::DocType::Manual,
            provenance: Default::default(),
        },
    )
    .unwrap();
    let files = app.store_files();
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/paperless/import"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["document_id"], other.id);
    assert_eq!(app.store_files(), files, "no orphaned file");
    let still = app
        .ok(
            Method::GET,
            &format!("/api/documents/{id}"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(still["kind"], "paperless");

    // Deleting the link removes its cached file.
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/documents/{id}"),
            &app.editor,
            None,
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text());
    assert_eq!(
        app.dir
            .path()
            .join("cache/paperless")
            .read_dir()
            .unwrap()
            .count(),
        0
    );
    assert!(fake.seen.count("/api/documents/15/download/") >= 2);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A user with memberships and an API token.
fn member(db: &Database, name: &str, role: Role, spaces: &[(i64, Role)]) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let m: Vec<manualhive_db::spaces::Membership> = spaces
        .iter()
        .map(|(space_id, role)| manualhive_db::spaces::Membership {
            space_id: *space_id,
            role: *role,
        })
        .collect();
    manualhive_db::spaces::set_memberships(&conn, user.id, &m).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

/// A Paperless document already in the library in a
/// space the caller cannot see is neither returned, linked, converted nor
/// named (409 `stored_elsewhere`, and not `in_library` in the search); a
/// reader of its space cannot move or convert it; the convert conflict
/// does not name a document of another space. An editor of both spaces
/// files it under a device of the other space.
#[tokio::test]
async fn paperless_documents_stay_in_their_space() {
    use sha2::Digest;
    let (app, _addr, _fake) = paperless_app().await;
    app.switch(true).await;
    let home = manualhive_db::spaces::DEFAULT_SPACE_ID;
    let (flat, home_dev) = {
        let conn = app.db.connect().unwrap();
        let flat = manualhive_db::spaces::create(&conn, "Holiday flat")
            .unwrap()
            .id;
        let dev = manualhive_db::devices::create(
            &conn,
            home,
            &manualhive_db::devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        (flat, dev)
    };
    let hanna = member(&app.db, "hanna", Role::Editor, &[(home, Role::Editor)]);
    let flo = member(&app.db, "flo", Role::Editor, &[(flat, Role::Editor)]);
    let rita = member(
        &app.db,
        "rita",
        Role::Editor,
        &[(home, Role::Editor), (flat, Role::Reader)],
    );
    let mo = member(
        &app.db,
        "mo",
        Role::Editor,
        &[(home, Role::Editor), (flat, Role::Editor)],
    );
    let post = |path: String, token: String, body: Value| {
        let app = &app;
        async move { app.call(Method::POST, &path, &token, Some(body)).await }
    };
    // The flat links the dishwasher manual (its Inbox).
    let r = post(
        "/api/paperless/documents/12/link".into(),
        flo.clone(),
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let doc = r.json()["document"]["id"].as_i64().unwrap();
    let space_of = |id: i64| manualhive_db::documents::get(&app.db.connect().unwrap(), id).unwrap();
    assert_eq!(space_of(doc).space_id, flat);
    let essential = {
        let conn = app.db.connect().unwrap();
        manualhive_db::essentials::create(
            &conn,
            flat,
            &manualhive_db::essentials::EssentialInput {
                title: "Dishwasher".into(),
                document_id: Some(doc),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };

    // A member of Home only: not in the library as far as they can tell.
    let found = app
        .ok(
            Method::GET,
            "/api/paperless/documents?query=dishwasher",
            &hanna,
            None,
        )
        .await;
    assert_eq!(found["results"][0]["id"], 12);
    assert_eq!(found["results"][0]["in_library"], Value::Null, "{found}");
    assert_eq!(found["results"][0]["linked"], false);
    for (path, body) in [
        ("/api/paperless/documents/12/link", json!({})),
        (
            "/api/paperless/documents/12/link",
            json!({"device_id": home_dev}),
        ),
        ("/api/paperless/documents/12/import", json!({})),
        (
            "/api/paperless/documents/12/import",
            json!({"device_id": home_dev}),
        ),
    ] {
        let r = post(path.into(), hanna.clone(), body.clone()).await;
        assert_eq!(
            r.status,
            StatusCode::CONFLICT,
            "{path} {body}: {}",
            r.text()
        );
        assert_eq!(r.json()["error"], "stored_elsewhere");
        assert!(r.json().get("document").is_none(), "{}", r.text());
        assert!(r.json().get("document_id").is_none(), "{}", r.text());
    }
    let d = space_of(doc);
    assert_eq!((d.space_id, d.kind.as_str()), (flat, "paperless"));

    // A reader of the flat sees it but neither moves nor converts it.
    let found = app
        .ok(
            Method::GET,
            "/api/paperless/documents?query=dishwasher",
            &rita,
            None,
        )
        .await;
    assert_eq!(found["results"][0]["in_library"], doc);
    assert_eq!(found["results"][0]["linked"], true);
    for (path, body) in [
        (
            "/api/paperless/documents/12/link",
            json!({"device_id": home_dev}),
        ),
        ("/api/paperless/documents/12/import", json!({})),
        (
            "/api/paperless/documents/12/import",
            json!({"device_id": home_dev}),
        ),
    ] {
        let r = post(path.into(), rita.clone(), body.clone()).await;
        assert_eq!(
            r.status,
            StatusCode::FORBIDDEN,
            "{path} {body}: {}",
            r.text()
        );
        assert_eq!(r.json()["error"], "space_read_only");
    }
    let r = post(
        format!("/api/documents/{doc}/paperless/import"),
        rita.clone(),
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let d = space_of(doc);
    assert_eq!((d.space_id, d.kind.as_str()), (flat, "paperless"));
    assert!(
        manualhive_db::documents::devices_of(&app.db.connect().unwrap(), doc)
            .unwrap()
            .is_empty()
    );

    // Converting the flat's link whose file Home already has: the conflict
    // does not name Home's document.
    let r = post(
        "/api/paperless/documents/15/link".into(),
        flo.clone(),
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let grinder = r.json()["document"]["id"].as_i64().unwrap();
    let original = pdf("Coffee grinder guide (original)");
    let home_copy = manualhive_db::documents::insert_or_get(
        &app.db.connect().unwrap(),
        &manualhive_db::documents::NewDocument {
            space_id: home,
            sha256: hex(&sha2::Sha256::digest(&original)),
            size: original.len() as i64,
            mime: "application/pdf".into(),
            original_filename: "grinder.pdf".into(),
            title: None,
            doc_type: manualhive_core::DocType::Manual,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id;
    let r = post(
        format!("/api/documents/{grinder}/paperless/import"),
        flo.clone(),
        json!({}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["error"], "stored_elsewhere");
    assert!(r.json().get("document_id").is_none(), "{}", r.text());
    assert!(!r.text().contains(&home_copy.to_string()), "{}", r.text());

    // An editor of both spaces files the flat's Inbox document under the
    // Home device: it moves, and the flat's house essential lets go of it.
    let r = post(
        "/api/paperless/documents/12/link".into(),
        mo.clone(),
        json!({"device_id": home_dev}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["document"]["id"], doc);
    assert_eq!(space_of(doc).space_id, home);
    let e = manualhive_db::essentials::get(&app.db.connect().unwrap(), essential).unwrap();
    assert_eq!(e.document_id, None);
}

/// A Homebox item already imported as
/// a device of another space is not named to a member of Home only (list,
/// preview, import), only to members of that space.
#[tokio::test]
async fn homebox_items_of_another_space_are_not_named() {
    let app = app();
    let (addr, _seen) = fake_homebox().await;
    app.ok(
        Method::PUT,
        "/api/settings/homebox",
        &app.admin,
        Some(json!({"url": format!("http://{addr}"), "username": HOMEBOX_USER, "password": HOMEBOX_PASSWORD})),
    )
    .await;
    app.switch(true).await;
    let (flat, dev) = {
        let conn = app.db.connect().unwrap();
        let flat = manualhive_db::spaces::create(&conn, "Holiday flat")
            .unwrap()
            .id;
        let dev = manualhive_db::devices::create(
            &conn,
            flat,
            &manualhive_db::devices::DeviceInput {
                name: "Flat dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        manualhive_db::integrations::set_device_homebox(&conn, dev, ITEM, "http://hb/item")
            .unwrap();
        (flat, dev)
    };
    let home = manualhive_db::spaces::DEFAULT_SPACE_ID;
    let hanna = member(&app.db, "hanna", Role::Editor, &[(home, Role::Editor)]);
    let flo = member(&app.db, "flo", Role::Editor, &[(flat, Role::Editor)]);
    let item_device = |v: &Value| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == ITEM)
            .unwrap()["device_id"]
            .clone()
    };
    let mine = app
        .ok(Method::GET, "/api/homebox/items?q=dish", &flo, None)
        .await;
    assert_eq!(item_device(&mine), dev);
    let theirs = app
        .ok(Method::GET, "/api/homebox/items?q=dish", &hanna, None)
        .await;
    assert_eq!(item_device(&theirs), Value::Null, "{theirs}");
    let preview = app
        .ok(
            Method::POST,
            "/api/homebox/preview",
            &hanna,
            Some(json!({"item_ids": [ITEM]})),
        )
        .await;
    assert_eq!(preview["drafts"][0]["device_id"], Value::Null, "{preview}");
    let r = app
        .call(
            Method::POST,
            "/api/homebox/import",
            &hanna,
            Some(json!({"items": [{"homebox_id": ITEM, "name": "Dishwasher"}]})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text());
    assert_eq!(
        r.json()["skipped"][0]["device_id"],
        Value::Null,
        "{}",
        r.text()
    );
    assert!(!r.text().contains(&format!(":{dev}")), "{}", r.text());
}
