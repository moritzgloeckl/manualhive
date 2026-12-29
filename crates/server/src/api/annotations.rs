//! Pinned pages and page notes. Readers may read; editors (and admins) may
//! change. Note bodies are Markdown source, returned as stored: clients must
//! show them as text, never as HTML.
//!
//! * `GET  /api/devices/{id}/pins` — a device's pins in display order
//! * `POST /api/devices/{id}/pins` `{document_id, page_no, title}` — 201
//! * `PUT  /api/devices/{id}/pins/order` `{ids: [..]}` — every pin once
//! * `PATCH /api/pins/{id}` `{title?, page_no?}`, `DELETE /api/pins/{id}`
//! * `GET  /api/documents/{id}/pins` — pins of the document's pages
//! * `GET  /api/documents/{id}/notes?page=` — page notes
//! * `POST /api/documents/{id}/notes` `{page_no, body}` — 201
//! * `GET  /api/devices/{id}/notes` — device notes, oldest first
//! * `POST /api/devices/{id}/notes` `{body}` — 201
//! * `PUT  /api/notes/{id}` `{body}`, `DELETE /api/notes/{id}` (page and
//!   device notes)

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_db::notes::{self, Note, NoteInput};
use manualhive_db::pins::{self, Pin, PinInput, PinUpdate};
use manualhive_db::{devices, documents};
use serde::Deserialize;

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

// -------------------------------------------------------------------- pins --

pub async fn device_pins(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Pin>>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            let hidden = crate::lan::hidden_for(conn, &current)?;
            let mut list = pins::for_device(conn, id)?;
            list.retain(|p| !hidden.contains(&p.document_id));
            Ok(list)
        })
        .await?,
    ))
}

pub async fn create_pin(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<PinInput>,
) -> Result<(StatusCode, Json<Pin>), ApiError> {
    let uid = user.user.id;
    let pin = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(pins::create(tx, id, &input, Some(uid))?))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(pin)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    pub ids: Vec<i64>,
}

pub async fn reorder_pins(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(order): ApiJson<Order>,
) -> Result<Json<Vec<Pin>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(pins::reorder(tx, id, &order.ids)?))
        })
        .await?,
    ))
}

pub async fn update_pin(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(u): ApiJson<PinUpdate>,
) -> Result<Json<Pin>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(pins::update(tx, id, &u)?))
        })
        .await?,
    ))
}

pub async fn delete_pin(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(pins::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn document_pins(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Pin>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            documents::get(conn, id)?;
            Ok(pins::for_document(conn, id)?)
        })
        .await?,
    ))
}

// ------------------------------------------------------------------- notes --

#[derive(Debug, Deserialize)]
pub struct NotesQuery {
    pub page: Option<i64>,
}

pub async fn document_notes(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    query: Result<Query<NotesQuery>, QueryRejection>,
) -> Result<Json<Vec<Note>>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    Ok(Json(
        db(&state, move |conn| {
            documents::get(conn, id)?;
            Ok(notes::for_document(conn, id, q.page)?)
        })
        .await?,
    ))
}

pub async fn create_note(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<NoteInput>,
) -> Result<(StatusCode, Json<Note>), ApiError> {
    let uid = user.user.id;
    let note = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(notes::create(tx, id, &input, Some(uid))?))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(note)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteBody {
    pub body: String,
}

pub async fn device_notes(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Note>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            Ok(notes::for_device(conn, id)?)
        })
        .await?,
    ))
}

pub async fn create_device_note(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(b): ApiJson<NoteBody>,
) -> Result<(StatusCode, Json<Note>), ApiError> {
    let uid = user.user.id;
    let note = db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(notes::create_for_device(tx, id, &b.body, Some(uid))?)
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(note)))
}

pub async fn update_note(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(b): ApiJson<NoteBody>,
) -> Result<Json<Note>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(notes::update(tx, id, &b.body)?))
        })
        .await?,
    ))
}

pub async fn delete_note(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(notes::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}
