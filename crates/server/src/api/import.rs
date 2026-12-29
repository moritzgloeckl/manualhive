//! `POST /api/import/url`: download a manual from a (manufacturer) URL into
//! the library, with provenance, through the SSRF-guarded fetcher
//! ([`crate::fetch`]). Logged in the outbound ledger; needs the `url_import`
//! outbound feature switch.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_core::store::{FileKind, clean_filename};
use manualhive_core::{DocType, LinkType};
use manualhive_db::documents::{self, Document, DocumentMeta, Provenance};
use manualhive_db::{devices, outbound, source_watch};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, db};
use crate::AppState;
use crate::api::documents::store_document;
use crate::auth::EditorUser;
use crate::fetch::{self, FetchError, Ledger, Policy};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UrlImport {
    pub url: String,
    /// Link the document to this device.
    #[serde(default)]
    pub device_id: Option<i64>,
    /// The user vouches that this is the manufacturer's own file.
    #[serde(default)]
    pub official: bool,
    #[serde(default)]
    pub link_type: Option<LinkType>,
    #[serde(default)]
    pub doc_type: Option<DocType>,
    /// The manual finder backend that proposed this URL (`gs1`,
    /// `manufacturer`, `manual_beagle`, `eprel`), kept as
    /// provenance.
    #[serde(default)]
    pub found_by: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UrlImported {
    pub document: Document,
    /// `false` when the same content was already in the library.
    pub created: bool,
    pub device_id: Option<i64>,
}

impl From<FetchError> for ApiError {
    fn from(e: FetchError) -> Self {
        let msg = e.to_string();
        match e {
            FetchError::InvalidUrl(_) => ApiError::new(StatusCode::BAD_REQUEST, "invalid_url", msg),
            FetchError::Blocked(_) => ApiError::new(StatusCode::BAD_REQUEST, "blocked_url", msg),
            FetchError::Dns(_) => ApiError::new(StatusCode::BAD_GATEWAY, "dns_error", msg),
            FetchError::Upstream(_) => {
                ApiError::new(StatusCode::BAD_GATEWAY, "upstream_error", msg)
            }
            FetchError::TooManyRedirects => {
                ApiError::new(StatusCode::BAD_GATEWAY, "too_many_redirects", msg)
            }
            FetchError::TooLarge(_) => {
                ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", msg)
            }
            FetchError::Unsupported(_) => ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                msg,
            ),
            FetchError::Timeout => ApiError::new(StatusCode::GATEWAY_TIMEOUT, "timeout", msg),
            FetchError::Internal(m) => ApiError::internal(m),
        }
    }
}

fn extension(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Pdf => "pdf",
        FileKind::Jpeg => "jpg",
        FileKind::Png => "png",
        FileKind::Webp => "webp",
        FileKind::Tiff => "tif",
    }
}

/// Downloads `raw_url` through the SSRF-guarded fetcher with the URL
/// import rules (feature switch, private addresses, aggregator sites, size
/// limit; logged in the ledger as `user_id`). Returns the file and a clean
/// file name. Shared by `POST /api/import/url` and the e-mail import (PDF
/// links in mails); callers bound concurrency with `import_permits`.
pub(crate) async fn download(
    state: &AppState,
    raw_url: &str,
    user_id: Option<i64>,
) -> Result<(fetch::Fetched, String), ApiError> {
    download_with(state, raw_url, user_id, None).await
}

/// [`download`]; hops on the `trusted` origin (the admin-configured Manual
/// Beagle server) may reach private addresses. Every other hop, a
/// redirect elsewhere included, keeps the URL import rules.
async fn download_with(
    state: &AppState,
    raw_url: &str,
    user_id: Option<i64>,
    trusted: Option<reqwest::Url>,
) -> Result<(fetch::Fetched, String), ApiError> {
    let (allow_private, allow_aggregators) = db(state, move |conn| {
        if !outbound::feature_enabled(conn, outbound::URL_IMPORT)? {
            return Err(ApiError::forbidden_code(
                "feature_disabled",
                "URL import is switched off (outbound feature url_import)",
            ));
        }
        Ok((
            outbound::allow_private(conn)?,
            outbound::allow_aggregators(conn)?,
        ))
    })
    .await?;
    let url = fetch::parse_url(raw_url, allow_aggregators)?;
    let ledger = Ledger {
        db: state.db.clone(),
        feature: outbound::URL_IMPORT,
        user_id,
    };
    let policy = Policy {
        allow_private,
        allow_aggregators,
        max_bytes: state.config.max_upload_bytes,
        total_timeout: fetch::TOTAL_TIMEOUT,
    };
    let origin = trusted.map(|u| u.origin()).filter(|o| o.is_tuple());
    let fetched = fetch::fetch_trusted(
        &ledger,
        &policy,
        url,
        &state.config.tmp_dir(),
        origin.as_ref(),
    )
    .await?;
    let mut filename = clean_filename(fetched.filename.as_deref().unwrap_or(""), "download");
    if !filename.contains('.') {
        filename = format!("{filename}.{}", extension(fetched.kind));
    }
    Ok((fetched, filename))
}

/// `POST /api/import/url` `{url, device_id?, official?, link_type?, doc_type?,
/// found_by?}`
/// (editors): downloads the file and stores it like an upload (content
/// dedupe, processing queue). 201 for a new document, 200 when the content
/// was already known. 403 `feature_disabled` when the `url_import` switch is
/// off; 400 for refused URLs (scheme, aggregator when switched off, private address); 503
/// `busy` while [`super::import_slots`] imports are running.
pub async fn import_url(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(req): ApiJson<UrlImport>,
) -> Result<(StatusCode, Json<UrlImported>), ApiError> {
    // The new document's space: its device's, else the one shown.
    let space = match req.device_id {
        Some(device) => {
            let space = db(&state, move |conn| {
                Ok(manualhive_db::spaces::of_device(conn, device)?)
            })
            .await?
            .filter(|s| user.spaces.can_read(*s))
            .ok_or_else(|| ApiError::not_found("device not found"))?;
            user.spaces.check_write(space)?;
            space
        }
        None => user.spaces.write_space(None)?,
    };
    // Each import holds a connection, a temporary file of up to the upload
    // limit and a ledger writer for up to two minutes: bound them.
    let _permit = state
        .import_permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                format!(
                    "{} URL import(s) already running; try again shortly",
                    super::import_slots(state.config.sanitize_children)
                ),
            )
            .with_retry_after(std::time::Duration::from_secs(5))
        })?;
    let device_id = req.device_id;
    if let Some(id) = device_id {
        db(&state, move |conn| Ok(devices::get(conn, id)?)).await?;
    }
    let found_by = match req
        .found_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(s) => Some(
            crate::finder::Source::parse(s)
                .ok_or_else(|| ApiError::bad_request(format!("unknown finder source {s:?}")))?,
        ),
    };
    // Files on the admin's own Manual Beagle server may be in the home
    // network like the server itself: only hops on exactly that
    // origin; a redirect anywhere else keeps the URL import address rules.
    let trusted = if found_by == Some(crate::finder::Source::ManualBeagle) {
        db(&state, move |conn| {
            Ok(manualhive_db::finder::get(conn)?
                .manual_beagle_url
                .and_then(|b| reqwest::Url::parse(b.trim()).ok()))
        })
        .await?
    } else {
        None
    };
    let (fetched, filename) = download_with(&state, &req.url, Some(user.user.id), trusted).await?;
    // The source watch's baseline: what the source served just now.
    let baseline = crate::linkcheck::baseline_of(&fetched);
    let provenance = Provenance {
        source_url: Some(fetched.final_url.to_string()),
        retrieved_at: Some(manualhive_db::now_ms()),
        official: req.official,
        link_type: req.link_type,
    };
    let (document, created) = store_document(
        &state,
        fetched.received,
        fetched.kind,
        filename,
        provenance.clone(),
        &user.user.username,
        super::documents::Placement::user(space, &user.spaces),
    )
    .await?;
    let doc_type = req.doc_type;
    let access = user.spaces.clone();
    let document = db(&state, move |conn| {
        // Immediate: the ingest worker may be writing this document already;
        // a deferred transaction that reads before it writes would fail with
        // "database is locked" instead of waiting.
        let tx = conn
            .transaction_with_behavior(manualhive_db::rusqlite::TransactionBehavior::Immediate)?;
        // Known content keeps its provenance unless it had none (an upload).
        // Known content in a space the caller only reads stays as it is.
        let may_edit = created || access.can_write(document.space_id);
        let replace_provenance = !created && may_edit && document.provenance.source_url.is_none();
        let new_type = doc_type.filter(|t| may_edit && *t != document.doc_type);
        let mut doc = document;
        if replace_provenance || new_type.is_some() {
            doc = documents::update_meta(
                &tx,
                doc.id,
                &DocumentMeta {
                    title: doc.title.clone(),
                    doc_type: new_type.unwrap_or(doc.doc_type),
                    provenance: if replace_provenance {
                        provenance
                    } else {
                        doc.provenance.clone()
                    },
                },
            )?;
        }
        if let Some(src) = found_by
            && (created || replace_provenance)
        {
            doc = documents::set_found_by(&tx, doc.id, src.as_str())?;
        }
        if let Some(id) = device_id {
            // Known content from another space (an Inbox document) moves
            // only for an editor of both spaces.
            crate::spaces::link_document(&tx, Some(&access), id, doc.id)?;
        }
        if (created || replace_provenance)
            && let Some(src) = doc.provenance.source_url.as_deref()
        {
            let now = manualhive_db::now_ms();
            let interval = source_watch::settings(&tx)?.interval_days;
            let next = crate::linkcheck::Watcher::next_check(now, interval);
            source_watch::start(&tx, doc.id, src, &baseline, now, next)?;
        }
        tx.commit()?;
        Ok(doc)
    })
    .await?;
    if device_id.is_some() {
        state.search.notify();
    }
    tracing::info!(
        by = %user.user.username,
        document = document.id,
        created,
        source = %document
            .provenance
            .source_url
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .map(|u| crate::fetch::ledger_url(&u))
            .unwrap_or_default(),
        "URL imported"
    );
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(UrlImported {
            document,
            created,
            device_id,
        }),
    ))
}
