//! Shared helpers for the sign-in tests: an app on a real SQLite
//! file driven through the real router, with cookies, peers and headers.

#![allow(dead_code)]

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use manualhive_core::config::IpNet;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_server::auth::{CSRF_HEADER, hash_token, new_api_token};
use manualhive_server::{AppState, router};
use serde_json::Value;
use tower::ServiceExt;

pub struct App {
    pub router: Router,
    pub state: AppState,
    pub db: Database,
    pub _dir: tempfile::TempDir,
}

pub struct Res {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub json: Value,
}

impl Res {
    /// The `Location` header.
    pub fn location(&self) -> String {
        self.headers
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    }

    /// The value a `Set-Cookie` header gives cookie `name`.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|c| {
                let first = c.split(';').next()?;
                let (n, v) = first.split_once('=')?;
                (n == name).then(|| v.to_owned())
            })
    }

    /// The whole `Set-Cookie` header for cookie `name`.
    pub fn set_cookie(&self, name: &str) -> Option<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|c| c.starts_with(&format!("{name}=")))
            .map(str::to_owned)
    }
}

/// A request as the server sees it.
pub struct Req {
    pub method: Method,
    pub path: String,
    pub peer: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
}

impl Req {
    pub fn get(path: impl Into<String>) -> Self {
        Req {
            method: Method::GET,
            path: path.into(),
            peer: "192.168.1.20".into(),
            headers: Vec::new(),
            body: None,
        }
    }
    pub fn post(path: impl Into<String>, body: Value) -> Self {
        Req {
            method: Method::POST,
            body: Some(body),
            ..Req::get(path)
        }
    }
    pub fn method(mut self, m: Method) -> Self {
        self.method = m;
        self
    }
    pub fn json(mut self, v: Value) -> Self {
        self.body = Some(v);
        self
    }
    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_owned(), v.to_owned()));
        self
    }
    pub fn bearer(self, t: &str) -> Self {
        self.header("authorization", &format!("Bearer {t}"))
    }
    pub fn cookie(self, c: &str) -> Self {
        self.header("cookie", c)
    }
    pub fn session(self, token: &str) -> Self {
        self.cookie(&format!("mh_session={token}"))
    }
    pub fn csrf(self) -> Self {
        self.header(CSRF_HEADER, "1")
    }
    pub fn from(mut self, peer: &str) -> Self {
        self.peer = peer.to_owned();
        self
    }
}

pub fn app_with(trusted: &[&str]) -> App {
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
        db,
        _dir: dir,
    }
}

pub fn app() -> App {
    app_with(&[])
}

impl App {
    pub async fn send(&self, r: Req) -> Res {
        let mut b = Request::builder()
            .method(r.method)
            .uri(&r.path)
            .header(header::HOST, "manuals.example");
        for (k, v) in &r.headers {
            b = b.header(k.as_str(), v.as_str());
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
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Res {
            status,
            headers,
            json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    /// A user with a password and an API token; returns (user id, token).
    pub fn user(&self, name: &str, role: Role) -> (i64, String) {
        let conn = self.db.connect().unwrap();
        let hash = manualhive_server::auth::hash_password("correct horse battery").unwrap();
        let user = manualhive_db::users::create(&conn, name, None, &hash, role).unwrap();
        (user.id, self.token_for(user.id))
    }

    /// A user without a password; returns (user id, token).
    pub fn external_user(&self, name: &str, role: Role) -> (i64, String) {
        let conn = self.db.connect().unwrap();
        let user = manualhive_db::users::create_external(&conn, name, None, role).unwrap();
        (user.id, self.token_for(user.id))
    }

    pub fn token_for(&self, user_id: i64) -> String {
        let conn = self.db.connect().unwrap();
        let (token, prefix) = new_api_token();
        manualhive_db::api_tokens::create(&conn, user_id, "t", &hash_token(&token), &prefix, None)
            .unwrap();
        token
    }

    pub fn set_public_url(&self, url: &str) {
        let conn = self.db.connect().unwrap();
        manualhive_db::settings::set(&conn, "public_base_url", url).unwrap();
    }

    /// `GET /api/me` with a session cookie: (status, username, role).
    pub async fn me(&self, session: &str) -> (StatusCode, Value) {
        let r = self.send(Req::get("/api/me").session(session)).await;
        (r.status, r.json)
    }

    pub async fn put_sign_in(&self, admin: &str, body: Value) -> Res {
        self.send(
            Req::get("/api/settings/sign-in")
                .method(Method::PUT)
                .bearer(admin)
                .json(body),
        )
        .await
    }
}
