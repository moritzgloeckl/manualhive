//! Recall alerts against the real router, a real SQLite file
//! and local fake CPSC and Safety Gate servers: no request while the
//! switch is off; a run downloads by date window and weekly report only
//! (nothing about a device is sent), writes every request to the ledger,
//! matches locally and only suggests; editors confirm or dismiss
//! (dismissals stick, readers see confirmed recalls only); every failure
//! (HTTP errors, malformed, oversized, slow, DTDs, empty) fails soft and
//! is shown as "source unavailable" with the last success.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use manualhive_core::recall::date_of_day;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_db::notify::{self, Kind, NewChannel};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::recall::{Checker, Options};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const DAY_MS: i64 = 86_400_000;
/// Words that must never appear in a request: the devices' names,
/// brands and models.
const PRIVATE: &[&str] = &[
    "Workshop", "DeWalt", "DEWALT", "DWA11060", "Kids", "DCD771", "Makita",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ok,
    Empty,
    Malformed,
    Oversized,
    Status(u16),
    Slow,
    Html,
    Dtd,
}

struct Fake {
    cpsc: Mode,
    list: Mode,
    detail: Mode,
    /// Every request: `path?query`.
    seen: Vec<String>,
    agents: Vec<String>,
    /// The official link of the DEWALT notice.
    link: String,
}

type Shared = Arc<Mutex<Fake>>;

fn today() -> i64 {
    manualhive_db::now_ms().div_euclid(DAY_MS)
}

fn eu(day: i64, sep: char) -> String {
    let d = date_of_day(day);
    format!("{}{sep}{}{sep}{}", &d[8..10], &d[5..7], &d[..4])
}

const CPSC_LINK: &str = "https://www.cpsc.gov/Recalls/2027/Black-Decker-Recalls-DEWALT-Saw-Blades";

fn cpsc_json(link: &str) -> String {
    let date = format!("{}T00:00:00", date_of_day(today() - 10));
    json!([
        {
            "RecallID": 11116, "RecallNumber": "27140", "RecallDate": date,
            "LastPublishDate": date,
            "Title": "Black & Decker Recalls Over One Million of Certain DEWALT 10\u{201d} Circular Saw Blades",
            "Description": "This recall involves DEWALT circular saw blades, models DWA11060 and DWA11080.",
            "URL": link,
            "Products": [{"Name": "DEWALT DWA11060 and DWA11080 10\u{201d} Circular Saw Blades",
                          "Description": "", "Model": "", "Type": "Saws"}],
            "Manufacturers": [], "Importers": [], "Distributors": [], "ProductUPCs": [],
            "Hazards": [{"Name": "The saw blade teeth can detach during use."}],
            "Remedies": [{"Name": "Consumers should stop using the recalled blades."}],
            "Images": [{"URL": "https://www.cpsc.gov/s3fs-public/blade.jpg"}]
        },
        {
            "RecallID": 11200, "RecallDate": date,
            "Title": "Makita Recalls Cordless Drills",
            "Description": "Model XFD131.",
            "URL": "https://www.cpsc.gov/Recalls/2027/Makita",
            "Products": [{"Name": "Makita XFD131 drills", "Model": "XFD131"}]
        }
    ])
    .to_string()
}

fn sg_list() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><!-- About this XML document --><Safety-Gate>
        <weeklyReport><reference>Report-new</reference><publicationDate>{}</publicationDate>
          <URL>https://ec.europa.eu/safety-gate-alerts/api/download/weeklyReport/detail/xml/10000336?language=en&amp;search=WEB_REPORT%7C:%7C10000336,</URL></weeklyReport>
        <weeklyReport><reference>Report-2005-1</reference><publicationDate>20/01/2006</publicationDate>
          <URL>https://ec.europa.eu/safety-gate-alerts/api/download/weeklyReport/detail/xml/149?language=en&amp;search=WEB_REPORT%7C:%7C149,</URL></weeklyReport>
        </Safety-Gate>"#,
        eu(today() - 3, '/')
    )
}

fn sg_detail() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Safety-Gate>
        <report_language>en</report_language>
        <notifications xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="x">
          <caseNumber>SR/03768/26</caseNumber><publicationDate>{}</publicationDate>
          <reference><![CDATA[https://ec.europa.eu/safety-gate-alerts/screen/webReport/alertDetail/10119015]]></reference>
          <product><![CDATA[Bicycle helmet]]></product><brand><![CDATA[VERVE ]]></brand>
          <name><![CDATA[Bike Helmet]]></name><type_numberOfModel><![CDATA[207089]]></type_numberOfModel>
          <batchNumber xsi:nil="true"/><barcode><![CDATA[5390946202602]]></barcode>
          <riskType><![CDATA[Injuries]]></riskType><danger><![CDATA[Insufficient shock absorption.]]></danger>
          <measures><![CDATA[Category of measure(s): Recall of the product from end usersDate of entry into force: 08/12/2026]]></measures>
          <description><![CDATA[Colour: Black]]></description>
          <pictures><picture><![CDATA[https://ec.europa.eu/x/image/1]]></picture></pictures>
        </notifications>
        </Safety-Gate>"#,
        eu(today() - 4, '-')
    )
}

async fn handle(State(s): State<Shared>, uri: Uri, headers: axum::http::HeaderMap) -> Response {
    let path = uri.path().to_owned();
    let (mode, ok_body, ctype) = {
        let mut f = s.lock().unwrap();
        f.seen.push(uri.to_string());
        f.agents.push(
            headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned(),
        );
        if path == "/cpsc" {
            (f.cpsc, cpsc_json(&f.link), "application/json")
        } else if path == "/sg/list/xml/en" {
            (f.list, sg_list(), "application/xml;charset=UTF-8")
        } else if path.starts_with("/sg/detail/xml/") {
            (f.detail, sg_detail(), "application/xml;charset=UTF-8")
        } else {
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    let xml = ctype.contains("xml");
    let body: String = match mode {
        Mode::Ok => ok_body,
        Mode::Empty if xml => "<Safety-Gate></Safety-Gate>".into(),
        Mode::Empty => "[]".into(),
        Mode::Malformed if xml => "<Safety-Gate><weeklyReport>".into(),
        Mode::Malformed => "[{\"RecallID\": 1, ".into(),
        Mode::Oversized => " ".repeat(9 * 1024 * 1024),
        Mode::Status(code) => {
            return (StatusCode::from_u16(code).unwrap(), "error").into_response();
        }
        Mode::Slow => {
            tokio::time::sleep(Duration::from_secs(3)).await;
            ok_body
        }
        Mode::Html => "<html><body>Maintenance</body></html>".into(),
        Mode::Dtd => r#"<?xml version="1.0"?><!DOCTYPE r [<!ENTITY x SYSTEM "file:///etc/passwd">]><Safety-Gate>&x;</Safety-Gate>"#.into(),
    };
    ([(header::CONTENT_TYPE, ctype)], body).into_response()
}

async fn fake(state: Shared) -> SocketAddr {
    let app = Router::new().fallback(handle).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

struct App {
    router: Router,
    state: AppState,
    db: Database,
    fake: Shared,
    addr: SocketAddr,
    _dir: tempfile::TempDir,
    admin: String,
    editor: String,
    reader: String,
    saw: i64,
    helmet: i64,
    drill: i64,
}

fn user_token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

async fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let mut state = AppState::new(config, db.clone()).unwrap();
    let fake_state = Arc::new(Mutex::new(Fake {
        cpsc: Mode::Ok,
        list: Mode::Ok,
        detail: Mode::Ok,
        seen: Vec::new(),
        agents: Vec::new(),
        link: CPSC_LINK.into(),
    }));
    let addr = fake(fake_state.clone()).await;
    state.recall = Checker::with_options(
        db.clone(),
        state.notifier.clone(),
        Options {
            check: manualhive_server::fetch::check_ip,
            cpsc_url: format!("http://{addr}/cpsc").parse().unwrap(),
            safety_gate_url: format!("http://{addr}/sg").parse().unwrap(),
            gap: Duration::from_millis(5),
            timeout: Duration::from_secs(1),
            manual_gap: Duration::from_secs(600),
            trusted: Vec::new(),
        },
    );
    let admin = user_token(&db, "admin", Role::Admin);
    let editor = user_token(&db, "ed", Role::Editor);
    let reader = user_token(&db, "rd", Role::Reader);
    let (saw, helmet, drill) = {
        let conn = db.connect().unwrap();
        let dewalt = manualhive_db::brands::get_or_create(&conn, "DeWalt").unwrap();
        let space = manualhive_db::spaces::list(&conn).unwrap()[0].id;
        let mk = |name: &str, brand: Option<i64>, model: Option<&str>, fields: Value| {
            manualhive_db::devices::create(
                &conn,
                space,
                &manualhive_db::devices::DeviceInput {
                    name: name.into(),
                    brand_id: brand,
                    model: model.map(Into::into),
                    custom_fields: fields.as_object().unwrap().clone(),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
        };
        (
            mk(
                "Workshop saw",
                Some(dewalt.id),
                Some("DWA-11060"),
                json!({}),
            ),
            mk("Kids helmet", None, None, json!({"EAN": "5390946202602"})),
            mk(
                "Workshop drill",
                Some(dewalt.id),
                Some("DCD771C2"),
                json!({}),
            ),
        )
    };
    {
        let conn = db.connect().unwrap();
        let mut cfg = serde_json::Map::new();
        cfg.insert("url".into(), json!("http://127.0.0.1:9/hook"));
        notify::create(
            &conn,
            &NewChannel {
                name: "hook".into(),
                kind: Kind::Webhook,
                enabled: true,
                config: cfg,
                secret: None,
                events: None,
            },
            None,
        )
        .unwrap();
    }
    App {
        router: router(state.clone()),
        state,
        db,
        fake: fake_state,
        addr,
        _dir: dir,
        admin,
        editor,
        reader,
        saw,
        helmet,
        drill,
    }
}

impl App {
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
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn ok(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method.clone(), path, token, body).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    }

    async fn switch(&self, on: bool) {
        self.ok(
            Method::PUT,
            "/api/settings/outbound",
            &self.admin,
            Some(json!({"features": {"recall": on}, "allow_private_network_imports": true})),
        )
        .await;
    }

    fn count(&self, sql: &str) -> i64 {
        self.db
            .connect()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn seen(&self) -> Vec<String> {
        self.fake.lock().unwrap().seen.clone()
    }

    fn set(&self, cpsc: Mode, list: Mode, detail: Mode) {
        let mut f = self.fake.lock().unwrap();
        f.cpsc = cpsc;
        f.list = list;
        f.detail = detail;
    }

    fn clear_seen(&self) {
        self.fake.lock().unwrap().seen.clear();
    }

    async fn status(&self) -> Value {
        self.ok(Method::GET, "/api/settings/recalls", &self.admin, None)
            .await
    }
}

#[tokio::test]
async fn no_request_while_switched_off() {
    let app = app().await;
    // Off by default.
    let s = app.status().await;
    assert_eq!(s["enabled"], false);
    assert!(matches!(
        app.state.recall.run_now().await,
        Err(manualhive_server::recall::RunError::Disabled)
    ));
    assert!(
        app.state
            .recall
            .tick_at(manualhive_db::now_ms())
            .await
            .unwrap()
            .is_none()
    );
    let (st, v) = app
        .call(Method::POST, "/api/recalls/check", &app.admin, None)
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"], "feature_disabled");
    // Allowing private addresses alone changes nothing.
    app.ok(
        Method::PUT,
        "/api/settings/outbound",
        &app.admin,
        Some(json!({"allow_private_network_imports": true})),
    )
    .await;
    assert!(app.state.recall.run_now().await.is_err());
    assert!(app.seen().is_empty(), "{:?}", app.seen());
    assert_eq!(
        app.count("SELECT count(*) FROM outbound_requests WHERE feature = 'recall'"),
        0
    );
    assert_eq!(app.count("SELECT count(*) FROM recall_matches"), 0);
}

#[tokio::test]
async fn a_run_suggests_and_editors_decide() {
    let app = app().await;
    app.switch(true).await;
    let r = app.state.recall.run_now().await.unwrap();
    assert!(r.sources.iter().all(|s| s.error.is_none()), "{r:?}");
    assert_eq!(r.new_suggestions, 2, "{r:?}");
    let seen = app.seen();
    // CPSC: the last 730 days in 90-day windows; Safety Gate: the list
    // and the one new report (the 2006 one is outside the window).
    let cpsc: Vec<&String> = seen.iter().filter(|s| s.starts_with("/cpsc")).collect();
    assert_eq!(cpsc.len(), 9, "{cpsc:?}");
    let last = date_of_day(today());
    assert!(
        cpsc[8].ends_with(&format!("LastPublishDateEnd={last}")),
        "{cpsc:?}"
    );
    for q in &cpsc {
        let query = q.split_once('?').unwrap().1;
        let keys: Vec<&str> = query
            .split('&')
            .map(|p| p.split('=').next().unwrap())
            .collect();
        assert_eq!(
            keys,
            ["format", "LastPublishDateStart", "LastPublishDateEnd"]
        );
    }
    assert_eq!(
        seen.iter()
            .filter(|s| s.starts_with("/sg/"))
            .collect::<Vec<_>>(),
        [
            "/sg/list/xml/en",
            "/sg/detail/xml/10000336?language=en&search=WEB_REPORT%7C:%7C10000336,"
        ]
    );
    // Nothing about a device in any request.
    for s in &seen {
        for p in PRIVATE {
            assert!(!s.contains(p), "{s} contains {p}");
        }
    }
    assert!(
        app.fake
            .lock()
            .unwrap()
            .agents
            .iter()
            .all(|a| a.starts_with("ManualHive/") && a.ends_with("; recall check)")),
        "{:?}",
        app.fake.lock().unwrap().agents
    );
    // Every request is in the ledger under `recall`, without queries.
    assert_eq!(
        app.count("SELECT count(*) FROM outbound_requests WHERE feature = 'recall'"),
        seen.len() as i64
    );
    assert_eq!(
        app.count(
            "SELECT count(*) FROM outbound_requests WHERE feature = 'recall' AND url LIKE '%?%'"
        ),
        0
    );
    // Stored: 2 CPSC + 1 Safety Gate notice; no pictures.
    assert_eq!(app.count("SELECT count(*) FROM recalls"), 3);
    assert_eq!(
        app.count("SELECT count(*) FROM recalls WHERE details LIKE '%.jpg%' OR url LIKE '%image%'"),
        0
    );
    // Two notifications (webhook), once each.
    assert_eq!(
        app.count("SELECT count(*) FROM notify_deliveries WHERE event = 'recall.suggested'"),
        2
    );

    // Readers see nothing yet; editors see the suggestions.
    let path = |id: i64| format!("/api/devices/{id}/recalls");
    let v = app.ok(Method::GET, &path(app.saw), &app.reader, None).await;
    assert_eq!(v["can_review"], false);
    assert_eq!(v["items"], json!([]));
    let v = app.ok(Method::GET, &path(app.saw), &app.editor, None).await;
    assert_eq!(v["can_review"], true);
    let saw = &v["items"][0];
    assert_eq!(saw["status"], "suggested");
    assert_eq!(saw["confidence"], "likely");
    assert_eq!(saw["matched"], json!(["DWA11060"]));
    assert_eq!(saw["recall"]["attribution"], "U.S. CPSC");
    assert_eq!(
        saw["recall"]["url"],
        "https://www.cpsc.gov/Recalls/2027/Black-Decker-Recalls-DEWALT-Saw-Blades"
    );
    let v = app
        .ok(Method::GET, &path(app.helmet), &app.editor, None)
        .await;
    let helmet = &v["items"][0];
    assert_eq!(helmet["confidence"], "strong");
    assert_eq!(helmet["basis"], "barcode");
    assert_eq!(
        helmet["recall"]["attribution"],
        "European Commission \u{2013} Safety Gate"
    );
    // Brand only: never shown.
    let v = app
        .ok(Method::GET, &path(app.drill), &app.editor, None)
        .await;
    assert_eq!(v["items"], json!([]));
    let list = app.ok(Method::GET, "/api/recalls", &app.editor, None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    assert_eq!(list["enabled"], true);

    // Readers can neither list nor decide.
    let saw_id = saw["id"].as_i64().unwrap();
    let helmet_id = helmet["id"].as_i64().unwrap();
    let (st, _) = app
        .call(Method::GET, "/api/recalls", &app.reader, None)
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = app
        .call(
            Method::POST,
            &format!("/api/recall-matches/{saw_id}/confirm"),
            &app.reader,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = app
        .call(
            Method::POST,
            "/api/recall-matches/99999/confirm",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let v = app
        .ok(
            Method::POST,
            &format!("/api/recall-matches/{saw_id}/confirm"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(v["status"], "confirmed");
    app.ok(
        Method::POST,
        &format!("/api/recall-matches/{helmet_id}/dismiss"),
        &app.editor,
        None,
    )
    .await;
    let (st, _) = app
        .call(
            Method::POST,
            &format!("/api/recall-matches/{helmet_id}/confirm"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // Readers see the confirmed recall.
    let v = app.ok(Method::GET, &path(app.saw), &app.reader, None).await;
    assert_eq!(v["items"][0]["status"], "confirmed");
    assert!(
        app.ok(Method::GET, &path(app.helmet), &app.reader, None)
            .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // The next run: one CPSC window (from the last day read, less the
    // overlap), the list only; nothing new, the dismissal sticks, no new
    // notification.
    app.clear_seen();
    let r = app.state.recall.run_now().await.unwrap();
    assert_eq!(r.new_suggestions, 0);
    let seen = app.seen();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].contains(&format!(
        "LastPublishDateStart={}",
        date_of_day(today() - 7)
    )));
    assert_eq!(seen[1], "/sg/list/xml/en");
    assert_eq!(
        app.count("SELECT count(*) FROM recall_matches WHERE status = 'dismissed'"),
        1
    );
    assert_eq!(
        app.count("SELECT count(*) FROM recall_matches WHERE status = 'suggested'"),
        0
    );
    assert_eq!(
        app.count("SELECT count(*) FROM notify_deliveries WHERE event = 'recall.suggested'"),
        2
    );
    let s = app.status().await;
    assert_eq!(s["stored"], 3);
    assert_eq!(s["sources"][0]["available"], true);
    assert!(s["next_run_at"].as_i64().unwrap() > manualhive_db::now_ms() + 6 * DAY_MS);
    // Not due again: the scheduler does nothing.
    app.clear_seen();
    assert!(
        app.state
            .recall
            .tick_at(manualhive_db::now_ms())
            .await
            .unwrap()
            .is_none()
    );
    assert!(app.seen().is_empty());
}

#[tokio::test]
async fn sources_fail_soft() {
    let app = app().await;
    app.switch(true).await;
    // One good run first: the last success is kept through failures.
    app.state.recall.run_now().await.unwrap();
    let good = app.status().await;
    let ok_at = good["sources"][0]["last_success_at"].as_i64().unwrap();
    let cases = [
        (Mode::Status(500), "500"),
        (Mode::Status(429), "429"),
        (Mode::Status(404), "404"),
        (Mode::Malformed, "not JSON"),
        (Mode::Html, "not JSON"),
        (Mode::Oversized, "more than 8 MiB"),
        (Mode::Slow, "did not answer"),
    ];
    for (mode, want) in cases {
        app.set(mode, Mode::Ok, Mode::Ok);
        app.clear_seen();
        let r = app.state.recall.run_now().await.unwrap();
        let cpsc = &r.sources[0];
        let err = cpsc.error.as_deref().unwrap_or_default();
        assert!(err.contains(want), "{mode:?}: {err}");
        // One request, no retries; the other source still runs.
        let seen = app.seen();
        assert_eq!(
            seen.iter().filter(|s| s.starts_with("/cpsc")).count(),
            1,
            "{mode:?}"
        );
        assert!(r.sources[1].error.is_none());
        let s = app.status().await;
        assert_eq!(s["sources"][0]["available"], false);
        assert_eq!(s["sources"][0]["last_success_at"], ok_at);
        assert!(
            s["sources"][0]["last_error"]
                .as_str()
                .unwrap()
                .contains(want)
        );
    }
    // An empty answer is fine.
    app.set(Mode::Empty, Mode::Empty, Mode::Ok);
    let r = app.state.recall.run_now().await.unwrap();
    assert!(r.sources.iter().all(|s| s.error.is_none()), "{r:?}");
    assert_eq!(app.status().await["sources"][0]["available"], true);

    // Safety Gate: format changes, DTDs, errors.
    for (list, want) in [
        (Mode::Html, "unexpected format"),
        (Mode::Dtd, "not readable XML"),
        (Mode::Malformed, "not readable XML"),
        (Mode::Status(503), "503"),
        (Mode::Oversized, "more than 4 MiB"),
    ] {
        app.set(Mode::Empty, list, Mode::Ok);
        let r = app.state.recall.run_now().await.unwrap();
        let err = r.sources[1].error.as_deref().unwrap_or_default();
        assert!(err.contains(want), "{list:?}: {err}");
        let s = app.status().await;
        assert_eq!(s["sources"][1]["available"], false);
        assert!(s["sources"][1]["last_success_at"].is_i64());
    }
    // A report that keeps failing is given up after three tries.
    {
        let conn = app.db.connect().unwrap();
        conn.execute("DELETE FROM recall_reports", []).unwrap();
    }
    app.set(Mode::Empty, Mode::Ok, Mode::Malformed);
    for _ in 0..3 {
        app.clear_seen();
        let r = app.state.recall.run_now().await.unwrap();
        assert!(r.sources[1].error.is_some());
        assert_eq!(
            app.seen().iter().filter(|s| s.contains("/detail/")).count(),
            1
        );
    }
    app.clear_seen();
    let r = app.state.recall.run_now().await.unwrap();
    assert!(r.sources[1].error.is_none(), "{r:?}");
    assert_eq!(
        app.seen().iter().filter(|s| s.contains("/detail/")).count(),
        0
    );
    // Nothing crashed, nothing was suggested from broken answers, and the
    // good matches are still there.
    assert_eq!(app.count("SELECT count(*) FROM recall_matches"), 2);

    // A source can be left out.
    app.ok(
        Method::PUT,
        "/api/settings/recalls",
        &app.admin,
        Some(json!({"cpsc": false, "safety_gate": true})),
    )
    .await;
    app.set(Mode::Ok, Mode::Ok, Mode::Ok);
    app.clear_seen();
    app.state.recall.run_now().await.unwrap();
    assert!(app.seen().iter().all(|s| s.starts_with("/sg/")));
}

#[tokio::test]
async fn switching_off_stops_a_run_before_its_next_request() {
    let app = app().await;
    app.switch(true).await;
    // The CPSC answers slowly; meanwhile the switch goes off.
    app.set(Mode::Slow, Mode::Ok, Mode::Ok);
    let checker = app.state.recall.clone();
    let run = tokio::spawn(async move { checker.run_now().await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(app.state.recall.is_running());
    let conn = app.db.connect().unwrap();
    manualhive_db::outbound::set_features(&conn, &[("recall".into(), false)]).unwrap();
    let r = run.await.unwrap().unwrap();
    assert!(r.sources.iter().all(|s| s.error.is_some()), "{r:?}");
    // The slow request plus nothing more.
    assert_eq!(app.seen().len(), 1, "{:?}", app.seen());
}

#[tokio::test]
async fn check_now_is_admin_only_and_rate_limited() {
    let app = app().await;
    app.switch(true).await;
    for t in [&app.editor, &app.reader] {
        let (st, _) = app.call(Method::POST, "/api/recalls/check", t, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = app
            .call(Method::GET, "/api/settings/recalls", t, None)
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }
    let (st, v) = app
        .call(Method::POST, "/api/recalls/check", &app.admin, None)
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    let (st, v) = app
        .call(Method::POST, "/api/recalls/check", &app.admin, None)
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    for _ in 0..200 {
        if !app.state.recall.is_running() && app.status().await["last_run_at"].is_i64() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let s = app.status().await;
    assert!(s["last_run_at"].is_i64(), "{s}");
    assert_eq!(s["open_suggestions"], 2);
    // Still within ten minutes.
    let (st, v) = app
        .call(Method::POST, "/api/recalls/check", &app.admin, None)
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["error"], "rate_limited");
    // The admin's run is in the ledger with the admin's id.
    assert!(
        app.count(
            "SELECT count(*) FROM outbound_requests WHERE feature = 'recall' AND user_id IS NOT NULL"
        ) > 0
    );
}

#[tokio::test]
async fn suggestions_stay_in_their_space() {
    let app = app().await;
    app.switch(true).await;
    // An editor who only reads the first space, and a device in a second
    // space nobody but admins can see.
    let (ro, other_device) = {
        let conn = app.db.connect().unwrap();
        let token = user_token(&app.db, "ro", Role::Editor);
        let ro_id: i64 = conn
            .query_row("SELECT id FROM users WHERE username = 'ro'", [], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "UPDATE space_members SET role = 'reader' WHERE user_id = ?1",
            [ro_id],
        )
        .unwrap();
        let space = manualhive_db::spaces::create(&conn, "Cabin").unwrap();
        let dewalt = manualhive_db::brands::get_or_create(&conn, "DeWalt").unwrap();
        let d = manualhive_db::devices::create(
            &conn,
            space.id,
            &manualhive_db::devices::DeviceInput {
                name: "Cabin saw".into(),
                brand_id: Some(dewalt.id),
                model: Some("DWA11060".into()),
                ..Default::default()
            },
        )
        .unwrap();
        (token, d.id)
    };
    let r = app.state.recall.run_now().await.unwrap();
    assert_eq!(r.new_suggestions, 3);
    // The read-only editor sees no suggestions and cannot decide.
    let v = app
        .ok(
            Method::GET,
            &format!("/api/devices/{}/recalls", app.saw),
            &ro,
            None,
        )
        .await;
    assert_eq!(v["can_review"], false);
    assert_eq!(v["items"], json!([]));
    let list = app.ok(Method::GET, "/api/recalls", &ro, None).await;
    assert_eq!(list["items"], json!([]));
    let id = app.count(&format!(
        "SELECT id FROM recall_matches WHERE device_id = {}",
        app.saw
    ));
    let (st, _) = app
        .call(
            Method::POST,
            &format!("/api/recall-matches/{id}/confirm"),
            &ro,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // The editor does not see the other space's device or its suggestion.
    let (st, _) = app
        .call(
            Method::GET,
            &format!("/api/devices/{other_device}/recalls"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let other = app.count(&format!(
        "SELECT id FROM recall_matches WHERE device_id = {other_device}"
    ));
    let (st, _) = app
        .call(
            Method::POST,
            &format!("/api/recall-matches/{other}/dismiss"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let list = app.ok(Method::GET, "/api/recalls", &app.editor, None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    let list = app.ok(Method::GET, "/api/recalls", &app.admin, None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 3);
}

/// A notice whose link is not on CPSC's own sites shows no
/// "Official notice" link, on the card or in the notification.
#[tokio::test]
async fn a_link_to_another_site_is_dropped() {
    let app = app().await;
    app.fake.lock().unwrap().link = "https://cpsc-refund-center.example/claim?id=1".into();
    app.switch(true).await;
    let r = app.state.recall.run_now().await.unwrap();
    assert_eq!(r.new_suggestions, 2, "{r:?}");
    let v = app
        .ok(
            Method::GET,
            &format!("/api/devices/{}/recalls", app.saw),
            &app.editor,
            None,
        )
        .await;
    let card = &v["items"][0]["recall"];
    assert_eq!(card["source"], "cpsc", "{v}");
    assert_eq!(card["url"], Value::Null, "{v}");
    assert_eq!(
        app.count(
            "SELECT count(*) FROM notify_deliveries
              WHERE body LIKE '%refund-center%' OR payload LIKE '%refund-center%'"
        ),
        0
    );
    assert_eq!(
        app.count("SELECT count(*) FROM recalls WHERE url LIKE '%refund-center%'"),
        0
    );
    // An official link is kept.
    app.fake.lock().unwrap().link = CPSC_LINK.into();
    app.state.recall.run_now().await.unwrap();
    let v = app
        .ok(
            Method::GET,
            &format!("/api/devices/{}/recalls", app.saw),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(v["items"][0]["recall"]["url"], CPSC_LINK, "{v}");
}

/// A due run waits while documents are processed (shown in the
/// status), but runs anyway once more than two days late.
#[tokio::test]
async fn a_due_run_waits_for_processing_but_not_forever() {
    use manualhive_server::recall::MAX_WAIT_MS;
    let app = app().await;
    app.switch(true).await;
    let now = manualhive_db::now_ms();
    {
        let conn = app.db.connect().unwrap();
        // A queued ingest job: documents are being processed.
        conn.execute(
            "INSERT INTO jobs (kind, state, priority, run_after) VALUES ('prepare', 'queued', 0, 0)",
            [],
        )
        .unwrap();
        let mut st = manualhive_db::recalls::state(&conn).unwrap();
        st.next_run_at = Some(now - 3_600_000);
        manualhive_db::recalls::set_state(&conn, &st).unwrap();
    }
    assert!(app.state.recall.tick_at(now).await.unwrap().is_none());
    assert!(app.seen().is_empty());
    let s = app.status().await;
    assert_eq!(s["waiting"], true, "{s}");
    assert_eq!(s["running"], false);
    // Still busy a day later: still waiting.
    assert!(
        app.state
            .recall
            .tick_at(now + MAX_WAIT_MS / 2)
            .await
            .unwrap()
            .is_none()
    );
    // More than two days past its time: it runs anyway.
    let r = app
        .state
        .recall
        .tick_at(now + MAX_WAIT_MS)
        .await
        .unwrap()
        .expect("runs when long overdue");
    assert_eq!(r.new_suggestions, 2, "{r:?}");
    assert!(!app.seen().is_empty());
    assert_eq!(app.status().await["waiting"], false);
}

/// "Check now" is refused within ten minutes of the last run
/// recorded in the database, so a restart does not reset the limit.
#[tokio::test]
async fn the_check_now_limit_survives_a_restart() {
    let app = app().await;
    app.switch(true).await;
    app.state.recall.run_now().await.unwrap();
    // A new checker over the same database, as after a restart.
    let restarted = Checker::with_options(
        app.db.clone(),
        app.state.notifier.clone(),
        Options {
            check: manualhive_server::fetch::check_ip,
            cpsc_url: "http://127.0.0.1:9/cpsc".parse().unwrap(),
            safety_gate_url: "http://127.0.0.1:9/sg".parse().unwrap(),
            gap: Duration::from_millis(5),
            timeout: Duration::from_secs(1),
            manual_gap: Duration::from_secs(600),
            trusted: Vec::new(),
        },
    );
    let admin_id: i64 = app.count("SELECT id FROM users WHERE username = 'admin'");
    match restarted.request(admin_id).await {
        Err(manualhive_server::recall::RunError::TooSoon(wait)) => {
            assert!(wait > Duration::from_secs(500), "{wait:?}");
        }
        other => panic!("expected TooSoon, got {other:?}"),
    }
    // Ten minutes later it is allowed.
    {
        let conn = app.db.connect().unwrap();
        let mut st = manualhive_db::recalls::state(&conn).unwrap();
        st.last_run_at = Some(manualhive_db::now_ms() - 11 * 60_000);
        manualhive_db::recalls::set_state(&conn, &st).unwrap();
    }
    restarted.request(admin_id).await.unwrap();
}

/// The addresses the operator set (`MANUALHIVE_RECALL_*`) are
/// trusted like an admin-configured server: a mirror on the local network
/// works without allowing private addresses for every outbound feature,
/// and only on exactly that origin.
#[tokio::test]
async fn the_operators_addresses_are_trusted() {
    let app = app().await;
    // The switch on, private addresses not allowed.
    app.ok(
        Method::PUT,
        "/api/settings/outbound",
        &app.admin,
        Some(json!({"features": {"recall": true}, "allow_private_network_imports": false})),
    )
    .await;
    // Not trusted (as in the tests' default options): refused.
    let r = app.state.recall.run_now().await.unwrap();
    assert!(r.sources.iter().all(|s| s.error.is_some()), "{r:?}");
    assert!(app.seen().is_empty(), "{:?}", app.seen());
    // From the configuration: trusted.
    let addr = app.addr;
    let config = Config {
        recall_cpsc_url: Some(format!("http://{addr}/cpsc")),
        recall_safety_gate_url: Some(format!("http://{addr}/sg")),
        ..Config::default()
    };
    let mut opts = Options::from_config(&config);
    opts.gap = Duration::from_millis(5);
    opts.timeout = Duration::from_secs(1);
    assert_eq!(opts.trusted.len(), 2);
    let trusted = Checker::with_options(app.db.clone(), app.state.notifier.clone(), opts);
    let r = trusted.run_now().await.unwrap();
    assert!(r.sources.iter().all(|s| s.error.is_none()), "{r:?}");
    assert_eq!(r.new_suggestions, 2, "{r:?}");
    assert!(!app.seen().is_empty());
    // The default sources are not trusted that way.
    let plain = Options::from_config(&Config::default());
    assert!(plain.trusted.is_empty());
    // A configured address that is not http(s) is not used or trusted.
    let odd = Options::from_config(&Config {
        recall_cpsc_url: Some("ftp://127.0.0.1/x".into()),
        ..Config::default()
    });
    assert!(odd.trusted.is_empty());
    assert_eq!(odd.cpsc_url.as_str(), manualhive_server::recall::CPSC_URL);
}

/// An admin can restore a dismissed match (it is an open
/// suggestion again); editors cannot, nor list dismissed matches.
#[tokio::test]
async fn admins_restore_a_dismissed_match() {
    let app = app().await;
    app.switch(true).await;
    app.state.recall.run_now().await.unwrap();
    let v = app
        .ok(
            Method::GET,
            &format!("/api/devices/{}/recalls", app.saw),
            &app.editor,
            None,
        )
        .await;
    let id = v["items"][0]["id"].as_i64().unwrap();
    app.ok(
        Method::POST,
        &format!("/api/recall-matches/{id}/dismiss"),
        &app.editor,
        None,
    )
    .await;
    let (st, _) = app
        .call(
            Method::GET,
            "/api/recalls?status=dismissed",
            &app.editor,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = app
        .call(
            Method::POST,
            &format!("/api/recall-matches/{id}/restore"),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let v = app
        .ok(
            Method::GET,
            "/api/recalls?status=dismissed",
            &app.admin,
            None,
        )
        .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["items"][0]["id"], id);
    let v = app
        .ok(
            Method::POST,
            &format!("/api/recall-matches/{id}/restore"),
            &app.admin,
            None,
        )
        .await;
    assert_eq!(v["status"], "suggested");
    // Restoring twice: nothing to restore.
    let (st, _) = app
        .call(
            Method::POST,
            &format!("/api/recall-matches/{id}/restore"),
            &app.admin,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // An open suggestion again, kept by the next run, not notified twice.
    let before =
        app.count("SELECT count(*) FROM notify_deliveries WHERE event = 'recall.suggested'");
    let r = app.state.recall.run_now().await.unwrap();
    assert_eq!(r.new_suggestions, 0, "{r:?}");
    let v = app
        .ok(
            Method::GET,
            &format!("/api/devices/{}/recalls", app.saw),
            &app.editor,
            None,
        )
        .await;
    assert_eq!(v["items"][0]["status"], "suggested", "{v}");
    assert_eq!(
        app.count("SELECT count(*) FROM notify_deliveries WHERE event = 'recall.suggested'"),
        before
    );
}
