//! Authentication and authorization.
//!
//! - Passwords: argon2id PHC strings (RustCrypto `argon2`, default parameters).
//! - Sessions: a random 256-bit secret in an `HttpOnly; SameSite=Lax` cookie;
//!   the database stores only its SHA-256. `Secure` follows the request scheme
//!   (`X-Forwarded-Proto`/`Forwarded`) or `MANUALHIVE_COOKIE_SECURE`.
//! - API tokens: `Authorization: Bearer mht_…`, also stored as SHA-256 only.
//!   No server-side secret (pepper, signing key) is needed, so nothing has to be
//!   configured.
//! - CSRF: unsafe methods without a Bearer token must carry the
//!   [`CSRF_HEADER`] header or a same-origin `Origin` ([`csrf_guard`]).
//! - Roles: handlers take [`CurrentUser`] (any signed-in user) or
//!   [`AdminUser`]/[`EditorUser`]/[`ReaderUser`], which reject with 401/403.
//! - Login throttling: [`LoginLimiter`] (per (username, client IP), per
//!   username overall and per client IP); attempts are reserved before the
//!   password is checked, so parallel requests cannot overshoot the limits.
//! - Argon2 work (hash and verify, ~19 MiB and one core each) runs on at most
//!   [`argon2_permits`] blocking threads at once; requests that cannot get a
//!   slot within [`ARGON2_WAIT`] get 503 `busy`.
//! - Client IP: the TCP peer, or — only when the peer is listed in
//!   `MANUALHIVE_TRUSTED_PROXIES` — the nearest untrusted `X-Forwarded-For` hop.
//! - Trusted-header authentication (opt-in): from a trusted proxy, a
//!   header such as `Remote-User` names the user ([`AuthVia::Header`]; see
//!   [`crate::signin::header`]). Order: an `Authorization` header, then a
//!   trusted header that names a user, then the session cookie, then the
//!   LAN reader.
//! - Reader-device sessions (a passkey marked as reader device) act with
//!   the reader role at most and slide over a year
//!   ([`crate::signin::passkey`]).
//! - LAN-trusted reader mode: a request without valid credentials can be
//!   the virtual reader ([`AuthVia::Lan`]) for reader-level reads from the
//!   home network (opt-in; see [`crate::lan`]).
//! - Token scopes: `api` tokens act with their owner's role on `/api`;
//!   `mcp` tokens are refused on `/api` (only `/mcp`); `home-assistant`
//!   tokens ([`AuthVia::HomeAssistant`]) only reach [`HOME_ASSISTANT_ROUTES`]
//!   and act as their owner capped to the reader role there, plus marking a
//!   reminder done when the owner may ([`ReminderDoer`]).

use std::collections::{HashMap, VecDeque};
use std::marker::PhantomData;
use std::net::{IpAddr, SocketAddr};
use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::extract::{ConnectInfo, FromRequestParts, MatchedPath, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use manualhive_core::config::{CookieSecure, IpNet};
use manualhive_core::domain::Role;
use manualhive_db::users::User;
use manualhive_db::{api_tokens, now_ms, sessions};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::AppState;
use crate::api::{ApiError, db};

/// Session cookie name.
pub const SESSION_COOKIE: &str = "mh_session";
/// Header that marks a request as coming from our own UI (CSRF protection).
pub const CSRF_HEADER: &str = "x-manualhive-csrf";
/// Prefix of API tokens, so they are recognisable in configs and secret scanners.
pub const TOKEN_PREFIX: &str = "mht_";
/// Visible characters of an API token kept for display.
const TOKEN_DISPLAY_LEN: usize = TOKEN_PREFIX.len() + 8;
/// Session lifetime; activity slides it forward.
pub const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
/// Sessions are touched (last seen, expiry) at most this often.
const SESSION_TOUCH_INTERVAL: Duration = Duration::from_secs(3600);
/// Reader-device sessions are touched (and their cookie re-issued with a
/// fresh `Max-Age`) at most this often.
const READER_DEVICE_TOUCH_INTERVAL: Duration = Duration::from_secs(24 * 3600);

/// A `Set-Cookie` an extractor wants added to the response (the sliding
/// reader-device session cookie); see [`refresh_cookie`].
#[derive(Clone, Default)]
pub struct CookieSlot(Arc<std::sync::Mutex<Option<HeaderValue>>>);

/// Route-layer middleware: lets [`CurrentUser`] re-issue the session cookie
/// when a reader-device session slides (once a day), so the browser keeps
/// it as long as the server does.
pub async fn refresh_cookie(mut req: Request, next: Next) -> Response {
    let slot = CookieSlot::default();
    req.extensions_mut().insert(slot.clone());
    let mut res = next.run(req).await;
    let cookie = slot.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(c) = cookie {
        res.headers_mut().append(header::SET_COOKIE, c);
    }
    res
}

pub const MIN_PASSWORD_LEN: usize = 8;
/// Upper bound (bytes) to keep hashing cost bounded.
pub const MAX_PASSWORD_BYTES: usize = 1024;

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

// ------------------------------------------------------------------ secrets --

/// `n` random bytes from the OS as lowercase hex.
pub fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("OS random number generator unavailable");
    hex(&buf)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// SHA-256 (hex) of a session or API token secret; what the database stores.
pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// A new API token: (secret shown once, display prefix).
pub fn new_api_token() -> (String, String) {
    let token = format!("{TOKEN_PREFIX}{}", random_hex(32));
    let prefix = token[..TOKEN_DISPLAY_LEN].to_owned();
    (token, prefix)
}

/// Checks length rules for a new password.
pub fn validate_password(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(ApiError::bad_request(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(ApiError::bad_request(format!(
            "password must be at most {MAX_PASSWORD_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Hashes a password to an argon2id PHC string (`$argon2id$v=19$…`). CPU-heavy:
/// call from a blocking thread ([`hash_password_async`]).
pub fn hash_password(password: &str) -> Result<String, ApiError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| ApiError::internal(format!("password hashing failed: {e}")))
}

/// Verifies a password against a PHC string; malformed hashes never verify.
pub fn verify_password(password: &str, phc: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// How long a request waits for an argon2 slot before giving up with 503.
pub const ARGON2_WAIT: Duration = Duration::from_secs(5);

/// Number of argon2 computations allowed at once: the CPU count, clamped to
/// 2..=4. Bounds memory (~19 MiB each) and keeps the blocking pool free.
pub fn argon2_permits() -> usize {
    std::thread::available_parallelism()
        .map_or(2, std::num::NonZeroUsize::get)
        .clamp(2, 4)
}

fn argon2_gate() -> &'static Arc<Semaphore> {
    static GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    GATE.get_or_init(|| Arc::new(Semaphore::new(argon2_permits())))
}

/// The 503 returned when no argon2 slot frees up in time.
pub fn busy() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "busy",
        "the server is busy checking passwords; try again in a moment",
    )
    .with_retry_after(Duration::from_secs(1))
}

/// Runs `f` on a blocking thread once a permit of `gate` is available (waiting
/// at most `wait`, else [`busy`]). The permit moves into the blocking task, so
/// it stays held until `f` finishes even if the caller is cancelled.
pub async fn run_gated<T: Send + 'static>(
    gate: &Arc<Semaphore>,
    wait: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    let permit = tokio::time::timeout(wait, Arc::clone(gate).acquire_owned())
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())?;
    tokio::task::spawn_blocking(move || {
        let out = f();
        drop(permit);
        out
    })
    .await
    .map_err(|e| ApiError::internal(format!("password task failed: {e}")))
}

pub async fn hash_password_async(password: String) -> Result<String, ApiError> {
    run_gated(argon2_gate(), ARGON2_WAIT, move || hash_password(&password)).await?
}

/// Verifies on a blocking thread (gated like [`hash_password_async`]). With
/// `phc == None` (unknown user, no password) a dummy hash is verified so
/// timing does not reveal which usernames exist; the result is then `false`.
pub async fn verify_password_async(
    password: String,
    phc: Option<String>,
) -> Result<bool, ApiError> {
    run_gated(argon2_gate(), ARGON2_WAIT, move || match phc {
        Some(phc) => verify_password(&password, &phc),
        None => {
            static DUMMY: OnceLock<String> = OnceLock::new();
            let dummy = DUMMY.get_or_init(|| hash_password(&random_hex(16)).unwrap_or_default());
            let _ = verify_password(&password, dummy);
            false
        }
    })
    .await
}

// ------------------------------------------------------------------ cookies --

/// The scheme a proxy reports for the client connection (`X-Forwarded-Proto`,
/// else `proto=` of `Forwarded`), lowercased; `None` when no proxy said so.
pub fn forwarded_proto(headers: &HeaderMap) -> Option<String> {
    let first = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_ascii_lowercase())
    };
    if let Some(proto) = first(header::HeaderName::from_static("x-forwarded-proto")) {
        return Some(proto);
    }
    first(header::FORWARDED)?.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k.trim() == "proto").then(|| v.trim().trim_matches('"').to_owned())
    })
}

/// True when the client reached us over HTTPS (via a proxy that sets
/// `X-Forwarded-Proto` / `Forwarded: proto=https`).
pub fn request_is_https(headers: &HeaderMap) -> bool {
    forwarded_proto(headers).as_deref() == Some("https")
}

fn cookie_secure(state: &AppState, headers: &HeaderMap) -> bool {
    match state.config.cookie_secure {
        CookieSecure::Always => true,
        CookieSecure::Never => false,
        CookieSecure::Auto => request_is_https(headers),
    }
}

/// `Set-Cookie` value establishing a session.
pub fn session_cookie(state: &AppState, headers: &HeaderMap, token: &str) -> HeaderValue {
    session_cookie_for(state, headers, token, SESSION_TTL)
}

/// [`session_cookie`] with its own lifetime (reader-device sessions).
pub fn session_cookie_for(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    ttl: Duration,
) -> HeaderValue {
    let secure = if cookie_secure(state, headers) {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        ttl.as_secs()
    );
    HeaderValue::from_str(&value).expect("cookie is ASCII")
}

/// A short-lived cookie (`name=value`, `Path=path` or, without a path, the
/// browser's default: the directory of the request path, which follows any
/// path prefix; `Max-Age=max_age`, 0 removes it), `HttpOnly;
/// SameSite=Lax`, `Secure` like the session cookie. `value` must be
/// cookie-safe (base64url, hex).
pub fn plain_cookie(
    state: &AppState,
    headers: &HeaderMap,
    name: &str,
    value: &str,
    path: Option<&str>,
    max_age: Duration,
) -> HeaderValue {
    let path = path.map(|p| format!("; Path={p}")).unwrap_or_default();
    let secure = if cookie_secure(state, headers) {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{name}={value}{path}; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        max_age.as_secs()
    );
    HeaderValue::from_str(&value).expect("cookie is ASCII")
}

/// The value of cookie `name`, if any.
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, value)| *n == name && !value.is_empty())
        .map(|(_, value)| value.to_owned())
}

/// `Set-Cookie` value removing the session cookie.
pub fn clear_session_cookie(state: &AppState, headers: &HeaderMap) -> HeaderValue {
    let secure = if cookie_secure(state, headers) {
        "; Secure"
    } else {
        ""
    };
    let value = format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure}");
    HeaderValue::from_str(&value).expect("cookie is ASCII")
}

/// The session secret from the `Cookie` header(s), if any.
pub fn session_token(headers: &HeaderMap) -> Option<String> {
    cookie(headers, SESSION_COOKIE)
}

/// The token of `secret` (any scope) when it is valid, without recording
/// a use: [`record_token_use`] does that once a route accepts it.
pub async fn lookup_token(
    state: &AppState,
    secret: &str,
) -> Result<Option<api_tokens::Authenticated>, ApiError> {
    let hash = hash_token(secret);
    db(state, move |conn| Ok(api_tokens::find(conn, &hash)?)).await
}

/// Records that token `id` was accepted (`last_used_at`).
pub async fn record_token_use(state: &AppState, id: i64) -> Result<(), ApiError> {
    db(state, move |conn| Ok(api_tokens::record_use(conn, id)?)).await
}

/// The secret of an `Authorization: Bearer` header (`None`: no such
/// header, another scheme or an empty token).
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|t| !t.is_empty())
}

// --------------------------------------------------------------------- CSRF --

fn is_safe_method(m: &Method) -> bool {
    matches!(
        *m,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

/// (scheme, `host[:port]`) of an `Origin` header value (`null` and garbage
/// yield `None`).
fn origin_parts(origin: &str) -> Option<(&'static str, &str)> {
    let (scheme, rest) = if let Some(rest) = origin.strip_prefix("https://") {
        ("https", rest)
    } else {
        ("http", origin.strip_prefix("http://")?)
    };
    let auth = rest.split('/').next()?;
    (!auth.is_empty()).then_some((scheme, auth))
}

/// True when the request may perform a state change: it carries our CSRF header,
/// or its `Origin` matches the `Host` (or `X-Forwarded-Host`) it was sent to —
/// and, when a proxy reports the scheme, that scheme too (an `http://` page
/// cannot act on an HTTPS deployment).
pub fn csrf_ok(headers: &HeaderMap) -> bool {
    if headers
        .get(CSRF_HEADER)
        .is_some_and(|v| !v.as_bytes().is_empty())
    {
        return true;
    }
    let Some((scheme, origin)) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(origin_parts)
    else {
        return false;
    };
    if forwarded_proto(headers).is_some_and(|proto| proto != scheme) {
        return false;
    }
    ["x-forwarded-host", "host"].iter().any(|name| {
        headers
            .get(*name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .is_some_and(|host| host.trim().eq_ignore_ascii_case(origin))
    })
}

/// Middleware for `/api`: rejects unsafe requests that are not Bearer-
/// authenticated and carry neither the CSRF header nor a same-origin `Origin`.
/// Browsers cannot add custom headers or `Authorization` cross-site without a
/// CORS preflight, which this server never grants. This also covers the
/// unauthenticated login and setup endpoints (login CSRF).
pub async fn csrf_guard(req: Request, next: Next) -> Response {
    let headers = req.headers();
    if is_safe_method(req.method()) || bearer_token(headers).is_some() || csrf_ok(headers) {
        next.run(req).await
    } else {
        ApiError::forbidden_code(
            "csrf",
            format!("missing CSRF protection: send the {CSRF_HEADER} header"),
        )
        .into_response()
    }
}

// ---------------------------------------------------------------- extractors --

/// How the current request was authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum AuthVia {
    Session {
        session_id: i64,
        /// A reader-device session (role capped to reader, long-lived):
        /// it may not manage the account's passkeys, sign-ins or password.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        reader_device: bool,
    },
    Token {
        token_id: i64,
    },
    /// A `home-assistant` scope token: only on
    /// [`HOME_ASSISTANT_ROUTES`], with the owner's role capped to reader.
    HomeAssistant {
        token_id: i64,
        /// Whether the owner may mark reminders done in the app (editor or
        /// admin): the one write such a token may make.
        #[serde(skip)]
        may_mark_done: bool,
    },
    /// A trusted proxy named the user in a header (see
    /// [`crate::signin::header`]).
    #[serde(rename = "trusted_header")]
    Header,
    /// No credentials: the virtual reader of the LAN-trusted reader mode
    /// (see [`crate::lan`]).
    Lan,
}

/// The signed-in user (any role). Rejects with 401.
#[derive(Debug, Clone)]
pub struct CurrentUser {
    pub user: User,
    pub via: AuthVia,
    /// The spaces this caller may see and edit.
    pub spaces: Arc<crate::spaces::SpaceAccess>,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(cached) = parts.extensions.get::<CurrentUser>() {
            return Ok(cached.clone());
        }
        let header_user = if parts.headers.contains_key(header::AUTHORIZATION) {
            None
        } else {
            crate::signin::header::authenticate(parts, state).await?
        };
        if let Some(user) = header_user {
            let spaces =
                crate::spaces::load_async(state, user.id, crate::spaces::chosen(&parts.headers))
                    .await?;
            let current = CurrentUser {
                user,
                via: AuthVia::Header,
                spaces,
            };
            parts.extensions.insert(current.clone());
            return Ok(current);
        }
        let mut refreshed = None;
        let route = route_of(parts);
        let looked_up = parts.extensions.get::<LookedUpToken>().cloned();
        let mut current = match authenticate(
            &parts.headers,
            &parts.method,
            &route,
            state,
            looked_up,
            &mut refreshed,
        )
        .await
        {
            Err(e)
                if e.status == StatusCode::UNAUTHORIZED
                    && !parts.headers.contains_key(header::AUTHORIZATION) =>
            {
                // No (valid) session: the home network may still read.
                if crate::lan::admit(parts, state).await? {
                    CurrentUser {
                        user: crate::lan::virtual_reader(),
                        via: AuthVia::Lan,
                        spaces: Default::default(),
                    }
                } else {
                    return Err(e);
                }
            }
            other => other?,
        };
        current.spaces = crate::spaces::load_async(
            state,
            current.user.id,
            crate::spaces::chosen(&parts.headers),
        )
        .await?;
        if let (Some(ttl), Some(slot), Some(token)) = (
            refreshed,
            parts.extensions.get::<CookieSlot>(),
            session_token(&parts.headers),
        ) {
            let c = session_cookie_for(state, &parts.headers, &token, ttl);
            *slot.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
        }
        parts.extensions.insert(current.clone());
        Ok(current)
    }
}

/// The routes (as documented, e.g. `/api/tasks/{id}/done`) a
/// `home-assistant` token may use; every other route answers 403
/// `token_scope`.
pub const HOME_ASSISTANT_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/ha/summary"),
    ("HEAD", "/api/ha/summary"),
    ("POST", "/api/tasks/{id}/done"),
];

/// The matched route of a request, as documented (`/api/...`); empty
/// when no route matched.
fn route_of(parts: &Parts) -> String {
    route_in(&parts.extensions)
}

pub(crate) fn route_in(extensions: &axum::http::Extensions) -> String {
    let Some(path) = extensions.get::<MatchedPath>().map(MatchedPath::as_str) else {
        return String::new();
    };
    // Inside the `/api` router the matched path may lack the prefix.
    if path.starts_with("/api/") {
        path.to_owned()
    } else {
        format!("/api{path}")
    }
}

/// Route-layer middleware for `/api`: a `home-assistant` token gets 403
/// `token_scope` on every route but [`HOME_ASSISTANT_ROUTES`], public ones
/// included (the extractors refuse it as well).
pub async fn token_scope_guard(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some(secret) = bearer_token(req.headers()) {
        let route = route_in(req.extensions());
        if !home_assistant_allows(req.method(), &route) {
            // Looked up once: the extractor reuses it.
            let found = match lookup_token(&state, secret).await {
                Ok(found) => found,
                Err(e) => return e.into_response(),
            };
            if found
                .as_ref()
                .is_some_and(|t| t.scope == Some(api_tokens::Scope::HomeAssistant))
            {
                return home_assistant_refused().into_response();
            }
            req.extensions_mut().insert(LookedUpToken(found));
        }
    }
    next.run(req).await
}

/// The bearer token [`token_scope_guard`] already looked up for this
/// request (`None` inside: not a valid token), so the extractor does not
/// query it again.
#[derive(Debug, Clone)]
struct LookedUpToken(Option<api_tokens::Authenticated>);

fn home_assistant_refused() -> ApiError {
    ApiError::forbidden_code(
        "token_scope",
        "this API token is for the Home Assistant integration: it may only read \
         /api/ha/summary and mark reminders done",
    )
}

/// Whether a `home-assistant` token may make `method` on `route`.
pub fn home_assistant_allows(method: &Method, route: &str) -> bool {
    HOME_ASSISTANT_ROUTES
        .iter()
        .any(|(m, r)| *m == method.as_str() && *r == route)
}

/// `refreshed` is set to the session lifetime when a reader-device session
/// was extended (its cookie should be re-issued). `route` is the matched
/// route ([`route_of`]): it decides what a `home-assistant` token may do.
async fn authenticate(
    headers: &HeaderMap,
    method: &Method,
    route: &str,
    state: &AppState,
    looked_up: Option<LookedUpToken>,
    refreshed: &mut Option<Duration>,
) -> Result<CurrentUser, ApiError> {
    if headers.contains_key(header::AUTHORIZATION) {
        // An Authorization header is authoritative; a cookie alongside it is ignored.
        let token = bearer_token(headers).ok_or_else(|| {
            ApiError::unauthorized("unsupported Authorization scheme (use Bearer)")
        })?;
        let found = match looked_up {
            Some(LookedUpToken(found)) => found,
            None => lookup_token(state, token).await?,
        };
        return match found {
            Some(t) if t.scope == Some(api_tokens::Scope::Api) => {
                record_token_use(state, t.id).await?;
                Ok(CurrentUser {
                    user: t.user,
                    via: AuthVia::Token { token_id: t.id },
                    spaces: Default::default(),
                })
            }
            Some(t) if t.scope == Some(api_tokens::Scope::HomeAssistant) => {
                if !home_assistant_allows(method, route) {
                    return Err(home_assistant_refused());
                }
                record_token_use(state, t.id).await?;
                let mut user = t.user;
                let may_mark_done = user.role.allows(Role::Editor);
                user.role = crate::signin::min_role(user.role, Role::Reader);
                Ok(CurrentUser {
                    user,
                    via: AuthVia::HomeAssistant {
                        token_id: t.id,
                        may_mark_done,
                    },
                    spaces: Default::default(),
                })
            }
            // An MCP token only works on `/mcp`.
            Some(t)
                if matches!(
                    t.scope,
                    Some(api_tokens::Scope::Mcp | api_tokens::Scope::McpWrite)
                ) =>
            {
                Err(ApiError::forbidden_code(
                    "token_scope",
                    "this API token may only be used for the MCP endpoint (/mcp)",
                ))
            }
            Some(t) if t.scope == Some(api_tokens::Scope::Webdav) => Err(ApiError::forbidden_code(
                "token_scope",
                "this API token may only be used for the WebDAV folder (/dav)",
            )),
            // A scope this version does not know.
            Some(_) => Err(ApiError::forbidden_code(
                "token_scope",
                "this API token's scope is not known to this version",
            )),
            None => Err(ApiError::unauthorized(
                "invalid, expired or revoked API token",
            )),
        };
    }
    let Some(token) = session_token(headers) else {
        return Err(ApiError::unauthorized("authentication required"));
    };
    let hash = hash_token(&token);
    let found = db(state, move |conn| {
        let Some(s) = sessions::find_valid(conn, &hash)? else {
            return Ok(None);
        };
        let now = now_ms();
        let interval = if s.role_cap.is_some() {
            READER_DEVICE_TOUCH_INTERVAL
        } else {
            SESSION_TOUCH_INTERVAL
        };
        let mut touched = None;
        if now - s.last_seen_at >= ms(interval) {
            let ttl = s.ttl_ms.unwrap_or(ms(SESSION_TTL));
            sessions::touch(conn, s.session_id, now + ttl)?;
            touched = Some(ttl);
        }
        Ok(Some((s, touched)))
    })
    .await?;
    match found {
        Some((s, touched)) => {
            if s.role_cap.is_some()
                && let Some(ttl) = touched
            {
                *refreshed = Some(Duration::from_millis(u64::try_from(ttl).unwrap_or(0)));
            }
            let mut user = s.user;
            if let Some(cap) = s.role_cap {
                user.role = crate::signin::min_role(user.role, cap);
            }
            Ok(CurrentUser {
                user,
                via: AuthVia::Session {
                    session_id: s.session_id,
                    reader_device: s.role_cap.is_some(),
                },
                spaces: Default::default(),
            })
        }
        None => Err(ApiError::unauthorized(
            "session expired or invalid; sign in again",
        )),
    }
}

/// Minimum role marker for [`Authed`].
pub trait MinRole: Send + Sync + 'static {
    const ROLE: Role;
}

#[derive(Debug)]
pub struct AdminRole;
#[derive(Debug)]
pub struct EditorRole;
#[derive(Debug)]
pub struct ReaderRole;

impl MinRole for AdminRole {
    const ROLE: Role = Role::Admin;
}
impl MinRole for EditorRole {
    const ROLE: Role = Role::Editor;
}
impl MinRole for ReaderRole {
    const ROLE: Role = Role::Reader;
}

/// A signed-in user holding at least role `R`: 401 when not signed in, 403
/// when the role is insufficient.
#[derive(Debug)]
pub struct Authed<R: MinRole>(pub CurrentUser, PhantomData<R>);

pub type AdminUser = Authed<AdminRole>;
pub type EditorUser = Authed<EditorRole>;
pub type ReaderUser = Authed<ReaderRole>;

impl<R: MinRole> Deref for Authed<R> {
    type Target = CurrentUser;
    fn deref(&self) -> &CurrentUser {
        &self.0
    }
}

impl<R: MinRole> FromRequestParts<AppState> for Authed<R> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let current = CurrentUser::from_request_parts(parts, state).await?;
        // Defence in depth: the virtual reader only ever gets here for
        // the reads listed in `crate::lan::LAN_READS`.
        if current.via == AuthVia::Lan && R::ROLE != Role::Reader {
            return Err(ApiError::unauthorized("sign in to do this"));
        }
        if current.user.role.allows(R::ROLE) {
            Ok(Authed(current, PhantomData))
        } else {
            Err(ApiError::forbidden(format!(
                "this action requires the {} role",
                R::ROLE
            )))
        }
    }
}

impl Authed<ReaderRole> {
    /// The caller of an MCP tool as a reader: `current` was
    /// authenticated by [`crate::mcp`] (an `mcp` token capped to the
    /// reader role, or the LAN guest), not by the request's extractors.
    pub(crate) fn for_mcp(current: CurrentUser) -> Self {
        debug_assert!(!current.user.role.allows(Role::Editor));
        Authed(current, PhantomData)
    }
}

impl Authed<EditorRole> {
    /// The caller of an MCP write tool as an editor: `current` was
    /// authenticated by [`crate::mcp`] with an `mcp-write` token whose
    /// owner is an editor or admin ([`crate::mcp::Caller::writer`]). Never
    /// more than an editor, whatever the owner's role.
    pub(crate) fn for_mcp_writer(mut current: CurrentUser) -> Self {
        current.user.role = Role::Editor;
        Authed(current, PhantomData)
    }
}

/// Who may mark a reminder (maintenance task) done: an editor, as
/// [`EditorUser`] (same 401/403), or a `home-assistant` token whose owner
/// is an editor or admin.
#[derive(Debug)]
pub struct ReminderDoer(pub CurrentUser);

impl FromRequestParts<AppState> for ReminderDoer {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let current = CurrentUser::from_request_parts(parts, state).await?;
        match current.via {
            AuthVia::HomeAssistant {
                may_mark_done: true,
                ..
            } => Ok(ReminderDoer(current)),
            AuthVia::HomeAssistant { .. } => Err(ApiError::forbidden(
                "this token's owner may not mark reminders done (it needs the editor role)",
            )),
            _ => Ok(ReminderDoer(
                EditorUser::from_request_parts(parts, state).await?.0,
            )),
        }
    }
}

impl CurrentUser {
    /// Refuses (403 `full_sign_in_required`) what only the account owner
    /// signed in with full rights may do: managing passkeys, linked
    /// sign-ins and the password. Reader-device sessions and the LAN
    /// reader cannot.
    pub fn require_full(&self) -> Result<(), ApiError> {
        match self.via {
            AuthVia::Session {
                reader_device: true,
                ..
            } => Err(ApiError::forbidden_code(
                "full_sign_in_required",
                "This device is signed in as a reader device. Sign in normally to manage the account.",
            )),
            AuthVia::Lan => Err(ApiError::unauthorized("sign in to do this")),
            _ => Ok(()),
        }
    }
}

/// The TCP peer of a request (canonical form: IPv4-mapped IPv6 as IPv4),
/// when the server runs with connect info.
pub fn peer_addr(parts: &Parts) -> Option<IpAddr> {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_canonical())
}

/// Whether `ip` is one of the trusted proxies (`MANUALHIVE_TRUSTED_PROXIES`).
pub fn is_trusted_proxy(ip: IpAddr, trusted: &[IpNet]) -> bool {
    let ip = ip.to_canonical();
    trusted.iter().any(|n| n.contains(ip))
}

/// The client's IP address as a rate-limit key: the TCP peer (`unknown` when
/// the server was not started with connect info, e.g. in router tests). Only
/// when the peer is a trusted proxy (`MANUALHIVE_TRUSTED_PROXIES`) is
/// `X-Forwarded-For` used: its nearest hop that is not itself a trusted proxy.
#[derive(Debug, Clone)]
pub struct ClientIp(pub String);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip().to_canonical());
        Ok(ClientIp(match peer {
            Some(peer) => {
                client_ip(peer, &parts.headers, &state.config.trusted_proxies).to_string()
            }
            None => "unknown".to_owned(),
        }))
    }
}

/// See [`ClientIp`]. Lenient (it is a rate-limit key): walks
/// `X-Forwarded-For` from the nearest hop and stops at garbage, falling
/// back to the outermost trusted hop. Security decisions use the strict
/// [`forwarded_client`] instead.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let peer = peer.to_canonical();
    let is_trusted = |ip: IpAddr| trusted.iter().any(|n| n.contains(ip));
    if !is_trusted(peer) {
        return peer;
    }
    // Walk from the nearest hop outwards; the first untrusted one is the client
    // (everything further left could have been forged by it). Stop at garbage.
    let mut outermost = peer;
    for hop in forwarded_hops(headers).iter().rev() {
        let Some(ip) = parse_hop(hop) else {
            break;
        };
        if !is_trusted(ip) {
            return ip;
        }
        outermost = ip;
    }
    outermost
}

/// The `X-Forwarded-For` hops, outermost first.
fn forwarded_hops(headers: &HeaderMap) -> Vec<&str> {
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect()
}

/// One `X-Forwarded-For` hop as an address: `ip`, `ip:port`, `[v6]`,
/// `[v6]:port`, optionally quoted; an IPv6 zone id (`%eth0`) is dropped.
pub fn parse_hop(hop: &str) -> Option<IpAddr> {
    let hop = hop.trim().trim_matches('"');
    let is_port = |p: &str| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit());
    let addr = if let Some(rest) = hop.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        if !(tail.is_empty() || tail.strip_prefix(':').is_some_and(is_port)) {
            return None;
        }
        addr
    } else if hop.matches(':').count() == 1 {
        let (addr, port) = hop.split_once(':')?;
        if !is_port(port) {
            return None;
        }
        addr
    } else {
        hop
    };
    let addr = addr.split_once('%').map_or(addr, |(a, _)| a);
    addr.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())
}

/// The client behind trusted proxies, strictly: the nearest
/// `X-Forwarded-For` hop that is not a trusted proxy. `None` when there is
/// no such hop (every hop is a trusted proxy, or there are none) or when a
/// hop before it cannot be parsed. Call only when the TCP peer is a trusted
/// proxy.
pub fn forwarded_client(headers: &HeaderMap, trusted: &[IpNet]) -> Option<IpAddr> {
    for hop in forwarded_hops(headers).iter().rev() {
        let ip = parse_hop(hop)?;
        if !trusted.iter().any(|n| n.contains(ip)) {
            return Some(ip);
        }
    }
    None
}

// ------------------------------------------------------------ rate limiting --

/// Sliding-window counter of failed logins. An attempt is refused when any of
/// three counters is full:
/// - per (username, client IP) — the normal "5 wrong passwords" lockout,
///   which does not affect the same account from other addresses;
/// - per username overall — a larger ceiling against distributed guessing;
/// - per client IP — against one client spraying many usernames.
///
/// [`LoginLimiter::begin`] checks and reserves an attempt atomically (it is
/// counted as a failure up front); [`LoginLimiter::succeeded`] and
/// [`LoginLimiter::refund`] undo that. The map holds at most `max_keys`
/// counters; beyond that, the least recently active ones are dropped.
#[derive(Debug)]
pub struct LoginLimiter {
    failures: Mutex<HashMap<String, VecDeque<Instant>>>,
    pub max_per_user_ip: usize,
    pub max_per_user: usize,
    pub max_per_ip: usize,
    pub window: Duration,
    pub max_keys: usize,
}

impl Default for LoginLimiter {
    fn default() -> Self {
        LoginLimiter {
            failures: Mutex::new(HashMap::new()),
            max_per_user_ip: 5,
            max_per_user: 50,
            max_per_ip: 20,
            window: Duration::from_secs(15 * 60),
            max_keys: 10_000,
        }
    }
}

/// A reserved login attempt (see [`LoginLimiter::begin`]).
#[derive(Debug)]
#[must_use]
pub struct LoginAttempt {
    keys: [String; 3],
    at: Instant,
}

impl LoginLimiter {
    /// Counter keys for an attempt. The username is reduced to a SHA-256
    /// digest so every key has a fixed size, whatever the client sent. An
    /// IPv6 client counts per /64, as for the other limiters: one
    /// host usually holds a whole /64, so per-address counters would be
    /// trivial to dodge by rotating addresses.
    fn keys(username: &str, ip: &str) -> [String; 3] {
        let ip = crate::signin::limiter_key(ip);
        let user = hex(&Sha256::digest(username.trim().to_lowercase().as_bytes()));
        [
            format!("user-ip:{user}\n{ip}"),
            format!("user:{user}"),
            format!("ip:{ip}"),
        ]
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, VecDeque<Instant>>> {
        self.failures.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reserves an attempt, or returns how long to wait when a limit is reached.
    pub fn begin(&self, username: &str, ip: &str) -> Result<LoginAttempt, Duration> {
        let now = Instant::now();
        let keys = Self::keys(username, ip);
        let limits = [self.max_per_user_ip, self.max_per_user, self.max_per_ip];
        let mut map = self.lock();
        let retry = keys
            .iter()
            .zip(limits)
            .filter_map(|(key, max)| {
                let q = map.get_mut(key)?;
                while q
                    .front()
                    .is_some_and(|t| now.duration_since(*t) >= self.window)
                {
                    q.pop_front();
                }
                (q.len() >= max).then(|| {
                    let oldest = q[q.len() - max.max(1)];
                    self.window.saturating_sub(now.duration_since(oldest))
                })
            })
            .max();
        if let Some(retry) = retry {
            return Err(retry);
        }
        let new_keys = keys.iter().filter(|k| !map.contains_key(*k)).count();
        self.make_room(&mut map, now, new_keys);
        for key in &keys {
            map.entry(key.clone()).or_default().push_back(now);
        }
        Ok(LoginAttempt { keys, at: now })
    }

    /// Ensures `needed` new keys fit under `max_keys`: drops expired counters,
    /// then evicts the least recently active ones in one batch (at least a
    /// tenth of the cap), so a full map is not rescanned for every new key.
    fn make_room(&self, map: &mut HashMap<String, VecDeque<Instant>>, now: Instant, needed: usize) {
        if map.len() + needed <= self.max_keys {
            return;
        }
        let window = self.window;
        map.retain(|_, q| q.back().is_some_and(|t| now.duration_since(*t) < window));
        let excess = (map.len() + needed).saturating_sub(self.max_keys);
        if excess == 0 {
            return;
        }
        let batch = excess.max(self.max_keys / 10).min(map.len());
        let mut by_age: Vec<(Option<Instant>, &String)> =
            map.iter().map(|(k, q)| (q.back().copied(), k)).collect();
        if batch < by_age.len() {
            by_age.select_nth_unstable(batch);
            by_age.truncate(batch);
        }
        let stalest: Vec<String> = by_age.into_iter().map(|(_, k)| k.clone()).collect();
        for key in stalest {
            map.remove(&key);
        }
    }

    /// Removes this attempt's reservation from the given counters.
    fn release(map: &mut HashMap<String, VecDeque<Instant>>, key: &str, at: Instant) {
        if let Some(q) = map.get_mut(key) {
            if let Some(pos) = q.iter().rposition(|t| *t == at) {
                q.remove(pos);
            }
            if q.is_empty() {
                map.remove(key);
            }
        }
    }

    /// The attempt was not a failure (e.g. the server was busy): forget it.
    pub fn refund(&self, attempt: LoginAttempt) {
        let mut map = self.lock();
        for key in &attempt.keys {
            Self::release(&mut map, key, attempt.at);
        }
    }

    /// Successful login: clears the failures of this (username, IP) pair and
    /// refunds the attempt from the per-user and per-IP counters. Failures
    /// from other addresses keep counting towards the per-user ceiling.
    pub fn succeeded(&self, attempt: LoginAttempt) {
        let mut map = self.lock();
        let [pair, user, ip] = &attempt.keys;
        map.remove(pair);
        Self::release(&mut map, user, attempt.at);
        Self::release(&mut map, ip, attempt.at);
    }

    /// Number of counters held (for tests and diagnostics).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_is_argon2id_and_verifies() {
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$argon2id$"), "{h}");
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong horse", &h));
        assert!(!verify_password("x", "not a phc string"));
        assert_ne!(h, hash_password("correct horse").unwrap(), "salted");
    }

    #[test]
    fn tokens_are_random_and_hashed() {
        let (t, prefix) = new_api_token();
        assert!(t.starts_with(TOKEN_PREFIX) && t.len() == TOKEN_PREFIX.len() + 64);
        assert!(t.starts_with(&prefix) && prefix.len() == TOKEN_DISPLAY_LEN);
        assert_ne!(t, new_api_token().0);
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn cookie_and_bearer_parsing() {
        let mut h = HeaderMap::new();
        h.append(header::COOKIE, "a=1; mh_session=abc ; b=2".parse().unwrap());
        assert_eq!(session_token(&h).as_deref(), Some("abc"));
        h.insert(header::AUTHORIZATION, "bearer  mht_x ".parse().unwrap());
        assert_eq!(bearer_token(&h), Some("mht_x"));
        h.insert(header::AUTHORIZATION, "Basic Zm9v".parse().unwrap());
        assert_eq!(bearer_token(&h), None);
    }

    #[test]
    fn https_detection() {
        let mut h = HeaderMap::new();
        assert!(!request_is_https(&h));
        h.insert("x-forwarded-proto", "https, http".parse().unwrap());
        assert!(request_is_https(&h));
        h.insert("x-forwarded-proto", "http".parse().unwrap());
        assert!(!request_is_https(&h));
        let mut h = HeaderMap::new();
        h.insert(
            header::FORWARDED,
            "for=1.2.3.4;proto=https".parse().unwrap(),
        );
        assert!(request_is_https(&h));
    }

    #[test]
    fn csrf_rules() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "hive.local:8080".parse().unwrap());
        assert!(!csrf_ok(&h));
        h.insert(header::ORIGIN, "http://evil.example".parse().unwrap());
        assert!(!csrf_ok(&h));
        h.insert(header::ORIGIN, "null".parse().unwrap());
        assert!(!csrf_ok(&h));
        h.insert(header::ORIGIN, "http://HIVE.local:8080".parse().unwrap());
        assert!(csrf_ok(&h));
        // Behind a TLS proxy the scheme must match too.
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        assert!(!csrf_ok(&h), "http page vs https deployment");
        h.insert(header::ORIGIN, "https://hive.local:8080".parse().unwrap());
        assert!(csrf_ok(&h));
        h.remove("x-forwarded-proto");
        h.insert(header::FORWARDED, "for=1.2.3.4;proto=http".parse().unwrap());
        assert!(!csrf_ok(&h), "Forwarded proto counts as well");
        let mut h = HeaderMap::new();
        h.insert(CSRF_HEADER, "1".parse().unwrap());
        assert!(csrf_ok(&h));
    }

    #[test]
    fn limiter_keys_on_user_ip_user_and_ip() {
        let l = LoginLimiter {
            max_per_user_ip: 3,
            max_per_user: 5,
            max_per_ip: 6,
            ..LoginLimiter::default()
        };
        for _ in 0..3 {
            let _ = l.begin("Anna", "1.1.1.1").unwrap();
        }
        assert!(l.begin("anna", "1.1.1.1").is_err(), "per (user, IP)");
        let ok = l.begin("anna", "2.2.2.2").unwrap();
        l.succeeded(ok);
        assert!(l.begin("anna", "2.2.2.2").is_ok(), "other IP unaffected");
        let _ = l.begin("anna", "3.3.3.3").unwrap();
        // 3 (1.1.1.1) + 1 (2.2.2.2, the refunded success does not count) + 1 = 5
        let err = l.begin("anna", "4.4.4.4").unwrap_err();
        assert!(err <= l.window && err > Duration::ZERO, "per-user ceiling");
        // 1.1.1.1 has 3 failures; 3 more users fill its per-IP budget of 6.
        for u in ["bob", "carl", "dora"] {
            let _ = l.begin(u, "1.1.1.1").unwrap();
        }
        assert!(l.begin("erik", "1.1.1.1").is_err(), "per IP");

        let attempt = l.begin("fritz", "9.9.9.9").unwrap();
        l.refund(attempt);
        let fritz = LoginLimiter::keys("fritz", "9.9.9.9");
        assert!(
            !fritz.iter().any(|k| l.lock().contains_key(k)),
            "refund forgets"
        );

        let zero = LoginLimiter {
            window: Duration::ZERO,
            max_per_user_ip: 1,
            ..LoginLimiter::default()
        };
        let _ = zero.begin("x", "ip").unwrap();
        assert!(zero.begin("x", "ip").is_ok(), "window expired");
    }

    #[test]
    fn limiter_begin_is_atomic_across_threads() {
        let l = Arc::new(LoginLimiter::default());
        let handles: Vec<_> = (0..32)
            .map(|_| {
                let l = Arc::clone(&l);
                std::thread::spawn(move || l.begin("anna", "1.1.1.1").is_ok())
            })
            .collect();
        let passed = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(passed, LoginLimiter::default().max_per_user_ip);
    }

    #[test]
    fn limiter_map_is_capped() {
        let l = LoginLimiter {
            max_keys: 30,
            max_per_ip: usize::MAX,
            ..LoginLimiter::default()
        };
        for i in 0..1000 {
            let _ = l.begin(
                &format!("user{i}"),
                &format!("10.0.{}.{}", i / 256, i % 256),
            );
            assert!(l.len() <= 30, "{}", l.len());
        }
        // The most recent attempt survives eviction.
        assert!(l.begin("user999", "10.0.3.231").is_ok());
    }

    #[test]
    fn limiter_evicts_the_stalest_in_batches() {
        let l = LoginLimiter {
            max_keys: 100,
            max_per_ip: usize::MAX,
            ..LoginLimiter::default()
        };
        // One user, many IPs: 1 shared user key + 2 keys per attempt.
        let mut i = 0;
        while l.len() + 2 <= 100 {
            let _ = l.begin("u", &format!("10.0.0.{i}")).unwrap();
            std::thread::sleep(Duration::from_micros(20)); // distinct timestamps
            i += 1;
        }
        let full = l.len();
        let _ = l.begin("v", "10.9.9.9").unwrap();
        // A whole batch (a tenth of the cap) went at once, not just 3 keys.
        assert!(l.len() <= full + 3 - 10, "{full} -> {}", l.len());
        // The oldest addresses were dropped, the newest kept.
        let map = l.lock();
        assert!(!map.contains_key(&LoginLimiter::keys("u", "10.0.0.0")[2]));
        assert!(map.contains_key(&LoginLimiter::keys("u", &format!("10.0.0.{}", i - 1))[2]));
        assert!(map.contains_key(&LoginLimiter::keys("v", "10.9.9.9")[0]));
    }

    /// Rotating addresses inside one IPv6 /64 does not reset the
    /// per-address counters.
    #[test]
    fn ipv6_clients_count_per_64() {
        let l = LoginLimiter {
            max_per_user_ip: 3,
            max_per_user: 100,
            max_per_ip: 100,
            ..LoginLimiter::default()
        };
        for i in 0..3 {
            let _ = l.begin("anna", &format!("2001:db8:1:2::{i:x}")).unwrap();
        }
        assert!(l.begin("anna", "2001:db8:1:2:ffff::1").is_err());
        assert!(l.begin("anna", "2001:db8:1:3::1").is_ok(), "another /64");
        assert_eq!(
            LoginLimiter::keys("u", "::ffff:10.0.0.1")[2],
            LoginLimiter::keys("u", "10.0.0.1")[2]
        );
    }

    #[test]
    fn limiter_keys_have_a_fixed_size() {
        let huge = "x".repeat(2 * 1024 * 1024);
        let [pair, user, ip] = LoginLimiter::keys(&huge, "1.2.3.4");
        assert_eq!(user.len(), "user:".len() + 64);
        assert_eq!(pair.len(), "user-ip:".len() + 64 + 1 + "1.2.3.4".len());
        assert_eq!(ip, "ip:1.2.3.4");
        assert_eq!(
            LoginLimiter::keys(" Anna ", "i")[1],
            LoginLimiter::keys("anna", "i")[1]
        );
    }

    #[test]
    fn client_ip_trusts_only_listed_proxies() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "6.6.6.6, 1.2.3.4".parse().unwrap());
        // Not trusted (default): the peer, headers ignored.
        assert_eq!(client_ip(ip("172.30.32.2"), &h, &[]), ip("172.30.32.2"));
        let trusted = [IpNet::parse("172.30.32.0/24").unwrap()];
        assert_eq!(client_ip(ip("9.9.9.9"), &h, &trusted), ip("9.9.9.9"));
        // Trusted peer: nearest untrusted hop (the forged 6.6.6.6 is ignored).
        assert_eq!(client_ip(ip("172.30.32.2"), &h, &trusted), ip("1.2.3.4"));
        h.insert("x-forwarded-for", "1.2.3.4, 172.30.32.9".parse().unwrap());
        assert_eq!(client_ip(ip("172.30.32.2"), &h, &trusted), ip("1.2.3.4"));
        h.insert("x-forwarded-for", "garbage".parse().unwrap());
        assert_eq!(
            client_ip(ip("172.30.32.2"), &h, &trusted),
            ip("172.30.32.2")
        );
        h.remove("x-forwarded-for");
        assert_eq!(
            client_ip(ip("::ffff:172.30.32.2"), &h, &trusted),
            ip("172.30.32.2")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn argon2_gate_bounds_concurrency_and_reports_busy() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let gate = Arc::new(Semaphore::new(2));
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let (gate, running, peak) = (gate.clone(), running.clone(), peak.clone());
            set.spawn(async move {
                run_gated(&gate, Duration::from_secs(30), move || {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(30));
                    running.fetch_sub(1, Ordering::SeqCst);
                })
                .await
            });
        }
        while let Some(r) = set.join_next().await {
            r.unwrap().unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 2);

        // All permits taken: callers give up with 503 busy.
        let _held = gate.clone().acquire_many_owned(2).await.unwrap();
        let err = run_gated(&gate, Duration::from_millis(50), || ())
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.code, "busy");
        assert!(err.retry_after.is_some());
    }

    #[tokio::test]
    async fn argon2_permit_outlives_a_cancelled_caller() {
        let gate = Arc::new(Semaphore::new(1));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let caller = tokio::spawn({
            let gate = gate.clone();
            async move { run_gated(&gate, Duration::from_secs(5), move || rx.recv()).await }
        });
        while gate.available_permits() == 1 {
            tokio::task::yield_now().await;
        }
        caller.abort();
        let _ = caller.await;
        assert_eq!(
            gate.available_permits(),
            0,
            "still held by the running work"
        );
        tx.send(()).unwrap();
        let _permit = tokio::time::timeout(Duration::from_secs(5), gate.acquire())
            .await
            .expect("released when the work finishes");
    }
}
