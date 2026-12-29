//! URL import against the real router, a real SQLite file and store,
//! and a real local HTTP server: SSRF policy, redirects, limits, provenance,
//! the outbound ledger and the feature switch.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::pdfwrite;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    db: Database,
    _dir: tempfile::TempDir,
    admin: String,
    editor: String,
    reader: String,
}

struct Reply {
    status: StatusCode,
    body: Value,
}

fn token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn app_with_limit(max_upload_bytes: u64) -> App {
    app_with(|c| c.max_upload_bytes = max_upload_bytes)
}

fn app_with(tweak: impl FnOnce(&mut Config)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    tweak(&mut config);
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    App {
        router: router(AppState::new(config, db.clone()).unwrap()),
        admin: token(&db, "admin", Role::Admin),
        editor: token(&db, "ed", Role::Editor),
        reader: token(&db, "rd", Role::Reader),
        db,
        _dir: dir,
    }
}

fn app() -> App {
    app_with_limit(manualhive_core::config::DEFAULT_MAX_UPLOAD_BYTES)
}

impl App {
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
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)));
        Reply { status, body }
    }

    async fn import(&self, token: &str, body: Value) -> Reply {
        self.call(Method::POST, "/api/import/url", token, Some(body))
            .await
    }

    async fn settings(&self, body: Value) -> Value {
        let r = self
            .call(
                Method::PUT,
                "/api/settings/outbound",
                &self.admin.clone(),
                Some(body),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn allow_private(&self) {
        self.settings(json!({"allow_private_network_imports": true}))
            .await;
    }

    /// The ledger, newest first.
    fn ledger(&self) -> Vec<manualhive_db::outbound::OutboundRequest> {
        manualhive_db::outbound::list(&self.db.connect().unwrap(), 1000, None, None).unwrap()
    }
}

fn manual_pdf(text: &str) -> Vec<u8> {
    pdfwrite::Document {
        pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, text)],
        ..Default::default()
    }
    .to_bytes()
}

fn pdf_response(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/pdf")], bytes).into_response()
}

/// A local "manufacturer" web server on 127.0.0.1.
async fn web_server() -> SocketAddr {
    let app = Router::new()
        .route(
            "/manual.pdf",
            get(|| async { pdf_response(manual_pdf("Bosch SMV4HCX48E")) }),
        )
        .route(
            "/download",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "application/octet-stream"),
                        (
                            header::CONTENT_DISPOSITION,
                            "attachment; filename=\"Siemens WM14N2G1 Gebrauchsanleitung.pdf\"",
                        ),
                    ],
                    manual_pdf("Siemens WM14N2G1"),
                )
            }),
        )
        .route("/redirect", get(|| async { Redirect::temporary("/hop2") }))
        .route(
            "/hop2",
            get(|| async { Redirect::permanent("/manual.pdf") }),
        )
        .route("/loop", get(|| async { Redirect::temporary("/loop") }))
        .route(
            "/to-aggregator",
            get(|| async { Redirect::temporary("https://www.manualslib.com/manual/123/x.html") }),
        )
        .route(
            "/page.html",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    "<!doctype html><html><body>".to_owned() + &"x".repeat(5000) + "</body></html>",
                )
            }),
        )
        .route(
            "/big.pdf",
            get(|| async { pdf_response(manual_pdf(&"A".repeat(4000))) }),
        )
        .route("/missing.pdf", get(|| async { StatusCode::NOT_FOUND }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

#[tokio::test]
async fn loopback_is_refused_by_default_and_allowed_by_the_setting() {
    let app = app();
    let web = web_server().await;
    let url = format!("http://{web}/manual.pdf?token=secret");

    // Default: 127.0.0.1 is refused before any connection.
    let r = app.import(&app.editor, json!({"url": url})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"], "blocked_url");
    assert!(
        r.body["message"].as_str().unwrap().contains("loopback"),
        "{}",
        r.body
    );
    // A name resolving to loopback is refused after the (logged) lookup.
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://localhost:{}/manual.pdf", web.port())}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"], "blocked_url");
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert_eq!(ledger[0].host, "localhost");
    assert_eq!(ledger[0].status, None);
    assert!(ledger[0].error.as_deref().unwrap().contains("refusing"));
    // IPv4-mapped IPv6 loopback, too.
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://[::ffff:127.0.0.1]:{}/manual.pdf", web.port())}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // Allowed by the admin: the import works and is stored with provenance.
    app.allow_private().await;
    let before = manualhive_db::now_ms();
    let r = app
        .import(
            &app.editor,
            json!({"url": url, "official": true, "link_type": "manual", "doc_type": "manual"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["created"], true);
    let doc = &r.body["document"];
    assert_eq!(doc["mime"], "application/pdf");
    assert_eq!(doc["original_filename"], "manual.pdf");
    assert_eq!(doc["source_url"], url);
    assert_eq!(doc["official"], true);
    assert_eq!(doc["link_type"], "manual");
    assert_eq!(doc["doc_type"], "manual");
    assert_eq!(doc["status"], "pending");
    assert!(doc["retrieved_at"].as_i64().unwrap() >= before);
    let sha = doc["sha256"].as_str().unwrap().to_owned();
    assert_eq!(
        doc["size"].as_u64().unwrap(),
        manual_pdf("Bosch SMV4HCX48E").len() as u64
    );

    // Logged: host, URL without the query, status, bytes, duration, user.
    let ledger = app.ledger();
    let e = &ledger[0];
    assert_eq!(e.feature, "url_import");
    assert_eq!(e.method, "GET");
    assert_eq!(e.host, "127.0.0.1");
    assert_eq!(
        e.url.as_deref(),
        Some(format!("http://{web}/manual.pdf").as_str())
    );
    assert_eq!(e.status, Some(200));
    assert_eq!(e.bytes, doc["size"].as_i64());
    assert!(e.duration_ms.is_some() && e.error.is_none());
    assert!(e.user_id.is_some());

    // The same file again (via a name this time, pinned to the vetted IP):
    // deduplicated by content, 200.
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://localhost:{}/manual.pdf", web.port())}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["created"], false);
    assert_eq!(r.body["document"]["sha256"], sha);
    assert_eq!(
        r.body["document"]["source_url"], url,
        "first provenance kept"
    );

    // It is in the Inbox with suggestions from its file name.
    let inbox = app
        .call(Method::GET, "/api/inbox", &app.reader.clone(), None)
        .await;
    assert_eq!(inbox.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(inbox.body["total"], 1);
}

#[tokio::test]
async fn redirects_names_and_content_checks() {
    let app = app();
    app.allow_private().await;
    let web = web_server().await;

    // Redirects are followed (each hop vetted and logged).
    let n = app.ledger().len();
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/redirect")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(
        r.body["document"]["source_url"],
        format!("http://{web}/manual.pdf")
    );
    let hops: Vec<_> = app.ledger()[..3].iter().map(|e| e.status).collect();
    assert_eq!(app.ledger().len(), n + 3);
    assert_eq!(hops, [Some(200), Some(308), Some(307)]);

    // Content-Disposition names the file.
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/download")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(
        r.body["document"]["original_filename"],
        "Siemens WM14N2G1 Gebrauchsanleitung.pdf"
    );

    // Redirect loop: at most 5 redirects.
    let n = app.ledger().len();
    let r = app
        .import(&app.editor, json!({"url": format!("http://{web}/loop")}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.body);
    assert_eq!(r.body["error"], "too_many_redirects");
    assert_eq!(app.ledger().len(), n + 6);

    // Aggregators are allowed by default: the redirect is followed (the
    // aggregator hop is attempted and logged; offline it fails upstream,
    // online it is a web page, either way not a policy refusal).
    let n = app.ledger().len();
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/to-aggregator")}),
        )
        .await;
    assert_ne!(r.body["error"], "blocked_url", "{}", r.body);
    assert!(r.status.is_client_error() || r.status.is_server_error());
    assert_eq!(
        app.ledger().len(),
        n + 2,
        "the redirect and the aggregator hop"
    );
    assert_eq!(app.ledger()[0].host, "www.manualslib.com");

    // Switched off: refused by name, no request made.
    let s = app
        .settings(json!({"allow_aggregator_imports": false}))
        .await;
    assert_eq!(s["allow_aggregator_imports"], false);
    let n = app.ledger().len();
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/to-aggregator")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"], "blocked_url");
    assert!(r.body["message"].as_str().unwrap().contains("aggregator"));
    assert_eq!(app.ledger().len(), n + 1, "only the redirecting hop");
    let r = app
        .import(
            &app.editor,
            json!({"url": "https://www.manualslib.com/manual/1/x.html"}),
        )
        .await;
    assert_eq!(r.body["error"], "blocked_url");
    app.settings(json!({"allow_aggregator_imports": true}))
        .await;

    // Not a PDF/image: 415, logged with the error, nothing stored.
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/page.html")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.body);
    assert_eq!(
        r.body["message"],
        "This link opens a web page, not a PDF. Open it, find the download link for the PDF \
         and paste that link instead."
    );
    assert!(app.ledger()[0].error.is_some());

    // Upstream error status.
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/missing.pdf")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.body);
    assert_eq!(app.ledger()[0].status, Some(404));

    // Refused without any request: scheme, credentials, garbage.
    let n = app.ledger().len();
    for (url, code) in [
        ("ftp://example.com/x.pdf", "blocked_url"),
        ("file:///etc/passwd", "blocked_url"),
        ("http://u:p@127.0.0.1/x.pdf", "invalid_url"),
        ("no url", "invalid_url"),
    ] {
        let r = app.import(&app.editor, json!({"url": url})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{url}: {}", r.body);
        assert_eq!(r.body["error"], code, "{url}");
    }
    assert_eq!(app.ledger().len(), n);

    // Two documents stored; no partial downloads left in tmp.
    let docs = app
        .call(Method::GET, "/api/documents", &app.reader.clone(), None)
        .await;
    assert_eq!(docs.body.as_array().unwrap().len(), 2);
    let tmp = app._dir.path().join("tmp");
    assert_eq!(std::fs::read_dir(tmp).unwrap().count(), 0);
}

#[tokio::test]
async fn size_limit_and_device_link() {
    let app = app_with_limit(2000);
    app.allow_private().await;
    let web = web_server().await;
    let r = app
        .import(&app.editor, json!({"url": format!("http://{web}/big.pdf")}))
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert_eq!(r.body["error"], "payload_too_large");

    let dev = app
        .call(
            Method::POST,
            "/api/devices",
            &app.editor.clone(),
            Some(json!({"name": "Dishwasher"})),
        )
        .await;
    let dev_id = dev.body["id"].as_i64().unwrap();
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/manual.pdf"), "device_id": dev_id}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let docs = app
        .call(
            Method::GET,
            &format!("/api/devices/{dev_id}/documents"),
            &app.reader.clone(),
            None,
        )
        .await;
    assert_eq!(docs.body.as_array().unwrap().len(), 1);
    // An unknown device is a 404 before anything is fetched.
    let n = app.ledger().len();
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/manual.pdf"), "device_id": 999}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert_eq!(app.ledger().len(), n);
}

#[tokio::test]
async fn feature_switch_roles_and_ledger_api() {
    let app = app();
    let web = web_server().await;
    let url = format!("http://{web}/manual.pdf");

    // Readers may not import; editors may not read the ledger or settings.
    assert_eq!(
        app.import(&app.reader, json!({"url": url})).await.status,
        StatusCode::FORBIDDEN
    );
    for path in ["/api/outbound", "/api/settings/outbound"] {
        assert_eq!(
            app.call(Method::GET, path, &app.editor.clone(), None)
                .await
                .status,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    let s = app
        .call(
            Method::GET,
            "/api/settings/outbound",
            &app.admin.clone(),
            None,
        )
        .await;
    assert_eq!(s.status, StatusCode::OK);
    assert_eq!(s.body["features"]["url_import"], true);
    assert_eq!(s.body["features"]["finder"], false);
    assert_eq!(s.body["allow_private_network_imports"], false);
    assert_eq!(s.body["allow_aggregator_imports"], true, "on by default");

    // Switched off: 403, and nothing goes out.
    let s = app
        .settings(json!({"features": {"url_import": false}, "allow_private_network_imports": true}))
        .await;
    assert_eq!(s["features"]["url_import"], false);
    let r = app.import(&app.editor, json!({"url": url})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"], "feature_disabled");
    assert!(app.ledger().is_empty());
    let bad = app
        .call(
            Method::PUT,
            "/api/settings/outbound",
            &app.admin.clone(),
            Some(json!({"features": {"nope": true}})),
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    // Back on: imports work and the ledger pages newest first.
    app.settings(json!({"features": {"url_import": true}}))
        .await;
    for path in ["/manual.pdf", "/download", "/missing.pdf"] {
        app.import(&app.editor, json!({"url": format!("http://{web}{path}")}))
            .await;
    }
    let page = app
        .call(
            Method::GET,
            "/api/outbound?limit=2",
            &app.admin.clone(),
            None,
        )
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let items = page.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["status"], 404);
    assert_eq!(items[0]["feature"], "url_import");
    let before = page.body["next_before"].as_i64().unwrap();
    let next = app
        .call(
            Method::GET,
            &format!("/api/outbound?limit=2&before={before}"),
            &app.admin.clone(),
            None,
        )
        .await;
    let items = next.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], 200);
    assert!(next.body["next_before"].is_null());
    let filtered = app
        .call(
            Method::GET,
            "/api/outbound?feature=ai",
            &app.admin.clone(),
            None,
        )
        .await;
    assert!(filtered.body["items"].as_array().unwrap().is_empty());
    assert_eq!(
        app.call(
            Method::GET,
            "/api/outbound?limit=0",
            &app.admin.clone(),
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn concurrent_url_imports_are_bounded() {
    bounded_imports(app(), manualhive_server::api::MAX_CONCURRENT_IMPORTS).await;
}

/// With one sanitiser child (small boards), a second import is refused as
/// `busy` up front instead of being accepted and then finding the
/// sanitiser busy.
#[tokio::test]
async fn url_imports_never_outnumber_sanitiser_children() {
    assert_eq!(manualhive_server::api::import_slots(1), 1);
    assert_eq!(manualhive_server::api::import_slots(8), 2);
    let app = app_with(|c| c.sanitize_children = 1);
    bounded_imports(app, 1).await;
}

async fn bounded_imports(app: App, max: usize) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    app.allow_private().await;
    // A server that holds every download until released.
    let arrived = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (a, r, h) = (arrived.clone(), release.clone(), hold.clone());
    let slow = Router::new().route(
        "/{name}",
        get(
            move |axum::extract::Path(name): axum::extract::Path<String>| {
                let (a, r, h) = (a.clone(), r.clone(), h.clone());
                async move {
                    let waiting = r.notified();
                    a.fetch_add(1, Ordering::SeqCst);
                    if h.load(Ordering::SeqCst) {
                        waiting.await;
                    }
                    pdf_response(manual_pdf(&format!("Held back {name}")))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, slow).await.unwrap() });

    let mut running = Vec::new();
    for i in 0..max {
        let router = app.router.clone();
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/import/url")
            .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"url": format!("http://{web}/m{i}.pdf")}).to_string(),
            ))
            .unwrap();
        running.push(tokio::spawn(async move {
            router.oneshot(req).await.unwrap().status()
        }));
    }
    // Wait until all of them are downloading.
    for _ in 0..500 {
        if arrived.load(Ordering::SeqCst) == max {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(arrived.load(Ordering::SeqCst), max);

    // One more is refused at once, without contacting the server.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/import/url")
        .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"url": format!("http://{web}/extra.pdf")}).to_string(),
        ))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(res.headers().contains_key(header::RETRY_AFTER));
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["error"], "busy");
    assert_eq!(arrived.load(Ordering::SeqCst), max);

    // Released, the held imports finish and free their permits.
    hold.store(false, Ordering::SeqCst);
    release.notify_waiters();
    for task in running {
        assert_eq!(task.await.unwrap(), StatusCode::CREATED);
    }
    let r = app
        .import(
            &app.editor,
            json!({"url": format!("http://{web}/after.pdf")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
}
