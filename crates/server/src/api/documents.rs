//! Documents: streaming upload into the content-addressed store, metadata,
//! the Inbox and byte-range file serving.

use axum::Json;
use axum::body::Body;
use axum::extract::multipart::{Field, MultipartError};
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use manualhive_core::store::{FileKind, clean_filename, path_for};
use manualhive_core::{DocKind, DocType, display_title, download_filename};
use manualhive_db::devices::Device;
use manualhive_db::documents::{
    self, Document, DocumentMeta, ImportOrigin, NewDocument, Provenance,
};
use manualhive_db::rusqlite::TransactionBehavior;
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};
use crate::store::{self, Upload};

/// Most files accepted in one upload request.
pub const MAX_FILES_PER_UPLOAD: usize = 100;

pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<Document>>, ApiError> {
    let current = user.0;
    Ok(Json(
        db(&state, move |conn| {
            let hidden = crate::lan::hidden_for(conn, &current)?;
            let mut docs = documents::list_in(conn, &current.spaces.view())?;
            docs.retain(|d| !hidden.contains(&d.id));
            Ok(docs)
        })
        .await?,
    ))
}

#[derive(Debug, Serialize)]
pub struct DocumentDetail {
    #[serde(flatten)]
    pub document: Document,
    pub devices: Vec<Device>,
    /// Runs of consecutive pages per language ("DE p. 1–42, EN p. 43–84").
    pub language_map: Vec<manualhive_db::pages::LangRun>,
    /// The source watch's last check of this document, if any.
    pub source_watch: Option<manualhive_db::source_watch::Check>,
}

pub async fn get(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DocumentDetail>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            Ok(DocumentDetail {
                document: documents::get(conn, id)?,
                devices: documents::devices_of(conn, id)?,
                language_map: manualhive_db::pages::language_map(conn, id)?,
                source_watch: manualhive_db::source_watch::watched(conn, id)?.and_then(|w| w.check),
            })
        })
        .await?,
    ))
}

/// `PUT /api/documents/{id}`: replaces title, type and provenance.
pub async fn update(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(meta): ApiJson<DocumentMeta>,
) -> Result<Json<Document>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            Ok(documents::update_meta(conn, id, &meta)?)
        })
        .await?,
    ))
}

/// `DELETE /api/documents/{id}`: removes the document (pages, links, pins,
/// notes) and its stored file.
pub async fn delete(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let _guard = state.store_lock.lock().await;
    let (doc, in_use, snapshot) = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let doc = documents::get(&tx, id)?;
        documents::delete(&tx, id)?;
        // The same bytes may be a device photo too.
        let in_use = manualhive_db::devices::store_file_in_use(&tx, &doc.sha256)?;
        // A link document's snapshot, unless another link has the same copy.
        let snapshot = match doc.link.as_ref().and_then(|l| l.snapshot.as_ref()) {
            Some(s) if !manualhive_db::devices::store_file_in_use(&tx, &s.sha256)? => {
                Some(s.sha256.clone())
            }
            _ => None,
        };
        tx.commit()?;
        Ok((doc, in_use, snapshot))
    })
    .await?;
    state.search.notify();
    if let Some(sha) = snapshot
        && let Err(e) = store::remove(&state.config.store_dir(), &sha).await
    {
        tracing::warn!(sha256 = %sha, "could not remove the snapshot: {e}");
    }
    if doc.kind == DocKind::Link {
        tracing::info!(by = %user.user.username, document = id, "link document deleted");
        return Ok(StatusCode::NO_CONTENT);
    }
    if doc.kind == DocKind::Paperless {
        if let Some(link) = &doc.paperless {
            crate::integrations::cache::forget(
                &state.config.cache_dir(),
                &crate::integrations::cache::key(link.paperless_id, &link.origin),
            )
            .await;
        }
        tracing::info!(by = %user.user.username, document = id, "Paperless link deleted");
        return Ok(StatusCode::NO_CONTENT);
    }
    if in_use {
        // Kept for the device photo.
    } else if let Err(e) = store::remove(&state.config.store_dir(), &doc.sha256).await {
        tracing::warn!(sha256 = %doc.sha256, "could not remove stored file: {e}");
    }
    let (ingest, sha) = (state.ingest.clone(), doc.sha256.clone());
    match tokio::task::spawn_blocking(move || ingest.remove_derived(&sha)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(sha256 = %doc.sha256, "could not remove derived files: {e}"),
        Err(e) => tracing::warn!("derived-file cleanup task failed: {e}"),
    }
    tracing::info!(by = %user.user.username, document = id, "document deleted");
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------ upload --

#[derive(Debug, Serialize)]
pub struct Uploaded {
    #[serde(flatten)]
    pub document: Document,
    /// `false` when the same content was already in the library.
    pub created: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Rejected {
    pub filename: String,
    pub error: &'static str,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct UploadResult {
    pub documents: Vec<Uploaded>,
    pub rejected: Vec<Rejected>,
}

fn unsupported(filename: String) -> Rejected {
    Rejected {
        filename,
        error: "unsupported_type",
        message: "not a PDF, JPEG, PNG, WebP or TIFF file".into(),
    }
}

fn multipart_error(e: MultipartError) -> ApiError {
    let status = e.status();
    let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
        "payload_too_large"
    } else {
        "invalid"
    };
    ApiError::new(status, code, e.body_text())
}

fn too_large(limit: u64) -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!("upload exceeds the limit of {} MiB", limit / (1024 * 1024)),
    )
}

/// Streams one multipart file field into a temporary file. `Ok(None)` when the
/// file was rejected early by its magic bytes (the rest of the field is
/// skipped); short files are checked by the caller.
async fn receive(
    field: &mut Field<'_>,
    state: &AppState,
    total: &mut u64,
) -> Result<Option<store::Received>, ApiError> {
    let limit = state.config.max_upload_bytes;
    let mut up = Upload::new(&state.config.tmp_dir())
        .await
        .map_err(ApiError::internal)?;
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        *total += chunk.len() as u64;
        if *total > limit {
            return Err(too_large(limit));
        }
        up.write(&chunk).await.map_err(ApiError::internal)?;
        if up.early_kind() == Some(None) {
            return Ok(None); // dropping `up` deletes the partial file
        }
    }
    Ok(Some(up.finish().await.map_err(ApiError::internal)?))
}

/// `POST /api/documents` (multipart/form-data, one or more file fields):
/// stores each file and creates a `pending` document, or returns the existing
/// document with the same content. Files are accepted by magic bytes (PDF,
/// JPEG, PNG, WebP, TIFF); others are listed under `rejected`. 201 when at
/// least one new document was created, 200 when all were already known.
pub async fn upload(
    user: EditorUser,
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<UploadResult>), ApiError> {
    // `?space_id=`: the space new documents go to (default: the one shown,
    // else the first the caller may edit).
    let requested = req.uri().query().and_then(|q| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix("space_id="))
            .and_then(|v| v.parse::<i64>().ok())
    });
    let space = user.spaces.write_space(requested)?;
    let mut multipart = Multipart::from_request(req, &state)
        .await
        .map_err(|e| ApiError::new(e.status(), "invalid", e.body_text()))?;
    let mut result = UploadResult {
        documents: Vec::new(),
        rejected: Vec::new(),
    };
    let mut total = 0u64;
    let mut files = 0usize;
    while let Some(mut field) = multipart.next_field().await.map_err(multipart_error)? {
        let Some(raw_name) = field.file_name().map(str::to_owned) else {
            continue; // not a file field
        };
        files += 1;
        if files > MAX_FILES_PER_UPLOAD {
            return Err(ApiError::bad_request(format!(
                "at most {MAX_FILES_PER_UPLOAD} files per upload"
            )));
        }
        let filename = clean_filename(&raw_name, "upload");
        let received = receive(&mut field, &state, &mut total).await?;
        let (received, kind) = match received {
            Some(r) if r.size == 0 => {
                result.rejected.push(Rejected {
                    filename,
                    error: "empty",
                    message: "the file is empty".into(),
                });
                continue;
            }
            Some(r) => match r.kind {
                Some(kind) => (r, kind),
                None => {
                    result.rejected.push(unsupported(filename));
                    continue;
                }
            },
            None => {
                result.rejected.push(unsupported(filename));
                continue;
            }
        };
        let (document, created) = store_document(
            &state,
            received,
            kind,
            filename,
            Provenance::default(),
            &user.user.username,
            Placement::user(space, &user.spaces),
        )
        .await?;
        result.documents.push(Uploaded { document, created });
    }
    if result.documents.is_empty() {
        return Err(match result.rejected.first() {
            None => ApiError::bad_request("no files in the upload (send multipart file fields)"),
            Some(r) => ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                format!("{}: {}", r.filename, r.message),
            ),
        });
    }
    let status = if result.documents.iter().any(|d| d.created) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(result)))
}

/// Where a stored file's new document goes.
#[derive(Debug, Clone)]
pub(crate) struct Placement {
    /// The space of a new document; `None`: the first space (watch folder
    /// and e-mail imports).
    pub space: Option<i64>,
    /// The spaces the caller may see: a file that is already a document
    /// in another space is refused (409 `stored_elsewhere`) instead of
    /// returned. `None` for background imports.
    pub visible: Option<std::sync::Arc<crate::spaces::SpaceAccess>>,
}

impl Placement {
    /// A new document in `space` for a caller who may see `visible`.
    pub fn user(space: i64, visible: &std::sync::Arc<crate::spaces::SpaceAccess>) -> Self {
        Placement {
            space: Some(space),
            visible: Some(visible.clone()),
        }
    }

    /// The first space, for imports nobody is signed in to.
    pub fn background() -> Self {
        Placement {
            space: None,
            visible: None,
        }
    }
}

/// Moves a received file into the store and creates its `pending` document
/// (queued for processing), or returns the existing document with the same
/// content. Shared by upload and URL import. The flag is `true` for a new
/// document.
pub(crate) async fn store_document(
    state: &AppState,
    received: store::Received,
    kind: FileKind,
    filename: String,
    provenance: Provenance,
    by: &str,
    into: Placement,
) -> Result<(Document, bool), ApiError> {
    store_document_from(state, received, kind, filename, provenance, None, by, into).await
}

/// [`store_document`] for an import source (watch folder, e-mail): a new
/// document records where it came from.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn store_document_from(
    state: &AppState,
    received: store::Received,
    kind: FileKind,
    filename: String,
    provenance: Provenance,
    origin: Option<ImportOrigin>,
    by: &str,
    into: Placement,
) -> Result<(Document, bool), ApiError> {
    let mut new = NewDocument {
        space_id: into.space.unwrap_or(DEFAULT_SPACE_ID),
        sha256: received.sha256.clone(),
        size: i64::try_from(received.size).map_err(ApiError::internal)?,
        mime: kind.mime().to_owned(),
        original_filename: filename,
        title: None,
        doc_type: DocType::Other,
        provenance,
    };
    let guard = state.store_lock.lock().await;
    let sha = new.sha256.clone();
    let (_, placed) = store::commit(&state.config.store_dir(), received)
        .await
        .map_err(ApiError::internal)?;
    let inserted = db(state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if into.space.is_none() {
            new.space_id = manualhive_db::spaces::first(&tx)?;
        }
        let (document, created) = documents::insert_or_get_from(&tx, &new, origin.as_ref())?;
        if !created
            && let Some(visible) = &into.visible
            && !visible.can_read(document.space_id)
        {
            // The same file is a document in a space the caller cannot
            // see: neither return it nor say where.
            return Err(crate::spaces::stored_elsewhere("file"));
        }
        if created {
            manualhive_ingest::pipeline::enqueue_document(&tx, document.id)
                .map_err(ApiError::internal)?;
        }
        tx.commit()?;
        Ok((document, created))
    })
    .await;
    let (document, created) = match inserted {
        Ok(v) => v,
        Err(e) => {
            // Do not leave a file behind that no document refers to (only
            // if this request put it there; an existing file belongs to a
            // document).
            if placed && let Err(rm) = store::remove(&state.config.store_dir(), &sha).await {
                tracing::warn!(sha256 = %sha, "could not remove orphaned file: {rm}");
            }
            return Err(e);
        }
    };
    drop(guard);
    if created {
        state.ingest.notify();
        // A "document imported" webhook goes out now, not at the next tick.
        state.notifier.wake();
        tracing::info!(by = %by, document = document.id, sha256 = %document.sha256, "document stored");
    }
    Ok((document, created))
}

// ------------------------------------------------------------ file serving --

/// A parsed `Range` header against a file of known length.
#[derive(Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// No (usable) range: send the whole file.
    Full,
    /// Inclusive byte range.
    Partial(u64, u64),
    Unsatisfiable,
}

/// Parses a single-range `bytes=` header (RFC 9110 §14.1.2). Multiple ranges
/// and malformed headers are ignored (whole file), as the RFC allows.
pub fn parse_range(value: &str, len: u64) -> ByteRange {
    let Some((unit, spec)) = value.trim().split_once('=') else {
        return ByteRange::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return ByteRange::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return ByteRange::Full;
    };
    let num = |s: &str| -> Option<u64> {
        let s = s.trim();
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    match (a.trim().is_empty(), num(a), num(b)) {
        // bytes=-N: the last N bytes
        (true, _, Some(n)) => {
            if n == 0 || len == 0 {
                ByteRange::Unsatisfiable
            } else {
                ByteRange::Partial(len.saturating_sub(n), len - 1)
            }
        }
        // bytes=A- / bytes=A-B
        (false, Some(start), end) if b.trim().is_empty() || end.is_some() => {
            if end.is_some_and(|e| e < start) {
                ByteRange::Full
            } else if start >= len {
                ByteRange::Unsatisfiable
            } else {
                ByteRange::Partial(start, end.map_or(len - 1, |e| e.min(len - 1)))
            }
        }
        _ => ByteRange::Full,
    }
}

/// `filename*` value per RFC 5987 (UTF-8, percent-encoded).
fn encode_rfc5987(s: &str) -> String {
    use std::fmt::Write;
    s.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

fn content_disposition(filename: &str) -> HeaderValue {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    HeaderValue::from_str(&format!(
        "inline; filename=\"{ascii}\"; filename*=UTF-8''{}",
        encode_rfc5987(filename)
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("inline"))
}

/// `If-Range` (RFC 9110 §13.1.5): the range applies only when the validator
/// is a strong ETag equal to ours. Weak ETags and dates never match (our
/// files have no Last-Modified), so the full file is sent.
fn if_range_matches(header_value: Option<&HeaderValue>, etag: &str) -> bool {
    header_value
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == etag)
}

fn etag_matches(header_value: Option<&HeaderValue>, etag: &str) -> bool {
    header_value.and_then(|v| v.to_str().ok()).is_some_and(|v| {
        v.split(',')
            .map(|t| t.trim().trim_start_matches("W/"))
            .any(|t| t == "*" || t == etag)
    })
}

/// `GET /api/documents/{id}/file`: the original bytes, as stored. Supports
/// single byte ranges (206/416), `ETag`/`If-None-Match` and `If-Range`; never
/// compressed (pdf.js range loading needs the identity encoding).
pub async fn file(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let doc = file_document(&state, id).await?;
    let path = path_for(&state.config.store_dir(), &doc.sha256)
        .ok_or_else(|| ApiError::internal("invalid sha256 in database"))?;
    let etag = format!("\"{}\"", doc.sha256);
    let ext = std::path::Path::new(&doc.original_filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    send_file(
        &path,
        &etag,
        &doc.mime,
        &download_name(&doc, ext),
        &headers,
        doc.id,
    )
    .await
}

/// A document with a stored file: link documents have none (404
/// `no_file`).
pub(crate) async fn file_document(state: &AppState, id: i64) -> Result<Document, ApiError> {
    let doc = db(state, move |conn| Ok(documents::get(conn, id)?)).await?;
    match doc.kind {
        DocKind::File => Ok(doc),
        DocKind::Link => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no_file",
            "this document is a web link; it has no file",
        )),
        DocKind::Paperless => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no_file",
            "this document is kept in Paperless-ngx; open it through \
             /api/documents/{id}/paperless/file",
        )),
    }
}

/// The download file name: the shown title ([`display_title`]), sanitized,
/// with the extension `ext`.
pub(crate) fn download_name(doc: &Document, ext: &str) -> String {
    let meta_title = doc
        .pdf_metadata
        .as_ref()
        .and_then(|m| m.get("Title"))
        .and_then(|t| t.as_str());
    download_filename(
        &display_title(doc.title.as_deref(), meta_title, &doc.original_filename),
        ext,
    )
}

/// `GET /api/documents/{id}/pdf`: the document as a PDF for the viewer — the
/// original for PDFs, the derived one-page PDF for images (created on demand
/// when missing). Served like [`file`] (byte ranges, ETag).
pub async fn pdf(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let doc = file_document(&state, id).await?;
    if doc.mime == "application/pdf" {
        let path = path_for(&state.config.store_dir(), &doc.sha256)
            .ok_or_else(|| ApiError::internal("invalid sha256 in database"))?;
        let etag = format!("\"{}\"", doc.sha256);
        return send_file(
            &path,
            &etag,
            &doc.mime,
            &download_name(&doc, "pdf"),
            &headers,
            doc.id,
        )
        .await;
    }
    let ingest = state.ingest.clone();
    let source = doc.clone();
    let path = tokio::task::spawn_blocking(move || ingest.source_pdf(&source))
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| match e {
            manualhive_ingest::IngestError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ApiError::not_found("the stored file is missing")
            }
            manualhive_ingest::IngestError::Image(msg) => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unprocessable",
                format!("cannot convert this image: {msg}"),
            ),
            other => ApiError::internal(other),
        })?;
    let len = tokio::fs::metadata(&path)
        .await
        .map_err(ApiError::internal)?
        .len();
    let etag = format!("\"{}-pdf-{len}\"", doc.sha256);
    send_file(
        &path,
        &etag,
        "application/pdf",
        &download_name(&doc, "pdf"),
        &headers,
        doc.id,
    )
    .await
}

/// Sends a file with single-range support (206/416), `ETag` /
/// `If-None-Match` / `If-Range` and no content encoding.
pub(crate) async fn send_file(
    path: &std::path::Path,
    etag: &str,
    mime: &str,
    filename: &str,
    headers: &HeaderMap,
    id: i64,
) -> Result<Response, ApiError> {
    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::error!(document = id, path = %path.display(), "stored file missing");
            return Err(ApiError::not_found("the stored file is missing"));
        }
        Err(e) => return Err(ApiError::internal(e)),
    };
    let len = file.metadata().await.map_err(ApiError::internal)?.len();

    let mut res = Response::builder()
        .header(header::ETAG, etag)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if etag_matches(headers.get(header::IF_NONE_MATCH), etag) {
        return res
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .map_err(ApiError::internal);
    }
    let range = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        // If-Range with a different validator: the client's copy is stale.
        Some(_)
            if headers.contains_key(header::IF_RANGE)
                && !if_range_matches(headers.get(header::IF_RANGE), etag) =>
        {
            ByteRange::Full
        }
        Some(v) => parse_range(v, len),
        None => ByteRange::Full,
    };
    let (status, start, count) = match range {
        ByteRange::Full => (StatusCode::OK, 0, len),
        ByteRange::Partial(a, b) => {
            res = res.header(header::CONTENT_RANGE, format!("bytes {a}-{b}/{len}"));
            (StatusCode::PARTIAL_CONTENT, a, b - a + 1)
        }
        ByteRange::Unsatisfiable => {
            let mut err = ApiError::new(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "range_not_satisfiable",
                format!("the file is {len} bytes long"),
            )
            .into_response();
            err.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{len}")).map_err(ApiError::internal)?,
            );
            return Ok(err);
        }
    };
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(ApiError::internal)?;
    }
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(file.take(count)));
    res.status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, count)
        .header(header::CONTENT_DISPOSITION, content_disposition(filename))
        .body(body)
        .map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_range_is_strong() {
        let etag = "\"abc\"";
        let h = |v: &'static str| HeaderValue::from_static(v);
        assert!(if_range_matches(Some(&h("\"abc\"")), etag));
        assert!(if_range_matches(Some(&h(" \"abc\" ")), etag));
        assert!(!if_range_matches(Some(&h("W/\"abc\"")), etag));
        assert!(!if_range_matches(Some(&h("\"abd\"")), etag));
        assert!(!if_range_matches(
            Some(&h("Wed, 21 Oct 2015 07:28:00 GMT")),
            etag
        ));
        assert!(!if_range_matches(Some(&h("*")), etag));
        assert!(!if_range_matches(None, etag));
    }

    #[test]
    fn ranges() {
        use ByteRange::*;
        assert_eq!(parse_range("bytes=0-99", 1000), Partial(0, 99));
        assert_eq!(parse_range("bytes=990-", 1000), Partial(990, 999));
        assert_eq!(parse_range("bytes=990-5000", 1000), Partial(990, 999));
        assert_eq!(parse_range("bytes=-100", 1000), Partial(900, 999));
        assert_eq!(parse_range("bytes=-5000", 1000), Partial(0, 999));
        assert_eq!(parse_range("BYTES = 5-5", 1000), Partial(5, 5));
        assert_eq!(parse_range("bytes=1000-", 1000), Unsatisfiable);
        assert_eq!(parse_range("bytes=-0", 1000), Unsatisfiable);
        assert_eq!(parse_range("bytes=0-", 0), Unsatisfiable);
        assert_eq!(parse_range("bytes=5-1", 1000), Full);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), Full);
        assert_eq!(parse_range("bytes=x-1", 1000), Full);
        assert_eq!(parse_range("bytes=+1-2", 1000), Full);
        assert_eq!(parse_range("items=0-1", 1000), Full);
        assert_eq!(parse_range("bytes=-", 1000), Full);
    }

    #[test]
    fn disposition() {
        assert_eq!(
            content_disposition("Spülmaschine \"neu\".pdf"),
            "inline; filename=\"Sp_lmaschine _neu_.pdf\"; filename*=UTF-8''Sp%C3%BClmaschine%20%22neu%22.pdf"
        );
    }
}
