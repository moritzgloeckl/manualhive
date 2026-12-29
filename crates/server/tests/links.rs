//! Link documents, snapshots and the share target against the real
//! router, a real SQLite file, store and Tantivy index, and a real local
//! web server for snapshots.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::pdfwrite;
use manualhive_search::SearchRequest;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    admin: String,
    editor: String,
    editor2: String,
    reader: String,
}

struct Reply {
    status: StatusCode,
    headers: header::HeaderMap,
    body: Value,
    raw: Vec<u8>,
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
    app_with(manualhive_server::snapshot::isolate::Sanitizer::new(env!(
        "CARGO_BIN_EXE_manualhive"
    )))
}

fn app_with(sanitizer: manualhive_server::snapshot::isolate::Sanitizer) -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let mut state = AppState::new(config, db.clone()).unwrap();
    // The sanitiser child is the built `manualhive` binary (this test
    // binary cannot act as one) unless a test fakes it.
    state.sanitizer = sanitizer;
    App {
        router: router(state.clone()),
        admin: token(&db, "admin", Role::Admin),
        editor: token(&db, "ed", Role::Editor),
        editor2: token(&db, "ed2", Role::Editor),
        reader: token(&db, "rd", Role::Reader),
        state,
        db,
        dir,
    }
}

impl App {
    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let raw = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            body,
            raw,
        }
    }

    async fn call(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        self.send(req.body(body).unwrap()).await
    }

    async fn allow_private(&self) {
        let r = self
            .call(
                Method::PUT,
                "/api/settings/outbound",
                &self.admin,
                Some(json!({"allow_private_network_imports": true})),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    }

    fn search(&self, q: &str) -> Vec<i64> {
        self.state.search.sync().unwrap();
        self.state
            .search
            .search(&SearchRequest {
                q: q.into(),
                device: None,
                devices: None,
                document: None,
                spaces: None,
                limit: 10,
                offset: 0,
                snippet_chars: 100,
                lang_only: None,
                exclude_documents: Vec::new(),
                only_pages: None,
                exclude_pages: Vec::new(),
                ai_text: true,
                ai_review: false,
            })
            .unwrap()
            .hits
            .iter()
            .map(|h| h.document_id)
            .collect()
    }

    fn store_has(&self, sha: &str) -> bool {
        manualhive_core::store::path_for(&self.dir.path().join("store"), sha)
            .is_some_and(|p| p.is_file())
    }
}

fn device(db: &Database, name: &str) -> i64 {
    let conn = db.connect().unwrap();
    manualhive_db::devices::create(
        &conn,
        1,
        &manualhive_db::devices::DeviceInput {
            name: name.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

#[tokio::test]
async fn link_documents_crud_roles_devices_pins_and_search() {
    let app = app();
    let dev = device(&app.db, "Coffee machine");
    let body = json!({
        "url": "https://www.youtube.com/watch?v=abc123",
        "notes": "Use the blue descaler",
        "timestamps": [
            {"label": "Descaling", "time": "03:12"},
            {"label": "Milk frother", "time": "1:02:03"},
            {"label": "Start", "seconds": 5}
        ],
        "device_id": dev
    });
    let r = app
        .call(Method::POST, "/api/links", &app.reader, Some(body.clone()))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(Method::POST, "/api/links", &app.editor, Some(body.clone()))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let doc = &r.body["document"];
    let id = doc["id"].as_i64().unwrap();
    assert_eq!(doc["kind"], "link");
    assert_eq!(doc["doc_type"], "video");
    assert_eq!(doc["status"], "ready");
    assert_eq!(doc["link"]["provider"], "youtube");
    let ts = &doc["link"]["timestamps"];
    assert_eq!(ts[0]["seconds"], 192);
    assert_eq!(ts[0]["time"], "3:12");
    assert_eq!(ts[0]["url"], "https://www.youtube.com/watch?v=abc123&t=192");
    assert_eq!(ts[1]["seconds"], 3723);

    // The same URL again: the existing document (and the link is kept).
    let r = app
        .call(Method::POST, "/api/links", &app.editor, Some(body))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["document"]["id"], id);

    // Bad times are refused.
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": "https://vimeo.com/1", "timestamps": [{"label": "x", "time": "3:75"}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": "javascript:alert(1)"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // The device shows it; readers read it.
    let r = app
        .call(
            Method::GET,
            &format!("/api/devices/{dev}"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let docs = r.body["documents"].as_array().unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0]["link"]["timestamps"][0]["time"], "3:12");
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.body["link"]["notes"], "Use the blue descaler");

    // Search finds it by a timestamp label, the notes and the title.
    assert_eq!(app.search("frother"), vec![id]);
    assert_eq!(app.search("descaler"), vec![id]);

    // Pins and stickers work on its page.
    let r = app
        .call(
            Method::POST,
            &format!("/api/devices/{dev}/pins"),
            &app.editor,
            Some(json!({"document_id": id, "page_no": 1, "title": "Descaling video"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let pin = r.body["id"].as_i64().unwrap();
    let r = app
        .call(
            Method::POST,
            "/api/labels",
            &app.editor,
            Some(json!({"pin_id": pin})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);

    // Update: title, notes, timestamps; reader refused; URL conflicts 409.
    let upd = json!({
        "url": "https://www.youtube.com/watch?v=abc123",
        "title": "Descaling the Barista 3000",
        "notes": "",
        "timestamps": [{"label": "Rinse cycle", "time": "4:00"}],
        "doc_type": "video"
    });
    let r = app
        .call(
            Method::PUT,
            &format!("/api/documents/{id}/link"),
            &app.reader,
            Some(upd.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(
            Method::PUT,
            &format!("/api/documents/{id}/link"),
            &app.editor,
            Some(upd),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["title"], "Descaling the Barista 3000");
    assert_eq!(app.search("rinse"), vec![id]);
    assert!(app.search("frother").is_empty());
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": "https://example.com/manual"})),
        )
        .await;
    assert_eq!(r.body["document"]["doc_type"], "web_manual");
    let other = r.body["document"]["id"].as_i64().unwrap();
    let r = app
        .call(
            Method::PUT,
            &format!("/api/documents/{other}/link"),
            &app.editor,
            Some(json!({"url": "https://www.youtube.com/watch?v=abc123", "doc_type": "video"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    // A link stays a web manual or a video.
    let r = app
        .call(
            Method::PUT,
            &format!("/api/documents/{other}"),
            &app.editor,
            Some(json!({"title": "X", "doc_type": "receipt"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // A link without a device waits in the Inbox; accepting it with a
    // file type keeps it a web manual.
    let r = app.call(Method::GET, "/api/inbox", &app.editor, None).await;
    let item = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == other)
        .expect("the link is in the Inbox")
        .clone();
    assert!(item["suggestions"]["doc_type"].is_null(), "{item}");
    let r = app
        .call(
            Method::POST,
            &format!("/api/inbox/{other}/accept"),
            &app.editor,
            Some(json!({"device_id": dev, "doc_type": "manual"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["document"]["doc_type"], "web_manual");

    // No file: file, PDF and thumbnail answer 404, processing 400.
    for path in ["file", "pdf", "pages/1/thumb"] {
        let r = app
            .call(
                Method::GET,
                &format!("/api/documents/{id}/{path}"),
                &app.reader,
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(r.body["error"], "no_file", "{path}");
    }
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/reprocess"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // The page text is readable like any page.
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}/pages/1"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    // Search results say what kind of document a hit is.
    app.state.search.sync().unwrap();
    let r = app
        .call(Method::GET, "/api/search?q=rinse", &app.reader, None)
        .await;
    assert_eq!(r.body["hits"][0]["document"]["kind"], "link");

    // Delete: gone from search too.
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/documents/{id}"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(app.search("rinse").is_empty());
}

const PAGE: &str = "<!doctype html><html><head><meta charset=\"utf-8\">\
    <title>Boiler descaling guide</title><script>steal(document.cookie)</script>\
    <link rel=\"stylesheet\" href=\"/style.css\"></head>\
    <body onload=\"evil()\"><h1>Descaling the boiler</h1>\
    <p>Fill the tank with citric acid solution.</p>\
    <img src=\"/diagram.png\"><a href=\"javascript:alert(1)\">x</a>\
    <iframe src=\"https://ads.example/\"></iframe></body></html>";

async fn web_server() -> SocketAddr {
    let app = Router::new()
        .route(
            "/guide",
            get(|| async { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], PAGE) }),
        )
        .route(
            "/moved",
            get(|| async { axum::response::Redirect::temporary("/guide") }),
        )
        .route(
            "/file.pdf",
            get(|| async {
                let pdf = pdfwrite::Document {
                    pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, "x")],
                    ..Default::default()
                }
                .to_bytes();
                ([(header::CONTENT_TYPE, "application/pdf")], pdf).into_response()
            }),
        )
        .route(
            "/deep",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    format!("{}deep end", "<div>".repeat(200_000)),
                )
            }),
        )
        // Subresources: must never be requested.
        .route(
            "/style.css",
            get(|| async { panic!("the snapshot fetched a stylesheet") as &'static str }),
        )
        .route(
            "/diagram.png",
            get(|| async { panic!("the snapshot fetched an image") as &'static str }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

#[tokio::test]
async fn snapshots_are_one_request_script_free_and_sandboxed() {
    let app = app();
    let web = web_server().await;
    let url = format!("http://{web}/moved");
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": url})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let id = r.body["document"]["id"].as_i64().unwrap();

    // Private addresses are refused unless the admin allows them.
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/snapshot"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"], "blocked_url");
    app.allow_private().await;
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/snapshot"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/snapshot"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    // The page title replaces the URL-derived one.
    assert_eq!(r.body["title"], "Boiler descaling guide");
    let snap = r.body["link"]["snapshot"].clone();
    let sha = snap["sha256"].as_str().unwrap().to_owned();
    assert!(app.store_has(&sha));

    // Served sandboxed, nosniff, without scripts.
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}/snapshot"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let csp = r.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.starts_with("sandbox"), "{csp}");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert_eq!(r.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    // The handler's policy is not replaced by the default `same-origin`.
    assert_eq!(r.headers[header::REFERRER_POLICY], "no-referrer");
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let html = String::from_utf8(r.raw).unwrap();
    let lower = html.to_ascii_lowercase();
    for bad in [
        "<script",
        "steal",
        "onload",
        "javascript:",
        "<iframe",
        "<link",
    ] {
        assert!(!lower.contains(bad), "{bad} in {html}");
    }
    assert!(html.contains("Descaling the boiler"));
    // Relative URLs are made absolute (no <base>); nothing loads anyway.
    assert!(!lower.contains("<base"), "{html}");
    assert!(
        html.contains(&format!("<img src=\"http://{web}/diagram.png\">")),
        "{html}"
    );

    // Ledger: the redirect and the page, nothing else.
    let conn = app.db.connect().unwrap();
    let ledger = manualhive_db::outbound::list(&conn, 100, None, None).unwrap();
    assert_eq!(ledger.len(), 2, "{ledger:?}");
    assert!(ledger.iter().all(|e| e.feature == "url_import"));

    // The snapshot text is searchable.
    assert_eq!(app.search("citric"), vec![id]);

    // Only web pages: a PDF link answers 415.
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": format!("http://{web}/file.pdf"), "snapshot": true})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert!(
        r.body["snapshot_error"]
            .as_str()
            .unwrap()
            .contains("not open a web page"),
        "{}",
        r.body
    );
    assert!(r.body["document"]["link"]["snapshot"].is_null());

    // Removing the copy removes its file and its text.
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/documents/{id}/snapshot"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!app.store_has(&sha));
    assert!(app.search("citric").is_empty());
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}/snapshot"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Deleting a link document removes its snapshot file.
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/snapshot"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert!(app.store_has(&sha));
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/documents/{id}"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(!app.store_has(&sha));

    // A page nested too deeply for html5ever runs into the sanitiser
    // child's limits; the link and a text-only copy are saved and the
    // import slots are free again.
    let started = std::time::Instant::now();
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": format!("http://{web}/deep"), "snapshot": true})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    assert!(r.body["snapshot_error"].is_null(), "{}", r.body);
    assert!(started.elapsed().as_secs() < 25, "{:?}", started.elapsed());
    let deep_id = r.body["document"]["id"].as_i64().unwrap();
    let r = app
        .call(
            Method::GET,
            &format!("/api/documents/{deep_id}/snapshot"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let copy = String::from_utf8(r.raw).unwrap();
    assert!(
        copy.contains("Only the text of this page was saved: the page needed too much"),
        "{}",
        &copy[..copy.len().min(2000)]
    );
    assert!(
        copy.contains("deep end"),
        "{}",
        &copy[..copy.len().min(2000)]
    );

    // The feature switch applies.
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": format!("http://{web}/guide")})),
        )
        .await;
    let id = r.body["document"]["id"].as_i64().unwrap();
    assert!(r.body["document"]["link"]["snapshot"].is_null());
    // Saving the same link again with `snapshot` takes the copy.
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": format!("http://{web}/guide"), "snapshot": true})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["document"]["id"], id);
    assert!(r.body["snapshot_error"].is_null(), "{}", r.body);
    assert!(r.body["document"]["link"]["snapshot"]["sha256"].is_string());
    let r = app
        .call(
            Method::PUT,
            "/api/settings/outbound",
            &app.admin,
            Some(json!({"features": {"url_import": false}})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = app
        .call(
            Method::POST,
            &format!("/api/documents/{id}/snapshot"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"], "feature_disabled");
}

/// A sanitiser that hangs is killed after its wall-clock budget and the
/// page's text is saved; while two copies are being made, a third request
/// keeps its link and says when to try again.
#[tokio::test]
async fn hanging_sanitizers_fall_back_to_text_and_busy_says_retry_after() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-sanitizer");
    std::fs::write(&fake, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sanitizer = manualhive_server::snapshot::isolate::Sanitizer::new(&fake).with_limits(
        manualhive_server::snapshot::isolate::Limits {
            wall: std::time::Duration::from_secs(3),
            ..Default::default()
        },
    );
    let app = app_with(sanitizer);
    app.allow_private().await;
    let web = web_server().await;
    let save = |q: &'static str| {
        let app = &app;
        async move {
            app.call(
                Method::POST,
                "/api/links",
                &app.editor,
                Some(json!({"url": format!("http://{web}/guide?{q}"), "snapshot": true})),
            )
            .await
        }
    };
    let started = std::time::Instant::now();
    let (a, b, c) = tokio::join!(save("a"), save("b"), async {
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
        save("c").await
    });
    assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    for r in [&a, &b] {
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
        assert!(r.body["snapshot_error"].is_null(), "{}", r.body);
        let id = r.body["document"]["id"].as_i64().unwrap();
        let copy = app
            .call(
                Method::GET,
                &format!("/api/documents/{id}/snapshot"),
                &app.reader,
                None,
            )
            .await;
        let copy = String::from_utf8(copy.raw).unwrap();
        assert!(
            copy.contains(
                "Only the text of this page was saved: cleaning up the page took too long."
            ),
            "{copy}"
        );
        assert!(!copy.contains("<script"), "{copy}");
    }
    assert_eq!(c.status, StatusCode::CREATED, "{}", c.body);
    assert!(c.body["snapshot_error"].is_string(), "{}", c.body);
    assert!(c.body["document"]["link"]["snapshot"].is_null());
    assert!(
        c.headers.contains_key(header::RETRY_AFTER),
        "{:?}",
        c.headers
    );
}

fn multipart(parts: &[(&str, Option<&str>, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "----manualhive-share-test";
    let mut body = Vec::new();
    for (name, filename, data) in parts {
        let disp = match filename {
            Some(f) => format!("form-data; name=\"{name}\"; filename=\"{f}\""),
            None => format!("form-data; name=\"{name}\""),
        };
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: {disp}\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

impl App {
    async fn share(&self, token: Option<&str>, parts: &[(&str, Option<&str>, &[u8])]) -> Reply {
        let (ct, body) = multipart(parts);
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/share")
            .header(header::CONTENT_TYPE, ct);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        self.send(req.body(Body::from(body)).unwrap()).await
    }
}

fn location(r: &Reply) -> String {
    r.headers[header::LOCATION].to_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_share_target_parks_files_until_the_user_confirms() {
    let app = app();
    let pdf = pdfwrite::Document {
        pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, "Shared manual")],
        ..Default::default()
    }
    .to_bytes();
    let parts: Vec<(&str, Option<&str>, &[u8])> = vec![
        ("title", None, b"Manual"),
        ("text", None, b"see https://example.com/m"),
        ("files", Some("manual.pdf"), &pdf),
        (
            "files",
            Some("notes.txt"),
            b"just text, not a document at all......",
        ),
    ];

    // Not signed in / reader: nothing parked, the import screen explains.
    let r = app.share(None, &parts).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "import?share_error=signin");
    let r = app.share(Some(&app.reader), &parts).await;
    assert_eq!(location(&r), "import?share_error=forbidden");

    let r = app.share(Some(&app.editor), &parts).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let loc = location(&r);
    // Relative: stays inside an ingress prefix.
    let id = loc.strip_prefix("import?share=").expect(&loc).to_owned();
    // Nothing imported yet.
    let conn = app.db.connect().unwrap();
    assert_eq!(manualhive_db::documents::all(&conn).unwrap().len(), 0);

    let r = app
        .call(Method::GET, &format!("/api/share/{id}"), &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["files"][0]["name"], "manual.pdf");
    assert_eq!(r.body["rejected"][0]["filename"], "notes.txt");
    assert_eq!(r.body["url"], "https://example.com/m");
    assert_eq!(r.body["title"], "Manual");
    // Another editor cannot see or import it.
    let r = app
        .call(Method::GET, &format!("/api/share/{id}"), &app.editor2, None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .call(
            Method::POST,
            &format!("/api/share/{id}/import"),
            &app.editor2,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A cookie-less request without the CSRF header is refused by the guard.
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/share/{id}/import"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.send(req).await.status, StatusCode::FORBIDDEN);

    let r = app
        .call(
            Method::POST,
            &format!("/api/share/{id}/import"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["documents"][0]["created"], true);
    let r = app.call(Method::GET, "/api/inbox", &app.editor, None).await;
    assert_eq!(r.body["total"], 1);
    assert_eq!(r.body["items"][0]["original_filename"], "manual.pdf");
    // Imported once only.
    let r = app
        .call(
            Method::POST,
            &format!("/api/share/{id}/import"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A link only: no parking, the import screen gets the URL.
    let r = app
        .share(
            Some(&app.editor),
            &[
                ("title", None, b"Descaling & more"),
                ("url", None, b"https://youtu.be/x?a=1"),
            ],
        )
        .await;
    assert_eq!(
        location(&r),
        "import?url=https%3A%2F%2Fyoutu.be%2Fx%3Fa%3D1&title=Descaling+%26+more"
    );
    let r = app
        .share(Some(&app.editor), &[("text", None, b"hello")])
        .await;
    assert_eq!(location(&r), "import?share_error=empty");

    // A newer share replaces the older one; discarding works.
    let r1 = app.share(Some(&app.editor), &parts).await;
    let r2 = app.share(Some(&app.editor), &parts).await;
    let (id1, id2) = (
        location(&r1)[13..].to_owned(),
        location(&r2)[13..].to_owned(),
    );
    let r = app
        .call(Method::GET, &format!("/api/share/{id1}"), &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = app
        .call(
            Method::DELETE,
            &format!("/api/share/{id2}"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    // A browser that says the form came from another site is refused
    // (on top of SameSite=Lax); the OS share sheet says `none`.
    let (ct, body) = multipart(&parts);
    for (site, refused) in [
        ("cross-site", true),
        ("same-origin", false),
        ("none", false),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/share")
            .header(header::CONTENT_TYPE, &ct)
            .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
            .header("sec-fetch-site", site)
            .body(Body::from(body.clone()))
            .unwrap();
        let loc = location(&app.send(req).await);
        assert_eq!(
            loc == "import?share_error=cross_site",
            refused,
            "{site}: {loc}"
        );
    }

    // A file that cannot be stored is reported; the others are imported.
    let pdf_with = |text: &str| {
        pdfwrite::Document {
            pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, text)],
            ..Default::default()
        }
        .to_bytes()
    };
    let sha = |b: &[u8]| {
        use sha2::Digest;
        sha2::Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
    };
    let good = pdf_with("Good shared file");
    let (bad, bad_sha) = (1..)
        .map(|i| pdf_with(&format!("Bad shared file {i}")))
        .map(|b| {
            let h = sha(&b);
            (b, h)
        })
        .find(|(_, h)| h[..2] != sha(&good)[..2])
        .unwrap();
    // A plain file where the bad file's shard directory would go.
    let shards = app.state.config.store_dir().join("sha256");
    std::fs::create_dir_all(&shards).unwrap();
    std::fs::write(shards.join(&bad_sha[..2]), b"in the way").unwrap();
    let r = app
        .share(
            Some(&app.editor),
            &[
                ("files", Some("bad.pdf"), &bad),
                ("files", Some("good.pdf"), &good),
            ],
        )
        .await;
    let id = location(&r)[13..].to_owned();
    let r = app
        .call(
            Method::POST,
            &format!("/api/share/{id}/import"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["documents"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["documents"][0]["original_filename"], "good.pdf");
    assert_eq!(r.body["rejected"][0]["filename"], "bad.pdf");
    assert_eq!(r.body["rejected"][0]["error"], "import_failed");
    // The internal error (paths, OS messages) is not shown.
    let msg = r.body["rejected"][0]["message"].as_str().unwrap();
    assert_eq!(msg, "the file could not be stored; try again");

    // Expired shares are swept by the upkeep (none expired here).
    assert_eq!(app.state.shares.purge_expired(), 0);

    // GET /share just goes to the import screen.
    let req = Request::builder()
        .uri("/share")
        .body(Body::empty())
        .unwrap();
    let r = app.send(req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "import");
}

#[tokio::test]
async fn links_survive_backup_restore_and_appear_in_the_mirror_and_export() {
    let app = app();
    let web = web_server().await;
    app.allow_private().await;
    let dev = device(&app.db, "Boiler");
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({
                "url": format!("http://{web}/guide"),
                "title": "Boiler guide",
                "timestamps": [{"label": "Bleeding", "time": "2:00"}],
                "device_id": dev,
                "snapshot": true
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert!(r.body["snapshot_error"].is_null(), "{}", r.body);
    let id = r.body["document"]["id"].as_i64().unwrap();
    let sha = r.body["document"]["link"]["snapshot"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    // An unlinked one goes to the Inbox.
    let r = app
        .call(
            Method::POST,
            "/api/links",
            &app.editor,
            Some(json!({"url": "https://vimeo.com/42", "title": "Filter video"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = app.call(Method::GET, "/api/inbox", &app.editor, None).await;
    assert_eq!(r.body["items"][0]["kind"], "link");

    // Mirror: an HTML page with the link and the saved copy, per device.
    let data = app.dir.path();
    manualhive_server::ownership::mirror::sync(data, &app.db).unwrap();
    let dev_dir = data.join("library/No location/Boiler");
    let page = std::fs::read_to_string(dev_dir.join("Boiler guide.html")).unwrap();
    assert!(
        page.contains(&format!("href=\"http://{web}/guide#t=120\"")),
        "{page}"
    );
    assert!(
        page.contains("href=\"Boiler%20guide%20-%20saved%20copy.html\""),
        "{page}"
    );
    let copy = std::fs::read_to_string(dev_dir.join("Boiler guide - saved copy.html")).unwrap();
    assert!(!copy.contains("<script"));
    let json: Value =
        serde_json::from_str(&std::fs::read_to_string(dev_dir.join("device.json")).unwrap())
            .unwrap();
    assert_eq!(json["documents"][0]["kind"], "link");
    assert_eq!(json["documents"][0]["file"], "Boiler guide.html");
    assert!(json["documents"][0]["sha256"].is_null());
    assert!(data.join("library/Inbox/Filter video.html").is_file());

    // Export: the device page lists it with its timestamp link.
    let report = manualhive_server::ownership::export::run(data, &app.db).unwrap();
    assert_eq!(report.missing, 0);
    let dev_page =
        std::fs::read_to_string(data.join(format!("export/devices/device-{dev}.html"))).unwrap();
    assert!(dev_page.contains("Boiler guide"), "{dev_page}");
    assert!(dev_page.contains("#t=120"), "{dev_page}");
    assert!(
        data.join(format!("export/files/{id}-Boiler guide.html"))
            .is_file()
    );
    assert!(
        data.join(format!("export/files/{id}-Boiler guide - saved copy.html"))
            .is_file()
    );

    // Backup and restore keep the link, its timestamps and the copy.
    let zip = data.join("b.zip");
    let b = manualhive_server::ownership::backup::create(data, &zip).unwrap();
    assert!(b.manifest.skipped_documents.is_empty());
    let target = tempfile::tempdir().unwrap();
    let restored = target.path().join("data");
    let rr = manualhive_server::ownership::backup::restore(&zip, &restored).unwrap();
    assert_eq!(rr.documents, 2);
    let db = Database::open_in_dir(&restored).unwrap();
    let conn = db.connect().unwrap();
    let doc = manualhive_db::documents::get(&conn, id).unwrap();
    let link = doc.link.unwrap();
    assert_eq!(link.timestamps[0].seconds, 120);
    assert_eq!(link.snapshot.unwrap().sha256, sha);
    assert!(
        manualhive_core::store::path_for(&restored.join("store"), &sha)
            .is_some_and(|p| p.is_file())
    );
    let page = manualhive_db::pages::get(&conn, id, 1).unwrap();
    assert!(page.text.contains("citric"), "{}", page.text);

    // A copy whose file went missing is dropped from the backup: the link
    // stays, and its page no longer has the copy's text.
    let stored = manualhive_core::store::path_for(&data.join("store"), &sha).unwrap();
    std::fs::remove_file(&stored).unwrap();
    let zip2 = data.join("b2.zip");
    manualhive_server::ownership::backup::create(data, &zip2).unwrap();
    let target2 = tempfile::tempdir().unwrap();
    let restored2 = target2.path().join("data");
    manualhive_server::ownership::backup::restore(&zip2, &restored2).unwrap();
    let db2 = Database::open_in_dir(&restored2).unwrap();
    let conn2 = db2.connect().unwrap();
    let doc = manualhive_db::documents::get(&conn2, id).unwrap();
    let link = doc.link.unwrap();
    assert!(link.snapshot.is_none());
    assert_eq!(link.timestamps[0].seconds, 120);
    let page = manualhive_db::pages::get(&conn2, id, 1).unwrap();
    assert!(!page.text.contains("citric"), "{}", page.text);
    assert!(page.text.contains("Bleeding"), "{}", page.text);
}

/// A server stopping while a snapshot is being sanitised kills
/// the sanitiser child and finishes the request at once, so the graceful
/// shutdown ends well within Docker's 10 s stop grace (the sanitiser's
/// own wall-clock budget here is 60 s). Runs the same `serve_until` as
/// the binary, over real TCP.
#[tokio::test]
async fn shutdown_mid_snapshot_kills_the_sanitizer_and_finishes_quickly() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-sanitizer");
    let pid_file = dir.path().join("pid");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec /bin/sleep 60\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sanitizer = manualhive_server::snapshot::isolate::Sanitizer::new(&fake).with_limits(
        manualhive_server::snapshot::isolate::Limits {
            wall: std::time::Duration::from_secs(60),
            ..Default::default()
        },
    );
    let app = app_with(sanitizer);
    app.allow_private().await;
    let web = web_server().await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(manualhive_server::serve_until(
        listener,
        app.state.clone(),
        async move {
            let _ = stop_rx.await;
        },
    ));
    let editor = app.editor.clone();
    let request = tokio::spawn(async move {
        reqwest::Client::new()
            .post(format!("http://{addr}/api/links"))
            .bearer_auth(editor)
            .header("content-type", "application/json")
            .body(json!({"url": format!("http://{web}/guide"), "snapshot": true}).to_string())
            .send()
            .await
            .unwrap()
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|p| p.trim().parse::<u32>().ok())
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sanitiser not started"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());

    let started = std::time::Instant::now();
    stop_tx.send(()).unwrap();
    let served = tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .expect("graceful shutdown within 5 s");
    served.unwrap().unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    // The child is gone (killed and reaped, not a zombie).
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    assert!(stat.is_empty(), "sanitiser {pid} still there: {stat}");
    // The request got an answer: the link is kept, its copy was not made
    // because the server stopped.
    let reply = request.await.unwrap();
    assert_eq!(reply.status(), reqwest::StatusCode::CREATED);
    let body: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    assert!(body["snapshot_error"].is_string(), "{body}");
    assert!(body["document"]["link"]["snapshot"].is_null(), "{body}");
}
