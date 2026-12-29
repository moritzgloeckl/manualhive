//! AI text of pages and documents (tables `ai_page_texts`,
//! `ai_document_texts` and `ai_page_skips`).
//!
//! - Per page and household language: a short summary, keywords and the
//!   questions the page answers ([`PageText`]); per document and language
//!   an outline of sections with page ranges ([`DocumentText`]). Each row
//!   stores its provenance (model, prompt version, date) and how many
//!   items the grounding check dropped.
//! - Review: people edit (status `edited`), approve (`approved`), hide
//!   (`hidden`: never searched) or restore (`draft`) rows. A background run
//!   only ever writes a row that does not exist or an unreviewed `draft`;
//!   everything else (and every re-run, see [`Write::Rerun`]) gets a
//!   `proposal` next to the current text instead, which replaces it only
//!   when accepted ([`accept_proposals`]).
//! - Skips ([`skip_page`]): pages in a language nobody in the household
//!   reads, generic safety boilerplate, or pages whose answer was unusable.
//!
//! Triggers keep the search index and the meaning-search chunks in step
//! with every change (migration 0021).

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{DbError, Json, NOW_MS, Result, affected, found, now_ms};

/// Review state of AI text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextStatus {
    /// As generated, not reviewed.
    Draft,
    /// Reviewed and kept as it is.
    Approved,
    /// Never searched or shown outside the review.
    Hidden,
    /// Changed by a person.
    Edited,
}

impl TextStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TextStatus::Draft => "draft",
            TextStatus::Approved => "approved",
            TextStatus::Hidden => "hidden",
            TextStatus::Edited => "edited",
        }
    }

    pub fn parse(s: &str) -> Option<TextStatus> {
        Some(match s {
            "draft" => TextStatus::Draft,
            "approved" => TextStatus::Approved,
            "hidden" => TextStatus::Hidden,
            "edited" => TextStatus::Edited,
            _ => return None,
        })
    }
}

impl rusqlite::types::FromSql for TextStatus {
    fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        let s = v.as_str()?;
        TextStatus::parse(s).ok_or_else(|| {
            rusqlite::types::FromSqlError::Other(format!("unknown AI text status {s}").into())
        })
    }
}

/// Where AI text came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// `<provider id>/<model>`.
    pub model: String,
    pub prompt_version: i64,
    /// When it was generated (ms since the epoch).
    pub generated_at: i64,
}

/// Generated text for one page in one language.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageContent {
    pub summary: String,
    pub keywords: Vec<String>,
    pub questions: Vec<String>,
}

/// A section of a document's outline: a title and its pages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineSection {
    pub title: String,
    pub from: i64,
    pub to: i64,
}

/// A replacement waiting for review (a re-run's result).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    #[serde(flatten)]
    pub provenance: Provenance,
    pub dropped: i64,
    /// [`PageContent`] or `{"outline": [...]}`.
    pub content: Value,
}

/// A page's AI text in one language.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PageText {
    pub id: i64,
    pub page_id: i64,
    pub document_id: i64,
    pub page_no: i64,
    pub lang: String,
    pub summary: String,
    pub keywords: Vec<String>,
    pub questions: Vec<String>,
    pub status: TextStatus,
    #[serde(flatten)]
    pub provenance: Provenance,
    pub dropped: i64,
    pub edited_by: Option<i64>,
    pub edited_at: Option<i64>,
    pub proposal: Option<Proposal>,
}

/// A document's outline in one language.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocumentText {
    pub id: i64,
    pub document_id: i64,
    pub lang: String,
    pub outline: Vec<OutlineSection>,
    pub status: TextStatus,
    #[serde(flatten)]
    pub provenance: Provenance,
    pub dropped: i64,
    pub edited_by: Option<i64>,
    pub edited_at: Option<i64>,
    pub proposal: Option<Proposal>,
}

fn proposal(r: &Row<'_>, i: usize) -> rusqlite::Result<Option<Proposal>> {
    Ok(r.get::<_, Option<Json<Proposal>>>(i)?.map(|j| j.0))
}

const PAGE_COLS: &str = "id, page_id, document_id, page_no, lang, summary, keywords, questions,
     status, model, prompt_version, generated_at, dropped, edited_by, edited_at, proposal";

fn page_row(r: &Row<'_>) -> rusqlite::Result<PageText> {
    Ok(PageText {
        id: r.get(0)?,
        page_id: r.get(1)?,
        document_id: r.get(2)?,
        page_no: r.get(3)?,
        lang: r.get(4)?,
        summary: r.get(5)?,
        keywords: r.get::<_, Json<Vec<String>>>(6)?.0,
        questions: r.get::<_, Json<Vec<String>>>(7)?.0,
        status: r.get(8)?,
        provenance: Provenance {
            model: r.get(9)?,
            prompt_version: r.get(10)?,
            generated_at: r.get(11)?,
        },
        dropped: r.get(12)?,
        edited_by: r.get(13)?,
        edited_at: r.get(14)?,
        proposal: proposal(r, 15)?,
    })
}

const DOC_COLS: &str = "id, document_id, lang, outline, status, model, prompt_version,
     generated_at, dropped, edited_by, edited_at, proposal";

fn doc_row(r: &Row<'_>) -> rusqlite::Result<DocumentText> {
    Ok(DocumentText {
        id: r.get(0)?,
        document_id: r.get(1)?,
        lang: r.get(2)?,
        outline: r.get::<_, Json<Vec<OutlineSection>>>(3)?.0,
        status: r.get(4)?,
        provenance: Provenance {
            model: r.get(5)?,
            prompt_version: r.get(6)?,
            generated_at: r.get(7)?,
        },
        dropped: r.get(8)?,
        edited_by: r.get(9)?,
        edited_at: r.get(10)?,
        proposal: proposal(r, 11)?,
    })
}

/// The AI text of a document's pages, by page and language.
pub fn page_texts(conn: &Connection, document_id: i64) -> Result<Vec<PageText>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PAGE_COLS} FROM ai_page_texts WHERE document_id = ?1 ORDER BY page_no, lang"
    ))?;
    let rows = stmt.query_map([document_id], page_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn page_text(conn: &Connection, id: i64) -> Result<PageText> {
    found(
        conn.query_row(
            &format!("SELECT {PAGE_COLS} FROM ai_page_texts WHERE id = ?1"),
            [id],
            page_row,
        ),
        "AI text",
    )
}

/// The outlines of a document, by language.
pub fn document_texts(conn: &Connection, document_id: i64) -> Result<Vec<DocumentText>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DOC_COLS} FROM ai_document_texts WHERE document_id = ?1 ORDER BY lang"
    ))?;
    let rows = stmt.query_map([document_id], doc_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn document_text(conn: &Connection, id: i64) -> Result<DocumentText> {
    found(
        conn.query_row(
            &format!("SELECT {DOC_COLS} FROM ai_document_texts WHERE id = ?1"),
            [id],
            doc_row,
        ),
        "AI outline",
    )
}

/// How a generated result is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    /// A background run: a missing row is inserted, an unreviewed draft
    /// replaced; reviewed or hidden text gets a proposal instead.
    Background,
    /// "Re-run with the current model": a missing row is inserted, every
    /// existing one gets a proposal (shown as a diff before it replaces
    /// anything).
    Rerun,
}

/// What [`store_page`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    Inserted,
    Replaced,
    Proposed,
    /// Nothing was stored: no AI feature may read the document (any
    /// more, [`AI_READABLE`]); it was retyped to a receipt or warranty
    /// paper, or turned into a link, while the model was answering. The
    /// job stops cleanly.
    Unreadable,
}

/// Whether AI may read the document of a page ([`AI_READABLE`]; a
/// missing page: no).
pub fn page_readable(conn: &Connection, page_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM pages p JOIN documents d ON d.id = p.document_id
                            WHERE p.id = ?1 AND {AI_READABLE})"
        ),
        [page_id],
        |r| r.get(0),
    )?)
}

/// Stores generated text for a page in one language (see [`Write`]).
#[allow(clippy::too_many_arguments)]
pub fn store_page(
    conn: &Connection,
    page_id: i64,
    lang: &str,
    content: &PageContent,
    prov: &Provenance,
    dropped: i64,
    how: Write,
) -> Result<Stored> {
    // Checked on the connection (or transaction) that writes: with the
    // insert guard of migration 0029 nothing of a document AI may not
    // read is ever stored, however late the model answered.
    if !page_readable(conn, page_id)? {
        let exists: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pages WHERE id = ?1)",
            [page_id],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(Stored::Unreadable);
        }
    }
    let existing: Option<(i64, TextStatus, bool)> = crate::optional(conn.query_row(
        "SELECT id, status, proposal IS NOT NULL FROM ai_page_texts WHERE page_id = ?1 AND lang = ?2",
        params![page_id, lang],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ))?;
    let keywords = serde_json::to_string(&content.keywords)?;
    let questions = serde_json::to_string(&content.questions)?;
    match existing {
        None => {
            let n = conn.execute(
                "INSERT INTO ai_page_texts (page_id, document_id, page_no, lang, summary, keywords,
                     questions, model, prompt_version, generated_at, dropped)
                 SELECT id, document_id, page_no, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
                 FROM pages WHERE id = ?1",
                params![
                    page_id,
                    lang,
                    content.summary,
                    keywords,
                    questions,
                    prov.model,
                    prov.prompt_version,
                    prov.generated_at,
                    dropped
                ],
            )?;
            affected(n, "page")?;
            Ok(Stored::Inserted)
        }
        Some((id, TextStatus::Draft, false)) if how == Write::Background => {
            conn.execute(
                &format!(
                    "UPDATE ai_page_texts SET summary = ?2, keywords = ?3, questions = ?4,
                         model = ?5, prompt_version = ?6, generated_at = ?7, dropped = ?8,
                         updated_at = {NOW_MS}
                     WHERE id = ?1"
                ),
                params![
                    id,
                    content.summary,
                    keywords,
                    questions,
                    prov.model,
                    prov.prompt_version,
                    prov.generated_at,
                    dropped
                ],
            )?;
            Ok(Stored::Replaced)
        }
        Some((id, ..)) => {
            let p = Proposal {
                provenance: prov.clone(),
                dropped,
                content: serde_json::to_value(content)?,
            };
            conn.execute(
                &format!(
                    "UPDATE ai_page_texts SET proposal = ?2, updated_at = {NOW_MS} WHERE id = ?1"
                ),
                params![id, serde_json::to_string(&p)?],
            )?;
            Ok(Stored::Proposed)
        }
    }
}

/// Stores a generated outline for a document in one language (see
/// [`Write`]).
pub fn store_outline(
    conn: &Connection,
    document_id: i64,
    lang: &str,
    outline: &[OutlineSection],
    prov: &Provenance,
    dropped: i64,
    how: Write,
) -> Result<Stored> {
    if !readable(conn, document_id)? {
        return Ok(Stored::Unreadable);
    }
    let existing: Option<(i64, TextStatus, bool)> = crate::optional(conn.query_row(
        "SELECT id, status, proposal IS NOT NULL FROM ai_document_texts
         WHERE document_id = ?1 AND lang = ?2",
        params![document_id, lang],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ))?;
    let json = serde_json::to_string(outline)?;
    match existing {
        None => {
            conn.execute(
                "INSERT INTO ai_document_texts (document_id, lang, outline, model, prompt_version,
                     generated_at, dropped)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    document_id,
                    lang,
                    json,
                    prov.model,
                    prov.prompt_version,
                    prov.generated_at,
                    dropped
                ],
            )?;
            Ok(Stored::Inserted)
        }
        Some((id, TextStatus::Draft, false)) if how == Write::Background => {
            conn.execute(
                &format!(
                    "UPDATE ai_document_texts SET outline = ?2, model = ?3, prompt_version = ?4,
                         generated_at = ?5, dropped = ?6, updated_at = {NOW_MS}
                     WHERE id = ?1"
                ),
                params![
                    id,
                    json,
                    prov.model,
                    prov.prompt_version,
                    prov.generated_at,
                    dropped
                ],
            )?;
            Ok(Stored::Replaced)
        }
        Some((id, ..)) => {
            let p = Proposal {
                provenance: prov.clone(),
                dropped,
                content: serde_json::json!({ "outline": outline }),
            };
            conn.execute(
                &format!(
                    "UPDATE ai_document_texts SET proposal = ?2, updated_at = {NOW_MS}
                     WHERE id = ?1"
                ),
                params![id, serde_json::to_string(&p)?],
            )?;
            Ok(Stored::Proposed)
        }
    }
}

/// A person's change of a page's AI text (absent fields stay).
#[derive(Debug, Clone, Default)]
pub struct PageEdit {
    pub summary: Option<String>,
    pub keywords: Option<Vec<String>>,
    pub questions: Option<Vec<String>>,
}

/// Edits a page's AI text: it becomes `edited` (never overwritten by a
/// background run).
pub fn edit_page(conn: &Connection, id: i64, e: &PageEdit, user_id: Option<i64>) -> Result<()> {
    let cur = page_text(conn, id)?;
    let summary = e.summary.clone().unwrap_or(cur.summary);
    let keywords = e.keywords.clone().unwrap_or(cur.keywords);
    let questions = e.questions.clone().unwrap_or(cur.questions);
    let n = conn.execute(
        &format!(
            "UPDATE ai_page_texts SET summary = ?2, keywords = ?3, questions = ?4,
                 status = 'edited', edited_by = ?5, edited_at = ?6, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![
            id,
            summary,
            serde_json::to_string(&keywords)?,
            serde_json::to_string(&questions)?,
            user_id,
            now_ms()
        ],
    )?;
    affected(n, "AI text")
}

/// Edits a document's outline: it becomes `edited`.
pub fn edit_outline(
    conn: &Connection,
    id: i64,
    outline: &[OutlineSection],
    user_id: Option<i64>,
) -> Result<()> {
    let n = conn.execute(
        &format!(
            "UPDATE ai_document_texts SET outline = ?2, status = 'edited', edited_by = ?3,
                 edited_at = ?4, updated_at = {NOW_MS}
             WHERE id = ?1"
        ),
        params![id, serde_json::to_string(outline)?, user_id, now_ms()],
    )?;
    affected(n, "AI outline")
}

/// Approves, hides or restores (`draft`) a page's AI text. Restoring
/// edited text keeps the edit.
pub fn set_page_status(conn: &Connection, id: i64, status: TextStatus) -> Result<()> {
    set_status_of(conn, "ai_page_texts", id, status, "AI text")
}

/// Approves, hides or restores a document's outline.
pub fn set_outline_status(conn: &Connection, id: i64, status: TextStatus) -> Result<()> {
    set_status_of(conn, "ai_document_texts", id, status, "AI outline")
}

/// Approves, hides or restores a row of an AI text table (`table` is one
/// of ours, never user input).
pub(crate) fn set_status_of(
    conn: &Connection,
    table: &str,
    id: i64,
    status: TextStatus,
    what: &'static str,
) -> Result<()> {
    let status = match status {
        // Text a person changed stays marked as theirs.
        TextStatus::Draft => "CASE WHEN edited_at IS NULL THEN 'draft' ELSE 'edited' END",
        TextStatus::Approved => "'approved'",
        TextStatus::Hidden => "'hidden'",
        TextStatus::Edited => {
            return Err(DbError::Invalid("text becomes edited by editing it".into()));
        }
    };
    let n = conn.execute(
        &format!("UPDATE {table} SET status = {status}, updated_at = {NOW_MS} WHERE id = ?1"),
        [id],
    )?;
    affected(n, what)
}

/// Which proposals of a document [`accept_proposals`] and
/// [`discard_proposals`] act on: `None` means all (the API always names
/// them).
#[derive(Debug, Clone, Default)]
pub struct ProposalPick {
    pub page_texts: Option<Vec<ShownProposal>>,
    pub document_texts: Option<Vec<ShownProposal>>,
    /// Figure descriptions (`ai_figures`).
    pub figures: Option<Vec<ShownProposal>>,
}

/// A proposal as the reviewer saw it: its row and when it was generated.
/// Only that exact proposal is resolved; a newer re-run's result for the
/// same row (any other `generated_at`) was never shown and is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShownProposal {
    pub id: i64,
    pub generated_at: i64,
}

fn picked(shown: &Option<Vec<ShownProposal>>) -> Result<Option<String>> {
    Ok(match shown {
        None => None,
        Some(shown) => Some(serde_json::to_string(shown)?),
    })
}

/// SQL: the proposal of a `table` row is one of `?2` (a JSON array of
/// [`ShownProposal`]), or `?2` is NULL (all). `json_each` has an `id`
/// column of its own, so the row's columns are qualified.
///
/// Cost: the `json_each` scan is correlated, so this is O(rows × shown)
/// per statement. Accepted at household scale (a document has hundreds of
/// pages and a client shows at most that many proposals); a temp table or
/// a join would be the fix if it ever shows up in profiles.
fn shown_sql(table: &str) -> String {
    format!(
        "(?2 IS NULL OR EXISTS (SELECT 1 FROM json_each(?2) AS s
         WHERE json_extract(s.value, '$.id') = {table}.id
           AND json_extract(s.value, '$.generated_at')
               = json_extract({table}.proposal, '$.generated_at')))"
    )
}

/// The proposals of `table` that `shown` picks.
fn picked_rows(
    conn: &Connection,
    table: &str,
    document_id: i64,
    shown: &Option<Vec<ShownProposal>>,
) -> Result<Vec<(i64, Proposal)>> {
    let shown = picked(shown)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT id, proposal FROM {table}
         WHERE document_id = ?1 AND proposal IS NOT NULL AND {}",
        shown_sql(table)
    ))?;
    let rows = stmt.query_map(params![document_id, shown], |r| {
        Ok((r.get(0)?, r.get::<_, Json<Proposal>>(1)?.0))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn drop_proposal(conn: &Connection, table: &str, id: i64) -> Result<()> {
    conn.execute(
        &format!("UPDATE {table} SET proposal = NULL, updated_at = {NOW_MS} WHERE id = ?1"),
        [id],
    )?;
    Ok(())
}

/// Replaces the current text with its proposal (the re-run's result, with
/// its provenance): it becomes an unreviewed draft. A proposal identical to
/// the current text is discarded instead, so the text keeps its status
/// (approved or edited). Returns how many rows changed.
pub fn accept_proposals(conn: &Connection, document_id: i64, pick: &ProposalPick) -> Result<usize> {
    let mut n = 0;
    let rows = picked_rows(conn, "ai_page_texts", document_id, &pick.page_texts)?;
    for (id, p) in rows {
        let c: PageContent = serde_json::from_value(p.content.clone())?;
        let cur = page_text(conn, id)?;
        if (&cur.summary, &cur.keywords, &cur.questions) == (&c.summary, &c.keywords, &c.questions)
        {
            drop_proposal(conn, "ai_page_texts", id)?;
            continue;
        }
        n += conn.execute(
            &format!(
                "UPDATE ai_page_texts SET summary = ?2, keywords = ?3, questions = ?4,
                     model = ?5, prompt_version = ?6, generated_at = ?7, dropped = ?8,
                     status = 'draft', edited_by = NULL, edited_at = NULL, proposal = NULL,
                     updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![
                id,
                c.summary,
                serde_json::to_string(&c.keywords)?,
                serde_json::to_string(&c.questions)?,
                p.provenance.model,
                p.provenance.prompt_version,
                p.provenance.generated_at,
                p.dropped
            ],
        )?;
    }
    let rows = picked_rows(conn, "ai_document_texts", document_id, &pick.document_texts)?;
    for (id, p) in rows {
        let outline = p
            .content
            .get("outline")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        let outline: Vec<OutlineSection> = serde_json::from_value(outline)?;
        if document_text(conn, id)?.outline == outline {
            drop_proposal(conn, "ai_document_texts", id)?;
            continue;
        }
        n += conn.execute(
            &format!(
                "UPDATE ai_document_texts SET outline = ?2, model = ?3, prompt_version = ?4,
                     generated_at = ?5, dropped = ?6, status = 'draft', edited_by = NULL,
                     edited_at = NULL, proposal = NULL, updated_at = {NOW_MS}
                 WHERE id = ?1"
            ),
            params![
                id,
                serde_json::to_string(&outline)?,
                p.provenance.model,
                p.provenance.prompt_version,
                p.provenance.generated_at,
                p.dropped
            ],
        )?;
    }
    let rows = picked_rows(conn, "ai_figures", document_id, &pick.figures)?;
    for (id, p) in rows {
        n += usize::from(crate::ai_figures::accept(conn, id, &p)?);
    }
    Ok(n)
}

/// Drops proposals, keeping the current text. Returns how many.
pub fn discard_proposals(
    conn: &Connection,
    document_id: i64,
    pick: &ProposalPick,
) -> Result<usize> {
    let pages = picked(&pick.page_texts)?;
    let docs = picked(&pick.document_texts)?;
    let mut n = conn.execute(
        &format!(
            "UPDATE ai_page_texts SET proposal = NULL, updated_at = {NOW_MS}
             WHERE document_id = ?1 AND proposal IS NOT NULL AND {}",
            shown_sql("ai_page_texts")
        ),
        params![document_id, pages],
    )?;
    n += conn.execute(
        &format!(
            "UPDATE ai_document_texts SET proposal = NULL, updated_at = {NOW_MS}
             WHERE document_id = ?1 AND proposal IS NOT NULL AND {}",
            shown_sql("ai_document_texts")
        ),
        params![document_id, docs],
    )?;
    n += conn.execute(
        &format!(
            "UPDATE ai_figures SET proposal = NULL, updated_at = {NOW_MS}
             WHERE document_id = ?1 AND proposal IS NOT NULL AND {}",
            shown_sql("ai_figures")
        ),
        params![document_id, picked(&pick.figures)?],
    )?;
    Ok(n)
}

/// Why a page is left out of AI ingest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Written in a language nobody in the household reads.
    Language,
    /// Generic safety boilerplate.
    Boilerplate,
    /// The model's answer for it was unusable.
    Failed,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::Language => "language",
            SkipReason::Boilerplate => "boilerplate",
            SkipReason::Failed => "failed",
        }
    }
}

/// Records that a page is left out (replacing an earlier reason).
pub fn skip_page(conn: &Connection, page_id: i64, reason: SkipReason) -> Result<()> {
    if !page_readable(conn, page_id)? {
        // AI may not read the document (any more): it keeps no AI data,
        // skips included (migration 0029 ignores the insert anyway).
        let exists: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pages WHERE id = ?1)",
            [page_id],
            |r| r.get(0),
        )?;
        return if exists {
            Ok(())
        } else {
            Err(DbError::NotFound("page"))
        };
    }
    let n = conn.execute(
        "INSERT INTO ai_page_skips (page_id, document_id, reason)
         SELECT id, document_id, ?2 FROM pages WHERE id = ?1
         ON CONFLICT (page_id) DO UPDATE SET reason = excluded.reason, at = excluded.at",
        params![page_id, reason.as_str()],
    )?;
    affected(n, "page")
}

/// Shortest page text (characters, trimmed) worth summarizing.
pub const MIN_TEXT_CHARS: i64 = 20;
/// A page with less text than this (characters) is mostly pictures: AI
/// text helps it most.
pub const LITTLE_TEXT_CHARS: i64 = 300;

/// A document with pages that have neither AI text nor a skip, or that
/// lacks its outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDocument {
    pub document_id: i64,
    /// Highest id of the pages waiting (0: none).
    pub max_page_id: i64,
    pub pages_waiting: i64,
    /// No outline yet (and at least two pages with AI text).
    pub needs_outline: bool,
    /// The document belongs to a favorite or has pinned pages.
    pub preferred: bool,
    /// At least half of its waiting pages are scanned (OCR'd: their text
    /// came from an image) or carry little text: pages of figures.
    pub visual: bool,
}

/// Document types no AI feature ever reads (standing AI rule):
/// receipts and warranty papers.
pub const NEVER_READ_DOC_TYPES: &[&str] = &["receipt", "warranty"];

macro_rules! readable_sql {
    () => {
        "d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty')"
    };
}

/// The one rule for which documents any AI feature may read (alias `d`
/// for `documents`), standing AI rule "AI never reads receipts, warranty
/// papers or links": files (links, `kind = 'link'`, are web pages
/// and videos) that are not receipts or warranty papers
/// ([`NEVER_READ_DOC_TYPES`]). Everything that sends document text to a
/// model applies it: embeddings (chunks, vectors, the chunks a search
/// resolves), Ask (retrieval and prompt), the reranker, AI ingest,
/// figures, smart import, extraction and cheat sheets. Migration 0028
/// deletes a document's AI data the moment it stops passing (trigger
/// `ai_never_read_document`, the same condition negated).
pub const AI_READABLE: &str = readable_sql!();

/// Which documents background AI work (ingest, figures, embeddings,
/// smart import, extraction, cheat sheets) looks at: finished documents
/// that pass [`AI_READABLE`].
pub const ELIGIBLE: &str = concat!("d.status = 'ready' AND ", readable_sql!());

/// Whether any AI feature may read the document ([`AI_READABLE`]; a
/// missing document may not).
pub fn readable(conn: &Connection, document_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM documents d WHERE d.id = ?1 AND {AI_READABLE})"),
        [document_id],
        |r| r.get(0),
    )?)
}

/// Ids of the documents no AI feature may read (not [`AI_READABLE`]), in
/// id order: Ask leaves them out of its retrieval entirely.
pub fn unreadable_documents(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT d.id FROM documents d WHERE NOT ({AI_READABLE}) ORDER BY d.id"
    ))?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// How often the document stopped being AI-readable
/// (`documents.ai_retypes`, migration 0030; a missing document: 0).
pub fn retypes(conn: &Connection, document_id: i64) -> Result<i64> {
    Ok(crate::optional(conn.query_row(
        "SELECT ai_retypes FROM documents WHERE id = ?1",
        [document_id],
        |r| r.get(0),
    ))?
    .unwrap_or(0))
}

/// The part of an AI job's dedupe key that tells the document's
/// readable periods apart: empty for a document that was never retyped to
/// a receipt or warranty paper (keys stay as they were), else `|r<n>`. A
/// document retyped back to a manual so gets its AI work queued again,
/// whether the retype stopped a job mid-way or came after it finished
/// (its AI data was deleted by migration 0028's trigger either way).
pub fn retype_suffix(conn: &Connection, document_id: i64) -> Result<String> {
    Ok(match retypes(conn, document_id)? {
        0 => String::new(),
        n => format!("|r{n}"),
    })
}

/// The documents with AI ingest work.
pub fn pending_documents(conn: &Connection) -> Result<Vec<PendingDocument>> {
    let mut stmt = conn.prepare(&format!(
        "WITH waiting AS (
             SELECT p.document_id, max(p.id) AS max_id, count(*) AS n,
                    sum(p.ocr = 1 OR length(trim(p.text)) < {LITTLE_TEXT_CHARS}) AS sparse
             FROM pages p JOIN documents d ON d.id = p.document_id
             WHERE {ELIGIBLE} AND length(trim(p.text)) >= {MIN_TEXT_CHARS}
               AND NOT EXISTS (SELECT 1 FROM ai_page_texts t WHERE t.page_id = p.id)
               AND NOT EXISTS (SELECT 1 FROM ai_page_skips s WHERE s.page_id = p.id)
             GROUP BY p.document_id
         ),
         outline AS (
             SELECT t.document_id FROM ai_page_texts t JOIN documents d ON d.id = t.document_id
             WHERE {ELIGIBLE}
               AND NOT EXISTS (SELECT 1 FROM ai_document_texts x WHERE x.document_id = t.document_id)
             GROUP BY t.document_id HAVING count(DISTINCT t.page_no) >= 2
         ),
         ids AS (SELECT document_id FROM waiting UNION SELECT document_id FROM outline)
         SELECT ids.document_id, ifnull(w.max_id, 0), ifnull(w.n, 0),
                ids.document_id IN (SELECT document_id FROM outline),
                EXISTS (SELECT 1 FROM favorites f WHERE f.document_id = ids.document_id)
                OR EXISTS (SELECT 1 FROM favorites f JOIN device_documents dd
                             ON dd.device_id = f.device_id
                           WHERE dd.document_id = ids.document_id)
                OR EXISTS (SELECT 1 FROM pinned_pages pp WHERE pp.document_id = ids.document_id),
                ifnull(w.n, 0) > 0 AND ifnull(w.sparse, 0) * 2 >= w.n
         FROM ids LEFT JOIN waiting w ON w.document_id = ids.document_id
         ORDER BY ids.document_id"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok(PendingDocument {
            document_id: r.get(0)?,
            max_page_id: r.get(1)?,
            pages_waiting: r.get(2)?,
            needs_outline: r.get(3)?,
            preferred: r.get(4)?,
            visual: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether a document may be sent to AI ingest at all.
pub fn eligible(conn: &Connection, document_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM documents d WHERE d.id = ?1 AND {ELIGIBLE})"),
        [document_id],
        |r| r.get(0),
    )?)
}

/// A page as AI ingest sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestPage {
    pub page_id: i64,
    pub page_no: i64,
    pub text: String,
    pub lang: Option<String>,
    /// Languages it has AI text in.
    pub langs_done: Vec<String>,
    /// Newest `generated_at` of its text or proposals (0: none).
    pub generated_at: i64,
    pub skipped: Option<String>,
}

/// The pages of a document with their AI ingest state, in page order.
pub fn ingest_pages(conn: &Connection, document_id: i64) -> Result<Vec<IngestPage>> {
    let mut stmt = conn.prepare(
        "SELECT p.id, p.page_no, p.text, p.lang,
                (SELECT json_group_array(t.lang) FROM ai_page_texts t WHERE t.page_id = p.id),
                (SELECT max(max(t.generated_at,
                        ifnull(json_extract(t.proposal, '$.generated_at'), 0)))
                   FROM ai_page_texts t WHERE t.page_id = p.id),
                (SELECT s.reason FROM ai_page_skips s WHERE s.page_id = p.id)
         FROM pages p WHERE p.document_id = ?1 ORDER BY p.page_no",
    )?;
    let rows = stmt.query_map([document_id], |r| {
        Ok(IngestPage {
            page_id: r.get(0)?,
            page_no: r.get(1)?,
            text: r.get(2)?,
            lang: r.get(3)?,
            langs_done: r.get::<_, Json<Vec<String>>>(4)?.0,
            generated_at: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
            skipped: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether a document's outline was generated (or proposed) at or after
/// `since`.
pub fn outline_since(conn: &Connection, document_id: i64, since: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM ai_document_texts WHERE document_id = ?1
             AND max(generated_at, ifnull(json_extract(proposal, '$.generated_at'), 0)) >= ?2)",
        params![document_id, since],
        |r| r.get(0),
    )?)
}

/// AI ingest at a glance (Manage › AI).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IngestCounts {
    /// Pages with AI text (any language).
    pub pages_done: i64,
    /// Pages still waiting.
    pub pages_waiting: i64,
    pub skipped_language: i64,
    pub skipped_boilerplate: i64,
    pub skipped_failed: i64,
    /// Items the grounding check dropped (codes or numbers not on the page).
    pub dropped: i64,
    /// Documents with an outline.
    pub outlines: i64,
    /// Re-run results waiting for review.
    pub proposals: i64,
}

pub fn counts(conn: &Connection) -> Result<IngestCounts> {
    let mut c = IngestCounts::default();
    conn.query_row(
        "SELECT count(DISTINCT page_id), ifnull(sum(dropped), 0),
                ifnull(sum(proposal IS NOT NULL), 0)
         FROM ai_page_texts",
        [],
        |r| {
            c.pages_done = r.get(0)?;
            c.dropped = r.get(1)?;
            c.proposals = r.get(2)?;
            Ok(())
        },
    )?;
    conn.query_row(
        "SELECT count(*), ifnull(sum(dropped), 0), ifnull(sum(proposal IS NOT NULL), 0)
         FROM ai_document_texts",
        [],
        |r| {
            c.outlines = r.get(0)?;
            c.dropped += r.get::<_, i64>(1)?;
            c.proposals += r.get::<_, i64>(2)?;
            Ok(())
        },
    )?;
    c.proposals += conn.query_row(
        "SELECT ifnull(sum(proposal IS NOT NULL), 0) FROM ai_figures",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let mut stmt = conn.prepare("SELECT reason, count(*) FROM ai_page_skips GROUP BY reason")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (reason, n) = row?;
        match reason.as_str() {
            "language" => c.skipped_language = n,
            "boilerplate" => c.skipped_boilerplate = n,
            _ => c.skipped_failed = n,
        }
    }
    c.pages_waiting = conn.query_row(
        &format!(
            "SELECT count(*) FROM pages p JOIN documents d ON d.id = p.document_id
             WHERE {ELIGIBLE} AND length(trim(p.text)) >= {MIN_TEXT_CHARS}
               AND NOT EXISTS (SELECT 1 FROM ai_page_texts t WHERE t.page_id = p.id)
               AND NOT EXISTS (SELECT 1 FROM ai_page_skips s WHERE s.page_id = p.id)"
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(c)
}

/// One searchable piece of a page's AI text (for the index).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiIndexText {
    /// `summary`, `keywords`, `question`, `outline`, or `figure`
    /// and `photo` for the text of a figure or photo, `figure_labels` and
    /// `photo_labels` for the printed labels of one nobody reviewed yet
    /// (all readers see of it).
    pub kind: String,
    pub lang: String,
    pub text: String,
    /// The figure a `figure` or `photo` piece describes (`ai_figures.id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub figure: Option<i64>,
    /// Text no reader may see: an unreviewed figure's AI text, indexed
    /// for editors only and never chunked or exported ([`passage`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review: bool,
}

/// The searchable AI text of a page (hidden text left out): from a JSON
/// array of `[lang, summary, keywords, questions]` rows, outline titles
/// `[lang, title]` that start on the page, and the page's figures
/// ([`crate::ai_figures::INDEX_FIGURE_ROWS_SQL`]).
pub(crate) fn index_texts(
    page_rows: &str,
    outline_rows: &str,
    figure_rows: &str,
) -> Result<Vec<AiIndexText>> {
    let mut out = Vec::new();
    let rows: Vec<(String, String, String, String)> = serde_json::from_str(page_rows)?;
    for (lang, summary, keywords, questions) in rows {
        if !summary.trim().is_empty() {
            out.push(AiIndexText {
                kind: "summary".into(),
                lang: lang.clone(),
                text: summary,
                figure: None,
                review: false,
            });
        }
        let keywords: Vec<String> = serde_json::from_str(&keywords)?;
        let keywords: Vec<String> = keywords
            .into_iter()
            .filter(|k| !k.trim().is_empty())
            .collect();
        if !keywords.is_empty() {
            out.push(AiIndexText {
                kind: "keywords".into(),
                lang: lang.clone(),
                text: keywords.join(", "),
                figure: None,
                review: false,
            });
        }
        let questions: Vec<String> = serde_json::from_str(&questions)?;
        for q in questions.into_iter().filter(|q| !q.trim().is_empty()) {
            out.push(AiIndexText {
                kind: "question".into(),
                lang: lang.clone(),
                text: q,
                figure: None,
                review: false,
            });
        }
    }
    let rows: Vec<(String, String)> = serde_json::from_str(outline_rows)?;
    for (lang, title) in rows {
        if !title.trim().is_empty() {
            out.push(AiIndexText {
                kind: "outline".into(),
                lang,
                text: title,
                figure: None,
                review: false,
            });
        }
    }
    // The reader rule is applied in the SQL (`INDEX_FIGURE_ROWS_SQL`):
    // the first three text columns are what readers may see, the last one
    // the unreviewed text for editors.
    type FigureRow = (
        i64,
        String,
        String,
        String,
        String,
        String,
        serde_json::Value,
    );
    let rows: Vec<FigureRow> = serde_json::from_str(figure_rows)?;
    for (id, lang, kind, description, labels, legend, review) in rows {
        let kind: String = if kind == "photo" { "photo" } else { "figure" }.into();
        let review: Option<crate::ai_figures::FigureContent> = match review {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(serde_json::from_str(&s)?),
            v => Some(serde_json::from_value(v)?),
        };
        let content = crate::ai_figures::FigureContent {
            description,
            labels: serde_json::from_str(&labels)?,
            legend: serde_json::from_str(&legend)?,
        };
        let text = crate::ai_figures::figure_text(&content);
        if !text.trim().is_empty() {
            out.push(AiIndexText {
                // Of an unreviewed figure, readers get its printed labels
                // only: `figure_labels`, `photo_labels`.
                kind: if review.is_some() {
                    format!("{kind}_labels")
                } else {
                    kind.clone()
                },
                lang: lang.clone(),
                text,
                figure: Some(id),
                review: false,
            });
        }
        let text = review
            .map(|c| crate::ai_figures::figure_text(&c))
            .unwrap_or_default();
        if !text.trim().is_empty() {
            out.push(AiIndexText {
                kind,
                lang,
                text,
                figure: Some(id),
                review: true,
            });
        }
    }
    Ok(out)
}

/// SQL expressions (over `pages p`) for [`index_texts`].
pub(crate) const INDEX_PAGE_ROWS_SQL: &str =
    "(SELECT json_group_array(json_array(t.lang, t.summary, t.keywords, t.questions))
        FROM ai_page_texts t WHERE t.page_id = p.id AND t.status <> 'hidden')";
pub(crate) const INDEX_OUTLINE_ROWS_SQL: &str =
    "(SELECT json_group_array(json_array(dt.lang, json_extract(s.value, '$.title')))
        FROM ai_document_texts dt, json_each(dt.outline) s
       WHERE dt.document_id = p.document_id AND dt.status <> 'hidden'
         AND json_extract(s.value, '$.from') = p.page_no)";

/// The AI text of a page readers may see as one passage (meaning search,
/// export): never the [`AiIndexText::review`] pieces.
pub fn passage(texts: &[AiIndexText]) -> String {
    texts
        .iter()
        .filter(|t| !t.review)
        .map(|t| t.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The skipped pages of a document: `(page number, reason)`.
pub fn skips(conn: &Connection, document_id: i64) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT p.page_no, s.reason FROM ai_page_skips s JOIN pages p ON p.id = s.page_id
         WHERE s.document_id = ?1 ORDER BY p.page_no",
    )?;
    let rows = stmt.query_map([document_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether an AI ingest job of `kind` for the document is queued or
/// running: `(any, a re-run)`.
pub fn jobs_active(conn: &Connection, kind: &str, document_id: i64) -> Result<(bool, bool)> {
    Ok(conn.query_row(
        "SELECT count(*) > 0, ifnull(sum(json_extract(payload, '$.rerun') = 1), 0) > 0
         FROM ai_jobs
         WHERE kind = ?1 AND state IN ('queued', 'running')
           AND json_extract(payload, '$.document_id') = ?2",
        params![kind, document_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}
