//! The manual finder against the real router, a real SQLite file
//! and store, and local fake servers (GS1 resolver, brand portal, Manual
//! Beagle, EPREL): candidate order, malformed answers, the secrets, the
//! outbound ledger, the feature switch, roles and the import with
//! provenance.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::pdfwrite;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const GTIN: &str = "09506000134352";
const EPREL_KEY: &str = "eprel-secret-key-7f3a9";
const BEAGLE_TOKEN: &str = "beagle-token-55c1";

/// Requests the fake Manual Beagle answered (all tests; filter by model).
static BEAGLE_SEEN: std::sync::LazyLock<BeagleSeen> = std::sync::LazyLock::new(BeagleSeen::default);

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

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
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

impl App {
    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)));
        Reply { status, body }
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

    async fn ok(&self, method: Method, path: &str, token: &str, body: Value) -> Value {
        let r = self.call(method, path, token, Some(body)).await;
        assert!(r.status.is_success(), "{path}: {} {}", r.status, r.body);
        r.body
    }

    async fn switch_on(&self) {
        self.ok(
            Method::PUT,
            "/api/settings/outbound",
            &self.admin,
            json!({"features": {"finder": true}}),
        )
        .await;
    }

    async fn allow_private(&self) {
        self.ok(
            Method::PUT,
            "/api/settings/outbound",
            &self.admin,
            json!({"allow_private_network_imports": true}),
        )
        .await;
    }

    async fn finder_settings(&self, body: Value) -> Value {
        self.ok(Method::PUT, "/api/settings/finder", &self.admin, body)
            .await
    }

    async fn search(&self, body: Value) -> Reply {
        self.call(Method::POST, "/api/finder/search", &self.editor, Some(body))
            .await
    }

    fn ledger(&self) -> Vec<manualhive_db::outbound::OutboundRequest> {
        manualhive_db::outbound::list(&self.db.connect().unwrap(), 1000, None, None).unwrap()
    }
}

fn source<'a>(found: &'a Value, name: &str) -> &'a Value {
    found["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["source"] == name)
        .unwrap_or_else(|| panic!("no {name} report in {found}"))
}

fn manual_pdf(text: &str) -> Vec<u8> {
    pdfwrite::Document {
        pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, text)],
        ..Default::default()
    }
    .to_bytes()
}

/// What the fake servers saw: (path?query, Accept, Authorization, x-api-key).
type Seen = Arc<Mutex<Vec<(String, String, String, String)>>>;

/// What the fake Manual Beagle saw: (Content-Type, JSON body).
type BeagleSeen = Arc<Mutex<Vec<(String, Value)>>>;

fn record(seen: &Seen, path: &str, query: Option<&str>, h: &HeaderMap) {
    let v = |n: &str| {
        h.get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let full = match query {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    seen.lock()
        .unwrap()
        .push((full, v("accept"), v("authorization"), v("x-api-key")));
}

fn linkset(port: u16) -> Value {
    json!({"linkset": [{
        "anchor": format!("http://127.0.0.1:{port}/01/{GTIN}"),
        "https://gs1.org/voc/pip": [{"href": "/pip", "title": "Product page"}],
        "https://gs1.org/voc/quickStartGuide": [{"href": "/qs.pdf", "type": "application/pdf"}],
        "https://gs1.org/voc/instructions": [{"href": "/manual.pdf", "type": "application/pdf",
                                              "title": "Instructions for use", "hreflang": ["en"]}]
    }]})
}

/// One fake host for every backend.
async fn fake(seen: Seen) -> SocketAddr {
    let app = Router::new()
        .route(
            "/01/{gtin}",
            get(
                |State(s): State<(Seen, u16)>,
                 Path(gtin): Path<String>,
                 Query(q): Query<Vec<(String, String)>>,
                 h: HeaderMap| async move {
                    let qs = q
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    record(&s.0, &format!("/01/{gtin}"), Some(&qs), &h);
                    if gtin != GTIN {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    (
                        [(header::CONTENT_TYPE, "application/linkset+json")],
                        linkset(s.1).to_string(),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/01/{gtin}/{*rest}",
            get(
                |State(s): State<(Seen, u16)>,
                 Path((gtin, rest)): Path<(String, String)>,
                 Query(q): Query<Vec<(String, String)>>,
                 h: HeaderMap| async move {
                    let qs = q
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    record(&s.0, &format!("/01/{gtin}/{rest}"), Some(&qs), &h);
                    (
                        [(header::CONTENT_TYPE, "application/linkset+json")],
                        linkset(s.1).to_string(),
                    )
                },
            ),
        )
        .route(
            "/broken/01/{gtin}",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/linkset+json")],
                    r#"{"links": "not a linkset"}"#,
                )
            }),
        )
        .route(
            "/notjson/01/{gtin}",
            get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<html>hi</html>") }),
        )
        .route(
            "/manual.pdf",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/pdf")],
                    manual_pdf("Instructions SMV4HCX48E"),
                )
            }),
        )
        .route(
            "/portal/{file}",
            get(
                |State(s): State<(Seen, u16)>, Path(file): Path<String>, h: HeaderMap| async move {
                    record(&s.0, &format!("/portal/{file}"), None, &h);
                    match file.as_str() {
                        "SMV4HCX48E.pdf" => (
                            [(header::CONTENT_TYPE, "application/pdf")],
                            manual_pdf("Portal manual SMV4HCX48E"),
                        )
                            .into_response(),
                        "HTMLONLY.pdf" => {
                            ([(header::CONTENT_TYPE, "text/html")], "<html></html>").into_response()
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .route(
            "/redirect/01/{gtin}",
            get(|State(s): State<(Seen, u16)>| async move {
                // A resolver sending the finder to another private host.
                Redirect::temporary(&format!("http://localhost:{}/01/{GTIN}", s.1))
            }),
        )
        .route(
            "/beagle/api/find",
            post(
                |State(s): State<(Seen, u16)>, h: HeaderMap, body: String| async move {
                    record(&s.0, "/beagle/api/find", None, &h);
                    let ct = h
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    if ct != "application/json" {
                        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
                    }
                    let q: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    BEAGLE_SEEN.lock().unwrap().push((ct, q.clone()));
                    if q["model"] != "SMV4HCX48E" {
                        return Json(json!({"query": q, "candidates": [], "adapters": [],
                                           "searched": true, "search_error": null,
                                           "in_library": []}))
                        .into_response();
                    }
                    Json(json!({"query": q, "candidates": [
                        {"url": "https://www.bosch-home.example/support", "title": "Support page",
                         "kind": "owners_manual", "source": "web", "link_only": true,
                         "page_url": "https://www.bosch-home.example/support", "score": 0.5},
                        {"url": "/beagle/files/1.pdf", "title": "Bosch SMV4HCX48E user manual",
                         "kind": "owners_manual", "language": "en", "source": "adapter:bosch",
                         "page_url": null, "link_only": false, "size_bytes": 4242, "score": 0.9}
                    ], "adapters": [{"adapter": "bosch", "ok": true, "count": 1, "error": null,
                                     "blocked": false}],
                       "searched": true, "search_error": null, "in_library": []}))
                    .into_response()
                },
            ),
        )
        .route(
            "/beagle/files/1.pdf",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/pdf")],
                    manual_pdf("Beagle copy SMV4HCX48E"),
                )
            }),
        )
        .route(
            "/beagle/files/same-origin.pdf",
            get(|| async { Redirect::temporary("/beagle/files/1.pdf") }),
        )
        .route(
            "/beagle/files/elsewhere.pdf",
            get(|State(s): State<(Seen, u16)>| async move {
                // Off to another private host (here: the same machine under
                // another name, which is another origin).
                Redirect::temporary(&format!("http://localhost:{}/internal-secret.pdf", s.1))
            }),
        )
        .route(
            "/internal-secret.pdf",
            get(|State(s): State<(Seen, u16)>, h: HeaderMap| async move {
                record(&s.0, "/internal-secret.pdf", None, &h);
                (
                    [(header::CONTENT_TYPE, "application/pdf")],
                    manual_pdf("Internal secret"),
                )
            }),
        )
        .route(
            "/eprel/products/{group}",
            get(
                |State(s): State<(Seen, u16)>,
                 Path(group): Path<String>,
                 Query(q): Query<Vec<(String, String)>>,
                 h: HeaderMap| async move {
                    let qs = q
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    record(&s.0, &format!("/eprel/products/{group}"), Some(&qs), &h);
                    if h.get("x-api-key").and_then(|v| v.to_str().ok()) != Some(EPREL_KEY) {
                        return (StatusCode::UNAUTHORIZED, format!("bad key {}", EPREL_KEY))
                            .into_response();
                    }
                    match group.as_str() {
                        "washingmachines2019" => Json(json!({"size": 1, "hits": [
                            {"eprelRegistrationNumber": 424242, "modelIdentifier": "WM14N2G1",
                             "supplierOrTrademark": "Siemens", "productGroup": "washingmachines2019"}
                        ]}))
                        .into_response(),
                        "washerdriers2019" => Redirect::temporary("/elsewhere").into_response(),
                        _ => Json(json!({"size": 0, "hits": []})).into_response(),
                    }
                },
            ),
        )
        .route(
            "/elsewhere",
            get(|State(s): State<(Seen, u16)>, h: HeaderMap| async move {
                record(&s.0, "/elsewhere", None, &h);
                Json(json!({"hits": []}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = app.with_state((seen, addr.port()));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

#[tokio::test]
async fn switch_roles_and_input() {
    let app = app();
    let r = app.search(json!({"model": "SMV4HCX48E"})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    assert_eq!(r.body["error"], "feature_disabled");
    app.switch_on().await;
    let r = app
        .call(
            Method::POST,
            "/api/finder/search",
            &app.reader,
            Some(json!({"model": "X1"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app.search(json!({"brand": "Bosch"})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = app.search(json!({"model": "x", "extra": 1})).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);

    // Nothing set up: every backend is skipped, nothing leaves the server.
    let r = app
        .search(json!({"model": "SMV4HCX48E", "code": "hello"}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["candidates"], json!([]));
    for s in ["gs1", "manufacturer", "manual_beagle", "eprel"] {
        assert_eq!(source(&r.body, s)["status"], "skipped", "{s}: {}", r.body);
    }
    assert!(r.body["code_error"].as_str().unwrap().contains("not a GS1"));
    assert!(app.ledger().is_empty());

    // Settings are for admins.
    let r = app
        .call(Method::GET, "/api/settings/finder", &app.editor, None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn gs1_linkset_gives_ordered_candidates() {
    let app = app();
    app.switch_on().await;
    let seen = Seen::default();
    let web = fake(seen.clone()).await;

    // A scanned Digital Link goes to its own host with the URL import
    // address rules: 127.0.0.1 is refused until private addresses are
    // allowed.
    let code = format!("http://{web}/01/{GTIN}/10/ABC?17=251231");
    let r = app.search(json!({"code": code})).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(source(&r.body, "gs1")["status"], "error", "{}", r.body);
    assert!(seen.lock().unwrap().is_empty());

    app.allow_private().await;
    let r = app.search(json!({"code": code})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["gs1"]["gtin"], GTIN);
    let c = r.body["candidates"].as_array().unwrap();
    let kinds: Vec<&str> = c.iter().map(|c| c["link_kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["gs1:instructions", "gs1:quickStartGuide", "gs1:pip"],
        "{}",
        r.body
    );
    assert_eq!(c[0]["url"], format!("http://{web}/manual.pdf"));
    assert_eq!(c[0]["title"], "Instructions for use");
    assert_eq!(c[0]["doc_type"], "manual");
    // The scanned code's own host is not the configured resolver: a
    // brand-provided link, not marked official.
    assert_eq!(c[0]["official"], false);
    assert!(
        c[0]["source_detail"]
            .as_str()
            .unwrap()
            .starts_with("Brand-provided link"),
        "{}",
        r.body
    );
    assert_eq!(c[1]["doc_type"], "quick_guide");
    assert_eq!(source(&r.body, "gs1")["found"], 3);
    {
        let seen = seen.lock().unwrap();
        let (path, accept, _, _) = seen.last().unwrap();
        assert_eq!(path, &format!("/01/{GTIN}/10/ABC?linkType=linkset"));
        assert!(accept.starts_with("application/linkset+json"), "{accept}");
    }
    let ledger = app.ledger();
    assert!(!ledger.is_empty());
    assert!(ledger.iter().all(|e| e.feature == "finder"), "{ledger:?}");
    assert!(
        ledger
            .iter()
            .all(|e| !e.url.as_deref().unwrap_or("").contains('?')),
        "no query strings in the ledger: {ledger:?}"
    );

    // A bare GTIN goes to the configured resolver (admin-chosen: a LAN
    // resolver works even without the private-address setting).
    app.ok(
        Method::PUT,
        "/api/settings/outbound",
        &app.admin,
        json!({"allow_private_network_imports": false}),
    )
    .await;
    app.finder_settings(json!({"gs1_resolver": format!("http://{web}")}))
        .await;
    let r = app.search(json!({"code": "9506000134352"})).await;
    assert_eq!(source(&r.body, "gs1")["status"], "ok", "{}", r.body);
    assert_eq!(r.body["candidates"].as_array().unwrap().len(), 3);
    assert_eq!(r.body["candidates"][0]["official"], true, "{}", r.body);
    assert!(
        r.body["candidates"][0]["source_detail"]
            .as_str()
            .unwrap()
            .starts_with("GS1 resolver")
    );

    // The resolver's LAN exception covers its own origin only: a redirect
    // to another private host is refused.
    app.finder_settings(json!({"gs1_resolver": format!("http://{web}/redirect")}))
        .await;
    let before = seen.lock().unwrap().len();
    let r = app.search(json!({"code": GTIN})).await;
    let gs1 = source(&r.body, "gs1");
    assert_eq!(gs1["status"], "error", "{}", r.body);
    assert_eq!(
        seen.lock().unwrap().len(),
        before,
        "the redirect target was asked"
    );
    // With private addresses allowed the redirect is followed,
    // but a linkset served from another origin than the configured
    // resolver's is not official.
    app.allow_private().await;
    let r = app.search(json!({"code": GTIN})).await;
    assert_eq!(source(&r.body, "gs1")["status"], "ok", "{}", r.body);
    let c = r.body["candidates"].as_array().unwrap();
    assert!(!c.is_empty(), "{}", r.body);
    assert!(
        c.iter().all(|c| c["official"] == false),
        "redirected off the resolver's origin: {}",
        r.body
    );
    assert!(
        c[0]["source_detail"]
            .as_str()
            .unwrap()
            .contains("redirected by the GS1 resolver"),
        "{}",
        r.body
    );
    app.ok(
        Method::PUT,
        "/api/settings/outbound",
        &app.admin,
        json!({"allow_private_network_imports": false}),
    )
    .await;

    // Malformed answers are reported, not fatal.
    app.finder_settings(json!({"gs1_resolver": format!("http://{web}/broken")}))
        .await;
    let r = app.search(json!({"code": GTIN, "model": "X1"})).await;
    assert_eq!(r.status, StatusCode::OK);
    let gs1 = source(&r.body, "gs1");
    assert_eq!(gs1["status"], "error");
    assert!(
        gs1["message"].as_str().unwrap().contains("linkset"),
        "{gs1}"
    );
    app.finder_settings(json!({"gs1_resolver": format!("http://{web}/notjson")}))
        .await;
    let r = app.search(json!({"code": GTIN})).await;
    assert!(
        source(&r.body, "gs1")["message"]
            .as_str()
            .unwrap()
            .contains("JSON")
    );
    // A wrong check digit never leaves the server.
    let before = app.ledger().len();
    let r = app.search(json!({"code": "09506000134353"})).await;
    assert!(
        r.body["code_error"]
            .as_str()
            .unwrap()
            .contains("check digit")
    );
    assert_eq!(app.ledger().len(), before);
}

#[tokio::test]
async fn brand_adapters_make_one_request_each() {
    let app = app();
    app.switch_on().await;
    let seen = Seen::default();
    let web = fake(seen.clone()).await;
    // Invalid adapters are refused.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/finder",
            &app.admin,
            Some(json!({"adapters": [{"label": "x", "url": "https://docs.example/fixed.pdf"}]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    app.allow_private().await;
    app.finder_settings(json!({"adapters": [
        {"label": "Bosch portal", "brands": ["Bosch"], "url": format!("http://{web}/portal/{{model_key}}.pdf")},
        {"label": "Other brand", "brands": ["Miele"], "url": format!("http://{web}/portal/m-{{model}}.pdf")}
    ]}))
    .await;
    let r = app
        .search(json!({"brand": "BOSCH", "model": "SMV 4HCX48E"}))
        .await;
    let c = r.body["candidates"].as_array().unwrap();
    assert_eq!(c.len(), 1, "{}", r.body);
    assert_eq!(c[0]["source"], "manufacturer");
    assert_eq!(c[0]["url"], format!("http://{web}/portal/SMV4HCX48E.pdf"));
    assert_eq!(c[0]["content_type"], "application/pdf");
    assert!(c[0]["size"].as_u64().unwrap() > 100);
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|s| s.0.starts_with("/portal/"))
            .count(),
        1,
        "only the Bosch adapter asked, once"
    );
    // 404 and an HTML page are "nothing found".
    for model in ["NOPE1", "HTMLONLY"] {
        let r = app.search(json!({"brand": "Bosch", "model": model})).await;
        assert_eq!(r.body["candidates"], json!([]), "{model}");
        assert_eq!(
            source(&r.body, "manufacturer")["status"],
            "empty",
            "{}",
            r.body
        );
    }
    let r = app
        .search(json!({"brand": "Siemens", "model": "X12"}))
        .await;
    assert_eq!(source(&r.body, "manufacturer")["status"], "skipped");
}

#[tokio::test]
async fn manual_beagle_candidate_imports_with_provenance() {
    let app = app();
    app.switch_on().await;
    let seen = Seen::default();
    let web = fake(seen.clone()).await;
    let settings = app
        .finder_settings(json!({
            "manual_beagle_url": format!("http://{web}/beagle/"),
            "manual_beagle_token": BEAGLE_TOKEN
        }))
        .await;
    assert_eq!(
        settings["manual_beagle_url"],
        format!("http://{web}/beagle")
    );
    assert_eq!(settings["manual_beagle_token_set"], true);
    assert!(!settings.to_string().contains(BEAGLE_TOKEN));

    let r = app
        .search(json!({"brand": "Bosch", "model": "SMV4HCX48E"}))
        .await;
    let c = r.body["candidates"].as_array().unwrap();
    assert_eq!(c.len(), 2, "{}", r.body);
    assert_eq!(c[0]["source"], "manual_beagle");
    assert_eq!(c[0]["size"], 4242);
    assert_eq!(c[0]["official"], true, "a Beagle brand adapter");
    assert_eq!(c[0]["link_only"], false);
    let url = c[0]["url"].as_str().unwrap().to_owned();
    assert_eq!(url, format!("http://{web}/beagle/files/1.pdf"));
    // A link-only find is offered as a page to open, never as a download.
    assert_eq!(c[1]["link_only"], true);
    assert_eq!(c[1]["official"], false);
    assert_eq!(c[1]["page_url"], "https://www.bosch-home.example/support");
    {
        let seen = seen.lock().unwrap();
        let (path, accept, auth, _) = seen.last().unwrap();
        assert_eq!(path, "/beagle/api/find");
        assert_eq!(accept, "application/json");
        assert_eq!(auth, &format!("Bearer {BEAGLE_TOKEN}"));
        let beagle = BEAGLE_SEEN.lock().unwrap();
        let (ct, body) = beagle
            .iter()
            .rev()
            .find(|(_, b)| b["model"] == "SMV4HCX48E")
            .unwrap();
        assert_eq!(ct, "application/json");
        assert_eq!(
            body,
            &json!({"brand": "Bosch", "model": "SMV4HCX48E", "search": "auto"})
        );
    }
    let ledger = app.ledger();
    let find = ledger
        .iter()
        .find(|e| {
            e.url
                .as_deref()
                .is_some_and(|u| u.ends_with("/beagle/api/find"))
        })
        .unwrap();
    assert_eq!(find.method, "POST");
    assert_eq!(find.feature, "finder");

    // The file is on the admin's Beagle host: imported although private
    // addresses are not allowed for URL imports in general…
    let r = app
        .call(
            Method::POST,
            "/api/import/url",
            &app.editor,
            Some(json!({"url": url, "found_by": "manual_beagle", "doc_type": "manual"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let doc = &r.body["document"];
    assert_eq!(doc["found_by"], "manual_beagle");
    assert_eq!(doc["source_url"], url);
    assert!(doc["retrieved_at"].as_i64().is_some());
    let id = doc["id"].as_i64().unwrap();
    let got = app
        .call(
            Method::GET,
            &format!("/api/documents/{id}"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(got.body["found_by"], "manual_beagle", "{}", got.body);

    // A redirect on the Beagle origin is still followed…
    let r = app
        .call(
            Method::POST,
            "/api/import/url",
            &app.editor,
            Some(json!({
                "url": format!("http://{web}/beagle/files/same-origin.pdf"),
                "found_by": "manual_beagle"
            })),
        )
        .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.body);
    // …but a Beagle file redirecting to another private host is refused,
    // and the other host is never asked.
    let r = app
        .call(
            Method::POST,
            "/api/import/url",
            &app.editor,
            Some(json!({
                "url": format!("http://{web}/beagle/files/elsewhere.pdf"),
                "found_by": "manual_beagle"
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.0 == "/internal-secret.pdf"),
        "the off-origin redirect was followed"
    );
    // …but only that host, and only when the finder found it there.
    let r = app
        .call(
            Method::POST,
            "/api/import/url",
            &app.editor,
            Some(json!({
                "url": format!("http://localhost:{}/beagle/files/1.pdf", web.port()),
                "found_by": "manual_beagle"
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let r = app
        .call(
            Method::POST,
            "/api/import/url",
            &app.editor,
            Some(json!({"url": url, "found_by": "somewhere"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    let ledger = app.ledger();
    assert!(ledger.iter().any(|e| e.feature == "finder"));
    assert!(ledger.iter().any(|e| e.feature == "url_import"));
    assert!(
        !format!("{ledger:?}").contains(BEAGLE_TOKEN),
        "token in the ledger"
    );

    // A new address needs the token again.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/finder",
            &app.admin,
            Some(json!({"manual_beagle_url": "http://beagle.example:9000"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let s = app
        .finder_settings(json!({"manual_beagle_url": "", "manual_beagle_token": ""}))
        .await;
    assert_eq!(s["manual_beagle_url"], Value::Null);
    assert_eq!(s["manual_beagle_token_set"], false);
}

#[tokio::test]
async fn eprel_key_is_sent_but_never_logged_or_returned() {
    let app = app();
    app.switch_on().await;
    let seen = Seen::default();
    let web = fake(seen.clone()).await;
    let s = app
        .finder_settings(
            json!({"eprel_url": format!("http://{web}/eprel"), "eprel_key": EPREL_KEY}),
        )
        .await;
    assert_eq!(s["eprel_key_set"], true);
    assert!(!s.to_string().contains(EPREL_KEY));
    let got = app
        .call(Method::GET, "/api/settings/finder", &app.admin, None)
        .await;
    assert!(!got.body.to_string().contains(EPREL_KEY));

    let r = app
        .search(json!({"brand": "Siemens", "model": "WM14N2G1"}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let c = r.body["candidates"].as_array().unwrap();
    assert_eq!(c.len(), 1, "{}", r.body);
    assert_eq!(c[0]["source"], "eprel");
    assert_eq!(c[0]["doc_type"], "spec_sheet");
    assert_eq!(
        c[0]["url"],
        format!(
            "http://{web}/eprel/products/washingmachines2019/424242/fiches?noRedirect=false&language=EN"
        )
    );
    {
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "dishwashers, then washing machines: {seen:?}"
        );
        assert!(seen.iter().all(|s| s.3 == EPREL_KEY));
        assert!(seen[1].0.contains("modelIdentifier=WM14N2G1"));
    }
    assert!(!r.body.to_string().contains(EPREL_KEY));

    // A redirect is not followed with the key; the error names no key.
    let r = app.search(json!({"model": "NOTFOUND"})).await;
    let e = source(&r.body, "eprel");
    assert_eq!(e["status"], "error", "{}", r.body);
    assert!(e["message"].as_str().unwrap().contains("redirect"), "{e}");
    assert!(
        !seen.lock().unwrap().iter().any(|s| s.0 == "/elsewhere"),
        "redirect followed"
    );

    // A wrong key: refused, and the key is in no answer or ledger entry.
    app.finder_settings(json!({"eprel_key": "wrong-key-1"}))
        .await;
    let r = app.search(json!({"model": "WM14N2G1"})).await;
    let e = source(&r.body, "eprel");
    assert_eq!(e["message"], "EPREL refused the API key");
    let ledger = format!("{:?}", app.ledger());
    assert!(!ledger.contains(EPREL_KEY) && !ledger.contains("wrong-key-1"));
    assert!(app.ledger().iter().all(|e| e.feature == "finder"));

    // Moving EPREL elsewhere needs the key again.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/finder",
            &app.admin,
            Some(json!({"eprel_url": "https://eprel.example/api"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

fn multipart(name: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = "----manualhive-p2-10-boundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; \
         filename=\"{name}\"\r\nContent-Type: image/jpeg\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[tokio::test]
async fn cover_photo_reads_brand_and_model() {
    let app = app();
    let send = |token: &str, name: &str, bytes: &[u8]| {
        let (ct, body) = multipart(name, bytes);
        Request::builder()
            .method(Method::POST)
            .uri("/api/finder/cover")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from(body))
            .unwrap()
    };
    let r = app.send(send(&app.reader, "x.jpg", b"x")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app.send(send(&app.editor, "x.jpg", b"")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    if !manualhive_ingest::pdf::available() || manualhive_ingest::ocr::tesseract().is_none() {
        eprintln!("skipping cover OCR: PDFium or tesseract missing");
        return;
    }
    let r = app.send(send(&app.editor, "x.jpg", b"not a photo")).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    let cover = manualhive_ingest::fixtures::manual_cover().unwrap();
    let r = app.send(send(&app.editor, "cover.jpg", &cover)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["ocr_available"], true);
    assert_eq!(
        r.body["brand"],
        manualhive_ingest::fixtures::COVER_BRAND,
        "{}",
        r.body
    );
    assert_eq!(
        r.body["model"],
        manualhive_ingest::fixtures::COVER_MODEL,
        "{}",
        r.body
    );
    // Nothing went out.
    assert!(app.ledger().is_empty());
}
