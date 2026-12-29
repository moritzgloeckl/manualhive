//! Nameplate photos → devices.
//!
//! `POST /api/nameplates` takes one or many photos (gallery import, at most
//! [`MAX_FILES`] per request). Each photo is decoded, turned upright and
//! re-encoded without metadata (no GPS, camera or time: see
//! `manualhive_ingest::nameplate::normalize_photo`) on a bounded blocking
//! pool, stored in the content store and becomes a *draft*; its OCR runs as
//! a `nameplate` job on the ingest workers (never on a request thread).
//! Drafts live in SQLite, so they survive restarts.
//!
//! The review list (`GET /api/nameplates`) shows each draft with the
//! existing devices it matches (same model after `normalize_model`, same
//! brand when both have one). A draft is then accepted (a new device),
//! merged into an existing device, or discarded. Accepting and merging keep
//! the photo as the device's `nameplate` attachment.

use axum::Json;
use axum::body::Body;
use axum::extract::multipart::{Field, MultipartError};
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_core::Role;
use manualhive_core::store::{clean_filename, path_for};
use manualhive_db::devices::{self, Device, DeviceInput};
use manualhive_db::nameplates::{self, Draft, DraftFields, NewDraft};
use manualhive_db::rusqlite::Connection;
use manualhive_db::warranty::{self, Attachment, AttachmentKind, NewAttachment};
use manualhive_db::{DbError, ai_suggest, brands};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::ai::smart;
use crate::auth::{EditorUser, ReaderUser};
use crate::store::{self, Upload};

/// Most photos per request (the gallery import sends larger selections in
/// several requests).
pub const MAX_FILES: usize = 50;
/// Largest photo accepted (bytes).
pub const MAX_PHOTO_BYTES: usize = 25 * 1024 * 1024;
/// Custom field a production date read from the plate is saved under.
pub const PRODUCTION_DATE_FIELD: &str = "Production date";

/// An existing device a draft may belong to.
#[derive(Debug, Serialize)]
pub struct Match {
    pub id: i64,
    pub name: String,
    pub brand: Option<String>,
    pub model: Option<String>,
}

/// A draft as the review list shows it.
#[derive(Debug, Serialize)]
pub struct DraftView {
    #[serde(flatten)]
    pub draft: Draft,
    /// Existing devices with the same model (and brand).
    pub matches: Vec<Match>,
    /// What the AI read on the plate (`smart_import`), labelled as
    /// such: editors only, while the feature is on. A field is offered
    /// only where the draft is empty; nothing is applied by itself.
    pub ai: Option<crate::ai::smart::AiImportView>,
}

#[derive(Debug, Serialize)]
pub struct DraftList {
    pub drafts: Vec<DraftView>,
    /// Whether tesseract is installed (without it drafts are filled by hand).
    pub ocr_available: bool,
}

fn view(conn: &Connection, draft: Draft, editor: bool) -> Result<DraftView, ApiError> {
    let found = nameplates::matching_devices(
        conn,
        draft.space_id,
        draft.brand.as_deref(),
        draft.model.as_deref(),
    )?;
    let mut matches = Vec::with_capacity(found.len());
    for d in found {
        let brand = match d.brand_id {
            Some(b) => Some(brands::get(conn, b)?.name),
            None => None,
        };
        matches.push(Match {
            id: d.id,
            name: d.name,
            brand,
            model: d.model,
        });
    }
    let ai = if editor && smart::shown(conn)? {
        ai_suggest::import_for(conn, ai_suggest::Target::Nameplate(draft.id))?.map(|a| {
            smart::view(
                &a,
                [
                    draft.brand.as_deref(),
                    draft.model.as_deref(),
                    draft.serial.as_deref(),
                    draft.device_type.as_deref(),
                    None,
                ],
            )
        })
    } else {
        None
    };
    Ok(DraftView { draft, matches, ai })
}

fn ocr_available() -> bool {
    manualhive_ingest::ocr::tesseract().is_some()
}

/// `GET /api/nameplates`: drafts waiting for review, oldest first.
pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<DraftList>, ApiError> {
    let editor = user.user.role.allows(Role::Editor);
    let view_spaces = user.spaces.view();
    let drafts = db(&state, move |conn| {
        nameplates::list_in(conn, &view_spaces)?
            .into_iter()
            .map(|d| view(conn, d, editor))
            .collect::<Result<Vec<_>, _>>()
    })
    .await?;
    Ok(Json(DraftList {
        drafts,
        ocr_available: ocr_available(),
    }))
}

/// `GET /api/nameplates/{id}`.
pub async fn get(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DraftView>, ApiError> {
    let editor = user.user.role.allows(Role::Editor);
    Ok(Json(
        db(&state, move |conn| {
            view(conn, nameplates::get(conn, id)?, editor)
        })
        .await?,
    ))
}

#[derive(Debug, Clone, Serialize)]
pub struct Rejected {
    pub filename: String,
    pub error: &'static str,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct Uploaded {
    pub drafts: Vec<DraftView>,
    pub rejected: Vec<Rejected>,
}

pub(crate) fn multipart_error(e: MultipartError) -> ApiError {
    let status = e.status();
    let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
        "payload_too_large"
    } else {
        "invalid"
    };
    ApiError::new(status, code, e.body_text())
}

/// Reads one file field into memory; `None` when it is over the size cap
/// (the rest of the field is skipped).
pub(crate) async fn read_field(field: &mut Field<'_>) -> Result<Option<Vec<u8>>, ApiError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        if bytes.len() + chunk.len() > MAX_PHOTO_BYTES {
            while field.chunk().await.map_err(multipart_error)?.is_some() {}
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// Re-encodes one photo (bounded concurrency), stores it and adds its
/// draft. Returns the draft and whether it is new.
async fn add_photo(
    state: &AppState,
    raw: Vec<u8>,
    filename: String,
    by: i64,
    space: i64,
    access: std::sync::Arc<crate::spaces::SpaceAccess>,
) -> Result<Result<(Draft, bool), Rejected>, ApiError> {
    let permit = state
        .photo_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(ApiError::internal)?;
    let normalized = tokio::task::spawn_blocking(move || {
        let r = manualhive_ingest::nameplate::normalize_photo(&raw);
        drop(permit);
        r
    })
    .await
    .map_err(ApiError::internal)?;
    let photo = match normalized {
        Ok(p) => p,
        Err(e) => {
            return Ok(Err(Rejected {
                filename,
                error: "unprocessable",
                message: e.to_string(),
            }));
        }
    };
    let mut up = Upload::new(&state.config.tmp_dir())
        .await
        .map_err(ApiError::internal)?;
    up.write(&photo.jpeg).await.map_err(ApiError::internal)?;
    drop(photo);
    let received = up.finish().await.map_err(ApiError::internal)?;
    let sha = received.sha256.clone();
    let size = i64::try_from(received.size).unwrap_or(i64::MAX);
    let guard = state.store_lock.lock().await;
    store::commit(&state.config.store_dir(), received)
        .await
        .map_err(ApiError::internal)?;
    let new_sha = sha.clone();
    let name = filename.clone();
    let saved = db(state, move |conn| {
        write_tx(conn, |tx| {
            let (draft, created) = nameplates::insert_or_get(
                tx,
                &NewDraft {
                    space_id: space,
                    sha256: &new_sha,
                    size,
                    filename: &filename,
                    created_by: Some(by),
                },
            )?;
            // The same photo waits in a space the caller cannot see: its
            // draft (text read from it, matches) is not shown. In
            // one it only reads, the draft could not be accepted: refused
            // too.
            if !created && !access.can_read(draft.space_id) {
                return Ok(Err("stored_elsewhere"));
            }
            if !created && !access.can_write(draft.space_id) {
                return Ok(Err("stored_read_only"));
            }
            Ok(Ok((draft, created)))
        })
    })
    .await;
    if saved.is_err() {
        super::photos::remove_if_unused(state, Some(sha)).await;
    }
    drop(guard);
    Ok(match saved? {
        Ok(v) => Ok(v),
        Err("stored_read_only") => Err(Rejected {
            filename: name,
            error: "stored_read_only",
            message: "this photo is already waiting in a space you can only read; you are read \
                      only there, so ask an editor of that space"
                .into(),
        }),
        Err(_) => Err(Rejected {
            filename: name,
            error: "stored_elsewhere",
            message: "this photo is already waiting in a space you cannot see; ask an admin".into(),
        }),
    })
}

/// `POST /api/nameplates` (multipart, one or more file fields; at most 50
/// photos, each JPEG, PNG or WebP of at most 25 MiB): one draft per photo
/// (the same photo again returns its draft). Unreadable files are listed
/// under `rejected`. 201 when a draft was created, 200 when all were known.
pub async fn upload(
    user: EditorUser,
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Uploaded>), ApiError> {
    let space = user.spaces.write_space(None)?;
    let mut form = Multipart::from_request(req, &state)
        .await
        .map_err(|e| ApiError::new(e.status(), "invalid", e.body_text()))?;
    let mut out = Uploaded {
        drafts: Vec::new(),
        rejected: Vec::new(),
    };
    let mut created_any = false;
    let mut files = 0usize;
    while let Some(mut field) = form.next_field().await.map_err(multipart_error)? {
        let Some(raw_name) = field.file_name().map(str::to_owned) else {
            continue;
        };
        files += 1;
        if files > MAX_FILES {
            return Err(ApiError::bad_request(format!(
                "at most {MAX_FILES} photos per request"
            )));
        }
        let filename = clean_filename(&raw_name, "nameplate");
        let Some(raw) = read_field(&mut field).await? else {
            out.rejected.push(Rejected {
                filename,
                error: "payload_too_large",
                message: "a nameplate photo can be at most 25 MiB".into(),
            });
            continue;
        };
        if raw.is_empty() {
            out.rejected.push(Rejected {
                filename,
                error: "empty",
                message: "the file is empty".into(),
            });
            continue;
        }
        match add_photo(
            &state,
            raw,
            filename,
            user.user.id,
            space,
            user.spaces.clone(),
        )
        .await?
        {
            Ok((draft, created)) => {
                created_any |= created;
                let v = db(&state, move |conn| view(conn, draft, true)).await?;
                out.drafts.push(v);
            }
            Err(r) => out.rejected.push(r),
        }
    }
    if out.drafts.is_empty() {
        return Err(match out.rejected.first() {
            None => ApiError::bad_request("no photos in the request (send multipart file fields)"),
            Some(r) if r.error == "stored_elsewhere" || r.error == "stored_read_only" => {
                ApiError::new(
                    StatusCode::CONFLICT,
                    r.error,
                    format!("{}: {}", r.filename, r.message),
                )
            }
            Some(r) if r.error == "payload_too_large" => ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!("{}: {}", r.filename, r.message),
            ),
            Some(r) => ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                format!("{}: {}", r.filename, r.message),
            ),
        });
    }
    state.ingest.notify();
    tracing::info!(
        by = %user.user.username,
        drafts = out.drafts.len(),
        rejected = out.rejected.len(),
        "nameplate photos added"
    );
    let status = if created_any {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(out)))
}

/// `PUT /api/nameplates/{id}`: replaces the draft's fields.
pub async fn update(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(fields): ApiJson<DraftFields>,
) -> Result<Json<DraftView>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            let d = write_tx(conn, |tx| Ok(nameplates::update(tx, id, &fields)?))?;
            view(conn, d, true)
        })
        .await?,
    ))
}

/// `POST /api/nameplates/{id}/retry`: reads the photo again.
pub async fn retry(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DraftView>, ApiError> {
    let v = db(&state, move |conn| {
        let d = write_tx(conn, |tx| Ok(nameplates::requeue(tx, id)?))?;
        view(conn, d, true)
    })
    .await?;
    state.ingest.notify();
    Ok(Json(v))
}

/// `DELETE /api/nameplates/{id}`: discards the draft and its photo (204).
pub async fn discard(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let guard = state.store_lock.lock().await;
    let d = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(nameplates::delete(tx, id)?))
    })
    .await?;
    super::photos::remove_if_unused(&state, Some(d.sha256)).await;
    drop(guard);
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/nameplates/{id}/photo`: the stored (re-encoded) photo.
pub async fn photo(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let d = db(&state, move |conn| Ok(nameplates::get(conn, id)?)).await?;
    let etag = format!("\"{}\"", d.sha256);
    let cache = (header::CACHE_CONTROL, "private, no-cache");
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)], [cache]).into_response());
    }
    let path = path_for(&state.config.store_dir(), &d.sha256)
        .ok_or_else(|| ApiError::internal("invalid photo hash"))?;
    let bytes = tokio::fs::read(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::not_found("the stored photo is missing")
        } else {
            ApiError::internal(e)
        }
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg".to_owned()),
            (header::ETAG, etag),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
        ],
        [cache],
        Body::from(bytes),
    )
        .into_response())
}

/// What accepting or merging a draft did.
#[derive(Debug, Serialize)]
pub struct Filed {
    pub device: Device,
    /// The nameplate photo, now a device attachment.
    pub attachment: Attachment,
    /// Whether a new device was created (accept) or an existing one used.
    pub created: bool,
}

/// `POST /api/nameplates/{id}/accept` body (`{}` for none): optional field changes (applied
/// before the device is made, like a `PUT`) and the device's location.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AcceptRequest {
    pub fields: Option<DraftFields>,
    pub location_id: Option<i64>,
}

fn opt(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Saves the draft's photo as a `nameplate` attachment of `device_id` and
/// deletes the draft (same transaction, so the photo is never unreferenced).
fn attach_and_drop(
    tx: &Connection,
    draft: &Draft,
    device_id: i64,
    by: i64,
) -> Result<Attachment, ApiError> {
    let filename = if draft.filename.to_ascii_lowercase().ends_with(".jpg")
        || draft.filename.to_ascii_lowercase().ends_with(".jpeg")
    {
        draft.filename.clone()
    } else {
        format!("{}.jpg", draft.filename)
    };
    let a = warranty::add_attachment(
        tx,
        &NewAttachment {
            device_id,
            kind: AttachmentKind::Nameplate,
            sha256: &draft.sha256,
            mime: "image/jpeg",
            filename: &filename,
            size: draft.size,
            created_by: Some(by),
        },
    )?;
    nameplates::delete(tx, draft.id)?;
    Ok(a)
}

/// `POST /api/nameplates/{id}/accept`: creates a device from the draft
/// (name, brand, model, serial, type; the production date as a custom
/// field) with the photo attached. 201.
pub async fn accept(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<AcceptRequest>,
) -> Result<(StatusCode, Json<Filed>), ApiError> {
    let by = user.user.id;
    let filed = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let mut draft = nameplates::get(tx, id)?;
            if let Some(f) = &req.fields {
                draft = nameplates::update(tx, id, f)?;
            }
            let brand_id = match opt(&draft.brand) {
                Some(b) => Some(brands::get_or_create(tx, &b)?.id),
                None => None,
            };
            let mut custom = serde_json::Map::new();
            if let Some(date) = opt(&draft.production_date) {
                custom.insert(PRODUCTION_DATE_FIELD.into(), date.into());
            }
            let name = opt(&draft.name)
                .or_else(|| {
                    let b = opt(&draft.brand);
                    let m = opt(&draft.model);
                    match (b, m) {
                        (Some(b), Some(m)) => Some(format!("{b} {m}")),
                        (b, m) => b.or(m),
                    }
                })
                .unwrap_or_else(|| "New device".into());
            let device = devices::create(
                tx,
                draft.space_id,
                &DeviceInput {
                    location_id: req.location_id,
                    brand_id,
                    name,
                    device_type: opt(&draft.device_type),
                    model: opt(&draft.model),
                    serial: opt(&draft.serial),
                    custom_fields: custom,
                    ..Default::default()
                },
            )?;
            let attachment = attach_and_drop(tx, &draft, device.id, by)?;
            Ok(Filed {
                device: devices::get(tx, device.id)?,
                attachment,
                created: true,
            })
        })
    })
    .await?;
    tracing::info!(by = %user.user.username, draft = id, device = filed.device.id, "nameplate accepted");
    Ok((StatusCode::CREATED, Json(filed)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeRequest {
    pub device_id: i64,
}

/// `POST /api/nameplates/{id}/merge`: adds the draft's photo to an
/// existing device and fills the facts it lacks (brand, model, serial,
/// production date); facts it already has are kept.
pub async fn merge(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<MergeRequest>,
) -> Result<Json<Filed>, ApiError> {
    let by = user.user.id;
    let access = user.spaces.clone();
    let filed = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let draft = nameplates::get(tx, id)?;
            let device = match devices::get(tx, req.device_id) {
                Err(DbError::NotFound(_)) => {
                    return Err(ApiError::bad_request("device_id: no such device"));
                }
                Ok(d) if !access.can_read(d.space_id) => {
                    return Err(ApiError::bad_request("device_id: no such device"));
                }
                other => other?,
            };
            access.check_write(device.space_id)?;
            if device.space_id != draft.space_id {
                return Err(ApiError::bad_request(
                    "the device is in another space than the nameplate photo",
                ));
            }
            let mut input = input_of(&device);
            if input.brand_id.is_none()
                && let Some(b) = opt(&draft.brand)
            {
                input.brand_id = Some(brands::get_or_create(tx, &b)?.id);
            }
            if input.model.is_none() {
                input.model = opt(&draft.model);
            }
            if input.serial.is_none() {
                input.serial = opt(&draft.serial);
            }
            if input.device_type.is_none() {
                input.device_type = opt(&draft.device_type);
            }
            if let Some(date) = opt(&draft.production_date) {
                input
                    .custom_fields
                    .entry(PRODUCTION_DATE_FIELD)
                    .or_insert(date.into());
            }
            devices::update(tx, device.id, &input)?;
            let attachment = attach_and_drop(tx, &draft, device.id, by)?;
            Ok(Filed {
                device: devices::get(tx, device.id)?,
                attachment,
                created: false,
            })
        })
    })
    .await?;
    tracing::info!(by = %user.user.username, draft = id, device = filed.device.id, "nameplate merged");
    Ok(Json(filed))
}

/// A device's current facts as an update input.
fn input_of(d: &Device) -> DeviceInput {
    DeviceInput {
        location_id: d.location_id,
        brand_id: d.brand_id,
        name: d.name.clone(),
        category: d.category.clone(),
        device_type: d.device_type.clone(),
        model: d.model.clone(),
        serial: d.serial.clone(),
        purchase_date: d.purchase_date.clone(),
        price_cents: d.price_cents,
        currency: d.currency.clone(),
        seller: d.seller.clone(),
        warranty_end: d.warranty_end.clone(),
        warranty_start: d.warranty_start.clone(),
        warranty_notes: d.warranty_notes.clone(),
        custom_fields: d.custom_fields.clone(),
        icon_emoji: d.icon_emoji.clone(),
    }
}
