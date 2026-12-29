//! Spaces against the real router, a real SQLite file, a real
//! Tantivy index and real PDFs: two spaces ("Home" and "Holiday flat") and
//! people who are members of one, the other or both. Nothing of one space
//! reaches a member of only the other: lists, items by id (files and page
//! images too), search, codes, Ask and every MCP tool, the Home Assistant
//! summary and to-do, reminders, warranties, handover binders. Admins
//! manage spaces and memberships; a device moves with its documents and
//! search entries.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::api_tokens::Scope;
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::{self, DEFAULT_SPACE_ID as HOME, Membership};
use manualhive_db::{Database, code_cards, devices, locations, maintenance};
use manualhive_ingest::codecards::extract_cards;
use manualhive_ingest::{fixtures, pdf};
use manualhive_search::fixtures::add_page;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOME_PAGE: &str = "Error codes\nE24 Drain blocked – Clean the filters. homeword";
const FLAT_PAGE: &str = "Fault list\nE24 Boiler pressure low – Refill the system. flatsecretword";
const SPACE: &str = "x-manualhive-space";

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    flat: i64,
    admin: String,
    /// Editor, member of Home only.
    home_ed: String,
    /// Editor, member of the flat only.
    flat_ed: String,
    /// Reader, member of both.
    both_rd: String,
    /// Editor, member of both.
    mover: String,
    home_dev: i64,
    flat_dev: i64,
    home_doc: i64,
    flat_doc: i64,
    home_task: i64,
    flat_task: i64,
}

struct Reply {
    status: StatusCode,
    body: Value,
    bytes: Vec<u8>,
    text: String,
}

fn user(db: &Database, name: &str, role: Role, spaces: &[(i64, Role)]) -> i64 {
    let conn = db.connect().unwrap();
    let u = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let m: Vec<Membership> = spaces
        .iter()
        .map(|(space_id, role)| Membership {
            space_id: *space_id,
            role: *role,
        })
        .collect();
    spaces::set_memberships(&conn, u.id, &m).unwrap();
    u.id
}

fn token(db: &Database, user_id: i64, scope: Scope) -> String {
    let conn = db.connect().unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create_scoped(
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

fn doc(conn: &manualhive_db::rusqlite::Connection, space: i64, n: u32, title: &str) -> i64 {
    documents::insert_or_get(
        conn,
        &NewDocument {
            space_id: space,
            sha256: format!("{n:064x}"),
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: format!("{title}.pdf"),
            title: Some(title.into()),
            doc_type: DocType::Manual,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id
}

fn page(conn: &manualhive_db::rusqlite::Connection, d: i64, text: &str) {
    add_page(conn, d, 1, text, "en", false);
    let cards = extract_cards(text, &[], None, None);
    code_cards::set_extracted(conn, d, 1, &cards).unwrap();
}

fn task(conn: &manualhive_db::rusqlite::Connection, device: i64, title: &str) -> i64 {
    let today = maintenance::today(conn).unwrap();
    maintenance::create(
        conn,
        device,
        &maintenance::TaskInput {
            title: title.into(),
            every: 1,
            unit: manualhive_core::intervals::Unit::Month,
            next_due: Some(today.clone()),
            assignee_id: None,
            document_id: None,
            page_no: None,
            notes: None,
        },
        &today,
        None,
        None,
    )
    .unwrap()
    .id
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let conn = db.connect().unwrap();
    conn.execute("DELETE FROM synonym_groups", []).unwrap();
    let flat = spaces::create(&conn, "Holiday flat").unwrap().id;
    let kitchen = locations::create(&conn, HOME, None, "Kitchen").unwrap();
    let hall = locations::create(&conn, flat, None, "Flat hall").unwrap();
    let home_dev = devices::create(
        &conn,
        HOME,
        &devices::DeviceInput {
            name: "Dishwasher".into(),
            location_id: Some(kitchen.id),
            warranty_end: Some("2099-01-01".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let flat_dev = devices::create(
        &conn,
        flat,
        &devices::DeviceInput {
            name: "Flat boiler".into(),
            location_id: Some(hall.id),
            warranty_end: Some("2099-01-01".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let home_doc = doc(&conn, HOME, 1, "Dishwasher manual");
    page(&conn, home_doc, HOME_PAGE);
    documents::link(&conn, home_dev, home_doc).unwrap();
    let flat_doc = doc(&conn, flat, 2, "Boiler manual");
    page(&conn, flat_doc, FLAT_PAGE);
    documents::link(&conn, flat_dev, flat_doc).unwrap();
    // Both warranties end within a month.
    conn.execute(
        "UPDATE devices SET warranty_end = date('now', '+30 days')",
        [],
    )
    .unwrap();
    let home_task = task(&conn, home_dev, "Clean the filters");
    let flat_task = task(&conn, flat_dev, "Bleed the radiators");
    let admin = user(&db, "boss", Role::Admin, &[]);
    let home_ed = user(&db, "hanna", Role::Editor, &[(HOME, Role::Editor)]);
    let flat_ed = user(&db, "fritz", Role::Editor, &[(flat, Role::Editor)]);
    let both_rd = user(
        &db,
        "rita",
        Role::Reader,
        &[(HOME, Role::Reader), (flat, Role::Reader)],
    );
    let mover = user(
        &db,
        "mo",
        Role::Editor,
        &[(HOME, Role::Editor), (flat, Role::Editor)],
    );
    drop(conn);
    state.search.sync().unwrap();
    App {
        router: router(state.clone()),
        admin: token(&db, admin, Scope::Api),
        home_ed: token(&db, home_ed, Scope::Api),
        flat_ed: token(&db, flat_ed, Scope::Api),
        both_rd: token(&db, both_rd, Scope::Api),
        mover: token(&db, mover, Scope::Api),
        state,
        db,
        _dir: dir,
        flat,
        home_dev,
        flat_dev,
        home_doc,
        flat_doc,
        home_task,
        flat_task,
    }
}

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        headers: &[(&str, String)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "manualhive.local:8080")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(CSRF_HEADER, "1")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (k, v) in headers {
            req = req.header(*k, v.as_str());
        }
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            bytes,
            text,
        }
    }

    async fn get(&self, path: &str, token: &str) -> Reply {
        self.send(Method::GET, path, token, None, &[]).await
    }

    async fn ok(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
        let r = self.send(method, path, token, body, &[]).await;
        assert!(r.status.is_success(), "{path}: {} {}", r.status, r.text);
        r.body
    }

    /// Names in a JSON list of devices or locations.
    async fn names(&self, path: &str, token: &str) -> Vec<String> {
        let r = self.get(path, token).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text);
        let mut v: Vec<String> = r
            .body
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_owned())
            .collect();
        v.sort();
        v
    }

    /// Document ids of the hits of a search.
    async fn search(&self, q: &str, token: &str) -> Vec<i64> {
        let r = self.get(&format!("/api/search?q={q}"), token).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.body["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["document"]["id"].as_i64().unwrap())
            .collect()
    }

    async fn upload(&self, token: &str, name: &str, bytes: &[u8], space: Option<i64>) -> Reply {
        self.post_file(
            "/api/documents",
            token,
            name,
            "application/pdf",
            bytes,
            space,
        )
        .await
    }

    /// One file as a multipart upload to `path`.
    async fn post_file(
        &self,
        path: &str,
        token: &str,
        name: &str,
        content_type: &str,
        bytes: &[u8],
        space: Option<i64>,
    ) -> Reply {
        let boundary = "----mh-spaces-test";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
             Content-Type: {content_type}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(CSRF_HEADER, "1")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            );
        if let Some(s) = space {
            req = req.header(SPACE, s.to_string());
        }
        let res = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            bytes,
            text,
        }
    }

    /// A JSON-RPC call to `/mcp` (legacy era, no protocol headers).
    async fn mcp(&self, token: &str, method: &str, params: Value) -> Reply {
        self.send(
            Method::POST,
            "/mcp",
            token,
            Some(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})),
            &[],
        )
        .await
    }
}

// ------------------------------------------------------------ tests --

#[tokio::test]
async fn lists_and_items_by_id_stay_in_their_space() {
    let app = app();
    // Lists: each member sees their own space; admins and two-space
    // members see both; the switcher's header narrows to one.
    assert_eq!(
        app.names("/api/devices", &app.home_ed).await,
        ["Dishwasher"]
    );
    assert_eq!(
        app.names("/api/devices", &app.flat_ed).await,
        ["Flat boiler"]
    );
    assert_eq!(
        app.names("/api/devices", &app.admin).await,
        ["Dishwasher", "Flat boiler"]
    );
    assert_eq!(
        app.names("/api/devices", &app.both_rd).await,
        ["Dishwasher", "Flat boiler"]
    );
    let narrowed = app
        .send(
            Method::GET,
            "/api/devices",
            &app.both_rd,
            None,
            &[(SPACE, app.flat.to_string())],
        )
        .await;
    assert_eq!(narrowed.body.as_array().unwrap().len(), 1);
    assert_eq!(narrowed.body[0]["name"], "Flat boiler");
    // A space the caller is not a member of is not a choice: all of theirs.
    let ignored = app
        .send(
            Method::GET,
            "/api/devices",
            &app.home_ed,
            None,
            &[(SPACE, app.flat.to_string())],
        )
        .await;
    assert_eq!(ignored.body[0]["name"], "Dishwasher");
    assert_eq!(app.names("/api/locations", &app.home_ed).await, ["Kitchen"]);
    assert_eq!(
        app.names("/api/locations", &app.flat_ed).await,
        ["Flat hall"]
    );
    let docs = app.get("/api/documents", &app.home_ed).await;
    let ids: Vec<i64> = docs
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [app.home_doc]);

    // By id: 404 as if it did not exist, for every kind of item.
    let flat_dev = app.flat_dev;
    let flat_doc = app.flat_doc;
    let flat_task = app.flat_task;
    for path in [
        format!("/api/devices/{flat_dev}"),
        format!("/api/devices/{flat_dev}/documents"),
        format!("/api/devices/{flat_dev}/tasks"),
        format!("/api/devices/{flat_dev}/codes"),
        format!("/api/devices/{flat_dev}/cheat-sheet"),
        format!("/api/documents/{flat_doc}"),
        format!("/api/documents/{flat_doc}/file"),
        format!("/api/documents/{flat_doc}/pdf"),
        format!("/api/documents/{flat_doc}/pages/1"),
        format!("/api/documents/{flat_doc}/pages/1/thumb"),
        format!("/api/documents/{flat_doc}/pages/1/matches?q=E24"),
    ] {
        let r = app.get(&path, &app.home_ed).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.text);
        assert!(!r.text.contains("Boiler"), "{path}: {}", r.text);
    }
    let r = app
        .send(
            Method::POST,
            &format!("/api/tasks/{flat_task}/done"),
            &app.home_ed,
            Some(json!({})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/devices/{flat_dev}"),
            &app.home_ed,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // A reader member: may read, not edit (403 space_read_only for the
    // space role, as for the global role).
    assert_eq!(
        app.get(&format!("/api/devices/{flat_dev}"), &app.both_rd)
            .await
            .status,
        StatusCode::OK
    );
    // A cross-space reference in a body is "not found" too.
    let r = app
        .send(
            Method::POST,
            "/api/devices",
            &app.home_ed,
            Some(json!({"name": "Kettle", "location_id": app.home_location_of(flat_dev)})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
}

impl App {
    fn home_location_of(&self, device: i64) -> i64 {
        let conn = self.db.connect().unwrap();
        devices::get(&conn, device).unwrap().location_id.unwrap()
    }
}

#[tokio::test]
async fn files_and_page_images_by_id_need_the_space() {
    let app = app();
    let pdf_bytes = fixtures::numbered_pdf(2);
    // Uploaded into the chosen space.
    let r = app
        .upload(&app.flat_ed, "flat.pdf", &pdf_bytes, Some(app.flat))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let id = r.body["documents"][0]["id"].as_i64().unwrap();
    assert_eq!(r.body["documents"][0]["space_id"], app.flat);
    // An editor of Home only cannot upload into the flat.
    let r = app
        .upload(
            &app.home_ed,
            "x.pdf",
            &fixtures::numbered_pdf(3),
            Some(app.flat),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.body["documents"][0]["space_id"], HOME, "{}", r.text);
    // The same file again from Home: it exists in a space they cannot see.
    let r = app
        .upload(&app.home_ed, "again.pdf", &pdf_bytes, None)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.body["error"], "stored_elsewhere");
    assert!(r.body["document_id"].is_null(), "{}", r.text);

    let file = app
        .get(&format!("/api/documents/{id}/file"), &app.flat_ed)
        .await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.bytes, pdf_bytes);
    for path in [
        format!("/api/documents/{id}/file"),
        format!("/api/documents/{id}/pdf"),
        format!("/api/documents/{id}/pages/1/thumb"),
    ] {
        assert_eq!(
            app.get(&path, &app.home_ed).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    if pdf::available() {
        app.state.ingest.run_until_idle().unwrap();
        let thumb = app
            .get(&format!("/api/documents/{id}/pages/1/thumb"), &app.flat_ed)
            .await;
        assert_eq!(thumb.status, StatusCode::OK, "{}", thumb.text);
        assert_eq!(
            app.get(&format!("/api/documents/{id}/pages/1/thumb"), &app.home_ed)
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn search_and_codes_stay_in_their_space() {
    let app = app();
    assert_eq!(app.search("E24", &app.home_ed).await, [app.home_doc]);
    assert_eq!(app.search("E24", &app.flat_ed).await, [app.flat_doc]);
    assert!(app.search("flatsecretword", &app.home_ed).await.is_empty());
    let mut both = app.search("E24", &app.both_rd).await;
    both.sort();
    assert_eq!(both, [app.home_doc, app.flat_doc]);
    // Narrowed by the switcher.
    let r = app
        .send(
            Method::GET,
            "/api/search?q=E24",
            &app.both_rd,
            None,
            &[(SPACE, HOME.to_string())],
        )
        .await;
    assert_eq!(r.body["hits"].as_array().unwrap().len(), 1);
    // Scoped to an item of another space: as if it did not exist.
    for filter in [
        format!("device={}", app.flat_dev),
        format!("document={}", app.flat_doc),
    ] {
        let r = app
            .get(&format!("/api/search?q=E24&{filter}"), &app.home_ed)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{filter}: {}", r.text);
    }
    let best = app.get("/api/search/best?q=E24", &app.home_ed).await;
    assert!(!best.text.contains("flatsecretword") && !best.text.contains("Boiler"));

    // Codes: only this space's devices, cards and pages.
    let r = app.get("/api/codes/E24", &app.home_ed).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.text.contains("Dishwasher"), "{}", r.text);
    assert!(!r.text.contains("Boiler"), "{}", r.text);
    let r = app.get("/api/codes/E24", &app.flat_ed).await;
    assert!(r.text.contains("Boiler manual"), "{}", r.text);
    assert!(!r.text.contains("Dishwasher"), "{}", r.text);
}

#[tokio::test]
async fn ask_and_every_mcp_tool_stay_in_their_space() {
    let app = app();
    app.ok(
        Method::PUT,
        "/api/settings/mcp",
        &app.admin,
        Some(json!({"enabled": true, "lan_no_auth": false})),
    )
    .await;
    app.ok(
        Method::PUT,
        "/api/settings/ai",
        &app.admin,
        Some(json!({"enabled": true, "features": {"ask": true}, "ask_per_minute": 30})),
    )
    .await;
    let home = {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::by_username(&conn, "hanna")
            .unwrap()
            .unwrap()
            .id
    };
    let mcp = token(&app.db, home, Scope::Mcp);
    let tools = app.mcp(&mcp, "tools/list", json!({})).await;
    assert_eq!(tools.status, StatusCode::OK, "{}", tools.text);
    let names: Vec<String> = tools.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "search_manuals",
            "lookup_code",
            "list_devices",
            "device_facts",
            "ask_manuals"
        ]
    );
    let calls = [
        ("search_manuals", json!({"query": "E24"})),
        ("lookup_code", json!({"code": "E24"})),
        ("list_devices", json!({})),
        ("device_facts", json!({"device": "Flat boiler"})),
        ("device_facts", json!({"device": "Dishwasher"})),
        ("ask_manuals", json!({"question": "What does E24 mean?"})),
    ];
    let mut all = String::new();
    for (name, args) in calls {
        let r = app
            .mcp(&mcp, "tools/call", json!({"name": name, "arguments": args}))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{name}: {}", r.text);
        assert!(r.body["error"].is_null(), "{name}: {}", r.text);
        assert!(
            !r.text.contains("Boiler") && !r.text.contains("flatsecretword"),
            "{name} leaked the flat: {}",
            r.text
        );
        all.push_str(&r.text);
    }
    let r = app
        .mcp(
            &mcp,
            "tools/call",
            json!({"name": "search_manuals", "arguments": {"query": "flatsecretword"}}),
        )
        .await;
    assert_eq!(
        r.body["result"]["structuredContent"]["total"], 0,
        "{}",
        r.text
    );
    // The Home answers are there (so the calls did find something).
    assert!(all.contains("Dishwasher"), "{all}");
    assert!(all.contains("Drain blocked"), "{all}");

    // Ask in the app: Home pages only; a scope of the flat is not found.
    let r = app
        .send(
            Method::POST,
            "/api/ask",
            &app.home_ed,
            Some(json!({"question": "What does E24 mean?"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.text.contains("homeword"), "{}", r.text);
    assert!(!r.text.contains("flatsecretword"), "{}", r.text);
    for scope in [
        json!({"question": "E24?", "device_id": app.flat_dev}),
        json!({"question": "E24?", "location_id": app.home_location_of(app.flat_dev)}),
    ] {
        let r = app
            .send(Method::POST, "/api/ask", &app.home_ed, Some(scope), &[])
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    }
}

#[tokio::test]
async fn home_assistant_summary_and_todo_stay_in_their_space() {
    let app = app();
    let home = {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::by_username(&conn, "hanna")
            .unwrap()
            .unwrap()
            .id
    };
    let ha = token(&app.db, home, Scope::HomeAssistant);
    let r = app.get("/api/ha/summary", &ha).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.text.contains("Clean the filters"), "{}", r.text);
    assert!(!r.text.contains("Bleed the radiators"), "{}", r.text);
    assert!(!r.text.contains("Flat boiler"), "{}", r.text);
    assert_eq!(r.body["counts"]["reminders"], 1);
    // The to-do: done for a Home task, not found for the flat's.
    let r = app
        .send(
            Method::POST,
            &format!("/api/tasks/{}/done", app.flat_task),
            &ha,
            Some(json!({})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = app
        .send(
            Method::POST,
            &format!("/api/tasks/{}/done", app.home_task),
            &ha,
            Some(json!({})),
            &[],
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    // The admin's summary has both spaces.
    let r = app.get("/api/ha/summary", &app.admin).await;
    assert!(r.text.contains("Bleed the radiators"), "{}", r.text);
}

#[tokio::test]
async fn reminders_warranties_and_binders_stay_in_their_space() {
    let app = app();
    let due = app.get("/api/maintenance/due", &app.home_ed).await;
    assert_eq!(due.status, StatusCode::OK, "{}", due.text);
    assert!(due.text.contains("Clean the filters"));
    assert!(!due.text.contains("Bleed the radiators"), "{}", due.text);
    let due = app.get("/api/maintenance/due", &app.flat_ed).await;
    assert!(due.text.contains("Bleed the radiators"));
    assert!(!due.text.contains("Clean the filters"), "{}", due.text);
    let w = app
        .get("/api/warranties?within_days=60", &app.home_ed)
        .await;
    assert_eq!(w.status, StatusCode::OK, "{}", w.text);
    assert!(w.text.contains("Dishwasher"), "{}", w.text);
    assert!(!w.text.contains("Flat boiler"), "{}", w.text);
    let list = app.get("/api/shopping-list", &app.home_ed).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert!(!list.text.contains("Flat boiler"), "{}", list.text);
    let fav = app
        .send(
            Method::POST,
            "/api/favorites",
            &app.home_ed,
            Some(json!({"device_id": app.flat_dev})),
            &[],
        )
        .await;
    assert_eq!(fav.status, StatusCode::NOT_FOUND, "{}", fav.text);

    // The handover binder's library: only the caller's spaces.
    let mut conn = app.db.connect().unwrap();
    let lib = manualhive_server::handover::build::Library::load(&mut conn, &[HOME]).unwrap();
    let names: Vec<&str> = lib
        .catalog
        .devices
        .iter()
        .map(|d| d.device.name.as_str())
        .collect();
    assert_eq!(names, ["Dishwasher"]);
    assert!(lib.catalog.documents.iter().all(|d| d.space_id == HOME));
    assert!(lib.locations.values().all(|l| l.space_id == HOME));
    let all =
        manualhive_server::handover::build::Library::load(&mut conn, &[HOME, app.flat]).unwrap();
    assert_eq!(all.catalog.devices.len(), 2);
}

#[tokio::test]
async fn admins_manage_spaces_and_memberships() {
    let app = app();
    // Everyone sees their own spaces (the web shows the switcher from two).
    let me = app.get("/api/me", &app.home_ed).await;
    assert_eq!(me.body["spaces"].as_array().unwrap().len(), 1);
    let me = app.get("/api/me", &app.both_rd).await;
    let names: Vec<&str> = me.body["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Home", "Holiday flat"]);
    assert_eq!(me.body["spaces"][1]["role"], "reader");
    let mine = app.get("/api/spaces", &app.flat_ed).await;
    assert_eq!(mine.body.as_array().unwrap().len(), 1);
    assert!(mine.body[0]["contents"].is_null());

    // Only admins manage them.
    let r = app
        .send(
            Method::POST,
            "/api/spaces",
            &app.mover,
            Some(json!({"name": "Workshop"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let ws = app
        .ok(
            Method::POST,
            "/api/spaces",
            &app.admin,
            Some(json!({"name": "Workshop"})),
        )
        .await;
    let ws_id = ws["id"].as_i64().unwrap();
    app.ok(
        Method::PATCH,
        &format!("/api/spaces/{ws_id}"),
        &app.admin,
        Some(json!({"name": "Garage"})),
    )
    .await;
    app.ok(
        Method::PUT,
        "/api/spaces/order",
        &app.admin,
        Some(json!({"ids": [ws_id, app.flat, HOME]})),
    )
    .await;
    let list = app.get("/api/spaces", &app.admin).await;
    let order: Vec<&str> = list
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["Garage", "Holiday flat", "Home"]);
    assert_eq!(list.body[1]["contents"]["devices"], 1);
    // A space with things in it cannot be deleted; an empty one can.
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/spaces/{}", app.flat),
            &app.admin,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.body["error"], "space_not_empty");
    assert!(r.text.contains("1 devices"), "{}", r.text);
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/spaces/{ws_id}"),
            &app.admin,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    // Memberships: a new person in the flat only, then also Home (reader).
    let u = app
        .ok(
            Method::POST,
            "/api/users",
            &app.admin,
            Some(
                json!({"username": "guest", "password": "longenough1", "role": "editor",
                        "spaces": [{"space_id": app.flat, "role": "editor"}]}),
            ),
        )
        .await;
    let uid = u["id"].as_i64().unwrap();
    let m = app
        .ok(
            Method::GET,
            &format!("/api/users/{uid}/spaces"),
            &app.admin,
            None,
        )
        .await;
    assert_eq!(
        m,
        json!({"spaces": [{"space_id": app.flat, "role": "editor"}]})
    );
    let m = app
        .ok(
            Method::PUT,
            &format!("/api/users/{uid}/spaces"),
            &app.admin,
            Some(json!({"spaces": [{"space_id": app.flat, "role": "editor"},
                                   {"space_id": HOME, "role": "reader"}]})),
        )
        .await;
    assert_eq!(m["spaces"].as_array().unwrap().len(), 2);
    let r = app
        .send(
            Method::PUT,
            &format!("/api/users/{uid}/spaces"),
            &app.home_ed,
            Some(json!({"spaces": []})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .send(
            Method::PUT,
            &format!("/api/users/{uid}/spaces"),
            &app.admin,
            Some(json!({"spaces": [{"space_id": HOME, "role": "reader"},
                                   {"space_id": HOME, "role": "editor"}]})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_device_moves_with_its_documents_and_search_entries() {
    let app = app();
    let path = format!("/api/devices/{}/space", app.flat_dev);
    // Not a member of the flat: not found. A reader member: forbidden.
    let r = app
        .send(
            Method::POST,
            &path,
            &app.home_ed,
            Some(json!({"space_id": HOME})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = app
        .send(
            Method::POST,
            &path,
            &app.both_rd,
            Some(json!({"space_id": HOME})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    // An editor of the flat only cannot move it into Home.
    let r = app
        .send(
            Method::POST,
            &path,
            &app.flat_ed,
            Some(json!({"space_id": HOME})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    // The device's space cannot change through the edit form.
    let r = app
        .send(
            Method::PUT,
            &format!("/api/devices/{}", app.flat_dev),
            &app.mover,
            Some(json!({"name": "Flat boiler", "space_id": HOME})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);

    assert!(app.search("flatsecretword", &app.home_ed).await.is_empty());
    let kitchen = app.home_location_of(app.home_dev);
    let moved = app
        .ok(
            Method::POST,
            &path,
            &app.mover,
            Some(json!({"space_id": HOME, "location_id": kitchen})),
        )
        .await;
    assert_eq!(moved["documents"], json!([app.flat_doc]));
    {
        let conn = app.db.connect().unwrap();
        let d = devices::get(&conn, app.flat_dev).unwrap();
        assert_eq!((d.space_id, d.location_id), (HOME, Some(kitchen)));
        assert_eq!(documents::get(&conn, app.flat_doc).unwrap().space_id, HOME);
    }
    app.state.search.sync().unwrap();
    assert_eq!(
        app.search("flatsecretword", &app.home_ed).await,
        [app.flat_doc]
    );
    assert!(app.search("flatsecretword", &app.flat_ed).await.is_empty());
    assert_eq!(
        app.get(&format!("/api/documents/{}", app.flat_doc), &app.flat_ed)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // A document shared with a device that stays behind blocks the move.
    {
        let conn = app.db.connect().unwrap();
        documents::link(&conn, app.home_dev, app.flat_doc).unwrap();
    }
    let r = app
        .send(
            Method::POST,
            &path,
            &app.mover,
            Some(json!({"space_id": app.flat})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
}

/// `last_used_at` records only a request the token was
/// accepted for, not a bearer sent to a route that ignores it.
#[tokio::test]
async fn a_token_sent_where_it_is_not_used_stays_unused() {
    let app = app();
    let used = |token: &str| -> Option<i64> {
        let conn = app.db.connect().unwrap();
        conn.query_row(
            "SELECT last_used_at FROM api_tokens WHERE token_hash = ?1",
            [hash_token(token)],
            |r| r.get(0),
        )
        .unwrap()
    };
    let r = app.get("/api/health", &app.home_ed).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(used(&app.home_ed), None);
    app.ok(Method::GET, "/api/devices", &app.home_ed, None)
        .await;
    assert!(used(&app.home_ed).is_some());
}

// ------------------------------------------------ review fixes --

/// A user (with an API token) whose memberships an admin set.
fn person(app: &App, name: &str, role: Role, spaces: &[(i64, Role)]) -> (i64, String) {
    let id = user(&app.db, name, role, spaces);
    (id, token(&app.db, id, Scope::Api))
}

/// A membership does not freeze the user's role.
/// A reader added the default way (and one an admin made a member) writes
/// once promoted and reads again once demoted; a reader membership an
/// admin set on purpose keeps an editor to reading there.
#[tokio::test]
async fn promoted_readers_write_in_their_spaces() {
    let app = app();
    // Added like any new user: joins the first space.
    let (pete, pete_t) = {
        let conn = app.db.connect().unwrap();
        let u = manualhive_db::users::create(&conn, "pete", None, "x", Role::Reader).unwrap();
        (u.id, token(&app.db, u.id, Scope::Api))
    };
    // The admin makes pete a member of the flat through the API, as the
    // People page does now ("Member").
    app.ok(
        Method::PUT,
        &format!("/api/users/{pete}/spaces"),
        &app.admin,
        Some(json!({"spaces": [{"space_id": HOME, "role": "editor"},
                               {"space_id": app.flat, "role": "editor"}]})),
    )
    .await;
    let add = |space: i64, name: &str| json!({"name": name, "space_id": space});
    let r = app
        .send(
            Method::POST,
            "/api/devices",
            &pete_t,
            Some(add(HOME, "Kettle")),
            &[],
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "a reader reads: {}",
        r.text
    );
    let spaces = app.ok(Method::GET, "/api/spaces", &pete_t, None).await;
    assert!(
        spaces
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["role"] == "reader"),
        "{spaces}"
    );

    // Promoted: writes in both spaces.
    app.ok(
        Method::PATCH,
        &format!("/api/users/{pete}"),
        &app.admin,
        Some(json!({"role": "editor"})),
    )
    .await;
    for (space, name) in [(HOME, "Kettle"), (app.flat, "Flat kettle")] {
        let r = app
            .send(
                Method::POST,
                "/api/devices",
                &pete_t,
                Some(add(space, name)),
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{name}: {}", r.text);
    }
    let r = app
        .send(
            Method::PUT,
            &format!("/api/tasks/{}", app.home_task),
            &pete_t,
            Some(json!({"title": "Clean the filters", "every": 2, "unit": "month"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    // Demoted: reads again everywhere.
    app.ok(
        Method::PATCH,
        &format!("/api/users/{pete}"),
        &app.admin,
        Some(json!({"role": "reader"})),
    )
    .await;
    let r = app
        .send(
            Method::POST,
            "/api/devices",
            &pete_t,
            Some(add(HOME, "Toaster")),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);

    // An explicit "read only" membership holds whatever the role.
    let (_, ruth_t) = person(
        &app,
        "ruth",
        Role::Reader,
        &[(HOME, Role::Editor), (app.flat, Role::Reader)],
    );
    let ruth = {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::by_username(&conn, "ruth")
            .unwrap()
            .unwrap()
            .id
    };
    app.ok(
        Method::PATCH,
        &format!("/api/users/{ruth}"),
        &app.admin,
        Some(json!({"role": "editor"})),
    )
    .await;
    let r = app
        .send(
            Method::POST,
            "/api/devices",
            &ruth_t,
            Some(add(HOME, "Ruth's kettle")),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let r = app
        .send(
            Method::POST,
            "/api/devices",
            &ruth_t,
            Some(add(app.flat, "No")),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.body["error"], "space_read_only");
}

/// Saving a link never moves a document out of a
/// space; the same URL in another space is a separate document (no
/// oracle); an Inbox document moves only for an editor of both spaces,
/// and a house essential it leaves behind no longer points at it.
#[tokio::test]
async fn links_and_inbox_documents_move_only_for_editors_of_both_spaces() {
    let app = app();
    let (_, rex) = person(
        &app,
        "rex",
        Role::Editor,
        &[(HOME, Role::Editor), (app.flat, Role::Reader)],
    );
    let url = "https://example.com/flat/boiler-manual";
    // A link in the flat's Inbox.
    let r = app
        .send(
            Method::POST,
            "/api/links",
            &app.flat_ed,
            Some(json!({"url": url})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let flat_link = r.body["document"]["id"].as_i64().unwrap();
    let essential = app
        .ok(
            Method::POST,
            "/api/house-essentials",
            &app.flat_ed,
            Some(json!({"title": "Boiler", "document_id": flat_link, "space_id": app.flat})),
        )
        .await["id"]
        .as_i64()
        .unwrap();

    // A member of Home only saves the same URL: a new Home document, as
    // if no other space had it.
    let r = app
        .send(
            Method::POST,
            "/api/links",
            &app.home_ed,
            Some(json!({"url": url})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let home_link = r.body["document"]["id"].as_i64().unwrap();
    assert_ne!(home_link, flat_link);
    assert_eq!(r.body["document"]["space_id"], HOME);

    // A reader of the flat saving it for a Home device: the Home copy is
    // used, the flat's document stays where it is.
    let r = app
        .send(
            Method::POST,
            "/api/links",
            &rex,
            Some(json!({"url": url, "device_id": app.home_dev})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["document"]["id"], home_link);
    let space_of = |id: i64| {
        documents::get(&app.db.connect().unwrap(), id)
            .unwrap()
            .space_id
    };
    assert_eq!(space_of(flat_link), app.flat);

    // Filing the flat's Inbox document under a Home device: refused for a
    // reader of the flat (directly and through the Inbox), 404 for a
    // member of Home only.
    let link_path = format!("/api/devices/{}/documents/{flat_link}", app.home_dev);
    let r = app.send(Method::PUT, &link_path, &rex, None, &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.body["error"], "space_read_only");
    let r = app
        .send(
            Method::POST,
            &format!("/api/inbox/{flat_link}/accept"),
            &rex,
            Some(json!({"device_id": app.home_dev})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    let r = app
        .send(Method::PUT, &link_path, &app.home_ed, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    assert_eq!(space_of(flat_link), app.flat);
    let ess = app
        .ok(
            Method::GET,
            &format!("/api/house-essentials/{essential}"),
            &app.flat_ed,
            None,
        )
        .await;
    assert_eq!(ess["document_id"], flat_link);

    // An editor of both files it: it moves to Home, and the flat's house
    // essential keeps its text but no longer points into Home.
    let r = app
        .send(Method::PUT, &link_path, &app.mover, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert_eq!(space_of(flat_link), HOME);
    let ess = app
        .ok(
            Method::GET,
            &format!("/api/house-essentials/{essential}"),
            &app.flat_ed,
            None,
        )
        .await;
    assert_eq!(ess["title"], "Boiler");
    assert_eq!(ess["document_id"], Value::Null);
}

/// A small photo for the nameplate upload.
fn photo() -> Vec<u8> {
    let img = image::RgbImage::from_fn(64, 48, |x, y| {
        image::Rgb([(x * 4) as u8, (y * 5) as u8, 77])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// The same nameplate photo waiting in a space the caller
/// cannot see is not returned (no draft, text or matches): 409
/// `stored_elsewhere`.
#[tokio::test]
async fn a_nameplate_photo_of_another_space_is_not_shown() {
    let app = app();
    let bytes = photo();
    let r = app
        .post_file(
            "/api/nameplates",
            &app.flat_ed,
            "plate.png",
            "image/png",
            &bytes,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let draft = r.body["drafts"][0]["id"].as_i64().unwrap();
    let r = app
        .post_file(
            "/api/nameplates",
            &app.home_ed,
            "plate.png",
            "image/png",
            &bytes,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.body["error"], "stored_elsewhere");
    assert!(r.body.get("drafts").is_none(), "{}", r.text);
    assert!(!r.text.contains(&format!("\"id\":{draft}")), "{}", r.text);
    // A member of the flat gets the waiting draft back.
    let r = app
        .post_file(
            "/api/nameplates",
            &app.mover,
            "plate.png",
            "image/png",
            &bytes,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["drafts"][0]["id"], draft);
    // An editor who only reads the flat cannot accept
    // the flat's draft, so it is not handed out either: 409, read only.
    let (_, ro) = person(
        &app,
        "rolf",
        Role::Editor,
        &[(HOME, Role::Editor), (app.flat, Role::Reader)],
    );
    let r = app
        .post_file(
            "/api/nameplates",
            &ro,
            "plate.png",
            "image/png",
            &bytes,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.body["error"], "stored_read_only");
    assert!(
        r.body["message"]
            .as_str()
            .unwrap()
            .contains("read only there")
    );
    assert!(r.body.get("drafts").is_none(), "{}", r.text);
}

/// Tasks are assigned only to people who see the device's
/// space, and the list offers only them; brands of another space's
/// devices are not listed.
#[tokio::test]
async fn assignees_and_brands_stay_in_their_space() {
    let app = app();
    let names = |v: &Value| -> Vec<String> {
        let mut n: Vec<String> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap().to_owned())
            .collect();
        n.sort();
        n
    };
    let home = app
        .ok(
            Method::GET,
            &format!("/api/assignees?device={}", app.home_dev),
            &app.home_ed,
            None,
        )
        .await;
    assert_eq!(names(&home), ["boss", "hanna", "mo", "rita"]);
    let flat = app
        .ok(
            Method::GET,
            &format!("/api/assignees?space={}", app.flat),
            &app.mover,
            None,
        )
        .await;
    assert_eq!(names(&flat), ["boss", "fritz", "mo", "rita"]);
    // Without a device or space: people who share one of the caller's.
    let mine = app
        .ok(Method::GET, "/api/assignees", &app.home_ed, None)
        .await;
    assert_eq!(names(&mine), ["boss", "hanna", "mo", "rita"]);
    for path in [
        format!("/api/assignees?device={}", app.flat_dev),
        format!("/api/assignees?space={}", app.flat),
    ] {
        let r = app.get(&path, &app.home_ed).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}: {}", r.text);
    }
    // Assigning a Home task to a member of the flat only: refused.
    let fritz = {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::by_username(&conn, "fritz")
            .unwrap()
            .unwrap()
            .id
    };
    let task = json!({"title": "Descale", "every": 1, "unit": "month", "assignee_id": fritz});
    let r = app
        .send(
            Method::POST,
            &format!("/api/devices/{}/tasks", app.home_dev),
            &app.home_ed,
            Some(task.clone()),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = app
        .send(
            Method::PUT,
            &format!("/api/tasks/{}", app.home_task),
            &app.home_ed,
            Some(task),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = app
        .send(
            Method::POST,
            &format!("/api/devices/{}/tasks", app.flat_dev),
            &app.mover,
            Some(json!({"title": "Descale", "every": 1, "unit": "month", "assignee_id": fritz})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);

    // Brands: a brand only the flat uses is not listed in Home.
    app.ok(
        Method::PUT,
        &format!("/api/devices/{}", app.flat_dev),
        &app.flat_ed,
        Some(json!({"name": "Flat boiler", "brand": "Vaillant"})),
    )
    .await;
    let brands = |v: Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|b| b["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert!(brands(app.ok(Method::GET, "/api/brands", &app.home_ed, None).await).is_empty());
    assert_eq!(
        brands(app.ok(Method::GET, "/api/brands", &app.flat_ed, None).await),
        ["Vaillant"]
    );
    assert_eq!(
        brands(app.ok(Method::GET, "/api/brands", &app.admin, None).await),
        ["Vaillant"]
    );

    // A brand no device uses stays in every picker (it
    // tells nothing about any space); one used in both spaces is listed
    // in both.
    {
        let conn = app.db.connect().unwrap();
        manualhive_db::brands::get_or_create(&conn, "Miele").unwrap();
    }
    app.ok(
        Method::PUT,
        &format!("/api/devices/{}", app.home_dev),
        &app.home_ed,
        Some(json!({"name": "Dishwasher", "brand": "Vaillant"})),
    )
    .await;
    for token in [&app.home_ed, &app.flat_ed, &app.both_rd, &app.admin] {
        assert_eq!(
            brands(app.ok(Method::GET, "/api/brands", token, None).await),
            ["Miele", "Vaillant"]
        );
    }
    app.ok(
        Method::PUT,
        &format!("/api/devices/{}", app.home_dev),
        &app.home_ed,
        Some(json!({"name": "Dishwasher", "brand": "Bosch"})),
    )
    .await;
    assert_eq!(
        brands(app.ok(Method::GET, "/api/brands", &app.flat_ed, None).await),
        ["Miele", "Vaillant"]
    );
}

/// With one space, editors and readers see every brand,
/// used or not, as before spaces existed.
#[tokio::test]
async fn a_single_space_install_lists_every_brand() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    let router = router(state);
    {
        let conn = db.connect().unwrap();
        for name in ["Bosch", "Miele", "Siemens"] {
            manualhive_db::brands::get_or_create(&conn, name).unwrap();
        }
        let bosch = manualhive_db::brands::resolve(&conn, "Bosch")
            .unwrap()
            .unwrap();
        let dev = devices::create(
            &conn,
            HOME,
            &devices::DeviceInput {
                name: "Dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap();
        conn.execute(
            "UPDATE devices SET brand_id = ?1 WHERE id = ?2",
            (bosch.id, dev.id),
        )
        .unwrap();
    }
    for role in [Role::Editor, Role::Reader] {
        let id = user(&db, &format!("u{role:?}"), role, &[(HOME, Role::Editor)]);
        let t = token(&db, id, Scope::Api);
        let req = Request::builder()
            .uri("/api/brands")
            .header(header::AUTHORIZATION, format!("Bearer {t}"))
            .body(Body::empty())
            .unwrap();
        let res = router.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let mut names: Vec<&str> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["Bosch", "Miele", "Siemens"], "{role:?}");
    }
}
