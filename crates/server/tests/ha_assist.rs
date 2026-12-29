//! Home Assistant Assist against the real router, a real SQLite
//! file and a real Tantivy index:
//!
//! * Home Assistant's MCP client requests (recorded shapes,
//!   `tests/fixtures/ha_mcp_client.json`) replayed against the app-managed
//!   endpoint, each call well within HA's 30 s;
//! * the app-managed endpoint answers only the app's internal network,
//!   with tokens, while the admin switch is off; nothing of it outside the
//!   app;
//! * Supervisor discovery against a fake Supervisor: published once with a
//!   dedicated `mcp` token, reused across restarts, replaced when it stops
//!   working, respected when revoked, withdrawn when switched off, logged
//!   in the outbound ledger;
//! * voice-first results (spoken summary, then the link, then details) and
//!   the fuzzy device resolver through the tools, in English and German.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::routing::{delete, post};
use http_body_util::BodyExt;
use manualhive_core::config::IpNet;
use manualhive_core::{Config, DocType, Role};
use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, code_cards, consumables, devices, locations};
use manualhive_ingest::codecards::extract_cards;
use manualhive_search::fixtures::add_page;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::ha_app::{self, Outcome, Supervisor};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Home Assistant Core reaches apps from the hassio network's gateway.
const HA_CORE: &str = "172.30.32.1";
const HOME: &str = "192.168.1.5";
const APP_URL: &str = "http://local-manualhive:8099/mcp";

struct App {
    router: Router,
    state: AppState,
    db: Database,
    _dir: tempfile::TempDir,
    /// An `api` token of the first admin.
    admin: String,
}

fn config(dir: &std::path::Path, app: bool) -> Config {
    let mut c = Config {
        data_dir: dir.to_owned(),
        trusted_proxies: vec![IpNet::parse("172.30.32.2").unwrap()],
        ..Config::default()
    };
    if app {
        // What run.sh sets inside the app.
        c.mcp_networks = vec![IpNet::parse(HA_CORE).unwrap()];
        c.ha_mcp_discovery = true;
        c.ha_mcp_url = Some(APP_URL.into());
    }
    c
}

fn user(db: &Database, name: &str, role: Role) -> i64 {
    let conn = db.connect().unwrap();
    manualhive_db::users::create(&conn, name, None, "x", role)
        .unwrap()
        .id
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

/// A household: a Bosch dishwasher in the Küche whose manual explains E24,
/// a washing machine in the Keller; `admin`: whether the first admin
/// exists yet.
fn app_with(app: bool, admin: bool) -> App {
    app_with_config(app, admin, |_| {})
}

fn app_with_config(app: bool, admin: bool, change: impl FnOnce(&mut Config)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path(), app);
    change(&mut config);
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    {
        let conn = db.connect().unwrap();
        conn.execute("DELETE FROM synonym_groups", []).unwrap();
        let kitchen = locations::create(&conn, DEFAULT_SPACE_ID, None, "Küche").unwrap();
        let cellar = locations::create(&conn, DEFAULT_SPACE_ID, None, "Keller").unwrap();
        let bosch = manualhive_db::brands::get_or_create(&conn, "Bosch").unwrap();
        let dishwasher = devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &devices::DeviceInput {
                name: "Dishwasher".into(),
                location_id: Some(kitchen.id),
                brand_id: Some(bosch.id),
                model: Some("SMV4HCX48E".into()),
                serial: Some("FD 9901".into()),
                warranty_end: Some("2099-03-01".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &devices::DeviceInput {
                name: "Waschmaschine".into(),
                location_id: Some(cellar.id),
                ..Default::default()
            },
        )
        .unwrap();
        let manual = documents::insert_or_get(
            &conn,
            &NewDocument {
                space_id: DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 1),
                size: 1000,
                mime: "application/pdf".into(),
                original_filename: "dishwasher.pdf".into(),
                title: Some("Bosch dishwasher manual".into()),
                doc_type: DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        for (n, text) in [
            (1, "Contents\nSafety\nError codes"),
            (
                2,
                "Error codes\nE15 Water protection system has triggered.\n\
                 E24 Drain blocked – Clean the filters and the drain pump.",
            ),
        ] {
            add_page(&conn, manual, n, text, "en", false);
            code_cards::set_extracted(&conn, manual, n, &extract_cards(text, &[], None, None))
                .unwrap();
        }
        documents::link(&conn, dishwasher, manual).unwrap();
        consumables::create(
            &conn,
            dishwasher,
            &consumables::ConsumableInput {
                name: "Dishwasher salt".into(),
                part_number: Some("00311943".into()),
                shop_url: Some("https://shop.example/salt".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    state.search.sync().unwrap();
    let admin = if admin {
        let id = user(&db, "boss", Role::Admin);
        token(&db, id, Scope::Api)
    } else {
        String::new()
    };
    App {
        router: router(state.clone()),
        state,
        db,
        _dir: dir,
        admin,
    }
}

struct Reply {
    status: StatusCode,
    body: Value,
    text: String,
}

impl App {
    async fn post_mcp(&self, peer: &str, headers: &[(&str, String)], body: &Value) -> Reply {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(header::HOST, "local-manualhive:8099")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json");
        for (k, v) in headers {
            req = req.header(*k, v.as_str());
        }
        let mut req = req.body(Body::from(body.to_string())).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40000)));
        self.send(req).await
    }

    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "manualhive.local:8080")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.admin))
            .header(CSRF_HEADER, "1");
        let body = match body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            "127.0.0.1".parse().unwrap(),
            40000,
        )));
        self.send(req).await
    }

    /// A tool call as Home Assistant sends it (legacy era, after
    /// `initialize`), from Home Assistant Core's address.
    async fn call(&self, token: &str, name: &str, args: Value) -> Value {
        let r = self
            .post_mcp(
                HA_CORE,
                &[
                    ("authorization", format!("Bearer {token}")),
                    ("mcp-protocol-version", "2025-11-25".into()),
                ],
                &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                        "params": {"name": name, "arguments": args}}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.body["result"].clone()
    }

    fn ledger(&self) -> Vec<(String, String, String)> {
        let conn = self.db.connect().unwrap();
        let mut stmt = conn
            .prepare("SELECT feature, method, coalesce(url, '') FROM outbound_requests ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

// ---------------------------------------------------------- the Supervisor --

/// A request the fake Supervisor got: (method, path, Authorization header,
/// JSON body).
type Seen = (String, String, String, Value);

#[derive(Clone, Default)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Answer this status (with an error message) to every POST.
    fail: Arc<Mutex<Option<StatusCode>>>,
    /// Answer this status (with an error message) to every DELETE.
    fail_delete: Arc<Mutex<Option<StatusCode>>>,
}

impl Fake {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn auth_of(h: &HeaderMap) -> String {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// A fake Supervisor discovery API (the shapes of supervisor/api/
/// discovery.py: one message per app and service, its `uuid` kept when
/// the config changes).
async fn supervisor() -> (Supervisor, Fake) {
    let fake = Fake::default();
    let f1 = fake.clone();
    let f2 = fake.clone();
    let app = Router::new()
        .route(
            "/discovery",
            post(move |h: HeaderMap, Json(b): Json<Value>| {
                let f = f1.clone();
                async move {
                    f.seen
                        .lock()
                        .unwrap()
                        .push(("POST".into(), "/discovery".into(), auth_of(&h), b));
                    if let Some(status) = *f.fail.lock().unwrap() {
                        return (
                            status,
                            Json(json!({"result": "error", "message": "boom"})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"result": "ok", "data": {"uuid": "0f1e2d3c4b5a69788796a5b4c3d2e1f0"}})),
                    )
                }
            }),
        )
        .route(
            "/discovery/{uuid}",
            delete(move |h: HeaderMap, Path(uuid): Path<String>| {
                let f = f2.clone();
                async move {
                    f.seen.lock().unwrap().push((
                        "DELETE".into(),
                        format!("/discovery/{uuid}"),
                        auth_of(&h),
                        Value::Null,
                    ));
                    if let Some(status) = *f.fail_delete.lock().unwrap() {
                        return (
                            status,
                            Json(json!({"result": "error", "message": "boom"})),
                        );
                    }
                    (StatusCode::OK, Json(json!({"result": "ok", "data": {}})))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        Supervisor {
            base: url::Url::parse(&format!("http://{addr}")).unwrap(),
            token: "supervisor-secret".into(),
        },
        fake,
    )
}

// -------------------------------------------------------------- discovery --

#[tokio::test]
async fn discovery_publishes_a_dedicated_token_once_and_reuses_it() {
    let mut app = app_with(true, false);
    let (sup, fake) = supervisor().await;
    // Before the first account there is nobody to own the token.
    assert_eq!(
        ha_app::publish(&app.state, &sup, APP_URL).await.unwrap(),
        Outcome::NoOwner
    );
    assert!(fake.seen().is_empty());
    let boss = user(&app.db, "boss", Role::Admin);
    app.admin = token(&app.db, boss, Scope::Api);
    let second = user(&app.db, "deputy", Role::Admin);
    user(&app.db, "kid", Role::Reader);

    let out = ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    assert_eq!(
        out,
        Outcome::Published("0f1e2d3c4b5a69788796a5b4c3d2e1f0".into())
    );
    let seen = fake.seen();
    assert_eq!(seen.len(), 1);
    let (method, path, auth, body) = &seen[0];
    assert_eq!((method.as_str(), path.as_str()), ("POST", "/discovery"));
    assert_eq!(auth, "Bearer supervisor-secret");
    assert_eq!(body["service"], "mcp");
    assert_eq!(body["config"]["url"], APP_URL);
    let secret = body["config"]["token"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("mht_"), "an API token");
    // The token: scope mcp, owned by the oldest admin, named for the app.
    {
        let conn = app.db.connect().unwrap();
        let t = api_tokens::active_by_hash(&conn, &hash_token(&secret))
            .unwrap()
            .unwrap();
        assert_eq!(t.scope, "mcp");
        assert_eq!(t.user_id, boss);
        assert_eq!(t.name, ha_app::TOKEN_NAME);
    }
    // It works on /mcp from Home Assistant, and is never shown again.
    let res = app
        .call(&secret, "lookup_code", json!({"code": "E24"}))
        .await;
    assert_ne!(res["isError"], true, "{res}");
    let tokens = app.api(Method::GET, "/api/tokens", None).await;
    assert!(!tokens.text.contains(&secret));
    let settings = app.api(Method::GET, "/api/settings/mcp", None).await;
    assert!(!settings.text.contains(&secret));
    assert_eq!(
        settings.body["home_assistant_app"],
        json!({"networks": ["172.30.32.1/32"], "discovery": true, "published": true, "url": APP_URL}),
        "{}",
        settings.text
    );
    assert_eq!(
        settings.body["enabled"], false,
        "the admin switch stays off"
    );

    // A restart publishes again with the same token (the Supervisor keeps
    // one message per app and service).
    ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].3["config"]["token"], secret.as_str());
    let active = |app: &App| -> usize {
        let conn = app.db.connect().unwrap();
        api_tokens::list(&conn)
            .unwrap()
            .into_iter()
            .filter(|t| t.name == ha_app::TOKEN_NAME && t.revoked_at.is_none())
            .count()
    };
    assert_eq!(active(&app), 1);

    // Its owner disabled: the token stops working (404 like any other
    // token while the admin switch is off) and the next start replaces it
    // with one of another admin.
    app.db
        .connect()
        .unwrap()
        .execute("UPDATE users SET disabled = 1 WHERE id = ?1", [boss])
        .unwrap();
    let r = app
        .post_mcp(
            HA_CORE,
            &[("authorization", format!("Bearer {secret}"))],
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    let renewed = fake.seen()[2].3["config"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(renewed, secret);
    {
        let conn = app.db.connect().unwrap();
        let t = api_tokens::active_by_hash(&conn, &hash_token(&renewed))
            .unwrap()
            .unwrap();
        assert_eq!(t.user_id, second);
    }
    assert_eq!(active(&app), 1, "the old one is revoked");

    // An admin revokes it under Manage › MCP: respected at the next start.
    let id = {
        let conn = app.db.connect().unwrap();
        api_tokens::active_by_hash(&conn, &hash_token(&renewed))
            .unwrap()
            .unwrap()
            .id
    };
    app.db
        .connect()
        .unwrap()
        .execute("UPDATE users SET disabled = 0 WHERE id = ?1", [boss])
        .unwrap();
    let r = app
        .api(Method::DELETE, &format!("/api/tokens/{id}"), None)
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    assert_eq!(
        ha_app::publish(&app.state, &sup, APP_URL).await.unwrap(),
        Outcome::Revoked
    );
    assert_eq!(fake.seen().len(), 3, "nothing sent");
    assert_eq!(active(&app), 0);

    // Every request went through the ledger, never with its token.
    let ledger = app.ledger();
    assert_eq!(ledger.len(), 3, "{ledger:?}");
    for (feature, method, url) in &ledger {
        assert_eq!(feature, "ha_app");
        assert_eq!(method, "POST");
        assert!(url.ends_with("/discovery"), "{url}");
    }
    let conn = app.db.connect().unwrap();
    let dump: String = conn
        .query_row(
            "SELECT group_concat(coalesce(url,'') || coalesce(error,''), ' ') FROM outbound_requests",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!dump.contains("supervisor-secret") && !dump.contains("mht_"));
}

#[tokio::test]
async fn discovery_is_withdrawn_when_switched_off() {
    let app = app_with(true, true);
    let (sup, fake) = supervisor().await;
    // Nothing published yet: nothing to withdraw, nothing sent.
    assert_eq!(
        ha_app::withdraw(&app.state, &sup).await.unwrap(),
        Outcome::Nothing
    );
    assert!(fake.seen().is_empty());
    ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    let secret = fake.seen()[0].3["config"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        ha_app::withdraw(&app.state, &sup).await.unwrap(),
        Outcome::Withdrawn
    );
    let seen = fake.seen();
    assert_eq!(seen[1].0, "DELETE");
    assert_eq!(seen[1].1, "/discovery/0f1e2d3c4b5a69788796a5b4c3d2e1f0");
    assert_eq!(seen[1].2, "Bearer supervisor-secret");
    // The token no longer works; the secret and the state are gone.
    let r = app
        .post_mcp(
            HA_CORE,
            &[("authorization", format!("Bearer {secret}"))],
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    {
        let conn = app.db.connect().unwrap();
        assert_eq!(
            manualhive_db::integrations::secret(
                &conn,
                manualhive_db::integrations::HA_APP_MCP_TOKEN
            )
            .unwrap(),
            None
        );
    }
    assert_eq!(
        ha_app::withdraw(&app.state, &sup).await.unwrap(),
        Outcome::Nothing
    );
    // Switched on again: a fresh token.
    ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    let again = fake.seen().last().unwrap().3["config"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(again, secret);
    // A Supervisor failure is an error and nothing counts as published.
    *fake.fail.lock().unwrap() = Some(StatusCode::INTERNAL_SERVER_ERROR);
    let err = ha_app::publish(&app.state, &sup, APP_URL)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("500") && err.message.contains("boom"),
        "{err}"
    );
    assert_eq!(err.status, Some(500));
    assert!(!err.permanent());
    assert!(!err.message.contains("mht_"), "{err}");
}

/// Switching discovery off revokes the token even when the Supervisor
/// fails to remove the discovery.
#[tokio::test]
async fn withdraw_revokes_the_token_when_the_supervisor_fails() {
    let app = app_with(true, true);
    let (sup, fake) = supervisor().await;
    ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    let secret = fake.seen()[0].3["config"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    *fake.fail_delete.lock().unwrap() = Some(StatusCode::INTERNAL_SERVER_ERROR);
    let err = ha_app::withdraw(&app.state, &sup).await.unwrap_err();
    assert_eq!(err.status, Some(500));
    assert_eq!(fake.seen().last().unwrap().0, "DELETE");
    let r = app
        .post_mcp(
            HA_CORE,
            &[("authorization", format!("Bearer {secret}"))],
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let conn = app.db.connect().unwrap();
    assert_eq!(
        manualhive_db::integrations::secret(&conn, manualhive_db::integrations::HA_APP_MCP_TOKEN)
            .unwrap(),
        None
    );
    assert_eq!(ha_app::app_token_id(&conn).unwrap(), None);
    let hash = hash_token(&secret);
    assert!(
        api_tokens::active_by_hash(&conn, &hash).unwrap().is_none(),
        "revoked"
    );
    drop(conn);
    // Nothing is left to withdraw.
    assert_eq!(
        ha_app::withdraw(&app.state, &sup).await.unwrap(),
        Outcome::Nothing
    );
}

/// A stale published token with the app networks set is not served while
/// discovery is off.
#[tokio::test]
async fn app_only_path_needs_discovery_on() {
    let app = app_with_config(true, true, |c| c.ha_mcp_discovery = false);
    let secret = app_token(&app);
    let r = app
        .post_mcp(
            HA_CORE,
            &[("authorization", format!("Bearer {secret}"))],
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // The same request with discovery on is served.
    let on = app_with_config(true, true, |_| {});
    let secret = app_token(&on);
    let r = on
        .post_mcp(
            HA_CORE,
            &[("authorization", format!("Bearer {secret}"))],
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

/// The app's token, as [`ha_app::publish`] would create it.
fn app_token(app: &App) -> String {
    let conn = app.db.connect().unwrap();
    match ha_app::ensure_token(&conn).unwrap() {
        ha_app::TokenState::Ready(secret) => secret,
        other => panic!("{other:?}"),
    }
}

/// Fast retries for the tests.
const QUICK: ha_app::Backoff = ha_app::Backoff {
    first: Duration::from_millis(5),
    cap: Duration::from_millis(20),
    max_calls: 4,
    owner_checks: 3,
};

/// A permanent refusal (4xx) is tried once and logged once; a passing one
/// (5xx) is retried with a growing pause, a bounded number of times (one
/// ledger row each); waiting for the first account sends nothing.
#[tokio::test]
async fn supervisor_errors_back_off_and_stop() {
    let (sup, fake) = supervisor().await;
    // No account yet: checked a few times, nothing sent.
    let app = app_with(true, false);
    assert_eq!(
        ha_app::run(&app.state, &sup, &QUICK).await.unwrap(),
        Outcome::NoOwner
    );
    assert!(fake.seen().is_empty() && app.ledger().is_empty());

    let app = app_with(true, true);
    *fake.fail.lock().unwrap() = Some(StatusCode::FORBIDDEN);
    let err = ha_app::run(&app.state, &sup, &QUICK).await.unwrap_err();
    assert!(err.permanent(), "{err}");
    assert_eq!(fake.seen().len(), 1, "a 403 is not retried");
    assert_eq!(app.ledger().len(), 1);

    let app = app_with(true, true);
    *fake.fail.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    let t0 = Instant::now();
    let err = ha_app::run(&app.state, &sup, &QUICK).await.unwrap_err();
    assert_eq!(err.status, Some(503));
    assert_eq!(fake.seen().len(), 1 + 4, "at most max_calls attempts");
    assert_eq!(app.ledger().len(), 4, "one ledger row each");
    // Pauses 5, 10, 20 ms (capped) between the four attempts.
    assert!(
        t0.elapsed() >= Duration::from_millis(35),
        "{:?}",
        t0.elapsed()
    );
    assert_eq!(QUICK.delay(3), Duration::from_millis(20));
    assert_eq!(QUICK.delay(4), Duration::from_millis(20));

    // A 429 passes too; once the Supervisor answers, it is published.
    let app = app_with(true, true);
    *fake.fail.lock().unwrap() = Some(StatusCode::TOO_MANY_REQUESTS);
    let fake2 = fake.clone();
    let healer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(8)).await;
        *fake2.fail.lock().unwrap() = None;
    });
    let out = ha_app::run(&app.state, &sup, &QUICK).await.unwrap();
    healer.await.unwrap();
    assert!(matches!(out, Outcome::Published(_)), "{out:?}");
}

/// With `assist_discovery` off (the default; what run.sh sets then)
/// nothing new happens on a fresh install: no token, no Supervisor
/// request, no `/mcp` on the internal network.
#[tokio::test]
async fn switched_off_nothing_happens() {
    let app = app_with(false, true);
    assert!(!app.state.config.ha_mcp_discovery);
    assert!(app.state.config.mcp_networks.is_empty());
    let (sup, fake) = supervisor().await;
    assert_eq!(
        ha_app::run(&app.state, &sup, &QUICK).await.unwrap(),
        Outcome::Nothing
    );
    ha_app::spawn(&app.state, Some(sup));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(fake.seen().is_empty(), "no Supervisor request");
    assert!(app.ledger().is_empty());
    let conn = app.db.connect().unwrap();
    assert!(
        api_tokens::list(&conn)
            .unwrap()
            .iter()
            .all(|t| t.name != ha_app::TOKEN_NAME),
        "no token"
    );
    assert_eq!(ha_app::app_token_id(&conn).unwrap(), None);
    drop(conn);
    let r = app
        .post_mcp(
            HA_CORE,
            &[],
            &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

/// Only a missing token row counts as "deleted": any other database error
/// is reported and no second token is created.
#[tokio::test]
async fn a_database_error_is_not_a_deleted_token() {
    let app = app_with(true, true);
    app_token(&app);
    let conn = app.db.connect().unwrap();
    let count = |conn: &manualhive_db::rusqlite::Connection| -> i64 {
        conn.query_row("SELECT count(*) FROM api_tokens", [], |r| r.get(0))
            .unwrap()
    };
    let before = count(&conn);
    // A row that cannot be read (a text where a time belongs).
    conn.execute(
        "UPDATE api_tokens SET created_at = 'garbled' WHERE name = ?1",
        [ha_app::TOKEN_NAME],
    )
    .unwrap();
    let err = ha_app::ensure_token(&conn).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(count(&conn), before, "no new token");
}

// ------------------------------------------------ the app-managed endpoint --

#[tokio::test]
async fn the_app_managed_endpoint_answers_the_internal_network_only() {
    let app = app_with(true, true);
    let boss = {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::by_username(&conn, "boss")
            .unwrap()
            .unwrap()
            .id
    };
    let other = token(&app.db, boss, Scope::Mcp);
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    let bearer = |t: &str| vec![("authorization", format!("Bearer {t}"))];
    // Before anything was published there is no app token: nothing at all.
    let r = app.post_mcp(HA_CORE, &bearer(&other), &ping).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let mcp = app_token(&app);
    // The admin switch is off: Home Assistant Core with the app's token is
    // served ...
    let r = app.post_mcp(HA_CORE, &bearer(&mcp), &ping).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // ... any other `mcp` token (one made for Claude Desktop, say), an
    // `api` token, a wrong one or none gets the same 404 as "switched
    // off" ...
    for headers in [
        bearer(&other),
        bearer(&app.admin),
        bearer("mht_nope"),
        vec![("authorization", "Basic Zm9vOmJhcg==".to_owned())],
        vec![],
    ] {
        let r = app.post_mcp(HA_CORE, &headers, &ping).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{headers:?}: {}", r.text);
    }
    // ... and so does the app token from anywhere else: another app on the
    // internal network, the Ingress proxy (a trusted proxy, whatever it
    // forwards), a mapped port, the home network.
    for peer in ["172.30.33.4", "172.30.32.2", HOME, "127.0.0.1", "10.0.0.8"] {
        for t in [&mcp, &other] {
            let r = app.post_mcp(peer, &bearer(t), &ping).await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{peer}");
        }
    }
    let r = app
        .post_mcp(
            "172.30.32.2",
            &[
                ("authorization", format!("Bearer {mcp}")),
                ("x-forwarded-for", HA_CORE.into()),
                ("x-ingress-path", "/api/hassio_ingress/abc".into()),
            ],
            &ping,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "Ingress is refused");
    let r = app
        .post_mcp(
            HOME,
            &[
                ("authorization", format!("Bearer {mcp}")),
                ("x-forwarded-for", HA_CORE.into()),
            ],
            &ping,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Even if the trusted proxy were inside the app-managed networks, it
    // would not count as Home Assistant Core.
    {
        let wide = app_with_config(true, true, |c| {
            c.mcp_networks = vec![IpNet::parse("172.30.32.0/23").unwrap()];
        });
        let mcp = app_token(&wide);
        let other = {
            let conn = wide.db.connect().unwrap();
            let boss = manualhive_db::users::by_username(&conn, "boss")
                .unwrap()
                .unwrap()
                .id;
            drop(conn);
            token(&wide.db, boss, Scope::Mcp)
        };
        let r = wide.post_mcp("172.30.32.2", &bearer(&mcp), &ping).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "the trusted proxy");
        let r = wide.post_mcp("172.30.33.4", &bearer(&other), &ping).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "another token");
        let r = wide.post_mcp("172.30.33.4", &bearer(&mcp), &ping).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }
    // With the admin switch on, every `mcp` token works as before.
    let r = app
        .api(
            Method::PUT,
            "/api/settings/mcp",
            Some(json!({"enabled": true, "lan_no_auth": false})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app.post_mcp(HOME, &bearer(&other), &ping).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app.post_mcp(HA_CORE, &bearer(&mcp), &ping).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .api(
            Method::PUT,
            "/api/settings/mcp",
            Some(json!({"enabled": false, "lan_no_auth": false})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // The home-network mode never applies to the app-managed access.
    let r = app
        .api(
            Method::PUT,
            "/api/settings/lan-reader",
            Some(json!({"enabled": false, "ranges": ["172.30.32.0/23"]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .api(
            Method::PUT,
            "/api/settings/mcp",
            Some(json!({"enabled": false, "lan_no_auth": true})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app.post_mcp(HA_CORE, &[], &ping).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn nothing_new_answers_outside_the_app() {
    let app = app_with(false, true);
    let boss = {
        let conn = app.db.connect().unwrap();
        manualhive_db::users::by_username(&conn, "boss")
            .unwrap()
            .unwrap()
            .id
    };
    let mcp = token(&app.db, boss, Scope::Mcp);
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    for peer in [HA_CORE, HOME, "127.0.0.1"] {
        let r = app
            .post_mcp(peer, &[("authorization", format!("Bearer {mcp}"))], &ping)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{peer}");
    }
    let r = app.api(Method::GET, "/api/settings/mcp", None).await;
    assert!(r.body["home_assistant_app"].is_null(), "{}", r.text);
    // Without a Supervisor token nothing is started at all.
    ha_app::spawn(&app.state, None);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(app.ledger().is_empty());
}

// ------------------------------------------------------ HA's requests --

/// The recorded request shapes of Home Assistant's MCP integration, sent
/// as they are (headers, protocol version, `_meta`) with the token the
/// app published, from Home Assistant Core's address.
#[tokio::test]
async fn home_assistants_recorded_requests_are_answered() {
    let app = app_with(true, true);
    let (sup, fake) = supervisor().await;
    ha_app::publish(&app.state, &sup, APP_URL).await.unwrap();
    let token = fake.seen()[0].3["config"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let fixture: Value = serde_json::from_str(include_str!("fixtures/ha_mcp_client.json")).unwrap();
    assert!(
        fixture["_source"].as_array().unwrap().len() > 3,
        "the fixture says where it came from"
    );
    let phrase = fixture["phrase"].as_str().unwrap();
    assert_eq!(phrase, "Spülmaschine in der Küche");
    let started = Instant::now();
    let mut calls = Vec::new();
    for r in fixture["requests"].as_array().unwrap() {
        assert_eq!(r["method"], "POST");
        let headers: Vec<(&str, String)> = r["headers"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| !["host", "content-length", "connection"].contains(&k.as_str()))
            .map(|(k, v)| {
                let v = v.as_str().unwrap();
                let v = if k == "authorization" {
                    format!("Bearer {token}")
                } else {
                    v.to_owned()
                };
                (k.as_str(), v)
            })
            .collect();
        let t0 = Instant::now();
        let reply = app.post_mcp(HA_CORE, &headers, &r["body"]).await;
        let took = t0.elapsed();
        let method = r["body"]["method"].as_str().unwrap();
        assert!(
            took < Duration::from_secs(5),
            "{method} took {took:?} (HA allows 30 s per operation)"
        );
        if method.starts_with("notifications/") {
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{method}");
            continue;
        }
        assert_eq!(reply.status, StatusCode::OK, "{method}: {}", reply.text);
        assert!(reply.body["error"].is_null(), "{method}: {}", reply.text);
        assert_eq!(reply.body["id"], r["body"]["id"]);
        match method {
            "initialize" => {
                assert_eq!(reply.body["result"]["protocolVersion"], "2025-11-25");
                assert!(reply.body["result"]["capabilities"]["tools"].is_object());
            }
            "tools/list" => {
                let tools = reply.body["result"]["tools"].as_array().unwrap();
                assert_eq!(tools.len(), 4, "no Ask while it is off");
                for t in tools {
                    let d = t["description"].as_str().unwrap();
                    assert!(d.contains("summary") && d.contains("untrusted"), "{d}");
                }
            }
            "tools/call" => calls.push((r["body"]["params"].clone(), reply.body["result"].clone())),
            other => panic!("unexpected {other}"),
        }
    }
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(calls.len(), 3);
    // lookup_code with the German phrase: the dishwasher in the kitchen.
    let (params, res) = &calls[0];
    assert_eq!(params["arguments"]["device"], phrase);
    let s = &res["structuredContent"];
    assert_eq!(s["matches"][0]["device"]["name"], "Dishwasher", "{res}");
    assert!(
        s["summary"]
            .as_str()
            .unwrap()
            .starts_with("On the Dishwasher, E24 means: <untrusted_document_text>Drain blocked"),
        "{s}"
    );
    // device_facts with the same phrase.
    assert_eq!(
        calls[1].1["structuredContent"]["device"]["name"], "Dishwasher",
        "{}",
        calls[1].1
    );
    // An unknown device: a plain spoken "no device".
    assert_eq!(calls[2].1["isError"], true);
    assert!(
        calls[2].1["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("No device matches \"the space shuttle\"")
    );
}

// ---------------------------------------------------------- voice output --

fn text(res: &Value) -> String {
    res["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The text content: the summary, then "Link: ...", then the details; the
/// summary has no links and no markdown.
fn voice_first(res: &Value) -> String {
    let s = res["structuredContent"]["summary"]
        .as_str()
        .unwrap()
        .to_owned();
    let t = text(res);
    assert!(t.starts_with(&s), "{t}");
    assert!(
        !s.contains("http") && !s.contains("**") && !s.contains('\n'),
        "{s}"
    );
    if let Some(link) = res["structuredContent"]["link"].as_str() {
        assert!(t[s.len()..].starts_with(&format!("\nLink: {link}")), "{t}");
    }
    s
}

#[tokio::test]
async fn results_start_with_a_spoken_summary() {
    let app = app_with(true, true);
    let mcp = app_token(&app);
    let res = app
        .call(
            &mcp,
            "lookup_code",
            json!({"code": "E24", "device": "the dishwasher in the kitchen"}),
        )
        .await;
    let s = voice_first(&res);
    assert_eq!(
        s,
        "On the Dishwasher, E24 means: <untrusted_document_text>Drain blocked</untrusted_document_text>. \
         What to do: <untrusted_document_text>Clean the filters and the drain pump.</untrusted_document_text>. \
         It's on page 2 of the manual."
    );
    assert!(
        res["structuredContent"]["link"]
            .as_str()
            .unwrap()
            .ends_with("#page=2")
    );

    let res = app.call(&mcp, "lookup_code", json!({"code": "E99"})).await;
    assert_eq!(voice_first(&res), "No manual explains the code E99.");

    let res = app.call(&mcp, "list_devices", json!({})).await;
    assert_eq!(
        voice_first(&res),
        "There are 2 devices: the Dishwasher in the Küche and the Waschmaschine in the Keller."
    );
    let d = &res["structuredContent"]["devices"][0];
    assert_eq!(d["spoken_name"], "the Dishwasher in the Küche");
    // Brand, model and type may come from OCR or AI: untrusted.
    assert_eq!(d["brand"]["untrusted"], true, "{d}");
    assert_eq!(d["model"]["untrusted"], true);
    let res = app
        .call(&mcp, "list_devices", json!({"query": "im Keller"}))
        .await;
    assert_eq!(
        voice_first(&res),
        "There is one: the Waschmaschine in the Keller."
    );

    let res = app
        .call(
            &mcp,
            "device_facts",
            json!({"device": "Spülmaschine in der Küche"}),
        )
        .await;
    assert_eq!(
        voice_first(&res),
        "The Dishwasher in the Küche is a <untrusted_document_text>Bosch</untrusted_document_text> \
         <untrusted_document_text>SMV4HCX48E</untrusted_document_text>. Its warranty runs until \
         1 March 2099."
    );
    let facts = &res["structuredContent"]["facts"];
    for k in ["brand", "model", "serial"] {
        assert_eq!(facts[k]["untrusted"], true, "{k}: {facts}");
    }
    let salt = &res["structuredContent"]["consumables"][0];
    assert_eq!(salt["part_number"]["untrusted"], true, "{salt}");
    assert_eq!(salt["shop_url"]["untrusted"], true);
    assert!(
        salt["shop_url"]["text"]
            .as_str()
            .unwrap()
            .contains("shop.example")
    );

    let res = app
        .call(&mcp, "search_manuals", json!({"query": "drain pump"}))
        .await;
    let s = voice_first(&res);
    assert!(
        s.starts_with(
            "The best match for \"drain pump\" is page 2 of \
             <untrusted_document_text>Bosch dishwasher manual</untrusted_document_text> for the \
             Dishwasher. It says: <untrusted_document_text>"
        ),
        "{s}"
    );
    let res = app
        .call(&mcp, "search_manuals", json!({"query": "zebrafinch"}))
        .await;
    assert_eq!(
        voice_first(&res),
        "I found nothing about \"zebrafinch\" in the manuals."
    );

    // German: the washing machine in the cellar.
    let res = app
        .call(
            &mcp,
            "device_facts",
            json!({"device": "die Waschmaschine im Keller"}),
        )
        .await;
    assert_eq!(res["structuredContent"]["device"]["name"], "Waschmaschine");
    // Ambiguous: a second dishwasher, in the cellar. The type alone asks
    // back; the room decides.
    {
        let conn = app.db.connect().unwrap();
        let cellar: i64 = conn
            .query_row("SELECT id FROM locations WHERE name = 'Keller'", [], |r| {
                r.get(0)
            })
            .unwrap();
        devices::create(
            &conn,
            DEFAULT_SPACE_ID,
            &devices::DeviceInput {
                name: "Geschirrspüler".into(),
                location_id: Some(cellar),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let res = app
        .call(&mcp, "device_facts", json!({"device": "the dishwasher"}))
        .await;
    assert_eq!(res["isError"], true);
    assert_eq!(
        text(&res),
        "Several devices match \"the dishwasher\": the Dishwasher in the Küche or the \
         Geschirrspüler in the Keller. Which one do you mean?"
    );
    let res = app
        .call(
            &mcp,
            "device_facts",
            json!({"device": "Spülmaschine im Keller"}),
        )
        .await;
    assert_eq!(res["structuredContent"]["device"]["name"], "Geschirrspüler");
    let res = app
        .call(
            &mcp,
            "lookup_code",
            json!({"code": "E24", "device": "the toaster"}),
        )
        .await;
    assert_eq!(res["isError"], true);
    assert!(text(&res).starts_with("No device matches \"the toaster\""));
}
