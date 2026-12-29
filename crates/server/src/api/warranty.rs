//! Warranty and repair: receipt and warranty-card attachments, the
//! fault & repair log, the warranties-ending list and the one-click
//! warranty claim pack (a ZIP with a generated summary PDF plus the receipt
//! and warranty-card files).
//!
//! Readers read everything (the claim pack included); editors change.

use std::io::{Seek, Write};

use axum::Json;
use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Multipart, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use manualhive_core::DocType;
use manualhive_core::store::{FileKind, clean_filename, path_for};
use manualhive_db::devices::{self, Device};
use manualhive_db::documents::{self, Document};
use manualhive_db::rusqlite::Connection;
use manualhive_db::warranty::{
    self, Attachment, AttachmentKind, Ending, LogEntry, LogInput, LogKind, NewAttachment,
};
use manualhive_db::{brands, locations};
use manualhive_ingest::claimsummary::{self, Line, Section, Summary};
use serde::Deserialize;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};
use crate::ownership::names::{self, Claimed, MAX_STEM_BYTES};
use crate::store::{self, Upload};

/// Largest receipt or warranty card accepted (bytes).
pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

// ----------------------------------------------------------- attachments --

/// `GET /api/devices/{id}/attachments`: receipts first, then warranty cards.
pub async fn list_attachments(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<Attachment>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            Ok(warranty::attachments(conn, id)?)
        })
        .await?,
    ))
}

fn too_large() -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!(
            "a receipt or warranty card can be at most {} MiB",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        ),
    )
}

fn multipart_error(e: axum::extract::multipart::MultipartError) -> ApiError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        too_large()
    } else {
        ApiError::bad_request(format!("invalid multipart body: {e}"))
    }
}

/// `POST /api/devices/{id}/attachments`: multipart with `kind`
/// (`receipt` or `warranty_card`) and one file (PDF, JPEG, PNG or WebP, at
/// most 25 MiB), stored as-is in the content store. 201 with the attachment.
pub async fn add_attachment(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    mut form: Multipart,
) -> Result<(StatusCode, Json<Attachment>), ApiError> {
    db(&state, move |conn| Ok(devices::get(conn, id).map(drop)?)).await?;
    let mut kind: Option<AttachmentKind> = None;
    let mut file: Option<(String, store::Received)> = None;
    while let Some(mut field) = form.next_field().await.map_err(multipart_error)? {
        if let Some(raw_name) = field.file_name().map(str::to_owned) {
            if file.is_some() {
                return Err(ApiError::bad_request("send one file per request"));
            }
            let mut up = Upload::new(&state.config.tmp_dir())
                .await
                .map_err(ApiError::internal)?;
            while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
                if up.size() + chunk.len() as u64 > MAX_ATTACHMENT_BYTES {
                    return Err(too_large());
                }
                up.write(&chunk).await.map_err(ApiError::internal)?;
            }
            let received = up.finish().await.map_err(ApiError::internal)?;
            file = Some((clean_filename(&raw_name, "attachment"), received));
        } else if field.name() == Some("kind") {
            let text = field.text().await.map_err(multipart_error)?;
            kind = Some(
                AttachmentKind::parse(&text)
                    .filter(|k| *k != AttachmentKind::Nameplate)
                    .ok_or_else(|| {
                        ApiError::bad_request("kind must be \"receipt\" or \"warranty_card\"")
                    })?,
            );
        }
    }
    let kind = kind.ok_or_else(|| {
        ApiError::bad_request("missing field \"kind\" (receipt or warranty_card)")
    })?;
    let (filename, received) =
        file.ok_or_else(|| ApiError::bad_request("no file in the request (field \"file\")"))?;
    if received.size == 0 {
        return Err(ApiError::bad_request("the file is empty"));
    }
    let mime = match received.kind {
        Some(k @ (FileKind::Pdf | FileKind::Jpeg | FileKind::Png | FileKind::Webp)) => k.mime(),
        _ => {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "a receipt or warranty card must be a PDF, JPEG, PNG or WebP file",
            ));
        }
    };
    let sha = received.sha256.clone();
    let size = i64::try_from(received.size).unwrap_or(i64::MAX);
    let guard = state.store_lock.lock().await;
    store::commit(&state.config.store_dir(), received)
        .await
        .map_err(ApiError::internal)?;
    let (new_sha, by) = (sha.clone(), user.user.id);
    let saved = db(&state, move |conn| {
        write_tx(conn, |tx| {
            Ok(warranty::add_attachment(
                tx,
                &NewAttachment {
                    device_id: id,
                    kind,
                    sha256: &new_sha,
                    mime,
                    filename: &filename,
                    size,
                    created_by: Some(by),
                },
            )?)
        })
    })
    .await;
    let attachment = match saved {
        Ok(a) => a,
        Err(e) => {
            super::photos::remove_if_unused(&state, Some(sha)).await;
            return Err(e);
        }
    };
    drop(guard);
    tracing::info!(
        by = %user.user.username,
        device = id,
        kind = kind.as_str(),
        "attachment added"
    );
    Ok((StatusCode::CREATED, Json(attachment)))
}

/// `Content-Disposition` with a plain ASCII fallback and the UTF-8 name.
pub(crate) fn disposition(kind: &str, filename: &str) -> Option<HeaderValue> {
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
        "{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        names::url_segment(filename)
    ))
    .ok()
}

/// `GET /api/attachments/{id}`: the stored file (as an attachment, so a
/// PDF or image never runs in the app's origin).
pub async fn get_attachment(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Response, ApiError> {
    let a = db(&state, move |conn| Ok(warranty::attachment(conn, id)?)).await?;
    let path = path_for(&state.config.store_dir(), &a.sha256)
        .ok_or_else(|| ApiError::internal("invalid attachment hash"))?;
    let file = tokio::fs::File::open(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::not_found("the stored file is missing")
        } else {
            ApiError::internal(e)
        }
    })?;
    let len = file.metadata().await.map_err(ApiError::internal)?.len();
    let mut res = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(file)));
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&a.mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if let Some(v) = disposition("attachment", &a.filename) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

/// `DELETE /api/attachments/{id}` (204); the stored file goes when nothing
/// else uses it.
pub async fn delete_attachment(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    let guard = state.store_lock.lock().await;
    let a = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(warranty::delete_attachment(tx, id)?))
    })
    .await?;
    super::photos::remove_if_unused(&state, Some(a.sha256)).await;
    drop(guard);
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------------- log --

/// `GET /api/devices/{id}/log`: faults and repairs, newest first.
pub async fn list_log(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<LogEntry>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            devices::get(conn, id)?;
            Ok(warranty::log(conn, id)?)
        })
        .await?,
    ))
}

/// `POST /api/devices/{id}/log` `{kind, date, description, cost_cents?,
/// currency?, who?}`: 201 with the entry.
pub async fn create_log(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<LogInput>,
) -> Result<(StatusCode, Json<LogEntry>), ApiError> {
    let by = user.user.id;
    let e = db(&state, move |conn| {
        write_tx(conn, |tx| Ok(warranty::create_log(tx, id, &req, Some(by))?))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(e)))
}

/// `PUT /api/log/{id}`: replaces the entry.
pub async fn update_log(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<LogInput>,
) -> Result<Json<LogEntry>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| Ok(warranty::update_log(tx, id, &req)?))
        })
        .await?,
    ))
}

/// `DELETE /api/log/{id}` (204).
pub async fn delete_log(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    db(&state, move |conn| {
        write_tx(conn, |tx| Ok(warranty::delete_log(tx, id)?))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------ warranties ending --

/// Most days `within_days` may look ahead (ten years).
pub const MAX_WITHIN_DAYS: i64 = 3650;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndingQuery {
    /// Default 60 (the "ends soon" threshold of the warranty bar).
    within_days: Option<i64>,
}

/// `GET /api/warranties?within_days=60`: devices whose warranty ends within
/// that many days (today included), soonest first. Ended ones are not
/// listed.
pub async fn ending(
    user: ReaderUser,
    State(state): State<AppState>,
    query: Result<Query<EndingQuery>, QueryRejection>,
) -> Result<Json<Vec<Ending>>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let days = q.within_days.unwrap_or(60);
    if !(0..=MAX_WITHIN_DAYS).contains(&days) {
        return Err(ApiError::bad_request(format!(
            "within_days must be between 0 and {MAX_WITHIN_DAYS}"
        )));
    }
    Ok(Json(
        db(&state, move |conn| {
            let today = warranty::today(conn)?;
            let visible = crate::spaces::device_ids(conn, &user.spaces.view())?;
            let mut out = warranty::ending_within(conn, &today, days)?;
            out.retain(|e| visible.contains(&e.device_id));
            Ok(out)
        })
        .await?,
    ))
}

// ------------------------------------------------------------ claim pack --

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimQuery {
    /// Leave prices and repair costs out of the summary.
    #[serde(default)]
    redact_prices: bool,
}

/// A stored file to put into the pack.
struct PackFile {
    /// Folder in the ZIP (`receipt`, `warranty-card`).
    folder: &'static str,
    stem: String,
    ext: &'static str,
    sha256: String,
}

/// Everything the claim pack needs, read in one transaction.
struct ClaimData {
    device: Device,
    brand: Option<String>,
    location: Option<String>,
    attachments: Vec<Attachment>,
    /// Linked documents typed as receipt or warranty card.
    documents: Vec<Document>,
    log: Vec<LogEntry>,
    today: String,
}

fn load_claim(conn: &mut Connection, id: i64) -> Result<ClaimData, ApiError> {
    let tx = conn.transaction()?;
    let device = devices::get(&tx, id)?;
    let brand = match device.brand_id {
        Some(b) => Some(brands::get(&tx, b)?.name),
        None => None,
    };
    let location = match device.location_id {
        Some(l) => Some(locations::get(&tx, l)?.name),
        None => None,
    };
    let documents = documents::for_device(&tx, id)?
        .into_iter()
        .filter(|d| matches!(d.doc_type, DocType::Receipt | DocType::Warranty))
        .collect();
    Ok(ClaimData {
        attachments: warranty::attachments(&tx, id)?,
        log: warranty::log(&tx, id)?,
        today: warranty::today(&tx)?,
        device,
        brand,
        location,
        documents,
    })
}

/// "649.00 EUR" from minor units.
fn money(cents: i64, currency: Option<&str>) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let c = cents.unsigned_abs();
    let amount = format!("{sign}{}.{:02}", c / 100, c % 100);
    match currency {
        Some(cur) => format!("{amount} {cur}"),
        None => amount,
    }
}

fn or_none(v: Option<&str>, none: &str) -> String {
    v.map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(none)
        .to_owned()
}

/// The summary's wording and the files of the pack. `files` lists the ZIP
/// entry names of the receipt and warranty-card files.
fn summary(
    data: &ClaimData,
    redact: bool,
    receipts: &[String],
    cards: &[String],
    photo: Option<&str>,
) -> Summary {
    let d = &data.device;
    let mut device = vec![
        Line::Fact("Device".into(), d.name.clone()),
        Line::Fact(
            "Brand".into(),
            or_none(data.brand.as_deref(), "not recorded"),
        ),
        Line::Fact("Model".into(), or_none(d.model.as_deref(), "not recorded")),
        Line::Fact(
            "Serial number".into(),
            or_none(d.serial.as_deref(), "not recorded"),
        ),
        Line::Fact(
            "Purchase date".into(),
            or_none(d.purchase_date.as_deref(), "not recorded"),
        ),
        Line::Fact(
            "Seller".into(),
            or_none(d.seller.as_deref(), "not recorded"),
        ),
    ];
    if !redact && let Some(c) = d.price_cents {
        device.push(Line::Fact(
            "Price paid".into(),
            money(c, d.currency.as_deref()),
        ));
    }
    if let Some(start) = &d.warranty_start {
        device.push(Line::Fact("Warranty from".into(), start.clone()));
    }
    let end = match &d.warranty_end {
        Some(end) if end.as_str() < data.today.as_str() => format!("{end} (ended)"),
        Some(end) => format!("{end} (active)"),
        None => "not recorded".into(),
    };
    device.push(Line::Fact("Warranty until".into(), end));
    if let Some(notes) = &d.warranty_notes {
        device.push(Line::Fact("Extended warranty".into(), notes.clone()));
    }
    if let Some(loc) = &data.location {
        device.push(Line::Fact("Location".into(), loc.clone()));
    }

    let listed = |files: &[String], none: &str| {
        if files.is_empty() {
            none.to_owned()
        } else {
            format!("attached: {}", files.join(", "))
        }
    };
    let on_file = vec![
        Line::Fact("Receipt".into(), listed(receipts, "no receipt on file")),
        Line::Fact(
            "Warranty card".into(),
            listed(cards, "no warranty card on file"),
        ),
        Line::Fact(
            "Nameplate photo".into(),
            photo.map_or_else(|| "no photo on file".into(), |p| format!("attached: {p}")),
        ),
    ];

    let entries = |kind: LogKind| -> Vec<Line> {
        let mut lines: Vec<Line> = data
            .log
            .iter()
            .rev() // oldest first
            .filter(|e| e.kind == kind)
            .map(|e| {
                let mut text = e.description.clone();
                if let Some(who) = &e.who {
                    text.push_str(&format!(" — {who}"));
                }
                if !redact && let Some(c) = e.cost_cents {
                    text.push_str(&format!(
                        " — cost {}",
                        money(c, e.currency.as_deref().or(d.currency.as_deref()))
                    ));
                }
                Line::Fact(e.date.clone(), text)
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::Text(match kind {
                LogKind::Fault => "No faults recorded.".into(),
                LogKind::Repair => "No repairs recorded.".into(),
                LogKind::Maintenance => "No maintenance recorded.".into(),
            }));
        }
        lines
    };

    Summary {
        title: format!("Warranty claim: {}", d.name),
        subtitle: format!(
            "Prepared on {} with Manual Hive.{}",
            data.today,
            if redact { " Prices left out." } else { "" }
        ),
        photo: None,
        sections: vec![
            Section {
                heading: "Device".into(),
                lines: device,
            },
            Section {
                heading: "Proof of purchase".into(),
                lines: on_file,
            },
            Section {
                heading: "Fault log".into(),
                lines: entries(LogKind::Fault),
            },
            Section {
                heading: "Repair history".into(),
                lines: entries(LogKind::Repair),
            },
            Section {
                heading: "Maintenance history".into(),
                lines: entries(LogKind::Maintenance),
            },
        ],
    }
}

/// Name of the summary inside the ZIP.
pub const SUMMARY_ENTRY: &str = "Warranty claim summary.pdf";

/// Writes the pack into `out` (blocking).
fn write_pack(
    store_dir: &std::path::Path,
    data: &ClaimData,
    redact: bool,
    out: &mut std::fs::File,
    store_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
) -> Result<(), ApiError> {
    // The files, each once, with readable unique names per folder.
    let mut files: Vec<PackFile> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for a in &data.attachments {
        let folder = match a.kind {
            AttachmentKind::Receipt => "receipt",
            AttachmentKind::WarrantyCard => "warranty-card",
            // The nameplate photo goes in as the pack's photo (below).
            AttachmentKind::Nameplate => continue,
        };
        if !seen.insert(a.sha256.clone()) {
            continue;
        }
        let ext = names::extension(&a.mime);
        files.push(PackFile {
            folder,
            stem: names::document_stem(None, &a.filename, ext),
            ext,
            sha256: a.sha256.clone(),
        });
    }
    for doc in &data.documents {
        if !seen.insert(doc.sha256.clone()) {
            continue;
        }
        let ext = names::extension(&doc.mime);
        files.push(PackFile {
            folder: if doc.doc_type == DocType::Receipt {
                "receipt"
            } else {
                "warranty-card"
            },
            stem: names::document_stem(doc.title.as_deref(), &doc.original_filename, ext),
            ext,
            sha256: doc.sha256.clone(),
        });
    }
    // Every file is opened before anything is written, under the store lock:
    // an attachment deleted meanwhile is either fully in the pack
    // (an open file outlives its unlink) or left out and not listed.
    let opened = open_pack_files(store_dir, files);
    let files: Vec<&PackFile> = opened.iter().map(|(f, _)| f).collect();
    let mut claimed: std::collections::HashMap<&str, Claimed> = Default::default();
    let entries: Vec<String> = files
        .iter()
        .map(|f| {
            let name = claimed.entry(f.folder).or_default().file(&f.stem, f.ext);
            format!("{}/{name}", f.folder)
        })
        .collect();
    let receipts: Vec<String> = entries
        .iter()
        .filter(|e| e.starts_with("receipt/"))
        .cloned()
        .collect();
    let cards: Vec<String> = entries
        .iter()
        .filter(|e| e.starts_with("warranty-card/"))
        .cloned()
        .collect();

    // The nameplate photo: the device's first nameplate attachment,
    // else its device photo.
    let nameplate = data
        .attachments
        .iter()
        .find(|a| a.kind == AttachmentKind::Nameplate)
        .map(|a| (a.sha256.as_str(), a.mime.as_str()));
    let device_photo = match (&data.device.photo_sha256, &data.device.photo_mime) {
        (Some(sha), Some(mime)) => Some((sha.as_str(), mime.as_str())),
        _ => None,
    };
    let photo = [nameplate, device_photo]
        .into_iter()
        .flatten()
        .find_map(|(sha, mime)| {
            path_for(store_dir, sha)
                .and_then(|p| std::fs::read(p).ok())
                .map(|bytes| (bytes, format!("nameplate-photo.{}", names::extension(mime))))
        });
    drop(store_guard);
    let mut s = summary(
        data,
        redact,
        &receipts,
        &cards,
        photo.as_ref().map(|(_, n)| n.as_str()),
    );
    s.photo = photo
        .as_ref()
        .and_then(|(bytes, _)| claimsummary::photo(bytes));
    let pdf = claimsummary::render(&s);

    let handles: Vec<std::fs::File> = opened.into_iter().map(|(_, h)| h).collect();
    zip_pack(out, &pdf, photo.as_ref(), handles, &entries).map_err(ApiError::internal)?;
    out.rewind().map_err(ApiError::internal)?;
    Ok(())
}

/// Opens the pack's stored files. A file that is gone (deleted meanwhile,
/// or missing from the store) is left out; so is one that cannot be read,
/// with a warning: the pack still downloads.
fn open_pack_files(
    store_dir: &std::path::Path,
    files: Vec<PackFile>,
) -> Vec<(PackFile, std::fs::File)> {
    files
        .into_iter()
        .filter_map(|f| {
            let path = path_for(store_dir, &f.sha256)?;
            match std::fs::File::open(&path) {
                Ok(h) if h.metadata().is_ok_and(|m| m.is_file()) => Some((f, h)),
                Ok(_) => None,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    tracing::warn!("claim pack: cannot open {}: {e}", path.display());
                    None
                }
            }
        })
        .collect()
}

/// The ZIP itself: the summary (deflated), then the photo and the files
/// (stored: they are compressed formats already).
fn zip_pack(
    out: &mut std::fs::File,
    pdf: &[u8],
    photo: Option<&(Vec<u8>, String)>,
    files: Vec<std::fs::File>,
    entries: &[String],
) -> zip::result::ZipResult<()> {
    let mut zip = ZipWriter::new(std::io::BufWriter::new(out));
    let deflate = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file(SUMMARY_ENTRY, deflate)?;
    zip.write_all(pdf)?;
    if let Some((bytes, name)) = photo {
        zip.start_file(name.as_str(), stored)?;
        zip.write_all(bytes)?;
    }
    for (mut src, entry) in files.into_iter().zip(entries) {
        let size = src.metadata()?.len();
        zip.start_file(
            entry.as_str(),
            stored.large_file(size >= u64::from(u32::MAX)),
        )?;
        std::io::copy(&mut src, &mut zip)?;
    }
    let mut w = zip.finish()?;
    w.flush()?;
    Ok(())
}

/// `GET /api/devices/{id}/claim-pack[?redact_prices=true]`: a ZIP with
/// `Warranty claim summary.pdf` (device facts, serial, purchase date,
/// seller, warranty, what is on file, fault log, repair history), the
/// nameplate photo, and the receipt and warranty-card files (attachments
/// and linked documents typed as receipt or warranty). With
/// `redact_prices` the summary has no price or repair cost (the receipt
/// files themselves are still included: a claim needs them).
pub async fn claim_pack(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    query: Result<Query<ClaimQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let data = db(&state, move |conn| load_claim(conn, id)).await?;
    let store_dir = state.config.store_dir();
    let tmp = state.config.tmp_dir();
    let name = names::segment(&data.device.name, "Device", MAX_STEM_BYTES);
    // Held until the pack's files are open (attachment deletes wait).
    let guard = state.store_lock.clone().lock_owned().await;
    let (file, len) = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&tmp).map_err(ApiError::internal)?;
        // Anonymous: gone from the disk as soon as the download ends.
        let mut file = tempfile::tempfile_in(&tmp).map_err(ApiError::internal)?;
        write_pack(&store_dir, &data, q.redact_prices, &mut file, Some(guard))?;
        let len = file.metadata().map_err(ApiError::internal)?.len();
        Ok::<_, ApiError>((file, len))
    })
    .await
    .map_err(|e| ApiError::internal(format!("claim pack task failed: {e}")))??;
    let file = tokio::fs::File::from_std(file);
    let mut res = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(file)));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(v) = disposition("attachment", &format!("Warranty claim - {name}.zip")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_files_that_are_gone_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let there = "a".repeat(64);
        let gone = "b".repeat(64);
        let path = path_for(dir.path(), &there).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"%PDF-1.4").unwrap();
        let file = |sha: &str| PackFile {
            folder: "receipt",
            stem: sha[..4].to_owned(),
            ext: "pdf",
            sha256: sha.to_owned(),
        };
        let opened = open_pack_files(dir.path(), vec![file(&gone), file(&there)]);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0.sha256, there);
        // An opened file is still readable after it is deleted.
        std::fs::remove_file(&path).unwrap();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut &opened[0].1, &mut bytes).unwrap();
        assert_eq!(bytes, b"%PDF-1.4");
    }

    #[test]
    fn money_and_dispositions() {
        assert_eq!(money(64_900, Some("EUR")), "649.00 EUR");
        assert_eq!(money(5, None), "0.05");
        let v = disposition("attachment", "Kassenbon “Küche”.pdf").unwrap();
        let v = v.to_str().unwrap();
        assert!(
            v.starts_with("attachment; filename=\"Kassenbon _K_che_.pdf\""),
            "{v}"
        );
        assert!(
            v.contains("filename*=UTF-8''Kassenbon%20%E2%80%9CK%C3%BCche"),
            "{v}"
        );
        let v = disposition("attachment", "a\"b\\c.pdf").unwrap();
        assert!(v.to_str().unwrap().contains("filename=\"a_b_c.pdf\""));
    }
}
