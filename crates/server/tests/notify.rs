//! Notifications and webhooks against the real router, a real SQLite
//! file and local fake servers (never the internet): an SMTP listener, an
//! HTTP server for ntfy/Gotify/Apprise/webhook/Home Assistant, a failing
//! and an unreachable channel; the scheduler's tick with a test clock;
//! roles, CSRF, write-only secrets, opt-ins, "Send test" and the ledger.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocStatus, DocType, Role};
use manualhive_db::Database;
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::notify::{self, LinkRotFinding};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::notify::send::{SIGNATURE_HEADER, signature};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tower::ServiceExt;

mod common;

const HOOK_SECRET: &str = "a-webhook-signing-secret-0123";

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
    let state = AppState::new(config, db.clone()).unwrap();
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

enum As<'a> {
    Anonymous,
    Bearer(&'a str),
    Cookie(&'a str, bool),
}

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        req = match who {
            As::Anonymous => req.header(CSRF_HEADER, "1"),
            As::Bearer(t) => req.header(header::AUTHORIZATION, format!("Bearer {t}")),
            As::Cookie(c, csrf) => {
                let r = req.header(header::COOKIE, c);
                if csrf { r.header(CSRF_HEADER, "1") } else { r }
            }
        };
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
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
        };
        (status, json)
    }

    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.send(method, path, As::Bearer(&self.admin), body).await
    }

    async fn channel(&self, body: Value) -> i64 {
        let (s, v) = self
            .admin(Method::POST, "/api/notify/channels", Some(body))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v["id"].as_i64().unwrap()
    }

    fn session(&self, user_id: i64) -> String {
        let conn = self.db.connect().unwrap();
        let secret = format!("a-session-secret-for-p2-5-{user_id}");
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

    /// A device whose warranty ends `days` from `today`, with a monthly
    /// task due on `due` (assigned to `assignee`).
    fn device_with_task(&self, name: &str, due: &str, assignee: Option<i64>) -> i64 {
        let conn = self.db.connect().unwrap();
        let dev = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: name.into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        conn.execute(
            "INSERT INTO maintenance_tasks (device_id, title, every, unit, next_due, assignee_id)
             VALUES (?1, 'Descale', 3, 'month', ?2, ?3)",
            manualhive_db::rusqlite::params![dev, due, assignee],
        )
        .unwrap();
        dev
    }

    fn ledger(&self) -> Vec<manualhive_db::outbound::OutboundRequest> {
        let conn = self.db.connect().unwrap();
        manualhive_db::outbound::list(&conn, 500, None, Some("notifications")).unwrap()
    }

    fn deliveries(&self) -> Vec<notify::Delivery> {
        let conn = self.db.connect().unwrap();
        notify::recent(&conn, 500, None).unwrap()
    }
}

// ------------------------------------------------------------- fakes --

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// An HTTP server that records every request; paths starting with
/// `/fail` answer 500.
async fn fake_http() -> (SocketAddr, Log) {
    let log: Log = Arc::default();
    let l2 = log.clone();
    let app = Router::new().fallback(move |req: Request<Body>| {
        let log = l2.clone();
        async move {
            let path = req.uri().path().to_owned();
            let headers = req.headers().clone();
            let body = req.into_body().collect().await.unwrap().to_bytes().to_vec();
            let fail = path.starts_with("/fail");
            log.lock().unwrap().push(Seen {
                path,
                headers,
                body,
            });
            if fail {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::OK
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, log)
}

/// One received mail: envelope recipient and DATA.
#[derive(Debug, Clone)]
struct Mail {
    rcpt: Vec<String>,
    data: String,
}

/// A minimal SMTP server (no TLS) that accepts every message.
async fn fake_smtp() -> (SocketAddr, Arc<Mutex<Vec<Mail>>>) {
    let mails: Arc<Mutex<Vec<Mail>>> = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let m2 = mails.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let mails = m2.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut r = BufReader::new(r);
                w.write_all(b"220 fake.test ESMTP\r\n").await.unwrap();
                let mut rcpt = Vec::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let cmd = line.trim_end().to_ascii_uppercase();
                    let reply: &[u8] = if cmd.starts_with("EHLO") {
                        b"250-fake.test\r\n250 8BITMIME\r\n"
                    } else if cmd.starts_with("RCPT TO:") {
                        rcpt.push(line.trim_end()[8..].to_owned());
                        b"250 OK\r\n"
                    } else if cmd.starts_with("DATA") {
                        w.write_all(b"354 go ahead\r\n").await.unwrap();
                        let mut data = String::new();
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).await.unwrap();
                            if l == ".\r\n" {
                                break;
                            }
                            data.push_str(&l);
                        }
                        mails.lock().unwrap().push(Mail {
                            rcpt: std::mem::take(&mut rcpt),
                            data,
                        });
                        b"250 queued\r\n"
                    } else if cmd.starts_with("QUIT") {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        b"250 OK\r\n"
                    };
                    w.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (addr, mails)
}

/// A port nothing listens on.
async fn dead_port() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    l.local_addr().unwrap().port()
}

fn header_str<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

// ------------------------------------------------------------- tests --

#[tokio::test]
async fn reminders_reach_every_channel_kind_once_with_valid_signatures() {
    let app = app();
    let (http, seen) = fake_http().await;
    let (smtp, mails) = fake_smtp().await;
    let base = format!("http://{http}");
    let mail = app
        .channel(json!({
            "name": "Mail", "kind": "email",
            "config": {"host": "127.0.0.1", "port": smtp.port(), "tls": "none",
                       "from": "Manual Hive <hive@home.example>"}
        }))
        .await;
    let ntfy = app
        .channel(json!({"name": "ntfy", "kind": "ntfy", "secret": "tk_ntfy",
                        "config": {"url": format!("{base}/ntfy"), "topic": "house"}}))
        .await;
    let gotify = app
        .channel(
            json!({"name": "Gotify", "kind": "gotify", "secret": "gotify-app-token",
                        "config": {"url": format!("{base}/gotify")}}),
        )
        .await;
    let apprise = app
        .channel(json!({"name": "Apprise", "kind": "apprise",
                        "config": {"url": format!("{base}/apprise/notify/hive"), "tag": "home"}}))
        .await;
    app.channel(
        json!({"name": "Hook", "kind": "webhook", "secret": HOOK_SECRET,
                       "config": {"url": format!("{base}/hook?token=q")},
                       "events": ["reminder", "warranty"]}),
    )
    .await;
    app.channel(
        json!({"name": "HA", "kind": "homeassistant", "secret": "mh_reminders",
                       "config": {"url": format!("{base}/ha")}, "events": ["reminder"]}),
    )
    .await;
    // Opt-ins: the editor by e-mail and on ntfy; the admin on Gotify and Apprise.
    let ed = |m: Method, p: String, b: Option<Value>| {
        let app = &app;
        async move { app.send(m, &p, As::Bearer(&app.editor), b).await }
    };
    let (s, v) = ed(
        Method::PUT,
        format!("/api/notify/me/{mail}"),
        Some(json!({"address": "edda@home.example"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["subscribed"], true);
    assert_eq!(
        ed(Method::PUT, format!("/api/notify/me/{ntfy}"), None)
            .await
            .0,
        StatusCode::OK
    );
    for c in [gotify, apprise] {
        let (s, _) = app
            .admin(Method::PUT, &format!("/api/notify/me/{c}"), Some(json!({})))
            .await;
        assert_eq!(s, StatusCode::OK);
    }

    let today = "2027-03-01";
    let dev = app.device_with_task("Coffee machine", today, None);
    let now = manualhive_db::now_ms();
    let r = app.state.notifier.tick_at(now, today).await.unwrap();
    assert_eq!((r.queued, r.sent, r.failed), (6, 6, 0), "{r:?}");

    // SMTP: one mail to the editor's address.
    let got = mails.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].rcpt, ["<edda@home.example>"]);
    assert!(
        got[0].data.contains("Subject: Coffee machine: Descale"),
        "{}",
        got[0].data
    );
    assert!(
        got[0]
            .data
            .contains("Descale =E2=80=93 due today (2027-03-01)."),
        "{}",
        got[0].data
    );

    let seen = seen.lock().unwrap().clone();
    let by = |p: &str| {
        seen.iter()
            .filter(|s| s.path.starts_with(p))
            .cloned()
            .collect::<Vec<_>>()
    };
    let n = by("/ntfy");
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].json()["topic"], "house");
    assert_eq!(n[0].json()["title"], "Coffee machine: Descale");
    assert_eq!(header_str(&n[0].headers, "authorization"), "Bearer tk_ntfy");
    let g = by("/gotify");
    assert_eq!(g[0].path, "/gotify/message");
    assert_eq!(
        header_str(&g[0].headers, "x-gotify-key"),
        "gotify-app-token"
    );
    assert_eq!(g[0].json()["message"], "Descale – due today (2027-03-01).");
    let a = by("/apprise");
    assert_eq!(a[0].path, "/apprise/notify/hive");
    assert_eq!(a[0].json()["tag"], "home");
    // Webhook: signed with HMAC-SHA256 over the exact body.
    let h = by("/hook");
    assert_eq!(h.len(), 1);
    assert_eq!(
        header_str(&h[0].headers, SIGNATURE_HEADER),
        signature(HOOK_SECRET, &h[0].body)
    );
    assert_ne!(
        header_str(&h[0].headers, SIGNATURE_HEADER),
        signature("another-secret-entirely", &h[0].body)
    );
    assert_eq!(
        header_str(&h[0].headers, "x-manualhive-event"),
        "reminder.due"
    );
    let body = h[0].json();
    assert_eq!(body["event"], "reminder.due");
    assert_eq!(body["data"]["device"]["id"], dev);
    assert_eq!(body["data"]["task"]["days_left"], 0);
    let ha = by("/ha");
    assert_eq!(ha[0].path, "/ha/api/webhook/mh_reminders");
    assert_eq!(ha[0].json()["event"], "reminder.due");

    // Every send is in the ledger; no secret or query string in it.
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 6);
    assert!(ledger.iter().all(|e| e.error.is_none()), "{ledger:#?}");
    let urls: Vec<String> = ledger.iter().filter_map(|e| e.url.clone()).collect();
    assert!(
        urls.iter()
            .any(|u| u == &format!("smtp://127.0.0.1:{}", smtp.port()))
    );
    assert!(
        urls.iter().any(|u| u.ends_with("/ha/api/webhook/…")),
        "{urls:?}"
    );
    assert!(
        urls.iter()
            .all(|u| !u.contains("mh_reminders") && !u.contains("token"))
    );
    assert!(ledger.iter().any(|e| e.method == "SMTP"));

    // A restart between ticks (a fresh scheduler on the same database) and
    // the next tick send nothing again.
    let restarted = manualhive_server::notify::Notifier::new(app.db.clone());
    let r = restarted.tick_at(now + 60_000, today).await.unwrap();
    assert_eq!((r.queued, r.sent), (0, 0));
    let r = app
        .state
        .notifier
        .tick_at(now + 120_000, today)
        .await
        .unwrap();
    assert_eq!((r.queued, r.sent), (0, 0));
    assert_eq!(mails.lock().unwrap().len(), 1);
    assert_eq!(app.ledger().len(), 6);
    // The next day it is overdue: one more round, once.
    let r = restarted
        .tick_at(now + 180_000, "2027-03-02")
        .await
        .unwrap();
    assert_eq!((r.queued, r.sent), (6, 6));
    let r = restarted
        .tick_at(now + 240_000, "2027-03-02")
        .await
        .unwrap();
    assert_eq!((r.queued, r.sent), (0, 0));
}

#[tokio::test]
async fn a_failing_channel_is_retried_with_backoff_and_does_not_block_others() {
    let app = app();
    let (http, seen) = fake_http().await;
    let dead = dead_port().await;
    let ok = app
        .channel(
            json!({"name": "OK", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://{http}/ok")}}),
        )
        .await;
    let failing = app
        .channel(
            json!({"name": "Broken", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://{http}/fail")}}),
        )
        .await;
    let gone = app
        .channel(
            json!({"name": "Gone", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://127.0.0.1:{dead}/x")}}),
        )
        .await;
    {
        let conn = app.db.connect().unwrap();
        let e = notify::Event::link_rot(
            1,
            "Oven manual",
            "https://example.com/oven.pdf",
            LinkRotFinding::Removed,
            "2027-01-01",
        );
        assert_eq!(notify::enqueue(&conn, &e).unwrap(), 3);
    }
    let t0 = manualhive_db::now_ms() + 1000;
    let r = app.state.notifier.tick_at(t0, "2027-01-01").await.unwrap();
    assert_eq!((r.sent, r.failed), (1, 2), "{r:?}");
    let rows = app.deliveries();
    let row = |c: i64| rows.iter().find(|d| d.channel_id == c).unwrap().clone();
    assert_eq!(row(ok).status, notify::DeliveryStatus::Sent);
    for c in [failing, gone] {
        let d = row(c);
        assert_eq!(d.status, notify::DeliveryStatus::Pending);
        assert_eq!(d.attempts, 1);
        assert_eq!(d.next_attempt_at, t0 + notify::BACKOFF_MS[0]);
        assert!(d.last_error.is_some());
    }
    assert_eq!(
        row(failing).last_error.as_deref(),
        Some("the server answered 500 Internal Server Error")
    );
    // Before the backoff: nothing is retried.
    let r = app
        .state
        .notifier
        .tick_at(t0 + 30_000, "2027-01-01")
        .await
        .unwrap();
    assert_eq!((r.sent, r.failed), (0, 0));
    // After it: both retried, the OK channel's message not again.
    let r = app
        .state
        .notifier
        .tick_at(t0 + 61_000, "2027-01-01")
        .await
        .unwrap();
    assert_eq!((r.sent, r.failed), (0, 2));
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == "/ok")
            .count(),
        1
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == "/fail")
            .count(),
        2
    );
    let d = app
        .deliveries()
        .into_iter()
        .find(|d| d.channel_id == failing)
        .unwrap();
    assert_eq!(d.attempts, 2);
    assert_eq!(d.next_attempt_at, t0 + 61_000 + notify::BACKOFF_MS[1]);
    // Every attempt is in the ledger, failures with their error.
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 5);
    assert_eq!(ledger.iter().filter(|e| e.error.is_some()).count(), 4);
    // The channel list shows the last error.
    let (_, list) = app.admin(Method::GET, "/api/notify/channels", None).await;
    let broken = list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == failing)
        .unwrap();
    assert!(broken["last_error"].as_str().unwrap().contains("500"));
}

#[tokio::test]
async fn webhooks_fire_on_document_imported_processed_and_failed() {
    let app = app();
    let (http, seen) = fake_http().await;
    let hook = app
        .channel(
            json!({"name": "Docs", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://{http}/docs")},
                        "events": ["document.imported", "document.processed", "document.failed"]}),
        )
        .await;
    // Through the real upload endpoint.
    let boundary = "XBOUNDARYX";
    let pdf = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"oven.pdf\"\r\n\
             Content-Type: application/pdf\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(pdf);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/documents")
        .header(header::AUTHORIZATION, format!("Bearer {}", app.editor))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let v: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let doc = v["documents"][0]["id"].as_i64().unwrap();
    {
        let conn = app.db.connect().unwrap();
        documents::set_status(&conn, doc, DocStatus::Processing, None).unwrap();
        documents::set_status(&conn, doc, DocStatus::Ready, None).unwrap();
        let (other, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: "b".repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: "broken.pdf".into(),
                title: None,
                doc_type: DocType::Manual,
                provenance: Provenance::default(),
            },
        )
        .unwrap();
        documents::set_status(&conn, other.id, DocStatus::Failed, Some("not a PDF")).unwrap();
    }
    let r = app
        .state
        .notifier
        .tick_at(manualhive_db::now_ms() + 1000, "2027-01-01")
        .await
        .unwrap();
    assert_eq!(r.sent, 4, "{r:?}");
    let seen = seen.lock().unwrap().clone();
    let events: Vec<(String, Value)> = seen
        .iter()
        .map(|s| {
            assert_eq!(
                header_str(&s.headers, SIGNATURE_HEADER),
                signature(HOOK_SECRET, &s.body)
            );
            let j = s.json();
            (
                j["event"].as_str().unwrap().to_owned(),
                j["data"]["document"].clone(),
            )
        })
        .collect();
    let names: Vec<&str> = events.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(
        names,
        [
            "document.imported",
            "document.processed",
            "document.imported",
            "document.failed"
        ]
    );
    assert_eq!(events[0].1["id"], doc);
    assert_eq!(events[0].1["filename"], "oven.pdf");
    assert_eq!(events[3].1["error"], "not a PDF");
    assert!(app.deliveries().iter().all(|d| d.channel_id == hook));
}

#[tokio::test]
async fn channel_api_is_admin_only_and_secrets_are_write_only() {
    let app = app();
    let (http, seen) = fake_http().await;
    let body = json!({"name": "Hook", "kind": "webhook", "secret": HOOK_SECRET,
                      "config": {"url": format!("http://{http}/hook")}});
    // Readers, editors, anonymous and cookie sessions without CSRF: refused.
    let cookie = app.session(app.admin_id);
    let writes = [
        (
            Method::POST,
            "/api/notify/channels".to_owned(),
            Some(body.clone()),
        ),
        (
            Method::PATCH,
            "/api/notify/channels/1".to_owned(),
            Some(json!({"name": "X"})),
        ),
        (Method::DELETE, "/api/notify/channels/1".to_owned(), None),
        (Method::POST, "/api/notify/channels/1/test".to_owned(), None),
    ];
    for (m, p, b) in &writes {
        for t in [&app.reader, &app.editor] {
            let (s, _) = app.send(m.clone(), p, As::Bearer(t), b.clone()).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}");
        }
        let (s, _) = app.send(m.clone(), p, As::Anonymous, b.clone()).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {p}");
        let (s, _) = app
            .send(m.clone(), p, As::Cookie(&cookie, false), b.clone())
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "no CSRF {m} {p}");
    }
    for p in ["/api/notify/channels", "/api/notify/deliveries"] {
        let (s, _) = app
            .send(Method::GET, p, As::Bearer(&app.editor), None)
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{p}");
    }

    // Created with a cookie session and CSRF header.
    let (s, c) = app
        .send(
            Method::POST,
            "/api/notify/channels",
            As::Cookie(&cookie, true),
            Some(body),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let id = c["id"].as_i64().unwrap();
    assert_eq!(c["secret_set"], true);
    assert_eq!(c["events"].as_array().unwrap().len(), 7);
    let (_, list) = app.admin(Method::GET, "/api/notify/channels", None).await;
    let text = list.to_string();
    assert!(!text.contains(HOOK_SECRET), "{text}");
    assert!(list[0].get("secret").is_none());
    assert_eq!(list[0]["secret_set"], true);

    // Validation: missing/short secrets, bad addresses, unknown settings.
    for bad in [
        json!({"name": "H", "kind": "webhook", "config": {"url": "http://x.example/"}}),
        json!({"name": "H", "kind": "webhook", "secret": "short", "config": {"url": "http://x.example/"}}),
        json!({"name": "H", "kind": "webhook", "secret": HOOK_SECRET, "config": {"url": "file:///etc/passwd"}}),
        json!({"name": "G", "kind": "gotify", "config": {"url": "http://x.example/"}}),
        json!({"name": "N", "kind": "ntfy", "config": {"url": "http://x.example/", "topic": "a/b"}}),
        json!({"name": "M", "kind": "email", "config": {"host": "smtp.example", "from": "x"}}),
        json!({"name": "M", "kind": "email", "events": ["document.imported"],
               "config": {"host": "smtp.example", "from": "a@b.example"}}),
        json!({"name": "W", "kind": "webhook", "secret": HOOK_SECRET,
               "config": {"url": "http://x.example/", "verify": false}}),
        json!({"name": "W", "kind": "carrier-pigeon", "config": {}}),
    ] {
        let (s, v) = app
            .admin(Method::POST, "/api/notify/channels", Some(bad.clone()))
            .await;
        assert!(
            s == StatusCode::BAD_REQUEST || s == StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {s} {v}"
        );
    }

    // PATCH: a missing secret keeps it; null cannot clear a required one.
    let path = format!("/api/notify/channels/{id}");
    let (s, v) = app
        .admin(
            Method::PATCH,
            &path,
            Some(json!({"name": "Renamed", "enabled": false})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["secret_set"], true);
    assert_eq!(v["enabled"], false);
    let (s, _) = app
        .admin(Method::PATCH, &path, Some(json!({"secret": null})))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = app
        .admin(
            Method::PATCH,
            &path,
            Some(json!({"secret": "a-brand-new-signing-secret", "enabled": true})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // Send test: signed with the new secret, logged under the admin.
    let (s, v) = app.admin(Method::POST, &format!("{path}/test"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, json!({"ok": true, "error": null}));
    let got = seen.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].json()["event"], "test");
    assert_eq!(
        header_str(&got[0].headers, SIGNATURE_HEADER),
        signature("a-brand-new-signing-secret", &got[0].body)
    );
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].user_id, Some(app.admin_id));
    assert_eq!(ledger[0].method, "POST");
    assert_eq!(ledger[0].status, Some(200));
    // Visible through the ledger API too.
    let (_, page) = app
        .admin(Method::GET, "/api/outbound?feature=notifications", None)
        .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);

    // A failing test reports the error; it is logged as well.
    let (s, v) = app
        .admin(
            Method::PATCH,
            &path,
            Some(json!({"config": {"url": format!("http://{http}/fail")}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v) = app
        .admin(Method::POST, &format!("{path}/test"), Some(json!({})))
        .await;
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("500"), "{v}");
    assert_eq!(app.ledger().len(), 2);

    // Another server: the stored secret is not sent there unless typed
    // again.
    let elsewhere = json!({"config": {"url": "http://127.0.0.2:9/hook"}});
    let (s, v) = app
        .admin(Method::PATCH, &path, Some(elsewhere.clone()))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v.to_string().contains("secret again"), "{v}");
    let (_, c) = app.admin(Method::GET, "/api/notify/channels", None).await;
    assert!(c.to_string().contains("/fail"), "unchanged: {c}");
    let mut with_secret = elsewhere.clone();
    with_secret["secret"] = json!("another-signing-secret-42");
    let (s, v) = app.admin(Method::PATCH, &path, Some(with_secret)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // Back on the same server, another path: the secret may stay.
    let (s, v) = app
        .admin(
            Method::PATCH,
            &path,
            Some(json!({"config": {"url": "http://127.0.0.2:9/other"}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // Switched off: no test, no tick.
    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/settings/outbound",
            Some(json!({"features": {"notifications": false}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app.admin(Method::POST, &format!("{path}/test"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(app.ledger().len(), 2);

    let (s, _) = app.admin(Method::DELETE, &path, None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = app.admin(Method::DELETE, &path, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn users_opt_in_to_personal_channels_and_test_mail_is_delivered() {
    let app = app();
    let (smtp, mails) = fake_smtp().await;
    let mail = app
        .channel(json!({"name": "Mail", "kind": "email",
                        "config": {"host": "127.0.0.1", "port": smtp.port(), "tls": "none",
                                   "from": "hive@home.example"}}))
        .await;
    let hook = app
        .channel(
            json!({"name": "Hook", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": "http://127.0.0.1:9/x"}}),
        )
        .await;
    let off = app
        .channel(json!({"name": "Off", "kind": "ntfy", "enabled": false,
                        "config": {"url": "http://127.0.0.1:9", "topic": "t"}}))
        .await;
    // Readers manage their own opt-ins; only enabled personal channels show.
    let r = As::Bearer(&app.reader);
    let (s, v) = app.send(Method::GET, "/api/notify/me", r, None).await;
    assert_eq!(s, StatusCode::OK);
    let ids: Vec<i64> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["channel_id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [mail]);
    assert_eq!(v[0]["subscribed"], false);
    for (ch, body, want) in [
        (mail, None, StatusCode::BAD_REQUEST),
        (
            mail,
            Some(json!({"address": "not-an-address"})),
            StatusCode::BAD_REQUEST,
        ),
        (hook, None, StatusCode::NOT_FOUND),
        (off, None, StatusCode::NOT_FOUND),
        (
            mail,
            Some(json!({"address": "rd@home.example"})),
            StatusCode::OK,
        ),
    ] {
        let (s, v) = app
            .send(
                Method::PUT,
                &format!("/api/notify/me/{ch}"),
                As::Bearer(&app.reader),
                body,
            )
            .await;
        assert_eq!(s, want, "{ch}: {v}");
    }
    let (s, _) = app
        .send(Method::GET, "/api/notify/me", As::Anonymous, None)
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (_, v) = app
        .send(Method::GET, "/api/notify/me", As::Bearer(&app.reader), None)
        .await;
    assert_eq!(v[0]["subscribed"], true);
    assert_eq!(v[0]["address"], "rd@home.example");
    let (_, c) = app.admin(Method::GET, "/api/notify/channels", None).await;
    assert_eq!(
        c.as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == mail)
            .unwrap()["subscribers"],
        1
    );

    // An assigned task goes to its assignee when they opted in.
    app.send(
        Method::PUT,
        &format!("/api/notify/me/{mail}"),
        As::Bearer(&app.editor),
        Some(json!({"address": "ed@home.example"})),
    )
    .await;
    app.device_with_task("Boiler", "2027-05-01", Some(app.editor_id));
    let r = app
        .state
        .notifier
        .tick_at(manualhive_db::now_ms() + 1000, "2027-05-01")
        .await
        .unwrap();
    assert_eq!(r.sent, 1, "{r:?}");
    assert_eq!(mails.lock().unwrap()[0].rcpt, ["<ed@home.example>"]);

    // Test e-mail: to the admin's own address, else an explicit one.
    let (s, _) = app
        .admin(
            Method::POST,
            &format!("/api/notify/channels/{mail}/test"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = app
        .admin(
            Method::POST,
            &format!("/api/notify/channels/{mail}/test"),
            Some(json!({"to": "admin@home.example"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["ok"], true, "{v}");
    let got = mails.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].rcpt, ["<admin@home.example>"]);
    assert!(got[1].data.contains("Subject: Test from Manual Hive"));

    // Opting out stops it.
    let (s, _) = app
        .send(
            Method::DELETE,
            &format!("/api/notify/me/{mail}"),
            As::Bearer(&app.reader),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = app
        .send(Method::GET, "/api/notify/me", As::Bearer(&app.reader), None)
        .await;
    assert_eq!(v[0]["subscribed"], false);
}

#[tokio::test]
async fn warranty_reminders_go_out_at_60_14_and_1_days() {
    let app = app();
    let (http, seen) = fake_http().await;
    app.channel(
        json!({"name": "Hook", "kind": "webhook", "secret": HOOK_SECRET,
                       "config": {"url": format!("http://{http}/w")}, "events": ["warranty"]}),
    )
    .await;
    {
        let conn = app.db.connect().unwrap();
        devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &DeviceInput {
                name: "Fridge".into(),
                warranty_end: Some("2027-06-30".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let mut now = manualhive_db::now_ms();
    let mut sent = Vec::new();
    for month in [4, 5, 6] {
        for day in 1..=30 {
            let today = format!("2027-{month:02}-{day:02}");
            now += 1000;
            let r = app.state.notifier.tick_at(now, &today).await.unwrap();
            if r.sent > 0 {
                sent.push(today);
            }
        }
    }
    sent.sort();
    assert_eq!(sent, ["2027-05-01", "2027-06-16", "2027-06-29"]);
    let titles: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.json()["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        titles,
        [
            "Warranty ends in 60 days: Fridge",
            "Warranty ends in 14 days: Fridge",
            "Warranty ends tomorrow: Fridge",
        ]
    );
}

// ------------------------------------------------------- more cases --

/// A server that accepts connections and never answers.
async fn hung_server() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock);
        }
    });
    addr
}

fn link_rot(marker: &str) -> notify::Event {
    notify::Event::link_rot(
        1,
        "Oven manual",
        "https://example.com/oven.pdf",
        LinkRotFinding::Removed,
        marker,
    )
}

#[tokio::test]
async fn send_errors_never_reveal_webhook_ids_or_url_tokens() {
    let app = app();
    let dead = dead_port().await;
    let (http, _) = fake_http().await;
    const HA_ID: &str = "SuperSecretWebhookId4711";
    const TOKEN: &str = "QuerySecretToken0815";
    let ha = app
        .channel(
            json!({"name": "HA", "kind": "homeassistant", "secret": HA_ID,
                        "config": {"url": format!("http://127.0.0.1:{dead}/")}}),
        )
        .await;
    let hook = app
        .channel(
            json!({"name": "Hook", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://127.0.0.1:{dead}/hook?token={TOKEN}")}}),
        )
        .await;
    // A server that answers 500 to a query token: the status, not the URL.
    let fail = app
        .channel(json!({"name": "Fail", "kind": "apprise",
                        "config": {"url": format!("http://{http}/fail?token={TOKEN}"), "tag": "all"}}))
        .await;
    let leaks = |text: &str| text.contains(HA_ID) || text.contains(TOKEN);
    for id in [ha, hook, fail] {
        let (s, v) = app
            .admin(
                Method::POST,
                &format!("/api/notify/channels/{id}/test"),
                None,
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], false, "{v}");
        assert!(!v["error"].as_str().unwrap().is_empty());
        assert!(!leaks(&v.to_string()), "test answer leaks: {v}");
    }
    // Queued and failed by the scheduler (the Apprise channel is personal
    // and has no subscribers: only the two machine channels).
    {
        let conn = app.db.connect().unwrap();
        assert_eq!(notify::enqueue(&conn, &link_rot("m1")).unwrap(), 2);
    }
    let r = app
        .state
        .notifier
        .tick_at(manualhive_db::now_ms() + 1000, "2027-01-01")
        .await
        .unwrap();
    assert_eq!(r.failed, 2, "{r:?}");
    for d in app.deliveries() {
        let e = d.last_error.unwrap();
        assert!(!e.is_empty());
        assert!(!leaks(&e), "delivery error leaks: {e}");
    }
    for path in [
        "/api/notify/deliveries",
        "/api/outbound?feature=notifications",
    ] {
        let (s, v) = app.admin(Method::GET, path, None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!leaks(&v.to_string()), "{path} leaks: {v}");
    }
    // The channel list shows the admin's own address (a token typed into
    // it is the admin's choice, see SECURITY.md), but no secret and no
    // error text carrying one.
    let (_, list) = app.admin(Method::GET, "/api/notify/channels", None).await;
    for c in list.as_array().unwrap() {
        assert!(!c.to_string().contains(HA_ID), "{c}");
        let e = c["last_error"].as_str().unwrap_or("");
        assert!(!leaks(e), "channel error leaks: {e}");
    }
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 5);
    for e in &ledger {
        assert!(e.error.is_some());
        let row = format!("{:?} {:?}", e.url, e.error);
        assert!(!leaks(&row), "ledger leaks: {row}");
    }
}

#[tokio::test]
async fn a_channel_that_never_answers_does_not_hold_up_the_others() {
    let app = app();
    let hung = hung_server().await;
    let (http, seen) = fake_http().await;
    let notifier =
        manualhive_server::notify::Notifier::with_timeout(app.db.clone(), Duration::from_secs(2));
    let slow = app
        .channel(
            json!({"name": "Hung", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://{hung}/hook")}}),
        )
        .await;
    let fast = app
        .channel(
            json!({"name": "Fast", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://{http}/ok")}}),
        )
        .await;
    {
        let conn = app.db.connect().unwrap();
        for m in ["a", "b", "c"] {
            assert_eq!(notify::enqueue(&conn, &link_rot(m)).unwrap(), 2);
        }
    }
    let t0 = manualhive_db::now_ms() + 1000;
    let started = Instant::now();
    let tick = tokio::spawn({
        let n = notifier.clone();
        async move { n.tick_at(t0, "2027-01-01").await }
    });
    // The fast channel's messages arrive while the other one hangs.
    while seen.lock().unwrap().len() < 3 {
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "the fast channel waited for the hung one"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let r = tick.await.unwrap().unwrap();
    // One timeout for the hung channel, not three.
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert_eq!((r.sent, r.failed, r.deferred), (3, 1, 2), "{r:?}");
    let rows: Vec<notify::Delivery> = app
        .deliveries()
        .into_iter()
        .filter(|d| d.channel_id == slow)
        .collect();
    let mut attempts: Vec<i64> = rows.iter().map(|d| d.attempts).collect();
    attempts.sort_unstable();
    assert_eq!(attempts, [0, 0, 1]);
    for d in &rows {
        assert_eq!(d.status, notify::DeliveryStatus::Pending);
        assert_eq!(d.next_attempt_at, t0 + notify::BACKOFF_MS[0]);
        if d.attempts == 1 {
            assert!(
                d.last_error.as_deref().unwrap().contains("no answer"),
                "{d:?}"
            );
        }
    }
    assert!(
        app.deliveries()
            .iter()
            .filter(|d| d.channel_id == fast)
            .all(|d| d.status == notify::DeliveryStatus::Sent)
    );
    // A new event right after: the hung channel is known to be down, so
    // the next tick does not wait for it and the fast channel gets the
    // message at once.
    {
        let conn = app.db.connect().unwrap();
        assert_eq!(notify::enqueue(&conn, &link_rot("d")).unwrap(), 2);
    }
    let started = Instant::now();
    let r = notifier.tick_at(t0 + 1000, "2027-01-01").await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the tick waited for the hung channel: {:?}",
        started.elapsed()
    );
    assert_eq!((r.sent, r.failed, r.deferred), (1, 0, 1), "{r:?}");
    assert_eq!(seen.lock().unwrap().len(), 4);
    let new_slow = app
        .deliveries()
        .into_iter()
        .filter(|d| d.channel_id == slow && d.attempts == 0)
        .map(|d| d.next_attempt_at)
        .collect::<Vec<_>>();
    assert_eq!(new_slow, [t0 + notify::BACKOFF_MS[0]; 3]);
    // A minute later: again one timeout, the rest deferred; never more.
    let r = notifier
        .tick_at(t0 + notify::BACKOFF_MS[0], "2027-01-01")
        .await
        .unwrap();
    assert_eq!((r.sent, r.failed, r.deferred), (0, 1, 3), "{r:?}");
    // Then the first one backs off for 5 minutes and another is tried.
    let r = notifier
        .tick_at(t0 + 2 * notify::BACKOFF_MS[0], "2027-01-01")
        .await
        .unwrap();
    assert_eq!((r.sent, r.failed, r.deferred), (0, 1, 2), "{r:?}");
}

#[tokio::test]
async fn switching_notifications_back_on_does_not_send_a_stale_backlog() {
    let app = app();
    let (http, seen) = fake_http().await;
    let hook = app
        .channel(
            json!({"name": "Hook", "kind": "webhook", "secret": HOOK_SECRET,
                        "config": {"url": format!("http://{http}/hook")}}),
        )
        .await;
    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/settings/outbound",
            Some(json!({"features": {"notifications": false}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let now = manualhive_db::now_ms();
    let day = 24 * 3_600_000;
    {
        // While off, an import was queued two days ago, one just now; an
        // old sent message is past its keep time.
        let conn = app.db.connect().unwrap();
        for (key, event, status, age) in [
            ("old", "document.imported", "pending", 2 * day),
            ("new", "document.imported", "pending", 60_000),
            ("kept", "reminder.due", "sent", notify::KEEP_MS + day),
        ] {
            conn.execute(
                "INSERT INTO notify_deliveries
                     (channel_id, event, dedupe_key, title, body, payload, status, created_at)
                 VALUES (?1, ?2, ?3, 't', 'b', '{}', ?4, ?5)",
                manualhive_db::rusqlite::params![hook, event, key, status, now - age],
            )
            .unwrap();
        }
    }
    let r = app.state.notifier.tick_at(now, "2027-01-01").await.unwrap();
    assert_eq!(r, Default::default());
    let rows = app.deliveries();
    assert_eq!(rows.len(), 2, "pruned while off: {rows:?}");
    let old = rows.iter().find(|d| d.created_at == now - 2 * day).unwrap();
    assert_eq!(old.status, notify::DeliveryStatus::Failed);
    assert!(old.last_error.as_deref().unwrap().starts_with("expired"));
    assert!(seen.lock().unwrap().is_empty());

    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/settings/outbound",
            Some(json!({"features": {"notifications": true}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let r = app
        .state
        .notifier
        .tick_at(now + 1000, "2027-01-01")
        .await
        .unwrap();
    assert_eq!((r.sent, r.failed), (1, 0), "{r:?}");
    assert_eq!(seen.lock().unwrap().len(), 1, "only the fresh import");
}

#[tokio::test]
async fn channels_never_reach_cloud_metadata_addresses() {
    let app = app();
    let mut ids = Vec::new();
    for url in [
        "http://169.254.169.254/hook",
        "http://[::ffff:169.254.169.254]/hook",
        "http://[::ffff:a9fe:a9fe]:8080/hook",
    ] {
        ids.push((
            app.channel(
                json!({"name": url, "kind": "webhook", "secret": HOOK_SECRET,
                               "config": {"url": url}}),
            )
            .await,
            None,
        ));
    }
    for host in ["169.254.169.254", "::ffff:169.254.169.254"] {
        ids.push((
            app.channel(json!({"name": host, "kind": "email",
                               "config": {"host": host, "port": 25, "tls": "none",
                                          "from": "hive@example.com"}}))
                .await,
            Some(json!({"to": "me@example.com"})),
        ));
    }
    for (id, body) in ids {
        let (s, v) = app
            .admin(
                Method::POST,
                &format!("/api/notify/channels/{id}/test"),
                body,
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], false, "{v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("cloud metadata"), "{id}: {e}");
    }
    // Refused before connecting: nothing was sent, so nothing is logged
    // as sent (an IP literal is refused before any request).
    assert!(app.ledger().iter().all(|e| e.status.is_none()));
}

// ------------------------------------------------------- SMTP over TLS --

#[derive(Default)]
struct SmtpLog {
    mails: Vec<Mail>,
    /// AUTH lines, with whether they came over TLS.
    auth: Vec<(String, bool)>,
}

/// An SMTP server with implicit TLS (`starttls == false`) or STARTTLS.
async fn fake_smtp_tls(
    acceptor: tokio_rustls::TlsAcceptor,
    starttls: bool,
) -> (SocketAddr, Arc<Mutex<SmtpLog>>) {
    let log: Arc<Mutex<SmtpLog>> = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let l2 = log.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let (log, acc) = (l2.clone(), acceptor.clone());
            tokio::spawn(async move {
                if starttls {
                    if let Some(sock) = smtp_session(sock, log.clone(), false, true, true).await
                        && let Ok(tls) = acc.accept(sock).await
                    {
                        smtp_session(tls, log, true, false, false).await;
                    }
                } else if let Ok(tls) = acc.accept(sock).await {
                    smtp_session(tls, log, true, false, true).await;
                }
            });
        }
    });
    (addr, log)
}

async fn smtp_session<S: AsyncRead + AsyncWrite + Unpin>(
    sock: S,
    log: Arc<Mutex<SmtpLog>>,
    secure: bool,
    starttls: bool,
    greet: bool,
) -> Option<S> {
    let mut r = BufReader::new(sock);
    if greet {
        r.get_mut()
            .write_all(b"220 fake.test ESMTP\r\n")
            .await
            .ok()?;
    }
    let mut rcpt = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
            return None;
        }
        let cmd = line.trim_end().to_ascii_uppercase();
        let reply: &[u8] = if cmd.starts_with("EHLO") {
            if starttls {
                b"250-fake.test\r\n250-STARTTLS\r\n250 8BITMIME\r\n"
            } else {
                b"250-fake.test\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n"
            }
        } else if cmd == "STARTTLS" && starttls {
            r.get_mut().write_all(b"220 go ahead\r\n").await.ok()?;
            r.get_mut().flush().await.ok()?;
            return Some(r.into_inner());
        } else if cmd.starts_with("AUTH") {
            log.lock()
                .unwrap()
                .auth
                .push((line.trim_end().to_owned(), secure));
            b"235 2.7.0 accepted\r\n"
        } else if cmd.starts_with("RCPT TO:") {
            rcpt.push(line.trim_end()[8..].to_owned());
            b"250 OK\r\n"
        } else if cmd.starts_with("DATA") {
            r.get_mut().write_all(b"354 go ahead\r\n").await.ok()?;
            let mut data = String::new();
            loop {
                let mut l = String::new();
                r.read_line(&mut l).await.ok()?;
                if l == ".\r\n" || l.is_empty() {
                    break;
                }
                data.push_str(&l);
            }
            log.lock().unwrap().mails.push(Mail {
                rcpt: std::mem::take(&mut rcpt),
                data,
            });
            b"250 queued\r\n"
        } else if cmd.starts_with("QUIT") {
            let _ = r.get_mut().write_all(b"221 bye\r\n").await;
            return None;
        } else {
            b"250 OK\r\n"
        };
        r.get_mut().write_all(reply).await.ok()?;
        r.get_mut().flush().await.ok()?;
    }
}

#[tokio::test]
async fn smtp_over_tls_and_starttls_checks_the_certificate() {
    use base64::Engine;
    const SMTP_PASS: &str = "smtp-pass-1234";
    let plain = base64::engine::general_purpose::STANDARD.encode(format!("\0hive\0{SMTP_PASS}"));
    for (tls, starttls) in [("tls", false), ("starttls", true)] {
        for trusted in [true, false] {
            let app = app();
            let acceptor = if trusted {
                common::trusted_acceptor()
            } else {
                common::untrusted_acceptor()
            };
            let (smtp, log) = fake_smtp_tls(acceptor, starttls).await;
            let mail = app
                .channel(json!({"name": "Mail", "kind": "email", "secret": SMTP_PASS,
                                "config": {"host": "127.0.0.1", "port": smtp.port(), "tls": tls,
                                           "username": "hive", "from": "hive@home.example"}}))
                .await;
            let (s, v) = app
                .admin(
                    Method::POST,
                    &format!("/api/notify/channels/{mail}/test"),
                    Some(json!({"to": "admin@home.example"})),
                )
                .await;
            assert_eq!(s, StatusCode::OK, "{v}");
            let log = log.lock().unwrap();
            if trusted {
                assert_eq!(v["ok"], true, "{tls}: {v}");
                assert_eq!(log.mails.len(), 1, "{tls}");
                assert_eq!(log.mails[0].rcpt, ["<admin@home.example>"]);
                // Signed in over TLS only.
                assert_eq!(log.auth, [(format!("AUTH PLAIN {plain}"), true)], "{tls}");
            } else {
                assert_eq!(v["ok"], false, "{tls}: {v}");
                let err = v["error"].as_str().unwrap();
                assert!(!err.contains(SMTP_PASS), "{err}");
                assert!(log.mails.is_empty() && log.auth.is_empty(), "{tls}");
            }
        }
    }
}
