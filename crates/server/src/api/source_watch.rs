//! The provenance and link-rot watch, see [`crate::linkcheck`]:
//!
//! * `GET /api/source-watch` (readers): every watched document with its
//!   last check and finding, plus whether the watch is on.
//! * `GET/PUT /api/settings/source-watch` (admins): the check interval.
//! * `POST /api/documents/{id}/source/check` (editors): check now.
//! * `POST /api/documents/{id}/source/dismiss` (editors): hide the current
//!   finding.
//! * `POST /api/documents/{id}/source/import` (editors): import the file at
//!   the source as a new version linked to this one (the old document is
//!   kept). A normal URL import (`url_import` switch, its address rules
//!   and ledger feature).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_core::{DocKind, display_title};
use manualhive_db::documents::{self, Document, DocumentMeta, Provenance};
use manualhive_db::outbound;
use manualhive_db::rusqlite::TransactionBehavior;
use manualhive_db::source_watch::{self, Check, Outcome, WatchSettings};
use serde::Serialize;

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::api::documents::store_document;
use crate::auth::{AdminUser, EditorUser, ReaderUser};
use crate::linkcheck::{CheckError, Watcher};

#[derive(Debug, Serialize)]
pub struct DeviceRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct WatchItem {
    pub document_id: i64,
    pub title: String,
    pub source_url: String,
    pub devices: Vec<DeviceRef>,
    /// `null` until the first check (or after the source URL was edited).
    pub check: Option<Check>,
}

#[derive(Debug, Serialize)]
pub struct WatchList {
    /// The `link_check` outbound switch.
    pub enabled: bool,
    pub interval_days: i64,
    /// Documents with a current, not dismissed finding first, then by
    /// title.
    pub items: Vec<WatchItem>,
}

/// `GET /api/source-watch`.
pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
) -> Result<Json<WatchList>, ApiError> {
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| {
            let visible = crate::spaces::document_ids(conn, &view)?;
            let mut items = Vec::new();
            for w in source_watch::all(conn)? {
                if !visible.contains(&w.document_id) {
                    continue;
                }
                let devices = documents::devices_of(conn, w.document_id)?
                    .into_iter()
                    .map(|d| DeviceRef {
                        id: d.id,
                        name: d.name,
                    })
                    .collect();
                items.push(WatchItem {
                    document_id: w.document_id,
                    title: display_title(
                        w.title.as_deref(),
                        w.pdf_title.as_deref(),
                        &w.original_filename,
                    ),
                    source_url: w.source_url,
                    devices,
                    check: w.check,
                });
            }
            let open = |i: &WatchItem| {
                i.check
                    .as_ref()
                    .is_some_and(|c| c.finding.is_some() && !c.dismissed)
            };
            items.sort_by(|a, b| {
                open(b)
                    .cmp(&open(a))
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                    .then(a.document_id.cmp(&b.document_id))
            });
            Ok(WatchList {
                enabled: outbound::feature_enabled(conn, outbound::LINK_CHECK)?,
                interval_days: source_watch::settings(conn)?.interval_days,
                items,
            })
        })
        .await?,
    ))
}

/// `GET /api/settings/source-watch`.
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<WatchSettings>, ApiError> {
    Ok(Json(
        db(&state, |conn| Ok(source_watch::settings(conn)?)).await?,
    ))
}

/// `PUT /api/settings/source-watch` `{interval_days}` (1–365).
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<WatchSettings>,
) -> Result<Json<WatchSettings>, ApiError> {
    let saved = db(&state, move |conn| {
        source_watch::set_settings(conn, &input)?;
        Ok(source_watch::settings(conn)?)
    })
    .await?;
    tracing::info!(by = %user.user.username, days = saved.interval_days, "source watch interval set");
    Ok(Json(saved))
}

impl From<CheckError> for ApiError {
    fn from(e: CheckError) -> Self {
        match e {
            CheckError::Disabled => ApiError::forbidden_code(
                "feature_disabled",
                "The source watch is switched off (outbound feature link_check)",
            ),
            CheckError::NotWatched => ApiError::bad_request(
                "this document has no source address to check (or a newer version took over)",
            ),
            CheckError::Busy => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "check_queued",
                "checks of this site are already queued; try again shortly",
            )
            .with_retry_after(crate::linkcheck::HOST_GAP),
            CheckError::Db(e) => e.into(),
            CheckError::Internal(m) => ApiError::internal(m),
        }
    }
}

/// `POST /api/documents/{id}/source/check`: checks the source now (waits
/// for the host's politeness gap). 403 `feature_disabled` when the
/// `link_check` switch is off; 400 without a source URL; 429
/// `check_queued` when other checks of the same site are already waiting.
pub async fn check(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Check>, ApiError> {
    let c = state.linkcheck.check_now(id, user.user.id).await?;
    tracing::info!(
        by = %user.user.username,
        document = id,
        outcome = c.last_outcome.map_or("", Outcome::as_str),
        "source checked"
    );
    Ok(Json(c))
}

/// `POST /api/documents/{id}/source/dismiss`: hides the current finding
/// until a different one appears.
pub async fn dismiss(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Check>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            documents::get(conn, id)?;
            Ok(source_watch::dismiss(conn, id)?)
        })
        .await?,
    ))
}

#[derive(Debug, Serialize)]
pub struct RevisionImported {
    /// The new version (or the old document when the source still serves
    /// the same content).
    pub document: Document,
    /// `false` when the content was already in the library.
    pub created: bool,
    /// The source serves exactly the file this document already is: no new
    /// version; the finding is cleared.
    pub same_content: bool,
    pub previous_version_id: i64,
}

/// `POST /api/documents/{id}/source/import`: downloads the document's
/// source URL as its new version. The new document gets the old one's
/// title, type, provenance flags and device links, and points to it as
/// its previous version; the old document stays (search shows both, the
/// old one with "newer version available"). 409 when a newer version
/// exists already; 409 `same_content` (with the existing `document_id`)
/// when the source now serves a file that is already another document in
/// the library (nothing is linked); 400 without a source URL; the URL
/// import's errors otherwise.
pub async fn import(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<(StatusCode, Json<RevisionImported>), ApiError> {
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
    let (old, interval) = db(&state, move |conn| {
        let old = documents::get(conn, id)?;
        if old.kind != DocKind::File {
            return Err(ApiError::bad_request(
                "only stored files have new versions to import",
            ));
        }
        if old.newer_version_id.is_some() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "has_newer_version",
                "this document already has a newer version",
            ));
        }
        let interval = source_watch::settings(conn)?.interval_days;
        Ok((old, interval))
    })
    .await?;
    let Some(url) = old.provenance.source_url.clone() else {
        return Err(ApiError::bad_request(
            "this document has no source address to import from",
        ));
    };
    let (fetched, filename) = super::download_url(&state, &url, Some(user.user.id)).await?;
    // The download's own validators are the new baseline (not what an
    // earlier check saw: the file may have changed again since).
    let baseline = crate::linkcheck::baseline_of(&fetched);
    let provenance = Provenance {
        source_url: Some(fetched.final_url.to_string()),
        retrieved_at: Some(manualhive_db::now_ms()),
        official: old.provenance.official,
        link_type: old.provenance.link_type,
    };
    let (doc, created) = store_document(
        &state,
        fetched.received,
        fetched.kind,
        filename,
        provenance.clone(),
        &user.user.username,
        super::documents::Placement::user(old.space_id, &user.spaces),
    )
    .await?;
    let now = manualhive_db::now_ms();
    let next = Watcher::next_check(now, interval);
    let old_id = old.id;
    if !created && doc.id != old_id {
        // Another document already has these bytes: nothing to link (a
        // version link to an unrelated document would be wrong).
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "same_content",
            "the file at the source is already another document in the library",
        )
        .with_document(doc.id));
    }
    let (document, same_content) = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if doc.id == old_id {
            // Same bytes as our copy: nothing new; the source's current
            // validators become the baseline.
            source_watch::start(&tx, old_id, &url, &baseline, now, next)?;
            let d = documents::get(&tx, old_id)?;
            tx.commit()?;
            return Ok((d, true));
        }
        // Past the 409 above and the same-bytes case, the import created a
        // fresh document: it inherits the old one's title, type, finder
        // source and devices, and points back at it.
        let mut d = documents::update_meta(
            &tx,
            doc.id,
            &DocumentMeta {
                title: old.title.clone(),
                doc_type: old.doc_type,
                provenance: doc.provenance.clone(),
            },
        )?;
        if let Some(src) = old.found_by.as_deref() {
            d = documents::set_found_by(&tx, d.id, src)?;
        }
        d = documents::set_previous_version(&tx, d.id, old_id)?;
        for device in documents::devices_of(&tx, old_id)? {
            documents::link(&tx, device.id, d.id)?;
        }
        if let Some(src) = d.provenance.source_url.clone() {
            source_watch::start(&tx, d.id, &src, &baseline, now, next)?;
        }
        tx.commit()?;
        Ok((d, false))
    })
    .await?;
    state.search.notify();
    tracing::info!(
        by = %user.user.username,
        old = old_id,
        new = document.id,
        created,
        same_content,
        "new revision imported"
    );
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(RevisionImported {
            document,
            created,
            same_content,
            previous_version_id: old_id,
        }),
    ))
}
