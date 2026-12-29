//! Consumables & spare parts per device and the household shopping list.
//! Readers read; editors change, check items off and clear the
//! list.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::consumables::{self, Consumable, ConsumableInput, Shopping, ShoppingGroup};
use manualhive_db::devices;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

/// `GET /api/devices/{id}/consumables`
pub async fn list(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Consumable>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            Ok(consumables::for_device(conn, id)?)
        })
        .await?,
    ))
}

/// `POST /api/devices/{id}/consumables` `{name, part_number?, quantity?,
/// shop_url?, last_replaced?, interval_days?}`: 201.
pub async fn create(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<ConsumableInput>,
) -> Result<(StatusCode, Json<Consumable>), ApiError> {
    let c = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(consumables::create(tx, id, &req)?))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(c)))
}

/// `PUT /api/consumables/{id}`: replaces the fields (the shopping-list
/// state stays).
pub async fn update(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<ConsumableInput>,
) -> Result<Json<Consumable>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(consumables::update(tx, id, &req)?))
        })
        .await?,
    ))
}

/// `DELETE /api/consumables/{id}` (204).
pub async fn delete(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(consumables::delete(tx, id)?))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShoppingRequest {
    /// `needed`, `bought` or `null` (off the list).
    state: Option<Shopping>,
}

/// `PUT /api/consumables/{id}/shopping` `{state: "needed" | "bought" |
/// null}`: puts it on the shopping list, checks it off, or takes it off.
pub async fn set_shopping(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<ShoppingRequest>,
) -> Result<Json<Consumable>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(consumables::set_shopping(tx, id, req.state)?))
        })
        .await?,
    ))
}

#[derive(Debug, Serialize)]
pub struct ShoppingList {
    /// Items marked needed or bought, grouped by device.
    pub groups: Vec<ShoppingGroup>,
}

/// `GET /api/shopping-list`
pub async fn shopping_list(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<ShoppingList>, ApiError> {
    let view = user.spaces.view();
    Ok(Json(ShoppingList {
        groups: db(&state, move |conn| {
            let visible = crate::spaces::device_ids(conn, &view)?;
            let mut groups = consumables::shopping_list(conn)?;
            groups.retain(|g| visible.contains(&g.device_id));
            Ok(groups)
        })
        .await?,
    }))
}

#[derive(Debug, Serialize)]
pub struct Cleared {
    pub cleared: usize,
}

/// `POST /api/shopping-list/clear`: takes the checked-off items off the
/// list.
pub async fn clear(
    user: EditorUser,
    State(state): State<AppState>,
) -> Result<Json<Cleared>, ApiError> {
    // Only in the shown spaces the caller may edit.
    let spaces: Vec<i64> = user
        .spaces
        .view()
        .into_iter()
        .filter(|s| user.spaces.can_write(*s))
        .collect();
    let cleared = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(consumables::clear_bought_in(tx, &spaces)?))
    })
    .await?;
    Ok(Json(Cleared { cleared }))
}
