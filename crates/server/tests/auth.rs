//! Auth, setup, roles, CSRF, rate limiting and API tokens against the real
//! router with a real (temporary) SQLite database.

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::routing::post;
use http_body_util::BodyExt;
use manualhive_core::Config;
use manualhive_core::config::CookieSecure;
use manualhive_db::Database;
use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use manualhive_core::config::IpNet;
use manualhive_server::auth::{CSRF_HEADER, EditorUser, LoginLimiter};
use manualhive_server::{AppState, router_with};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN_PW: &str = "admin-password-1";

struct App {
    router: Router,
    db: Database,
    limiter: std::sync::Arc<LoginLimiter>,
    _dir: tempfile::TempDir,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
}

impl Reply {
    fn cookie(&self) -> String {
        self.headers
            .get(header::SET_COOKIE)
            .expect("Set-Cookie")
            .to_str()
            .unwrap()
            .to_owned()
    }
    /// `mh_session=<secret>` for a Cookie header.
    fn session(&self) -> String {
        self.cookie().split(';').next().unwrap().to_owned()
    }
}

/// An editor-level endpoint standing in for the library mutations of M4.
async fn editor_action(user: EditorUser) -> axum::Json<Value> {
    axum::Json(json!({ "ok": true, "by": user.user.username }))
}

fn app_with(cookie_secure: CookieSecure) -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        cookie_secure,
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let extra = manualhive_server::api::spec::Routes::new().route(
        "/test/editor-action",
        post(editor_action),
        vec![manualhive_server::api::spec::post(
            "Test: an editor action",
            manualhive_server::api::spec::Access::Editor,
        )],
    );
    let state = AppState::new(config, db.clone()).unwrap();
    let limiter = state.login_limiter.clone();
    App {
        router: router_with(state, extra),
        db,
        limiter,
        _dir: dir,
    }
}

fn app() -> App {
    app_with(CookieSecure::Auto)
}

/// How a request authenticates and whether it carries the CSRF header.
#[derive(Clone, Copy)]
enum As<'a> {
    Anon,
    /// Cookie session with the CSRF header (what the SPA sends).
    Cookie(&'a str),
    /// Cookie session without any CSRF protection.
    CookieNoCsrf(&'a str),
    Bearer(&'a str),
}

impl App {
    async fn send(
        &self,
        method: Method,
        path: &str,
        who: As<'_>,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        match who {
            As::Anon => req = req.header(CSRF_HEADER, "1"),
            As::Cookie(c) => req = req.header(header::COOKIE, c).header(CSRF_HEADER, "1"),
            As::CookieNoCsrf(c) => req = req.header(header::COOKIE, c),
            As::Bearer(t) => req = req.header(header::AUTHORIZATION, format!("Bearer {t}")),
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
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
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON body: {}", String::from_utf8_lossy(&bytes)))
        };
        Reply {
            status,
            headers,
            json,
        }
    }

    async fn get(&self, path: &str, who: As<'_>) -> Reply {
        self.send(Method::GET, path, who, None, &[]).await
    }

    async fn post(&self, path: &str, who: As<'_>, body: Value) -> Reply {
        self.send(Method::POST, path, who, Some(body), &[]).await
    }

    async fn put(&self, path: &str, who: As<'_>, body: Value) -> Reply {
        self.send(Method::PUT, path, who, Some(body), &[]).await
    }

    /// Runs setup; returns the admin's session cookie.
    async fn setup(&self) -> String {
        let r = self
            .post(
                "/api/setup",
                As::Anon,
                json!({"username": "admin", "password": ADMIN_PW, "languages": ["de", "EN", "de"]}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);
        r.session()
    }

    async fn login(&self, username: &str, password: &str) -> Reply {
        self.post(
            "/api/auth/login",
            As::Anon,
            json!({"username": username, "password": password}),
        )
        .await
    }

    /// Creates a user as admin and returns its session cookie.
    async fn user(&self, admin: &str, username: &str, role: &str) -> (i64, String) {
        let r = self
            .post(
                "/api/users",
                As::Cookie(admin),
                json!({"username": username, "password": "user-password", "role": role}),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);
        let id = r.json["id"].as_i64().unwrap();
        let login = self.login(username, "user-password").await;
        assert_eq!(login.status, StatusCode::OK, "{}", login.json);
        (id, login.session())
    }
}

#[tokio::test]
async fn setup_runs_only_once_and_stores_languages() {
    let app = app();
    let r = app.get("/api/setup", As::Anon).await;
    assert_eq!(r.json, json!({"needs_setup": true}));

    let r = app
        .post(
            "/api/setup",
            As::Anon,
            json!({"username": "admin", "display_name": "Admin", "password": ADMIN_PW, "languages": ["de", "EN", "de"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);
    assert_eq!(r.json["user"]["role"], "admin");
    assert_eq!(r.json["user"]["display_name"], "Admin");
    assert!(r.json["user"].get("password_hash").is_none());
    assert_eq!(r.json["languages"], json!(["de", "en"]));
    let cookie = r.cookie();
    assert!(cookie.starts_with("mh_session="), "{cookie}");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"));
    assert!(!cookie.contains("Secure"), "plain HTTP must not get Secure");

    // Setup signed the admin in.
    let me = app.get("/api/me", As::Cookie(&r.session())).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json["user"]["username"], "admin");
    assert_eq!(me.json["auth"]["method"], "session");

    assert_eq!(
        app.get("/api/setup", As::Anon).await.json,
        json!({"needs_setup": false})
    );
    let again = app
        .post(
            "/api/setup",
            As::Anon,
            json!({"username": "intruder", "password": "intruder-pw"}),
        )
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.json["error"], "setup_done");

    let conn = app.db.connect().unwrap();
    let langs: Vec<String> = manualhive_db::settings::get(&conn, "languages")
        .unwrap()
        .unwrap();
    assert_eq!(langs, ["de", "en"]);
    let users: i64 = conn
        .query_row("SELECT count(*) FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(users, 1);
}

#[tokio::test]
async fn passwords_and_secrets_are_stored_hashed() {
    let app = app();
    let admin = app.setup().await;
    let token = app
        .post("/api/tokens", As::Cookie(&admin), json!({"name": "ha"}))
        .await
        .json["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let conn = app.db.connect().unwrap();
    let hash: String = conn
        .query_row("SELECT password_hash FROM users", [], |r| r.get(0))
        .unwrap();
    assert!(hash.starts_with("$argon2id$"), "{hash}");
    assert!(!hash.contains(ADMIN_PW));

    let secret = admin.trim_start_matches("mh_session=");
    let sessions: Vec<String> = conn
        .prepare("SELECT token_hash FROM sessions")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!sessions.is_empty());
    assert!(sessions.iter().all(|h| h != secret && h.len() == 64));
    let stored: String = conn
        .query_row("SELECT token_hash FROM api_tokens", [], |r| r.get(0))
        .unwrap();
    assert_ne!(stored, token);
}

#[tokio::test]
async fn setup_validates_input() {
    let app = app();
    for body in [
        json!({"username": "admin", "password": "short"}),
        json!({"username": " ", "password": ADMIN_PW}),
        json!({"username": "admin", "password": ADMIN_PW, "languages": []}),
        json!({"username": "admin", "password": ADMIN_PW, "languages": ["german"]}),
    ] {
        let r = app.post("/api/setup", As::Anon, body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(r.json["error"], "invalid");
    }
    // Missing fields / bad JSON are JSON errors too.
    let r = app
        .post("/api/setup", As::Anon, json!({"username": "x"}))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.json["message"].is_string());
    assert_eq!(
        app.get("/api/setup", As::Anon).await.json["needs_setup"],
        true
    );
    // Languages default to English.
    let r = app
        .post(
            "/api/setup",
            As::Anon,
            json!({"username": "admin", "password": ADMIN_PW}),
        )
        .await;
    assert_eq!(r.json["languages"], json!(["en"]));
}

#[tokio::test]
async fn login_logout_and_wrong_password() {
    let app = app();
    app.setup().await;
    let r = app.login("admin", "wrong-password").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json["error"], "unauthorized");
    assert!(r.headers.get(header::SET_COOKIE).is_none());
    assert_eq!(
        app.login("nobody", ADMIN_PW).await.status,
        StatusCode::UNAUTHORIZED
    );

    let r = app.login("ADMIN", ADMIN_PW).await;
    assert_eq!(r.status, StatusCode::OK, "username is case-insensitive");
    assert_eq!(r.json["user"]["username"], "admin");
    let session = r.session();
    assert_eq!(
        app.get("/api/me", As::Cookie(&session)).await.status,
        StatusCode::OK
    );

    let out = app
        .send(
            Method::POST,
            "/api/auth/logout",
            As::Cookie(&session),
            None,
            &[],
        )
        .await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    assert!(out.cookie().contains("Max-Age=0"));
    let me = app.get("/api/me", As::Cookie(&session)).await;
    assert_eq!(me.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unauthenticated_requests_get_401() {
    let app = app();
    app.setup().await;
    for path in ["/api/me", "/api/users", "/api/tokens"] {
        let r = app.get(path, As::Anon).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(r.json["error"], "unauthorized");
    }
    let r = app
        .post("/api/test/editor-action", As::Anon, json!({}))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = app
        .get("/api/me", As::Cookie("mh_session=forged-session-value"))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = app
        .send(
            Method::GET,
            "/api/me",
            As::Anon,
            None,
            &[("authorization", "Basic YTpi")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

/// An `Authorization` header is authoritative even
/// next to a valid session cookie. A reverse proxy that adds
/// `Authorization: Basic user:-` to every request (YunoHost's SSOwat with
/// `auth_header` on) therefore locks everyone out; the YunoHost package turns
/// that header off (`main.auth_header = false`). Kept strict on purpose: a
/// request that names credentials is judged by them alone, so a cookie
/// riding along can never stand in for a wrong or foreign credential.
#[tokio::test]
async fn basic_authorization_is_refused_even_with_a_valid_session() {
    let app = app();
    let session = app.setup().await;
    let ok = app.get("/api/me", As::Cookie(&session)).await;
    assert_eq!(ok.status, StatusCode::OK);
    // base64("admin:-"), what SSOwat sends for a signed-in user.
    let r = app
        .send(
            Method::GET,
            "/api/me",
            As::Cookie(&session),
            None,
            &[("authorization", "Basic YWRtaW46LQ==")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json["error"], "unauthorized");
}

#[tokio::test]
async fn failed_logins_are_rate_limited() {
    let app = app();
    app.setup().await;
    for i in 0..5 {
        let r = app.login("admin", "wrong-password").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    // Even the right password is refused while throttled.
    let r = app.login("Admin", ADMIN_PW).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json["error"], "rate_limited");
    let retry: u64 = r.headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=900).contains(&retry), "{retry}");
}

/// Regression: oversized usernames must not reach the
/// login limiter, and the credential endpoints have a small body limit.
#[tokio::test]
async fn oversized_login_input_is_rejected_without_state() {
    let app = app();
    let admin = app.setup().await;
    // Longer than any valid username: generic 401, nothing remembered, from
    // many addresses and repeatedly.
    let long = "a".repeat(manualhive_db::users::MAX_USERNAME_LEN + 1);
    for i in 0..60 {
        let peer = format!("10.2.0.{}", i % 10);
        let s = login_from(&app.router, &peer, None, &long, "wrong-password").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    assert!(app.limiter.is_empty(), "{} counters", app.limiter.len());
    // A multi-megabyte username never gets parsed.
    let huge = "u".repeat(2 * 1024 * 1024);
    let r = app.login(&huge, "wrong-password").await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.json);
    assert_eq!(r.json["error"], "payload_too_large");
    assert!(app.limiter.is_empty());
    // A large but otherwise valid-looking body is refused too.
    let r = app.login("admin", &"p".repeat(20 * 1024)).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(app.limiter.is_empty());
    // The same limit guards setup and user management.
    let big = "x".repeat(20 * 1024);
    let r = app
        .post(
            "/api/setup",
            As::Anon,
            json!({"username": "a", "password": big}),
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    let r = app
        .post(
            "/api/users",
            As::Cookie(&admin),
            json!({"username": "b", "password": big, "role": "viewer"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    let r = app
        .send(
            Method::PATCH,
            "/api/users/1",
            As::Cookie(&admin),
            Some(json!({"display_name": big})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    // The real admin is unaffected.
    assert_eq!(app.login("admin", ADMIN_PW).await.status, StatusCode::OK);
}

/// A login request as if it came from TCP peer `peer`, optionally carrying an
/// `X-Forwarded-For` header.
async fn login_from(
    router: &Router,
    peer: &str,
    xff: Option<&str>,
    username: &str,
    password: &str,
) -> StatusCode {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(CSRF_HEADER, "1")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(xff) = xff {
        req = req.header("x-forwarded-for", xff);
    }
    let mut req = req
        .body(Body::from(
            json!({"username": username, "password": password}).to_string(),
        ))
        .unwrap();
    let addr: SocketAddr = format!("{peer}:40000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    router.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_failed_logins_cannot_exceed_the_limit() {
    let app = app();
    app.setup().await;
    let max = LoginLimiter::default().max_per_user_ip;
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let router = app.router.clone();
        set.spawn(
            async move { login_from(&router, "10.0.0.7", None, "admin", "wrong-password").await },
        );
    }
    let (mut unauthorized, mut limited) = (0, 0);
    while let Some(status) = set.join_next().await {
        match status.unwrap() {
            StatusCode::UNAUTHORIZED => unauthorized += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!(unauthorized, max, "only {max} password checks may run");
    assert_eq!(limited, 20 - max);
    // Still locked for this address, even with the right password.
    assert_eq!(
        login_from(&app.router, "10.0.0.7", None, "admin", ADMIN_PW).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn lockout_is_per_address_with_a_per_user_ceiling() {
    let app = app();
    app.setup().await;
    for _ in 0..5 {
        let s = login_from(&app.router, "10.0.0.66", None, "admin", "wrong-password").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        login_from(&app.router, "10.0.0.66", None, "admin", ADMIN_PW).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // The attacker's failures do not lock the owner out on another address.
    assert_eq!(
        login_from(&app.router, "10.0.0.2", None, "admin", ADMIN_PW).await,
        StatusCode::OK
    );
    // Distributed guessing hits the overall per-user ceiling.
    let ceiling = LoginLimiter::default().max_per_user;
    let mut i = 0;
    let first_limited = loop {
        let peer = format!("10.1.{}.{}", i / 4 / 256, i / 4 % 256);
        let s = login_from(&app.router, &peer, None, "admin", "wrong-password").await;
        if s == StatusCode::TOO_MANY_REQUESTS {
            break i;
        }
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        i += 1;
        assert!(i <= ceiling, "no per-user ceiling");
    };
    assert_eq!(
        first_limited,
        ceiling - 5,
        "5 failures were already counted"
    );
}

#[tokio::test]
async fn forwarded_for_is_used_only_behind_trusted_proxies() {
    // Default: X-Forwarded-For is ignored, the proxy address is the key.
    let app = app();
    app.setup().await;
    for i in 0..5 {
        let xff = format!("192.168.1.{i}");
        let s = login_from(&app.router, "172.30.32.2", Some(&xff), "admin", "wrong").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        login_from(
            &app.router,
            "172.30.32.2",
            Some("192.168.1.99"),
            "admin",
            ADMIN_PW
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Trusted proxy: each household client has its own budget.
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        trusted_proxies: vec![IpNet::parse("172.30.32.0/24").unwrap()],
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db).unwrap();
    let limiter = state.login_limiter.clone();
    let router = router_with(state, manualhive_server::api::spec::Routes::new());
    let app = App {
        router,
        db: Database::open_in_dir(dir.path()).unwrap(),
        limiter,
        _dir: dir,
    };
    app.setup().await;
    for _ in 0..5 {
        let s = login_from(
            &app.router,
            "172.30.32.2",
            Some("192.168.1.10"),
            "admin",
            "wrong",
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        login_from(
            &app.router,
            "172.30.32.2",
            Some("192.168.1.10"),
            "admin",
            ADMIN_PW
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        login_from(
            &app.router,
            "172.30.32.2",
            Some("192.168.1.11"),
            "admin",
            ADMIN_PW
        )
        .await,
        StatusCode::OK
    );
    // A client cannot spoof its way out by prepending addresses.
    assert_eq!(
        login_from(
            &app.router,
            "172.30.32.2",
            Some("1.2.3.4, 192.168.1.10"),
            "admin",
            ADMIN_PW
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // An untrusted peer's header is ignored.
    assert_eq!(
        login_from(
            &app.router,
            "192.168.1.10",
            Some("192.168.1.12"),
            "admin",
            ADMIN_PW
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn origin_scheme_must_match_behind_tls_proxy() {
    let app = app();
    let admin = app.setup().await;
    let body = json!({"username": "kid", "password": "user-password", "role": "reader"});
    let headers = |origin| {
        [
            ("host", "hive.example"),
            ("x-forwarded-proto", "https"),
            ("origin", origin),
        ]
    };
    let r = app
        .send(
            Method::POST,
            "/api/users",
            As::CookieNoCsrf(&admin),
            Some(body.clone()),
            &headers("http://hive.example"),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "csrf");
    let r = app
        .send(
            Method::POST,
            "/api/users",
            As::CookieNoCsrf(&admin),
            Some(body),
            &headers("https://hive.example"),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);
}

#[tokio::test]
async fn roles_are_enforced() {
    let app = app();
    let admin = app.setup().await;
    let (_, reader) = app.user(&admin, "kid", "reader").await;
    let (_, editor) = app.user(&admin, "partner", "editor").await;

    // Reader: may read, may not mutate.
    let me = app.get("/api/me", As::Cookie(&reader)).await;
    assert_eq!(me.json["user"]["role"], "reader");
    let r = app
        .post("/api/test/editor-action", As::Cookie(&reader), json!({}))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "forbidden");

    // Editor: may mutate, may not administer.
    let r = app
        .post("/api/test/editor-action", As::Cookie(&editor), json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["by"], "partner");
    for who in [&reader, &editor] {
        assert_eq!(
            app.get("/api/users", As::Cookie(who)).await.status,
            StatusCode::FORBIDDEN
        );
        let r = app
            .post(
                "/api/users",
                As::Cookie(who),
                json!({"username": "x", "password": "password-x", "role": "admin"}),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = app
            .post("/api/tokens", As::Cookie(who), json!({"name": "t"}))
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }

    // Admin passes every level.
    let r = app
        .post("/api/test/editor-action", As::Cookie(&admin), json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn cookie_requests_need_csrf_protection() {
    let app = app();
    let admin = app.setup().await;
    let body = json!({"username": "kid", "password": "user-password", "role": "reader"});

    let r = app
        .send(
            Method::POST,
            "/api/users",
            As::CookieNoCsrf(&admin),
            Some(body.clone()),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "csrf");

    let cross = [
        ("host", "hive.local:8080"),
        ("origin", "https://evil.example"),
    ];
    let r = app
        .send(
            Method::POST,
            "/api/users",
            As::CookieNoCsrf(&admin),
            Some(body.clone()),
            &cross,
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Same-origin Origin is accepted without the header.
    let same = [
        ("host", "hive.local:8080"),
        ("origin", "http://hive.local:8080"),
    ];
    let r = app
        .send(
            Method::POST,
            "/api/users",
            As::CookieNoCsrf(&admin),
            Some(body),
            &same,
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.json);

    // Logout and login are protected too; safe methods are not.
    let r = app
        .send(
            Method::POST,
            "/api/auth/logout",
            As::CookieNoCsrf(&admin),
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        app.get("/api/me", As::CookieNoCsrf(&admin)).await.status,
        StatusCode::OK
    );
    let r = app
        .send(
            Method::POST,
            "/api/auth/login",
            As::CookieNoCsrf(""),
            Some(json!({"username": "admin", "password": ADMIN_PW})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn bearer_tokens_work_and_can_be_revoked() {
    let app = app();
    let admin = app.setup().await;
    let (reader_id, _) = app.user(&admin, "kiosk", "reader").await;

    // Admin token (no CSRF header needed with Bearer).
    let created = app
        .post(
            "/api/tokens",
            As::Cookie(&admin),
            json!({"name": "Home Assistant", "expires_in_days": 365}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = created.json["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("mht_"));
    assert!(token.starts_with(created.json["prefix"].as_str().unwrap()));
    let token_id = created.json["id"].as_i64().unwrap();

    let me = app.get("/api/me", As::Bearer(&token)).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.json["auth"]["method"], "token");
    assert_eq!(me.json["auth"]["token_id"], token_id);
    let r = app
        .post(
            "/api/users",
            As::Bearer(&token),
            json!({"username": "guest", "password": "user-password", "role": "reader"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "Bearer is CSRF-exempt");

    // A token acts with its owner's role.
    let rt = app
        .post(
            "/api/tokens",
            As::Bearer(&token),
            json!({"name": "kiosk", "user_id": reader_id}),
        )
        .await;
    assert_eq!(rt.status, StatusCode::CREATED);
    let reader_token = rt.json["token"].as_str().unwrap().to_owned();
    assert_eq!(rt.json["username"], "kiosk");
    assert_eq!(
        app.get("/api/me", As::Bearer(&reader_token)).await.json["user"]["role"],
        "reader"
    );
    let r = app
        .post(
            "/api/test/editor-action",
            As::Bearer(&reader_token),
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Listing never reveals secrets.
    let list = app.get("/api/tokens", As::Bearer(&token)).await;
    assert_eq!(list.json.as_array().unwrap().len(), 2);
    assert!(!list.json.to_string().contains(&token));
    assert!(list.json[0].get("token").is_none());

    // Revoke.
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/tokens/{token_id}"),
            As::Cookie(&admin),
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json["revoked_at"].is_i64());
    let me = app.get("/api/me", As::Bearer(&token)).await;
    assert_eq!(me.status, StatusCode::UNAUTHORIZED);
    // A bad Bearer is not rescued by a valid cookie.
    let r = app
        .send(
            Method::GET,
            "/api/me",
            As::Cookie(&admin),
            None,
            &[("authorization", "Bearer mht_nope")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let bad = app
        .post(
            "/api/tokens",
            As::Cookie(&admin),
            json!({"name": "x", "expires_in_days": 0}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let missing = app
        .post(
            "/api/tokens",
            As::Cookie(&admin),
            json!({"name": "x", "user_id": 999}),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn user_management() {
    let app = app();
    let admin = app.setup().await;
    let (kid_id, kid) = app.user(&admin, "kid", "reader").await;

    let dup = app
        .post(
            "/api/users",
            As::Cookie(&admin),
            json!({"username": "KID", "password": "user-password", "role": "reader"}),
        )
        .await;
    assert_eq!(dup.status, StatusCode::CONFLICT);
    let bad_role = app
        .post(
            "/api/users",
            As::Cookie(&admin),
            json!({"username": "x", "password": "user-password", "role": "owner"}),
        )
        .await;
    assert_eq!(bad_role.status, StatusCode::UNPROCESSABLE_ENTITY);

    let list = app.get("/api/users", As::Cookie(&admin)).await;
    let names: Vec<&str> = list
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["username"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["admin", "kid"]);

    // Promote, rename.
    let path = format!("/api/users/{kid_id}");
    let r = app
        .send(
            Method::PATCH,
            &path,
            As::Cookie(&admin),
            Some(json!({"role": "editor", "display_name": "Kid"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(
        (r.json["role"].as_str(), r.json["display_name"].as_str()),
        (Some("editor"), Some("Kid"))
    );
    assert_eq!(
        app.get("/api/me", As::Cookie(&kid)).await.json["user"]["role"],
        "editor",
        "role changes apply to existing sessions"
    );

    // A password reset signs the user out everywhere.
    let r = app
        .send(
            Method::PATCH,
            &path,
            As::Cookie(&admin),
            Some(json!({"password": "new-password"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        app.get("/api/me", As::Cookie(&kid)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.login("kid", "new-password").await.status,
        StatusCode::OK
    );

    // Disabled users cannot sign in.
    app.send(
        Method::PATCH,
        &path,
        As::Cookie(&admin),
        Some(json!({"disabled": true})),
        &[],
    )
    .await;
    assert_eq!(
        app.login("kid", "new-password").await.status,
        StatusCode::UNAUTHORIZED
    );

    // The last admin is protected.
    let me_id = app.get("/api/me", As::Cookie(&admin)).await.json["user"]["id"]
        .as_i64()
        .unwrap();
    let r = app
        .send(
            Method::PATCH,
            &format!("/api/users/{me_id}"),
            As::Cookie(&admin),
            Some(json!({"role": "reader"})),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/users/{me_id}"),
            As::Cookie(&admin),
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Delete.
    let r = app
        .send(Method::DELETE, &path, As::Cookie(&admin), None, &[])
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get(&path, As::Cookie(&admin)).await.status,
        StatusCode::NOT_FOUND
    );
    let r = app.get("/api/users/abc", As::Cookie(&admin)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json["error"], "invalid");
}

#[tokio::test]
async fn secure_cookie_follows_scheme_or_setting() {
    let app = app();
    let r = app
        .send(
            Method::POST,
            "/api/setup",
            As::Anon,
            Some(json!({"username": "admin", "password": ADMIN_PW})),
            &[("x-forwarded-proto", "https")],
        )
        .await;
    assert!(r.cookie().contains("; Secure"), "{}", r.cookie());

    let app = app_with(CookieSecure::Always);
    app.setup().await;
    assert!(
        app.login("admin", ADMIN_PW)
            .await
            .cookie()
            .contains("; Secure")
    );

    let app = app_with(CookieSecure::Never);
    let r = app
        .send(
            Method::POST,
            "/api/setup",
            As::Anon,
            Some(json!({"username": "admin", "password": ADMIN_PW})),
            &[("x-forwarded-proto", "https")],
        )
        .await;
    assert!(!r.cookie().contains("Secure"));
}

#[tokio::test]
async fn api_errors_are_json() {
    let app = app();
    // Wrong method on an existing API route: JSON 405, not plain text.
    let r = app
        .send(Method::POST, "/api/health", As::Anon, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(r.json["error"], "method_not_allowed");
    // Routing errors come before the CSRF check (no header sent here).
    for (method, path, status) in [
        (Method::POST, "/api/health", StatusCode::METHOD_NOT_ALLOWED),
        (Method::PUT, "/api/me", StatusCode::METHOD_NOT_ALLOWED),
        (Method::POST, "/api/nope", StatusCode::NOT_FOUND),
    ] {
        let r = app
            .send(method, path, As::CookieNoCsrf(""), None, &[])
            .await;
        assert_eq!(r.status, status, "{path}");
        assert!(r.json["error"].is_string(), "{path}");
    }
    let r = app
        .send(Method::DELETE, "/api/setup", As::Anon, None, &[])
        .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );

    // Malformed JSON and wrong content type.
    let req = Request::post("/api/setup")
        .header(CSRF_HEADER, "1")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let v: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["error"], "invalid");

    let req = Request::post("/api/setup")
        .header(CSRF_HEADER, "1")
        .body(Body::from("username=a"))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let v: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["error"], "unsupported_media_type");
}

#[tokio::test]
async fn own_password_change() {
    let app = app();
    let admin = app.setup().await;
    let (_, kid) = app.user(&admin, "kid", "reader").await;
    // A second session of the same user (another device).
    let other = app.login("kid", "user-password").await.session();

    // Needs a session and the CSRF header.
    let body = json!({"current_password": "user-password", "new_password": "a-new-password"});
    assert_eq!(
        app.put("/api/me/password", As::Anon, body.clone())
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.put("/api/me/password", As::CookieNoCsrf(&kid), body.clone())
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    // Wrong current password, short new password, unknown fields.
    let r = app
        .put(
            "/api/me/password",
            As::Cookie(&kid),
            json!({"current_password": "nope-nope", "new_password": "a-new-password"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.json);
    assert_eq!(r.json["error"], "wrong_password");
    let r = app
        .put(
            "/api/me/password",
            As::Cookie(&kid),
            json!({"current_password": "user-password", "new_password": "short"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.json);
    let r = app
        .put(
            "/api/me/password",
            As::Cookie(&kid),
            json!({"current_password": "user-password", "new_password": "a-new-password", "x": 1}),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.json);

    // Success: this session stays, the other one ends; the new password works.
    let r = app.put("/api/me/password", As::Cookie(&kid), body).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.json);
    assert_eq!(
        app.get("/api/me", As::Cookie(&kid)).await.status,
        StatusCode::OK
    );
    assert_eq!(
        app.get("/api/me", As::Cookie(&other)).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.login("kid", "user-password").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.login("kid", "a-new-password").await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn wrong_current_passwords_are_throttled() {
    let app = app();
    let admin = app.setup().await;
    let (_, kid) = app.user(&admin, "kid", "reader").await;
    let mut last = StatusCode::OK;
    for _ in 0..8 {
        last = app
            .send(
                Method::PUT,
                "/api/me/password",
                As::Cookie(&kid),
                Some(json!({"current_password": "guess-guess", "new_password": "a-new-password"})),
                &[],
            )
            .await
            .status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn household_languages_setting() {
    let app = app();
    let admin = app.setup().await;
    let (_, kid) = app.user(&admin, "kid", "reader").await;
    let r = app.get("/api/settings/languages", As::Cookie(&kid)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["languages"], json!(["de", "en"]));
    assert_eq!(
        app.get("/api/settings/languages", As::Anon).await.status,
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        app.put(
            "/api/settings/languages",
            As::Cookie(&kid),
            json!({"languages": ["fr"]})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    for bad in [json!({"languages": []}), json!({"languages": ["french"]})] {
        assert_eq!(
            app.put("/api/settings/languages", As::Cookie(&admin), bad.clone())
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let r = app
        .put(
            "/api/settings/languages",
            As::Cookie(&admin),
            json!({"languages": ["FR", "en", "fr"]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert_eq!(r.json["languages"], json!(["fr", "en"]));
    assert_eq!(
        app.get("/api/settings/languages", As::Cookie(&kid))
            .await
            .json["languages"],
        json!(["fr", "en"])
    );
}
