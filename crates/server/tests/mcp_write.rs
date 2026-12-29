//! The MCP tools that add and edit (`mcp-write` tokens) against the real
//! router and a real SQLite file: who is offered them, adding by address
//! and by one-time upload, devices, and what they must never do (delete,
//! touch or name a receipt, reach another space, outlive the token).

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use axum::{Json, Router};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, locations, outbound, users};
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PDF: &[u8] = b"%PDF-1.4\n% a manual for the tests\n%%EOF\n";

struct App {
    router: Router,
    db: Database,
    _dir: tempfile::TempDir,
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        max_upload_bytes: 64 * 1024,
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let conn = db.connect().unwrap();
    manualhive_db::settings::set(&conn, "mcp", &json!({"enabled": true})).unwrap();
    App {
        router: router(AppState::new(config, db.clone()).unwrap()),
        db,
        _dir: dir,
    }
}

impl App {
    fn conn(&self) -> manualhive_db::rusqlite::Connection {
        self.db.connect().unwrap()
    }

    fn token(&self, name: &str, role: Role, scope: Scope) -> (i64, String) {
        let conn = self.conn();
        let user = match users::by_username(&conn, name).unwrap() {
            Some(u) => u,
            None => users::create(&conn, name, None, "x", role).unwrap(),
        };
        let (token, prefix) = new_api_token();
        let t = api_tokens::create_scoped(
            &conn,
            user.id,
            "t",
            &hash_token(&token),
            &prefix,
            None,
            scope,
        )
        .unwrap();
        (t.id, token)
    }

    fn admin(&self) -> String {
        self.token("boss", Role::Admin, Scope::McpWrite).1
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn rpc(&self, bearer: &str, method: &str, params: Value) -> Value {
        let (status, body) = self
            .send(
                Request::post("/mcp")
                    .header(header::HOST, "hive.example")
                    .header(header::ACCEPT, "application/json, text/event-stream")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                    .body(Body::from(
                        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn tools(&self, bearer: &str) -> Vec<Value> {
        self.rpc(bearer, "tools/list", json!({})).await["result"]["tools"]
            .as_array()
            .unwrap()
            .clone()
    }

    async fn call(&self, bearer: &str, name: &str, args: Value) -> Value {
        let r = self
            .rpc(
                bearer,
                "tools/call",
                json!({"name": name, "arguments": args}),
            )
            .await;
        assert!(r["error"].is_null(), "{r}");
        r["result"].clone()
    }

    async fn ok(&self, bearer: &str, name: &str, args: Value) -> Value {
        let r = self.call(bearer, name, args).await;
        assert_ne!(r["isError"], true, "{r}");
        r["structuredContent"].clone()
    }

    async fn err(&self, bearer: &str, name: &str, args: Value) -> String {
        let r = self.call(bearer, name, args).await;
        assert_eq!(r["isError"], true, "{r}");
        r["content"][0]["text"].as_str().unwrap().to_owned()
    }

    async fn put(&self, url: &str, body: &[u8]) -> (StatusCode, Value) {
        let path = &url[url.find("/mcp/upload/").unwrap()..];
        self.send(Request::put(path).body(Body::from(body.to_vec())).unwrap())
            .await
    }

    fn doc(&self, n: u32, t: DocType, space: i64) -> i64 {
        documents::insert_or_get(
            &self.conn(),
            &NewDocument {
                space_id: space,
                sha256: format!("{n:064x}"),
                size: 10,
                mime: "application/pdf".into(),
                original_filename: format!("file{n}.pdf"),
                title: Some(format!("Paper {n}")),
                doc_type: t,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id
    }
}

const WRITE_TOOLS: [&str; 6] = [
    "list_manuals",
    "add_manual_from_url",
    "request_manual_upload",
    "update_manual",
    "create_device",
    "update_device",
];

#[tokio::test]
async fn only_write_tokens_of_editors_are_offered_the_write_tools() {
    let app = app();
    let admin = app.admin();
    let tools = app.tools(&admin).await;
    for name in WRITE_TOOLS {
        assert!(tools.iter().any(|t| t["name"] == name), "{name}");
    }
    let hints = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap()["annotations"].clone();
    assert_eq!(hints("search_manuals")["readOnlyHint"], true);
    assert_eq!(hints("create_device")["readOnlyHint"], false);
    assert_eq!(hints("create_device")["destructiveHint"], false);
    assert_eq!(hints("update_device")["destructiveHint"], true);
    assert_eq!(hints("add_manual_from_url")["openWorldHint"], true);
    assert!(
        !tools
            .iter()
            .any(|t| t["name"].as_str().unwrap().contains("delete"))
    );

    for (who, role, scope) in [
        ("ed", Role::Editor, Scope::Mcp),
        ("boss", Role::Admin, Scope::Mcp),
        ("rd", Role::Reader, Scope::McpWrite),
    ] {
        let (_, t) = app.token(who, role, scope);
        assert_eq!(app.tools(&t).await.len(), 4, "{who}");
        let r = app
            .rpc(
                &t,
                "tools/call",
                json!({"name": "create_device", "arguments": {"name": "X"}}),
            )
            .await;
        assert!(r["error"].is_object(), "{who}: {r}");
    }
    assert!(devices::all(&app.conn()).unwrap().is_empty());

    // The new scopes open nothing else.
    for scope in [Scope::McpWrite, Scope::Webdav] {
        let (_, t) = app.token("boss", Role::Admin, scope);
        let (status, body) = app
            .send(
                Request::get("/api/devices")
                    .header(header::AUTHORIZATION, format!("Bearer {t}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "token_scope", "{body}");
    }
}

#[tokio::test]
async fn devices_are_added_once_and_edited_field_by_field() {
    let app = app();
    let t = app.admin();
    locations::create(&app.conn(), DEFAULT_SPACE_ID, None, "Kitchen").unwrap();
    let args = json!({"name": "Dishwasher", "brand": "Bosch", "model": "SMV4HCX48E", "location": "kitchen"});
    let made = app.ok(&t, "create_device", args.clone()).await;
    let id = made["device"]["id"].as_i64().unwrap();
    assert_eq!(made["link"], format!("http://hive.example/device/{id}"));
    let e = app.err(&t, "create_device", args).await;
    assert!(e.contains("already a device"), "{e}");
    let e = app
        .err(
            &t,
            "create_device",
            json!({"name": "Oven", "location": "Küche"}),
        )
        .await;
    assert!(e.contains("Rooms: Kitchen"), "{e}");
    assert_eq!(
        locations::all(&app.conn()).unwrap().len(),
        1,
        "nothing half-made"
    );
    app.ok(
        &t,
        "create_device",
        json!({"name": "Boiler", "location": "Basement", "create_location": true}),
    )
    .await;

    // Facts a tool does not know keep their value.
    {
        let conn = app.conn();
        let mut custom = serde_json::Map::new();
        custom.insert("hardness".into(), json!(3));
        let d = devices::get(&conn, id).unwrap();
        devices::update(
            &conn,
            id,
            &DeviceInput {
                name: d.name,
                brand_id: d.brand_id,
                location_id: d.location_id,
                model: d.model,
                price_cents: Some(64_900),
                custom_fields: custom,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let r = app
        .ok(
            &t,
            "update_device",
            json!({"device": "the dishwasher", "serial": "FD 1", "model": "", "purchase_date": "2024-03-01"}),
        )
        .await;
    let changed: Vec<&str> = r["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert_eq!(changed, ["model", "serial", "purchase_date"]);
    assert!(
        r["changed"][0]["before"]["text"]
            .as_str()
            .unwrap()
            .contains("SMV4HCX48E")
    );
    let d = devices::get(&app.conn(), id).unwrap();
    assert_eq!(
        (d.serial.as_deref(), d.model.as_deref(), d.price_cents),
        (Some("FD 1"), None, Some(64_900))
    );
    assert_eq!(d.custom_fields["hardness"], 3);
    assert!(d.location_id.is_some());

    for bad in [
        json!({"device": id.to_string()}),
        json!({"device": id.to_string(), "name": ""}),
        json!({"device": id.to_string(), "purchase_date": "yesterday"}),
        json!({"device": id.to_string(), "price": "1"}),
        json!({"device": "9999", "serial": "x"}),
    ] {
        app.err(&t, "update_device", bad).await;
    }
}

#[tokio::test]
async fn a_file_is_uploaded_once_through_its_address() {
    let app = app();
    let (token_id, t) = app.token("boss", Role::Admin, Scope::McpWrite);
    app.ok(&t, "create_device", json!({"name": "Dishwasher"}))
        .await;
    let ask =
        json!({"filename": "../../dish'; rm.pdf", "title": "User manual", "device": "dishwasher"});
    let r = app.ok(&t, "request_manual_upload", ask.clone()).await;
    let url = r["upload_url"].as_str().unwrap();
    assert!(url.starts_with("http://hive.example/mcp/upload/"), "{url}");
    assert!(!r["curl"].as_str().unwrap().contains("rm.pdf"));

    let (status, body) = app.put(url, PDF).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["manual_id"].as_i64().unwrap();
    let doc = documents::get(&app.conn(), id).unwrap();
    assert_eq!(doc.title.as_deref(), Some("User manual"));
    assert_eq!(doc.doc_type, DocType::Manual);
    assert!(!doc.original_filename.contains('/'));
    assert_eq!(documents::devices_of(&app.conn(), id).unwrap().len(), 1);
    assert_eq!(app.put(url, PDF).await.0, StatusCode::NOT_FOUND, "used");

    // The same file again: nothing new, nothing renamed.
    let again = app
        .ok(
            &t,
            "request_manual_upload",
            json!({"filename": "b.pdf", "title": "Other"}),
        )
        .await;
    let (status, body) = app.put(again["upload_url"].as_str().unwrap(), PDF).await;
    assert_eq!((status, &body["created"]), (StatusCode::OK, &json!(false)));
    let doc = documents::get(&app.conn(), id).unwrap();
    assert_eq!(doc.title.as_deref(), Some("User manual"));

    for (bytes, want) in [
        (vec![b'x'; 4096], StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (Vec::new(), StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (
            [PDF, &vec![b' '; 70 * 1024]].concat(),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let r = app.ok(&t, "request_manual_upload", ask.clone()).await;
        let (status, _) = app.put(r["upload_url"].as_str().unwrap(), &bytes).await;
        assert_eq!(status, want);
    }
    // An address does not outlive its token.
    let r = app.ok(&t, "request_manual_upload", ask).await;
    api_tokens::revoke(&app.conn(), token_id).unwrap();
    let (status, _) = app
        .put(r["upload_url"].as_str().unwrap(), b"%PDF-1.4 new")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(documents::all(&app.conn()).unwrap().len(), 1);
}

#[tokio::test]
async fn a_manual_is_added_from_its_address_by_the_url_import_rules() {
    let app = app();
    let t = app.admin();
    let web = Router::new()
        .route("/m.pdf", get(|| async { PDF.to_vec() }))
        .route("/page", get(|| async { axum::response::Html("<html>") }))
        .route("/json", get(|| async { Json(json!({})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, web).await.unwrap() });
    let url = format!("{base}/m.pdf");

    // Home-network addresses stay refused unless an admin allows them.
    let e = app
        .err(&t, "add_manual_from_url", json!({"url": url}))
        .await;
    assert!(e.contains("loopback"), "{e}");
    outbound::set_allow_private(&app.conn(), true).unwrap();
    app.ok(&t, "create_device", json!({"name": "Oven"})).await;
    let r = app
        .ok(
            &t,
            "add_manual_from_url",
            json!({"url": url, "title": "Oven manual", "device": "oven", "type": "installation"}),
        )
        .await;
    assert_eq!(r["created"], true);
    let id = r["manual"]["id"].as_i64().unwrap();
    let doc = documents::get(&app.conn(), id).unwrap();
    assert_eq!(doc.doc_type, DocType::Installation);
    assert_eq!(doc.provenance.source_url.as_deref(), Some(url.as_str()));
    assert_eq!(documents::devices_of(&app.conn(), id).unwrap().len(), 1);
    let e = app
        .err(
            &t,
            "add_manual_from_url",
            json!({"url": format!("{base}/page")}),
        )
        .await;
    assert!(e.contains("web page"), "{e}");
    assert!(
        outbound::list(&app.conn(), 10, None, Some("url_import"))
            .unwrap()
            .len()
            >= 2
    );
    outbound::set_features(&app.conn(), &[("url_import".into(), false)]).unwrap();
    let e = app
        .err(&t, "add_manual_from_url", json!({"url": url}))
        .await;
    assert!(e.contains("switched off"), "{e}");
}

#[tokio::test]
async fn receipts_stay_out_of_reach() {
    let app = app();
    let t = app.admin();
    let manual = app.doc(1, DocType::Other, DEFAULT_SPACE_ID);
    let receipt = app.doc(2, DocType::Receipt, DEFAULT_SPACE_ID);
    let r = app.ok(&t, "list_manuals", json!({"unfiled": true})).await;
    assert_eq!(r["total"], 1);
    assert_eq!(r["manuals"][0]["id"], manual);
    app.ok(&t, "create_device", json!({"name": "Oven"})).await;
    app.ok(
        &t,
        "update_manual",
        json!({"manual": manual, "title": "Oven", "type": "manual", "device": "oven"}),
    )
    .await;
    let listed = |args| app.ok(&t, "list_manuals", args);
    assert_eq!(listed(json!({"unfiled": true})).await["total"], 0);
    assert_eq!(listed(json!({"device": "oven"})).await["total"], 1);
    assert_eq!(listed(json!({"query": "OVEN"})).await["total"], 1);
    assert_eq!(listed(json!({"query": "fridge"})).await["total"], 0);

    let e = app
        .err(
            &t,
            "update_manual",
            json!({"manual": receipt, "type": "manual"}),
        )
        .await;
    assert!(e.contains("no manual number"), "{e}");
    app.err(
        &t,
        "update_manual",
        json!({"manual": manual, "type": "receipt"}),
    )
    .await;
    app.err(&t, "update_manual", json!({"manual": manual}))
        .await;

    // Sending a receipt's own bytes neither names nor retypes it.
    let up = app
        .ok(&t, "request_manual_upload", json!({"filename": "r.pdf"}))
        .await;
    let (_, body) = app.put(up["upload_url"].as_str().unwrap(), PDF).await;
    let id = body["manual_id"].as_i64().unwrap();
    app.conn()
        .execute(
            "UPDATE documents SET doc_type = 'receipt', title = 'Secret shop' WHERE id = ?1",
            [id],
        )
        .unwrap();
    let up = app
        .ok(
            &t,
            "request_manual_upload",
            json!({"filename": "r.pdf", "device": "oven"}),
        )
        .await;
    let (status, body) = app.put(up["upload_url"].as_str().unwrap(), PDF).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!body.to_string().contains("Secret"), "{body}");
    let doc = documents::get(&app.conn(), id).unwrap();
    assert_eq!(doc.doc_type, DocType::Receipt);
    assert!(documents::devices_of(&app.conn(), id).unwrap().is_empty());
}

#[tokio::test]
async fn an_editor_writes_only_in_its_spaces() {
    let app = app();
    let (_, t) = app.token("ed", Role::Editor, Scope::McpWrite);
    let conn = app.conn();
    let flat = manualhive_db::spaces::create(&conn, "Flat").unwrap().id;
    let hidden = devices::create(
        &conn,
        flat,
        &DeviceInput {
            name: "Heater".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    locations::create(&conn, flat, None, "Attic").unwrap();
    let doc = app.doc(7, DocType::Manual, flat);
    app.err(
        &t,
        "update_device",
        json!({"device": hidden.to_string(), "serial": "x"}),
    )
    .await;
    app.err(&t, "update_manual", json!({"manual": doc, "title": "x"}))
        .await;
    let e = app
        .err(
            &t,
            "create_device",
            json!({"name": "Lamp", "location": "Attic"}),
        )
        .await;
    assert!(!e.contains("Attic"), "{e}");
    assert_eq!(devices::get(&conn, hidden).unwrap().serial, None);
}
