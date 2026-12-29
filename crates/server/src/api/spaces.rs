//! Spaces and per-space membership: the caller's own spaces for
//! the switcher, and the admin's management of spaces and members.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_core::domain::Role;
use manualhive_db::spaces::{self, Contents, Membership, Space};
use manualhive_db::users;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{AdminUser, EditorUser, ReaderUser};

/// One space as the caller sees it.
#[derive(Debug, Clone, Serialize)]
pub struct SpaceView {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub sort: i64,
    /// The caller's role there: `editor` or `reader`.
    pub role: Role,
    /// What the space holds (admins only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contents: Option<Contents>,
    /// How many users are members (admins only; admins see every space
    /// without being members).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<usize>,
}

/// The spaces of `access`, with names, in space order.
pub fn views(
    conn: &manualhive_db::rusqlite::Connection,
    access: &crate::spaces::SpaceAccess,
    admin: bool,
) -> Result<Vec<SpaceView>, ApiError> {
    let mut out = Vec::new();
    for s in spaces::list(conn)? {
        let Some(role) = access.role_in(s.id) else {
            continue;
        };
        let (contents, members) = if admin {
            (
                Some(spaces::contents(conn, s.id)?),
                Some(spaces::members(conn, s.id)?.len()),
            )
        } else {
            (None, None)
        };
        out.push(SpaceView {
            id: s.id,
            name: s.name,
            slug: s.slug,
            sort: s.sort,
            role,
            contents,
            members,
        });
    }
    Ok(out)
}

/// `GET /api/spaces`: the caller's spaces (admins: every space, with what
/// it holds).
pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<SpaceView>>, ApiError> {
    let access = user.spaces.clone();
    let admin = user.user.role == Role::Admin && user.via != crate::auth::AuthVia::Lan;
    Ok(Json(
        db(&state, move |conn| views(conn, &access, admin)).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceInput {
    pub name: String,
}

/// `POST /api/spaces` (admins).
pub async fn create(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<SpaceInput>,
) -> Result<(StatusCode, Json<Space>), ApiError> {
    let space = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(spaces::create(tx, &req.name)?))
    })
    .await?;
    tracing::info!(by = %admin.user.username, space = %space.name, "space created");
    Ok((StatusCode::CREATED, Json(space)))
}

/// `PATCH /api/spaces/{id}` (admins): rename.
pub async fn rename(
    _: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<SpaceInput>,
) -> Result<Json<Space>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(spaces::rename(tx, id, &req.name)?))
        })
        .await?,
    ))
}

/// `DELETE /api/spaces/{id}` (admins): only an empty space, never the
/// last one (409 `space_not_empty` / `last_space`).
pub async fn delete(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            spaces::get(tx, id)?;
            let c = spaces::contents(tx, id)?;
            if !c.is_empty() {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "space_not_empty",
                    format!(
                        "This space still holds {} devices, {} locations, {} documents, {} \
                         house essentials, {} labels and {} nameplate photos. Move or delete \
                         them first.",
                        c.devices, c.locations, c.documents, c.essentials, c.labels, c.nameplates
                    ),
                ));
            }
            if spaces::list(tx)?.len() <= 1 {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "last_space",
                    "The last space cannot be deleted.",
                ));
            }
            Ok(spaces::delete(tx, id)?)
        })
    })
    .await?;
    tracing::info!(by = %admin.user.username, space = id, "space deleted");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderInput {
    pub ids: Vec<i64>,
}

/// `PUT /api/spaces/order` (admins): every space's id in the new order.
pub async fn reorder(
    _: AdminUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<OrderInput>,
) -> Result<Json<Vec<Space>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(spaces::reorder(tx, &req.ids)?))
        })
        .await?,
    ))
}

/// A user's memberships.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Memberships {
    pub spaces: Vec<Membership>,
}

/// `GET /api/users/{id}/spaces` (admins).
pub async fn user_spaces(
    _: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Memberships>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            users::get(conn, id)?;
            Ok(Memberships {
                spaces: spaces::memberships(conn, id)?,
            })
        })
        .await?,
    ))
}

/// `PUT /api/users/{id}/spaces` (admins): replaces the memberships.
pub async fn set_user_spaces(
    admin: AdminUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<Memberships>,
) -> Result<Json<Memberships>, ApiError> {
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            users::get(tx, id)?;
            check_unique(&req.spaces)?;
            spaces::set_memberships(tx, id, &req.spaces)?;
            Ok(Memberships {
                spaces: spaces::memberships(tx, id)?,
            })
        })
    })
    .await?;
    tracing::info!(by = %admin.user.username, user = id, spaces = out.spaces.len(), "space memberships set");
    Ok(Json(out))
}

/// 400 when a space is listed twice.
pub fn check_unique(spaces: &[Membership]) -> Result<(), ApiError> {
    let mut ids: Vec<i64> = spaces.iter().map(|m| m.space_id).collect();
    ids.sort_unstable();
    let n = ids.len();
    ids.dedup();
    if ids.len() == n {
        Ok(())
    } else {
        Err(ApiError::bad_request("a space is listed twice"))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveInput {
    pub space_id: i64,
    /// A location in the target space (else the device has none there).
    #[serde(default)]
    pub location_id: Option<i64>,
}

/// `POST /api/devices/{id}/space`: moves a device with its documents,
/// stickers and search entries to another space. The caller must be an
/// editor of both spaces (the route guard checks the device's).
pub async fn move_device(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<MoveInput>,
) -> Result<Json<manualhive_db::spaces::Moved>, ApiError> {
    user.spaces.check_write(req.space_id)?;
    let access = user.spaces.clone();
    let moved = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let from = manualhive_db::devices::get(tx, id)?.space_id;
            access.check_write(from)?;
            Ok(spaces::move_device(tx, id, req.space_id, req.location_id)?)
        })
    })
    .await?;
    state.search.notify();
    tracing::info!(by = %user.user.username, device = id, space = req.space_id, "device moved");
    Ok(Json(moved))
}
