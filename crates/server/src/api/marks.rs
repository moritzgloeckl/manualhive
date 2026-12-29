//! Annotations: highlights and sticky notes on document pages.
//!
//! * `GET  /api/documents/{id}/annotations?page=` — what the caller may
//!   see, and whether they may add (`can_create`); without `page` the
//!   whole document, at most `MAX_DOCUMENT_LIST` (500)
//! * `POST /api/documents/{id}/annotations` — a highlight
//!   `{kind: "highlight", page_no, from, to, quote?, body?, private?}` or a
//!   sticky note `{kind: "note", page_no, x, y, body, private?}` — 201
//! * `PATCH /api/annotations/{id}` `{body?, private?}`,
//!   `DELETE /api/annotations/{id}`
//! * `GET  /api/devices/{id}/annotations` — across a device's documents
//!
//! Who: an annotation belongs to its document's space. Readers of the
//! space see the household's annotations; adding, changing and deleting
//! takes an editor there (else 403 `space_read_only`), and others' private
//! annotations do not exist for anyone but their author (404), admins
//! included. Only the author may make an annotation private or household.
//! Not for the home-network guest, share links, technician passes, MCP or
//! AI (choice: annotations are the household's own working notes).
//! Note texts are plain text, returned as stored: clients show them as
//! text, never as HTML.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_core::domain::Role;
use manualhive_db::annotations::{
    self, Annotation, AnnotationUpdate, DeviceAnnotation, NewAnnotation,
};
use manualhive_db::rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{CurrentUser, EditorUser, ReaderUser};

/// An annotation as the caller sees it.
#[derive(Debug, Serialize)]
pub struct View {
    #[serde(flatten)]
    pub annotation: Annotation,
    /// The caller wrote it.
    pub mine: bool,
    /// The caller may change and delete it.
    pub can_edit: bool,
}

#[derive(Debug, Serialize)]
pub struct PageList {
    /// Whether the caller may add annotations to this document.
    pub can_create: bool,
    pub annotations: Vec<View>,
}

#[derive(Debug, Serialize)]
pub struct DeviceView {
    #[serde(flatten)]
    pub annotation: View,
    pub document_title: String,
    /// The document's page count now (an approximate annotation may sit on
    /// a page that no longer exists).
    pub document_pages: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    pub page: Option<i64>,
}

/// Whether `current` may add or change household annotations in `space`.
fn may_write(current: &CurrentUser, space: i64) -> bool {
    current.user.role.allows(Role::Editor) && current.spaces.can_write(space)
}

fn view(current: &CurrentUser, space: i64, a: Annotation) -> View {
    let mine = a.author_id == Some(current.user.id);
    View {
        can_edit: may_write(current, space) && (mine || !a.private),
        mine,
        annotation: a,
    }
}

fn document_space(conn: &Connection, document: i64) -> Result<i64, ApiError> {
    manualhive_db::spaces::of_document(conn, document)?
        .ok_or_else(|| ApiError::not_found("document not found"))
}

/// The annotation `id` with its space, when `current` may see it: 404
/// for another's private one and outside the caller's spaces.
fn visible(
    conn: &Connection,
    current: &CurrentUser,
    id: i64,
) -> Result<(Annotation, i64), ApiError> {
    let hidden = || ApiError::not_found("annotation not found");
    let a = annotations::get(conn, id).map_err(|_| hidden())?;
    if !a.visible_to(current.user.id) {
        return Err(hidden());
    }
    let space = document_space(conn, a.document_id)?;
    if !current.spaces.can_read(space) {
        return Err(hidden());
    }
    Ok((a, space))
}

pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Json<PageList>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            manualhive_db::documents::get(conn, id)?;
            let space = document_space(conn, id)?;
            current.spaces.check_read(space)?;
            let list = annotations::for_page(conn, id, q.page, current.user.id)?;
            Ok(PageList {
                can_create: may_write(&current, space),
                annotations: list.into_iter().map(|a| view(&current, space, a)).collect(),
            })
        })
        .await?,
    ))
}

pub async fn create(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<NewAnnotation>,
) -> Result<(StatusCode, Json<View>), ApiError> {
    let current = user.0;
    let created = db(&state, move |conn| {
        write_tx(conn, |tx| {
            manualhive_db::documents::get(tx, id)?;
            let space = document_space(tx, id)?;
            current.spaces.check_write(space)?;
            let a = annotations::create(tx, id, &input, current.user.id)?;
            Ok(view(&current, space, a))
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(change): ApiJson<AnnotationUpdate>,
) -> Result<Json<View>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                let (a, space) = visible(tx, &current, id)?;
                current.spaces.check_write(space)?;
                if change.private.is_some_and(|p| p != a.private)
                    && a.author_id != Some(current.user.id)
                {
                    return Err(ApiError::forbidden_code(
                        "not_author",
                        "only the person who added it can change who sees it",
                    ));
                }
                let a = annotations::update(tx, id, &change, current.user.id)?;
                Ok(view(&current, space, a))
            })
        })
        .await?,
    ))
}

pub async fn delete(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let current = user.0;
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            let (_, space) = visible(tx, &current, id)?;
            current.spaces.check_write(space)?;
            Ok(annotations::delete(tx, id)?)
        })
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn device_list(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<DeviceView>>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            let device = manualhive_db::devices::get(conn, id)?;
            current.spaces.check_read(device.space_id)?;
            let list: Vec<DeviceAnnotation> = annotations::for_device(conn, id, current.user.id)?;
            Ok(list
                .into_iter()
                .map(|d| DeviceView {
                    annotation: view(&current, device.space_id, d.annotation),
                    document_title: d.document_title,
                    document_pages: d.document_pages,
                })
                .collect())
        })
        .await?,
    ))
}
