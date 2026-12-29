//! Ingest results per document: processing status, pages (text + word
//! boxes), table of contents, page thumbnails, and re-processing.

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use manualhive_core::DocStatus;
use manualhive_core::outline::{self, OutlineEntry};
use manualhive_db::documents;
use manualhive_db::pages::{self, Code, Page, TocEntry};
use manualhive_db::rusqlite::TransactionBehavior;
use manualhive_ingest::pipeline::{self, DocumentStatus, THUMB_WIDTH};
use manualhive_ingest::{IngestError, pdf};

use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use manualhive_search::{MAX_QUERY_LEN, MatchKind};
use serde::{Deserialize, Serialize};

use super::{ApiError, ApiPath, db};
use crate::AppState;
use crate::auth::{EditorUser, ReaderUser};

fn ingest_error(e: IngestError) -> ApiError {
    match e {
        IngestError::Db(e) => e.into(),
        other => ApiError::internal(other),
    }
}

/// `GET /api/documents/{id}/status`: processing state and job progress.
pub async fn status(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<DocumentStatus>, ApiError> {
    let ingest = state.ingest.clone();
    Ok(Json(
        db(&state, move |conn| {
            ingest.status(conn, id).map_err(ingest_error)
        })
        .await?,
    ))
}

fn outline_of(toc: &[TocEntry]) -> Vec<OutlineEntry> {
    toc.iter()
        .map(|e| OutlineEntry {
            level: usize::try_from(e.level).unwrap_or(0),
            title: e.title.clone(),
            page_no: e.page_no,
        })
        .collect()
}

/// `GET /api/documents/{id}/toc`: bookmarks (flat, document order, with
/// `parent_id` and `level`); titles cleaned at read time (symbol-font
/// glyphs, printed page references and hyphenation splits removed, see
/// `manualhive_core::outline`), so existing libraries get the same.
pub async fn toc(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<TocEntry>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            documents::get(conn, id)?;
            let mut toc = pages::toc(conn, id)?;
            let titles = outline::clean_titles(&outline_of(&toc));
            for (e, t) in toc.iter_mut().zip(titles) {
                e.title = t;
            }
            Ok(toc)
        })
        .await?,
    ))
}

/// One chapter shortcut (see [`chapters`]).
#[derive(Debug, Serialize)]
pub struct ChapterEntry {
    /// The table-of-contents entry's id.
    pub id: i64,
    pub title: String,
    pub page_no: i64,
}

/// `GET /api/documents/{id}/chapters`: the outline's chapters worth a
/// shortcut — cleaned, without callouts and front matter, from the
/// shallowest level with enough distinct entries, each title once, in
/// page order (see `manualhive_core::outline::chapters`).
pub async fn chapters(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Vec<ChapterEntry>>, ApiError> {
    Ok(Json(
        db(&state, move |conn| {
            documents::get(conn, id)?;
            let toc = pages::toc(conn, id)?;
            Ok(outline::chapters(&outline_of(&toc))
                .into_iter()
                .map(|c| ChapterEntry {
                    id: toc[c.index].id,
                    title: c.title,
                    page_no: c.page_no,
                })
                .collect())
        })
        .await?,
    ))
}

/// `GET /api/documents/{id}/pages/{n}`: text, word boxes (normalized 0..1,
/// origin top-left), language, page size and error codes of page `n`
/// (1-based).
pub async fn page(
    user: ReaderUser,
    State(state): State<AppState>,
    ApiPath((id, page_no)): ApiPath<(i64, i64)>,
) -> Result<Json<PageResponse>, ApiError> {
    let guest = user.0.via == crate::auth::AuthVia::Lan;
    Ok(Json(
        db(&state, move |conn| {
            let doc = documents::get(conn, id)?;
            let mut page = pages::get(conn, id, page_no)?;
            // A link's page is made of what the owner wrote (title, URL,
            // notes, timestamp labels): for the home network it is rebuilt
            // with those scrubbed.
            if guest
                && doc.kind == manualhive_core::DocKind::Link
                && let Some(text) = crate::lan::guest_page_text(conn, id)?
            {
                page.text = text;
            }
            // A Paperless document's text is the household's own archive
            // (invoices, letters): scrubbed line by line for guests.
            if guest && doc.kind == manualhive_core::DocKind::Paperless {
                page.text = crate::lan::scrub_lines(&page.text);
            }
            let codes = pages::codes(conn, page.id)?;
            Ok(PageResponse { page, codes })
        })
        .await?,
    ))
}

/// A page with the error/status codes found on it.
#[derive(Debug, Serialize)]
pub struct PageResponse {
    #[serde(flatten)]
    pub page: Page,
    /// `{raw, normalized}` in order of appearance (see
    /// `manualhive_core::codes`).
    pub codes: Vec<Code>,
}

#[derive(Debug, Deserialize)]
pub struct MatchesQuery {
    #[serde(default)]
    pub q: String,
}

/// A word box of the page that matches the query.
#[derive(Debug, Serialize)]
pub struct MatchBox {
    /// The stored word without leading/trailing punctuation (the box is
    /// narrowed to match).
    pub t: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub kind: MatchKind,
}

#[derive(Debug, Serialize)]
pub struct MatchesResponse {
    pub query: String,
    pub page_no: i64,
    pub ocr: bool,
    /// Matching word boxes in reading order (coordinates normalized 0..1,
    /// origin top-left, like the page's `words`).
    pub matches: Vec<MatchBox>,
}

/// Punctuation that is trimmed from the ends of a highlighted word.
fn is_edge_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '“' | '”' | '‘' | '’' | '„' | '«' | '»' | '‹' | '›' | '…' | '–' | '—' | '·'
        )
}

/// Rough relative width of a character in a proportional font: enough to
/// place the edge of a trimmed comma or bracket inside a word box.
fn char_weight(c: char) -> f32 {
    match c {
        ',' | '.' | ';' | ':' | '!' | '\'' | '’' | '‘' | '|' | '·' => 0.35,
        '(' | ')' | '[' | ']' | '{' | '}' | '"' | '“' | '”' | '„' | '-' | '/' | '«' | '»' => {
            0.5
        }
        _ => 1.0,
    }
}

/// Trims leading and trailing punctuation from a matched word and narrows
/// its box `x..x+w` accordingly. Word boxes have no per-character
/// positions, so the cut is estimated from character widths. Words that
/// are only punctuation are left alone.
fn trim_punctuation(text: &str, x: f32, w: f32) -> (String, f32, f32) {
    let core = text.trim_matches(is_edge_punctuation);
    if core.is_empty() || core.len() == text.len() {
        return (text.to_owned(), x, w);
    }
    let start = text.len() - text.trim_start_matches(is_edge_punctuation).len();
    let weight = |s: &str| s.chars().map(char_weight).sum::<f32>();
    let total = weight(text);
    let lead = weight(&text[..start]) / total;
    let kept = weight(core) / total;
    (core.to_owned(), x + w * lead, w * kept)
}

/// `GET /api/documents/{id}/pages/{n}/matches?q=`: the page's word boxes
/// that match `q`, classified with the search rules (codes including
/// OCR-confusable spellings, phrases, stems, household synonyms, prefix,
/// fuzzy) so that viewer
/// highlights agree with search hits — also on OCR'd pages, which have no
/// PDF text layer.
pub async fn matches(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath((id, page_no)): ApiPath<(i64, i64)>,
    query: Result<Query<MatchesQuery>, QueryRejection>,
) -> Result<Json<MatchesResponse>, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad_request(e.body_text()))?;
    if q.q.len() > MAX_QUERY_LEN {
        return Err(ApiError::bad_request(format!(
            "the query is too long (at most {MAX_QUERY_LEN} bytes)"
        )));
    }
    let page = db(&state, move |conn| {
        documents::get(conn, id)?;
        Ok(pages::get(conn, id, page_no)?)
    })
    .await?;
    let query = q.q;
    let search = state.search.clone();
    let (query, page, kinds) = tokio::task::spawn_blocking(move || {
        let synonyms = search.synonyms()?;
        let kinds = manualhive_search::match_words(
            &query,
            &page
                .words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>(),
            page.lang.as_deref(),
            &synonyms,
        );
        Ok::<_, manualhive_search::SearchError>((query, page, kinds))
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    let matches = page
        .words
        .into_iter()
        .zip(kinds)
        .filter_map(|(w, k)| {
            k.map(|kind| {
                let (t, x, width) = trim_punctuation(&w.text, w.x, w.w);
                MatchBox {
                    t,
                    x,
                    y: w.y,
                    w: width,
                    h: w.h,
                    kind,
                }
            })
        })
        .collect();
    Ok(Json(MatchesResponse {
        query,
        page_no: page.page_no,
        ocr: page.ocr,
        matches,
    }))
}

/// `GET /api/documents/{id}/pages/{n}/thumb`: a PNG thumbnail (320 px wide),
/// from the cache or rendered on demand.
pub async fn thumb(
    _: ReaderUser,
    State(state): State<AppState>,
    ApiPath((id, page_no)): ApiPath<(i64, i64)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let doc = super::documents::file_document(&state, id).await?;
    let Some(count) = doc.page_count else {
        return Err(if doc.status == DocStatus::Failed {
            ApiError::not_found("the document could not be processed")
        } else {
            ApiError::conflict("the document has not been processed yet")
        });
    };
    if page_no < 1 || page_no > count {
        return Err(ApiError::not_found(format!(
            "page {page_no} does not exist (the document has {count} pages)"
        )));
    }
    let etag = format!("\"{}-{page_no}-w{THUMB_WIDTH}\"", doc.sha256);
    let res = Response::builder()
        .header(header::ETAG, &etag)
        .header(header::CACHE_CONTROL, "private, max-age=86400")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|t| t.trim().trim_start_matches("W/") == etag)
        })
    {
        return res
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .map_err(ApiError::internal);
    }
    let cached = pipeline::thumb_path(&state.config.cache_dir(), &doc.sha256, page_no)
        .filter(|p| p.is_file());
    let path = match cached {
        Some(p) => p,
        None => {
            if !pdf::available() {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "the PDF engine is not installed on the server",
                ));
            }
            let _permit = state
                .render_permits
                .acquire()
                .await
                .map_err(ApiError::internal)?;
            let ingest = state.ingest.clone();
            tokio::task::spawn_blocking(move || ingest.thumbnail(&doc, page_no))
                .await
                .map_err(ApiError::internal)?
                .map_err(|e| match e {
                    IngestError::Pdf(msg) => ApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "unprocessable",
                        format!("cannot render this page: {msg}"),
                    ),
                    other => ApiError::internal(other),
                })?
        }
    };
    let bytes = tokio::fs::read(&path).await.map_err(ApiError::internal)?;
    res.status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .map_err(ApiError::internal)
}

/// `POST /api/documents/{id}/reprocess`: runs the pipeline again (e.g. after
/// a failure or a PDF engine upgrade). 202 with the new status.
pub async fn reprocess(
    _: EditorUser,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<i64>,
) -> Result<(StatusCode, Json<DocumentStatus>), ApiError> {
    let ingest = state.ingest.clone();
    let status = db(&state, move |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match documents::get(&tx, id)?.kind {
            manualhive_core::DocKind::Link => {
                return Err(ApiError::bad_request("a web link has no file to process"));
            }
            manualhive_core::DocKind::Paperless => {
                return Err(ApiError::bad_request(
                    "a Paperless-linked document has no file here to process \
                     (import it to keep a copy)",
                ));
            }
            manualhive_core::DocKind::File => {}
        }
        let queued = pipeline::enqueue_document(&tx, id).map_err(ingest_error)?;
        if queued {
            documents::set_status(&tx, id, DocStatus::Pending, None)?;
        }
        let status = ingest.status(&tx, id).map_err(ingest_error)?;
        tx.commit()?;
        Ok(status)
    })
    .await?;
    state.ingest.notify();
    Ok((StatusCode::ACCEPTED, Json(status)))
}

#[cfg(test)]
mod tests {
    use super::trim_punctuation;

    #[test]
    fn highlight_boxes_drop_edge_punctuation() {
        let (t, x, w) = trim_punctuation("E24,", 0.4, 0.05);
        assert_eq!(t, "E24");
        assert!((x - 0.4).abs() < 1e-6);
        // 3 of 3.35 weight units are kept.
        assert!((w - 0.05 * 3.0 / 3.35).abs() < 1e-6, "{w}");

        let (t, x, w) = trim_punctuation("(“F05”).", 0.2, 0.1);
        assert_eq!(t, "F05");
        assert!(x > 0.2 && x + w < 0.3, "{x} {w}");

        // Inner punctuation stays, and so do words without any.
        assert_eq!(
            trim_punctuation("E-24", 0.1, 0.1),
            ("E-24".into(), 0.1, 0.1)
        );
        assert_eq!(
            trim_punctuation("descale", 0.1, 0.1),
            ("descale".into(), 0.1, 0.1)
        );
        // Only punctuation: unchanged.
        assert_eq!(trim_punctuation("--", 0.1, 0.1), ("--".into(), 0.1, 0.1));
    }
}
