//! AI figures and photos (tables `ai_figures` and
//! `ai_figure_scans`).
//!
//! - **Detection** ([`pages_to_scan`], [`record_scan`]): the figures of a
//!   page (image objects, regions of a scan with little text, the whole
//!   picture of a photo) are stored with their box, normalized to 0..1 of
//!   the page as displayed; the page is marked as looked at, also when it
//!   has none (a born-digital page of text alone is never sent).
//! - **Description** ([`store_figure`]): a vision model's grounded result
//!   (description, labels as printed, symbol legend) with its provenance;
//!   written like [`crate::ai_text::store_page`]: a background run fills an
//!   undescribed figure or replaces an unreviewed draft, everything else
//!   gets a proposal.
//! - **Review** ([`edit_figure`], [`set_figure_status`]; proposals through
//!   [`crate::ai_text::accept_proposals`]): as for page text.
//! - **Approval before readers**: readers and guests see no
//!   AI-written figure text (description, legend, labels) until an editor
//!   approves the figure ([`set_figure_status`], [`approve_all`]: only the
//!   text the editor saw, else a conflict) or edits it (an editor's own
//!   text is trusted). Of an unreviewed figure they get its box and its
//!   [`Figure::printed`] labels only (found verbatim in the page text, its
//!   OCR or the figure's OCR). What readers may see is one rule:
//!   [`READER_VISIBLE_SQL`] (which figures exist for them) and
//!   [`READER_TEXT_SQL`] (whose AI text they may read), applied in one
//!   place, [`INDEX_FIGURE_ROWS_SQL`], from which search, meaning search
//!   (the `ai` chunks), the offline export and anything that retrieves
//!   from those later (Ask) are built; the viewer's figure highlight
//!   ([`visible_boxes`]) uses [`READER_VISIBLE_SQL`]. Unreviewed text is
//!   indexed apart for editors only ([`crate::ai_text::AiIndexText::review`]).
//!   [`Figure::risky`] (from the classifier of `ai/held.rs`) only orders
//!   and marks the review queue.
//!
//! Triggers keep the search index and the meaning-search chunk in step
//! (migration 0022).

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::ai_text::{ELIGIBLE, Proposal, Provenance, Stored, TextStatus, Write};
use crate::{DbError, Json, NOW_MS, Result, affected, found, now_ms};

/// How a figure was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FigureKind {
    /// An image object of a born-digital PDF.
    Image,
    /// A region of a scanned page with little text.
    Region,
    /// A photo or scanned note uploaded as a document (the whole picture).
    Photo,
}

impl FigureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FigureKind::Image => "image",
            FigureKind::Region => "region",
            FigureKind::Photo => "photo",
        }
    }

    pub fn parse(s: &str) -> Option<FigureKind> {
        Some(match s {
            "image" => FigureKind::Image,
            "region" => FigureKind::Region,
            "photo" => FigureKind::Photo,
            _ => return None,
        })
    }
}

impl rusqlite::types::FromSql for FigureKind {
    fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        let s = v.as_str()?;
        FigureKind::parse(s).ok_or_else(|| {
            rusqlite::types::FromSqlError::Other(format!("unknown figure kind {s}").into())
        })
    }
}

/// A box on a page, normalized to 0..1 of the page as displayed (origin
/// top-left), like the word boxes of `pages.words`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FigureBox {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl FigureBox {
    /// The box clamped to the page; `None` when nothing of it is left.
    pub fn clamped(self) -> Option<FigureBox> {
        let c = |v: f64| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let b = FigureBox {
            x0: c(self.x0.min(self.x1)),
            y0: c(self.y0.min(self.y1)),
            x1: c(self.x0.max(self.x1)),
            y1: c(self.y0.max(self.y1)),
        };
        (b.x1 - b.x0 > 1e-4 && b.y1 - b.y0 > 1e-4).then_some(b)
    }

    pub fn area(&self) -> f64 {
        (self.x1 - self.x0).max(0.0) * (self.y1 - self.y0).max(0.0)
    }
}

/// A symbol of a legend and what it means, as printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegendEntry {
    /// What the symbol shows, in words ("snowflake").
    pub symbol: String,
    /// What it means, as the page says ("Super freeze").
    pub meaning: String,
}

/// What a vision model says about a figure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureContent {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub legend: Vec<LegendEntry>,
}

impl FigureContent {
    pub fn is_empty(&self) -> bool {
        self.description.trim().is_empty() && self.labels.is_empty() && self.legend.is_empty()
    }
}

/// [`READER_VISIBLE_SQL`] as a literal (for `concat!`).
macro_rules! reader_visible {
    () => {
        "f.model IS NOT NULL AND f.status <> 'hidden'"
    };
}

/// [`READER_TEXT_SQL`] as a literal (for `concat!`).
macro_rules! reader_text {
    () => {
        "f.status IN ('approved', 'edited')"
    };
}

/// The rule (SQL over `ai_figures f`) for the figures readers may know of
/// at all: described and not hidden. Of these they see the box and the
/// [`Figure::printed`] labels; the AI-written text only with
/// [`READER_TEXT_SQL`] too.
pub const READER_VISIBLE_SQL: &str = reader_visible!();

/// The rule (SQL over `ai_figures f`, on top of [`READER_VISIBLE_SQL`])
/// for the figures whose AI-written text (description, labels, legend)
/// readers may see: an editor approved or edited it.
pub const READER_TEXT_SQL: &str = reader_text!();

/// A figure with its AI text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Figure {
    pub id: i64,
    pub page_id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub ord: i64,
    pub kind: FigureKind,
    #[serde(rename = "box")]
    pub bbox: FigureBox,
    pub ocr_text: String,
    pub lang: Option<String>,
    pub description: String,
    pub labels: Vec<String>,
    pub legend: Vec<LegendEntry>,
    /// The labels found verbatim in the page text/OCR or the figure's OCR
    /// when the answer was stored (a subset of `labels`): printed text,
    /// which readers see before an editor approves the figure.
    pub printed: Vec<String>,
    /// The items the classifier would have an editor check most carefully
    /// (a negation or an instruction; copies of items above). Only orders
    /// and marks the review queue. `None` when there are none.
    pub risky: Option<FigureContent>,
    pub status: TextStatus,
    /// `None` until the figure is described.
    pub model: Option<String>,
    pub prompt_version: Option<i64>,
    pub generated_at: Option<i64>,
    pub dropped: i64,
    /// The model's answer for it was unusable (it is not asked again until
    /// a re-run).
    pub failed: bool,
    pub edited_by: Option<i64>,
    pub edited_at: Option<i64>,
    pub proposal: Option<Proposal>,
}

const COLS: &str = "id, page_id, document_id, page_no, ord, kind, x0, y0, x1, y1, ocr_text, lang,
     description, labels, legend, status, model, prompt_version, generated_at, dropped, failed,
     edited_by, edited_at, proposal, risky, printed";

fn row(r: &Row<'_>) -> rusqlite::Result<Figure> {
    Ok(Figure {
        id: r.get(0)?,
        page_id: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        ord: r.get(4)?,
        kind: r.get(5)?,
        bbox: FigureBox {
            x0: r.get(6)?,
            y0: r.get(7)?,
            x1: r.get(8)?,
            y1: r.get(9)?,
        },
        ocr_text: r.get(10)?,
        lang: r.get(11)?,
        description: r.get(12)?,
        labels: r.get::<_, Json<Vec<String>>>(13)?.0,
        legend: r.get::<_, Json<Vec<LegendEntry>>>(14)?.0,
        status: r.get(15)?,
        model: r.get(16)?,
        prompt_version: r.get(17)?,
        generated_at: r.get(18)?,
        dropped: r.get(19)?,
        failed: r.get(20)?,
        edited_by: r.get(21)?,
        edited_at: r.get(22)?,
        proposal: r.get::<_, Option<Json<Proposal>>>(23)?.map(|j| j.0),
        risky: r.get::<_, Option<Json<FigureContent>>>(24)?.map(|j| j.0),
        printed: r.get::<_, Json<Vec<String>>>(25)?.0,
    })
}

/// The figures of a document, in page and reading order.
pub fn figures(conn: &Connection, document_id: i64) -> Result<Vec<Figure>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM ai_figures WHERE document_id = ?1 ORDER BY page_no, ord"
    ))?;
    let rows = stmt.query_map([document_id], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn figure(conn: &Connection, id: i64) -> Result<Figure> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM ai_figures WHERE id = ?1"),
            [id],
            row,
        ),
        "figure",
    )
}

/// The boxes of the named figures readers may know of
/// ([`READER_VISIBLE_SQL`]; for search hits, which name a figure only when
/// text readers may search matched it).
pub fn visible_boxes(
    conn: &Connection,
    ids: &[i64],
) -> Result<std::collections::HashMap<i64, FigureBox>> {
    let mut out = std::collections::HashMap::new();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT f.x0, f.y0, f.x1, f.y1 FROM ai_figures f WHERE f.id = ?1 AND {READER_VISIBLE_SQL}"
    ))?;
    for &id in ids {
        if let Some(b) = crate::optional(stmt.query_row([id], |r| {
            Ok(FigureBox {
                x0: r.get(0)?,
                y0: r.get(1)?,
                x1: r.get(2)?,
                y1: r.get(3)?,
            })
        }))? {
            out.insert(id, b);
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ detection --

/// A page whose figures were not looked for yet.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanPage {
    pub page_id: i64,
    pub document_id: i64,
    pub page_no: i64,
    /// The document is a picture (a photo or scanned note).
    pub photo: bool,
    /// Its text came from OCR (a scanned page).
    pub ocr: bool,
    pub has_text_layer: bool,
    /// The page's word boxes (`pages.words`, JSON).
    pub words: String,
    /// The page's language and text (for the skip rules of AI ingest).
    pub lang: Option<String>,
    pub text: String,
}

/// Up to `limit` pages of finished, eligible documents (files, not
/// receipts or warranty papers) whose figures were not looked for, by
/// document and page.
pub fn pages_to_scan(conn: &Connection, limit: usize) -> Result<Vec<ScanPage>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT p.id, p.document_id, p.page_no, d.mime LIKE 'image/%', p.ocr, p.has_text_layer,
                p.words, p.lang, p.text
         FROM pages p JOIN documents d ON d.id = p.document_id
         WHERE {ELIGIBLE}
           AND NOT EXISTS (SELECT 1 FROM ai_figure_scans s WHERE s.page_id = p.id)
         ORDER BY p.document_id, p.page_no LIMIT ?1"
    ))?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
        Ok(ScanPage {
            page_id: r.get(0)?,
            document_id: r.get(1)?,
            page_no: r.get(2)?,
            photo: r.get(3)?,
            ocr: r.get(4)?,
            has_text_layer: r.get(5)?,
            words: r.get(6)?,
            lang: r.get(7)?,
            text: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Intersection over union of two boxes (0..1).
fn overlap(a: &FigureBox, b: &FigureBox) -> f64 {
    let w = (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0);
    let h = (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0);
    let inter = w * h;
    let union = a.area() + b.area() - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

/// A detected figure, before it is described.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NewFigure {
    pub kind: FigureKind,
    pub bbox: FigureBox,
}

/// Records what detection found on a page (also nothing). Figures already
/// stored for the page stay as they are: a found figure that mostly covers
/// one of them (after a reprocess, see migration 0022) is not added again,
/// and new ones are numbered after them.
pub fn record_scan(conn: &Connection, page_id: i64, found: &[NewFigure]) -> Result<usize> {
    if !crate::ai_text::page_readable(conn, page_id)? {
        // Retyped to a receipt or warranty paper (or turned into a link)
        // since it was picked: nothing is recorded (migration 0029).
        return Ok(0);
    }
    let mut stmt = conn.prepare("SELECT ord, x0, y0, x1, y1 FROM ai_figures WHERE page_id = ?1")?;
    let mut next_ord: i64 = 0;
    let mut have: Vec<FigureBox> = Vec::new();
    for r in stmt.query_map([page_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            FigureBox {
                x0: r.get(1)?,
                y0: r.get(2)?,
                x1: r.get(3)?,
                y1: r.get(4)?,
            },
        ))
    })? {
        let (ord, b) = r?;
        next_ord = next_ord.max(ord + 1);
        have.push(b);
    }
    let mut stored = 0;
    for f in found {
        let Some(b) = f.bbox.clamped() else { continue };
        if have.iter().any(|h| overlap(h, &b) >= 0.5) {
            continue;
        }
        stored += conn.execute(
            "INSERT OR IGNORE INTO ai_figures (page_id, document_id, page_no, ord, kind, x0, y0,
                 x1, y1)
             SELECT id, document_id, page_no, ?2, ?3, ?4, ?5, ?6, ?7 FROM pages WHERE id = ?1",
            params![page_id, next_ord, f.kind.as_str(), b.x0, b.y0, b.x1, b.y1],
        )?;
        next_ord += 1;
        have.push(b);
    }
    let n = conn.execute(
        "INSERT INTO ai_figure_scans (page_id, document_id, figures)
         SELECT id, document_id, ?2 FROM pages WHERE id = ?1
         ON CONFLICT (page_id) DO UPDATE SET figures = excluded.figures, at = excluded.at",
        params![page_id, i64::try_from(stored).unwrap_or(i64::MAX)],
    )?;
    affected(n, "page")?;
    Ok(stored)
}

/// A document with figures waiting for a description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFigures {
    pub document_id: i64,
    /// Highest id of the figures waiting.
    pub max_figure_id: i64,
    pub waiting: i64,
    /// The document belongs to a favorite or has pinned pages.
    pub preferred: bool,
}

/// The documents with figures that are neither described nor failed.
pub fn pending_documents(conn: &Connection) -> Result<Vec<PendingFigures>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT f.document_id, max(f.id), count(*),
                EXISTS (SELECT 1 FROM favorites fa WHERE fa.document_id = f.document_id)
                OR EXISTS (SELECT 1 FROM favorites fa JOIN device_documents dd
                             ON dd.device_id = fa.device_id
                           WHERE dd.document_id = f.document_id)
                OR EXISTS (SELECT 1 FROM pinned_pages pp WHERE pp.document_id = f.document_id)
         FROM ai_figures f JOIN documents d ON d.id = f.document_id
         WHERE {ELIGIBLE} AND f.model IS NULL AND f.failed = 0
         GROUP BY f.document_id ORDER BY f.document_id"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(PendingFigures {
            document_id: r.get(0)?,
            max_figure_id: r.get(1)?,
            waiting: r.get(2)?,
            preferred: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Stores the OCR text of a figure's crop.
pub fn set_ocr_text(conn: &Connection, id: i64, text: &str) -> Result<()> {
    let text: String = text.chars().take(4000).collect();
    let n = conn.execute(
        &format!("UPDATE ai_figures SET ocr_text = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        params![id, text],
    )?;
    affected(n, "figure")
}

/// Records that a figure's answer was unusable: it is not asked again
/// until a re-run.
pub fn fail_figure(conn: &Connection, id: i64) -> Result<()> {
    let n = conn.execute(
        &format!("UPDATE ai_figures SET failed = 1, updated_at = {NOW_MS} WHERE id = ?1"),
        [id],
    )?;
    affected(n, "figure")
}

/// `risky` as stored: `None` when it holds nothing.
fn risky_json(risky: &FigureContent) -> Result<Option<String>> {
    Ok(if risky.is_empty() {
        None
    } else {
        Some(serde_json::to_string(risky)?)
    })
}

/// `printed` kept to the labels that are there (case aside).
fn printed_of(printed: &[String], labels: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in printed {
        if labels.iter().any(|l| l == p) && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// A vision model's grounded answer for a figure, as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureAnswer {
    /// All of its text (readers see it once an editor approves it).
    pub content: FigureContent,
    /// The labels of `content` found verbatim in the page text/OCR or the
    /// figure's OCR (see [`Figure::printed`]); others are dropped.
    pub printed: Vec<String>,
    /// The items to check most carefully (see [`Figure::risky`]).
    pub risky: FigureContent,
}

/// [`store_answer`] of text alone: no label counts as printed, nothing is
/// marked risky.
pub fn store_figure(
    conn: &Connection,
    id: i64,
    lang: &str,
    content: &FigureContent,
    prov: &Provenance,
    dropped: i64,
    how: Write,
) -> Result<Stored> {
    let answer = FigureAnswer {
        content: content.clone(),
        ..FigureAnswer::default()
    };
    store_answer(conn, id, lang, &answer, prov, dropped, how)
}

/// Stores a vision model's grounded result for a figure (see [`Write`]):
/// an undescribed figure is filled, an unreviewed draft replaced (by a
/// background run); reviewed or hidden text, and every described figure on
/// a re-run, gets a proposal instead. Either way it is a `draft` (or
/// keeps its reviewed text): readers see its printed labels only until an
/// editor approves it.
pub fn store_answer(
    conn: &Connection,
    id: i64,
    lang: &str,
    answer: &FigureAnswer,
    prov: &Provenance,
    dropped: i64,
    how: Write,
) -> Result<Stored> {
    let cur = figure(conn, id)?;
    if !crate::ai_text::readable(conn, cur.document_id)? {
        return Ok(Stored::Unreadable);
    }
    let content = &answer.content;
    let labels = serde_json::to_string(&content.labels)?;
    let legend = serde_json::to_string(&content.legend)?;
    let printed = printed_of(&answer.printed, &content.labels);
    let risky_text = risky_json(&answer.risky)?;
    let printed_text = serde_json::to_string(&printed)?;
    let fill = |stored: Stored| -> Result<Stored> {
        conn.execute(
            &format!(
                "UPDATE ai_figures SET lang = ?2, description = ?3, labels = ?4, legend = ?5,
                     model = ?6, prompt_version = ?7, generated_at = ?8, dropped = ?9, failed = 0,
                     risky = ?10, printed = ?11, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![
                id,
                lang,
                content.description,
                labels,
                legend,
                prov.model,
                prov.prompt_version,
                prov.generated_at,
                dropped,
                risky_text,
                printed_text
            ],
        )?;
        Ok(stored)
    };
    match (&cur.model, cur.status, &cur.proposal) {
        (None, ..) => fill(Stored::Inserted),
        (Some(_), TextStatus::Draft, None) if how == Write::Background => fill(Stored::Replaced),
        _ => {
            let p = Proposal {
                provenance: prov.clone(),
                dropped,
                content: serde_json::json!({
                    "lang": lang,
                    "description": content.description,
                    "labels": content.labels,
                    "legend": content.legend,
                    "printed": printed,
                    "risky": answer.risky,
                }),
            };
            conn.execute(
                &format!(
                    "UPDATE ai_figures SET proposal = ?2, failed = 0, updated_at = {NOW_MS}
                     WHERE id = ?1"
                ),
                params![id, serde_json::to_string(&p)?],
            )?;
            Ok(Stored::Proposed)
        }
    }
}

/// A person's change of a figure's AI text (absent fields stay).
#[derive(Debug, Clone, Default)]
pub struct FigureEdit {
    pub description: Option<String>,
    pub labels: Option<Vec<String>>,
    pub legend: Option<Vec<LegendEntry>>,
}

/// Edits a figure's AI text: it becomes `edited` (never overwritten by a
/// background run) and readers see it: an editor's own text is trusted.
/// Only a described figure can be edited. The risky marks of each
/// field given go, and printed labels the editor removed are no longer
/// counted as printed.
///
/// Editing an unreviewed figure (`draft` or `hidden`) shows readers all
/// of its text, so it needs the `generated_at` the editor saw
/// as `seen` (a conflict otherwise: a background run replaced the text)
/// and every field (description, labels and legend): an edit never
/// publishes AI text the editor did not send back.
pub fn edit_figure(
    conn: &Connection,
    id: i64,
    e: &FigureEdit,
    user_id: Option<i64>,
    seen: Option<i64>,
) -> Result<()> {
    let cur = figure(conn, id)?;
    if cur.model.is_none() {
        return Err(DbError::Invalid(
            "this figure has not been described yet".into(),
        ));
    }
    if !matches!(cur.status, TextStatus::Approved | TextStatus::Edited) {
        if seen.is_none() || seen != cur.generated_at {
            return Err(changed_since_shown());
        }
        if e.description.is_none() || e.labels.is_none() || e.legend.is_none() {
            return Err(DbError::Invalid(
                "editing an unreviewed figure needs its description, labels and legend as \
                 reviewed"
                    .into(),
            ));
        }
    }
    let mut risky = cur.risky.unwrap_or_default();
    if e.description.is_some() {
        risky.description.clear();
    }
    if e.labels.is_some() {
        risky.labels.clear();
    }
    if e.legend.is_some() {
        risky.legend.clear();
    }
    let description = e.description.clone().unwrap_or(cur.description);
    let labels = e.labels.clone().unwrap_or(cur.labels);
    let legend = e.legend.clone().unwrap_or(cur.legend);
    let printed = printed_of(&cur.printed, &labels);
    let n = conn.execute(
        &format!(
            "UPDATE ai_figures SET description = ?2, labels = ?3, legend = ?4, status = 'edited',
                 edited_by = ?5, edited_at = ?6, risky = ?7, printed = ?8, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            description,
            serde_json::to_string(&labels)?,
            serde_json::to_string(&legend)?,
            user_id,
            now_ms(),
            risky_json(&risky)?,
            serde_json::to_string(&printed)?
        ],
    )?;
    affected(n, "figure")
}

/// The refusal when the text an editor approves is not the one shown.
fn changed_since_shown() -> DbError {
    DbError::Conflict(
        "this figure's text changed since it was shown; reload and review it again".into(),
    )
}

/// Approves, hides or restores (`draft`) a figure's AI text. Approving
/// shows it to readers, so it needs the `generated_at` the editor
/// saw as `seen`: when the figure's text is not that one any more (a
/// background run replaced it), approval is refused, so nothing unseen
/// is released.
pub fn set_figure_status(
    conn: &Connection,
    id: i64,
    status: TextStatus,
    seen: Option<i64>,
) -> Result<()> {
    if status == TextStatus::Approved {
        let cur = figure(conn, id)?;
        if cur.model.is_none() {
            return Err(DbError::Invalid(
                "this figure has not been described yet".into(),
            ));
        }
        if seen.is_none() || seen != cur.generated_at {
            return Err(changed_since_shown());
        }
    }
    crate::ai_text::set_status_of(conn, "ai_figures", id, status, "figure")
}

/// A figure's text as an editor saw it: its id and `generated_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShownFigure {
    pub id: i64,
    pub generated_at: i64,
}

/// "Approve all for this manual": approves exactly the named
/// figures of `document_id`, each with the text the editor saw. Every one
/// must be an unreviewed (`draft`) figure of the document whose text is
/// still that one; otherwise nothing is approved (a conflict: the caller's
/// transaction rolls back). Returns how many were approved.
pub fn approve_all(conn: &Connection, document_id: i64, shown: &[ShownFigure]) -> Result<usize> {
    // Each figure once: a repeated id is a malformed request,
    // not a change since it was shown.
    let mut ids: Vec<i64> = shown.iter().map(|s| s.id).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return Err(DbError::Invalid("a figure is named more than once".into()));
    }
    let mut n = 0;
    for s in shown {
        let cur = match figure(conn, s.id) {
            Ok(f) => f,
            Err(DbError::NotFound(_)) => return Err(changed_since_shown()),
            Err(e) => return Err(e),
        };
        if cur.document_id != document_id
            || cur.model.is_none()
            || cur.status != TextStatus::Draft
            || cur.generated_at != Some(s.generated_at)
        {
            return Err(changed_since_shown());
        }
        crate::ai_text::set_status_of(conn, "ai_figures", s.id, TextStatus::Approved, "figure")?;
        n += 1;
    }
    Ok(n)
}

/// Replaces a figure's text with its proposal (see
/// [`crate::ai_text::accept_proposals`]). Returns whether it changed.
pub(crate) fn accept(conn: &Connection, id: i64, p: &Proposal) -> Result<bool> {
    let lang = p
        .content
        .get("lang")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("en")
        .to_owned();
    let c: FigureContent = serde_json::from_value(p.content.clone())?;
    let risky: FigureContent = match p.content.get("risky") {
        Some(h) if !h.is_null() => serde_json::from_value(h.clone())?,
        _ => FigureContent::default(),
    };
    let printed: Vec<String> = match p.content.get("printed") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())?,
        _ => Vec::new(),
    };
    let printed = printed_of(&printed, &c.labels);
    let cur = figure(conn, id)?;
    if (&cur.description, &cur.labels, &cur.legend) == (&c.description, &c.labels, &c.legend) {
        conn.execute(
            &format!("UPDATE ai_figures SET proposal = NULL, updated_at = {NOW_MS} WHERE id = ?1"),
            [id],
        )?;
        return Ok(false);
    }
    conn.execute(
        &format!(
            "UPDATE ai_figures SET lang = ?2, description = ?3, labels = ?4, legend = ?5,
                 model = ?6, prompt_version = ?7, generated_at = ?8, dropped = ?9,
                 status = 'draft', edited_by = NULL, edited_at = NULL, proposal = NULL,
                 risky = ?10, printed = ?11, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            lang,
            c.description,
            serde_json::to_string(&c.labels)?,
            serde_json::to_string(&c.legend)?,
            p.provenance.model,
            p.provenance.prompt_version,
            p.provenance.generated_at,
            p.dropped,
            risky_json(&risky)?,
            serde_json::to_string(&printed)?
        ],
    )?;
    Ok(true)
}

/// A figure as AI ingest sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct IngestFigure {
    pub id: i64,
    pub page_id: i64,
    pub page_no: i64,
    pub kind: FigureKind,
    pub bbox: FigureBox,
    /// The page's text (or OCR).
    pub page_text: String,
    pub ocr_text: String,
    pub described: bool,
    pub failed: bool,
    /// Newest `generated_at` of its text or proposal (0: none).
    pub generated_at: i64,
}

/// The figures of a document with their state, in page and reading order.
pub fn ingest_figures(conn: &Connection, document_id: i64) -> Result<Vec<IngestFigure>> {
    let mut stmt = conn.prepare(
        "SELECT f.id, f.page_id, f.page_no, f.kind, f.x0, f.y0, f.x1, f.y1, p.text, f.ocr_text,
                f.model IS NOT NULL, f.failed,
                max(ifnull(f.generated_at, 0),
                    ifnull(json_extract(f.proposal, '$.generated_at'), 0))
         FROM ai_figures f JOIN pages p ON p.id = f.page_id
         WHERE f.document_id = ?1 ORDER BY f.page_no, f.ord",
    )?;
    let rows = stmt.query_map([document_id], |r| {
        Ok(IngestFigure {
            id: r.get(0)?,
            page_id: r.get(1)?,
            page_no: r.get(2)?,
            kind: r.get(3)?,
            bbox: FigureBox {
                x0: r.get(4)?,
                y0: r.get(5)?,
                x1: r.get(6)?,
                y1: r.get(7)?,
            },
            page_text: r.get(8)?,
            ocr_text: r.get(9)?,
            described: r.get(10)?,
            failed: r.get(11)?,
            generated_at: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Figures at a glance (Manage › AI).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FigureCounts {
    /// Figures with AI text.
    pub figures_done: i64,
    /// Figures waiting for a description.
    pub figures_waiting: i64,
    /// Figures whose answer was unusable.
    pub figures_failed: i64,
    /// Pages still to be looked at for figures.
    pub figure_pages_waiting: i64,
}

pub fn counts(conn: &Connection) -> Result<FigureCounts> {
    let mut c = FigureCounts::default();
    conn.query_row(
        &format!(
            "SELECT ifnull(sum(f.model IS NOT NULL), 0),
                    ifnull(sum(f.model IS NULL AND f.failed = 0), 0),
                    ifnull(sum(f.model IS NULL AND f.failed = 1), 0)
             FROM ai_figures f JOIN documents d ON d.id = f.document_id WHERE {ELIGIBLE}"
        ),
        [],
        |r| {
            c.figures_done = r.get(0)?;
            c.figures_waiting = r.get(1)?;
            c.figures_failed = r.get(2)?;
            Ok(())
        },
    )?;
    c.figure_pages_waiting = conn.query_row(
        &format!(
            "SELECT count(*) FROM pages p JOIN documents d ON d.id = p.document_id
             WHERE {ELIGIBLE}
               AND NOT EXISTS (SELECT 1 FROM ai_figure_scans s WHERE s.page_id = p.id)"
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(c)
}

/// SQL expression (over `pages p`) for the figure text of a page, the one
/// place the reader rule is applied to it: a JSON array, per figure
/// readers may know of ([`READER_VISIBLE_SQL`]), of `[id, lang, kind,
/// description, labels, legend, review]`. The three text columns are what
/// readers may see: all of it once an editor approved or edited it
/// ([`READER_TEXT_SQL`]), else no description, no legend and the
/// [`Figure::printed`] labels only. `review` is the whole text of an
/// unreviewed figure (`{"description", "labels", "legend"}`, else
/// `null`), indexed for editors only and never chunked or exported.
pub(crate) const INDEX_FIGURE_ROWS_SQL: &str = concat!(
    "(SELECT json_group_array(json_array(f.id, ifnull(f.lang, ''), f.kind,
        CASE WHEN ",
    reader_text!(),
    " THEN f.description ELSE '' END,
        CASE WHEN ",
    reader_text!(),
    " THEN f.labels ELSE f.printed END,
        CASE WHEN ",
    reader_text!(),
    " THEN f.legend ELSE '[]' END,
        CASE WHEN ",
    reader_text!(),
    " THEN NULL ELSE json_object('description', f.description,
                                     'labels', json(f.labels), 'legend', json(f.legend)) END))
        FROM ai_figures f
       WHERE f.page_id = p.id AND ",
    reader_visible!(),
    ")"
);

/// The searchable text of one figure: its description, then its labels,
/// then its legend as `symbol: meaning` lines.
pub fn figure_text(c: &FigureContent) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !c.description.trim().is_empty() {
        parts.push(c.description.trim().to_owned());
    }
    let labels: Vec<&str> = c
        .labels
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if !labels.is_empty() {
        parts.push(labels.join(", "));
    }
    for e in &c.legend {
        let (s, m) = (e.symbol.trim(), e.meaning.trim());
        if !s.is_empty() || !m.is_empty() {
            parts.push(format!("{s}: {m}"));
        }
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_text::{ProposalPick, ShownProposal, accept_proposals};

    fn setup() -> (Connection, i64, i64) {
        let conn = crate::open_in_memory().unwrap();
        let doc = crate::documents::insert_or_get(
            &conn,
            &crate::documents::NewDocument {
                space_id: crate::spaces::DEFAULT_SPACE_ID,
                sha256: format!("{:064x}", 7),
                size: 10,
                mime: "application/pdf".into(),
                original_filename: "a.pdf".into(),
                title: None,
                doc_type: manualhive_core::DocType::Manual,
                provenance: Default::default(),
            },
        )
        .unwrap()
        .0
        .id;
        conn.execute(
            "INSERT INTO pages (document_id, page_no, text) VALUES (?1, 1, 'Super freeze')",
            [doc],
        )
        .unwrap();
        conn.execute("UPDATE documents SET status = 'ready' WHERE id = ?1", [doc])
            .unwrap();
        let page: i64 = conn
            .query_row("SELECT id FROM pages WHERE document_id = ?1", [doc], |r| {
                r.get(0)
            })
            .unwrap();
        (conn, doc, page)
    }

    fn prov(at: i64) -> Provenance {
        Provenance {
            model: "1/vision".into(),
            prompt_version: 1,
            generated_at: at,
        }
    }

    /// An edit of every field, as an editor sends it back.
    fn full_edit(d: &str) -> FigureEdit {
        let c = content(d);
        FigureEdit {
            description: Some(c.description),
            labels: Some(c.labels),
            legend: Some(c.legend),
        }
    }

    fn content(d: &str) -> FigureContent {
        FigureContent {
            description: d.into(),
            labels: vec!["Super freeze".into()],
            legend: vec![LegendEntry {
                symbol: "snowflake".into(),
                meaning: "Super freeze".into(),
            }],
        }
    }

    #[test]
    fn detection_is_recorded_once_and_text_follows_the_review_rules() {
        let (conn, doc, page) = setup();
        assert_eq!(pages_to_scan(&conn, 10).unwrap().len(), 1);
        let b = FigureBox {
            x0: 0.1,
            y0: 0.2,
            x1: 0.5,
            y1: 0.4,
        };
        let n = record_scan(
            &conn,
            page,
            &[
                NewFigure {
                    kind: FigureKind::Image,
                    bbox: b,
                },
                // Nothing left of it on the page: not stored.
                NewFigure {
                    kind: FigureKind::Image,
                    bbox: FigureBox {
                        x0: 1.2,
                        y0: 0.1,
                        x1: 1.5,
                        y1: 0.2,
                    },
                },
            ],
        )
        .unwrap();
        assert_eq!(n, 1);
        assert!(pages_to_scan(&conn, 10).unwrap().is_empty());
        let pending = pending_documents(&conn).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].waiting, 1);
        let id = figures(&conn, doc).unwrap()[0].id;

        // A background run fills it, then replaces the draft.
        assert_eq!(
            store_figure(
                &conn,
                id,
                "en",
                &content("A"),
                &prov(1),
                0,
                Write::Background
            )
            .unwrap(),
            Stored::Inserted
        );
        assert!(pending_documents(&conn).unwrap().is_empty());
        assert_eq!(
            store_figure(
                &conn,
                id,
                "en",
                &content("B"),
                &prov(2),
                0,
                Write::Background
            )
            .unwrap(),
            Stored::Replaced
        );
        // An edit survives a background run (a proposal instead).
        edit_figure(&conn, id, &full_edit("Mine"), None, Some(2)).unwrap();
        assert_eq!(
            store_figure(
                &conn,
                id,
                "en",
                &content("C"),
                &prov(3),
                1,
                Write::Background
            )
            .unwrap(),
            Stored::Proposed
        );
        let f = figure(&conn, id).unwrap();
        assert_eq!(f.description, "Mine");
        assert_eq!(f.status, TextStatus::Edited);
        // Accepting the proposal as shown replaces it.
        let shown = ShownProposal {
            id,
            generated_at: 3,
        };
        let n = accept_proposals(
            &conn,
            doc,
            &ProposalPick {
                figures: Some(vec![shown]),
                ..ProposalPick::default()
            },
        )
        .unwrap();
        assert_eq!(n, 1);
        let f = figure(&conn, id).unwrap();
        assert_eq!(f.description, "C");
        assert_eq!(f.status, TextStatus::Draft);
        assert_eq!(f.dropped, 1);
        // Hidden figures have no visible box.
        set_figure_status(&conn, id, TextStatus::Hidden, None).unwrap();
        assert!(visible_boxes(&conn, &[id]).unwrap().is_empty());
        set_figure_status(&conn, id, TextStatus::Draft, None).unwrap();
        assert_eq!(visible_boxes(&conn, &[id]).unwrap()[&id], b);
    }

    /// A reprocess that changes the page's words or text layer
    /// has its figures looked for again; reviewed ones stay, once.
    #[test]
    fn a_changed_page_is_scanned_again() {
        let (conn, doc, page) = setup();
        let bx = |x0: f64| FigureBox {
            x0,
            y0: 0.1,
            x1: x0 + 0.2,
            y1: 0.3,
        };
        let found: Vec<NewFigure> = [0.0, 0.3, 0.6]
            .iter()
            .map(|&x| NewFigure {
                kind: FigureKind::Image,
                bbox: bx(x),
            })
            .collect();
        assert_eq!(record_scan(&conn, page, &found).unwrap(), 3);
        let ids: Vec<i64> = figures(&conn, doc).unwrap().iter().map(|f| f.id).collect();
        // The first is described (an unreviewed draft), the second edited,
        // the third waits.
        store_figure(
            &conn,
            ids[0],
            "en",
            &content("A"),
            &prov(1),
            0,
            Write::Background,
        )
        .unwrap();
        store_figure(
            &conn,
            ids[1],
            "en",
            &content("B"),
            &prov(1),
            0,
            Write::Background,
        )
        .unwrap();
        edit_figure(&conn, ids[1], &full_edit("Mine"), None, Some(1)).unwrap();
        let scanned = |conn: &Connection| -> i64 {
            conn.query_row("SELECT count(*) FROM ai_figure_scans", [], |r| r.get(0))
                .unwrap()
        };
        // The same words again: nothing changes.
        conn.execute(
            "UPDATE pages SET words = words, ocr = ocr WHERE id = ?1",
            [page],
        )
        .unwrap();
        assert_eq!(figures(&conn, doc).unwrap().len(), 3);
        assert_eq!(scanned(&conn), 1);
        // New words: the scan, the draft and the waiting figure go.
        conn.execute(
            r#"UPDATE pages SET words = '[{"t":"x","x":0,"y":0,"w":1,"h":1}]'
               WHERE id = ?1"#,
            [page],
        )
        .unwrap();
        let left = figures(&conn, doc).unwrap();
        assert_eq!(left.iter().map(|f| f.id).collect::<Vec<_>>(), [ids[1]]);
        assert_eq!(scanned(&conn), 0);
        assert_eq!(pages_to_scan(&conn, 10).unwrap().len(), 1);
        // Scanned again: the edited figure is not added twice.
        assert_eq!(record_scan(&conn, page, &found).unwrap(), 2);
        let again = figures(&conn, doc).unwrap();
        assert_eq!(again.len(), 3);
        assert_eq!(again.iter().filter(|f| f.description == "Mine").count(), 1);
        // A text layer that appears (OCR'd before) also counts.
        conn.execute("UPDATE pages SET has_text_layer = 1 WHERE id = ?1", [page])
            .unwrap();
        assert_eq!(figures(&conn, doc).unwrap().len(), 1);
        assert_eq!(scanned(&conn), 0);
    }

    /// The startup clean of stored text (a new
    /// `TEXT_CLEAN_VERSION`) rewrites the words' text but not their boxes:
    /// figures, drafts and scans stay. A real reprocess still clears them.
    #[test]
    fn cleaning_stored_text_keeps_the_figures() {
        let (mut conn, doc, page) = setup();
        conn.execute(
            "UPDATE pages SET text = ?2, words = ?3 WHERE id = ?1",
            (
                page,
                "Super freeze \u{F06C}",
                r#"[{"t":"Brems\u00adfl\u00fcssigkeit","x":0,"y":0,"w":1,"h":1}]"#,
            ),
        )
        .unwrap();
        let found = [NewFigure {
            kind: FigureKind::Image,
            bbox: FigureBox {
                x0: 0.1,
                y0: 0.1,
                x1: 0.4,
                y1: 0.4,
            },
        }];
        assert_eq!(record_scan(&conn, page, &found).unwrap(), 1);
        let id = figures(&conn, doc).unwrap()[0].id;
        store_figure(
            &conn,
            id,
            "en",
            &content("A"),
            &prov(1),
            0,
            Write::Background,
        )
        .unwrap();
        // A new rules version: the words are cleaned, the draft stays.
        conn.execute(
            "DELETE FROM settings WHERE key = ?1",
            [crate::pages::TEXT_CLEAN_KEY],
        )
        .unwrap();
        assert_eq!(crate::pages::clean_stored(&mut conn).unwrap(), 1);
        let words: String = conn
            .query_row("SELECT words FROM pages WHERE id = ?1", [page], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(words.contains("Bremsflüssigkeit"), "{words}");
        let left = figures(&conn, doc).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].description, "A");
        let scans: i64 = conn
            .query_row("SELECT count(*) FROM ai_figure_scans", [], |r| r.get(0))
            .unwrap();
        assert_eq!(scans, 1);
        // The guard is gone after the clean: a real change still counts.
        let guard: i64 = conn
            .query_row("SELECT count(*) FROM pages_cleaning", [], |r| r.get(0))
            .unwrap();
        assert_eq!(guard, 0);
        conn.execute(
            r#"UPDATE pages SET words = '[{"t":"x","x":0,"y":0,"w":1,"h":1}]' WHERE id = ?1"#,
            [page],
        )
        .unwrap();
        assert!(figures(&conn, doc).unwrap().is_empty());
    }

    /// Readers see no AI-written figure text until an editor approves
    /// or edits it; printed labels are shown at once; editors' review text
    /// is indexed apart and never chunked.
    #[test]
    fn readers_see_figure_text_only_once_approved() {
        let (conn, doc, page) = setup();
        let b = FigureBox {
            x0: 0.1,
            y0: 0.2,
            x1: 0.5,
            y1: 0.4,
        };
        record_scan(
            &conn,
            page,
            &[NewFigure {
                kind: FigureKind::Image,
                bbox: b,
            }],
        )
        .unwrap();
        let id = figures(&conn, doc).unwrap()[0].id;
        let answer = |d: &str| FigureAnswer {
            content: FigureContent {
                description: d.into(),
                labels: vec!["Super freeze".into(), "Turbo".into()],
                legend: vec![LegendEntry {
                    symbol: "snowflake".into(),
                    meaning: "Super freeze".into(),
                }],
            },
            // "Unknown" is no label of the figure: never counted.
            printed: vec!["Super freeze".into(), "Unknown".into()],
            risky: FigureContent {
                description: String::new(),
                labels: vec!["Turbo".into()],
                legend: Vec::new(),
            },
        };
        store_answer(
            &conn,
            id,
            "en",
            &answer("A control panel."),
            &prov(10),
            0,
            Write::Background,
        )
        .unwrap();
        // (reader passage, editors' review text, figure ids readers can hit)
        let texts = |conn: &Connection| -> (String, String, Vec<i64>) {
            let rows: String = conn
                .query_row(
                    &format!("SELECT {INDEX_FIGURE_ROWS_SQL} FROM pages p WHERE p.id = ?1"),
                    [page],
                    |r| r.get(0),
                )
                .unwrap();
            let t = crate::ai_text::index_texts("[]", "[]", &rows).unwrap();
            let review: Vec<&str> = t
                .iter()
                .filter(|x| x.review)
                .map(|x| x.text.as_str())
                .collect();
            let ids = t
                .iter()
                .filter(|x| !x.review)
                .filter_map(|x| x.figure)
                .collect();
            (crate::ai_text::passage(&t), review.join("\n"), ids)
        };
        let f = figure(&conn, id).unwrap();
        assert_eq!(f.printed, ["Super freeze"]);
        assert_eq!(f.risky.as_ref().unwrap().labels, ["Turbo"]);
        let (reader, review, ids) = texts(&conn);
        assert_eq!(reader, "Super freeze");
        assert_eq!(ids, [id]);
        assert!(review.contains("A control panel.") && review.contains("Turbo"));
        assert!(review.contains("snowflake: Super freeze"), "{review}");

        // Editing an unreviewed figure publishes all its text, so
        // it needs the text the editor saw and every field.
        for seen in [Some(9), None] {
            let err = edit_figure(&conn, id, &full_edit("Mine"), None, seen).unwrap_err();
            assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
        }
        let partial = FigureEdit {
            labels: Some(vec!["Turbo".into()]),
            ..Default::default()
        };
        let err = edit_figure(&conn, id, &partial, None, Some(10)).unwrap_err();
        assert!(matches!(err, DbError::Invalid(_)), "{err:?}");
        assert_eq!(figure(&conn, id).unwrap().status, TextStatus::Draft);
        assert_eq!(texts(&conn).0, "Super freeze");
        // A figure named twice is a bad request.
        let twice = ShownFigure {
            id,
            generated_at: 10,
        };
        let err = approve_all(&conn, doc, &[twice, twice]).unwrap_err();
        assert!(matches!(err, DbError::Invalid(_)), "{err:?}");
        assert_eq!(figure(&conn, id).unwrap().status, TextStatus::Draft);

        // Approval must name the text the editor saw.
        for seen in [Some(9), None] {
            let err = set_figure_status(&conn, id, TextStatus::Approved, seen).unwrap_err();
            assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
        }
        assert_eq!(texts(&conn).0, "Super freeze");
        set_figure_status(&conn, id, TextStatus::Approved, Some(10)).unwrap();
        let (reader, review, _) = texts(&conn);
        assert!(reader.contains("A control panel.") && reader.contains("Turbo"));
        assert!(reader.contains("snowflake: Super freeze"));
        assert!(review.is_empty(), "{review}");

        // Hidden: nothing at all, not even printed labels.
        set_figure_status(&conn, id, TextStatus::Hidden, None).unwrap();
        assert_eq!(texts(&conn), (String::new(), String::new(), vec![]));
        assert!(visible_boxes(&conn, &[id]).unwrap().is_empty());
        set_figure_status(&conn, id, TextStatus::Draft, None).unwrap();
        assert_eq!(texts(&conn).0, "Super freeze");

        // A re-run's proposal, accepted, is a draft again: unseen by readers.
        set_figure_status(&conn, id, TextStatus::Approved, Some(10)).unwrap();
        store_answer(
            &conn,
            id,
            "en",
            &answer("A panel."),
            &prov(20),
            0,
            Write::Background,
        )
        .unwrap();
        assert!(figure(&conn, id).unwrap().proposal.is_some());
        accept_proposals(
            &conn,
            doc,
            &ProposalPick {
                figures: Some(vec![ShownProposal {
                    id,
                    generated_at: 20,
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        let f = figure(&conn, id).unwrap();
        assert_eq!(f.status, TextStatus::Draft);
        assert_eq!(f.printed, ["Super freeze"]);
        assert_eq!(texts(&conn).0, "Super freeze");

        // Approve all: only the text shown, only drafts of the document.
        let stale = ShownFigure {
            id,
            generated_at: 10,
        };
        let err = approve_all(&conn, doc, &[stale]).unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err:?}");
        let other = ShownFigure {
            id,
            generated_at: 20,
        };
        assert!(approve_all(&conn, doc + 1, &[other]).is_err());
        assert_eq!(approve_all(&conn, doc, &[other]).unwrap(), 1);
        assert!(texts(&conn).0.contains("A panel."));
        // Already approved: refused (nothing to approve unseen).
        assert!(approve_all(&conn, doc, &[other]).is_err());

        // An editor's own text is shown; a removed printed label goes, and
        // the risky marks of the fields edited.
        edit_figure(
            &conn,
            id,
            &FigureEdit {
                labels: Some(vec!["Turbo".into()]),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let f = figure(&conn, id).unwrap();
        assert_eq!(f.status, TextStatus::Edited);
        assert!(f.printed.is_empty() && f.risky.is_none());
        let (reader, review, _) = texts(&conn);
        assert!(reader.contains("Turbo") && review.is_empty());
    }

    #[test]
    fn figure_text_joins_description_labels_and_legend() {
        assert_eq!(
            figure_text(&content("Symbol legend.")),
            "Symbol legend.\nSuper freeze\nsnowflake: Super freeze"
        );
    }
}
