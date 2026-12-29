//! Trusted-header authentication: a forward-auth proxy (Authelia,
//! authentik, …) signs the user in and passes the username in a header
//! such as `Remote-User`.
//!
//! Off by default. The header is honoured only when the TCP peer is one
//! of `MANUALHIVE_TRUSTED_PROXIES` — the same set and address parsing the
//! LAN reader and `X-Forwarded-For` use ([`crate::auth::peer_addr`],
//! [`crate::auth::is_trusted_proxy`]); from any other peer it is ignored.
//! It must appear exactly once and name a valid username. It maps to the
//! user with that username; unknown names get an account only with
//! auto-provisioning on (off by default), else the header is ignored; the
//! very first account is never provisioned (it is the admin of the setup
//! page).
//! Nothing is stored in the browser: every request is judged on its own,
//! so signing out at the proxy ends access. CSRF rules apply as for
//! cookies (the proxy's login is ambient, like a cookie).

use axum::http::HeaderMap;
use axum::http::request::Parts;
use manualhive_db::users::{self, User};

use super::HeaderSettings;
use crate::AppState;
use crate::api::{ApiError, db};
use crate::auth::{is_trusted_proxy, peer_addr};

/// Longest accepted display name from the name header.
const MAX_NAME: usize = 120;

/// The single value of header `name`, trimmed; `None` when absent,
/// repeated, empty or not visible ASCII/UTF-8.
fn single(headers: &HeaderMap, name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let v = std::str::from_utf8(first.as_bytes()).ok()?.trim();
    (!v.is_empty() && !v.chars().any(char::is_control)).then(|| v.to_owned())
}

/// The username the proxy asserts, if the request may assert one under
/// `s` (enabled, peer a trusted proxy, header once and valid).
pub fn asserted(parts: &Parts, state: &AppState, s: &HeaderSettings) -> Option<String> {
    if !s.enabled {
        return None;
    }
    let peer = peer_addr(parts)?;
    if !is_trusted_proxy(peer, &state.config.trusted_proxies) {
        return None;
    }
    let name = single(&parts.headers, &s.user_header)?;
    users::validate_username(&name).ok()
}

/// The user a trusted proxy names for this request, if any (see the module
/// docs). A disabled account is refused (401); an unknown one without
/// auto-provisioning is not an error (the header is ignored).
pub async fn authenticate(parts: &Parts, state: &AppState) -> Result<Option<User>, ApiError> {
    // Cheap check first: only requests from a trusted proxy read settings.
    let Some(peer) = peer_addr(parts) else {
        return Ok(None);
    };
    if !is_trusted_proxy(peer, &state.config.trusted_proxies) {
        return Ok(None);
    }
    let s = db(state, |conn| Ok(super::load(conn)?.trusted_header)).await?;
    let Some(username) = asserted(parts, state, &s) else {
        return Ok(None);
    };
    let display = single(&parts.headers, &s.name_header)
        .map(|n| n.chars().take(MAX_NAME).collect::<String>());
    let user = db(state, move |conn| {
        if let Some(u) = users::by_username(conn, &username)? {
            return Ok(Some(u));
        }
        // The first account is always the admin made on the setup page: a
        // proxy's user never takes that place (HA Ingress with
        // auto-provisioning on a fresh install).
        if !s.auto_provision || users::count(conn)? == 0 {
            return Ok(None);
        }
        match users::create_external(conn, &username, display.as_deref(), s.default_role) {
            Ok(u) => {
                tracing::info!(user = %u.username, role = %u.role, "account created from the trusted header");
                Ok(Some(u))
            }
            // Created by a concurrent request.
            Err(manualhive_db::DbError::Conflict(_)) => Ok(users::by_username(conn, &username)?),
            Err(e) => Err(e.into()),
        }
    })
    .await?;
    match user {
        Some(u) if u.disabled => Err(ApiError::unauthorized("this account is disabled")),
        other => Ok(other),
    }
}
