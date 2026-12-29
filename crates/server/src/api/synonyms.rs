//! Household synonym groups.
//!
//! * `GET /api/synonyms` — every group (signed-in users).
//! * `POST /api/synonyms` `{terms: [...]}` — add a group (editors), 201.
//! * `PUT /api/synonyms/{id}` `{terms: [...]}` — replace a group's terms.
//! * `DELETE /api/synonyms/{id}` — delete a group (built-in ones too), 204.
//!
//! A group has 2–20 terms of 1–64 characters; terms shaped like an error
//! code or model number are refused (codes never expand). Search picks up
//! changes with the next query.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::synonyms::{self, SynonymGroup, SynonymInput};

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

pub async fn list(
    _: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<SynonymGroup>>, ApiError> {
    Ok(Json(db(&state, |conn| Ok(synonyms::list(conn)?)).await?))
}

pub async fn create(
    _: EditorUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SynonymInput>,
) -> Result<(StatusCode, Json<SynonymGroup>), ApiError> {
    let g = db(&state, move |conn| Ok(synonyms::create(conn, &input)?)).await?;
    Ok((StatusCode::CREATED, Json(g)))
}

pub async fn update(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<SynonymInput>,
) -> Result<Json<SynonymGroup>, ApiError> {
    Ok(Json(
        db(&state, move |conn| Ok(synonyms::update(conn, id, &input)?)).await?,
    ))
}

pub async fn delete(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(synonyms::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}
