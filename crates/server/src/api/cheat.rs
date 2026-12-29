//! Cheat sheets: `GET /api/devices/{id}/cheat-sheet` (readers;
//! editors get every line with its review state), the printable one-page
//! PDF, editors' line edits and the editor's request for AI key functions.
//! See [`crate::cheat`] for what a sheet holds and who sees which line.

use std::collections::HashSet;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use manualhive_core::domain::Role;
use manualhive_db::cheat_sheets::{self, EditChange};
use manualhive_db::rusqlite::Connection;
use manualhive_db::{devices, settings};
use manualhive_ingest::cheatsheet::{self, Paper};
use manualhive_ingest::pdfwrite::PdfWriter;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::Semaphore;

use super::labels::PUBLIC_BASE_URL;
use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::ai::cheat::{self as aicheat, Requested};
use crate::auth::{AuthVia, CurrentUser, EditorUser, ReaderUser};
use crate::cheat::{self, Audience, Sheet, Source};

/// Cheat sheet PDFs made at once at most (bounded memory on small hosts).
static PDF_SLOTS: Semaphore = Semaphore::const_new(2);

fn audience(user: &CurrentUser, reader_view: bool) -> Audience {
    if user.via == AuthVia::Lan {
        Audience::Guest
    } else if !reader_view && matches!(user.user.role, Role::Editor | Role::Admin) {
        Audience::Editor
    } else {
        Audience::Reader
    }
}

/// The sheet as `audience` sees it.
fn sheet_for(conn: &Connection, id: i64, audience: Audience) -> Result<Sheet, ApiError> {
    let hidden = if audience == Audience::Guest {
        crate::lan::search_exclusions(conn)?
    } else {
        HashSet::new()
    };
    let mut sheet = cheat::build(conn, id, audience, &hidden)?;
    if audience == Audience::Guest {
        // As everywhere for guests: no line, name or title with an amount
        // the owner typed.
        cheat::without_amounts(&mut sheet);
        sheet.name = crate::lan::scrub(&sheet.name);
        sheet.subtitle = crate::lan::scrub(&sheet.subtitle);
        for s in &mut sheet.sections {
            for l in &mut s.lines {
                l.document_title = crate::lan::scrub(&l.document_title);
            }
        }
    }
    Ok(sheet)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ViewParams {
    /// `reader`: an editor sees exactly what readers see (print preview).
    pub view: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CheatSheetView {
    #[serde(flatten)]
    pub sheet: Sheet,
    /// Every line with its review state (editors, not in reader view).
    pub editor: bool,
    /// A LAN guest's sheet (no AI-derived lines).
    pub guest: bool,
    /// The AI key functions' state (editors only).
    pub ai: Option<aicheat::State>,
}

/// `GET /api/devices/{id}/cheat-sheet[?view=reader]`.
pub async fn get(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    query: Result<Query<ViewParams>, QueryRejection>,
) -> Result<Json<CheatSheetView>, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let reader_view = match p.view.as_deref() {
        None | Some("") => false,
        Some("reader") => true,
        Some(_) => return Err(ApiError::bad_request("view must be reader")),
    };
    let current = user.0;
    let who = audience(&current, reader_view);
    Ok(Json(
        db(&state, move |conn| {
            let sheet = sheet_for(conn, id, who)?;
            let ai = (who == Audience::Editor)
                .then(|| aicheat::state(conn, id))
                .transpose()?;
            Ok(CheatSheetView {
                sheet,
                editor: who == Audience::Editor,
                guest: who == Audience::Guest,
                ai,
            })
        })
        .await?,
    ))
}

/// A present field (even `null`) is `Some(..)`; an absent one stays `None`.
fn double<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineChange {
    /// The line's key.
    pub key: String,
    /// The editor's own wording; `null` goes back to the generated text.
    #[serde(default, deserialize_with = "double")]
    pub text: Option<Option<String>>,
    #[serde(default)]
    pub hidden: Option<bool>,
    /// Approve (or withdraw the approval of) the AI-written text.
    #[serde(default)]
    pub approved: Option<bool>,
    /// The generated text the editor saw (needed to approve: 409 when the
    /// text changed meanwhile).
    #[serde(default)]
    pub seen: Option<String>,
    /// Forget what editors did to the line (only alone; also for an edit
    /// whose line is no longer on the sheet, listed in `orphans`).
    #[serde(default)]
    pub discard: bool,
}

/// `PATCH /api/devices/{id}/cheat-sheet/lines`: edit, hide, show or approve
/// one line; answers with the editor's sheet.
pub async fn update_line(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(req): ApiJson<LineChange>,
) -> Result<Json<CheatSheetView>, ApiError> {
    let by = user.0.user.id;
    Ok(Json(
        db(&state, move |conn| {
            write_tx(conn, |tx| {
                devices::get(tx, id)?;
                if req.discard {
                    if req.text.is_some() || req.hidden.is_some() || req.approved.is_some() {
                        return Err(ApiError::bad_request(
                            "discard goes alone, without text, hidden or approved",
                        ));
                    }
                    if !cheat_sheets::discard_edit(tx, id, &req.key)? {
                        return Err(ApiError::not_found("there is no edit of this line"));
                    }
                    return Ok(());
                }
                let Some(cheat::Generated {
                    text: generated,
                    source,
                    ai_document,
                }) = cheat::generated_text(tx, id, &req.key)?
                else {
                    return Err(ApiError::not_found(
                        "this line is not on the device's cheat sheet (any more)",
                    ));
                };
                if let Some(approve) = req.approved {
                    if source != Source::Ai {
                        return Err(ApiError::bad_request(
                            "only AI-written key functions need an approval",
                        ));
                    }
                    if approve && req.seen.as_deref() != Some(generated.as_str()) {
                        return Err(ApiError::conflict(
                            "the AI text changed since you saw it; look at it again",
                        ));
                    }
                }
                cheat_sheets::set_edit_from(
                    tx,
                    id,
                    &req.key,
                    &generated,
                    ai_document,
                    &EditChange {
                        user_text: req.text.clone(),
                        hidden: req.hidden,
                        approved: req.approved,
                    },
                    Some(by),
                )?;
                Ok(())
            })?;
            Ok(CheatSheetView {
                sheet: sheet_for(conn, id, Audience::Editor)?,
                editor: true,
                guest: false,
                ai: Some(aicheat::state(conn, id)?),
            })
        })
        .await?,
    ))
}

#[derive(Debug, Serialize)]
pub struct AiRequested {
    pub result: Requested,
    pub ai: aicheat::State,
}

/// `POST /api/devices/{id}/cheat-sheet/ai`: queues the AI key functions
/// (202); 409 while AI, the feature or the chat model is off.
pub async fn request_ai(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<(StatusCode, Json<AiRequested>), ApiError> {
    db(&state, move |conn| Ok(devices::get(conn, id)?)).await?;
    let result = aicheat::request(&state.ai, id)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if result == Requested::Off {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "ai_off",
            "AI cheat sheets are off: turn on AI, the cheat sheets feature and a chat model \
             (Manage → AI)",
        ));
    }
    let ai = db(&state, move |conn| Ok(aicheat::state(conn, id)?)).await?;
    Ok((StatusCode::ACCEPTED, Json(AiRequested { result, ai })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PdfParams {
    /// `a4` (default) or `letter`.
    pub paper: Option<String>,
}

/// `GET /api/devices/{id}/cheat-sheet.pdf?paper=a4|letter`: the one-page
/// sheet as readers see it (never unapproved AI text, also for editors;
/// LAN guests get no AI-derived line). The QR code opens the device
/// (the saved public address; none without it).
pub async fn pdf(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    query: Result<Query<PdfParams>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(p) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let paper = match p.paper.as_deref() {
        None | Some("") => Paper::A4,
        Some(s) => {
            Paper::parse(s).ok_or_else(|| ApiError::bad_request("paper must be a4 or letter"))?
        }
    };
    let current = user.0;
    let who = match audience(&current, true) {
        Audience::Guest => Audience::Guest,
        _ => Audience::Reader,
    };
    let (sheet, base, household, today) = db(&state, move |conn| {
        let sheet = sheet_for(conn, id, who)?;
        let base = settings::get::<String>(conn, PUBLIC_BASE_URL)?;
        let household =
            settings::get::<crate::handover::Settings>(conn, crate::handover::SETTINGS_KEY)?
                .unwrap_or_default();
        Ok((
            sheet,
            base,
            household.household().to_owned(),
            manualhive_db::maintenance::today(conn)?,
        ))
    })
    .await?;
    let _slot = PDF_SLOTS
        .acquire()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let url = base.map(|b| crate::handover::build::device_url(&b, id));
    let footer = format!("{household} · Printed {today}");
    let print = cheat::print_sheet(&sheet, url, footer, paper);
    let name = sheet.name.clone();
    let bytes = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let page = cheatsheet::page(&print);
        let mut w = PdfWriter::new(std::io::Cursor::new(Vec::new()))?;
        w.add_page(&page)?;
        let out = w.finish(
            &[],
            &[
                ("Title".into(), format!("Cheat sheet: {}", print.name)),
                ("Producer".into(), "Manual Hive".into()),
            ],
        )?;
        Ok(out.into_inner())
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    Response::builder()
        .header(header::CONTENT_TYPE, "application/pdf")
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename=\"Cheat sheet - {}.pdf\"", safe.trim()),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(bytes))
        .map_err(ApiError::internal)
}
