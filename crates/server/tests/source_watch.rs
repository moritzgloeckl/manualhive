//! The provenance and link-rot watch against the real router, a
//! real SQLite file, a real Tantivy index and local fake web servers:
//! outcomes (304, 404, changed ETag, a web page, HEAD refused), robots.txt,
//! the per-host gap, the outbound ledger, notifications, the new-version
//! import with version links and search, roles and CSRF.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri, header};
use axum::response::Response;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_db::notify::{self, Kind, NewChannel};
use manualhive_db::pages::{self, PageInput};
use manualhive_ingest::pdfwrite;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::linkcheck::Watcher;
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

/// The politeness gap in tests (production: 10 s).
const GAP: Duration = Duration::from_millis(300);
const DAY_MS: i64 = 86_400_000;

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    admin: String,
    admin_id: i64,
    editor: String,
    editor_id: i64,
    reader: String,
}

fn user_token(db: &Database, name: &str, role: Role) -> (String, i64) {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    (token, user.id)
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let mut state = AppState::new(config, db.clone()).unwrap();
    state.linkcheck = Watcher::with_options(
        db.clone(),
        state.notifier.clone(),
        manualhive_server::fetch::check_ip,
        GAP,
        Duration::from_secs(5),
    );
    let (admin, admin_id) = user_token(&db, "admin", Role::Admin);
    let (editor, editor_id) = user_token(&db, "ed", Role::Editor);
    let (reader, _) = user_token(&db, "rd", Role::Reader);
    App {
        router: router(state.clone()),
        state,
        db,
        _dir: dir,
        admin,
        admin_id,
        editor,
        editor_id,
        reader,
    }
}

impl App {
    async fn raw(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, v)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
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
        self.raw(req.body(body).unwrap()).await
    }

    async fn ok(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method.clone(), path, token, body).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    }

    async fn outbound(&self, body: Value) {
        self.ok(
            Method::PUT,
            "/api/settings/outbound",
            &self.admin,
            Some(body),
        )
        .await;
    }

    async fn import(&self, url: &str, device: Option<i64>) -> i64 {
        let v = self
            .ok(
                Method::POST,
                "/api/import/url",
                &self.editor,
                Some(json!({"url": url, "device_id": device, "official": true})),
            )
            .await;
        v["document"]["id"].as_i64().unwrap()
    }

    async fn doc(&self, id: i64) -> Value {
        self.ok(
            Method::GET,
            &format!("/api/documents/{id}"),
            &self.reader,
            None,
        )
        .await
    }

    fn session(&self, user_id: i64) -> String {
        let conn = self.db.connect().unwrap();
        let secret = format!("a-session-secret-for-p2-11-{user_id}");
        manualhive_db::sessions::create(
            &conn,
            &hash_token(&secret),
            user_id,
            manualhive_db::now_ms() + 3_600_000,
            None,
        )
        .unwrap();
        format!("mh_session={secret}")
    }

    fn deliveries(&self) -> Vec<(String, Option<i64>)> {
        let conn = self.db.connect().unwrap();
        let mut stmt = conn
            .prepare("SELECT event, user_id FROM notify_deliveries ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn manual_pdf(text: &str) -> Vec<u8> {
    pdfwrite::Document {
        pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, text)],
        ..Default::default()
    }
    .to_bytes()
}

/// One request the fake server saw.
#[derive(Debug, Clone)]
struct Seen {
    at: Instant,
    method: String,
    host: String,
    path: String,
    agent: String,
    if_none_match: Option<String>,
    range: Option<String>,
}

#[derive(Default)]
struct Fake {
    /// Revision of `changing.pdf`.
    version: u32,
    gone: bool,
    html: bool,
    robots_unreachable: bool,
    /// robots.txt answers 429 with `Retry-After: 600`.
    robots_limited: bool,
    /// Every file answers 429 with this `Retry-After`.
    limited: Option<u64>,
    /// `moving.pdf` redirects to `localhost`'s disallowed folder.
    moved: bool,
    /// `moving.pdf` redirects to a private address (127.0.0.2).
    moved_private: bool,
    seen: Vec<Seen>,
}

type Shared = Arc<Mutex<Fake>>;

impl Fake {
    /// Requests of the source watch (by its User-Agent).
    fn watch(&self) -> Vec<Seen> {
        self.seen
            .iter()
            .filter(|s| s.agent.starts_with("ManualHive-linkcheck/"))
            .cloned()
            .collect()
    }
}

async fn handle(State(s): State<Shared>, method: Method, uri: Uri, h: HeaderMap) -> Response {
    let get = |n: header::HeaderName| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let host = get(header::HOST).unwrap_or_default();
    let path = uri.path().to_owned();
    let mut f = s.lock().unwrap();
    f.seen.push(Seen {
        at: Instant::now(),
        method: method.to_string(),
        host: host.clone(),
        path: path.clone(),
        agent: get(header::USER_AGENT).unwrap_or_default(),
        if_none_match: get(header::IF_NONE_MATCH),
        range: get(header::RANGE),
    });
    let head = method == Method::HEAD;
    let reply = |status: u16, headers: Vec<(header::HeaderName, String)>, body: Vec<u8>| {
        let mut b = Response::builder().status(status);
        for (k, v) in headers {
            b = b.header(k, v);
        }
        b.body(if head {
            Body::empty()
        } else {
            Body::from(body)
        })
        .unwrap()
    };
    if path == "/robots.txt" {
        if f.robots_unreachable {
            return reply(503, vec![], b"busy".to_vec());
        }
        if f.robots_limited {
            return reply(429, vec![(header::RETRY_AFTER, "600".into())], Vec::new());
        }
        let text = if host.starts_with("localhost") {
            "User-agent: *\nAllow: /\n\nUser-agent: ManualHive-linkcheck\nDisallow: /files/private/\n"
        } else {
            "User-agent: *\nDisallow: /admin/\n"
        };
        return reply(
            200,
            vec![(header::CONTENT_TYPE, "text/plain".into())],
            text.as_bytes().to_vec(),
        );
    }
    let Some(name) = path.strip_prefix("/files/") else {
        return reply(404, vec![], Vec::new());
    };
    let name = name.rsplit('/').next().unwrap_or("").to_owned();
    if let Some(after) = f.limited {
        return reply(
            429,
            vec![(header::RETRY_AFTER, after.to_string())],
            b"slow down".to_vec(),
        );
    }
    if name == "moving.pdf" && f.moved_private {
        let port = host.rsplit(':').next().unwrap_or("");
        return reply(
            302,
            vec![(
                header::LOCATION,
                format!("http://127.0.0.2:{port}/files/moving.pdf"),
            )],
            Vec::new(),
        );
    }
    if name == "moving.pdf" && f.moved && !path.contains("/private/") {
        let port = host.rsplit(':').next().unwrap_or("");
        return reply(
            302,
            vec![(
                header::LOCATION,
                format!("http://localhost:{port}/files/private/moving.pdf"),
            )],
            Vec::new(),
        );
    }
    if name == "zero.pdf" {
        // No validators; HEAD claims an empty file.
        let bytes = manual_pdf("zero revision 1");
        let len = if head { 0 } else { bytes.len() };
        return reply(
            200,
            vec![
                (header::CONTENT_TYPE, "application/pdf".into()),
                (header::CONTENT_LENGTH, len.to_string()),
            ],
            bytes,
        );
    }
    let version = if name == "changing.pdf" { f.version } else { 1 };
    if name == "gone.pdf" && f.gone {
        return reply(404, vec![], b"not found".to_vec());
    }
    if name == "page.pdf" && f.html {
        return reply(
            200,
            vec![(header::CONTENT_TYPE, "text/html; charset=utf-8".into())],
            b"<!doctype html><html><body>We moved our manuals</body></html>".to_vec(),
        );
    }
    if name == "nohead.pdf" && head {
        return reply(405, vec![], Vec::new());
    }
    let bytes = manual_pdf(&format!("{name} revision {version} Entkalkungsprogramm"));
    let etag = format!("\"{}-{version}\"", name.trim_end_matches(".pdf"));
    if get(header::IF_NONE_MATCH).as_deref() == Some(etag.as_str()) {
        return reply(304, vec![(header::ETAG, etag)], Vec::new());
    }
    if let Some(range) = get(header::RANGE)
        && !head
    {
        assert_eq!(range, "bytes=0-1023");
        let end = bytes.len().min(1024);
        return reply(
            206,
            vec![
                (header::CONTENT_TYPE, "application/pdf".into()),
                (header::ETAG, etag),
                (
                    header::CONTENT_RANGE,
                    format!("bytes 0-{}/{}", end - 1, bytes.len()),
                ),
                (header::CONTENT_LENGTH, end.to_string()),
            ],
            bytes[..end].to_vec(),
        );
    }
    reply(
        200,
        vec![
            (header::CONTENT_TYPE, "application/pdf".into()),
            (header::ETAG, etag),
            (header::CONTENT_LENGTH, bytes.len().to_string()),
        ],
        bytes,
    )
}

async fn fake(state: Shared) -> SocketAddr {
    let app = Router::new().fallback(handle).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn shared() -> Shared {
    Arc::new(Mutex::new(Fake {
        version: 1,
        ..Fake::default()
    }))
}

fn check(doc: &Value) -> &Value {
    &doc["source_watch"]
}

#[tokio::test(flavor = "multi_thread")]
async fn outcomes_gap_ledger_notifications_and_new_version() {
    let app = app();
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let device = app
        .ok(
            Method::POST,
            "/api/devices",
            &app.editor,
            Some(json!({"name": "Dishwasher"})),
        )
        .await["id"]
        .as_i64()
        .unwrap();
    let url = |n: &str| format!("http://{web}/files/{n}");
    let same = app.import(&url("same.pdf"), None).await;
    let gone = app.import(&url("gone.pdf"), None).await;
    let changing = app.import(&url("changing.pdf"), Some(device)).await;
    let nohead = app.import(&url("nohead.pdf"), None).await;
    let page = app.import(&url("page.pdf"), None).await;

    // The import recorded each download's validators as the baseline, and
    // the first check is due one interval later.
    {
        let conn = app.db.connect().unwrap();
        let c = manualhive_db::source_watch::get(&conn, same)
            .unwrap()
            .unwrap();
        assert_eq!(c.baseline.etag.as_deref(), Some("\"same-1\""));
        assert!(c.baseline.size.unwrap() > 0);
        assert!(c.next_check > manualhive_db::now_ms() + 6 * DAY_MS);
    }
    // Switched off (the default): nothing is checked.
    let t0 = manualhive_db::now_ms() + 8 * DAY_MS;
    let r = app.state.linkcheck.tick_at(t0).await.unwrap();
    assert_eq!(r.checked, 0);
    assert!(fake_state.lock().unwrap().watch().is_empty());
    let (s, v) = app
        .call(
            Method::POST,
            &format!("/api/documents/{same}/source/check"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"], "feature_disabled");

    // A machine channel and a personal one only the editor opted in to.
    {
        let conn = app.db.connect().unwrap();
        let mk = |name: &str, kind: Kind, config: Value| NewChannel {
            name: name.into(),
            kind,
            enabled: true,
            config: config.as_object().unwrap().clone(),
            secret: Some("s3cret-hook".into()),
            events: Some(vec!["link_rot".into()]),
        };
        notify::create(
            &conn,
            &mk(
                "Hook",
                Kind::Webhook,
                json!({"url": "http://127.0.0.1:9/hook"}),
            ),
            None,
        )
        .unwrap();
        let ntfy = notify::create(
            &conn,
            &NewChannel {
                secret: None,
                ..mk(
                    "Phone",
                    Kind::Ntfy,
                    json!({"url": "http://127.0.0.1:9", "topic": "house"}),
                )
            },
            None,
        )
        .unwrap();
        notify::subscribe(&conn, app.editor_id, ntfy.id, None).unwrap();
    }

    app.outbound(json!({"features": {"link_check": true}}))
        .await;
    let started = Instant::now();
    let r = app.state.linkcheck.tick_at(t0).await.unwrap();
    assert_eq!((r.checked, r.unchanged), (5, 5), "{r:?}");
    let first = fake_state.lock().unwrap().watch();
    // robots.txt once, a HEAD per document, a ranged GET where HEAD is
    // refused; conditional on the import's ETag, so all answer 304.
    let summary: Vec<(String, String)> = first
        .iter()
        .map(|s| (s.method.clone(), s.path.clone()))
        .collect();
    assert_eq!(
        summary[0],
        ("GET".into(), "/robots.txt".into()),
        "{summary:?}"
    );
    assert_eq!(summary.len(), 7, "{summary:?}");
    assert_eq!(
        summary.iter().filter(|(m, _)| m == "HEAD").count(),
        5,
        "{summary:?}"
    );
    let ranged: Vec<&Seen> = first.iter().filter(|s| s.range.is_some()).collect();
    assert_eq!(ranged.len(), 1);
    assert_eq!(ranged[0].path, "/files/nohead.pdf");
    assert!(
        first
            .iter()
            .filter(|s| s.path != "/robots.txt")
            .all(|s| s.if_none_match.is_some()),
        "{first:?}"
    );
    // At least the gap between any two requests to the host.
    for w in first.windows(2) {
        let gap = w[1].at.duration_since(w[0].at);
        assert!(
            gap >= GAP - Duration::from_millis(40),
            "{gap:?} between {} {} and {} {}",
            w[0].method,
            w[0].path,
            w[1].method,
            w[1].path
        );
    }
    assert!(started.elapsed() >= GAP * 6);
    let c = check(&app.doc(same).await).clone();
    assert_eq!(c["last_outcome"], "unchanged", "{c}");
    assert_eq!(c["etag"], "\"same-1\"");
    assert!(c["size"].as_i64().unwrap() > 0);
    assert_eq!(c["finding"], Value::Null);

    // Not due again until the interval (7 days ± 10 %) has passed.
    let r = app.state.linkcheck.tick_at(t0 + DAY_MS).await.unwrap();
    assert_eq!(r.checked, 0);

    {
        let mut f = fake_state.lock().unwrap();
        f.gone = true;
        f.html = true;
        f.version = 2;
    }
    let t1 = t0 + 9 * DAY_MS;
    let r = app.state.linkcheck.tick_at(t1).await.unwrap();
    assert_eq!(r.checked, 5, "{r:?}");
    assert_eq!((r.unchanged, r.removed, r.new_revision), (2, 2, 1), "{r:?}");
    let second: Vec<Seen> = fake_state.lock().unwrap().watch()[first.len()..].to_vec();
    assert!(
        second.iter().all(|s| s.path != "/robots.txt"),
        "robots.txt is cached"
    );
    let same_head = second.iter().find(|s| s.path == "/files/same.pdf").unwrap();
    assert_eq!(same_head.if_none_match.as_deref(), Some("\"same-1\""));

    let d = app.doc(same).await;
    assert_eq!(check(&d)["last_outcome"], "unchanged");
    for id in [gone, page] {
        let c = check(&app.doc(id).await).clone();
        assert_eq!(c["last_outcome"], "removed", "{c}");
        assert_eq!(c["finding"], "removed");
        assert_eq!(c["dismissed"], false);
    }
    let c = check(&app.doc(changing).await).clone();
    assert_eq!(c["finding"], "new_revision", "{c}");
    assert_eq!(c["etag"], "\"changing-1\"", "the baseline stays: {c}");
    assert_eq!(c["remote"]["etag"], "\"changing-2\"");
    assert_eq!(check(&app.doc(nohead).await)["last_outcome"], "unchanged");

    // One message per finding on the webhook, and on the personal channel
    // only for the user who opted in.
    assert_eq!(r.notified, 3);
    let sent = app.deliveries();
    let events: Vec<&str> = sent.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(sent.len(), 6, "{sent:?}");
    assert_eq!(
        events.iter().filter(|e| **e == "link_rot.removed").count(),
        4
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == "link_rot.new_revision")
            .count(),
        2
    );
    assert!(
        sent.iter()
            .all(|(_, u)| u.is_none() || *u == Some(app.editor_id)),
        "{sent:?}"
    );
    // The same findings a week later are not sent again.
    let r = app.state.linkcheck.tick_at(t1 + 8 * DAY_MS).await.unwrap();
    assert_eq!((r.checked, r.notified), (5, 0), "{r:?}");
    assert_eq!(app.deliveries().len(), 6);

    // Every request of the watch is in the ledger under link_check.
    let watched = fake_state.lock().unwrap().watch().len();
    {
        let conn = app.db.connect().unwrap();
        let rows = manualhive_db::outbound::list(&conn, 500, None, Some("link_check")).unwrap();
        assert_eq!(rows.len(), watched, "{rows:?}");
        assert!(rows.iter().all(|r| r.user_id.is_none()));
        assert!(
            rows.iter()
                .any(|r| r.method == "HEAD" && r.status == Some(304))
        );
        assert!(rows.iter().any(|r| r.status == Some(404)));
        // HEAD refused: a ranged GET, never for other errors.
        assert!(rows.iter().any(|r| r.status == Some(405)));
    }

    // Manage → Source watch: findings first; readers may look.
    let list = app
        .ok(Method::GET, "/api/source-watch", &app.reader, None)
        .await;
    assert_eq!(list["enabled"], true);
    assert_eq!(list["interval_days"], 7);
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    let open: Vec<i64> = items[..3]
        .iter()
        .map(|i| i["document_id"].as_i64().unwrap())
        .collect();
    for id in [gone, page, changing] {
        assert!(open.contains(&id), "{list}");
    }
    let ch = items.iter().find(|i| i["document_id"] == changing).unwrap();
    assert_eq!(ch["devices"][0]["name"], "Dishwasher");

    // Dismissing: editors only; a dismissed finding sorts after open ones.
    let dismiss = format!("/api/documents/{gone}/source/dismiss");
    let (s, _) = app.call(Method::POST, &dismiss, &app.reader, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let v = app.ok(Method::POST, &dismiss, &app.editor, None).await;
    assert_eq!(v["dismissed"], true);
    let (s, _) = app
        .call(
            Method::POST,
            &format!("/api/documents/{same}/source/dismiss"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "nothing to dismiss");

    // The new revision becomes a new document linked to the old one. The
    // source changed once more since the check: the new baseline is what
    // the download got, not what the check saw.
    fake_state.lock().unwrap().version = 3;
    let import = format!("/api/documents/{changing}/source/import");
    let (s, _) = app.call(Method::POST, &import, &app.reader, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, v) = app.call(Method::POST, &import, &app.editor, None).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let newer = v["document"]["id"].as_i64().unwrap();
    assert_ne!(newer, changing);
    assert_eq!(v["document"]["previous_version_id"], changing);
    assert_eq!(v["document"]["official"], true);
    let old = app.doc(changing).await;
    assert_eq!(old["newer_version_id"], newer, "the old one is kept");
    let new_doc = app.doc(newer).await;
    assert_eq!(
        new_doc["devices"][0]["id"], device,
        "device links carried over"
    );
    assert_eq!(check(&new_doc)["etag"], "\"changing-3\"");
    let (s, v) = app.call(Method::POST, &import, &app.editor, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "has_newer_version");
    let ids: Vec<i64> = app
        .ok(Method::GET, "/api/source-watch", &app.reader, None)
        .await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["document_id"].as_i64().unwrap())
        .collect();
    assert!(ids.contains(&newer) && !ids.contains(&changing), "{ids:?}");

    // Search shows both versions, the old one marked.
    {
        let conn = app.db.connect().unwrap();
        for id in [changing, newer] {
            pages::upsert(
                &conn,
                id,
                &PageInput {
                    page_no: 1,
                    text: "Entkalkungsprogramm starten".into(),
                    lang: Some("de".into()),
                    has_text_layer: true,
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    app.state.search.sync().unwrap();
    let found = app
        .ok(
            Method::GET,
            "/api/search?q=Entkalkungsprogramm",
            &app.reader,
            None,
        )
        .await;
    let hits = found["hits"].as_array().unwrap();
    let marked = |id: i64| {
        hits.iter()
            .find(|h| h["document"]["id"] == id)
            .unwrap_or_else(|| panic!("{id} not found: {found}"))["document"]["newer_version_id"]
            .clone()
    };
    assert_eq!(marked(changing), newer);
    assert_eq!(marked(newer), Value::Null);

    // "Check now" on the new version: a conditional request, 304.
    let v = app
        .ok(
            Method::POST,
            &format!("/api/documents/{newer}/source/check"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(v["last_outcome"], "unchanged", "{v}");
    let (s, _) = app
        .call(
            Method::POST,
            &format!("/api/documents/{changing}/source/check"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a newer version took over");
    let conn = app.db.connect().unwrap();
    let rows = manualhive_db::outbound::list(&conn, 1, None, Some("link_check")).unwrap();
    assert!(
        rows[0].user_id.is_some(),
        "check now is logged with the user"
    );
    drop(conn);

    // Switched off again: nothing more.
    app.outbound(json!({"features": {"link_check": false}}))
        .await;
    let before = fake_state.lock().unwrap().watch().len();
    let r = app.state.linkcheck.tick_at(t1 + 60 * DAY_MS).await.unwrap();
    assert_eq!(r.checked, 0);
    assert_eq!(fake_state.lock().unwrap().watch().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn robots_txt_is_respected() {
    let app = app();
    let a = shared();
    let web = fake(a.clone()).await;
    let b = shared();
    b.lock().unwrap().robots_unreachable = true;
    let other = fake(b.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    // `localhost` disallows /files/private/ for the watch.
    let private = app
        .import(
            &format!("http://localhost:{}/files/private/priv.pdf", web.port()),
            None,
        )
        .await;
    let allowed = app
        .import(
            &format!("http://localhost:{}/files/allowed.pdf", web.port()),
            None,
        )
        .await;
    let unreachable = app
        .import(&format!("http://{other}/files/remote.pdf"), None)
        .await;
    app.outbound(json!({"features": {"link_check": true}}))
        .await;
    let r = app
        .state
        .linkcheck
        .tick_at(manualhive_db::now_ms() + 8 * DAY_MS)
        .await
        .unwrap();
    assert_eq!((r.checked, r.skipped, r.unchanged), (3, 2, 1), "{r:?}");
    let c = check(&app.doc(private).await).clone();
    assert_eq!(c["last_outcome"], "skipped");
    assert!(
        c["message"]
            .as_str()
            .unwrap()
            .contains("robots.txt of localhost does not allow"),
        "{c}"
    );
    assert_eq!(check(&app.doc(allowed).await)["last_outcome"], "unchanged");
    let c = check(&app.doc(unreachable).await).clone();
    assert_eq!(c["last_outcome"], "skipped");
    assert!(
        c["message"].as_str().unwrap().contains("could not be read"),
        "{c}"
    );
    let seen = a.lock().unwrap().watch();
    assert!(
        seen.iter().all(|s| s.path != "/files/private/priv.pdf"),
        "{seen:?}"
    );
    assert!(seen.iter().all(|s| s.host.starts_with("localhost")));
    let seen_b = b.lock().unwrap().watch();
    assert_eq!(seen_b.len(), 1, "only robots.txt: {seen_b:?}");
    assert_eq!(seen_b[0].path, "/robots.txt");
    let conn = app.db.connect().unwrap();
    let rows = manualhive_db::outbound::list(&conn, 100, None, Some("link_check")).unwrap();
    assert_eq!(rows.len(), seen.len() + seen_b.len());
}

#[tokio::test]
async fn private_addresses_need_the_setting() {
    let app = app();
    let a = shared();
    let web = fake(a.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let doc = app
        .import(&format!("http://{web}/files/same.pdf"), None)
        .await;
    // Source URLs are user-supplied: without the setting, loopback is
    // refused before any request.
    app.outbound(json!({"allow_private_network_imports": false, "features": {"link_check": true}}))
        .await;
    let v = app
        .ok(
            Method::POST,
            &format!("/api/documents/{doc}/source/check"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(v["last_outcome"], "skipped", "{v}");
    assert!(a.lock().unwrap().watch().is_empty());
}

#[tokio::test]
async fn settings_roles_and_csrf() {
    let app = app();
    let path = "/api/settings/source-watch";
    for t in [&app.reader, &app.editor] {
        let (s, _) = app.call(Method::GET, path, t, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = app
            .call(Method::PUT, path, t, Some(json!({"interval_days": 3})))
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    let v = app.ok(Method::GET, path, &app.admin, None).await;
    assert_eq!(v["interval_days"], 7);
    let v = app
        .ok(
            Method::PUT,
            path,
            &app.admin,
            Some(json!({"interval_days": 14})),
        )
        .await;
    assert_eq!(v["interval_days"], 14);
    for bad in [
        json!({"interval_days": 0}),
        json!({"interval_days": 400}),
        json!({"x": 1}),
    ] {
        let (s, _) = app.call(Method::PUT, path, &app.admin, Some(bad)).await;
        assert!(s.is_client_error(), "{s}");
    }
    let list = app
        .ok(Method::GET, "/api/source-watch", &app.reader, None)
        .await;
    assert_eq!(list["enabled"], false);
    assert_eq!(list["interval_days"], 14);
    assert!(list["items"].as_array().unwrap().is_empty());
    let (s, _) = app
        .raw(
            Request::get("/api/source-watch")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Mutations: anonymous 401, readers 403, cookies without the CSRF
    // header 403.
    let cookie = app.session(app.admin_id);
    for p in [
        "/api/documents/1/source/check",
        "/api/documents/1/source/dismiss",
        "/api/documents/1/source/import",
    ] {
        let (s, _) = app
            .raw(
                Request::post(p)
                    .header(CSRF_HEADER, "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{p}");
        let (s, _) = app.call(Method::POST, p, &app.reader, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{p}");
        let (s, _) = app
            .raw(
                Request::post(p)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "no CSRF {p}");
        // With the header the request gets through to the handler.
        let (s, _) = app
            .raw(
                Request::post(p)
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert!(
            s == StatusCode::NOT_FOUND || s == StatusCode::FORBIDDEN,
            "{p}: {s}"
        );
    }
    let (s, _) = app
        .raw(
            Request::put(path)
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"interval_days": 5}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "no CSRF");
    let _ = app.editor_id;
}

impl App {
    async fn upload(&self, name: &str, bytes: &[u8]) -> i64 {
        let boundary = "----manualhive-p2-11-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: application/pdf\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/documents")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.editor))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let (s, v) = self.raw(req).await;
        assert!(s.is_success(), "{s} {v}");
        v["documents"][0]["id"].as_i64().unwrap()
    }

    fn link_rot_hook(&self) {
        let conn = self.db.connect().unwrap();
        notify::create(
            &conn,
            &NewChannel {
                name: "Hook".into(),
                kind: Kind::Webhook,
                enabled: true,
                config: json!({"url": "http://127.0.0.1:9/hook"})
                    .as_object()
                    .unwrap()
                    .clone(),
                secret: Some("s3cret-hook".into()),
                events: Some(vec!["link_rot".into()]),
            },
            None,
        )
        .unwrap();
    }

    async fn check_now(&self, id: i64) -> Value {
        self.ok(
            Method::POST,
            &format!("/api/documents/{id}/source/check"),
            &self.editor,
            None,
        )
        .await
    }

    fn stored_check(&self, id: i64) -> manualhive_db::source_watch::Check {
        let conn = self.db.connect().unwrap();
        manualhive_db::source_watch::get(&conn, id)
            .unwrap()
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_check_without_baseline_adopts_the_source_silently() {
    let app = app();
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true, "features": {"link_check": true}}))
        .await;
    app.link_rot_hook();
    // An upload whose source address an editor typed in: the file there
    // differs from ours (other bytes, other size), but nothing says it
    // changed since.
    let up = app
        .upload(
            "mine.pdf",
            &manual_pdf("my own scan, much longer text than the source has"),
        )
        .await;
    let mut meta = app.doc(up).await;
    meta["source_url"] = json!(format!("http://{web}/files/hand.pdf"));
    app.ok(
        Method::PUT,
        &format!("/api/documents/{up}"),
        &app.editor,
        Some(meta),
    )
    .await;
    let v = app.check_now(up).await;
    assert_eq!(v["last_outcome"], "unchanged", "{v}");
    assert_eq!(v["finding"], Value::Null);
    assert!(
        v["message"].as_str().unwrap().contains("First check"),
        "{v}"
    );
    assert_eq!(v["etag"], "\"hand-1\"", "the source's validators: {v}");
    // From then on: conditional, 304.
    let v = app.check_now(up).await;
    assert_eq!(v["last_outcome"], "unchanged", "{v}");
    let heads: Vec<Seen> = fake_state
        .lock()
        .unwrap()
        .watch()
        .into_iter()
        .filter(|s| s.path == "/files/hand.pdf")
        .collect();
    assert_eq!(heads.len(), 2);
    assert_eq!(heads[0].if_none_match, None);
    assert_eq!(heads[1].if_none_match.as_deref(), Some("\"hand-1\""));

    // A source without validators whose HEAD says `Content-Length: 0`: the
    // import's size stays the baseline; 0 is not a size.
    let zero = app
        .import(&format!("http://{web}/files/zero.pdf"), None)
        .await;
    let size = app.stored_check(zero).baseline.size.unwrap();
    assert!(size > 0);
    for _ in 0..2 {
        let v = app.check_now(zero).await;
        assert_eq!(v["last_outcome"], "unchanged", "{v}");
        assert_eq!(v["finding"], Value::Null, "{v}");
        assert_eq!(v["size"], size, "{v}");
    }
    // Nothing to report.
    assert!(app.deliveries().is_empty(), "{:?}", app.deliveries());
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_requests_pause_the_host() {
    let app = app();
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let a = app
        .import(&format!("http://{web}/files/same.pdf"), None)
        .await;
    let b = app
        .import(&format!("http://{web}/files/gone.pdf"), None)
        .await;
    fake_state.lock().unwrap().limited = Some(600);
    app.outbound(json!({"features": {"link_check": true}}))
        .await;
    let now = manualhive_db::now_ms() + 8 * DAY_MS;
    let r = app.state.linkcheck.tick_at(now).await.unwrap();
    assert_eq!((r.checked, r.errors), (2, 2), "{r:?}");
    let seen = fake_state.lock().unwrap().watch();
    let files: Vec<&Seen> = seen.iter().filter(|s| s.path != "/robots.txt").collect();
    // One HEAD answered 429; no GET retry, and the other document waits
    // without a request.
    assert_eq!(files.len(), 1, "{seen:?}");
    assert_eq!(files[0].method, "HEAD");
    for id in [a, b] {
        let c = app.stored_check(id);
        assert_eq!(
            c.last_outcome,
            Some(manualhive_db::source_watch::Outcome::Error)
        );
        assert_eq!(c.finding, None);
        let wait = c.next_check - now;
        assert!(
            (550_000..=700_000).contains(&wait),
            "next check after Retry-After: {wait} ms"
        );
    }
    assert!(
        [a, b]
            .iter()
            .any(|id| app.stored_check(*id).message.unwrap().contains("429"))
    );
    // Check now while paused: an error without a request.
    let v = app.check_now(a).await;
    assert_eq!(v["last_outcome"], "error", "{v}");
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("asked not to be contacted"),
        "{v}"
    );
    assert_eq!(fake_state.lock().unwrap().watch().len(), seen.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_are_checked_hop_by_hop() {
    let app = app();
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let doc = app
        .import(&format!("http://{web}/files/moving.pdf"), None)
        .await;
    // The source now redirects to another host whose robots.txt does not
    // allow the watch there.
    fake_state.lock().unwrap().moved = true;
    app.outbound(json!({"features": {"link_check": true}}))
        .await;
    let v = app.check_now(doc).await;
    assert_eq!(v["last_outcome"], "skipped", "{v}");
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("robots.txt of localhost does not allow"),
        "{v}"
    );
    let seen = fake_state.lock().unwrap().watch();
    let hops: Vec<(String, String, String)> = seen
        .iter()
        .map(|s| {
            (
                s.method.clone(),
                s.host.split(':').next().unwrap().to_owned(),
                s.path.clone(),
            )
        })
        .collect();
    assert_eq!(
        hops,
        vec![
            ("GET".into(), "127.0.0.1".into(), "/robots.txt".into()),
            (
                "HEAD".into(),
                "127.0.0.1".into(),
                "/files/moving.pdf".into()
            ),
            ("GET".into(), "localhost".into(), "/robots.txt".into()),
        ],
        "the redirect target itself is never asked"
    );
    // Same host: the gap holds between the hops.
    assert!(seen[1].at.duration_since(seen[0].at) >= GAP - Duration::from_millis(40));
    let conn = app.db.connect().unwrap();
    let rows = manualhive_db::outbound::list(&conn, 100, None, Some("link_check")).unwrap();
    assert_eq!(rows.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn check_now_queue_is_capped_per_host() {
    let app = Arc::new(app());
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let mut docs = Vec::new();
    for n in ["q1.pdf", "q2.pdf", "q3.pdf", "q4.pdf"] {
        docs.push(app.import(&format!("http://{web}/files/{n}"), None).await);
    }
    app.outbound(json!({"features": {"link_check": true}}))
        .await;
    let call = |id: i64| {
        let app = app.clone();
        tokio::spawn(async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri(format!("/api/documents/{id}/source/check"))
                .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
                .body(Body::empty())
                .unwrap();
            let res = app.router.clone().oneshot(req).await.unwrap();
            let status = res.status();
            let retry = res.headers().get(header::RETRY_AFTER).cloned();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, retry, v)
        })
    };
    // Abandoned calls (the client went away) leave the queue.
    for id in &docs[..2] {
        let t = call(*id);
        tokio::time::sleep(Duration::from_millis(10)).await;
        t.abort();
        let _ = t.await;
    }
    let mut tasks = Vec::new();
    for id in &docs {
        tasks.push(call(*id));
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let mut ok = 0;
    let mut refused = 0;
    for t in tasks {
        let (s, retry, v) = t.await.unwrap();
        if s == StatusCode::OK {
            ok += 1;
        } else {
            assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");
            assert_eq!(v["error"], "check_queued");
            assert!(retry.is_some());
            refused += 1;
        }
    }
    assert_eq!(
        (ok, refused),
        (
            manualhive_server::linkcheck::MAX_QUEUED,
            docs.len() - manualhive_server::linkcheck::MAX_QUEUED
        )
    );
    // Room again once they are done.
    let v = app.check_now(docs[3]).await;
    assert_eq!(v["last_outcome"], "unchanged", "{v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn importing_content_of_another_document_links_nothing() {
    let app = app();
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let old = app
        .import(&format!("http://{web}/files/changing.pdf"), None)
        .await;
    // Revision 2 is in the library already, from another address.
    fake_state.lock().unwrap().version = 2;
    let other = app
        .import(&format!("http://{web}/files/copy/changing.pdf"), None)
        .await;
    assert_ne!(old, other);
    let (s, v) = app
        .call(
            Method::POST,
            &format!("/api/documents/{old}/source/import"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "same_content");
    assert_eq!(v["document_id"], other);
    let o = app.doc(old).await;
    assert_eq!(o["newer_version_id"], Value::Null, "{o}");
    let d = app.doc(other).await;
    assert_eq!(d["previous_version_id"], Value::Null, "{d}");
    assert_eq!(d["newer_version_id"], Value::Null);
}

/// A redirect hop to a private address is refused when private
/// imports are off, even though the first hop was allowed. The test's
/// address policy treats 127.0.0.1 (the fake server) as public; every
/// other address goes through the real rules.
#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_to_a_private_address_is_refused() {
    fn policy(ip: std::net::IpAddr, allow_private: bool) -> Result<(), &'static str> {
        if ip == std::net::IpAddr::from([127, 0, 0, 1]) {
            return Ok(());
        }
        manualhive_server::fetch::check_ip(ip, allow_private)
    }
    let mut app = app();
    app.state.linkcheck = Watcher::with_options(
        app.db.clone(),
        app.state.notifier.clone(),
        policy,
        GAP,
        Duration::from_secs(5),
    );
    app.router = router(app.state.clone());
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let doc = app
        .import(&format!("http://{web}/files/moving.pdf"), None)
        .await;
    fake_state.lock().unwrap().moved_private = true;
    app.outbound(json!({"allow_private_network_imports": false, "features": {"link_check": true}}))
        .await;
    let v = app.check_now(doc).await;
    assert_eq!(v["last_outcome"], "skipped", "{v}");
    let message = v["message"].as_str().unwrap();
    assert!(message.contains("127.0.0.2"), "{v}");
    assert!(
        message.contains("loopback") || message.contains("private"),
        "{v}"
    );
    let seen = fake_state.lock().unwrap().watch();
    let hops: Vec<(String, String)> = seen
        .iter()
        .map(|s| (s.method.clone(), s.path.clone()))
        .collect();
    assert_eq!(
        hops,
        vec![
            ("GET".into(), "/robots.txt".into()),
            ("HEAD".into(), "/files/moving.pdf".into()),
        ],
        "nothing is sent to the private address"
    );
    // With the setting on, the same hop is allowed (and fails to connect
    // or is answered; either way it is no longer refused by policy).
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let v = app.check_now(doc).await;
    let message = v["message"].as_str().unwrap_or("");
    assert!(!message.contains("loopback"), "{v}");
}

/// A robots.txt answering 429 means "do not crawl" (not "no
/// rules"), pauses the host, and a paused host's robots.txt is not asked
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn robots_txt_429_disallows_and_pauses_the_host() {
    let app = app();
    let fake_state = shared();
    let web = fake(fake_state.clone()).await;
    app.outbound(json!({"allow_private_network_imports": true}))
        .await;
    let doc = app
        .import(&format!("http://{web}/files/same.pdf"), None)
        .await;
    fake_state.lock().unwrap().robots_limited = true;
    app.outbound(json!({"features": {"link_check": true}}))
        .await;
    let v = app.check_now(doc).await;
    assert_eq!(v["last_outcome"], "skipped", "{v}");
    assert!(v["message"].as_str().unwrap().contains("429"), "{v}");
    let seen = fake_state.lock().unwrap().watch();
    assert_eq!(seen.len(), 1, "only robots.txt was asked: {seen:?}");
    assert_eq!(seen[0].path, "/robots.txt");
    // While paused, nothing is sent (robots.txt included).
    let v = app.check_now(doc).await;
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("asked not to be contacted"),
        "{v}"
    );
    assert_eq!(fake_state.lock().unwrap().watch().len(), 1);
}
