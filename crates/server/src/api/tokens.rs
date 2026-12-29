//! API tokens (admin only). The secret is returned once, at creation.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::api_tokens::{self, ApiToken, Scope};
use manualhive_db::now_ms;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{self, AdminUser};

/// Longest accepted token lifetime (days).
const MAX_EXPIRY_DAYS: i64 = 3650;

pub async fn list(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ApiToken>>, ApiError> {
    Ok(Json(db(&state, |conn| Ok(api_tokens::list(conn)?)).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateToken {
    pub name: String,
    /// Owner of the token (whose role it acts with); defaults to the caller.
    #[serde(default)]
    pub user_id: Option<i64>,
    /// Lifetime in days; no expiry when omitted.
    #[serde(default)]
    pub expires_in_days: Option<i64>,
    /// `api` (default: the JSON API with the owner's role), `mcp` (the
    /// MCP endpoint only, read-only), `mcp-write` (the same plus the
    /// tools that add and edit), `webdav` (the read-only WebDAV folder) or
    /// `home-assistant` (the Home
    /// Assistant integration: `GET /api/ha/summary` and marking reminders
    /// done).
    #[serde(default)]
    pub scope: Scope,
}

#[derive(Debug, Serialize)]
pub struct CreatedToken {
    /// The secret. Shown only in this response; only its hash is stored.
    pub token: String,
    #[serde(flatten)]
    pub meta: ApiToken,
}

pub async fn create(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<CreateToken>,
) -> Result<(StatusCode, Json<CreatedToken>), ApiError> {
    let expires_at = match req.expires_in_days {
        None => None,
        Some(d) if (1..=MAX_EXPIRY_DAYS).contains(&d) => Some(now_ms() + d * 86_400_000),
        Some(_) => {
            return Err(ApiError::bad_request(format!(
                "expires_in_days must be between 1 and {MAX_EXPIRY_DAYS}"
            )));
        }
    };
    let user_id = req.user_id.unwrap_or(admin.user.id);
    let (token, prefix) = auth::new_api_token();
    let hash = auth::hash_token(&token);
    let meta = db(&state, move |conn| {
        Ok(api_tokens::create_scoped(
            conn, user_id, &req.name, &hash, &prefix, expires_at, req.scope,
        )?)
    })
    .await?;
    tracing::info!(by = %admin.user.username, token = %meta.prefix, owner = %meta.username, scope = %meta.scope, "API token created");
    Ok((StatusCode::CREATED, Json(CreatedToken { token, meta })))
}

/// `DELETE /api/tokens/{id}`: revokes the token (kept for the audit trail).
pub async fn revoke(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<ApiToken>, ApiError> {
    let t = db(&state, move |conn| Ok(api_tokens::revoke(conn, id)?)).await?;
    tracing::info!(by = %admin.user.username, token = %t.prefix, "API token revoked");
    Ok(Json(t))
}
