//! The Model Context Protocol server at `/mcp`: read-only tools
//! over the household's manuals for assistants such as Home Assistant
//! Assist, Claude Code and Claude Desktop.
//!
//! **Off by default** ([`McpSettings`], `PUT /api/settings/mcp`): while
//! off, `/mcp` answers 404 to every request, except to direct peers in
//! `MANUALHIVE_MCP_NETWORKS` (empty by default; the Home Assistant app
//! sets Home Assistant Core's address there when `assist_discovery` is
//! on) that send the app's own discovery token
//! ([`crate::ha_app`]); every other token, and any request whose peer is a
//! trusted proxy (Ingress), gets the same 404 as "switched off".
//!
//! **Protocol.** MCP spec 2026-07-28 over Streamable HTTP, stateless:
//! JSON-RPC over `POST` only (`GET`/`DELETE` and every other method get
//! 405), no sessions kept (`Mcp-Session-Id` is ignored), `server/discover`
//! answered, and the `MCP-Protocol-Version`/`Mcp-Method`/`Mcp-Name`
//! headers checked against the body (a mismatch is 400 with JSON-RPC code
//! -32020). The legacy `initialize` era (protocol versions 2024-11-05 to
//! 2025-11-25) is served as well, statelessly, for older clients such as
//! the Python `mcp` package Home Assistant uses. The protocol layer is the
//! `rmcp` crate's Streamable HTTP service; this module puts
//! the app's checks in front of it and [`tools`] holds the tools.
//!
//! **Checks, in order** ([`handle`]): the switch (404), the method (405),
//! `Origin` (403 unless absent, or the origin the request was sent to, or
//! the public base URL's), the credentials (below), the per-caller rate
//! limit (429 with `Retry-After`) and the body size (413 over
//! [`MAX_BODY_BYTES`]).
//!
//! **Auth**. Never a session cookie (so CSRF does not apply):
//! * `Authorization: Bearer <token>` with an API token of scope `mcp`
//!   ([`manualhive_db::api_tokens::Scope::Mcp`]); it acts as its owner
//!   capped to the reader role. A token of another scope is refused with
//!   403 (`insufficient_scope`), an unknown, revoked or expired one with 401;
//! * without any `Authorization` header, and only while the separate
//!   "home network without sign-in" switch is on: a request from the
//!   home-network ranges and host names of the LAN reader mode (see
//!   [`crate::lan::home_network`]) is served as the LAN guest: no Ask, no
//!   AI-derived text, receipts and warranty papers hidden, amounts in free
//!   text scrubbed;
//! * a token of scope `mcp-write` reads the same and, when its owner is an
//!   editor or admin, is also offered the tools of [`write`] (add a manual
//!   by address or upload, create and edit devices, file manuals). They act
//!   as an editor in the owner's spaces and never delete anything;
//! * anything else is 401 with `WWW-Authenticate: Bearer`.
//!
//! **Output.** Every string taken from a PDF or written by AI is untrusted
//! ([`tools::untrusted`]). Nothing from receipts, warranty papers or links
//! is returned, and no AI figure text an editor has not approved. The
//! reading tools change no data and make no outbound calls of their own;
//! `ask_manuals`
//! runs the app's Ask, whose provider calls are logged under the AI
//! features' ledger name `ai` (docs/guide/ai-data.md).

pub mod resolve;
mod server;
pub mod tools;
pub mod upload;
mod write;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_db::api_tokens::Scope;
use manualhive_db::rusqlite::Connection;
use manualhive_db::settings;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::api::{ApiError, db};
use crate::auth::{AuthVia, CurrentUser};

/// Settings key of [`McpSettings`].
pub const SETTINGS_KEY: &str = "mcp";
/// The largest request body (JSON-RPC requests are small).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Requests per caller (token, or home-network address) and minute.
pub const DEFAULT_PER_MINUTE: u32 = 60;
/// Callers the rate limiter remembers before it forgets idle ones.
const MAX_TRACKED: usize = 4096;

/// The admin's MCP settings (both off by default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSettings {
    /// `/mcp` answers (404 while off).
    pub enabled: bool,
    /// Requests without credentials from the home network (the LAN
    /// reader's ranges and host names) are served as the LAN guest.
    pub lan_no_auth: bool,
}

/// The stored settings (defaults when unset).
pub fn load(conn: &Connection) -> Result<McpSettings, ApiError> {
    Ok(settings::get::<McpSettings>(conn, SETTINGS_KEY)?.unwrap_or_default())
}

/// In-memory MCP state: the per-caller rate limit and how long
/// `ask_manuals` waits.
#[derive(Debug, Clone)]
pub struct Mcp {
    limiter: Arc<Limiter>,
    /// One-time upload addresses `request_manual_upload` handed out.
    pub(crate) uploads: upload::Tickets,
    ask_timeout_ms: Arc<AtomicU64>,
}

impl Default for Mcp {
    fn default() -> Self {
        Mcp {
            uploads: upload::Tickets::default(),
            limiter: Arc::new(Limiter {
                per_minute: AtomicU32::new(DEFAULT_PER_MINUTE),
                windows: std::sync::Mutex::new(HashMap::new()),
            }),
            ask_timeout_ms: Arc::new(AtomicU64::new(
                u64::try_from(tools::ASK_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
            )),
        }
    }
}

impl Mcp {
    /// Changes the requests allowed per caller and minute (tests; 0: no
    /// limit).
    pub fn set_rate_limit(&self, per_minute: u32) {
        self.limiter.per_minute.store(per_minute, Ordering::Relaxed);
    }

    /// Changes how long `ask_manuals` waits for Ask (tests).
    pub fn set_ask_timeout(&self, timeout: Duration) {
        self.ask_timeout_ms.store(
            u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// How long `ask_manuals` waits for Ask ([`tools::ASK_TIMEOUT`]).
    pub fn ask_timeout(&self) -> Duration {
        Duration::from_millis(self.ask_timeout_ms.load(Ordering::Relaxed))
    }
}

/// A fixed one-minute window per caller.
#[derive(Debug)]
struct Limiter {
    per_minute: AtomicU32,
    windows: std::sync::Mutex<HashMap<String, (Instant, u32)>>,
}

impl Limiter {
    /// Counts a request of `key`; `Err(wait)` when the window is full.
    fn admit(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let limit = self.per_minute.load(Ordering::Relaxed);
        if limit == 0 {
            return Ok(());
        }
        let window = Duration::from_secs(60);
        let mut map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_TRACKED && !map.contains_key(key) {
            map.retain(|_, (start, _)| now.duration_since(*start) < window);
            if map.len() >= MAX_TRACKED {
                // Still full of active callers: refuse newcomers for now
                // rather than grow without bound.
                return Err(Duration::from_secs(1));
            }
        }
        let entry = map.entry(key.to_owned()).or_insert((now, 0));
        if now.duration_since(entry.0) >= window {
            *entry = (now, 0);
        }
        if entry.1 >= limit {
            return Err(window.saturating_sub(now.duration_since(entry.0)));
        }
        entry.1 += 1;
        Ok(())
    }
}

/// Who is calling: a token's owner (role capped to reader) or the LAN
/// guest ([`AuthVia::Lan`]).
#[derive(Debug, Clone)]
pub struct Caller {
    pub current: CurrentUser,
    /// Where page and device links point (no trailing slash).
    pub base_url: String,
    /// The token that authenticated (`None`: the LAN guest).
    pub token_id: Option<i64>,
    /// May use the tools that add and edit: a token of scope `mcp-write`
    /// whose owner is an editor or admin. `current` stays reader-level, so
    /// the reading tools answer the same for every token.
    pub writer: bool,
}

impl Caller {
    /// The home network's guest (no Ask, no AI text, redaction).
    pub fn guest(&self) -> bool {
        self.current.via == AuthVia::Lan
    }

    /// The app link of a manual page.
    pub fn page_link(&self, document_id: i64, page: i64) -> String {
        format!("{}/view/{document_id}#page={page}", self.base_url)
    }

    /// The app link of a device.
    pub fn device_link(&self, device_id: i64) -> String {
        format!("{}/device/{device_id}", self.base_url)
    }
}

fn refuse(status: StatusCode, code: &'static str, message: &str) -> Response {
    let mut res = ApiError::new(status, code, message).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn unauthorized(message: &str) -> Response {
    let mut res = refuse(StatusCode::UNAUTHORIZED, "unauthorized", message);
    res.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"Manual Hive MCP\""),
    );
    res
}

/// `/mcp`, every method (see the module docs).
pub async fn handle(State(state): State<AppState>, req: Request) -> Response {
    match serve(state, req).await {
        Ok(res) | Err(res) => res,
    }
}

async fn serve(state: AppState, req: Request) -> Result<Response, Response> {
    let stored = db(&state, |conn| load(conn))
        .await
        .map_err(IntoResponse::into_response)?;
    let mut looked_up = None;
    let settings = match effective(stored, &req, &state.config) {
        Access::Open(settings) => settings,
        Access::AppOnly => {
            // Only the app's own token, answered like "switched off" for
            // anything else. Looked up once.
            let found = match crate::auth::bearer_token(req.headers()) {
                Some(secret) => crate::auth::lookup_token(&state, secret)
                    .await
                    .map_err(IntoResponse::into_response)?,
                None => None,
            };
            let app = db(&state, |conn| Ok(crate::ha_app::app_token_id(conn)?))
                .await
                .map_err(IntoResponse::into_response)?;
            let ok = found
                .as_ref()
                .is_some_and(|t| Some(t.id) == app && t.scope == Some(Scope::Mcp));
            if !ok {
                return Err(crate::api::not_found().await);
            }
            looked_up = Some(found);
            McpSettings {
                enabled: true,
                lan_no_auth: false,
            }
        }
        Access::Closed => return Err(crate::api::not_found().await),
    };
    if req.method() != Method::POST {
        let mut res = refuse(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "the MCP endpoint is stateless: only POST is supported",
        );
        res.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return Err(res);
    }
    let (mut parts, body) = req.into_parts();
    let public = db(&state, |conn| {
        Ok(settings::get::<String>(
            conn,
            crate::api::labels::PUBLIC_BASE_URL,
        )?)
    })
    .await
    .map_err(IntoResponse::into_response)?;
    let target = crate::lan::request_target(&parts, &state);
    check_origin(&parts, target.as_ref(), public.as_deref())?;
    let (current, key, writer) = authenticate(&parts, &state, settings, looked_up).await?;
    if let Err(wait) = state.mcp.limiter.admit(&key, Instant::now()) {
        let mut res = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many MCP requests; wait a moment",
        )
        .with_retry_after(wait.max(Duration::from_secs(1)))
        .into_response();
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Err(res);
    }
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_BODY_BYTES as u64) {
        return Err(too_large());
    }
    let trusted = crate::auth::peer_addr(&parts)
        .is_some_and(|p| crate::auth::is_trusted_proxy(p, &state.config.trusted_proxies));
    let caller = Caller {
        token_id: match current.via {
            AuthVia::Token { token_id } => Some(token_id),
            _ => None,
        },
        writer,
        current,
        base_url: link_base(&parts, trusted, target.as_ref(), public.as_deref()),
    };
    // Nothing of the caller's credentials goes further than this point.
    parts.headers.remove(header::AUTHORIZATION);
    parts.headers.remove(header::COOKIE);
    let req = Request::from_parts(parts, body);
    let caller = Arc::new(caller);
    let factory_state = state.clone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_sse_retry(None)
        .with_max_request_body_bytes(MAX_BODY_BYTES)
        // Host and Origin are checked above, against the app's own
        // settings (public base URL, trusted proxies, home-network names).
        .disable_allowed_hosts()
        .disable_allowed_origins();
    let service = StreamableHttpService::new(
        move || {
            Ok(server::Server {
                state: factory_state.clone(),
                caller: caller.clone(),
            })
        },
        Arc::new(NeverSessionManager::default()),
        config,
    );
    let res = service.handle(req).await;
    let (mut parts, body) = res.into_parts();
    parts
        .headers
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if parts.status == StatusCode::PAYLOAD_TOO_LARGE {
        return Ok(too_large());
    }
    Ok(Response::from_parts(parts, Body::new(body)))
}

/// How `/mcp` answers a request.
enum Access {
    /// The admin switch is on: these settings.
    Open(McpSettings),
    /// The switch is off but the direct peer is in the app-managed
    /// networks (`MANUALHIVE_MCP_NETWORKS`, Home Assistant Core's address
    /// inside the Home Assistant app): only the app's own discovery token
    /// ([`crate::ha_app::Published::token_id`]) is served, never the
    /// home-network mode.
    AppOnly,
    /// 404.
    Closed,
}

/// Which [`Access`] applies to `req`. The app-managed path needs the
/// app's discovery option on (`MANUALHIVE_HA_MCP_DISCOVERY`). A trusted proxy (the Supervisor's
/// Ingress proxy) is never the app-managed network: what it forwards
/// comes from browsers, not from Home Assistant Core.
fn effective(stored: McpSettings, req: &Request, config: &manualhive_core::Config) -> Access {
    if stored.enabled {
        return Access::Open(stored);
    }
    let Some(peer) = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_canonical())
    else {
        return Access::Closed;
    };
    if crate::auth::is_trusted_proxy(peer, &config.trusted_proxies) {
        return Access::Closed;
    }
    // Only while the app's discovery is on: a token published earlier
    // (stale state) is not served once the option is off.
    if config.ha_mcp_discovery && config.mcp_networks.iter().any(|n| n.contains(peer)) {
        Access::AppOnly
    } else {
        Access::Closed
    }
}

/// Whether `hash` is the active token the Home Assistant app published.
fn too_large() -> Response {
    refuse(
        StatusCode::PAYLOAD_TOO_LARGE,
        "too_large",
        "the MCP request is too large",
    )
}

/// 403 for an `Origin` other than the one the request was sent to or the
/// public base URL's (`null` included); no `Origin` (non-browser clients)
/// passes.
fn check_origin(
    parts: &Parts,
    target: Option<&crate::lan::RequestOrigin>,
    public: Option<&str>,
) -> Result<(), Response> {
    let mut values = parts.headers.get_all(header::ORIGIN).iter();
    let Some(origin) = values.next() else {
        return Ok(());
    };
    let ok = values.next().is_none()
        && origin.to_str().is_ok_and(|o| {
            target.is_some_and(|t| crate::lan::origin_is(o, t))
                || public.is_some_and(|p| same_origin_as_url(o, p))
        });
    if ok {
        Ok(())
    } else {
        Err(refuse(
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
            "requests from this web origin are not allowed",
        ))
    }
}

fn same_origin_as_url(origin: &str, base: &str) -> bool {
    match (url::Url::parse(origin), url::Url::parse(base)) {
        (Ok(o), Ok(b)) => o.origin() == b.origin() && o.origin().is_tuple(),
        _ => false,
    }
}

/// The caller, its rate-limit key and whether it may use the write tools,
/// or the refusal.
async fn authenticate(
    parts: &Parts,
    state: &AppState,
    settings: McpSettings,
    looked_up: Option<Option<manualhive_db::api_tokens::Authenticated>>,
) -> Result<(CurrentUser, String, bool), Response> {
    if parts.headers.contains_key(header::AUTHORIZATION) {
        let Some(secret) = crate::auth::bearer_token(&parts.headers) else {
            return Err(unauthorized(
                "unsupported Authorization scheme (use Bearer)",
            ));
        };
        let found = match looked_up {
            Some(found) => found,
            None => crate::auth::lookup_token(state, secret)
                .await
                .map_err(IntoResponse::into_response)?,
        };
        let Some(token) = found else {
            return Err(unauthorized("invalid, expired or revoked API token"));
        };
        if !matches!(token.scope, Some(Scope::Mcp | Scope::McpWrite)) {
            let mut res = refuse(
                StatusCode::FORBIDDEN,
                "insufficient_scope",
                "this API token is not for MCP: create a token with the mcp scope",
            );
            res.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer error=\"insufficient_scope\", scope=\"mcp\""),
            );
            return Err(res);
        }
        crate::auth::record_token_use(state, token.id)
            .await
            .map_err(IntoResponse::into_response)?;
        let mut user = token.user;
        let user_id = user.id;
        let writer = may_write(token.scope, user.role);
        user.role = crate::signin::min_role(user.role, manualhive_core::Role::Reader);
        let key = format!("token:{}", token.id);
        return Ok((
            CurrentUser {
                user,
                via: AuthVia::Token { token_id: token.id },
                spaces: crate::spaces::load_async(state, user_id, None)
                    .await
                    .map_err(IntoResponse::into_response)?,
            },
            key,
            writer,
        ));
    }
    if settings.lan_no_auth
        && crate::lan::home_network(parts, state, false)
            .await
            .map_err(IntoResponse::into_response)?
    {
        let client = crate::auth::peer_addr(parts)
            .and_then(|p| crate::lan::lan_client(p, &parts.headers, &state.config.trusted_proxies))
            .map(|ip| ip.to_string())
            .unwrap_or_default();
        return Ok((
            CurrentUser {
                user: crate::lan::virtual_reader(),
                via: AuthVia::Lan,
                spaces: crate::spaces::load_async(state, 0, None)
                    .await
                    .map_err(IntoResponse::into_response)?,
            },
            format!("lan:{client}"),
            false,
        ));
    }
    Err(unauthorized(
        "authentication required: send an API token with the mcp scope as a Bearer token",
    ))
}

/// Whether a token of `scope` whose owner has `role` may add and edit.
fn may_write(scope: Option<Scope>, role: manualhive_core::Role) -> bool {
    scope == Some(Scope::McpWrite) && role.allows(manualhive_core::Role::Editor)
}

/// Where links point: the public base URL when one is saved; else the
/// origin the request was sent to plus, behind a trusted proxy, its
/// Home Assistant Ingress path or `X-Forwarded-Prefix`.
pub(crate) fn link_base(
    parts: &Parts,
    trusted: bool,
    target: Option<&crate::lan::RequestOrigin>,
    public: Option<&str>,
) -> String {
    if let Some(p) = public {
        return p.trim_end_matches('/').to_owned();
    }
    let Some(t) = target else {
        return String::new();
    };
    let host = if t.host.contains(':') {
        format!("[{}]", t.host)
    } else {
        t.host.clone()
    };
    let default = if t.scheme == "https" { 443 } else { 80 };
    let port = if t.port == default {
        String::new()
    } else {
        format!(":{}", t.port)
    };
    // `request_target` honours forwarded values only from a trusted
    // proxy; the prefix headers likewise.
    let prefix = forwarded_prefix(&parts.headers, trusted);
    format!("{}://{host}{port}{prefix}", t.scheme)
}

/// The path prefix a trusted proxy serves the app under (no trailing
/// slash; empty: none).
pub(crate) fn forwarded_prefix(headers: &axum::http::HeaderMap, trusted: bool) -> String {
    if !trusted {
        return String::new();
    }
    ["x-ingress-path", "x-forwarded-prefix"]
        .iter()
        .find_map(|h| {
            headers
                .get(*h)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim().trim_end_matches('/').to_owned())
                .filter(|v| v.starts_with('/') && !v.contains(['?', '#', ' ']))
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_counts_per_caller_and_minute() {
        let l = Limiter {
            per_minute: AtomicU32::new(2),
            windows: std::sync::Mutex::new(HashMap::new()),
        };
        let t0 = Instant::now();
        assert!(l.admit("a", t0).is_ok());
        assert!(l.admit("a", t0).is_ok());
        let wait = l.admit("a", t0 + Duration::from_secs(10)).unwrap_err();
        assert_eq!(wait, Duration::from_secs(50));
        assert!(l.admit("b", t0).is_ok(), "per caller");
        assert!(
            l.admit("a", t0 + Duration::from_secs(60)).is_ok(),
            "new window"
        );
        l.per_minute.store(0, Ordering::Relaxed);
        for _ in 0..10 {
            assert!(l.admit("a", t0).is_ok());
        }
    }

    #[test]
    fn origins_compare_scheme_host_and_port() {
        assert!(same_origin_as_url(
            "https://manuals.example.com",
            "https://manuals.example.com/hive"
        ));
        assert!(!same_origin_as_url(
            "http://manuals.example.com",
            "https://manuals.example.com"
        ));
        assert!(!same_origin_as_url("null", "https://manuals.example.com"));
    }
}
