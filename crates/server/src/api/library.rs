//! Locations, devices (facts), brands, device ↔ document links and house
//! essentials. Readers may read; editors (and admins) may change.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_db::brands::{self, Brand};
use manualhive_db::devices::{self, Device, DeviceInput};
use manualhive_db::documents::{self, Document};
use manualhive_db::essentials::{self, Essential, EssentialInput};
use manualhive_db::locations::{self, Location};
use manualhive_db::rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

// --------------------------------------------------------------- locations --

pub async fn list_locations(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Location>>, ApiError> {
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| Ok(locations::list_in(conn, &view)?)).await?,
    ))
}

pub async fn get_location(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Location>, ApiError> {
    Ok(Json(
        db(&state, move |conn| Ok(locations::get(conn, id)?)).await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocationInput {
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<i64>,
    #[serde(default)]
    pub sort: i64,
    /// The space of a new location (default: the one shown, else the
    /// first the caller may edit); ignored on update.
    #[serde(default)]
    pub space_id: Option<i64>,
}

pub async fn create_location(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<LocationInput>,
) -> Result<(StatusCode, Json<Location>), ApiError> {
    let space = user.spaces.write_space(req.space_id)?;
    let loc = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let l = locations::create(tx, space, req.parent_id, &req.name)?;
            if req.sort != 0 {
                return Ok(locations::update(tx, l.id, l.parent_id, &l.name, req.sort)?);
            }
            Ok(l)
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(loc)))
}

/// `PUT /api/locations/{id}`: rename, move (parent) and reorder.
pub async fn update_location(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<LocationInput>,
) -> Result<Json<Location>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                Ok(locations::update(
                    tx,
                    id,
                    req.parent_id,
                    &req.name,
                    req.sort,
                )?)
            })
        })
        .await?,
    ))
}

/// Child locations and devices move up to the top level.
pub async fn delete_location(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(locations::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------ brands --

/// `GET /api/brands`: admins see every brand; others the brands of the
/// devices in their spaces (a brand only one space uses would tell
/// that someone there has such a device), plus the brands no device uses
/// (they tell nothing, and a single-space install lists every brand).
pub async fn list_brands(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Brand>>, ApiError> {
    let admin =
        user.user.role == manualhive_core::Role::Admin && user.via != crate::auth::AuthVia::Lan;
    let access = user.spaces.clone();
    Ok(Json(
        db(&state, move |conn| {
            let mut all = brands::list(conn)?;
            if !admin {
                // Brands some device outside the caller's spaces uses and
                // none inside them does.
                let mut stmt = conn.prepare(&format!(
                    "SELECT DISTINCT brand_id FROM devices
                      WHERE brand_id IS NOT NULL AND NOT ({readable})
                     EXCEPT
                     SELECT brand_id FROM devices
                      WHERE brand_id IS NOT NULL AND {readable}",
                    readable = access.readable_sql("space_id")
                ))?;
                let elsewhere: std::collections::HashSet<i64> = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                all.retain(|b| !elsewhere.contains(&b.id));
            }
            Ok(all)
        })
        .await?,
    ))
}

// ----------------------------------------------------------------- devices --

#[derive(Debug, Deserialize)]
pub struct DeviceListQuery {
    pub location_id: Option<i64>,
}

pub async fn list_devices(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<DeviceListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<Device>>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| {
            Ok(devices::list_in(conn, &view, q.location_id)?)
        })
        .await?,
    ))
}

/// Device facts as sent by clients: [`DeviceInput`] plus an optional brand
/// *name*, resolved (or created) when `brand_id` is not given.
#[derive(Debug, Deserialize)]
pub struct DeviceRequest {
    #[serde(flatten)]
    pub input: DeviceInput,
    #[serde(default)]
    pub brand: Option<String>,
    /// The space of a new device (default: the one shown, else the first
    /// the caller may edit). On update it must stay the same: moving is
    /// `POST /api/devices/{id}/space`.
    #[serde(default)]
    pub space_id: Option<i64>,
}

fn resolve_brand(conn: &Connection, req: DeviceRequest) -> Result<DeviceInput, ApiError> {
    let mut input = req.input;
    if input.brand_id.is_none()
        && let Some(name) = req.brand.as_deref().filter(|b| !b.trim().is_empty())
    {
        input.brand_id = Some(brands::get_or_create(conn, name)?.id);
    }
    Ok(input)
}

#[derive(Debug, Serialize)]
pub struct DeviceDetail {
    #[serde(flatten)]
    pub device: Device,
    pub brand: Option<String>,
    pub documents: Vec<Document>,
    /// Pinned pages in display order.
    pub pins: Vec<manualhive_db::pins::Pin>,
}

fn detail(conn: &Connection, device: Device) -> Result<DeviceDetail, ApiError> {
    let brand = match device.brand_id {
        Some(b) => Some(brands::get(conn, b)?.name),
        None => None,
    };
    Ok(DeviceDetail {
        documents: documents::for_device(conn, device.id)?,
        pins: manualhive_db::pins::for_device(conn, device.id)?,
        brand,
        device,
    })
}

pub async fn create_device(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<DeviceRequest>,
) -> Result<(StatusCode, Json<DeviceDetail>), ApiError> {
    let space = user.spaces.write_space(req.space_id)?;
    let d = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let input = resolve_brand(tx, req)?;
            let d = devices::create(tx, space, &input)?;
            detail(tx, d)
        })
    })
    .await?;
    Ok((StatusCode::CREATED, Json(d)))
}

pub async fn get_device(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DeviceDetail>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            let d = devices::get(conn, id)?;
            let hidden = crate::lan::hidden_for(conn, &current)?;
            let mut out = detail(conn, d)?;
            out.documents.retain(|doc| !hidden.contains(&doc.id));
            out.pins.retain(|p| !hidden.contains(&p.document_id));
            Ok(out)
        })
        .await?,
    ))
}

/// `PUT /api/devices/{id}`: replaces all facts.
pub async fn update_device(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<DeviceRequest>,
) -> Result<Json<DeviceDetail>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                if let Some(space) = req.space_id
                    && devices::get(tx, id)?.space_id != space
                {
                    return Err(ApiError::bad_request(
                        "to move a device to another space, use POST /api/devices/{id}/space",
                    ));
                }
                let input = resolve_brand(tx, req)?;
                let d = devices::update(tx, id, &input)?;
                detail(tx, d)
            })
        })
        .await?,
    ))
}

/// Linked documents stay (and return to the Inbox when unlinked everywhere).
pub async fn delete_device(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    // The device photo goes with the device unless a document is the same file.
    // So do its receipts and warranty cards.
    let guard = state.store_lock.lock().await;
    let files = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let mut files: Vec<String> = devices::get(tx, id)?.photo_sha256.into_iter().collect();
            files.extend(
                manualhive_db::warranty::attachments(tx, id)?
                    .into_iter()
                    .map(|a| a.sha256),
            );
            devices::delete(tx, id)?;
            Ok(files)
        })
    })
    .await?;
    for sha in files {
        super::photos::remove_if_unused(&state, Some(sha)).await;
    }
    drop(guard);
    state.search.notify();
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- links --

pub async fn device_documents(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Document>>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            let hidden = crate::lan::hidden_for(conn, &current)?;
            let mut docs = documents::for_device(conn, id)?;
            docs.retain(|d| !hidden.contains(&d.id));
            Ok(docs)
        })
        .await?,
    ))
}

/// `PUT /api/devices/{id}/documents/{doc}`: links (idempotent). An Inbox
/// document of another space moves to the device's space; the route guard
/// has checked that the caller edits both.
pub async fn link(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath((device, doc)): ApiPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let access = user.spaces.clone();
    db(&state, move |conn| {
        write_tx(conn, |tx| {
            crate::spaces::link_document(tx, Some(&access), device, doc)
        })
    })
    .await?;
    state.search.notify();
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/devices/{id}/documents/{doc}`: 404 when not linked.
pub async fn unlink(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath((device, doc)): ApiPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let existed = db(&state, move |conn| {
        Ok(documents::unlink(conn, device, doc)?)
    })
    .await?;
    if existed {
        state.search.notify();
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(
            "the document is not linked to this device",
        ))
    }
}

// -------------------------------------------------------- house essentials --

/// An essential as `hidden` allows: a reference to a hidden document (a
/// receipt or warranty paper, for the home network) is dropped, the note
/// itself stays.
fn essential_for(mut e: Essential, hidden: &std::collections::HashSet<i64>) -> Essential {
    if e.document_id.is_some_and(|d| hidden.contains(&d)) {
        e.document_id = None;
        e.page_no = None;
    }
    e
}

pub async fn list_essentials(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Essential>>, ApiError> {
    let current = user.0;
    let view = current.spaces.view();
    Ok(Json(
        db(&state, move |conn| {
            let hidden = crate::lan::hidden_for(conn, &current)?;
            Ok(essentials::list_in(conn, &view)?
                .into_iter()
                .map(|e| essential_for(e, &hidden))
                .collect())
        })
        .await?,
    ))
}

pub async fn get_essential(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Essential>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            let hidden = crate::lan::hidden_for(conn, &current)?;
            Ok(essential_for(essentials::get(conn, id)?, &hidden))
        })
        .await?,
    ))
}

pub async fn create_essential(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<EssentialInput>,
) -> Result<(StatusCode, Json<Essential>), ApiError> {
    let space = user.spaces.write_space(req.space_id)?;
    let e = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(essentials::create(tx, space, &req)?))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(e)))
}

pub async fn update_essential(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<EssentialInput>,
) -> Result<Json<Essential>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(essentials::update(tx, id, &req)?))
        })
        .await?,
    ))
}

pub async fn delete_essential(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| Ok(essentials::delete(conn, id)?)).await?;
    Ok(StatusCode::NO_CONTENT)
}
