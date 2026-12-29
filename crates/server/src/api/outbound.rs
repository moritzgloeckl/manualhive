//! The outbound request ledger and the per-feature switches (admins).

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use manualhive_db::outbound::{self, OutboundRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{ApiError, ApiJson, db};
use crate::AppState;
use crate::auth::AdminUser;

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerParams {
    pub limit: Option<usize>,
    /// Cursor: entries older than this id (`next_before` of the last page).
    pub before: Option<i64>,
    pub feature: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LedgerPage {
    pub items: Vec<OutboundRequest>,
    /// Pass as `before` for the next (older) page; `null` at the end.
    pub next_before: Option<i64>,
}

/// `GET /api/outbound?limit=&before=&feature=`: newest first.
pub async fn list(
    _: AdminUser,
    State(state): State<AppState>,
    query: Result<Query<LedgerParams>, QueryRejection>,
) -> Result<Json<LedgerPage>, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if limit == 0 || limit > MAX_LIMIT {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    Ok(Json(
        db(&state, move |conn| {
            // One extra row tells whether another page exists.
            let mut items = outbound::list(conn, limit + 1, p.before, p.feature.as_deref())?;
            let more = items.len() > limit;
            items.truncate(limit);
            let next_before = more.then(|| items.last().map(|r| r.id)).flatten();
            Ok(LedgerPage { items, next_before })
        })
        .await?,
    ))
}

#[derive(Debug, Serialize)]
pub struct OutboundSettings {
    /// Feature switches (`url_import` on by default; the others are
    /// reserved for later features and off).
    pub features: Map<String, Value>,
    pub allow_private_network_imports: bool,
    /// URL imports from manual aggregator sites (default on).
    pub allow_aggregator_imports: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutboundSettingsInput {
    pub features: Option<Map<String, Value>>,
    pub allow_private_network_imports: Option<bool>,
    pub allow_aggregator_imports: Option<bool>,
}

fn read(conn: &manualhive_db::rusqlite::Connection) -> Result<OutboundSettings, ApiError> {
    Ok(OutboundSettings {
        features: outbound::features(conn)?
            .into_iter()
            .map(|(k, v)| (k, Value::Bool(v)))
            .collect(),
        allow_private_network_imports: outbound::allow_private(conn)?,
        allow_aggregator_imports: outbound::allow_aggregators(conn)?,
    })
}

/// `GET /api/settings/outbound`.
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<OutboundSettings>, ApiError> {
    Ok(Json(db(&state, |conn| read(conn)).await?))
}

/// `PUT /api/settings/outbound` `{features?: {name: bool},
/// allow_private_network_imports?: bool, allow_aggregator_imports?: bool}`.
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<OutboundSettingsInput>,
) -> Result<Json<OutboundSettings>, ApiError> {
    let by = user.user.username.clone();
    let proxies = !state.config.trusted_proxies.is_empty();
    let settings = db(&state, move |conn| {
        let tx = conn
            .transaction_with_behavior(manualhive_db::rusqlite::TransactionBehavior::Immediate)?;
        let admins_before = crate::signin::admin_access(&tx, proxies)?;
        if let Some(features) = input.features {
            let mut changes = Vec::new();
            for (k, v) in features {
                let on = v.as_bool().ok_or_else(|| {
                    ApiError::bad_request(format!("features.{k} must be true or false"))
                })?;
                changes.push((k, on));
            }
            outbound::set_features(&tx, &changes)?;
        }
        if let Some(on) = input.allow_private_network_imports {
            outbound::set_allow_private(&tx, on)?;
        }
        if let Some(on) = input.allow_aggregator_imports {
            outbound::set_allow_aggregators(&tx, on)?;
        }
        // Switching `sign_in` off stops OIDC sign-in.
        crate::signin::check_admin_access(&tx, proxies, admins_before)?;
        let s = read(&tx)?;
        tx.commit()?;
        Ok(s)
    })
    .await?;
    // The AI worker follows the `ai` switch.
    state.ai.sync().await;
    tracing::info!(by = %by, "outbound settings changed");
    Ok(Json(settings))
}
