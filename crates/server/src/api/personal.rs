//! Per-user favorites and recents. Personal state, not library content: every
//! signed-in user (readers included) manages their own.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_db::favorites::{self, Favorite, MAX_RECENTS, Recent, Target};
use serde::Deserialize;

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::CurrentUser;

pub async fn list_favorites(
    user: CurrentUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Favorite>>, ApiError> {
    let uid = user.user.id;
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| {
            let (devs, docs) = visible(conn, &view)?;
            let mut out = favorites::list_favorites(conn, uid)?;
            out.retain(|f| crate::spaces::target_visible(f.device_id, f.document_id, &devs, &docs));
            Ok(out)
        })
        .await?,
    ))
}

/// `POST /api/favorites` `{"device_id": n}` or `{"document_id": n}` (idempotent).
pub async fn add_favorite(
    user: CurrentUser,
    State(state): State<AppState>,
    ApiJson(t): ApiJson<Target>,
) -> Result<(StatusCode, Json<Favorite>), ApiError> {
    let uid = user.user.id;
    let readable = user.spaces.readable();
    let f = db(&state, move |conn| {
        let (devs, docs) = visible(conn, &readable)?;
        not_found_unless(&t, &devs, &docs)?;
        Ok(favorites::add_favorite(conn, uid, &t)?)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(f)))
}

pub async fn remove_favorite(
    user: CurrentUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let uid = user.user.id;
    db(&state, move |conn| {
        Ok(favorites::remove_favorite(conn, uid, id)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct RecentsQuery {
    pub limit: Option<i64>,
}

pub async fn list_recents(
    user: CurrentUser,
    State(state): State<AppState>,
    query: Result<Query<RecentsQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<Recent>>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let uid = user.user.id;
    let limit = q.limit.unwrap_or(20).clamp(1, MAX_RECENTS);
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| {
            let (devs, docs) = visible(conn, &view)?;
            let mut out = favorites::list_recents(conn, uid, MAX_RECENTS)?;
            out.retain(|r| crate::spaces::target_visible(r.device_id, r.document_id, &devs, &docs));
            out.truncate(usize::try_from(limit).unwrap_or(0));
            Ok(out)
        })
        .await?,
    ))
}

/// `POST /api/recents` `{"device_id"?, "document_id"?, "page_no"?}`: records a visit.
pub async fn record_recent(
    user: CurrentUser,
    State(state): State<AppState>,
    ApiJson(t): ApiJson<Target>,
) -> Result<Json<Recent>, ApiError> {
    let uid = user.user.id;
    let readable = user.spaces.readable();
    Ok(Json(
        db(&state, move |conn| {
            let (devs, docs) = visible(conn, &readable)?;
            not_found_unless(&t, &devs, &docs)?;
            Ok(favorites::record_recent(conn, uid, &t)?)
        })
        .await?,
    ))
}

type Ids = std::collections::HashSet<i64>;

/// The devices and documents of `spaces`.
fn visible(
    conn: &manualhive_db::rusqlite::Connection,
    spaces: &[i64],
) -> Result<(Ids, Ids), ApiError> {
    Ok((
        crate::spaces::device_ids(conn, spaces)?,
        crate::spaces::document_ids(conn, spaces)?,
    ))
}

/// 404 for a device or document of a space the caller cannot see.
fn not_found_unless(t: &Target, devs: &Ids, docs: &Ids) -> Result<(), ApiError> {
    if t.device_id.is_some_and(|d| !devs.contains(&d)) {
        return Err(ApiError::not_found("device not found"));
    }
    if t.document_id.is_some_and(|d| !docs.contains(&d)) {
        return Err(ApiError::not_found("document not found"));
    }
    Ok(())
}
