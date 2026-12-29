//! Link documents: web manuals and videos saved as documents
//! without a stored file, with notes, timestamps and an optional snapshot
//! of the page.
//!
//! Saving a link makes no network request. A snapshot is the one request
//! the user triggers: the page itself (HTML only, through the URL import
//! rules: feature switch `url_import`, SSRF guard, redirects, ledger),
//! nothing it refers to. Scripts are stripped ([`crate::snapshot`]) and the
//! copy is served from `/api` with `Content-Security-Policy: sandbox` and
//! `nosniff`.

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use manualhive_core::store::path_for;
use manualhive_core::{DocKind, DocType, links as core_links};
use manualhive_db::documents::{self, Document};
use manualhive_db::links::{self, LinkUpdate, NewLink, Timestamp};
use manualhive_db::{devices, outbound};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};
use crate::fetch::{self, Ledger, Policy};
use crate::snapshot;
use crate::store::{self, Upload};

/// A timestamp as sent by clients: seconds, or a time like `"3:12"`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimestampIn {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub seconds: Option<u32>,
    #[serde(default)]
    pub time: Option<String>,
}

fn timestamps(list: Vec<TimestampIn>) -> Result<Vec<Timestamp>, ApiError> {
    list.into_iter()
        .map(|t| {
            let seconds = match (t.seconds, t.time.as_deref()) {
                (Some(s), _) => s,
                (None, Some(time)) => core_links::parse_timestamp(time).ok_or_else(|| {
                    ApiError::bad_request(format!(
                        "{time:?} is not a time (use 3:12, 03:12 or 1:02:03)"
                    ))
                })?,
                (None, None) => {
                    return Err(ApiError::bad_request(
                        "every timestamp needs a time or seconds",
                    ));
                }
            };
            Ok(Timestamp {
                seconds,
                label: t.label,
            })
        })
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateLink {
    pub url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub timestamps: Vec<TimestampIn>,
    /// `web_manual` or `video`; chosen from the URL when missing.
    #[serde(default)]
    pub doc_type: Option<DocType>,
    /// Link the new document to this device.
    #[serde(default)]
    pub device_id: Option<i64>,
    /// Also save a snapshot of the page (web manuals).
    #[serde(default)]
    pub snapshot: bool,
}

#[derive(Debug, Serialize)]
pub struct LinkCreated {
    pub document: Document,
    /// `false` when a link document with this URL already existed.
    pub created: bool,
    pub device_id: Option<i64>,
    /// Why the requested snapshot could not be saved (the link was).
    pub snapshot_error: Option<String>,
}

/// `POST /api/links` (editors): saves a web manual or video link as a
/// document (201), or returns the existing document with the same URL in
/// the same space (200), optionally linked to a device and with a snapshot. A snapshot
/// that could not be made leaves the link saved and is explained in
/// `snapshot_error` (with `Retry-After` when the server was busy).
pub async fn create(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<CreateLink>,
) -> Result<(StatusCode, header::HeaderMap, Json<LinkCreated>), ApiError> {
    // A new link goes to its device's space, else the one shown.
    let space = match req.device_id {
        Some(id) => {
            let space = db(&state, move |conn| {
                Ok(manualhive_db::spaces::of_device(conn, id)?)
            })
            .await?
            .filter(|s| user.spaces.can_read(*s))
            .ok_or_else(|| ApiError::not_found("device not found"))?;
            user.spaces.check_write(space)?;
            space
        }
        None => user.spaces.write_space(None)?,
    };
    let new = NewLink {
        space_id: space,
        url: req.url,
        title: req.title,
        notes: req.notes,
        timestamps: timestamps(req.timestamps)?,
        doc_type: req.doc_type,
    };
    let device_id = req.device_id;
    let access = user.spaces.clone();
    let (mut document, created) = db(&state, move |conn| {
        write_tx(conn, |tx| {
            if let Some(id) = device_id {
                devices::get(tx, id)?;
            }
            // The same URL is one document per space: only this space's
            // copy is reused, so nothing tells whether another space saved
            // it.
            let (doc, created) = links::create(tx, &new)?;
            if let Some(id) = device_id {
                crate::spaces::link_document(tx, Some(&access), id, doc.id)?;
            }
            Ok((doc, created))
        })
    })
    .await?;
    state.search.notify();
    if created {
        state.notifier.wake();
    }
    tracing::info!(by = %user.user.username, document = document.id, created, "link saved");
    let mut snapshot_error = None;
    let mut headers = header::HeaderMap::new();
    // Also for a link that was already saved: the user asked for a copy.
    if req.snapshot {
        match take_snapshot(&state, document.id, user.user.id).await {
            Ok(doc) => document = doc,
            Err(e) => {
                // A busy server says when to ask for the copy again.
                if let Some(after) = e.retry_after {
                    headers.insert(
                        header::RETRY_AFTER,
                        HeaderValue::from(after.as_secs().max(1)),
                    );
                }
                snapshot_error = Some(e.message);
            }
        }
    }
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        headers,
        Json(LinkCreated {
            document,
            created,
            device_id,
            snapshot_error,
        }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateLink {
    pub url: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub timestamps: Vec<TimestampIn>,
    pub doc_type: DocType,
}

/// `PUT /api/documents/{id}/link` (editors): replaces URL, title, notes,
/// timestamps and type of a link document. 409 when another link document
/// has the URL; 400 for file documents.
pub async fn update(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<UpdateLink>,
) -> Result<Json<Document>, ApiError> {
    let u = LinkUpdate {
        url: req.url,
        title: req.title,
        notes: req.notes,
        timestamps: timestamps(req.timestamps)?,
        doc_type: req.doc_type,
    };
    let doc = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(links::update(tx, id, &u)?))
    })
    .await?;
    state.search.notify();
    Ok(Json(doc))
}

fn link_document(
    conn: &manualhive_db::rusqlite::Connection,
    id: i64,
) -> Result<Document, ApiError> {
    let doc = documents::get(conn, id)?;
    if doc.kind != DocKind::Link {
        return Err(ApiError::bad_request(
            "this document is a file, not a web link",
        ));
    }
    Ok(doc)
}

/// Decodes a fetched page and has it sanitised in the sanitiser child
/// ([`snapshot::isolate`]); a page the child cannot handle in its limits
/// is saved as text only. 503 `busy` while other copies are being made.
async fn sanitize_page(
    state: &AppState,
    page: fetch::FetchedPage,
    url: url::Url,
    saved_at: String,
) -> Result<snapshot::Sanitized, ApiError> {
    let html =
        tokio::task::spawn_blocking(move || snapshot::decode(&page.body, &page.content_type))
            .await
            .map_err(ApiError::internal)?;
    state
        .sanitizer
        .snapshot(html, &url, &saved_at)
        .await
        .map_err(|e| match e {
            snapshot::isolate::Unavailable::Busy => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "another saved copy is still being prepared; try again shortly",
            )
            .with_retry_after(std::time::Duration::from_secs(10)),
            snapshot::isolate::Unavailable::Stopped => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                "the server is shutting down; save the copy again after it restarts",
            ),
        })
}

/// Fetches, sanitizes and stores a snapshot of link document `id`.
async fn take_snapshot(state: &AppState, id: i64, user_id: i64) -> Result<Document, ApiError> {
    let _permit = state
        .import_permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "other downloads are running; try again shortly",
            )
            .with_retry_after(std::time::Duration::from_secs(5))
        })?;
    let (doc, allow_private, allow_aggregators, saved_at) = db(state, move |conn| {
        let doc = link_document(conn, id)?;
        if !outbound::feature_enabled(conn, outbound::URL_IMPORT)? {
            return Err(ApiError::forbidden_code(
                "feature_disabled",
                "downloads from the web are switched off (outbound feature url_import)",
            ));
        }
        Ok((
            doc,
            outbound::allow_private(conn)?,
            outbound::allow_aggregators(conn)?,
            manualhive_db::maintenance::today(conn)?,
        ))
    })
    .await?;
    let link = doc
        .link
        .clone()
        .ok_or_else(|| ApiError::internal("link document without link row"))?;
    let url = fetch::parse_url(&link.url, allow_aggregators)?;
    let ledger = Ledger {
        db: state.db.clone(),
        feature: outbound::URL_IMPORT,
        user_id: Some(user_id),
    };
    let policy = Policy {
        allow_private,
        allow_aggregators,
        max_bytes: state.config.max_upload_bytes,
        total_timeout: fetch::TOTAL_TIMEOUT,
    };
    let page = fetch::fetch_page(&ledger, &policy, url).await?;
    let final_url = page.final_url.clone();
    let clean = sanitize_page(state, page, final_url, saved_at).await?;
    let bytes = clean.html.into_bytes();
    let mut up = Upload::new(&state.config.tmp_dir())
        .await
        .map_err(ApiError::internal)?;
    up.write(&bytes).await.map_err(ApiError::internal)?;
    let received = up.finish().await.map_err(ApiError::internal)?;
    let sha = received.sha256.clone();
    let size = i64::try_from(received.size).map_err(ApiError::internal)?;
    let guard = state.store_lock.lock().await;
    let (_, placed) = store::commit(&state.config.store_dir(), received)
        .await
        .map_err(ApiError::internal)?;
    let (sha2, text, page_title) = (sha.clone(), clean.text, clean.title);
    let fallback = links::fallback_title(&url::Url::parse(&link.url).map_err(ApiError::internal)?);
    let saved = db(state, move |conn| {
        write_tx(conn, |tx| {
            let doc = link_document(tx, id)?;
            let old = links::set_snapshot(tx, id, &sha2, size, &text)?;
            // A link saved without a title takes the page's.
            if let Some(t) = page_title
                && doc.title.as_deref().is_none_or(|cur| cur == fallback)
            {
                documents::update_meta(
                    tx,
                    id,
                    &documents::DocumentMeta {
                        title: Some(t),
                        doc_type: doc.doc_type,
                        provenance: doc.provenance.clone(),
                    },
                )?;
            }
            Ok((documents::get(tx, id)?, old))
        })
    })
    .await;
    let (doc, old) = match saved {
        Ok(v) => v,
        Err(e) => {
            if placed {
                super::photos::remove_if_unused(state, Some(sha)).await;
            }
            return Err(e);
        }
    };
    super::photos::remove_if_unused(state, old).await;
    drop(guard);
    state.search.notify();
    Ok(doc)
}

/// `POST /api/documents/{id}/snapshot` (editors): saves (or replaces) a
/// copy of the linked web page. 201 with the document.
pub async fn create_snapshot(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<(StatusCode, Json<Document>), ApiError> {
    let doc = take_snapshot(&state, id, user.user.id).await?;
    tracing::info!(by = %user.user.username, document = id, "snapshot saved");
    Ok((StatusCode::CREATED, Json(doc)))
}

/// `DELETE /api/documents/{id}/snapshot` (editors).
pub async fn delete_snapshot(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let guard = state.store_lock.lock().await;
    let old = db(&state, move |conn| {
        write_tx(conn, |tx| {
            link_document(tx, id)?;
            Ok(links::clear_snapshot(tx, id)?)
        })
    })
    .await?;
    if old.is_none() {
        return Err(ApiError::not_found("this link has no saved copy"));
    }
    super::photos::remove_if_unused(&state, old).await;
    drop(guard);
    state.search.notify();
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/documents/{id}/snapshot` (readers): the saved copy, as a
/// sandboxed HTML document (`Content-Security-Policy: sandbox; …`, no
/// scripts, nothing loaded from elsewhere).
pub async fn get_snapshot(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Response, ApiError> {
    let guest = user.0.via == crate::auth::AuthVia::Lan;
    let sha = db(&state, move |conn| {
        let doc = link_document(conn, id)?;
        // The saved copy names its source URL (header comment) and its
        // links are resolved against it: when the owner typed an amount
        // into that URL, the home network gets the missing-document 404,
        // as for a hidden document.
        if guest
            && doc
                .link
                .as_ref()
                .is_some_and(|l| crate::lan::mentions_amount(&l.url))
        {
            return Err(manualhive_db::DbError::NotFound("document").into());
        }
        Ok(links::snapshot_sha(conn, id)?)
    })
    .await?
    .ok_or_else(|| ApiError::not_found("this link has no saved copy"))?;
    let path = path_for(&state.config.store_dir(), &sha)
        .ok_or_else(|| ApiError::internal("invalid snapshot hash"))?;
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("the saved copy is missing"));
        }
        Err(e) => return Err(ApiError::internal(e)),
    };
    let csp = format!("sandbox; {}", snapshot::SNAPSHOT_CSP);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&csp).map_err(ApiError::internal)?,
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::ETAG, format!("\"{sha}\""))
        .header(header::REFERRER_POLICY, "no-referrer")
        .body(Body::from(bytes))
        .map_err(ApiError::internal)
}
