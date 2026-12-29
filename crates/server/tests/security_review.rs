//! release security review: sweeps over every documented route of
//! the real router (real SQLite in a temporary directory), so a route added
//! later without CSRF protection or with a missing role check fails here.
//!
//! - Every state-changing `/api` operation refuses a session cookie without
//!   the CSRF header, with a cross-site `Origin` and with `Origin: null`.
//! - No operation documented for editors or admins answers a reader (or,
//!   for admin operations, an editor) with success.
//! - Session cookies carry `HttpOnly`, `SameSite=Lax` and `Path=/`; every
//!   kind of response carries the hardening headers.
//! - The database file holding password hashes and integration secrets is
//!   private to the server's user.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_server::api::spec::Access;
use manualhive_server::auth::{CSRF_HEADER, hash_token, random_hex};
use manualhive_server::{AppState, route_table, router};
use tower::ServiceExt;

struct App {
    router: Router,
    db: Database,
    dir: tempfile::TempDir,
}

/// An installation in use: an admin, an editor and a reader with sessions,
/// one device and one location (ids 1), MCP and share links switched on so
/// their routes are probed past the switch.
fn app() -> (App, [String; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let conn = db.connect().unwrap();
    let mut cookies = Vec::new();
    for (name, role) in [
        ("admin", Role::Admin),
        ("editor", Role::Editor),
        ("reader", Role::Reader),
    ] {
        let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
        let secret = random_hex(32);
        let expires = manualhive_db::now_ms() + 3_600_000;
        manualhive_db::sessions::create(&conn, &hash_token(&secret), user.id, expires, None)
            .unwrap();
        cookies.push(format!("mh_session={secret}"));
    }
    manualhive_db::devices::create(
        &conn,
        1,
        &manualhive_db::devices::DeviceInput {
            name: "Washer".into(),
            ..Default::default()
        },
    )
    .unwrap();
    manualhive_db::locations::create(&conn, 1, None, "Kitchen").unwrap();
    manualhive_db::settings::set(&conn, "mcp", &serde_json::json!({"enabled": true})).unwrap();
    let router = router(AppState::new(config, db.clone()).unwrap());
    let cookies: [String; 3] = cookies.try_into().unwrap();
    (App { router, db, dir }, cookies)
}

/// A concrete request path for a route pattern (`{id}` → `1`).
fn concrete(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            if seg.starts_with('{') && seg.ends_with('}') {
                "1"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn is_unsafe(m: &Method) -> bool {
    !matches!(
        *m,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let res = router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// Every state-changing operation under `/api` refuses a cookie request
/// that a cross-site page could make: no CSRF header and no `Origin`, a
/// foreign `Origin`, `Origin: null` (sandboxed frames, some redirects).
#[tokio::test]
async fn every_state_changing_route_needs_csrf_protection() {
    let (app, [admin, _, _]) = app();
    let mut probed = 0;
    let mut wrong = Vec::new();
    for route in route_table() {
        if !route.path.starts_with("/api/") {
            continue;
        }
        for op in route.ops.iter().filter(|op| is_unsafe(&op.method)) {
            for origin in [None, Some("https://evil.example"), Some("null")] {
                let mut req = Request::builder()
                    .method(op.method.clone())
                    .uri(concrete(&route.path))
                    .header(header::HOST, "hive.local:8080")
                    .header(header::COOKIE, &admin)
                    .header(header::CONTENT_TYPE, "application/json");
                if let Some(o) = origin {
                    req = req.header(header::ORIGIN, o);
                }
                let (status, json) = send(&app.router, req.body(Body::from("{}")).unwrap()).await;
                probed += 1;
                if status != StatusCode::FORBIDDEN || json["error"] != "csrf" {
                    wrong.push(format!(
                        "{} {} (origin {origin:?}): {status} {json}",
                        op.method, route.path
                    ));
                }
            }
        }
    }
    assert!(probed > 300, "{probed} requests");
    assert!(
        wrong.is_empty(),
        "accepted without CSRF protection: {wrong:#?}"
    );
}

/// A cross-site page cannot reach a state-changing route by sending a form
/// whose `Origin` only *starts* like the server's (`hive.local:8080.evil`),
/// nor with the right host under another scheme behind a TLS proxy.
#[tokio::test]
async fn look_alike_origins_are_cross_site() {
    let (app, [admin, _, _]) = app();
    for (origin, extra) in [
        ("http://hive.local:8080.evil.example", None),
        ("http://hive.local", None),
        ("http://evil.example/hive.local:8080", None),
        (
            "http://hive.local:8080",
            Some(("x-forwarded-proto", "https")),
        ),
    ] {
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/users")
            .header(header::HOST, "hive.local:8080")
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, &admin)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some((k, v)) = extra {
            req = req.header(k, v);
        }
        let body =
            serde_json::json!({"username": "kid", "password": "kid-password", "role": "reader"});
        let (status, json) =
            send(&app.router, req.body(Body::from(body.to_string())).unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}: {json}");
        assert_eq!(json["error"], "csrf", "{origin}");
    }
}

/// No operation documented for editors or admins succeeds for a reader,
/// and no admin operation for an editor (whatever the operation's own
/// checks after the role: the role check comes first or the answer is a
/// refusal anyway).
#[tokio::test]
async fn roles_are_enforced_on_every_documented_route() {
    let (app, [_, editor, reader]) = app();
    let mut probed = 0;
    let mut wrong = Vec::new();
    for route in route_table() {
        if !route.path.starts_with("/api/") {
            continue;
        }
        for op in &route.ops {
            let callers: &[(&str, &String)] = match op.access {
                Access::Admin => &[("reader", &reader), ("editor", &editor)],
                Access::Editor => &[("reader", &reader)],
                _ => &[],
            };
            for (who, cookie) in callers {
                let req = Request::builder()
                    .method(op.method.clone())
                    .uri(concrete(&route.path))
                    .header(header::COOKIE, cookie.as_str())
                    .header(CSRF_HEADER, "1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap();
                let (status, json) = send(&app.router, req).await;
                probed += 1;
                if status.is_success() || status.is_redirection() || status.is_server_error() {
                    wrong.push(format!(
                        "{} {} as {who}: {status} {json}",
                        op.method, route.path
                    ));
                }
            }
        }
    }
    assert!(probed > 150, "{probed} requests");
    assert!(wrong.is_empty(), "role not enforced: {wrong:#?}");
}

/// The session cookie cannot be read by scripts, is not sent on
/// cross-site subrequests or form posts, and covers the whole app.
#[tokio::test]
async fn session_cookie_flags() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let router = router(AppState::new(config, db).unwrap());
    let body = serde_json::json!({"username": "admin", "password": "admin-password-1", "languages": ["en"]});
    let res = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/setup")
                .header(CSRF_HEADER, "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let cookie = res.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    for flag in ["HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(cookie.contains(flag), "{cookie} lacks {flag}");
    }
    let secret = cookie
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("mh_session=");
    assert_eq!(secret.len(), 64, "256 random bits");
    assert!(secret.bytes().all(|b| b.is_ascii_hexdigit()));
}

/// Every kind of response carries the hardening headers: JSON, errors,
/// unknown API paths, the app shell, share-link 404s and MCP.
#[tokio::test]
async fn every_kind_of_response_is_hardened() {
    let (app, [admin, _, _]) = app();
    let cases: Vec<(Method, &str, bool)> = vec![
        (Method::GET, "/api/health", false),
        (Method::GET, "/api/devices", true),
        (Method::GET, "/api/no-such-route", true),
        (Method::GET, "/api/devices/999999", true),
        (Method::GET, "/", false),
        (Method::GET, "/some/app/route", false),
        (Method::GET, "/s/not-a-real-secret", false),
        (Method::GET, "/go/1", false),
        (Method::POST, "/mcp", false),
        (Method::DELETE, "/api/devices/1", false),
    ];
    for (method, path, signed_in) in cases {
        let mut req = Request::builder().method(method.clone()).uri(path);
        if signed_in {
            req = req.header(header::COOKIE, &admin);
        }
        let res = app
            .router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let h = res.headers();
        assert_eq!(h["x-content-type-options"], "nosniff", "{method} {path}");
        assert!(h.contains_key(header::REFERRER_POLICY), "{method} {path}");
        let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains("frame-ancestors"), "{method} {path}: {csp}");
        assert!(!csp.contains("'unsafe-eval'"), "{method} {path}: {csp}");
        assert!(
            !h.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            "{method} {path}: no CORS is ever granted"
        );
    }
}

/// No CORS preflight is ever granted, so a cross-site page can neither add
/// the CSRF header nor an `Authorization` header.
#[tokio::test]
async fn cors_preflights_are_never_granted() {
    let (app, _) = app();
    for path in ["/api/users", "/api/devices", "/mcp", "/api/auth/login"] {
        let req = Request::builder()
            .method(Method::OPTIONS)
            .uri(path)
            .header(header::ORIGIN, "https://evil.example")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(
                header::ACCESS_CONTROL_REQUEST_HEADERS,
                "x-manualhive-csrf, authorization",
            )
            .body(Body::empty())
            .unwrap();
        let res = app.router.clone().oneshot(req).await.unwrap();
        assert!(!res.status().is_success(), "{path}: {}", res.status());
        assert!(
            !res.headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
        assert!(
            !res.headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_HEADERS)
        );
    }
}

/// The database holds password hashes, session hashes and the write-only
/// integration secrets in plain text: it (and its WAL) is readable by the
/// server's user only, whatever the umask.
#[cfg(unix)]
#[test]
fn the_database_is_private_to_the_server_user() {
    use std::os::unix::fs::PermissionsExt;
    let (app, _) = app();
    // Something is written, so the WAL exists.
    let conn = app.db.connect().unwrap();
    manualhive_db::settings::set(&conn, "probe", &1).unwrap();
    for name in ["manualhive.db", "manualhive.db-wal", "manualhive.db-shm"] {
        let path = app.dir.path().join(name);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let mode = meta.permissions().mode() & 0o777;
        assert_eq!(mode & 0o077, 0, "{name} is {mode:o}");
    }
    // A database left readable by an older version is tightened on open.
    drop(conn);
    let db_path = app.dir.path().join("manualhive.db");
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    Database::open_in_dir(app.dir.path()).unwrap();
    let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

/// Before the first account exists, whoever completes setup becomes
/// admin. A page elsewhere that rebinds its own name to the server's
/// address is same-origin for the browser (CSRF rules do not stop it), but
/// its requests name the attacker's host: refused. The server's address,
/// local names and requests through a trusted proxy are accepted.
#[tokio::test]
async fn setup_is_refused_under_a_foreign_host_name() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    async fn try_setup(host: &str, peer: &str, trusted: &str) -> (StatusCode, serde_json::Value) {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_owned(),
            trusted_proxies: if trusted.is_empty() {
                Vec::new()
            } else {
                vec![manualhive_core::config::IpNet::parse(trusted).unwrap()]
            },
            ..Config::default()
        };
        let db = Database::open_in_dir(&config.data_dir).unwrap();
        let router = router(AppState::new(config, db).unwrap());
        let body = serde_json::json!({"username": "admin", "password": "admin-password-1"});
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/api/setup")
            .header(header::HOST, host)
            .header(header::ORIGIN, format!("http://{host}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let peer: SocketAddr = peer.parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        send(&router, req).await
    }
    for host in [
        "rebind.attacker.example",
        "rebind.attacker.example:8080",
        "192.168.1.10.nip.attacker.example",
        "manuals.example.com",
    ] {
        let (status, json) = try_setup(host, "192.168.1.20:50000", "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host}: {json}");
        assert_eq!(json["error"], "setup_host", "{host}");
        // The message says how to get past it.
        let message = json["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("IP address") && message.contains("fritz.box"),
            "{message}"
        );
    }
    for host in [
        "192.168.1.10:8080",
        "[fd00::10]:8080",
        "localhost:8080",
        "nas:8080",
        "manualhive.local",
        "hive.home.arpa",
        "hive.localhost",
    ] {
        let (status, json) = try_setup(host, "192.168.1.20:50000", "").await;
        assert_eq!(status, StatusCode::CREATED, "{host}: {json}");
    }
    // Through a trusted reverse proxy (a public name) or Home Assistant
    // Ingress.
    let (status, json) = try_setup("manuals.example.com", "10.0.0.2:40000", "10.0.0.2/32").await;
    assert_eq!(status, StatusCode::CREATED, "{json}");
    // A trusted proxy elsewhere does not help a direct request.
    let (status, _) = try_setup("manuals.example.com", "192.168.1.20:50000", "10.0.0.2/32").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// SSRF through URL import: every way of writing a loopback, private,
/// unspecified or cloud metadata address as a URL literal is refused before
/// a connection is made (the URL parser normalizes decimal, hex, octal and
/// shortened IPv4 forms; IPv6 forms that embed an IPv4 address are vetted
/// as that address), with home-network imports off (the default).
#[tokio::test]
async fn url_import_refuses_every_spelling_of_an_internal_address() {
    let (app, [admin, _, _]) = app();
    for url in [
        "http://127.0.0.1/x.pdf",
        "http://2130706433/x.pdf",
        "http://0x7f000001/x.pdf",
        "http://0177.0.0.1/x.pdf",
        "http://127.1/x.pdf",
        "http://0/x.pdf",
        "http://0.0.0.0/x.pdf",
        "http://[::]/x.pdf",
        "http://[::1]/x.pdf",
        "http://[::ffff:127.0.0.1]/x.pdf",
        "http://[::ffff:7f00:1]/x.pdf",
        "http://[0:0:0:0:0:ffff:a00:1]/x.pdf",
        "http://[::127.0.0.1]/x.pdf",
        "http://[64:ff9b::7f00:1]/x.pdf",
        "http://[2002:7f00:1::]/x.pdf",
        "http://[fe80::1]/x.pdf",
        "http://[fd00::1]/x.pdf",
        "http://10.0.0.1/x.pdf",
        "http://192.168.1.1:8080/x.pdf",
        "http://100.64.0.1/x.pdf",
        "http://169.254.169.254/latest/meta-data/",
        "http://2852039166/latest/meta-data/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://[::ffff:169.254.169.254]/latest/",
        "http://localhost/x.pdf",
        "http://localhost./x.pdf",
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/import/url")
            .header(header::COOKIE, &admin)
            .header(CSRF_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::json!({ "url": url }).to_string()))
            .unwrap();
        let (status, json) = send(&app.router, req).await;
        // `localhost.` does not resolve everywhere: refused either way.
        if url.contains("localhost.") && json["error"] == "dns_error" {
            continue;
        }
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {json}");
        assert_eq!(json["error"], "blocked_url", "{url}: {json}");
    }
    // Schemes other than http(s) and credentials in the URL never get that
    // far.
    for url in [
        "file:///etc/passwd",
        "gopher://127.0.0.1:25/",
        "ftp://example.com/x.pdf",
        "http://user:pw@example.com/x.pdf",
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/import/url")
            .header(header::COOKIE, &admin)
            .header(CSRF_HEADER, "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::json!({ "url": url }).to_string()))
            .unwrap();
        let (status, json) = send(&app.router, req).await;
        assert!(status.is_client_error(), "{url}: {status} {json}");
    }
}
