//! Settings of the LAN-trusted reader mode (admins). See [`crate::lan`].

use axum::Json;
use axum::extract::State;
use manualhive_core::config::IpNet;
use manualhive_db::settings;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, db, write_tx};
use crate::AppState;
use crate::auth::{AdminUser, ClientIp};
use crate::lan::{self, LanSettings, MAX_HOSTS, MAX_RANGES};

#[derive(Debug, Serialize)]
pub struct LanReaderView {
    #[serde(flatten)]
    pub settings: LanSettings,
    /// Notes about accepted ranges (a public IPv6 prefix, a range that
    /// contains a trusted proxy).
    pub warnings: Vec<String>,
    /// The address this request came from, as the server sees it (after
    /// trusted proxies): helps to pick the right range.
    pub your_address: String,
    /// Whether that address is in one of the ranges.
    pub you_are_inside: bool,
}

fn view(settings: LanSettings, ip: &str, trusted: &[IpNet]) -> LanReaderView {
    let mut warnings = Vec::new();
    let mut inside = false;
    let addr = ip.parse::<std::net::IpAddr>().ok();
    for r in &settings.ranges {
        if let Ok((net, warning)) = lan::check_range(r) {
            warnings.extend(warning);
            warnings.extend(proxy_warning(&net, trusted));
            inside |= addr.is_some_and(|a| net.contains(a));
        }
    }
    LanReaderView {
        settings,
        warnings,
        your_address: ip.to_owned(),
        you_are_inside: inside,
    }
}

/// A note when `net` overlaps a trusted proxy (`MANUALHIVE_TRUSTED_PROXIES`):
/// requests through the proxy are then judged by the address the proxy
/// forwards, never by the proxy's own address, so a proxy that does not set
/// `X-Forwarded-For` lets nobody in.
pub fn proxy_warning(net: &IpNet, trusted: &[IpNet]) -> Option<String> {
    let proxy = trusted.iter().find(|p| p.within(net) || net.within(p))?;
    Some(format!(
        "{net} contains the trusted proxy {proxy}: requests through it count by the address \
         it forwards in X-Forwarded-For (never as the proxy itself); make sure the proxy \
         sets that header and that internet traffic cannot reach the server except through it"
    ))
}

/// `GET /api/settings/lan-reader`.
pub async fn get(
    _: AdminUser,
    ClientIp(ip): ClientIp,
    State(state): State<AppState>,
) -> Result<Json<LanReaderView>, ApiError> {
    let s = db(&state, |conn| lan::load(conn)).await?;
    Ok(Json(view(s, &ip, &state.config.trusted_proxies)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanReaderInput {
    pub enabled: bool,
    #[serde(default)]
    pub ranges: Vec<String>,
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// Validates `input` into the settings to store (see [`lan::check_range`]
/// and [`lan::check_host`]).
pub fn validate(input: LanReaderInput) -> Result<LanSettings, ApiError> {
    if input.ranges.len() > MAX_RANGES {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_RANGES} address ranges"
        )));
    }
    if input.hosts.len() > MAX_HOSTS {
        return Err(ApiError::bad_request(format!(
            "at most {MAX_HOSTS} host names"
        )));
    }
    let mut ranges: Vec<String> = Vec::new();
    for r in input
        .ranges
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
    {
        let (net, _) = lan::check_range(r).map_err(ApiError::bad_request)?;
        let canonical = net.to_string();
        if !ranges.contains(&canonical) {
            ranges.push(canonical);
        }
    }
    let mut hosts: Vec<String> = Vec::new();
    for h in input.hosts.iter().filter(|h| !h.trim().is_empty()) {
        let h = lan::check_host(h).map_err(ApiError::bad_request)?;
        if !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    if input.enabled && ranges.is_empty() {
        return Err(ApiError::bad_request(
            "list at least one address range of your home network to turn this on",
        ));
    }
    Ok(LanSettings {
        enabled: input.enabled,
        ranges,
        hosts,
    })
}

/// `PUT /api/settings/lan-reader` `{enabled, ranges: [cidr], hosts?: [name]}`.
pub async fn put(
    user: AdminUser,
    ClientIp(ip): ClientIp,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<LanReaderInput>,
) -> Result<Json<LanReaderView>, ApiError> {
    let s = validate(input)?;
    let stored = s.clone();
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(settings::set(tx, lan::SETTINGS_KEY, &stored)?)
        })
    })
    .await?;
    tracing::info!(
        by = %user.user.username,
        enabled = s.enabled,
        ranges = ?s.ranges,
        "LAN reader mode settings changed"
    );
    Ok(Json(view(s, &ip, &state.config.trusted_proxies)))
}
