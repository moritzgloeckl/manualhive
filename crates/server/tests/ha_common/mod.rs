//! The fake Home Assistant WebSocket server and the router harness shared
//! by the Home Assistant tests.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::Database;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

pub const HA_TOKEN: &str = "ha-llat-5c1d9e0b7a";

/// What the fake Home Assistant does.
#[derive(Clone)]
pub struct Fake {
    pub token: String,
    pub devices: Value,
    pub areas: Value,
    /// Send unknown message shapes before every answer.
    pub noise: bool,
    /// Answer the device list with a message of this many bytes.
    pub huge: Option<usize>,
    /// The `auth_invalid` text (Home Assistant echoes nothing, but a
    /// hostile server could).
    pub invalid_message: String,
    /// Commands received (type), for "never writes to Home Assistant".
    pub seen: Arc<Mutex<Vec<String>>>,
    /// Wait this long before every message it sends (a slow server).
    pub delay: Option<Duration>,
    /// Read the `auth` message and never answer it.
    pub silent: bool,
    /// After `auth_required`, send pings and nothing else.
    pub ping_flood: bool,
}

pub fn registry() -> Value {
    json!([
        // Matched by model number (brand alias "Robert Bosch GmbH" → bosch).
        {"id": "ha-dishwasher", "config_entries": ["x"], "connections": [], "identifiers": [["home_connect", "1"]],
         "manufacturer": "Robert Bosch GmbH", "model": "Series 8 dishwasher", "model_id": "SMV8YCX03E",
         "name": "Dishwasher", "name_by_user": null, "area_id": "kitchen", "entry_type": null,
         "disabled_by": null, "sw_version": "1.2", "hw_version": null, "via_device_id": null,
         "labels": [], "created_at": 1700000000.0, "modified_at": 1700000001.0, "primary_config_entry": "x",
         "some_field_from_2030": {"nested": [1, 2, 3]}},
        // Matched by the code in parentheses; the device has no manual.
        {"id": "ha-washer", "manufacturer": "Miele", "model": "W1 (WWD320)", "model_id": null,
         "name": "Washer", "name_by_user": "Washing machine", "area_id": "basement"},
        // No device here.
        {"id": "ha-fridge", "manufacturer": "Liebherr", "model": "CNsfd 5723", "name": "Fridge",
         "area_id": "kitchen"},
        // Ignored: a service and a disabled device.
        {"id": "ha-sun", "manufacturer": null, "model": null, "name": "Sun", "entry_type": "service"},
        {"id": "ha-old", "manufacturer": "Acme", "model": "X", "name": "Old", "disabled_by": "user"},
        // Wrong types and missing fields are tolerated.
        {"id": "ha-odd", "manufacturer": 12, "model": {"a": 1}, "name": ["x"], "area_id": 3},
        // Unusable entries are skipped.
        {"name": "no id"},
        "not an object"
    ])
}

pub fn areas() -> Value {
    json!([
        {"area_id": "kitchen", "name": "Kitchen", "floor_id": null, "icon": null, "aliases": []},
        {"area_id": "basement", "name": "Basement"}
    ])
}

impl Fake {
    pub fn new() -> Self {
        Fake {
            token: HA_TOKEN.into(),
            devices: registry(),
            areas: areas(),
            noise: false,
            huge: None,
            invalid_message: "Invalid access token or password".into(),
            seen: Arc::new(Mutex::new(Vec::new())),
            delay: None,
            silent: false,
            ping_flood: false,
        }
    }

    /// Serves on 127.0.0.1; returns the base URL.
    pub async fn start(self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let fake = self.clone();
                tokio::spawn(async move {
                    let _ = fake.serve(tcp).await;
                });
            }
        });
        format!("http://{addr}")
    }

    pub async fn serve(self, tcp: tokio::net::TcpStream) -> Result<(), Box<dyn std::error::Error>> {
        let mut ws = tokio_tungstenite::accept_async(tcp).await?;
        send_noise(&mut ws, self.noise).await?;
        if let Some(d) = self.delay {
            tokio::time::sleep(d).await;
        }
        ws.send(Message::text(
            json!({"type": "auth_required", "ha_version": "2026.12.1"}).to_string(),
        ))
        .await?;
        if self.ping_flood {
            for i in 0u32..100_000 {
                ws.send(Message::Ping(i.to_be_bytes().to_vec().into()))
                    .await?;
            }
            return Ok(());
        }
        let auth: Value = loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => break serde_json::from_str(t.as_str())?,
                Some(Ok(_)) => continue,
                _ => return Ok(()),
            }
        };
        self.seen
            .lock()
            .unwrap()
            .push(auth["type"].as_str().unwrap_or("").to_owned());
        if self.silent {
            // Keep the connection open, answer nothing.
            while let Some(Ok(_)) = ws.next().await {}
            return Ok(());
        }
        if let Some(d) = self.delay {
            tokio::time::sleep(d).await;
        }
        if auth["access_token"] != self.token.as_str() {
            ws.send(Message::text(
                json!({"type": "auth_invalid", "message": self.invalid_message}).to_string(),
            ))
            .await?;
            return Ok(());
        }
        send_noise(&mut ws, self.noise).await?;
        ws.send(Message::text(
            json!({"type": "auth_ok", "ha_version": "2026.12.1"}).to_string(),
        ))
        .await?;
        while let Some(msg) = ws.next().await {
            let Message::Text(t) = msg? else { continue };
            let cmd: Value = serde_json::from_str(t.as_str())?;
            let kind = cmd["type"].as_str().unwrap_or("").to_owned();
            self.seen.lock().unwrap().push(kind.clone());
            let id = cmd["id"].clone();
            send_noise(&mut ws, self.noise).await?;
            let result = match kind.as_str() {
                "config/device_registry/list" => {
                    if let Some(n) = self.huge {
                        let pad = "x".repeat(n);
                        ws.send(Message::text(
                            json!({"id": id, "type": "result", "success": true,
                                   "result": [{"id": "big", "name": pad}]})
                            .to_string(),
                        ))
                        .await?;
                        continue;
                    }
                    self.devices.clone()
                }
                "config/area_registry/list" => self.areas.clone(),
                _ => {
                    ws.send(Message::text(
                        json!({"id": id, "type": "result", "success": false,
                               "error": {"code": "unknown_command", "message": "Unknown command."}})
                        .to_string(),
                    ))
                    .await?;
                    continue;
                }
            };
            // Coalesced: both an unrelated result and ours in one array.
            let answer = if self.noise {
                json!([
                    {"id": 77, "type": "result", "success": true, "result": null},
                    {"id": id, "type": "result", "success": true, "result": result}
                ])
            } else {
                json!({"id": id, "type": "result", "success": true, "result": result})
            };
            ws.send(Message::text(answer.to_string())).await?;
        }
        Ok(())
    }
}

pub type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// Unknown message shapes Home Assistant might send one day.
pub async fn send_noise(
    ws: &mut Ws,
    on: bool,
) -> Result<(), tokio_tungstenite::tungstenite::Error> {
    if !on {
        return Ok(());
    }
    ws.send(Message::text("this is not JSON")).await?;
    ws.send(Message::binary(vec![0u8, 1, 2])).await?;
    ws.send(Message::text(
        json!({"type": "event", "id": 99, "event": {"x": 1}}).to_string(),
    ))
    .await?;
    ws.send(Message::text(
        json!({"type": "brand_new_type", "payload": [1]}).to_string(),
    ))
    .await?;
    ws.send(Message::text("[1, 2, 3]")).await?;
    ws.send(Message::text("null")).await
}

pub struct App {
    pub router: Router,
    pub db: Database,
    pub _dir: tempfile::TempDir,
    pub admin: String,
    pub editor: String,
    pub reader: String,
}

pub struct Reply {
    pub status: StatusCode,
    pub json: Value,
    pub text: String,
}

pub fn token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

pub fn app_with(max_message: Option<usize>) -> App {
    app_with_timeout(max_message, None)
}

/// [`app_with`], with the Home Assistant session timeout lowered.
pub fn app_with_timeout(max_message: Option<usize>, timeout: Option<Duration>) -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let mut state = AppState::new(config, db.clone()).unwrap();
    if let Some(m) = max_message {
        state.ha_max_message = m;
    }
    if let Some(t) = timeout {
        state.ha_timeout = t;
    }
    App {
        router: router(state),
        admin: token(&db, "admin", Role::Admin),
        editor: token(&db, "ed", Role::Editor),
        reader: token(&db, "rd", Role::Reader),
        db,
        _dir: dir,
    }
}

impl App {
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        if !token.is_empty() {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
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
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Reply {
            status,
            json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            text,
        }
    }

    pub async fn ok(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Value {
        let r = self.call(method, path, token, body).await;
        assert!(r.status.is_success(), "{path}: {} {}", r.status, r.text);
        r.json
    }

    pub async fn connect(&self, url: &str) {
        self.ok(
            Method::PUT,
            "/api/settings/outbound",
            &self.admin,
            Some(json!({"features": {"integrations": true}})),
        )
        .await;
        self.ok(
            Method::PUT,
            "/api/settings/home-assistant",
            &self.admin,
            Some(json!({"url": url, "token": HA_TOKEN})),
        )
        .await;
    }

    pub fn ledger(&self) -> Vec<manualhive_db::outbound::OutboundRequest> {
        manualhive_db::outbound::list(&self.db.connect().unwrap(), 1000, None, None).unwrap()
    }

    /// A device (with a manual document when `manual`).
    pub fn device(
        &self,
        name: &str,
        brand: Option<&str>,
        model: Option<&str>,
        manual: bool,
    ) -> i64 {
        let conn = self.db.connect().unwrap();
        let brand_id = brand.map(|b| manualhive_db::brands::get_or_create(&conn, b).unwrap().id);
        let d = manualhive_db::devices::create(
            &conn,
            1,
            &manualhive_db::devices::DeviceInput {
                name: name.into(),
                brand_id,
                model: model.map(Into::into),
                ..Default::default()
            },
        )
        .unwrap();
        if manual {
            for (sha, doc_type) in [
                (format!("{:064x}", d.id), DocType::Manual),
                (format!("{:064x}", d.id + 1000), DocType::Receipt),
            ] {
                let (doc, _) = manualhive_db::documents::insert_or_get(
                    &conn,
                    &manualhive_db::documents::NewDocument {
                        space_id: 1,
                        sha256: sha,
                        size: 10,
                        mime: "application/pdf".into(),
                        original_filename: "m.pdf".into(),
                        title: None,
                        doc_type,
                        provenance: Default::default(),
                    },
                )
                .unwrap();
                manualhive_db::documents::link(&conn, d.id, doc.id).unwrap();
            }
        }
        d.id
    }
}

pub fn item<'a>(cov: &'a Value, ha_id: &str) -> &'a Value {
    cov["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == ha_id)
        .unwrap_or_else(|| panic!("{ha_id} not in {cov}"))
}
