//! Reviewing a document's AI text. Editors and admins only; the
//! home network's guests never reach these routes (they are not in
//! [`crate::lan::LAN_READS`]).
//!
//! * `GET /api/documents/{id}/ai` — the AI text of the document's pages
//!   (summary, keywords, questions per household language) and its
//!   outlines, each with status, provenance (model, prompt version, date),
//!   the grounding drops and a waiting re-run proposal; the skipped pages
//!   and why; whether a re-run can be started.
//! * `PATCH /api/ai/page-texts/{id}` `{summary?, keywords?, questions?,
//!   status?}` — edit (the text becomes `edited` and survives re-runs),
//!   approve (`approved`), hide (`hidden`: never searched) or restore
//!   (`draft`).
//! * `PATCH /api/ai/document-texts/{id}` `{outline?, status?}` — the same
//!   for an outline.
//! * `PATCH /api/ai/figures/{id}` `{description?, labels?, legend?,
//!   status?, generated_at?}` — the same for a figure's description.
//!   Readers and guests see none of a figure's AI text until an
//!   editor approves it (only its box and the labels printed on the
//!   page or in the picture before that): `status: "approved"` needs the
//!   `generated_at` of the text shown (else 409), and an edit makes it
//!   `edited` (an editor's text is trusted; `edited_by` records who).
//!   `risky` (the classifier's items to check carefully) only orders the
//!   review page.
//! * `POST /api/documents/{id}/ai/figures/approve` `{figures: [{id,
//!   generated_at}]}` — "Approve all for this manual": approves exactly the
//!   named unreviewed figures of the document as shown. If any of them
//!   changed since (another `generated_at`, approved, edited, hidden or
//!   gone), nothing is approved: 409.
//! * `POST /api/documents/{id}/ai/rerun` — "re-run with the current
//!   model": 202 (page text with the chat model, figures with the vision
//!   model; either is enough); the results arrive as proposals next to the current text
//!   (the UI shows them as a diff). 409 while an ingest job for the
//!   document is queued or running.
//! * `POST /api/documents/{id}/ai/proposals` `{action: "accept" |
//!   "discard", page_texts?, document_texts?, figures?}` — replace the current text
//!   with the named proposals, or drop them. Each proposal is named as
//!   shown, `{id, generated_at}`: only a row whose proposal has exactly
//!   that `generated_at` is touched (a newer re-run's result for the same
//!   row was never shown), and a request naming none is refused. Accepting
//!   a proposal that
//!   is identical to the current text discards it, so the text keeps its
//!   status.
//!
//! AI text is plain text: it is never rendered as HTML.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use manualhive_db::ai_figures::{self as figstore, Figure, FigureEdit, LegendEntry};
use manualhive_db::ai_text::{
    self as store, DocumentText, OutlineSection, PageEdit, PageText, ProposalPick, ShownProposal,
    TextStatus,
};
use manualhive_db::{ai as aistore, documents, outbound};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiJson, ApiPath, db, write_tx};
use crate::AppState;
use crate::ai::{figures, ingest};
use crate::auth::EditorUser;

pub const MAX_SUMMARY_CHARS: usize = 1000;
pub const MAX_ITEMS: usize = 20;
pub const MAX_ITEM_CHARS: usize = 300;
pub const MAX_SECTIONS: usize = 80;

#[derive(Debug, Serialize)]
pub struct Skipped {
    pub page: i64,
    /// `language`, `boilerplate` or `failed`.
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct DocumentAi {
    pub document_id: i64,
    pub pages: Vec<PageText>,
    pub outlines: Vec<DocumentText>,
    /// The figures, icons and photos found, with their descriptions;
    /// boxes in normalised page coordinates.
    pub figures: Vec<Figure>,
    pub skipped: Vec<Skipped>,
    /// AI ingest may send this document (not a receipt, warranty paper or
    /// link).
    pub eligible: bool,
    /// AI, the ingest feature and a chat or vision model are on.
    pub available: bool,
    /// The model a re-run would use (`<provider id>/<model>`): the chat
    /// model, or the vision model when only that is chosen (figures only).
    pub current_model: Option<String>,
    /// A vision model is chosen too: figures are described and re-run.
    pub vision: bool,
    /// An ingest job for the document is queued or running.
    pub working: bool,
    /// A re-run is queued or running.
    pub rerun_pending: bool,
}

/// `GET /api/documents/{id}/ai`.
pub async fn get(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DocumentAi>, ApiError> {
    Ok(Json(db(&state, move |conn| view(conn, id)).await?))
}

fn view(conn: &manualhive_db::rusqlite::Connection, id: i64) -> Result<DocumentAi, ApiError> {
    documents::get(conn, id)?;
    let s = aistore::get_settings(conn)?;
    let on = outbound::feature_enabled(conn, outbound::AI)? && s.feature_on(ingest::FEATURE);
    let current_model = s
        .roles
        .chat
        .as_ref()
        .or(s.roles.vision.as_ref())
        .map(crate::ai::embed::model_id);
    let (text_working, text_rerun) = store::jobs_active(conn, ingest::KIND, id)?;
    let (fig_working, fig_rerun) = store::jobs_active(conn, figures::KIND, id)?;
    let (working, rerun_pending) = (text_working || fig_working, text_rerun || fig_rerun);
    Ok(DocumentAi {
        document_id: id,
        pages: store::page_texts(conn, id)?,
        outlines: store::document_texts(conn, id)?,
        figures: figstore::figures(conn, id)?,
        skipped: store::skips(conn, id)?
            .into_iter()
            .map(|(page, reason)| Skipped { page, reason })
            .collect(),
        eligible: store::eligible(conn, id)?,
        available: on && current_model.is_some(),
        vision: on && s.roles.vision.is_some(),
        current_model,
        working,
        rerun_pending,
    })
}

fn status_input(s: &str) -> Result<TextStatus, ApiError> {
    match TextStatus::parse(s) {
        Some(TextStatus::Edited) | None => Err(ApiError::bad_request(
            "status must be draft, approved or hidden (text becomes edited by editing it)",
        )),
        Some(t) => Ok(t),
    }
}

/// One line of edited text: trimmed, single spaces, no control characters.
fn line(s: &str, max: usize, what: &str) -> Result<String, ApiError> {
    let clean = s
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if clean.chars().count() > max {
        return Err(ApiError::bad_request(format!(
            "{what} is longer than {max} characters"
        )));
    }
    Ok(clean)
}

fn items(list: Vec<String>, what: &str) -> Result<Vec<String>, ApiError> {
    if list.len() > MAX_ITEMS {
        return Err(ApiError::bad_request(format!("at most {MAX_ITEMS} {what}")));
    }
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let item = line(&item, MAX_ITEM_CHARS, what)?;
        if !item.is_empty() && !out.contains(&item) {
            out.push(item);
        }
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PageTextInput {
    pub summary: Option<String>,
    pub keywords: Option<Vec<String>>,
    pub questions: Option<Vec<String>>,
    pub status: Option<String>,
}

/// `PATCH /api/ai/page-texts/{id}`.
pub async fn update_page_text(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<PageTextInput>,
) -> Result<Json<PageText>, ApiError> {
    let edit = PageEdit {
        summary: input
            .summary
            .as_deref()
            .map(|s| line(s, MAX_SUMMARY_CHARS, "the summary"))
            .transpose()?,
        keywords: input.keywords.map(|k| items(k, "keywords")).transpose()?,
        questions: input.questions.map(|q| items(q, "questions")).transpose()?,
    };
    let status = input.status.as_deref().map(status_input).transpose()?;
    let user_id = user.user.id;
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            if edit.summary.is_some() || edit.keywords.is_some() || edit.questions.is_some() {
                store::edit_page(tx, id, &edit, Some(user_id))?;
            }
            if let Some(s) = status {
                store::set_page_status(tx, id, s)?;
            }
            Ok(store::page_text(tx, id)?)
        })
    })
    .await?;
    state.search.notify();
    Ok(Json(out))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DocumentTextInput {
    pub outline: Option<Vec<OutlineSection>>,
    pub status: Option<String>,
}

/// `PATCH /api/ai/document-texts/{id}`.
pub async fn update_document_text(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<DocumentTextInput>,
) -> Result<Json<DocumentText>, ApiError> {
    let outline = match input.outline {
        None => None,
        Some(list) => {
            if list.len() > MAX_SECTIONS {
                return Err(ApiError::bad_request(format!(
                    "at most {MAX_SECTIONS} sections"
                )));
            }
            let mut out = Vec::with_capacity(list.len());
            for s in list {
                let title = line(&s.title, MAX_ITEM_CHARS, "a section title")?;
                if title.is_empty() || s.from < 1 || s.to < s.from {
                    return Err(ApiError::bad_request(
                        "each section needs a title and pages from ≤ to (from 1)",
                    ));
                }
                out.push(OutlineSection {
                    title,
                    from: s.from,
                    to: s.to,
                });
            }
            Some(out)
        }
    };
    let status = input.status.as_deref().map(status_input).transpose()?;
    let user_id = user.user.id;
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            if let Some(o) = &outline {
                store::edit_outline(tx, id, o, Some(user_id))?;
            }
            if let Some(s) = status {
                store::set_outline_status(tx, id, s)?;
            }
            Ok(store::document_text(tx, id)?)
        })
    })
    .await?;
    state.search.notify();
    Ok(Json(out))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FigureInput {
    pub description: Option<String>,
    pub labels: Option<Vec<String>>,
    pub legend: Option<Vec<LegendEntry>>,
    pub status: Option<String>,
    /// The `generated_at` of the text the editor saw: approving a figure,
    /// or editing an unreviewed one (with all three fields), needs it, so
    /// nothing unseen is shown to readers.
    pub generated_at: Option<i64>,
}

/// `PATCH /api/ai/figures/{id}`.
pub async fn update_figure(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<FigureInput>,
) -> Result<Json<Figure>, ApiError> {
    let legend = match input.legend {
        None => None,
        Some(list) => {
            if list.len() > MAX_ITEMS {
                return Err(ApiError::bad_request(format!(
                    "at most {MAX_ITEMS} legend entries"
                )));
            }
            let mut out: Vec<LegendEntry> = Vec::new();
            for e in list {
                let symbol = line(&e.symbol, MAX_ITEM_CHARS, "a symbol")?;
                let meaning = line(&e.meaning, MAX_ITEM_CHARS, "a meaning")?;
                if symbol.is_empty() || meaning.is_empty() {
                    return Err(ApiError::bad_request(
                        "each legend entry needs a symbol and a meaning",
                    ));
                }
                out.push(LegendEntry { symbol, meaning });
            }
            Some(out)
        }
    };
    let edit = FigureEdit {
        description: input
            .description
            .as_deref()
            .map(|s| line(s, MAX_SUMMARY_CHARS, "the description"))
            .transpose()?,
        labels: input.labels.map(|l| items(l, "labels")).transpose()?,
        legend,
    };
    let status = input.status.as_deref().map(status_input).transpose()?;
    let seen = input.generated_at;
    let user_id = user.user.id;
    let out = db(&state, move |conn| {
        write_tx(conn, |tx| {
            let edits =
                edit.description.is_some() || edit.labels.is_some() || edit.legend.is_some();
            // Approving with the text shown releases all of it, so an edit
            // sent along may then name only the fields it changes (and the
            // figure stays approved).
            if status == Some(TextStatus::Approved) {
                figstore::set_figure_status(tx, id, TextStatus::Approved, seen)?;
            }
            if edits {
                figstore::edit_figure(tx, id, &edit, Some(user_id), seen)?;
            }
            if let Some(s) = status {
                figstore::set_figure_status(tx, id, s, seen)?;
            }
            Ok(figstore::figure(tx, id)?)
        })
    })
    .await?;
    state.search.notify();
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveFiguresInput {
    /// The unreviewed figures the editor saw, each as its id and the
    /// `generated_at` of its text.
    pub figures: Vec<figstore::ShownFigure>,
}

#[derive(Debug, Serialize)]
pub struct FiguresApproved {
    pub approved: usize,
}

/// Most figures in one approve-all request.
const MAX_APPROVE_IDS: usize = 10_000;

/// `POST /api/documents/{id}/ai/figures/approve`.
pub async fn approve_figures(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<ApproveFiguresInput>,
) -> Result<Json<FiguresApproved>, ApiError> {
    if input.figures.is_empty() {
        return Err(ApiError::bad_request(
            "name the figures to approve, as shown",
        ));
    }
    if input.figures.len() > MAX_APPROVE_IDS {
        return Err(ApiError::bad_request("too many figures in one request"));
    }
    let approved = db(&state, move |conn| {
        write_tx(conn, |tx| {
            documents::get(tx, id)?;
            Ok(figstore::approve_all(tx, id, &input.figures)?)
        })
    })
    .await?;
    tracing::info!(by = %user.user.username, document = id, approved, "AI figure text approved");
    state.search.notify();
    Ok(Json(FiguresApproved { approved }))
}

#[derive(Debug, Serialize)]
pub struct RerunQueued {
    pub job_id: i64,
}

/// `POST /api/documents/{id}/ai/rerun`: 202.
pub async fn rerun(
    user: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<(StatusCode, Json<RerunQueued>), ApiError> {
    match ingest::rerun(&state.ai, id).await {
        Ok(job_id) => {
            tracing::info!(by = %user.user.username, document = id, "AI text re-run queued");
            Ok((StatusCode::ACCEPTED, Json(RerunQueued { job_id })))
        }
        Err(ingest::RerunError::Unavailable(m)) => {
            Err(ApiError::conflict(format!("cannot re-run: {m}")))
        }
        Err(ingest::RerunError::Busy) => Err(ApiError::conflict(
            "AI is already working on this document; re-run it once that is done",
        )),
        Err(ingest::RerunError::NotEligible) => Err(ApiError::bad_request(
            "receipts, warranty papers and links are never sent to AI",
        )),
        Err(ingest::RerunError::Db(e)) => Err(e.into()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalsInput {
    /// `accept` or `discard`.
    pub action: String,
    /// The page-text proposals the reviewer saw, each as its row id and
    /// `generated_at` (at least one proposal in all).
    #[serde(default)]
    pub page_texts: Vec<ShownProposal>,
    /// The outline proposals the reviewer saw.
    #[serde(default)]
    pub document_texts: Vec<ShownProposal>,
    /// The figure proposals the reviewer saw.
    #[serde(default)]
    pub figures: Vec<ShownProposal>,
}

/// Most ids in one proposals request.
const MAX_PROPOSAL_IDS: usize = 10_000;

#[derive(Debug, Serialize)]
pub struct ProposalsDone {
    pub changed: usize,
}

/// `POST /api/documents/{id}/ai/proposals`.
pub async fn proposals(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
    ApiJson(input): ApiJson<ProposalsInput>,
) -> Result<Json<ProposalsDone>, ApiError> {
    let accept = match input.action.as_str() {
        "accept" => true,
        "discard" => false,
        _ => return Err(ApiError::bad_request("action must be accept or discard")),
    };
    let n = input.page_texts.len() + input.document_texts.len() + input.figures.len();
    if n == 0 {
        return Err(ApiError::bad_request(
            "name the proposals (page_texts, document_texts, figures) to accept or discard",
        ));
    }
    if n > MAX_PROPOSAL_IDS {
        return Err(ApiError::bad_request("too many proposals in one request"));
    }
    let pick = ProposalPick {
        page_texts: Some(input.page_texts),
        document_texts: Some(input.document_texts),
        figures: Some(input.figures),
    };
    let changed = db(&state, move |conn| {
        write_tx(conn, |tx| {
            documents::get(tx, id)?;
            Ok(if accept {
                store::accept_proposals(tx, id, &pick)?
            } else {
                store::discard_proposals(tx, id, &pick)?
            })
        })
    })
    .await?;
    state.search.notify();
    Ok(Json(ProposalsDone { changed }))
}
