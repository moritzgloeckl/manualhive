//! The Home Assistant integration's server side against the real
//! router and a real SQLite file:
//!
//! * `GET /api/ha/summary`: devices with a manual (location, warranty end,
//!   pinned pages, next reminder, links), household counts and every
//!   reminder; never receipts, warranty papers, links, prices, sellers or
//!   serial numbers; ETag and 304;
//! * the `home-assistant` token scope: the summary and "done" only, 403 on
//!   every other route of the route table (public ones included) and on
//!   `/mcp`; "done" needs an owner who may mark tasks done in the app and
//!   is logged as coming from Home Assistant;
//! * Ingress-aware links behind the trusted proxy.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::config::IpNet;
use manualhive_core::intervals::Unit;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::maintenance::{self, TaskInput};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, devices, links, locations, pins};
use manualhive_server::auth::{HOME_ASSISTANT_ROUTES, hash_token, new_api_token};
use manualhive_server::{AppState, route_table, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PROXY: &str = "172.30.32.2";

struct App {
    router: Router,
    db: Database,
    _dir: tempfile::TempDir,
    /// `home-assistant` token of an editor.
    ha: String,
    /// `home-assistant` token of a reader.
    ha_reader: String,
    /// `api` token of a reader.
    reader: String,
    /// `api` token of an admin.
    admin: String,
    mcp: String,
    dishwasher: i64,
    washer: i64,
    /// Overdue task of the dishwasher.
    filter: i64,
    /// Due-today task of the washer (no manual).
    lint: i64,
}

fn token(db: &Database, user_id: i64, scope: Scope) -> String {
    let conn = db.connect().unwrap();
    let (token, prefix) = new_api_token();
    api_tokens::create_scoped(
        &conn,
        user_id,
        "t",
        &hash_token(&token),
        &prefix,
        None,
        scope,
    )
    .unwrap();
    token
}

fn doc(conn: &manualhive_db::rusqlite::Connection, n: u32, name: &str, t: DocType) -> i64 {
    documents::insert_or_get(
        conn,
        &NewDocument {
            space_id: DEFAULT_SPACE_ID,
            sha256: format!("{n:064x}"),
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: name.into(),
            title: Some(name.into()),
            doc_type: t,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id
}

fn task(conn: &manualhive_db::rusqlite::Connection, device: i64, title: &str, due: &str) -> i64 {
    let today = maintenance::today(conn).unwrap();
    maintenance::create(
        conn,
        device,
        &TaskInput {
            title: title.into(),
            every: 3,
            unit: Unit::Month,
            next_due: Some(due.into()),
            assignee_id: None,
            document_id: None,
            page_no: None,
            notes: Some("secret note 249 EUR".into()),
        },
        &today,
        None,
        None,
    )
    .unwrap()
    .id
}

/// A household: a dishwasher in House › Kitchen with a manual, a receipt,
/// a warranty card and a link (pins on all but the link), price and
/// seller; a washing machine with only a receipt; a lamp with nothing.
fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        trusted_proxies: vec![IpNet::parse(PROXY).unwrap()],
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let conn = db.connect().unwrap();
    let house = locations::create(&conn, DEFAULT_SPACE_ID, None, "House").unwrap();
    let kitchen = locations::create(&conn, DEFAULT_SPACE_ID, Some(house.id), "Kitchen").unwrap();
    let dishwasher = devices::create(
        &conn,
        DEFAULT_SPACE_ID,
        &devices::DeviceInput {
            name: "Dishwasher".into(),
            location_id: Some(kitchen.id),
            model: Some("SMV4HCX48E".into()),
            serial: Some("SERIAL-77231".into()),
            price_cents: Some(6_493_751),
            currency: Some("EUR".into()),
            seller: Some("Elektro Meier".into()),
            warranty_end: Some("2099-03-01".into()),
            warranty_notes: Some("Extended by InsureCo".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let washer = devices::create(
        &conn,
        DEFAULT_SPACE_ID,
        &devices::DeviceInput {
            name: "Washing machine".into(),
            warranty_end: Some("2030-01-01".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    devices::create(
        &conn,
        DEFAULT_SPACE_ID,
        &devices::DeviceInput {
            name: "Lamp".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let manual = doc(&conn, 1, "Dishwasher manual", DocType::Manual);
    let receipt = doc(&conn, 2, "Receipt Elektro Meier", DocType::Receipt);
    let warranty = doc(&conn, 3, "Warranty card", DocType::Warranty);
    let washer_receipt = doc(&conn, 4, "Washer receipt", DocType::Receipt);
    let (link, _) = links::create(
        &conn,
        &links::NewLink {
            space_id: DEFAULT_SPACE_ID,
            url: "https://videos.example/descale".into(),
            title: Some("Descaling video".into()),
            ..Default::default()
        },
    )
    .unwrap();
    for d in [manual, receipt, warranty, link.id] {
        documents::link(&conn, dishwasher, d).unwrap();
    }
    documents::link(&conn, washer, washer_receipt).unwrap();
    for (d, title) in [
        (manual, "Error codes"),
        (receipt, "Receipt page"),
        (warranty, "Warranty page"),
    ] {
        pins::create(
            &conn,
            dishwasher,
            &pins::PinInput {
                document_id: d,
                page_no: 2,
                title: title.into(),
            },
            None,
        )
        .unwrap();
    }
    let filter = task(&conn, dishwasher, "Clean the filter", "2000-01-01");
    task(&conn, dishwasher, "Descale", "2098-06-01");
    let today = maintenance::today(&conn).unwrap();
    let lint = task(&conn, washer, "Empty the lint trap", &today);
    let users = |name: &str, role| {
        manualhive_db::users::create(&conn, name, Some(&format!("{name} Name")), "x", role)
            .unwrap()
            .id
    };
    let admin_id = users("boss", Role::Admin);
    let editor_id = users("ed", Role::Editor);
    let reader_id = users("rita", Role::Reader);
    drop(conn);
    App {
        router: router(state),
        ha: token(&db, editor_id, Scope::HomeAssistant),
        ha_reader: token(&db, reader_id, Scope::HomeAssistant),
        reader: token(&db, reader_id, Scope::Api),
        admin: token(&db, admin_id, Scope::Api),
        mcp: token(&db, admin_id, Scope::Mcp),
        db,
        _dir: dir,
        dishwasher,
        washer,
        filter,
        lint,
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    text: String,
}

impl App {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<Value>,
        peer: &str,
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "manualhive.local:8080");
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40000)));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn summary(&self, token: &str, headers: &[(&str, &str)]) -> Reply {
        self.call(
            Method::GET,
            "/api/ha/summary",
            Some(token),
            headers,
            None,
            "192.168.1.20",
        )
        .await
    }
}

#[tokio::test]
async fn the_summary_has_devices_counts_and_reminders_and_nothing_private() {
    let app = app();
    let r = app.summary(&app.ha, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let s = &r.body;
    assert_eq!(s["schema"], 1);
    // The integration's unique id: random, kept, the same on every call.
    let instance = s["instance_id"].as_str().unwrap().to_owned();
    assert_eq!(instance.len(), 32, "{instance}");
    let again = app.summary(&app.ha, &[]).await;
    assert_eq!(again.body["instance_id"], instance.as_str());
    assert_eq!(s["base_url"], "http://manualhive.local:8080");
    assert_eq!(
        s["counts"],
        json!({
            "devices": 3,
            "devices_with_manual": 1,
            "devices_without_manual": 2,
            "reminders": 3,
            "reminders_due": 2,
            "reminders_overdue": 1,
        })
    );
    // Only the dishwasher has a manual (a receipt alone is not one).
    let devices = s["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{s}");
    let d = &devices[0];
    assert_eq!(d["id"], app.dishwasher);
    assert_eq!(d["name"], "Dishwasher");
    assert_eq!(d["location"], "House › Kitchen");
    assert_eq!(d["warranty_end"], "2099-03-01");
    assert_eq!(d["manuals"], 1);
    assert_eq!(d["path"], format!("/device/{}", app.dishwasher));
    assert_eq!(
        d["url"],
        format!("http://manualhive.local:8080/device/{}", app.dishwasher)
    );
    // The receipt's and the warranty card's pins are left out.
    let pins = d["pins"].as_array().unwrap();
    assert_eq!(pins.len(), 1, "{d}");
    assert_eq!(pins[0]["title"], "Error codes");
    assert_eq!(pins[0]["page"], 2);
    let manual = pins[0]["document_id"].as_i64().unwrap();
    assert_eq!(pins[0]["path"], format!("/view/{manual}#page=2"));
    assert_eq!(d["next_reminder"]["id"], app.filter);
    assert_eq!(d["next_reminder"]["title"], "Clean the filter");
    assert!(d["next_reminder"]["days_left"].as_i64().unwrap() < 0);
    // Every reminder, soonest first, with its status.
    let reminders = s["reminders"].as_array().unwrap();
    let titles: Vec<&str> = reminders
        .iter()
        .map(|r| r["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        ["Clean the filter", "Empty the lint trap", "Descale"]
    );
    let statuses: Vec<&str> = reminders
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["overdue", "due", "upcoming"]);
    assert_eq!(reminders[1]["id"], app.lint);
    assert_eq!(reminders[1]["device_id"], app.washer);
    assert_eq!(reminders[1]["device_name"], "Washing machine");
    assert_eq!(reminders[1]["days_left"], 0);
    assert_eq!(reminders[1]["every"], 3);
    assert_eq!(reminders[1]["unit"], "month");
    // Nothing from receipts, warranty papers or links; no prices,
    // sellers, serials, warranty notes, task notes or models. The random
    // instance id is left out: its hex digits can spell a price by chance.
    // The price is larger than any day count (`days_left`) here.
    assert!(instance.bytes().all(|b| b.is_ascii_hexdigit()));
    let text = r.text.replace(&instance, "");
    for secret in [
        "Receipt",
        "Warranty card",
        "Warranty page",
        "Descaling video",
        "videos.example",
        "64937",
        "EUR",
        "Elektro Meier",
        "SERIAL-77231",
        "InsureCo",
        "secret note",
        "SMV4HCX48E",
        "price",
        "seller",
        "serial",
        "notes",
        "assignee",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    // A signed-in reader (here an `api` token) gets the same; an admin too.
    for t in [&app.reader, &app.admin, &app.ha_reader] {
        let other = app.summary(t, &[]).await;
        assert_eq!(other.status, StatusCode::OK);
        assert_eq!(other.body, r.body);
    }
    // Not without credentials, and an `mcp` token is refused.
    let r = app
        .call(
            Method::GET,
            "/api/ha/summary",
            None,
            &[],
            None,
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = app.summary(&app.mcp, &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn etag_answers_304_until_something_changes() {
    let app = app();
    let first = app.summary(&app.ha, &[]).await;
    let etag = first.headers[header::ETAG].to_str().unwrap().to_owned();
    assert!(etag.starts_with('"') && etag.len() > 10, "{etag}");
    assert_eq!(
        first.headers[header::CACHE_CONTROL],
        "private, no-cache",
        "never stored by shared caches"
    );
    let again = app.summary(&app.ha, &[("if-none-match", &etag)]).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert!(again.text.is_empty());
    assert_eq!(again.headers[header::ETAG], etag.as_str());
    let weak = format!("W/{etag}");
    let r = app
        .summary(&app.ha, &[("if-none-match", &format!("\"other\", {weak}"))])
        .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    // HEAD works for the token too.
    let r = app
        .call(
            Method::HEAD,
            "/api/ha/summary",
            Some(&app.ha),
            &[],
            None,
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // A reminder marked done changes the summary and its ETag.
    let r = app
        .call(
            Method::POST,
            &format!("/api/tasks/{}/done", app.filter),
            Some(&app.ha),
            &[],
            None,
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let changed = app.summary(&app.ha, &[("if-none-match", &etag)]).await;
    assert_eq!(changed.status, StatusCode::OK);
    assert_ne!(changed.headers[header::ETAG], etag.as_str());
}

#[tokio::test]
async fn done_through_home_assistant_is_recorded() {
    let app = app();
    let r = app
        .call(
            Method::POST,
            &format!("/api/tasks/{}/done", app.filter),
            Some(&app.ha),
            &[],
            Some(json!({})),
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let conn = app.db.connect().unwrap();
    let today = maintenance::today(&conn).unwrap();
    let t = maintenance::get(&conn, app.filter).unwrap();
    assert_eq!(t.last_done.as_deref(), Some(today.as_str()));
    assert!(t.next_due > today);
    // The device history names the owner and Home Assistant.
    let who: String = conn
        .query_row(
            "SELECT group_concat(coalesce(who, ''), '|') FROM device_log WHERE device_id = ?1",
            [app.dishwasher],
            |r| r.get(0),
        )
        .unwrap();
    assert!(who.contains("ed Name (Home Assistant)"), "{who}");
    let log_rows = |conn: &manualhive_db::rusqlite::Connection| -> i64 {
        conn.query_row(
            "SELECT count(*) FROM device_log WHERE task_id = ?1",
            [app.filter],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(log_rows(&conn), 1);
    let first_next = t.next_due.clone();
    drop(conn);
    // Home Assistant sends the same "done" again (a retry, a
    // double tap): same answer, no second log entry, same next due date.
    let first: Value = serde_json::from_str(&r.text).unwrap();
    for body in [Some(json!({})), None] {
        let again = app
            .call(
                Method::POST,
                &format!("/api/tasks/{}/done", app.filter),
                Some(&app.ha),
                &[],
                body,
                "192.168.1.20",
            )
            .await;
        assert_eq!(again.status, StatusCode::OK, "{}", again.text);
        let v: Value = serde_json::from_str(&again.text).unwrap();
        assert_eq!(v["log"]["id"], first["log"]["id"], "{v}");
        let conn = app.db.connect().unwrap();
        assert_eq!(log_rows(&conn), 1);
        assert_eq!(
            maintenance::get(&conn, app.filter).unwrap().next_due,
            first_next
        );
    }
    // A token whose owner is a reader may read but not mark done, as in
    // the app; the same task is untouched.
    let r = app
        .call(
            Method::POST,
            &format!("/api/tasks/{}/done", app.lint),
            Some(&app.ha_reader),
            &[],
            None,
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let conn = app.db.connect().unwrap();
    assert_eq!(maintenance::get(&conn, app.lint).unwrap().last_done, None);
    // An unknown task is a 404, like for an editor.
    drop(conn);
    let r = app
        .call(
            Method::POST,
            "/api/tasks/99999/done",
            Some(&app.ha),
            &[],
            None,
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// A concrete request path for a documented route.
fn concrete(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            if seg.starts_with('{') {
                if seg.contains("code") { "E15" } else { "1" }.to_owned()
            } else {
                seg.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn a_home_assistant_token_may_use_nothing_else() {
    let app = app();
    // The documented routes that admit it are exactly the token's list.
    let mut documented = Vec::new();
    for route in route_table() {
        for op in &route.ops {
            if op.home_assistant {
                documented.push((op.method.as_str().to_owned(), route.path.clone()));
            }
        }
    }
    documented.sort();
    let mut expected: Vec<(String, String)> = HOME_ASSISTANT_ROUTES
        .iter()
        .filter(|(m, _)| *m != "HEAD")
        .map(|(m, p)| ((*m).to_owned(), (*p).to_owned()))
        .collect();
    expected.sort();
    assert_eq!(documented, expected);
    // Every other documented operation under /api, public ones included,
    // is refused with 403 `token_scope` before it runs.
    let mut checked = 0;
    for route in route_table() {
        if !route.path.starts_with("/api/") {
            continue;
        }
        for op in &route.ops {
            if expected.contains(&(op.method.as_str().to_owned(), route.path.clone())) {
                continue;
            }
            let path = concrete(&route.path);
            let body = (!matches!(op.method, Method::GET | Method::HEAD | Method::DELETE))
                .then(|| json!({}));
            let r = app
                .call(
                    op.method.clone(),
                    &path,
                    Some(&app.ha),
                    &[],
                    body,
                    "192.168.1.20",
                )
                .await;
            assert_eq!(
                r.status,
                StatusCode::FORBIDDEN,
                "{} {path}: {}",
                op.method,
                r.text
            );
            assert_eq!(r.body["error"], "token_scope", "{} {path}", op.method);
            checked += 1;
        }
    }
    assert!(checked > 100, "{checked}");
    // Nothing changed: the tasks are as seeded.
    let conn = app.db.connect().unwrap();
    assert_eq!(maintenance::get(&conn, app.filter).unwrap().last_done, None);
    assert_eq!(devices::all(&conn).unwrap().len(), 3);
    drop(conn);
    // `/mcp` refuses it too (switched on, it is the wrong scope).
    let r = app
        .call(
            Method::PUT,
            "/api/settings/mcp",
            Some(&app.admin),
            &[],
            Some(json!({"enabled": true, "lan_no_auth": false})),
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .call(
            Method::POST,
            "/mcp",
            Some(&app.ha),
            &[("accept", "application/json, text/event-stream")],
            Some(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})),
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.body["error"], "insufficient_scope");
    // Admins create such tokens through the API.
    let r = app
        .call(
            Method::POST,
            "/api/tokens",
            Some(&app.admin),
            &[],
            Some(json!({"name": "Home Assistant", "scope": "home-assistant"})),
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.body["scope"], "home-assistant");
    let fresh = r.body["token"].as_str().unwrap().to_owned();
    assert_eq!(app.summary(&fresh, &[]).await.status, StatusCode::OK);
    let r = app
        .call(
            Method::GET,
            "/api/devices",
            Some(&fresh),
            &[],
            None,
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn links_follow_the_ingress_prefix_and_the_public_address() {
    let app = app();
    // Through the Ingress proxy (a trusted proxy) with a session-less
    // token: links carry the Ingress path.
    let r = app
        .call(
            Method::GET,
            "/api/ha/summary",
            Some(&app.ha),
            &[
                ("x-ingress-path", "/api/hassio_ingress/abc123"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-host", "ha.example.net"),
                ("x-forwarded-for", "192.168.1.20"),
            ],
            None,
            PROXY,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.body["base_url"],
        "https://ha.example.net/api/hassio_ingress/abc123"
    );
    // The prefix header from anyone else is ignored.
    let r = app.summary(&app.ha, &[("x-ingress-path", "/evil")]).await;
    assert_eq!(r.body["base_url"], "http://manualhive.local:8080");
    // A saved public address wins.
    let r = app
        .call(
            Method::PUT,
            "/api/settings/public-url",
            Some(&app.admin),
            &[],
            Some(json!({"public_base_url": "https://manuals.example.com/"})),
            "192.168.1.20",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app.summary(&app.ha, &[]).await;
    assert_eq!(r.body["base_url"], "https://manuals.example.com");
    assert_eq!(
        r.body["devices"][0]["url"],
        format!("https://manuals.example.com/device/{}", app.dishwasher)
    );
}
