//! Device photos: `PUT/DELETE /api/devices/{id}/photo` (editors) and
//! `GET /api/devices/{id}/photo` (readers).
//!
//! The upload (JPEG, PNG or WebP, at most [`MAX_PHOTO_BYTES`]) is decoded,
//! scaled to fit [`PHOTO_SIZE`] pixels and stored as a small JPEG (PNG
//! when it has transparency) in the content-addressed store, like document
//! originals; the device row names it (`photo_sha256`). Backups include it.

use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use image::{DynamicImage, ImageFormat, ImageReader};
use manualhive_core::store::{FileKind, path_for, sniff};
use manualhive_db::devices::{self, Device};

use super::{ApiError, ApiPath, db};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};
use crate::store::{self, Upload};

/// Largest upload accepted (bytes).
pub const MAX_PHOTO_BYTES: usize = 10 * 1024 * 1024;
/// Longest side of the stored photo (pixels).
pub const PHOTO_SIZE: u32 = 256;
/// Largest decoded image accepted (pixels per side), against decompression bombs.
const MAX_DECODED_SIDE: u32 = 12_000;

/// Decodes, scales and re-encodes an uploaded photo. Returns the bytes and
/// their MIME type.
fn thumbnail(bytes: &[u8]) -> Result<(Vec<u8>, &'static str), ApiError> {
    let format = match sniff(bytes) {
        Some(FileKind::Jpeg) => ImageFormat::Jpeg,
        Some(FileKind::Png) => ImageFormat::Png,
        Some(FileKind::Webp) => ImageFormat::WebP,
        _ => {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_type",
                "a device photo must be a JPEG, PNG or WebP image",
            ));
        }
    };
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODED_SIDE);
    limits.max_image_height = Some(MAX_DECODED_SIDE);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unprocessable",
            format!("cannot read this image: {e}"),
        )
    })?;
    let img = img.thumbnail(PHOTO_SIZE, PHOTO_SIZE);
    let mut out = std::io::Cursor::new(Vec::new());
    let mime = if img.color().has_alpha() {
        img.write_to(&mut out, ImageFormat::Png)
            .map_err(ApiError::internal)?;
        "image/png"
    } else {
        DynamicImage::ImageRgb8(img.to_rgb8())
            .write_to(&mut out, ImageFormat::Jpeg)
            .map_err(ApiError::internal)?;
        "image/jpeg"
    };
    Ok((out.into_inner(), mime))
}

/// Removes a stored photo file nothing refers to any more. Call it with
/// `state.store_lock` held.
pub(crate) async fn remove_if_unused(state: &AppState, sha: Option<String>) {
    let Some(sha) = sha else { return };
    let check = sha.clone();
    let in_use = db(state, move |conn| {
        Ok(devices::store_file_in_use(conn, &check)?)
    })
    .await;
    if matches!(in_use, Ok(false))
        && let Err(e) = store::remove(&state.config.store_dir(), &sha).await
    {
        tracing::warn!(sha256 = %sha, "could not remove the old device photo: {e}");
    }
}

/// Reads the first file field of a multipart body.
async fn read_file(mut form: Multipart) -> Result<Vec<u8>, ApiError> {
    let bad = |e: axum::extract::multipart::MultipartError| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "a device photo can be at most 10 MiB",
            )
        } else {
            ApiError::bad_request(format!("invalid multipart body: {e}"))
        }
    };
    while let Some(field) = form.next_field().await.map_err(bad)? {
        if field.file_name().is_some() || field.name() == Some("file") {
            return Ok(field.bytes().await.map_err(bad)?.to_vec());
        }
    }
    Err(ApiError::bad_request(
        "no file in the request (field \"file\")",
    ))
}

/// `PUT /api/devices/{id}/photo`: multipart with one file (JPEG, PNG or
/// WebP, at most 10 MiB). Returns the device.
pub async fn put(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    form: Multipart,
) -> Result<axum::Json<Device>, ApiError> {
    db(&state, move |conn| Ok(devices::get(conn, id).map(drop)?)).await?;
    let raw = read_file(form).await?;
    // One at a time: decoding a large image takes much memory.
    let permit = state
        .photo_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(ApiError::internal)?;
    let (bytes, mime) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        thumbnail(&raw)
    })
    .await
    .map_err(ApiError::internal)??;
    let mut up = Upload::new(&state.config.tmp_dir())
        .await
        .map_err(ApiError::internal)?;
    up.write(&bytes).await.map_err(ApiError::internal)?;
    let received = up.finish().await.map_err(ApiError::internal)?;
    let sha = received.sha256.clone();
    let guard = state.store_lock.lock().await;
    store::commit(&state.config.store_dir(), received)
        .await
        .map_err(ApiError::internal)?;
    let new_sha = sha.clone();
    let saved = db(&state, move |conn| {
        let old = devices::set_photo(conn, id, Some((&new_sha, mime)))?;
        Ok((devices::get(conn, id)?, old))
    })
    .await;
    let (device, old) = match saved {
        Ok(v) => v,
        Err(e) => {
            // The file is in the store but no device points at it.
            remove_if_unused(&state, Some(sha)).await;
            return Err(e);
        }
    };
    if old.as_deref() != Some(sha.as_str()) {
        remove_if_unused(&state, old).await;
    }
    drop(guard);
    tracing::info!(by = %user.user.username, device = id, "device photo set");
    Ok(axum::Json(device))
}

/// `DELETE /api/devices/{id}/photo`: removes the photo (204).
pub async fn delete(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let guard = state.store_lock.lock().await;
    let old = db(&state, move |conn| Ok(devices::set_photo(conn, id, None)?)).await?;
    remove_if_unused(&state, old).await;
    drop(guard);
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/devices/{id}/photo`: the stored photo (404 without one).
pub async fn get(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let d = db(&state, move |conn| Ok(devices::get(conn, id)?)).await?;
    let (Some(sha), Some(mime)) = (d.photo_sha256, d.photo_mime) else {
        return Err(ApiError::not_found("this device has no photo"));
    };
    let etag = format!("\"{sha}\"");
    let cache = (header::CACHE_CONTROL, "private, no-cache");
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)], [cache]).into_response());
    }
    let path = path_for(&state.config.store_dir(), &sha)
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
            (header::CONTENT_TYPE, mime),
            (header::ETAG, etag),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
        ],
        [cache],
        Body::from(bytes),
    )
        .into_response())
}
