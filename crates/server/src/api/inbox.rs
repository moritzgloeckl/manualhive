//! The Inbox: unlinked documents with metadata suggestions, and accepting a
//! suggestion (create or reuse the device, link, set the document type).
//!
//! Suggestions are computed on the fly from the file name, the stored PDF
//! metadata and the first two pages' text (see
//! [`manualhive_core::suggest`]), so they always reflect the current
//! processing state and the household's brands; no extra table to keep in
//! sync.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use manualhive_core::Role;
use manualhive_core::{DocKind, DocType, SuggestInput, Suggestions, normalize_model, suggest};
use manualhive_db::devices::{self, Device, DeviceInput};
use manualhive_db::documents::{self, Document, DocumentMeta};
use manualhive_db::rusqlite::{Connection, TransactionBehavior};
use manualhive_db::{ai_suggest, brands, links, pages};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

/// Pages and characters of text the suggester reads.
const SUGGEST_PAGES: i64 = 3;
const SUGGEST_CHARS: usize = 8000;

/// A device the suggestion matches already (same brand and model).
#[derive(Debug, Clone, Serialize)]
pub struct DeviceRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct InboxItem {
    #[serde(flatten)]
    pub document: Document,
    pub suggestions: Suggestions,
    /// Accepting the suggestion as is links to this device.
    pub existing_device: Option<DeviceRef>,
    /// A title to prefill: a meaningful PDF metadata title, else the first
    /// page's heading (the web falls back to brand, model and type).
    pub suggested_title: Option<String>,
    /// The device the import source hinted at (watch folder subfolder
    /// "Dishwasher/…" → the device named "Dishwasher"), when it exists.
    pub hinted_device: Option<DeviceRef>,
    /// What the AI read in the document (`smart_import`), labelled
    /// as such: editors only, while the feature is on. Never applied by
    /// itself; a field is offered only where the rules found nothing.
    pub ai: Option<crate::ai::smart::AiImportView>,
}

/// The device whose name matches an import hint (case-insensitive; `_`
/// counts as a space).
fn hinted_device(conn: &Connection, doc: &Document) -> Result<Option<DeviceRef>, ApiError> {
    let Some(hint) = doc.import.as_ref().and_then(|o| o.device_hint.as_deref()) else {
        return Ok(None);
    };
    let wanted = hint.replace('_', " ").trim().to_lowercase();
    if wanted.is_empty() {
        return Ok(None);
    }
    let mut stmt =
        conn.prepare_cached("SELECT id, name FROM devices WHERE space_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map([doc.space_id], |r| {
        Ok(DeviceRef {
            id: r.get(0)?,
            name: r.get(1)?,
        })
    })?;
    for d in rows {
        let d = d?;
        if d.name.trim().to_lowercase() == wanted {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

/// A title suggestion for the Inbox form (see [`InboxItem::suggested_title`]
/// and `manualhive_core::suggest_title`).
fn suggested_title(
    conn: &Connection,
    doc: &Document,
    s: &Suggestions,
) -> Result<Option<String>, ApiError> {
    let meta = doc
        .pdf_metadata
        .as_ref()
        .and_then(|m| m.get("Title"))
        .and_then(|t| t.as_str());
    let toc = pages::toc(conn, doc.id)?;
    let outline = manualhive_core::outline::clean_titles(
        &toc.iter()
            .take(200)
            .map(|e| manualhive_core::outline::OutlineEntry {
                level: usize::try_from(e.level).unwrap_or(0),
                title: e.title.clone(),
                page_no: e.page_no,
            })
            .collect::<Vec<_>>(),
    );
    let text = pages::first_text(conn, doc.id, 1, 2000)?;
    Ok(manualhive_core::suggest_title(
        meta,
        &doc.original_filename,
        &outline,
        &text,
        s.brand.as_ref().map(|b| b.value.as_str()),
        s.model.as_ref().map(|m| m.value.as_str()),
    ))
}

/// Suggestions for one document.
fn suggestions_for(
    conn: &Connection,
    doc: &Document,
    brand_names: &[String],
) -> Result<Suggestions, ApiError> {
    let text = pages::first_text(conn, doc.id, SUGGEST_PAGES, SUGGEST_CHARS)?;
    let mut metadata: Vec<(&str, &str)> = Vec::new();
    if let Some(title) = doc.title.as_deref() {
        metadata.push(("Title", title));
    }
    if let Some(meta) = doc.pdf_metadata.as_ref().and_then(|m| m.as_object()) {
        for (k, v) in meta {
            if let Some(v) = v.as_str() {
                metadata.push((k.as_str(), v));
            }
        }
    }
    let mut s = suggest(&SuggestInput {
        filename: &doc.original_filename,
        metadata,
        text: &text,
        extra_brands: brand_names.iter().map(String::as_str).collect(),
    });
    if doc.kind == DocKind::Link {
        // A link stays a web manual or a video.
        s.doc_type = None;
    }
    Ok(s)
}

fn brand_names(conn: &Connection) -> Result<Vec<String>, ApiError> {
    Ok(brands::list(conn)?.into_iter().map(|b| b.name).collect())
}

/// Finds the device a brand/model pair dedupes to: same normalized brand
/// and model; with no brand, a brandless device with the same model.
fn find_device(
    conn: &Connection,
    space: i64,
    brand: Option<&str>,
    model: Option<&str>,
) -> Result<Option<Device>, ApiError> {
    let Some(model) = model.filter(|m| !normalize_model(m).is_empty()) else {
        return Ok(None);
    };
    match brand {
        Some(b) => match brands::resolve(conn, b)? {
            Some(brand) => Ok(devices::find_by_brand_model(conn, space, brand.id, model)?
                .into_iter()
                .next()),
            None => Ok(None),
        },
        None => {
            let id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM devices WHERE space_id = ?1 AND brand_id IS NULL
                       AND model_normalized = ?2 ORDER BY id LIMIT 1",
                    (space, normalize_model(model)),
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    manualhive_db::rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })?;
            Ok(id.map(|id| devices::get(conn, id)).transpose()?)
        }
    }
}

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxParams {
    pub limit: Option<usize>,
    /// Cursor: documents older than this id (`next_before` of the last page).
    pub before: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct InboxPage {
    pub items: Vec<InboxItem>,
    /// Pass as `before` for the next (older) page; `null` at the end.
    pub next_before: Option<i64>,
    /// Documents in the Inbox in all (for badges and "n more").
    pub total: i64,
}

/// `GET /api/inbox?limit=&before=`: documents not linked to any device,
/// newest first (by id), in pages (default 20, at most 100). Each item has
/// `suggestions` (brand, model, device_type, doc_type: value, key,
/// confidence, source, reason) and the `existing_device` they match;
/// suggestions are only computed for the page asked for.
pub async fn list(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<InboxParams>, QueryRejection>,
) -> Result<Json<InboxPage>, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
    if limit == 0 || limit > MAX_LIMIT {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let editor = user.user.role.allows(Role::Editor);
    let view = user.spaces.view();
    Ok(Json(
        db(&state, move |conn| {
            let names = brand_names(conn)?;
            let smart = editor && crate::ai::smart::shown(conn)?;
            let mut docs = documents::inbox_page_in(conn, &view, limit + 1, p.before)?;
            let more = docs.len() > limit;
            docs.truncate(limit);
            let next_before = more.then(|| docs.last().map(|d| d.id)).flatten();
            let total = documents::inbox_count_in(conn, &view)?;
            let items = docs
                .into_iter()
                .map(|document| {
                    let suggestions = suggestions_for(conn, &document, &names)?;
                    let existing_device = find_device(
                        conn,
                        document.space_id,
                        suggestions.brand.as_ref().map(|s| s.value.as_str()),
                        suggestions.model.as_ref().map(|s| s.value.as_str()),
                    )?
                    .map(|d| DeviceRef {
                        id: d.id,
                        name: d.name,
                    });
                    let suggested_title = suggested_title(conn, &document, &suggestions)?;
                    let hinted_device = hinted_device(conn, &document)?;
                    let ai = if smart {
                        ai_suggest::import_for(conn, ai_suggest::Target::Document(document.id))?
                            .map(|a| {
                                let v = |s: &Option<manualhive_core::Suggestion>| {
                                    s.as_ref().map(|s| s.value.clone())
                                };
                                let rules = [
                                    v(&suggestions.brand),
                                    v(&suggestions.model),
                                    None,
                                    v(&suggestions.device_type),
                                    v(&suggestions.doc_type),
                                ];
                                crate::ai::smart::view(&a, rules.each_ref().map(Option::as_deref))
                            })
                    } else {
                        None
                    };
                    Ok(InboxItem {
                        ai,
                        document,
                        suggestions,
                        existing_device,
                        suggested_title,
                        hinted_device,
                    })
                })
                .collect::<Result<Vec<_>, ApiError>>()?;
            Ok(InboxPage {
                items,
                next_before,
                total,
            })
        })
        .await?,
    ))
}

/// Body of `POST /api/inbox/{id}/accept`. A field that is absent (or
/// `null`) takes the suggested value; an empty string clears it. With
/// `device_id` the document is linked to that device and the brand/model
/// fields are ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AcceptInput {
    pub device_id: Option<i64>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub device_type: Option<String>,
    pub doc_type: Option<DocType>,
    /// Name of a newly created device (default: brand, type and model).
    pub name: Option<String>,
    /// Location of a newly created device.
    pub location_id: Option<i64>,
    /// The document's title: absent keeps it, an empty string clears it.
    pub title: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Accepted {
    pub device: Device,
    /// `false` when an existing device was reused.
    pub device_created: bool,
    pub document: Document,
}

/// The edited value if given (empty = none), else the suggestion.
fn pick(edited: Option<String>, suggested: Option<&manualhive_core::Suggestion>) -> Option<String> {
    match edited {
        Some(v) => Some(v.trim().to_owned()).filter(|v| !v.is_empty()),
        None => suggested.map(|s| s.value.clone()),
    }
}

/// `POST /api/inbox/{id}/accept`: creates the device (or reuses the one
/// with the same normalized brand and model), links the document and sets
/// its document type. 201 when a device was created, 200 when reused.
pub async fn accept(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<AcceptInput>,
) -> Result<(StatusCode, Json<Accepted>), ApiError> {
    let access = user.spaces.clone();
    let accepted = db(&state, move |conn| {
        // Immediate: two concurrent accepts of the same model serialise, so
        // the second one finds the device the first created.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let doc = documents::get(&tx, id)?;
        let names = brand_names(&tx)?;
        let s = suggestions_for(&tx, &doc, &names)?;
        let doc_type = input.doc_type.or_else(|| {
            s.doc_type
                .as_ref()
                .and_then(|d| d.value.parse::<DocType>().ok())
        });

        let (device, created) = if let Some(device_id) = input.device_id {
            let d = devices::get(&tx, device_id)?;
            // The route guard checked the document; the device must be
            // one the caller may edit too (the document then moves to
            // its space).
            if !access.can_read(d.space_id) {
                return Err(ApiError::not_found("device not found"));
            }
            access.check_write(d.space_id)?;
            (d, false)
        } else {
            let brand = pick(input.brand, s.brand.as_ref());
            let model = pick(input.model, s.model.as_ref());
            let device_type = pick(input.device_type, s.device_type.as_ref());
            let name = input.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
            match find_device(&tx, doc.space_id, brand.as_deref(), model.as_deref())? {
                Some(d) => (d, false),
                None => {
                    let brand_row = brand
                        .as_deref()
                        .map(|b| brands::get_or_create(&tx, b))
                        .transpose()?;
                    let name = match name {
                        Some(n) => n.to_owned(),
                        None => {
                            let parts: Vec<&str> = [
                                brand_row.as_ref().map(|b| b.name.as_str()),
                                device_type.as_deref(),
                                model.as_deref(),
                            ]
                            .into_iter()
                            .flatten()
                            .collect();
                            if parts.is_empty() {
                                return Err(ApiError::bad_request(
                                    "nothing to create a device from: give a name, brand, model or device type",
                                ));
                            }
                            parts.join(" ")
                        }
                    };
                    let device = devices::create(
                        &tx,
                        doc.space_id,
                        &DeviceInput {
                            name,
                            brand_id: brand_row.map(|b| b.id),
                            model,
                            device_type,
                            location_id: input.location_id,
                            ..Default::default()
                        },
                    )?;
                    (device, true)
                }
            }
        };
        // The Inbox document moves to the device's space: the route guard
        // checked the document's, and the device's was checked above.
        crate::spaces::link_document(&tx, Some(&access), device.id, doc.id)?;
        let title = match input.title {
            Some(t) => Some(t.trim().to_owned()).filter(|t| !t.is_empty()),
            None => doc.title.clone(),
        };
        // A link document stays a web manual or a video.
        let new_type = doc_type
            .filter(|t| doc.kind != DocKind::Link || links::is_link_type(*t))
            .unwrap_or(doc.doc_type);
        let document = if new_type != doc.doc_type || title != doc.title {
            documents::update_meta(
                &tx,
                doc.id,
                &DocumentMeta {
                    title,
                    doc_type: new_type,
                    provenance: doc.provenance.clone(),
                },
            )?
        } else {
            doc
        };
        tx.commit()?;
        Ok(Accepted {
            device,
            device_created: created,
            document,
        })
    })
    .await?;
    state.search.notify();
    tracing::info!(
        by = %user.user.username,
        document = id,
        device = accepted.device.id,
        created = accepted.device_created,
        "inbox suggestion accepted"
    );
    let status = if accepted.device_created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(accepted)))
}
