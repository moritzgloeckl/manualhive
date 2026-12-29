//! Settings of the MCP server (admins): `GET`/`PUT /api/settings/mcp`. See
//! [`crate::mcp`].

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use manualhive_db::settings;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, db, write_tx};
use crate::AppState;
use crate::auth::AdminUser;
use crate::mcp::{self, McpSettings};

#[derive(Debug, Serialize)]
pub struct McpView {
    #[serde(flatten)]
    pub settings: McpSettings,
    /// The endpoint as this request reached the server (the public base
    /// URL's when one is saved): what clients are configured with.
    pub endpoint: String,
    /// Home-network ranges of the LAN reader settings that the no-auth
    /// mode admits (empty: it admits nobody).
    pub lan_ranges: Vec<String>,
    /// Notes for the admin (no-auth mode without ranges, no public URL).
    pub warnings: Vec<String>,
    /// Inside the Home Assistant app: `/mcp` also answers its
    /// internal network (with tokens) while the switch is off; `None`
    /// elsewhere.
    pub home_assistant_app: Option<HaAppView>,
}

/// The Home Assistant app's own MCP access (see [`crate::ha_app`]).
#[derive(Debug, Serialize)]
pub struct HaAppView {
    /// Networks answered while the switch is off.
    pub networks: Vec<String>,
    /// The app option `assist_discovery`.
    pub discovery: bool,
    /// Home Assistant has been sent the address and token.
    pub published: bool,
    /// The address published.
    pub url: Option<String>,
}

/// The address of `path` as this request reached the server.
pub(super) fn endpoint(headers: &HeaderMap, public: Option<&str>, path: &str) -> String {
    if let Some(p) = public {
        return format!("{}{path}", p.trim_end_matches('/'));
    }
    let first = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let proto = first("x-forwarded-proto")
        .filter(|p| p == "http" || p == "https")
        .unwrap_or_else(|| "http".into());
    let host = first("x-forwarded-host")
        .or_else(|| first("host"))
        .unwrap_or_else(|| "localhost:8080".into());
    format!("{proto}://{host}{path}")
}

async fn view(state: &AppState, headers: &HeaderMap) -> Result<McpView, ApiError> {
    let (s, lan, public, published) = db(state, |conn| {
        Ok((
            mcp::load(conn)?,
            crate::lan::load(conn)?,
            settings::get::<String>(conn, super::labels::PUBLIC_BASE_URL)?,
            settings::get::<crate::ha_app::Published>(conn, crate::ha_app::STATE_KEY)?,
        ))
    })
    .await?;
    let config = &state.config;
    let home_assistant_app =
        (!config.mcp_networks.is_empty() || config.ha_mcp_discovery).then(|| HaAppView {
            networks: config
                .mcp_networks
                .iter()
                .map(ToString::to_string)
                .collect(),
            discovery: config.ha_mcp_discovery,
            published: published.as_ref().is_some_and(|p| p.uuid.is_some()),
            url: published.and_then(|p| p.url),
        });
    let mut warnings = Vec::new();
    if s.lan_no_auth && lan.ranges.is_empty() {
        warnings.push(
            "No home-network ranges are set (Manage › Settings › Home network), so requests \
             without a token are refused."
                .to_owned(),
        );
    }
    if headers.contains_key("x-ingress-path") && public.is_none() {
        warnings.push(
            "You reached this page through Home Assistant Ingress: set a public base URL \
             (Manage › Labels) so clients get an address they can reach."
                .to_owned(),
        );
    }
    Ok(McpView {
        settings: s,
        endpoint: endpoint(headers, public.as_deref(), "/mcp"),
        lan_ranges: lan.ranges,
        warnings,
        home_assistant_app,
    })
}

/// `GET /api/settings/mcp`.
pub async fn get(
    _: AdminUser,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<McpView>, ApiError> {
    Ok(Json(view(&state, &headers).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpInput {
    pub enabled: bool,
    #[serde(default)]
    pub lan_no_auth: bool,
}

/// `PUT /api/settings/mcp` `{enabled, lan_no_auth}`.
pub async fn put(
    user: AdminUser,
    headers: HeaderMap,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<McpInput>,
) -> Result<Json<McpView>, ApiError> {
    let s = McpSettings {
        enabled: input.enabled,
        lan_no_auth: input.lan_no_auth,
    };
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(settings::set(tx, mcp::SETTINGS_KEY, &s)?))
    })
    .await?;
    tracing::info!(
        by = %user.user.username,
        enabled = s.enabled,
        lan_no_auth = s.lan_no_auth,
        "MCP settings changed"
    );
    Ok(Json(view(&state, &headers).await?))
}
