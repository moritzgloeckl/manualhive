//! User management (admin only).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_core::domain::Role;
use manualhive_db::rusqlite::TransactionBehavior;
use manualhive_db::sessions;
use manualhive_db::users::{self, User, UserUpdate};
use serde::{Deserialize, Deserializer};

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{self, AdminUser};

pub async fn list(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<User>>, ApiError> {
    Ok(Json(db(&state, |conn| Ok(users::list(conn)?)).await?))
}

pub async fn get(
    _: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<User>, ApiError> {
    Ok(Json(
        db(&state, move |conn| Ok(users::get(conn, id)?)).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct CreateUser {
    pub username: String,
    pub password: String,
    pub role: Role,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Optional e-mail address (OIDC accounts may be linked by it).
    #[serde(default)]
    pub email: Option<String>,
    /// Space memberships; absent: the first space with the user's
    /// role.
    #[serde(default)]
    pub spaces: Option<Vec<manualhive_db::spaces::Membership>>,
}

pub async fn create(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<CreateUser>,
) -> Result<(StatusCode, Json<User>), ApiError> {
    users::validate_username(&req.username)?;
    auth::validate_password(&req.password)?;
    if let Some(spaces) = &req.spaces {
        super::spaces::check_unique(spaces)?;
    }
    let hash = auth::hash_password_async(req.password).await?;
    let user = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut user = users::create(
            &tx,
            &req.username,
            req.display_name.as_deref(),
            &hash,
            req.role,
        )?;
        if let Some(email) = req.email.as_deref().filter(|e| !e.trim().is_empty()) {
            user = users::set_email(&tx, user.id, Some(email))?;
        }
        if let Some(spaces) = &req.spaces {
            manualhive_db::spaces::set_memberships(&tx, user.id, spaces)?;
        }
        tx.commit()?;
        Ok(user)
    })
    .await?;
    tracing::info!(by = %admin.user.username, user = %user.username, role = %user.role, "user created");
    Ok((StatusCode::CREATED, Json(user)))
}

/// Distinguishes an absent field (`None`) from an explicit `null` (`Some(None)`).
fn double_option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchUser {
    #[serde(default, deserialize_with = "double_option")]
    pub display_name: Option<Option<String>>,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub password: Option<String>,
    /// `null` or empty clears it.
    #[serde(default, deserialize_with = "double_option")]
    pub email: Option<Option<String>>,
}

/// `PATCH /api/users/{id}`: role, display name, e-mail, disabled flag, password. A new
/// password or disabling signs the user out everywhere. The last enabled admin
/// cannot be demoted or disabled (409).
pub async fn update(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<PatchUser>,
) -> Result<Json<User>, ApiError> {
    let hash = match req.password {
        Some(pw) => {
            auth::validate_password(&pw)?;
            Some(auth::hash_password_async(pw).await?)
        }
        None => None,
    };
    let proxies = !state.config.trusted_proxies.is_empty();
    let user = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let admins_before = crate::signin::admin_access(&tx, proxies)?;
        let update = UserUpdate {
            display_name: req.display_name.as_ref().map(Option::as_deref),
            role: req.role,
            disabled: req.disabled,
            password_hash: hash.as_deref(),
        };
        let mut user = users::update(&tx, id, &update)?;
        if let Some(email) = &req.email {
            user = users::set_email(&tx, id, email.as_deref())?;
        }
        if hash.is_some() || req.disabled == Some(true) {
            sessions::delete_for_user(&tx, id)?;
        }
        // Demoting or disabling must leave some admin a way to sign in.
        crate::signin::check_admin_access(&tx, proxies, admins_before)?;
        tx.commit()?;
        Ok(user)
    })
    .await?;
    tracing::info!(by = %admin.user.username, user = %user.username, "user updated");
    Ok(Json(user))
}

/// `DELETE /api/users/{id}`: removes the user with their sessions and tokens.
/// The last enabled admin cannot be deleted (409).
pub async fn delete(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let proxies = !state.config.trusted_proxies.is_empty();
    db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let admins_before = crate::signin::admin_access(&tx, proxies)?;
        users::delete(&tx, id)?;
        crate::signin::check_admin_access(&tx, proxies, admins_before)?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    tracing::info!(by = %admin.user.username, user_id = id, "user deleted");
    Ok(StatusCode::NO_CONTENT)
}
