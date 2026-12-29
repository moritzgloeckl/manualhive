//! Maintenance tasks, "done", suggestions from manual pages and category
//! presets, the due list, presets and assignees against the real
//! router and a real SQLite file: roles (readers read, never change), CSRF
//! on cookie sessions, the device history, month-end rollover.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::Database;
use manualhive_db::documents::{self, NewDocument, Provenance};
use manualhive_db::pages::{self, PageInput};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct App {
    router: Router,
    db: Database,
    _dir: tempfile::TempDir,
    reader: String,
    editor: String,
}

fn token(db: &Database, name: &str, display: Option<&str>, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, display, "x", role).unwrap();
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
        router: router(state),
        reader: token(&db, "rd", None, Role::Reader),
        editor: token(&db, "ed", Some("Edda"), Role::Editor),
        db,
        _dir: dir,
    }
}

enum As<'a> {
    Anonymous,
    Bearer(&'a str),
    /// A session cookie; `true` adds the CSRF header the SPA sends.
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

    async fn read(&self, path: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, As::Bearer(&self.reader), None)
            .await
    }

    async fn edit(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.send(method, path, As::Bearer(&self.editor), body)
            .await
    }

    async fn device(&self, facts: Value) -> i64 {
        let (s, v) = self.edit(Method::POST, "/api/devices", Some(facts)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v["id"].as_i64().unwrap()
    }

    /// A processed manual linked to `device` with these page texts.
    fn manual(&self, device: i64, c: char, texts: &[&str]) -> i64 {
        let conn = self.db.connect().unwrap();
        let (doc, _) = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: c.to_string().repeat(64),
                size: 1,
                mime: "application/pdf".into(),
                original_filename: format!("{c}.pdf"),
                title: Some("Manual".into()),
                doc_type: DocType::Manual,
                provenance: Provenance::default(),
            },
        )
        .unwrap();
        for (i, text) in texts.iter().enumerate() {
            pages::upsert(
                &conn,
                doc.id,
                &PageInput {
                    page_no: i as i64 + 1,
                    text: (*text).into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        documents::link(&conn, device, doc.id).unwrap();
        doc.id
    }

    fn today(&self) -> String {
        let conn = self.db.connect().unwrap();
        manualhive_db::maintenance::today(&conn).unwrap()
    }

    fn editor_session(&self) -> String {
        let conn = self.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, "cookie-ed", None, "x", Role::Editor).unwrap();
        let secret = "an-editor-session-secret-for-p2-4";
        manualhive_db::sessions::create(
            &conn,
            &hash_token(secret),
            u.id,
            manualhive_db::now_ms() + 3_600_000,
            None,
        )
        .unwrap();
        format!("mh_session={secret}")
    }
}

fn add_months(date: &str, n: u32) -> String {
    manualhive_core::intervals::add_interval(
        date,
        manualhive_core::intervals::Interval::new(n, manualhive_core::intervals::Unit::Month),
    )
    .unwrap()
}

#[tokio::test]
async fn page_suggestion_approved_then_done_advances_and_logs() {
    let app = app();
    let today = app.today();
    let dev = app.device(json!({"name": "Espresso machine"})).await;
    let doc = app.manual(
        dev,
        'e',
        &[
            "Thank you for buying this machine.",
            "Care\n\nDescale every 3 months. Never use vinegar.\nEntkalken Sie das Gerät alle 3 Monate.",
        ],
    );

    let (s, v) = app
        .read(&format!("/api/devices/{dev}/task-suggestions"))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["preset"].is_null());
    let list = v["suggestions"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{v:#}");
    let s0 = &list[0];
    assert_eq!(s0["quote"], "Descale every 3 months.");
    assert_eq!(s0["title"], "Descale");
    assert_eq!(
        (s0["every"].as_i64(), s0["unit"].as_str()),
        (Some(3), Some("month"))
    );
    assert_eq!(
        (s0["document_id"].as_i64(), s0["page_no"].as_i64()),
        (Some(doc), Some(2))
    );
    assert_eq!(list[1]["quote"], "Entkalken Sie das Gerät alle 3 Monate.");
    let key = s0["key"].as_str().unwrap().to_owned();

    // Readers cannot approve.
    let (s, _) = app
        .send(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/approve"),
            As::Bearer(&app.reader),
            Some(json!({"key": key})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Approve with an edited title and a due date in the past (overdue).
    let (s, v) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/approve"),
            Some(json!({"key": key, "title": "Descale the machine", "next_due": "2026-01-31"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let task = &v["task"];
    assert_eq!(task["title"], "Descale the machine");
    assert_eq!(task["next_due"], "2026-01-31");
    assert_eq!(
        (task["document_id"].as_i64(), task["page_no"].as_i64()),
        (Some(doc), Some(2))
    );
    let id = task["id"].as_i64().unwrap();
    let (s, _) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/approve"),
            Some(json!({"key": key})),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, v) = app
        .read(&format!("/api/devices/{dev}/task-suggestions"))
        .await;
    assert_eq!(v["suggestions"].as_array().unwrap().len(), 1);

    // Overdue on the due list.
    let (s, v) = app.read("/api/maintenance/due").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["device_name"], "Espresso machine");
    assert_eq!(v[0]["id"].as_i64(), Some(id));
    assert!(v[0]["days_left"].as_i64().unwrap() < 0);

    // Done on Jan 31 → next due Apr 30 (month-end clamp), logged.
    let (s, v) = app
        .edit(
            Method::POST,
            &format!("/api/tasks/{id}/done"),
            Some(json!({"date": "2026-01-31", "note": "new descaler"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["task"]["next_due"], "2026-04-30");
    assert_eq!(v["task"]["last_done"], "2026-01-31");
    assert_eq!(v["log"]["kind"], "maintenance");
    assert_eq!(v["log"]["who"], "Edda");
    assert_eq!(
        v["log"]["description"],
        "Descale the machine — new descaler"
    );
    // Done today without a body: three months from today.
    let (s, v) = app
        .edit(Method::POST, &format!("/api/tasks/{id}/done"), None)
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["task"]["next_due"], add_months(&today, 3));
    assert_eq!(v["task"]["last_done"], today.as_str());
    let (_, log) = app.read(&format!("/api/devices/{dev}/log")).await;
    let kinds: Vec<&str> = log
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["maintenance", "maintenance"]);
    assert_eq!(log[0]["task_id"].as_i64(), Some(id));
    // Not due any more; not in the future.
    let (_, v) = app.read("/api/maintenance/due?within_days=14").await;
    assert!(v.as_array().unwrap().is_empty());
    let (s, _) = app
        .edit(
            Method::POST,
            &format!("/api/tasks/{id}/done"),
            Some(json!({"date": "2999-01-01"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Dismissing the other one; unknown keys are 404.
    let other = {
        let (_, v) = app
            .read(&format!("/api/devices/{dev}/task-suggestions"))
            .await;
        v["suggestions"][0]["key"].as_str().unwrap().to_owned()
    };
    let (s, _) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/dismiss"),
            Some(json!({"key": other})),
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/dismiss"),
            Some(json!({"key": "page:1:1:nope"})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, v) = app
        .read(&format!("/api/devices/{dev}/task-suggestions"))
        .await;
    assert!(v["suggestions"].as_array().unwrap().is_empty());
    let (s, _) = app.read("/api/devices/999/task-suggestions").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn category_presets_suggest_tasks_and_consumables_once() {
    let app = app();
    let (s, presets) = app.read("/api/presets").await;
    assert_eq!(s, StatusCode::OK);
    let ids: Vec<&str> = presets
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    for id in [
        "dishwasher",
        "washing-machine",
        "coffee-machine",
        "boiler",
        "smoke-detector",
    ] {
        assert!(ids.contains(&id), "{id}");
    }

    let dev = app
        .device(json!({"name": "Alarm hallway", "category": "Rauchmelder"}))
        .await;
    let (_, v) = app
        .read(&format!("/api/devices/{dev}/task-suggestions"))
        .await;
    assert_eq!(v["preset"]["id"], "smoke-detector");
    assert!(!v["preset"]["pinned_pages"].as_array().unwrap().is_empty());
    let list = v["suggestions"].as_array().unwrap().clone();
    let test = list
        .iter()
        .find(|s| s["key"] == "preset:smoke-detector:task:test")
        .unwrap();
    assert_eq!(
        (test["every"].as_i64(), test["unit"].as_str()),
        (Some(1), Some("month"))
    );
    assert_eq!(test["source"], "preset");
    let battery = list.iter().find(|s| s["kind"] == "consumable").unwrap();

    let (s, v) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/approve"),
            Some(json!({"key": test["key"], "every": 2, "unit": "week"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["task"]["every"], 2);
    assert_eq!(v["task"]["unit"], "week");
    let (s, v) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/task-suggestions/approve"),
            Some(json!({"key": battery["key"]})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["consumable"]["name"], battery["title"]);
    assert_eq!(v["consumable"]["interval_days"], 365);

    // Setting the category again (and the same preset by another name)
    // applies nothing twice.
    for cat in ["smoke detector", "Rauchwarnmelder"] {
        let (s, _) = app
            .edit(
                Method::PUT,
                &format!("/api/devices/{dev}"),
                Some(json!({"name": "Alarm hallway", "category": cat})),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (_, v) = app
            .read(&format!("/api/devices/{dev}/task-suggestions"))
            .await;
        assert_eq!(v["suggestions"].as_array().unwrap().len(), list.len() - 2);
    }
    let (_, tasks) = app.read(&format!("/api/devices/{dev}/tasks")).await;
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    let (_, parts) = app.read(&format!("/api/devices/{dev}/consumables")).await;
    assert_eq!(parts.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn tasks_crud_assignees_and_validation() {
    let app = app();
    let dev = app.device(json!({"name": "Boiler"})).await;
    let (s, people) = app.read("/api/assignees").await;
    assert_eq!(s, StatusCode::OK);
    let edda = people
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Edda")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    assert!(people[0].get("role").is_none(), "only id and name");

    let (s, v) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/tasks"),
            Some(
                json!({"title": "Annual service", "every": 1, "unit": "year", "assignee_id": edda}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["assignee_name"], "Edda");
    assert_eq!(
        v["next_due"],
        manualhive_core::intervals::add_interval(
            &app.today(),
            manualhive_core::intervals::Interval::new(1, manualhive_core::intervals::Unit::Year)
        )
        .unwrap()
    );
    let id = v["id"].as_i64().unwrap();
    // A page reference must be in one of this device's documents.
    let other = app.device(json!({"name": "Oven"})).await;
    let own = app.manual(dev, 'd', &["Bleed the radiators every year."]);
    let foreign = app.manual(other, 'e', &["Clean the oven every month."]);
    let (s, v) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/tasks"),
            Some(json!({"title": "Bleed", "every": 1, "unit": "year",
                        "document_id": own, "page_no": 1})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    for bad in [
        json!({"document_id": foreign, "page_no": 1}),
        json!({"document_id": own, "page_no": 0}),
    ] {
        let mut body = json!({"title": "x", "every": 1, "unit": "year"});
        body.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        let (s, v) = app
            .edit(
                Method::POST,
                &format!("/api/devices/{dev}/tasks"),
                Some(body),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    for bad in [
        json!({"title": "", "every": 1, "unit": "year"}),
        json!({"title": "x", "every": 0, "unit": "day"}),
        json!({"title": "x", "every": 1, "unit": "fortnight"}),
        json!({"title": "x", "every": 1, "unit": "day", "next_due": "2026-02-30"}),
        json!({"title": "x", "every": 1, "unit": "day", "page_no": 3}),
    ] {
        let (s, _) = app
            .edit(
                Method::POST,
                &format!("/api/devices/{dev}/tasks"),
                Some(bad.clone()),
            )
            .await;
        assert!(
            s == StatusCode::BAD_REQUEST || s == StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}: {s}"
        );
    }
    let (s, v) = app
        .edit(
            Method::PUT,
            &format!("/api/tasks/{id}"),
            Some(json!({"title": "Service", "every": 2, "unit": "year", "next_due": "2027-05-01"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["assignee_id"], Value::Null);
    assert_eq!(v["next_due"], "2027-05-01");
    let (s, _) = app.read("/api/maintenance/due?within_days=400").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v) = app.read("/api/maintenance/due?within_days=366").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v.as_array().unwrap().len() <= 2);
    let (s, _) = app
        .edit(Method::DELETE, &format!("/api/tasks/{id}"), None)
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = app
        .edit(Method::DELETE, &format!("/api/tasks/{id}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn roles_and_csrf_on_every_new_endpoint() {
    let app = app();
    let dev = app
        .device(json!({"name": "Dishwasher", "category": "dishwasher"}))
        .await;
    app.manual(dev, 'd', &["Clean the filter every 2 weeks."]);
    let (_, v) = app
        .edit(
            Method::POST,
            &format!("/api/devices/{dev}/tasks"),
            Some(json!({"title": "Salt", "every": 1, "unit": "month"})),
        )
        .await;
    let task = v["id"].as_i64().unwrap();
    let (_, v) = app
        .read(&format!("/api/devices/{dev}/task-suggestions"))
        .await;
    let keys: Vec<String> = v["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap().to_owned())
        .collect();
    assert!(keys.len() >= 3);

    for path in [
        format!("/api/devices/{dev}/tasks"),
        format!("/api/devices/{dev}/task-suggestions"),
        "/api/maintenance/due".to_owned(),
        "/api/presets".to_owned(),
        "/api/assignees".to_owned(),
    ] {
        let (s, _) = app.read(&path).await;
        assert_eq!(s, StatusCode::OK, "reader GET {path}");
        let (s, _) = app.send(Method::GET, &path, As::Anonymous, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "anonymous GET {path}");
    }

    let writes: Vec<(Method, String, Option<Value>)> = vec![
        (
            Method::POST,
            format!("/api/devices/{dev}/tasks"),
            Some(json!({"title": "Filter", "every": 1, "unit": "month"})),
        ),
        (
            Method::PUT,
            format!("/api/tasks/{task}"),
            Some(json!({"title": "Salt refill", "every": 1, "unit": "month"})),
        ),
        (
            Method::POST,
            format!("/api/tasks/{task}/done"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/api/devices/{dev}/task-suggestions/approve"),
            Some(json!({"key": keys[0]})),
        ),
        (
            Method::POST,
            format!("/api/devices/{dev}/task-suggestions/dismiss"),
            Some(json!({"key": keys[1]})),
        ),
        (Method::DELETE, format!("/api/tasks/{task}"), None),
    ];
    let cookie = app.editor_session();
    for (method, path, body) in &writes {
        let (s, _) = app
            .send(method.clone(), path, As::Bearer(&app.reader), body.clone())
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "reader {method} {path}");
        let (s, _) = app
            .send(method.clone(), path, As::Anonymous, body.clone())
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "anonymous {method} {path}");
        let (s, _) = app
            .send(
                method.clone(),
                path,
                As::Cookie(&cookie, false),
                body.clone(),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "no CSRF {method} {path}");
    }
    // Nothing changed.
    let (_, tasks) = app.read(&format!("/api/devices/{dev}/tasks")).await;
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    assert_eq!(tasks[0]["title"], "Salt");
    assert_eq!(tasks[0]["last_done"], Value::Null);
    for (method, path, body) in writes {
        let (s, v) = app
            .send(method.clone(), &path, As::Cookie(&cookie, true), body)
            .await;
        assert!(s.is_success(), "editor {method} {path}: {s} {v}");
    }
}
