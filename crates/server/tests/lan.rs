//! LAN-trusted reader mode against the real router and a real
//! SQLite file: off by default; when on, reader-level reads from the
//! configured ranges work without signing in, everything else (mutations,
//! admin and editor routes, people lists) still needs a sign-in; client
//! addresses honour `X-Forwarded-For` only from trusted proxies and fail
//! closed; `/0` and non-home ranges are refused; DNS-rebinding host names
//! and cross-site requests are refused; receipts, purchase prices and
//! sellers never reach the home network.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::config::IpNet;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::lan::{LAN_READS, LAN_REFUSED_READS};
use manualhive_server::{AppState, route_table, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOME: &str = "192.168.1.5";

struct App {
    router: Router,
    state: AppState,
    db: Database,
    admin: String,
    reader: String,
    editor: String,
    _dir: tempfile::TempDir,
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
    app_with(&["172.30.32.2"])
}

fn app_with(trusted: &[&str]) -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        trusted_proxies: trusted.iter().map(|t| IpNet::parse(t).unwrap()).collect(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    App {
        router: router(state.clone()),
        state,
        db: db.clone(),
        admin: token(&db, "boss", Role::Admin),
        reader: token(&db, "rd", Role::Reader),
        editor: token(&db, "ed", Role::Editor),
        _dir: dir,
    }
}

/// One request as seen by the server.
struct Req<'a> {
    method: Method,
    path: &'a str,
    peer: &'a str,
    xff: Option<&'a str>,
    host: &'a str,
    bearer: Option<&'a str>,
    body: Option<Value>,
    headers: Vec<(&'static str, &'a str)>,
}

impl<'a> Req<'a> {
    fn get(path: &'a str) -> Self {
        Req {
            method: Method::GET,
            path,
            peer: HOME,
            xff: None,
            host: "192.168.1.10:8080",
            bearer: None,
            body: None,
            headers: Vec::new(),
        }
    }
    fn header(mut self, name: &'static str, value: &'a str) -> Self {
        self.headers.push((name, value));
        self
    }
    fn method(mut self, m: Method) -> Self {
        self.method = m;
        self
    }
    fn from(mut self, peer: &'a str) -> Self {
        self.peer = peer;
        self
    }
    fn xff(mut self, xff: &'a str) -> Self {
        self.xff = Some(xff);
        self
    }
    fn host(mut self, host: &'a str) -> Self {
        self.host = host;
        self
    }
    fn bearer(mut self, t: &'a str) -> Self {
        self.bearer = Some(t);
        self
    }
    fn json(mut self, v: Value) -> Self {
        self.body = Some(v);
        self
    }
}

impl App {
    async fn send(&self, r: Req<'_>) -> (StatusCode, Value) {
        // The SPA's CSRF header is always sent: refusals below are about
        // authentication, not CSRF.
        let mut b = Request::builder()
            .method(r.method)
            .uri(r.path)
            .header(header::HOST, r.host)
            .header(CSRF_HEADER, "1");
        if let Some(x) = r.xff {
            b = b.header("x-forwarded-for", x);
        }
        if let Some(t) = r.bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        for (k, v) in r.headers {
            b = b.header(k, v);
        }
        let body = match r.body {
            Some(v) => {
                b = b.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = b.body(body).unwrap();
        let peer: std::net::IpAddr = r.peer.parse().unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer, 40000)));
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn configure(&self, body: Value) -> (StatusCode, Value) {
        self.send(
            Req::get("/api/settings/lan-reader")
                .method(Method::PUT)
                .bearer(&self.admin)
                .json(body),
        )
        .await
    }

    async fn turn_on(&self) {
        let (s, v) = self
            .configure(json!({ "enabled": true, "ranges": ["192.168.0.0/16"] }))
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
}

#[tokio::test]
async fn off_by_default() {
    let app = app();
    let (s, v) = app
        .send(Req::get("/api/settings/lan-reader").bearer(&app.admin))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["enabled"], false);
    assert_eq!(v["ranges"], json!([]));
    for path in ["/api/search?q=kettle", "/api/me", "/api/devices"] {
        let (s, _) = app.send(Req::get(path)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn settings_refuse_everything_ranges_and_need_an_admin() {
    let app = app();
    for bad in [
        "0.0.0.0/0",
        "::/0",
        "::ffff:0.0.0.0/96",
        "8.8.8.0/24",
        "192.0.0.0/2",
        "2001:db8::/32",
        "nonsense",
    ] {
        let (s, v) = app
            .configure(json!({ "enabled": true, "ranges": ["192.168.1.0/24", bad] }))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    let (s, _) = app
        .configure(json!({ "enabled": true, "ranges": [] }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "on without a range");
    let (s, _) = app
        .configure(json!({ "enabled": true, "ranges": ["10.0.0.0/8"], "hosts": ["a b"] }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "bad host name");
    // Nothing was stored.
    let (_, v) = app
        .send(Req::get("/api/settings/lan-reader").bearer(&app.admin))
        .await;
    assert_eq!(v["enabled"], false);

    // A public IPv6 prefix is accepted with a warning; mapped IPv4 ranges
    // are stored as IPv4.
    let (s, v) = app
        .configure(json!({
            "enabled": true,
            "ranges": ["2001:db8:1::/48", "::ffff:192.168.0.0/112", " 192.168.0.0/16 "],
            "hosts": ["Hive.Fritz.Box"]
        }))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["ranges"], json!(["2001:db8:1::/48", "192.168.0.0/16"]));
    assert_eq!(v["hosts"], json!(["hive.fritz.box"]));
    assert_eq!(v["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(v["your_address"], HOME);
    assert_eq!(v["you_are_inside"], true);

    // Admins only; readers and editors are refused, anonymous requests
    // need a sign-in (also from inside the range, the mode being on).
    for t in [&app.reader, &app.editor] {
        let (s, _) = app
            .send(
                Req::get("/api/settings/lan-reader")
                    .method(Method::PUT)
                    .bearer(t)
                    .json(json!({ "enabled": false })),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = app
            .send(Req::get("/api/settings/lan-reader").bearer(t))
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    let (s, _) = app.send(Req::get("/api/settings/lan-reader")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = app
        .send(
            Req::get("/api/settings/lan-reader")
                .method(Method::PUT)
                .json(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn home_network_reads_but_cannot_write() {
    let app = app();
    app.turn_on().await;

    let (s, v) = app.send(Req::get("/api/search?q=kettle")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = app.send(Req::get("/api/me")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["user"]["username"], "home-network");
    assert_eq!(v["user"]["role"], "reader");
    assert_eq!(v["auth"]["method"], "lan");
    let (s, v) = app.send(Req::get("/api/devices")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = app.send(Req::get("/api/favorites")).await;
    assert_eq!((s, v), (StatusCode::OK, json!([])));

    // Mutations need a sign-in (with the CSRF header present: this is
    // about authentication).
    for (m, path, body) in [
        (Method::POST, "/api/search?q=x", None),
        (
            Method::POST,
            "/api/devices",
            Some(json!({ "name": "Kettle" })),
        ),
        (
            Method::POST,
            "/api/favorites",
            Some(json!({ "device_id": 1 })),
        ),
        (Method::PUT, "/api/me/preferences", Some(json!({}))),
        (Method::POST, "/api/auth/logout", None),
    ] {
        let mut r = Req::get(path).method(m.clone());
        if let Some(b) = body {
            r = r.json(b);
        }
        let (s, v) = app.send(r).await;
        assert!(
            matches!(
                s,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
            ) || (path == "/api/auth/logout" && s == StatusCode::NO_CONTENT),
            "{m} {path}: {s} {v}"
        );
        assert!(!s.is_success() || path == "/api/auth/logout", "{m} {path}");
    }
    let (s, _) = app
        .send(
            Req::get("/api/devices")
                .method(Method::POST)
                .json(json!({ "name": "Kettle" })),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Admin and editor pages, people and secrets are refused.
    for path in [
        "/api/users",
        "/api/tokens",
        "/api/settings/lan-reader",
        "/api/settings/outbound",
        "/api/outbound",
        "/api/export",
        "/api/handover/settings",
        "/api/notify/channels",
        "/api/notify/me",
        "/api/assignees",
        "/api/inbox",
        "/api/nameplates",
        "/api/settings/public-url",
        "/api/import/sources",
    ] {
        let (s, v) = app.send(Req::get(path)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{path}: {v}");
    }

    // A signed-in person on the home network is still themselves.
    let (s, v) = app
        .send(
            Req::get("/api/devices")
                .method(Method::POST)
                .bearer(&app.editor)
                .json(json!({ "name": "Kettle" })),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (_, v) = app.send(Req::get("/api/me").bearer(&app.reader)).await;
    assert_eq!(v["user"]["username"], "rd");
    // A wrong token is not quietly downgraded to the virtual reader.
    let (s, _) = app.send(Req::get("/api/devices").bearer("mht_wrong")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Nor is the virtual reader's view a stale session's.
    let (s, _) = app.send(Req::get("/api/devices").from("10.0.0.5")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn addresses_outside_the_ranges_and_foreign_hosts_are_refused() {
    let app = app();
    app.turn_on().await;
    for peer in ["10.0.0.5", "192.169.0.1", "8.8.8.8", "fd00::5"] {
        let (s, _) = app.send(Req::get("/api/search?q=x").from(peer)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{peer}");
    }
    // An IPv4-mapped IPv6 peer (dual-stack socket) is its IPv4 address.
    let (s, _) = app
        .send(Req::get("/api/search?q=x").from("::ffff:192.168.1.5"))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app
        .send(Req::get("/api/search?q=x").from("::ffff:10.0.0.5"))
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // DNS rebinding: a page on a foreign name pointed at the server.
    for host in ["evil.example", "rebind.attacker.com:8080", "local.evil.com"] {
        let (s, _) = app.send(Req::get("/api/search?q=x").host(host)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{host}");
    }
    for host in [
        "manuals.local",
        "nas:8080",
        "hive.home.arpa",
        "[fd00::1]:8080",
    ] {
        let (s, _) = app.send(Req::get("/api/search?q=x").host(host)).await;
        assert_eq!(s, StatusCode::OK, "{host}");
    }
    // Hosts the admin lists, and the public address, count too.
    let (s, _) = app
        .configure(json!({
            "enabled": true, "ranges": ["192.168.0.0/16"], "hosts": ["hive.fritz.box"]
        }))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app
        .send(Req::get("/api/search?q=x").host("hive.fritz.box"))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = app
        .send(
            Req::get("/api/settings/public-url")
                .method(Method::PUT)
                .bearer(&app.admin)
                .json(json!({ "public_base_url": "https://manuals.example.com" })),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _) = app
        .send(Req::get("/api/search?q=x").host("manuals.example.com"))
        .await;
    assert_eq!(s, StatusCode::OK);

    // Turned off again: nothing without a sign-in.
    let (s, _) = app
        .configure(json!({ "enabled": false, "ranges": ["192.168.0.0/16"] }))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app.send(Req::get("/api/search?q=x")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn forwarded_for_counts_only_from_trusted_proxies() {
    let app = app();
    app.turn_on().await;
    // Through the trusted proxy: its X-Forwarded-For names the client.
    let (s, _) = app
        .send(Req::get("/api/search?q=x").from("172.30.32.2").xff(HOME))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app
        .send(
            Req::get("/api/search?q=x")
                .from("172.30.32.2")
                .xff("8.8.8.8"),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A client cannot prepend a home address: the nearest untrusted hop
    // counts.
    let (s, _) = app
        .send(
            Req::get("/api/search?q=x")
                .from("172.30.32.2")
                .xff("192.168.1.5, 8.8.8.8"),
        )
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Without a header, the proxy itself is the client (outside the range).
    let (s, _) = app
        .send(Req::get("/api/search?q=x").from("172.30.32.2"))
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // From anyone else the header is ignored.
    for peer in ["203.0.113.7", "10.0.0.9"] {
        let (s, _) = app
            .send(Req::get("/api/search?q=x").from(peer).xff(HOME))
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{peer}");
    }
    // An untrusted home peer that claims to forward for someone is not
    // admitted: either it is a proxy nobody listed, or it lies.
    for (name, value) in [
        ("x-forwarded-for", "8.8.8.8"),
        ("x-forwarded-for", HOME),
        ("forwarded", "for=8.8.8.8"),
        ("x-real-ip", "8.8.8.8"),
        ("x-forwarded-host", "192.168.1.10"),
    ] {
        let (s, _) = app
            .send(Req::get("/api/search?q=x").header(name, value))
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{name}: {value}");
    }
    let (s, _) = app.send(Req::get("/api/search?q=x")).await;
    assert_eq!(s, StatusCode::OK);
}

/// The reviewer's setup: a reverse proxy on the same host
/// (`MANUALHIVE_TRUSTED_PROXIES=127.0.0.1`) and the loopback range listed.
/// Internet clients reach the server only through the proxy, so whatever
/// it forwards must never make the proxy itself the client.
#[tokio::test]
async fn a_local_proxy_never_admits_itself() {
    let app = app_with(&["127.0.0.1"]);
    let (s, v) = app
        .configure(json!({ "enabled": true, "ranges": ["127.0.0.0/8"] }))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // The settings warn that the range contains the proxy.
    let warnings = v["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("trusted proxy 127.0.0.1")),
        "{v}"
    );
    let proxy = "127.0.0.1";
    let refused: &[&[(&'static str, &str)]] = &[
        &[],
        &[("forwarded", "for=8.8.8.8")],
        &[("x-real-ip", "8.8.8.8")],
        &[("forwarded", "for=127.0.0.5"), ("x-real-ip", "127.0.0.5")],
        &[("x-forwarded-for", "8.8.8.8:1234")],
        &[("x-forwarded-for", "[2001:db8::1]:443")],
        &[("x-forwarded-for", "fe80::1%eth0")],
        &[("x-forwarded-for", "127.0.0.1")],
        &[("x-forwarded-for", "nonsense")],
        &[("x-forwarded-for", "127.0.0.5, nonsense")],
        &[("x-forwarded-for", "127.0.0.5, 8.8.8.8")],
        &[("x-forwarded-for", "")],
    ];
    for headers in refused {
        let mut r = Req::get("/api/search?q=x")
            .from(proxy)
            .host("localhost:8080");
        for (k, v) in *headers {
            r = r.header(k, v);
        }
        let (s, _) = app.send(r).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{headers:?}");
    }
    // A loopback client behind the proxy (another address in the range)
    // is admitted, with or without a port.
    for xff in ["127.0.0.5", "127.0.0.5:5555", "8.8.8.8, 127.0.0.5"] {
        let (s, v) = app
            .send(
                Req::get("/api/search?q=x")
                    .from(proxy)
                    .host("localhost:8080")
                    .header("x-forwarded-for", xff),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{xff}: {v}");
    }
}

#[tokio::test]
async fn cross_site_requests_are_refused() {
    let app = app();
    app.turn_on().await;
    for (name, value) in [
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
        ("origin", "https://evil.example"),
        ("origin", "http://192.168.1.11:8080"),
        ("origin", "null"),
    ] {
        let (s, _) = app
            .send(Req::get("/api/search?q=x").header(name, value))
            .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{name}: {value}");
    }
    for (name, value) in [
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-site", "none"),
        ("origin", "http://192.168.1.10:8080"),
    ] {
        let (s, _) = app
            .send(Req::get("/api/search?q=x").header(name, value))
            .await;
        assert_eq!(s, StatusCode::OK, "{name}: {value}");
    }
}

/// Owner policy: guests on the home network see no receipts and no
/// purchase prices, anywhere.
#[tokio::test]
async fn receipts_and_prices_never_reach_the_home_network() {
    use manualhive_core::DocType;
    use manualhive_db::warranty::{self, AttachmentKind, NewAttachment};
    use manualhive_search::fixtures;
    use sha2::Digest;

    let app = app();
    app.turn_on().await;
    let corpus = fixtures::insert_corpus(&app.db.connect().unwrap());
    let device = corpus.dishwasher;
    let manual = corpus.dishwasher_doc;
    // Prices, seller and notes on the device.
    let (s, v) = app
        .send(
            Req::get(&format!("/api/devices/{device}"))
                .method(Method::PUT)
                .bearer(&app.editor)
                .json(json!({
                    "name": "Dishwasher", "price_cents": 64_900, "currency": "EUR",
                    "seller": "Elektro Huber", "warranty_end": "2099-03-02",
                    "warranty_notes": "Extended 3 years, paid 199 EUR",
                    "custom_fields": { "Colour": "white", "Kaufpreis": "649 EUR",
                                       "Notes": "cost me 120 EUR" }
                })),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // A receipt document (stored, with a searchable page) linked to the
    // device, pinned and linked from an essential; a receipt attachment.
    let bytes = b"%PDF-1.4 receipt".to_vec();
    let sha: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path =
        manualhive_core::store::path_for(&app.state.config.data_dir.join("store"), &sha).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (receipt, attachment) = {
        let conn = app.db.connect().unwrap();
        let (doc, _) = manualhive_db::documents::insert_or_get(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: sha.clone(),
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: "kassenbon.pdf".into(),
                title: Some("Receipt dishwasher 649 EUR".into()),
                doc_type: DocType::Receipt,
                provenance: Default::default(),
            },
        )
        .unwrap();
        manualhive_db::documents::set_pdf_info(&conn, doc.id, 1, None).unwrap();
        manualhive_db::documents::link(&conn, device, doc.id).unwrap();
        fixtures::add_page(
            &conn,
            doc.id,
            1,
            "Receipt: dishwasher and descaler bottle, total 649.00 EUR",
            "en",
            false,
        );
        let a = warranty::add_attachment(
            &conn,
            &NewAttachment {
                device_id: device,
                kind: AttachmentKind::Receipt,
                sha256: &sha,
                mime: "application/pdf",
                filename: "kassenbon.pdf",
                size: bytes.len() as i64,
                created_by: None,
            },
        )
        .unwrap();
        (doc.id, a.id)
    };
    app.state.search.sync().unwrap();
    for body in [
        json!({ "document_id": receipt, "page_no": 1, "title": "Proof of purchase" }),
        json!({ "document_id": manual, "page_no": 2, "title": "Error codes" }),
    ] {
        let (s, v) = app
            .send(
                Req::get(&format!("/api/devices/{device}/pins"))
                    .method(Method::POST)
                    .bearer(&app.editor)
                    .json(body),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let (s, v) = app
        .send(
            Req::get("/api/house-essentials")
                .method(Method::POST)
                .bearer(&app.editor)
                .json(json!({ "title": "Paperwork", "body": "Blue folder",
                              "document_id": receipt, "page_no": 1 })),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let essential = v["id"].as_i64().unwrap();

    let device_url = format!("/api/devices/{device}");
    let receipt_url = format!("/api/documents/{receipt}");
    let doc_ids = |v: &Value| -> Vec<i64> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_i64().unwrap())
            .collect()
    };

    // A signed-in reader sees all of it (the fixture is real).
    let (_, v) = app.send(Req::get(&device_url).bearer(&app.reader)).await;
    assert_eq!(v["price_cents"], 64_900);
    assert!(doc_ids(&v["documents"]).contains(&receipt));
    let (s, _) = app
        .send(Req::get(&format!("{receipt_url}/file")).bearer(&app.reader))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = app
        .send(Req::get("/api/search?q=descaler").bearer(&app.reader))
        .await;
    assert!(
        v["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["document"]["id"] == receipt),
        "{v}"
    );

    // The home network: the device without price, currency, seller,
    // warranty notes or price-like custom fields, and without the receipt.
    let (s, v) = app.send(Req::get(&device_url)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    for key in ["price_cents", "currency", "seller", "warranty_notes"] {
        assert_eq!(v[key], Value::Null, "{key}");
    }
    assert_eq!(v["warranty_end"], "2099-03-02");
    assert_eq!(v["custom_fields"], json!({ "Colour": "white" }));
    assert_eq!(doc_ids(&v["documents"]), vec![manual]);
    assert_eq!(v["pins"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["pins"][0]["document_id"], manual);
    let (s, v) = app.send(Req::get("/api/devices")).await;
    assert_eq!(s, StatusCode::OK);
    let text = v.to_string();
    assert!(
        !text.contains("64900") && !text.contains("Elektro Huber"),
        "{text}"
    );
    let (_, v) = app.send(Req::get(&format!("{device_url}/documents"))).await;
    assert_eq!(doc_ids(&v), vec![manual]);
    let (_, v) = app.send(Req::get(&format!("{device_url}/pins"))).await;
    assert_eq!(v.as_array().unwrap().len(), 1, "{v}");
    let (_, v) = app.send(Req::get("/api/documents")).await;
    assert!(!v.to_string().contains("kassenbon"), "{v}");
    assert!(v.to_string().contains(&format!("\"id\":{manual}")), "{v}");
    let (_, v) = app.send(Req::get("/api/house-essentials")).await;
    // The essential stays (it is the household's note), without the link.
    let listed = v
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["title"] == "Paperwork")
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(
        (&listed["document_id"], &listed["page_no"]),
        (&Value::Null, &Value::Null)
    );
    let (s, v) = app
        .send(Req::get(&format!("/api/house-essentials/{essential}")))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["document_id"], Value::Null);
    // Search: the receipt's page is not a hit (nor a group).
    for path in ["/api/search?q=descaler", "/api/search/best?q=descaler"] {
        let (s, v) = app.send(Req::get(path)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let text = v.to_string();
        assert!(
            !text.contains("649") && !text.contains("kassenbon"),
            "{path}: {text}"
        );
        assert!(
            v["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["document"]["id"] != receipt),
            "{path}: {v}"
        );
    }
    let (_, v) = app.send(Req::get("/api/search?q=descale")).await;
    assert!(
        v["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["document"]["id"] == manual),
        "the manual is still found: {v}"
    );
    // The receipt document itself, its file, PDF, page and thumbnail: 404.
    for suffix in [
        "",
        "/file",
        "/pdf",
        "/status",
        "/toc",
        "/pages/1",
        "/pages/1/thumb",
    ] {
        for m in [Method::GET, Method::HEAD] {
            let (s, _) = app
                .send(Req::get(&format!("{receipt_url}{suffix}")).method(m.clone()))
                .await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{m} {receipt_url}{suffix}");
        }
    }
    let (s, _) = app
        .send(Req::get(&format!("/api/documents/{manual}")))
        .await;
    assert_eq!(s, StatusCode::OK);
    // Attachments, the claim pack and the warranty overview need a sign-in.
    for (m, path) in [
        (Method::GET, format!("{device_url}/attachments")),
        (Method::GET, format!("/api/attachments/{attachment}")),
        (Method::HEAD, format!("/api/attachments/{attachment}")),
        (Method::GET, format!("{device_url}/claim-pack")),
        (Method::HEAD, format!("{device_url}/claim-pack")),
        (Method::GET, "/api/warranties".to_owned()),
    ] {
        let (s, _) = app.send(Req::get(&path).method(m.clone())).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{m} {path}");
    }
}

/// Every route of the route table, probed as the virtual reader: the set
/// of reads that get past authentication is exactly [`LAN_READS`], and
/// every mutation, editor and admin route and unlisted read (including
/// [`LAN_REFUSED_READS`]) is refused with 401 (or 403/405 before that).
/// That every reader-level read is classified in one of the two lists is
/// checked by the unit test `every_reader_read_is_classified_exactly_once`
/// in `src/lan.rs`.
#[tokio::test]
async fn route_audit_virtual_reader_reaches_exactly_the_listed_reads() {
    use std::collections::BTreeSet;

    use manualhive_server::api::spec::Access;
    let app = app();
    app.turn_on().await;
    let mut reached = BTreeSet::new();
    let mut probed = 0;
    for doc in route_table() {
        if !doc.path.starts_with("/api/") {
            continue;
        }
        let path = doc
            .path
            .replace("{code}", "E1")
            .replace("{source}", "watch")
            .replace("{page}", "1")
            .replace("{doc}", "1")
            .replace("{pid}", "1")
            .replace("{item}", "x")
            .replace("{att}", "y")
            .replace("{id}", "1");
        for op in &doc.ops {
            if op.access == Access::Public {
                continue;
            }
            let mut methods = vec![op.method.clone()];
            if op.method == Method::GET {
                methods.push(Method::HEAD);
            }
            for method in methods {
                let body =
                    (method != Method::GET && method != Method::HEAD && method != Method::DELETE)
                        .then(|| json!({}));
                let mut r = Req::get(&path).method(method.clone());
                if let Some(b) = body {
                    r = r.json(b);
                }
                let (s, v) = app.send(r).await;
                probed += 1;
                let label = format!("{method} {} ({:?})", doc.path, op.access);
                if matches!(
                    s,
                    StatusCode::UNAUTHORIZED
                        | StatusCode::FORBIDDEN
                        | StatusCode::METHOD_NOT_ALLOWED
                ) {
                    continue;
                }
                assert!(
                    method == Method::GET || method == Method::HEAD,
                    "{label} must be refused: {s} {v}"
                );
                if method == Method::GET {
                    reached.insert(doc.path.clone());
                }
            }
        }
    }
    for path in LAN_REFUSED_READS {
        assert!(
            !reached.contains(*path),
            "{path} is refused but was reached"
        );
    }
    let listed: BTreeSet<String> = LAN_READS.iter().map(|p| p.to_string()).collect();
    assert_eq!(
        reached, listed,
        "the reads the virtual reader reaches must be exactly LAN_READS"
    );
    assert!(probed > 200, "{probed}");
}

/// Stores a document of `doc_type` linked to `device`, with one searchable
/// page of `text` (and a stored file).
fn add_document(
    app: &App,
    device: i64,
    doc_type: manualhive_core::DocType,
    name: &str,
    text: &str,
) -> i64 {
    use sha2::Digest;
    let bytes = format!("%PDF-1.4 {name}").into_bytes();
    let sha: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path =
        manualhive_core::store::path_for(&app.state.config.data_dir.join("store"), &sha).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let conn = app.db.connect().unwrap();
    let (doc, _) = manualhive_db::documents::insert_or_get(
        &conn,
        &manualhive_db::documents::NewDocument {
            space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
            sha256: sha,
            size: bytes.len() as i64,
            mime: "application/pdf".into(),
            original_filename: name.into(),
            title: None,
            doc_type,
            provenance: Default::default(),
        },
    )
    .unwrap();
    manualhive_db::documents::set_pdf_info(&conn, doc.id, 1, None).unwrap();
    manualhive_db::documents::link(&conn, device, doc.id).unwrap();
    manualhive_search::fixtures::add_page(&conn, doc.id, 1, text, "en", false);
    doc.id
}

async fn search_as(app: &App, q: &str, bearer: Option<&str>) -> Value {
    let path = format!("/api/search?q={q}&limit=50");
    let mut r = Req::get(&path);
    if let Some(b) = bearer {
        r = r.bearer(b);
    }
    let (s, v) = app.send(r).await;
    assert_eq!(s, StatusCode::OK, "{q}: {v}");
    v
}

/// Search totals, language counts and pagination, the code index, labels
/// and lists are computed without receipts and warranty papers for the
/// home network: a total that counts them would reveal what they say
/// (amounts, sellers) one query at a time.
#[tokio::test]
async fn hidden_documents_are_left_out_at_the_source() {
    use manualhive_core::DocType;
    let app = app();
    app.turn_on().await;
    let corpus = manualhive_search::fixtures::insert_corpus(&app.db.connect().unwrap());
    let device = corpus.dishwasher;
    let receipt = add_document(
        &app,
        device,
        DocType::Receipt,
        "kassenbon.pdf",
        "Elektro Huber receipt: dishwasher 649.00 EUR, filter tablets, error E24 service",
    );
    let warranty = add_document(
        &app,
        device,
        DocType::Warranty,
        "garantie.pdf",
        "Warranty certificate Elektro Huber: 3 years, filter yearly, price 649 EUR, E24",
    );
    app.state.search.sync().unwrap();
    // A pinned page of the receipt with a sticker label on it.
    let (s, pin) = app
        .send(
            Req::get(&format!("/api/devices/{device}/pins"))
                .method(Method::POST)
                .bearer(&app.editor)
                .json(
                    json!({ "document_id": receipt, "page_no": 1, "title": "Proof of purchase" }),
                ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{pin}");
    let (s, label) = app
        .send(
            Req::get("/api/labels")
                .method(Method::POST)
                .bearer(&app.editor)
                .json(json!({ "pin_id": pin["id"] })),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{label}");
    let label_id = label["id"].as_str().unwrap().to_owned();

    let ids = |v: &Value| -> Vec<i64> {
        v["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["document"]["id"].as_i64().unwrap())
            .collect()
    };
    // Signed in, the amount and the seller are found (the fixture is real).
    for q in ["649", "Huber", "certificate"] {
        let v = search_as(&app, q, Some(&app.reader)).await;
        assert!(v["total"].as_u64().unwrap() >= 1, "{q}: {v}");
    }
    // The home network: no oracle. Nothing found, nothing counted.
    for q in [
        "649",
        "Huber",
        "Elektro%20Huber",
        "certificate",
        "kassenbon",
        "649.00",
    ] {
        let v = search_as(&app, q, None).await;
        assert_eq!(v["total"], 0, "{q}: {v}");
        assert_eq!(v["hidden_other_languages"], 0, "{q}: {v}");
        assert_eq!(v["hits"], json!([]), "{q}: {v}");
        assert_eq!(v["groups"], json!([]), "{q}: {v}");
        let (s, best) = app.send(Req::get(&format!("/api/search/best?q={q}"))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(best["hits"], json!([]), "{q}: {best}");
    }
    // Pagination over what remains is never short: the total is exactly
    // the visible pages, and pages of one fill up.
    let signed = search_as(&app, "filter", Some(&app.reader)).await;
    let lan = search_as(&app, "filter", None).await;
    let lan_total = lan["total"].as_u64().unwrap();
    assert_eq!(
        signed["total"].as_u64().unwrap(),
        lan_total + 2,
        "{signed}\n{lan}"
    );
    assert!(lan_total >= 2, "{lan}");
    assert_eq!(lan["hits"].as_array().unwrap().len() as u64, lan_total);
    let mut paged = Vec::new();
    for offset in 0..lan_total {
        let (_, v) = app
            .send(Req::get(&format!(
                "/api/search?q=filter&limit=1&offset={offset}"
            )))
            .await;
        assert_eq!(v["total"].as_u64().unwrap(), lan_total, "{v}");
        assert_eq!(
            v["hits"].as_array().unwrap().len(),
            1,
            "offset {offset}: {v}"
        );
        paged.extend(ids(&v));
    }
    assert!(
        !paged.contains(&receipt) && !paged.contains(&warranty),
        "{paged:?}"
    );
    // Searching inside a hidden document is like searching a missing one.
    for doc in [receipt, warranty] {
        let (s, _) = app
            .send(Req::get(&format!("/api/search?q=filter&document={doc}")))
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
    // The code index lists the manual's E24 page, not the hidden ones.
    let (_, signed) = app
        .send(Req::get("/api/codes/E24").bearer(&app.reader))
        .await;
    assert!(
        signed.to_string().contains(&format!("\"id\":{receipt}")),
        "{signed}"
    );
    let (s, v) = app.send(Req::get("/api/codes/E24")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let text = v.to_string();
    assert!(
        text.contains(&format!("\"id\":{}", corpus.dishwasher_doc)),
        "{text}"
    );
    for doc in [receipt, warranty] {
        assert!(!text.contains(&format!("\"id\":{doc}")), "{text}");
    }
    // Lists: device detail, device documents, the document list.
    let (_, v) = app.send(Req::get(&format!("/api/devices/{device}"))).await;
    let docs: Vec<i64> = v["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_i64().unwrap())
        .collect();
    assert_eq!(docs, vec![corpus.dishwasher_doc], "{v}");
    assert_eq!(v["pins"], json!([]), "{v}");
    for path in [
        format!("/api/devices/{device}/documents"),
        "/api/documents".to_owned(),
    ] {
        let (_, v) = app.send(Req::get(&path)).await;
        let text = v.to_string();
        assert!(
            !text.contains("kassenbon") && !text.contains("garantie"),
            "{path}: {text}"
        );
    }
    for m in [Method::GET, Method::HEAD] {
        for path in [
            format!("/api/documents/{warranty}"),
            format!("/api/documents/{warranty}/file"),
            format!("/api/documents/{warranty}/pages/1"),
        ] {
            let (s, _) = app.send(Req::get(&path).method(m.clone())).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{m} {path}");
        }
    }
    // The label on the receipt's pinned page: a label of the device,
    // without the page or its title.
    let (_, signed) = app
        .send(Req::get(&format!("/api/labels/{label_id}")).bearer(&app.reader))
        .await;
    assert_eq!(signed["pin_title"], "Proof of purchase");
    let (s, v) = app.send(Req::get(&format!("/api/labels/{label_id}"))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["target"], "device", "{v}");
    assert_eq!(v["device_id"], device);
    for key in ["pin_id", "pin_title", "document_id", "page_no"] {
        assert_eq!(v[key], Value::Null, "{key}: {v}");
    }
    let (_, v) = app.send(Req::get("/api/labels")).await;
    let listed = v
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == label_id.as_str())
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(listed["pin_title"], Value::Null, "{v}");
    assert!(!v.to_string().contains("Proof of purchase"), "{v}");
}

/// Prices typed into free text never reach
/// the home network (the redacted handover's detector), wherever the text
/// is: an essential, a device note, a task, a repair log entry, a code
/// card, a pin title, a document title. Signed-in users still see it.
#[tokio::test]
async fn prices_in_free_text_are_redacted_for_guests() {
    let app = app();
    app.turn_on().await;
    let corpus = manualhive_search::fixtures::insert_corpus(&app.db.connect().unwrap());
    let device = corpus.dishwasher;
    let manual = corpus.dishwasher_doc;
    let dev = format!("/api/devices/{device}");
    let price = "Kaufpreis 499 €";
    let created = [
        (
            "/api/house-essentials".to_owned(),
            json!({ "title": "Kaufpreis 499 € Ordner", "body": "Kaufpreis 499 € – Beleg im Ordner" }),
        ),
        (
            format!("{dev}/notes"),
            json!({ "body": "Kaufpreis 499 € bei Huber" }),
        ),
        (
            format!("{dev}/tasks"),
            json!({ "title": "Kaufpreis 499 € Service", "every": 1, "unit": "year",
                    "notes": "Reparaturkosten 80 EUR letztes Mal" }),
        ),
        (
            format!("{dev}/log"),
            json!({ "kind": "repair", "date": "2026-01-02",
                    "description": "Pump replaced, Kaufpreis 499 € part" }),
        ),
        (
            format!("{dev}/codes"),
            json!({ "code": "E24", "meaning": "Drain blocked (Kaufpreis 499 € pump)",
                    "remedy": "Call Huber, costs 80 EUR" }),
        ),
        (
            format!("{dev}/pins"),
            json!({ "document_id": manual, "page_no": 2, "title": "Kaufpreis 499 € page" }),
        ),
    ];
    for (path, body) in created {
        let (s, v) = app
            .send(
                Req::get(&path)
                    .method(Method::POST)
                    .bearer(&app.editor)
                    .json(body),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{path}: {v}");
    }
    {
        let conn = app.db.connect().unwrap();
        manualhive_db::documents::update_meta(
            &conn,
            manual,
            &manualhive_db::documents::DocumentMeta {
                title: Some("Manual (Kaufpreis 499 €)".into()),
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
    }
    app.state.search.sync().unwrap();
    let reads = [
        "/api/house-essentials".to_owned(),
        "/api/house-essentials/1".to_owned(),
        format!("{dev}/notes"),
        format!("{dev}/tasks"),
        format!("{dev}/log"),
        format!("{dev}/codes"),
        format!("{dev}/pins"),
        dev.clone(),
        format!("{dev}/documents"),
        format!("/api/documents/{manual}"),
        "/api/documents".to_owned(),
        "/api/maintenance/due?within_days=366".to_owned(),
        "/api/codes/E24".to_owned(),
        "/api/search?q=drain".to_owned(),
    ];
    for path in &reads {
        let (s, signed) = app.send(Req::get(path).bearer(&app.reader)).await;
        assert_eq!(s, StatusCode::OK, "{path}: {signed}");
        let (s, guest) = app.send(Req::get(path)).await;
        assert_eq!(s, StatusCode::OK, "{path}: {guest}");
        let text = guest.to_string();
        // The amounts with their currency: a bare "499" can be part of a
        // timestamp (created_at) and is no leak.
        for leak in [price, "499 €", "80 EUR", "Kaufpreis", "Reparaturkosten"] {
            assert!(!text.contains(leak), "{path} leaks {leak}: {text}");
        }
        assert!(signed.to_string().contains("499 €"), "{path}: {signed}");
        assert!(text.contains("[redacted]"), "{path}: {text}");
    }
    // Signed in, every one of them is there; for guests, redacted.
    let (_, v) = app
        .send(Req::get("/api/house-essentials/1").bearer(&app.reader))
        .await;
    assert!(v["body"].as_str().unwrap().contains(price), "{v}");
    let (_, v) = app.send(Req::get("/api/house-essentials/1")).await;
    assert_eq!(
        (&v["title"], &v["body"]),
        (&json!("[redacted]"), &json!("[redacted]"))
    );
    let (_, v) = app.send(Req::get(&format!("{dev}/tasks"))).await;
    assert_eq!(v[0]["title"], "[redacted]", "{v}");
    assert_eq!(v[0]["notes"], "[redacted]", "{v}");
    let (_, v) = app.send(Req::get(&format!("{dev}/codes"))).await;
    assert_eq!(
        (&v[0]["code"], &v[0]["meaning"], &v[0]["remedy"]),
        (&json!("E24"), &json!("[redacted]"), &json!("[redacted]"))
    );
    let (_, v) = app
        .send(Req::get(&format!("/api/documents/{manual}")))
        .await;
    assert_eq!(v["title"], "[redacted]", "{v}");
    // Manual page text is the manufacturer's: snippets are left alone.
    let (_, v) = app.send(Req::get("/api/search?q=drain")).await;
    assert!(
        v["hits"][0]["snippet"]["text"]
            .as_str()
            .unwrap()
            .contains("drain"),
        "{v}"
    );
    assert_eq!(v["hits"][0]["document"]["title"], "[redacted]", "{v}");
}

/// A hidden document answers exactly like a missing one (status, body,
/// headers that matter), on every document route, before the handler
/// runs; and a sticker on its page leads guests to the device.
#[tokio::test]
async fn hidden_documents_look_missing_and_stickers_lead_to_the_device() {
    use manualhive_core::DocType;
    let app = app();
    app.turn_on().await;
    let corpus = manualhive_search::fixtures::insert_corpus(&app.db.connect().unwrap());
    let device = corpus.dishwasher;
    let receipt = add_document(&app, device, DocType::Receipt, "bon.pdf", "Receipt");
    let warranty = add_document(&app, device, DocType::Warranty, "card.pdf", "Warranty");
    let missing = 999_999;
    let raw = |path: String, method: Method| {
        let router = app.router.clone();
        async move {
            let mut req = Request::builder()
                .method(method)
                .uri(&path)
                .header(header::HOST, "192.168.1.10:8080")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(HOME.parse().unwrap(), 40000)));
            let res = router.oneshot(req).await.unwrap();
            let status = res.status();
            let headers = res.headers().clone();
            let body = res.into_body().collect().await.unwrap().to_bytes();
            (status, headers, body)
        }
    };
    let routes: Vec<&str> = LAN_READS
        .iter()
        .copied()
        .filter(|p| p.starts_with("/api/documents/{id}"))
        .collect();
    assert!(routes.len() > 8, "{routes:?}");
    for route in routes {
        for method in [Method::GET, Method::HEAD] {
            let url = |id: i64| {
                route
                    .replace("{id}", &id.to_string())
                    .replace("{page}", "1")
            };
            let (ms, mh, mb) = raw(url(missing), method.clone()).await;
            assert_eq!(ms, StatusCode::NOT_FOUND, "{method} {route} (missing)");
            for hidden in [receipt, warranty] {
                let (s, h, b) = raw(url(hidden), method.clone()).await;
                assert_eq!(s, ms, "{method} {route}");
                assert_eq!(b, mb, "{method} {route}: body differs");
                for name in [
                    header::CONTENT_TYPE,
                    header::CACHE_CONTROL,
                    header::CONTENT_LENGTH,
                ] {
                    assert_eq!(h.get(&name), mh.get(&name), "{method} {route}: {name}");
                }
                assert_eq!(
                    h.get(header::CACHE_CONTROL).unwrap(),
                    "no-store",
                    "{method} {route}"
                );
            }
        }
    }

    // A sticker on the receipt's pinned page.
    let (s, pin) = app
        .send(
            Req::get(&format!("/api/devices/{device}/pins"))
                .method(Method::POST)
                .bearer(&app.editor)
                .json(json!({ "document_id": receipt, "page_no": 1, "title": "Bon" })),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{pin}");
    let (s, label) = app
        .send(
            Req::get("/api/labels")
                .method(Method::POST)
                .bearer(&app.editor)
                .json(json!({ "pin_id": pin["id"] })),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{label}");
    let code = label["id"].as_str().unwrap().to_owned();
    let location = |r: (StatusCode, axum::http::HeaderMap, axum::body::Bytes)| {
        assert_eq!(r.0, StatusCode::SEE_OTHER);
        r.1.get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    // Guests (home network or not) go to the device; no document id.
    for path in [format!("/go/{code}"), format!("/go/{code}/")] {
        let to = location(raw(path.clone(), Method::GET).await);
        assert!(to.ends_with(&format!("device/{device}")), "{path}: {to}");
        assert!(!to.contains("view/"), "{to}");
    }
    let (s, v) = app
        .configure(json!({ "enabled": false, "ranges": ["192.168.0.0/16"] }))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let to = location(raw(format!("/go/{code}"), Method::GET).await);
    assert!(to.ends_with(&format!("device/{device}")), "{to}");
    // Signed in, the sticker keeps its page.
    let mut req = Request::builder()
        .uri(format!("/go/{code}"))
        .header(header::HOST, "192.168.1.10:8080")
        .header(header::AUTHORIZATION, format!("Bearer {}", app.reader))
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(HOME.parse().unwrap(), 40000)));
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let to = res
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(to.ends_with(&format!("view/{receipt}#page=1")), "{to}");
}

/// Error-code extraction turns "EUR 799" into a code: for guests the code
/// index leaves out every document search leaves out (and cards whose own
/// code is an amount), so `/api/codes/EUR799` cannot tell which link or
/// Paperless document mentions that amount.
#[tokio::test]
async fn code_lookup_is_no_oracle_for_excluded_documents() {
    use manualhive_core::DocType;
    let app = app();
    app.turn_on().await;
    let corpus = manualhive_search::fixtures::insert_corpus(&app.db.connect().unwrap());
    let device = corpus.dishwasher;
    let (s, link) = app
        .send(
            Req::get("/api/links")
                .method(Method::POST)
                .bearer(&app.editor)
                .json(
                    json!({ "url": "https://manuals.example/boiler", "title": "Boiler",
                              "notes": "Bought for EUR 799 at the fair", "timestamps": [],
                              "doc_type": "web_manual", "device_id": device }),
                ),
        )
        .await;
    assert!(s.is_success(), "{link}");
    let link = link["document"]["id"]
        .as_i64()
        .or_else(|| link["id"].as_i64())
        .unwrap();
    let paperless = {
        let conn = app.db.connect().unwrap();
        let (pdoc, _) = manualhive_db::integrations::create_paperless_link(
            &conn,
            &manualhive_db::integrations::NewPaperlessLink {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                paperless_id: 42,
                origin: "http://paperless.lan:8000".into(),
                title: "Boiler service".into(),
                original_filename: "boiler.pdf".into(),
                doc_type: DocType::Manual,
                content: "Annual service\nInvoice total EUR 799".into(),
                mime: Some("application/pdf".into()),
            },
        )
        .unwrap();
        manualhive_db::documents::link(&conn, device, pdoc.id).unwrap();
        pdoc.id
    };
    let (s, card) = app
        .send(
            Req::get(&format!("/api/devices/{device}/codes"))
                .method(Method::POST)
                .bearer(&app.editor)
                .json(json!({ "code": "EUR 799", "meaning": "what it cost", "remedy": "" })),
        )
        .await;
    assert!(s.is_success(), "{card}");

    let listed = |v: &Value, id: i64| {
        let text = v.to_string();
        text.contains(&format!("\"id\":{id},")) || text.contains(&format!("\"id\":{id}}}"))
    };
    // Signed in, the code finds both documents and the card.
    let (s, v) = app
        .send(Req::get("/api/codes/EUR799").bearer(&app.reader))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(listed(&v, link) && listed(&v, paperless), "{v}");
    assert!(v.to_string().contains("what it cost"), "{v}");
    let (_, cards) = app
        .send(Req::get(&format!("/api/devices/{device}/codes")).bearer(&app.reader))
        .await;
    assert!(cards.to_string().contains("what it cost"), "{cards}");

    // A guest gets exactly what an unknown code gets.
    let (s, v) = app.send(Req::get("/api/codes/EUR799")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!listed(&v, link) && !listed(&v, paperless), "{v}");
    let (s2, unknown) = app.send(Req::get("/api/codes/EUR798")).await;
    assert_eq!(s, s2);
    for key in ["devices", "other_pages"] {
        assert_eq!(v[key], unknown[key], "{key}: {v} vs {unknown}");
    }
    assert_eq!(v["devices"], json!([]), "{v}");
    // The device's code list has no card from those documents either,
    // nor the card whose code is the amount (not even its `code_key`).
    let (_, cards) = app
        .send(Req::get(&format!("/api/devices/{device}/codes")))
        .await;
    for c in cards.as_array().unwrap() {
        let d = c["document_id"].as_i64();
        assert!(d != Some(link) && d != Some(paperless), "{cards}");
    }
    assert!(!cards.to_string().contains("799"), "{cards}");
    assert!(!cards.to_string().contains("what it cost"), "{cards}");
}

/// The guard against future leaks: an amount typed into every text the
/// fixture can reach (device facts, brand, location, notes, essentials,
/// tasks, the repair log, code cards, pins, labels, consumables, synonyms,
/// document titles and file names, PDF metadata, import provenance, a
/// link's title, notes and timestamp labels) never appears in any guest
/// response, body or header, on any route of [`LAN_READS`] (each probed
/// with the fixture's ids, GET and HEAD). A new route with a new
/// placeholder fails here until it is given ids.
#[tokio::test]
async fn no_guest_response_carries_an_owner_typed_amount() {
    use manualhive_core::DocType;
    use sha2::Digest;
    const MARK: &str = "Kaufpreis 4711,99 €";
    // Forms the amount can take in a response (as typed, normalized,
    // URL-encoded, with a dot).
    const LEAKS: &[&str] = &["4711,99", "471199", "4711.99", "4711%2C99", "4711%2c99"];
    const HA_PROBE: &str = "ha-guest-probe-71";

    let app = app();
    app.turn_on().await;
    let corpus = manualhive_search::fixtures::insert_corpus(&app.db.connect().unwrap());
    let device = corpus.dishwasher;
    let manual = corpus.dishwasher_doc;
    let editor = app.editor.clone();
    let post = |path: String, body: Value| {
        let app = &app;
        let editor = editor.clone();
        async move {
            let (s, v) = app
                .send(
                    Req::get(&path)
                        .method(Method::POST)
                        .bearer(&editor)
                        .json(body),
                )
                .await;
            assert!(s.is_success(), "{path}: {s} {v}");
            v
        }
    };

    let location = post("/api/locations".into(), json!({ "name": MARK })).await["id"]
        .as_i64()
        .unwrap();
    let (s, v) = app
        .send(
            Req::get(&format!("/api/devices/{device}"))
                .method(Method::PUT)
                .bearer(&app.editor)
                .json(json!({
                    "name": MARK, "brand": MARK, "model": MARK, "serial": MARK,
                    "category": MARK, "device_type": MARK, "location_id": location,
                    "price_cents": 471_199, "currency": "EUR", "seller": MARK,
                    "warranty_end": "2099-01-01", "warranty_notes": MARK,
                    "custom_fields": { "Note": MARK, "Colour": "white" }
                })),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let dev = format!("/api/devices/{device}");
    let essential = post(
        "/api/house-essentials".into(),
        json!({ "title": MARK, "body": MARK, "location_id": location }),
    )
    .await["id"]
        .as_i64()
        .unwrap();
    post(format!("{dev}/notes"), json!({ "body": MARK })).await;
    post(
        format!("{dev}/tasks"),
        json!({ "title": MARK, "every": 1, "unit": "month", "notes": MARK }),
    )
    .await;
    post(
        format!("{dev}/log"),
        json!({ "kind": "repair", "date": "2026-01-02", "description": MARK, "who": MARK,
                "cost_cents": 471_199, "currency": "EUR" }),
    )
    .await;
    post(
        format!("{dev}/codes"),
        json!({ "code": "E24", "meaning": MARK, "remedy": MARK, "document_id": manual, "page_no": 2 }),
    )
    .await;
    // A card whose code is the amount itself (its `code_key` copies it).
    post(
        format!("{dev}/codes"),
        json!({ "code": "EUR 4711,99", "meaning": "Kaufpreis", "remedy": "" }),
    )
    .await;
    post(
        format!("{dev}/consumables"),
        json!({ "name": MARK, "part_number": MARK,
                "shop_url": "https://shop.example/p?price=4711,99" }),
    )
    .await;
    post(
        "/api/synonyms".into(),
        json!({ "terms": [MARK, "Anschaffung"] }),
    )
    .await;
    let pin = post(
        format!("{dev}/pins"),
        json!({ "document_id": manual, "page_no": 2, "title": MARK }),
    )
    .await;
    let mut labels = Vec::new();
    for body in [
        json!({ "pin_id": pin["id"], "caption": MARK }),
        json!({ "device_id": device, "caption": MARK }),
    ] {
        labels.push(
            post("/api/labels".into(), body).await["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let link = post(
        "/api/links".into(),
        json!({ "url": "https://manuals.example/dishwasher", "title": MARK, "notes": MARK,
                "timestamps": [], "doc_type": "web_manual", "device_id": device }),
    )
    .await;
    let link = link["document"]["id"]
        .as_i64()
        .or_else(|| link["id"].as_i64())
        .unwrap_or_else(|| panic!("{link}"));
    let video = post(
        "/api/links".into(),
        json!({ "url": "https://www.youtube.com/watch?v=abcdefghijk", "title": "Pump video",
                "notes": "", "timestamps": [{ "seconds": 30, "label": MARK }],
                "doc_type": "video", "device_id": device }),
    )
    .await;
    let video = video["document"]["id"]
        .as_i64()
        .or_else(|| video["id"].as_i64())
        .unwrap_or_else(|| panic!("{video}"));
    // A link whose address carries the price: its saved copy
    // names that address in its header comment, as the sanitizer writes it.
    let priced = post(
        "/api/links".into(),
        json!({ "url": "https://manuals.example/boiler?Kaufpreis=4711,99EUR", "title": "Boiler",
                "notes": "", "timestamps": [], "doc_type": "web_manual", "device_id": device }),
    )
    .await;
    let priced = priced["document"]["id"]
        .as_i64()
        .or_else(|| priced["id"].as_i64())
        .unwrap_or_else(|| panic!("{priced}"));
    // A stored file named with the amount, with PDF metadata and import
    // provenance full of it, and the manual retitled.
    let file = {
        let bytes = b"%PDF-1.4 kept file".to_vec();
        let sha: String = sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = manualhive_core::store::path_for(&app.state.config.data_dir.join("store"), &sha)
            .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let conn = app.db.connect().unwrap();
        let (doc, _) = manualhive_db::documents::insert_or_get_from(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: sha,
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: format!("{MARK}.pdf"),
                title: None,
                doc_type: DocType::Manual,
                provenance: manualhive_db::documents::Provenance {
                    source_url: Some("https://example.com/m.pdf?Kaufpreis=4711,99".into()),
                    ..Default::default()
                },
            },
            Some(&manualhive_db::documents::ImportOrigin {
                source: "email".into(),
                detail: MARK.into(),
                device_hint: Some(MARK.into()),
            }),
        )
        .unwrap();
        let meta = json!({ "Title": MARK, "Author": MARK, "Creator": MARK,
                           "Producer": MARK, "Subject": MARK, "Keywords": MARK });
        manualhive_db::documents::set_pdf_info(&conn, doc.id, 1, Some(&meta)).unwrap();
        manualhive_db::documents::link(&conn, device, doc.id).unwrap();
        manualhive_search::fixtures::add_page(&conn, doc.id, 1, "Drain pump care", "en", false);
        manualhive_db::documents::update_meta(
            &conn,
            manual,
            &manualhive_db::documents::DocumentMeta {
                title: Some(MARK.into()),
                doc_type: DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap();
        // A saved copy of the web manual (the web page's own text).
        let html = b"<html><body><p>Clean the drain filter monthly.</p></body></html>".to_vec();
        let hsha: String = sha2::Sha256::digest(&html)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let hpath =
            manualhive_core::store::path_for(&app.state.config.data_dir.join("store"), &hsha)
                .unwrap();
        std::fs::create_dir_all(hpath.parent().unwrap()).unwrap();
        std::fs::write(&hpath, &html).unwrap();
        manualhive_db::links::set_snapshot(
            &conn,
            link,
            &hsha,
            html.len() as i64,
            "Clean the drain filter monthly.",
        )
        .unwrap();
        manualhive_db::links::refresh_page(&conn, link).unwrap();
        let html = b"<!-- Saved by Manual Hive from https://manuals.example/boiler?Kaufpreis=4711,99EUR on 2026-12-01; scripts removed. -->\n<html><body><a href=\"https://manuals.example/boiler?Kaufpreis=4711,99EUR#descale\">Descale</a> the boiler yearly.</body></html>".to_vec();
        let psha: String = sha2::Sha256::digest(&html)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let ppath =
            manualhive_core::store::path_for(&app.state.config.data_dir.join("store"), &psha)
                .unwrap();
        std::fs::create_dir_all(ppath.parent().unwrap()).unwrap();
        std::fs::write(&ppath, &html).unwrap();
        manualhive_db::links::set_snapshot(
            &conn,
            priced,
            &psha,
            html.len() as i64,
            "Descale the boiler yearly.",
        )
        .unwrap();
        manualhive_db::links::refresh_page(&conn, priced).unwrap();
        doc.id
    };
    // A Paperless-linked document (title, file name and text full
    // of the amount) and a device made from a Homebox item, with an
    // attachment imported from Homebox.
    let (paperless, homebox_device, homebox_doc) = {
        let conn = app.db.connect().unwrap();
        let (pdoc, _) = manualhive_db::integrations::create_paperless_link(
            &conn,
            &manualhive_db::integrations::NewPaperlessLink {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                paperless_id: 41,
                origin: "http://paperless.lan:8000".into(),
                title: MARK.into(),
                original_filename: format!("{MARK}.pdf"),
                doc_type: DocType::Manual,
                content: format!("Drain pump care\n{MARK}\u{c}Clean the drain filter"),
                mime: Some("application/pdf".into()),
            },
        )
        .unwrap();
        manualhive_db::documents::link(&conn, device, pdoc.id).unwrap();
        let hdev = manualhive_db::devices::create(
            &conn,
            manualhive_db::spaces::DEFAULT_SPACE_ID,
            &manualhive_db::devices::DeviceInput {
                location_id: Some(location),
                name: MARK.into(),
                model: Some(MARK.into()),
                serial: Some(MARK.into()),
                purchase_date: Some("2023-05-02".into()),
                price_cents: Some(471_199),
                currency: Some("EUR".into()),
                seller: Some(MARK.into()),
                warranty_notes: Some(MARK.into()),
                ..Default::default()
            },
        )
        .unwrap();
        manualhive_db::integrations::set_device_homebox(
            &conn,
            hdev.id,
            "7f1c2a9e-1111-4c4c-9e9e-123456789abc",
            "http://homebox.lan:7745/item/7f1c2a9e-1111-4c4c-9e9e-123456789abc",
        )
        .unwrap();
        let bytes = b"%PDF-1.4 homebox attachment".to_vec();
        let sha: String = sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = manualhive_core::store::path_for(&app.state.config.data_dir.join("store"), &sha)
            .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let (hdoc, _) = manualhive_db::documents::insert_or_get_from(
            &conn,
            &manualhive_db::documents::NewDocument {
                space_id: manualhive_db::spaces::DEFAULT_SPACE_ID,
                sha256: sha,
                size: bytes.len() as i64,
                mime: "application/pdf".into(),
                original_filename: format!("{MARK}.pdf"),
                title: Some(MARK.into()),
                doc_type: DocType::Manual,
                provenance: Default::default(),
            },
            Some(&manualhive_db::documents::ImportOrigin {
                source: "homebox".into(),
                detail: format!("Homebox item 7f1c: {MARK}"),
                device_hint: None,
            }),
        )
        .unwrap();
        manualhive_db::integrations::set_external_ref(&conn, hdoc.id, "homebox:7f1c/att-1")
            .unwrap();
        manualhive_db::documents::link(&conn, hdev.id, hdoc.id).unwrap();
        manualhive_search::fixtures::add_page(&conn, hdoc.id, 1, "Pump manual", "en", false);
        // The device also stands for a Home Assistant device.
        manualhive_db::integrations::set_device_ha(&conn, hdev.id, Some(HA_PROBE)).unwrap();
        (pdoc.id, hdev.id, hdoc.id)
    };
    app.state.search.sync().unwrap();

    // The owner sees the other servers' addresses and the HA device id ...
    for (path, wanted) in [
        (format!("/api/devices/{homebox_device}"), "homebox.lan"),
        (format!("/api/devices/{homebox_device}"), HA_PROBE),
        (format!("/api/documents/{paperless}"), "paperless.lan"),
    ] {
        let (_, v) = app.send(Req::get(&path).bearer(&app.reader)).await;
        assert!(v.to_string().contains(wanted), "{path}: {v}");
    }

    // The owner sees the amount (the fixture is real) ...
    for path in [
        dev.clone(),
        format!("/api/documents/{link}/pages/1"),
        format!("/api/documents/{file}"),
        format!("/api/documents/{paperless}/pages/1"),
        format!("/api/devices/{homebox_device}"),
        "/api/synonyms".to_owned(),
    ] {
        let (_, v) = app.send(Req::get(&path).bearer(&app.reader)).await;
        assert!(v.to_string().contains("4711,99"), "{path}: {v}");
    }
    let (_, v) = app
        .send(Req::get("/api/search?q=Kaufpreis").bearer(&app.reader))
        .await;
    assert!(v["total"].as_u64().unwrap() >= 1, "{v}");

    // ... no guest response does, on any listed route.
    let ids = |route: &str| -> Vec<String> {
        let rest = route.trim_start_matches("/api/");
        let first = rest.split('/').next().unwrap();
        let list: Vec<String> = match first {
            "devices" => vec![
                device.to_string(),
                corpus.coffee.to_string(),
                homebox_device.to_string(),
            ],
            "documents" => [
                manual,
                file,
                link,
                video,
                priced,
                corpus.coffee_doc,
                paperless,
                homebox_doc,
            ]
            .iter()
            .map(i64::to_string)
            .collect(),
            "locations" => vec![location.to_string()],
            "labels" => labels.clone(),
            "house-essentials" => vec![essential.to_string()],
            "codes" => vec!["E24".into()],
            _ => Vec::new(),
        };
        list
    };
    let mut probed = 0;
    for route in LAN_READS {
        let mut urls: Vec<String> = Vec::new();
        if route.contains('{') {
            for id in ids(route) {
                let url = route
                    .replace("{id}", &id)
                    .replace("{code}", &id)
                    .replace("{page}", "1");
                assert!(!url.contains('{'), "give {route} fixture ids in this test");
                urls.push(url);
            }
            assert!(!urls.is_empty(), "give {route} fixture ids in this test");
        } else {
            urls.push(route.to_string());
        }
        let extra: Vec<String> = urls
            .iter()
            .flat_map(|u| match u.as_str() {
                "/api/search" | "/api/search/best" => [
                    "Kaufpreis",
                    "4711",
                    "drain",
                    "pump",
                    "E24",
                    "manual",
                    "dishwasher",
                    "filter",
                ]
                .iter()
                .map(|q| format!("{u}?q={q}&all_languages=true"))
                .collect(),
                "/api/maintenance/due" => vec![format!("{u}?within_days=366")],
                "/api/labels" => vec![format!("{u}?device={device}")],
                "/api/documents/{id}/pages/1/matches" => vec![],
                _ => vec![],
            })
            .collect();
        urls.extend(extra);
        if route.ends_with("/matches") {
            urls = urls
                .into_iter()
                .flat_map(|u| ["Kaufpreis", "4711", "drain"].map(|q| format!("{u}?q={q}")))
                .collect();
        }
        for url in urls {
            for method in [Method::GET, Method::HEAD] {
                let mut req = Request::builder()
                    .method(method.clone())
                    .uri(&url)
                    .header(header::HOST, "192.168.1.10:8080")
                    .body(Body::empty())
                    .unwrap();
                req.extensions_mut()
                    .insert(ConnectInfo(SocketAddr::new(HOME.parse().unwrap(), 40000)));
                let res = app.router.clone().oneshot(req).await.unwrap();
                let status = res.status();
                assert_ne!(status, StatusCode::UNAUTHORIZED, "{method} {url}");
                let headers = format!("{:?}", res.headers());
                let body = res.into_body().collect().await.unwrap().to_bytes();
                let body = String::from_utf8_lossy(&body);
                // ... nor the addresses of the household's other servers or
                // the Home Assistant device id.
                for leak in ["paperless.lan", "homebox.lan", HA_PROBE] {
                    assert!(
                        !body.contains(leak) && !headers.contains(leak),
                        "{method} {url} ({status}) leaks {leak}: {body}"
                    );
                }
                for leak in LEAKS {
                    assert!(
                        !headers.contains(leak),
                        "{method} {url} header leaks: {headers}"
                    );
                    assert!(
                        !body.contains(leak),
                        "{method} {url} ({status}) leaks: {body}"
                    );
                }
                probed += 1;
            }
        }
    }
    assert!(probed > 100, "{probed}");

    // The link's page is rebuilt with the owner's text scrubbed; the saved
    // web page's text stays; the link is left out of guests' search
    // entirely (so no hit or total can reveal what the owner wrote).
    let (_, v) = app
        .send(Req::get(&format!("/api/documents/{link}/pages/1")))
        .await;
    let text = v["text"].as_str().unwrap();
    assert!(
        text.contains("[redacted]") && text.contains("Clean the drain filter"),
        "{v}"
    );
    for q in ["Kaufpreis", "drain", "filter", "manuals"] {
        let (_, v) = app.send(Req::get(&format!("/api/search?q={q}"))).await;
        assert!(
            v["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["document"]["id"] != link && h["document"]["id"] != video),
            "{q}: {v}"
        );
    }
    let (_, signed) = app
        .send(Req::get("/api/search?q=filter&limit=50").bearer(&app.reader))
        .await;
    assert!(
        signed["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["document"]["id"] == link),
        "{signed}"
    );
    // The Paperless document's text is the household's own: scrubbed line
    // by line for guests, and the document is left out of their search;
    // its file is only for signed-in members.
    let (_, v) = app
        .send(Req::get(&format!("/api/documents/{paperless}/pages/1")))
        .await;
    let text = v["text"].as_str().unwrap();
    assert!(
        text.contains("[redacted]") && text.contains("Drain pump care"),
        "{v}"
    );
    for q in ["Kaufpreis", "drain", "filter", "pump"] {
        let (_, v) = app.send(Req::get(&format!("/api/search?q={q}"))).await;
        assert!(
            v["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["document"]["id"] != paperless),
            "{q}: {v}"
        );
    }
    let (s, _) = app
        .send(Req::get(&format!(
            "/api/documents/{paperless}/paperless/file"
        )))
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, v) = app
        .send(Req::get(&format!("/api/devices/{homebox_device}")))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["price_cents"], Value::Null, "{v}");
    assert_eq!(
        v["homebox"]["item_id"],
        "7f1c2a9e-1111-4c4c-9e9e-123456789abc"
    );
    // The saved copy is the web page's own HTML: nothing of the owner's.
    let (s, _) = app
        .send(Req::get(&format!("/api/documents/{link}/snapshot")))
        .await;
    assert_eq!(s, StatusCode::OK);
    // ... unless the address it was saved from carries an amount: then the
    // copy (whose header and links name that address) answers like a
    // missing document. Signed in, it is served as usual.
    for m in [Method::GET, Method::HEAD] {
        let mut answers = Vec::new();
        for id in [priced, 999_999] {
            let mut req = Request::builder()
                .method(m.clone())
                .uri(format!("/api/documents/{id}/snapshot"))
                .header(header::HOST, "192.168.1.10:8080")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(HOME.parse().unwrap(), 40000)));
            let res = app.router.clone().oneshot(req).await.unwrap();
            let status = res.status();
            let mut headers = res.headers().clone();
            headers.remove(header::DATE);
            let body = res.into_body().collect().await.unwrap().to_bytes();
            answers.push((status, format!("{headers:?}"), body));
        }
        assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{m}");
        assert_eq!(answers[0], answers[1], "{m}");
    }
    let (s, _) = app
        .send(Req::get(&format!("/api/documents/{priced}/snapshot")).bearer(&app.reader))
        .await;
    assert_eq!(s, StatusCode::OK);
    // Its record shows neither the address nor that a copy exists.
    let (_, v) = app
        .send(Req::get(&format!("/api/documents/{priced}")))
        .await;
    assert_eq!(v["link"]["url"], "[redacted]", "{v}");
    assert_eq!(v["link"]["snapshot"], Value::Null, "{v}");
    let (_, v) = app.send(Req::get(&format!("/api/documents/{link}"))).await;
    assert!(v["link"]["snapshot"].is_object(), "{v}");
    // The stored file keeps its bytes but not its name.
    for m in [Method::GET, Method::HEAD] {
        for suffix in ["file", "pdf"] {
            let mut req = Request::builder()
                .method(m.clone())
                .uri(format!("/api/documents/{file}/{suffix}"))
                .header(header::HOST, "192.168.1.10:8080")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(HOME.parse().unwrap(), 40000)));
            let res = app.router.clone().oneshot(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{m} {suffix}");
            assert_eq!(
                res.headers()[header::CONTENT_DISPOSITION],
                format!("inline; filename=\"document-{file}.pdf\"").as_str(),
                "{m} {suffix}"
            );
        }
    }
    // Signed in, the real name stays.
    let mut req = Request::builder()
        .uri(format!("/api/documents/{file}/file"))
        .header(header::HOST, "192.168.1.10:8080")
        .header(header::AUTHORIZATION, format!("Bearer {}", app.reader))
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(HOME.parse().unwrap(), 40000)));
    let res = app.router.clone().oneshot(req).await.unwrap();
    let cd = res.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(cd.contains("4711"), "{cd}");
}
